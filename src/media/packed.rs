//! Lossless pixels for the preview disk cache, built to be packed and unpacked
//! much faster than PNG at about the same size.
//!
//! The first byte is the number of stored channels: 3 when every pixel is
//! opaque, otherwise 4. Rows follow, then [`TRAILER`] zero bytes, so a reader
//! can load whole words near the end.
//!
//! A pixel is predicted as `left + above - above_left`, all in bytes that wrap.
//! Outside the image every pixel counts as opaque black, except that the first
//! pixel of a row is predicted from the one above it alone. The differences of
//! eight neighbours in one channel form a group. A group is folded so small
//! differences of either sign are small numbers, and stored with as many bits
//! per pixel as its largest one needs: eight fields of `bits` bits, lowest
//! first, are exactly `bits` bytes. The last group of a row is padded with
//! zeros.
//!
//! Every row starts with the group codes, four bits each: one byte per channel
//! (green, red, blue, alpha) for each pair of groups, first group in the low
//! half. Codes 0 to 7 are that many bits and 15 is eight. Codes 8 to 14 are 0
//! to 6 bits, and the group holds differences from green's differences, which
//! are usually smaller for red and blue. The packed groups follow in the order
//! of their codes: all channels of the first eight pixels, then of the next.
//!
//! `kernels/cachepng/packed.blood` reads and writes the same bytes.
use crate::kernels::cachepng as kernel;

pub(crate) const TRAILER: usize = 32;
/// Bytes to interleave RGBA from: green comes first in the stream.
const ORDER: [usize; 4] = [1, 0, 2, 3];
const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const ONES: u64 = 0x0101_0101_0101_0101;

/// The most bytes [`pack`] can produce.
pub(crate) fn packed_bound(width: usize, height: usize) -> usize {
    1 + height * (width.div_ceil(16) * 4 + width.div_ceil(8) * 32) + TRAILER
}

/// Packs tightly packed RGBA rows. `rgba` must hold whole, nonempty rows.
pub(crate) fn pack(rgba: &[u8], width: usize) -> Vec<u8> {
    assert!(width > 0 && rgba.len().is_multiple_of(width * 4));
    if let Some(packed) = kernel::pack(rgba, width) {
        return packed;
    }
    let opaque = rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255);
    let channels = if opaque { 3 } else { 4 };
    // Unused capacity stays untouched, so it costs no memory.
    let mut out = Vec::with_capacity(packed_bound(width, rgba.len() / (width * 4)));
    out.push(channels as u8);
    let stride = width * 4;
    let blank = [0, 0, 0, 255].repeat(width);
    let mut above = blank.as_slice();
    // Differences from the row above, then from the left. Padded to a group.
    let mut rows = vec![0u8; width.next_multiple_of(8) * 4];
    let mut differences = rows.clone();
    for row in rgba.chunks_exact(stride) {
        for ((to, &a), &b) in rows.iter_mut().zip(row).zip(above) {
            *to = a.wrapping_sub(b);
        }
        differences[..4].copy_from_slice(&rows[..4]);
        for ((to, &a), &b) in differences[4..stride]
            .iter_mut()
            .zip(&rows[4..stride])
            .zip(&rows[..stride - 4])
        {
            *to = a.wrapping_sub(b);
        }
        let codes = out.len();
        out.resize(codes + width.div_ceil(16) * channels, 0);
        for (group, pixels) in differences.as_chunks::<32>().0.iter().enumerate() {
            let mut planes = [0u64; 4];
            for (plane, &offset) in planes[..channels].iter_mut().zip(&ORDER) {
                *plane = u64::from_le_bytes(std::array::from_fn(|i| pixels[i * 4 + offset]));
            }
            let green = planes[0];
            for (channel, &plane) in planes[..channels].iter().enumerate() {
                let mut folded = fold(plane);
                let mut bits = width_of(folded);
                let mut code = if bits == 8 { 15 } else { bits };
                if channel == 1 || channel == 2 {
                    let related = fold(subtract(plane, green));
                    let fewer = width_of(related);
                    if fewer < bits && fewer < 7 {
                        (folded, bits, code) = (related, fewer, fewer + 8);
                    }
                }
                out[codes + group / 2 * channels + channel] |= (code as u8) << (group % 2 * 4);
                let packed = squeeze(folded, bits);
                out.extend_from_slice(&packed.to_le_bytes()[..bits as usize]);
            }
        }
        above = row;
    }
    out.resize(out.len() + TRAILER, 0);
    out
}

