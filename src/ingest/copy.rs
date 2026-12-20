use super::{
    store::{CommittedIds, FileRecord, ImportRecord},
    *,
};
use crate::catalog::verify_file;
use anyhow::{bail, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    time::Instant,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FsCapacity {
    pub filesystem: String,
    pub available: u64,
}
pub trait FsStats: Send + Sync {
    fn capacity(&self, path: &Path) -> Result<FsCapacity>;
}
pub struct NativeFsStats;
impl FsStats for NativeFsStats {
    fn capacity(&self, path: &Path) -> Result<FsCapacity> {
        let ancestor = existing_ancestor(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
            let name = std::ffi::CString::new(ancestor.as_os_str().as_bytes())?;
            let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
            // SAFETY: CString is terminated and statvfs writes its initialized result.
            if unsafe { libc::statvfs(name.as_ptr(), stats.as_mut_ptr()) } != 0 {
                return Err(std::io::Error::last_os_error()).context("Read destination free space");
            }
            let stats = unsafe { stats.assume_init() };
            Ok(FsCapacity {
                filesystem: fs::metadata(ancestor)?.dev().to_string(),
                available: (stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = ancestor;
            bail!("Free-space checks are unsupported on this platform")
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpaceProjection {
    pub root: PathBuf,
    pub filesystem: String,
    pub required: u64,
    pub filesystem_required: u64,
    pub available: u64,
    pub remaining: u64,
    pub sufficient: bool,
    /// This row is the videos' own folder (listed after the library and
    /// backups, and only when videos go to an absolute folder of their own).
    #[serde(default)]
    pub videos: bool,
}
pub fn space(plan: &IngestPlan, stats: &dyn FsStats) -> Result<Vec<SpaceProjection>> {
    // Videos in a folder of their own need their bytes there instead of in
    // the library; every backup still receives everything.
    let video_folder = plan.video_folder().filter(|_| plan.videos > 0);
    let video_bytes = video_folder.as_ref().map_or(0, |_| plan.video_bytes());
    let roots = std::iter::once((&plan.options.library_root, plan.bytes - video_bytes, false))
        .chain(
            plan.options
                .backup_roots
                .iter()
                .map(|r| (r, plan.bytes, false)),
        )
        .chain(video_folder.iter().map(|r| (r, video_bytes, true)));
    let mut projections = Vec::new();
    let mut totals = HashMap::<String, u64>::new();
    for (root, required, videos) in roots {
        let capacity = stats.capacity(root)?;
        let total = totals.entry(capacity.filesystem.clone()).or_default();
        *total = total
            .checked_add(required)
            .context("Space calculation overflow")?;
        projections.push(SpaceProjection {
            root: root.clone(),
            filesystem: capacity.filesystem,
            required,
            filesystem_required: 0,
            available: capacity.available,
            remaining: 0,
            sufficient: false,
            videos,
        });
    }
    for item in &mut projections {
        item.filesystem_required = totals[&item.filesystem];
        // Reserve a small manifest/SQLite margin as well as the media bytes.
        let needed = item.filesystem_required.saturating_add(1024 * 1024);
        item.remaining = item.available.saturating_sub(needed);
        item.sufficient = item.available >= needed;
    }
    Ok(projections)
}
pub fn preflight(plan: &IngestPlan, stats: &dyn FsStats) -> Result<Vec<SpaceProjection>> {
    let roots = validate_roots(plan)?;
    video_roots(plan, &roots)?;
    let space = space(plan, stats)?;
    for item in &space {
        ensure!(
            item.sufficient,
            "Insufficient free space at {}: need {} bytes on filesystem {}, available {}",
            item.root.display(),
            item.filesystem_required.saturating_add(1024 * 1024),
            item.filesystem,
            item.available
        );
    }
    Ok(space)
}
fn existing_ancestor(path: &Path) -> Result<&Path> {
    let mut ancestor = path;
    while !ancestor.try_exists()? {
        ancestor = ancestor
            .parent()
            .context("Destination has no existing parent")?;
    }
    Ok(ancestor)
}
fn resolve_future(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Destination must be absolute");
    ensure!(
        !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)),
        "Destination cannot contain .."
    );
    let ancestor = existing_ancestor(path)?;
    Ok(ancestor.canonicalize()?.join(path.strip_prefix(ancestor)?))
}
fn validate_roots(plan: &IngestPlan) -> Result<Vec<PathBuf>> {
    let sources = plan
        .sources()
        .map(|root| {
            let resolved = root.canonicalize()?;
            ensure!(
                resolved == *root && resolved.is_dir(),
                "Import source folder changed since scanning"
            );
            Ok(resolved)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut roots = Vec::new();
    for root in std::iter::once(&plan.options.library_root).chain(plan.options.backup_roots.iter())
    {
        let resolved = resolve_future(root)?;
        ensure!(
            sources
                .iter()
                .all(|source| !resolved.starts_with(source) && !source.starts_with(&resolved)),
            "Import destination and source must be separate directory trees"
        );
        ensure!(
            !roots
                .iter()
                .any(|previous: &PathBuf| resolved.starts_with(previous)
                    || previous.starts_with(&resolved)),
            "Primary and backup destinations must be separate directory trees"
        );
        roots.push(resolved);
    }
    // Keep the single-folder check cheap. For multi-folder imports, bound
    // each membership check by path depth instead of the number of roots.
    let selected =
        (sources.len() > 1).then(|| sources.iter().map(PathBuf::as_path).collect::<HashSet<_>>());
    for group in &plan.groups {
        for file in &group.files {
            ensure!(
                file.relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                    && !file.relative.as_os_str().is_empty(),
                "Invalid planned relative filename"
            );
            let inside = match &selected {
                Some(roots) => file.source.path.ancestors().any(|p| roots.contains(p)),
                None => file.source.path.starts_with(&sources[0]),
            };
            ensure!(inside, "Source outside scan root");
        }
    }
    Ok(roots)
}
/// Where a separate video folder's groups are written: that folder, then the
/// same backups as photos (so every video still gets its verified copies).
/// None when videos go with the photos or none are planned.
fn video_roots(plan: &IngestPlan, roots: &[PathBuf]) -> Result<Option<Vec<PathBuf>>> {
    let Some(folder) = plan.video_folder().filter(|_| plan.videos > 0) else {
        return Ok(None);
    };
    let resolved = resolve_future(&folder)?;
    ensure!(
        plan.sources()
            .all(|source| !resolved.starts_with(source) && !source.starts_with(&resolved)),
        "Video folder and import source must be separate directory trees"
    );
    ensure!(
        !roots[1..]
            .iter()
            .any(|backup| resolved.starts_with(backup) || backup.starts_with(&resolved)),
        "Video folder and backup destinations must be separate directory trees"
    );
    Ok(Some(
        std::iter::once(resolved)
            .chain(roots[1..].iter().cloned())
            .collect(),
    ))
}
fn safe_parent(root: &Path, relative: &Path) -> Result<PathBuf> {
    let directory = root.join(relative.parent().unwrap_or(Path::new("")));
    // Do not follow a pre-existing symlink beneath an approved destination root.
    let mut current = root.to_path_buf();
    for part in relative.parent().unwrap_or(Path::new("")).components() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => ensure!(
                metadata.is_dir() && !metadata.file_type().is_symlink(),
                "Destination folder is not a regular directory: {}",
                current.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
                File::open(current.parent().context("Destination parent")?)?.sync_all()?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    ensure!(
        directory.canonicalize()?.starts_with(root.canonicalize()?),
        "Destination folder escaped its root"
    );
    Ok(directory)
}

/// Injectable writer used to exercise corruption, disk-full and interruption paths.
/// The production writer performs one bounded write per destination per chunk.
pub trait CopyHooks: Send + Sync {
    fn write_chunk(&self, _path: &Path, output: &mut File, bytes: &[u8]) -> Result<()> {
        output.write_all(bytes)?;
        Ok(())
    }
    /// Called only after the group transaction committed, before staging cleanup.
    fn before_committed_cleanup(&self, _path: &Path) -> Result<()> {
        Ok(())
    }
    /// Called after exclusive manifest creation/sync, before reread verification.
    fn before_manifest_verify(&self, _path: &Path) -> Result<()> {
        Ok(())
    }
    /// Called on the import dispatcher before it scans `path` (fault
    /// injection: a slow card keeps the dispatcher busy).
    fn before_scan(&self, _path: &Path) {}
    /// The volume holding `path` (`uuid:…` or `label:…`).
    fn volume_identity(&self, path: &Path) -> String {
        super::volume_identity(path)
    }
    /// Mount roots of removable drives currently carrying `volume`, so a card
    /// that comes back at another mount point is still recognised.
    fn volume_mounts(&self, volume: &str) -> Vec<PathBuf> {
        crate::indexer::discover_drives()
            .into_iter()
            .filter(|drive| drive.removable && drive.volume == volume)
            .map(|drive| drive.path)
            .collect()
    }
}
pub struct DefaultHooks;
impl CopyHooks for DefaultHooks {}

#[derive(Clone)]
struct OwnedPath {
    path: PathBuf,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}
impl OwnedPath {
    fn from_metadata(path: PathBuf, metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                path,
                dev: metadata.dev(),
                ino: metadata.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            Self { path }
        }
    }
    fn verify_identity(&self) -> Result<()> {
        let metadata = fs::symlink_metadata(&self.path)?;
        ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "Owned artifact is not a regular file: {}",
            self.path.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                metadata.dev() == self.dev && metadata.ino() == self.ino,
                "Owned artifact was replaced: {}",
                self.path.display()
            );
        }
        Ok(())
    }
    fn remove(&self) -> Result<()> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                metadata.dev() == self.dev && metadata.ino() == self.ino,
                "Cleanup refused replaced path: {}",
                self.path.display()
            );
        }
        #[cfg(not(unix))]
        let _ = metadata;
        fs::remove_file(&self.path)?;
        File::open(self.path.parent().context("Cleanup directory")?)?.sync_all()?;
        Ok(())
    }
}
#[derive(Default)]
struct Rollback {
    paths: Vec<OwnedPath>,
    committed: bool,
}
impl Rollback {
    fn cleanup(&mut self) -> Result<()> {
        let mut errors = Vec::new();
        for path in self.paths.iter().rev() {
            if let Err(error) = path.remove() {
                errors.push(format!("{error:#}"));
            }
        }
        self.paths.clear();
        ensure!(
            errors.is_empty(),
            "Group cleanup failed: {}",
            errors.join("; ")
        );
        Ok(())
    }
}
impl Drop for Rollback {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.cleanup();
        }
    }
}
struct Staged {
    temps: Vec<PathBuf>,
    verified: Vec<FileStamp>,
    /// Open staging outputs, written and verified but not yet synced: the
    /// commit batch syncs them together before its catalog transaction.
    outputs: Vec<File>,
    size: u64,
    hash: blake3::Hash,
    source_metadata: fs::Metadata,
}

