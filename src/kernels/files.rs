//! Decisions about files: sidecars of a folder, names of a batch rename, paths in stored
//! metadata, duplicate groups (`kernels/files/`). Nothing here touches the disk.
//!
//! Lists go to the kernels as one text and the end of each item. Paths and names are raw bytes.
pub(crate) use super::available;
use super::{Kernel, blood};
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

blood! {
    fn sr_sidecar_index(names: *const u8, names_len: usize, ends: *const u32, ends_len: usize, inspect_unknown: u32, kinds: *mut u8, kinds_len: usize, folded: *mut u8, folded_len: usize, order: *mut u32, order_len: usize, count: *mut u32, count_len: usize) -> i32;
    fn sr_sidecar_match(folded: *const u8, folded_len: usize, ends: *const u32, ends_len: usize, names: *const u8, names_len: usize, kinds: *const u8, kinds_len: usize, order: *const u32, order_len: usize, photo: *const u8, photo_len: usize, inspect_unknown: u32, found: *mut u32, found_len: usize, counts: *mut u32, counts_len: usize) -> i32;
    fn sr_rename_next(text: *mut u8, text_len: usize, keys: *mut u32, keys_len: usize, slots: *mut u32, slots_len: usize, runs: *mut u32, runs_len: usize, used: *mut u32, used_len: usize, seed: u64, parts: *const u8, parts_len: usize, ends: *const u32, ends_len: usize, folder: u32, exact_folder: u32, start: u32, verdict: u32, chosen: *mut u32, chosen_len: usize) -> i32;
    fn sr_rename_claim(text: *mut u8, text_len: usize, keys: *mut u32, keys_len: usize, slots: *mut u32, slots_len: usize, runs: *mut u32, runs_len: usize, used: *mut u32, used_len: usize, seed: u64, parts: *const u8, parts_len: usize, ends: *const u32, ends_len: usize, folder: u32, number: u32) -> i32;
    fn sr_move_metadata(data: *const u8, data_len: usize, mode: u32, from: *const u8, from_len: usize, to: *const u8, to_len: usize, path: *const u8, path_len: usize, out: *mut u8, out_len: usize, length: *mut u64, length_len: usize) -> i32;
    fn sr_cleanup_roles(media: *const u8, media_len: usize, media_ends: *const u32, media_ends_len: usize, keepers: *const u32, keepers_len: usize, edits: *const u8, edits_len: usize, edit_ends: *const u32, edit_ends_len: usize, shared: *const u8, shared_len: usize, owners: *const u32, owners_len: usize, owner_ends: *const u32, owner_ends_len: usize, answers: *mut u32, answers_len: usize) -> i32;
    fn sr_group_keys(text: *const u8, text_len: usize, ends: *const u32, ends_len: usize, order: *mut u32, order_len: usize, groups: *mut u32, groups_len: usize, count: *mut u32, count_len: usize) -> i32;
    fn sr_order_paths(text: *mut u8, text_len: usize, ends: *const u32, ends_len: usize, order: *mut u32, order_len: usize) -> i32;
    fn sr_fingerprint(numbers: *const u64, numbers_len: usize, before_epoch: u32, changed: *const i64, changed_len: usize, out: *mut u8, out_len: usize) -> i32;
    fn sr_encode_path(path: *const u8, path_len: usize, out: *mut u8, out_len: usize, length: *mut u64, length_len: usize) -> i32;
    fn sr_mount_point(path: *const u8, path_len: usize, table: *const u8, table_len: usize, length: *mut u64, length_len: usize) -> i32;
    fn sr_path_within(path: *const u8, path_len: usize, folder: *const u8, folder_len: usize) -> i32;
    fn sr_renamed_part(before: *const u8, before_len: usize, after: *const u8, after_len: usize, lengths: *mut u64, lengths_len: usize) -> i32;
    fn sr_moved_primary(original: *const u8, original_len: usize, relative: *const u8, relative_len: usize, moved: *const u8, moved_len: usize) -> i32;
    fn sr_kept_place(path: *const u8, path_len: usize) -> i32;
}

#[cfg(test)]
pub(crate) use super::in_rust;

fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

