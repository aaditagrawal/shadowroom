//! Explicit, frozen plans for removing local photo groups from disk.
//!
//! OS Trash uses FreeDesktop storage on Linux and native services on macOS,
//! and never falls back to permanent deletion. Plans capture identities before confirmation
//! and revalidate them before making changes; directories are never removed.
use crate::{kernels::files as kernel, model::Photo};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[cfg(target_os = "linux")]
mod linux_trash;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletionMode {
    SystemTrash,
    Permanent,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeletionFile {
    pub path: PathBuf,
    pub kind: String,
    pub photo_ids: Vec<i64>,
    #[serde(skip)]
    identity: Identity,
    #[serde(skip)]
    parent_identity: Identity,
    #[serde(skip)]
    pub(crate) confirmation_hash: Option<blake3::Hash>,
    #[serde(skip)]
    catalog_paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeletionPlan {
    pub mode: DeletionMode,
    pub photo_ids: Vec<i64>,
    pub files: Vec<DeletionFile>,
    pub source_directories: Vec<PathBuf>,
    /// Ambiguous stem sidecars remain with unselected sibling media.
    pub preserved_shared_sidecars: Vec<PathBuf>,
    #[serde(skip)]
    cleanup: Option<Arc<CleanupGuard>>,
}

/// A duplicate cleanup retains its keepers through the existing Trash queue.
/// No file handles or database locks are held while the user confirms.
#[derive(Debug)]
struct CleanupGuard {
    retained: Vec<DeletionFile>,
    by_keeper: HashMap<i64, Vec<usize>>,
    keep_for: HashMap<i64, i64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletionStatus {
    Completed,
    Failed,
    NotAttempted,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeletionFileResult {
    pub path: PathBuf,
    pub photo_ids: Vec<i64>,
    pub status: DeletionStatus,
    pub error: Option<String>,
    #[serde(skip)]
    catalog_paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeletionReport {
    pub mode: DeletionMode,
    pub photo_ids: Vec<i64>,
    pub files: Vec<DeletionFileResult>,
    pub error: Option<String>,
    pub catalog_error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Identity {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    ctime: (i64, i64),
}
impl Identity {
    fn from(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(unix)]
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
    fn same_directory(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.device == other.device && self.inode == other.inode
        }
        #[cfg(not(unix))]
        {
            self == other
        }
    }
}

impl DeletionPlan {
    /// Only explicit local photo records are accepted. Related XMP/AAE and
    /// camera sidecars follow the ingest grouping rules; unrelated files stay.
    pub fn prepare(photos: &[Photo], mode: DeletionMode) -> Result<Self> {
        Self::prepare_inner(photos, mode, None)
    }
    pub(crate) fn prepare_duplicates(
        photos: &[Photo],
        unknown_edits: &mut HashSet<i64>,
    ) -> Result<Self> {
        Self::prepare_inner(photos, DeletionMode::SystemTrash, Some(unknown_edits))
    }
    fn prepare_inner(
        photos: &[Photo],
        mode: DeletionMode,
        mut unknown_edits: Option<&mut HashSet<i64>>,
    ) -> Result<Self> {
        ensure!(!photos.is_empty(), "Select photos before deleting");
        let mut files = BTreeMap::<PathBuf, DeletionFile>::new();
        let mut photo_ids = BTreeSet::new();
        let mut directories = BTreeSet::new();
        let mut sidecars = SidecarCache {
            inspect_unknown: unknown_edits.is_some(),
            ..Default::default()
        };
        let mut media_members = Vec::new();
        let mut included_media = BTreeSet::new();
        let mut folder = CanonicalFolder::default();
        for photo in photos {
            photo.require_local("Deleting files")?;
            ensure!(photo.id > 0, "A deletion plan requires catalog photo IDs");
            ensure!(
                photo_ids.insert(photo.id),
                "Duplicate photo ID {}",
                photo.id
            );
            for (index, path) in std::iter::once(&photo.path)
                .chain(photo.companion_path.iter())
                .enumerate()
            {
                let canonical = folder.file(path)?;
                let parent = canonical
                    .parent()
                    .context("Photo has no parent directory")?;
                directories.insert(parent.to_path_buf());
                included_media.insert(canonical.clone());
                media_members.push((
                    photo.id,
                    path.clone(),
                    canonical,
                    if index == 0 { "original" } else { "companion" },
                ));
            }
        }
        folder.check_path()?;
        let mut directory = PlanDirectory::default();
        for (id, catalog_path, path, kind) in media_members {
            add_file(&mut files, &mut directory, &path, kind, id)?;
            let file = files.get_mut(&path).expect("Just inserted photo file");
            if !file.catalog_paths.contains(&catalog_path) {
                file.catalog_paths.push(catalog_path);
            }
            for related in sidecars.related(&path, &included_media)? {
                add_file(&mut files, &mut directory, &related, "sidecar", id)?;
            }
            if let Some(ids) = &mut unknown_edits
                && sidecars.has_unknown_edits(&path)
            {
                ids.insert(id);
            }
        }
        directory.check_path()?;
        // Protect the viewable original if an earlier member fails. Every file
        // is revalidated before the first move, then again at its own operation.
        let mut files: Vec<_> = files.into_values().collect();
        files.sort_by(|a, b| {
            let priority = |file: &DeletionFile| match file.kind.as_str() {
                "sidecar" => 0,
                "companion" => 1,
                _ => 2,
            };
            priority(a)
                .cmp(&priority(b))
                .then_with(|| a.path.cmp(&b.path))
        });
        Ok(Self {
            mode,
            photo_ids: photo_ids.into_iter().collect(),
            files,
            source_directories: directories.into_iter().collect(),
            preserved_shared_sidecars: sidecars.preserved.into_iter().collect(),
            cleanup: None,
        })
    }

    /// Partition one frozen snapshot, so the files compared by the duplicate
    /// worker are exactly the ones authorized for the system Trash.
    pub(crate) fn protect_keepers(mut self, keep_for: HashMap<i64, i64>) -> Result<Self> {
        ensure!(
            self.mode == DeletionMode::SystemTrash,
            "Duplicate cleanup requires system Trash"
        );
        ensure!(
            !keep_for.is_empty(),
            "No safe duplicate copies to move to Trash"
        );
        let mut retained = Vec::new();
        let mut by_keeper = HashMap::<i64, Vec<usize>>::new();
        let mut shared: BTreeSet<_> = std::mem::take(&mut self.preserved_shared_sidecars)
            .into_iter()
            .collect();
        let mut discard = Vec::new();
        let mut directories = BTreeSet::new();
        #[cfg(unix)]
        let mut identities = HashSet::new();
        for file in self.files {
            #[cfg(unix)]
            ensure!(
                identities.insert((file.identity.device, file.identity.inode)),
                "Duplicate files have overlapping identities: {}",
                file.path.display()
            );
            ensure!(
                file.kind == "sidecar" || file.photo_ids.len() == 1,
                "Duplicate photos have overlapping media"
            );
            let selected = file
                .photo_ids
                .iter()
                .filter(|id| keep_for.contains_key(id))
                .count();
            if selected == file.photo_ids.len() && !shared.contains(&file.path) {
                directories.insert(file.path.parent().context("File has no folder")?.to_owned());
                discard.push(file);
            } else {
                if selected > 0 {
                    ensure!(
                        file.kind == "sidecar",
                        "Duplicate photos have overlapping media"
                    );
                    shared.insert(file.path.clone());
                }
                for id in &file.photo_ids {
                    by_keeper.entry(*id).or_default().push(retained.len());
                }
                retained.push(file);
            }
        }
        ensure!(
            keep_for
                .values()
                .all(|id| by_keeper.contains_key(id) && !keep_for.contains_key(id)),
            "Duplicate keeper missing from the plan"
        );
        self.photo_ids.retain(|id| keep_for.contains_key(id));
        self.source_directories = directories.into_iter().collect();
        self.preserved_shared_sidecars = shared.into_iter().collect();
        self.files = discard;
        self.cleanup = Some(Arc::new(CleanupGuard {
            retained,
            by_keeper,
            keep_for,
        }));
        self.validate_cleanup()?;
        Ok(self)
    }

    /// Check inode and nanosecond change time, falling back to hashes for
    /// coarse filesystems. Directory changes include newly created sidecars.
    pub(crate) fn validate_cleanup(&self) -> Result<()> {
        let guard = self
            .cleanup
            .as_ref()
            .context("Missing duplicate cleanup safeguards")?;
        ensure!(
            self.mode == DeletionMode::SystemTrash,
            "Duplicate cleanup requires system Trash"
        );
        for file in guard.retained.iter().chain(&self.files) {
            validate_snapshot(file, true)?;
        }
        Ok(())
    }
    pub fn file_count(&self) -> usize {
        self.files.len()
    }
    pub fn photo_count(&self) -> usize {
        self.photo_ids.len()
    }
    pub fn destination_description(&self) -> &'static str {
        match self.mode {
            DeletionMode::SystemTrash => "Operating system Trash (recover using your file manager)",
            DeletionMode::Permanent => "Permanently deleted; bypasses Trash and cannot be undone",
        }
    }
    pub fn failure_report(&self, error: String) -> DeletionReport {
        DeletionReport {
            mode: self.mode,
            photo_ids: self.photo_ids.clone(),
            files: self
                .files
                .iter()
                .map(|file| DeletionFileResult {
                    path: file.path.clone(),
                    photo_ids: file.photo_ids.clone(),
                    status: DeletionStatus::NotAttempted,
                    error: None,
                    catalog_paths: file.catalog_paths.clone(),
                })
                .collect(),
            error: Some(error),
            catalog_error: None,
        }
    }
    pub fn execute(&self) -> DeletionReport {
        match self.mode {
            #[cfg(target_os = "linux")]
            DeletionMode::SystemTrash => linux_trash::execute(self),
            #[cfg(not(target_os = "linux"))]
            DeletionMode::SystemTrash => self.execute_with(|file, _| system_trash(&file.path)),
            DeletionMode::Permanent => {
                self.execute_with(|file, parent| remove_regular_at(parent, &file.path))
            }
        }
    }
    fn execute_with(
        &self,
        mut remove: impl FnMut(&DeletionFile, &File) -> Result<()>,
    ) -> DeletionReport {
        self.execute_prepared(|_| Ok(()), |file, parent, ()| remove(file, parent))
    }

    fn validate_operation(&self, file: &DeletionFile) -> Result<File> {
        let parent = validate(file)?;
        if let Some(guard) = &self.cleanup {
            // A long queue may outlive a keeper. Recheck just this copy's
            // keepers before every attempt to move it.
            for id in &file.photo_ids {
                let keeper = guard.keep_for.get(id).context("Missing duplicate keeper")?;
                for &i in &guard.by_keeper[keeper] {
                    validate(&guard.retained[i])?;
                }
            }
        }
        Ok(parent)
    }

    /// Preparation may stage restore records after the entire plan passes
    /// preflight. Revalidate the source and its keepers *after* any wait for
    /// those records. Only the ordered remove step can move a photo.
    fn execute_prepared<T>(
        &self,
        mut prepare: impl FnMut(&[DeletionFile]) -> Result<T>,
        mut remove: impl FnMut(&DeletionFile, &File, T) -> Result<()>,
    ) -> DeletionReport {
        let mut report = self.failure_report(String::new());
        report.error = None;
        if self.cleanup.is_some()
            && let Err(error) = self.validate_cleanup()
        {
            report.error = Some(format!(
                "Duplicate cleanup cancelled before changing files: {error:#}"
            ));
            return report;
        }
        // Duplicate preflight above already checked every target as well as
        // the keepers. Always recheck individual files at mutation time.
        if self.cleanup.is_none() {
            for (index, file) in self.files.iter().enumerate() {
                if let Err(error) = validate(file) {
                    let error = format!("Deletion cancelled before changing files: {error:#}");
                    report.files[index].status = DeletionStatus::Failed;
                    report.files[index].error = Some(error.clone());
                    report.error = Some(error);
                    return report;
                }
            }
        }
        for (index, file) in self.files.iter().enumerate() {
            let outcome = prepare(&self.files[index..]).and_then(|prepared| {
                let parent = self.validate_operation(file)?;
                remove(file, &parent, prepared)
            });
            match outcome {
                Ok(()) => report.files[index].status = DeletionStatus::Completed,
                Err(error) => {
                    let error = format!("Could not remove {}: {error:#}", file.path.display());
                    report.files[index].status = DeletionStatus::Failed;
                    report.files[index].error = Some(error.clone());
                    report.error = Some(error);
                    break;
                }
            }
        }
        report
    }
}
impl DeletionReport {
    pub fn removed_paths(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .filter(|file| file.status == DeletionStatus::Completed)
            .map(|file| file.path.clone())
            .collect()
    }
    pub(crate) fn removed_catalog_paths(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .filter(|file| file.status == DeletionStatus::Completed)
            .flat_map(|file| std::iter::once(&file.path).chain(file.catalog_paths.iter()))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    pub fn completed_file_count(&self) -> usize {
        self.files
            .iter()
            .filter(|file| file.status == DeletionStatus::Completed)
            .count()
    }
    pub fn failed_file_count(&self) -> usize {
        self.files
            .iter()
            .filter(|file| file.status == DeletionStatus::Failed)
            .count()
    }
    pub fn is_success(&self) -> bool {
        self.error.is_none()
            && self.catalog_error.is_none()
            && self.completed_file_count() == self.files.len()
    }
}

/// Reuse only a parent already expressed as its own canonical path. Resolve
/// relative paths and legacy aliases afresh. Each leaf still gets an lstat.
#[derive(Default)]
pub(crate) struct CanonicalFolder(Option<(PathBuf, Identity)>);

impl CanonicalFolder {
    /// A cached parent must still be the same real directory at its
    /// original path. In particular an ancestor may have become a symlink
    /// without changing the device and inode of the directory it leads to.
    pub(crate) fn check_path(&self) -> Result<()> {
        if let Some((parent, saved)) = &self.0 {
            ensure!(
                parent.canonicalize()? == *parent
                    && saved.same_directory(&Identity::from(&fs::symlink_metadata(parent)?)),
                "Photo folder changed during preparation: {}",
                parent.display()
            );
        }
        Ok(())
    }

    pub(crate) fn file(&mut self, path: &Path) -> Result<PathBuf> {
        ensure!(!path.as_os_str().is_empty(), "Photo path is empty");
        let filename = path.file_name().context("Photo path has no filename")?;
        // Resolve legitimate ancestor aliases once, before showing confirmation.
        // The final component must remain a regular file, never a followed symlink.
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if self
            .0
            .as_ref()
            .is_none_or(|(last, _)| last.as_os_str() != parent.as_os_str())
        {
            self.check_path()?;
            let real = parent
                .canonicalize()
                .with_context(|| format!("Find photo folder {}", parent.display()))?;
            let metadata = fs::symlink_metadata(&real)?;
            ensure!(
                metadata.is_dir(),
                "Photo folder changed: {}",
                real.display()
            );
            self.0 = Some((real, Identity::from(&metadata)));
        }
        let (parent, _) = self.0.as_ref().expect("folder resolved");
        let path = parent.join(filename);
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "Not a regular photo file: {}",
            path.display()
        );
        Ok(path)
    }
}

/// At most one descriptor, scoped to *preparing* a confirmation. Verify its
/// path again when leaving the directory. Execution always walks from / anew.
#[derive(Default)]
struct PlanDirectory(Option<(PathBuf, File)>);

impl PlanDirectory {
    fn check_path(&self) -> Result<()> {
        if let Some((path, directory)) = &self.0 {
            let current = open_parent(path)?;
            ensure!(
                Identity::from(&directory.metadata()?)
                    .same_directory(&Identity::from(&current.metadata()?)),
                "Photo folder changed during confirmation: {}",
                path.display()
            );
        }
        Ok(())
    }

    fn open(&mut self, path: &Path) -> Result<&File> {
        if self
            .0
            .as_ref()
            .is_none_or(|(last, _)| last.parent() != path.parent())
        {
            self.check_path()?;
            self.0 = Some((path.into(), open_parent(path)?));
        }
        Ok(&self.0.as_ref().expect("directory opened").1)
    }
}
fn add_file(
    files: &mut BTreeMap<PathBuf, DeletionFile>,
    directory: &mut PlanDirectory,
    path: &Path,
    kind: &str,
    id: i64,
) -> Result<()> {
    if let Some(file) = files.get_mut(path) {
        if !file.photo_ids.contains(&id) {
            file.photo_ids.push(id);
        }
        // A file explicitly catalogued as an original must be processed last.
        if kind == "original" {
            file.kind = kind.into();
        }
        return Ok(());
    }
    let parent = directory.open(path)?;
    let metadata = regular_metadata_at(parent, path)?;
    let parent_identity = Identity::from(&parent.metadata()?);
    files.insert(
        path.into(),
        DeletionFile {
            path: path.into(),
            kind: kind.into(),
            photo_ids: vec![id],
            identity: Identity::from(&metadata),
            parent_identity,
            confirmation_hash: None,
            catalog_paths: Vec::new(),
        },
    );
    Ok(())
}
/// Sidecars that belong to a media file, shared with batch renaming.
#[derive(Default)]
pub(crate) struct SidecarCache {
    indexes: HashMap<PathBuf, kernel::SidecarIndex>,
    // Folders the kernel did not take.
    directories: HashMap<PathBuf, DirectoryEntries>,
    pub(crate) preserved: BTreeSet<PathBuf>,
    inspect_unknown: bool,
}
#[derive(Default)]
struct DirectoryEntries {
    sidecars: BTreeMap<Vec<u8>, Vec<PathBuf>>,
    media: BTreeMap<Vec<u8>, Vec<PathBuf>>,
    unknown: HashSet<Vec<u8>>,
}
impl SidecarCache {
    fn has_unknown_edits(&self, path: &Path) -> bool {
        if let Some(index) = path.parent().and_then(|p| self.indexes.get(p))
            && let Some(name) = path.file_name()
            && let Some(found) = index.find(name)
        {
            return found.unknown;
        }
        let Some(entries) = path.parent().and_then(|p| self.directories.get(p)) else {
            return true;
        };
        [path.file_name(), path.file_stem()]
            .into_iter()
            .flatten()
            .any(|name| {
                entries
                    .unknown
                    .contains(&name.as_encoded_bytes().to_ascii_lowercase())
            })
    }
    /// Reads a folder into an index. `None` leaves the folder to the Rust version.
    fn index(&mut self, parent: &Path) -> Result<Option<&kernel::SidecarIndex>> {
        if self.directories.contains_key(parent) || !kernel::available() {
            return Ok(None);
        }
        if !self.indexes.contains_key(parent) {
            let mut names = kernel::List::default();
            let mut photos = Vec::new();
            for entry in fs::read_dir(parent)
                .with_context(|| format!("Read photo folder {}", parent.display()))?
            {
                let name = entry?.file_name();
                photos.push(u8::from(crate::indexer::is_photo(Path::new(&name))));
                names.push(&[name.as_encoded_bytes()]);
            }
            let Some(index) = kernel::SidecarIndex::new(names, photos, self.inspect_unknown) else {
                return Ok(None);
            };
            self.indexes.insert(parent.into(), index);
        }
        Ok(self.indexes.get(parent))
    }
    pub(crate) fn related(
        &mut self,
        media: &Path,
        included: &BTreeSet<PathBuf>,
    ) -> Result<Vec<PathBuf>> {
        let parent = media.parent().context("Photo has no parent directory")?;
        if let Some(name) = media.file_name()
            && let Some(index) = self.index(parent)?
            && let Some(found) = index.find(name)
        {
            let path = |i: usize| parent.join(index.name(i));
            let shared = found.sidecars.iter().any(|&(_, by_stem)| by_stem)
                && found.siblings.iter().any(|&i| !included.contains(&path(i)));
            let (kept, related): (Vec<_>, Vec<_>) = found
                .sidecars
                .into_iter()
                .partition(|&(_, by_stem)| by_stem && shared);
            let related = related.into_iter().map(|(i, _)| path(i)).collect();
            let kept: Vec<_> = kept.into_iter().map(|(i, _)| path(i)).collect();
            self.preserved.extend(kept);
            return Ok(related);
        }
        if !self.directories.contains_key(parent) {
            let mut entries = DirectoryEntries::default();
            for entry in fs::read_dir(parent)
                .with_context(|| format!("Read photo folder {}", parent.display()))?
            {
                let entry = entry?;
                let photo = crate::indexer::is_photo(&entry.path());
                if photo {
                    if let Some(stem) = entry.path().file_stem() {
                        entries
                            .media
                            .entry(stem.as_encoded_bytes().to_ascii_lowercase())
                            .or_default()
                            .push(entry.path());
                    }
                }
                if entry
                    .path()
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        ["xmp", "aae", "thm", "wav", "mp3", "log", "lrv"]
                            .iter()
                            .any(|known| extension.eq_ignore_ascii_case(known))
                    })
                {
                    entries
                        .sidecars
                        .entry(entry.file_name().as_encoded_bytes().to_ascii_lowercase())
                        .or_default()
                        .push(entry.path());
                } else if self.inspect_unknown && !photo {
                    // Never move a camera or editor-specific attachment we
                    // do not understand (for example .dop or .ORF.pp3).
                    if let Some(stem) = entry.path().file_stem() {
                        entries
                            .unknown
                            .insert(stem.as_encoded_bytes().to_ascii_lowercase());
                    }
                }
            }
            self.directories.insert(parent.into(), entries);
        }
        let mut names = BTreeSet::new();
        for base in [media.file_stem(), media.file_name()].into_iter().flatten() {
            let shared = Some(base) == media.file_stem()
                && self.directories[parent]
                    .media
                    .get(&base.as_encoded_bytes().to_ascii_lowercase())
                    .is_some_and(|paths| paths.iter().any(|path| !included.contains(path)));
            for extension in ["xmp", "aae", "thm", "wav", "mp3", "log", "lrv"] {
                let mut name = base.to_os_string();
                name.push(".");
                name.push(extension);
                let name = name.as_encoded_bytes().to_ascii_lowercase();
                if shared {
                    if let Some(paths) = self.directories[parent].sidecars.get(&name) {
                        self.preserved.extend(paths.iter().cloned());
                    }
                } else {
                    names.insert(name);
                }
            }
        }
        let mut related = Vec::new();
        for name in names {
            if let Some(paths) = self.directories[parent].sidecars.get(&name) {
                related.extend(paths.iter().cloned());
            }
        }
        related.sort();
        Ok(related)
    }
}
fn validate(file: &DeletionFile) -> Result<File> {
    validate_snapshot(file, false)
}
fn validate_snapshot(file: &DeletionFile, check_directory_changes: bool) -> Result<File> {
    let parent = open_parent(&file.path)?;
    let current_parent = Identity::from(&parent.metadata()?);
    ensure!(
        if check_directory_changes {
            file.parent_identity == current_parent
        } else {
            file.parent_identity.same_directory(&current_parent)
        },
        "Photo folder changed since confirmation: {}",
        file.path.display()
    );
    let current = Identity::from(&regular_metadata_at(&parent, &file.path)?);
    ensure!(
        current == file.identity,
        "File changed since confirmation: {}",
        file.path.display()
    );
    if let Some(expected) = file.confirmation_hash {
        ensure!(
            crate::duplicates::confirmation_digest(&file.path)? == expected,
            "File content changed since confirmation: {}",
            file.path.display()
        );
    }
    Ok(parent)
}

#[cfg(unix)]
fn open_parent(path: &Path) -> Result<File> {
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    };
    ensure!(path.is_absolute(), "Deletion paths must be absolute");
    let mut directory = File::open("/")?;
    for component in path.parent().context("File has no parent")?.components() {
        match component {
            Component::RootDir => continue,
            Component::Normal(name) => {
                let name = std::ffi::CString::new(name.as_bytes())?;
                // SAFETY: directory and name stay alive; the returned descriptor
                // is immediately owned. O_NOFOLLOW rejects swapped path links.
                let descriptor = unsafe {
                    libc::openat(
                        directory.as_raw_fd(),
                        name.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if descriptor < 0 {
                    return Err(std::io::Error::last_os_error())
                        .context("Open unchanged photo directory");
                }
                directory = unsafe { File::from_raw_fd(descriptor) };
            }
            _ => bail!("Deletion path contains an invalid component"),
        }
    }
    Ok(directory)
}
#[cfg(not(unix))]
fn open_parent(_path: &Path) -> Result<File> {
    bail!("File deletion is unsupported on this platform")
}

#[cfg(unix)]
fn regular_metadata_at(parent: &File, path: &Path) -> Result<fs::Metadata> {
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    };
    let filename =
        std::ffi::CString::new(path.file_name().context("File has no name")?.as_bytes())?;
    // SAFETY: the parent descriptor and filename are valid; opening a FIFO or
    // symlink cannot block or follow its target before checking the file type.
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            filename.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("Open unchanged file {}", path.display()));
    }
    let file = unsafe { File::from_raw_fd(descriptor) };
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "Not a regular file: {}", path.display());
    Ok(metadata)
}
#[cfg(not(unix))]
fn regular_metadata_at(_parent: &File, path: &Path) -> Result<fs::Metadata> {
    Ok(fs::symlink_metadata(path)?)
}