fn checked_source(source: &SourceFile) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(&source.path)?;
    ensure!(
        metadata.is_file()
            && metadata.len() == source.size
            && modified_ns(&metadata) == source.mtime_ns
            && source.path.canonicalize()? == source.path,
        "Source changed since scan: {}",
        source.path.display()
    );
    Ok(metadata)
}

/// A catalog timestamp is rounded to milliseconds. Keep the verified file's
/// stronger, transient identity until the copy worker hands off the stills.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}
impl FileStamp {
    fn new(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        }
    }
    fn matches(&self, metadata: &fs::Metadata) -> bool {
        metadata.is_file() && *self == Self::new(metadata)
    }
    fn matches_path(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|metadata| self.matches(&metadata))
    }
}
fn same_source(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    FileStamp::new(before).matches(after)
}

const COPY_CHUNK_BYTES: u64 = 1024 * 1024;

fn read_chunks(
    input: &mut File,
    before: &fs::Metadata,
    control: &Control,
    mut write: impl FnMut(Vec<u8>) -> Result<()>,
    mut update: impl FnMut(u64, Phase),
) -> Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    let mut remaining = before.len();
    while remaining > 0 {
        control.checkpoint()?;
        let mut bytes = vec![0; remaining.saturating_add(1).min(COPY_CHUNK_BYTES) as usize];
        let read = input.read(&mut bytes)?;
        ensure!(read != 0, "Source changed while copying");
        ensure!(read as u64 <= remaining, "Source grew while copying");
        bytes.truncate(read);
        hasher.update(&bytes);
        remaining -= read as u64;
        write(bytes)?;
        update(read as u64, Phase::Copying);
    }
    // Also probe empty files and exact chunk boundaries for growth.
    control.checkpoint()?;
    ensure!(input.read(&mut [0])? == 0, "Source changed while copying");
    let after = input.metadata()?;
    ensure!(
        before.len() == after.len() && before.modified()? == after.modified()?,
        "Source changed while copying"
    );
    Ok(hasher.finalize())
}

// Use the copier itself for the primary. Only backups need a worker.
// Preserve the same panic handling on either thread and always join all
// workers before a failed group can remove its staging files.
fn on_destinations<T: Send>(
    mut destinations: impl ExactSizeIterator<Item = T>,
    task: impl Fn(T) -> Result<()> + Sync,
    panic_message: &'static str,
) -> Result<()> {
    let primary = destinations.next().context("Missing import destination")?;
    let panicked = |_| Err(anyhow::anyhow!(panic_message));
    let run_primary = || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(primary)))
            .unwrap_or_else(panicked)
    };
    if destinations.len() == 0 {
        return run_primary();
    }
    std::thread::scope(|scope| {
        let task = &task;
        let backups: Vec<_> = destinations
            .map(|item| scope.spawn(move || task(item)))
            .collect();
        let mut result = run_primary();
        for backup in backups {
            result = result.and(backup.join().unwrap_or_else(panicked));
        }
        result
    })
}

fn stage(
    file: &PlannedFile,
    roots: &[PathBuf],
    job: &str,
    index: usize,
    rollback: &mut Rollback,
    control: &Control,
    hooks: &dyn CopyHooks,
    mut update: impl FnMut(u64, Phase),
) -> Result<Staged> {
    control.checkpoint()?;
    let scanned = checked_source(&file.source)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Reject a symlink swap; NONBLOCK also avoids hanging on a substituted FIFO.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut input = options
        .open(&file.source.path)
        .with_context(|| format!("Read {}", file.source.path.display()))?;
    let before = input.metadata()?;
    ensure!(
        same_source(&scanned, &before),
        "Source changed since scan: {}",
        file.source.path.display()
    );
    let mut outputs = Vec::with_capacity(roots.len());
    let mut temps = Vec::with_capacity(roots.len());
    let name = file
        .relative
        .file_name()
        .context("Destination filename")?
        .to_string_lossy();
    for (n, root) in roots.iter().enumerate() {
        let directory = safe_parent(root, &file.relative)?;
        let temp = directory.join(format!(".{name}.shadowroom-part-{job}-{index}-{n}"));
        let output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .with_context(|| format!("Create ingest staging file {}", temp.display()))?;
        rollback
            .paths
            .push(OwnedPath::from_metadata(temp.clone(), &output.metadata()?));
        outputs.push(output);
        temps.push(temp);
    }
    let size = before.len();
    let times = fs::FileTimes::new().set_modified(source_time(&file.source));
    let hash = if size <= COPY_CHUNK_BYTES {
        // There is no next chunk to read while the destinations write.
        let hash = read_chunks(
            &mut input,
            &before,
            control,
            |bytes| {
                on_destinations(
                    outputs.iter_mut().zip(&temps),
                    |(output, path)| {
                        control.checkpoint()?;
                        hooks.write_chunk(path, output, &bytes)
                    },
                    "Ingest writer panicked",
                )
            },
            &mut update,
        )?;
        for output in &outputs {
            output.set_times(times)?;
        }
        hash
    } else {
        // Keep large transfers pipelined and independent disks writing in parallel.
        std::thread::scope(|scope| -> Result<blake3::Hash> {
            let mut senders = Vec::with_capacity(outputs.len());
            let mut writers = Vec::with_capacity(outputs.len());
            for (output, path) in outputs.iter_mut().zip(&temps) {
                let (tx, rx) = crossbeam_channel::bounded::<Arc<Vec<u8>>>(4);
                senders.push(tx);
                writers.push(scope.spawn(move || -> Result<()> {
                    while let Ok(bytes) = rx.recv() {
                        control.checkpoint()?;
                        hooks.write_chunk(path, output, &bytes)?;
                    }
                    output.set_times(times)?;
                    Ok(())
                }));
            }
            let read_result = read_chunks(
                &mut input,
                &before,
                control,
                |bytes| {
                    let bytes = Arc::new(bytes);
                    for sender in &senders {
                        let mut pending = bytes.clone();
                        loop {
                            control.checkpoint()?;
                            match sender.send_timeout(pending, Duration::from_millis(50)) {
                                Ok(()) => break,
                                Err(crossbeam_channel::SendTimeoutError::Timeout(bytes)) => {
                                    pending = bytes
                                }
                                Err(_) => bail!("Destination writer failed"),
                            }
                        }
                    }
                    Ok(())
                },
                &mut update,
            );
            drop(senders);
            // Join every writer before cleanup, even on read or write failure.
            let mut writer_result = Ok(());
            for writer in writers {
                if let Err(error) = writer
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Ingest writer panicked")))
                {
                    writer_result = Err(error);
                }
            }
            writer_result?;
            read_result
        })?
    };
    // Writers can outlive the reader. Recheck the path after joining them, so a
    // source replaced or edited by then cannot be committed as the scanned file.
    ensure!(
        same_source(&before, &checked_source(&file.source)?),
        "Source changed while copying: {}",
        file.source.path.display()
    );
    update(0, Phase::Verifying);
    // A later member or a collision check can take time. Keep the identity of
    // the original output across verification and up to publication.
    let verified = outputs
        .iter()
        .map(|output| output.metadata().map(|m| FileStamp::new(&m)))
        .collect::<std::io::Result<Vec<_>>>()?;
    on_destinations(
        temps.iter(),
        |temp| verify_interruptible(temp, size, &hash, control).map(drop),
        "Ingest verifier panicked",
    )?;
    Ok(Staged {
        outputs,
        temps,
        verified,
        size,
        hash,
        source_metadata: before,
    })
}

/// Retain the verified handle for callers that need its exact metadata.
pub(super) fn verify_interruptible(
    path: &Path,
    size: u64,
    expected: &blake3::Hash,
    control: &Control,
) -> Result<File> {
    let mut file = crate::fsutil::open_regular(path)?.take(size.saturating_add(1));
    let mut hash = blake3::Hasher::new();
    let mut total = 0u64;
    let mut buffer = vec![0; size.saturating_add(1).min(COPY_CHUNK_BYTES) as usize];
    loop {
        control.checkpoint()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hash.update(&buffer[..n]);
    }
    ensure!(
        total == size && &hash.finalize() == expected,
        "Ingest verification failed: {}",
        path.display()
    );
    Ok(file.into_inner())
}

#[cfg(test)]
mod staging_tests {
    use super::*;

    fn fixture(bytes: &[u8]) -> (tempfile::TempDir, PlannedFile, [PathBuf; 2]) {
        let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let path = dir.path().join("source.mov");
        fs::write(&path, bytes).unwrap();
        let file = PlannedFile {
            source: SourceFile {
                mtime_ns: modified_ns(&fs::metadata(&path).unwrap()),
                size: bytes.len() as u64,
                path,
            },
            relative: "A.mov".into(),
        };
        let roots = ["primary", "backup"].map(|name| {
            let root = dir.path().join(name);
            fs::create_dir(&root).unwrap();
            root
        });
        (dir, file, roots)
    }

    #[test]
    fn empty_and_chunk_boundary_files_preserve_bytes_hash_times_and_progress() {
        for size in [0, COPY_CHUNK_BYTES, COPY_CHUNK_BYTES + 1] {
            let mut bytes = vec![7; size as usize];
            if let Some(last) = bytes.last_mut() {
                *last = 42;
            }
            let (_dir, file, roots) = fixture(&bytes);
            let mut rollback = Rollback::default();
            let mut progress = Vec::new();
            let staged = stage(
                &file,
                &roots,
                "boundary",
                0,
                &mut rollback,
                &Control::default(),
                &DefaultHooks,
                |n, phase| progress.push((n, phase)),
            )
            .unwrap();
            assert_eq!(progress.pop(), Some((0, Phase::Verifying)));
            assert!(progress.iter().all(|&(n, phase)| {
                phase == Phase::Copying && (1..=COPY_CHUNK_BYTES).contains(&n)
            }));
            assert_eq!(progress.iter().map(|(n, _)| n).sum::<u64>(), size);
            assert_eq!(staged.size, size);
            assert_eq!(staged.hash, blake3::hash(&bytes));
            assert_eq!(staged.temps.len(), roots.len());
            for path in &staged.temps {
                assert_eq!(fs::read(path).unwrap(), bytes);
                assert_eq!(
                    modified_ns(&fs::metadata(path).unwrap()),
                    file.source.mtime_ns
                );
            }
        }
    }

