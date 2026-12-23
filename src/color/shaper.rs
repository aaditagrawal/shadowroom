//! LittleCMS's 8-bit RGB matrix-shaper, precomputed so a kernel can apply it
//! or the conversion can be skipped.
//!
//! For RGB profiles made of three curves and a matrix, LittleCMS evaluates
//! 8-bit pixels in 1.14 fixed point: a 256-entry curve per channel, a matrix, a
//! clamp and a 16,385-entry output curve (`MatShaperEval16`). [`Shaper`] builds
//! the same tables from the same curves. A profile can also carry lookup
//! tables that LittleCMS prefers, so [`Shaper::matching`] compares a grid of
//! colours with the real transform and gives up on any difference.
//!
//! A shoot usually carries one profile, so [`known`] keeps the last few results.
use crate::kernels::pixels::{SHAPER_CURVE, SHAPER_ROWS, gray_table, matrix_shaper};
use image::DynamicImage;
use lcms2::{Profile, Tag, TagSignature, ToneCurve, Transform};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

type Matrix = [[f64; 3]; 3];
const TRC: [TagSignature; 3] = [
    TagSignature::RedTRCTag,
    TagSignature::GreenTRCTag,
    TagSignature::BlueTRCTag,
];
/// MAX_ENCODEABLE_XYZ in LittleCMS.
const XYZ_SCALE: f64 = 1. + 32767. / 32768.;
/// Pixels converted per kernel call. Each block keeps its input until the
/// kernel reports success, so a failed block can go through LittleCMS.
const BLOCK: usize = 16 * 1024;

/// How many profiles stay prepared.
const KEPT: usize = 8;

/// What one profile needs for one pixel layout.
pub(super) enum Prepared {
    Shaper(Shaper),
    /// Output for each grey value, as a little-endian RGB word.
    Gray(Box<[u32; 256]>),
    /// Only LittleCMS can convert this one.
    Other,
}

/// The profile's hash and the number of input channels.
type Key = (blake3::Hash, usize);
static PREPARED: Mutex<Vec<(Key, Arc<Prepared>)>> = Mutex::new(Vec::new());

/// The kept result for a profile and input channels. Only profiles LittleCMS
/// accepted for that layout are kept, so an invalid one still reports why.
pub(super) fn known(icc: &[u8], channels: usize) -> Option<Arc<Prepared>> {
    let key = (blake3::hash(icc), channels);
    let mut kept = PREPARED.lock().unwrap_or_else(PoisonError::into_inner);
    let at = kept.iter().position(|(other, _)| *other == key)?;
    // The most recently used one is last.
    let entry = kept.remove(at);
    let prepared = entry.1.clone();
    kept.push(entry);
    Some(prepared)
}

pub(super) fn keep(icc: &[u8], channels: usize, prepared: Prepared) -> Arc<Prepared> {
    let key = (blake3::hash(icc), channels);
    let prepared = Arc::new(prepared);
    let mut kept = PREPARED.lock().unwrap_or_else(PoisonError::into_inner);
    kept.retain(|(other, _)| *other != key);
    if kept.len() == KEPT {
        kept.remove(0);
    }
    kept.push((key, prepared.clone()));
    prepared
}

/// Asks `convert`, which turns 256 grey values into RGB, for every one there is.
pub(super) fn gray_colors(convert: impl FnOnce(&[u8], &mut [u8])) -> Prepared {
    let grays: Vec<u8> = (0..=255).collect();
    let mut colors = [0u8; 256 * 3];
    convert(&grays, &mut colors);
    let mut table = Box::new([0; 256]);
    for (word, &[r, g, b]) in table.iter_mut().zip(colors.as_chunks::<3>().0) {
        *word = u32::from_le_bytes([r, g, b, 255]);
    }
    Prepared::Gray(table)
}

