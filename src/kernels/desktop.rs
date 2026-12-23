//! The computation behind the views (`kernels/desktop/`): filtering, counts,
//! indices, search and layout. Each function returns `None` when the caller
//! must use its own implementation.
use super::{Kernel, blood};

blood! {
    fn sr_mark_counts(marks: *const u16, marks_len: usize, rows: *const u32, rows_len: usize, whole: u32, out: *mut u32, out_len: usize) -> i32;
    fn sr_folder_counts(marks: *const u16, marks_len: usize, folder: *const u32, folder_len: usize, counts: *mut u32, counts_len: usize) -> i32;
    fn sr_catalog_filter(marks: *const u16, marks_len: usize, folder: *const u32, folder_len: usize, camera: *const u32, camera_len: usize, scope: *const u8, scope_len: usize, member: *const u8, member_len: usize, query: *const u32, query_len: usize, visible: *mut u64, visible_len: usize, position: *mut u64, position_len: usize, counts: *mut u32, counts_len: usize, cameras: *mut u32, cameras_len: usize) -> i32;
    fn sr_burst_index(ids: *const u64, ids_len: usize, marks: *const u16, marks_len: usize, ends: *const u32, ends_len: usize, members: *const u64, members_len: usize, group: *mut u32, group_len: usize, frame: *mut u32, frame_len: usize, picks: *mut u32, picks_len: usize) -> i32;
    fn sr_order_by_group(rows: *const u64, rows_len: usize, group: *const u32, group_len: usize, groups: u32, out: *mut u64, out_len: usize) -> i32;
    fn sr_ledger_cells(rows: *const u64, rows_len: usize, marks: *const u16, marks_len: usize, cell: *mut u8, cell_len: usize, counts: *mut u32, counts_len: usize, totals: *mut u32, totals_len: usize) -> i32;
    fn sr_ledger_quads(cell: *const u8, cell_len: usize, width: f32, quads: *mut f32, quads_len: usize, kinds: *mut u8, kinds_len: usize, used: *mut u32, used_len: usize) -> i32;
    fn sr_search_names(names: *const u8, names_len: usize, ends: *const u32, ends_len: usize, needle: *const u8, needle_len: usize, rows: *mut u64, rows_len: usize, total: *mut u32, total_len: usize) -> i32;
    fn sr_match_titles(text: *const u8, text_len: usize, ends: *const u32, ends_len: usize, query: *const u8, query_len: usize, tier: *mut u8, tier_len: usize, score: *mut i32, score_len: usize) -> i32;
    fn sr_import_sessions(time: *const i64, time_len: usize, day: *const i32, day_len: usize, gap: i64, session: *mut u32, session_len: usize, count: *mut u32, count_len: usize) -> i32;
    fn sr_import_view(flags: *const u8, flags_len: usize, time: *const i64, time_len: usize, session: *const u32, session_len: usize, visible: *mut u64, visible_len: usize, counts: *mut u32, counts_len: usize, total: *mut u32, total_len: usize) -> i32;
    fn sr_histogram_heights(bins: *const u64, bins_len: usize, channels: u32, smooth: u32, heights: *mut f32, heights_len: usize) -> i32;
    fn sr_text_bytes(bytes: u64, out: *mut u8, out_len: usize) -> i32;
    fn sr_text_duration(ms: u64, out: *mut u8, out_len: usize) -> i32;
    fn sr_text_middle_path(path: *const u8, path_len: usize, limit: u64, out: *mut u8, out_len: usize) -> i32;
}

// Safety, for every call below: each pointer covers the length passed with it,
// written slices are exclusive borrows or fresh buffers, and the kernels check
// lengths and indices. They exist for 64-bit targets only, where `usize` is
// the kernels' `u64`.

/// The rows of a view, and what the same pass over the catalog counted.
pub struct Filtered {
    /// Catalog positions, ascending.
    pub visible: Vec<usize>,
    /// Per photo its place in `visible`, or `usize::MAX`.
    pub positions: Vec<usize>,
    /// All, picks, unrated, rejects, trash, rated, six labels and six ratings
    /// of the scope, then of the photos that also pass the rating and camera.
    pub scoped: [u32; 18],
    pub rated: [u32; 18],
    pub reviewed: usize,
    pub picks: usize,
    pub eyes_checked: usize,
    pub eyes_closed: usize,
    /// Per camera; empty when not asked for.
    pub cameras: Vec<u32>,
}

/// `member` bits; see `kernels/desktop/catalog.blood`.
pub mod member {
    pub const SCOPE: u8 = 1;
    pub const SUBSET: u8 = 2;
    pub const DUPLICATE: u8 = 4;
    pub const BURST: u8 = 8;
    pub const EYES_CHECKED: u8 = 16;
    pub const EYES_CLOSED: u8 = 32;
}