    #[test]
    fn single_destination_rereads_staging_and_observes_cancellation_at_verification() {
        for cancel in [false, true] {
            let (_dir, file, roots) = fixture(b"original");
            let control = Control::default();
            let error = stage(
                &file,
                &roots[..1],
                "interrupt",
                0,
                &mut Rollback::default(),
                &control,
                &DefaultHooks,
                |_, phase| {
                    if phase == Phase::Verifying {
                        if cancel {
                            control.cancel();
                        } else {
                            let temp = fs::read_dir(&roots[0]).unwrap().next().unwrap().unwrap();
                            fs::write(temp.path(), b"modified").unwrap();
                        }
                    }
                },
            )
            .err()
            .expect("interrupted or corrupted copy accepted");
            let expected = if cancel {
                "cancelled"
            } else {
                "verification failed"
            };
            assert!(error.to_string().contains(expected), "{error:#}");
            assert_eq!(fs::read_dir(&roots[0]).unwrap().count(), 0);
        }
    }

    #[test]
    fn writer_panics_are_group_errors_and_leave_no_staged_outputs() {
        struct BrokenWriter;
        impl CopyHooks for BrokenWriter {
            fn write_chunk(&self, _: &Path, _: &mut File, _: &[u8]) -> Result<()> {
                panic!("injected writer panic");
            }
        }
        let (_dir, file, roots) = fixture(b"photo");
        let error = stage(
            &file,
            &roots,
            "panic",
            0,
            &mut Rollback::default(),
            &Control::default(),
            &BrokenWriter,
            |_, _| {},
        )
        .err()
        .expect("writer panic ignored");
        assert_eq!(error.to_string(), "Ingest writer panicked");
        for root in &roots {
            assert_eq!(fs::read_dir(root).unwrap().count(), 0);
        }
    }
}

/// Atomic publication with a kernel-enforced no-replace operation. Unlike plain
/// rename, this works on library/backup filesystems without hard-link support.
/// Returns true if the portable fallback left a staging link to remove.
fn publish_noreplace(source: &Path, target: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let source_c = std::ffi::CString::new(source.as_os_str().as_bytes())?;
        let target_c = std::ffi::CString::new(target.as_os_str().as_bytes())?;
        #[cfg(target_os = "linux")]
        {
            // Call the kernel directly: glibc's renameat2 wrapper requires 2.28,
            // while the syscall works on older libc builds and Linux >= 3.15.
            // SAFETY: both paths are live, nul-terminated strings; flags prohibit replacement.
            if unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    libc::AT_FDCWD,
                    source_c.as_ptr(),
                    libc::AT_FDCWD,
                    target_c.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            } == 0
            {
                return Ok(false);
            }
            let error = std::io::Error::last_os_error();
            if !matches!(
                error.raw_os_error(),
                Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
            ) {
                return Err(error);
            }
        }
        #[cfg(target_os = "macos")]
        {
            // SAFETY: valid C paths, RENAME_EXCL prevents replacing any existing entry.
            if unsafe { libc::renamex_np(source_c.as_ptr(), target_c.as_ptr(), libc::RENAME_EXCL) }
                == 0
            {
                return Ok(false);
            }
            let error = std::io::Error::last_os_error();
            if !matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) {
                return Err(error);
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (source_c, target_c);
        }
    }
    // Portable no-replace fallback. The caller owns and removes the staging link.
    fs::hard_link(source, target).map(|()| true)
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn no_replace_publication_preserves_existing_files_and_symlinks() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("staged-photo");
        let target = directory.path().join("existing-photo");
        fs::write(&source, b"imported photo").unwrap();
        fs::write(&target, b"existing photo").unwrap();
        assert_eq!(
            publish_noreplace(&source, &target).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&source).unwrap(), b"imported photo");
        assert_eq!(fs::read(&target).unwrap(), b"existing photo");
        #[cfg(unix)]
        {
            let link = directory.path().join("existing-link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(
                publish_noreplace(&source, &link).unwrap_err().kind(),
                std::io::ErrorKind::AlreadyExists
            );
            assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
            assert_eq!(fs::read(&target).unwrap(), b"existing photo");
        }
        let fresh = directory.path().join("fresh-photo");
        publish_noreplace(&source, &fresh).unwrap();
        assert_eq!(fs::read(&fresh).unwrap(), b"imported photo");
    }
}

struct CommittedGroup {
    record: ImportRecord,
    ids: CommittedIds,
    verified: Vec<FileStamp>,
    group: PlannedGroup,
    creates_files: bool,
    cleanup_errors: Vec<String>,
}

/// A group whose every member is staged, verified and published at every
/// destination, waiting for its commit batch. Dropping it uncommitted removes
/// the entries it created, exactly like a failed group.
struct PendingGroup {
    record: ImportRecord,
    group: PlannedGroup,
    creates_files: bool,
    rollback: Rollback,
    outputs: Vec<File>,
    temps: Vec<PathBuf>,
    directories: Vec<PathBuf>,
    source_metadata: Vec<fs::Metadata>,
    /// File order, library first followed by each backup for that member.
    verified: Vec<FileStamp>,
}

/// Commit batches amortize durability barriers over many small groups without
/// widening the window in which verified, published files lack a history row.
const BATCH_GROUPS: usize = 64;
const BATCH_FILES: usize = 256;
const BATCH_AGE: Duration = Duration::from_millis(500);

/// Same identity, regular file and expected size: a published name that is the
/// staged inode verified above. Rename and link change no file contents.
fn published_identity(
    target: &Path,
    staged: &OwnedPath,
    verified: FileStamp,
) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(target)?;
    ensure!(
        metadata.is_file()
            && metadata.len() == verified.size
            && metadata.modified().ok() == verified.modified,
        "Published import is not the verified file: {}",
        target.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            metadata.dev() == staged.dev && metadata.ino() == staged.ino,
            "Published import is not the verified file: {}",
            target.display()
        );
    }
    #[cfg(not(unix))]
    let _ = staged;
    Ok(metadata)
}

fn group_copy(
    group: &PlannedGroup,
    options: &IngestOptions,
    roots: &[PathBuf],
    job: &str,
    control: &Control,
    hooks: &dyn CopyHooks,
    mut update: impl FnMut(u64, Phase),
) -> Result<Option<PendingGroup>> {
    let mut rollback = Rollback::default();
    let mut pending = group.clone();
    let outcome = (|| -> Result<Option<(ImportRecord, Vec<Staged>, Vec<PathBuf>)>> {
        let mut staged = Vec::with_capacity(group.files.len());
        for (n, file) in group.files.iter().enumerate() {
            staged.push(stage(
                file,
                roots,
                job,
                n,
                &mut rollback,
                control,
                hooks,
                &mut update,
            )?);
        }
        let mut files = std::borrow::Cow::Borrowed(group.files.as_slice());
        let mut suffix = 0;
        loop {
            control.checkpoint()?;
            let mut collision = false;
            'candidate: for (file, staged) in files.iter().zip(&staged) {
                for root in roots {
                    let target = root.join(&file.relative);
                    match fs::symlink_metadata(&target) {
                        Ok(metadata) => {
                            if !metadata.is_file()
                                || metadata.file_type().is_symlink()
                                || metadata.len() != staged.size
                                || verify_interruptible(&target, staged.size, &staged.hash, control)
                                    .is_err()
                            {
                                // The entire group shares one suffix. No other member
                                // can make this candidate usable.
                                control.checkpoint()?;
                                collision = true;
                                break 'candidate;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            if !collision {
                break;
            }
            if options.collision == "skip" {
                return Ok(None);
            }
            suffix += 1;
            ensure!(suffix <= 100_000, "Too many ingest name collisions");
            files = std::borrow::Cow::Owned(suffixed(&group.files, &group.group, suffix));
        }
        let mut records = Vec::with_capacity(files.len());
        let mut directories = Vec::new();
        for (file, staged) in files.iter().zip(&mut staged) {
            let mut destinations = Vec::with_capacity(roots.len());
            let mut existed = Vec::with_capacity(roots.len());
            for ((root, temp), verified) in
                roots.iter().zip(&staged.temps).zip(&mut staged.verified)
            {
                control.checkpoint()?;
                let target = root.join(&file.relative);
                ensure!(
                    verified.matches_path(temp),
                    "Staged file changed before publication: {}",
                    temp.display()
                );
                let (existing, metadata) = match publish_noreplace(temp, &target) {
                    Ok(linked) => {
                        // The verified staging inode now carries the final name.
                        let owner = rollback
                            .paths
                            .iter()
                            .position(|owned| owned.path == *temp)
                            .context("Missing staging ownership record")?;
                        // Keep the original identity for cleanup, including if the
                        // final name is replaced before the identity check.
                        rollback.paths.push(OwnedPath {
                            path: target.clone(),
                            #[cfg(unix)]
                            dev: rollback.paths[owner].dev,
                            #[cfg(unix)]
                            ino: rollback.paths[owner].ino,
                        });
                        if linked {
                            // Unlinking our extra name changes ctime. Finish it
                            // before recording the final identity for commit.
                            rollback.paths[owner].remove()?;
                        }
                        (
                            false,
                            published_identity(&target, &rollback.paths[owner], *verified)?,
                        )
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        // An existing file may have appeared or changed since
                        // the collision check. Verify it again in full.
                        let metadata = fs::symlink_metadata(&target)?;
                        ensure!(
                            metadata.is_file()
                                && !metadata.is_symlink()
                                && metadata.len() == staged.size,
                            "Collision appeared while publishing import"
                        );
                        let verified =
                            verify_interruptible(&target, staged.size, &staged.hash, control)
                                .context("Destination changed while publishing group")?;
                        ensure!(
                            same_source(&metadata, &verified.metadata()?),
                            "Destination changed while publishing group"
                        );
                        (true, metadata)
                    }
                    Err(error) => {
                        return Err(error).context("Publish ingest file without replacement");
                    }
                };
                *verified = FileStamp::new(&metadata);
                // Only the catalog photo describes the verified library files.
                // A reused file can have a different timestamp, and a new
                // destination can round it. Keep the source receipt unchanged.
                if destinations.is_empty() && group.group.kind == "photo" {
                    let modified = metadata
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_millis() as i64);
                    let photo = &mut pending.group.photo;
                    if file.source.path == group.group.primary.path {
                        photo.modified_at = modified;
                        photo.size_bytes = staged.size;
                    } else if group
                        .group
                        .companion
                        .as_ref()
                        .is_some_and(|c| c.path == file.source.path)
                    {
                        photo.companion_modified_at = modified;
                        photo.companion_size_bytes = staged.size;
                    }
                }
                let directory = target.parent().context("Destination parent")?.to_path_buf();
                if !directories.contains(&directory) {
                    directories.push(directory);
                }
                destinations.push(target);
                existed.push(existing);
            }
            records.push(FileRecord {
                source: file.source.path.clone(),
                relative: file.relative.clone(),
                size: staged.size,
                mtime_ns: file.source.mtime_ns,
                blake3: staged.hash.to_hex().to_string(),
                destinations,
                existed,
            });
        }
        let mut record = ImportRecord::marked(&group.group);
        record.marked = false;
        record.job_id = job.into();
        record.imported_at = chrono::Utc::now().timestamp_millis();
        record.content_hash = records.first().map(|f| f.blake3.clone());
        record.destinations = records
            .iter()
            .filter_map(|f| f.destinations.first())
            .cloned()
            .collect();
        record.backups = records
            .iter()
            .flat_map(|f| f.destinations.iter().skip(1))
            .cloned()
            .collect();
        record.files = records;
        control.checkpoint()?;
        // A sidecar may take much longer than its primary. Check every member
        // again once the whole group is published, including earlier files.
        for (file, staged) in files.iter().zip(&staged) {
            ensure!(
                same_source(&staged.source_metadata, &checked_source(&file.source)?),
                "Source changed before group commit: {}",
                file.source.path.display()
            );
        }
        Ok(Some((record, staged, directories)))
    })();
    match outcome {
        Ok(Some((record, staged, directories))) => {
            let creates_files = record
                .files
                .iter()
                .any(|f| f.existed.iter().any(|exists| !exists));
            let mut outputs = Vec::new();
            let mut temps = Vec::new();
            let mut source_metadata = Vec::new();
            let mut verified = Vec::new();
            for staged in staged {
                outputs.extend(staged.outputs);
                temps.extend(staged.temps);
                verified.extend(staged.verified);
                source_metadata.push(staged.source_metadata);
            }
            Ok(Some(PendingGroup {
                record,
                group: pending,
                creates_files,
                rollback,
                outputs,
                temps,
                directories,
                source_metadata,
                verified,
            }))
        }
        outcome => {
            let outcome = outcome.map(|_| None);
            if let Err(cleanup) = rollback.cleanup() {
                return Err(anyhow::anyhow!(
                    "{}; {cleanup:#}",
                    outcome
                        .as_ref()
                        .err()
                        .map_or_else(|| "Group skipped".into(), |e| format!("{e:#}"))
                ));
            }
            outcome
        }
    }
}

/// Fsync every item on a few threads. Concurrent fsyncs share journal commits
/// on common filesystems, so a batch costs a fraction of serial barriers.
fn sync_all_concurrently<T: Sync>(
    items: &[T],
    sync: impl Fn(&T) -> Result<()> + Sync,
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let threads = items.len().min(16);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| -> Result<()> {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| -> Result<()> {
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(item) = items.get(index) else {
                            return Ok(());
                        };
                        sync(item)?;
                    }
                })
            })
            .collect();
        let mut first_error = None;
        for worker in workers {
            if let Err(error) = worker
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Ingest sync worker panicked")))
            {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    })
}

