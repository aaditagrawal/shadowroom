//! Explicit, read-only exact-duplicate scans. One cooperative worker, bounded
//! sample/stream buffers, and a durable local fingerprint cache; never auto-trash.
use crate::{kernels::files as kernel, model::Photo};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, Metadata},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, UNIX_EPOCH},
};

const SAMPLE: usize = 16 * 1024;
const CHUNK: usize = 1024 * 1024;
const MAX_ERRORS: usize = 64;
const MAX_GROUPS: usize = 1000;
const MAX_RESULT_IDS: usize = 10_000;

mod cleanup;
pub mod import;
pub(crate) use cleanup::confirmation_digest;
pub use cleanup::{CleanupPlan, CleanupProof, prepare_cleanup, prepare_cleanup_for_scan};

/// Lifecycle of one duplicate scan, as seen by the UI.
///
/// `Queued ─▶ Running ─▶ Completed | Cancelled | Failed`, and a `Completed` result
/// becomes `Stale` when any scanned photo's source identity changes. Serialized
/// as the lowercase strings the automation API has always reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanPhase {
    #[default]
    Queued,
    Running,
    Completed,
    Cancelled,
    Failed,
    Stale,
}
impl ScanPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::Stale => "stale",
        }
    }
    /// A scan owns the duplicate worker; another may not start.
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}
impl std::fmt::Display for ScanPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
/// Progress within a running scan: size buckets, then sampled hashes, then full reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanStage {
    #[default]
    Sizing,
    Sampling,
    Verifying,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DuplicateScanState {
    pub id: u64,
    pub phase: ScanPhase,
    pub stage: ScanStage,
    pub total: usize,
    pub candidates: usize,
    pub processed: usize,
    pub bytes_read: u64,
    pub cache_hits: usize,
    pub groups: Vec<Vec<i64>>,
    pub errors: Vec<String>,
    pub errors_omitted: usize,
    pub truncated: bool,
    /// The native UI can review all matches. Automation keeps its bounded
    /// response, and serialized scan results cannot authorize a cleanup.
    #[serde(skip)]
    pub proof: CleanupProof,
}
impl DuplicateScanState {
    pub fn display_groups(&self) -> &[Vec<i64>] {
        if self.phase == ScanPhase::Completed && !self.proof.groups().is_empty() {
            self.proof.groups()
        } else {
            &self.groups
        }
    }
    pub fn total_groups(&self) -> usize {
        self.display_groups().len()
    }
    pub fn total_photos(&self) -> usize {
        if self.phase == ScanPhase::Completed && !self.proof.groups().is_empty() {
            self.proof.photo_count()
        } else {
            self.groups.iter().map(Vec::len).sum()
        }
    }
    pub fn cleanup_proof(&self) -> CleanupProof {
        if self.phase == ScanPhase::Completed {
            self.proof.clone()
        } else {
            CleanupProof::default()
        }
    }
    fn error(&mut self, error: impl std::fmt::Display) {
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(error.to_string());
        } else {
            self.errors_omitted += 1;
        }
    }
}

pub struct DuplicateJob {
    cancelled: Arc<AtomicBool>,
    updates: Arc<Mutex<Option<DuplicateScanState>>>,
    completion: crossbeam_channel::Receiver<()>,
    worker: Option<JoinHandle<()>>,
}
impl DuplicateJob {
    pub fn start(id: u64, photos: Vec<Photo>, catalog_path: PathBuf) -> Result<Self> {
        for photo in photos.iter().filter(|p| !p.trashed) {
            photo.require_local("Duplicate scanning")?;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let updates = Arc::new(Mutex::new(None));
        let stop = cancelled.clone();
        let output = updates.clone();
        let (done, completion) = crossbeam_channel::bounded(0);
        let worker = thread::Builder::new()
            .name("shadowroom-duplicates".into())
            .spawn(move || {
                let mut state = DuplicateScanState {
                    id,
                    phase: ScanPhase::Running,
                    stage: ScanStage::Sizing,
                    ..Default::default()
                };
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    scan(photos, &catalog_path, &stop, &mut state, |state| {
                        *output.lock().unwrap_or_else(|p| p.into_inner()) = Some(state.clone());
                    })
                }));
                match outcome {
                    Ok(Ok(())) => {
                        state.phase = if stop.load(Ordering::Acquire) {
                            ScanPhase::Cancelled
                        } else {
                            ScanPhase::Completed
                        };
                    }
                    Ok(Err(error)) => {
                        state.error(format!("Duplicate scan: {error:#}"));
                        state.phase = ScanPhase::Failed;
                    }
                    Err(_) => {
                        state.error("Duplicate scan worker panicked");
                        state.phase = ScanPhase::Failed;
                    }
                }
                *output.lock().unwrap_or_else(|p| p.into_inner()) = Some(state);
                // Closing the channel wakes the actor without blocking this
                // worker, including when the actor is already shutting down.
                drop(done);
            })
            .context("Start duplicate scan worker")?;
        Ok(Self {
            cancelled,
            updates,
            completion,
            worker: Some(worker),
        })
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub(crate) fn completion(&self) -> &crossbeam_channel::Receiver<()> {
        &self.completion
    }
    pub fn take_update(&self) -> Option<DuplicateScanState> {
        self.updates
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }
    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub fn join(mut self) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("Duplicate worker did not stop cleanly"))?;
        }
        Ok(())
    }
}
impl Drop for DuplicateJob {
    fn drop(&mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone)]
