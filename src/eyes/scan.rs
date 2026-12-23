//! Background closed-eye analysis with a rebuildable, content-keyed cache.
//!
//! A few low-priority worker threads decode each photo's display preview
//! (paired JPEG or embedded RAW preview first) and analyze it. Reports are
//! stored by the BLAKE3 hash of the analyzed file, so a copied, moved or
//! re-imported file reuses its result, and a path + size/mtime fingerprint
//! skips even reading unchanged files on later runs. The cache lives in its
//! own SQLite file; deleting it only costs re-analysis. It never holds
//! decisions.
use super::{ANALYSIS_VERSION, EyeReport, Image};
use crate::{duplicates::ScanPhase, media::PreviewKind};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, UNIX_EPOCH},
};

const MAX_ERRORS: usize = 32;
const SOURCE_LIMIT: usize = 512 * 1024 * 1024;

/// One photo to analyze: its catalog id and the file previews come from.
#[derive(Clone, Debug)]
pub struct EyeTarget {
    pub id: i64,
    pub path: PathBuf,
}

/// Progress of one scan. `results` carries only reports finished since the
/// previous [`EyeJob::take_update`].
#[derive(Clone, Debug, Default)]
pub struct EyeScanState {
    pub id: u64,
    pub phase: ScanPhase,
    pub total: usize,
    pub processed: usize,
    pub cache_hits: usize,
    pub errors: Vec<String>,
    pub errors_omitted: usize,
    pub results: Vec<(i64, EyeReport)>,
    /// Wall time spent analyzing uncached photos, summed over workers.
    pub analysis_ms: u64,
    pub analyzed: usize,
}
impl EyeScanState {
    fn error(&mut self, error: impl std::fmt::Display) {
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(error.to_string());
        } else {
            self.errors_omitted += 1;
        }
    }
}

/// Content-keyed report cache (`eyes.sqlite3` in the cache directory).
pub struct EyeCache {
    connection: Mutex<Connection>,
}
impl EyeCache {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("Create {}", parent.display()))?;
        }
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_millis(2000))?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS eye_reports(
                 content_hash TEXT PRIMARY KEY,
                 version INTEGER NOT NULL,
                 report TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS eye_sources(
                 path TEXT PRIMARY KEY,
                 fingerprint TEXT NOT NULL,
                 content_hash TEXT NOT NULL);",
        )?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }
    fn connection(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.connection.lock().unwrap_or_else(|p| p.into_inner())
    }
    /// The current-version report of the content last seen at `path` with this fingerprint.
    fn unchanged(&self, path: &str, fingerprint: &str) -> Result<Option<EyeReport>> {
        let row: Option<String> = self
            .connection()
            .prepare_cached(
                "SELECT report FROM eye_sources JOIN eye_reports USING(content_hash)
                 WHERE path=?1 AND fingerprint=?2 AND version=?3",
            )?
            .query_row(params![path, fingerprint, ANALYSIS_VERSION], |row| {
                row.get(0)
            })
            .optional()?;
        // A malformed row is a cache miss, never an error.
        Ok(row.and_then(|json| serde_json::from_str(&json).ok()))
    }
    /// A current-version report for this content.
    pub fn report(&self, content_hash: &str) -> Result<Option<EyeReport>> {
        let row: Option<String> = self
            .connection()
            .prepare_cached("SELECT report FROM eye_reports WHERE content_hash=?1 AND version=?2")?
            .query_row(params![content_hash, ANALYSIS_VERSION], |row| row.get(0))
            .optional()?;
        // A malformed row is a cache miss, never an error.
        Ok(row.and_then(|json| serde_json::from_str(&json).ok()))
    }
    pub fn store_source(&self, path: &str, fingerprint: &str, content_hash: &str) -> Result<()> {
        self.connection()
            .prepare_cached(
                "INSERT INTO eye_sources(path,fingerprint,content_hash) VALUES(?1,?2,?3)
                 ON CONFLICT(path) DO UPDATE SET fingerprint=excluded.fingerprint,content_hash=excluded.content_hash",
            )?
            .execute(params![path, fingerprint, content_hash])?;
        Ok(())
    }
    pub fn store(&self, content_hash: &str, report: &EyeReport) -> Result<()> {
        self.connection()
            .prepare_cached(
                "INSERT INTO eye_reports(content_hash,version,report) VALUES(?1,?2,?3)
                 ON CONFLICT(content_hash) DO UPDATE SET version=excluded.version,report=excluded.report",
            )?
            .execute(params![content_hash, report.version, serde_json::to_string(report)?])?;
        Ok(())
    }
}

