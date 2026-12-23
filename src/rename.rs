//! Batch renaming of catalogued local photos with the import naming templates.
//!
//! ```text
//! prepare (reads disk once) ─▶ plan (pure, per keystroke) ─▶ execute ─▶ report ─▶ undo_plan
//! ```
//!
//! [`prepare`] freezes each photo's files: the original, its RAW+JPEG companion
//! and the sidecars the deletion rules attach to it. [`plan`] expands the same
//! templates, tokens and presets as import and resolves every collision with a
//! deterministic `-N` suffix shared by the whole group, so pairs and sidecars
//! keep one name. [`RenamePlan::execute`] revalidates every file, never replaces
//! an existing entry, and rolls the whole batch back when any group fails. Its
//! [`RenameReport`] names the moves still in effect, for the catalog
//! ([`crate::catalog::Catalog::relocate_files`]) and for a one-step Undo.
use crate::{
    catalog::Catalog,
    deletion::{CanonicalFolder, SidecarCache},
    ingest::{IngestGroup, IngestOptions, SequenceState, SourceFile, naming},
    kernels::files::{self as kernel, NextName, Verdict},
    model::Photo,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::params;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// What a rename applies. Templates use the import tokens (`naming::TOKENS`).
#[derive(Clone, Debug, PartialEq)]
pub struct RenameOptions {
    pub file_template: String,
    /// Applied only with `move_folders`, relative to the photo's library or
    /// source folder, exactly as import applies it to the library root.
    pub folder_template: String,
    pub move_folders: bool,
    pub job_code: String,
    pub day_start_hour: u8,
    pub group_by_shoot_day: bool,
    /// `{import:…}` expands to this time (the rename's own date).
    pub now_ms: i64,
}

impl RenameOptions {
    fn uses_camera_identity(&self) -> bool {
        // Naming expands tokens once. Camera model and lens use the catalog.
        let needs_exif =
            |template: &str| template.contains("{make}") || template.contains("{serial}");
        needs_exif(&self.file_template) || (self.move_folders && needs_exif(&self.folder_template))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberKind {
    Original,
    Companion,
    Sidecar,
}

/// The identity a rename preserves: same inode, size and modification time.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}
impl Identity {
    fn of(path: &Path) -> Result<Self> {
        let metadata =
            fs::symlink_metadata(path).with_context(|| format!("Read {}", path.display()))?;
        ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "Not a regular file: {}",
            path.display()
        );
        Ok(Self::from(&metadata))
    }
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
        }
    }
}

#[derive(Clone, Debug)]
struct Member {
    /// Canonical location on disk.
    path: PathBuf,
    /// The path the catalog records, when it differs (a folder alias).
    catalog: PathBuf,
    kind: MemberKind,
    identity: Identity,
}

impl Member {
    fn check_identity(&self, found: Identity) -> Result<()> {
        ensure!(
            found == self.identity,
            "File changed since rename preparation: {}",
            self.path.display()
        );
        Ok(())
    }
}

// Overlapping preview revisions share one bounded read of each original.
type CameraPreview = OnceLock<Result<Box<IngestGroup>, String>>;

/// One photo's files, frozen by [`prepare`].
#[derive(Clone, Debug)]
pub struct RenameSource {
    pub photo_id: i64,
    /// Library or source folder the subfolder template starts from.
    pub root: PathBuf,
    group: IngestGroup,
    preview_camera: Option<CameraPreview>,
    /// Original first, then the companion, then sidecars.
    members: Vec<Member>,
}
impl RenameSource {
    pub fn path(&self) -> &Path {
        &self.members[0].path
    }
    pub fn file_count(&self) -> usize {
        self.members.len()
    }

    fn naming_group(&self, needs_camera: bool, on_disk: bool) -> Result<&IngestGroup> {
        let Some(camera) = self.preview_camera.as_ref().filter(|_| needs_camera) else {
            return Ok(&self.group);
        };
        let loaded = if on_disk {
            self.members[0].check_identity(Identity::of(self.path())?)?;
            camera.get_or_init(|| {
                self.read_camera_group()
                    .map_err(|error| format!("{error:#}"))
            })
        } else {
            camera
                .get()
                .context("Use plan_on_disk to load camera metadata for this preview")?
        };
        loaded
            .as_deref()
            .map_err(|message| anyhow::anyhow!("{message}"))
    }

    fn read_camera_group(&self) -> Result<Box<IngestGroup>> {
        let original = &self.members[0];
        let mut group = Box::new(self.group.clone());
        // As with eager preparation, missing or unreadable EXIF gives empty
        // tokens. Never take metadata from a replacement file.
        if let Ok(mut file) = crate::fsutil::open_regular(self.path()) {
            original.check_identity(Identity::from(&file.metadata()?))?;
            (group.make, group.serial) =
                camera_identity(crate::indexer::read_exif_from(self.path(), &mut file));
            original.check_identity(Identity::from(&file.metadata()?))?;
        }
        original.check_identity(Identity::of(self.path())?)?;
        Ok(group)
    }
}

#[derive(Clone, Debug, Default)]
pub struct RenameSources {
    /// Capture order (then path), which numbers `{seq_*}` and `{letter}`.
    pub sources: Vec<RenameSource>,
    /// Stem sidecars shared with an unselected photo stay where they are.
    pub kept_sidecars: Vec<PathBuf>,
    /// The folders subfolder templates are relative to.
    pub roots: Vec<PathBuf>,
}
impl RenameSources {
    pub fn file_count(&self) -> usize {
        self.sources.iter().map(RenameSource::file_count).sum()
    }
}

/// Reads each photo's files: canonical paths, sidecars, identities and the
/// camera make/serial the `{make}` and `{serial}` tokens need. `roots` are the
/// library and indexed source folders; the deepest one holding a photo is its
/// subfolder root (its own folder when none does).
pub fn prepare(photos: &[Photo], roots: &[PathBuf]) -> Result<RenameSources> {
    prepare_sources(photos, roots, false)
}

/// Desktop previews defer make/serial until the background disk planner
/// encounters a template that needs them. Public preparation stays eager.
pub(crate) fn prepare_for_preview(photos: &[Photo], roots: &[PathBuf]) -> Result<RenameSources> {
    prepare_sources(photos, roots, true)
}

fn prepare_sources(
    photos: &[Photo],
    roots: &[PathBuf],
    defer_camera: bool,
) -> Result<RenameSources> {
    ensure!(!photos.is_empty(), "Select photos before renaming");
    let mut ids = HashSet::new();
    let mut included = BTreeSet::new();
    let mut media = Vec::new();
    let mut folder = CanonicalFolder::default();
    for photo in photos {
        photo.require_local("Renaming files")?;
        ensure!(photo.id > 0, "Renaming requires catalog photo IDs");
        ensure!(ids.insert(photo.id), "Duplicate photo ID {}", photo.id);
        let original = folder.file(&photo.path)?;
        let companion = photo
            .companion_path
            .as_deref()
            .map(|path| folder.file(path))
            .transpose()?;
        included.insert(original.clone());
        included.extend(companion.iter().cloned());
        media.push((photo, original, companion));
    }
    folder.check_path()?;
    let mut roots: Vec<PathBuf> = roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .collect();
    roots.sort_by_key(|root| std::cmp::Reverse(root.components().count()));
    roots.dedup();
    let mut sidecars = SidecarCache::default();
    let mut claimed = BTreeSet::new();
    let mut used_roots = BTreeSet::new();
    let mut sources = Vec::new();
    for (photo, original, companion) in media {
        let mut members = vec![Member {
            identity: Identity::of(&original)?,
            catalog: photo.path.clone(),
            path: original.clone(),
            kind: MemberKind::Original,
        }];
        if let (Some(path), Some(catalog)) = (&companion, &photo.companion_path) {
            members.push(Member {
                identity: Identity::of(path)?,
                catalog: catalog.clone(),
                path: path.clone(),
                kind: MemberKind::Companion,
            });
        }
        let mut related = BTreeSet::new();
        for path in std::iter::once(&original).chain(companion.iter()) {
            for sidecar in sidecars.related(path, &included)? {
                // A sidecar two selected photos share follows the first.
                if claimed.insert(sidecar.clone()) {
                    related.insert(sidecar);
                }
            }
        }
        for path in related {
            members.push(Member {
                identity: Identity::of(&path)?,
                catalog: path.clone(),
                path,
                kind: MemberKind::Sidecar,
            });
        }
        let root = roots
            .iter()
            .find(|root| original.starts_with(root))
            .cloned()
            .or_else(|| original.parent().map(Path::to_path_buf))
            .context("Photo has no folder")?;
        used_roots.insert(root.clone());
        let (make, serial) = if defer_camera {
            Default::default()
        } else {
            camera_identity(crate::indexer::read_exif_bounded(&original))
        };
        let file = |member: &Member| SourceFile {
            path: member.path.clone(),
            size: member.identity.len,
            mtime_ns: member
                .identity
                .modified
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |time| time.as_nanos() as i64),
        };
        let group = IngestGroup {
            id: sources.len(),
            primary: file(&members[0]),
            companion: members
                .iter()
                .find(|m| m.kind == MemberKind::Companion)
                .map(file),
            sidecars: members
                .iter()
                .filter(|m| m.kind == MemberKind::Sidecar)
                .map(file)
                .collect(),
            kind: if crate::ingest::is_video(&original) {
                "video"
            } else {
                "photo"
            }
            .into(),
            capture_ms: photo.captured_at.unwrap_or(photo.modified_at),
            capture_kind: photo.capture_time_kind.clone(),
            photo: photo.clone(),
            make,
            serial,
            volume: String::new(),
            relative_path: PathBuf::new(),
            content_hash: None,
            seen: None,
            selected: true,
            warning: None,
        };
        sources.push(RenameSource {
            photo_id: photo.id,
            root,
            group,
            preview_camera: defer_camera.then(OnceLock::new),
            members,
        });
    }
    sources.sort_by(|a, b| {
        a.group
            .capture_ms
            .cmp(&b.group.capture_ms)
            .then_with(|| a.path().cmp(b.path()))
    });
    Ok(RenameSources {
        sources,
        kept_sidecars: sidecars.preserved.into_iter().collect(),
        roots: used_roots.into_iter().collect(),
    })
}