/// The start of `path` up to a slash or its end.
pub(crate) fn head(path: &Path, length: usize) -> &Path {
    // SAFETY: bytes next to a slash never belong to one character.
    Path::new(unsafe { OsStr::from_encoded_bytes_unchecked(&bytes(path)[..length]) })
}

/// Texts stored one behind the other, with the end of each.
#[derive(Debug, Default)]
pub(crate) struct List {
    text: Vec<u8>,
    ends: Vec<u32>,
}
impl List {
    pub(crate) fn with_capacity(items: usize, bytes: usize) -> Self {
        Self {
            text: Vec::with_capacity(bytes),
            ends: Vec::with_capacity(items),
        }
    }
    fn clear(&mut self) {
        self.text.clear();
        self.ends.clear();
    }
    /// Adds one item made of `parts`.
    pub(crate) fn push(&mut self, parts: &[&[u8]]) {
        for part in parts {
            self.text.extend_from_slice(part);
        }
        self.end();
    }
    /// Ends the item whose bytes were appended to `text`.
    fn end(&mut self) {
        // A list above 4 GB gets an end the kernels refuse.
        self.ends
            .push(u32::try_from(self.text.len()).unwrap_or(u32::MAX));
    }
    fn get(&self, index: usize) -> &[u8] {
        let from = index
            .checked_sub(1)
            .map_or(0, |before| self.ends[before] as usize);
        &self.text[from..self.ends[index] as usize]
    }
}

/// The files of one folder, for finding what belongs to a photo.
#[derive(Debug)]
pub(crate) struct SidecarIndex {
    names: List,
    folded: Vec<u8>,
    kinds: Vec<u8>,
    order: Vec<u32>,
    inspect_unknown: bool,
}

/// What [`SidecarIndex::find`] found for one photo. The numbers are positions of names.
#[derive(Debug, Default)]
pub(crate) struct Sidecars {
    /// Sorted by name, with whether the sidecar is named after the stem alone.
    pub sidecars: Vec<(usize, bool)>,
    /// Every photo with this stem, including this one.
    pub siblings: Vec<usize>,
    /// Another file with this name or stem that is neither photo nor known sidecar.
    pub unknown: bool,
}

impl SidecarIndex {
    /// `names` holds every name in the folder and `photos` whether it is a photo.
    pub(crate) fn new(names: List, photos: Vec<u8>, inspect_unknown: bool) -> Option<Self> {
        static KERNEL: Kernel = Kernel::new("sr_sidecar_index");
        // The position shares its number with a mark in the top bit.
        if names.ends.len() >= 1 << 31 {
            return None;
        }
        let mut index = Self {
            folded: vec![0; names.text.len()],
            order: vec![0; names.ends.len()],
            kinds: photos,
            names,
            inspect_unknown,
        };
        let mut count = [0u32];
        // SAFETY: each pointer covers its length and the outputs are separate.
        KERNEL.run(|| unsafe {
            sr_sidecar_index(
                index.names.text.as_ptr(),
                index.names.text.len(),
                index.names.ends.as_ptr(),
                index.names.ends.len(),
                u32::from(inspect_unknown),
                index.kinds.as_mut_ptr(),
                index.kinds.len(),
                index.folded.as_mut_ptr(),
                index.folded.len(),
                index.order.as_mut_ptr(),
                index.order.len(),
                count.as_mut_ptr(),
                count.len(),
            )
        })?;
        index.order.truncate(count[0] as usize);
        Some(index)
    }

    pub(crate) fn name(&self, index: usize) -> &OsStr {
        // SAFETY: every item was a whole file name when it was added.
        unsafe { OsStr::from_encoded_bytes_unchecked(self.names.get(index)) }
    }