/// Colours a grey image through [`gray_colors`]' table. False for other images.
pub(super) fn color_gray(image: &mut DynamicImage, table: &[u32; 256]) -> bool {
    let (width, height) = (image.width(), image.height());
    let colored = match image {
        DynamicImage::ImageLuma8(gray) => {
            let mut rgb = vec![0; gray.len() * 3];
            if !gray_table(gray, 1, table, &mut rgb) {
                for (pixel, &gray) in rgb.as_chunks_mut::<3>().0.iter_mut().zip(gray.iter()) {
                    let [r, g, b, _] = table[usize::from(gray)].to_le_bytes();
                    *pixel = [r, g, b];
                }
            }
            image::RgbImage::from_raw(width, height, rgb).map(DynamicImage::ImageRgb8)
        }
        DynamicImage::ImageLumaA8(gray) => {
            let mut rgba = vec![0; gray.len() * 2];
            if !gray_table(gray, 2, table, &mut rgba) {
                let pairs = gray.as_chunks::<2>().0;
                for (pixel, &[gray, alpha]) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(pairs) {
                    let [r, g, b, _] = table[usize::from(gray)].to_le_bytes();
                    *pixel = [r, g, b, alpha];
                }
            }
            image::RgbaImage::from_raw(width, height, rgba).map(DynamicImage::ImageRgba8)
        }
        _ => None,
    };
    let Some(colored) = colored else {
        return false;
    };
    *image = colored;
    true
}

pub(super) struct Shaper {
    /// Per input channel and value: the curve's value times that channel's
    /// matrix column, as four words. Red also carries the rounding term.
    rows: Vec<i32>,
    curves: &'static [u8],
    identity: bool,
}

fn fixed14(value: f64) -> i32 {
    (value * 16384. + 0.5).floor() as i32
}

fn colorants(profile: &Profile) -> Option<Matrix> {
    let read = |tag| match profile.read_tag(tag) {
        Tag::CIEXYZ(xyz) => Some([xyz.X, xyz.Y, xyz.Z]),
        _ => None,
    };
    let red = read(TagSignature::RedColorantTag)?;
    let green = read(TagSignature::GreenColorantTag)?;
    let blue = read(TagSignature::BlueColorantTag)?;
    Some(std::array::from_fn(|i| [red[i], green[i], blue[i]]))
}

/// `_cmsMAT3inverse`, in the same order of operations.
fn inverse(a: &Matrix) -> Option<Matrix> {
    let c0 = a[1][1] * a[2][2] - a[1][2] * a[2][1];
    let c1 = -a[1][0] * a[2][2] + a[1][2] * a[2][0];
    let c2 = a[1][0] * a[2][1] - a[1][1] * a[2][0];
    let det = a[0][0] * c0 + a[0][1] * c1 + a[0][2] * c2;
    if det.abs() < 0.0001 {
        return None;
    }
    Some([
        [
            c0 / det,
            (a[0][2] * a[2][1] - a[0][1] * a[2][2]) / det,
            (a[0][1] * a[1][2] - a[0][2] * a[1][1]) / det,
        ],
        [
            c1 / det,
            (a[0][0] * a[2][2] - a[0][2] * a[2][0]) / det,
            (a[0][2] * a[1][0] - a[0][0] * a[1][2]) / det,
        ],
        [
            c2 / det,
            (a[0][1] * a[2][0] - a[0][0] * a[2][1]) / det,
            (a[0][0] * a[1][1] - a[0][1] * a[1][0]) / det,
        ],
    ])
}

/// The inverse matrix and output curves of sRGB, the only target.
fn target_tables(srgb: &Profile) -> Option<&'static (Matrix, Vec<u8>)> {
    static TABLES: OnceLock<Option<(Matrix, Vec<u8>)>> = OnceLock::new();
    TABLES
        .get_or_init(|| {
            let matrix = inverse(&colorants(srgb)?)?.map(|row| row.map(|v| v * XYZ_SCALE));
            let mut curves = Vec::with_capacity(3 * SHAPER_CURVE);
            for tag in TRC {
                let Tag::ToneCurve(curve) = srgb.read_tag(tag) else {
                    return None;
                };
                let reversed: ToneCurve = curve.reversed();
                curves.extend((0..SHAPER_CURVE).map(|i| {
                    let value = f64::from(reversed.eval((i as f64 / 16384.) as f32));
                    let word = (value.clamp(0., 1.) * 65535. + 0.5).floor() as u32;
                    // FROM_16_TO_8 in LittleCMS.
                    ((word * 65281 + 8_388_608) >> 24) as u8
                }));
            }
            Some((matrix, curves))
        })
        .as_ref()
}

