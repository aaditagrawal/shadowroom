//! JPEG decoding and the walk over marker segments (`kernels/jpeg/`).
use super::{Kernel, blood};

blood! {
    fn sr_jpeg_decode(src: *const u8, src_len: usize, width: u32, height: u32, channels: u32, reduction: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_jpeg_segments(src: *const u8, src_len: usize, out: *mut u32, out_len: usize) -> i32;
}

/// Decodes a baseline or progressive JPEG of `source` size at one over
/// `reduction` (1, 2, 4 or 8) to packed gray or RGB, with the exact pixels of
/// libjpeg-turbo. `None` for files that are damaged in any way libjpeg would
/// mention, and for the rare kinds it leaves to others.
pub(crate) fn decode(
    bytes: &[u8],
    source: (u32, u32),
    channels: usize,
    reduction: u32,
) -> Option<Vec<u8>> {
    if !super::available() {
        return None;
    }
    let (code, out) = run(bytes, source, channels, reduction);
    (code == Some(1)).then_some(out)
}

fn run(
    bytes: &[u8],
    source: (u32, u32),
    channels: usize,
    reduction: u32,
) -> (Option<i32>, Vec<u8>) {
    static KERNEL: Kernel = Kernel::new("sr_jpeg_decode");
    let width = source.0.div_ceil(reduction) as usize;
    let height = source.1.div_ceil(reduction) as usize;
    let mut out = vec![0; width * height * channels];
    // SAFETY: both pointers cover the lengths passed with them, `out` is
    // exclusively ours, and the kernel checks its length against the size.
    let code = KERNEL.run(|| unsafe {
        sr_jpeg_decode(
            bytes.as_ptr(),
            bytes.len(),
            source.0,
            source.1,
            channels as u32,
            reduction,
            out.as_mut_ptr(),
            out.len(),
        )
    });
    (code, out)
}

/// More segments than photos have. Longer lists go to the Rust walk.
const SEGMENTS: usize = 256;

/// Calls `segment` like `media::walk_jpeg_segments`, or returns false before
/// the first call.
pub(crate) fn segments(bytes: &[u8], segment: &mut impl FnMut(u8, &[u8])) -> bool {
    static KERNEL: Kernel = Kernel::new("sr_jpeg_segments");
    if !super::available() {
        return false;
    }
    let mut list = [0u32; 1 + 3 * SEGMENTS];
    // SAFETY: both pointers cover the lengths passed with them.
    let code = KERNEL.run(|| unsafe {
        sr_jpeg_segments(bytes.as_ptr(), bytes.len(), list.as_mut_ptr(), list.len())
    });
    if code != Some(1) {
        return false;
    }
    for entry in list[1..].chunks_exact(3).take(list[0] as usize) {
        let from = entry[1] as usize;
        segment(entry[0] as u8, &bytes[from..from + entry[2] as usize]);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernels::available;

    const SIZE: (u32, u32) = (139, 93);

    /// Name, file, channels, and FNV-1a of what libjpeg-turbo 3.1.4 decodes at
    /// 1/1, 1/2, 1/4 and 1/8.
    const FILES: [(&str, &[u8], usize, [u64; 4]); 8] = [
        (
            "444",
            include_bytes!("jpeg/444.jpg"),
            3,
            [
                0x85d7c174500e3b5b,
                0xed186b1ab30325d8,
                0x6c2fc7013d19f808,
                0xcddde5cef3277ed3,
            ],
        ),
        (
            "420",
            include_bytes!("jpeg/420.jpg"),
            3,
            [
                0x6170a910952c40cd,
                0xced9d61985710d0d,
                0x30bd246d4cfd4dc1,
                0x86df0edd634c3ad4,
            ],
        ),
        (
            "420-restart",
            include_bytes!("jpeg/420-restart.jpg"),
            3,
            [
                0xe6d6f841cab871f2,
                0x28ce96eee9c70d2d,
                0x0d91d4620f397043,
                0xfb6235ff5efdd751,
            ],
        ),
        (
            "422",
            include_bytes!("jpeg/422.jpg"),
            3,
            [
                0x715e48b71e467019,
                0x898de8bee4e786bc,
                0xe07255640dea8d8c,
                0xa23ad25fdddc6b64,
            ],
        ),
        (
            "440",
            include_bytes!("jpeg/440.jpg"),
            3,
            [
                0xba227b306a9936c9,
                0x2aa8b4d1faf3dfee,
                0xd6da719b8ed2840a,
                0x3b9f94659063eff2,
            ],
        ),
        (
            "411",
            include_bytes!("jpeg/411.jpg"),
            3,
            [
                0xd3c4b10ee888bdbf,
                0x570b2d0ef1b14d42,
                0x3e3a2a4ea7114798,
                0xd10308eec666fbce,
            ],
        ),
        (
            "420-progressive",
            include_bytes!("jpeg/420-progressive.jpg"),
            3,
            [
                0xdc713dd60b68da9c,
                0xe1d1326ed6239008,
                0xf33555166415d6b1,
                0xc495652fed420c28,
            ],
        ),
        (
            "gray-progressive",
            include_bytes!("jpeg/gray-progressive.jpg"),
            1,
            [
                0x04659ad7fa4568fa,
                0xd8390017d45a3f56,
                0x67318ebda261bf1f,
                0xa9dffcb6d2520179,
            ],
        ),
    ];

    fn hash(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as usize % limit
        }

        /// Cuts, flips, overwrites, drops or inserts a few bytes.
        fn damage(&mut self, bytes: &mut Vec<u8>) {
            let at = self.below(bytes.len());
            match self.below(5) {
                0 => bytes.truncate(at),
                1 => bytes[at] ^= 1 << self.below(8),
                2 => bytes[at] = self.below(256) as u8,
                3 => drop(bytes.drain(at..(at + 1 + self.below(8)).min(bytes.len()))),
                _ => bytes.insert(at, [0, 0xff, 0xd9, 0xd0, 0xda][self.below(5)]),
            }
        }
    }

    #[test]
    fn decodes_every_sampling_and_scale_like_libjpeg_turbo() {
        if !available() {
            return;
        }
        for (name, bytes, channels, hashes) in FILES {
            for (reduction, expected) in [1, 2, 4, 8].into_iter().zip(hashes) {
                let pixels = decode(bytes, SIZE, channels, reduction).expect(name);
                assert_eq!(hash(&pixels), expected, "{name} at 1/{reduction}");
            }
            // The caller's idea of the image must match the file.
            assert!(decode(bytes, (SIZE.0 + 1, SIZE.1), channels, 1).is_none());
            assert!(decode(bytes, SIZE, 4 - channels, 1).is_none());
        }
    }

    #[test]
    fn refuses_damaged_files_without_failing() {
        if !available() {
            return;
        }
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        for (name, original, channels, _) in FILES {
            for length in (0..original.len()).step_by(97) {
                let (code, _) = run(&original[..length], SIZE, channels, 8);
                assert!(code.is_some_and(|code| code > 1), "{name} cut at {length}");
            }
            for _ in 0..400 {
                let mut bytes = original.to_vec();
                for _ in 0..1 + random.below(3) {
                    if !bytes.is_empty() {
                        random.damage(&mut bytes);
                    }
                }
                let reduction = 1 << random.below(4);
                let (code, _) = run(&bytes, SIZE, channels, reduction);
                assert!(code.is_some(), "{name}");
            }
        }
    }

    #[test]
    fn segments_match_the_rust_walk() {
        if !available() {
            return;
        }
        let compare = |bytes: &[u8]| {
            let mut kernel = Vec::new();
            let mut rust = Vec::new();
            assert!(segments(bytes, &mut |marker, payload: &[u8]| {
                kernel.push((marker, payload.as_ptr(), payload.len()))
            }));
            crate::media::walk_jpeg_segments(bytes, |marker, payload| {
                rust.push((marker, payload.as_ptr(), payload.len()))
            });
            assert_eq!(kernel, rust);
        };
        let mut random = Random(0x2545_f491_4f6c_dd1d);
        for (_, original, ..) in FILES {
            compare(original);
            for _ in 0..2_000 {
                let mut bytes = original.to_vec();
                for _ in 0..1 + random.below(4) {
                    if !bytes.is_empty() {
                        random.damage(&mut bytes);
                    }
                }
                compare(&bytes);
            }
        }
        // Dense markers, so that every branch meets every other.
        for length in 0..3_000 {
            let mut bytes = vec![0xff, 0xd8];
            bytes.extend((0..length % 150).map(|_| {
                [
                    0xff, 0xff, 0xff, 0, 1, 2, 3, 0xda, 0xd0, 0xd7, 0xd9, 0xe1, 9,
                ][random.below(13)]
            }));
            compare(&bytes);
        }
        // More than the list holds.
        let many = [&[0xff, 0xd8][..], &[0xff, 0xe1, 0, 2].repeat(SEGMENTS + 1)].concat();
        assert!(!segments(&many, &mut |_, _: &[u8]| panic!("called")));
    }
}
