//! The preview disk cache's pixel format (`kernels/cachepng/`).
use super::{Kernel, available, blood};

blood! {
    fn sr_pack_pixels(src: *const u8, src_len: usize, width: u32, alpha: u32, out: *mut u8, out_len: usize, size: *mut u64, size_len: usize) -> i32;
    fn sr_unpack_pixels(src: *const u8, src_len: usize, width: u32, height: u32, out: *mut u8, out_len: usize) -> i32;
}

/// `media::packed::pack` for whole, nonempty RGBA rows.
pub(crate) fn pack(rgba: &[u8], width: usize) -> Option<Vec<u8>> {
    static KERNEL: Kernel = Kernel::new("sr_pack_pixels");
    if !available() {
        return None;
    }
    let width32 = u32::try_from(width).ok()?;
    // Zeroed pages come from the system untouched, so only the used part of
    // this worst-case buffer costs memory.
    let mut out = vec![0; crate::media::packed::packed_bound(width, rgba.len() / width / 4)];
    let mut size = [0u64];
    // Nearly every photo is opaque, so try that before looking at alpha.
    for alpha in [0, 1] {
        // SAFETY: each pointer covers its length and the outputs are separate
        // exclusive borrows.
        let code = KERNEL.run(|| unsafe {
            sr_pack_pixels(
                rgba.as_ptr(),
                rgba.len(),
                width32,
                alpha,
                out.as_mut_ptr(),
                out.len(),
                size.as_mut_ptr(),
                size.len(),
            )
        })?;
        if code == 1 {
            out.truncate(size[0] as usize);
            return Some(out);
        }
    }
    None
}

/// `media::packed::unpack`: `Some(None)` when `packed` is not that image.
#[allow(clippy::option_option)]
pub(crate) fn unpack(packed: &[u8], width: usize, height: usize) -> Option<Option<Vec<u8>>> {
    static KERNEL: Kernel = Kernel::new("sr_unpack_pixels");
    if !available() {
        return None;
    }
    let (width32, height32) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let size = width.checked_mul(height)?.checked_mul(4)?;
    let mut out = vec![0; size];
    // SAFETY: as for `pack`.
    let code = KERNEL.run(|| unsafe {
        sr_unpack_pixels(
            packed.as_ptr(),
            packed.len(),
            width32,
            height32,
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    Some((code == 1).then_some(out))
}

#[cfg(test)]
mod tests {
    use super::super::pixels::tests::{rgba, samples};
    use super::super::{available, in_rust};
    use crate::media::packed::{pack, packed_bound, unpack};
    use rand::{Rng, SeedableRng, rngs::StdRng};

    /// Unpacks with both implementations, which must agree on the outcome.
    fn unpack_both(packed: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
        let result = unpack(packed, width, height);
        let rust = in_rust(|| unpack(packed, width, height));
        assert!(result == rust, "{width}x{height}, {} bytes", packed.len());
        result
    }

    #[test]
    fn both_implementations_write_and_read_the_same_bytes() {
        let mut rng = StdRng::seed_from_u64(6);
        for round in 0..3000 {
            let width = if round < 400 {
                round / 4 + 1
            } else {
                rng.random_range(1..500)
            };
            let height = rng.random_range(1..12);
            let pixels = rgba(&mut rng, width * height, round % 4 != 0);
            let packed = pack(&pixels, width);
            assert!(
                packed == in_rust(|| pack(&pixels, width)),
                "{width}x{height}"
            );
            assert!(packed.len() <= packed_bound(width, height));
            assert!(unpack_both(&packed, width, height) == Some(pixels));
        }
    }

    #[test]
    fn damaged_pixels_are_refused_alike_and_never_fail() {
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..600 {
            let (width, height) = (rng.random_range(1..80), rng.random_range(1..12));
            let opaque = rng.random();
            let packed = pack(&rgba(&mut rng, width * height, opaque), width);
            for length in [0, 1, 2, 32, 33, 34, packed.len() / 2, packed.len() - 1] {
                let cut = &packed[..length.min(packed.len() - 1)];
                assert!(unpack_both(cut, width, height).is_none());
            }
            let mut longer = packed.clone();
            longer.push(0);
            assert!(unpack_both(&longer, width, height).is_none());
            for _ in 0..20 {
                let mut damaged = packed.clone();
                for _ in 0..rng.random_range(1..4) {
                    let at = rng.random_range(0..damaged.len());
                    damaged[at] = rng.random();
                }
                unpack_both(&damaged, width, height);
                unpack_both(&damaged, rng.random_range(1..90), rng.random_range(1..20));
            }
            let mut noise = samples(&mut rng, packed.len());
            noise[0] = 3 + noise[0] % 2;
            unpack_both(&noise, width, height);
            // A small file cannot claim a large image.
            unpack_both(&packed, 0, height);
            unpack_both(&packed, width, 0);
            assert!(unpack_both(&packed, 2560, 2560).is_none());
        }
        // Refusals are answers, not failures that would switch the kernel off.
        #[cfg(blood_kernels)]
        if available() {
            let mut out = [0; 4];
            // SAFETY: both pointers cover their lengths.
            let code =
                unsafe { super::sr_unpack_pixels([9; 40].as_ptr(), 40, 1, 1, out.as_mut_ptr(), 4) };
            assert_eq!(code, 2);
        }
        let _ = available();
    }
}