impl Shaper {
    /// Tables that reproduce `transform` (`source` to sRGB, relative
    /// colorimetric), or `None` when the transform is something else or
    /// neither the kernel nor a skipped conversion could use them.
    pub(super) fn matching(
        source: &Profile,
        target: &Profile,
        transform: &Transform<u8, u8>,
        channels: usize,
    ) -> Option<Self> {
        let (inverse, curves) = target_tables(target)?;
        let input = colorants(source)?.map(|row| row.map(|v| v * (1. / XYZ_SCALE)));
        let matrix: Matrix = std::array::from_fn(|i| {
            std::array::from_fn(|j| (0..3).map(|k| inverse[i][k] * input[k][j]).sum())
        });
        let mut rows = vec![0; 3 * SHAPER_ROWS];
        for (channel, tag) in TRC.into_iter().enumerate() {
            let Tag::ToneCurve(curve) = source.read_tag(tag) else {
                return None;
            };
            for value in 0..256 {
                let level = f64::from(curve.eval((value as f64 / 255.) as f32));
                if !(-8. ..8.).contains(&level) {
                    return None;
                }
                for (row, column) in matrix.iter().enumerate() {
                    let rounding = if channel == 0 { 0x2000 } else { 0 };
                    rows[channel * SHAPER_ROWS + value * 4 + row] = fixed14(column[channel])
                        .checked_mul(fixed14(level))?
                        .checked_add(rounding)?;
                }
            }
        }
        let mut shaper = Self {
            rows,
            curves,
            identity: false,
        };
        shaper.identity = shaper.leaves_every_color_unchanged();
        if !shaper.identity && !crate::kernels::available() {
            return None;
        }
        shaper.agrees_with(transform, channels).then_some(shaper)
    }

    fn pixel(&self, rgb: [u8; 3]) -> [u8; 3] {
        std::array::from_fn(|row| {
            let sum = (0..3).fold(0_i32, |sum, channel| {
                let at = channel * SHAPER_ROWS + usize::from(rgb[channel]) * 4 + row;
                sum.wrapping_add(self.rows[at])
            });
            self.curves[row * SHAPER_CURVE + (sum >> 14).clamp(0, 16384) as usize]
        })
    }

    /// Proves the conversion does nothing, for all 16.7 million colours. The
    /// sum behind an output channel ranges between the smallest and largest
    /// contributions of the other two channels, and output curves rise. If
    /// both ends of that range give the input value back, so does everything
    /// between them.
    fn leaves_every_color_unchanged(&self) -> bool {
        (0..3).all(|row| {
            let curve = &self.curves[row * SHAPER_CURVE..(row + 1) * SHAPER_CURVE];
            let entry = |channel: usize, value: usize| {
                i64::from(self.rows[channel * SHAPER_ROWS + value * 4 + row])
            };
            let (mut low, mut high) = (0, 0);
            for channel in (0..3).filter(|&channel| channel != row) {
                low += (0..256).map(|v| entry(channel, v)).min().unwrap();
                high += (0..256).map(|v| entry(channel, v)).max().unwrap();
            }
            curve.is_sorted()
                && (0..256).all(|value| {
                    [low, high].into_iter().all(|other| {
                        let level = (entry(row, value) + other) >> 14;
                        usize::from(curve[level.clamp(0, 16384) as usize]) == value
                    })
                })
        })
    }