/// Make and body serial from the bounded EXIF header; empty when unreadable.
fn camera_identity(exif: Result<Option<exif::Exif>>) -> (String, String) {
    let Ok(Some(exif)) = exif else {
        return Default::default();
    };
    let text = |tag| {
        exif.get_field(tag, exif::In::PRIMARY)
            .and_then(|field| match &field.value {
                exif::Value::Ascii(values) => values.first().map(|value| {
                    String::from_utf8_lossy(value)
                        .trim_matches('\0')
                        .trim()
                        .to_string()
                }),
                _ => None,
            })
            .unwrap_or_default()
    };
    (text(exif::Tag::Make), text(exif::Tag::BodySerialNumber))
}

#[derive(Clone, Debug)]
pub struct FileMove {
    pub from: PathBuf,
    pub to: PathBuf,
    /// The catalog's record of `from`.
    pub catalog_from: PathBuf,
    pub kind: MemberKind,
    identity: Identity,
}

/// One photo whose files change name or folder.
#[derive(Clone, Debug)]
pub struct PlannedRename {
    pub photo_id: i64,
    /// The original's path before and after.
    pub from: PathBuf,
    pub to: PathBuf,
    /// A collision suffix (`-1`, `-2`, …) was added to the template's name.
    pub suffixed: bool,
    pub moves: Vec<FileMove>,
}

#[derive(Clone, Debug, Default)]
pub struct RenamePlan {
    pub groups: Vec<PlannedRename>,
    /// Photos whose files already have the planned names.
    pub unchanged: usize,
    /// Folders an earlier rename created, removed after an Undo when empty.
    cleanup_dirs: Vec<PathBuf>,
    pub undo: bool,
}
impl RenamePlan {
    pub fn file_count(&self) -> usize {
        self.groups.iter().map(|group| group.moves.len()).sum()
    }
    pub fn suffixed(&self) -> usize {
        self.groups.iter().filter(|group| group.suffixed).count()
    }
}

/// True when `target` holds an entry other than `source` itself (a case-only
/// rename on a case-insensitive volume finds the same file). Errors count as
/// occupied, so an unreadable folder is never overwritten.
pub fn occupied_on_disk(target: &Path, source: &Path) -> bool {
    match fs::symlink_metadata(target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
        Ok(found) => !fs::symlink_metadata(source).is_ok_and(|own| same_file(&found, &own)),
    }
}
#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}
#[cfg(not(unix))]
fn same_file(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    false
}

/// Consecutive positive suffixes already assigned to one member name, as
/// start -> exclusive end. Gaps matter: a JPEG alone can block a RAW pair,
/// and an occupied file may be a later source's own unchanged name.
#[derive(Default)]
struct ClaimedNumbers(BTreeMap<usize, usize>);

impl ClaimedNumbers {
    fn next(&self, number: usize) -> usize {
        self.0
            .range(..=number)
            .next_back()
            .map_or(number, |(_, &end)| number.max(end))
    }

    fn claim(&mut self, number: usize) {
        let end = self.0.remove(&(number + 1)).unwrap_or(number + 1);
        if let Some((_, left)) = self.0.range_mut(..number).next_back()
            && *left == number
        {
            *left = end;
        } else {
            self.0.insert(number, end);
        }
    }
}

/// Numbers for the folders of a batch, with and without regard to case.
struct NameTable {
    names: kernel::NameTable,
    exact: HashMap<PathBuf, (u32, u32)>,
    folded: HashMap<String, u32>,
    last: (PathBuf, (u32, u32)),
}
impl NameTable {
    fn new(sources: &RenameSources) -> Option<Self> {
        Some(Self {
            names: kernel::NameTable::new(sources.file_count())?,
            exact: HashMap::new(),
            folded: HashMap::new(),
            last: Default::default(),
        })
    }

    fn folder(&mut self, folder: &Path) -> (u32, u32) {
        if self.exact.is_empty() || self.last.0.as_os_str() != folder.as_os_str() {
            let (exact, folded) = (self.exact.len() as u32, self.folded.len() as u32);
            let known = *self.exact.entry(folder.into()).or_insert_with(|| {
                // Joining a name adds a slash only where one is missing.
                let name = folder.to_string_lossy();
                let name = name.trim_end_matches('/').to_lowercase();
                (*self.folded.entry(name).or_insert(folded), exact)
            });
            self.last = (folder.into(), known);
        }
        self.last.1
    }

    /// `None` when the kernel failed and the batch has to start again without it.
    fn reserve(
        &mut self,
        source: &RenameSource,
        folder: &Path,
        bases: &[(String, String)],
        targets: impl Fn(usize) -> Vec<PathBuf>,
        collision: &impl Fn(&Path, &Path) -> Option<Collision>,
    ) -> Result<Option<(Vec<PathBuf>, bool)>> {
        let (folded, exact) = self.folder(folder);
        self.names.photo(folded, exact, bases);
        let (mut number, mut verdict) = (0, Verdict::Start);
        loop {
            number = match self.names.next(number, verdict) {
                Some(NextName::Number(number)) => number,
                Some(NextName::Exhausted) => bail!("No free name for {}", source.path().display()),
                None => return Ok(None),
            };
            let chosen = targets(number as usize);
            let taken = chosen
                .iter()
                .zip(&source.members)
                .enumerate()
                .filter(|(_, (target, member))| *target != &member.path)
                .find_map(|(file, (target, member))| {
                    collision(target, &member.path).map(|kind| (file, kind))
                });
            verdict = match taken {
                None => {
                    return Ok(self.names.claim(number).map(|()| (chosen, number != 0)));
                }
                Some((_, Collision::Taken)) => Verdict::Taken,
                Some((file, Collision::Unowned)) => Verdict::Unowned(file),
            };
        }
    }
}

#[derive(Default)]
struct ReservedNames {
    table: Option<NameTable>,
    // Without the table:
    claimed: HashSet<String>,
    numbered: HashMap<(String, String), ClaimedNumbers>,
    // Unlike the batch's own reservations, disk entries are case-sensitive.
    blocked: HashMap<(PathBuf, String), ClaimedNumbers>,
}

enum Collision {
    // The target may be available to another member.
    Taken,
    // No selected file owns this disk entry, even through an alias.
    Unowned,
}

impl ReservedNames {
    /// Reserve the first free set of targets for the whole photo, including
    /// its companion and sidecars. Return whether they needed a shared suffix.
    /// `None` asks to start the batch again without the table.
    fn reserve(
        &mut self,
        source: &RenameSource,
        folder: &Path,
        stem: &str,
        collision: &impl Fn(&Path, &Path) -> Option<Collision>,
    ) -> Result<Option<(Vec<PathBuf>, bool)>> {
        // Members share the stem; a second member with the same extension
        // (rare) gets `.alternate-N`, as on import.
        let mut used = HashSet::new();
        let bases: Vec<(String, String)> = source
            .members
            .iter()
            .map(|member| {
                let suffix = naming::member_suffix(&member.path, &source.group);
                let mut base = stem.to_string();
                let mut alternate = 0;
                while source.members.len() > 1
                    && !used.insert(format!("{base}{suffix}").to_lowercase())
                {
                    alternate += 1;
                    base = format!("{stem}.alternate-{alternate}");
                }
                (base, suffix)
            })
            .collect();
        let targets = |number: usize| -> Vec<PathBuf> {
            bases
                .iter()
                .map(|(base, suffix)| {
                    folder.join(if number == 0 {
                        format!("{base}{suffix}")
                    } else {
                        format!("{base}-{number}{suffix}")
                    })
                })
                .collect()
        };
        if let Some(table) = &mut self.table {
            return table.reserve(source, folder, &bases, targets, collision);
        }
        let conflict =
            |paths: &[PathBuf]| {
                paths.iter().zip(&source.members).enumerate().find_map(
                    |(index, (target, member))| {
                        if self
                            .claimed
                            .contains(&target.to_string_lossy().to_lowercase())
                        {
                            Some((index, Collision::Taken))
                        } else if target == &member.path {
                            None
                        } else {
                            collision(target, &member.path).map(|kind| (index, kind))
                        }
                    },
                )
            };
        let mut chosen = targets(0);
        let suffixed = conflict(&chosen).is_some();
        if suffixed {
            // Keep the split at the number: shot-1.ARW.xmp and shot.ARW-1.xmp
            // have different blockers. Literal names like "shot-2" still
            // need to be checked against the full set of reservations.
            let keys: Vec<_> = bases
                .iter()
                .map(|(base, suffix)| {
                    let path = folder.join(base);
                    let folded = (path.to_string_lossy().to_lowercase(), suffix.to_lowercase());
                    (folded, (path, suffix.clone()))
                })
                .collect();
            let mut number = 1;
            loop {
                // A jump past one member’s range can land in another’s.
                let next = keys.iter().fold(number, |n, (folded, exact)| {
                    let n = self.numbered.get(folded).map_or(n, |taken| taken.next(n));
                    self.blocked.get(exact).map_or(n, |taken| taken.next(n))
                });
                if next != number {
                    number = next;
                    continue;
                }
                ensure!(
                    number <= 9999,
                    "No free name for {}",
                    source.path().display()
                );
                chosen = targets(number);
                match conflict(&chosen) {
                    None => break,
                    Some((_, Collision::Taken)) => {}
                    Some((index, Collision::Unowned)) => {
                        self.blocked
                            .entry(keys[index].1.clone())
                            .or_default()
                            .claim(number);
                    }
                }
                number += 1;
            }
            for (key, _) in keys {
                self.numbered.entry(key).or_default().claim(number);
            }
        }
        for target in &chosen {
            self.claimed.insert(target.to_string_lossy().to_lowercase());
        }
        Ok(Some((chosen, suffixed)))
    }
}