    pub(crate) fn find(&self, photo: &OsStr) -> Option<Sidecars> {
        static KERNEL: Kernel = Kernel::new("sr_sidecar_match");
        let photo = photo.as_encoded_bytes();
        let mut few = [0u32; 32];
        let mut many = Vec::new();
        let mut found: &mut [u32] = &mut few;
        loop {
            let mut counts = [0u32; 3];
            // SAFETY: each pointer covers its length and the outputs are separate.
            let code = KERNEL.run(|| unsafe {
                sr_sidecar_match(
                    self.folded.as_ptr(),
                    self.folded.len(),
                    self.names.ends.as_ptr(),
                    self.names.ends.len(),
                    self.names.text.as_ptr(),
                    self.names.text.len(),
                    self.kinds.as_ptr(),
                    self.kinds.len(),
                    self.order.as_ptr(),
                    self.order.len(),
                    photo.as_ptr(),
                    photo.len(),
                    u32::from(self.inspect_unknown),
                    found.as_mut_ptr(),
                    found.len(),
                    counts.as_mut_ptr(),
                    counts.len(),
                )
            })?;
            let (sidecars, siblings) = (counts[0] as usize, counts[1] as usize);
            if code == 1 {
                let (sidecars, rest) = found.split_at(sidecars);
                return Some(Sidecars {
                    sidecars: sidecars
                        .iter()
                        .map(|value| ((value & !(1 << 31)) as usize, value >> 31 != 0))
                        .collect(),
                    siblings: rest[..siblings].iter().map(|&i| i as usize).collect(),
                    unknown: counts[2] != 0,
                });
            }
            if !many.is_empty() {
                return None;
            }
            many.resize(sidecars + siblings, 0);
            found = &mut many;
        }
    }
}

/// The names a batch rename has given out and the numbers it found taken on disk. Kernels do not
/// keep memory between calls, so their table lives here.
pub(crate) struct NameTable {
    text: Vec<u8>,
    keys: Vec<u32>,
    slots: Vec<u32>,
    runs: Vec<u32>,
    used: [u32; 3],
    seed: u64,
    parts: List,
    folder: u32,
    exact_folder: u32,
}

/// The first number that is free as far as the table knows.
pub(crate) enum NextName {
    /// 0 for no number at all.
    Number(u32),
    Exhausted,
}

/// What the disk said about the last number.
#[derive(Clone, Copy)]
pub(crate) enum Verdict {
    Start,
    /// Taken for now. Another photo of the batch may own the file.
    Taken,
    /// The name of this file belongs to something outside the batch.
    Unowned(usize),
}

impl NameTable {
    /// `files` is how many names the whole batch claims.
    pub(crate) fn new(files: usize) -> Option<Self> {
        // Every file adds at most three keys. Keep half of the slots free.
        let keys = files.checked_mul(3).filter(|&n| n < 1 << 29)?;
        available().then(|| Self {
            text: Vec::new(),
            keys: vec![0; keys * 5],
            slots: vec![0; (keys * 2).next_power_of_two().max(8)],
            runs: Vec::new(),
            used: [0; 3],
            seed: std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0u8),
            parts: List::default(),
            folder: 0,
            exact_folder: 0,
        })
    }

    /// Starts a photo whose files are called `base` + number + `suffix` in one folder. The
    /// numbers stand for the folder with and without regard to case.
    pub(crate) fn photo(&mut self, folder: u32, exact_folder: u32, names: &[(String, String)]) {
        (self.folder, self.exact_folder) = (folder, exact_folder);
        self.parts.clear();
        for (base, suffix) in names {
            if base.is_ascii() && suffix.is_ascii() {
                let from = self.parts.text.len();
                self.parts.push(&[base.as_bytes(), suffix.as_bytes()]);
                self.parts.push(&[base.as_bytes()]);
                self.parts.push(&[suffix.as_bytes()]);
                self.parts.text[from..].make_ascii_lowercase();
            } else {
                // The case of a letter can depend on its neighbours, so the parts need not make
                // the whole.
                self.parts
                    .push(&[format!("{base}{suffix}").to_lowercase().as_bytes()]);
                self.parts.push(&[base.to_lowercase().as_bytes()]);
                self.parts.push(&[suffix.to_lowercase().as_bytes()]);
            }
            self.parts.push(&[base.as_bytes()]);
            self.parts.push(&[suffix.as_bytes()]);
        }
    }

    /// Makes room for what one call can add.
    fn grow(&mut self) {
        let files = self.parts.ends.len() / 5;
        let text = self.used[0] as usize + 3 * self.parts.text.len() + 32 * files;
        if self.text.len() < text {
            self.text.resize(text.max(2 * self.text.len()), 0);
        }
        let runs = 3 * (self.used[2] as usize + files + 1);
        if self.runs.len() < runs {
            self.runs.resize(runs.max(2 * self.runs.len()), 0);
        }
    }

    /// Finds the next number after the verdict on `number`.
    pub(crate) fn next(&mut self, number: u32, verdict: Verdict) -> Option<NextName> {
        static KERNEL: Kernel = Kernel::new("sr_rename_next");
        self.grow();
        let verdict = match verdict {
            Verdict::Start => 0,
            Verdict::Taken => 1,
            Verdict::Unowned(file) => file as u32 + 2,
        };
        let mut chosen = [0u32];
        // SAFETY: each pointer covers its length and the outputs are separate.
        let code = KERNEL.run(|| unsafe {
            sr_rename_next(
                self.text.as_mut_ptr(),
                self.text.len(),
                self.keys.as_mut_ptr(),
                self.keys.len(),
                self.slots.as_mut_ptr(),
                self.slots.len(),
                self.runs.as_mut_ptr(),
                self.runs.len(),
                self.used.as_mut_ptr(),
                self.used.len(),
                self.seed,
                self.parts.text.as_ptr(),
                self.parts.text.len(),
                self.parts.ends.as_ptr(),
                self.parts.ends.len(),
                self.folder,
                self.exact_folder,
                number,
                verdict,
                chosen.as_mut_ptr(),
                chosen.len(),
            )
        })?;
        Some(if code == 1 {
            NextName::Number(chosen[0])
        } else {
            NextName::Exhausted
        })
    }

    /// Gives `number` to the photo.
    pub(crate) fn claim(&mut self, number: u32) -> Option<()> {
        static KERNEL: Kernel = Kernel::new("sr_rename_claim");
        self.grow();
        // SAFETY: each pointer covers its length and the outputs are separate.
        KERNEL
            .run(|| unsafe {
                sr_rename_claim(
                    self.text.as_mut_ptr(),
                    self.text.len(),
                    self.keys.as_mut_ptr(),
                    self.keys.len(),
                    self.slots.as_mut_ptr(),
                    self.slots.len(),
                    self.runs.as_mut_ptr(),
                    self.runs.len(),
                    self.used.as_mut_ptr(),
                    self.used.len(),
                    self.seed,
                    self.parts.text.as_ptr(),
                    self.parts.text.len(),
                    self.parts.ends.as_ptr(),
                    self.parts.ends.len(),
                    self.folder,
                    number,
                )
            })
            .map(|_| ())
    }
}

