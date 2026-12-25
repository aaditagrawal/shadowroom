//! Lossless pixels for the preview disk cache. The format is described with the
//! Rust version in `shadowroom_reference::packed`.
use crate::kernels::cachepng as kernel;
use shadowroom_reference::packed as reference;
pub(crate) use shadowroom_reference::packed::packed_bound;

/// Packs tightly packed RGBA rows. `rgba` must hold whole, nonempty rows.
pub(crate) fn pack(rgba: &[u8], width: usize) -> Vec<u8> {
    assert!(width > 0 && rgba.len().is_multiple_of(width * 4));
    kernel::pack(rgba, width).unwrap_or_else(|| reference::pack(rgba, width))
}

/// Unpacks [`pack`]'s output into RGBA. `None` when it does not describe
/// exactly `width` x `height` pixels.
pub(crate) fn unpack(packed: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    kernel::unpack(packed, width, height)
        .unwrap_or_else(|| reference::unpack(packed, width, height))
}
