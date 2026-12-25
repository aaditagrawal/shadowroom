//! Resizing, colour conversion, overlays and the histogram (`kernels/pixels/`).
use super::{Kernel, available, blood};

#[cfg(test)]
pub(crate) use super::in_rust;

blood! {
    fn sr_resize_u8(src: *const u8, src_len: usize, source_width: u32, source_height: u32, channels: u32, width: u32, height: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_matrix_shaper(src: *const u8, src_len: usize, channels: u32, rows: *const i32, rows_len: usize, curves: *const u8, curves_len: usize, out: *mut u8, out_len: usize) -> i32;
    fn sr_gray_table(src: *const u8, src_len: usize, channels: u32, table: *const u32, table_len: usize, out: *mut u8, out_len: usize) -> i32;
    fn sr_peaking(src: *const u8, src_len: usize, width: u32, height: u32, ink: u32, threshold: i32, out: *mut u8, out_len: usize) -> i32;
    fn sr_clipping(src: *const u8, src_len: usize, width: u32, period: u32, shadow: u32, highlight: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_display(src: *const u8, src_len: usize, width: u32, height: u32, ink: u32, threshold: i32, period: u32, shadow: u32, highlight: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_shrink_display(src: *const u8, src_len: usize, width: u32, height: u32, target_width: u32, target_height: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_finish_preview(src: *const u8, src_len: usize, width: u32, height: u32, channels: u32, rgba: *mut u8, rgba_len: usize, small: *mut u8, small_len: usize, counts: *mut u32, counts_len: usize) -> i32;
    fn sr_resize_alpha_u8(src: *const u8, src_len: usize, source_width: u32, source_height: u32, channels: u32, width: u32, height: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_resize_alpha_u16(src: *const u16, src_len: usize, source_width: u32, source_height: u32, channels: u32, width: u32, height: u32, out: *mut u16, out_len: usize) -> i32;
    fn sr_resize_alpha_f32(src: *const f32, src_len: usize, source_width: u32, source_height: u32, width: u32, height: u32, out: *mut f32, out_len: usize) -> i32;
    fn sr_mirror(px: *mut u8, px_len: usize, width: u32, height: u32, channels: u32, orientation: u32) -> i32;
    fn sr_turn(src: *const u8, src_len: usize, width: u32, height: u32, channels: u32, orientation: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_histogram(src: *const u8, src_len: usize, width: u32, height: u32, channels: u32, counts: *mut u32, counts_len: usize) -> i32;
}

/// Triangle resize of tightly packed opaque bytes, 1, 3 or 4 channels.
pub(crate) fn resize_u8(
    pixels: &[u8],
    source: (u32, u32),
    channels: usize,
    target: (u32, u32),
) -> Option<Vec<u8>> {
    static KERNEL: Kernel = Kernel::new("sr_resize_u8");
    if !available() {
        return None;
    }
    let mut out = vec![0; target.0 as usize * target.1 as usize * channels];
    // SAFETY: both pointers cover the lengths passed with them, `out` is
    // exclusively ours, and the kernel checks the lengths against the sizes.
    KERNEL.run(|| unsafe {
        sr_resize_u8(
            pixels.as_ptr(),
            pixels.len(),
            source.0,
            source.1,
            channels as u32,
            target.0,
            target.1,
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    Some(out)
}

/// Triangle resize of straight-alpha pixels: grey and alpha, or RGBA.
macro_rules! resize_alpha {
    ($name:ident, $sample:ty, $export:ident $(, $channels:ident)?) => {
        pub(crate) fn $name(
            pixels: &[$sample],
            source: (u32, u32),
            $($channels: usize,)?
            target: (u32, u32),
        ) -> Option<Vec<$sample>> {
            static KERNEL: Kernel = Kernel::new(stringify!($export));
            if !available() {
                return None;
            }
            let channels = resize_alpha!(@channels $($channels)?);
            let mut out =
                vec![<$sample>::default(); target.0 as usize * target.1 as usize * channels];
            // SAFETY: as for `resize_u8`.
            let code = KERNEL.run(|| unsafe {
                $export(
                    pixels.as_ptr(),
                    pixels.len(),
                    source.0,
                    source.1,
                    $($channels as u32,)?
                    target.0,
                    target.1,
                    out.as_mut_ptr(),
                    out.len(),
                )
            })?;
            (code == 1).then_some(out)
        }
    };
    (@channels) => { 4 };
    (@channels $channels:ident) => { $channels };
}
resize_alpha!(resize_alpha_u8, u8, sr_resize_alpha_u8, channels);
resize_alpha!(resize_alpha_u16, u16, sr_resize_alpha_u16, channels);
// `None` also when a sample is not finite.
resize_alpha!(resize_alpha_f32, f32, sr_resize_alpha_f32);

/// Words per input table and bytes per output curve for [`matrix_shaper`].
#[cfg_attr(not(feature = "native-color"), allow(dead_code))]
pub(crate) const SHAPER_ROWS: usize = 1024;
#[cfg_attr(not(feature = "native-color"), allow(dead_code))]
pub(crate) const SHAPER_CURVE: usize = 16385;

/// Converts RGB or RGBA bytes from `src` into `out`; see `kernels/pixels/color.blood`.
#[cfg_attr(not(feature = "native-color"), allow(dead_code))]
pub(crate) fn matrix_shaper(
    src: &[u8],
    channels: usize,
    rows: &[i32],
    curves: &[u8],
    out: &mut [u8],
) -> bool {
    static KERNEL: Kernel = Kernel::new("sr_matrix_shaper");
    // SAFETY: each pointer covers its length; `out` is a separate exclusive
    // borrow, so it overlaps none of the inputs.
    KERNEL
        .run(|| unsafe {
            sr_matrix_shaper(
                src.as_ptr(),
                src.len(),
                channels as u32,
                rows.as_ptr(),
                rows.len(),
                curves.as_ptr(),
                curves.len(),
                out.as_mut_ptr(),
                out.len(),
            )
        })
        .is_some()
}

/// Grey bytes to RGB, or grey and alpha to RGBA, through 256 little-endian RGB
/// words.
#[cfg_attr(not(feature = "native-color"), allow(dead_code))]
pub(crate) fn gray_table(src: &[u8], channels: usize, table: &[u32; 256], out: &mut [u8]) -> bool {
    static KERNEL: Kernel = Kernel::new("sr_gray_table");
    // SAFETY: as for `matrix_shaper`.
    KERNEL
        .run(|| unsafe {
            sr_gray_table(
                src.as_ptr(),
                src.len(),
                channels as u32,
                table.as_ptr(),
                table.len(),
                out.as_mut_ptr(),
                out.len(),
            )
        })
        .is_some()
}

/// Focus peaking. `ink` is BGR with a zero top byte. Painting is idempotent,
/// so a caller can repeat the whole pass after `false`.
pub(crate) fn peaking(
    rgba: &[u8],
    bgra: &mut [u8],
    size: (u32, u32),
    ink: u32,
    threshold: i16,
) -> bool {
    static KERNEL: Kernel = Kernel::new("sr_peaking");
    // SAFETY: as for `matrix_shaper`.
    KERNEL
        .run(|| unsafe {
            sr_peaking(
                rgba.as_ptr(),
                rgba.len(),
                size.0,
                size.1,
                ink,
                threshold.into(),
                bgra.as_mut_ptr(),
                bgra.len(),
            )
        })
        .is_some()
}

/// Clipping overlay with BGR inks. Repeatable after `false`, like [`peaking`].
pub(crate) fn clipping(
    rgba: &[u8],
    bgra: &mut [u8],
    width: u32,
    period: u32,
    shadow: u32,
    highlight: u32,
) -> bool {
    static KERNEL: Kernel = Kernel::new("sr_clipping");
    // SAFETY: as for `matrix_shaper`.
    KERNEL
        .run(|| unsafe {
            sr_clipping(
                rgba.as_ptr(),
                rgba.len(),
                width,
                period,
                shadow,
                highlight,
                bgra.as_mut_ptr(),
                bgra.len(),
            )
        })
        .is_some()
}

/// A BGRA copy of RGBA pixels with both overlays painted: `peaking` is an ink
/// and a threshold, `clipping` a stripe period and the shadow and highlight
/// inks, as for the functions above.
pub(crate) fn display(
    rgba: &[u8],
    size: (u32, u32),
    peaking: Option<(u32, i16)>,
    clipping: Option<(u32, u32, u32)>,
) -> Option<Vec<u8>> {
    static KERNEL: Kernel = Kernel::new("sr_display");
    if !available() {
        return None;
    }
    let (ink, threshold) = peaking.unwrap_or_default();
    let (period, shadow, highlight) = clipping.unwrap_or_default();
    let mut out = vec![0; rgba.len()];
    // SAFETY: as for `matrix_shaper`.
    KERNEL.run(|| unsafe {
        sr_display(
            rgba.as_ptr(),
            rgba.len(),
            size.0,
            size.1,
            ink,
            threshold.into(),
            period,
            shadow,
            highlight,
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    Some(out)
}

/// A smaller BGRA copy of RGBA pixels, averaged in blocks.
pub(crate) fn shrink_display(rgba: &[u8], size: (u32, u32), target: (u32, u32)) -> Option<Vec<u8>> {
    static KERNEL: Kernel = Kernel::new("sr_shrink_display");
    if !available() {
        return None;
    }
    let mut out = vec![0; target.0 as usize * target.1 as usize * 4];
    // SAFETY: as for `matrix_shaper`.
    let code = KERNEL.run(|| unsafe {
        sr_shrink_display(
            rgba.as_ptr(),
            rgba.len(),
            size.0,
            size.1,
            target.0,
            target.1,
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    (code == 1).then_some(out)
}

/// 4 x 256 bins, then samples and the clip counts' samples, shadows, channel
/// and blown totals.
pub(crate) const HISTOGRAM_COUNTS: usize = 1029;

pub(crate) fn histogram(
    pixels: &[u8],
    size: (u32, u32),
    channels: usize,
) -> Option<[u32; HISTOGRAM_COUNTS]> {
    static KERNEL: Kernel = Kernel::new("sr_histogram");
    let mut counts = [0; HISTOGRAM_COUNTS];
    // SAFETY: as for `matrix_shaper`.
    KERNEL.run(|| unsafe {
        sr_histogram(
            pixels.as_ptr(),
            pixels.len(),
            size.0,
            size.1,
            channels as u32,
            counts.as_mut_ptr(),
            counts.len(),
        )
    })?;
    Some(counts)
}

/// What [`finish_preview`] reads off an image in one pass.
pub(crate) struct Finished {
    /// The image as opaque RGBA, or `None` when the input already is.
    pub(crate) rgba: Option<Vec<u8>>,
    /// The image at 9 x 8, with its own channels, as [`resize_u8`] gives.
    pub(crate) small: Vec<u8>,
    /// As [`histogram`] gives.
    pub(crate) counts: [u32; HISTOGRAM_COUNTS],
}

/// RGBA copy, difference-hash miniature and histogram of 1, 3 or 4 channel
/// bytes. `None` also for RGBA images with transparency.
pub(crate) fn finish_preview(pixels: &[u8], size: (u32, u32), channels: usize) -> Option<Finished> {
    static KERNEL: Kernel = Kernel::new("sr_finish_preview");
    if !available() || size.0 == 0 || size.1 == 0 {
        return None;
    }
    let expanded = if channels == 4 {
        0
    } else {
        size.0 as usize * size.1 as usize * 4
    };
    let mut rgba = vec![0; expanded];
    let mut small = vec![0; 9 * 8 * channels];
    let mut counts = [0; HISTOGRAM_COUNTS];
    // SAFETY: as for `matrix_shaper`.
    let code = KERNEL.run(|| unsafe {
        sr_finish_preview(
            pixels.as_ptr(),
            pixels.len(),
            size.0,
            size.1,
            channels as u32,
            rgba.as_mut_ptr(),
            rgba.len(),
            small.as_mut_ptr(),
            small.len(),
            counts.as_mut_ptr(),
            counts.len(),
        )
    })?;
    (code == 1).then_some(Finished {
        rgba: (channels != 4).then_some(rgba),
        small,
        counts,
    })
}

/// EXIF orientations 5 to 8 of 1, 3 or 4 channel bytes. The result is as wide
/// as the input is high.
pub(crate) fn turn(
    pixels: &[u8],
    size: (u32, u32),
    channels: usize,
    orientation: u32,
) -> Option<Vec<u8>> {
    static KERNEL: Kernel = Kernel::new("sr_turn");
    if !available() || size.0 == 0 || size.1 == 0 || !(5..=8).contains(&orientation) {
        return None;
    }
    let mut out = vec![0; pixels.len()];
    // SAFETY: as for `matrix_shaper`.
    KERNEL.run(|| unsafe {
        sr_turn(
            pixels.as_ptr(),
            pixels.len(),
            size.0,
            size.1,
            channels as u32,
            orientation,
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    Some(out)
}

/// EXIF orientations 2 to 4 of 1, 3 or 4 channel bytes, in place. The kernel
/// checks its arguments before it writes; only a defect could stop it later.
pub(crate) fn mirror(
    pixels: &mut [u8],
    size: (u32, u32),
    channels: usize,
    orientation: u32,
) -> bool {
    static KERNEL: Kernel = Kernel::new("sr_mirror");
    if size.0 == 0 || size.1 == 0 || !(2..=4).contains(&orientation) {
        return false;
    }
    // SAFETY: the pointer covers the length passed with it and is exclusive.
    KERNEL
        .run(|| unsafe {
            sr_mirror(
                pixels.as_mut_ptr(),
                pixels.len(),
                size.0,
                size.1,
                channels as u32,
                orientation,
            )
        })
        .is_some()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::media::{Histogram, apply_orientation, finish_pixels, resize_triangle};
    use crate::peaking::{
        PeakingColor, PeakingSensitivity, PeakingStyle, display_copy, shrunk_display_copy,
    };
    use image::{DynamicImage, GrayAlphaImage, GrayImage, ImageBuffer, RgbImage, RgbaImage};
    use rand::{Rng, SeedableRng, rngs::StdRng};

    /// Samples in one of several styles: noise, extremes, flat with rare
    /// steps, or a slow ramp.
    pub(in crate::kernels) fn samples(rng: &mut StdRng, len: usize) -> Vec<u8> {
        let style = rng.random_range(0..4);
        let mut value: u8 = rng.random();
        (0..len)
            .map(|_| {
                value = match style {
                    0 => rng.random(),
                    1 => [0, 1, 127, 128, 254, 255][rng.random_range(0..6)],
                    2 if rng.random_ratio(1, 9) => rng.random(),
                    2 => value,
                    _ => value.wrapping_add(rng.random_range(0..5)).wrapping_sub(2),
                };
                value
            })
            .collect()
    }

    /// Replaces each last channel with coverage: none, full or in between.
    fn cover(rng: &mut StdRng, pixels: &mut [u8], channels: usize) {
        for pixel in pixels.chunks_exact_mut(channels) {
            pixel[channels - 1] = match rng.random_range(0..4) {
                0 => 0,
                1 => rng.random(),
                _ => 255,
            };
        }
    }

    pub(in crate::kernels) fn rgba(rng: &mut StdRng, pixels: usize, opaque: bool) -> Vec<u8> {
        let mut bytes = samples(rng, pixels * 4);
        if opaque {
            bytes.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);
        } else {
            cover(rng, &mut bytes, 4);
        }
        bytes
    }

    fn image(rng: &mut StdRng, w: u32, h: u32, channels: usize) -> DynamicImage {
        let n = w as usize * h as usize;
        match channels {
            1 => GrayImage::from_raw(w, h, samples(rng, n)).unwrap().into(),
            3 => RgbImage::from_raw(w, h, samples(rng, n * 3))
                .unwrap()
                .into(),
            _ => {
                let opaque = rng.random_ratio(3, 4);
                RgbaImage::from_raw(w, h, rgba(rng, n, opaque))
                    .unwrap()
                    .into()
            }
        }
    }

    fn assert_same(actual: &DynamicImage, expected: &DynamicImage, what: &str) {
        assert_eq!(actual.color(), expected.color(), "{what}");
        assert_eq!(
            (actual.width(), actual.height()),
            (expected.width(), expected.height()),
            "{what}"
        );
        assert!(actual.as_bytes() == expected.as_bytes(), "{what}");
    }

    fn assert_same_histogram(actual: &Histogram, expected: &Histogram, what: &str) {
        for (a, b) in [
            (&actual.red, &expected.red),
            (&actual.green, &expected.green),
            (&actual.blue, &expected.blue),
            (&actual.luminance, &expected.luminance),
        ] {
            assert_eq!(a, b, "{what}");
        }
        assert_eq!(actual.samples, expected.samples, "{what}");
        assert_eq!(actual.clip, expected.clip, "{what}");
    }

    #[test]
    fn orientations_match_rust_at_every_small_size() {
        if !available() {
            return;
        }
        let mut rng = StdRng::seed_from_u64(1);
        // Every remainder of the four-wide copies, and both sides of the 32-wide tiles.
        let sides = (1..=9).chain([31, 32, 33, 63, 64, 65, 97]);
        for (w, h) in sides
            .clone()
            .flat_map(|w| sides.clone().map(move |h| (w, h)))
        {
            for channels in [1, 3, 4] {
                let image = image(&mut rng, w, h, channels);
                for orientation in 0..=9 {
                    let actual = apply_orientation(image.clone(), orientation);
                    let expected = in_rust(|| apply_orientation(image.clone(), orientation));
                    let what = format!("{w}x{h}x{channels} orientation {orientation}");
                    assert_same(&actual, &expected, &what);
                }
            }
        }
    }

    #[test]
    fn finished_previews_match_the_separate_rust_steps() {
        if !available() {
            return;
        }
        let mut rng = StdRng::seed_from_u64(2);
        let mut sizes: Vec<(u32, u32)> = (0..60)
            .map(|_| (rng.random_range(1..90), rng.random_range(1..90)))
            .collect();
        // Around the histogram's sampling steps and the preview edges.
        sizes.extend([(384, 256), (256, 384), (361, 181), (512, 512), (513, 511)]);
        sizes.extend([(1023, 700), (2560, 3), (3, 2560), (5000, 1), (1, 5000)]);
        for (w, h) in sizes {
            for channels in [1, 3, 4] {
                let image = image(&mut rng, w, h, channels);
                let what = format!("{w}x{h}x{channels}");
                let (hash, histogram, pixels) = finish_pixels(image.clone());
                let (expected_hash, expected_histogram, expected_pixels) =
                    in_rust(|| finish_pixels(image.clone()));
                assert_eq!(hash, expected_hash, "{what}");
                assert_same_histogram(&histogram, &expected_histogram, &what);
                assert!(pixels == expected_pixels, "{what}");
                assert_same_histogram(&crate::media::histogram(&image), &expected_histogram, &what);
            }
        }
    }

    #[test]
    fn transparent_resizes_match_rust_bit_for_bit() {
        if !available() {
            return;
        }
        let mut rng = StdRng::seed_from_u64(3);
        for round in 0..200 {
            let side = |rng: &mut StdRng| match rng.random_range(0..4) {
                0 => rng.random_range(1..6),
                1 => rng.random_range(100..300),
                _ => rng.random_range(1..70),
            };
            let (w, h, width, height) = (
                side(&mut rng),
                side(&mut rng),
                side(&mut rng),
                side(&mut rng),
            );
            let n = w as usize * h as usize;
            let mut pairs = samples(&mut rng, n * 2);
            cover(&mut rng, &mut pairs, 2);
            let colors = rgba(&mut rng, n, false);
            // Bytes spread over the wider ranges, low bits included.
            let wide = |bytes: &[u8], rng: &mut StdRng| -> Vec<u16> {
                let low = |byte: u8, rng: &mut StdRng| match byte {
                    0 | 255 => byte,
                    _ => rng.random(),
                };
                bytes
                    .iter()
                    .map(|&byte| u16::from_be_bytes([byte, low(byte, rng)]))
                    .collect()
            };
            let mut floats: Vec<f32> = colors
                .iter()
                .map(|&byte| (f32::from(byte) + rng.random_range(-0.4..0.4)) / 255.)
                .collect();
            if round % 3 == 0 {
                for _ in 0..4 {
                    let at = rng.random_range(0..floats.len());
                    floats[at] = [
                        -0.,
                        -3.5,
                        7.25,
                        1e-42,
                        1e13,
                        f32::MAX,
                        f32::INFINITY,
                        f32::NEG_INFINITY,
                        f32::NAN,
                    ][rng.random_range(0..9)];
                }
            }
            let images: [DynamicImage; 5] = [
                GrayAlphaImage::from_raw(w, h, pairs.clone())
                    .unwrap()
                    .into(),
                RgbaImage::from_raw(w, h, colors.clone()).unwrap().into(),
                DynamicImage::ImageLumaA16(
                    ImageBuffer::from_raw(w, h, wide(&pairs, &mut rng)).unwrap(),
                ),
                DynamicImage::ImageRgba16(
                    ImageBuffer::from_raw(w, h, wide(&colors, &mut rng)).unwrap(),
                ),
                DynamicImage::ImageRgba32F(ImageBuffer::from_raw(w, h, floats).unwrap()),
            ];
            for image in &images {
                assert_same(
                    &resize_triangle(image, width, height),
                    &in_rust(|| resize_triangle(image, width, height)),
                    &format!("{w}x{h} to {width}x{height} {:?}", image.color()),
                );
            }
        }
    }

    #[test]
    fn display_copies_match_rust_with_every_overlay() {
        if !available() {
            return;
        }
        let mut rng = StdRng::seed_from_u64(4);
        for round in 0..200 {
            let w = if round < 70 {
                round + 1
            } else {
                rng.random_range(1..400)
            };
            let h = rng.random_range(1..24);
            let pixels = rgba(&mut rng, (w * h) as usize, round % 2 == 0);
            let style = PeakingStyle {
                color: PeakingColor::ALL[rng.random_range(0..PeakingColor::ALL.len())],
                sensitivity: PeakingSensitivity::ALL
                    [rng.random_range(0..PeakingSensitivity::ALL.len())],
            };
            let period = [0, 4, 5, 13, 16, 64, 511][rng.random_range(0..7)];
            for (peaking, stripes) in [
                (None, None),
                (Some(style), None),
                (None, Some(period)),
                (Some(style), Some(period)),
            ] {
                let copy = || display_copy(&pixels, w, h, peaking, stripes);
                assert!(copy() == in_rust(copy), "{w}x{h} {peaking:?} {stripes:?}");
            }
        }
    }

    #[test]
    fn shrunken_display_copies_match_the_image_crates_thumbnails() {
        if !available() {
            return;
        }
        let mut rng = StdRng::seed_from_u64(5);
        for round in 0..200 {
            let (w, h) = if round % 50 == 0 {
                (rng.random_range(400..900), rng.random_range(400..900))
            } else {
                (rng.random_range(2..160), rng.random_range(2..160))
            };
            let target = (rng.random_range(1..w), rng.random_range(1..h));
            let pixels = rgba(&mut rng, (w * h) as usize, round % 2 == 0);
            let source = RgbaImage::from_raw(w, h, pixels.clone()).unwrap();
            let mut expected = image::imageops::thumbnail(&source, target.0, target.1).into_raw();
            expected.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            let actual = shrunk_display_copy(&pixels, (w, h), target);
            assert!(actual == Some(expected), "{w}x{h} to {target:?}");
        }
    }

    #[test]
    #[cfg(blood_kernels)]
    fn wrong_lengths_and_sizes_are_refused() {
        if !available() {
            return;
        }
        let pixels = [7u8; 64];
        let mut out = [0u8; 64];
        let mut counts = [0u32; HISTOGRAM_COUNTS];
        let mut small = [0u8; 9 * 8 * 4];
        let huge = [u32::MAX, 1 << 31, 65536, 0, 5];
        for (w, h) in huge.into_iter().flat_map(|w| huge.map(|h| (w, h))) {
            for channels in [0, 1, 2, 3, 4, 5, u32::MAX] {
                let (src, len) = (pixels.as_ptr(), pixels.len());
                // SAFETY: every pointer covers its length.
                let codes = unsafe {
                    [
                        sr_turn(src, len, w, h, channels, 6, out.as_mut_ptr(), out.len()),
                        sr_mirror(out.as_mut_ptr(), out.len(), w, h, channels, 2),
                        sr_histogram(src, len, w, h, channels, counts.as_mut_ptr(), counts.len()),
                        sr_finish_preview(
                            src,
                            len,
                            w,
                            h,
                            channels,
                            out.as_mut_ptr(),
                            out.len(),
                            small.as_mut_ptr(),
                            small.len(),
                            counts.as_mut_ptr(),
                            counts.len(),
                        ),
                        sr_resize_alpha_u8(
                            src,
                            len,
                            w,
                            h,
                            channels,
                            w,
                            h,
                            out.as_mut_ptr(),
                            out.len(),
                        ),
                        sr_display(src, len, w, h, 1, 1, 4, 1, 1, out.as_mut_ptr(), out.len()),
                        sr_shrink_display(src, len, w, h, 1, 1, out.as_mut_ptr(), 4),
                    ]
                };
                assert_eq!(codes, [0; 7], "{w}x{h}x{channels}");
            }
        }
    }
}
