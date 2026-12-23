//! EXIF fields, names, sessions and folder contents of imports (`kernels/ingest/`).
use super::{Kernel, available, blood};
use crate::ingest::{
    IngestGroup, IngestOptions, PlannedFile, PlannedGroup, SequenceState, TimeGroup, naming,
};
use crate::model::Photo;
use crate::videos::VideoRoute;
use chrono::NaiveDateTime;
use std::path::{Path, PathBuf};

blood! {
    fn sr_exif_fields(tiff: *const u8, tiff_len: usize, flags: u32, numbers: *mut i64, numbers_len: usize, reals: *mut f64, reals_len: usize, spans: *mut u32, spans_len: usize, text: *mut u8, text_len: usize) -> i32;
    fn sr_tiff_prefix(bytes: *const u8, bytes_len: usize, at_end: u32, need: *mut u64, need_len: usize) -> i32;
    fn sr_jpeg_exif_at(bytes: *const u8, bytes_len: usize, out: *mut u64, out_len: usize) -> i32;
    fn sr_jpeg_marker(bytes: *const u8, bytes_len: usize, out: *mut u64, out_len: usize) -> i32;
    fn sr_plan_names(rows: *const i64, rows_len: usize, text: *const u8, text_len: usize, ends: *const u64, ends_len: usize, options: *const i64, options_len: usize, days: *const i64, days_len: usize, lower: *const u32, lower_len: usize, names: *mut u8, names_len: usize, name_ends: *mut u64, name_ends_len: usize, letters: *mut u64, letters_len: usize, needed: *mut u64, needed_len: usize) -> i32;
    fn sr_timeline(times: *const i64, times_len: usize, gap: i64, day_start: u32, starts: *mut u64, starts_len: usize, labels: *mut u8, labels_len: usize, count: *mut u64, count_len: usize) -> i32;
    fn sr_mounts(table: *const u8, table_len: usize, info: u32, text: *mut u8, text_len: usize, ends: *mut u64, ends_len: usize, count: *mut u64, count_len: usize) -> i32;
    fn sr_pair_names(names: *const u8, names_len: usize, ends: *const u64, ends_len: usize, kinds: *const u8, kinds_len: usize, lower: *const u32, lower_len: usize, seed: u64, order: *mut u32, order_len: usize, partners: *mut u32, partners_len: usize) -> i32;
}

#[cfg(test)]
pub(crate) use super::in_rust;

/// What a photo row leaves out of its EXIF data.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct ExifExtra {
    pub make: String,
    pub serial: String,
    /// Full size of a RAW file whose first directory describes a preview.
    pub sensor: Option<(u32, u32)>,
}

/// Copies the EXIF fields of `tiff` to `photo` like `indexer::apply_exif`, which reads the data
/// refused here. `partial` keeps the readable part of damaged data. `raw` also looks for the
/// sensor size.
pub(crate) fn apply_exif(
    photo: &mut Photo,
    tiff: &[u8],
    partial: bool,
    raw: bool,
) -> Option<ExifExtra> {
    static KERNEL: Kernel = Kernel::new("sr_exif_fields");
    let mut numbers = [0i64; 9];
    let mut reals = [0f64; 2];
    let mut spans = [0u32; 16];
    let mut shutter = [0u8; 64];
    let flags = u32::from(partial) | u32::from(raw) << 1;
    // SAFETY: each pointer covers its length and the outputs are separate.
    let code = KERNEL.run(|| unsafe {
        sr_exif_fields(
            tiff.as_ptr(),
            tiff.len(),
            flags,
            numbers.as_mut_ptr(),
            numbers.len(),
            reals.as_mut_ptr(),
            reals.len(),
            spans.as_mut_ptr(),
            spans.len(),
            shutter.as_mut_ptr(),
            shutter.len(),
        )
    })?;
    if code != 1 {
        return None;
    }
    let has = |bit: u32| numbers[0] >> bit & 1 != 0;
    let text = |index: usize| {
        let from = spans[index * 2] as usize;
        String::from_utf8_lossy(&tiff[from..from + spans[index * 2 + 1] as usize]).into_owned()
    };
    let [make, model, lens, serial, exposure, date, subsec, offset] =
        [0, 1, 2, 3, 4, 5, 6, 7].map(|index| spans[index * 2 + 1] != 0);
    let part = |present: bool, index| if present { text(index) } else { String::new() };
    if has(0) {
        photo.width = numbers[1] as u32;
    }
    if has(1) {
        photo.height = numbers[2] as u32;
    }
    if has(2) {
        photo.orientation = numbers[3] as u32;
    }
    if has(3) {
        photo.iso = Some(numbers[4] as u32);
    }
    if has(4) {
        photo.aperture = Some(reals[0]);
    }
    if has(5) {
        photo.focal_length = Some(reals[1]);
    }
    if model {
        photo.camera = text(1);
    }
    if lens {
        photo.lens = text(2);
    }
    if exposure {
        photo.shutter = text(4);
    } else if numbers[8] > 0 {
        photo.shutter = String::from_utf8_lossy(&shutter[..numbers[8] as usize]).into_owned();
    }
    if has(6) {
        let offset = part(offset, 7);
        crate::indexer::apply_capture_time(photo, Some(numbers[5]), offset);
    } else if has(8) {
        debug_assert!(date);
        let offset = part(offset, 7);
        let time = crate::indexer::parse_capture_time(&text(5), &part(subsec, 6), &offset);
        crate::indexer::apply_capture_time(photo, time, offset);
    }
    Some(ExifExtra {
        make: part(make, 0),
        serial: part(serial, 3),
        sensor: has(7).then_some((numbers[6] as u32, numbers[7] as u32)),
    })
}