#[cfg(unix)]
fn remove_regular_at(parent: &File, path: &Path) -> Result<()> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    let filename =
        std::ffi::CString::new(path.file_name().context("File has no name")?.as_bytes())?;
    // SAFETY: both inputs are valid. Flags=0 unlinks one file; it never traverses
    // or recursively removes a directory, even if a replacement races the UI.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), filename.as_ptr(), 0) } != 0 {
        return Err(std::io::Error::last_os_error()).context("Permanently delete file");
    }
    Ok(())
}
#[cfg(not(unix))]
fn remove_regular_at(_parent: &File, _path: &Path) -> Result<()> {
    bail!("Permanent deletion is unsupported on this platform")
}

#[cfg(target_os = "macos")]
fn system_trash(path: &Path) -> Result<()> {
    system_trash_with_destination(path).map(|_| ())
}
#[cfg(target_os = "macos")]
fn system_trash_with_destination(path: &Path) -> Result<Option<PathBuf>> {
    use objc2_foundation::{NSFileManager, NSURL};
    // Foundation performs the move directly. Typed Objective-C ownership and
    // autoreleasing out-parameters avoid scripting-bridge lifetime problems;
    // no Finder automation permission or external interpreter is involved.
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::from_file_path(path).context("Invalid operating system Trash file URL")?;
        let mut destination = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, Some(&mut destination))
            .map_err(|error| {
                anyhow::anyhow!(
                    "Operating system Trash: {}; no permanent-delete fallback was used",
                    error.localizedDescription()
                )
            })?;
        // A successful move stays successful even if Foundation omits the
        // optional resulting URL; never report it as a failed/unmoved source.
        Ok(destination.and_then(|url| url.to_file_path()))
    })
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn system_trash(_path: &Path) -> Result<()> {
    bail!("Operating system Trash is unsupported on this platform")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernels::files::testing;

    fn sidecar_answers(
        media: &[PathBuf],
        included: &BTreeSet<PathBuf>,
        inspect_unknown: bool,
    ) -> (Vec<(Vec<PathBuf>, bool)>, BTreeSet<PathBuf>) {
        let mut cache = SidecarCache {
            inspect_unknown,
            ..Default::default()
        };
        let found = media
            .iter()
            .map(|path| {
                let related = cache.related(path, included).unwrap();
                (related, cache.has_unknown_edits(path))
            })
            .collect();
        (found, cache.preserved)
    }

    #[test]
    fn sidecar_index_matches_the_rust_rules() {
        let mut rng = testing::random(5);
        let parts = [
            "a", "A", "b", "é", ".", ".", ".", "xmp", "XMP", "Aae", "thm", "log", "jpg", "CR3",
            "cr3", "JPG", "pp3", "dop", " ", "mp4", "wav", "-1",
        ];
        for _ in 0..400 {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().canonicalize().unwrap();
            let mut names = BTreeSet::new();
            for _ in 0..rand::Rng::random_range(&mut rng, 1..50) {
                let name = testing::join(&mut rng, &parts, 6);
                if !name.is_empty() && name.trim_matches('.') != "" {
                    names.insert(name);
                }
            }
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::ffi::OsStrExt;
                for name in [&b"\xffa.jpg"[..], b"\xffA.xmp", b"\xffa.jpg.XMP", b"a.\xff"] {
                    fs::write(dir.join(std::ffi::OsStr::from_bytes(name)), "").unwrap();
                }
            }
            for name in &names {
                fs::write(dir.join(name), "").unwrap();
            }
            let media: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            let included = media
                .iter()
                .filter(|_| rand::Rng::random_bool(&mut rng, 0.7))
                .cloned()
                .collect();
            for inspect in [false, true] {
                testing::same(|| sidecar_answers(&media, &included, inspect));
            }
        }
    }

    #[test]
    #[ignore = "compare the kernel with Rust using --release --ignored --nocapture"]
    fn benchmark_sidecar_index() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        for (photos, xmp) in [(2_000, true), (16_000, false)] {
            let dir = dir.join(photos.to_string());
            fs::create_dir(&dir).unwrap();
            let mut media = Vec::new();
            for i in 0..photos {
                let path = dir.join(format!("IMG_{i:05}.CR3"));
                fs::write(&path, "").unwrap();
                if xmp {
                    fs::write(dir.join(format!("IMG_{i:05}.xmp")), "").unwrap();
                }
                media.push(path);
            }
            for selected in [1, photos] {
                let media = &media[..selected];
                let included = media.iter().cloned().collect();
                testing::time(
                    &format!("sidecars of {selected} in {photos} photos, XMP {xmp}"),
                    15,
                    || sidecar_answers(media, &included, false),
                );
            }
        }
    }

    fn photo(path: &Path) -> Photo {
        Photo {
            id: 1,
            path: path.into(),
            ..Default::default()
        }
    }
    fn write(path: &Path) {
        fs::write(path, b"disposable fixture").unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn prepared_directory_rechecks_its_path_and_never_follows_new_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let a = root.join("photos");
        let b = root.join("original");
        fs::create_dir(&a).unwrap();
        let file = a.join("image.jpg");
        write(&file);
        let mut folder = CanonicalFolder::default();
        let mut pinned = PlanDirectory::default();
        assert_eq!(folder.file(&file).unwrap(), file);
        let link = a.join("linked.jpg");
        symlink(&file, &link).unwrap();
        assert!(folder.file(&link).is_err());
        assert!(regular_metadata_at(pinned.open(&file).unwrap(), &file).is_ok());
        assert!(regular_metadata_at(pinned.open(&link).unwrap(), &link).is_err());
        pinned.check_path().unwrap();
        fs::rename(&a, &b).unwrap();
        symlink(&b, &a).unwrap();
        // Even a second valid leaf under the new alias cannot be approved.
        write(&b.join("next.jpg"));
        folder.file(&a.join("next.jpg")).unwrap();
        assert!(folder.check_path().is_err());
        assert!(folder.file(&b.join("next.jpg")).is_err());
        assert!(pinned.check_path().is_err());
        fs::remove_file(&a).unwrap();
        fs::create_dir(&a).unwrap();
        write(&file);
        assert!(folder.check_path().is_err());
        assert!(pinned.check_path().is_err());
        assert!(pinned.open(&b.join("image.jpg")).is_err());
    }

    #[test]
    fn duplicate_cleanup_rechecks_bytes_when_timestamps_cannot_distinguish_a_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let keeper = root.join("keeper.jpg");
        let copy = root.join("copy.jpg");
        write(&keeper);
        write(&copy);
        let mut extra = photo(&copy);
        extra.id = 2;
        let mut plan = crate::duplicates::prepare_cleanup(vec![vec![photo(&keeper), extra]])
            .unwrap()
            .into_system_trash();
        let frozen = &mut Arc::get_mut(plan.cleanup.as_mut().unwrap())
            .unwrap()
            .retained[0];
        frozen.confirmation_hash = Some(blake3::hash(b"disposable fixture"));
        fs::write(&keeper, b"disposable fixturE").unwrap();
        // Simulate a volume that returns identical metadata for both writes.
        frozen.identity = Identity::from(&fs::metadata(&keeper).unwrap());
        let report = plan.execute_with(|_, _| panic!("no mutations before a full preflight"));
        assert!(report.error.unwrap().contains("content changed"));
        assert!(copy.exists());
    }

    #[test]
    fn duplicate_trash_preflight_guards_keepers_and_refuses_permanent_mode() {
        use crate::duplicates::prepare_cleanup;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut photos = Vec::new();
        for id in 1..=4 {
            let path = root.join(format!("{id}.NEF"));
            let companion = root.join(format!("{id}.JPG"));
            for file in [&path, &companion] {
                write(file);
            }
            photos.push(Photo {
                id,
                path,
                companion_path: Some(companion),
                ..Default::default()
            });
        }
        let groups = vec![photos[..2].to_vec(), photos[2..].to_vec()];
        let plan = prepare_cleanup(groups).unwrap();
        let mut trash = plan.clone().into_system_trash();
        assert_eq!(trash.mode, DeletionMode::SystemTrash);
        assert_eq!(trash.photo_ids, [2, 4]);
        assert_eq!(trash.files.len(), 4);
        assert!(
            trash
                .files
                .iter()
                .all(|f| f.photo_ids == [2] || f.photo_ids == [4])
        );
        trash.mode = DeletionMode::Permanent;
        let never = |_: &DeletionFile, _: &File| -> Result<()> { panic!("unsafe operation") };
        assert!(!trash.execute_with(never).is_success());
        trash.mode = DeletionMode::SystemTrash;
        let keeper = photos[2].companion_path.as_ref().unwrap();
        let modified = fs::metadata(keeper).unwrap().modified().unwrap();
        fs::write(keeper, b"disposable fixturE").unwrap();
        File::options()
            .write(true)
            .open(keeper)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(plan.validate().is_err());
        let report = trash.execute_with(never);
        assert!(!report.is_success());
        assert_eq!(report.completed_file_count(), 0);
        assert!(
            photos
                .iter()
                .all(|p| p.path.is_file() && p.companion_path.as_ref().unwrap().is_file())
        );
    }

    #[test]
    fn duplicate_cleanup_rechecks_its_keeper_before_each_operation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let photos: Vec<_> = (1..=3)
            .map(|id| {
                let path = root.join(format!("{id}.jpg"));
                write(&path);
                Photo {
                    id,
                    path,
                    ..Default::default()
                }
            })
            .collect();
        let keeper = photos[0].path.clone();
        let plan = crate::duplicates::prepare_cleanup(vec![photos])
            .unwrap()
            .into_system_trash();
        let mut calls = 0;
        let report = plan.execute_with(|_, _| {
            calls += 1;
            fs::rename(&keeper, keeper.with_extension("moved"))?;
            Ok(())
        });
        assert_eq!(calls, 1);
        assert_eq!(report.completed_file_count(), 1);
        assert!(!report.is_success());
    }

    #[test]
    fn duplicate_cleanup_rechecks_the_keeper_after_preparing_restore_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let photos = (1..=2)
            .map(|id| {
                let path = root.join(format!("{id}.jpg"));
                write(&path);
                Photo {
                    id,
                    path,
                    ..Default::default()
                }
            })
            .collect();
        let plan = crate::duplicates::prepare_cleanup(vec![photos])
            .unwrap()
            .into_system_trash();
        let report = plan.execute_prepared(
            |_| {
                fs::rename(root.join("1.jpg"), root.join("moved.jpg"))?;
                Ok(())
            },
            |_, _, ()| panic!("the retained photo changed during preparation"),
        );
        assert_eq!(report.failed_file_count(), 1);
        assert_eq!(report.completed_file_count(), 0);
        assert!(root.join("moved.jpg").exists());
        assert!(root.join("2.jpg").exists());
    }
    #[test]
    fn permanent_deletion_includes_pair_and_case_insensitive_sidecars_only() {
        let dir = tempfile::tempdir().unwrap();
        // macOS exposes the temporary directory through /var -> /private/var.
        // Deletion plans deliberately report canonical physical paths.
        let root = dir.path().canonicalize().unwrap();
        let raw = root.join("IMG_0123.NEF");
        let jpeg = root.join("img_0123.JPG");
        let xmp = root.join("Img_0123.XMP");
        let extension_xmp = root.join("IMG_0123.NEF.xmp");
        let audio = root.join("IMG_0123.WAV");
        let unrelated = root.join("IMG_0124.xmp");
        for path in [&raw, &jpeg, &xmp, &extension_xmp, &audio, &unrelated] {
            write(path);
        }
        let mut photo = photo(&raw);
        photo.companion_path = Some(jpeg.clone());
        let plan = DeletionPlan::prepare(&[photo], DeletionMode::Permanent).unwrap();
        assert_eq!(plan.photo_count(), 1);
        assert_eq!(plan.file_count(), 5);
        assert_eq!(plan.files.last().unwrap().path, raw);
        let report = plan.execute();
        assert!(report.is_success(), "{report:?}");
        for path in [&raw, &jpeg, &xmp, &extension_xmp, &audio] {
            assert!(!path.exists());
        }
        assert_eq!(fs::read(unrelated).unwrap(), b"disposable fixture");
    }
    #[test]
    fn changed_or_missing_members_cancel_every_file_before_the_first_operation() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("a.nef");
        let jpeg = dir.path().join("a.jpg");
        write(&raw);
        write(&jpeg);
        let mut p = photo(&raw);
        p.companion_path = Some(jpeg.clone());
        let plan = DeletionPlan::prepare(&[p.clone()], DeletionMode::Permanent).unwrap();
        fs::rename(&jpeg, dir.path().join("previous.jpg")).unwrap();
        write(&jpeg);
        let report = plan.execute();
        assert!(!report.is_success());
        assert_eq!(report.completed_file_count(), 0);
        assert!(raw.exists());
        assert!(jpeg.exists());
        let plan = DeletionPlan::prepare(&[p], DeletionMode::Permanent).unwrap();
        fs::remove_file(&jpeg).unwrap();
        let report = plan.execute();
        assert_eq!(report.completed_file_count(), 0);
        assert!(raw.exists());
    }
    #[test]
    fn partial_failure_reports_precise_completed_paths_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let raw = root.join("a.nef");
        let jpeg = root.join("a.jpg");
        let sidecar = root.join("a.xmp");
        for path in [&raw, &jpeg, &sidecar] {
            write(path);
        }
        let mut p = photo(&raw);
        p.companion_path = Some(jpeg.clone());
        let plan = DeletionPlan::prepare(&[p], DeletionMode::SystemTrash).unwrap();
        let mut calls = 0;
        let report = plan.execute_with(|file, _| {
            calls += 1;
            if calls == 2 {
                bail!("fixture unavailable volume");
            }
            fs::remove_file(&file.path)?;
            Ok(())
        });
        assert_eq!(report.removed_paths(), vec![sidecar]);
        assert_eq!(report.failed_file_count(), 1);
        assert_eq!(report.files[2].status, DeletionStatus::NotAttempted);
        assert!(raw.exists());
        assert!(jpeg.exists());
    }
    #[cfg(unix)]
    #[test]
    fn symlink_files_and_replaced_parent_directories_are_never_followed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let other = dir.path().join("other");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&other).unwrap();
        let a = source.join("a.jpg");
        let b = other.join("a.jpg");
        write(&a);
        write(&b);
        let plan = DeletionPlan::prepare(&[photo(&a)], DeletionMode::Permanent).unwrap();
        fs::rename(&source, dir.path().join("old-source")).unwrap();
        symlink(&other, &source).unwrap();
        let report = plan.execute();
        assert_eq!(report.completed_file_count(), 0);
        assert!(b.exists());
        assert!(
            DeletionPlan::prepare(
                &[photo(&dir.path().join("old-source/a.jpg"))],
                DeletionMode::Permanent
            )
            .is_ok()
        );
        assert!(dir.path().join("old-source/a.jpg").exists());
        assert!(b.exists());
    }
    #[cfg(unix)]
    #[test]
    fn final_symlink_and_non_regular_sidecar_are_rejected_at_planning() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.jpg");
        write(&target);
        let link = dir.path().join("link.jpg");
        symlink(&target, &link).unwrap();
        assert!(DeletionPlan::prepare(&[photo(&link)], DeletionMode::Permanent).is_err());
        fs::create_dir(dir.path().join("target.xmp")).unwrap();
        assert!(DeletionPlan::prepare(&[photo(&target)], DeletionMode::Permanent).is_err());
        assert!(target.exists());
    }
    #[test]
    fn shared_stem_sidecars_stay_with_unselected_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let raw = root.join("a.nef");
        let other = root.join("a.cr3");
        let shared = root.join("a.XMP");
        let specific = root.join("a.NEF.xmp");
        for path in [&raw, &other, &shared, &specific] {
            write(path);
        }
        let plan = DeletionPlan::prepare(&[photo(&raw)], DeletionMode::Permanent).unwrap();
        assert_eq!(plan.file_count(), 2);
        assert_eq!(plan.preserved_shared_sidecars, vec![shared.clone()]);
        assert!(plan.execute().is_success());
        assert!(other.exists());
        assert!(shared.exists());
        assert!(!specific.exists());
    }
    #[test]
    fn selecting_every_sibling_removes_one_deduplicated_shared_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let raw = root.join("a.nef");
        let other = root.join("a.cr3");
        let shared = root.join("a.xmp");
        for path in [&raw, &other, &shared] {
            write(path);
        }
        let a = photo(&raw);
        let mut b = photo(&other);
        b.id = 2;
        let plan = DeletionPlan::prepare(&[a, b], DeletionMode::Permanent).unwrap();
        assert!(plan.preserved_shared_sidecars.is_empty());
        assert_eq!(plan.file_count(), 3);
        assert_eq!(
            plan.files
                .iter()
                .find(|file| file.path == shared)
                .unwrap()
                .photo_ids,
            vec![1, 2]
        );
        assert!(plan.execute().is_success());
        assert!(!shared.exists());
    }
    #[cfg(unix)]
    #[test]
    fn legacy_catalog_paths_through_directory_aliases_reconcile_after_canonical_deletion() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let real = root.join("real");
        let alias = root.join("alias");
        fs::create_dir(&real).unwrap();
        symlink(&real, &alias).unwrap();
        let path = alias.join("a.jpg");
        write(&path);
        let catalog = crate::catalog::Catalog::open(&root.join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: path.clone(),
                ..Default::default()
            }])
            .unwrap();
        let plan =
            DeletionPlan::prepare(&catalog.photos().unwrap(), DeletionMode::Permanent).unwrap();
        assert_eq!(plan.files[0].path, real.join("a.jpg"));
        let report = plan.execute();
        assert!(report.is_success());
        assert_eq!(report.removed_paths(), vec![real.join("a.jpg")]);
        catalog
            .reconcile_deleted_files(&report.removed_catalog_paths())
            .unwrap();
        assert!(catalog.photos().unwrap().is_empty());
    }
    #[test]
    fn remote_photos_and_duplicate_ids_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        write(&path);
        let p = photo(&path);
        assert!(DeletionPlan::prepare(&[p.clone(), p], DeletionMode::Permanent).is_err());
        let mut p = photo(&path);
        p.source = crate::model::PhotoSource::Remote(crate::model::RemoteSource {
            device_id: "fixture".into(),
            root_id: "r".into(),
            volume_id: "v".into(),
            relative_path: "a.jpg".into(),
            size_bytes: 1,
            modified_at: 0,
            companion_path: None,
            companion_size_bytes: 0,
            companion_modified_at: 0,
            available: true,
        });
        assert!(DeletionPlan::prepare(std::slice::from_ref(&p), DeletionMode::Permanent).is_err());
        let second = dir.path().join("b.jpg");
        write(&second);
        let mut other = photo(&second);
        other.id = 2;
        let err = crate::duplicates::prepare_cleanup(vec![vec![p, other]]).unwrap_err();
        assert!(err.to_string().contains("remote photos"));
        assert!(path.exists());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn system_trash_preserves_two_files_and_restore_metadata_in_isolated_xdg_home() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        fs::create_dir(root.join("home")).unwrap();
        fs::create_dir(root.join("data")).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "deletion::tests::isolated_system_trash_child",
                "--ignored",
                "--nocapture",
            ])
            .env("SHADOWROOM_TEST_TRASH_ROOT", &root)
            .env("HOME", root.join("home"))
            .env("XDG_DATA_HOME", root.join("data"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "native trash child failed: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let trashed = root.join("data/Trash");
        assert_eq!(
            fs::read(trashed.join("files/a.nef")).unwrap(),
            b"disposable fixture"
        );
        assert_eq!(
            fs::read(trashed.join("files/a.jpg")).unwrap(),
            b"disposable fixture"
        );
        for name in ["a.nef", "a.jpg"] {
            let info = fs::read_to_string(trashed.join(format!("info/{name}.trashinfo"))).unwrap();
            assert!(info.starts_with("[Trash Info]\n"));
            assert!(
                info.contains(&format!("Path={}/{}", root.display(), name)),
                "{info}"
            );
            assert!(info.contains("DeletionDate="));
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "Subprocess helper: parent test provides an isolated HOME and XDG_DATA_HOME"]
    fn isolated_system_trash_child() {
        let root = PathBuf::from(
            std::env::var_os("SHADOWROOM_TEST_TRASH_ROOT")
                .expect("Must be run by isolated trash parent test"),
        );
        assert_eq!(
            PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap()),
            root.join("data")
        );
        let raw = root.join("a.nef");
        let jpeg = root.join("a.jpg");
        write(&raw);
        write(&jpeg);
        let mut p = photo(&raw);
        p.companion_path = Some(jpeg);
        let plan = DeletionPlan::prepare(&[p], DeletionMode::SystemTrash).unwrap();
        let report = plan.execute();
        assert!(report.is_success(), "{report:?}");
        assert_eq!(report.completed_file_count(), 2);
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn system_trash_moves_two_files_and_restores_the_verified_native_destinations() {
        use objc2_foundation::{NSFileManager, NSURL};
        struct FixtureCleanup {
            source: PathBuf,
            destination: PathBuf,
            expected: Vec<u8>,
        }
        impl Drop for FixtureCleanup {
            fn drop(&mut self) {
                // Never leave a successful fixture move in the user's Trash
                // after a later assertion fails. Only restore our exact bytes,
                // and never overwrite another file at the source pathname.
                if fs::read(&self.destination).ok().as_deref() == Some(self.expected.as_slice())
                    && !self.source.exists()
                {
                    if fs::hard_link(&self.destination, &self.source).is_ok() {
                        let _ = fs::remove_file(&self.destination);
                    }
                }
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let unique = root.file_name().unwrap().to_string_lossy();
        for index in 0..2 {
            let source = root.join(format!(
                "shadowroom-trash-fixture-{unique}-{index} space ' café.jpg"
            ));
            let payload =
                format!("Disposable Shadowroom native Trash fixture {index}\n").into_bytes();
            fs::write(&source, &payload).unwrap();
            let destination = system_trash_with_destination(&source)
                .expect("Native Foundation Trash must succeed")
                .expect("Foundation should return the resulting URL when requested");
            let _cleanup = FixtureCleanup {
                source: source.clone(),
                destination: destination.clone(),
                expected: payload.clone(),
            };
            assert!(!source.exists());
            assert!(destination.is_absolute());
            assert_eq!(fs::read(&destination).unwrap(), payload);
            objc2::rc::autoreleasepool(|_| {
                let origin = NSURL::from_file_path(&destination).unwrap();
                let target = NSURL::from_file_path(&source).unwrap();
                NSFileManager::defaultManager()
                    .moveItemAtURL_toURL_error(&origin, &target)
                    .unwrap_or_else(|error| {
                        panic!("Restore verified fixture: {}", error.localizedDescription())
                    });
            });
            assert!(!destination.exists());
            assert_eq!(fs::read(&source).unwrap(), payload);
        }
        let missing = root.join("missing-shadowroom-trash-fixture.jpg");
        assert!(system_trash_with_destination(&missing).is_err());
        assert!(!missing.exists());
    }
}
