//! LittleCMS's float conversion of integer samples to display bytes, as tables a kernel can use.
//!
//! LittleCMS runs every pixel through a curve per channel, a matrix and sRGB's inverse curve,
//! with a power function in each curve. An integer sample has few values, so the first curve
//! becomes a table, and the last one becomes the list of values where the display byte changes.
//! A profile can hold lookup tables that LittleCMS prefers to its curves, so the tables are only
//! used when they give the same floats as LittleCMS for a grid of colors.
use super::{Sample, byte};
use lcms2::{Intent, PixelFormat, Profile, Tag, TagSignature, ToneCurve, Transform};
use std::sync::OnceLock;

type Matrix = [[f64; 3]; 3];
const TRC: [TagSignature; 3] = [
    TagSignature::RedTRCTag,
    TagSignature::GreenTRCTag,
    TagSignature::BlueTRCTag,
];
/// MAX_ENCODEABLE_XYZ in LittleCMS.
const XYZ_SCALE: f64 = 1. + 32767. / 32768.;
/// Making the tables takes as long as converting this many pixels.
const WORTHWHILE_PIXELS: usize = 200_000;

/// One of the two forms that `kernels/codecs/tiff.blood` accepts.
#[derive(Default)]
pub(super) struct Tables {
    pub codes: Vec<u8>,
    pub levels: Vec<f64>,
    pub matrix: Vec<f64>,
    pub steps: &'static [f64],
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
fn inverse(a: &Matrix) -> Matrix {
    let c0 = a[1][1] * a[2][2] - a[1][2] * a[2][1];
    let c1 = -a[1][0] * a[2][2] + a[1][2] * a[2][0];
    let c2 = a[1][0] * a[2][1] - a[1][1] * a[2][0];
    let det = a[0][0] * c0 + a[0][1] * c1 + a[0][2] * c2;
    [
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
    ]
}

/// sRGB, the only target: its inverse curve, and the linear value where each byte starts.
struct Target {
    inverse: Matrix,
    curve: ToneCurve,
}

impl Target {
    fn new() -> Option<Self> {
        let srgb = Profile::new_srgb();
        let Tag::ToneCurve(curve) = srgb.read_tag(TagSignature::RedTRCTag) else {
            return None;
        };
        Some(Self {
            inverse: inverse(&colorants(&srgb)?).map(|row| row.map(|v| v * XYZ_SCALE)),
            curve: curve.reversed(),
        })
    }

    fn encode(&self, linear: f64) -> f32 {
        self.curve.eval(linear as f32)
    }

    fn steps(&self) -> &'static [f64] {
        static STEPS: OnceLock<Vec<f64>> = OnceLock::new();
        STEPS.get_or_init(|| super::byte_steps(|linear| byte(self.encode(linear))))
    }
}

fn convert<T: Sample, const N: usize>(
    profile: &Profile,
    format: PixelFormat,
    colors: &[[T; N]],
) -> Option<Vec<[f32; 3]>>
where
    [T; N]: lcms2::Pod,
{
    let transform = Transform::<[T; N], [f32; 3]>::new(
        profile,
        format,
        &Profile::new_srgb(),
        PixelFormat::RGB_FLT,
        Intent::RelativeColorimetric,
    )
    .ok()?;
    let mut converted = vec![[0.0; 3]; colors.len()];
    transform.transform_pixels(colors, &mut converted);
    converted
        .as_flattened()
        .iter()
        .all(|v| v.is_finite())
        .then_some(converted)
}

/// Display bytes for each sample value, one table an output channel.
fn codes(ramp: &[[f32; 3]]) -> Vec<u8> {
    (0..3)
        .flat_map(|channel| ramp.iter().map(move |color| byte(color[channel])))
        .collect()
}

fn same(a: [f32; 3], b: [f32; 3]) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