/// Expands the templates for every photo, in capture order. Pure apart from
/// `occupied(target, source)`, which can give different answers for each source.
/// Use [`prepare`] to freeze all token values for this API. Desktop sources
/// from [`crate::service::IoEvent::RenamePrepared`] use [`plan_on_disk`] to
/// load make and serial on first use.
pub fn plan(
    sources: &RenameSources,
    options: &RenameOptions,
    occupied: impl Fn(&Path, &Path) -> bool,
) -> Result<RenamePlan> {
    plan_with(sources, options, false, |target, source| {
        occupied(target, source).then_some(Collision::Taken)
    })
}

/// Plan against the filesystem, skipping known runs of occupied suffixes
/// for this preview only. Execution still revalidates all moves.
pub fn plan_on_disk(sources: &RenameSources, options: &RenameOptions) -> Result<RenamePlan> {
    #[cfg(unix)]
    return plan_with_metadata(sources, options, |path| fs::symlink_metadata(path));
    #[cfg(not(unix))]
    plan_with(sources, options, true, |target, source| {
        occupied_on_disk(target, source).then_some(Collision::Taken)
    })
}

#[cfg(unix)]
fn plan_with_metadata(
    sources: &RenameSources,
    options: &RenameOptions,
    metadata: impl Fn(&Path) -> std::io::Result<fs::Metadata>,
) -> Result<RenamePlan> {
    use std::os::unix::fs::MetadataExt;
    let owners: HashSet<_> = sources
        .sources
        .iter()
        .flat_map(|source| &source.members)
        .map(|member| (member.identity.device, member.identity.inode))
        .collect();
    plan_with(sources, options, true, |target, source| {
        match metadata(target) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(Collision::Taken),
            Ok(found) if !owners.contains(&(found.dev(), found.ino())) => Some(Collision::Unowned),
            Ok(found) => (!metadata(source).is_ok_and(|own| same_file(&found, &own)))
                .then_some(Collision::Taken),
        }
    })
}

fn plan_with(
    sources: &RenameSources,
    options: &RenameOptions,
    on_disk: bool,
    collision: impl Fn(&Path, &Path) -> Option<Collision>,
) -> Result<RenamePlan> {
    let mut names = ReservedNames {
        table: NameTable::new(sources),
        ..Default::default()
    };
    if let Some(plan) = plan_names(sources, options, on_disk, &collision, &mut names)? {
        return Ok(plan);
    }
    plan_names(
        sources,
        options,
        on_disk,
        &collision,
        &mut Default::default(),
    )?
    .context("Rename planning did not finish")
}

fn plan_names(
    sources: &RenameSources,
    options: &RenameOptions,
    on_disk: bool,
    collision: &impl Fn(&Path, &Path) -> Option<Collision>,
    names: &mut ReservedNames,
) -> Result<Option<RenamePlan>> {
    ensure!(options.day_start_hour <= 23, "Invalid day start");
    ensure!(options.job_code.len() <= 256, "Job code is too long");
    ensure!(
        !options.file_template.trim().is_empty(),
        "Enter a filename template"
    );
    let naming_options = IngestOptions {
        folder_template: options.folder_template.clone(),
        file_template: options.file_template.clone(),
        job_code: options.job_code.clone(),
        day_start_hour: options.day_start_hour,
        group_by_shoot_day: options.group_by_shoot_day,
        imported_at_ms: options.now_ms,
        ..IngestOptions::default()
    };
    let mut sequences = SequenceState::default();
    let mut seconds = HashMap::<i64, u64>::new();
    let mut result = RenamePlan::default();
    let needs_camera = options.uses_camera_identity();
    for (index, source) in sources.sources.iter().enumerate() {
        let letter = seconds
            .entry(source.group.capture_ms.div_euclid(1000))
            .or_default();
        let context = naming::Context {
            group: source.naming_group(needs_camera, on_disk)?,
            options: &naming_options,
            sequences: &sequences,
            session: index as u64,
            letter: *letter,
        };
        let folder = if options.move_folders {
            source
                .root
                .join(context.expand(&options.folder_template, true)?)
        } else {
            source
                .path()
                .parent()
                .context("Photo has no folder")?
                .to_path_buf()
        };
        let stem = context.expand(&options.file_template, false)?;
        let stem = stem.to_string_lossy();
        let Some((chosen, suffixed)) = names.reserve(source, &folder, &stem, collision)? else {
            return Ok(None);
        };
        sequences.stored += 1;
        *sequences
            .days
            .entry(naming::day_key(&source.group, options.day_start_hour))
            .or_default() += 1;
        *letter += 1;
        let moves: Vec<FileMove> = source
            .members
            .iter()
            .zip(chosen)
            .filter(|(member, target)| &member.path != target)
            .map(|(member, to)| FileMove {
                from: member.path.clone(),
                to,
                catalog_from: member.catalog.clone(),
                kind: member.kind,
                identity: member.identity.clone(),
            })
            .collect();
        if moves.is_empty() {
            result.unchanged += 1;
            continue;
        }
        let to = moves
            .iter()
            .find(|m| m.kind == MemberKind::Original)
            .map_or_else(|| source.path().to_path_buf(), |m| m.to.clone());
        // The original moves last, as deletion removes it last: a failure
        // part-way leaves the viewable file where the catalog expects it.
        let mut moves = moves;
        moves.sort_by_key(|m| match m.kind {
            MemberKind::Sidecar => 0,
            MemberKind::Companion => 1,
            MemberKind::Original => 2,
        });
        result.groups.push(PlannedRename {
            photo_id: source.photo_id,
            from: source.path().to_path_buf(),
            to,
            suffixed,
            moves,
        });
    }
    Ok(Some(result))
}

/// The moves of one photo that are in effect on disk.
#[derive(Clone, Debug)]
pub struct CompletedRename {
    pub photo_id: i64,
    pub moves: Vec<FileMove>,
}

#[derive(Clone, Debug, Default)]
pub struct RenameReport {
    pub undo: bool,
    /// Moves in effect: every planned move on success, nothing after a clean
    /// rollback, and whatever a failed rollback could not return.
    pub completed: Vec<CompletedRename>,
    /// Folders this rename created (an Undo removes them when empty).
    pub created_dirs: Vec<PathBuf>,
    pub error: Option<String>,
    pub rollback_errors: Vec<String>,
    pub catalog_error: Option<String>,
}
impl RenameReport {
    pub fn photo_count(&self) -> usize {
        self.completed.len()
    }
    pub fn file_count(&self) -> usize {
        self.completed.iter().map(|group| group.moves.len()).sum()
    }
    pub fn is_success(&self) -> bool {
        self.error.is_none() && self.catalog_error.is_none()
    }
    /// (catalog path, new path) for [`crate::catalog::Catalog::relocate_files`].
    pub fn catalog_moves(&self) -> Vec<(PathBuf, PathBuf)> {
        self.completed
            .iter()
            .flat_map(|group| group.moves.iter())
            .map(|m| (m.catalog_from.clone(), m.to.clone()))
            .collect()
    }
    /// The exact inverse: every move in effect, back to where it came from.
    /// Each file must still be the one this rename moved.
    pub fn undo_plan(&self) -> Result<RenamePlan> {
        ensure!(!self.completed.is_empty(), "Nothing to undo");
        let groups = self
            .completed
            .iter()
            .rev()
            .map(|group| {
                let moves: Vec<FileMove> = group
                    .moves
                    .iter()
                    .rev()
                    .map(|m| FileMove {
                        from: m.to.clone(),
                        to: m.from.clone(),
                        catalog_from: m.to.clone(),
                        kind: m.kind,
                        identity: m.identity.clone(),
                    })
                    .collect();
                let original = moves.iter().find(|m| m.kind == MemberKind::Original);
                PlannedRename {
                    photo_id: group.photo_id,
                    from: original.map_or_else(PathBuf::new, |m| m.from.clone()),
                    to: original.map_or_else(PathBuf::new, |m| m.to.clone()),
                    suffixed: false,
                    moves,
                }
            })
            .collect();
        Ok(RenamePlan {
            groups,
            unchanged: 0,
            cleanup_dirs: self.created_dirs.iter().rev().cloned().collect(),
            undo: true,
        })
    }
}

