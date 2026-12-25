//! Pixel conversion and header parsing for TIFF, HEIF and JPEG XL (`kernels/codecs/`).
use super::{Kernel, blood};

blood! {
    fn sr_heif_rgba(plane: *const u8, plane_len: usize, stride: u64, width: u32, height: u32, bits: u32, levels: *const f64, levels_len: usize, matrix: *const f64, matrix_len: usize, steps: *const f64, steps_len: usize, out: *mut u8, out_len: usize) -> i32;
    fn sr_tiff_inspect(data: *const u8, data_len: usize, parts: *const u64, parts_len: usize, file_len: u64, want_profile: u32, facts: *mut u64, facts_len: usize) -> i32;
    fn sr_tiff_samples(data: *const u8, data_len: usize, out: *mut u8, out_len: usize) -> i32;
    fn sr_heif_inspect(data: *const u8, data_len: usize, padding: u32, facts: *mut u64, facts_len: usize) -> i32;
    fn sr_unit_rgba(samples: *const f32, samples_len: usize, channels: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_tiff_rgba(samples: *const u8, samples_len: usize, width: u32, height: u32, depth: u32, colors: u32, alpha: u32, planar: u32, orientation: u32, codes: *const u8, codes_len: usize, levels: *const f64, levels_len: usize, matrix: *const f64, matrix_len: usize, steps: *const f64, steps_len: usize, out: *mut u8, out_len: usize) -> i32;
}

/// The smallest value in 0..=1 that `code` maps to each number from 1 to `count`. `code` must
/// not fall as its argument rises, which holds for a transfer curve followed by rounding.
/// `guess` should land near the answer; it only decides how long the search takes.
pub(crate) fn steps(count: u32, guess: impl Fn(u32) -> f64, code: impl Fn(f64) -> u32) -> Vec<f64> {
    let one = 1f64.to_bits();
    (1..=count)
        .map(|target| {
            let reached = |bits: u64| code(f64::from_bits(bits)) >= target;
            // Positive floats sort like their bits. Widen around the guess, then halve.
            let start = guess(target).clamp(0.0, 1.0).to_bits();
            let (mut low, mut high, mut width) = (start, start, 1);
            while low > 0 && reached(low) {
                (high, low) = (low, low.saturating_sub(width));
                width *= 8;
            }
            while high < one && !reached(high) {
                (low, high) = (high, (high + width).min(one));
                width *= 8;
            }
            while high - low > 1 {
                let middle = low + (high - low) / 2;
                if reached(middle) {
                    high = middle;
                } else {
                    low = middle;
                }
            }
            f64::from_bits(high)
        })
        .collect()
}

/// Decoded rows of interleaved RGBA with padding between them.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct Rows<'a> {
    pub plane: &'a [u8],
    pub stride: usize,
    pub size: (u32, u32),
    pub bits: u32,
}

