//! FreeDesktop Trash storage, without a host GLib/GIO installation.
//!
//! Only regular files selected by a frozen DeletionPlan are accepted. All
//! mutations use pinned directory descriptors; existing Trash links, unsafe
//! permissions, cross-device moves, and unsupported operations fail closed.
use super::{DeletionFile, Identity, open_parent, regular_metadata_at};
use crate::kernels::files as kernel;
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{HashMap, HashSet},
    ffi::{CString, OsStr, OsString},
    fs::{self, File},
    io::{self, Write},
    ops::Range,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::MetadataExt,
        },
    },
    path::{Component, Path, PathBuf},
};

struct Trash {
    files: File,
    info: File,
    // Volume Trash metadata uses paths relative to the mount point so it
    // remains restorable if a removable volume is mounted elsewhere later.
    top: Option<PathBuf>,
}

/// Directories whose post-move entries still need a best-effort fsync. One
/// sync per distinct directory after the batch replaces two per file; restore
/// metadata is still durable before each individual move. Held descriptors are
/// capped so a batch spanning many folders syncs early instead of exhausting
/// the process file-descriptor limit.
#[derive(Default)]
pub(super) struct PendingSyncs {
    held: Vec<File>,
    ids: std::collections::HashSet<(u64, u64)>,
}
const MAX_PENDING_SYNCS: usize = 64;
impl PendingSyncs {
    fn push(&mut self, directory: File) {
        let Ok(metadata) = directory.metadata() else {
            return;
        };
        let id = (metadata.dev(), metadata.ino());
        if self.ids.contains(&id) {
            return;
        }
        if self.held.len() >= MAX_PENDING_SYNCS {
            self.flush();
        }
        self.ids.insert(id);
        self.held.push(directory);
    }
    fn flush(&mut self) {
        // A completed move remains successful if a directory fsync is
        // unsupported; the restore metadata was synced before it moved.
        for directory in self.held.drain(..) {
            let _ = directory.sync_all();
        }
        self.ids.clear();
    }
    pub(super) fn sync(mut self) {
        self.flush();
    }
}

/// Only the restore records are queued. Payloads always move on the plan's
/// owning thread, in order, with an independent per-file result.
const RESTORE_WINDOW: usize = 16;
const MAX_ATTEMPTS: usize = 10_000;

/// Keep room below NAME_MAX for the suffix and .trashinfo. Trash filenames
/// are raw Unix bytes, and distinct long names can share this exact prefix.
fn basename(name: &[u8]) -> &[u8] {
    &name[..name.len().min(180)]
}

/// Names reserved by this batch in the current Trash. The info directory
/// changes on every reservation, but publishing a payload only changes files/.
/// Never reuse a hint after an unexpected info change or a directory switch.
#[derive(Default)]
struct Reservations {
    info: Option<Identity>,
    files: Option<(u64, u64)>,
    names: HashMap<Vec<u8>, Vec<Range<usize>>>,
    #[cfg(test)]
    probes: usize,
}

// Re-probe every gap, including orphan payloads and other writers' restore
// records. If all other slots are occupied, revisit even our own names in
// case Trash was emptied on a coarse-timestamp volume.
fn candidates(runs: &[Range<usize>]) -> impl Iterator<Item = usize> + '_ {
    let mut next = 0;
    runs.iter()
        .cloned()
        .chain(std::iter::once(MAX_ATTEMPTS..MAX_ATTEMPTS))
        .flat_map(move |run| {
            let free = next..run.start;
            next = run.end;
            free
        })
        .chain(runs.iter().cloned().flatten())
}

impl Reservations {
    fn for_files(files: &[DeletionFile]) -> Option<Self> {
        // Unique names need neither an extra directory stat nor a suffix map.
        let mut seen = HashSet::new();
        files
            .iter()
            .filter_map(|file| file.path.file_name())
            .any(|name| !seen.insert(basename(name.as_bytes())))
            .then(Self::default)
    }

    fn reserve(&mut self, file: &DeletionFile, trash: &Trash) -> Result<Reservation> {
        let (Ok(info), Ok(files)) = (trash.info.metadata(), trash.files.metadata()) else {
            self.info = None;
            return Reservation::new(file, trash, 0);
        };
        let directory = (files.dev(), files.ino());
        if self.files != Some(directory) || self.info.as_ref() != Some(&Identity::from(&info)) {
            self.names = HashMap::new();
        }
        let name = file.path.file_name().context("Photo has no filename")?;
        let runs = self
            .names
            .entry(basename(name.as_bytes()).to_vec())
            .or_default();
        let candidates = candidates(runs);
        #[cfg(test)]
        let candidates = candidates.inspect(|_| self.probes += 1);
        let record = Reservation::from_candidates(file, trash, candidates)?;
        let number = record.attempt;
        let start = runs.partition_point(|r| r.end < number);
        let mut end = start;
        let mut used = number..number + 1;
        while let Some(run) = runs.get(end)
            && run.start <= used.end
        {
            used.start = used.start.min(run.start);
            used.end = used.end.max(run.end);
            end += 1;
        }
        runs.splice(start..end, [used]);
        self.files = Some(directory);
        self.info = trash.info.metadata().ok().map(|m| Identity::from(&m));
        Ok(record)
    }
}

struct SyncJob {
    record: Reservation,
    reply: crossbeam_channel::Sender<Result<Reservation>>,
}

impl SyncJob {
    fn run(self) {
        let _ = self.reply.send(self.record.sync());
    }
}

pub(super) fn execute(plan: &super::DeletionPlan) -> super::DeletionReport {
    execute_in(plan, storage)
}