/// What a view shows. The slices are empty when they do not restrict it.
pub struct ViewQuery<'a> {
    pub folders_in_scope: &'a [u8],
    pub member: &'a [u8],
    /// All, Picks, Unrated, Rejects, Trash.
    pub filter: u32,
    pub min_rating: u8,
    pub label: Option<u32>,
    pub camera: Option<u32>,
    pub scope_bits: u8,
    pub listed_bits: u8,
    /// Zero skips the camera counts.
    pub cameras: usize,
}

/// `visible` and `positions` are earlier results whose memory can be reused.
pub fn catalog_filter(
    marks: &[u16],
    folder: &[u32],
    camera: &[u32],
    query: &ViewQuery,
    mut visible: Vec<usize>,
    mut positions: Vec<usize>,
) -> Option<Filtered> {
    static KERNEL: Kernel = Kernel::new("sr_catalog_filter");
    if !super::available() {
        return None;
    }
    let n = marks.len();
    visible.clear();
    visible.reserve(n);
    positions.clear();
    positions.reserve(n);
    let mut counts = [0u32; 41];
    let mut cameras = vec![0u32; query.cameras];
    let words = [
        query.filter,
        query.min_rating.into(),
        query.label.unwrap_or(255),
        query.camera.unwrap_or(u32::MAX),
        query.scope_bits.into(),
        query.listed_bits.into(),
    ];
    KERNEL.run(|| unsafe {
        sr_catalog_filter(
            marks.as_ptr(),
            n,
            folder.as_ptr(),
            folder.len(),
            camera.as_ptr(),
            camera.len(),
            query.folders_in_scope.as_ptr(),
            query.folders_in_scope.len(),
            query.member.as_ptr(),
            query.member.len(),
            words.as_ptr(),
            words.len(),
            visible.as_mut_ptr().cast(),
            n,
            positions.as_mut_ptr().cast(),
            n,
            counts.as_mut_ptr(),
            counts.len(),
            cameras.as_mut_ptr(),
            cameras.len(),
        )
    })?;
    let found = counts[40] as usize;
    assert!(found <= n);
    // SAFETY: the kernel wrote every position and `found` rows, all within
    // the reserved capacity.
    unsafe {
        visible.set_len(found);
        positions.set_len(n);
    }
    Some(Filtered {
        visible,
        positions,
        scoped: counts[..18].try_into().expect("18 counts"),
        rated: counts[18..36].try_into().expect("18 counts"),
        reviewed: counts[36] as usize,
        picks: counts[37] as usize,
        eyes_checked: counts[38] as usize,
        eyes_closed: counts[39] as usize,
        cameras,
    })
}