/// What moved, for [`move_metadata`].
#[derive(Clone, Copy)]
pub(crate) enum Moved<'a> {
    /// The folder that held the photo, from one path to the other.
    Folder(&'a str, &'a str),
    Photo,
    Companion,
}

/// The stored metadata of a photo with the paths changed for a move to `path`. `None` also for
/// text that only a JSON parser can rewrite.
pub(crate) fn move_metadata(data: &str, moved: Moved<'_>, path: &str) -> Option<String> {
    static KERNEL: Kernel = Kernel::new("sr_move_metadata");
    let (mode, from, to) = match moved {
        Moved::Folder(from, to) => (0, from, to),
        Moved::Photo => (1, "", ""),
        Moved::Companion => (2, "", ""),
    };
    if !available() {
        return None;
    }
    // Enough unless a path needs escapes.
    let mut out = vec![0u8; data.len() + 2 * path.len() + 2 * to.len() + 16];
    for _ in 0..2 {
        let mut length = [0u64];
        // SAFETY: each pointer covers its length and the outputs are separate.
        let code = KERNEL.run(|| unsafe {
            sr_move_metadata(
                data.as_ptr(),
                data.len(),
                mode,
                from.as_ptr(),
                from.len(),
                to.as_ptr(),
                to.len(),
                path.as_ptr(),
                path.len(),
                out.as_mut_ptr(),
                out.len(),
                length.as_mut_ptr(),
                length.len(),
            )
        })?;
        match code {
            1 => {
                out.truncate(length[0] as usize);
                return String::from_utf8(out).ok();
            }
            3 => out.resize(length[0] as usize, 0),
            _ => return None,
        }
    }
    None
}

/// What has to happen before a duplicate's edit can go, see [`cleanup_roles`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum EditRole {
    /// The file stays because another photo needs it.
    Stays,
    /// The keeper has no single file in the same role.
    Alone,
    /// It must equal the keeper's file at this position.
    Counterpart(usize),
}