/// Identity of a file version without reading it: size, mtime and (on
/// Unix) device/inode/ctime, so an in-place rewrite is noticed.
fn fingerprint(metadata: &fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!(
            "v1:{}:{modified}:{}:{}:{}:{}",
            metadata.len(),
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec()
        )
    }
    #[cfg(not(unix))]
    {
        format!("v1:{}:{modified}", metadata.len())
    }
}

/// Analyzes one file, consulting and filling the cache. Returns the report
/// and whether it came from the cache.
pub fn analyze_file(
    path: &Path,
    cache: Option<&EyeCache>,
    cancelled: &AtomicBool,
) -> Result<Option<(EyeReport, bool)>> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("Inspect {}", path.display()))?;
    if !metadata.is_file() {
        bail!("Not a regular file: {}", path.display());
    }
    let key = path.to_string_lossy();
    let print = fingerprint(&metadata);
    if let Some(cache) = cache
        && let Some(report) = cache.unchanged(&key, &print)?
    {
        return Ok(Some((report, true)));
    }
    let bytes = crate::fsutil::read_bounded(path, SOURCE_LIMIT)?;
    let hash = blake3::hash(&bytes).to_hex().to_string();
    if let Some(cache) = cache
        && let Some(report) = cache.report(&hash)?
    {
        cache.store_source(&key, &print, &hash)?;
        return Ok(Some((report, true)));
    }
    if cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let preview = crate::media::decode_preview_from_bytes(&bytes, path, PreviewKind::Fit)
        .with_context(|| format!("Decode {}", path.display()))?;
    drop(bytes);
    if cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let report = super::analyze(&Image {
        width: preview.width as usize,
        height: preview.height as usize,
        rgba: &preview.rgba,
    })
    .with_context(|| format!("Analyze {}", path.display()))?;
    if let Some(cache) = cache {
        cache.store(&hash, &report)?;
        cache.store_source(&key, &print, &hash)?;
    }
    Ok(Some((report, false)))
}

/// Worker threads for a scan: half the cores, at most four, at least one.
pub fn default_threads() -> usize {
    thread::available_parallelism()
        .map_or(1, |n| n.get() / 2)
        .clamp(1, 4)
}

struct Shared {
    state: EyeScanState,
    changed: bool,
    queue: ScanQueue,
}

/// Keep the scan's original order as a fallback. Only the latest viewport
/// gets priority. A worker takes ownership before releasing the lock so a
/// jump, reversal or repeated row can never submit the same target twice.
struct ScanQueue {
    pending: Vec<Option<EyeTarget>>,
    positions: HashMap<i64, usize>,
    visible: Vec<usize>,
    next: usize,
}
impl ScanQueue {
    fn new(targets: Vec<EyeTarget>) -> Self {
        Self {
            positions: targets
                .iter()
                .enumerate()
                .map(|(i, target)| (target.id, i))
                .collect(),
            pending: targets.into_iter().map(Some).collect(),
            visible: Vec::new(),
            next: 0,
        }
    }

    fn prioritize(&mut self, ids: &[i64]) {
        self.visible.clear();
        self.visible.extend(
            ids.iter()
                .rev()
                .filter_map(|id| self.positions.get(id).copied()),
        );
    }

    fn take(&mut self) -> Option<EyeTarget> {
        while let Some(i) = self.visible.pop() {
            if let Some(target) = self.pending[i].take() {
                return Some(target);
            }
        }
        while let Some(slot) = self.pending.get_mut(self.next) {
            self.next += 1;
            if let Some(target) = slot.take() {
                return Some(target);
            }
        }
        None
    }
}