fn execute_in(
    plan: &super::DeletionPlan,
    storage: impl Fn(&DeletionFile) -> Result<Trash>,
) -> super::DeletionReport {
    let mut pending = PendingSyncs::default();
    let report = std::thread::scope(|scope| {
        let (jobs, work) = crossbeam_channel::bounded::<SyncJob>(RESTORE_WINDOW);
        if plan.files.len() > 1 {
            for _ in 0..plan.files.len().min(RESTORE_WINDOW) {
                let work = work.clone();
                let worker = std::thread::Builder::new().name("trash-info-sync".into());
                if worker
                    .spawn_scoped(scope, move || {
                        for job in work {
                            job.run();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }
        drop(work);
        let mut ready = std::collections::VecDeque::with_capacity(RESTORE_WINDOW);
        let mut reservations = Reservations::for_files(&plan.files);
        let mut failed = false;
        plan.execute_prepared(
            |remaining| {
                // Reserve names in plan order. An error belongs to its own file
                // even if its sync finished before an earlier one.
                if !failed {
                    for file in remaining.iter().take(RESTORE_WINDOW).skip(ready.len()) {
                        let (reply, result) = crossbeam_channel::bounded(1);
                        ready.push_back(result);
                        let record = storage(file).and_then(|trash| match &mut reservations {
                            Some(names) => names.reserve(file, &trash),
                            None => Reservation::new(file, &trash, 0),
                        });
                        match record {
                            Ok(record) => {
                                if let Err(unsent) = jobs.send(SyncJob { record, reply }) {
                                    // Single file or no worker available.
                                    unsent.0.run();
                                }
                            }
                            Err(error) => {
                                let _ = reply.send(Err(error));
                                failed = true;
                                break;
                            }
                        }
                    }
                }
                ready
                    .pop_front()
                    .context("Missing Trash reservation")?
                    .recv()
                    .context("Trash sync stopped")?
            },
            |file, parent, mut record| {
                let mut retry = None;
                loop {
                    // Resolve the destination again. A volume may have disappeared
                    // or its Trash directories may have changed while syncing.
                    let trash = storage(file)?;
                    let parent = retry.as_ref().unwrap_or(parent);
                    let next = record.attempt + 1;
                    if !record.try_publish(file, parent, &trash).context(
                        "Could not move file to Trash; no permanent-delete fallback was used",
                    )? {
                        // The losing reservation has dropped. Recheck the file,
                        // keepers and destination after waiting for the new name.
                        record = Reservation::new(file, &trash, next)?.sync()?;
                        retry = Some(plan.validate_operation(file)?);
                        continue;
                    }
                    pending.push(trash.files);
                    if let Ok(parent) = parent.try_clone() {
                        pending.push(parent);
                    }
                    return Ok(());
                }
            },
        )
    });
    pending.sync();
    report
}

fn storage(file: &DeletionFile) -> Result<Trash> {
    let data_dir = directory_tree(&data_home()?)?;
    if data_dir.metadata()?.dev() == file.parent_identity.device {
        open_trash(&data_dir, OsStr::new("Trash"), None)
    } else {
        let top = mount_point(&file.path, &fs::read("/proc/self/mountinfo")?)?;
        volume_trash(&top, file.parent_identity.device)
    }
}

fn data_home() -> Result<PathBuf> {
    if let Some(data) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(data);
        if path.is_absolute() {
            return Ok(path);
        }
    }
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is unavailable")?);
    ensure!(home.is_absolute(), "HOME must be absolute to locate Trash");
    Ok(home.join(".local/share"))
}

fn open_directory(parent: &File, name: &OsStr, create: bool) -> Result<File> {
    let name = CString::new(name.as_bytes())?;
    if create {
        // SAFETY: the borrowed directory and terminated name are live.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
        }
    }
    // SAFETY: successful descriptor ownership is transferred to File below.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error()).context("Open real Trash directory");
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

// HOME/data-home ancestors may legitimately be symlinks (e.g. /home on Fedora
// Atomic). Resolve the trusted base once, then pin real directory descriptors.
// The Trash, files and info storage itself must never be symbolic links.
fn directory_tree(path: &Path) -> Result<File> {
    ensure!(path.is_absolute(), "Trash location must be absolute");
    let mut existing = path;
    let mut missing = Vec::new();
    let resolved = loop {
        match fs::canonicalize(existing) {
            Ok(resolved) => break resolved,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(
                    existing
                        .file_name()
                        .context("Invalid Trash base")?
                        .to_os_string(),
                );
                existing = existing.parent().context("Invalid Trash base")?;
            }
            Err(error) => return Err(error).context("Resolve Trash base"),
        }
    };
    let mut dir = File::open("/")?;
    for component in resolved.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => dir = open_directory(&dir, name, false)?,
            _ => bail!("Invalid Trash location"),
        }
    }
    for name in missing.iter().rev() {
        dir = open_directory(&dir, name, true)?;
    }
    Ok(dir)
}

fn private_directory(parent: &File, name: &OsStr) -> Result<File> {
    let dir = open_directory(parent, name, true)?;
    let metadata = dir.metadata()?;
    // Do not chmod an existing directory: insecure or foreign-owned Trash
    // storage is an error, not something to silently adopt.
    ensure!(
        metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o7777 == 0o700,
        "Trash directories must belong to this user and have mode 0700"
    );
    Ok(dir)
}

fn open_trash(parent: &File, name: &OsStr, top: Option<PathBuf>) -> Result<Trash> {
    let dir = private_directory(parent, name)?;
    Ok(Trash {
        files: private_directory(&dir, OsStr::new("files"))?,
        info: private_directory(&dir, OsStr::new("info"))?,
        top,
    })
}