/// Packs and converts HEIF rows; see `kernels/codecs/heif.blood`. `Some(false)` means a sample
/// does not fit in `rows.bits`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn heif_rgba(
    rows: Rows<'_>,
    levels: &[f64],
    matrix: &[f64],
    steps: &[f64],
    out: &mut [u8],
) -> Option<bool> {
    static KERNEL: Kernel = Kernel::new("sr_heif_rgba");
    // SAFETY: every pointer covers the length passed with it, `out` is a separate exclusive
    // borrow, and the kernel checks the sizes against each other.
    let code = KERNEL.run(|| unsafe {
        sr_heif_rgba(
            rows.plane.as_ptr(),
            rows.plane.len(),
            rows.stride as u64,
            rows.size.0,
            rows.size.1,
            rows.bits,
            levels.as_ptr(),
            levels.len(),
            matrix.as_ptr(),
            matrix.len(),
            steps.as_ptr(),
            steps.len(),
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    Some(code == 1)
}

/// What a header kernel made of the bytes it was given.
pub(crate) enum Header<const N: usize> {
    Facts([u64; N]),
    /// The file offset and length of a range it needs first.
    Missing(u64, usize),
    /// The file is damaged or outside the limits. The Rust parser words the reason.
    Refused,
}

/// Reads a TIFF directory; see `kernels/codecs/tiff_header.blood`. `parts` lists the file
/// offset, length and place in `data` of each range read so far.
pub(crate) fn tiff_inspect(
    data: &[u8],
    parts: &[u64],
    file_len: u64,
    want_profile: bool,
) -> Option<Header<22>> {
    static KERNEL: Kernel = Kernel::new("sr_tiff_inspect");
    let mut facts = [0; 22];
    // SAFETY: as for `heif_rgba`.
    let code = KERNEL.run(|| unsafe {
        sr_tiff_inspect(
            data.as_ptr(),
            data.len(),
            parts.as_ptr(),
            parts.len(),
            file_len,
            want_profile.into(),
            facts.as_mut_ptr(),
            facts.len(),
        )
    })?;
    Some(match code {
        1 => Header::Facts(facts),
        2 => Header::Missing(facts[0], facts[1] as usize),
        _ => Header::Refused,
    })
}

/// Unpacks the first image of a whole TIFF; see `kernels/codecs/tiff_samples.blood`.
/// `Some(false)` is a file for the `tiff` crate.
pub(crate) fn tiff_samples(data: &[u8], out: &mut [u8]) -> Option<bool> {
    static KERNEL: Kernel = Kernel::new("sr_tiff_samples");
    // SAFETY: as for `heif_rgba`.
    let code = KERNEL.run(|| unsafe {
        sr_tiff_samples(data.as_ptr(), data.len(), out.as_mut_ptr(), out.len())
    })?;
    Some(code == 1)
}

/// Reads HEIF metadata; see `kernels/codecs/heif_header.blood`.
pub(crate) fn heif_inspect(data: &[u8], padding: u32) -> Option<Header<9>> {
    static KERNEL: Kernel = Kernel::new("sr_heif_inspect");
    let mut facts = [0; 9];
    // SAFETY: as for `heif_rgba`.
    let code = KERNEL.run(|| unsafe {
        sr_heif_inspect(
            data.as_ptr(),
            data.len(),
            padding,
            facts.as_mut_ptr(),
            facts.len(),
        )
    })?;
    Some(match code {
        1 => Header::Facts(facts),
        _ => Header::Refused,
    })
}

/// Rows of RGB or RGBA floats in 0..=1 to RGBA bytes. `Some(false)` means one is not finite.
pub(crate) fn unit_rgba(samples: &[f32], channels: usize, out: &mut [u8]) -> Option<bool> {
    static KERNEL: Kernel = Kernel::new("sr_unit_rgba");
    // SAFETY: as for `heif_rgba`.
    let code = KERNEL.run(|| unsafe {
        sr_unit_rgba(
            samples.as_ptr(),
            samples.len(),
            channels as u32,
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    Some(code == 1)
}

/// A TIFF's samples and how to display them; see `kernels/codecs/tiff.blood`.
pub(crate) struct TiffRequest<'a> {
    pub samples: &'a [u8],
    pub size: (u32, u32),
    pub depth: u32,
    pub colors: u32,
    /// 0 for none, 1 for straight and 2 for associated alpha.
    pub alpha: u32,
    pub planar: bool,
    pub orientation: u32,
    pub codes: &'a [u8],
    pub levels: &'a [f64],
    pub matrix: &'a [f64],
    pub steps: &'a [f64],
}

/// `Some(1)` when `out` holds the oriented image, 2 for a nonfinite alpha and 3 for a nonfinite
/// color.
pub(crate) fn tiff_rgba(request: &TiffRequest<'_>, out: &mut [u8]) -> Option<i32> {
    static KERNEL: Kernel = Kernel::new("sr_tiff_rgba");
    let r = request;
    // SAFETY: as for `heif_rgba`.
    KERNEL.run(|| unsafe {
        sr_tiff_rgba(
            r.samples.as_ptr(),
            r.samples.len(),
            r.size.0,
            r.size.1,
            r.depth,
            r.colors,
            r.alpha,
            r.planar.into(),
            r.orientation,
            r.codes.as_ptr(),
            r.codes.len(),
            r.levels.as_ptr(),
            r.levels.len(),
            r.matrix.as_ptr(),
            r.matrix.len(),
            r.steps.as_ptr(),
            r.steps.len(),
            out.as_mut_ptr(),
            out.len(),
        )
    })
}

/// The bytes of 16-bit samples, for kernels that write little-endian words.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn word_bytes(words: &mut [u16]) -> &mut [u8] {
    // SAFETY: the same exclusive memory; any byte pattern is a valid `u16`, and `u8` needs no
    // alignment.
    unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), words.len() * 2) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    #[cfg(all(target_os = "linux", feature = "native-codecs"))]
    mod heif {
        use super::*;
        use crate::heif::{
            HeifInfo,
            sdr_color::{image_from_rows_blood, image_from_rows_rust},
        };

        const TRANSFERS: [u16; 6] = [1, 6, 8, 13, 14, 15];

        fn info(primaries: u16, transfer: u16) -> HeifInfo {
            HeifInfo {
                width: 0,
                height: 0,
                coded_width: 0,
                coded_height: 0,
                allocation_pixels: 0,
                bit_depth: 8,
                color_primaries: Some(primaries),
                transfer_characteristics: Some(transfer),
                has_icc: false,
            }
        }

        fn agree(plane: &[u8], stride: usize, size: (u32, u32), bits: u32, info: &HeifInfo) {
            for has_icc in [false, true] {
                let blood = image_from_rows_blood(plane, stride, size, bits, info, has_icc);
                let rust = image_from_rows_rust(plane, stride, size, bits, info, has_icc);
                let Some(blood) = blood else {
                    let plain = has_icc || matches!(info.color_primaries, None | Some(2));
                    let srgb = (info.color_primaries, info.transfer_characteristics)
                        == (Some(1), Some(13));
                    assert!(bits == 8 && (plain || srgb), "kernel ran");
                    continue;
                };
                match (blood, rust) {
                    (Ok(blood), Ok(rust)) => {
                        assert!(blood == rust, "{bits} bits {size:?} {info:?} icc {has_icc}")
                    }
                    (Err(blood), Err(rust)) => assert_eq!(blood.to_string(), rust.to_string()),
                    (blood, rust) => panic!("{:?} and {:?}", blood.is_ok(), rust.is_ok()),
                }
            }
        }

        /// Good test: caught the HEIF kernel refusing 16-bit output.
        #[test]
        fn heif_rows_match_rust_at_every_depth_size_and_colour_encoding() {
            if !crate::kernels::available() {
                return;
            }
            let mut random = StdRng::seed_from_u64(1);
            for bits in 8..=16u32 {
                for primaries in [1, 2, 9, 12] {
                    for transfer in TRANSFERS {
                        let (w, h) = (random.random_range(1..70), random.random_range(1..9));
                        let row = w as usize * if bits == 8 { 4 } else { 8 };
                        let stride = row + random.random_range(0..40);
                        let mut plane = vec![0u8; stride * (h as usize - 1) + row];
                        random.fill(&mut plane[..]);
                        if bits > 8 {
                            let mask = ((1u32 << bits) - 1) as u16;
                            for y in 0..h as usize {
                                for word in plane[y * stride..][..row].chunks_exact_mut(2) {
                                    let value = u16::from_le_bytes([word[0], word[1]]) & mask;
                                    word.copy_from_slice(&value.to_le_bytes());
                                }
                            }
                        }
                        agree(&plane, stride, (w, h), bits, &info(primaries, transfer));
                        if (9..16).contains(&bits) {
                            // One sample above the depth, anywhere, is refused by both.
                            let at =
                                (h as usize - 1) * stride + random.random_range(0..row / 2) * 2;
                            plane[at + 1] = 0xff;
                            agree(&plane, stride, (w, h), bits, &info(primaries, transfer));
                        }
                    }
                }
            }
            let mut unspecified = info(1, 1);
            unspecified.color_primaries = None;
            agree(&[1, 2, 3, 4], 4, (1, 1), 8, &unspecified);
        }

        /// Good test: caught the HEIF kernel clamping 16-bit output like 8-bit.
        #[test]
        fn every_sample_of_every_depth_matches_rust() {
            if !crate::kernels::available() {
                return;
            }
            for bits in 9..=16u32 {
                let words: Vec<u8> = (0..1u32 << bits)
                    .flat_map(|v| [(v as u16).to_le_bytes(); 4].concat())
                    .collect();
                for (primaries, transfer) in [(2, 2), (1, 1), (1, 8), (9, 13), (12, 13)] {
                    let info = info(primaries, transfer);
                    agree(&words, words.len(), (1 << bits, 1), bits, &info);
                }
            }
        }

        /// 65,536 random colours at 8 bits and as many at 16 for each encoding.
        ///
        /// Good test: caught the HEIF kernel refusing wide-gamut 16-bit photos.
        #[test]
        fn random_wide_gamut_colours_match_rust() {
            if !crate::kernels::available() {
                return;
            }
            let mut random = StdRng::seed_from_u64(2);
            let mut plane = vec![0u8; 256 * 256 * 8];
            for primaries in [9, 12] {
                for transfer in TRANSFERS {
                    random.fill(&mut plane[..]);
                    let info = info(primaries, transfer);
                    agree(&plane[..256 * 256 * 4], 256 * 4, (256, 256), 8, &info);
                    agree(&plane, 256 * 8, (256, 256), 16, &info);
                }
            }
        }

        #[test]
        #[ignore = "all 16.7 million 8-bit colours for each encoding; about a minute"]
        fn every_eight_bit_colour_matches_rust() {
            if !crate::kernels::available() {
                return;
            }
            let plane: Vec<u8> = (0..1u32 << 24)
                .flat_map(|v| (v | v << 24).to_le_bytes())
                .collect();
            for primaries in [1, 9, 12] {
                for transfer in [1, 8, 13] {
                    let info = info(primaries, transfer);
                    agree(&plane, 4096 * 4, (4096, 4096), 8, &info);
                }
            }
        }
    }

    mod tiff {
        use super::*;
        use crate::tiff_media::{TiffInfo, display_blood, orient, render_samples};
        use ::tiff::decoder::DecodingResult;

        fn random_samples(random: &mut StdRng, depth: u8, count: usize) -> DecodingResult {
            match depth {
                8 => DecodingResult::U8((0..count).map(|_| random.random()).collect()),
                16 => DecodingResult::U16((0..count).map(|_| random.random()).collect()),
                _ => DecodingResult::F32(
                    (0..count)
                        .map(|_| match random.random_range(0..12) {
                            0 => f32::from_bits(random.random_range(0..0x7f80_0000)),
                            1 => -random.random::<f32>(),
                            2 => random.random::<f32>() * 0.004,
                            3 => 0.0,
                            4 => 1.0,
                            _ => random.random_range(-0.01..1.02),
                        })
                        .collect(),
                ),
            }
        }

        fn agree(samples: &mut DecodingResult, info: &TiffInfo) {
            let rust =
                render_samples(samples, info, None).map(|image| orient(image, info.orientation));
            let blood = display_blood(samples.as_buffer(0).as_bytes(), info, None);
            match (blood.expect("kernel ran"), rust) {
                (Ok(blood), Ok(rust)) => {
                    assert_eq!(blood.dimensions(), rust.dimensions());
                    assert!(blood == rust, "{info:?}");
                }
                (Err(blood), Err(rust)) => assert_eq!(blood.to_string(), rust.to_string()),
                (blood, rust) => panic!("{:?} and {:?}: {info:?}", blood.is_ok(), rust.is_ok()),
            }
        }

        #[test]
        fn tiff_samples_match_rust_for_every_layout_and_orientation() {
            if !crate::kernels::available() {
                return;
            }
            let mut random = StdRng::seed_from_u64(3);
            for case in 0..3 * 2 * 3 * 2 * 8 * 4 {
                let depth = [8, 16, 32][case % 3];
                let colors = [1, 3][case / 3 % 2];
                let alpha = case / 6 % 3;
                let size = (random.random_range(1..60), random.random_range(1..40));
                let mut info = TiffInfo::for_test(size, depth, colors, u16::from(alpha > 0));
                info.associated_alpha = alpha == 2;
                info.planar = case / 18 % 2 == 1;
                info.orientation = (case / 36 % 8 + 1) as u16;
                let count = size.0 as usize * size.1 as usize * usize::from(info.samples_per_pixel);
                let mut samples = random_samples(&mut random, depth, count);
                agree(&mut samples, &info);
                if let DecodingResult::F32(values) = &mut samples {
                    for _ in 0..random.random_range(1..4) {
                        let at = random.random_range(0..count);
                        values[at] =
                            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY][random.random_range(0..3)];
                    }
                    agree(&mut samples, &info);
                }
            }
        }

        #[test]
        fn every_integer_sample_value_matches_rust() {
            if !crate::kernels::available() {
                return;
            }
            let info = TiffInfo::for_test((256, 256), 16, 1, 0);
            agree(&mut DecodingResult::U16((0..=65535).collect()), &info);
            // Every pair of color and associated alpha at 8 bits, and scattered ones at 16.
            let mut info = TiffInfo::for_test((256, 256), 8, 1, 1);
            info.associated_alpha = true;
            let pairs = (0..=65535u16).flat_map(u16::to_le_bytes).collect();
            agree(&mut DecodingResult::U8(pairs), &info);
            let mut info = TiffInfo::for_test((1024, 1024), 16, 1, 1);
            info.associated_alpha = true;
            let mut random = StdRng::seed_from_u64(4);
            agree(&mut random_samples(&mut random, 16, 1 << 21), &info);
        }

        /// The curve must not fall between neighbouring floats, or `steps` would be wrong.
        #[test]
        #[ignore = "every float between the first display code and white; about ten seconds"]
        fn every_float_of_linear_light_matches_rust() {
            if !crate::kernels::available() {
                return;
            }
            let bits: Vec<u32> = (0x38f0_0000..=0x3f80_0000).collect();
            for block in bits.chunks(4000 * 1000) {
                let mut values: Vec<f32> = block.iter().map(|&bits| f32::from_bits(bits)).collect();
                values.resize(4000 * 1000, 0.5);
                let info = TiffInfo::for_test((4000, 1000), 32, 1, 0);
                agree(&mut DecodingResult::F32(values), &info);
            }
        }

        #[cfg(feature = "native-color")]
        mod icc {
            use super::*;
            use lcms2::{CIExyY, CIExyYTRIPLE, Profile, ToneCurve};

            fn profile(primaries: [(f64, f64); 3], curves: [&ToneCurve; 3]) -> Profile {
                let at = |(x, y)| CIExyY { x, y, Y: 1. };
                let [red, green, blue] = primaries.map(at);
                let primaries = CIExyYTRIPLE {
                    Red: red,
                    Green: green,
                    Blue: blue,
                };
                let profile = Profile::new_rgb(&at((0.3127, 0.3290)), &primaries, &curves).unwrap();
                // Files carry the rounded values of a serialized profile.
                Profile::new_icc(&profile.icc().unwrap()).unwrap()
            }

            fn profiles() -> Vec<Profile> {
                const ADOBE: [(f64, f64); 3] = [(0.64, 0.33), (0.21, 0.71), (0.15, 0.06)];
                const P3: [(f64, f64); 3] = [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)];
                const WIDE: [(f64, f64); 3] =
                    [(0.7347, 0.2653), (0.1596, 0.8404), (0.0366, 0.0001)];
                let gamma = |g| ToneCurve::new(g);
                let srgb = ToneCurve::new_parametric(
                    4,
                    &[2.4, 1. / 1.055, 0.055 / 1.055, 1. / 12.92, 0.04045],
                )
                .unwrap();
                let table: Vec<u16> = (0..1024u64)
                    .map(|v| (v * v * 65535 / 1023 / 1023) as u16)
                    .collect();
                let table = ToneCurve::new_tabulated(&table);
                vec![
                    Profile::new_icc(&Profile::new_srgb().icc().unwrap()).unwrap(),
                    profile(ADOBE, [&gamma(2.19921875); 3]),
                    profile(P3, [&srgb; 3]),
                    profile(WIDE, [&gamma(1.8); 3]),
                    profile(WIDE, [&gamma(1.0); 3]),
                    profile(ADOBE, [&gamma(1.8), &gamma(2.2), &table]),
                ]
            }

            fn agree_with(samples: &mut DecodingResult, info: &TiffInfo, profile: &Profile) {
                let rust = render_samples(samples, info, Some(profile)).unwrap();
                let rust = orient(rust, info.orientation);
                let blood = display_blood(samples.as_buffer(0).as_bytes(), info, Some(profile));
                assert!(blood.expect("tables match").unwrap() == rust, "{info:?}");
            }

            #[test]
            fn profiled_tiff_samples_match_littlecms() {
                if !crate::kernels::available() {
                    return;
                }
                let mut random = StdRng::seed_from_u64(5);
                let gray = [1.0, 1.8, 2.2].map(|gamma| {
                    let curve = ToneCurve::new(gamma);
                    (1, Profile::new_gray(CIExyY::d50(), &curve).unwrap())
                });
                let profiles = profiles()
                    .into_iter()
                    .map(|profile| (3, profile))
                    .chain(gray);
                for (index, (colors, profile)) in profiles.enumerate() {
                    for depth in [8, 16] {
                        let size = (500, 410);
                        let alpha = (index % 2) as u16;
                        let mut info = TiffInfo::for_test(size, depth, colors, alpha);
                        info.planar = depth == 16 && index % 3 == 0;
                        info.orientation = (index % 8 + 1) as u16;
                        let count = 500 * 410 * usize::from(info.samples_per_pixel);
                        let mut samples = random_samples(&mut random, depth, count);
                        agree_with(&mut samples, &info, &profile);
                    }
                }
            }

            #[test]
            #[ignore = "all 16.7 million 8-bit colors for each profile; about half a minute"]
            fn every_eight_bit_color_matches_littlecms() {
                if !crate::kernels::available() {
                    return;
                }
                let colors = (0..1u32 << 24)
                    .flat_map(|v| [(v >> 16) as u8, (v >> 8) as u8, v as u8])
                    .collect();
                let mut samples = DecodingResult::U8(colors);
                let info = TiffInfo::for_test((4096, 4096), 8, 3, 0);
                for profile in profiles() {
                    agree_with(&mut samples, &info, &profile);
                }
            }
        }
    }

    /// `steps` relies on this: the curves must not fall, not even between neighbouring floats
    /// around a step or where their two pieces meet.
    #[test]
    fn steps_find_the_first_value_of_every_code() {
        let code = |v: f64| {
            let encoded = if v <= 0.0031308 {
                v * 12.92
            } else {
                1.055 * v.powf(1. / 2.4) - 0.055
            };
            (encoded * 65535.).round() as u32
        };
        // A poor guess must not matter.
        for guess in [0.0, 0.3, 1.0] {
            let found = steps(65535, |k| (guess + f64::from(k) / 65535.) / 2., code);
            assert!(found.is_sorted());
            for (k, &step) in found.iter().enumerate() {
                for near in 0..8 {
                    let bits = step.to_bits();
                    assert!(code(f64::from_bits(bits + near)) > k as u32);
                    assert!(code(f64::from_bits(bits - 1 - near)) <= k as u32);
                }
            }
        }
    }

    /// Overwrites a few random bytes, or cuts the file.
    fn damage(bytes: &mut Vec<u8>, random: &mut StdRng) {
        const VALUES: [u8; 12] = [0, 1, 2, 3, 4, 5, 7, 8, 16, 127, 128, 255];
        for _ in 0..random.random_range(0..4) {
            let at = random.random_range(0..bytes.len());
            bytes[at] = VALUES[random.random_range(0..VALUES.len())];
        }
        if random.random_ratio(1, 12) {
            bytes.truncate(random.random_range(0..bytes.len()));
        }
    }

    mod headers {
        use super::*;
        use crate::{heif, tiff_media as tiff};
        use ::tiff::encoder::compression::{
            CompressionAlgorithm, Deflate, Lzw, Packbits, Uncompressed,
        };
        use std::io::Cursor;

        /// A small TIFF with believable random tags and pixels, and where its directory starts.
        /// The same file without compression if `plain`.
        fn random_tiff(random: &mut StdRng, plain: bool) -> (Vec<u8>, usize) {
            let (little, big) = (random.random(), random.random());
            let put = |out: &mut Vec<u8>, value: u64, size: usize| {
                let bytes = value.to_be_bytes();
                let bytes = &bytes[8 - size..];
                if little {
                    out.extend(bytes.iter().rev());
                } else {
                    out.extend(bytes);
                }
            };
            let (width, height) = (random.random_range(1..90), random.random_range(1..90));
            let (photo, samples, depth, format) = [
                (0, 1, 8, 1),
                (0, 1, 32, 3),
                (1, 1, 16, 1),
                (1, 2, 8, 1),
                (2, 3, 8, 1),
                (2, 3, 16, 1),
                (2, 4, 32, 3),
                (5, 4, 8, 1),
            ][random.random_range(0..8)];
            let planar = random.random_range(1..=2u64);
            let compression = [1, 1, 5, 5, 8, 32773, 7][random.random_range(0..7)];
            let compression = if plain { 1 } else { compression };
            let planes = if planar == 2 { samples } else { 1 };
            let mut tags: Vec<(u64, u64, Vec<u64>)> = vec![
                (256, 3, vec![width]),
                (257, 4, vec![height]),
                (258, 3, vec![depth; samples as usize]),
                (259, 3, vec![compression]),
                (262, 3, vec![photo]),
                (277, 3, vec![samples]),
                (284, 3, vec![planar]),
                (339, 3, vec![format; samples as usize]),
            ];
            let tiled = random.random();
            let (chunk_w, chunk_h) = if tiled {
                let (w, h) = (random.random_range(5..99), random.random_range(5..99));
                tags.push((322, 3, vec![w]));
                tags.push((323, 3, vec![h]));
                (w, h)
            } else {
                let rows = random.random_range(1..120);
                tags.push((278, 4, vec![rows]));
                (width, rows.min(height))
            };
            if random.random_ratio(2, 3) {
                let most = if depth == 32 { 3 } else { 2 };
                tags.push((317, 3, vec![random.random_range(1..=most)]));
            }

            let mut out = if little {
                b"II".to_vec()
            } else {
                b"MM".to_vec()
            };
            let (inline, first) = if big { (8, 16) } else { (4, 8) };
            put(&mut out, 42 + u64::from(big), 2);
            if big {
                put(&mut out, 8, 2);
                put(&mut out, 0, 2);
            }
            let link = out.len();
            out.resize(first, 0);
            let per_plane = width.div_ceil(chunk_w) * height.div_ceil(chunk_h);
            let (mut offsets, mut sizes) = (Vec::new(), Vec::new());
            let gaps = random.random();
            for i in 0..per_plane * planes {
                let rows = if tiled {
                    chunk_h
                } else {
                    chunk_h.min(height - i % per_plane * chunk_h)
                };
                let len = chunk_w * rows * (samples / planes) * depth / 8;
                // Flat, stepped and noisy stretches make short and long strings of codes.
                let mut plain = Vec::with_capacity(len as usize);
                while plain.len() < len as usize {
                    let (value, range) = (random.random(), [1, 3, 255][random.random_range(0..3)]);
                    for _ in 0..random.random_range(1..3000) {
                        plain.push(u8::wrapping_add(value, random.random_range(0..range)));
                    }
                }
                plain.truncate(len as usize);
                if gaps {
                    out.resize(out.len() + random.random_range(0..5), 0);
                }
                offsets.push(out.len() as u64);
                match compression {
                    5 => Lzw.write_to(&mut out, &plain),
                    8 => Deflate::default().write_to(&mut out, &plain),
                    32773 => Packbits.write_to(&mut out, &plain),
                    _ => Uncompressed.write_to(&mut out, &plain),
                }
                .unwrap();
                sizes.push(out.len() as u64 - offsets[i as usize]);
            }
            tags.push((if tiled { 324 } else { 273 }, 4, offsets));
            tags.push((if tiled { 325 } else { 279 }, 4, sizes));

            if samples == 4 && photo == 2 || samples == 2 {
                tags.push((338, 3, vec![random.random_range(1..=2)]));
            }
            if photo == 5 || random.random() {
                let len = [3, 200][random.random_range(0..2)];
                let profile = (0..len).map(|_| random.random_range(0..256)).collect();
                tags.push((34675, 7, profile));
            }
            if random.random() {
                tags.push((274, 3, vec![random.random_range(0..10)]));
            }
            if random.random_ratio(1, 9) {
                let tag = [301, 318, 332, 334, 256, 700][random.random_range(0..6)];
                tags.push((tag, 3, vec![1]));
            }
            if random.random_ratio(1, 9) {
                let at = random.random_range(0..tags.len());
                tags.remove(at);
            }
            if random.random_ratio(7, 8) {
                tags.sort_by_key(|tag| tag.0);
            }
            let start = out.len();
            let mut linked = Vec::new();
            put(&mut linked, start as u64, inline);
            out[link..link + inline].copy_from_slice(&linked);
            let directory = if big {
                8 + 20 * tags.len()
            } else {
                2 + 12 * tags.len()
            } + inline;
            let mut tail = Vec::new();
            put(&mut out, tags.len() as u64, if big { 8 } else { 2 });
            for (tag, kind, values) in &tags {
                let each = [0, 1, 1, 2, 4, 8, 1, 1][*kind as usize];
                put(&mut out, *tag, 2);
                put(&mut out, *kind, 2);
                put(&mut out, values.len() as u64, inline);
                let mut bytes = Vec::new();
                values
                    .iter()
                    .for_each(|&value| put(&mut bytes, value, each));
                if bytes.len() <= inline {
                    bytes.resize(inline, 0);
                    out.extend(bytes);
                } else {
                    put(&mut out, (start + directory + tail.len()) as u64, inline);
                    tail.extend(bytes);
                }
            }
            put(
                &mut out,
                if random.random() { 0 } else { first as u64 },
                inline,
            );
            out.extend(tail);
            (out, start)
        }

        /// Whether the file was accepted. Rust and the kernel must agree on that and on the facts.
        fn same_tiff(bytes: &[u8]) -> bool {
            let len = bytes.len() as u64;
            for icc in [false, true] {
                let ran = tiff_inspect(bytes, &[0, len, 0], len, icc).expect("kernel ran");
                assert!(!matches!(ran, Header::Missing(..)));
                let rust = tiff::parse(Cursor::new(bytes), len, icc).ok();
                assert!(tiff::parse_blood(bytes, icc) == rust, "icc {icc}: {rust:?}");
                if !icc {
                    let file = tiff::parse_file_blood(&mut Cursor::new(bytes), len);
                    assert_eq!(file, rust.map(|(info, _)| info));
                }
            }
            tiff::parse_blood(bytes, true).is_some()
        }

        #[test]
        fn tiff_headers_match_rust_when_whole_random_and_damaged() {
            if !crate::kernels::available() {
                return;
            }
            let mut random = StdRng::seed_from_u64(21);
            let (mut accepted, count) = (0, 400);
            for i in 0..count {
                let (mut bytes, start) = random_tiff(&mut random, false);
                if i % 2 == 1 {
                    let mut tail = bytes.split_off([0, start][random.random_range(0..2)]);
                    damage(&mut tail, &mut random);
                    bytes.extend(tail);
                }
                accepted += usize::from(same_tiff(&bytes));
            }
            assert!(
                accepted > count / 5 && accepted < count,
                "{accepted} accepted"
            );
            let (bytes, start) = random_tiff(&mut random, false);
            for len in (0..20).chain(start..bytes.len()) {
                same_tiff(&bytes[..len]);
            }
        }

        #[test]
        fn tiff_header_reads_of_a_large_file_stay_small() {
            if !crate::kernels::available() {
                return;
            }
            let mut random = StdRng::seed_from_u64(22);
            for _ in 0..200 {
                let (mut bytes, start) = random_tiff(&mut random, false);
                let tables = bytes.len() - start;
                bytes.resize(1 << 20, 0);
                let (mut data, mut parts) = (Vec::new(), Vec::new());
                while let Some(Header::Missing(at, len)) =
                    tiff_inspect(&data, &parts, bytes.len() as u64, false)
                {
                    parts.extend([at, len as u64, data.len() as u64]);
                    data.extend(&bytes[at as usize..][..len]);
                }
                assert!(data.len() <= tables + 16, "read {} bytes", data.len());
            }
        }

        type Samples = Option<Vec<u8>>;

        /// The samples as the `tiff` crate reads them, and as the kernel does.
        fn both_samples(bytes: &[u8]) -> Option<(Samples, Samples)> {
            let (info, _) = tiff::parse_blood(bytes, false)?;
            let len = info.width as usize
                * info.height as usize
                * usize::from(info.samples_per_pixel)
                * usize::from(info.bit_depth / 8);
            let mut limits = ::tiff::decoder::Limits::default();
            limits.decoding_buffer_size = len;
            let mut decoder = ::tiff::decoder::Decoder::new(Cursor::new(bytes))
                .ok()?
                .with_limits(limits);
            // The crate takes the last row of tiles in every plane but the first for whole ones,
            // and panics.
            let (_, tile) = decoder.chunk_dimensions();
            let tiled = matches!(decoder.get_chunk_type(), ::tiff::decoder::ChunkType::Tile);
            if info.planar && tiled && info.height % tile != 0 {
                return None;
            }
            let kernel = tiff::read_samples_blood(bytes, &info, len);
            let kernel = kernel.map(|mut samples| samples.as_buffer(0).as_bytes().to_vec());
            let stored = tiff::stored_samples(bytes, &info, &mut decoder, len);
            assert!(stored.is_none() || stored == kernel.as_deref());
            let mut samples = ::tiff::decoder::DecodingResult::U8(Vec::new());
            let read = decoder.read_image_to_buffer(&mut samples);
            // It also gives up on some sound LZW tiles, which it reads row by row.
            assert!(read.is_ok() || kernel.is_none() || (tiled && info.compression == 5));
            let rust = read
                .is_ok()
                .then(|| samples.as_buffer(0).as_bytes().to_vec());
            Some((rust, kernel))
        }

        /// Good test: caught the TIFF kernel accepting truncated deflate data.
        #[test]
        fn tiff_samples_match_the_tiff_crate_when_whole_and_damaged() {
            if !crate::kernels::available() {
                return;
            }
            let mut random = StdRng::seed_from_u64(27);
            let (mut whole, mut damaged) = (0, 0);
            for _ in 0..1200 {
                let (plain, _) = random_tiff(&mut random.clone(), true);
                let (mut bytes, start) = random_tiff(&mut random, false);
                if let Some((rust, kernel)) = both_samples(&bytes) {
                    let kernel = kernel.expect("a sound file");
                    assert!(rust.is_none_or(|rust| rust == kernel));
                    // Without its compression tag a file holds other samples.
                    if tiff::parse_blood(&bytes, false).unwrap().0.compression != 1 {
                        let (plain, _) = both_samples(&plain).unwrap();
                        assert!(plain.unwrap() == kernel);
                    }
                    whole += 1;
                }
                for _ in 0..random.random_range(1..4) {
                    bytes[random.random_range(8..start)] = random.random();
                }
                if let Some((Some(rust), Some(kernel))) = both_samples(&bytes) {
                    assert!(rust == kernel);
                    damaged += 1;
                }
            }
            assert!(whole > 400 && damaged > 200, "{whole} and {damaged}");
        }

        fn boxed(kind: &[u8; 4], body: &[u8], extended: bool) -> Vec<u8> {
            let mut out = Vec::new();
            if extended {
                out.extend(1u32.to_be_bytes());
                out.extend(kind);
                out.extend((body.len() as u64 + 16).to_be_bytes());
            } else {
                out.extend((body.len() as u32 + 8).to_be_bytes());
                out.extend(kind);
            }
            out.extend(body);
            out
        }

        fn random_heif(random: &mut StdRng) -> Vec<u8> {
            let long = |random: &mut StdRng| random.random_ratio(1, 6);
            let count = random.random_range(1..9u8);
            let mut properties = Vec::new();
            for i in 0..count {
                let kind = if i == 0 { 0 } else { random.random_range(0..9) };
                let edge = |random: &mut StdRng| random.random_range(1..3000u32).to_be_bytes();
                let (name, body): (&[u8; 4], Vec<u8>) = match kind {
                    0 => (b"ispe", [[0; 4], edge(random), edge(random)].concat()),
                    1 => (b"irot", vec![random.random_range(0..8)]),
                    2 => {
                        let one = 1u32.to_be_bytes();
                        let (w, h) = (random.random_range(1..60u32), random.random_range(1..60u32));
                        (
                            b"clap",
                            [w.to_be_bytes(), one, h.to_be_bytes(), one].concat(),
                        )
                    }
                    3 => (
                        b"pixi",
                        vec![0, 0, 0, 0, 3, 8, random.random_range(8..17), 8],
                    ),
                    4 => {
                        let mut body = vec![0; 23];
                        body[17] = random.random_range(0..8);
                        body[18] = random.random_range(0..8);
                        (b"hvcC", body)
                    }
                    5 => (
                        b"colr",
                        vec![b'n', b'c', b'l', b'x', 0, 9, 0, random.random_range(0..20)],
                    ),
                    6 => (b"colr", b"prof1234".to_vec()),
                    7 => (b"colr", b"nc".to_vec()),
                    _ => (b"imir", vec![0]),
                };
                properties.extend(boxed(name, &body, long(random)));
            }
            let (version, wide): (u8, bool) = (random.random_range(0..2), random.random());
            let mut ipma = vec![version, 0, 0, wide.into(), 0, 0, 0, 2];
            for item in [1u16, 2] {
                if version == 1 {
                    ipma.extend([0, 0]);
                }
                ipma.extend(item.to_be_bytes());
                ipma.push(count);
                for property in 1..=count {
                    if wide {
                        ipma.push(random.random_range(0..2) * 128);
                    }
                    ipma.push(property);
                }
            }
            let mut iprp = boxed(b"ipco", &properties, long(random));
            iprp.extend(boxed(b"ipma", &ipma, long(random)));
            let mut meta = vec![0; 4];
            let item = random.random_range(1..3);
            let pitm = if random.random() {
                vec![0, 0, 0, 0, 0, item]
            } else {
                vec![1, 0, 0, 0, 0, 0, 0, item]
            };
            meta.extend(boxed(b"pitm", &pitm, long(random)));
            meta.extend(boxed(b"iprp", &iprp, long(random)));
            let mut file = boxed(b"ftyp", b"heic\0\0\0\0mif1heic", long(random));
            file.extend(boxed(b"meta", &meta, long(random)));
            file.extend(boxed(b"mdat", &[7; 20], long(random)));
            file
        }

        #[test]
        fn heif_headers_match_rust_when_whole_random_and_damaged() {
            if !crate::kernels::available() {
                return;
            }
            let same = |bytes: &[u8]| {
                heif_inspect(bytes, 1).expect("kernel ran");
                let blood = heif::inspect_blood(bytes);
                assert_eq!(blood, heif::inspect_rust(bytes).ok());
                blood.is_some()
            };
            let mut random = StdRng::seed_from_u64(23);
            let (mut accepted, count) = (0, 40_000);
            for i in 0..count {
                let mut bytes = random_heif(&mut random);
                if i % 2 == 1 {
                    damage(&mut bytes, &mut random);
                }
                accepted += usize::from(same(&bytes));
            }
            assert!(
                accepted > count / 5 && accepted < count,
                "{accepted} accepted"
            );
            let bytes = random_heif(&mut random);
            for len in 0..bytes.len() {
                same(&bytes[..len]);
            }
        }
    }

    #[test]
    fn jxl_rows_match_rust_for_every_length_and_kind_of_sample() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = StdRng::seed_from_u64(25);
        let odd = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            f32::MAX,
            f32::MIN_POSITIVE,
            f32::from_bits(1),
            0.99999994,
            1.0000001,
            0.5 / 255.0,
        ];
        let agree = |samples: &[f32], channels: usize| {
            let mut rust = vec![0; samples.len() / channels * 4];
            let mut blood = rust.clone();
            let good = crate::jxl::quantize_rows_rust(samples, channels, &mut rust).is_ok();
            assert_eq!(unit_rgba(samples, channels, &mut blood), Some(good));
            assert!(!good || rust == blood, "{} samples", samples.len());
        };
        for channels in [3, 4] {
            for pixels in (1..60).chain([1365, 1366, 1400, 4096, 9001]) {
                let mut samples: Vec<f32> = (0..pixels * channels)
                    .map(|_| match random.random_range(0..5) {
                        0 => odd[random.random_range(0..odd.len())],
                        1 => (random.random_range(0..256) as f32 + 0.5) / 255.0,
                        _ => random.random_range(-0.2..1.2),
                    })
                    .collect();
                agree(&samples, channels);
                let at = random.random_range(0..samples.len());
                samples[at] = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY][pixels % 3];
                agree(&samples, channels);
            }
        }
    }

    #[test]
    #[ignore = "about ten seconds"]
    fn every_float_of_a_jxl_sample_matches_rust() {
        if !crate::kernels::available() {
            return;
        }
        // Everything from 0 to just above 1, then a sample of the rest.
        let end = 1.0f32.to_bits() + 1000;
        let bits = (0..end).chain((end..=u32::MAX).step_by(9973));
        let mut samples = Vec::with_capacity(3 << 20);
        let check = |samples: &[f32]| {
            let mut rust = vec![0; samples.len() / 3 * 4];
            let mut blood = rust.clone();
            crate::jxl::quantize_rows_rust(samples, 3, &mut rust).unwrap();
            assert_eq!(unit_rgba(samples, 3, &mut blood), Some(true));
            assert!(rust == blood);
        };
        for sample in bits.map(f32::from_bits).filter(|sample| sample.is_finite()) {
            samples.push(sample);
            if samples.len() == 3 << 20 {
                check(&samples);
                samples.clear();
            }
        }
        samples.truncate(samples.len() / 3 * 3);
        check(&samples);
    }
}