/// A running scan. Dropping it cancels and joins the workers.
pub struct EyeJob {
    cancelled: Arc<AtomicBool>,
    shared: Arc<Mutex<Shared>>,
    workers: Vec<JoinHandle<()>>,
}
impl EyeJob {
    /// Starts analyzing `targets` in order on `threads` low-priority workers.
    /// `cache` is optional so a broken cache file never blocks detection.
    pub fn start(
        id: u64,
        targets: Vec<EyeTarget>,
        cache: Option<PathBuf>,
        threads: usize,
    ) -> Result<Self> {
        // Models load lazily on the first worker, never on the caller's thread.
        let cancelled = Arc::new(AtomicBool::new(false));
        let total = targets.len();
        let shared = Arc::new(Mutex::new(Shared {
            state: EyeScanState {
                id,
                phase: if total == 0 {
                    ScanPhase::Completed
                } else {
                    ScanPhase::Running
                },
                total,
                ..Default::default()
            },
            changed: true,
            queue: ScanQueue::new(targets),
        }));
        let cache = match cache.map(|path| EyeCache::open(&path)).transpose() {
            Ok(cache) => cache.map(Arc::new),
            Err(error) => {
                let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                s.state.error(format!(
                    "Closed-eye cache unavailable, results not saved: {error:#}"
                ));
                None
            }
        };
        let running = Arc::new(AtomicUsize::new(threads.max(1).min(total.max(1))));
        let mut workers = Vec::new();
        for n in 0..running.load(Ordering::Acquire) {
            let running = running.clone();
            let (shared, cancelled, cache) = (shared.clone(), cancelled.clone(), cache.clone());
            let worker = thread::Builder::new()
                .name(format!("shadowroom-eyes-{n}"))
                .spawn(move || {
                    lower_priority();
                    loop {
                        if cancelled.load(Ordering::Acquire) {
                            break;
                        }
                        let target = shared
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .queue
                            .take();
                        let Some(target) = target else {
                            break;
                        };
                        let started = Instant::now();
                        let outcome =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                analyze_file(&target.path, cache.as_deref(), &cancelled)
                            }));
                        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                        match outcome {
                            Ok(Ok(Some((report, hit)))) => {
                                s.state.processed += 1;
                                if hit {
                                    s.state.cache_hits += 1;
                                } else {
                                    s.state.analyzed += 1;
                                    s.state.analysis_ms += started.elapsed().as_millis() as u64;
                                }
                                s.state.results.push((target.id, report));
                            }
                            Ok(Ok(None)) => {}
                            Ok(Err(error)) => {
                                s.state.processed += 1;
                                s.state.error(format!("{error:#}"));
                            }
                            Err(_) => {
                                s.state.processed += 1;
                                s.state.error(format!(
                                    "Closed-eye analysis panicked: {}",
                                    target.path.display()
                                ));
                            }
                        }
                        s.changed = true;
                    }
                    if running.fetch_sub(1, Ordering::AcqRel) == 1 {
                        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                        s.state.phase = if cancelled.load(Ordering::Acquire) {
                            ScanPhase::Cancelled
                        } else {
                            ScanPhase::Completed
                        };
                        s.changed = true;
                    }
                })
                .context("Start closed-eye worker")?;
            workers.push(worker);
        }
        Ok(Self {
            cancelled,
            shared,
            workers,
        })
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    /// Prefer pending photos on screen. On contention the UI can retry at
    /// the next progress update without waiting for a worker.
    pub fn prioritize(&self, visible: &[i64]) -> bool {
        let Ok(mut shared) = self.shared.try_lock() else {
            return false;
        };
        shared.queue.prioritize(visible);
        true
    }
    /// The latest state if anything changed, with new results drained.
    pub fn take_update(&self) -> Option<EyeScanState> {
        let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        if !s.changed {
            return None;
        }
        s.changed = false;
        let results = std::mem::take(&mut s.state.results);
        Some(EyeScanState {
            results,
            ..s.state.clone()
        })
    }
    pub fn is_finished(&self) -> bool {
        self.workers.iter().all(JoinHandle::is_finished)
    }
}
impl Drop for EyeJob {
    fn drop(&mut self) {
        self.cancel();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// Analysis is background work: let interactive decoding win the CPU.
fn lower_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: setpriority has no memory effects; on Linux `who = 0` with
    // PRIO_PROCESS names the calling thread, whose nice value is per thread.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Time per cached photo. Run with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = EyeCache::open(&dir.path().join("eyes.sqlite3")).unwrap();
        let report = EyeReport {
            version: ANALYSIS_VERSION,
            ..Default::default()
        };
        let rows: Vec<_> = (0..2000)
            .map(|i| {
                (
                    format!("/p/{i}.jpg"),
                    format!("v1:{i}"),
                    format!("{i:064x}"),
                )
            })
            .collect();
        for (path, print, hash) in &rows {
            cache.store(hash, &report).unwrap();
            cache.store_source(path, print, hash).unwrap();
        }
        for _ in 0..3 {
            let started = Instant::now();
            for (path, print, _) in &rows {
                let hash: String = cache
                    .connection()
                    .prepare_cached(
                        "SELECT content_hash FROM eye_sources WHERE path=?1 AND fingerprint=?2",
                    )
                    .unwrap()
                    .query_row(params![path, print], |row| row.get(0))
                    .unwrap();
                assert!(cache.report(&hash).unwrap().is_some());
            }
            let two_queries = started.elapsed();
            let started = Instant::now();
            for (path, print, _) in &rows {
                assert!(cache.unchanged(path, print).unwrap().is_some());
            }
            eprintln!("2000 hits: {two_queries:?} -> {:?}", started.elapsed());
        }
    }