fn volume_trash(top: &Path, device: u64) -> Result<Trash> {
    // open_parent walks every existing component without following links.
    let directory = open_parent(&top.join(".shadowroom-directory-handle"))?;
    ensure!(
        directory.metadata()?.dev() == device,
        "Photo volume changed before opening Trash"
    );
    let uid = unsafe { libc::geteuid() }.to_string();
    if let Ok(shared) = open_directory(&directory, OsStr::new(".Trash"), false) {
        if shared.metadata()?.mode() & 0o1000 != 0 {
            if let Ok(trash) = open_trash(&shared, OsStr::new(&uid), Some(top.into())) {
                return Ok(trash);
            }
        }
    }
    open_trash(
        &directory,
        OsStr::new(&format!(".Trash-{uid}")),
        Some(top.into()),
    )
    .context("No safe writable Trash is available on this volume")
}

fn mount_point(path: &Path, mountinfo: &[u8]) -> Result<PathBuf> {
    if let Some(length) = kernel::mount_point(path, mountinfo) {
        return Ok(OsStr::from_bytes(&path.as_os_str().as_bytes()[..length]).into());
    }
    let mut best: Option<PathBuf> = None;
    for line in mountinfo.split(|&b| b == b'\n') {
        if let Some(field) = line.split(|&b| b == b' ').nth(4) {
            let decoded = unescape_mount(field)?;
            let candidate = PathBuf::from(OsString::from_vec(decoded));
            if candidate.is_absolute()
                && path.starts_with(&candidate)
                && best
                    .as_ref()
                    .is_none_or(|old| candidate.as_os_str().len() > old.as_os_str().len())
            {
                best = Some(candidate);
            }
        }
    }
    best.context("Cannot identify the photo volume's mount point")
}

fn unescape_mount(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            ensure!(
                i + 3 < bytes.len()
                    && bytes[i + 1..i + 4]
                        .iter()
                        .all(|b| (b'0'..=b'7').contains(b)),
                "Invalid mount-table escape"
            );
            let value = (bytes[i + 1] - b'0') as u16 * 64
                + (bytes[i + 2] - b'0') as u16 * 8
                + (bytes[i + 3] - b'0') as u16;
            ensure!(value <= 255, "Invalid mount-table byte");
            result.push(value as u8);
            i += 4;
        } else {
            result.push(bytes[i]);
            i += 1;
        }
    }
    Ok(result)
}

fn encoded_path(path: &Path) -> String {
    if let Some(encoded) = kernel::encode_path(path) {
        return encoded;
    }
    let mut encoded = String::new();
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write;
            write!(encoded, "%{byte:02X}").expect("String write cannot fail");
        }
    }
    encoded
}

/// An uncommitted restore record. Keep the descriptor open until the move,
/// so an unlinked name cannot be reused with the same inode under us.
struct Reservation {
    dir: File,
    record: File,
    info: CString,
    source: CString,
    target: CString,
    body: String,
    attempt: usize,
    committed: bool,
}

impl Reservation {
    fn new(file: &DeletionFile, trash: &Trash, first: usize) -> Result<Self> {
        Self::from_candidates(file, trash, first..MAX_ATTEMPTS)
    }

    fn from_candidates(
        file: &DeletionFile,
        trash: &Trash,
        candidates: impl Iterator<Item = usize>,
    ) -> Result<Self> {
        let original = match &trash.top {
            Some(top) => file
                .path
                .strip_prefix(top)
                .context("File is outside its Trash volume")?,
            None => &file.path,
        };
        let body = format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            encoded_path(original),
            chrono::Local::now().format("%Y-%m-%dT%H:%M:%S")
        );
        let source = CString::new(
            file.path
                .file_name()
                .context("Photo has no filename")?
                .as_bytes(),
        )?;
        let dir = trash.info.try_clone()?;
        let name = basename(source.as_bytes());
        for attempt in candidates {
            let mut candidate = name.to_vec();
            if attempt > 0 {
                candidate.extend_from_slice(format!(".{attempt}").as_bytes());
            }
            let target = CString::new(candidate.clone())?;
            // An existing payload with no restore record belongs to someone
            // else. Do not expose our path as its restore destination, even
            // briefly while waiting on earlier files in this batch.
            if entry_at(&trash.files, &target)?.is_some() {
                continue;
            }
            candidate.extend_from_slice(b".trashinfo");
            let info = CString::new(candidate)?;
            // SAFETY: both the pinned directory and C string are live. O_EXCL
            // coordinates with other writers and prevents following a link.
            let fd = unsafe {
                libc::openat(
                    dir.as_raw_fd(),
                    info.as_ptr(),
                    libc::O_RDWR
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o600,
                )
            };
            if fd < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::AlreadyExists {
                    continue;
                }
                return Err(error).context("Reserve Trash restore metadata");
            }
            // SAFETY: openat returned an owned descriptor above.
            let record = unsafe { File::from_raw_fd(fd) };
            let mut reserved = Self {
                dir,
                record,
                info,
                source,
                target,
                body,
                attempt,
                committed: false,
            };
            reserved.record.write_all(reserved.body.as_bytes())?;
            return Ok(reserved);
        }
        bail!("Could not reserve a unique Trash filename")
    }

    fn sync(self) -> Result<Self> {
        self.record
            .sync_all()
            .context("Sync Trash restore metadata")?;
        self.dir
            .sync_all()
            .context("Sync Trash restore directory")?;
        Ok(self)
    }

    fn owns_name(&self, directory: &File) -> io::Result<bool> {
        let owned = self.record.metadata()?;
        Ok(entry_at(directory, &self.info)?
            .is_some_and(|stat| stat.st_dev == owned.dev() && stat.st_ino == owned.ino()))
    }
}

