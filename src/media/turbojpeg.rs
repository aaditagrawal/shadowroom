//! Optional TurboJPEG 3.1+ acceleration for Linux JPEG previews.
//! Rust still selects the IDCT scale, admits memory and handles all metadata.

use super::{PreviewKind, SOURCE_LIMIT, inspect_metadata, jpeg_coefficient_bytes};
use jpeg_decoder::{CodingProcess, ImageInfo, PixelFormat};
use libloading::Library;
use std::{
    ffi::{c_int, c_void},
    sync::OnceLock,
};

const MAX_SCANS: c_int = 64;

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

// turbojpeg.h (TurboJPEG 3). No libjpeg structs, callbacks or native-owned
// pixel buffers cross this boundary. Require the tunable marker policy (3.1).
const TJINIT_DECOMPRESS: c_int = 1;
const TJPF_RGB: c_int = 0;
const TJPF_GRAY: c_int = 6;
const TJCS_YCBCR: c_int = 1;
const TJCS_GRAY: c_int = 2;
const TJPARAM_STOPONWARNING: c_int = 0;
const TJPARAM_JPEGWIDTH: c_int = 5;
const TJPARAM_JPEGHEIGHT: c_int = 6;
const TJPARAM_PRECISION: c_int = 7;
const TJPARAM_COLORSPACE: c_int = 8;
const TJPARAM_PROGRESSIVE: c_int = 12;
const TJPARAM_SCANLIMIT: c_int = 13;
const TJPARAM_LOSSLESS: c_int = 15;
const TJPARAM_MAXMEMORY: c_int = 23;
const TJPARAM_MAXPIXELS: c_int = 24;
const TJPARAM_SAVEMARKERS: c_int = 25;

#[repr(C)]
struct ScalingFactor {
    num: c_int,
    denom: c_int,
}

type Handle = *mut c_void;
struct Api {
    init: unsafe extern "C" fn(c_int) -> Handle,
    destroy: unsafe extern "C" fn(Handle),
    set: unsafe extern "C" fn(Handle, c_int, c_int) -> c_int,
    get: unsafe extern "C" fn(Handle, c_int) -> c_int,
    header: unsafe extern "C" fn(Handle, *const u8, usize) -> c_int,
    scale: unsafe extern "C" fn(Handle, ScalingFactor) -> c_int,
    decode: unsafe extern "C" fn(Handle, *const u8, usize, *mut u8, c_int, c_int) -> c_int,
    _library: Library,
}

impl Api {
    fn get_or_load() -> Option<&'static Self> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(Self::load).as_ref()
    }

    fn load() -> Option<Self> {
        // SAFETY: signatures follow turbojpeg.h. Keep the SONAME loaded for
        // the lifetime of every function pointer, including handle cleanup.
        unsafe {
            let lib = Library::new("libturbojpeg.so.0").ok()?;
            let api = Self {
                init: *lib.get(b"tj3Init\0").ok()?,
                destroy: *lib.get(b"tj3Destroy\0").ok()?,
                set: *lib.get(b"tj3Set\0").ok()?,
                get: *lib.get(b"tj3Get\0").ok()?,
                header: *lib.get(b"tj3DecompressHeader\0").ok()?,
                scale: *lib.get(b"tj3SetScalingFactor\0").ok()?,
                decode: *lib.get(b"tj3Decompress8\0").ok()?,
                _library: lib,
            };
            // 3.0 exports these symbols too, but cannot enforce our marker
            // policy. Probe once so such installations use the Rust cache.
            let handle = (api.init)(TJINIT_DECOMPRESS);
            if handle.is_null() {
                return None;
            }
            let supported = (api.set)(handle, TJPARAM_SAVEMARKERS, 0) == 0;
            (api.destroy)(handle);
            supported.then_some(api)
        }
    }
}

pub(super) fn available() -> bool {
    Api::get_or_load().is_some()
}

struct Decompressor(Handle, &'static Api);

impl Drop for Decompressor {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner of the handle returned by tj3Init.
        unsafe { (self.1.destroy)(self.0) }
    }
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
        let (format, color) = match info.pixel_format {
            PixelFormat::RGB24 => (TJPF_RGB, TJCS_YCBCR),
            PixelFormat::L8 => (TJPF_GRAY, TJCS_GRAY),
            _ => return None,
        };
        // TJSCALED rounds each dimension up. Accept only an exact match for
        // the already admitted Rust decoder's output, including odd edges.
        let denom = [8, 4, 2, 1]
            .into_iter()
            .find(|&d| w.div_ceil(d) == width && h.div_ceil(d) == height)?;
        let pixels = (width as usize).checked_mul(height as usize)?;
        let size = pixels.checked_mul(info.pixel_format.pixel_bytes())?;
        // Keep at least four of the admitted 12 bytes/pixel for output.
        // MAXMEMORY limits intermediate buffers in whole MiB. Zero is unlimited.
        let memory = (jpeg_coefficient_bytes(&info) + pixels * 8) >> 20;
        if memory == 0 {
            return None;
        }
        let api = Api::get_or_load()?;
        // SAFETY: private handle per decode, unmodified input kept live through
        // tj3Destroy. No caller-owned output is passed until header validation.
        let handle = unsafe { (api.init)(TJINIT_DECOMPRESS) };
        if handle.is_null() {
            return None;
        }
        let _owner = Decompressor(handle, api);
        let progressive = info.coding_process == CodingProcess::DctProgressive;
        let scale = ScalingFactor {
            num: 1,
            denom: denom as c_int,
        };
        unsafe {
            for (param, value) in [
                (TJPARAM_STOPONWARNING, 1),
                (TJPARAM_SAVEMARKERS, 0),
                (TJPARAM_SCANLIMIT, if progressive { MAX_SCANS } else { 1 }),
                (TJPARAM_MAXPIXELS, (w * h) as c_int),
                (TJPARAM_MAXMEMORY, memory as c_int),
            ] {
                if (api.set)(handle, param, value) != 0 {
                    return None;
                }
            }
            if (api.header)(handle, bytes.as_ptr(), bytes.len()) != 0
                || (api.get)(handle, TJPARAM_JPEGWIDTH) != w as c_int
                || (api.get)(handle, TJPARAM_JPEGHEIGHT) != h as c_int
                || (api.get)(handle, TJPARAM_PRECISION) != 8
                || (api.get)(handle, TJPARAM_COLORSPACE) != color
                || (api.get)(handle, TJPARAM_PROGRESSIVE) != c_int::from(progressive)
                // Lossless ignores scaling and could overrun a scaled buffer.
                || (api.get)(handle, TJPARAM_LOSSLESS) != 0
                || (api.scale)(handle, scale) != 0
            {
                return None;
            }
            // SAFETY: pitch 0 packs exactly TJSCALED(width) * channels bytes
            // per row, for TJSCALED(height) rows of 8-bit lossy output.
            let mut data = vec![0; size];
            let result = (api.decode)(
                handle,
                bytes.as_ptr(),
                bytes.len(),
                data.as_mut_ptr(),
                0,
                format,
            );
            (result == 0).then_some(data)
        }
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
    #[ignore = "requires libturbojpeg.so.0 with the TurboJPEG 3.1 API"]
    fn native_odd_dimensions_early_icc_and_memory_bounds() {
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