/// The commit point of a batch: file data, then directory entries, are made
/// durable, then one catalog transaction records every group. Nothing in the
/// batch counts as imported before that transaction commits; any failure
/// removes the entries the batch created, as for a failed single group.
fn commit_batch(
    mut batch: Vec<PendingGroup>,
    catalog: &Catalog,
    hooks: &dyn CopyHooks,
) -> std::result::Result<Vec<CommittedGroup>, (Vec<PendingGroup>, anyhow::Error)> {
    let durable = (|| -> Result<Vec<CommittedIds>> {
        let outputs: Vec<&File> = batch.iter().flat_map(|g| &g.outputs).collect();
        sync_all_concurrently(&outputs, |file| Ok(file.sync_all()?))
            .context("Sync imported files")?;
        let mut directories: Vec<&PathBuf> = batch.iter().flat_map(|g| &g.directories).collect();
        directories.sort();
        directories.dedup();
        sync_all_concurrently(&directories, |directory| {
            File::open(directory)?.sync_all()?;
            Ok(())
        })
        .context("Sync import directories")?;
        // The copier may have moved on to another (large or paused) group.
        // Revalidate at the commit boundary, after durability barriers, rather
        // than relying on checks made when this group entered the queue.
        for pending in &batch {
            for (file, metadata) in pending.group.files.iter().zip(&pending.source_metadata) {
                let current = checked_source(&file.source).with_context(|| {
                    format!(
                        "Source changed before import commit: {}",
                        file.source.path.display()
                    )
                })?;
                ensure!(
                    same_source(metadata, &current),
                    "Source changed before import commit: {}",
                    file.source.path.display()
                );
            }
            let mut verified = pending.verified.iter();
            for path in pending
                .record
                .files
                .iter()
                .flat_map(|file| &file.destinations)
            {
                ensure!(
                    verified
                        .next()
                        .is_some_and(|stamp| stamp.matches_path(path)),
                    "Published import is not the verified file: {}",
                    path.display()
                );
            }
            ensure!(verified.next().is_none(), "Unexpected verified import file");
        }
        let items: Vec<_> = batch
            .iter()
            .map(|g| {
                (
                    &g.record,
                    Some(&g.group.group),
                    g.creates_files.then_some(g.group.day.as_str()),
                )
            })
            .collect();
        catalog.ingest_commit_batch(&items)
    })();
    let ids = match durable {
        Ok(ids) => ids,
        Err(error) => return Err((batch, error)),
    };
    // Committed: cancellation or cleanup trouble from here on keeps the groups.
    for pending in &mut batch {
        pending.rollback.committed = true;
    }
    Ok(batch
        .into_iter()
        .zip(ids)
        .map(|(pending, ids)| {
            drop(pending.outputs);
            let mut cleanup_errors = Vec::new();
            for temp in &pending.temps {
                // Retain the identity captured on exclusive creation. Re-snapshotting
                // here could adopt and remove a staging path replaced by someone else.
                let owned = pending
                    .rollback
                    .paths
                    .iter()
                    .find(|owned| owned.path == *temp);
                let cleanup = hooks
                    .before_committed_cleanup(temp)
                    .and_then(|()| owned.context("Missing staging ownership record")?.remove());
                if let Err(error) = cleanup {
                    cleanup_errors.push(format!(
                        "Committed staging cleanup {}: {error:#}",
                        temp.display()
                    ));
                }
            }
            CommittedGroup {
                record: pending.record,
                ids,
                verified: pending.verified,
                group: pending.group,
                creates_files: pending.creates_files,
                cleanup_errors,
            }
        })
        .collect())
}