/// How many bytes of a TIFF or RAW file its EXIF fields need, once `bytes` are not enough.
/// `Some(None)` when they are.
pub(crate) fn tiff_prefix(bytes: &[u8], at_end: bool) -> Option<Option<usize>> {
    static KERNEL: Kernel = Kernel::new("sr_tiff_prefix");
    let mut need = 0u64;
    // SAFETY: each pointer covers its length.
    let code = KERNEL.run(|| unsafe {
        sr_tiff_prefix(bytes.as_ptr(), bytes.len(), at_end.into(), &mut need, 1)
    })?;
    Some((code == 2).then_some(need as usize))
}

/// Offset and length of the first EXIF record in the start of a JPEG after its SOI marker. The
/// record can end beyond `bytes`. `None` when these bytes do not decide it.
pub(crate) fn jpeg_exif_at(bytes: &[u8]) -> Option<(usize, usize)> {
    static KERNEL: Kernel = Kernel::new("sr_jpeg_exif_at");
    let mut out = [0u64; 2];
    // SAFETY: each pointer covers its length.
    let code = KERNEL.run(|| unsafe {
        sr_jpeg_exif_at(bytes.as_ptr(), bytes.len(), out.as_mut_ptr(), out.len())
    })?;
    (code == 1).then_some((out[0] as usize, out[1] as usize))
}

/// The search of `indexer::jpeg_marker_offset`.
pub(crate) fn jpeg_marker(bytes: &[u8]) -> Option<Option<usize>> {
    static KERNEL: Kernel = Kernel::new("sr_jpeg_marker");
    let mut at = 0u64;
    // SAFETY: each pointer covers its length.
    let code = KERNEL.run(|| unsafe { sr_jpeg_marker(bytes.as_ptr(), bytes.len(), &mut at, 1) })?;
    Some((code == 1).then_some(at as usize))
}

/// Texts back to back, with the end of each.
#[derive(Default)]
struct Texts {
    text: String,
    ends: Vec<u64>,
}
impl Texts {
    fn push(&mut self, text: &str) {
        self.text.push_str(text);
        self.ends.push(self.text.len() as u64);
    }
}

/// The names of an import in the order of its groups.
pub(crate) struct PlanNames {
    text: String,
    ends: Vec<u64>,
    letters: Vec<u64>,
    at: usize,
    group: usize,
    file: usize,
}
impl PlanNames {
    /// Makes the next group of the plan. `previous` holds an earlier plan of the same group.
    pub fn next(&mut self, group: &IngestGroup, previous: Option<PlannedGroup>) -> PlannedGroup {
        let mut planned = previous.unwrap_or_else(|| PlannedGroup {
            files: group
                .files()
                .map(|source| PlannedFile {
                    source: source.clone(),
                    relative: PathBuf::new(),
                })
                .collect(),
            group: group.clone(),
            day: String::new(),
            session: 0,
            letter: 0,
        });
        planned.session = self.group as u64;
        planned.letter = self.letters[self.group];
        self.group += 1;
        let day = &self.text[self.at..self.at + 10];
        self.at += 10;
        if planned.day != day {
            planned.day = day.to_owned();
        }
        for file in &mut planned.files {
            let end = self.ends[self.file] as usize;
            let name = &self.text[self.at..end];
            if file.relative.as_os_str() != name {
                file.relative = name.into();
            }
            self.at = end;
            self.file += 1;
        }
        planned
    }
}

