//! Catalog rows, snapshot order, scopes and sidecars (`kernels/catalog/`).
use super::{Kernel, available, blood};
use crate::model::{ColorLabel, Flag, Photo, PhotoDecision, PhotoSource, RemoteSource};
use crate::sidecar::{Sidecar, SidecarDecision};
use std::path::PathBuf;

blood! {
    fn sr_photo_rows(json: *const u8, json_len: usize, ends: *const u32, ends_len: usize, rows: *mut u64, rows_len: usize) -> i32;
    fn sr_snapshot_order(times: *const i64, times_len: usize, order: *mut u32, order_len: usize) -> i32;
    fn sr_path_order(text: *const u8, text_len: usize, ends: *const u64, ends_len: usize, ids: *const i64, ids_len: usize, runs: *const u32, runs_len: usize, order: *mut u32, order_len: usize) -> i32;
    fn sr_folder_in_tree(folder: *const u8, folder_len: usize, root: *const u8, root_len: usize, tree: *const u8, tree_len: usize) -> i32;
    fn sr_xmp_parse(xml: *const u8, xml_len: usize, out: *mut i32, out_len: usize) -> i32;
    fn sr_xmp_render(rating: u32, flag: u32, label: u32, trashed: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_decision_text(rating: u32, flag: u32, label: u32, trashed: u32, out: *mut u8, out_len: usize) -> i32;
    fn sr_capture_text(millis: i64, offset: *const u8, offset_len: usize, zone: u32, short: u32, out: *mut u8, out_len: usize) -> i32;
}

#[cfg(test)]
pub(crate) use super::in_rust;

/// Words per row of `sr_photo_rows`, and the zero bytes it needs after the JSON.
const ROW: usize = 40;
const PADDING: usize = 32;
const REMOTE: usize = 29;

/// Metadata JSON waiting to be parsed. Crossing into Blood once per batch and
/// keeping the buffers makes a row cost little more than its strings.
#[derive(Default)]
pub(crate) struct PhotoRows {
    json: String,
    ends: Vec<u32>,
    rows: Vec<u64>,
}

impl PhotoRows {
    pub(crate) fn push(&mut self, json: &str) {
        self.json.push_str(json);
        self.ends.push(self.json.len() as u32);
    }
    pub(crate) fn is_full(&self) -> bool {
        self.ends.len() >= 128 || self.json.len() >= 128 * 1024
    }
    /// Parses every waiting row in order. serde reads the rows Blood refuses
    /// and reports the ones that are malformed.
    pub(crate) fn finish(&mut self, mut each: impl FnMut(Photo)) -> serde_json::Result<()> {
        static KERNEL: Kernel = Kernel::new("sr_photo_rows");
        let rows = self.ends.len();
        self.rows.resize(rows * ROW, 0);
        let length = self.json.len();
        self.json.extend([0 as char; PADDING]);
        // SAFETY: each pointer covers its length, and `rows` is a separate
        // exclusive borrow.
        let parsed = length <= u32::MAX as usize - PADDING
            && KERNEL
                .run(|| unsafe {
                    sr_photo_rows(
                        self.json.as_ptr(),
                        self.json.len(),
                        self.ends.as_ptr(),
                        rows,
                        self.rows.as_mut_ptr(),
                        self.rows.len(),
                    )
                })
                .is_some();
        let mut start = 0;
        let mut result = Ok(());
        for (&end, words) in self.ends.iter().zip(self.rows.as_chunks::<ROW>().0) {
            let end = end as usize;
            let read = parsed.then(|| photo(&self.json, words)).flatten();
            match read.map_or_else(|| serde_json::from_str(&self.json[start..end]), Ok) {
                Ok(photo) => each(photo),
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
            start = end;
        }
        self.json.clear();
        self.ends.clear();
        result
    }
}

/// Builds the photo described by one row of `sr_photo_rows`.
fn photo(json: &str, words: &[u64; ROW]) -> Option<Photo> {
    if words[0] != 1 {
        return None;
    }
    let present = |bit: usize| words[ROW - 1] >> bit & 1 != 0;
    let text = |word: usize| {
        let (start, length) = (words[word] as u32 as usize, (words[word] >> 32) as usize);
        json.get(start..start + length).map(str::to_owned)
    };
    let maybe = |word: usize| -> Option<Option<String>> {
        if present(word - 1) {
            text(word).map(Some)
        } else {
            Some(None)
        }
    };
    let number = |word: usize| present(word - 1).then_some(words[word]);
    let source = if present(32) {
        PhotoSource::Remote(RemoteSource {
            device_id: text(REMOTE)?,
            root_id: text(REMOTE + 1)?,
            volume_id: text(REMOTE + 2)?,
            relative_path: text(REMOTE + 3)?.into(),
            size_bytes: words[REMOTE + 4],
            modified_at: words[REMOTE + 5] as i64,
            companion_path: if present(33 + 6) {
                Some(text(REMOTE + 6)?.into())
            } else {
                None
            },
            companion_size_bytes: words[REMOTE + 7],
            companion_modified_at: words[REMOTE + 8] as i64,
            available: present(33 + 9),
        })
    } else {
        PhotoSource::Local
    };
    Some(Photo {
        source,
        id: words[2] as i64,
        path: text(3)?.into(),
        filename: text(4)?,
        folder: text(5)?,
        // Decisions have columns of their own, which always replace these.
        rating: 0,
        flag: Flag::None,
        label: ColorLabel::None,
        trashed: false,
        width: words[10] as u32,
        height: words[11] as u32,
        captured_at: number(12).map(|n| n as i64),
        captured_offset: maybe(13)?,
        capture_time_kind: text(14)?,
        metadata_version: words[15] as u32,
        camera: text(16)?,
        lens: text(17)?,
        iso: number(18).map(|n| n as u32),
        aperture: number(19).map(f64::from_bits),
        shutter: text(20)?,
        focal_length: number(21).map(f64::from_bits),
        orientation: words[22] as u32,
        size_bytes: words[23],
        modified_at: words[24] as i64,
        companion_path: maybe(25)?.map(PathBuf::from),
        dhash: number(26),
        companion_size_bytes: words[27],
        companion_modified_at: words[28] as i64,
    })
}

/// Positions of `photos` in snapshot order.
pub(crate) fn snapshot_order(photos: &[Photo]) -> Option<Vec<u32>> {
    static TIMES: Kernel = Kernel::new("sr_snapshot_order");
    static PATHS: Kernel = Kernel::new("sr_path_order");
    if !available() || photos.len() > u32::MAX as usize {
        return None;
    }
    let time = |photo: &Photo| photo.captured_at.unwrap_or(photo.modified_at);
    let times: Vec<i64> = photos.iter().map(time).collect();
    let mut order = vec![0u32; photos.len()];
    // SAFETY: each pointer covers its length and `order` is exclusively ours.
    let code = TIMES.run(|| unsafe {
        sr_snapshot_order(times.as_ptr(), times.len(), order.as_mut_ptr(), order.len())
    })?;
    if code == 1 {
        return Some(order);
    }
    // Paths decide only between photos taken at the same time, so read no others.
    let (mut text, mut ends, mut ids) = (Vec::new(), Vec::new(), Vec::new());
    let (mut runs, mut places) = (Vec::new(), Vec::new());
    let mut start = 0;
    for run in order.chunk_by(|&a, &b| times[a as usize] == times[b as usize]) {
        if run.len() > 1 {
            for &i in run {
                let photo = &photos[i as usize];
                text.extend_from_slice(photo.path.as_os_str().as_encoded_bytes());
                ends.push(text.len() as u64);
                ids.push(photo.id);
            }
            runs.push(ends.len() as u32);
            places.push(start);
        }
        start += run.len();
    }
    let mut inner = vec![0u32; ends.len()];
    // SAFETY: as above.
    let code = PATHS.run(|| unsafe {
        sr_path_order(
            text.as_ptr(),
            text.len(),
            ends.as_ptr(),
            ends.len(),
            ids.as_ptr(),
            ids.len(),
            runs.as_ptr(),
            runs.len(),
            inner.as_mut_ptr(),
            inner.len(),
        )
    })?;
    if code != 1 {
        return None;
    }
    let mut from = 0;
    let mut sorted = Vec::new();
    for (&end, &place) in runs.iter().zip(&places) {
        let run = &mut order[place..place + (end as usize - from)];
        sorted.clear();
        sorted.extend(
            inner[from..end as usize]
                .iter()
                .map(|&i| run[i as usize - from]),
        );
        run.copy_from_slice(&sorted);
        from = end as usize;
    }
    Some(order)
}

/// Whether `folder` below the remote root `root` (empty for local) is in the
/// tree of a recursive scope.
pub(crate) fn folder_in_tree(folder: &str, root: &str, tree: &str) -> Option<bool> {
    static KERNEL: Kernel = Kernel::new("sr_folder_in_tree");
    // SAFETY: each pointer covers its length.
    let code = KERNEL.run(|| unsafe {
        sr_folder_in_tree(
            folder.as_ptr(),
            folder.len(),
            root.as_ptr(),
            root.len(),
            tree.as_ptr(),
            tree.len(),
        )
    })?;
    (code != 3).then_some(code == 2)
}

const FLAGS: [Flag; 3] = [Flag::None, Flag::Pick, Flag::Reject];
const LABELS: [ColorLabel; 6] = [
    ColorLabel::None,
    ColorLabel::Red,
    ColorLabel::Yellow,
    ColorLabel::Green,
    ColorLabel::Blue,
    ColorLabel::Purple,
];

pub(crate) fn xmp_parse(xml: &str) -> Option<Sidecar> {
    static KERNEL: Kernel = Kernel::new("sr_xmp_parse");
    let mut out = [0i32; 5];
    // SAFETY: as for `snapshot_order`.
    KERNEL.run(|| unsafe { sr_xmp_parse(xml.as_ptr(), xml.len(), out.as_mut_ptr(), out.len()) })?;
    let [owned, rating, flag, label, trashed] = out;
    Some(Sidecar {
        owned: owned == 1,
        decision: SidecarDecision {
            rating: u8::try_from(rating).ok(),
            flag: FLAGS.get(flag as usize).copied(),
            label: LABELS.get(label as usize).copied(),
            trashed: (trashed >= 0).then_some(trashed == 1),
        },
    })
}

pub(crate) fn xmp_render(decision: &PhotoDecision) -> Option<String> {
    static KERNEL: Kernel = Kernel::new("sr_xmp_render");
    if !available() {
        return None;
    }
    let mut out = vec![0; 768];
    // SAFETY: `out` is exclusively ours and covers its length.
    let length = KERNEL.run(|| unsafe {
        sr_xmp_render(
            decision.rating.into(),
            decision.flag as u32,
            decision.label as u32,
            decision.trashed.into(),
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    out.truncate(length as usize);
    String::from_utf8(out).ok()
}

/// `rating|flag|label|trashed`, as stored in `xmp_state`.
pub(crate) fn decision_text(decision: &PhotoDecision) -> Option<String> {
    static KERNEL: Kernel = Kernel::new("sr_decision_text");
    let mut out = [0u8; 32];
    // SAFETY: as for `xmp_render`.
    let length = KERNEL.run(|| unsafe {
        sr_decision_text(
            decision.rating.into(),
            decision.flag as u32,
            decision.label as u32,
            decision.trashed.into(),
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    std::str::from_utf8(out.get(..length as usize)?)
        .ok()
        .map(str::to_owned)
}

/// The capture time for a culling line (`short`) or with its zone.
pub(crate) fn capture_text(photo: &Photo, millis: i64, short: bool) -> Option<String> {
    static KERNEL: Kernel = Kernel::new("sr_capture_text");
    let offset = photo.captured_offset.as_deref().unwrap_or_default();
    let zone = match photo.capture_time_kind.as_str() {
        "offset" => 1,
        "camera_local" => 2,
        _ => 0,
    };
    let mut out = [0u8; 64];
    // SAFETY: as for `xmp_parse`.
    let length = KERNEL.run(|| unsafe {
        sr_capture_text(
            millis,
            offset.as_ptr(),
            offset.len(),
            zone,
            short.into(),
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    if length < 19 {
        return None;
    }
    std::str::from_utf8(out.get(..length as usize)?)
        .ok()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::remote_root_scope, sidecar, snapshot};
    use rand::{Rng, SeedableRng, rngs::StdRng, seq::IndexedRandom};

    fn text(rng: &mut StdRng, alphabet: &[&str], most: usize) -> String {
        (0..rng.random_range(0..=most))
            .map(|_| *alphabet.choose(rng).unwrap())
            .collect()
    }

    fn random_photo(rng: &mut StdRng) -> Photo {
        const TEXT: [&str; 10] = ["a", "B", "7", "/", " ", "é", "写", "-", ".", "🦉"];
        let mut text = |most| text(rng, &TEXT, most);
        let mut photo = Photo {
            path: text(90).into(),
            filename: text(40),
            folder: text(70),
            capture_time_kind: ["", "offset", "camera_local"][text(2).len() % 3].into(),
            camera: text(20),
            lens: text(33),
            shutter: text(8),
            ..Photo::default()
        };
        photo.id = rng.random_range(-3..1 << 40);
        photo.width = rng.random();
        photo.height = rng.random_range(0..9000);
        photo.captured_at = rng.random_bool(0.8).then(|| rng.random_range(-5..1 << 42));
        photo.captured_offset = rng.random_bool(0.5).then(|| "+05:30".into());
        photo.metadata_version = rng.random_range(0..5);
        photo.iso = rng.random_bool(0.7).then(|| rng.random_range(0..204_800));
        photo.aperture = rng
            .random_bool(0.7)
            .then(|| f64::from(rng.random_range(0..640)) / 10.0);
        photo.focal_length = match rng.random_range(0..4) {
            0 => None,
            1 => Some(rng.random_range(0..800).into()),
            2 => Some(rng.random_range(-1.0..1.0)),
            _ => Some(rng.random::<f64>() * 10f64.powi(rng.random_range(-30..30))),
        };
        photo.orientation = rng.random_range(0..9);
        photo.size_bytes = rng.random::<u64>() >> rng.random_range(0..64);
        photo.modified_at = rng.random::<i64>() >> rng.random_range(0..64);
        photo.companion_path = rng.random_bool(0.3).then(|| "/a/b.jpg".into());
        photo.dhash = rng.random_bool(0.8).then(|| rng.random());
        photo.companion_size_bytes = rng.random_range(0..1 << 30);
        photo.companion_modified_at = rng.random_range(-9..1 << 42);
        if rng.random_bool(0.3) {
            photo.source = PhotoSource::Remote(RemoteSource {
                device_id: "device".into(),
                root_id: "röot".into(),
                volume_id: String::new(),
                relative_path: "a/b.nef".into(),
                size_bytes: rng.random(),
                modified_at: rng.random(),
                companion_path: rng.random_bool(0.5).then(|| "a/b.jpg".into()),
                companion_size_bytes: 1,
                companion_modified_at: rng.random_range(-1..2),
                available: rng.random_bool(0.5),
            });
        }
        photo
    }

    /// What serde makes of each row, with the decision fields cleared.
    fn by_serde(row: &str) -> Option<Photo> {
        serde_json::from_str::<Photo>(row).ok().map(|mut photo| {
            PhotoDecision {
                id: photo.id,
                rating: 0,
                flag: Flag::None,
                label: ColorLabel::None,
                trashed: false,
            }
            .apply_to(&mut photo);
            photo
        })
    }

    /// Rows Blood accepted, read without the serde fallback.
    fn by_blood(rows: &[String]) -> Vec<Option<Photo>> {
        let mut json = rows.concat();
        let mut end = 0;
        let ends: Vec<u32> = rows
            .iter()
            .map(|row| {
                end += row.len() as u32;
                end
            })
            .collect();
        json.extend(['\0'; PADDING]);
        let mut words = vec![7; rows.len() * ROW];
        // SAFETY: each pointer covers its length.
        let code = unsafe {
            sr_photo_rows(
                json.as_ptr(),
                json.len(),
                ends.as_ptr(),
                ends.len(),
                words.as_mut_ptr(),
                words.len(),
            )
        };
        assert_eq!(code, 1, "{rows:?}");
        words
            .as_chunks::<ROW>()
            .0
            .iter()
            .map(|words| photo(&json, words))
            .collect()
    }

    #[test]
    fn rows_read_as_serde_reads_them() {
        if !super::super::available() {
            return;
        }
        let mut rng = StdRng::seed_from_u64(1);
        let mut accepted = 0;
        for _ in 0..300 {
            let rows: Vec<String> = (0..rng.random_range(1..40))
                .map(|_| serde_json::to_string(&random_photo(&mut rng)).unwrap())
                .collect();
            for (row, read) in rows.iter().zip(by_blood(&rows)) {
                if let Some(read) = read {
                    assert_eq!(Some(read), by_serde(row), "{row}");
                    accepted += 1;
                }
            }
            let mut reader = PhotoRows::default();
            rows.iter().for_each(|row| reader.push(row));
            let mut all = Vec::new();
            reader.finish(|photo| all.push(photo)).unwrap();
            let expected: Vec<_> = rows.iter().map(|row| by_serde(row).unwrap()).collect();
            assert_eq!(all, expected);
        }
        assert!(accepted > 2500, "only {accepted} rows took the fast path");
        // Ordinary metadata must not fall back.
        let ordinary = Photo {
            path: "/p/IMG_1.CR3".into(),
            captured_at: Some(1_704_067_200_500),
            captured_offset: Some("+01:00".into()),
            iso: Some(6400),
            aperture: Some(2.8),
            focal_length: Some(70.0),
            shutter: "1/500".into(),
            dhash: Some(u64::MAX - 1),
            ..Photo::default()
        };
        let row = serde_json::to_string(&ordinary).unwrap();
        // Keys come in another order after a hash was stored by a build
        // whose JSON maps are sorted.
        let sorted: std::collections::BTreeMap<String, serde_json::Value> =
            serde_json::from_str(&row).unwrap();
        let sorted = serde_json::to_string(&sorted).unwrap();
        let read = by_blood(&[row.clone(), sorted, "{}".into(), row]);
        assert_eq!(read[0].as_ref(), Some(&ordinary));
        assert_eq!(read[0], read[1]);
        assert_eq!(read[2], Some(Photo::default()));
        assert_eq!(read[0], read[3]);
    }

    #[test]
    fn damaged_rows_never_read_differently_from_serde() {
        if !super::super::available() {
            return;
        }
        let mut rng = StdRng::seed_from_u64(2);
        const PIECES: [&str; 26] = [
            "\"",
            "\\",
            "{",
            "}",
            ",",
            ":",
            "-",
            "0",
            "9",
            ".",
            "e",
            "null",
            "true",
            "false",
            " ",
            "\n",
            "\u{1}",
            "\"id\":",
            "\"dhash\":",
            "\"type\":\"local\"",
            "\"rating\":300",
            "18446744073709551615",
            "18446744073709551616",
            "-9223372036854775808",
            "\"None\"",
            "é",
        ];
        for _ in 0..500 {
            let rows: Vec<String> = (0..4)
                .map(|_| {
                    let mut row = serde_json::to_string(&random_photo(&mut rng)).unwrap();
                    for _ in 0..rng.random_range(1..3) {
                        let edge = |rng: &mut StdRng, row: &str| {
                            let mut at = rng.random_range(0..=row.len());
                            while !row.is_char_boundary(at) {
                                at -= 1;
                            }
                            at
                        };
                        let (a, b) = (edge(&mut rng, &row), edge(&mut rng, &row));
                        match rng.random_range(0..4) {
                            0 => row.insert_str(a, PIECES.choose(&mut rng).unwrap()),
                            1 => row.truncate(a),
                            2 => {
                                let end = b.clamp(a, row.len().min(a + 6).max(a));
                                let end = (a..=end).rev().find(|&i| row.is_char_boundary(i));
                                row.replace_range(
                                    a..end.unwrap(),
                                    PIECES.choose(&mut rng).unwrap(),
                                );
                            }
                            // Swap a whole value or repeat a member.
                            _ => {
                                let members: Vec<&str> = row.split(',').collect();
                                let copied = (*members.choose(&mut rng).unwrap()).to_owned();
                                let target = (*members.choose(&mut rng).unwrap()).to_owned();
                                row = row.replacen(&target, &format!("{target},{copied}"), 1);
                            }
                        }
                    }
                    row
                })
                .collect();
            for (row, read) in rows.iter().zip(by_blood(&rows)) {
                if let Some(read) = read {
                    assert_eq!(Some(read), by_serde(row), "{row}");
                }
            }
            // Through the reader, the first bad row ends the batch with serde's error.
            let mut reader = PhotoRows::default();
            rows.iter().for_each(|row| reader.push(row));
            let mut count = 0;
            let error = reader.finish(|_| count += 1).err().map(|e| e.to_string());
            let expected = rows
                .iter()
                .map(|row| serde_json::from_str::<Photo>(row))
                .find_map(Result::err)
                .map(|e| e.to_string());
            assert_eq!(error, expected);
        }
        for number in [
            "0",
            "00",
            "-0",
            "-1",
            "5",
            "4294967296",
            "1e3",
            "2.50",
            "0.1",
            ".5",
            "1.",
            "-2.25",
        ] {
            for key in [
                "id",
                "width",
                "iso",
                "aperture",
                "dhash",
                "captured_at",
                "rating",
            ] {
                let row = format!("{{\"{key}\":{number}}}");
                let read = by_blood(std::slice::from_ref(&row)).remove(0);
                if let Some(read) = read {
                    assert_eq!(Some(read), by_serde(&row), "{row}");
                }
            }
        }
    }

    #[test]
    fn photos_sort_as_rust_sorts_them() {
        if !super::super::available() {
            return;
        }
        let mut rng = StdRng::seed_from_u64(3);
        for round in 0..48 {
            let count = [0, 1, 2, 63, 64, 65, 300, 8200][round % 8];
            // Every count meets every spread; the widest cannot be packed into one integer.
            let spread = [1, 5, 1000, i64::MAX][round / 8 % 4];
            let odd = rng.random_bool(0.2);
            let mut ids: Vec<i64> = (0..count).collect();
            rand::seq::SliceRandom::shuffle(&mut ids[..], &mut rng);
            let photos: Vec<Photo> = ids
                .into_iter()
                .map(|id| {
                    let pieces: &[&str] = if odd {
                        &["a", "b", "/", "-", ".", "..", "//", "\u{1}", "é"]
                    } else {
                        &["/a", "/b", "-", "x", ".y", " ", "é", "/a.b"]
                    };
                    let time = rng.random_range(0..spread) - spread / 2;
                    let start = if odd { "/" } else { "" };
                    Photo {
                        id,
                        path: format!("{start}{}", text(&mut rng, pieces, 30)).into(),
                        captured_at: rng.random_bool(0.5).then_some(time),
                        modified_at: if spread == i64::MAX && id == 0 {
                            i64::MIN
                        } else {
                            time
                        },
                        ..Photo::default()
                    }
                })
                .collect();
            let mut expected: Vec<u32> = (0..photos.len() as u32).collect();
            expected.sort_by(|&a, &b| {
                snapshot::snapshot_order(&photos[a as usize], &photos[b as usize])
            });
            match snapshot_order(&photos) {
                Some(order) => assert_eq!(order, expected),
                None => assert!(odd, "plain paths were refused"),
            }
            let expected: Vec<Photo> = expected
                .into_iter()
                .map(|i| photos[i as usize].clone())
                .collect();
            let mut sorted = Vec::new();
            let upserts = photos;
            let delta = snapshot::PhotoDelta {
                upserts,
                removed: Vec::new(),
            };
            snapshot::apply_delta(&mut sorted, &Default::default(), delta);
            assert!(sorted == expected);
        }
    }

    #[test]
    fn scopes_match_as_in_rust() {
        let mut rng = StdRng::seed_from_u64(5);
        const FOLDERS: [&str; 9] = ["/a", "/b", "a", "/", ".", "..", "-", "//", "/a b"];
        for _ in 0..20_000 {
            let mut photo = Photo {
                folder: text(&mut rng, &FOLDERS, 4),
                ..Photo::default()
            };
            if rng.random_bool(0.5) {
                photo.source = PhotoSource::Remote(RemoteSource {
                    device_id: "d".into(),
                    root_id: ["r", "s"].choose(&mut rng).unwrap().to_string(),
                    volume_id: String::new(),
                    relative_path: PathBuf::new(),
                    size_bytes: 0,
                    modified_at: 0,
                    companion_path: None,
                    companion_size_bytes: 0,
                    companion_modified_at: 0,
                    available: true,
                });
            }
            let root = remote_root_scope("d", "r");
            let parent = text(&mut rng, &FOLDERS, 3);
            for scope in [
                parent.clone(),
                format!("folder-tree:{parent}"),
                root.clone(),
                format!("{root}/{parent}"),
                format!("folder-tree:{root}/{parent}"),
                format!("folder-tree:{root}"),
            ] {
                let rust = in_rust(|| photo.matches_scope(&scope));
                assert_eq!(photo.matches_scope(&scope), rust, "{photo:?} {scope}");
            }
            assert_eq!(photo.folder_key(), in_rust(|| photo.folder_key()));
        }
    }

    #[test]
    fn sidecars_and_saved_decisions_match_rust() {
        let mut rng = StdRng::seed_from_u64(6);
        const PIECES: [&str; 44] = [
            "xmp:Rating",
            "xmp:Label",
            "xmp:CreatorTool",
            "shadowroom:Flag",
            "shadowroom:PriorRating",
            "shadowroom:Trashed",
            "=",
            "\"",
            "'",
            "<",
            ">",
            "</",
            " ",
            "\n",
            "\t",
            "\u{a0}",
            "\u{2003}",
            "\u{3000}",
            "\u{85}",
            "\u{200b}",
            "é",
            "Shadowroom",
            "https://shadowroom.app/ns/1.0/",
            "&amp;",
            "&quot;",
            "&lt;",
            "0",
            "3",
            "5",
            "-1",
            "+4",
            "255",
            "256",
            "99999999999999999999",
            "red",
            "PURPLE",
            "pick",
            "reject",
            "True",
            "false",
            "=\"",
            "\" ",
            "=\"3\"",
            ">4<",
        ];
        let decision = |rng: &mut StdRng| PhotoDecision {
            id: 1,
            rating: if rng.random_bool(0.9) {
                rng.random_range(0..6)
            } else {
                rng.random()
            },
            flag: *FLAGS.choose(rng).unwrap(),
            label: *LABELS.choose(rng).unwrap(),
            trashed: rng.random(),
        };
        for round in 0..60_000 {
            let xml = if round % 2 == 0 {
                text(&mut rng, &PIECES, 24)
            } else {
                // Our own sidecar with a few edits.
                let mut xml = sidecar::render(&decision(&mut rng));
                for _ in 0..rng.random_range(0..4) {
                    let at = rng.random_range(0..=xml.len());
                    if !xml.is_char_boundary(at) {
                        continue;
                    }
                    let end = (at + rng.random_range(0..12)).min(xml.len());
                    let end = if xml.is_char_boundary(end) { end } else { at };
                    xml.replace_range(at..end, PIECES.choose(&mut rng).unwrap());
                }
                xml
            };
            let rust = in_rust(|| sidecar::parse(&xml));
            assert_eq!(sidecar::parse(&xml), rust, "{xml:?}");
            if super::super::available() {
                // Without the second ownership check in `parse`.
                assert_eq!(xmp_parse(&xml), Some(rust), "{xml:?}");
            }
        }
        for _ in 0..2000 {
            let decision = decision(&mut rng);
            let rust = in_rust(|| sidecar::render(&decision));
            assert_eq!(sidecar::render(&decision), rust);
            let saved = format!(
                "{}|{}|{}|{}",
                decision.rating,
                decision.flag.as_str(),
                decision.label.as_str(),
                u8::from(decision.trashed)
            );
            if super::super::available() {
                assert_eq!(decision_text(&decision), Some(saved));
            }
        }
    }

    #[test]
    fn capture_times_print_as_chrono_prints_them() {
        let mut rng = StdRng::seed_from_u64(8);
        const OFFSETS: [&str; 16] = [
            "+00:00", "+05:30", "-05:30", "-00:00", "+23:59", "-23:59", "+24:00", "+12:60",
            "++1:+2", "--1:-2", "+1:00", "", "05:30", "+ab:cd", "+05-30", "+é:00",
        ];
        const EDGES: [i64; 12] = [
            0,
            -1,
            951_782_399_999,
            951_782_400_000,
            253_402_300_799_999,
            253_402_300_800_000,
            -62_162_035_200_000,
            -62_162_035_200_001,
            -62_167_219_200_000,
            i64::MIN,
            i64::MAX,
            1_704_067_200_500,
        ];
        for round in 0..12_000 {
            let millis = match round % 4 {
                0 => EDGES
                    .choose(&mut rng)
                    .unwrap()
                    .saturating_add(rng.random_range(-90_000_000..90_000_000)),
                1 => rng.random_range(-62_200_000_000_000..253_500_000_000_000),
                2 => *EDGES.choose(&mut rng).unwrap(),
                _ => rng.random_range(0..2_000_000_000) * 1000 + rng.random_range(0..12),
            };
            let photo = Photo {
                captured_at: rng.random_bool(0.99).then_some(millis),
                captured_offset: rng
                    .random_bool(0.8)
                    .then(|| OFFSETS.choose(&mut rng).unwrap().to_string()),
                capture_time_kind: ["offset", "offset", "camera_local", ""]
                    .choose(&mut rng)
                    .unwrap()
                    .to_string(),
                ..Photo::default()
            };
            let rust = in_rust(|| (photo.capture_short(), photo.capture_display()));
            assert_eq!(
                (photo.capture_short(), photo.capture_display()),
                rust,
                "{photo:?}"
            );
        }
    }
}
