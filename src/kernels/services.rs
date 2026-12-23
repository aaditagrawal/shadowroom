//! Grouping, theme text, preview preparation and small checks of the remote
//! and background services (`kernels/services/`).
use super::{Kernel, blood};
use crate::grouping::{GroupingMode, GroupingOptions};
use crate::remote::protocol::PhotoKey;

blood! {
    fn sr_group(times: *const i64, times_len: usize, hashes: *const u64, hashes_len: usize, known: *const u8, known_len: usize, order: *const u32, order_len: usize, runs: *const u32, runs_len: usize, mode: u32, gap_ms: u64, distance: u32, neighbours: u32, roots: *mut u32, roots_len: usize) -> i32;
    fn sr_jsonc(src: *const u8, src_len: usize, out: *mut u8, out_len: usize) -> i32;
    fn sr_rgb_from_rgba(src: *const u8, src_len: usize, out: *mut u8, out_len: usize) -> i32;
    fn sr_photo_key_json(head: *const u8, head_len: usize, device: *const u8, device_len: usize, root: *const u8, root_len: usize, volume: *const u8, volume_len: usize, relative: *const u8, relative_len: usize, size: u64, modified: i64, has_companion: u32, companion: *const u8, companion_len: usize, companion_size: u64, companion_modified: i64, out: *mut u8, out_len: usize) -> i32;
}

/// Regroups the stretches of `order` in `runs` and tells whether `roots`
/// changed; see `link_runs` in `src/grouping.rs`. `samples` are the time, hash
/// and hash-known columns.
pub(crate) fn group(
    samples: (&[i64], &[u64], &[u8]),
    order: &[u32],
    runs: &[u32],
    options: GroupingOptions,
    roots: &mut [u32],
) -> Option<bool> {
    static KERNEL: Kernel = Kernel::new("sr_group");
    let (times, hashes, known) = samples;
    let mode = match options.mode {
        GroupingMode::Off => return None,
        GroupingMode::Time => 1,
        GroupingMode::Visual => 2,
        GroupingMode::Burst => 3,
    };
    // SAFETY: each pointer covers its length, and `roots` is a separate
    // exclusive borrow. The kernel checks the lengths and indices.
    KERNEL
        .run(|| unsafe {
            sr_group(
                times.as_ptr(),
                times.len(),
                hashes.as_ptr(),
                hashes.len(),
                known.as_ptr(),
                known.len(),
                order.as_ptr(),
                order.len(),
                runs.as_ptr(),
                runs.len(),
                mode,
                options.gap_ms,
                options.hamming_distance,
                options.max_neighbors as u32,
                roots.as_mut_ptr(),
                roots.len(),
            )
        })
        .map(|code| code == 2)
}

/// Blanks comments and trailing commas; see `normalize_jsonc` in
/// `src/theme.rs`. The inner result is `None` for an unterminated comment.
pub(crate) fn jsonc(json: &str) -> Option<Option<Vec<u8>>> {
    static KERNEL: Kernel = Kernel::new("sr_jsonc");
    if !super::available() {
        return None;
    }
    let mut out = vec![0; json.len()];
    // SAFETY: as for `group`.
    let code = KERNEL
        .run(|| unsafe { sr_jsonc(json.as_ptr(), json.len(), out.as_mut_ptr(), out.len()) })?;
    Some((code == 1).then_some(out))
}

/// Drops the alpha of packed RGBA pixels.
pub(crate) fn rgb_from_rgba(rgba: &[u8]) -> Option<Vec<u8>> {
    static KERNEL: Kernel = Kernel::new("sr_rgb_from_rgba");
    if !super::available() {
        return None;
    }
    let mut out = vec![0; rgba.len() / 4 * 3];
    // SAFETY: as for `group`.
    KERNEL.run(|| unsafe {
        sr_rgb_from_rgba(rgba.as_ptr(), rgba.len(), out.as_mut_ptr(), out.len())
    })?;
    Some(out)
}