struct Source {
    path: PathBuf,
    size: u64,
    fingerprint: String,
}
impl Source {
    fn read(path: &Path) -> Result<Self> {
        let metadata =
            fs::symlink_metadata(path).with_context(|| format!("Inspect {}", path.display()))?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            bail!("Not a regular source file: {}", path.display());
        }
        Ok(Self {
            path: path.into(),
            size: metadata.len(),
            fingerprint: fingerprint(&metadata)?,
        })
    }
    fn validate(&self) -> Result<()> {
        let metadata = fs::symlink_metadata(&self.path)
            .with_context(|| format!("Inspect {}", self.path.display()))?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            bail!("Not a regular source file: {}", self.path.display());
        }
        if fingerprint(&metadata)? != self.fingerprint {
            bail!(
                "Source changed during duplicate scan: {}",
                self.path.display()
            );
        }
        Ok(())
    }
    fn open(&self) -> Result<File> {
        self.validate()?;
        let file = crate::fsutil::open_regular(&self.path)?;
        if fingerprint(&file.metadata()?)? != self.fingerprint {
            bail!(
                "Source replaced during duplicate scan: {}",
                self.path.display()
            );
        }
        Ok(file)
    }
}
pub(crate) fn fingerprint(metadata: &Metadata) -> Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (time, before_epoch) = match metadata.modified()?.duration_since(UNIX_EPOCH) {
            Ok(time) => (time, false),
            Err(error) => (error.duration(), true),
        };
        let numbers = [
            metadata.len(),
            time.as_secs(),
            u64::from(time.subsec_nanos()),
            metadata.dev(),
            metadata.ino(),
        ];
        let changed = [metadata.ctime(), metadata.ctime_nsec()];
        if let Some(text) = kernel::fingerprint(numbers, before_epoch, changed) {
            return Ok(text);
        }
    }
    let modified = metadata.modified()?.duration_since(UNIX_EPOCH).map_or_else(
        |e| format!("-{}", e.duration().as_nanos()),
        |d| d.as_nanos().to_string(),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!(
            "v1:{}:{modified}:{}:{}:{}:{}",
            metadata.len(),
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec()
        ))
    }
    #[cfg(not(unix))]
    {
        let created = metadata
            .created()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos());
        Ok(format!("v1:{}:{modified}:{created:?}", metadata.len()))
    }
}
/// Leaves the candidates that share their sizes with another one, ordered by
/// those sizes. Unique sizes need no source reads.
fn same_sizes(mut candidates: Vec<Candidate>) -> Vec<Candidate> {
    let sizes = |candidate: &Candidate| {
        let companion = candidate.sources.get(1).map(|source| source.size);
        (candidate.sources[0].size, companion)
    };
    if kernel::available() {
        let mut keys = kernel::List::with_capacity(candidates.len(), candidates.len() * 17);
        for candidate in &candidates {
            let (size, companion) = sizes(candidate);
            keys.push(&[
                &size.to_be_bytes(),
                &[u8::from(companion.is_some())],
                &companion.unwrap_or(0).to_be_bytes(),
            ]);
        }
        if let Some((order, ends)) = kernel::group_keys(&keys) {
            let starts = std::iter::once(0).chain(ends.iter().copied());
            return starts
                .zip(&ends)
                .filter(|(start, end)| *end - start > 1)
                .flat_map(|(start, end)| &order[start as usize..*end as usize])
                .map(|&i| std::mem::take(&mut candidates[i as usize]))
                .collect();
        }
    }
    let mut buckets = HashMap::<(u64, Option<u64>), Vec<Candidate>>::new();
    for candidate in candidates {
        buckets
            .entry(sizes(&candidate))
            .or_default()
            .push(candidate);
    }
    let mut buckets: Vec<_> = buckets
        .into_iter()
        .filter(|(_, values)| values.len() > 1)
        .collect();
    buckets.sort_unstable_by_key(|(key, _)| *key);
    buckets.into_iter().flat_map(|(_, values)| values).collect()
}

