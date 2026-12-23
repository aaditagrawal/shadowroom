//! Incremental catalog snapshots shared by the catalog actor and the UI.
//!
//! The actor keeps the photo list it last handed to the UI and publishes only
//! the rows that differ from it: full photos for additions and changes, IDs
//! for removals. Both sides apply a delta with [`apply_delta`], so the UI's
//! list always equals the actor's baseline, which in turn equals a full
//! catalog reload sorted by [`snapshot_order`].
use crate::model::Photo;
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
};

/// Total order of the photo list: capture time (modification time when the
/// capture time is unknown), then path, then ID. IDs are unique, so every
/// sorting algorithm produces the same sequence.
pub fn snapshot_order(a: &Photo, b: &Photo) -> Ordering {
    a.captured_at
        .unwrap_or(a.modified_at)
        .cmp(&b.captured_at.unwrap_or(b.modified_at))
        .then_with(|| a.path.cmp(&b.path))
        .then_with(|| a.id.cmp(&b.id))
}

fn same_position(a: &Photo, b: &Photo) -> bool {
    a.captured_at.unwrap_or(a.modified_at) == b.captured_at.unwrap_or(b.modified_at)
        && a.path == b.path
}

/// Sort by [`snapshot_order`].
fn sort_photos(photos: &mut [Photo]) {
    // Sorting positions first moves each of these large rows at most twice.
    // Shorter lists gain nothing.
    if photos.len() >= 8192 {
        if photos.is_sorted_by(|a, b| snapshot_order(a, b).is_le()) {
            return;
        }
        if let Some(mut order) = crate::kernels::catalog::snapshot_order(photos) {
            for start in 0..order.len() {
                let mut hole = start;
                loop {
                    let from = std::mem::replace(&mut order[hole], hole as u32) as usize;
                    if from == start || from == hole {
                        break;
                    }
                    photos.swap(hole, from);
                    hole = from;
                }
            }
            return;
        }
    }
    photos.sort_by(snapshot_order);
}

/// Changes since the previous snapshot. Each ID appears at most once across
/// both lists.
#[derive(Debug, Default)]
pub struct PhotoDelta {
    /// Complete current rows (including decisions) for new or changed photos.
    pub upserts: Vec<Photo>,
    pub removed: Vec<i64>,
}

impl PhotoDelta {
    pub fn is_empty(&self) -> bool {
        self.upserts.is_empty() && self.removed.is_empty()
    }
    pub fn ids(&self) -> impl Iterator<Item = i64> + '_ {
        self.upserts
            .iter()
            .map(|photo| photo.id)
            .chain(self.removed.iter().copied())
    }
    /// Combine with a later delta, as if both had been applied in order.
    pub fn merge(&mut self, newer: PhotoDelta) {
        if newer.is_empty() {
            return;
        }
        if self.is_empty() {
            *self = newer;
            return;
        }
        let replaced: HashSet<i64> = newer.ids().collect();
        self.upserts.retain(|photo| !replaced.contains(&photo.id));
        self.removed.retain(|id| !replaced.contains(id));
        self.upserts.extend(newer.upserts);
        self.removed.extend(newer.removed);
    }
}

/// Apply `delta` to a list sorted by [`snapshot_order`]; `index` maps each ID
/// to its position in `photos` before the call. Returns whether the list
/// changed, in which case `index` is stale and must be rebuilt. Upserts equal
/// to the current row (e.g. a decision the UI already shows) change nothing.
pub fn apply_delta(
    photos: &mut Vec<Photo>,
    index: &HashMap<i64, usize>,
    delta: PhotoDelta,
) -> bool {
    if photos.is_empty() {
        // An initial snapshot already owns the whole list. Keep its storage.
        *photos = delta.upserts;
        sort_photos(photos);
        return !photos.is_empty();
    }
    update(photos, index, delta).is_some()
}

