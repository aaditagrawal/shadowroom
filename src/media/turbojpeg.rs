//! Fast JPEG previews with libjpeg-turbo's exact pixels, from our own decoder
//! (`kernels/jpeg/`) or, on Linux, from TurboJPEG 3.1+ for what it leaves.
//! Rust still selects the IDCT scale, admits memory and handles all metadata.

use super::{PreviewKind, SOURCE_LIMIT, inspect_metadata, jpeg_coefficient_bytes};
use jpeg_decoder::{CodingProcess, ImageInfo, PixelFormat};

#[cfg(all(target_os = "linux", feature = "native-codecs"))]
mod native;

const MAX_SCANS: usize = 64;

pub(super) struct Source<'a> {
    bytes: &'a [u8],
    info: ImageInfo,
}

// Reuse the admission pass, including its walk between scans and up to EOI.
pub(super) fn inspect(bytes: &[u8], info: ImageInfo) -> (usize, Option<Source<'_>>) {
    let progressive = info.coding_process == CodingProcess::DctProgressive;
    let max_scans = if progressive { MAX_SCANS } else { 1 };
    let mut frame = false;
    let mut scans = 0;
    let mut supported = info.coding_process != CodingProcess::Lossless;
    let metadata = inspect_metadata(bytes, |marker, payload| match marker {
        0xc0..=0xc2 => {
            // Avoid ambiguous color transforms (e.g. RGB component IDs in JFIF).
            supported &= !frame
                && matches!(
                    payload,
                    [8, _, _, _, _, 1, _, _, _] | [8, _, _, _, _, 3, 1, _, _, 2, _, _, 3, _, _]
                );
            frame = true;
        }
        // jpeg_decoder::read_info() has only collected ICC chunks before SOF.
        0xe2 if frame => supported = false,
        0xda => {
            scans += 1;
            // Non-interleaved sequential scans can require a full coefficient
            // buffer in libjpeg, but only a row was reserved for this mode.
            supported &=
                progressive || payload.first() == Some(&(info.pixel_format.pixel_bytes() as u8));
        }
        _ => {}
    });
    supported &= frame && (1..=max_scans).contains(&scans);
    (metadata, supported.then_some(Source { bytes, info }))
}

/// Whether a decoder with libjpeg-turbo's pixels is there: our own or the library.
pub(super) fn available() -> bool {
    if crate::kernels::available() {
        return true;
    }
    #[cfg(all(target_os = "linux", feature = "native-codecs"))]
    return native::available();
    #[cfg(not(all(target_os = "linux", feature = "native-codecs")))]
    false
}