/// Collects the candidates of each hash, in the order of the hashes. Equal
/// ones stay in scan order.
fn group(mut keyed: Vec<(Vec<String>, Candidate)>) -> Vec<(Vec<String>, Vec<Candidate>)> {
    // A zero byte sorts a list of texts before its longer versions. Hashes
    // read from the cache are not trusted to be free of it.
    let plain =
        |key: &[String]| !key.is_empty() && !key.iter().any(|text| text.as_bytes().contains(&0));
    if kernel::available() && keyed.iter().all(|(key, _)| plain(key)) {
        let mut keys = kernel::List::with_capacity(keyed.len(), keyed.len() * 129);
        for (key, _) in &keyed {
            match key.as_slice() {
                [one] => keys.push(&[one.as_bytes()]),
                [one, two] => keys.push(&[one.as_bytes(), b"\0", two.as_bytes()]),
                _ => keys.push(&[key.join("\0").as_bytes()]),
            }
        }
        if let Some((order, ends)) = kernel::group_keys(&keys) {
            let mut take = |i: u32| std::mem::take(&mut keyed[i as usize]);
            let mut order = order.into_iter();
            let mut from = 0;
            return ends
                .into_iter()
                .map(|end| {
                    let (key, first) = take(order.next().expect("one position per key"));
                    let rest = order.by_ref().take((end - from) as usize - 1);
                    let bucket = std::iter::once(first).chain(rest.map(|i| take(i).1));
                    from = end;
                    (key, bucket.collect())
                })
                .collect();
        }
    }
    let mut groups = BTreeMap::<Vec<String>, Vec<Candidate>>::new();
    for (key, candidate) in keyed {
        groups.entry(key).or_default().push(candidate);
    }
    groups.into_iter().collect()
}
#[derive(Default)]
struct Candidate {
    id: i64,
    sources: Vec<Source>,
}
#[derive(Clone)]
struct Record {
    path: PathBuf,
    fingerprint: String,
    sample: String,
    full: Option<String>,
}
struct Cache {
    connection: Connection,
    pending: HashMap<PathBuf, Record>,
}
impl Cache {
    fn is_current_asset(&self, candidate: &Candidate) -> Result<bool> {
        let current: Option<(String, Option<String>, bool)> = self
            .connection
            .prepare_cached(
                "SELECT path,json_extract(data,'$.companion_path'),trashed FROM photos WHERE id=?1",
            )?
            .query_row([candidate.id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?;
        let Some((path, companion, trashed)) = current else {
            return Ok(false);
        };
        Ok(!trashed
            && Path::new(&path) == candidate.sources[0].path
            && companion.as_deref().map(Path::new)
                == candidate.sources.get(1).map(|source| source.path.as_path()))
    }
    fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        // A rebuildable scan may fail/retry rather than make decision writes wait
        // behind a long cache transaction. No transaction spans any source I/O.
        connection.busy_timeout(Duration::from_millis(25))?;
        // The cache is rebuildable: skip the per-batch WAL fsync so this writer
        // releases the shared SQLite write lock sooner for decision commits.
        // WAL+NORMAL stays crash-consistent; the catalog's FULL commits and
        // checkpoints sync these frames too.
        connection.execute_batch("PRAGMA synchronous=NORMAL;")?;
        Ok(Self {
            connection,
            pending: HashMap::new(),
        })
    }
    fn get(&self, source: &Source) -> Result<Option<Record>> {
        if let Some(record) = self
            .pending
            .get(&source.path)
            .filter(|r| r.fingerprint == source.fingerprint)
        {
            return Ok(Some(record.clone()));
        }
        self.connection
            .prepare_cached(
                "SELECT sample,full_hash FROM exact_hashes WHERE path=?1 AND fingerprint=?2",
            )?
            .query_row(
                params![source.path.to_string_lossy(), source.fingerprint],
                |row| {
                    Ok(Record {
                        path: source.path.clone(),
                        fingerprint: source.fingerprint.clone(),
                        sample: row.get(0)?,
                        full: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }
    fn put(&mut self, record: Record) -> Result<()> {
        // Preserve the batch bound even if a caller handles a failed flush and
        // tries another record while a different SQLite writer holds the lock.
        if self.pending.len() >= 32 {
            self.flush()?;
        }
        self.pending.insert(record.path.clone(), record);
        if self.pending.len() >= 32 {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let transaction = self.connection.transaction()?;
        {
            let mut statement = transaction.prepare_cached("INSERT INTO exact_hashes(path,fingerprint,sample,full_hash) VALUES(?1,?2,?3,?4) ON CONFLICT(path) DO UPDATE SET fingerprint=excluded.fingerprint,sample=excluded.sample,full_hash=excluded.full_hash")?;
            for record in self.pending.values() {
                statement.execute(params![
                    record.path.to_string_lossy(),
                    record.fingerprint,
                    record.sample,
                    record.full
                ])?;
            }
        }
        transaction.commit()?;
        self.pending.clear();
        Ok(())
    }
}
fn stopped(cancelled: &AtomicBool) -> bool {
    cancelled.load(Ordering::Acquire)
}
fn sample(
    source: &Source,
    state: &mut DuplicateScanState,
    cancelled: &AtomicBool,
) -> Result<(String, Option<String>)> {
    let mut file = source.open()?;
    let mut hash = blake3::Hasher::new();
    hash.update(b"shadowroom-sample-v1");
    hash.update(&source.size.to_le_bytes());
    // Already ordered; fixed storage avoids a heap allocation per source.
    let offsets = [
        0,
        source.size.saturating_sub(SAMPLE as u64) / 2,
        source.size.saturating_sub(SAMPLE as u64),
    ];
    let mut buffer = [0u8; SAMPLE * 3];
    let small = source.size <= buffer.len() as u64;
    let full = if small {
        if stopped(cancelled) {
            bail!("Scan cancelled");
        }
        let length = source.size as usize;
        file.read_exact(&mut buffer[..length])?;
        state.bytes_read += length as u64;
        // The overlapping sample windows cover this entire source. Keep its
        // full digest, so verification never reopens/rereads these small files.
        Some(blake3::hash(&buffer[..length]).to_hex().to_string())
    } else {
        None
    };
    for (i, offset) in offsets.into_iter().enumerate() {
        if i > 0 && offset == offsets[i - 1] {
            continue;
        }
        if stopped(cancelled) {
            bail!("Scan cancelled");
        }
        let length = source.size.saturating_sub(offset).min(SAMPLE as u64) as usize;
        let bytes = if small {
            &buffer[offset as usize..offset as usize + length]
        } else {
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut buffer[..length])?;
            state.bytes_read += length as u64;
            &buffer[..length]
        };
        hash.update(&offset.to_le_bytes());
        hash.update(bytes);
    }
    if fingerprint(&file.metadata()?)? != source.fingerprint {
        bail!("Source changed while sampling: {}", source.path.display());
    }
    source.validate()?;
    Ok((hash.finalize().to_hex().to_string(), full))
}

fn full_hash(
    source: &Source,
    state: &mut DuplicateScanState,
    cancelled: &AtomicBool,
    buffer: &mut [u8],
    progress: &mut impl FnMut(&DuplicateScanState),
    update_at: &mut Instant,
) -> Result<String> {
    let mut file = source.open()?;
    let mut hash = blake3::Hasher::new();
    let mut remaining = source.size;
    while remaining > 0 {
        if stopped(cancelled) {
            bail!("Scan cancelled");
        }
        let length = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..length])?;
        hash.update(&buffer[..length]);
        state.bytes_read += length as u64;
        remaining -= length as u64;
        // Cooperative background priority, bounded to one reader. Never hold a
        // catalog mutex/SQLite transaction while yielding or touching originals.
        if update_at.elapsed() >= Duration::from_millis(100) {
            progress(state);
            *update_at = Instant::now();
        }
        thread::yield_now();
    }
    if fingerprint(&file.metadata()?)? != source.fingerprint {
        bail!("Source changed while hashing: {}", source.path.display());
    }
    source.validate()?;
    Ok(hash.finalize().to_hex().to_string())
}

fn scan(
    mut photos: Vec<Photo>,
    path: &Path,
    cancelled: &AtomicBool,
    state: &mut DuplicateScanState,
    mut progress: impl FnMut(&DuplicateScanState),
) -> Result<()> {
    photos.retain(|photo| !photo.trashed);
    photos.sort_unstable_by_key(|photo| photo.id);
    photos.dedup_by_key(|photo| photo.id);
    state.total = photos.len();
    progress(state);
    if stopped(cancelled) {
        return Ok(());
    }
    let mut cache = Cache::open(path)?;
    let mut found = Vec::new();
    let mut update_at = Instant::now();
    for photo in photos {
        if stopped(cancelled) {
            return Ok(());
        }
        let candidate = (|| -> Result<Candidate> {
            photo.require_local("Duplicate scanning")?;
            let mut sources = vec![Source::read(&photo.path)?];
            if let Some(companion) = &photo.companion_path {
                sources.push(Source::read(companion)?);
            }
            Ok(Candidate {
                id: photo.id,
                sources,
            })
        })();
        match candidate {
            Ok(candidate) => {
                found.push(candidate);
            }
            Err(error) => state.error(format!("{}: {error:#}", photo.path.display())),
        }
        if update_at.elapsed() >= Duration::from_millis(100) {
            progress(state);
            update_at = Instant::now();
        }
        thread::yield_now();
    }
    let candidates = same_sizes(found);
    state.candidates = candidates.len();
    state.stage = ScanStage::Sampling;
    progress(state);
    let mut samples = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if stopped(cancelled) {
            cache.flush()?;
            return Ok(());
        }
        let result = (|| -> Result<Vec<String>> {
            candidate
                .sources
                .iter()
                .map(|source| {
                    if let Some(record) = cache.get(source)? {
                        source.validate()?;
                        return Ok(record.sample);
                    }
                    let (digest, full) = sample(source, state, cancelled)?;
                    cache.put(Record {
                        path: source.path.clone(),
                        fingerprint: source.fingerprint.clone(),
                        sample: digest.clone(),
                        full,
                    })?;
                    Ok(digest)
                })
                .collect()
        })();
        match result {
            Ok(key) => {
                samples.push((key, candidate));
            }
            Err(error) => {
                if error.downcast_ref::<rusqlite::Error>().is_some() {
                    return Err(error.context("Duplicate hash cache"));
                }
                if !stopped(cancelled) {
                    state.error(format!("Photo {}: {error:#}", candidate.id));
                }
                state.processed += 1;
            }
        }
        if update_at.elapsed() >= Duration::from_millis(100) {
            progress(state);
            update_at = Instant::now();
        }
        thread::yield_now();
    }
    state.stage = ScanStage::Verifying;
    progress(state);
    let mut verified = Vec::new();
    let mut buffer = vec![0u8; CHUNK];
    for (_, bucket) in group(samples) {
        if bucket.len() < 2 {
            state.processed += bucket.len();
            continue;
        }
        for candidate in bucket {
            if stopped(cancelled) {
                cache.flush()?;
                return Ok(());
            }
            let result = (|| -> Result<Vec<String>> {
                candidate
                    .sources
                    .iter()
                    .map(|source| {
                        let mut record = cache.get(source)?.context("Sample cache missing")?;
                        if let Some(full) = record.full {
                            source.validate()?;
                            state.cache_hits += 1;
                            return Ok(full);
                        }
                        let full = full_hash(
                            source,
                            state,
                            cancelled,
                            &mut buffer,
                            &mut progress,
                            &mut update_at,
                        )?;
                        record.full = Some(full.clone());
                        cache.put(record)?;
                        Ok(full)
                    })
                    .collect()
            })();
            match result {
                Ok(key) => {
                    verified.push((key, candidate));
                }
                Err(error) => {
                    if error.downcast_ref::<rusqlite::Error>().is_some() {
                        return Err(error.context("Duplicate hash cache"));
                    }
                    if !stopped(cancelled) {
                        state.error(format!("Photo {}: {error:#}", candidate.id));
                    }
                }
            }
            state.processed += 1;
            if update_at.elapsed() >= Duration::from_millis(100) {
                progress(state);
                update_at = Instant::now();
            }
        }
    }
    cache.flush()?;
    let mut result_ids = 0;
    let mut proof = CleanupProof::default();
    for (digests, bucket) in group(verified)
        .into_iter()
        .filter(|(_, values)| values.len() > 1)
    {
        if stopped(cancelled) {
            return Ok(());
        }
        let mut group = Vec::new();
        for candidate in bucket {
            match candidate.sources.iter().try_for_each(Source::validate) {
                Ok(()) => {
                    // A stable ID may have been promoted from standalone JPEG
                    // to RAW+companion while this snapshot was being scanned.
                    // SQL errors fail the scan; stale identities are omitted.
                    if cache.is_current_asset(&candidate)? {
                        group.push(candidate);
                    } else {
                        state.error(format!("Photo {} changed catalog identity or moved to Trash during scan; omitted",candidate.id));
                    }
                }
                Err(error) => state.error(error),
            }
        }
        if group.len() < 2 {
            continue;
        }
        let group = proof.record(group, digests)?;
        if state.groups.len() >= MAX_GROUPS || result_ids + group.len() > MAX_RESULT_IDS {
            state.truncated = true;
            continue;
        }
        result_ids += group.len();
        state.groups.push(group.to_vec());
    }
    state.groups.sort_unstable_by_key(|group| group[0]);
    proof.sort();
    state.proof = proof;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;
    use crate::kernels::files::{self as kernel, testing};

    #[cfg(unix)]
    #[test]
    fn fingerprints_match_the_rust_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, "photo").unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        for offset in [
            0,
            1,
            999_999_999,
            1_000_000_000,
            1_700_000_000_123_456_789,
            86_400_000_000_007,
        ] {
            for time in [
                UNIX_EPOCH + Duration::from_nanos(offset),
                UNIX_EPOCH - Duration::from_nanos(offset),
            ] {
                file.set_modified(time).unwrap();
                testing::same(|| fingerprint(&path.metadata().unwrap()).unwrap());
            }
        }
        if !kernel::available() {
            return;
        }
        let mut rng = testing::random(9);
        for _ in 0..20_000 {
            let mut number =
                || rand::Rng::random::<u64>(&mut rng) >> rand::Rng::random_range(&mut rng, 0..64);
            let (seconds, nanoseconds) = (number(), number() % 1_000_000_000);
            let (size, device, inode) = (number(), number(), number());
            let changed = [number() as i64, -(number() as i64 >> 1)];
            let total = u128::from(seconds) * 1_000_000_000 + u128::from(nanoseconds);
            assert_eq!(
                kernel::fingerprint(
                    [size, seconds, nanoseconds, device, inode],
                    size & 1 == 1,
                    changed
                )
                .unwrap(),
                format!(
                    "v1:{size}:{}{total}:{device}:{inode}:{}:{}",
                    if size & 1 == 1 { "-" } else { "" },
                    changed[0],
                    changed[1]
                )
            );
        }
        let widest = kernel::fingerprint(
            [u64::MAX, u64::MAX, 999_999_999, u64::MAX, u64::MAX],
            true,
            [i64::MIN; 2],
        );
        assert!(
            widest
                .unwrap()
                .ends_with(":-9223372036854775808:-9223372036854775808")
        );
    }

