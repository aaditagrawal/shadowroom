//! TurboJPEG 3.1+ as an optional system library on Linux.

use super::MAX_SCANS;
use jpeg_decoder::{CodingProcess, ImageInfo, PixelFormat};
use libloading::Library;
use std::{
    ffi::{c_int, c_void},
    sync::OnceLock,
};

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

/// Decodes an image that `Source` admitted, at one over `denom` its size, with
/// at most `memory` MiB of intermediate buffers.
pub(super) fn decode(bytes: &[u8], info: &ImageInfo, denom: u32, memory: usize) -> Option<Vec<u8>> {
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    let (format, color) = match info.pixel_format {
        PixelFormat::RGB24 => (TJPF_RGB, TJCS_YCBCR),
        PixelFormat::L8 => (TJPF_GRAY, TJCS_GRAY),
        _ => return None,
    };
    let size =
        w.div_ceil(denom) as usize * h.div_ceil(denom) as usize * info.pixel_format.pixel_bytes();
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
            (
                TJPARAM_SCANLIMIT,
                if progressive { MAX_SCANS as c_int } else { 1 },
            ),
            (TJPARAM_MAXPIXELS, (w * h) as c_int),
            // Zero would be unlimited; `Source` never passes it.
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