fn entry_at(directory: &File, name: &CString) -> io::Result<Option<libc::stat>> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: valid directory and NUL-terminated name. No following links,
    // blocking on special files, or allocating another fd during cleanup.
    let rc = unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(error);
    }
    // SAFETY: fstatat initialized the structure on success.
    Ok(Some(unsafe { stat.assume_init() }))
}

impl Reservation {
    /// False means a late payload collision. Drop this restore record before
    /// the caller tries a new name. No existing payload may be overwritten.
    fn try_publish(mut self, file: &DeletionFile, parent: &File, trash: &Trash) -> Result<bool> {
        use std::os::unix::fs::FileExt;
        // The user can empty Trash during a batch. Never move a payload
        // behind a missing, replaced or edited restore record.
        let mut actual = vec![0; self.body.len()];
        self.record.read_exact_at(&mut actual, 0)?;
        ensure!(
            actual == self.body.as_bytes()
                && self.record.metadata()?.len() == actual.len() as u64
                && self.owns_name(&trash.info)?,
            "Trash restore metadata changed before the move"
        );
        ensure!(
            Identity::from(&regular_metadata_at(parent, &file.path)?) == file.identity,
            "File changed since confirmation: {}",
            file.path.display()
        );
        match rename_noreplace(parent, &self.source, &trash.files, &self.target) {
            Ok(()) => {
                self.committed = true;
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.committed && self.owns_name(&self.dir).unwrap_or(false) {
            // SAFETY: the descriptor and name are live. Clean up only our
            // uncommitted metadata, never anything in files/.
            unsafe {
                libc::unlinkat(self.dir.as_raw_fd(), self.info.as_ptr(), 0);
            }
        }
    }
}

#[cfg(test)]
fn move_to_trash(file: &DeletionFile, parent: &File, trash: &Trash) -> Result<()> {
    ensure!(
        Reservation::new(file, trash, 0)?
            .sync()?
            .try_publish(file, parent, trash)?,
        "Unexpected late collision"
    );
    Ok(())
}

fn rename_noreplace(from: &File, source: &CString, to: &File, target: &CString) -> io::Result<()> {
    // Use the kernel ABI rather than glibc's >= 2.28 renameat2 symbol.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            from.as_raw_fd(),
            source.as_ptr(),
            to.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // Never emulate moving user files with linkat + unlinkat: another writer
    // could replace the source name after linking, and unlinkat would then
    // permanently remove the replacement. Kernels/filesystems without atomic
    // no-replace rename must report unsupported Trash instead.
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernels::files::testing;

    #[test]
    fn mount_points_and_encoded_paths_match_the_rust_rules() {
        let mut rng = testing::random(3);
        let parts = [
            "/", "/", "a", "b", "ab", " ", "\\040", "\\057", "\\056", "\\134", "\\", "\\4",
            "\\777", "\\08", ".", "\n",
        ];
        let paths = ["/", "/", "a", "b", "ab", " ", ".", "é"];
        let mut found = 0;
        for _ in 0..60_000 {
            let path = PathBuf::from(format!("/{}", testing::join(&mut rng, &paths, 6)));
            let table: String = (0..rand::Rng::random_range(&mut rng, 0..5))
                .map(|i| {
                    let mount = testing::join(&mut rng, &parts, 5);
                    let slash = ["", "/", "/"][i % 3];
                    let end = ["", " rw - ext4", "\n"][i % 3];
                    format!("1 2 0:3 / {slash}{mount}{end}\n")
                })
                .collect();
            let result =
                testing::same(|| mount_point(&path, table.as_bytes()).map_err(|e| e.to_string()));
            found += usize::from(result.is_ok());
        }
        assert!(found > 1000);
        for _ in 0..2000 {
            let length = rand::Rng::random_range(&mut rng, 0..80);
            let bytes: Vec<u8> = (0..length).map(|_| rand::Rng::random(&mut rng)).collect();
            testing::same(|| encoded_path(Path::new(OsStr::from_bytes(&bytes))));
        }
    }

    #[test]
    #[ignore = "compare the kernels with Rust using --release --ignored --nocapture"]
    fn benchmark_trash_text() {
        let table = fs::read("/proc/self/mountinfo").unwrap();
        let path = Path::new("/home/me/Pictures/2026/2026-05-28 Harbour walk/IMG_1234.CR3");
        eprintln!("{} bytes of mount table", table.len());
        testing::time("mount point", 5000, || mount_point(path, &table).unwrap());
        testing::time("encoded path x1000", 500, || {
            for _ in 0..1000 {
                std::hint::black_box(encoded_path(std::hint::black_box(path)));
            }
        });
    }

    use crate::{
        deletion::{DeletionMode, DeletionPlan},
        model::Photo,
    };
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn pending_syncs_cap_held_descriptors_and_dedupe_by_inode() {
        let temp = tempfile::tempdir().unwrap();
        let mut pending = PendingSyncs::default();
        for n in 0..200 {
            let dir = temp.path().join(format!("d{n}"));
            fs::create_dir(&dir).unwrap();
            pending.push(File::open(&dir).unwrap());
            // Re-pushing the same directory is a no-op while it is held.
            pending.push(File::open(&dir).unwrap());
            assert!(pending.held.len() <= MAX_PENDING_SYNCS);
            assert_eq!(pending.held.len(), pending.ids.len());
        }
        pending.sync();
    }

    fn planned(path: &Path) -> DeletionPlan {
        DeletionPlan::prepare(
            &[Photo {
                id: 1,
                path: path.into(),
                ..Default::default()
            }],
            DeletionMode::SystemTrash,
        )
        .unwrap()
    }

    fn fixture_trash(root: &Path) -> Trash {
        open_trash(&File::open(root).unwrap(), OsStr::new("Trash"), None).unwrap()
    }

    fn batch(root: &Path, count: usize) -> Vec<Photo> {
        (0..count)
            .map(|i| {
                let path = root.join(format!("{i:03}.jpg"));
                fs::write(&path, b"fixture").unwrap();
                Photo {
                    id: i as i64 + 1,
                    path,
                    ..Default::default()
                }
            })
            .collect()
    }

    #[test]
    fn batch_stops_in_order_and_drops_outstanding_restore_records() {
        use crate::deletion::DeletionStatus;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let photos = batch(&root, RESTORE_WINDOW * 3);
        let plan = DeletionPlan::prepare(&photos, DeletionMode::SystemTrash).unwrap();
        let failed = RESTORE_WINDOW + 2;
        let info = root.join("Trash/info");
        let payloads = root.join("Trash/files");
        let report = execute_in(&plan, |file| {
            let trash = fixture_trash(&root);
            let target = info.join(format!("{failed:03}.jpg.trashinfo"));
            if file.path == photos[failed].path && target.exists() {
                // The window has refilled. Replace the reserved name with
                // another writer's file before we publish this item.
                assert!(
                    info.join(format!("{:03}.jpg.trashinfo", failed + RESTORE_WINDOW - 1))
                        .is_file()
                );
                fs::remove_file(&target)?;
                fs::write(&target, b"other writer")?;
            }
            Ok(trash)
        });
        assert_eq!(report.completed_file_count(), failed);
        assert_eq!(report.failed_file_count(), 1);
        assert_eq!(report.files[failed].status, DeletionStatus::Failed);
        assert!(
            report.files[failed + 1..]
                .iter()
                .all(|r| r.status == DeletionStatus::NotAttempted)
        );
        for (i, photo) in photos.iter().enumerate() {
            assert_eq!(photo.path.exists(), i >= failed);
            assert_eq!(
                payloads.join(photo.path.file_name().unwrap()).exists(),
                i < failed
            );
        }
        assert_eq!(fs::read_dir(&info).unwrap().count(), failed + 1);
        assert_eq!(
            fs::read(info.join(format!("{failed:03}.jpg.trashinfo"))).unwrap(),
            b"other writer"
        );
    }

    #[test]
    fn future_reservation_error_is_reported_at_its_own_file() {
        use crate::deletion::DeletionStatus;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let photos = batch(&root, 5);
        let plan = DeletionPlan::prepare(&photos, DeletionMode::SystemTrash).unwrap();
        let report = execute_in(&plan, |file| {
            if file.path == photos[2].path {
                bail!("fixture unavailable");
            }
            Ok(fixture_trash(&root))
        });
        assert_eq!(report.completed_file_count(), 2);
        assert_eq!(report.files[2].status, DeletionStatus::Failed);
        assert_eq!(report.files[3].status, DeletionStatus::NotAttempted);
        assert!(photos[2..].iter().all(|p| p.path.exists()));
        assert_eq!(fs::read_dir(root.join("Trash/info")).unwrap().count(), 2);
    }

    #[test]
    fn sync_failure_leaves_the_source_and_later_photos_in_place() {
        use crate::deletion::DeletionStatus;
        use std::os::unix::fs::OpenOptionsExt;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let photos = batch(&root, RESTORE_WINDOW + 4);
        let plan = DeletionPlan::prepare(&photos, DeletionMode::SystemTrash).unwrap();
        let report = execute_in(&plan, |file| {
            let mut trash = fixture_trash(&root);
            if file.path == photos[2].path {
                // An O_PATH directory supports openat and unlinkat, but fails
                // fsync after the restore record itself has been written.
                trash.info = File::options()
                    .read(true)
                    .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
                    .open(root.join("Trash/info"))?;
            }
            Ok(trash)
        });
        assert_eq!(report.completed_file_count(), 2);
        assert_eq!(report.failed_file_count(), 1);
        assert!(
            report.files[2]
                .error
                .as_deref()
                .unwrap()
                .contains("Sync Trash restore directory")
        );
        assert!(
            report.files[3..]
                .iter()
                .all(|f| f.status == DeletionStatus::NotAttempted)
        );
        assert!(photos[2..].iter().all(|p| p.path.exists()));
        assert_eq!(fs::read_dir(root.join("Trash/info")).unwrap().count(), 2);
        assert_eq!(fs::read_dir(root.join("Trash/files")).unwrap().count(), 2);
    }

    #[test]
    fn repeated_trash_reservations_use_one_probe_per_name_across_windows() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut names = Reservations::default();
        for index in 0..RESTORE_WINDOW * 3 {
            let dir = root.join(format!("shoot-{index}"));
            fs::create_dir(&dir).unwrap();
            let path = dir.join("photo.jpg");
            fs::write(&path, index.to_string()).unwrap();
            let plan = planned(&path);
            let file = &plan.files[0];
            let trash = fixture_trash(&root);
            assert!(Reservations::for_files(&plan.files).is_none());
            let record = names.reserve(file, &trash).unwrap().sync().unwrap();
            assert_eq!(record.attempt, index);
            assert_eq!(names.probes, index + 1);
            assert!(
                record
                    .try_publish(file, &open_parent(&path).unwrap(), &trash)
                    .unwrap()
            );
        }
    }

    #[test]
    fn trash_reservations_recheck_external_gaps_including_orphan_payloads() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("a.jpg");
        fs::write(&path, b"fixture").unwrap();
        let plan = planned(&path);
        let file = &plan.files[0];
        let trash = fixture_trash(&root);
        let orphan = root.join("Trash/files/a.jpg");
        let external = root.join("Trash/info/a.jpg.2.trashinfo");
        fs::write(&orphan, b"orphan").unwrap();
        fs::write(&external, b"other writer").unwrap();
        let mut names = Reservations::default();
        let mut records = Vec::new();
        for number in [1, 3, 4, 5] {
            let record = names.reserve(file, &trash).unwrap();
            assert_eq!(record.attempt, number);
            records.push(record);
        }
        assert_eq!(names.probes, 2 + 3 * 3);
        assert!(!root.join("Trash/info/a.jpg.trashinfo").exists());
        assert_eq!(fs::read(&orphan).unwrap(), b"orphan");
        fs::remove_file(orphan).unwrap();
        let first = names.reserve(file, &trash).unwrap();
        assert_eq!(first.attempt, 0);
        assert_eq!(fs::read(&external).unwrap(), b"other writer");
        fs::remove_file(external).unwrap();
        let gap = names.reserve(file, &trash).unwrap();
        assert_eq!(gap.attempt, 2);
        assert_eq!(names.reserve(file, &trash).unwrap().attempt, 6);
        assert_eq!(fs::read(&path).unwrap(), b"fixture");
    }