impl RenamePlan {
    /// Moves every group, never replacing an entry. Any failure rolls back
    /// the whole batch, so a rename either completes or changes nothing.
    pub fn execute(&self) -> RenameReport {
        self.execute_with(move_noreplace)
    }

    fn execute_with(&self, mut mover: impl FnMut(&Path, &Path) -> Result<()>) -> RenameReport {
        let mut report = RenameReport {
            undo: self.undo,
            ..RenameReport::default()
        };
        if let Some(error) = self
            .groups
            .iter()
            .flat_map(|group| group.moves.iter())
            .find_map(|m| validate(m).err())
        {
            report.error = Some(format!("No files were renamed: {error:#}"));
            return report;
        }
        let mut done: Vec<CompletedRename> = Vec::new();
        let mut created = Vec::new();
        for group in &self.groups {
            let mut moved = Vec::new();
            let outcome = (|| -> Result<()> {
                for m in &group.moves {
                    validate(m)?;
                    create_parents(&m.to, &mut created)?;
                    mover(&m.from, &m.to).with_context(|| {
                        format!("Rename {} to {}", m.from.display(), m.to.display())
                    })?;
                    moved.push(m.clone());
                }
                Ok(())
            })();
            if let Err(error) = outcome {
                done.push(CompletedRename {
                    photo_id: group.photo_id,
                    moves: moved,
                });
                // Newest first, so each file returns to a vacated name.
                for group in done.iter_mut().rev() {
                    let mut kept = Vec::new();
                    for m in group.moves.drain(..).rev() {
                        if let Err(failure) = mover(&m.to, &m.from) {
                            report.rollback_errors.push(format!(
                                "{} stays at {}: {failure:#}",
                                m.from.display(),
                                m.to.display()
                            ));
                            kept.push(m);
                        }
                    }
                    kept.reverse();
                    group.moves = kept;
                }
                done.retain(|group| !group.moves.is_empty());
                remove_empty(&created);
                created.retain(|dir| dir.exists());
                report.error = Some(if report.rollback_errors.is_empty() {
                    format!("No files were renamed: {error:#}")
                } else {
                    format!("Rename failed and could not be fully rolled back: {error:#}")
                });
                report.completed = done;
                report.created_dirs = created;
                sync_parents(&self.groups);
                return report;
            }
            done.push(CompletedRename {
                photo_id: group.photo_id,
                moves: moved,
            });
        }
        remove_empty(&self.cleanup_dirs);
        sync_parents(&self.groups);
        report.completed = done;
        report.created_dirs = created;
        report
    }
}

fn validate(m: &FileMove) -> Result<()> {
    ensure!(
        Identity::of(&m.from)? == m.identity,
        "{} changed since the preview",
        m.from.display()
    );
    ensure!(
        !occupied_on_disk(&m.to, &m.from),
        "{} already exists",
        m.to.display()
    );
    Ok(())
}

/// Creates the missing folders above `path` one at a time, recording each.
fn create_parents(path: &Path, created: &mut Vec<PathBuf>) -> Result<()> {
    let parent = path.parent().context("Target has no folder")?;
    let missing: Vec<&Path> = parent
        .ancestors()
        .take_while(|dir| fs::symlink_metadata(dir).is_err())
        .collect();
    for dir in missing.into_iter().rev() {
        match fs::create_dir(dir) {
            Ok(()) => created.push(dir.to_path_buf()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Create folder {}", dir.display()));
            }
        }
    }
    Ok(())
}

/// Deepest first; a folder that is not empty stays.
fn remove_empty(dirs: &[PathBuf]) {
    let mut dirs = dirs.to_vec();
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in dirs {
        let _ = fs::remove_dir(dir);
    }
}

/// Renames are directory updates: make them durable like import does.
fn sync_parents(groups: &[PlannedRename]) {
    #[cfg(unix)]
    {
        let mut dirs = BTreeSet::new();
        for m in groups.iter().flat_map(|group| group.moves.iter()) {
            dirs.extend(m.from.parent().map(Path::to_path_buf));
            dirs.extend(m.to.parent().map(Path::to_path_buf));
        }
        for dir in dirs {
            if let Ok(dir) = fs::File::open(dir) {
                let _ = dir.sync_all();
            }
        }
    }
    #[cfg(not(unix))]
    let _ = groups;
}