/// Photos and edits for [`cleanup_roles`].
#[derive(Default)]
pub(crate) struct CleanupLists {
    media: List,
    keepers: Vec<u32>,
    edits: List,
    shared: Vec<u8>,
    owners: Vec<u32>,
    owner_ends: Vec<u32>,
}
impl CleanupLists {
    /// `keeper` is the position of the photo that stands in for this one.
    pub(crate) fn photo(&mut self, path: &Path, companion: Option<&Path>, keeper: Option<usize>) {
        self.media.push(&[bytes(path)]);
        self.media.push(&[companion.map_or(&[], bytes)]);
        self.keepers.push(
            keeper
                .and_then(|i| u32::try_from(i).ok())
                .unwrap_or(u32::MAX),
        );
    }
    pub(crate) fn edit(&mut self, path: &Path, shared: bool, owners: impl Iterator<Item = usize>) {
        self.edits.push(&[bytes(path)]);
        self.shared.push(u8::from(shared));
        self.owners.extend(owners.map(|i| i as u32));
        self.owner_ends.push(self.owners.len() as u32);
    }
}

/// One answer for every owner of every edit, in the order they were added.
pub(crate) fn cleanup_roles(lists: &CleanupLists) -> Option<Vec<EditRole>> {
    static KERNEL: Kernel = Kernel::new("sr_cleanup_roles");
    let mut answers = vec![0u32; lists.owners.len()];
    // SAFETY: each pointer covers its length and the output is separate.
    let code = KERNEL.run(|| unsafe {
        sr_cleanup_roles(
            lists.media.text.as_ptr(),
            lists.media.text.len(),
            lists.media.ends.as_ptr(),
            lists.media.ends.len(),
            lists.keepers.as_ptr(),
            lists.keepers.len(),
            lists.edits.text.as_ptr(),
            lists.edits.text.len(),
            lists.edits.ends.as_ptr(),
            lists.edits.ends.len(),
            lists.shared.as_ptr(),
            lists.shared.len(),
            lists.owners.as_ptr(),
            lists.owners.len(),
            lists.owner_ends.as_ptr(),
            lists.owner_ends.len(),
            answers.as_mut_ptr(),
            answers.len(),
        )
    })?;
    (code == 1).then(|| {
        answers
            .into_iter()
            .map(|answer| match answer {
                0 => EditRole::Stays,
                1 => EditRole::Alone,
                file => EditRole::Counterpart(file as usize - 2),
            })
            .collect()
    })
}

/// Positions of `keys` sorted by their bytes, equal ones in input order, and the end in them of
/// each run of equal keys.
pub(crate) fn group_keys(keys: &List) -> Option<(Vec<u32>, Vec<u32>)> {
    static KERNEL: Kernel = Kernel::new("sr_group_keys");
    let mut order = vec![0u32; keys.ends.len()];
    let mut groups = vec![0u32; keys.ends.len()];
    let mut count = [0u32];
    // SAFETY: each pointer covers its length and the outputs are separate.
    KERNEL.run(|| unsafe {
        sr_group_keys(
            keys.text.as_ptr(),
            keys.text.len(),
            keys.ends.as_ptr(),
            keys.ends.len(),
            order.as_mut_ptr(),
            order.len(),
            groups.as_mut_ptr(),
            groups.len(),
            count.as_mut_ptr(),
            count.len(),
        )
    })?;
    groups.truncate(count[0] as usize);
    Some((order, groups))
}

/// Positions of `keys` sorted as paths. Each key is one byte above zero, which sorts first, and a
/// path. `None` also for unusual paths.
pub(crate) fn order_paths(mut keys: List) -> Option<Vec<u32>> {
    static KERNEL: Kernel = Kernel::new("sr_order_paths");
    let mut order = vec![0u32; keys.ends.len()];
    // SAFETY: each pointer covers its length and the outputs are separate.
    let code = KERNEL.run(|| unsafe {
        sr_order_paths(
            keys.text.as_mut_ptr(),
            keys.text.len(),
            keys.ends.as_ptr(),
            keys.ends.len(),
            order.as_mut_ptr(),
            order.len(),
        )
    })?;
    (code == 1).then_some(order)
}