/// Collection counts (18, as in [`Filtered::scoped`]), then a selection's
/// total, picks, rejects, unflagged, six ratings and six labels. Counts `rows`,
/// or every photo without them.
pub fn mark_counts(marks: &[u16], rows: Option<&[u32]>) -> Option<[u32; 34]> {
    static KERNEL: Kernel = Kernel::new("sr_mark_counts");
    let mut out = [0; 34];
    let whole = rows.is_none();
    let rows = rows.unwrap_or_default();
    KERNEL.run(|| unsafe {
        sr_mark_counts(
            marks.as_ptr(),
            marks.len(),
            rows.as_ptr(),
            rows.len(),
            whole.into(),
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    Some(out)
}

/// Photos outside Trash in each of `folders` folders.
pub fn folder_counts(marks: &[u16], folder: &[u32], folders: usize) -> Option<Vec<u32>> {
    static KERNEL: Kernel = Kernel::new("sr_folder_counts");
    let mut counts = vec![0; folders];
    KERNEL.run(|| unsafe {
        sr_folder_counts(
            marks.as_ptr(),
            marks.len(),
            folder.as_ptr(),
            folder.len(),
            counts.as_mut_ptr(),
            counts.len(),
        )
    })?;
    Some(counts)
}

/// Photo groups joined to catalog positions; `u32::MAX` outside a group.
pub struct Groups {
    pub group: Vec<u32>,
    pub frame: Vec<u32>,
    pub picks: Vec<u32>,
    /// Groups of two or more without a pick.
    pub unresolved: usize,
}

/// `members[ends[g - 1]..ends[g]]` are the photo IDs of group `g`.
pub fn burst_index(ids: &[i64], marks: &[u16], ends: &[u32], members: &[i64]) -> Option<Groups> {
    static KERNEL: Kernel = Kernel::new("sr_burst_index");
    if !super::available() {
        return None;
    }
    let mut group = vec![0; ids.len()];
    let mut frame = vec![0; ids.len()];
    let mut picks = vec![0; ends.len() + 1];
    KERNEL.run(|| unsafe {
        sr_burst_index(
            ids.as_ptr().cast(),
            ids.len(),
            marks.as_ptr(),
            marks.len(),
            ends.as_ptr(),
            ends.len(),
            members.as_ptr().cast(),
            members.len(),
            group.as_mut_ptr(),
            group.len(),
            frame.as_mut_ptr(),
            frame.len(),
            picks.as_mut_ptr(),
            picks.len(),
        )
    })?;
    let unresolved = picks.pop()? as usize;
    Some(Groups {
        group,
        frame,
        picks,
        unresolved,
    })
}

/// `rows` ordered by group, keeping their order within one. `u32::MAX` means
/// no group and comes last.
pub fn order_by_group(rows: &[usize], group: &[u32], groups: usize) -> Option<Vec<usize>> {
    static KERNEL: Kernel = Kernel::new("sr_order_by_group");
    let groups = u32::try_from(groups).ok()?;
    let mut out = vec![0; rows.len()];
    KERNEL.run(|| unsafe {
        sr_order_by_group(
            rows.as_ptr().cast(),
            rows.len(),
            group.as_ptr(),
            group.len(),
            groups,
            out.as_mut_ptr().cast(),
            out.len(),
        )
    })?;
    Some(out)
}

/// The decision strip's cells: a kind each (0 unreviewed, 1 reviewed, 2 pick,
/// 3 reject), photos of each kind per cell, and total picks, rejects and
/// reviewed photos.
pub struct LedgerCells {
    pub kinds: Vec<u8>,
    pub counts: Vec<[u32; 4]>,
    pub totals: [u32; 3],
}

pub fn ledger_cells(visible: &[usize], marks: &[u16], cells: usize) -> Option<LedgerCells> {
    static KERNEL: Kernel = Kernel::new("sr_ledger_cells");
    let mut kinds = vec![0; cells];
    let mut counts = vec![[0; 4]; cells];
    let mut totals = [0; 3];
    KERNEL.run(|| unsafe {
        sr_ledger_cells(
            visible.as_ptr().cast(),
            visible.len(),
            marks.as_ptr(),
            marks.len(),
            kinds.as_mut_ptr(),
            cells,
            counts.as_mut_ptr().cast(),
            cells * 4,
            totals.as_mut_ptr(),
            totals.len(),
        )
    })?;
    Some(LedgerCells {
        kinds,
        counts,
        totals,
    })
}

/// Rectangles (x, width) and their kinds for cells that share photos.
pub fn ledger_quads(cells: &[u8], width: f32) -> Option<(Vec<[f32; 2]>, Vec<u8>)> {
    static KERNEL: Kernel = Kernel::new("sr_ledger_quads");
    let mut quads = vec![[0.; 2]; cells.len()];
    let mut kinds = vec![0; cells.len()];
    let mut used = [0];
    KERNEL.run(|| unsafe {
        sr_ledger_quads(
            cells.as_ptr(),
            cells.len(),
            width,
            quads.as_mut_ptr().cast(),
            quads.len() * 2,
            kinds.as_mut_ptr(),
            kinds.len(),
            used.as_mut_ptr(),
            1,
        )
    })?;
    quads.truncate(used[0] as usize);
    kinds.truncate(used[0] as usize);
    Some((quads, kinds))
}

/// The best `limit` filename matches as (not a prefix, name length, catalog
/// position), and how many there are. `names` joins the filenames, each ending
/// at `ends`; a photo in Trash has an empty one.
pub fn search_names(
    names: &[u8],
    ends: &[u32],
    needle: &[u8],
    limit: usize,
) -> Option<(Vec<(bool, usize, usize)>, usize)> {
    static KERNEL: Kernel = Kernel::new("sr_search_names");
    let mut rows = vec![0u64; limit];
    let mut total = [0; 2];
    KERNEL.run(|| unsafe {
        sr_search_names(
            names.as_ptr(),
            names.len(),
            ends.as_ptr(),
            ends.len(),
            needle.as_ptr(),
            needle.len(),
            rows.as_mut_ptr(),
            rows.len(),
            total.as_mut_ptr(),
            total.len(),
        )
    })?;
    let rows = rows[..total[0] as usize]
        .iter()
        .map(|&row| {
            (
                row >> 63 != 0,
                (row >> 32) as usize & 0x7fff_ffff,
                row as u32 as usize,
            )
        })
        .collect();
    Some((rows, total[1] as usize))
}

/// The score of a row whose search text does not match.
pub const NO_MATCH: i32 = i32::MIN;
/// The tier of a row the kernel leaves to Rust: it has letters
/// beyond ASCII.
pub const NOT_ASCII: u8 = 255;

/// Tier and score of each palette row for an ASCII query; see
/// `kernels/desktop/search.blood`. `text` joins a title and a search text per
/// row, ending at `ends`.
pub fn match_titles(text: &[u8], ends: &[u32], query: &str) -> Option<(Vec<u8>, Vec<i32>)> {
    static KERNEL: Kernel = Kernel::new("sr_match_titles");
    if !query.is_ascii() {
        return None;
    }
    let mut tiers = vec![0; ends.len() / 2];
    let mut scores = vec![0; ends.len() / 2];
    KERNEL.run(|| unsafe {
        sr_match_titles(
            text.as_ptr(),
            text.len(),
            ends.as_ptr(),
            ends.len(),
            query.as_ptr(),
            query.len(),
            tiers.as_mut_ptr(),
            tiers.len(),
            scores.as_mut_ptr(),
            scores.len(),
        )
    })?;
    Some((tiers, scores))
}

/// The session of each capture in scan order, and how many there are. A new
/// one starts at a change of `day` or more than `gap` after the last capture.
pub fn import_sessions(times: &[i64], days: &[i32], gap: i64) -> Option<(Vec<u32>, usize)> {
    static KERNEL: Kernel = Kernel::new("sr_import_sessions");
    let mut sessions = vec![0; times.len()];
    let mut count = [0];
    KERNEL.run(|| unsafe {
        sr_import_sessions(
            times.as_ptr(),
            times.len(),
            days.as_ptr(),
            days.len(),
            gap,
            sessions.as_mut_ptr(),
            sessions.len(),
            count.as_mut_ptr(),
            1,
        )
    })?;
    Some((sessions, count[0] as usize))
}

/// Shown captures of a session and the positions of its earliest and latest.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionCounts {
    pub shown: u32,
    pub checked: u32,
    pub videos: u32,
    pub first: u32,
    pub last: u32,
}

/// `flags` bits: 1 shown, 2 checked, 4 video. Returns the shown positions, in
/// the memory of an earlier `visible`, and the counts of each session.
pub fn import_view(
    flags: &[u8],
    times: &[i64],
    session: &[u32],
    sessions: usize,
    visible: &mut Vec<usize>,
) -> Option<Vec<SessionCounts>> {
    static KERNEL: Kernel = Kernel::new("sr_import_view");
    if !super::available() {
        return None;
    }
    visible.clear();
    visible.reserve(flags.len());
    let mut counts = vec![SessionCounts::default(); sessions];
    let mut total = [0];
    KERNEL.run(|| unsafe {
        sr_import_view(
            flags.as_ptr(),
            flags.len(),
            times.as_ptr(),
            times.len(),
            session.as_ptr(),
            session.len(),
            visible.as_mut_ptr().cast(),
            flags.len(),
            counts.as_mut_ptr().cast(),
            sessions * 5,
            total.as_mut_ptr(),
            1,
        )
    })?;
    let found = total[0] as usize;
    assert!(found <= flags.len());
    // SAFETY: the kernel wrote `found` rows within the capacity.
    unsafe { visible.set_len(found) };
    Some(counts)
}

/// Curve heights from 0 to 1 for three or four joined channels of counts.
pub fn histogram_heights(bins: &[u64], channels: usize, smooth: bool) -> Option<Vec<f32>> {
    static KERNEL: Kernel = Kernel::new("sr_histogram_heights");
    let mut heights = vec![0.; bins.len()];
    let done = KERNEL.run(|| unsafe {
        sr_histogram_heights(
            bins.as_ptr(),
            bins.len(),
            channels as u32,
            smooth.into(),
            heights.as_mut_ptr(),
            heights.len(),
        )
    })?;
    (done == 1).then_some(heights)
}

fn text<const N: usize>(
    kernel: &Kernel,
    write: impl FnOnce(*mut u8, usize) -> i32,
) -> Option<String> {
    let mut out = [0; N];
    let length = kernel.run(|| write(out.as_mut_ptr(), N))? as usize;
    std::str::from_utf8(&out[..length]).ok().map(str::to_owned)
}

pub fn text_bytes(bytes: u64) -> Option<String> {
    static KERNEL: Kernel = Kernel::new("sr_text_bytes");
    text::<32>(&KERNEL, |out, len| unsafe {
        sr_text_bytes(bytes, out, len)
    })
}

pub fn text_duration(ms: u64) -> Option<String> {
    static KERNEL: Kernel = Kernel::new("sr_text_duration");
    text::<32>(&KERNEL, |out, len| unsafe {
        sr_text_duration(ms, out, len)
    })
}

pub fn text_middle_path(path: &str, limit: usize) -> Option<String> {
    static KERNEL: Kernel = Kernel::new("sr_text_middle_path");
    if path.is_empty() {
        return None;
    }
    let mut out = vec![0; path.len() + 4];
    let length = KERNEL.run(|| unsafe {
        sr_text_middle_path(
            path.as_ptr(),
            path.len(),
            limit as u64,
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    out.truncate(length as usize);
    String::from_utf8(out).ok()
}

// `src/desktop/` compares these with its own implementations. The tests here
// restate the rules in their plainest form and try arguments no view passes.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::fuzzy_score;

    fn random_numbers(mut seed: u64) -> impl FnMut(usize) -> usize {
        move |bound| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % bound
        }
    }

    /// A photo's decision as `marks` packs it.
    #[derive(Clone, Copy)]
    struct Mark {
        rating: usize,
        flag: usize,
        label: usize,
        trashed: bool,
    }
    impl Mark {
        fn random(random: &mut impl FnMut(usize) -> usize) -> Self {
            Self {
                rating: random(8).saturating_sub(2),
                flag: random(4).saturating_sub(1),
                label: random(9).saturating_sub(3),
                trashed: random(6) == 0,
            }
        }
        fn packed(self) -> u16 {
            (self.rating | self.flag << 3 | self.label << 5 | usize::from(self.trashed) << 8) as u16
        }
        fn undecided(self) -> bool {
            self.rating == 0 && self.flag == 0 && !self.trashed
        }
        fn count(self, counts: &mut [u32]) {
            if self.trashed {
                counts[4] += 1;
                return;
            }
            counts[0] += 1;
            counts[1] += u32::from(self.flag == 1);
            counts[2] += u32::from(self.undecided());
            counts[3] += u32::from(self.flag == 2);
            counts[5] += u32::from(self.rating >= 3);
            counts[6 + self.label] += 1;
            counts[12 + self.rating] += 1;
        }
    }

    #[test]
    fn counts_and_filters_follow_the_marks() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = random_numbers(21);
        for round in 0..300 {
            let n = [0, 1, 2, 31, 32, 33, 1_000][round % 7];
            let marks: Vec<Mark> = (0..n).map(|_| Mark::random(&mut random)).collect();
            let packed: Vec<u16> = marks.iter().map(|m| m.packed()).collect();
            let folders = 1 + random(6);
            let folder: Vec<u32> = (0..n).map(|_| random(folders) as u32).collect();
            let camera: Vec<u32> = (0..n).map(|_| random(3) as u32).collect();

            let mut counts = [0; 34];
            marks.iter().for_each(|m| m.count(&mut counts));
            let rows: Vec<u32> = (0..n as u32).filter(|_| random(2) == 0).collect();
            let mut chosen = [0; 34];
            for (counts, rows) in [
                (&mut counts, (0..n as u32).collect::<Vec<_>>()),
                (&mut chosen, rows.clone()),
            ] {
                counts[..18].fill(0);
                for mark in rows.iter().map(|&row| marks[row as usize]) {
                    mark.count(counts);
                    counts[18] += 1;
                    counts[[21, 19, 20][mark.flag]] += 1;
                    counts[22 + mark.rating] += 1;
                    counts[28 + mark.label] += 1;
                }
            }
            assert_eq!(mark_counts(&packed, None), Some(counts));
            assert_eq!(mark_counts(&packed, Some(&rows)), Some(chosen));

            let mut expected = vec![0; folders];
            for (mark, &folder) in marks.iter().zip(&folder) {
                expected[folder as usize] += u32::from(!mark.trashed);
            }
            assert_eq!(folder_counts(&packed, &folder, folders), Some(expected));

            let query = ViewQuery {
                folders_in_scope: &[],
                member: &[],
                filter: random(5) as u32,
                min_rating: random(6) as u8,
                label: (random(3) == 0).then(|| random(6) as u32),
                camera: (random(3) == 0).then(|| random(4) as u32),
                scope_bits: 0,
                listed_bits: 0,
                cameras: 0,
            };
            let expected: Vec<usize> = (0..n)
                .filter(|&i| {
                    let m = marks[i];
                    m.rating >= usize::from(query.min_rating)
                        && query.label.is_none_or(|l| m.label == l as usize)
                        && query.camera.is_none_or(|c| camera[i] == c)
                        && m.trashed == (query.filter == 4)
                        && match query.filter {
                            1 => m.flag == 1,
                            2 => m.undecided(),
                            3 => m.flag == 2,
                            _ => true,
                        }
                })
                .collect();
            let found =
                catalog_filter(&packed, &folder, &camera, &query, Vec::new(), Vec::new()).unwrap();
            assert_eq!(found.visible, expected);
            for (i, &position) in found.positions.iter().enumerate() {
                assert_eq!(expected.get(position) == Some(&i), position != usize::MAX);
            }
            assert_eq!(found.scoped, counts[..18]);
        }
    }

    #[test]
    fn groups_keep_their_members_and_order() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = random_numbers(22);
        for round in 0..200 {
            let n = [0, 1, 9, 700][round % 4];
            // Neighbouring ids, and ids that differ in their high bits only.
            let ids: Vec<i64> = (0..n as i64)
                .map(|i| if round % 2 == 0 { i } else { (i << 40) - 7 })
                .collect();
            let marks: Vec<u16> = (0..n).map(|_| (random(3) as u16) << 3).collect();
            let mut members = Vec::new();
            let mut ends = Vec::new();
            for &id in &ids {
                if random(3) == 0 {
                    ends.push(members.len() as u32);
                }
                members.push(if random(9) == 0 {
                    i64::MIN.wrapping_add(id)
                } else {
                    id
                });
            }
            ends.push(members.len() as u32);
            let found = burst_index(&ids, &marks, &ends, &members).unwrap();
            let mut start = 0;
            let mut unresolved = 0;
            let mut grouped = 0;
            for (g, &end) in ends.iter().enumerate() {
                let group = &members[start..end as usize];
                let mut picks = 0;
                for (frame, id) in group.iter().enumerate() {
                    if let Some(i) = ids.iter().position(|other| other == id) {
                        assert_eq!((found.group[i], found.frame[i]), (g as u32, frame as u32));
                        picks += u32::from(marks[i] >> 3 == 1);
                        grouped += 1;
                    }
                }
                assert_eq!(found.picks[g], picks);
                unresolved += usize::from(group.len() > 1 && picks == 0);
                start = end as usize;
            }
            assert_eq!(found.unresolved, unresolved);
            assert_eq!(
                found.group.iter().filter(|g| **g != u32::MAX).count(),
                grouped
            );

            let groups = 1 + random(40);
            let rows: Vec<usize> = (0..n).map(|i| i * 3).collect();
            let group: Vec<u32> = (0..n)
                .map(|_| {
                    if random(5) == 0 {
                        u32::MAX
                    } else {
                        random(groups) as u32
                    }
                })
                .collect();
            let mut expected: Vec<usize> = (0..n).collect();
            expected.sort_by_key(|&i| group[i]);
            expected.iter_mut().for_each(|i| *i *= 3);
            assert_eq!(order_by_group(&rows, &group, groups), Some(expected));
        }
    }

    #[test]
    fn filename_search_ranks_prefixes_then_short_names() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = random_numbers(23);
        for round in 0..400 {
            let letters = b"aAbB01_.@`[{";
            let mut text = |most: usize| -> Vec<u8> {
                let count = random(most + 1);
                (0..count).map(|_| letters[random(letters.len())]).collect()
            };
            let count = [0, 1, 3, 90, 500][round % 5];
            let names: Vec<_> = (0..count)
                .map(|i| text(if i % 40 == 0 { 90 } else { 7 }))
                .collect();
            let mut ends = Vec::new();
            let mut length = 0;
            for name in &names {
                length += name.len() as u32;
                ends.push(length);
            }
            let mut needle = text(3);
            needle.push(b'a');
            let folded = needle.to_ascii_lowercase();
            let mut expected: Vec<_> = names
                .iter()
                .enumerate()
                .filter_map(|(i, name)| {
                    let name = name.to_ascii_lowercase();
                    let mut places = name.windows(folded.len());
                    let place = places.position(|part| part == folded)?;
                    Some((place > 0, name.len(), i))
                })
                .collect();
            expected.sort_unstable();
            for limit in [1, 8, 50] {
                let found = search_names(&names.concat(), &ends, &needle, limit).unwrap();
                assert_eq!(found.1, expected.len());
                assert_eq!(found.0, expected[..expected.len().min(limit)]);
            }
        }
    }

    #[test]
    fn ascii_titles_score_as_fuzzy_score_does() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = random_numbers(24);
        let mut text = |most: usize| -> String {
            let count = random(most + 1);
            (0..count)
                .map(|_| char::from(b"abAB 1-\t."[random(9)]))
                .collect()
        };
        for _ in 0..20_000 {
            let (title, search, query) = (text(9), text(14), text(4));
            let joined = format!("{title}{search}");
            let ends = [title.len() as u32, joined.len() as u32];
            let (tiers, scores) = match_titles(joined.as_bytes(), &ends, &query).unwrap();
            let expected = fuzzy_score(&query, &search);
            assert_eq!(
                scores[0],
                expected.unwrap_or(NO_MATCH),
                "{query:?} {search:?}"
            );
            if expected.is_some() {
                let phrase = query.trim().to_lowercase();
                let tier = if title.to_lowercase().contains(&phrase) {
                    0
                } else {
                    2 - u8::from(fuzzy_score(&phrase, &title).is_some())
                };
                assert_eq!(tiers[0], tier, "{query:?} {title:?}");
            }
        }
    }

    #[test]
    fn import_sessions_split_where_the_timeline_does() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = random_numbers(25);
        for round in 0..200 {
            let n = [0, 1, 2, 60][round % 4];
            let mut time = random(1 << 30) as i64 * 1_000;
            let times: Vec<i64> = (0..n)
                .map(|_| {
                    time += (random(5) as i64 - 1) * 60_000 * random(60) as i64;
                    time
                })
                .collect();
            let captures: Vec<_> = times
                .iter()
                .map(|&t| {
                    chrono::DateTime::from_timestamp_millis(t)
                        .unwrap()
                        .naive_utc()
                })
                .enumerate()
                .collect();
            let gap = 1 + random(90) as u32;
            let expected = crate::ingest::timeline_from_times(captures, gap, 0);
            let days: Vec<i32> = times
                .iter()
                .map(|t| t.div_euclid(86_400_000) as i32)
                .collect();
            let (sessions, count) =
                import_sessions(&times, &days, i64::from(gap) * 60_000).unwrap();
            assert_eq!(count, expected.len());
            for (s, session) in expected.iter().enumerate() {
                assert!(session.ids.iter().all(|&i| sessions[i] as usize == s));
            }

            let flags: Vec<u8> = (0..n).map(|_| random(16) as u8).collect();
            // Sessions beyond the counts are listed but not counted.
            let kept = count.saturating_sub(random(2));
            let mut visible = vec![7; random(4)];
            let counts = import_view(&flags, &times, &sessions, kept, &mut visible).unwrap();
            let shown: Vec<usize> = (0..n).filter(|&i| flags[i] & 1 != 0).collect();
            assert_eq!(visible, shown);
            for (s, found) in counts.iter().enumerate() {
                let ids: Vec<usize> = shown
                    .iter()
                    .copied()
                    .filter(|&i| sessions[i] as usize == s)
                    .collect();
                let bit = |bit: u8| ids.iter().filter(|&&i| flags[i] & bit != 0).count() as u32;
                assert_eq!(
                    [found.shown, found.checked, found.videos],
                    [bit(1), bit(2), bit(4)]
                );
                if !ids.is_empty() {
                    let first = ids.iter().map(|&i| times[i]).min().unwrap();
                    let last = ids.iter().map(|&i| times[i]).max().unwrap();
                    assert_eq!(times[found.first as usize], first);
                    assert_eq!(times[found.last as usize], last);
                }
            }
        }
    }

    #[test]
    fn strip_cells_and_histogram_heights_stay_in_range() {
        if !crate::kernels::available() {
            return;
        }
        let mut random = random_numbers(26);
        for round in 0..200 {
            let n = [1, 2, 50, 3_000][round % 4];
            let marks: Vec<u16> = (0..n).map(|_| Mark::random(&mut random).packed()).collect();
            let rows: Vec<usize> = (0..n).rev().collect();
            let cells = 1 + random(n.min(400));
            let found = ledger_cells(&rows, &marks, cells).unwrap();
            let photos: u32 = found.counts.iter().flatten().sum();
            assert_eq!(photos as usize, n);
            let reviewed = marks.iter().filter(|m| *m & 0b1_0001_1111 != 0).count();
            assert_eq!(found.totals[2] as usize, reviewed);
            let (edges, kinds) = ledger_quads(&found.kinds, 300.).unwrap();
            assert_eq!(edges.len(), kinds.len());
            assert_eq!(edges.iter().map(|quad| quad[1]).sum::<f32>(), 300.);

            let bins: Vec<u64> = (0..768).map(|_| random(1 << 20) as u64).collect();
            let heights = histogram_heights(&bins, 3, round % 2 == 0).unwrap();
            assert!(heights.iter().all(|h| (0. ..=1.).contains(h)));
            assert!(heights.contains(&1.));
        }
        assert_eq!(histogram_heights(&[1 << 52; 15], 3, true), None);
    }

    #[test]
    fn text_reads_as_the_interface_writes_it() {
        if !crate::kernels::available() {
            return;
        }
        for (bytes, text) in [
            (0, "0 B"),
            (999, "999 B"),
            (1_000, "1.0 KB"),
            (2_450_000, "2.5 MB"),
            (9_949_999, "9.9 MB"),
            (48_000_000_000, "48 GB"),
            (u64::MAX, "18446744 TB"),
        ] {
            assert_eq!(text_bytes(bytes).as_deref(), Some(text), "{bytes}");
        }
        for (ms, text) in [
            (0, "0 s"),
            (500, "0.5 s"),
            (2_000, "2 s"),
            (3_600_000, "60 min"),
        ] {
            assert_eq!(text_duration(ms).as_deref(), Some(text));
        }
        let path = "/home/me/Pictures/Library/2026";
        assert_eq!(text_middle_path(path, 40).as_deref(), Some(path));
        assert_eq!(
            text_middle_path(path, 22).as_deref(),
            Some("/home/…/Library/2026")
        );
        assert_eq!(text_middle_path("", 3), None);
    }

    /// Lengths that disagree and indices out of range are refused. These call
    /// the kernels themselves: a wrapper would stop using one that fails.
    #[test]
    fn kernels_refuse_arguments_that_do_not_fit() {
        if !crate::kernels::available() {
            return;
        }
        let marks = [0u16; 4];
        let far = [9u32; 4];
        let mut counts = [0u32; 41];
        let mut wide = [0u64; 8];
        let mut narrow = [0u32; 16];
        let mut bytes = [0u8; 8];
        // SAFETY: every length passed is at most that of the array behind it.
        unsafe {
            let (c, w, n, b) = (
                counts.as_mut_ptr(),
                wide.as_mut_ptr(),
                narrow.as_mut_ptr(),
                bytes.as_mut_ptr(),
            );
            assert!(sr_mark_counts(marks.as_ptr(), 4, far.as_ptr(), 4, 0, c, 34) <= 0);
            assert!(sr_mark_counts(marks.as_ptr(), 4, far.as_ptr(), 0, 1, c, 33) <= 0);
            assert!(sr_folder_counts(marks.as_ptr(), 4, far.as_ptr(), 4, n, 3) <= 0);
            assert!(sr_folder_counts(marks.as_ptr(), 4, far.as_ptr(), 3, n, 16) <= 0);
            let query = [0u32, 0, 255, u32::MAX, 0, 0, 7];
            for (folders, places, words) in [(3, 4, 6), (4, 3, 6), (4, 4, 5), (4, 4, 7)] {
                let rows = w.add(4);
                let result = sr_catalog_filter(
                    marks.as_ptr(),
                    4,
                    far.as_ptr(),
                    folders,
                    far.as_ptr(),
                    4,
                    b,
                    0,
                    b,
                    0,
                    query.as_ptr(),
                    words,
                    w,
                    4,
                    rows,
                    places,
                    c,
                    41,
                    n,
                    0,
                );
                assert!(result <= 0);
            }
            let ids = [1u64, 2, 3, 4];
            // Ends that go backwards, and past the members.
            for ends in [[3u32, 1], [2, 5]] {
                let result = sr_burst_index(
                    ids.as_ptr(),
                    4,
                    marks.as_ptr(),
                    4,
                    ends.as_ptr(),
                    2,
                    ids.as_ptr(),
                    4,
                    n,
                    4,
                    n.add(4),
                    4,
                    n.add(8),
                    3,
                );
                assert!(result <= 0);
            }
            assert!(sr_order_by_group(ids.as_ptr(), 4, far.as_ptr(), 3, 2, w, 4) <= 0);
            // Rows past the catalog, then more cells than rows.
            assert!(
                sr_ledger_cells([7u64; 4].as_ptr(), 4, marks.as_ptr(), 4, b, 2, n, 8, c, 3) <= 0
            );
            assert!(sr_ledger_cells(ids.as_ptr(), 1, marks.as_ptr(), 4, b, 2, n, 8, c, 3) <= 0);
            // Ends that miss the end of the text, or run past it.
            for ends in [[1u32, 3], [2, 9]] {
                let names = b"abcd".as_ptr();
                assert!(sr_search_names(names, 4, ends.as_ptr(), 2, names, 1, w, 2, c, 2) <= 0);
            }
            let score = narrow.as_mut_ptr().cast::<i32>();
            assert!(
                sr_match_titles(
                    b"abcd".as_ptr(),
                    4,
                    [3u32, 9].as_ptr(),
                    2,
                    b"a".as_ptr(),
                    1,
                    b,
                    1,
                    score,
                    1
                ) <= 0
            );
            assert!(
                sr_match_titles(
                    b"abcd".as_ptr(),
                    4,
                    [3u32, 1].as_ptr(),
                    2,
                    b"a".as_ptr(),
                    1,
                    b,
                    1,
                    score,
                    1
                ) <= 0
            );
            assert!(sr_histogram_heights(w, 8, 3, 1, score.cast(), 8) <= 0);
            assert!(sr_histogram_heights(w, 0, 3, 1, score.cast(), 0) <= 0);
            assert!(sr_text_bytes(u64::MAX, b, 3) <= 0);
            assert!(sr_text_duration(u64::MAX, b, 8) <= 0);
            assert!(sr_text_middle_path(b"a/b".as_ptr(), 3, 1, b, 5) <= 0);
        }
    }
}