/// Moves `from` to `to` without ever replacing an existing entry: the
/// kernel's no-replace rename where available, else link-then-unlink.
pub(crate) fn move_noreplace(from: &Path, to: &Path) -> Result<()> {
    // A case-only rename on a case-insensitive volume names the same file.
    if let (Ok(source), Ok(target)) = (fs::symlink_metadata(from), fs::symlink_metadata(to)) {
        ensure!(
            same_file(&source, &target),
            "{} already exists",
            to.display()
        );
        return fs::rename(from, to).map_err(Into::into);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let source = std::ffi::CString::new(from.as_os_str().as_bytes())?;
        let target = std::ffi::CString::new(to.as_os_str().as_bytes())?;
        #[cfg(target_os = "linux")]
        {
            // The raw syscall: glibc's renameat2 wrapper needs 2.28.
            // SAFETY: both paths are live, NUL-terminated strings; the flag
            // forbids replacing any existing entry.
            if unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    libc::AT_FDCWD,
                    source.as_ptr(),
                    libc::AT_FDCWD,
                    target.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            } == 0
            {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            if !matches!(
                error.raw_os_error(),
                Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
            ) {
                return Err(error.into());
            }
        }
        #[cfg(target_os = "macos")]
        {
            // SAFETY: valid C paths; RENAME_EXCL refuses an existing target.
            if unsafe { libc::renamex_np(source.as_ptr(), target.as_ptr(), libc::RENAME_EXCL) } == 0
            {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            if !matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) {
                return Err(error.into());
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = (source, target);
    }
    // A hard link also refuses an existing target; then drop the old name.
    match fs::hard_link(from, to) {
        Ok(()) => {
            if let Err(error) = fs::remove_file(from) {
                let _ = fs::remove_file(to);
                return Err(error).context("Remove the old name");
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!("{} already exists", to.display())
        }
        // Volumes without links (FAT, exFAT): check, then rename.
        Err(_) => {
            ensure!(
                fs::symlink_metadata(to).is_err(),
                "{} already exists",
                to.display()
            );
            fs::rename(from, to).map_err(Into::into)
        }
    }
}

/// A photo's stored metadata after its original or its companion moved to `to`.
fn moved_metadata(data: &str, original: bool, to: &Path, to_text: &str) -> Result<String> {
    let moved = if original {
        kernel::Moved::Photo
    } else {
        kernel::Moved::Companion
    };
    if let Some(data) = kernel::move_metadata(data, moved, to_text) {
        return Ok(data);
    }
    let mut metadata: serde_json::Value = serde_json::from_str(data)?;
    let object = metadata
        .as_object_mut()
        .context("Photo metadata is not an object")?;
    if original {
        let text = |value: Option<&std::ffi::OsStr>| {
            serde_json::Value::from(value.unwrap_or_default().to_string_lossy().into_owned())
        };
        object.insert("path".into(), to_text.into());
        object.insert("filename".into(), text(to.file_name()));
        object.insert("folder".into(), text(to.parent().map(Path::as_os_str)));
    } else {
        object.insert("companion_path".into(), to_text.into());
    }
    Ok(serde_json::to_string(&metadata)?)
}

impl Catalog {
    /// Records local files that moved on disk (`(old, new)` paths, as the
    /// catalog knows them). The record follows its file, so IDs, ratings,
    /// flags and labels stay with the photo; a companion pointer follows its
    /// JPEG, and duplicate hashes and sidecar sync state follow the path.
    /// The filesystem moves must finish before this transaction begins.
    pub fn relocate_files(&self, moves: &[(PathBuf, PathBuf)]) -> Result<usize> {
        if moves.is_empty() {
            return Ok(0);
        }
        for (_, to) in moves {
            fs::symlink_metadata(to)
                .with_context(|| format!("Moved file is missing at {}", to.display()))?;
        }
        let _ingest = self
            .ingest_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Ingest lock poisoned"))?;
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let transaction = connection.transaction()?;
        let has_xmp_state: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='xmp_state')",
            [],
            |row| row.get(0),
        )?;
        let mut relocated = 0;
        {
            let mut rows = transaction.prepare("SELECT id,path,data FROM photos WHERE source_device IS NULL AND (path=?1 OR json_extract(data,'$.companion_path')=?1)")?;
            let mut remove = transaction
                .prepare("DELETE FROM photos WHERE path=?1 AND id<>?2 AND source_device IS NULL")?;
            let mut relocate =
                transaction.prepare("UPDATE photos SET path=?1,data=?2 WHERE id=?3")?;
            let mut repair = transaction.prepare("UPDATE photos SET data=?1 WHERE id=?2")?;
            let mut hashes =
                transaction.prepare("UPDATE OR REPLACE exact_hashes SET path=?2 WHERE path=?1")?;
            let mut states = has_xmp_state
                .then(|| {
                    transaction.prepare("UPDATE OR REPLACE xmp_state SET path=?2 WHERE path=?1")
                })
                .transpose()?;
            for (from, to) in moves {
                let (from, to_text) = (from.to_string_lossy(), to.to_string_lossy());
                let found = rows
                    .query_map([from.as_ref()], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (id, path, data) in found {
                    let original = path == from;
                    let data = moved_metadata(&data, original, to, &to_text)?;
                    if original {
                        // A record left behind by a file that vanished outside
                        // the app cannot keep the name the move just took.
                        remove.execute(params![to_text.as_ref(), id])?;
                        relocate.execute(params![to_text.as_ref(), data, id])?;
                        relocated += 1;
                    } else {
                        repair.execute(params![data, id])?;
                    }
                }
                hashes.execute(params![from.as_ref(), to_text.as_ref()])?;
                if let Some(states) = &mut states {
                    states.execute(params![from.as_ref(), to_text.as_ref()])?;
                }
            }
        }
        transaction.commit()?;
        Ok(relocated)
    }

    /// The current records of these photos, in ID order; missing IDs are skipped.
    pub fn rename_candidates(&self, ids: &[i64]) -> Result<Vec<Photo>> {
        self.photos_by_id(ids)
    }

    /// Every folder indexed as a source; subfolder templates start from the
    /// deepest one holding a photo.
    pub fn source_roots(&self) -> Result<Vec<PathBuf>> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let mut statement = connection.prepare_cached("SELECT path FROM sources")?;
        let roots = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .map(|row| row.map(PathBuf::from))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(roots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernels::files::testing;
    use crate::model::Flag;

    type Preview = Result<(usize, Vec<(i64, bool, PathBuf, PathBuf)>), String>;
    fn preview(plan: Result<RenamePlan>) -> Preview {
        plan.map(|plan| {
            let moves = plan.groups.iter().flat_map(|group| {
                group
                    .moves
                    .iter()
                    .map(|m| (group.photo_id, group.suffixed, m.from.clone(), m.to.clone()))
            });
            (plan.unchanged, moves.collect())
        })
        .map_err(|error| format!("{error:#}"))
    }

    #[test]
    fn name_table_matches_the_rust_plan() {
        let mut rng = testing::random(6);
        let parts = [
            "a", "A", "ΑΣ", "Σ", "İ", "ß", "1", "-1", "-2", ".b", "é", "x",
        ];
        let endings = [".jpg", ".JPG", ".CR3", ".xmp", ".CR3.xmp", ".Σ", ""];
        for round in 0..150 {
            let root = tempfile::tempdir().unwrap();
            let root = root.path().canonicalize().unwrap();
            let mut photos = Vec::new();
            for folder in ["one", "One", "ΣΣ"] {
                for _ in 0..rand::Rng::random_range(&mut rng, 1..25) {
                    let ending = endings[rand::Rng::random_range(&mut rng, 0..endings.len())];
                    let name = format!("n{}{ending}", testing::join(&mut rng, &parts, 3));
                    let path = root.join(folder).join(name);
                    if path.exists() {
                        continue;
                    }
                    write(&path, b"");
                    let id = photos.len() as i64 + 1;
                    if crate::indexer::is_photo(&path) && rand::Rng::random_bool(&mut rng, 0.7) {
                        photos.push(photo(id, &path, None, NOON + id / 3));
                    }
                }
            }
            if photos.is_empty() {
                continue;
            }
            // Pair some neighbours, which gives groups of several files.
            if photos.len() > 4 {
                let companion = photos.pop().unwrap();
                let first = &mut photos[0];
                if first.path.parent() == companion.path.parent() {
                    first.companion_path = Some(companion.path);
                }
            }
            let sources = prepare(&photos, std::slice::from_ref(&root)).unwrap();
            for template in [
                "{original}",
                "na",
                "nΑΣ",
                "n{letter}",
                "{original}-1",
                "NA.b",
                "n-{letter}",
            ] {
                let mut options = options(template);
                options.move_folders = round % 3 == 0;
                options.folder_template = ["", "One", "{ext}", "one/ΣΣ"][round % 4].into();
                let _ = testing::same(|| preview(plan_on_disk(&sources, &options)));
                let seed: u64 = rand::Rng::random(&mut rng);
                let _ = testing::same(|| {
                    preview(plan(&sources, &options, |target, source| {
                        use std::hash::{Hash, Hasher};
                        let mut hash = std::hash::DefaultHasher::new();
                        (seed, target).hash(&mut hash);
                        // Owned files can answer differently for each source.
                        (source.as_os_str().len() % 2).hash(&mut hash);
                        hash.finish() % 3 == 0
                    }))
                });
            }
        }
    }

    #[test]
    fn name_table_stops_at_the_existing_limit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root.join("a.jpg"), b"");
        let photos = [photo(1, &root.join("a.jpg"), None, NOON)];
        let sources = prepare(&photos, &[]).unwrap();
        for free in [1, 9998, 9999, 10_000] {
            let result = testing::same(|| {
                preview(plan(&sources, &options("b"), |target, _| {
                    target.file_name().unwrap() != format!("b-{free}.jpg").as_str()
                }))
            });
            assert_eq!(result.is_ok(), free < 10_000);
        }
    }

    #[test]
    fn moved_metadata_matches_a_parsed_rewrite() {
        // Rust writes names in sorted order without the desktop's features, so
        // compare bytes only for text that came from a parsed value.
        fn check(data: &str, to: &str) {
            for original in [true, false] {
                let run =
                    || moved_metadata(data, original, Path::new(to), to).map_err(|e| e.to_string());
                let (blood, rust) = (run(), kernel::in_rust(run));
                match (blood, rust) {
                    (Ok(blood), Ok(rust)) => {
                        let value =
                            |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
                        assert_eq!(value(&blood), value(&rust), "{data}");
                        let plain = serde_json::from_str::<serde_json::Value>(data).unwrap();
                        if plain.to_string() == data && plain.get("path").is_some() {
                            assert_eq!(blood, rust);
                        }
                    }
                    (blood, rust) => assert_eq!(blood, rust),
                }
            }
        }
        let mut rng = testing::random(7);
        let texts = [
            "a", "é", "\"", "\\", "\n", "\u{1}", "\u{1f}", "\u{7f}", "/", " ", "\u{2028}", "😀",
            "\t",
        ];
        for i in 0..4000 {
            let mut photo = Photo {
                id: i,
                path: format!("/p/{}", testing::join(&mut rng, &texts, 5)).into(),
                camera: testing::join(&mut rng, &texts, 5),
                aperture: rand::Rng::random_bool(&mut rng, 0.8).then(|| {
                    f64::from(rand::Rng::random_range(&mut rng, 0..9999u32))
                        / [10.0, 100.0, 1e6, 3.0][i as usize % 4]
                }),
                focal_length: Some(
                    rand::Rng::random::<f64>(&mut rng) * 10f64.powi(i as i32 % 40 - 20),
                ),
                dhash: Some(rand::Rng::random(&mut rng)),
                companion_modified_at: rand::Rng::random(&mut rng),
                captured_at: Some(-rand::Rng::random_range(&mut rng, 0..i64::MAX)),
                ..Default::default()
            };
            if i % 2 == 0 {
                photo.companion_path = Some("/p/q/c.jpg".into());
                photo.focal_length = Some(35.5);
            }
            let to = format!("/new/{}", testing::join(&mut rng, &texts, 6));
            let data = serde_json::to_string(&photo).unwrap();
            check(&data, &to);
            let value: serde_json::Value = serde_json::from_str(&data).unwrap();
            check(&value.to_string(), &to);
            // Broken or unusual text must reach the parser.
            let mut cut = rand::Rng::random_range(&mut rng, 0..data.len());
            while !data.is_char_boundary(cut) {
                cut -= 1;
            }
            check(&data[..cut], &to);
            check(
                &format!("{}{}", &data[..cut], &data[cut..].replacen(',', ", ", 1)),
                &to,
            );
        }
        for number in [
            "0",
            "-0",
            "-0.0",
            "0.0",
            "00",
            "1.50",
            "1e3",
            "1E3",
            "1.0",
            "0.0001",
            "0.00001",
            "0.001234",
            "100000.25",
            "123456789012345.0",
            "9223372036854775807",
            "9223372036854775808",
            "-9223372036854775808",
            "-9223372036854775809",
            "18446744073709551615",
            "18446744073709551616",
            "1.7799999713897705",
            "-3.5",
            "1.",
            ".5",
            "-",
            "+1",
            "0.10",
            "99999999999999999999",
            "0.30000000000000004",
            "0.3000000000000000444",
            "2.200000047683716",
            "999999999999999.9",
            "999999999999999.95",
        ] {
            check(
                &format!(r#"{{"filename":"","folder":"","path":"","z":{number}}}"#),
                "/a/b",
            );
            check(
                &format!(
                    r#"{{"companion_path":null,"y":[{number},{{}},[]],"z":{{"a":{number}}}}}"#
                ),
                "/a/b",
            );
        }
        // Phones store single precision fractions.
        for i in 0..20_000u32 {
            let number = f64::from(i as f32 / [7.0, 100.0, 1000.0][i as usize % 3]);
            check(
                &format!(r#"{{"filename":"","folder":"","path":"","z":{number:?}}}"#),
                "/a/b",
            );
        }
        for data in [
            r#"{"path":"a","path":"b"}"#,
            r#"{"path":"","filename":"","folder":"","a":1,"a":2}"#,
            r#"{"path":"","filename":"","folder":"","a":{"b":1,"b":2}}"#,
            r#"{"path":"\/a","filename":"","folder":""}"#,
            r#"{"path":"","filename":"","folder":"","a":"\u0041"}"#,
            r#"{"path":"","filename":"","folder":"","a":"\u001F"}"#,
            r#"{"path":"","filename":"","folder":"","a":"\u001f\u0000\b"}"#,
            r#"{"path":"","filename":"","folder":"","a":"\u000a"}"#,
            "{}",
            "[]",
            "null",
            "",
            "{",
            r#"{"path":"","filename":"","folder":""} "#,
            r#"{"a":tru}"#,
            r#"{"a":true,}"#,
        ] {
            check(data, "/a/b");
        }
        check(&format!("{}{}", r#"{"path":"#.repeat(40), "1"), "/a");
        for to in [
            "/", "/a", "relative", "/a//b", "/a/", "/a/./b", "/a/../b", "",
        ] {
            check(
                r#"{"companion_path":null,"filename":"","folder":"","path":""}"#,
                to,
            );
        }
    }

    #[test]
    #[ignore = "time the catalog part of a rename with --release --ignored --nocapture"]
    fn benchmark_relocating_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let catalog = Catalog::open(&root.join("catalog.sqlite")).unwrap();
        let path = |name: &str, i: i64| root.join(format!("{name}_{i:05}.CR3"));
        let photos: Vec<_> = (0..2048)
            .map(|i| {
                write(&path("IMG", i), b"");
                write(&path("Harbour", i), b"");
                photo(i + 1, &path("IMG", i), None, NOON + i * 700)
            })
            .collect();
        catalog.upsert_photos(&photos).unwrap();
        let mut names = ("IMG", "Harbour");
        let mut times = Vec::new();
        for _ in 0..15 {
            let moves: Vec<_> = (0..2048)
                .map(|i| (path(names.0, i), path(names.1, i)))
                .collect();
            let start = std::time::Instant::now();
            assert_eq!(catalog.relocate_files(&moves).unwrap(), 2048);
            times.push(start.elapsed());
            names = (names.1, names.0);
        }
        times.sort();
        eprintln!("relocate 2048 files: {:?}, median {:?}", times[0], times[7]);
        let start = std::time::Instant::now();
        let mut connection = catalog.connection.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        for i in 0..2048 {
            crate::folders::follow_path(&transaction, &path("a", i), &path("b", i)).unwrap();
        }
        eprintln!("follow 2048 paths: {:?}", start.elapsed());
    }

    #[test]
    #[ignore = "compare the kernels with Rust using --release --ignored --nocapture"]
    fn benchmark_rename_kernels() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let photos: Vec<_> = (0..2048)
            .map(|i| {
                let path = root.join(format!("IMG_{i:05}.CR3"));
                write(&path, b"");
                write(&root.join(format!("IMG_{i:05}.xmp")), b"");
                photo(i + 1, &path, None, NOON + i * 700)
            })
            .collect();
        let sources = prepare(&photos, &[]).unwrap();
        for template in ["{date}_{time}_{seq_session:4}", "Harbour", "{original}"] {
            let options = options(template);
            testing::time(&format!("plan 2048 pairs as {template}"), 25, || {
                plan(&sources, &options, |_, _| false).unwrap()
            });
            testing::time(
                &format!("plan 2048 pairs on disk as {template}"),
                25,
                || plan_on_disk(&sources, &options).unwrap(),
            );
        }
        let mut full = photos[7].clone();
        full.aperture = Some(2.8);
        full.focal_length = Some(35.0);
        full.camera = "X-T5".into();
        full.lens = "XF35mmF1.4 R".into();
        full.captured_offset = Some("+02:00".into());
        full.dhash = Some(0xf0f0_1234_5678_9abc);
        let data = serde_json::to_string(&full).unwrap();
        let to = Path::new("/home/me/Pictures/2026/2026-05-28 Harbour/IMG_1234.CR3");
        testing::time(
            &format!("metadata of {} bytes x1000", data.len()),
            100,
            || {
                for _ in 0..1000 {
                    std::hint::black_box(moved_metadata(&data, true, to, to.to_str().unwrap()))
                        .unwrap();
                }
            },
        );
        full.aperture = Some(1.7799999713897705);
        let data = serde_json::to_string(&full).unwrap();
        testing::time("metadata with a long fraction x1000", 100, || {
            for _ in 0..1000 {
                std::hint::black_box(moved_metadata(&data, true, to, to.to_str().unwrap()))
                    .unwrap();
            }
        });
    }

    const NOON: i64 = 1_780_000_000_000; // 2026-05-28 20:26:40 UTC

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    fn photo(id: i64, path: &Path, companion: Option<&Path>, captured: i64) -> Photo {
        Photo {
            id,
            path: path.to_path_buf(),
            filename: path.file_name().unwrap().to_string_lossy().into(),
            folder: path.parent().unwrap().to_string_lossy().into(),
            companion_path: companion.map(Path::to_path_buf),
            captured_at: Some(captured),
            capture_time_kind: "camera_local".into(),
            camera: "X-T5".into(),
            ..Photo::default()
        }
    }
    fn options(file: &str) -> RenameOptions {
        RenameOptions {
            file_template: file.into(),
            folder_template: String::new(),
            move_folders: false,
            job_code: String::new(),
            day_start_hour: 0,
            group_by_shoot_day: false,
            now_ms: NOON,
        }
    }
    fn names(plan: &RenamePlan) -> Vec<String> {
        let mut names: Vec<_> = plan
            .groups
            .iter()
            .flat_map(|group| group.moves.iter())
            .map(|m| m.to.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn assert_same_preview(actual: &RenamePlan, expected: &RenamePlan) {
        fn moves(plan: &RenamePlan) -> Vec<(i64, bool, &Path, &Path)> {
            plan.groups
                .iter()
                .flat_map(|group| {
                    group.moves.iter().map(move |m| {
                        (
                            group.photo_id,
                            group.suffixed,
                            m.from.as_path(),
                            m.to.as_path(),
                        )
                    })
                })
                .collect()
        }
        assert_eq!(actual.unchanged, expected.unchanged);
        assert_eq!(moves(actual), moves(expected));
    }

    fn camera_tiff() -> Vec<u8> {
        // Classic little-endian TIFF, Make and an EXIF IFD at offset 38.
        let mut tiff = b"II*\0\x08\0\0\0\x02\0".to_vec();
        tiff.extend(b"\x0f\x01\x02\0\x04\0\0\0ABC\0");
        tiff.extend(b"\x69\x87\x04\0\x01\0\0\0\x26\0\0\0");
        tiff.extend(0u32.to_le_bytes());
        // BodySerialNumber, inline ASCII.
        tiff.extend(b"\x01\0\x31\xa4\x02\0\x04\0\0\0");
        tiff.extend(b"123\0");
        tiff.extend(0u32.to_le_bytes());
        tiff
    }

    #[test]
    fn desktop_rename_defers_exif_until_a_template_uses_make_or_serial() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("a.nef");
        write(&path, &camera_tiff());
        let photos = [photo(1, &path, None, NOON)];
        let eager = prepare(&photos, &[]).unwrap();
        let preview = prepare_for_preview(&photos, &[]).unwrap();
        let camera = preview.sources[0].preview_camera.as_ref().unwrap();
        let mut opts = options("{camera}_{original}{_job}");
        opts.job_code = "{make}".into();
        opts.folder_template = "{serial}".into();
        assert_same_preview(
            &plan_on_disk(&preview, &opts).unwrap(),
            &plan(&eager, &opts, occupied_on_disk).unwrap(),
        );
        assert!(camera.get().is_none());

        // Enabling subfolders while the dialog is open activates {serial}.
        opts.move_folders = true;
        opts.file_template = "{original}".into();
        let moved = plan_on_disk(&preview, &opts).unwrap();
        assert_eq!(moved.groups[0].to, root.join("123/a.nef"));
        assert_same_preview(&moved, &plan(&eager, &opts, occupied_on_disk).unwrap());
        assert!(camera.get().is_some());
        let opts = options("{make}_{serial}");
        let renamed = plan_on_disk(&preview, &opts).unwrap();
        assert_eq!(names(&renamed), ["ABC_123.nef"]);
        assert_same_preview(&renamed, &plan(&eager, &opts, occupied_on_disk).unwrap());

        // Pure planning still works from the public preparation snapshot.
        fs::remove_file(&path).unwrap();
        assert_same_preview(&renamed, &plan(&eager, &opts, |_, _| false).unwrap());
    }

    #[test]
    fn desktop_rename_rejects_changed_original_before_and_after_loading_exif() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.nef");
        let opts = options("{make}_shot");
        for warm in [false, true] {
            write(&path, b"no EXIF");
            let preview = prepare_for_preview(&[photo(1, &path, None, NOON)], &[]).unwrap();
            if warm {
                assert_eq!(names(&plan_on_disk(&preview, &opts).unwrap()), ["shot.nef"]);
            }
            write(&path, &camera_tiff());
            let error = plan_on_disk(&preview, &opts).unwrap_err();
            assert!(error.to_string().contains("File changed"));
            assert_eq!(fs::read(&path).unwrap(), camera_tiff());
        }
    }

    #[cfg(unix)]
    #[test]
    fn desktop_rename_preserves_catalog_aliases_and_checks_each_companion() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("originals");
        let alias = root.join("album");
        let raw = folder.join("a.nef");
        let jpeg = folder.join("a.jpg");
        let catalog_raw = alias.join("a.nef");
        write(&raw, &camera_tiff());
        write(&jpeg, b"jpeg");
        symlink(&folder, &alias).unwrap();
        let photos = [photo(1, &catalog_raw, Some(&jpeg), NOON)];
        let preview = prepare_for_preview(&photos, &[]).unwrap();
        let plan = plan_on_disk(&preview, &options("{make}_shot")).unwrap();
        let group = &plan.groups[0];
        assert_eq!(group.from, raw);
        assert_eq!(group.to, folder.join("ABC_shot.nef"));
        assert!(
            group
                .moves
                .iter()
                .any(|m| m.from == raw && m.catalog_from == catalog_raw)
        );
        assert!(
            group
                .moves
                .iter()
                .any(|m| m.from == jpeg && m.catalog_from == jpeg)
        );

        // A reused parent must never bypass the final-component check.
        fs::remove_file(&jpeg).unwrap();
        symlink(&raw, &jpeg).unwrap();
        assert!(prepare_for_preview(&photos, &[]).is_err());
        assert!(plan.execute().error.is_some());
        assert_eq!(fs::read(&raw).unwrap(), camera_tiff());
    }

    #[cfg(unix)]
    #[test]
    fn desktop_rename_never_reads_exif_from_a_replaced_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.nef");
        let other = dir.path().join("other.nef");
        write(&path, &camera_tiff());
        let preview = prepare_for_preview(&[photo(1, &path, None, NOON)], &[]).unwrap();
        fs::rename(&path, &other).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(plan_on_disk(&preview, &options("{serial}")).is_err());
        assert!(
            preview.sources[0]
                .preview_camera
                .as_ref()
                .unwrap()
                .get()
                .is_none()
        );
    }

    #[test]
    fn templates_expand_with_import_tokens_and_keep_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let a = root.join("in/DSCF0001.RAF");
        let b = root.join("in/DSCF0002.JPG");
        write(&a, b"a");
        write(&b, b"b");
        let sources = prepare(
            &[photo(2, &b, None, NOON + 1000), photo(1, &a, None, NOON)],
            std::slice::from_ref(&root),
        )
        .unwrap();
        let mut opts = options("{date}_{time}_{seq_session:3}_{camera}{_job}");
        opts.job_code = "Ice land".into();
        let plan = plan(&sources, &opts, occupied_on_disk).unwrap();
        // Capture order numbers the sequence; extensions keep their case.
        assert_eq!(
            names(&plan),
            [
                "2026-05-28_202640_001_X-T5_Ice-land.RAF",
                "2026-05-28_202641_002_X-T5_Ice-land.JPG"
            ]
        );
        assert!(plan.groups.iter().all(|g| g.to.parent() == a.parent()));
        // Subfolders are relative to the library root, exactly as on import.
        opts.move_folders = true;
        opts.folder_template = "{YYYY}/{YYYY}-{MM}-{DD}{_job}".into();
        let moved = super::plan(&sources, &opts, occupied_on_disk).unwrap();
        assert_eq!(
            moved.groups[0].to.parent().unwrap(),
            root.join("2026/2026-05-28_Ice-land")
        );
        opts.day_start_hour = 21;
        opts.group_by_shoot_day = true;
        let overnight = super::plan(&sources, &opts, occupied_on_disk).unwrap();
        assert_eq!(
            overnight.groups[0].to.parent().unwrap(),
            root.join("2026/2026-05-27_Ice-land")
        );
        assert_eq!(names(&overnight), names(&moved));
        // Unknown tokens and folder separators in a filename are refused.
        assert!(super::plan(&sources, &options("{nope}"), occupied_on_disk).is_err());
        assert!(super::plan(&sources, &options("a/{original}"), occupied_on_disk).is_err());
        // {original} without folder moves changes nothing.
        let same = super::plan(&sources, &options("{original}"), occupied_on_disk).unwrap();
        assert!(same.groups.is_empty());
        assert_eq!(same.unchanged, 2);
    }

    #[test]
    fn collisions_get_one_deterministic_suffix_and_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let a = root.join("a.jpg");
        let b = root.join("b.jpg");
        let taken = root.join("shot.jpg");
        write(&a, b"a");
        write(&b, b"b");
        write(&taken, b"keep me");
        let sources = prepare(
            &[photo(1, &a, None, NOON), photo(2, &b, None, NOON)],
            std::slice::from_ref(&root),
        )
        .unwrap();
        let plan = plan(&sources, &options("shot"), occupied_on_disk).unwrap();
        // The existing file keeps its name; the two photos take -1 and -2.
        assert_eq!(names(&plan), ["shot-1.jpg", "shot-2.jpg"]);
        assert_eq!(plan.suffixed(), 2);
        let again = super::plan(&sources, &options("shot"), occupied_on_disk).unwrap();
        assert_eq!(names(&again), names(&plan));
        let report = plan.execute();
        assert!(report.is_success(), "{:?}", report.error);
        assert_eq!(fs::read(&taken).unwrap(), b"keep me");
        assert_eq!(fs::read(root.join("shot-1.jpg")).unwrap(), b"a");
        assert_eq!(fs::read(root.join("shot-2.jpg")).unwrap(), b"b");
    }

    #[test]
    fn suffixes_leave_gaps_for_other_extensions_and_later_owners() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut photos = Vec::new();
        for (name, pair) in [
            ("a.JPG", None),
            ("b.JPG", None),
            ("c.ARW", Some("c.JPG")),
            ("trip-1.JPG", None),
            ("d.ARW", None),
            ("e.ARW", None),
            ("f.ARW", None),
            ("g.ARW", Some("g.JPG")),
            ("other/h.JPG", None),
        ] {
            let path = root.join(name);
            let companion = pair.map(|name| root.join(name));
            write(&path, b"original");
            if let Some(jpeg) = &companion {
                write(jpeg, b"companion");
            }
            let id = photos.len() as i64 + 1;
            photos.push(photo(id, &path, companion.as_deref(), NOON + id));
        }
        let sources = prepare(&photos, &[]).unwrap();
        let preview = plan(&sources, &options("trip"), occupied_on_disk).unwrap();
        assert_same_preview(&plan_on_disk(&sources, &options("trip")).unwrap(), &preview);
        // b must skip the existing -1.JPG, but its owner can keep it. The
        // pair at -3 doesn't prevent later RAWs from filling -1 and -2.
        assert_eq!(preview.unchanged, 1);
        let targets: Vec<_> = preview
            .groups
            .iter()
            .map(|g| (g.photo_id, g.to.clone()))
            .collect();
        assert_eq!(
            targets,
            [
                (1, root.join("trip.JPG")),
                (2, root.join("trip-2.JPG")),
                (3, root.join("trip-3.ARW")),
                (5, root.join("trip.ARW")),
                (6, root.join("trip-1.ARW")),
                (7, root.join("trip-2.ARW")),
                (8, root.join("trip-4.ARW")),
                (9, root.join("other/trip.JPG")),
            ]
        );
        assert!(
            preview.groups[6]
                .moves
                .iter()
                .any(|m| m.to == root.join("trip-4.JPG"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn disk_preview_checks_each_unowned_numbered_blocker_only_once_per_plan() {
        use std::cell::Cell;
        const PHOTOS: usize = 32;
        const BLOCKERS: usize = 64;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let photos: Vec<_> = (1..=PHOTOS)
            .map(|id| {
                let path = root.join(format!("IMG_{id}.jpg"));
                write(&path, b"photo");
                photo(id as i64, &path, None, NOON + id as i64)
            })
            .collect();
        write(&root.join("trip.jpg"), b"taken");
        for n in 1..=BLOCKERS {
            write(&root.join(format!("trip-{n}.jpg")), b"taken");
        }
        let sources = prepare(&photos, &[]).unwrap();
        let opts = options("trip");
        let calls = Cell::new(0);
        let reference = plan(&sources, &opts, |target, source| {
            calls.set(calls.get() + 1);
            occupied_on_disk(target, source)
        })
        .unwrap();
        // An arbitrary callback can have source-specific answers.
        assert_eq!(calls.get(), PHOTOS * (BLOCKERS + 2));
        calls.set(0);
        let preview = plan_with_metadata(&sources, &opts, |path| {
            calls.set(calls.get() + 1);
            fs::symlink_metadata(path)
        })
        .unwrap();
        assert_same_preview(&preview, &reference);
        // Base name and free target per photo, plus one probe per blocker.
        assert_eq!(calls.get(), PHOTOS * 2 + BLOCKERS);
        fs::remove_file(root.join("trip-2.jpg")).unwrap();
        let next = plan_on_disk(&sources, &opts).unwrap();
        assert_eq!(next.groups[0].to, root.join("trip-2.jpg"));
        assert_same_preview(&next, &plan(&sources, &opts, occupied_on_disk).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn disk_preview_preserves_later_hard_link_owners_and_exact_case() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let a = root.join("a.jpg");
        let b = root.join("b.jpg");
        write(&a, b"a");
        write(&b, b"b");
        write(&root.join("trip.jpg"), b"taken");
        write(&root.join("trip-1.jpg"), b"taken");
        fs::hard_link(&b, root.join("trip-2.jpg")).unwrap();
        let mut photos = [photo(1, &a, None, NOON), photo(2, &b, None, NOON + 1)];
        let sources = prepare(&photos, &[]).unwrap();
        let opts = options("trip");
        let preview = plan_on_disk(&sources, &opts).unwrap();
        assert_same_preview(&preview, &plan(&sources, &opts, occupied_on_disk).unwrap());
        assert_eq!(preview.groups[1].to, root.join("trip-2.jpg"));
        // A lowercase blocker need not exist for the uppercase stem.
        photos[0].camera = "trip".into();
        photos[1].camera = "TRIP".into();
        write(&root.join("TRIP.jpg"), b"taken");
        let sources = prepare(&photos, &[]).unwrap();
        let opts = options("{camera}");
        let preview = plan_on_disk(&sources, &opts).unwrap();
        assert_same_preview(&preview, &plan(&sources, &opts, occupied_on_disk).unwrap());
        if !root.join("TRIP-1.jpg").exists() {
            assert_eq!(preview.groups[1].to, root.join("TRIP-1.jpg"));
        }
    }

    #[test]
    fn suffixes_respect_literal_names_case_and_the_existing_limit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let photos: Vec<_> = ["trip-2", "TRIP", "trip", "Trip"]
            .into_iter()
            .enumerate()
            .map(|(index, camera)| {
                let path = root.join(format!("IMG_{index}.jpg"));
                write(&path, b"original");
                let mut p = photo(index as i64 + 1, &path, None, NOON + index as i64);
                p.camera = camera.to_string();
                p
            })
            .collect();
        let mut sources = prepare(&photos, &[]).unwrap();
        let preview = plan(&sources, &options("{camera}"), occupied_on_disk).unwrap();
        assert_eq!(
            names(&preview),
            ["TRIP.jpg", "Trip-3.jpg", "trip-1.jpg", "trip-2.jpg"]
        );
        sources.sources.truncate(1);
        let last = root.join("trip-9999.jpg");
        let preview = plan(&sources, &options("trip"), |path, _| path != last).unwrap();
        assert_eq!(preview.groups[0].to, last);
        let err = plan(&sources, &options("trip"), |_, _| true).unwrap_err();
        assert!(err.to_string().contains("No free name"));
    }

    #[test]
    fn a_target_that_appears_after_the_preview_cancels_without_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let a = root.join("a.jpg");
        write(&a, b"a");
        let sources = prepare(&[photo(1, &a, None, NOON)], &[]).unwrap();
        let plan = plan_on_disk(&sources, &options("new")).unwrap();
        write(&root.join("new.jpg"), b"someone else");
        let report = plan.execute();
        assert!(report.error.is_some());
        assert!(report.completed.is_empty());
        assert_eq!(fs::read(&a).unwrap(), b"a");
        assert_eq!(fs::read(root.join("new.jpg")).unwrap(), b"someone else");
        // So does an edited source.
        fs::remove_file(root.join("new.jpg")).unwrap();
        write(&a, b"edited");
        assert!(plan.execute().error.is_some());
        assert!(a.exists());
    }

    #[test]
    fn raw_jpeg_pairs_and_sidecars_rename_together() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let raw = root.join("IMG_0001.CR3");
        let jpeg = root.join("IMG_0001.JPG");
        let xmp = root.join("IMG_0001.xmp");
        let raw_xmp = root.join("IMG_0001.CR3.xmp");
        let other = root.join("IMG_0002.CR3");
        for path in [&raw, &jpeg, &xmp, &raw_xmp, &other] {
            write(path, path.to_string_lossy().as_bytes());
        }
        // Only the JPEG name is taken: the whole group takes the suffix.
        write(&root.join("trip.JPG"), b"taken");
        let sources = prepare(&[photo(1, &raw, Some(&jpeg), NOON)], &[]).unwrap();
        assert_eq!(sources.file_count(), 4);
        let plan = plan(&sources, &options("trip"), occupied_on_disk).unwrap();
        assert_eq!(
            names(&plan),
            ["trip-1.CR3", "trip-1.CR3.xmp", "trip-1.JPG", "trip-1.xmp"]
        );
        let report = plan.execute();
        assert!(report.is_success(), "{:?}", report.error);
        for name in ["trip-1.CR3", "trip-1.JPG", "trip-1.xmp", "trip-1.CR3.xmp"] {
            assert!(root.join(name).exists(), "{name}");
        }
        assert!(other.exists(), "unselected photos stay");
        assert!(!raw.exists() && !jpeg.exists() && !xmp.exists());
        assert_eq!(
            fs::read(root.join("trip-1.xmp")).unwrap(),
            xmp.to_string_lossy().as_bytes()
        );
    }

    #[test]
    fn a_stem_sidecar_shared_with_an_unselected_photo_stays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let heic = root.join("IMG_1.HEIC");
        let tiff = root.join("IMG_1.TIF");
        let xmp = root.join("IMG_1.xmp");
        for path in [&heic, &tiff, &xmp] {
            write(path, b"x");
        }
        let sources = prepare(&[photo(1, &heic, None, NOON)], &[]).unwrap();
        assert_eq!(sources.kept_sidecars, vec![xmp.clone()]);
        let plan = plan(&sources, &options("new"), occupied_on_disk).unwrap();
        assert_eq!(names(&plan), ["new.HEIC"]);
    }

    #[test]
    fn a_failure_rolls_back_the_whole_batch_and_created_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let raw = root.join("in/a.CR3");
        let jpeg = root.join("in/a.JPG");
        let b = root.join("in/b.jpg");
        for path in [&raw, &jpeg, &b] {
            write(path, b"x");
        }
        let sources = prepare(
            &[
                photo(1, &raw, Some(&jpeg), NOON),
                photo(2, &b, None, NOON + 5),
            ],
            std::slice::from_ref(&root),
        )
        .unwrap();
        let mut opts = options("{seq_session}");
        opts.move_folders = true;
        opts.folder_template = "{YYYY}/{date}".into();
        let plan = plan(&sources, &opts, occupied_on_disk).unwrap();
        // The third move (the second photo) fails.
        let mut calls = 0;
        let report = plan.execute_with(|from, to| {
            calls += 1;
            if calls == 3 {
                bail!("disk full");
            }
            move_noreplace(from, to)
        });
        assert!(
            report
                .error
                .as_deref()
                .unwrap()
                .contains("No files were renamed")
        );
        assert!(report.completed.is_empty() && report.rollback_errors.is_empty());
        assert!(raw.exists() && jpeg.exists() && b.exists());
        assert!(!root.join("2026").exists(), "created folders are removed");
    }

    #[test]
    fn undo_restores_names_and_removes_created_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let raw = root.join("a.CR3");
        let jpeg = root.join("a.JPG");
        let xmp = root.join("a.xmp");
        for path in [&raw, &jpeg, &xmp] {
            write(path, b"x");
        }
        let sources = prepare(
            &[photo(1, &raw, Some(&jpeg), NOON)],
            std::slice::from_ref(&root),
        )
        .unwrap();
        let mut opts = options("{date}");
        opts.move_folders = true;
        opts.folder_template = "{YYYY}/{MM}".into();
        let report = plan(&sources, &opts, occupied_on_disk).unwrap().execute();
        assert!(report.is_success());
        assert_eq!(report.file_count(), 3);
        assert_eq!(
            report.created_dirs,
            [root.join("2026"), root.join("2026/05")]
        );
        let undo = report.undo_plan().unwrap().execute();
        assert!(undo.is_success(), "{:?}", undo.error);
        assert!(undo.undo);
        assert!(raw.exists() && jpeg.exists() && xmp.exists());
        assert!(!root.join("2026").exists());
        // An Undo of files changed since the rename refuses to run.
        let report = plan(&sources, &options("b"), occupied_on_disk)
            .unwrap()
            .execute();
        write(&root.join("b.xmp"), b"edited after the rename");
        assert!(report.undo_plan().unwrap().execute().error.is_some());
        assert!(root.join("b.CR3").exists());
    }

    #[test]
    fn catalog_relocation_keeps_ids_and_decisions_with_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let raw = root.join("a.CR3");
        let jpeg = root.join("a.JPG");
        write(&raw, b"x");
        write(&jpeg, b"y");
        let catalog = crate::catalog::Catalog::open(&root.join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[photo(0, &raw, Some(&jpeg), NOON)])
            .unwrap();
        let stored = catalog.photos().unwrap();
        let id = stored[0].id;
        catalog.set_rating(id, 4).unwrap();
        catalog.set_flag(id, Flag::Pick).unwrap();
        let stored = catalog.photos().unwrap();
        let sources = prepare(&stored, &[]).unwrap();
        let report = plan(&sources, &options("keeper"), occupied_on_disk)
            .unwrap()
            .execute();
        assert!(report.is_success());
        catalog.relocate_files(&report.catalog_moves()).unwrap();
        let moved = catalog.photos().unwrap();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].id, id);
        assert_eq!((moved[0].rating, moved[0].flag), (4, Flag::Pick));
        assert_eq!(moved[0].path, root.join("keeper.CR3"));
        assert_eq!(moved[0].filename, "keeper.CR3");
        assert_eq!(moved[0].companion_path, Some(root.join("keeper.JPG")));
        let undo = report.undo_plan().unwrap().execute();
        catalog.relocate_files(&undo.catalog_moves()).unwrap();
        let back = catalog.photos().unwrap();
        assert_eq!((back[0].id, back[0].path.clone()), (id, raw));
        assert_eq!(back[0].companion_path, Some(jpeg));
    }

    #[test]
    fn remote_photos_are_refused() {
        let mut remote = photo(1, Path::new("/x/a.jpg"), None, NOON);
        remote.source = crate::model::PhotoSource::Remote(crate::model::RemoteSource {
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
        assert!(prepare(&[remote], &[]).is_err());
    }
}