    fn keyed(
        rng: &mut rand::rngs::StdRng,
        count: usize,
        different: usize,
    ) -> Vec<(Vec<String>, i64)> {
        (0..count)
            .map(|i| {
                let mut hash = || {
                    let i = rand::Rng::random_range(rng, 0..different);
                    blake3::hash(&i.to_le_bytes()).to_hex().to_string()
                };
                let mut key = vec![hash()];
                if i % 3 == 0 {
                    key.push(hash());
                }
                (key, i as i64)
            })
            .collect()
    }
    fn grouped(keys: &[(Vec<String>, i64)]) -> Vec<(Vec<String>, Vec<i64>)> {
        let keyed = keys
            .iter()
            .map(|(key, id)| {
                let candidate = Candidate {
                    id: *id,
                    sources: Vec::new(),
                };
                (key.clone(), candidate)
            })
            .collect();
        group(keyed)
            .into_iter()
            .map(|(key, bucket)| (key, bucket.into_iter().map(|c| c.id).collect()))
            .collect()
    }

    fn copy_of(candidate: &Candidate) -> Candidate {
        Candidate {
            id: candidate.id,
            sources: candidate.sources.clone(),
        }
    }
    fn sized(rng: &mut rand::rngs::StdRng, count: usize, different: u64) -> Vec<Candidate> {
        (0..count)
            .map(|i| {
                let sources = (0..rand::Rng::random_range(rng, 1..3))
                    .map(|_| Source {
                        path: PathBuf::new(),
                        size: rand::Rng::random_range(rng, 0..different) * 0x1_0000_0101,
                        fingerprint: String::new(),
                    })
                    .collect();
                Candidate {
                    id: i as i64,
                    sources,
                }
            })
            .collect()
    }