/// [`apply_delta`] for a list with photos. Returns the first position that
/// may now hold another photo, or None when nothing changed.
fn update(
    photos: &mut Vec<Photo>,
    index: &HashMap<i64, usize>,
    delta: PhotoDelta,
) -> Option<usize> {
    let mut changed = false;
    let mut first = photos.len();
    let mut arriving = 0;
    let mut earliest: Option<&Photo> = None;
    for photo in &delta.upserts {
        match index.get(&photo.id) {
            Some(&position) if same_position(&photos[position], photo) => continue,
            Some(&position) => first = first.min(position),
            None => {}
        }
        arriving += 1;
        if earliest.is_none_or(|other| snapshot_order(photo, other).is_lt()) {
            earliest = Some(photo);
        }
    }
    if let Some(photo) = earliest {
        first = first.min(photos.partition_point(|row| snapshot_order(row, photo).is_lt()));
    }
    for photo in delta.upserts {
        match index.get(&photo.id) {
            Some(&position) => {
                if photos[position] != photo {
                    photos[position] = photo;
                    changed = true;
                }
            }
            None => {
                photos.push(photo);
                changed = true;
            }
        }
    }
    let removed: HashSet<i64> = delta
        .removed
        .into_iter()
        .filter(|id| {
            let position = index.get(id);
            first = position.map_or(first, |&position| first.min(position));
            position.is_some()
        })
        .collect();
    if !removed.is_empty() {
        // Removal keeps the remaining order; appended IDs are never removed.
        photos.retain(|photo| !removed.contains(&photo.id));
        changed = true;
    }
    // Rows before the first arrival are in order already.
    let rest = &mut photos[first..];
    if arriving > rest.len() / 2 {
        sort_photos(rest);
    } else if arriving > 0 {
        // Stable and adaptive: a sorted list with a few changed or appended
        // rows costs close to one linear pass.
        rest.sort_by(snapshot_order);
    }
    changed.then_some(first)
}

/// ID to position for a snapshot list.
pub fn positions(photos: &[Photo]) -> HashMap<i64, usize> {
    photos
        .iter()
        .enumerate()
        .map(|(position, photo)| (photo.id, position))
        .collect()
}

/// The worker can patch individual hashes. Membership, order and all other
/// grouping fields require a new input, as does withdrawing a hash.
fn replace_grouping(old: &Photo, new: &Photo) -> bool {
    old.trashed != new.trashed
        || !same_position(old, new)
        || old.source != new.source
        || old.captured_at != new.captured_at
        || old.capture_time_kind != new.capture_time_kind
        || old.modified_at != new.modified_at
        || old.folder != new.folder
        || old.camera != new.camera
        || (old.dhash.is_some() && new.dhash.is_none())
}

/// Result of one [`SnapshotBuilder::refresh`].
#[derive(Debug, Default)]
pub struct Refresh {
    /// What the UI must apply to match the catalog.
    pub delta: PhotoDelta,
    /// The grouping input changed and [`SnapshotBuilder::samples`] must be
    /// regrouped; groups computed for the previous input remain valid otherwise.
    pub regroup: bool,
    /// When nonempty, these are the only changes to the grouping input.
    pub(crate) grouping_hashes: Vec<(i64, u64)>,
    /// Publish even an empty delta on startup or after withdrawing a hand-off.
    pub required: bool,
}

#[derive(Default, PartialEq, Eq)]
enum Publication {
    #[default]
    Initial,
    Current,
    Withdrawn,
}

/// The actor's copy of the photo list the UI holds after applying every
/// published delta, plus each row's metadata revision so unchanged rows are
/// never reparsed.
#[derive(Default)]
pub struct SnapshotBuilder {
    photos: Vec<Photo>,
    index: HashMap<i64, usize>,
    cursor: crate::catalog::PhotoCursor,
    /// Catalog revision and stored dhash (before pending-hash overlays) of
    /// every photo in `photos`.
    stored: HashMap<i64, (i64, Option<u64>)>,
    /// IDs whose published change never reached the UI.
    dirty: HashSet<i64>,
    /// Revisit an overlay even when it disappears without a database write.
    overlaid: HashSet<i64>,
    publication: Publication,
}

