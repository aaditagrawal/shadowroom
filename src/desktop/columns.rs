//! The catalog facts that filters, counts and the decision strip read, one
//! narrow array each in catalog order. A photo record is hundreds of bytes, so
//! a pass over these touches a small fraction of the memory.
//!
//! They repeat what `Workspace::photos` says: rebuild them when that list
//! changes and call [`Columns::set_mark`] after every decision.
use shadowroom::{
    kernels::desktop as kernels,
    model::{ColorLabel, Flag, Photo},
};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Columns {
    pub ids: Vec<i64>,
    /// Decisions packed by [`mark`].
    pub marks: Vec<u16>,
    /// Indices into `folders` and `cameras`.
    pub folder: Vec<u32>,
    pub camera: Vec<u32>,
    pub folders: Vec<Folder>,
    /// Camera models without surrounding spaces, each once.
    pub cameras: Vec<String>,
}

#[derive(PartialEq, Eq)]
pub(super) struct Folder {
    /// [`Photo::folder_key`] of its photos.
    pub key: String,
    /// The catalog position of one of them, for questions about its scope.
    pub photo: usize,
}

/// Rating (five at most) in bits 0-2, flag in 3-4, label in 5-7, Trash in 8.
pub(super) fn mark(photo: &Photo) -> u16 {
    let flag = match photo.flag {
        Flag::None => 0,
        Flag::Pick => 1,
        Flag::Reject => 2,
    };
    let label = label_index(photo.label) as u16;
    u16::from(photo.rating.min(5)) | flag << 3 | label << 5 | u16::from(photo.trashed) << 8
}

pub(super) fn label_index(label: ColorLabel) -> usize {
    match label {
        ColorLabel::None => 0,
        ColorLabel::Red => 1,
        ColorLabel::Yellow => 2,
        ColorLabel::Green => 3,
        ColorLabel::Blue => 4,
        ColorLabel::Purple => 5,
    }
}

impl Columns {
    pub fn new(photos: &[Photo]) -> Self {
        let mut columns = Self {
            ids: Vec::with_capacity(photos.len()),
            marks: Vec::with_capacity(photos.len()),
            folder: Vec::with_capacity(photos.len()),
            camera: Vec::with_capacity(photos.len()),
            ..Self::default()
        };
        let mut local: HashMap<&str, u32> = HashMap::new();
        let mut remote: HashMap<String, u32> = HashMap::new();
        let mut models: HashMap<&str, u32> = HashMap::new();
        for (i, photo) in photos.iter().enumerate() {
            columns.ids.push(photo.id);
            columns.marks.push(mark(photo));
            // Neighbours usually share a folder and a camera.
            let previous = i.checked_sub(1).map(|i| &photos[i]);
            let folder = if previous.is_some_and(|p| same_folder(p, photo)) {
                columns.folder[i - 1]
            } else {
                let next = columns.folders.len() as u32;
                let index = if photo.is_remote() {
                    *remote.entry(photo.folder_key()).or_insert(next)
                } else {
                    *local.entry(&photo.folder).or_insert(next)
                };
                if index == next {
                    columns.folders.push(Folder {
                        key: photo.folder_key(),
                        photo: i,
                    });
                }
                index
            };
            columns.folder.push(folder);
            let camera = if previous.is_some_and(|p| p.camera == photo.camera) {
                columns.camera[i - 1]
            } else {
                let model = photo.camera.trim();
                let next = columns.cameras.len() as u32;
                let index = *models.entry(model).or_insert(next);
                if index == next {
                    columns.cameras.push(model.to_owned());
                }
                index
            };
            columns.camera.push(camera);
        }
        columns
    }

    pub fn set_mark(&mut self, position: usize, photo: &Photo) {
        self.marks[position] = mark(photo);
    }

    /// Whether the columns still say what `photos` does.
    pub fn agree_with(&self, photos: &[Photo]) -> bool {
        self.ids.len() == photos.len()
            && photos.iter().enumerate().all(|(i, photo)| {
                self.ids[i] == photo.id
                    && self.marks[i] == mark(photo)
                    && self.folders[self.folder[i] as usize].key == photo.folder_key()
                    && self.cameras[self.camera[i] as usize] == photo.camera.trim()
            })
    }

    /// Photos outside Trash per folder that has any, sorted by its key.
    pub fn folder_counts(&self) -> Option<Vec<(String, usize)>> {
        let counts = kernels::folder_counts(&self.marks, &self.folder, self.folders.len())?;
        let mut folders: Vec<_> = self
            .folders
            .iter()
            .zip(counts)
            .filter(|(_, count)| *count > 0)
            .map(|(folder, count)| (folder.key.clone(), count as usize))
            .collect();
        folders.sort_unstable();
        // A local folder could be named like a remote one.
        folders.dedup_by(|next, kept| {
            let same = next.0 == kept.0;
            if same {
                kept.1 += next.1;
            }
            same
        });
        Some(folders)
    }
}