    #[test]
    fn size_buckets_match_the_rust_order() {
        for round in 0..300 {
            testing::same(|| {
                let mut rng = testing::random(round);
                let candidates = sized(&mut rng, round as usize % 50, 1 + round % 17);
                let kept: Vec<_> = same_sizes(candidates).iter().map(|c| c.id).collect();
                kept
            });
        }
    }

    #[test]
    fn hash_groups_match_the_rust_order() {
        let mut rng = testing::random(10);
        for round in 0..300 {
            let mut keys = keyed(&mut rng, round % 60, 1 + round % 25);
            if round % 4 == 0 {
                // A damaged cache can hold any text.
                for (key, _) in &mut keys {
                    if rand::Rng::random_bool(&mut rng, 0.5) {
                        *key = (0..rand::Rng::random_range(&mut rng, 0..4))
                            .map(|_| testing::join(&mut rng, &["", "a", "\0", "ab", "é"], 3))
                            .collect();
                    }
                }
            }
            testing::same(|| grouped(&keys));
        }
    }

    #[test]
    #[ignore = "compare the kernels with Rust using --release --ignored --nocapture"]
    fn benchmark_duplicate_kernels() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, "photo").unwrap();
        let metadata = path.metadata().unwrap();
        testing::time("fingerprint x1000", 500, || {
            for _ in 0..1000 {
                std::hint::black_box(fingerprint(std::hint::black_box(&metadata))).unwrap();
            }
        });
        let mut rng = testing::random(11);
        for count in [2262, 50_000] {
            let candidates = sized(&mut rng, count, count as u64);
            testing::time(&format!("size buckets of {count}, with a copy"), 40, || {
                same_sizes(candidates.iter().map(copy_of).collect())
            });
            testing::time(&format!("copy {count} candidates"), 40, || {
                candidates.iter().map(copy_of).collect::<Vec<_>>()
            });
        }
        for count in [64, 2262, 20_000] {
            let keys = keyed(&mut rng, count, count / 2);
            testing::time(
                &format!("group {count} hashes, with a copy of the input"),
                60,
                || grouped(&keys),
            );
            testing::time(&format!("copy {count} hashes"), 60, || keys.clone());
        }
    }

    fn photo(id: i64, path: PathBuf) -> Photo {
        Photo {
            id,
            path,
            ..Default::default()
        }
    }
    fn run(photos: Vec<Photo>, database: &Path) -> DuplicateScanState {
        Catalog::open(database)
            .unwrap()
            .upsert_photos(&photos)
            .unwrap();
        let mut state = DuplicateScanState::default();
        scan(
            photos,
            database,
            &AtomicBool::new(false),
            &mut state,
            |_| {},
        )
        .unwrap();
        state
    }

    #[test]
    fn full_scan_and_cleanup_cover_1131_pairs_while_automation_stays_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let media = root.join("originals");
        fs::create_dir(&media).unwrap();
        let photos: Vec<_> = (0..2262_i64)
            .map(|i| {
                let path = media.join(format!("{i:04}.jpg"));
                fs::write(&path, (i / 2).to_le_bytes()).unwrap();
                photo(i + 1, path)
            })
            .collect();
        let mut state = run(photos.clone(), &root.join("catalog.db"));
        state.phase = ScanPhase::Completed;
        assert!(state.truncated);
        assert_eq!(state.groups.len(), 1000);
        assert_eq!(state.total_groups(), 1131);
        assert_eq!(state.total_photos(), 2262);
        assert_eq!(state.display_groups().last().unwrap(), &[2261, 2262]);
        let serialized = serde_json::to_value(&state).unwrap();
        assert!(serialized.get("proof").is_none());
        assert_eq!(serialized["groups"].as_array().unwrap().len(), MAX_GROUPS);
        assert_eq!(serialized["truncated"], true);
        let restored: DuplicateScanState = serde_json::from_value(serialized).unwrap();
        assert!(restored.cleanup_proof().groups().is_empty());
        assert_eq!(restored.total_photos(), 2000);
        let groups = photos.chunks_exact(2).map(|pair| pair.to_vec()).collect();
        let plan = prepare_cleanup_for_scan(groups, state.cleanup_proof()).unwrap();
        assert_eq!(
            plan.discard_ids(),
            (2..=2262_i64).step_by(2).collect::<Vec<_>>()
        );
        assert_eq!(plan.skipped_count(), 0);
        assert_eq!(plan.into_system_trash().photo_count(), 1131);
        state.phase = ScanPhase::Stale;
        assert!(state.cleanup_proof().groups().is_empty());
    }

    #[test]
    fn cleanup_proof_rejects_regrouping_and_replaced_media_even_if_new_bytes_match() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let photos: Vec<_> = (1..=4)
            .map(|id| {
                let path = root.join(format!("{id}.jpg"));
                fs::write(&path, if id <= 2 { b"abc" } else { b"def" }).unwrap();
                photo(id, path)
            })
            .collect();
        let mut state = run(photos.clone(), &root.join("catalog.db"));
        state.phase = ScanPhase::Completed;
        let proof = state.cleanup_proof();
        let mut groups: Vec<_> = photos.chunks_exact(2).map(|pair| pair.to_vec()).collect();
        groups[0].reverse();
        assert_eq!(
            prepare_cleanup_for_scan(groups.clone(), proof.clone())
                .unwrap()
                .discard_ids(),
            [1, 4]
        );
        assert!(prepare_cleanup_for_scan(vec![photos.clone()], proof.clone()).is_err());
        assert!(prepare_cleanup_for_scan(vec![groups[0].clone()], proof.clone()).is_err());
        for photo in &photos[..2] {
            let modified = fs::metadata(&photo.path).unwrap().modified().unwrap();
            fs::rename(&photo.path, photo.path.with_extension("old")).unwrap();
            fs::write(&photo.path, b"new").unwrap();
            File::options()
                .write(true)
                .open(&photo.path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        }
        assert!(prepare_cleanup_for_scan(groups, proof).is_err());
    }
    #[test]
    #[ignore]
    fn bench_cache_flush_write_lock() {
        let directory = tempfile::tempdir_in(
            std::env::var_os("SHADOWROOM_INDEX_BENCH_DIR").unwrap_or_else(|| "/tmp".into()),
        )
        .unwrap();
        let database = directory.path().join("catalog.sqlite3");
        drop(Catalog::open(&database).unwrap());
        let mut cache = Cache::open(&database).unwrap();
        let started = Instant::now();
        for i in 0..3200 {
            cache
                .put(Record {
                    path: format!("/photos/{i:05}.jpg").into(),
                    fingerprint: format!("fingerprint-{i}"),
                    sample: "0".repeat(64),
                    full: None,
                })
                .unwrap();
        }
        cache.flush().unwrap();
        eprintln!(
            "BENCH duplicate cache: 100 flushes of 32 records: {:?}",
            started.elapsed()
        );
    }
    #[test]
    fn overlapping_samples_preserve_v1_digest_and_read_small_files_once() {
        let directory = tempfile::tempdir().unwrap();
        for size in [
            0,
            1,
            SAMPLE - 1,
            SAMPLE,
            SAMPLE + 1,
            2 * SAMPLE,
            3 * SAMPLE,
            3 * SAMPLE + 1,
            8 * SAMPLE,
        ] {
            let path = directory.path().join(format!("{size}.raw"));
            let bytes: Vec<_> = (0..size)
                .map(|i| (i.wrapping_mul(31) % 251) as u8)
                .collect();
            fs::write(&path, &bytes).unwrap();
            let source = Source::read(&path).unwrap();
            let mut expected = blake3::Hasher::new();
            expected.update(b"shadowroom-sample-v1");
            expected.update(&(size as u64).to_le_bytes());
            let mut offsets = vec![
                0,
                size.saturating_sub(SAMPLE) / 2,
                size.saturating_sub(SAMPLE),
            ];
            offsets.sort_unstable();
            offsets.dedup();
            let mut old_bytes = 0;
            for offset in offsets {
                let end = (offset + SAMPLE).min(size);
                expected.update(&(offset as u64).to_le_bytes());
                expected.update(&bytes[offset..end]);
                old_bytes += end - offset;
            }
            let mut state = DuplicateScanState::default();
            let (digest, full) = sample(&source, &mut state, &AtomicBool::new(false)).unwrap();
            assert_eq!(digest, expected.finalize().to_hex().to_string());
            if size <= 3 * SAMPLE {
                assert_eq!(state.bytes_read, size as u64);
                assert_eq!(full, Some(blake3::hash(&bytes).to_hex().to_string()));
            } else {
                assert_eq!(state.bytes_read, old_bytes as u64);
                assert!(full.is_none());
            }
        }
    }
    #[test]
    fn singleton_sizes_read_nothing_and_small_duplicate_verification_reuses_samples() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("catalog.db");
        let mut photos = Vec::new();
        for (name, bytes) in [
            ("a", vec![7; 20_000]),
            ("b", vec![7; 20_000]),
            ("c", vec![0; 13]),
            ("d", vec![0; 14]),
        ] {
            let path = directory.path().join(name);
            fs::write(&path, bytes).unwrap();
            photos.push(photo(0, path));
        }
        let catalog = Catalog::open(&database).unwrap();
        catalog.upsert_photos(&photos).unwrap();
        let state = run(catalog.photos().unwrap(), &database);
        assert_eq!(state.groups.len(), 1);
        assert_eq!(state.candidates, 2);
        assert_eq!(state.bytes_read, 40_000);
        assert!(state.errors.is_empty());
    }
    fn reference_throttled_full_hash(
        source: &Source,
        state: &mut DuplicateScanState,
        cancelled: &AtomicBool,
        buffer: &mut [u8],
        progress: &mut impl FnMut(&DuplicateScanState),
        update_at: &mut Instant,
    ) -> Result<String> {
        let mut file = source.open()?;
        let mut hash = blake3::Hasher::new();
        let mut remaining = source.size;
        while remaining > 0 {
            if stopped(cancelled) {
                bail!("Scan cancelled");
            }
            let length = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..length])?;
            hash.update(&buffer[..length]);
            state.bytes_read += length as u64;
            remaining -= length as u64;
            // Cooperative background priority, bounded to one reader. Never hold a
            // catalog mutex/SQLite transaction while yielding or touching originals.
            if update_at.elapsed() >= Duration::from_millis(100) {
                progress(state);
                *update_at = Instant::now();
            }
            thread::sleep(Duration::from_millis(1));
        }
        if fingerprint(&file.metadata()?)? != source.fingerprint {
            bail!("Source changed while hashing: {}", source.path.display());
        }
        source.validate()?;
        Ok(hash.finalize().to_hex().to_string())
    }

    #[test]
    #[ignore]
    fn bench_full_hash_throttle() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("large.raw");
        fs::write(&path, vec![37u8; 32 * 1024 * 1024]).unwrap();
        let source = Source::read(&path).unwrap();
        let mut buffer = vec![0u8; CHUNK];
        let cancelled = AtomicBool::new(false);
        for legacy in [true, false] {
            let mut state = DuplicateScanState::default();
            let began = Instant::now();
            let mut update_at = Instant::now();
            for _ in 0..3 {
                let digest = if legacy {
                    reference_throttled_full_hash(
                        &source,
                        &mut state,
                        &cancelled,
                        &mut buffer,
                        &mut |_| {},
                        &mut update_at,
                    )
                } else {
                    full_hash(
                        &source,
                        &mut state,
                        &cancelled,
                        &mut buffer,
                        &mut |_| {},
                        &mut update_at,
                    )
                }
                .unwrap();
                std::hint::black_box(digest);
            }
            eprintln!(
                "full hash legacy={legacy} 32MiB mean {:?}, bytes {}",
                began.elapsed() / 3,
                state.bytes_read / 3
            );
        }
    }
    #[test]
    fn duplicate_groups_match_exact_bytes_for_randomized_trees() {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(0xd00f);
        for _ in 0..5 {
            let directory = tempfile::tempdir().unwrap();
            let database = directory.path().join("catalog.db");
            let catalog = Catalog::open(&database).unwrap();
            let mut photos = Vec::new();
            for id in 0..48 {
                let identity = rng.random_range(0..12);
                let size = [0, 11, 20_000, 128 * 1024][identity % 4];
                let mut bytes = vec![identity as u8; size];
                if size > 0 && rng.random_bool(0.15) {
                    bytes[size / 4] = 99;
                }
                let path = directory.path().join(format!("{id:04}.raw"));
                fs::write(&path, bytes).unwrap();
                let mut p = photo(0, path);
                p.trashed = rng.random_bool(0.05);
                if rng.random_bool(0.4) {
                    let path = directory.path().join(format!("{id:04}.jpg"));
                    fs::write(&path, vec![rng.random_range(0..3); 30]).unwrap();
                    p.companion_path = Some(path);
                }
                photos.push(p);
            }
            catalog.upsert_photos(&photos).unwrap();
            let photos = catalog.photos().unwrap();
            let mut expected = BTreeMap::<Vec<Vec<u8>>, Vec<i64>>::new();
            for photo in &photos {
                if !photo.trashed {
                    let mut key = vec![fs::read(&photo.path).unwrap()];
                    if let Some(path) = &photo.companion_path {
                        key.push(fs::read(path).unwrap());
                    }
                    expected.entry(key).or_default().push(photo.id);
                }
            }
            let mut expected: Vec<_> = expected.into_values().filter(|g| g.len() > 1).collect();
            expected.sort_unstable_by_key(|g| g[0]);
            let actual = run(photos.clone(), &database);
            assert!(actual.errors.is_empty());
            assert_eq!(actual.groups, expected);
            let warm = run(photos, &database);
            assert_eq!(warm.groups, expected);
            assert_eq!(warm.bytes_read, 0);
        }
    }
    #[test]
    #[ignore]
    fn bench_duplicate_reads() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("catalog.db");
        let mut photos = Vec::new();
        for id in 0..128 {
            let path = directory.path().join(format!("{id:04}.raw"));
            let mut bytes = vec![0u8; 256 * 1024];
            bytes[0] = (id / 2) as u8;
            fs::write(&path, bytes).unwrap();
            photos.push(photo(id, path));
        }
        for id in 128..192 {
            let path = directory.path().join(format!("{id:04}.raw"));
            fs::write(&path, vec![0u8; id as usize]).unwrap();
            photos.push(photo(id, path));
        }
        let catalog = Catalog::open(&database).unwrap();
        catalog.upsert_photos(&photos).unwrap();
        let photos = catalog.photos().unwrap();
        let began = Instant::now();
        let cold = run(photos.clone(), &database);
        assert_eq!(cold.groups.len(), 64);
        eprintln!(
            "duplicates cold {:?}, bytes {}, groups {}",
            began.elapsed(),
            cold.bytes_read,
            cold.groups.len()
        );
        let began = Instant::now();
        let warm = run(photos, &database);
        eprintln!(
            "duplicates warm {:?}, bytes {}",
            began.elapsed(),
            warm.bytes_read
        );
    }
    #[test]
    fn full_verification_rejects_sample_collision_and_warm_cache_skips_source_reads() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("catalog.db");
        let _catalog = Catalog::open(&database).unwrap();
        let content = vec![23u8; 128 * 1024];
        let a = directory.path().join("a.raw");
        let b = directory.path().join("b.raw");
        let c = directory.path().join("c.raw");
        let unique = directory.path().join("unique.raw");
        fs::write(&a, &content).unwrap();
        fs::write(&b, &content).unwrap();
        let mut different = content.clone();
        different[30_000] = 42;
        fs::write(&c, different).unwrap();
        fs::write(&unique, b"different size").unwrap();
        let photos = vec![
            photo(3, c),
            photo(1, a.clone()),
            photo(4, unique),
            photo(2, b.clone()),
        ];
        let cold = run(photos.clone(), &database);
        assert_eq!(cold.groups, vec![vec![1, 2]]);
        assert_eq!(cold.candidates, 3);
        assert_eq!(cold.processed, 3);
        assert!(cold.bytes_read > 3 * content.len() as u64);
        let warm = run(photos.clone(), &database);
        assert_eq!(warm.groups, cold.groups);
        assert_eq!(warm.bytes_read, 0);
        assert_eq!(warm.cache_hits, 3);
        // Same-size source edits must invalidate a persisted full hash. Photo's
        // old indexed mtime is deliberately unchanged; use current filesystem stat.
        let mut changed = content.clone();
        changed[30_001] = 99;
        fs::write(&b, changed).unwrap();
        File::options()
            .write(true)
            .open(&b)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000))
            .unwrap();
        let changed = run(photos, &database);
        assert!(changed.groups.is_empty());
        assert!(changed.bytes_read > 0);
        assert_eq!(changed.cache_hits, 2);
        assert_eq!(fs::read(a).unwrap(), content);
    }
    #[test]
    fn paired_variants_require_both_files_to_match_and_trash_is_excluded() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("catalog.db");
        let _catalog = Catalog::open(&database).unwrap();
        let mut photos = Vec::new();
        for (id, companion) in [(1, b"variant1"), (2, b"variant2"), (3, b"variant1")] {
            let raw = directory.path().join(format!("{id}.nef"));
            let preview = directory.path().join(format!("{id}.heic"));
            fs::write(&raw, b"same raw").unwrap();
            fs::write(&preview, companion).unwrap();
            photos.push(Photo {
                id,
                path: raw,
                companion_path: Some(preview),
                ..Default::default()
            });
        }
        let standalone = directory.path().join("standalone.heic");
        fs::write(&standalone, b"variant1").unwrap();
        photos.push(photo(4, standalone));
        photos.push(Photo {
            id: 5,
            path: directory.path().join("missing-trashed.nef"),
            trashed: true,
            ..Default::default()
        });
        let state = run(photos, &database);
        assert_eq!(state.total, 4);
        assert_eq!(state.groups, vec![vec![1, 3]]);
        assert!(state.errors.is_empty());
    }
    #[test]
    fn cancellation_before_work_reads_nothing_and_error_history_is_bounded() {
        let mut state = DuplicateScanState::default();
        scan(
            vec![photo(1, PathBuf::from("missing.raw"))],
            Path::new("missing-catalog.db"),
            &AtomicBool::new(true),
            &mut state,
            |_| {},
        )
        .unwrap();
        assert_eq!(state.bytes_read, 0);
        assert!(state.errors.is_empty());
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("catalog.db");
        let _catalog = Catalog::open(&database).unwrap();
        let state = run(
            (0..70)
                .map(|id| photo(id, directory.path().join(format!("missing{id}.raw"))))
                .collect(),
            &database,
        );
        assert_eq!(state.errors.len(), 64);
        assert_eq!(state.errors_omitted, 6);
        assert!(state.groups.is_empty());
    }
    #[test]
    fn changed_source_cannot_reuse_a_prepared_fingerprint() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source.raw");
        fs::write(&path, b"before").unwrap();
        let source = Source::read(&path).unwrap();
        fs::write(&path, b"after longer").unwrap();
        assert!(
            sample(
                &source,
                &mut DuplicateScanState::default(),
                &AtomicBool::new(false)
            )
            .is_err()
        );
    }
    #[test]
    fn sql_cache_failure_fails_job_and_a_blocked_batch_never_grows_past_32() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("catalog.db");
        let catalog = Catalog::open(&database).unwrap();
        let mut cache = Cache::open(&database).unwrap();
        let writer = Connection::open(&database).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        for id in 0..31 {
            cache
                .put(Record {
                    path: PathBuf::from(format!("fake-{id}")),
                    fingerprint: "fixture".into(),
                    sample: "fixture".into(),
                    full: None,
                })
                .unwrap();
        }
        for id in 31..33 {
            assert!(
                cache
                    .put(Record {
                        path: PathBuf::from(format!("fake-{id}")),
                        fingerprint: "fixture".into(),
                        sample: "fixture".into(),
                        full: None
                    })
                    .is_err()
            );
            assert_eq!(cache.pending.len(), 32);
        }
        writer.execute_batch("ROLLBACK").unwrap();
        let a = directory.path().join("a.raw");
        let b = directory.path().join("b.raw");
        fs::write(&a, b"identical").unwrap();
        fs::write(&b, b"identical").unwrap();
        catalog.upsert_photos(&[photo(0, a), photo(0, b)]).unwrap();
        writer.execute_batch("DROP TABLE exact_hashes").unwrap();
        let job = DuplicateJob::start(91, catalog.photos().unwrap(), database).unwrap();
        let output = job.updates.clone();
        job.join().unwrap();
        let result = output.lock().unwrap().take().unwrap();
        assert_eq!(result.phase, ScanPhase::Failed);
        assert!(result.groups.is_empty());
        assert_eq!(result.bytes_read, 0);
        assert!(
            result
                .errors
                .iter()
                .any(|error| error.contains("Duplicate hash cache"))
        );
    }
    #[test]
    fn in_place_jpeg_to_raw_promotion_cannot_return_stale_duplicate_ids() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("catalog.db");
        let catalog = Catalog::open(&database).unwrap();
        let a = directory.path().join("a.jpg");
        let b = directory.path().join("b.jpg");
        let raw = directory.path().join("a.nef");
        fs::write(&a, b"identical JPEG bytes").unwrap();
        fs::write(&b, b"identical JPEG bytes").unwrap();
        fs::write(&raw, b"a distinct RAW asset").unwrap();
        catalog
            .upsert_photos(&[photo(0, a.clone()), photo(0, b)])
            .unwrap();
        let photos = catalog.photos().unwrap();
        let original_id = photos[0].id;
        let mut promoted = false;
        let mut state = DuplicateScanState::default();
        scan(
            photos,
            &database,
            &AtomicBool::new(false),
            &mut state,
            |state| {
                if state.stage == ScanStage::Verifying && !promoted {
                    catalog
                        .upsert_photos(&[Photo {
                            path: raw.clone(),
                            companion_path: Some(a.clone()),
                            ..Default::default()
                        }])
                        .unwrap();
                    promoted = true;
                }
            },
        )
        .unwrap();
        assert!(promoted);
        assert!(state.groups.is_empty());
        assert!(
            state
                .errors
                .iter()
                .any(|error| error.contains("changed catalog identity"))
        );
        assert_eq!(
            catalog
                .photos()
                .unwrap()
                .iter()
                .find(|photo| photo.path == raw)
                .unwrap()
                .id,
            original_id
        );
    }
    #[cfg(unix)]
    #[test]
    fn symlink_sources_are_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original.raw");
        fs::write(&original, b"read only").unwrap();
        let link = directory.path().join("linked.raw");
        std::os::unix::fs::symlink(original, &link).unwrap();
        assert!(Source::read(&link).is_err());
    }
}