/// `head` followed by the compact JSON of `device` and `key`, exactly as
/// serde_json writes them. `None` also for paths that JSON cannot hold.
pub(crate) fn photo_key_json(head: &[u8], device: &str, key: &PhotoKey) -> Option<Vec<u8>> {
    static KERNEL: Kernel = Kernel::new("sr_photo_key_json");
    if !super::available() {
        return None;
    }
    let relative = key.relative_path.to_str()?;
    let companion = match &key.companion_path {
        Some(path) => path.to_str()?,
        None => "",
    };
    let text = [device, &key.root_id, &key.volume_id, relative, companion];
    let mut out =
        Vec::with_capacity(head.len() + text.map(str::len).iter().sum::<usize>() * 6 + 256);
    // SAFETY: as for `group`. The kernel only writes to `out`, and fills the
    // length it returns.
    let length = KERNEL.run(|| unsafe {
        sr_photo_key_json(
            head.as_ptr(),
            head.len(),
            device.as_ptr(),
            device.len(),
            key.root_id.as_ptr(),
            key.root_id.len(),
            key.volume_id.as_ptr(),
            key.volume_id.len(),
            relative.as_ptr(),
            relative.len(),
            key.size_bytes,
            key.modified_at,
            key.companion_path.is_some().into(),
            companion.as_ptr(),
            companion.len(),
            key.companion_size_bytes,
            key.companion_modified_at,
            out.as_mut_ptr(),
            out.capacity(),
        )
    })?;
    if length == 1 {
        return None;
    }
    unsafe { out.set_len(length as usize) };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{grouping::*, model::Photo, remote::protocol};

    /// Repeatable random numbers.
    struct Random(u64);
    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, end: usize) -> usize {
            (self.next() % end as u64) as usize
        }
        fn pick<T: Clone>(&mut self, from: &[T]) -> T {
            from[self.below(from.len())].clone()
        }
    }

    fn photos(random: &mut Random, count: usize) -> Vec<Photo> {
        let spacing = random.pick(&[1usize, 400, 3000, 60_000]);
        let mut time = random.pick(&[0i64, i64::MIN / 2, 1_700_000_000_000]);
        let mut scene = random.next();
        (0..count)
            .map(|id| {
                time += random.below(spacing) as i64;
                if random.below(20) == 0 {
                    scene = random.next();
                }
                let known = random.below(4) != 0;
                let noise = (0..random.below(14)).fold(0, |bits, _| bits | 1 << random.below(64));
                let odd = random.pick(&[i64::MIN, i64::MAX, 0]);
                Photo {
                    id: 7 + id as i64 * 3,
                    folder: random.pick(&["a", "b"]).into(),
                    captured_at: Some(if random.below(200) == 0 { odd } else { time }),
                    capture_time_kind: "offset".into(),
                    dhash: known.then_some(scene ^ noise),
                    ..Photo::default()
                }
            })
            .collect()
    }

    #[test]
    fn grouping_matches_rust() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        for round in 0..600 {
            let count = random.pick(&[0, 1, 2, 3, 40, 300, if round % 50 == 0 { 5000 } else { 9 }]);
            let photos = photos(&mut random, count);
            let options = GroupingOptions {
                mode: random.pick(&[
                    GroupingMode::Time,
                    GroupingMode::Visual,
                    GroupingMode::Burst,
                ]),
                gap_ms: random.pick(&[0, 1, 1500, 60_000, u64::MAX]),
                hamming_distance: random.pick(&[0, 10, 64, u32::MAX]),
                max_neighbors: random.pick(&[0, 1, 32, 256, usize::MAX]),
            };
            let samples = GroupSamples::new(photos.iter());
            let mut roots: Vec<_> = (0..count as u32).collect();
            let mut expected = roots.clone();
            let capped = GroupingOptions {
                hamming_distance: options.hamming_distance.min(64),
                max_neighbors: options.max_neighbors.clamp(1, 256),
                ..options
            };
            let runs = samples.runs();
            let changed = link_runs(&samples, &runs, options, &mut roots);
            assert_eq!(
                changed,
                link_runs_in_rust(&samples, &runs, capped, &mut expected)
            );
            assert_eq!(roots, expected, "{options:?}");
            assert!(!link_runs(&samples, &runs, options, &mut roots));
        }
    }

    #[test]
    fn grouping_refuses_columns_that_do_not_fit() {
        if !crate::kernels::available() {
            return;
        }
        let options = GroupingOptions {
            mode: GroupingMode::Burst,
            ..Default::default()
        };
        let columns: (&[i64], &[u64], &[u8]) = (&[1, 2], &[0, 0], &[1, 1]);
        crate::kernels::refusing(|| {
            assert_eq!(group(columns, &[0, 9], &[0, 2], options, &mut [0, 1]), None);
            assert_eq!(group(columns, &[0, 1], &[0, 3], options, &mut [0, 1]), None);
        });
    }

    #[test]
    fn jsonc_matches_rust() {
        let mut random = Random(0x1234_5678_9abc_def1);
        let pieces = [
            "/",
            "*",
            "//",
            "/*",
            "*/",
            "\"",
            "\\",
            ",",
            "}",
            "]",
            "{",
            "[",
            "\n",
            "\r",
            " ",
            "\t",
            "\u{c}",
            "é",
            "日本",
            "\u{2028}",
            "a",
            "1",
            ":",
            "\u{feff}",
            "text text text text text text",
        ];
        for _ in 0..20_000 {
            let text: String = (0..random.below(40))
                .map(|_| random.pick(&pieces))
                .collect();
            let input = text.trim_start_matches('\u{feff}');
            let expected = crate::theme::normalize_jsonc_in_rust(input);
            let actual = crate::theme::normalize_jsonc(&text);
            match (expected, actual) {
                (Ok(expected), Ok(actual)) => assert_eq!(expected, actual, "{text:?}"),
                (Err(expected), Err(actual)) => {
                    assert_eq!(expected.to_string(), actual.to_string(), "{text:?}")
                }
                (expected, actual) => panic!("{text:?}: {expected:?} and {actual:?}"),
            }
        }
    }

    #[test]
    fn photo_key_text_is_what_serde_writes() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = Random(0xfeed_beef_cafe_f00d);
        let every: String = (0..=0x7fu8).map(char::from).collect();
        let pieces = [
            every.as_str(),
            "a",
            "DSC_0001.NEF",
            "/",
            "\"",
            "\\",
            "\u{1f}",
            "\u{8}",
            "\u{7f}",
            "é",
            "日本",
            "🦀",
            "\u{2028}",
            "\n",
            "2026-12-23 Wedding at the river",
        ];
        for round in 0..5000 {
            let mut text =
                || -> String { (0..random.below(6)).map(|_| random.pick(&pieces)).collect() };
            let (device, root_id, volume_id, relative, companion) =
                (text(), text(), text(), text(), text());
            let mut number = || random.pick(&[0, 9, 10, u64::MAX, 1 << 63, 24_000_000]);
            let key = PhotoKey {
                root_id,
                volume_id,
                relative_path: relative.into(),
                size_bytes: number(),
                modified_at: number() as i64,
                companion_path: (round % 2 == 0).then(|| companion.into()),
                companion_size_bytes: number(),
                companion_modified_at: number() as i64,
            };
            let mut expected =
                serde_json::to_vec(&(protocol::PROTOCOL_VERSION, &device, &key)).unwrap();
            expected.pop();
            let head = format!("[{},", protocol::PROTOCOL_VERSION);
            assert_eq!(
                photo_key_json(head.as_bytes(), &device, &key),
                Some(expected)
            );
        }
    }

    #[test]
    fn rgb_matches_rust() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = Random(0x0dd_ba11);
        for pixels in (0..200).chain([4095, 4096, 4097, 100_003]) {
            let rgba: Vec<_> = (0..pixels * 4).map(|_| random.next() as u8).collect();
            let expected: Vec<_> = rgba.chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            assert_eq!(rgb_from_rgba(&rgba), Some(expected));
        }
    }
}