/// The names `plan` gives to `groups`. `None` leaves the plan, and any error message, to Rust.
pub(crate) fn plan_names<'a>(
    groups: impl Iterator<Item = &'a IngestGroup>,
    options: &IngestOptions,
    route: &VideoRoute,
    sequences: &SequenceState,
) -> Option<PlanNames> {
    static KERNEL: Kernel = Kernel::new("sr_plan_names");
    if !available() {
        return None;
    }
    let mut texts = Texts::default();
    texts.push(&options.folder_template);
    texts.push(&options.file_template);
    texts.push(&options.job_code);
    texts.push(match route {
        VideoRoute::Subfolder(folder) => folder.to_str()?,
        _ => "",
    });
    let extras = ["{camera}", "{make}", "{serial}", "{lens}", "{iso}"]
        .iter()
        .any(|token| {
            options.folder_template.contains(token) || options.file_template.contains(token)
        });
    let mut rows = Vec::new();
    for group in groups {
        let video = match (group.kind == "video", route) {
            (true, VideoRoute::Folder(_)) => 1,
            (true, VideoRoute::Subfolder(_)) => 2,
            _ => 0,
        };
        let wall = naming::wall_time(group).and_utc().timestamp_millis();
        let first = texts.ends.len();
        for file in group.files() {
            texts.push(&file.path.file_name().unwrap_or_default().to_string_lossy());
        }
        rows.extend([
            group.capture_ms,
            wall,
            video,
            (texts.ends.len() - first) as i64,
        ]);
        if extras {
            texts.push(&group.photo.camera);
            texts.push(&group.make);
            texts.push(&group.serial);
            texts.push(&group.photo.lens);
            texts.push(&group.photo.iso.map_or(String::new(), |iso| iso.to_string()));
        }
    }
    let count = rows.len() / 4;
    let files: i64 = rows.iter().skip(3).step_by(4).sum();
    let lower = lower_case(&texts.text)?;
    let days: Vec<i64> = sequences
        .days
        .iter()
        .filter_map(|(day, &count)| {
            let date: chrono::NaiveDate = day.parse().ok()?;
            // Only the usual form of a date can match the day of a photo.
            (date.to_string() == *day && count < 1 << 48)
                .then(|| [date.to_epoch_days() as i64, count as i64])
        })
        .flatten()
        .collect();
    if days.len() != sequences.days.len() * 2 || sequences.stored >= 1 << 48 {
        return None;
    }
    let options = [
        options.day_start_hour.into(),
        options.group_by_shoot_day.into(),
        options.imported_at_ms,
        sequences.stored as i64,
        random_seed() as i64,
        extras.into(),
    ];
    let mut ends = vec![0u64; files as usize];
    let mut letters = vec![0u64; count];
    let mut needed = 0u64;
    let mut names = vec![0u8; texts.text.len() * 2 + (files as usize + count) * 48];
    let code = loop {
        // SAFETY: each pointer covers its length and the outputs are separate.
        let code = KERNEL.run(|| unsafe {
            sr_plan_names(
                rows.as_ptr(),
                rows.len(),
                texts.text.as_ptr(),
                texts.text.len(),
                texts.ends.as_ptr(),
                texts.ends.len(),
                options.as_ptr(),
                options.len(),
                days.as_ptr(),
                days.len(),
                lower.as_ptr(),
                lower.len(),
                names.as_mut_ptr(),
                names.len(),
                ends.as_mut_ptr(),
                ends.len(),
                letters.as_mut_ptr(),
                letters.len(),
                &mut needed,
                1,
            )
        })?;
        if code != 3 {
            break code;
        }
        names = vec![0; needed as usize];
    };
    if code != 1 {
        return None;
    }
    names.truncate(ends.last().map_or(0, |&end| end as usize));
    Some(PlanNames {
        text: String::from_utf8(names).ok()?,
        ends,
        letters,
        at: 0,
        group: 0,
        file: 0,
    })
}

/// The sessions of `captures`, as in `ingest::timeline_from_times`.
pub(crate) fn timeline(
    captures: &[(usize, NaiveDateTime)],
    gap_minutes: u32,
    day_start_hour: u8,
) -> Option<Vec<TimeGroup>> {
    static KERNEL: Kernel = Kernel::new("sr_timeline");
    if !available() || captures.is_empty() {
        return None;
    }
    let mut times = Vec::with_capacity(captures.len());
    for (_, time) in captures {
        let time = time.and_utc();
        if time.timestamp_subsec_nanos() % 1_000_000 != 0 {
            return None;
        }
        times.push(time.timestamp_millis());
    }
    let gap = i64::from(gap_minutes.max(1)) * 60_000;
    let mut sessions = 64u64.min(times.len() as u64);
    let (starts, labels) = loop {
        let mut starts = vec![0u64; sessions as usize];
        let mut labels = vec![0u8; starts.len() * 15];
        // SAFETY: each pointer covers its length and the outputs are separate.
        let code = KERNEL.run(|| unsafe {
            sr_timeline(
                times.as_ptr(),
                times.len(),
                gap,
                day_start_hour.into(),
                starts.as_mut_ptr(),
                starts.len(),
                labels.as_mut_ptr(),
                labels.len(),
                &mut sessions,
                1,
            )
        })?;
        match code {
            1 => {
                starts.truncate(sessions as usize);
                break (starts, String::from_utf8(labels).ok()?);
            }
            3 => continue,
            _ => return None,
        }
    };
    let ends = starts.iter().skip(1).copied().chain([times.len() as u64]);
    Some(
        (starts.iter().zip(ends).enumerate())
            .map(|(i, (&start, end))| {
                let label = &labels[i * 15..i * 15 + 15];
                let ids = captures[start as usize..end as usize].iter();
                TimeGroup {
                    month: label[..7].to_owned(),
                    day: label[..10].to_owned(),
                    label: label[10..].to_owned(),
                    ids: ids.map(|(id, _)| *id).collect(),
                }
            })
            .collect(),
    )
}