    /// Compares 17 levels per channel, plus every grey, with LittleCMS.
    fn agrees_with(&self, transform: &Transform<u8, u8>, channels: usize) -> bool {
        const LEVELS: usize = 17;
        let level = |i: usize| (i * 255 / (LEVELS - 1)) as u8;
        let grid = (0..LEVELS * LEVELS * LEVELS).map(|i| {
            [
                level(i / (LEVELS * LEVELS)),
                level(i / LEVELS % LEVELS),
                level(i % LEVELS),
            ]
        });
        let colors: Vec<[u8; 3]> = grid.chain((0..=255).map(|v| [v; 3])).collect();
        let mut pixels = Vec::with_capacity(colors.len() * channels);
        for color in &colors {
            pixels.extend_from_slice(color);
            pixels.extend(std::iter::repeat_n(255, channels - 3));
        }
        transform.transform_in_place(&mut pixels);
        colors
            .iter()
            .zip(pixels.chunks_exact(channels))
            .all(|(&color, converted)| converted[..3] == self.pixel(color))
    }

    /// `other` converts a block with LittleCMS if the kernel cannot.
    pub(super) fn convert(
        &self,
        pixels: &mut [u8],
        channels: usize,
        other: impl Fn(&[u8], &mut [u8]),
    ) {
        if self.identity {
            return;
        }
        let mut input = vec![0; (BLOCK * channels).min(pixels.len())];
        for block in pixels.chunks_mut(BLOCK * channels) {
            let input = &mut input[..block.len()];
            input.copy_from_slice(block);
            if !matrix_shaper(input, channels, &self.rows, self.curves, block) {
                other(input, block);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcms2::{CIExyY, CIExyYTRIPLE, Flags, Intent, PixelFormat};

    fn profile(primaries: [(f64, f64); 3], gamma: f64) -> Vec<u8> {
        let curve = ToneCurve::new(gamma);
        let at = |(x, y)| CIExyY { x, y, Y: 1. };
        let [red, green, blue] = primaries.map(at);
        let primaries = CIExyYTRIPLE {
            Red: red,
            Green: green,
            Blue: blue,
        };
        Profile::new_rgb(&at((0.3127, 0.3290)), &primaries, &[&curve; 3])
            .unwrap()
            .icc()
            .unwrap()
    }

    fn setup(icc: &[u8]) -> (Transform<u8, u8>, Option<Shaper>) {
        let source = Profile::new_icc(icc).unwrap();
        let target = Profile::new_srgb();
        let transform = Transform::new_flags(
            &source,
            PixelFormat::RGB_8,
            &target,
            PixelFormat::RGB_8,
            Intent::RelativeColorimetric,
            Flags::default(),
        )
        .unwrap();
        let shaper = Shaper::matching(&source, &target, &transform, 3);
        (transform, shaper)
    }

    fn every_color() -> Vec<u8> {
        (0..1u32 << 24)
            .flat_map(|i| [(i >> 16) as u8, (i >> 8) as u8, i as u8])
            .collect()
    }

    #[test]
    fn srgb_photos_skip_conversion_because_no_color_would_change() {
        let (transform, shaper) = setup(&Profile::new_srgb().icc().unwrap());
        assert!(shaper.expect("sRGB is a matrix profile").identity);
        let colors = every_color();
        let mut converted = colors.clone();
        transform.transform_in_place(&mut converted);
        assert!(converted == colors, "LittleCMS changes no sRGB color");
    }

    #[test]
    fn every_color_matches_littlecms_for_wide_gamut_profiles() {
        let colors = every_color();
        for (primaries, gamma) in [
            ([(0.64, 0.33), (0.21, 0.71), (0.15, 0.06)], 2.19921875),
            ([(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)], 2.2),
            ([(0.7347, 0.2653), (0.1596, 0.8404), (0.0366, 0.0001)], 1.8),
        ] {
            let (transform, shaper) = setup(&profile(primaries, gamma));
            let Some(shaper) = shaper else {
                assert!(!crate::kernels::available());
                continue;
            };
            assert!(!shaper.identity);
            let mut expected = colors.clone();
            transform.transform_in_place(&mut expected);
            let mut actual = colors.clone();
            shaper.convert(&mut actual, 3, |i, o| transform.transform_pixels(i, o));
            assert!(actual == expected, "gamma {gamma}");
        }
    }
}