    #[test]
    fn changing_either_trash_directory_discards_the_previous_hints() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        let path = root.join("a.jpg");
        fs::write(&path, b"fixture").unwrap();
        let plan = planned(&path);
        let file = &plan.files[0];
        let mut trash = fixture_trash(&root);
        let alternate = fixture_trash(&other);
        let mut names = Reservations::default();
        let first = names.reserve(file, &trash).unwrap();
        assert_eq!(first.attempt, 0);
        trash.files = alternate.files;
        let second = names.reserve(file, &trash).unwrap();
        assert_eq!(second.attempt, 1);
        assert_eq!(names.probes, 3); // 0, then a fresh check of 0 and 1.
        trash.info = alternate.info;
        let third = names.reserve(file, &trash).unwrap();
        assert_eq!(third.attempt, 0);
        assert_eq!(names.probes, 4);
        assert!(root.join("Trash/info/a.jpg.trashinfo").is_file());
        assert!(other.join("Trash/info/a.jpg.trashinfo").is_file());
    }

    #[test]
    fn trash_reservations_match_exact_truncated_bytes_and_keep_the_attempt_cap() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let trash = fixture_trash(&root);
        let mut names = Reservations::default();
        let mut held = Vec::new();
        for (byte, suffix, attempt) in [(0xff, "1.jpg", 0), (0xff, "2.jpg", 1), (0xfe, "3.jpg", 0)]
        {
            let mut bytes = vec![b'x'; 179];
            bytes.push(byte);
            bytes.extend_from_slice(suffix.as_bytes());
            let path = root.join(OsStr::from_bytes(&bytes));
            fs::write(&path, b"fixture").unwrap();
            let plan = planned(&path);
            let record = names.reserve(&plan.files[0], &trash).unwrap();
            assert_eq!(record.attempt, attempt);
            assert_eq!(&record.target.as_bytes()[..180], &bytes[..180]);
            assert_eq!(record.source.as_bytes(), bytes);
            held.push(record);
        }
        assert_eq!(names.probes, 3);
        let mut attempts = candidates(&[0..2, 3..MAX_ATTEMPTS - 1]).collect::<Vec<_>>();
        assert_eq!(&attempts[..2], &[2, MAX_ATTEMPTS - 1]);
        attempts.sort_unstable();
        assert!(attempts.into_iter().eq(0..MAX_ATTEMPTS));
    }

    #[test]
    fn identical_names_from_separate_folders_keep_their_own_restore_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let photos: Vec<_> = (0..RESTORE_WINDOW + 3)
            .map(|index| {
                let dir = root.join(format!("shoot-{index:03}"));
                fs::create_dir(&dir).unwrap();
                let path = dir.join("photo.jpg");
                fs::write(&path, index.to_string()).unwrap();
                Photo {
                    id: index as i64 + 1,
                    path,
                    ..Default::default()
                }
            })
            .collect();
        let plan = DeletionPlan::prepare(&photos, DeletionMode::SystemTrash).unwrap();
        assert!(Reservations::for_files(&plan.files).is_some());
        let report = execute_in(&plan, |_| Ok(fixture_trash(&root)));
        assert!(report.is_success(), "{report:?}");
        for (i, photo) in photos.iter().enumerate() {
            let name = if i == 0 {
                "photo.jpg".to_owned()
            } else {
                format!("photo.jpg.{i}")
            };
            let info =
                fs::read_to_string(root.join(format!("Trash/info/{name}.trashinfo"))).unwrap();
            assert!(info.contains(&format!("Path={}\n", encoded_path(&photo.path))));
            assert_eq!(
                fs::read_to_string(root.join("Trash/files").join(name)).unwrap(),
                i.to_string()
            );
            assert!(!photo.path.exists());
        }
    }

    #[test]
    fn late_collision_releases_first_name_and_rechecks_keepers_on_retry() {
        use crate::deletion::DeletionStatus;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let photos = batch(&root, 3);
        let plan = crate::duplicates::prepare_cleanup(vec![photos.clone()])
            .unwrap()
            .into_system_trash();
        let info = root.join("Trash/info/001.jpg.trashinfo");
        let other = root.join("Trash/files/001.jpg");
        let report = execute_in(&plan, |file| {
            let trash = fixture_trash(&root);
            if file.path == photos[1].path && info.exists() {
                fs::write(&other, b"another payload")?;
                fs::remove_file(&photos[0].path)?;
            }
            Ok(trash)
        });
        assert_eq!(report.files[0].status, DeletionStatus::Failed);
        assert_eq!(report.files[1].status, DeletionStatus::NotAttempted);
        assert_eq!(fs::read(other).unwrap(), b"another payload");
        assert_eq!(fs::read_dir(root.join("Trash/info")).unwrap().count(), 0);
        assert!(photos[1..].iter().all(|p| p.path.exists()));
    }

    #[test]
    fn queued_restore_record_must_keep_its_name_and_exact_bytes() {
        for change in ["missing", "edit", "symlink"] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let photos = batch(&root, 1);
            let plan = planned(&photos[0].path);
            let trash = fixture_trash(&root);
            let record = Reservation::new(&plan.files[0], &trash, 0)
                .unwrap()
                .sync()
                .unwrap();
            let info = root.join("Trash/info/000.jpg.trashinfo");
            match change {
                "edit" => fs::write(&info, vec![b'!'; record.body.len()]).unwrap(),
                "symlink" => {
                    fs::remove_file(&info).unwrap();
                    symlink(&photos[0].path, &info).unwrap();
                }
                _ => fs::remove_file(&info).unwrap(),
            }
            assert!(
                record
                    .try_publish(&plan.files[0], &File::open(&root).unwrap(), &trash)
                    .is_err()
            );
            assert_eq!(fs::read(&photos[0].path).unwrap(), b"fixture");
            assert_eq!(fs::read_dir(root.join("Trash/files")).unwrap().count(), 0);
            assert_eq!(info.is_symlink(), change == "symlink");
        }
    }

    #[test]
    fn mismatched_volume_cannot_receive_a_reservation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let wrong = fs::metadata(&root).unwrap().dev() ^ 1;
        assert!(volume_trash(&root, wrong).is_err());
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    #[ignore]
    fn bench_trash_200_files() {
        let temporary = tempfile::tempdir_in(
            std::env::var_os("SHADOWROOM_INDEX_BENCH_DIR").unwrap_or_else(|| "/tmp".into()),
        )
        .unwrap();
        for (round, variant) in [0, 1, 2, 2, 1, 0].into_iter().enumerate() {
            let root = temporary.path().join(format!("round-{round}"));
            fs::create_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let photos = batch(&root, 200);
            let plan = DeletionPlan::prepare(&photos, DeletionMode::SystemTrash).unwrap();
            let trash = fixture_trash(&root);
            let started = std::time::Instant::now();
            if variant == 2 {
                let report = execute_in(&plan, |_| Ok(fixture_trash(&root)));
                assert!(report.is_success());
                eprintln!(
                    "BENCH trash 200 files, queued restore syncs: {:?}",
                    started.elapsed()
                );
                continue;
            }
            let per_file = variant == 0;
            let mut pending = PendingSyncs::default();
            let report = plan.execute_with(|file, parent| {
                move_to_trash(file, parent, &trash)?;
                if per_file {
                    let _ = trash.files.sync_all();
                    let _ = parent.sync_all();
                } else {
                    pending.push(trash.files.try_clone()?);
                    pending.push(parent.try_clone()?);
                }
                Ok(())
            });
            pending.sync();
            assert!(report.is_success());
            eprintln!(
                "BENCH trash 200 files, {}: {:?}",
                if per_file {
                    "per-file directory syncs"
                } else {
                    "batched directory syncs"
                },
                started.elapsed()
            );
        }
    }
    #[test]
    fn collisions_preserve_existing_payloads_and_metadata_and_encoded_paths_restore() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let path = root.join(OsString::from_vec(b"photo %\n\xff.jpg".to_vec()));
        fs::write(&path, b"first photo").unwrap();
        let trash = fixture_trash(&root);
        let plan = planned(&path);
        move_to_trash(&plan.files[0], &open_parent(&path).unwrap(), &trash).unwrap();
        fs::write(&path, b"second photo").unwrap();
        let second = planned(&path);
        move_to_trash(&second.files[0], &open_parent(&path).unwrap(), &trash).unwrap();
        let basename = path.file_name().unwrap();
        assert_eq!(
            fs::read(root.join("Trash/files").join(basename)).unwrap(),
            b"first photo"
        );
        let mut second_name = basename.to_os_string();
        second_name.push(".1");
        assert_eq!(
            fs::read(root.join("Trash/files").join(&second_name)).unwrap(),
            b"second photo"
        );
        let mut info_name = second_name.clone();
        info_name.push(".trashinfo");
        let info = fs::read_to_string(root.join("Trash/info").join(info_name)).unwrap();
        assert!(info.starts_with("[Trash Info]\n"));
        assert!(info.contains(&format!("Path={}\n", encoded_path(&path))));
        assert!(info.contains("photo%20%25%0A%FF.jpg"));
        let date = info
            .lines()
            .find_map(|line| line.strip_prefix("DeletionDate="))
            .unwrap();
        chrono::NaiveDateTime::parse_from_str(date, "%Y-%m-%dT%H:%M:%S").unwrap();
        fs::rename(root.join("Trash/files").join(second_name), &path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second photo");
    }

    #[test]
    fn orphan_payload_collision_is_not_overwritten() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let trash = fixture_trash(&root);
        fs::write(root.join("Trash/files/a.jpg"), b"existing orphan").unwrap();
        fs::write(root.join("a.jpg"), b"new photo").unwrap();
        let plan = planned(&root.join("a.jpg"));
        let queued = Reservation::new(&plan.files[0], &trash, 0).unwrap();
        assert!(!root.join("Trash/info/a.jpg.trashinfo").exists());
        assert!(root.join("Trash/info/a.jpg.1.trashinfo").exists());
        drop(queued);
        move_to_trash(
            &plan.files[0],
            &open_parent(&root.join("a.jpg")).unwrap(),
            &trash,
        )
        .unwrap();
        assert_eq!(
            fs::read(root.join("Trash/files/a.jpg")).unwrap(),
            b"existing orphan"
        );
        assert_eq!(
            fs::read(root.join("Trash/files/a.jpg.1")).unwrap(),
            b"new photo"
        );
        assert!(!root.join("Trash/info/a.jpg.trashinfo").exists());
    }

    #[test]
    fn changed_source_fails_without_removing_it_or_leaving_metadata() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let path = root.join("a.jpg");
        fs::write(&path, b"original").unwrap();
        let plan = planned(&path);
        fs::write(&path, b"changed source").unwrap();
        let trash = fixture_trash(&root);
        assert!(move_to_trash(&plan.files[0], &open_parent(&path).unwrap(), &trash).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"changed source");
        assert_eq!(fs::read_dir(root.join("Trash/info")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(root.join("Trash/files")).unwrap().count(), 0);
    }

    #[test]
    fn unsafe_and_symlink_trash_directories_are_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        fs::create_dir(root.join("other")).unwrap();
        symlink(root.join("other"), root.join("Trash")).unwrap();
        assert!(open_trash(&File::open(&root).unwrap(), OsStr::new("Trash"), None).is_err());
        fs::remove_file(root.join("Trash")).unwrap();
        fs::create_dir(root.join("Trash")).unwrap();
        fs::set_permissions(root.join("Trash"), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(open_trash(&File::open(&root).unwrap(), OsStr::new("Trash"), None).is_err());
        assert_eq!(fs::read_dir(root.join("other")).unwrap().count(), 0);
        fs::set_permissions(root.join("Trash"), fs::Permissions::from_mode(0o700)).unwrap();
        symlink(root.join("other"), root.join("Trash/files")).unwrap();
        assert!(open_trash(&File::open(&root).unwrap(), OsStr::new("Trash"), None).is_err());
    }

    #[test]
    fn trusted_data_home_symlinks_work_without_allowing_symlink_trash_storage() {
        let temporary = tempfile::tempdir().unwrap();
        let real = temporary.path().join("actual-home");
        fs::create_dir(&real).unwrap();
        let alias = temporary.path().join("home-alias");
        symlink(&real, &alias).unwrap();
        let data = directory_tree(&alias.join(".local/share")).unwrap();
        let actual = fs::metadata(real.join(".local/share")).unwrap();
        assert_eq!(data.metadata().unwrap().ino(), actual.ino());
        open_trash(&data, OsStr::new("Trash"), None).unwrap();
        assert!(real.join(".local/share/Trash/info").is_dir());
        let actual_trash = real.join(".local/share/Trash");
        fs::rename(&actual_trash, real.join("saved-trash")).unwrap();
        symlink(real.join("saved-trash"), &actual_trash).unwrap();
        assert!(open_trash(&data, OsStr::new("Trash"), None).is_err());
    }

    #[test]
    fn sticky_shared_volume_trash_and_private_fallback_use_relative_restore_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let uid = unsafe { libc::geteuid() };
        fs::create_dir(root.join(".Trash")).unwrap();
        fs::set_permissions(root.join(".Trash"), fs::Permissions::from_mode(0o1777)).unwrap();
        let trash = volume_trash(&root, root.metadata().unwrap().dev()).unwrap();
        let source = root.join("a.jpg");
        fs::write(&source, b"photo").unwrap();
        let plan = planned(&source);
        move_to_trash(&plan.files[0], &open_parent(&source).unwrap(), &trash).unwrap();
        let info =
            fs::read_to_string(root.join(format!(".Trash/{uid}/info/a.jpg.trashinfo"))).unwrap();
        assert!(info.contains("\nPath=a.jpg\n"));
        fs::set_permissions(root.join(".Trash"), fs::Permissions::from_mode(0o777)).unwrap();
        volume_trash(&root, root.metadata().unwrap().dev()).unwrap();
        assert!(root.join(format!(".Trash-{uid}/files")).is_dir());
        fs::remove_dir_all(root.join(".Trash")).unwrap();
        symlink(root.join(format!(".Trash-{uid}")), root.join(".Trash")).unwrap();
        volume_trash(&root, root.metadata().unwrap().dev()).unwrap();
    }

    #[test]
    fn nested_and_escaped_mount_points_choose_the_exact_volume() {
        let mounts = b"1 0 0:1 / / rw - ext4 /dev/root rw\n2 1 0:2 / /media/photo\\040drive rw - vfat /dev/sdb rw\n3 2 0:3 / /media/photo\\040drive/nested rw - ext4 /dev/sdc rw\n";
        assert_eq!(
            mount_point(Path::new("/media/photo drive/nested/a.jpg"), mounts).unwrap(),
            Path::new("/media/photo drive/nested")
        );
        assert_eq!(
            mount_point(Path::new("/media/photo driver/a.jpg"), mounts).unwrap(),
            Path::new("/")
        );
    }
}