/// Unpacks [`pack`]'s output into RGBA. `None` when it does not describe
/// exactly `width` x `height` pixels.
pub(crate) fn unpack(packed: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    if let Some(result) = kernel::unpack(packed, width, height) {
        return result;
    }
    let channels = usize::from(*packed.first()?);
    if !(3..=4).contains(&channels) {
        return None;
    }
    let stride = width * 4;
    let codes_len = width.div_ceil(16) * channels;
    // Each row holds at least its codes: do not allocate for a forged size.
    if packed.len() < 1 + TRAILER + codes_len.checked_mul(height)? {
        return None;
    }
    let mut out = vec![0u8; stride.checked_mul(height)?];
    let mut above = [0, 0, 0, 255].repeat(width);
    let mut at = 1;
    for row in out.chunks_exact_mut(stride) {
        let codes = packed.get(at..at + codes_len)?;
        at += codes_len;
        let mut left = [0u8; 4];
        for (group, (pixels, above)) in row.chunks_mut(32).zip(above.chunks(32)).enumerate() {
            // Loading whole words is safe while a trailer's worth is left.
            if at + TRAILER > packed.len() {
                return None;
            }
            let mut planes = [0u64; 4];
            for channel in 0..channels {
                let code = codes[group / 2 * channels + channel] >> (group % 2 * 4) & 15;
                let bits = match code {
                    15 => 8,
                    8.. => u32::from(code) - 8,
                    _ => code.into(),
                };
                let word = u64::from_le_bytes(packed[at..at + 8].try_into().unwrap());
                at += bits as usize;
                planes[channel] = unfold(spread(word, bits));
                if (8..15).contains(&code) && (channel == 1 || channel == 2) {
                    planes[channel] = add(planes[channel], planes[0]);
                }
            }
            let planes = planes.map(u64::to_le_bytes);
            for (i, (pixel, above)) in pixels
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(above.as_chunks::<4>().0)
                .enumerate()
            {
                for (plane, &offset) in planes.iter().zip(&ORDER) {
                    left[offset] = left[offset].wrapping_add(plane[i]);
                    pixel[offset] = left[offset].wrapping_add(above[offset]);
                }
            }
        }
        above.copy_from_slice(row);
    }
    (at + TRAILER == packed.len()).then_some(out)
}

/// Adds bytes without carrying into the next one.
fn add(a: u64, b: u64) -> u64 {
    ((a & LOW) + (b & LOW)) ^ ((a ^ b) & !LOW)
}

fn subtract(a: u64, b: u64) -> u64 {
    ((a | !LOW) - (b & LOW)) ^ ((a ^ !b) & !LOW)
}

/// Maps the signed bytes 0, -1, 1, -2, ... to 0, 1, 2, 3, ...
fn fold(v: u64) -> u64 {
    ((v & LOW) << 1) ^ (((v >> 7) & ONES) * 255)
}

fn unfold(v: u64) -> u64 {
    ((v >> 1) & LOW) ^ ((v & ONES) * 255)
}

/// Bits the largest byte needs.
fn width_of(v: u64) -> u32 {
    let v = v | v >> 32;
    let v = v | v >> 16;
    let v = v | v >> 8;
    u32::BITS - (v as u32 & 255).leading_zeros()
}

/// Closes the gaps between eight bytes that use `bits` bits each.
fn squeeze(v: u64, bits: u32) -> u64 {
    let gap = 8 - bits;
    let v = (v & 0x00ff_00ff_00ff_00ff) | (v & 0xff00_ff00_ff00_ff00) >> gap;
    let v = (v & 0x0000_ffff_0000_ffff) | (v & 0xffff_0000_ffff_0000) >> (2 * gap);
    (v & 0xffff_ffff) | (v & 0xffff_ffff_0000_0000) >> (4 * gap)
}

/// Undoes [`squeeze`]. Higher bits of `v` belong to other groups.
fn spread(v: u64, bits: u32) -> u64 {
    let mask = |unit: u32, every: u64| ((1u64 << (bits * unit)) - 1) * every;
    let four = mask(4, 1);
    let v = (v & four) | (v >> (bits * 4) & four) << 32;
    let two = mask(2, 0x1_0000_0001);
    let v = (v & two) | (v >> (bits * 2) & two) << 16;
    let one = mask(1, 0x0001_0001_0001_0001);
    (v & one) | (v >> bits & one) << 8
}