impl SnapshotBuilder {
    /// Sorted by [`snapshot_order`]; equals a full catalog reload.
    pub fn photos(&self) -> &[Photo] {
        &self.photos
    }
    /// A save that changes Trash membership must also update the actor's
    /// grouping input, even when the UI has no pending snapshot to replace.
    pub(crate) fn changes_membership(&self, decision: &crate::model::PhotoDecision) -> bool {
        self.index
            .get(&decision.id)
            .is_none_or(|&i| self.photos[i].trashed != decision.trashed)
    }
    /// A published delta was taken back before the UI applied it: the UI's
    /// rows for its IDs are unknown, so the next refresh resends them.
    pub fn withdraw(&mut self, delta: &PhotoDelta) {
        self.dirty.extend(delta.ids());
        self.publication = Publication::Withdrawn;
    }
    /// Compare the catalog (with unsaved `hashes` overlaid) to the baseline,
    /// advance the baseline, and return the difference.
    pub fn refresh(
        &mut self,
        catalog: &crate::catalog::Catalog,
        hashes: &HashMap<i64, u64>,
    ) -> anyhow::Result<Refresh> {
        let stored = &self.stored;
        let extra = self
            .dirty
            .iter()
            .chain(&self.overlaid)
            .chain(hashes.keys())
            .copied();
        let changes = catalog.photo_changes(&mut self.cursor, extra, |id, revision| {
            stored.get(&id).is_none_or(|&(known, _)| known != revision)
        })?;
        let mut missing = changes
            .scope
            .unwrap_or_else(|| self.stored.keys().chain(&self.dirty).copied().collect());
        let mut delta = PhotoDelta {
            upserts: Vec::with_capacity(changes.rows.len()),
            removed: Vec::new(),
        };
        self.stored
            .reserve(changes.rows.len().saturating_sub(self.stored.len()));
        let required = self.publication != Publication::Current;
        let mut replace = self.publication == Publication::Initial;
        let mut grouping_hashes = Vec::new();
        for row in changes.rows {
            let id = row.decision.id;
            missing.remove(&id);
            let forced = self.dirty.contains(&id);
            let current = self.index.get(&id).map(|&position| &self.photos[position]);
            let next = match row.photo {
                Some(mut photo) => {
                    self.stored.insert(id, (row.revision, photo.dhash));
                    if let Some(&hash) = hashes.get(&id) {
                        photo.dhash = Some(hash);
                    }
                    (forced || current != Some(&photo)).then_some(photo)
                }
                None => {
                    let current = current.expect("every known revision has a baseline row");
                    let decision = row.decision;
                    let dhash = hashes.get(&id).copied().or(self.stored[&id].1);
                    let changed = current.rating != decision.rating
                        || current.flag != decision.flag
                        || current.label != decision.label
                        || current.trashed != decision.trashed
                        || current.dhash != dhash;
                    (forced || changed).then(|| Photo {
                        rating: decision.rating,
                        flag: decision.flag,
                        label: decision.label,
                        trashed: decision.trashed,
                        dhash,
                        ..current.clone()
                    })
                }
            };
            if let Some(photo) = next {
                if !replace {
                    match current {
                        Some(old) if !replace_grouping(old, &photo) => {
                            if let Some(hash) = photo.dhash
                                && old.dhash != Some(hash)
                            {
                                grouping_hashes.push((id, hash));
                            }
                        }
                        _ => replace = true,
                    }
                }
                delta.upserts.push(photo);
            }
        }
        for id in missing {
            if self.stored.remove(&id).is_some() || self.dirty.contains(&id) {
                delta.removed.push(id);
            }
        }
        self.dirty.clear();
        self.overlaid.clear();
        self.overlaid.extend(hashes.keys().copied());
        replace |= !delta.removed.is_empty();
        if replace {
            grouping_hashes.clear();
        }
        if self.photos.is_empty() {
            // Sort once before cloning so the UI receives a sorted list too.
            sort_photos(&mut delta.upserts);
            self.photos = delta.upserts.clone();
            self.index = positions(&self.photos);
        } else if delta.removed.is_empty()
            && !delta.upserts.is_empty()
            && delta.upserts.iter().all(|p| {
                !self.index.contains_key(&p.id)
                    && snapshot_order(self.photos.last().unwrap(), p).is_lt()
            })
        {
            // A later shoot leaves every previous position unchanged.
            sort_photos(&mut delta.upserts);
            let start = self.photos.len();
            self.index.extend(
                delta
                    .upserts
                    .iter()
                    .enumerate()
                    .map(|(offset, photo)| (photo.id, start + offset)),
            );
            self.photos.extend_from_slice(&delta.upserts);
        } else if delta.removed.is_empty()
            && delta.upserts.iter().all(|p| {
                self.index
                    .get(&p.id)
                    .is_some_and(|&i| same_position(&self.photos[i], p))
            })
        {
            // Decisions and hashes never move rows. Preserve the position map.
            for photo in &delta.upserts {
                self.photos[self.index[&photo.id]].clone_from(photo);
            }
        } else {
            let baseline = PhotoDelta {
                upserts: delta.upserts.clone(),
                removed: delta.removed.clone(),
            };
            match update(&mut self.photos, &self.index, baseline) {
                // Replacing most entries costs more than a new map.
                Some(first) if first < self.photos.len() / 2 => {
                    self.index = positions(&self.photos);
                }
                Some(first) => {
                    for id in &delta.removed {
                        self.index.remove(id);
                    }
                    // Earlier rows kept their positions.
                    let moved = self.photos.iter().enumerate().skip(first);
                    self.index.extend(moved.map(|(i, photo)| (photo.id, i)));
                }
                None => {}
            }
        }
        self.publication = Publication::Current;
        Ok(Refresh {
            delta,
            regroup: replace || !grouping_hashes.is_empty(),
            grouping_hashes,
            required,
        })
    }
    /// Grouping input: the visible photos, in order, with only the fields
    /// the grouping comparator and partitioner read.
    pub fn samples(&self) -> Vec<Photo> {
        self.photos
            .iter()
            .filter(|p| !p.trashed)
            .map(|p| Photo {
                source: p.source.clone(),
                id: p.id,
                captured_at: p.captured_at,
                capture_time_kind: p.capture_time_kind.clone(),
                modified_at: p.modified_at,
                folder: p.folder.clone(),
                camera: p.camera.clone(),
                dhash: p.dhash,
                ..Photo::default()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;

    fn photo(id: i64, time: i64) -> Photo {
        Photo {
            id,
            captured_at: Some(time),
            path: format!("/p/{id}").into(),
            ..Photo::default()
        }
    }

    #[test]
    fn merged_deltas_equal_sequential_application() {
        let base: Vec<_> = (0..6).map(|id| photo(id, id * 10)).collect();
        let first = || PhotoDelta {
            upserts: vec![photo(1, 99), photo(7, 5)],
            removed: vec![2, 3],
        };
        let second = || PhotoDelta {
            upserts: vec![photo(2, 1), photo(7, 70)],
            removed: vec![1, 4],
        };
        let mut sequential = base.clone();
        apply_delta(&mut sequential, &positions(&base), first());
        let index = positions(&sequential);
        apply_delta(&mut sequential, &index, second());

        let mut merged = first();
        merged.merge(second());
        let mut combined = base.clone();
        assert!(apply_delta(&mut combined, &positions(&base), merged));
        let ids = |photos: &[Photo]| photos.iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(&combined), ids(&sequential));
        assert_eq!(ids(&combined), vec![0, 2, 5, 7]);
    }

    /// The full rebuild the incremental path replaces: reload every row,
    /// overlay unsaved hashes, sort.
    fn full_rebuild(catalog: &Catalog, hashes: &HashMap<i64, u64>) -> Vec<Photo> {
        let mut photos = catalog.photos().unwrap();
        for photo in &mut photos {
            if let Some(&hash) = hashes.get(&photo.id) {
                photo.dhash = Some(hash);
            }
        }
        photos.sort_unstable_by(snapshot_order);
        photos
    }

    fn random_photo(rng: &mut impl rand::Rng, path: String) -> Photo {
        // Few distinct times and folders: ties exercise the path/ID order.
        let time = rng.random_range(0..12i64);
        Photo {
            folder: format!("/f{}", rng.random_range(0..3)),
            filename: path.clone(),
            path: path.into(),
            captured_at: rng.random_bool(0.7).then_some(time * 1000),
            modified_at: rng.random_range(0..12i64) * 1000,
            camera: ["A", "B"][rng.random_range(0..2)].into(),
            capture_time_kind: ["offset", "camera_local"][rng.random_range(0..2)].into(),
            width: rng.random_range(1..4),
            dhash: rng.random_bool(0.3).then(|| rng.random_range(0..4)),
            ..Photo::default()
        }
    }

    /// Random catalog edits, unconsumed and withdrawn deltas, and unsaved
    /// hashes: the actor baseline and the UI's merged list always equal a
    /// full rebuild, and a skipped regroup always means unchanged samples.
    #[test]
    fn incremental_snapshots_match_full_rebuilds_over_random_edits() {
        use crate::model::{ColorLabel, Flag, PhotoDecision};
        use rand::{Rng, SeedableRng};
        for seed in 0..24 {
            let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
            let dir = tempfile::tempdir().unwrap();
            let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
            let mut builder = SnapshotBuilder::default();
            let mut view: Vec<Photo> = Vec::new();
            let mut pending: Option<PhotoDelta> = None;
            let mut grouped: Option<Vec<Photo>> = None;
            let mut hashes = HashMap::new();
            let mut next_path = 0;
            for step in 0..60 {
                for _ in 0..rng.random_range(0..4) {
                    let ids: Vec<i64> = catalog.photos().unwrap().iter().map(|p| p.id).collect();
                    let pick = |rng: &mut rand::rngs::StdRng| ids[rng.random_range(0..ids.len())];
                    match rng.random_range(0..7) {
                        0 | 1 => {
                            let batch: Vec<_> = (0..rng.random_range(1..5))
                                .map(|_| {
                                    next_path += 1;
                                    random_photo(&mut rng, format!("/p/{next_path:03}"))
                                })
                                .collect();
                            catalog.upsert_photos(&batch).unwrap();
                        }
                        2 if !ids.is_empty() => {
                            // Metadata refresh of an existing path (same ID).
                            let id = pick(&mut rng);
                            let path = catalog.photos().unwrap().into_iter().find(|p| p.id == id);
                            if let Some(old) = path {
                                let path = old.path.to_string_lossy().into_owned();
                                catalog
                                    .upsert_photos(&[random_photo(&mut rng, path)])
                                    .unwrap();
                            }
                        }
                        3 if !ids.is_empty() => {
                            let decisions: Vec<_> = (0..rng.random_range(1..4))
                                .map(|_| PhotoDecision {
                                    id: pick(&mut rng),
                                    rating: rng.random_range(0..6),
                                    flag: [Flag::None, Flag::Pick, Flag::Reject]
                                        [rng.random_range(0..3)],
                                    label: [ColorLabel::None, ColorLabel::Red]
                                        [rng.random_range(0..2)],
                                    trashed: rng.random_bool(0.2),
                                })
                                .collect();
                            catalog.set_decisions(&decisions).unwrap();
                        }
                        4 if !ids.is_empty() => {
                            let id = pick(&mut rng);
                            catalog
                                .set_dhashes(&[(id, rng.random_range(0..4))])
                                .unwrap();
                            hashes.remove(&id);
                        }
                        5 if !ids.is_empty() => {
                            // Deleting the highest ID lets SQLite reuse it.
                            let id = if rng.random_bool(0.5) {
                                *ids.iter().max().unwrap()
                            } else {
                                pick(&mut rng)
                            };
                            catalog
                                .connection
                                .lock()
                                .unwrap()
                                .execute("DELETE FROM photos WHERE id=?1", [id])
                                .unwrap();
                        }
                        6 => {
                            let id = if ids.is_empty() || rng.random_bool(0.2) {
                                9999
                            } else {
                                pick(&mut rng)
                            };
                            hashes.insert(id, rng.random_range(0..4));
                        }
                        _ => {}
                    }
                }
                let refresh = builder.refresh(&catalog, &hashes).unwrap();
                let expected = full_rebuild(&catalog, &hashes);
                assert_eq!(builder.photos(), expected, "seed {seed} step {step}");
                assert_eq!(builder.index, positions(&expected));
                let samples = builder.samples();
                if !refresh.grouping_hashes.is_empty() {
                    assert!(refresh.regroup);
                    for &(id, hash) in &refresh.grouping_hashes {
                        if let Some(p) = grouped.as_mut().unwrap().iter_mut().find(|p| p.id == id) {
                            p.dhash = Some(hash);
                        }
                    }
                } else if refresh.regroup {
                    grouped = Some(samples.clone());
                }
                assert_eq!(grouped.as_ref(), Some(&samples), "seed {seed} step {step}");
                // Same hand-off as publish_with_hashes.
                let mut delta = refresh.delta;
                if let Some(mut older) = pending.take() {
                    older.merge(delta);
                    delta = older;
                }
                if refresh.required || !delta.is_empty() {
                    pending = Some(delta);
                }
                match rng.random_range(0..4) {
                    0 => {} // the UI has not polled yet
                    1 => {
                        // A decision commit withdrew the unconsumed delta.
                        if let Some(delta) = pending.take() {
                            builder.withdraw(&delta);
                        }
                    }
                    _ => {
                        if let Some(delta) = pending.take() {
                            let index = positions(&view);
                            apply_delta(&mut view, &index, delta);
                        }
                        assert_eq!(view, expected, "seed {seed} step {step}");
                    }
                }
            }
            let mut delta = builder.refresh(&catalog, &hashes).unwrap().delta;
            let again = builder.refresh(&catalog, &hashes).unwrap();
            assert!(
                again.delta.is_empty() && !again.regroup,
                "unchanged catalog"
            );
            if let Some(mut older) = pending.take() {
                older.merge(delta);
                delta = older;
            }
            let index = positions(&view);
            apply_delta(&mut view, &index, delta);
            assert_eq!(view, full_rebuild(&catalog, &hashes), "seed {seed} final");
        }
    }

    #[test]
    fn equal_upserts_and_unknown_removals_are_no_ops() {
        let base: Vec<_> = (0..3).map(|id| photo(id, id)).collect();
        let mut photos = base.clone();
        let delta = PhotoDelta {
            upserts: vec![photo(1, 1)],
            removed: vec![42],
        };
        assert!(!apply_delta(&mut photos, &positions(&base), delta));
    }

    #[test]
    fn snapshots_handle_concurrent_readers_external_writers_and_rollbacks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library");
        let catalog = Catalog::open(&path).unwrap();
        let mut a = SnapshotBuilder::default();
        let mut b = SnapshotBuilder::default();
        let refresh = |builder: &mut SnapshotBuilder, catalog: &Catalog| {
            let changes = builder.refresh(catalog, &HashMap::new()).unwrap();
            assert_eq!(builder.photos(), full_rebuild(catalog, &HashMap::new()));
            changes.delta
        };
        catalog.upsert_photos(&[photo(1, 1), photo(2, 2)]).unwrap();
        assert_eq!(refresh(&mut a, &catalog).upserts.len(), 2);
        assert_eq!(refresh(&mut b, &catalog).upserts.len(), 2);
        catalog.clone().set_rating(1, 4).unwrap();
        assert_eq!(refresh(&mut a, &catalog).upserts.len(), 1);
        assert_eq!(refresh(&mut b, &catalog).upserts.len(), 1);
        catalog
            .connection
            .lock()
            .unwrap()
            .execute_batch("BEGIN; DELETE FROM photos; ROLLBACK;")
            .unwrap();
        assert!(refresh(&mut b, &catalog).is_empty());
        let writer = Catalog::open(&path).unwrap();
        writer.set_rating(2, 5).unwrap();
        assert_eq!(refresh(&mut b, &catalog).upserts[0].rating, 5);
        assert!(refresh(&mut b, &writer).is_empty());
        writer
            .set_offline(std::path::Path::new("/p"), true)
            .unwrap();
        assert_eq!(refresh(&mut b, &writer).removed.len(), 2);
        writer
            .set_offline(std::path::Path::new("/p"), false)
            .unwrap();
        assert_eq!(refresh(&mut b, &writer).upserts.len(), 2);
        writer
            .connection
            .lock()
            .unwrap()
            .execute_batch("DELETE FROM photos")
            .unwrap();
        assert_eq!(refresh(&mut b, &writer).removed.len(), 2);
        assert_eq!(refresh(&mut a, &catalog).removed.len(), 2);
    }

    #[test]
    fn grouping_patches_new_hashes_only_on_unchanged_streams() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("library")).unwrap();
        catalog.upsert_photos(&[photo(1, 1), photo(2, 2)]).unwrap();
        let mut builder = SnapshotBuilder::default();
        let hashes = HashMap::from([(1, 0)]);
        let first = builder.refresh(&catalog, &hashes).unwrap();
        assert!(first.regroup && first.grouping_hashes.is_empty());
        catalog.set_rating(2, 4).unwrap();
        let hashes = HashMap::from([(1, 42)]);
        let patch = builder.refresh(&catalog, &hashes).unwrap();
        assert_eq!(patch.grouping_hashes, [(1, 42)]);
        let cleared = builder.refresh(&catalog, &HashMap::new()).unwrap();
        assert!(cleared.regroup && cleared.grouping_hashes.is_empty());
        catalog.upsert_photos(&[photo(3, 3)]).unwrap();
        let appended = builder.refresh(&catalog, &hashes).unwrap();
        assert!(appended.regroup && appended.grouping_hashes.is_empty());
        assert_eq!(builder.photos(), full_rebuild(&catalog, &hashes));
    }

    #[test]
    fn sparse_snapshot_retries_failed_reads_and_retires_unsaved_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("library")).unwrap();
        let mut builder = SnapshotBuilder::default();
        // The catalog allocates IDs in lexicographic path order.
        let sample = |id, time| Photo {
            path: format!("/p/{id:03}").into(),
            ..photo(id, time)
        };
        let rows = (1..=100).map(|id| sample(id, id)).collect::<Vec<_>>();
        catalog.upsert_photos(&rows).unwrap();
        let hashes = HashMap::from([(1, 84), (999, 25)]);
        builder.refresh(&catalog, &hashes).unwrap();
        assert_eq!(builder.photos()[0].dhash, Some(84));
        catalog.set_rating(2, 4).unwrap();
        catalog
            .connection
            .lock()
            .unwrap()
            .execute(
                "UPDATE photos SET data='{\"width\":\"broken\"}' WHERE id=3",
                [],
            )
            .unwrap();
        assert!(builder.refresh(&catalog, &HashMap::new()).is_err());
        assert_eq!(builder.photos()[1].rating, 0);
        catalog.upsert_photos(&[sample(3, 300)]).unwrap();
        let result = builder.refresh(&catalog, &HashMap::new()).unwrap();
        assert_eq!(result.delta.ids().collect::<Vec<_>>(), vec![1, 2, 3]);
        assert!(result.regroup);
        assert_eq!(builder.photos(), full_rebuild(&catalog, &HashMap::new()));
        assert!(
            builder
                .refresh(&catalog, &HashMap::new())
                .unwrap()
                .delta
                .is_empty()
        );
        let changes = catalog
            .photo_changes(&mut builder.cursor, std::iter::empty(), |_, _| true)
            .unwrap();
        assert_eq!(changes.scope, Some(HashSet::new()));
        assert!(changes.rows.is_empty());
        catalog.set_rating(2, 1).unwrap();
        catalog.set_rating(2, 2).unwrap();
        let changes = catalog
            .photo_changes(&mut builder.cursor, std::iter::empty(), |_, _| false)
            .unwrap();
        assert_eq!(changes.scope, Some(HashSet::from([2])));
        assert_eq!(changes.rows.len(), 1);
        assert!(changes.rows[0].photo.is_none());
        assert_eq!(changes.rows[0].decision.rating, 2);
    }

    #[test]
    fn withdrawing_an_empty_initial_snapshot_republishes_the_hand_off() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&directory.path().join("catalog.sqlite3")).unwrap();
        let mut builder = SnapshotBuilder::default();
        let initial = builder.refresh(&catalog, &HashMap::new()).unwrap();
        assert!(initial.required && initial.regroup && initial.delta.is_empty());
        builder.withdraw(&initial.delta);
        let retry = builder.refresh(&catalog, &HashMap::new()).unwrap();
        assert!(retry.required && !retry.regroup && retry.delta.is_empty());
        let unchanged = builder.refresh(&catalog, &HashMap::new()).unwrap();
        assert!(!unchanged.required && !unchanged.regroup && unchanged.delta.is_empty());
    }
}