/// The rows of a mount table: ID, device number, source and mount point of the volumes on block
/// devices in `mountinfo`, or source and mount point of every line in `/proc/mounts`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn mounts<const N: usize>(table: &str) -> Option<Vec<[String; N]>> {
    static KERNEL: Kernel = Kernel::new("sr_mounts");
    const { assert!(N == 2 || N == 4) };
    if !available() {
        return None;
    }
    let mut text = vec![0u8; table.len()];
    let mut ends = vec![0u64; (table.len() / 64 + 16) * N];
    let mut count = 0u64;
    loop {
        // SAFETY: each pointer covers its length and the outputs are separate.
        let code = KERNEL.run(|| unsafe {
            sr_mounts(
                table.as_ptr(),
                table.len(),
                (N == 4).into(),
                text.as_mut_ptr(),
                text.len(),
                ends.as_mut_ptr(),
                ends.len(),
                &mut count,
                1,
            )
        })?;
        if code == 1 {
            break;
        }
        ends = vec![0; count as usize];
    }
    let mut from = 0;
    let rows = ends[..count as usize]
        .as_chunks::<N>()
        .0
        .iter()
        .map(|ends| {
            std::array::from_fn(|i| {
                let part = &text[from..ends[i] as usize];
                from = ends[i] as usize;
                String::from_utf8_lossy(part).into_owned()
            })
        });
    Some(rows.collect())
}

/// How a file takes part in RAW and JPEG pairs.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Pairing {
    Other,
    Raw,
    Jpeg,
    Heif,
}

/// `indexer::folder_order`.
pub(crate) fn pair_names(files: &[(&Path, Pairing)]) -> Option<Vec<(usize, Option<usize>)>> {
    static KERNEL: Kernel = Kernel::new("sr_pair_names");
    if !available() {
        return None;
    }
    let count = files.len();
    let mut names = Texts::default();
    let mut kinds = Vec::with_capacity(count);
    for &(path, kind) in files {
        names.push(path.file_name()?.to_str()?);
        kinds.push(kind as u8);
    }
    let lower = lower_case(&names.text)?;
    let mut order = vec![0u32; count];
    let mut partners = vec![0u32; count];
    // SAFETY: each pointer covers its length and the outputs are separate.
    KERNEL.run(|| unsafe {
        sr_pair_names(
            names.text.as_ptr(),
            names.text.len(),
            names.ends.as_ptr(),
            count,
            kinds.as_ptr(),
            count,
            lower.as_ptr(),
            lower.len(),
            random_seed(),
            order.as_mut_ptr(),
            count,
            partners.as_mut_ptr(),
            count,
        )
    })?;
    let place = |partner: u32| (partner != u32::MAX).then_some(partner as usize);
    Some(
        order
            .into_iter()
            .zip(partners)
            .map(|(index, partner)| (index as usize, place(partner)))
            .collect(),
    )
}

/// The characters of `text` beyond ASCII that have a lower case, each followed by it. `None`
/// when that is not one character for one, and for zero bytes, which kernels use as separators.
fn lower_case(text: &str) -> Option<Vec<u32>> {
    if text.as_bytes().contains(&0) {
        return None;
    }
    let mut pairs = std::collections::BTreeMap::new();
    if !text.is_ascii() {
        for c in text.chars().filter(|c| !c.is_ascii()) {
            // The lower case of a sigma depends on the letters around it.
            if c == 'Σ' {
                return None;
            }
            let mut lower = c.to_lowercase();
            let first = lower.next()?;
            if lower.next().is_some() {
                return None;
            }
            if first != c {
                pairs.insert(c as u32, first as u32);
            }
        }
    }
    Some(
        pairs
            .into_iter()
            .flat_map(|(c, lower)| [c, lower])
            .collect(),
    )
}

/// Keeps file names from choosing where they land in a hash table.
fn random_seed() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(0) >> 1
}

#[cfg(test)]
mod tests;