    #[test]
    fn unchanged_needs_the_path_the_fingerprint_and_a_current_report() {
        let dir = tempfile::tempdir().unwrap();
        let cache = EyeCache::open(&dir.path().join("eyes.sqlite3")).unwrap();
        let mut report = EyeReport {
            version: ANALYSIS_VERSION,
            width: 7,
            ..Default::default()
        };
        cache.store("hash", &report).unwrap();
        cache.store_source("a", "v1", "hash").unwrap();
        assert_eq!(cache.unchanged("a", "v1").unwrap(), Some(report.clone()));
        assert_eq!(cache.report("hash").unwrap(), Some(report.clone()));
        assert_eq!(cache.unchanged("a", "v2").unwrap(), None);
        assert_eq!(cache.unchanged("b", "v1").unwrap(), None);
        cache.store_source("b", "v1", "other").unwrap();
        assert_eq!(cache.unchanged("b", "v1").unwrap(), None);
        report.version += 1;
        cache.store("hash", &report).unwrap();
        assert_eq!(cache.unchanged("a", "v1").unwrap(), None);
        cache
            .connection()
            .execute(
                "UPDATE eye_reports SET version=?1, report='{'",
                [ANALYSIS_VERSION],
            )
            .unwrap();
        assert_eq!(cache.unchanged("a", "v1").unwrap(), None);
    }

    #[test]
    fn scrolling_prioritizes_new_rows_then_finishes_every_original_target_once() {
        let mut queue = ScanQueue::new(
            (1..=9)
                .map(|id| EyeTarget {
                    id,
                    path: format!("{id}.jpg").into(),
                })
                .collect(),
        );
        assert_eq!(queue.take().unwrap().id, 1);
        queue.prioritize(&[7, 8, 9]);
        assert_eq!(queue.take().unwrap().id, 7);
        // Reverse, include an unknown id, a repeat and an in-flight target.
        queue.prioritize(&[42, 7, 6, 6, 5]);
        assert_eq!(queue.take().unwrap().id, 6);
        assert_eq!(queue.take().unwrap().id, 5);
        let rest: Vec<_> = std::iter::from_fn(|| queue.take().map(|t| t.id)).collect();
        assert_eq!(rest, [2, 3, 4, 8, 9]);
        queue.prioritize(&[1, 9]);
        assert!(queue.take().is_none());
    }
}