/// `numbers`: length, then seconds and nanoseconds of the modification time, device, inode.
#[cfg(unix)]
pub(crate) fn fingerprint(
    numbers: [u64; 5],
    before_epoch: bool,
    changed: [i64; 2],
) -> Option<String> {
    static KERNEL: Kernel = Kernel::new("sr_fingerprint");
    let mut out = [0u8; 160];
    // SAFETY: each pointer covers its length and the output is separate.
    let length = KERNEL.run(|| unsafe {
        sr_fingerprint(
            numbers.as_ptr(),
            numbers.len(),
            u32::from(before_epoch),
            changed.as_ptr(),
            changed.len(),
            out.as_mut_ptr(),
            out.len(),
        )
    })?;
    std::str::from_utf8(&out[..length as usize])
        .ok()
        .map(str::to_owned)
}

/// A path in the percent-encoding of Trash restore records.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn encode_path(path: &Path) -> Option<String> {
    static KERNEL: Kernel = Kernel::new("sr_encode_path");
    if !available() {
        return None;
    }
    let path = bytes(path);
    let mut out = vec![0u8; path.len() * 3];
    let mut length = [0u64];
    // SAFETY: each pointer covers its length and the outputs are separate.
    KERNEL.run(|| unsafe {
        sr_encode_path(
            path.as_ptr(),
            path.len(),
            out.as_mut_ptr(),
            out.len(),
            length.as_mut_ptr(),
            length.len(),
        )
    })?;
    out.truncate(length[0] as usize);
    String::from_utf8(out).ok()
}

/// How much of `path` is its mount point. `None` also when the table does not tell.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn mount_point(path: &Path, table: &[u8]) -> Option<usize> {
    static KERNEL: Kernel = Kernel::new("sr_mount_point");
    let path = bytes(path);
    let mut length = [0u64];
    // SAFETY: each pointer covers its length and the output is separate.
    let code = KERNEL.run(|| unsafe {
        sr_mount_point(
            path.as_ptr(),
            path.len(),
            table.as_ptr(),
            table.len(),
            length.as_mut_ptr(),
            length.len(),
        )
    })?;
    (code == 1).then_some(length[0] as usize)
}

/// `path` with the folder `from` at its start replaced by `to`. The outer `None` leaves the
/// question to Rust.
pub(crate) fn rebase(path: &Path, from: &Path, to: &Path) -> Option<Option<PathBuf>> {
    static KERNEL: Kernel = Kernel::new("sr_path_within");
    let (path, from) = (bytes(path), bytes(from));
    if bytes(to).last().is_none_or(|&byte| byte == b'/') {
        return None;
    }
    // SAFETY: each pointer covers its length.
    let code = KERNEL
        .run(|| unsafe { sr_path_within(path.as_ptr(), path.len(), from.as_ptr(), from.len()) })?;
    match code {
        1 => {
            let rest = &path[from.len()..];
            let mut moved = OsString::with_capacity(bytes(to).len() + rest.len());
            moved.push(to);
            // SAFETY: the rest starts at a slash, which is never part of a character.
            moved.push(unsafe { OsStr::from_encoded_bytes_unchecked(rest) });
            Some(Some(moved.into()))
        }
        2 => Some(None),
        _ => None,
    }
}

/// How much of both paths names the one folder that differs. The outer `None` leaves the
/// question to Rust.
pub(crate) fn renamed_part(before: &Path, after: &Path) -> Option<Option<(usize, usize)>> {
    static KERNEL: Kernel = Kernel::new("sr_renamed_part");
    let (before, after) = (bytes(before), bytes(after));
    let mut lengths = [0u64; 2];
    // SAFETY: each pointer covers its length and the output is separate.
    let code = KERNEL.run(|| unsafe {
        sr_renamed_part(
            before.as_ptr(),
            before.len(),
            after.as_ptr(),
            after.len(),
            lengths.as_mut_ptr(),
            lengths.len(),
        )
    })?;
    match code {
        1 => Some(Some((lengths[0] as usize, lengths[1] as usize))),
        2 => Some(None),
        _ => None,
    }
}

/// Whether `moved` is where an import put `original` before it was moved in its library.
pub(crate) fn moved_primary(original: &Path, relative: &str, moved: &str) -> Option<bool> {
    static KERNEL: Kernel = Kernel::new("sr_moved_primary");
    let original = bytes(original);
    // SAFETY: each pointer covers its length.
    let code = KERNEL.run(|| unsafe {
        sr_moved_primary(
            original.as_ptr(),
            original.len(),
            relative.as_ptr(),
            relative.len(),
            moved.as_ptr(),
            moved.len(),
        )
    })?;
    (code < 3).then_some(code == 1)
}