impl Source<'_> {
    pub(super) fn decode(self, kind: PreviewKind, width: u32, height: u32) -> Option<Vec<u8>> {
        let Self { bytes, info } = self;
        let (w, h) = (u32::from(info.width), u32::from(info.height));
        // Use the same decoder when Fit and Full have identical dimensions.
        // Otherwise a zoom before the grid can change a photo's saved dHash.
        let edge = kind.edge().or_else(|| PreviewKind::Fit.edge());
        if bytes.len() as u64 > SOURCE_LIMIT
            || edge.is_some_and(|edge| edge >= w.max(h))
            || (kind == PreviewKind::Full && (width, height) != (w, h))
        {
            return None;
        }
        super::validate_dimensions(w, h).ok()?;
        let channels = match info.pixel_format {
            PixelFormat::RGB24 => 3,
            PixelFormat::L8 => 1,
            _ => return None,
        };
        // TJSCALED rounds each dimension up. Accept only an exact match for
        // the already admitted Rust decoder's output, including odd edges.
        let denom = [8, 4, 2, 1]
            .into_iter()
            .find(|&d| w.div_ceil(d) == width && h.div_ceil(d) == height)?;
        let pixels = (width as usize).checked_mul(height as usize)?;
        // Keep at least four of the admitted 12 bytes/pixel for output. The
        // rest, in whole MiB, is for intermediate buffers.
        let memory = (jpeg_coefficient_bytes(&info) + pixels * 8) >> 20;
        if memory == 0 {
            return None;
        }
        let decoded = crate::kernels::jpeg::decode(bytes, (w, h), channels, denom);
        #[cfg(all(target_os = "linux", feature = "native-codecs"))]
        let decoded = decoded.or_else(|| native::decode(bytes, &info, denom, memory));
        decoded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{decode_pixels, decode_working_bytes};
    use image::{ExtendedColorType, ImageEncoder, codecs::jpeg::JpegEncoder};
    use std::path::Path;

    fn header(bytes: &[u8]) -> ImageInfo {
        let mut decoder = jpeg_decoder::Decoder::new(bytes);
        decoder.read_info().unwrap();
        decoder.info().unwrap()
    }

    #[test]
    fn rejects_late_profiles_split_components_and_excessive_scans() {
        let mut bytes = Vec::new();
        JpegEncoder::new(&mut bytes)
            .encode(&[123; 8 * 8 * 3], 8, 8, ExtendedColorType::Rgb8)
            .unwrap();
        let mut info = header(&bytes);
        assert!(inspect(&bytes, info).1.is_some());
        let sos = bytes.windows(2).position(|s| s == [0xff, 0xda]).unwrap();
        bytes[sos + 4] = 1;
        assert!(inspect(&bytes, info).1.is_none());
        bytes[sos + 4] = 3;
        // ICC after entropy, with a stuffed byte and marker fill.
        bytes.truncate(bytes.len() - 2);
        bytes.extend_from_slice(b"\xff\x00\xff\xff\xe2\x00\x11ICC_PROFILE\0\x01\x01x\xff\xd9");
        assert!(inspect(&bytes, info).1.is_none());

        // Exercise the layout check without decoding artificial scan data.
        bytes.truncate(sos);
        let sof = bytes.windows(2).position(|s| s == [0xff, 0xc0]).unwrap();
        bytes[sof + 1] = 0xc2;
        info.coding_process = CodingProcess::DctProgressive;
        let scan = b"\xff\xda\x00\x08\x01\x01\x00\x00\x00\x00";
        for _ in 0..MAX_SCANS {
            bytes.extend_from_slice(scan);
        }
        assert!(inspect(&bytes, info).1.is_some());
        bytes.extend_from_slice(scan);
        assert!(inspect(&bytes, info).1.is_none());
    }

    #[test]
    #[ignore = "decode latency of the files in SHADOWROOM_BENCH_JPEGS"]
    fn decode_pixels_latency() {
        for path in std::env::split_paths(&std::env::var_os("SHADOWROOM_BENCH_JPEGS").unwrap()) {
            let bytes = std::fs::read(&path).unwrap();
            for kind in [PreviewKind::Thumbnail, PreviewKind::Fit, PreviewKind::Full] {
                let mut times: Vec<_> = (0..15)
                    .map(|_| {
                        let start = std::time::Instant::now();
                        std::hint::black_box(decode_pixels(&bytes, kind, 1 << 30).unwrap());
                        start.elapsed().as_secs_f64() * 1000.
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                println!(
                    "{} {kind:?}: min {:.1} ms, median {:.1} ms",
                    path.file_name().unwrap().display(),
                    times[0],
                    times[7]
                );
            }
        }
    }

    #[test]
    fn native_odd_dimensions_early_icc_and_memory_bounds() {
        if !available() {
            return;
        }
        for (color, pixel) in [
            (ExtendedColorType::Rgb8, &[90, 130, 170][..]),
            (ExtendedColorType::L8, &[123][..]),
        ] {
            let mut bytes = Vec::new();
            let mut encoder = JpegEncoder::new(&mut bytes);
            let profile = vec![17; 70_000]; // Multiple APP2 chunks before SOF.
            encoder.set_icc_profile(profile.clone()).unwrap();
            encoder
                .encode(&pixel.repeat(5185 * 1667), 5185, 1667, color)
                .unwrap();
            let info = header(&bytes);
            let source = || inspect(&bytes, info).1.unwrap();
            assert!(source().decode(PreviewKind::Full, 2593, 834).is_none());
            assert!(source().decode(PreviewKind::Thumbnail, 648, 209).is_none());
            // The rounded dimensions still agree, but the original must match.
            let mut wrong = source();
            wrong.info.width += 1;
            assert!(wrong.decode(PreviewKind::Thumbnail, 649, 209).is_none());
            for (kind, w, h) in [
                (PreviewKind::Thumbnail, 649, 209),
                (PreviewKind::Fit, 2593, 834),
                (PreviewKind::Full, 5185, 1667),
            ] {
                let native = source().decode(kind, w, h).expect("native decode");
                assert_eq!(native.len(), w as usize * h as usize * pixel.len());
                assert!(
                    native
                        .iter()
                        .zip(pixel.iter().cycle())
                        .all(|(a, b)| a.abs_diff(*b) <= 2)
                );
                let limit = decode_working_bytes(&bytes, Path::new("test.jpg"), kind).unwrap();
                assert!(decode_pixels(&bytes, kind, limit - 1).is_err());
                let (pixels, icc, ow, oh) = decode_pixels(&bytes, kind, limit).unwrap();
                assert_eq!((ow, oh), (5185, 1667));
                assert_eq!(pixels.as_bytes(), native);
                assert_eq!(icc.as_ref(), Some(&profile));
            }
        }
    }
}