fn same_folder(a: &Photo, b: &Photo) -> bool {
    a.folder == b.folder
        && match (a.remote_source(), b.remote_source()) {
            (None, None) => true,
            (Some(a), Some(b)) => a.device_id == b.device_id && a.root_id == b.root_id,
            _ => false,
        }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{BurstIndex, CollectionCounts, folder_counts, random_numbers};
    use super::{Columns, kernels, label_index};
    use shadowroom::{
        model::{ColorLabel, FOLDER_TREE_SCOPE, Flag, Photo, PhotoSource, RemoteSource},
        workspace::{Decision, Filter},
    };
    use std::collections::HashMap;

    const LABELS: [ColorLabel; 6] = [
        ColorLabel::None,
        ColorLabel::Red,
        ColorLabel::Yellow,
        ColorLabel::Green,
        ColorLabel::Blue,
        ColorLabel::Purple,
    ];

    /// A catalog of every kind of decision, with local and remote folders.
    pub fn photos(random: &mut impl FnMut(usize) -> usize, count: usize) -> Vec<Photo> {
        let mut photos: Vec<Photo> = Vec::new();
        for i in 0..count {
            let folder = photos
                .last()
                .filter(|_| random(3) > 0)
                .map_or_else(|| random(9), |p| p.folder.len() - 2);
            let remote = random(4) == 0;
            let folder = format!(
                "{}{}",
                if remote { "x" } else { "/" },
                "d".repeat(folder + 1)
            );
            let source = if remote {
                PhotoSource::Remote(RemoteSource {
                    device_id: format!("device{}", random(2)),
                    root_id: "root".into(),
                    volume_id: String::new(),
                    relative_path: "photo.nef".into(),
                    size_bytes: 1,
                    modified_at: 1,
                    companion_path: None,
                    companion_size_bytes: 0,
                    companion_modified_at: 0,
                    available: true,
                })
            } else {
                PhotoSource::Local
            };
            photos.push(Photo {
                id: (i as i64 * 7919) % 100_003,
                folder,
                source,
                camera: ["", "Z 8", " Z 8 ", "R5", "X-T5"][random(5)].into(),
                rating: [0, 0, 1, 2, 3, 4, 5, 9][random(8)],
                flag: [Flag::None, Flag::None, Flag::Pick, Flag::Reject][random(4)],
                label: LABELS[random(9) % 6],
                trashed: random(6) == 0,
                ..Photo::default()
            });
        }
        photos
    }

    #[test]
    fn columns_count_what_the_photo_records_do() {
        if !shadowroom::kernels::available() {
            return;
        }
        let mut random = random_numbers(1);
        for size in [0, 1, 2, 7, 64, 500, 3_000] {
            let mut photos = photos(&mut random, size);
            let mut columns = Columns::new(&photos);
            for _ in 0..4 {
                assert!(columns.agree_with(&photos));
                let counts = kernels::mark_counts(&columns.marks, None).unwrap();
                assert_eq!(
                    CollectionCounts::from_kernel(&counts),
                    CollectionCounts::from_photos(&photos)
                );
                assert_eq!(columns.folder_counts().unwrap(), folder_counts(&photos));
                for _ in 0..size / 3 {
                    let i = random(size);
                    photos[i].rating = random(6) as u8;
                    photos[i].flag = [Flag::None, Flag::Pick, Flag::Reject][random(3)];
                    photos[i].trashed = random(5) == 0;
                    columns.set_mark(i, &photos[i]);
                }
            }
        }
    }

    #[test]
    fn burst_index_matches_the_id_lookups() {
        if !shadowroom::kernels::available() {
            return;
        }
        let mut random = random_numbers(2);
        for size in [0, 1, 5, 200, 2_500] {
            let photos = photos(&mut random, size);
            let columns = Columns::new(&photos);
            let index: HashMap<_, _> = photos.iter().enumerate().map(|(i, p)| (p.id, i)).collect();
            let mut groups: Vec<Vec<i64>> = vec![Vec::new()];
            for photo in &photos {
                if random(4) == 0 {
                    groups.push(Vec::new());
                }
                // Groups can name photos the catalog no longer has.
                let id = if random(20) == 0 { -photo.id } else { photo.id };
                groups.last_mut().unwrap().push(id);
            }
            let mut fast = BurstIndex::from_columns(&groups, &columns).unwrap();
            let mut slow = BurstIndex::new(&groups, &photos, &index);
            for _ in 0..50.min(size) {
                assert_eq!(fast.unresolved_bursts, slow.unresolved_bursts);
                for i in 0..size {
                    assert_eq!(fast.slot(i), slow.slot(i));
                    assert_eq!(fast.group(i), slow.group(i));
                    assert_eq!(fast.unresolved(i), slow.unresolved(i));
                }
                let (i, picked) = (random(size), random(2) == 0);
                if photos[i].flag != Flag::Pick && picked {
                    assert_eq!(fast.change_pick(i, true), slow.change_pick(i, true));
                    assert_eq!(fast.change_pick(i, false), slow.change_pick(i, false));
                }
            }
        }
    }

    /// The rules of `Workspace::view_photos`, for one random view at a time.
    #[test]
    fn filtered_columns_show_what_the_photo_records_do() {
        use kernels::{ViewQuery, catalog_filter, member};
        if !shadowroom::kernels::available() {
            return;
        }
        let mut random = random_numbers(4);
        let filters = [
            Filter::All,
            Filter::Picks,
            Filter::Unrated,
            Filter::Rejects,
            Filter::Trash,
        ];
        for round in 0..400 {
            let size = [0, 1, 3, 40, 900][round % 5];
            let photos = photos(&mut random, size);
            let columns = Columns::new(&photos);
            let scope = photos.get(random(size.max(1))).map(|p| match random(3) {
                0 => p.folder_key(),
                1 => format!("{FOLDER_TREE_SCOPE}{}", p.folder_key()),
                _ => "/nowhere".into(),
            });
            let scope = scope.filter(|_| random(2) == 0);
            let bits: Vec<u8> = (0..size).map(|_| random(64) as u8).collect();
            let member = if random(2) == 0 { &bits[..] } else { &[] };
            let some = |bit: u8, on: usize| if on == 0 { bit } else { 0 };
            let (scope_bits, listed_bits) = if member.is_empty() {
                (0, 0)
            } else {
                let listed = some(member::SUBSET, random(3))
                    | some(member::DUPLICATE, random(3))
                    | some(member::BURST, random(3));
                (some(member::SCOPE, random(3)), listed)
            };
            let filter = random(5);
            let min_rating = random(9).saturating_sub(3) as u8;
            let label = LABELS.get(random(12)).copied();
            let camera = [None, None, Some("Z 8"), Some("R5"), Some("none")][random(5)];
            let in_scope: Vec<u8> = scope.as_deref().map_or_else(Vec::new, |scope| {
                let folders = columns.folders.iter();
                folders
                    .map(|f| photos[f.photo].matches_scope(scope).into())
                    .collect()
            });
            let query = ViewQuery {
                folders_in_scope: &in_scope,
                member,
                filter: filter as u32,
                min_rating,
                label: label.map(|label| label_index(label) as u32),
                camera: camera.map(|camera| {
                    let known = columns.cameras.iter().position(|c| c == camera);
                    known.map_or(u32::MAX - 1, |i| i as u32)
                }),
                scope_bits,
                listed_bits,
                cameras: columns.cameras.len(),
            };
            let found = catalog_filter(
                &columns.marks,
                &columns.folder,
                &columns.camera,
                &query,
                vec![9; random(5)],
                vec![9; random(5)],
            )
            .unwrap();

            let mut visible = Vec::new();
            let mut positions = vec![usize::MAX; size];
            let (mut scoped, mut rated) = <(CollectionCounts, CollectionCounts)>::default();
            let mut cameras = vec![0; columns.cameras.len()];
            let [mut reviewed, mut picks, mut checked, mut closed] = [0; 4];
            for (i, p) in photos.iter().enumerate() {
                let bits = member.get(i).copied().unwrap_or(u8::MAX);
                if bits & scope_bits != scope_bits
                    || scope
                        .as_deref()
                        .is_some_and(|scope| !p.matches_scope(scope))
                {
                    continue;
                }
                scoped.adjust(Decision::from(p), true);
                if p.trashed == (filters[filter] == Filter::Trash) {
                    cameras[columns.camera[i] as usize] += 1;
                }
                if p.rating < min_rating || camera.is_some_and(|c| p.camera.trim() != c) {
                    continue;
                }
                rated.adjust(Decision::from(p), true);
                if !filters[filter].accepts(p)
                    || label.is_some_and(|label| p.label != label)
                    || bits & listed_bits != listed_bits
                {
                    continue;
                }
                positions[i] = visible.len();
                visible.push(i);
                reviewed += usize::from(!Filter::Unrated.accepts(p));
                picks += usize::from(Filter::Picks.accepts(p));
                if !member.is_empty() && bits & member::EYES_CHECKED != 0 {
                    checked += 1;
                    closed += usize::from(bits & member::EYES_CLOSED != 0);
                }
            }
            assert_eq!(found.visible, visible, "round {round}");
            assert_eq!(found.positions, positions, "round {round}");
            assert_eq!(CollectionCounts::from_kernel(&found.scoped), scoped);
            assert_eq!(CollectionCounts::from_kernel(&found.rated), rated);
            assert_eq!(found.cameras, cameras);
            assert_eq!(
                [
                    found.reviewed,
                    found.picks,
                    found.eyes_checked,
                    found.eyes_closed
                ],
                [reviewed, picks, checked, closed],
                "round {round}"
            );
        }
    }
}