enum ToCommitter {
    Group(PendingGroup),
    /// After a failed batch: everything queued before this marker was failed.
    Resync,
}
enum FromCommitter {
    Settled(Vec<Settled>),
    Resynced,
}
enum Settled {
    Committed(CommittedGroup),
    Failed {
        id: usize,
        path: PathBuf,
        error: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommitState {
    Accepting,
    /// Queued groups were named using counters from a failed batch. Fail them
    /// until the copier's marker confirms it will reload committed counters.
    AwaitingResync,
}

fn fail_pending(mut pending: PendingGroup, error: &str) -> Settled {
    let cleanup = pending.rollback.cleanup().err();
    Settled::Failed {
        id: pending.group.group.id,
        path: pending.group.group.primary.path.clone(),
        error: format!(
            "{error}{}",
            cleanup.map_or_else(String::new, |c| format!("; {c:#}"))
        ),
    }
}

/// Commits groups in arrival order on its own thread, so a batch reaches its
/// commit point on time even while the copier is paused or busy with a long
/// file. A failed batch fails every group queued behind it until the copier
/// acknowledges with `Resync`: those were named assuming the batch committed,
/// and resynchronizing counters with the catalog keeps names free of gaps.
fn run_committer(
    incoming: crossbeam_channel::Receiver<ToCommitter>,
    outgoing: crossbeam_channel::Sender<FromCommitter>,
    catalog: &Catalog,
    hooks: &dyn CopyHooks,
    control: &Control,
) {
    let mut batch: Vec<PendingGroup> = Vec::new();
    let mut since = Instant::now();
    let mut state = CommitState::Accepting;
    let flush = |batch: &mut Vec<PendingGroup>, state: &mut CommitState| {
        if batch.is_empty() {
            return;
        }
        let settled = match commit_batch(std::mem::take(batch), catalog, hooks) {
            Ok(committed) => committed.into_iter().map(Settled::Committed).collect(),
            Err((failed, error)) => {
                *state = CommitState::AwaitingResync;
                let error = format!("{error:#}");
                failed
                    .into_iter()
                    .map(|pending| fail_pending(pending, &error))
                    .collect()
            }
        };
        let _ = outgoing.send(FromCommitter::Settled(settled));
    };
    loop {
        // With no pending durability work, a long copy or pause needs no
        // polling. Only a collecting batch checks pause/deadline periodically.
        let message = if batch.is_empty() {
            incoming
                .recv()
                .map_err(|_| crossbeam_channel::RecvTimeoutError::Disconnected)
        } else {
            incoming.recv_timeout(
                BATCH_AGE
                    .saturating_sub(since.elapsed())
                    .min(Duration::from_millis(20)),
            )
        };
        match message {
            Ok(ToCommitter::Group(group)) if state == CommitState::AwaitingResync => {
                let failed = fail_pending(group, "An earlier import commit batch failed");
                let _ = outgoing.send(FromCommitter::Settled(vec![failed]));
            }
            Ok(ToCommitter::Group(group)) => {
                if batch.is_empty() {
                    since = Instant::now();
                }
                batch.push(group);
            }
            Ok(ToCommitter::Resync) => {
                flush(&mut batch, &mut state);
                state = CommitState::Accepting;
                let _ = outgoing.send(FromCommitter::Resynced);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                // Finished or cancelled: verified groups still commit.
                flush(&mut batch, &mut state);
                return;
            }
        }
        if !batch.is_empty()
            && (batch.len() >= BATCH_GROUPS
                || batch.iter().map(|g| g.outputs.len()).sum::<usize>() >= BATCH_FILES
                || since.elapsed() >= BATCH_AGE
                || control.is_paused())
        {
            flush(&mut batch, &mut state);
        }
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;

    fn group_plan() -> (tempfile::TempDir, Catalog, IngestPlan) {
        let directory = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let source = directory.path().join("card");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("A.mov"), b"verified video").unwrap();
        let catalog = Catalog::open(&directory.path().join("catalog.sqlite3")).unwrap();
        let control = Control::default();
        let scan = crate::ingest::scan(&source, &catalog, |_| {}, &control).unwrap();
        let plan = crate::ingest::plan(
            &scan,
            IngestOptions {
                library_root: directory.path().join("library"),
                folder_template: String::new(),
                file_template: "{original}".into(),
                include_videos: true,
                ..Default::default()
            },
            SequenceState::default(),
        )
        .unwrap();
        (directory, catalog, plan)
    }

    fn copy_group(plan: &IngestPlan, roots: &[PathBuf]) -> Result<PendingGroup> {
        group_copy(
            &plan.groups[0],
            &plan.options,
            roots,
            "batch-test",
            &Control::default(),
            &DefaultHooks,
            |_, _| {},
        )?
        .context("Unexpected group skip")
    }

    fn pending_group() -> (tempfile::TempDir, Catalog, PendingGroup) {
        let (directory, catalog, plan) = group_plan();
        let roots = validate_roots(&plan).unwrap();
        fs::create_dir_all(&roots[0]).unwrap();
        catalog.ingest_begin("batch-test", &plan).unwrap();
        let pending = copy_group(&plan, &roots).unwrap();
        (directory, catalog, pending)
    }

    #[test]
    fn wrong_length_primary_and_same_length_backup_each_reject_a_group_name() {
        let (directory, _catalog, mut plan) = group_plan();
        plan.options
            .backup_roots
            .push(directory.path().join("backup"));
        plan.options.collision = "suffix".into();
        let roots = validate_roots(&plan).unwrap();
        for root in &roots {
            fs::create_dir(root).unwrap();
        }
        fs::write(roots[0].join("A.mov"), b"short").unwrap();
        fs::write(roots[0].join("A-1.mov"), b"verified video").unwrap();
        fs::write(roots[1].join("A-1.mov"), b"modified video").unwrap();
        let pending = copy_group(&plan, &roots).unwrap();
        for root in &roots {
            assert_eq!(fs::read(root.join("A-2.mov")).unwrap(), b"verified video");
        }
        drop(pending);
        assert_eq!(fs::read(roots[0].join("A.mov")).unwrap(), b"short");
        assert_eq!(
            fs::read(roots[0].join("A-1.mov")).unwrap(),
            b"verified video"
        );
        assert_eq!(
            fs::read(roots[1].join("A-1.mov")).unwrap(),
            b"modified video"
        );
        assert_eq!(fs::read_dir(&roots[0]).unwrap().count(), 2);
        assert_eq!(fs::read_dir(&roots[1]).unwrap().count(), 1);
    }

    #[test]
    fn same_size_collision_after_precheck_reverifies_bytes_and_rolls_back() {
        let (_directory, _catalog, mut plan) = group_plan();
        let roots = validate_roots(&plan).unwrap();
        fs::create_dir(&roots[0]).unwrap();
        // Give two members the same target so both prechecks see it absent.
        // Publishing the first creates a collision for the second deterministically.
        let mut second = plan.groups[0].files[0].clone();
        second.source.path = plan.source.join("B.mov");
        fs::write(&second.source.path, b"modified video").unwrap();
        second.source.mtime_ns = modified_ns(&fs::metadata(&second.source.path).unwrap());
        plan.groups[0].files.push(second);
        let error = copy_group(&plan, &roots)
            .err()
            .expect("different bytes adopted after the collision check");
        assert!(
            error
                .to_string()
                .contains("Destination changed while publishing")
        );
        assert_eq!(fs::read_dir(&roots[0]).unwrap().count(), 0);
    }

    #[test]
    fn source_changed_while_waiting_for_commit_rolls_back_publication() {
        let (_directory, catalog, pending) = pending_group();
        let target = pending.record.files[0].destinations[0].clone();
        fs::write(
            &pending.group.files[0].source.path,
            b"changed since staging",
        )
        .unwrap();
        let Err((failed, error)) = commit_batch(vec![pending], &catalog, &DefaultHooks) else {
            panic!("changed source committed");
        };
        assert!(format!("{error:#}").contains("Source changed before import commit"));
        drop(failed);
        assert!(!target.exists());
        assert_eq!(catalog.ingest_sequences().unwrap().stored, 0);
        assert_eq!(
            catalog.ingest_history(10).unwrap()["total_imported_groups"],
            0
        );
    }

    #[cfg(unix)]
    #[test]
    fn same_size_and_mtime_replacements_fail_commit_including_reused_backups() {
        for reused in [false, true] {
            for target_index in [0, 1] {
                let (directory, catalog, mut plan) = group_plan();
                plan.options
                    .backup_roots
                    .push(directory.path().join("backup"));
                let roots = validate_roots(&plan).unwrap();
                for root in &roots {
                    fs::create_dir(root).unwrap();
                }
                let target = roots[target_index].join("A.mov");
                if reused {
                    fs::write(&target, b"verified video").unwrap();
                }
                catalog.ingest_begin("batch-test", &plan).unwrap();
                let pending = copy_group(&plan, &roots).unwrap();
                assert_eq!(pending.record.files[0].existed[target_index], reused);
                let original = fs::metadata(&target).unwrap();
                let foreign = directory.path().join("replacement.mov");
                fs::write(&foreign, b"modified video").unwrap();
                File::options()
                    .write(true)
                    .open(&foreign)
                    .unwrap()
                    .set_modified(original.modified().unwrap())
                    .unwrap();
                fs::rename(&foreign, &target).unwrap();
                let current = fs::metadata(&target).unwrap();
                assert_eq!(current.len(), original.len());
                assert_eq!(current.modified().unwrap(), original.modified().unwrap());
                let Err((failed, error)) = commit_batch(vec![pending], &catalog, &DefaultHooks)
                else {
                    panic!("replacement committed");
                };
                assert!(format!("{error:#}").contains("Published import is not the verified file"));
                drop(failed);
                assert_eq!(fs::read(&target).unwrap(), b"modified video");
                assert!(!roots[1 - target_index].join("A.mov").exists());
                assert_eq!(catalog.ingest_sequences().unwrap().stored, 0);
                assert_eq!(
                    catalog.ingest_history(1).unwrap()["total_imported_groups"],
                    0
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn replaced_publication_is_never_committed_or_removed_by_rollback() {
        let (directory, catalog, pending) = pending_group();
        let target = pending.record.files[0].destinations[0].clone();
        let foreign = directory.path().join("foreign.mov");
        fs::write(&foreign, b"foreign output").unwrap();
        fs::rename(&foreign, &target).unwrap();
        let Err((failed, error)) = commit_batch(vec![pending], &catalog, &DefaultHooks) else {
            panic!("replaced publication committed");
        };
        assert!(format!("{error:#}").contains("Published import is not the verified file"));
        for mut pending in failed {
            let error = pending.rollback.cleanup().unwrap_err();
            assert!(format!("{error:#}").contains("Cleanup refused replaced path"));
        }
        assert_eq!(fs::read(&target).unwrap(), b"foreign output");
        assert_eq!(catalog.ingest_sequences().unwrap().stored, 0);
        assert_eq!(
            catalog.ingest_history(10).unwrap()["total_imported_groups"],
            0
        );
    }
}

/// Folds settled groups into the report. Returns whether a commit batch
/// failed (the copier must resynchronize counters). A group that failed
/// because the source vanished (`lost`) is not counted: its scan ID goes to
/// `deferred` and it is copied again once the source returns.
fn fold(
    settled: Vec<Settled>,
    report: &mut Report,
    commits: &mut HashMap<usize, (usize, CommittedIds, Vec<FileStamp>)>,
    watch: &SourceWatch<'_>,
    deferred: &mut Vec<usize>,
) -> bool {
    let mut failed = false;
    for item in settled {
        match item {
            Settled::Committed(CommittedGroup {
                record,
                ids,
                verified,
                group,
                creates_files,
                cleanup_errors,
            }) => {
                report.progress.errors.extend(cleanup_errors);
                if creates_files {
                    report.progress.completed += 1;
                    if group.group.kind == "video" {
                        report.progress.completed_videos += 1;
                    }
                } else {
                    report.progress.skipped += 1;
                }
                report.progress.files += record.files.len();
                report.progress.bytes += group.group.bytes();
                if group.group.kind == "video" {
                    report.progress.videos += 1;
                } else {
                    report.progress.photos += 1;
                }
                commits.insert(group.group.id, (report.records.len(), ids, verified));
                report.records.push(record);
            }
            Settled::Failed { id, path, error } => {
                failed = true;
                if watch.lost() {
                    deferred.push(id);
                    continue;
                }
                // Named under the scanned source, like the scan's tiles and
                // "Retry failed", even when the card was read elsewhere.
                let path = watch.scanned(&path);
                report.progress.failed += 1;
                report.progress.failed_ids.push(id);
                report.progress.failed_sources.push(path.clone());
                report
                    .progress
                    .errors
                    .push(format!("{}: {error}", path.display()));
            }
        }
    }
    failed
}

/// How long a read error waits for the source to settle before it counts as
/// a failure: on real hardware a pulled card returns EIO before the mount is
/// torn down, and the mount table can still answer for a moment.
const LOSS_GRACE: Duration = Duration::from_millis(1500);
const LOSS_PROBE: Duration = Duration::from_millis(250);

/// Where the job's source is, and whether it is still the one that was
/// scanned. A card that comes back at another mount point (a stale
/// `/run/media/u/EOS_DIGITAL` makes the new one `EOS_DIGITAL1`) is found by
/// its volume identity, and the remaining paths are read from there.
pub(super) struct SourceWatch<'a> {
    /// A folder selection may span volumes. Never rebase unrelated folders
    /// onto a card that was just plugged in.
    folders: Vec<(PathBuf, String)>,
    /// The first scanned source. Only single-source jobs may relocate.
    origin: PathBuf,
    /// The removable mount root holding `origin` when the job started, when
    /// the volume has a stable identity (relocation is off otherwise).
    mount: Option<PathBuf>,
    volume: Option<String>,
    /// The source root now: `origin`, or the same place on the new mount.
    current: std::cell::RefCell<PathBuf>,
    /// When a grace period last ended with the source still present, so a
    /// run of ordinary failures on a present card waits only once.
    confirmed: std::cell::Cell<Option<Instant>>,
    hooks: &'a dyn CopyHooks,
    control: &'a Control,
}
impl<'a> SourceWatch<'a> {
    pub(super) fn new(plan: &IngestPlan, hooks: &'a dyn CopyHooks, control: &'a Control) -> Self {
        let mut folders = Vec::new();
        let volume = if plan.additional_sources.is_empty() {
            plan.groups.first().map(|g| g.group.volume.clone())
        } else {
            // A selected child gets its own walk, possibly on a different
            // volume. Associate each file with the nearest selected ancestor.
            // Empty or unchecked roots have no files to wait for.
            let mut pending: HashSet<&Path> = plan.sources().map(PathBuf::as_path).collect();
            let selected = pending.clone();
            for item in &plan.groups {
                if let Some(root) = item
                    .group
                    .primary
                    .path
                    .ancestors()
                    .find(|p| selected.contains(p))
                {
                    if pending.remove(root) {
                        folders.push((root.to_owned(), item.group.volume.clone()));
                    }
                }
                if pending.is_empty() {
                    break;
                }
            }
            None
        };
        // Only a filesystem UUID identifies a card; a label or folder name
        // could be another card with the same name.
        let mount = volume
            .as_deref()
            .filter(|volume| volume.starts_with("uuid:"))
            .and_then(|volume| {
                hooks
                    .volume_mounts(volume)
                    .into_iter()
                    .filter(|mount| plan.source.starts_with(mount))
                    .max_by_key(|mount| mount.as_os_str().len())
            });
        Self {
            folders,
            origin: plan.source.clone(),
            mount,
            volume,
            current: std::cell::RefCell::new(plan.source.clone()),
            confirmed: std::cell::Cell::new(None),
            hooks,
            control,
        }
    }
    /// `path` (planned under the scanned source) where it is now.
    fn rebase(&self, path: &Path) -> PathBuf {
        let current = self.current.borrow();
        match path.strip_prefix(&self.origin) {
            Ok(relative) if *current != self.origin => current.join(relative),
            _ => path.to_path_buf(),
        }
    }
    /// `path` (read where the source is now) under the scanned source.
    pub(super) fn scanned(&self, path: &Path) -> PathBuf {
        let current = self.current.borrow();
        match path.strip_prefix(&*current) {
            Ok(relative) if *current != self.origin => self.origin.join(relative),
            _ => path.to_path_buf(),
        }
    }
    /// The source root now.
    pub(super) fn current(&self) -> PathBuf {
        self.current.borrow().clone()
    }
    /// The card's UUID identity, when it can be followed to another mount.
    pub(super) fn identity(&self) -> Option<String> {
        self.mount.as_ref().and(self.volume.clone())
    }
    /// The scanned source relative to the card's mount root.
    pub(super) fn inside(&self) -> Option<PathBuf> {
        let mount = self.mount.as_ref()?;
        self.origin.strip_prefix(mount).ok().map(Path::to_path_buf)
    }
    /// `group` with its source paths where they are now.
    fn rebase_group(&self, group: &PlannedGroup) -> PlannedGroup {
        let mut group = group.clone();
        if *self.current.borrow() == self.origin {
            return group;
        }
        let ingest = &mut group.group;
        ingest.primary.path = self.rebase(&ingest.primary.path);
        if let Some(companion) = ingest.companion.as_mut() {
            companion.path = self.rebase(&companion.path);
        }
        for sidecar in &mut ingest.sidecars {
            sidecar.path = self.rebase(&sidecar.path);
        }
        for file in &mut group.files {
            file.source.path = self.rebase(&file.source.path);
        }
        group
    }
    /// One probe: the source root lists and the
    /// volume identity is unchanged. A pulled card (or an unmounted static
    /// mount point) fails these; a single unreadable or deleted file does
    /// not, and fails on its own.
    pub(super) fn present(&self) -> bool {
        if !self.folders.is_empty() {
            return self.folders.iter().all(|(folder, volume)| {
                fs::read_dir(folder).is_ok() && self.hooks.volume_identity(folder) == *volume
            });
        }
        let root = self.current.borrow().clone();
        fs::read_dir(&root).is_ok()
            && self
                .volume
                .as_deref()
                .is_none_or(|volume| self.hooks.volume_identity(&root) == volume)
    }
    /// Whether a group read failed because the source
    /// went away. The source must stay present for `LOSS_GRACE` before the
    /// failure counts as the photo's own.
    fn lost(&self) -> bool {
        self.lost_with_clock(Instant::now, |timeout| self.control.wait(timeout))
    }
    pub(super) fn lost_with_clock(
        &self,
        now: impl Fn() -> Instant,
        wait: impl Fn(Duration),
    ) -> bool {
        if !self.present() {
            return true;
        }
        if self.control.is_cancelled()
            || self
                .confirmed
                .get()
                .is_some_and(|at| now().saturating_duration_since(at) < LOSS_GRACE * 2)
        {
            return false;
        }
        let deadline = now() + LOSS_GRACE;
        while now() < deadline && !self.control.is_cancelled() {
            wait(LOSS_PROBE.min(deadline.saturating_duration_since(now())));
            if !self.present() {
                return true;
            }
        }
        self.confirmed.set(Some(now()));
        false
    }
    /// Find the same volume mounted somewhere else and read from
    /// there from now on. Returns whether the source moved.
    pub(super) fn relocate(&self) -> bool {
        let (Some(mount), Some(volume)) = (&self.mount, &self.volume) else {
            return false;
        };
        let Ok(inside) = self.origin.strip_prefix(mount) else {
            return false;
        };
        for candidate in self.hooks.volume_mounts(volume) {
            // A whole card reads from the mount root itself (no trailing "/").
            let root = if inside.as_os_str().is_empty() {
                candidate
            } else {
                candidate.join(inside)
            };
            if root == *self.current.borrow() {
                continue;
            }
            let previous = self.current.replace(root);
            if self.present() {
                self.confirmed.set(None);
                return true;
            }
            self.current.replace(previous);
        }
        false
    }
}

/// A retry can have a fresh counter, timestamp or collision suffix. Compare
/// both naming recipes under the same conditions, before reading old media.
#[derive(Default)]
struct RestartNaming {
    jobs: HashMap<String, Option<[String; 3]>>,
    previous: Option<IngestOptions>,
}
impl RestartNaming {
    fn changed(
        &mut self,
        catalog: &Catalog,
        record: &ImportRecord,
        planned: &PlannedGroup,
        options: &IngestOptions,
        sequences: &SequenceState,
        session: u64,
    ) -> Result<bool> {
        if options.selected_ids.is_none()
            || planned
                .files
                .iter()
                .zip(&record.files)
                .all(|(new, old)| new.relative == old.relative)
            || ![&options.folder_template, &options.file_template]
                .iter()
                .any(|template| template.contains("{job}") || template.contains("{_job}"))
        {
            return Ok(false);
        }
        let job = &record.job_id;
        if !self.jobs.contains_key(job) {
            self.jobs
                .insert(job.to_owned(), catalog.ingest_job_naming(job)?);
        }
        let Some([code, folder, file]) = &self.jobs[job] else {
            return Ok(false);
        };
        if code == &options.job_code {
            return Ok(false);
        }
        // Reuse a single options buffer. Cloning the current selection for
        // each prior job would turn a large card into quadratic work.
        let previous = self.previous.get_or_insert_with(|| IngestOptions {
            day_start_hour: options.day_start_hour,
            group_by_shoot_day: options.group_by_shoot_day,
            imported_at_ms: options.imported_at_ms,
            ..Default::default()
        });
        previous.job_code.clone_from(code);
        previous.folder_template.clone_from(folder);
        previous.file_template.clone_from(file);
        let current = naming::Context {
            group: &planned.group,
            options,
            sequences,
            session,
            letter: planned.letter,
        };
        let prior = naming::Context {
            options: previous,
            ..current
        };
        // A retired template token cannot prove the target changed.
        Ok(matches!(
            (prior.expand_names(), current.expand_names()),
            (Ok(old), Ok(new)) if old != new
        ))
    }
}

pub fn execute(
    plan: &IngestPlan,
    catalog: &Catalog,
    control: &Control,
    progress: impl FnMut(&Progress),
) -> Result<Report> {
    execute_with(
        plan,
        catalog,
        control,
        &NativeFsStats,
        &DefaultHooks,
        progress,
    )
}
pub fn execute_with(
    plan: &IngestPlan,
    catalog: &Catalog,
    control: &Control,
    stats: &dyn FsStats,
    hooks: &dyn CopyHooks,
    mut update: impl FnMut(&Progress),
) -> Result<Report> {
    let (mut report, verified) = execute_with_commits(
        plan,
        catalog,
        control,
        stats,
        hooks,
        &mut update,
        |_, _, _| {},
    )?;
    verified.retain_valid(&mut report);
    update(&report.progress);
    Ok(report)
}

/// Kept on the copy worker only. Indexing still needs the original paths to
/// reconcile removed files. Check the actual files just before handing off
/// the final culling scope, even if a replacement preserved size and mtime.
pub(super) struct VerifiedImports(Vec<(i64, FileStamp, Option<FileStamp>)>);

impl VerifiedImports {
    pub(super) fn retain_valid(self, report: &mut Report) {
        let photos = Arc::make_mut(&mut report.progress.imported_photos);
        for (id, primary, companion) in self.0 {
            let Some(identity) = photos.get(&id) else {
                continue;
            };
            if !primary.matches_path(&identity.primary.0)
                || match (&identity.companion, companion) {
                    (None, None) => false,
                    (Some((path, _, _)), Some(stamp)) => !stamp.matches_path(path),
                    _ => true,
                }
            {
                photos.remove(&id);
            }
        }
    }
}

/// Report this job's own receipts in plan order, including after a source
/// reconnect. Keep the transient scan IDs out of the persisted manifest.
pub(super) fn execute_with_commits(
    plan: &IngestPlan,
    catalog: &Catalog,
    control: &Control,
    stats: &dyn FsStats,
    hooks: &dyn CopyHooks,
    mut update: impl FnMut(&Progress),
    mut committed: impl FnMut(&IngestGroup, i64, &ImportRecord),
) -> Result<(Report, VerifiedImports)> {
    // Serialize jobs sharing a catalog without holding the SQLite connection lock.
    let _lease = catalog
        .ingest_lock
        .lock()
        .map_err(|_| anyhow::anyhow!("Ingest job lock poisoned"))?;
    preflight(plan, stats)?;
    let roots = validate_roots(plan)?;
    let video_roots = video_roots(plan, &roots)?;
    // The destinations a group is written to (primary first, then backups).
    let roots_for = |group: &IngestGroup| -> &[PathBuf] {
        match &video_roots {
            Some(videos) if group.kind == "video" => videos,
            _ => &roots,
        }
    };
    let job = format!(
        "{}-{:016x}",
        Utc::now().timestamp_millis(),
        rand::random::<u64>()
    );
    let watch = SourceWatch::new(plan, hooks, control);
    let mut report = Report {
        progress: Progress {
            job_id: job.clone(),
            phase: Phase::Copying,
            total: plan.groups.len(),
            total_bytes: plan.bytes,
            library_root: Some(roots[0].clone()),
            source: Some(plan.source.clone()),
            additional_sources: plan.additional_sources.clone(),
            volume: watch.identity(),
            volume_path: watch.inside(),
            destinations: roots
                .iter()
                .chain(video_roots.iter().flat_map(|v| v.first()))
                .map(|p| format!("{}: pending verification", p.display()))
                .collect(),
            ..Default::default()
        },
        ..Default::default()
    };
    update(&report.progress);
    catalog.ingest_begin(&job, plan)?;
    let mut commits = HashMap::new();
    // Verified, published groups go to the committer; settled outcomes return.
    // The bound keeps the copier at most a few groups (and open files) ahead.
    let (to_committer, committer_incoming) = crossbeam_channel::bounded(8);
    let (committer_outgoing, settled) = crossbeam_channel::unbounded();
    std::thread::scope(|scope| {
        let committer = scope.spawn(move || {
            run_committer(
                committer_incoming,
                committer_outgoing,
                catalog,
                hooks,
                control,
            )
        });
        let run = (|| -> Result<()> {
            for root in roots
                .iter()
                .chain(video_roots.iter().flat_map(|v| v.first()))
            {
                fs::create_dir_all(root)?;
                File::open(root)?.sync_all()?;
                if let Some(parent) = root.parent() {
                    File::open(parent)?.sync_all()?;
                }
            }
            let mut rate = Throughput::new(Instant::now());
            let mut last_update = Instant::now() - Duration::from_secs(1);
            // `moved` is bytes actually read (the rate); `handled` also counts
            // whole groups skipped or failed (the bar and time left).
            let mut moved = 0u64;
            let mut handled = 0u64;
            let mut restart_naming = RestartNaming::default();
            // Take this job's baseline under the catalog import lease. A job
            // queued earlier may have changed the counts since preview. Keep
            // the persistent counters intact even when naming starts from 1.
            let mut session = 0;
            let mut state = catalog.ingest_sequences()?;
            let baseline = plan
                .options
                .restart_day_sequence
                .then(|| std::mem::take(&mut state.days));
            let reload_sequences = || -> Result<SequenceState> {
                let mut current = catalog.ingest_sequences()?;
                if let Some(initial) = &baseline {
                    // A failed batch or reinserted card resumes this job.
                    // Only its successful groups consume daily numbers.
                    for (day, count) in &mut current.days {
                        *count = count.saturating_sub(initial.get(day).copied().unwrap_or(0));
                    }
                }
                Ok(current)
            };
            // A group that failed because the source vanished is retried, in
            // plan order, once the same source is back.
            let index_of: HashMap<usize, usize> = plan
                .groups
                .iter()
                .enumerate()
                .map(|(index, planned)| (planned.group.id, index))
                .collect();
            // Also after a cancel: a photo the vanished card failed was not
            // imported, but it is not a failure either.
            let mut deferred: Vec<usize> = Vec::new();
            let mut retry = std::collections::VecDeque::<usize>::new();
            let mut next = 0;
            let mut resync = false;
            // Deferred groups whose bytes already left the bar.
            let mut uncounted = HashSet::new();
            loop {
                if control.is_cancelled() {
                    break;
                }
                for message in settled.try_iter() {
                    if let FromCommitter::Settled(list) = message {
                        resync |= fold(list, &mut report, &mut commits, &watch, &mut deferred);
                    }
                }
                if resync || !deferred.is_empty() {
                    // Settle in-flight commits before reporting source loss: the user
                    // may reinsert the card as soon as the pause is visible.
                    // Wait until every group named after the failed batch is settled,
                    // then continue from the counters the catalog actually holds.
                    to_committer
                        .send(ToCommitter::Resync)
                        .map_err(|_| anyhow::anyhow!("Import committer stopped"))?;
                    for message in settled.iter() {
                        match message {
                            FromCommitter::Settled(list) => {
                                fold(list, &mut report, &mut commits, &watch, &mut deferred);
                            }
                            FromCommitter::Resynced => break,
                        }
                    }
                    state = reload_sequences()?;
                    session = report.progress.completed as u64;
                    resync = false;
                }
                if !deferred.is_empty() {
                    // The card was pulled (or its reader unplugged): hold, paused,
                    // with everything verified so far committed, and continue by
                    // ourselves when the same source returns. Nothing counts as
                    // failed and no error piles up per remaining photo.
                    control.lose_source();
                    report.progress.phase = Phase::Paused;
                    report.progress.source_missing = true;
                    update(&report.progress);
                    let mut reported = Instant::now();
                    let mut relocate_at = Instant::now();
                    let mut back = false;
                    while !control.is_cancelled() {
                        for message in settled.try_iter() {
                            if let FromCommitter::Settled(list) = message {
                                resync |=
                                    fold(list, &mut report, &mut commits, &watch, &mut deferred);
                                update(&report.progress);
                            }
                        }
                        if watch.present() {
                            back = true;
                            break;
                        }
                        // The same card, mounted at another path.
                        if relocate_at.elapsed() >= Duration::from_secs(1) {
                            relocate_at = Instant::now();
                            if watch.relocate() {
                                // The app learns where the card is now: that
                                // path is this job's card, never a new card.
                                report.progress.current_source = Some(watch.current());
                                back = true;
                                break;
                            }
                        }
                        if reported.elapsed() >= Duration::from_secs(1) {
                            // Repeated so a dropped event cannot hide the pause.
                            update(&report.progress);
                            reported = Instant::now();
                        }
                        control.wait(Duration::from_millis(200));
                    }
                    if !back {
                        break;
                    }
                    control.regain_source();
                    report.progress.source_missing = false;
                    report.progress.phase = Phase::Copying;
                    update(&report.progress);
                    let mut again: Vec<usize> = retry
                        .drain(..)
                        .chain(
                            deferred
                                .drain(..)
                                .filter_map(|id| index_of.get(&id).copied()),
                        )
                        .collect();
                    again.sort_unstable();
                    again.dedup();
                    retry.extend(again);
                    continue;
                }
                let index = if let Some(index) = retry.pop_front() {
                    // A group the committer failed still counts in the bar.
                    if !uncounted.remove(&index) {
                        handled = handled.saturating_sub(plan.groups[index].group.bytes());
                    }
                    index
                } else if next < plan.groups.len() {
                    next += 1;
                    next - 1
                } else {
                    // Everything handed to the committer settles before the job
                    // ends, so a batch the vanished source failed is retried too.
                    to_committer
                        .send(ToCommitter::Resync)
                        .map_err(|_| anyhow::anyhow!("Import committer stopped"))?;
                    let mut failed = false;
                    for message in settled.iter() {
                        match message {
                            FromCommitter::Settled(list) => {
                                failed |=
                                    fold(list, &mut report, &mut commits, &watch, &mut deferred);
                            }
                            FromCommitter::Resynced => break,
                        }
                    }
                    if failed {
                        state = reload_sequences()?;
                        session = report.progress.completed as u64;
                    }
                    if deferred.is_empty() {
                        break;
                    }
                    continue;
                };
                let planned = &watch.rebase_group(&plan.groups[index]);
                control.checkpoint()?;
                if let Some(record) = catalog.ingest_previous(&planned.group)? {
                    let roots = roots_for(&planned.group);
                    let same_roots = record.files.len() == planned.files.len()
                        && !record.files.is_empty()
                        && record.files.iter().all(|f| {
                            f.destinations.len() == roots.len()
                                && f.destinations
                                    .iter()
                                    .zip(roots)
                                    .all(|(path, root)| path.starts_with(root))
                        });
                    let fingerprints_match =
                        planned.group.files().zip(&record.files).all(|(s, r)| {
                            s.path.file_name() == r.source.file_name()
                                && s.size == r.size
                                && s.mtime_ns == r.mtime_ns
                        });
                    if same_roots
                        && fingerprints_match
                        && !restart_naming.changed(
                            catalog,
                            &record,
                            planned,
                            &plan.options,
                            &state,
                            session,
                        )?
                        && planned.group.files().all(|f| checked_source(f).is_ok())
                        && planned.group.files().zip(&record.files).all(|(source, f)| {
                            blake3::Hash::from_hex(&f.blake3).ok().is_some_and(|hash| {
                                // Metadata is only a history hint. A source may have been
                                // edited while preserving size and timestamp since import.
                                verify_interruptible(&source.path, f.size, &hash, control).is_ok()
                                    && f.destinations.iter().all(|path| {
                                        fs::symlink_metadata(path).is_ok_and(|m| {
                                            m.is_file() && !m.file_type().is_symlink()
                                        }) && verify_interruptible(path, f.size, &hash, control)
                                            .is_ok()
                                    })
                            })
                        })
                    {
                        report.progress.skipped += 1;
                        handled += planned.group.bytes();
                        report.progress.transferred = handled;
                        if last_update.elapsed() >= Duration::from_millis(100) {
                            update(&report.progress);
                            last_update = Instant::now();
                        }
                        continue;
                    }
                }
                // Recompute only if earlier failures left sequence values unconsumed or
                // the catalog changed after preview. Keep in-plan collision suffixes
                // when counters agree with the preview.
                let named = if state.stored == plan.sequences.stored + planned.session
                    && session == planned.session
                {
                    planned.clone()
                } else {
                    name_group(
                        &planned.group,
                        &plan.options,
                        &state,
                        session,
                        planned.letter,
                    )?
                };
                let group_start = handled;
                let result = group_copy(
                    &named,
                    &plan.options,
                    roots_for(&named.group),
                    &job,
                    control,
                    hooks,
                    |bytes, phase| {
                        moved += bytes;
                        handled += bytes;
                        // Phase changes are reported immediately; byte counts are throttled.
                        let phase_changed = report.progress.phase != phase;
                        report.progress.phase = phase;
                        report.progress.transferred = handled;
                        rate.sample(moved, control.paused_for(), Instant::now());
                        report.progress.mb_per_second = rate.bytes_per_second() / 1_000_000.;
                        report.progress.eta_seconds = rate.eta(plan.bytes.saturating_sub(handled));
                        if phase_changed || last_update.elapsed() >= Duration::from_millis(100) {
                            update(&report.progress);
                            last_update = Instant::now();
                        }
                    },
                );
                // A group that stopped early still counts as handled in full.
                handled = handled.max(group_start + named.group.bytes());
                report.progress.transferred = handled;
                match result {
                    Ok(Some(group)) => {
                        // Later names in this batch assume it commits; a failed batch
                        // resynchronizes these counters with the catalog.
                        if group.creates_files {
                            state.stored += 1;
                            *state.days.entry(group.group.day.clone()).or_default() += 1;
                            session += 1;
                        }
                        to_committer
                            .send(ToCommitter::Group(group))
                            .map_err(|_| anyhow::anyhow!("Import committer stopped"))?;
                    }
                    Ok(None) => report.progress.skipped += 1,
                    Err(error) => {
                        if control.is_cancelled() {
                            break;
                        }
                        if watch.lost() {
                            // Not handled: the bar gives its bytes back until the retry.
                            handled = group_start;
                            report.progress.transferred = handled;
                            uncounted.insert(index);
                            deferred.push(named.group.id);
                            continue;
                        }
                        let scanned = watch.scanned(&named.group.primary.path);
                        report.progress.failed += 1;
                        report.progress.failed_ids.push(named.group.id);
                        report
                            .progress
                            .errors
                            .push(format!("{}: {error:#}", scanned.display()));
                        report.progress.failed_sources.push(scanned);
                    }
                }
                // Byte progress is throttled above; per-group counters are too, so a
                // card of small files cannot flood the UI channel.
                if last_update.elapsed() >= Duration::from_millis(100) {
                    update(&report.progress);
                    last_update = Instant::now();
                }
            }
            Ok(())
        })();
        if let Err(error) = run {
            if !control.is_cancelled() {
                report.progress.errors.push(format!("{error:#}"));
            }
        }
        // Groups already verified and published commit even after cancellation,
        // exactly as when each group committed on its own.
        drop(to_committer);
        // Groups the vanished source failed after the copier stopped (on
        // cancel) are left out, as never imported, rather than counted failed.
        let mut abandoned = Vec::new();
        for message in settled.iter() {
            if let FromCommitter::Settled(list) = message {
                fold(list, &mut report, &mut commits, &watch, &mut abandoned);
            }
        }
        if let Err(panic) = committer.join() {
            std::panic::resume_unwind(panic);
        }
    });
    // A finished job waits for nothing: a cancel while the card was out
    // ends the wait, and the terminal report must not read as paused.
    report.progress.source_missing = false;
    report.progress.phase = if control.is_cancelled() {
        Phase::Cancelled
    } else if report.progress.errors.is_empty() {
        Phase::Completed
    } else {
        Phase::Failed
    };
    let completed = report.progress.completed;
    let videos = report.progress.completed_videos.min(completed);
    report.progress.destinations = roots
        .iter()
        .enumerate()
        .map(|(n, p)| {
            // With a video folder of its own, the library holds the photos only.
            let groups = if n == 0 && video_roots.is_some() {
                completed - videos
            } else {
                completed
            };
            (p, groups)
        })
        .chain(
            video_roots
                .iter()
                .flat_map(|v| v.first())
                .map(|p| (p, videos)),
        )
        .map(|(p, groups)| format!("{}: {groups} verified groups", p.display()))
        .collect();
    finalize_report(&mut report, &roots[0], catalog, hooks);
    let mut photos = HashMap::with_capacity(report.progress.photos);
    let mut verified = VerifiedImports(Vec::with_capacity(report.progress.photos));
    for planned in &plan.groups {
        let group = &planned.group;
        let Some((index, ids, stamps)) = commits.remove(&group.id) else {
            continue;
        };
        let record = &report.records[index];
        committed(group, ids.record_id, record);
        if let Some((id, identity)) = ids.photo {
            // Use library stamps only. Match by the actual published names,
            // including suffixes and independently cataloged companions.
            let stamp_for = |path: &Path| {
                let mut offset = 0;
                for file in &record.files {
                    if file.destinations.first().is_some_and(|p| p == path) {
                        return stamps.get(offset).copied();
                    }
                    offset += file.destinations.len();
                }
                None
            };
            let Some(primary) = stamp_for(&identity.primary.0) else {
                continue;
            };
            let companion = identity.companion.as_ref().and_then(|c| stamp_for(&c.0));
            verified.0.push((id, primary, companion));
            photos.insert(id, identity);
        }
    }
    report.progress.imported_photos = Arc::new(photos);
    Ok((report, verified))
}

/// Copy throughput over active (unpaused) time: an exponentially weighted
/// average of one-second windows, so the rate follows the card reader and a
/// pause never drags it down or inflates the time left.
pub(crate) struct Throughput {
    started: Instant,
    window_at: f64,
    window_bytes: u64,
    average: Option<f64>,
    active: f64,
    moved: u64,
}
impl Throughput {
    /// Weight of the newest one-second window.
    const ALPHA: f64 = 0.2;
    /// Time left is withheld until this much copying has been measured.
    const SETTLE_SECONDS: f64 = 5.;
    pub(crate) fn new(started: Instant) -> Self {
        Self {
            started,
            window_at: 0.,
            window_bytes: 0,
            average: None,
            active: 0.,
            moved: 0,
        }
    }
    /// Records `moved` bytes read so far, `paused` total pause time, at `now`.
    pub(crate) fn sample(&mut self, moved: u64, paused: Duration, now: Instant) {
        self.active = (now
            .saturating_duration_since(self.started)
            .saturating_sub(paused))
        .as_secs_f64();
        let window = self.active - self.window_at;
        if window >= 1. {
            let sample = moved.saturating_sub(self.window_bytes) as f64 / window;
            self.average = Some(
                self.average
                    .map_or(sample, |a| Self::ALPHA * sample + (1. - Self::ALPHA) * a),
            );
            self.window_at = self.active;
            self.window_bytes = moved;
        }
        self.moved = moved;
    }
    pub(crate) fn bytes_per_second(&self) -> f64 {
        self.average
            .unwrap_or_else(|| self.moved as f64 / self.active.max(0.001))
    }
    /// Seconds left for `remaining` bytes, or None while still estimating.
    pub(crate) fn eta(&self, remaining: u64) -> Option<u64> {
        let rate = self.bytes_per_second();
        (self.active >= Self::SETTLE_SECONDS && rate > 0.).then(|| (remaining as f64 / rate) as u64)
    }
}

/// History stays non-successful until the proposed outcome artifact verifies.
/// Only this job's original artifact identity can be removed for a failed outcome;
/// every creation (including replacement) is exclusive and fully verified.
fn finalize_report(report: &mut Report, root: &Path, catalog: &Catalog, hooks: &dyn CopyHooks) {
    let manifest = root.join(format!("shadowroom-ingest-{}.json", report.progress.job_id));
    report.progress.manifest = Some(manifest.clone());
    let mut pending = report.progress.clone();
    pending.phase = Phase::Finalizing;
    if let Err(error) = catalog.ingest_finish(&pending) {
        report.progress.phase = Phase::Failed;
        report
            .progress
            .errors
            .push(format!("Prepare ingest finalization: {error:#}"));
    }
    let artifact = match write_manifest(report, &manifest, hooks) {
        Ok(owned) => Some(owned),
        Err(error) => {
            report.progress.phase = Phase::Failed;
            report
                .progress
                .errors
                .push(format!("Manifest {}: {error:#}", manifest.display()));
            None
        }
    };
    // A completed history write is possible only when the outcome artifact above
    // verified. Failed candidates instead persist a failed outcome, never success.
    let history_failed = if let Err(error) = catalog.ingest_finish(&report.progress) {
        report.progress.phase = Phase::Failed;
        report
            .progress
            .errors
            .push(format!("Finalize ingest job: {error:#}"));
        if let Err(history) = catalog.ingest_finish(&report.progress) {
            report
                .progress
                .errors
                .push(format!("Record failed ingest outcome: {history:#}"));
        }
        true
    } else {
        false
    };
    if artifact.is_some() && !history_failed {
        return;
    }
    // The first artifact is either absent or describes a history write that
    // subsequently failed. Publish the complete failed outcome once, with no
    // unbounded alternation between filesystem and SQLite retries.
    if let Some(owned) = artifact {
        if let Err(cleanup) = owned.remove() {
            report.progress.manifest = None;
            report.progress.errors.push(format!(
                "Manifest cleanup {}: {cleanup:#}",
                manifest.display()
            ));
            persist_artifact_failure(report, catalog);
            return;
        }
    }
    if let Err(error) = write_manifest(report, &manifest, hooks) {
        report.progress.manifest = None;
        report.progress.errors.push(format!(
            "Final failed manifest {}: {error:#}",
            manifest.display()
        ));
        persist_artifact_failure(report, catalog);
    }
}

fn persist_artifact_failure(report: &mut Report, catalog: &Catalog) {
    if let Err(history) = catalog.ingest_finish(&report.progress) {
        report.progress.errors.push(format!(
            "Record manifest failure in ingest history: {history:#}"
        ));
    }
}

fn write_manifest(report: &Report, path: &Path, hooks: &dyn CopyHooks) -> Result<OwnedPath> {
    let bytes = serde_json::to_vec_pretty(report)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(path)?;
    // Use the exclusively opened file's identity, never adopt a new path lookup.
    let owned = OwnedPath::from_metadata(path.to_path_buf(), &output.metadata()?);
    let written = (|| -> Result<()> {
        output.write_all(&bytes)?;
        output.sync_all()?;
        hooks.before_manifest_verify(path)?;
        Ok(())
    })();
    drop(output);
    let verified = written.and_then(|()| {
        owned.verify_identity()?;
        verify_file(path, bytes.len() as u64, &blake3::hash(&bytes))?;
        File::open(path.parent().context("Manifest directory")?)?.sync_all()?;
        owned.verify_identity()?;
        Ok(())
    });
    if let Err(error) = verified {
        if let Err(cleanup) = owned.remove() {
            return Err(anyhow::anyhow!(
                "{error:#}; Manifest cleanup {}: {cleanup:#}",
                path.display()
            ));
        }
        return Err(error);
    }
    Ok(owned)
}