/// Whether an absolute path avoids every Trash folder and `..`.
pub(crate) fn kept_place(path: &Path) -> Option<bool> {
    static KERNEL: Kernel = Kernel::new("sr_kept_place");
    let path = bytes(path);
    // SAFETY: the pointer covers its length.
    KERNEL
        .run(|| unsafe { sr_kept_place(path.as_ptr(), path.len()) })
        .map(|code| code == 1)
}

/// For the parity tests, which sit beside the Rust versions they check.
#[cfg(test)]
pub(crate) mod testing {
    use rand::{Rng, SeedableRng, rngs::StdRng, seq::IndexedRandom};
    use std::time::Instant;

    pub(crate) fn random(seed: u64) -> StdRng {
        StdRng::seed_from_u64(seed)
    }

    /// Runs `call` with the kernels and with Rust, and expects one result.
    pub(crate) fn same<T: PartialEq + std::fmt::Debug>(mut call: impl FnMut() -> T) -> T {
        let blood = call();
        assert_eq!(blood, super::in_rust(&mut call));
        blood
    }

    /// Up to `limit` texts from `parts` in a row.
    pub(crate) fn join(rng: &mut StdRng, parts: &[&str], limit: usize) -> String {
        (0..rng.random_range(0..=limit))
            .map(|_| *parts.choose(rng).unwrap())
            .collect()
    }

    /// Times both sides in turns and prints the fastest and the middle round.
    pub(crate) fn time<T>(name: &str, rounds: usize, mut call: impl FnMut() -> T) {
        let mut times = [Vec::new(), Vec::new()];
        for round in 0..rounds * 2 {
            let mut measure = || {
                let start = Instant::now();
                std::hint::black_box(call());
                start.elapsed().as_nanos() as f64 / 1000.0
            };
            let rust = (round / 2 + round) % 2 == 0;
            let elapsed = if rust {
                super::in_rust(measure)
            } else {
                measure()
            };
            times[usize::from(!rust)].push(elapsed);
        }
        let [rust, blood] = times.map(|mut times| {
            times.sort_by(f64::total_cmp);
            (times[0], times[times.len() / 2])
        });
        eprintln!(
            "{name}: Rust {:.2} us (median {:.2}), Blood {:.2} us (median {:.2}), {:.2}x",
            rust.0,
            rust.1,
            blood.0,
            blood.1,
            rust.0 / blood.0
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_lists_never_reach_past_their_text() {
        if !available() {
            return;
        }
        let list = |ends: &[u32]| List {
            text: b"/a/b".to_vec(),
            ends: ends.to_vec(),
        };
        crate::kernels::refusing(|| {
            assert!(group_keys(&list(&[3, 2])).is_none());
            assert!(order_paths(list(&[9])).is_none());
        });
        assert_eq!(group_keys(&list(&[])), Some((vec![], vec![])));
        assert_eq!(group_keys(&list(&[4])), Some((vec![0], vec![1])));
    }

    #[test]
    fn a_match_with_many_spellings_grows_its_result() {
        if !available() {
            return;
        }
        let mut names = List::default();
        let mut photos = Vec::new();
        let mut expected = Vec::new();
        for i in 0..64u32 {
            let case = |bit: u32, c: char| {
                if i >> bit & 1 == 1 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            };
            let name = format!(
                "{}{}{}.{}{}{}",
                case(0, 'a'),
                case(1, 'b'),
                case(2, 'c'),
                case(3, 'x'),
                case(4, 'm'),
                case(5, 'p')
            );
            names.push(&[name.as_bytes()]);
            photos.push(0);
            expected.push(name);
        }
        expected.sort();
        let index = SidecarIndex::new(names, photos, false).unwrap();
        let found = index.find(OsStr::new("Abc.CR3")).unwrap();
        let names: Vec<_> = found
            .sidecars
            .iter()
            .map(|&(i, by_stem)| {
                assert!(by_stem);
                index.name(i).to_str().unwrap().to_owned()
            })
            .collect();
        assert_eq!(names, expected);
    }
}
