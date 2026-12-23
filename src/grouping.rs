//! Bounded temporal-neighbor grouping: O(n log n + n * max_neighbors), never all-pairs.
use crate::model::Photo;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupingMode {
    #[default]
    Off,
    Time,
    Visual,
    Burst,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupingOptions {
    pub mode: GroupingMode,
    pub gap_ms: u64,
    pub hamming_distance: u32,
    /// Hard cap on comparisons per image, including unusually dense timestamps.
    pub max_neighbors: usize,
}
impl Default for GroupingOptions {
    fn default() -> Self {
        Self {
            mode: GroupingMode::Off,
            gap_ms: 1500,
            hamming_distance: 10,
            max_neighbors: 32,
        }
    }
}
/// Returns all IDs exactly once; groups and members follow input order.
/// Time uses capture time (or file mtime) and camera/folder boundaries. Visual requires
/// two hashes; Burst uses time until hashes arrive, then also checks visual similarity.
/// Visual groups retain a representative to prevent similarity drift and unknown
/// previews bridging two visibly different scenes. Burst additionally bounds the
/// total span and size, so a continuous shoot cannot become one enormous stack.
pub fn group_photos(photos: &[Photo], options: GroupingOptions) -> Vec<Vec<i64>> {
    if options.mode == GroupingMode::Off {
        return photos.iter().map(|p| vec![p.id]).collect();
    }
    let samples = GroupSamples::new(photos.iter());
    samples.groups(&samples.roots(options))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ClockDomain {
    UtcCapture,
    CameraLocal,
    UnknownCapture,
    FileModified,
}

fn clock_domain(photo: &Photo) -> ClockDomain {
    // A camera wall clock is encoded as neutral milliseconds by the indexer;
    // it is not a UTC instant. File mtime measures a different event entirely.
    // Keep legacy capture times separate rather than inventing an offset.
    if photo.captured_at.is_none() {
        ClockDomain::FileModified
    } else {
        match photo.capture_time_kind.as_str() {
            "offset" => ClockDomain::UtcCapture,
            "camera_local" => ClockDomain::CameraLocal,
            _ => ClockDomain::UnknownCapture,
        }
    }
}

/// A grouping snapshot in flat arrays, one entry per photo in input order. The
/// camera, folder, clock and remote provenance are borrowed only during
/// collection: photos that agree in all of them form one stream of `order`.
/// Changing modes can reuse the streams, including all subsequent hashes.
#[derive(Default)]
pub(crate) struct GroupSamples {
    ids: Vec<i64>,
    times: Vec<i64>,
    /// Meaningful only where `known` is 1.
    hashes: Vec<u64>,
    known: Vec<u8>,
    /// Input positions, stream after stream, by time then position in each.
    order: Vec<u32>,
    /// Where each stream ends in `order`.
    ends: Vec<u32>,
}

impl GroupSamples {
    pub(crate) fn new<'a>(photos: impl Iterator<Item = &'a Photo>) -> Self {
        let (min, max) = photos.size_hint();
        let capacity = max.unwrap_or(min);
        let mut samples = Self {
            ids: Vec::with_capacity(capacity),
            times: Vec::with_capacity(capacity),
            hashes: Vec::with_capacity(capacity),
            known: Vec::with_capacity(capacity),
            ..Self::default()
        };
        let mut identities = HashMap::<_, u32>::new();
        let mut streams: Vec<u32> = Vec::with_capacity(capacity);
        let mut previous = None;
        for p in photos {
            samples.ids.push(p.id);
            samples.times.push(timestamp(p));
            samples.hashes.push(p.dhash.unwrap_or(0));
            samples.known.push(p.dhash.is_some().into());
            let key = (p.grouping_key(), clock_domain(p));
            let stream = match previous {
                Some((previous_key, stream)) if previous_key == key => stream,
                _ => {
                    let next = identities.len() as u32;
                    *identities.entry(key).or_insert(next)
                }
            };
            streams.push(stream);
            previous = Some((key, stream));
        }
        // Counting keeps the input order inside each stream, which is most
        // often the time order already.
        let mut starts = vec![0; identities.len()];
        for &stream in &streams {
            starts[stream as usize] += 1;
        }
        let mut total = 0;
        for start in &mut starts {
            (*start, total) = (total, total + *start);
        }
        samples.order = vec![0; streams.len()];
        for (i, &stream) in streams.iter().enumerate() {
            let at = &mut starts[stream as usize];
            samples.order[*at as usize] = i as u32;
            *at += 1;
        }
        samples.ends = starts;
        let mut start = 0;
        for &end in &samples.ends {
            samples.order[start..end as usize]
                .sort_unstable_by_key(|&i| (samples.times[i as usize], i));
            start = end as usize;
        }
        samples
    }
    fn hash(&self, index: usize) -> Option<u64> {
        (self.known[index] == 1).then(|| self.hashes[index])
    }
    /// The first member of each photo's group. Every photo starts alone.
    fn roots(&self, options: GroupingOptions) -> Vec<u32> {
        let mut roots: Vec<_> = (0..self.ids.len() as u32).collect();
        if options.mode != GroupingMode::Off {
            link_runs(self, &self.runs(), options, &mut roots);
        }
        roots
    }
    /// Begin and end of every stream in `order`.
    pub(crate) fn runs(&self) -> Vec<u32> {
        let mut runs = Vec::with_capacity(self.ends.len() * 2);
        let mut start = 0;
        for &end in &self.ends {
            runs.extend([start, end]);
            start = end;
        }
        runs
    }
    fn groups(&self, roots: &[u32]) -> Vec<Vec<i64>> {
        let mut sizes = vec![0u32; roots.len()];
        let mut count = 0;
        for (i, &root) in roots.iter().enumerate() {
            count += usize::from(root as usize == i);
            sizes[root as usize] += 1;
        }
        // From here on a first member's entry is the position of its group.
        let mut groups: Vec<Vec<i64>> = Vec::with_capacity(count);
        for (i, &root) in roots.iter().enumerate() {
            let root = root as usize;
            if root == i {
                let mut group = Vec::with_capacity(sizes[i] as usize);
                group.push(self.ids[i]);
                sizes[i] = groups.len() as u32;
                groups.push(group);
            } else {
                groups[sizes[root] as usize].push(self.ids[i]);
            }
        }
        groups
    }
}

/// Regroups the stretches of `order` whose begin and end are listed in `runs`,
/// and reports whether any photo's group changed. A stretch must not end
/// between photos closer than the time gap.
pub(crate) fn link_runs(
    samples: &GroupSamples,
    runs: &[u32],
    options: GroupingOptions,
    roots: &mut [u32],
) -> bool {
    let options = GroupingOptions {
        hamming_distance: options.hamming_distance.min(64),
        max_neighbors: options.max_neighbors.clamp(1, 256),
        ..options
    };
    if let Some(changed) = crate::kernels::services::group(
        (&samples.times, &samples.hashes, &samples.known),
        &samples.order,
        runs,
        options,
        roots,
    ) {
        return changed;
    }
    // A failed kernel may have left its own roots behind.
    link_runs_in_rust(samples, runs, options, roots) || crate::kernels::available()
}

pub(crate) fn link_runs_in_rust(
    samples: &GroupSamples,
    runs: &[u32],
    options: GroupingOptions,
    roots: &mut [u32],
) -> bool {
    let mut changed = false;
    let mut links = Vec::new();
    for run in runs.chunks_exact(2) {
        let run = &samples.order[run[0] as usize..run[1] as usize];
        links.clear();
        if options.mode == GroupingMode::Time {
            // Temporal connectivity is a sorted adjacent-gap scan, with no union
            // state, representative hashes or per-component span bookkeeping.
            for (at, &i) in run.iter().enumerate() {
                let parent = match at.checked_sub(1) {
                    Some(previous)
                        if samples.times[i as usize]
                            .abs_diff(samples.times[run[previous] as usize])
                            <= options.gap_ms =>
                    {
                        links[previous]
                    }
                    _ => at,
                };
                links.push(parent);
            }
        } else {
            link(samples, run, options, &mut links);
        }
        // Name each group after its first member in input order.
        let mut names = vec![u32::MAX; run.len()];
        for (at, &i) in run.iter().enumerate() {
            let root = find(&mut links, at);
            names[root] = names[root].min(i);
        }
        for (at, &i) in run.iter().enumerate() {
            let name = names[find(&mut links, at)];
            changed |= std::mem::replace(&mut roots[i as usize], name) != name;
        }
    }
    changed
}

/// Union-find over one run, by position in time.
fn link(samples: &GroupSamples, run: &[u32], options: GroupingOptions, parent: &mut Vec<usize>) {
    let time = |at: usize| samples.times[run[at] as usize];
    let hash = |at: usize| samples.hash(run[at] as usize);
    parent.extend(0..run.len());
    let mut sizes = vec![1usize; run.len()];
    let mut anchor: Vec<Option<u64>> = (0..run.len()).map(hash).collect();
    // The earliest and latest member of each group.
    let mut first = parent.clone();
    let mut last = parent.clone();
    let burst_span = options.gap_ms.saturating_mul(8).clamp(2_000, 30_000);
    let threshold = options.hamming_distance;
    for pos in 1..run.len() {
        for prev in (pos.saturating_sub(options.max_neighbors)..pos).rev() {
            if time(pos).abs_diff(time(prev)) > options.gap_ms {
                break;
            }
            let similar = match (hash(pos), hash(prev)) {
                (Some(a), Some(b)) => (a ^ b).count_ones() <= threshold,
                _ => options.mode == GroupingMode::Burst,
            };
            if !similar {
                continue;
            }
            let a = find(parent, pos);
            let b = find(parent, prev);
            if a != b {
                let start = first[a].min(first[b]);
                let end = last[a].max(last[b]);
                if options.mode == GroupingMode::Burst
                    && (time(end).abs_diff(time(start)) > burst_span || sizes[a] + sizes[b] > 256)
                {
                    continue;
                }
                if let (Some(left), Some(right)) = (anchor[a], anchor[b])
                    && (left ^ right).count_ones() > threshold
                {
                    continue;
                }
                let representative = anchor[b].or(anchor[a]);
                let (small, root) = if sizes[a] < sizes[b] { (a, b) } else { (b, a) };
                parent[small] = root;
                sizes[root] += sizes[small];
                anchor[root] = representative;
                first[root] = start;
                last[root] = end;
            }
            // Attach to one compatible preceding group. Joining several
            // old groups through a single ambiguous frame creates drift.
            break;
        }
    }
}

/// A new visual hash can leave all provisional bursts exactly as they were.
#[derive(Default)]
pub(crate) struct GroupingChanges {
    hashes: bool,
    pub(crate) groups: bool,
}
/// Persistent grouping for a stable photo snapshot. Hash batches only
/// recompute affected time-connected components; no re-sort or scan of
/// unrelated photos. Recreate after snapshot/order changes.
/// Photo IDs must be unique, as in the catalog/service grouping worker.
/// Worst case for one continuous time stream is still O(n * max_neighbors).
/// Materializing all returned IDs necessarily costs O(n).
#[derive(Default)]
pub struct GroupingCache {
    samples: GroupSamples,
    options: GroupingOptions,
    roots: Vec<u32>,
    /// Input position by photo ID and place in `order` by input position.
    /// Built for the first new hash; an analysed library never needs them.
    positions: HashMap<i64, u32>,
    ranks: Vec<u32>,
}
impl GroupingCache {
    pub fn new(photos: &[Photo], options: GroupingOptions) -> Self {
        let mut cache = Self::from_samples(GroupSamples::new(photos.iter()));
        cache.configure(options);
        cache
    }
    /// Groups nothing until [`Self::configure`].
    pub(crate) fn from_samples(samples: GroupSamples) -> Self {
        Self {
            samples,
            ..Self::default()
        }
    }
    pub(crate) fn options(&self) -> GroupingOptions {
        self.options
    }
    pub(crate) fn configure(&mut self, options: GroupingOptions) {
        self.options = options;
        self.roots = self.samples.roots(options);
    }
    /// Returns whether any known photo's hash changed. Repeated/unknown updates
    /// do no grouping work; multiple changes in a component are coalesced.
    pub fn update_hashes(&mut self, hashes: impl IntoIterator<Item = (i64, u64)>) -> bool {
        self.apply_hashes(hashes).hashes
    }
    /// Stores new hashes without regrouping and returns the places in `order`
    /// of the photos they changed.
    pub(crate) fn record_hashes(
        &mut self,
        hashes: impl IntoIterator<Item = (i64, u64)>,
    ) -> Vec<u32> {
        let mut dirty = Vec::new();
        for (id, hash) in hashes {
            if self.positions.is_empty() {
                self.locate();
            }
            if let Some(&position) = self.positions.get(&id) {
                let position = position as usize;
                if self.samples.hash(position) != Some(hash) {
                    self.samples.hashes[position] = hash;
                    self.samples.known[position] = 1;
                    dirty.push(self.ranks[position]);
                }
            }
        }
        dirty
    }
    /// The worker only needs to clone the entire partition if a component
    /// changed membership. Keep update_hashes' public hash-change contract.
    pub(crate) fn apply_hashes(
        &mut self,
        hashes: impl IntoIterator<Item = (i64, u64)>,
    ) -> GroupingChanges {
        let dirty = self.record_hashes(hashes);
        let hashes = !dirty.is_empty();
        let visual = matches!(
            self.options.mode,
            GroupingMode::Visual | GroupingMode::Burst
        );
        let runs = if visual {
            self.runs_around(dirty)
        } else {
            Vec::new()
        };
        GroupingChanges {
            hashes,
            groups: !runs.is_empty()
                && link_runs(&self.samples, &runs, self.options, &mut self.roots),
        }
    }
    fn locate(&mut self) {
        let ids = self.samples.ids.iter().copied();
        self.positions = ids.zip(0..).collect();
        self.ranks = vec![0; self.samples.order.len()];
        for (rank, &position) in self.samples.order.iter().enumerate() {
            self.ranks[position as usize] = rank as u32;
        }
    }
    /// The time-connected stretches of `order` that hold these places, without
    /// single photos. No compatible edge can cross a gap, including
    /// representative and span checks, so each is recomputed on its own.
    fn runs_around(&self, mut ranks: Vec<u32>) -> Vec<u32> {
        let GroupSamples {
            times, order, ends, ..
        } = &self.samples;
        let connected = |at: usize| {
            times[order[at] as usize].abs_diff(times[order[at - 1] as usize]) <= self.options.gap_ms
        };
        ranks.sort_unstable();
        let mut runs = Vec::new();
        let mut done = 0;
        for rank in ranks {
            let rank = rank as usize;
            if rank < done {
                continue;
            }
            let stream = ends.partition_point(|&end| end as usize <= rank);
            let low = stream.checked_sub(1).map_or(0, |i| ends[i] as usize);
            let high = ends[stream] as usize;
            let (mut start, mut end) = (rank, rank + 1);
            while start > low && connected(start) {
                start -= 1;
            }
            while end < high && connected(end) {
                end += 1;
            }
            if end - start > 1 {
                runs.extend([start as u32, end as u32]);
            }
            done = end;
        }
        runs
    }
    pub fn groups(&self) -> Vec<Vec<i64>> {
        self.samples.groups(&self.roots)
    }
}

fn timestamp(p: &Photo) -> i64 {
    p.captured_at.unwrap_or(p.modified_at)
}
fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(id: i64, time: i64, hash: Option<u64>) -> Photo {
        Photo {
            id,
            captured_at: Some(time),
            dhash: hash,
            ..Photo::default()
        }
    }
    fn reference_group_photos(photos: &[Photo], options: GroupingOptions) -> Vec<Vec<i64>> {
        if options.mode == GroupingMode::Off {
            return photos.iter().map(|p| vec![p.id]).collect();
        }
        let mut parent: Vec<usize> = (0..photos.len()).collect();
        let mut sizes = vec![1usize; photos.len()];
        let mut anchor: Vec<Option<usize>> = photos
            .iter()
            .enumerate()
            .map(|(i, p)| p.dhash.map(|_| i))
            .collect();
        let mut first: Vec<i64> = photos.iter().map(timestamp).collect();
        let mut last = first.clone();
        let burst_span = options.gap_ms.saturating_mul(8).clamp(2_000, 30_000);
        let mut streams: HashMap<_, Vec<usize>> = HashMap::new();
        for (i, p) in photos.iter().enumerate() {
            streams
                .entry((
                    &p.folder,
                    &p.camera,
                    p.captured_at.is_none(),
                    p.capture_time_kind.as_str(),
                ))
                .or_default()
                .push(i);
        }
        for stream in streams.values_mut() {
            stream.sort_unstable_by_key(|&i| (timestamp(&photos[i]), i));
            for pos in 1..stream.len() {
                let i = stream[pos];
                // Adjacent links suffice for time groups, avoiding work on large bursts.
                let limit = if options.mode == GroupingMode::Time {
                    1
                } else {
                    options.max_neighbors.clamp(1, 256)
                };
                for prev in (pos.saturating_sub(limit)..pos).rev() {
                    let j = stream[prev];
                    if timestamp(&photos[i]).abs_diff(timestamp(&photos[j])) > options.gap_ms {
                        break;
                    }
                    let similar = match options.mode {
                        GroupingMode::Time => true,
                        GroupingMode::Visual => {
                            matches!((photos[i].dhash,photos[j].dhash),(Some(a),Some(b)) if (a^b).count_ones()<=options.hamming_distance.min(64))
                        }
                        GroupingMode::Burst => match (photos[i].dhash, photos[j].dhash) {
                            (Some(a), Some(b)) => {
                                (a ^ b).count_ones() <= options.hamming_distance.min(64)
                            }
                            _ => true,
                        },
                        GroupingMode::Off => false,
                    };
                    if similar {
                        let a = find(&mut parent, i);
                        let b = find(&mut parent, j);
                        if a != b {
                            let start = first[a].min(first[b]);
                            let end = last[a].max(last[b]);
                            if options.mode == GroupingMode::Burst
                                && (end.abs_diff(start) > burst_span || sizes[a] + sizes[b] > 256)
                            {
                                continue;
                            }
                            if matches!(options.mode, GroupingMode::Visual | GroupingMode::Burst) {
                                if let (Some(left), Some(right)) = (anchor[a], anchor[b]) {
                                    if (photos[left].dhash.unwrap() ^ photos[right].dhash.unwrap())
                                        .count_ones()
                                        > options.hamming_distance.min(64)
                                    {
                                        continue;
                                    }
                                }
                            }
                            let representative = anchor[b].or(anchor[a]);
                            let root;
                            if sizes[a] < sizes[b] {
                                parent[a] = b;
                                sizes[b] += sizes[a];
                                root = b;
                            } else {
                                parent[b] = a;
                                sizes[a] += sizes[b];
                                root = a;
                            }
                            anchor[root] = representative;
                            first[root] = start;
                            last[root] = end;
                        }
                        // Attach to one compatible preceding group. Joining several
                        // old groups through a single ambiguous frame creates drift.
                        break;
                    }
                }
            }
        }
        let mut indices = HashMap::new();
        let mut groups: Vec<Vec<i64>> = Vec::new();
        for (i, p) in photos.iter().enumerate() {
            let root = find(&mut parent, i);
            let index = *indices.entry(root).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[index].push(p.id);
        }
        groups
    }
    #[test]
    fn randomized_grouping_matches_original_and_incremental_hashes() {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x534841444f57);
        for _ in 0..160 {
            let mut photos: Vec<_> = (0..rng.random_range(0..100))
                .map(|i| {
                    let mut photo = p(
                        i,
                        rng.random_range(-10_000..10_000),
                        if rng.random_bool(0.5) {
                            Some(rng.random())
                        } else {
                            None
                        },
                    );
                    photo.folder = format!("folder{}", rng.random_range(0..3));
                    photo.camera = format!("camera{}", rng.random_range(0..2));
                    photo.capture_time_kind =
                        ["", "offset", "camera_local"][rng.random_range(0..3)].into();
                    if rng.random_bool(0.1) {
                        photo.captured_at = None;
                        photo.capture_time_kind.clear();
                        photo.modified_at = rng.random();
                    }
                    photo
                })
                .collect();
            for mode in [
                GroupingMode::Off,
                GroupingMode::Time,
                GroupingMode::Visual,
                GroupingMode::Burst,
            ] {
                let options = GroupingOptions {
                    mode,
                    gap_ms: if rng.random_bool(0.1) {
                        u64::MAX
                    } else {
                        rng.random_range(0..5000)
                    },
                    hamming_distance: rng.random_range(0..80),
                    max_neighbors: rng.random_range(0..300),
                };
                assert_eq!(
                    group_photos(&photos, options),
                    reference_group_photos(&photos, options)
                );
                let mut cache = GroupingCache::new(&photos, options);
                assert_eq!(cache.groups(), reference_group_photos(&photos, options));
                for _ in 0..5 {
                    let mut changes = Vec::new();
                    for _ in 0..3 {
                        if !photos.is_empty() {
                            let i = rng.random_range(0..photos.len());
                            let hash = rng.random();
                            photos[i].dhash = Some(hash);
                            changes.push((photos[i].id, hash));
                        }
                    }
                    let before = cache.groups();
                    let update = cache.apply_hashes(changes.iter().copied());
                    let expected = reference_group_photos(&photos, options);
                    assert_eq!(update.groups, before != expected);
                    assert_eq!(cache.groups(), expected);
                    assert!(!cache.update_hashes(changes.into_iter().rev().take(1)));
                }
            }
        }
    }
    #[test]
    #[ignore]
    fn bench_incremental_grouping_100k() {
        let photos: Vec<_> = (0..100_000)
            .map(|i| p(i, (i / 8) * 15_000 + (i % 8) * 120, None))
            .collect();
        let options = GroupingOptions {
            mode: GroupingMode::Burst,
            ..Default::default()
        };
        let began = std::time::Instant::now();
        let mut cache = GroupingCache::new(&photos, options);
        eprintln!("incremental setup {:?}", began.elapsed());
        let began = std::time::Instant::now();
        for id in 0..1000 {
            std::hint::black_box(cache.update_hashes([(id, 0)]));
        }
        eprintln!(
            "incremental one-hash update mean {:?}",
            began.elapsed() / 1000
        );
        let began = std::time::Instant::now();
        for _ in 0..100 {
            std::hint::black_box(cache.groups());
        }
        eprintln!(
            "incremental materialize 100k mean {:?}",
            began.elapsed() / 100
        );
    }
    #[test]
    #[ignore]
    fn bench_grouping_100k() {
        let photos: Vec<_> = (0..100_000)
            .map(|i| {
                let mut photo = p(i, (i / 8) * 15_000 + (i % 8) * 120, Some((i / 8) as u64));
                photo.folder = format!("/photos/long/folder/{:03}", i / 10_000);
                photo.camera = "Camera model serial number".into();
                photo
            })
            .collect();
        for mode in [
            GroupingMode::Time,
            GroupingMode::Burst,
            GroupingMode::Visual,
        ] {
            let options = GroupingOptions {
                mode,
                ..Default::default()
            };
            let began = std::time::Instant::now();
            for _ in 0..20 {
                std::hint::black_box(reference_group_photos(
                    std::hint::black_box(&photos),
                    options,
                ));
            }
            eprintln!(
                "reference grouping {mode:?} 100k mean {:?}",
                began.elapsed() / 20
            );
            let began = std::time::Instant::now();
            for _ in 0..20 {
                std::hint::black_box(group_photos(std::hint::black_box(&photos), options));
            }
            eprintln!("grouping {mode:?} 100k mean {:?}", began.elapsed() / 20);
        }
    }
    #[test]
    fn temporal_chain_and_input_order() {
        let photos = vec![
            p(3, 2200, None),
            p(1, 0, None),
            p(2, 1100, None),
            p(4, 10_000, None),
        ];
        let g = group_photos(
            &photos,
            GroupingOptions {
                mode: GroupingMode::Time,
                ..Default::default()
            },
        );
        assert_eq!(g, vec![vec![3, 1, 2], vec![4]]);
    }
    #[test]
    fn visual_requires_hash_and_respects_threshold() {
        let photos = vec![
            p(1, 0, Some(0)),
            p(2, 1, Some(3)),
            p(3, 2, Some(u64::MAX)),
            p(4, 3, None),
        ];
        let g = group_photos(
            &photos,
            GroupingOptions {
                mode: GroupingMode::Visual,
                hamming_distance: 2,
                ..Default::default()
            },
        );
        assert_eq!(g, vec![vec![1, 2], vec![3], vec![4]]);
    }
    #[test]
    fn folders_and_cameras_are_separate() {
        let mut photos = vec![p(1, 0, None), p(2, 1, None)];
        photos[1].camera = "other".into();
        assert_eq!(
            group_photos(
                &photos,
                GroupingOptions {
                    mode: GroupingMode::Time,
                    ..Default::default()
                }
            )
            .len(),
            2
        );
    }
    #[test]
    fn dense_catalog_is_bounded_and_complete() {
        let photos: Vec<_> = (0..20_000).map(|i| p(i, 0, Some(i as u64))).collect();
        let groups = group_photos(
            &photos,
            GroupingOptions {
                mode: GroupingMode::Visual,
                max_neighbors: 8,
                ..Default::default()
            },
        );
        assert_eq!(groups.iter().map(Vec::len).sum::<usize>(), photos.len());
    }
    #[test]
    fn missing_preview_cannot_bridge_incompatible_scenes() {
        let photos = vec![p(1, 0, Some(0)), p(2, 100, None), p(3, 200, Some(u64::MAX))];
        let options = GroupingOptions {
            mode: GroupingMode::Burst,
            ..Default::default()
        };
        assert_eq!(group_photos(&photos, options), vec![vec![1, 2], vec![3]]);
    }
    #[test]
    fn visual_representative_prevents_gradual_similarity_drift() {
        let photos = vec![p(1, 0, Some(0)), p(2, 100, Some(3)), p(3, 200, Some(15))];
        let options = GroupingOptions {
            mode: GroupingMode::Visual,
            hamming_distance: 2,
            ..Default::default()
        };
        assert_eq!(group_photos(&photos, options), vec![vec![1, 2], vec![3]]);
    }
    #[test]
    fn long_continuous_shoot_and_equal_mtimes_have_bounded_bursts() {
        let options = GroupingOptions {
            mode: GroupingMode::Burst,
            gap_ms: 1000,
            ..Default::default()
        };
        let photos: Vec<_> = (0..100).map(|i| p(i, i * 500, None)).collect();
        let groups = group_photos(&photos, options);
        assert!(groups.len() > 1);
        assert!(groups.iter().all(|g| g.len() <= 17));
        let same_time: Vec<_> = (0..1000).map(|i| p(i, 0, None)).collect();
        let groups = group_photos(&same_time, options);
        assert_eq!(groups.iter().map(Vec::len).sum::<usize>(), 1000);
        assert!(groups.iter().all(|g| g.len() <= 256));
    }
}