impl Tables {
    /// Tables for `pixels` gray or RGB pixels of `T`, or `None` if LittleCMS should convert them.
    pub(super) fn matching<T: Sample>(profile: &Profile, gray: bool, pixels: usize) -> Option<Self>
    where
        [T; 1]: lcms2::Pod,
        [T; 3]: lcms2::Pod,
    {
        if T::FLOAT || pixels < WORTHWHILE_PIXELS || !crate::kernels::available() {
            return None;
        }
        let most = if size_of::<T>() == 1 { 255 } else { 65535 };
        let sample = |value: usize| T::from_unit(value as f32 / most as f32);
        if gray {
            let ramp: Vec<_> = (0..=most).map(|value| [sample(value)]).collect();
            return Some(Self {
                codes: codes(&convert(profile, T::GRAY, &ramp)?),
                ..Self::default()
            });
        }
        // 17 levels a channel, then scattered colors.
        let mut colors: Vec<[usize; 3]> = (0..17 * 17 * 17)
            .map(|i| [i / 289, i / 17 % 17, i % 17].map(|level| level * most / 16))
            .collect();
        colors.extend((0..2048usize).map(|i| {
            [0x9e37_79b1, 0x85eb_ca77, 0xc2b2_ae3d]
                .map(|odd: usize| (i.wrapping_mul(odd) >> 7) % (most + 1))
        }));
        let grid: Vec<_> = colors.iter().map(|color| color.map(sample)).collect();
        let expected = convert(profile, T::RGB, &grid)?;
        let pairs = || colors.iter().zip(&expected);
        if let Some(tables) = Self::from_matrix::<T>(profile, most, pairs) {
            return Some(tables);
        }
        // LittleCMS drops the matrix between equal primaries. Then channels are independent.
        let ramp: Vec<_> = (0..=most).map(|value| [sample(value); 3]).collect();
        let ramp = convert(profile, T::RGB, &ramp)?;
        pairs()
            .all(|(color, &expected)| same(std::array::from_fn(|c| ramp[color[c]][c]), expected))
            .then(|| Self {
                codes: codes(&ramp),
                ..Self::default()
            })
    }

    fn from_matrix<'a, T: Sample>(
        profile: &Profile,
        most: usize,
        pairs: impl Fn() -> std::iter::Zip<
            std::slice::Iter<'a, [usize; 3]>,
            std::slice::Iter<'a, [f32; 3]>,
        >,
    ) -> Option<Self> {
        let target = Target::new()?;
        let input = colorants(profile)?.map(|row| row.map(|v| v * (1. / XYZ_SCALE)));
        let matrix: Matrix = std::array::from_fn(|i| {
            std::array::from_fn(|j| (0..3).map(|k| target.inverse[i][k] * input[k][j]).sum())
        });
        let curves = TRC.map(|tag| match profile.read_tag(tag) {
            Tag::ToneCurve(curve) => Some(curve),
            _ => None,
        });
        let [Some(red), Some(green), Some(blue)] = curves else {
            return None;
        };
        let level = |curve: &lcms2::ToneCurveRef, value: usize| {
            f64::from(curve.eval(T::from_unit(value as f32 / most as f32).unit()))
        };
        // Reject other profiles before evaluating whole curves.
        let agree = pairs().all(|(color, &expected)| {
            let linear = [
                level(red, color[0]),
                level(green, color[1]),
                level(blue, color[2]),
            ];
            let output = matrix.map(|row| {
                target.encode(row[0] * linear[0] + row[1] * linear[1] + row[2] * linear[2])
            });
            same(output, expected)
        });
        if !agree {
            return None;
        }
        let mut levels = Vec::with_capacity((most + 1) * 3);
        for curve in [red, green, blue] {
            levels.extend((0..=most).map(|value| level(curve, value)));
        }
        // Finite levels of ordinary size cannot sum to anything else.
        if levels.iter().any(|v| v.is_nan() || v.abs() > 1e6) {
            return None;
        }
        // Most profiles repeat one curve. One table then stays in the processor's cache.
        let (first, others) = levels.split_at(most + 1);
        if others.chunks_exact(most + 1).all(|other| other == first) {
            levels.truncate(most + 1);
        }
        Some(Self {
            codes: Vec::new(),
            levels,
            matrix: matrix.as_flattened().to_vec(),
            steps: target.steps(),
        })
    }
}
