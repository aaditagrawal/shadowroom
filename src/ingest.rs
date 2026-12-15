//! Read-only source scanning, pure naming plans, durable verified ingest.
mod copy;
pub mod naming;
pub mod store;
#[cfg(test)]
mod tests;
pub mod worker;

use crate::{
    catalog::Catalog,
    indexer,
    model::{Flag, Photo},
    settings::Settings,
};
use anyhow::{Context, Result, ensure};
use chrono::{Local, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub use copy::{
    CopyHooks, DefaultHooks, FsCapacity, FsStats, NativeFsStats, SpaceProjection, execute,
    execute_with, preflight, space as copy_space,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceFile {
    pub path: PathBuf,
    pub size: u64,
    /// Nanoseconds retained for exact copy fingerprints and timezone-tolerant history.
    /// Photo metadata uses milliseconds, matching the existing indexer.
    pub mtime_ns: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IngestGroup {
    pub id: usize,
    pub primary: SourceFile,
    pub companion: Option<SourceFile>,
    pub sidecars: Vec<SourceFile>,
    pub kind: String,
    pub capture_ms: i64,
    pub capture_kind: String,
    pub photo: Photo,
    pub make: String,
    pub serial: String,
    pub volume: String,
    pub relative_path: PathBuf,
    pub content_hash: Option<String>,
    pub seen: Option<store::SeenRecord>,
    pub selected: bool,
    pub warning: Option<String>,
}
impl IngestGroup {
    pub fn files(&self) -> impl Iterator<Item = &SourceFile> {
        std::iter::once(&self.primary)
            .chain(self.companion.iter())
            .chain(self.sidecars.iter())
    }
    pub fn bytes(&self) -> u64 {
        self.files().map(|f| f.size).sum()
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Scan {
    pub source: PathBuf,
    /// Extra roots explicitly selected with `source`. Never walk their common parent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_sources: Vec<PathBuf>,
    /// Card scans only include camera directories. A folder picker can
    /// explicitly select the very same mount root for a full folder scan.
    #[serde(default)]
    pub card: bool,
    pub volume: String,
    pub groups: Vec<IngestGroup>,
    pub warnings: Vec<String>,
    pub clock: DeviceClock,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SequenceState {
    pub stored: u64,
    pub days: BTreeMap<String, u64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IngestOptions {
    pub library_root: PathBuf,
    pub folder_template: String,
    pub file_template: String,
    pub backup_roots: Vec<PathBuf>,
    pub job_code: String,
    pub day_start_hour: u8,
    pub collision: String,
    pub include_videos: bool,
    /// "Videos go to": empty keeps videos with the photos; a relative folder
    /// (`Videos/`) is a subfolder of the library and of each backup; an
    /// absolute one (`~/Videos/Shadowroom`) is a folder of its own. The
    /// subfolder and filename templates apply beneath it either way.
    pub video_folder: String,
    /// all | picks | except_rejects | rated. Catalog decisions are snapshotted by the worker.
    pub selection: String,
    pub min_rating: u8,
    /// None follows checkboxes/new-only; Some includes precisely these scan group IDs.
    pub selected_ids: Option<Vec<usize>>,
    pub imported_at_ms: i64,
}
impl Default for IngestOptions {
    fn default() -> Self {
        Self::from_settings(&Settings::default())
    }
}
impl IngestOptions {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            library_root: settings.ingest_library_root.clone(),
            folder_template: settings.ingest_folder_template.clone(),
            file_template: settings.ingest_file_template.clone(),
            backup_roots: settings.ingest_backup_roots.clone(),
            job_code: String::new(),
            day_start_hour: settings.ingest_day_start_hour,
            collision: settings.ingest_collision.clone(),
            include_videos: settings.ingest_include_videos,
            video_folder: settings.ingest_video_folder.clone(),
            selection: "all".into(),
            min_rating: 1,
            selected_ids: None,
            imported_at_ms: Utc::now().timestamp_millis(),
        }
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.day_start_hour <= 23 && self.min_rating <= 5,
            "Invalid day start or rating"
        );
        ensure!(
            ["suffix", "skip"].contains(&self.collision.as_str()),
            "Collision must be suffix or skip"
        );
        ensure!(
            ["all", "picks", "except_rejects", "rated"].contains(&self.selection.as_str()),
            "Invalid import selection"
        );
        ensure!(
            self.library_root.is_absolute() && self.backup_roots.iter().all(|p| p.is_absolute()),
            "Destination roots must be absolute"
        );
        ensure!(
            self.backup_roots.len() <= 16,
            "At most 16 backup destinations"
        );
        ensure!(self.job_code.len() <= 256, "Job code is too long");
        self.video_route()?;
        Ok(())
    }
    /// Where this import's videos go, resolved against the library folder.
    pub fn video_route(&self) -> Result<crate::videos::VideoRoute> {
        crate::videos::resolve(
            &self.video_folder,
            &self.library_root,
            crate::videos::home().as_deref(),
        )
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlannedFile {
    pub source: SourceFile,
    pub relative: PathBuf,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlannedGroup {
    pub group: IngestGroup,
    pub files: Vec<PlannedFile>,
    pub day: String,
    pub session: u64,
    pub letter: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IngestPlan {
    pub source: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_sources: Vec<PathBuf>,
    pub options: IngestOptions,
    pub sequences: SequenceState,
    pub groups: Vec<PlannedGroup>,
    pub photos: usize,
    pub videos: usize,
    pub bytes: u64,
    pub files: usize,
    pub example: Option<PathBuf>,
    /// Where the first video goes, when videos go to a folder of their own.
    #[serde(default)]
    pub video_example: Option<PathBuf>,
    pub timeline: Vec<TimeGroup>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimeGroup {
    pub month: String,
    pub day: String,
    pub label: String,
    pub ids: Vec<usize>,
}

pub fn timeline(scan: &Scan, gap_minutes: u32) -> Vec<TimeGroup> {
    let mut groups: Vec<TimeGroup> = Vec::new();
    let mut last = None;
    for item in &scan.groups {
        let time = naming::wall_time(item);
        let day = time.format("%Y-%m-%d").to_string();
        if last.is_none_or(|previous: chrono::NaiveDateTime| {
            time.signed_duration_since(previous).num_seconds() > i64::from(gap_minutes.max(1)) * 60
                || previous.date() != time.date()
        }) {
            groups.push(TimeGroup {
                month: time.format("%Y-%m").to_string(),
                day,
                label: time.format("%H:%M").to_string(),
                ids: Vec::new(),
            });
        }
        groups.last_mut().expect("time group").ids.push(item.id);
        last = Some(time);
    }
    groups
}

/// One capture day of the Import timeline: its sessions in time order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineDay {
    /// `YYYY-MM-DD`, as in [`TimeGroup::day`].
    pub day: String,
    pub sessions: Vec<TimelineSession>,
}

impl TimelineDay {
    /// Photos shown under this day (the sum of its sessions).
    pub fn total(&self) -> usize {
        self.sessions.iter().map(|s| s.ids.len()).sum()
    }
    pub fn ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.sessions.iter().flat_map(|s| s.ids.iter().copied())
    }
}

/// A run of photos with no gap longer than the Gap setting, within one day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineSession {
    pub start: chrono::NaiveDateTime,
    pub end: chrono::NaiveDateTime,
    pub ids: Vec<usize>,
}

impl TimelineSession {
    /// `09:45–10:30`, or a single `09:45` when the session spans one minute.
    pub fn range_label(&self) -> String {
        let start = self.start.format("%H:%M").to_string();
        let end = self.end.format("%H:%M").to_string();
        if start == end {
            start
        } else {
            format!("{start}–{end}")
        }
    }
}

/// Folds gap-split [`TimeGroup`]s into a day → session hierarchy.
///
/// `time_of` gives an id's wall-clock capture time, or `None` when the active
/// filter hides it: hidden ids drop out of every count and time range, and a
/// session or day left empty disappears. Days keep first-seen order (groups
/// arrive in time order), and a day split across non-adjacent groups still
/// gets one header.
pub fn timeline_days(
    groups: &[TimeGroup],
    mut time_of: impl FnMut(usize) -> Option<chrono::NaiveDateTime>,
) -> Vec<TimelineDay> {
    let mut days: Vec<TimelineDay> = Vec::new();
    let mut by_day: HashMap<&str, usize> = HashMap::new();
    for group in groups {
        let mut session: Option<TimelineSession> = None;
        for &id in &group.ids {
            let Some(time) = time_of(id) else { continue };
            match &mut session {
                Some(s) => {
                    s.start = s.start.min(time);
                    s.end = s.end.max(time);
                    s.ids.push(id);
                }
                None => {
                    session = Some(TimelineSession {
                        start: time,
                        end: time,
                        ids: vec![id],
                    });
                }
            }
        }
        let Some(session) = session else { continue };
        let index = *by_day.entry(group.day.as_str()).or_insert_with(|| {
            days.push(TimelineDay {
                day: group.day.clone(),
                sessions: Vec::new(),
            });
            days.len() - 1
        });
        days[index].sessions.push(session);
    }
    days
}
/// Pure: does not inspect destinations, read media, or mutate sequence state.
pub fn plan(
    scan: &Scan,
    options: IngestOptions,
    mut sequences: SequenceState,
) -> Result<IngestPlan> {
    options.validate()?;
    let route = options.video_route()?;
    let initial = sequences.clone();
    let selected: Option<HashSet<_>> = options
        .selected_ids
        .as_ref()
        .map(|ids| ids.iter().copied().collect());
    if let Some(ids) = &selected {
        ensure!(
            ids.is_subset(&scan.groups.iter().map(|group| group.id).collect()),
            "Unknown ingest group ID"
        );
    }
    let mut groups = Vec::new();
    let mut seconds = HashMap::<i64, u64>::new();
    let mut paths = HashSet::new();
    let mut photos = 0;
    let mut videos = 0;
    let mut bytes = 0u64;
    let mut files = 0;
    for group in &scan.groups {
        if !selected
            .as_ref()
            .map_or(group.selected, |ids| ids.contains(&group.id))
            || (group.kind == "video" && !options.include_videos)
        {
            continue;
        }
        let decision = &group.photo;
        if decision.trashed
            || match options.selection.as_str() {
                "picks" => decision.flag != Flag::Pick,
                "except_rejects" => decision.flag == Flag::Reject,
                "rated" => decision.rating < options.min_rating,
                _ => false,
            }
        {
            continue;
        }
        let letter = seconds
            .entry(group.capture_ms.div_euclid(1000))
            .or_default();
        let mut planned = name_group(group, &options, &sequences, groups.len() as u64, *letter)?;
        // In-plan collisions are resolved without filesystem access. A common suffix
        // protects pairs and sidecars even when the chosen template omits sequences.
        let original = planned.files.clone();
        let mut suffix = 0;
        // Videos in a folder of their own share no names with the library.
        let separate = group.kind == "video" && route.separate_root().is_some();
        let key = |f: &PlannedFile| (separate, f.relative.to_string_lossy().to_lowercase());
        while planned.files.iter().any(|f| paths.contains(&key(f))) {
            suffix += 1;
            planned.files = suffixed(&original, group, suffix);
        }
        for file in &planned.files {
            paths.insert(key(file));
        }
        sequences.stored += 1;
        *sequences.days.entry(planned.day.clone()).or_default() += 1;
        *letter += 1;
        if group.kind == "video" {
            videos += 1;
        } else {
            photos += 1;
        }
        bytes = bytes
            .checked_add(group.bytes())
            .context("Ingest size overflow")?;
        files += planned.files.len();
        groups.push(planned);
    }
    // Each example is a full destination path, under the root it is written to.
    let first = |video: bool| {
        groups
            .iter()
            .find(|g| (g.group.kind == "video") == video)
            .and_then(|g| g.files.first())
            .map(|f| video_root(&route, &options.library_root, video).join(&f.relative))
    };
    let video_example = (route != crate::videos::VideoRoute::WithPhotos)
        .then(|| first(true))
        .flatten();
    let example = first(false).or_else(|| first(true));
    Ok(IngestPlan {
        source: scan.source.clone(),
        additional_sources: scan.additional_sources.clone(),
        options,
        sequences: initial,
        groups,
        photos,
        videos,
        bytes,
        files,
        example,
        video_example,
        timeline: timeline(scan, 60),
    })
}
/// The library-side root a group is written under: a folder of their own for
/// videos when one is set, else the library (whose subfolder, if any, is
/// already part of the planned relative path, so backups mirror it).
fn video_root(route: &crate::videos::VideoRoute, library: &Path, video: bool) -> PathBuf {
    match route.separate_root() {
        Some(folder) if video => folder.to_path_buf(),
        _ => library.to_path_buf(),
    }
}
impl IngestPlan {
    pub fn sources(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.source).chain(&self.additional_sources)
    }
    /// Bytes of the planned videos (the share a separate video folder needs).
    pub fn video_bytes(&self) -> u64 {
        self.groups
            .iter()
            .filter(|g| g.group.kind == "video")
            .map(|g| g.group.bytes())
            .fold(0, u64::saturating_add)
    }
    /// The absolute folder videos go to instead of the library, when set.
    pub fn video_folder(&self) -> Option<PathBuf> {
        self.options
            .video_route()
            .ok()?
            .separate_root()
            .map(Path::to_path_buf)
    }
}
fn name_group(
    group: &IngestGroup,
    options: &IngestOptions,
    state: &SequenceState,
    session: u64,
    letter: u64,
) -> Result<PlannedGroup> {
    let context = naming::Context {
        group,
        options,
        sequences: state,
        session,
        letter,
    };
    let mut folder = context.expand(&options.folder_template, true)?;
    if group.kind == "video"
        && let crate::videos::VideoRoute::Subfolder(sub) = options.video_route()?
    {
        folder = sub.join(folder);
    }
    let stem = context.expand(&options.file_template, false)?;
    let mut used = HashSet::new();
    let mut files = Vec::new();
    for source in group.files() {
        let suffix = naming::member_suffix(&source.path, group);
        let mut name = format!("{}{suffix}", stem.display());
        let mut alternate = 0;
        while !used.insert(name.to_lowercase()) {
            alternate += 1;
            name = format!("{}.alternate-{alternate}{suffix}", stem.display());
        }
        files.push(PlannedFile {
            source: source.clone(),
            relative: folder.join(name),
        });
    }
    Ok(PlannedGroup {
        group: group.clone(),
        files,
        day: naming::day_key(group, options.day_start_hour),
        session,
        letter,
    })
}
fn suffixed(files: &[PlannedFile], group: &IngestGroup, number: usize) -> Vec<PlannedFile> {
    files
        .iter()
        .map(|file| {
            let suffix = naming::member_suffix(&file.source.path, group);
            let filename = file
                .relative
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let base = filename.strip_suffix(&suffix).unwrap_or(&filename);
            PlannedFile {
                source: file.source.clone(),
                relative: file
                    .relative
                    .with_file_name(format!("{base}-{number}{suffix}")),
            }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClock {
    Utc,
    Local,
    #[default]
    Unknown,
}
pub fn infer_device_clock(wall_ms: i64, mtime_ms: i64, local_offset_seconds: i32) -> DeviceClock {
    let delta = i128::from(wall_ms) - i128::from(mtime_ms);
    if delta.abs() <= 120_000 {
        DeviceClock::Utc
    } else if (delta - i128::from(local_offset_seconds) * 1000).abs() <= 120_000 {
        DeviceClock::Local
    } else {
        DeviceClock::Unknown
    }
}
fn modified_ns(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos().min(i64::MAX as u128) as i64)
}
fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
pub fn is_video(path: &Path) -> bool {
    crate::videos::is_video(path)
}
fn is_sidecar(path: &Path) -> bool {
    ["xmp", "aae", "thm", "wav", "mp3", "log", "lrv"].contains(&extension(path).as_str())
}
fn allowed(entry: &walkdir::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
    !name.starts_with('.') && !["thmbnl", "__macosx", "screenshots"].contains(&name.as_str())
}
/// Bounded EXIF headers only; source contents are not hashed until copy.
/// Batches contain complete groups, so pairing never changes an already-published item.
pub fn scan(
    path: &Path,
    catalog: &Catalog,
    batch: impl FnMut(&[IngestGroup]),
    control: &Control,
) -> Result<Scan> {
    scan_internal([path], catalog, batch, control, false)
}
/// Scan exactly the selected folders into one timeline and one copy plan.
pub fn scan_folders(
    paths: &[PathBuf],
    catalog: &Catalog,
    batch: impl FnMut(&[IngestGroup]),
    control: &Control,
) -> Result<Scan> {
    scan_internal(
        paths.iter().map(PathBuf::as_path),
        catalog,
        batch,
        control,
        false,
    )
}
pub fn scan_card(
    path: &Path,
    catalog: &Catalog,
    batch: impl FnMut(&[IngestGroup]),
    control: &Control,
) -> Result<Scan> {
    scan_internal([path], catalog, batch, control, true)
}
fn scan_internal<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    catalog: &Catalog,
    mut batch: impl FnMut(&[IngestGroup]),
    control: &Control,
    card: bool,
) -> Result<Scan> {
    let catalog_path = catalog.path().canonicalize()?;
    let mut selected = HashSet::new();
    let mut sources = Vec::new();
    for path in paths {
        control.checkpoint()?;
        let root = path
            .canonicalize()
            .with_context(|| format!("Open import source folder {}", path.display()))?;
        ensure!(root.is_dir(), "Import source must be a directory");
        ensure!(
            !catalog_path.starts_with(&root),
            "The writable catalog must be outside the read-only import source"
        );
        if selected.insert(root.clone()) {
            sources.push(root);
        }
    }
    let source = sources
        .first()
        .context("Choose at least one import folder")?;
    // Only for unique relative names in history. Sibling directories outside
    // the selection are never scanned or treated as source directories.
    let relative_base = source
        .ancestors()
        .find(|dir| sources.iter().all(|p| p.starts_with(dir)))
        .context("Import folders have no shared path prefix")?;
    let volumes: Vec<_> = sources.iter().map(|root| volume_identity(root)).collect();
    let mut result = Scan {
        source: source.clone(),
        additional_sources: sources[1..].to_vec(),
        card,
        volume: volumes[0].clone(),
        ..Default::default()
    };
    let mut decisions = catalog.ingest_source_decisions(source)?;
    for root in &result.additional_sources {
        decisions.extend(catalog.ingest_source_decisions(root)?);
    }
    let mut published = 0;
    // Process one directory at a time. Metadata and thumbnail batches can arrive
    // before a large card has finished enumeration; symlinks are never followed.
    let directories = sources.iter().zip(&volumes).flat_map(|(root, volume)| {
        walkdir::WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                // An explicitly selected descendant gets its own walk, even for
                // folders like Screenshots normally skipped below another root.
                (entry.depth() == 0 || (allowed(entry) && !selected.contains(entry.path())))
                    && (!card
                        || entry.depth() != 1
                        || entry.file_type().is_dir()
                            && ["dcim", "private", "mp_root"].contains(
                                &entry
                                    .file_name()
                                    .to_string_lossy()
                                    .to_ascii_lowercase()
                                    .as_str(),
                            ))
            })
            .map(move |entry| (volume, entry))
    });
    for (volume, directory) in directories {
        control.checkpoint()?;
        let directory = match directory {
            Ok(entry) => entry,
            Err(error) => {
                result.warnings.push(error.to_string());
                continue;
            }
        };
        if !directory.file_type().is_dir() || (card && directory.depth() == 0) {
            continue;
        }
        let mut entries = Vec::new();
        // Clips whose extension says nothing, recognised by their MIME type.
        let mut sniffed = HashSet::new();
        let children = match fs::read_dir(directory.path()) {
            Ok(children) => children,
            Err(error) => {
                result
                    .warnings
                    .push(format!("{}: {error}", directory.path().display()));
                continue;
            }
        };
        for entry in children {
            control.checkpoint()?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    result.warnings.push(error.to_string());
                    continue;
                }
            };
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_file())
                || path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            if !(indexer::is_photo(&path) || is_video(&path) || is_sidecar(&path)) {
                // Only files large enough to be footage are opened, so the
                // small catalog files cameras write beside clips cost nothing.
                if entry.metadata().is_ok_and(|m| m.len() >= 64 * 1024)
                    && crate::videos::sniff_path(&path).is_some_and(crate::videos::is_video_mime)
                {
                    sniffed.insert(path.clone());
                } else {
                    continue;
                }
            }
            match entry.metadata() {
                Ok(metadata) if metadata.len() > 0 => {
                    if let Err(error) = fs::File::open(&path) {
                        // Retain this member so copy fails/rolls back its entire
                        // RAW/JPEG/sidecar group instead of silently dropping it.
                        result
                            .warnings
                            .push(format!("Unreadable {}: {error}", path.display()));
                    }
                    entries.push(SourceFile {
                        path,
                        size: metadata.len(),
                        mtime_ns: modified_ns(&metadata),
                    });
                }
                Ok(_) => result
                    .warnings
                    .push(format!("Zero-length file: {}", path.display())),
                Err(error) => result.warnings.push(format!("{}: {error}", path.display())),
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let mut by_stem = BTreeMap::<String, Vec<SourceFile>>::new();
        let mut sidecars = HashMap::<String, Vec<SourceFile>>::new();
        // LRV is a sidecar when a same-stem main video exists, standalone video otherwise.
        let video_stems: HashSet<_> = entries
            .iter()
            .filter(|f| {
                (is_video(&f.path) || sniffed.contains(&f.path)) && extension(&f.path) != "lrv"
            })
            .map(|f| {
                f.path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase()
            })
            .collect();
        for entry in entries {
            let stem = entry
                .path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if is_sidecar(&entry.path)
                && (extension(&entry.path) != "lrv" || video_stems.contains(&stem))
            {
                sidecars.entry(stem).or_default().push(entry);
            } else {
                by_stem.entry(stem).or_default().push(entry);
            }
        }
        let mut claimed = HashSet::new();
        for (stem, mut media) in by_stem {
            // RAW first, then JPEG, HEIF; videos never pair with stills.
            media.sort_by_key(|f| {
                (
                    if indexer::is_raw(&f.path) {
                        0
                    } else if matches!(extension(&f.path).as_str(), "jpg" | "jpeg") {
                        1
                    } else {
                        2
                    },
                    f.path.clone(),
                )
            });
            while !media.is_empty() {
                control.checkpoint()?;
                let primary = media.remove(0);
                let companion = if indexer::is_raw(&primary.path) {
                    media
                        .iter()
                        .position(|f| {
                            matches!(
                                extension(&f.path).as_str(),
                                "jpg" | "jpeg" | "heif" | "heic" | "hif"
                            )
                        })
                        .map(|n| media.remove(n))
                } else {
                    None
                };
                let names: Vec<_> = std::iter::once(&primary)
                    .chain(companion.iter())
                    .map(|f| {
                        f.path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase()
                    })
                    .collect();
                let attached = std::iter::once(&stem)
                    .chain(names.iter())
                    .flat_map(|key| sidecars.get(key).into_iter().flatten())
                    .filter(|file| !claimed.contains(&file.path))
                    .cloned()
                    .collect::<Vec<_>>();
                for file in &attached {
                    claimed.insert(file.path.clone());
                }
                let video = is_video(&primary.path) || sniffed.contains(&primary.path);
                let mut photo = Photo {
                    path: primary.path.clone(),
                    filename: primary
                        .path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    folder: primary
                        .path
                        .parent()
                        .unwrap_or(source)
                        .to_string_lossy()
                        .into_owned(),
                    size_bytes: primary.size,
                    modified_at: primary.mtime_ns / 1_000_000,
                    companion_path: companion.as_ref().map(|f| f.path.clone()),
                    companion_size_bytes: companion.as_ref().map_or(0, |f| f.size),
                    companion_modified_at: companion.as_ref().map_or(0, |f| f.mtime_ns / 1_000_000),
                    ..Default::default()
                };
                let mut make = String::new();
                let mut serial = String::new();
                let mut warning = None;
                if !video {
                    match indexer::read_exif_bounded(&primary.path) {
                        Ok(Some(exif)) => {
                            indexer::apply_exif(&mut photo, &exif);
                            let text = |tag| {
                                exif.get_field(tag, exif::In::PRIMARY)
                                    .and_then(|f| match &f.value {
                                        exif::Value::Ascii(values) => values.first().map(|s| {
                                            String::from_utf8_lossy(s)
                                                .trim_matches('\0')
                                                .trim()
                                                .to_string()
                                        }),
                                        _ => None,
                                    })
                                    .unwrap_or_default()
                            };
                            make = text(exif::Tag::Make);
                            serial = text(exif::Tag::BodySerialNumber);
                        }
                        Ok(None) => {}
                        Err(error) => warning = Some(format!("Metadata: {error:#}")),
                    }
                    if indexer::metadata_incomplete(&photo) {
                        if let Some(companion) = &companion {
                            if let Ok(Some(exif)) = indexer::read_exif_bounded(&companion.path) {
                                let mut fallback = Photo::default();
                                indexer::apply_exif(&mut fallback, &exif);
                                indexer::fill_missing_metadata(&mut photo, &fallback);
                            }
                        }
                    }
                }
                if let Some(decision) = decisions
                    .get(&primary.path)
                    .or_else(|| companion.as_ref().and_then(|f| decisions.get(&f.path)))
                {
                    photo.id = decision.id;
                    photo.rating = decision.rating;
                    photo.flag = decision.flag;
                    photo.label = decision.label;
                    photo.trashed = decision.trashed;
                }
                let capture_ms = photo.captured_at.unwrap_or(primary.mtime_ns / 1_000_000);
                let capture_kind = if photo.captured_at.is_some() {
                    photo.capture_time_kind.clone()
                } else {
                    warning = Some("Capture time unavailable; using file modification time".into());
                    "mtime".into()
                };
                if capture_kind == "camera_local" && result.clock == DeviceClock::Unknown {
                    result.clock = infer_device_clock(
                        capture_ms,
                        primary.mtime_ns / 1_000_000,
                        chrono::DateTime::from_timestamp_millis(primary.mtime_ns / 1_000_000)
                            .map_or(0, |time| {
                                time.with_timezone(&Local).offset().local_minus_utc()
                            }),
                    );
                }
                let relative_path = primary.path.strip_prefix(relative_base)?.to_path_buf();
                let mut group = IngestGroup {
                    id: result.groups.len(),
                    primary,
                    companion,
                    sidecars: attached,
                    kind: if video { "video" } else { "photo" }.into(),
                    capture_ms,
                    capture_kind,
                    photo,
                    make,
                    serial,
                    volume: volume.clone(),
                    relative_path,
                    content_hash: None,
                    seen: None,
                    selected: true,
                    warning,
                };
                group.seen = catalog.ingest_seen(&group)?;
                group.selected = group.seen.is_none();
                result.groups.push(group);
                if result.groups.len() - published >= 128 {
                    batch(&result.groups[published..]);
                    published = result.groups.len();
                }
            }
        }
        if published < result.groups.len() {
            batch(&result.groups[published..]);
            published = result.groups.len();
        }
    }
    // File times are host-epoch; without evidence of a UTC camera clock, render
    // them as local wall time (camera cards store local time, as RPD assumes).
    if result.clock != DeviceClock::Utc {
        for group in &mut result.groups {
            if group.capture_kind == "mtime" {
                if let Some(time) =
                    chrono::DateTime::from_timestamp_millis(group.primary.mtime_ns / 1_000_000)
                {
                    group.capture_ms +=
                        i64::from(time.with_timezone(&Local).offset().local_minus_utc()) * 1000;
                }
            }
        }
    }
    if published < result.groups.len() {
        batch(&result.groups[published..]);
    }
    // IDs are stable scan identities; sort once off the UI thread for the timeline.
    result.groups.sort_by(|a, b| {
        a.capture_ms
            .cmp(&b.capture_ms)
            .then(a.primary.path.cmp(&b.primary.path))
    });
    Ok(result)
}

/// Use a block-volume UUID when available, label as fallback; folder identity is
/// intentionally independent of the current mount prefix. Seen lookup never needs it.
pub fn volume_identity(path: &Path) -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
            let mut best = (0, String::new());
            for row in mounts.lines() {
                let fields: Vec<_> = row.split_whitespace().collect();
                if fields.len() < 2 {
                    continue;
                }
                let mount = PathBuf::from(fields[1].replace("\\040", " ").replace("\\134", "\\"));
                if path.starts_with(&mount) && mount.as_os_str().len() >= best.0 {
                    best = (mount.as_os_str().len(), fields[0].to_string());
                }
            }
            let device = fs::canonicalize(&best.1).ok();
            for (directory, prefix) in [
                ("/dev/disk/by-uuid", "uuid"),
                ("/dev/disk/by-label", "label"),
            ] {
                if let Ok(entries) = fs::read_dir(directory) {
                    for entry in entries.flatten() {
                        if device.is_some() && fs::canonicalize(entry.path()).ok() == device {
                            return format!("{prefix}:{}", entry.file_name().to_string_lossy());
                        }
                    }
                }
            }
        }
    }
    format!(
        "label:{}",
        path.file_name().unwrap_or_default().to_string_lossy()
    )
}

#[derive(Clone, Default)]
pub struct Control(Arc<(Mutex<ControlState>, Condvar)>);
#[derive(Default)]
struct ControlState {
    paused: bool,
    cancelled: bool,
    finished: bool,
    /// When the current pause began, and the total of earlier pauses, so
    /// throughput and time left count only time spent copying.
    paused_since: Option<Instant>,
    paused_total: Duration,
    /// Last progress the running job reported, so pause/resume acknowledgements
    /// carry real counters and the phase the job is actually in.
    progress: Progress,
    /// The source vanished; the job holds itself paused until it returns.
    source_missing: bool,
    /// The user had paused before the source vanished: its return must not
    /// resume the job on their behalf.
    paused_before_loss: bool,
}
impl Control {
    pub fn reset(&self) {
        if let Ok(mut state) = self.0.0.lock() {
            state.cancelled = false;
            state.finished = false;
            state.paused = false;
            state.paused_since = None;
            state.paused_total = Duration::ZERO;
            state.progress = Progress::default();
            state.source_missing = false;
            state.paused_before_loss = false;
            self.0.1.notify_all();
        }
    }
    pub(crate) fn report(&self, progress: &Progress) {
        if let Ok(mut state) = self.0.0.lock() {
            state.progress.clone_from(progress);
        }
    }
    /// The job's latest progress, with the phase shown as `Paused` while paused.
    pub fn snapshot(&self) -> Progress {
        self.0.0.lock().map_or_else(
            |_| Progress::default(),
            |state| {
                let mut progress = state.progress.clone();
                if (state.paused || state.source_missing)
                    && !state.finished
                    && !progress.phase.is_terminal()
                {
                    progress.phase = Phase::Paused;
                }
                progress.source_missing = state.source_missing && !state.finished;
                progress
            },
        )
    }
    pub(crate) fn finish(&self) {
        if let Ok(mut state) = self.0.0.lock() {
            state.finished = true;
        }
    }
    pub(crate) fn is_finished(&self) -> bool {
        self.0.0.lock().is_ok_and(|state| state.finished)
    }
    pub fn pause(&self) {
        if let Ok(mut state) = self.0.0.lock() {
            state.paused = true;
            state.paused_since.get_or_insert_with(Instant::now);
        }
    }
    pub fn resume(&self) {
        if let Ok(mut state) = self.0.0.lock() {
            state.paused = false;
            if let Some(since) = state.paused_since.take() {
                state.paused_total += since.elapsed();
            }
            self.0.1.notify_all();
        }
    }
    /// The source vanished: hold the job paused (the committer flushes what
    /// is already verified) until `regain_source`.
    pub(crate) fn lose_source(&self) {
        if let Ok(mut state) = self.0.0.lock()
            && !state.source_missing
        {
            state.source_missing = true;
            state.paused_before_loss = state.paused;
            state.paused = true;
            state.paused_since.get_or_insert_with(Instant::now);
        }
    }
    /// The same source is back: continue, unless the user had paused first.
    pub(crate) fn regain_source(&self) {
        let resume = self.0.0.lock().is_ok_and(|mut state| {
            let lost = std::mem::take(&mut state.source_missing);
            lost && !state.paused_before_loss
        });
        if resume {
            self.resume();
        }
    }
    pub fn is_source_missing(&self) -> bool {
        self.0.0.lock().is_ok_and(|state| state.source_missing)
    }
    /// Sleeps up to `timeout`, waking early on cancel, resume or pause changes.
    pub(crate) fn wait(&self, timeout: Duration) {
        if let Ok(state) = self.0.0.lock()
            && !state.cancelled
        {
            let _ = self.0.1.wait_timeout(state, timeout);
        }
    }
    /// Time this job has spent paused, including a pause still in progress.
    pub(crate) fn paused_for(&self) -> Duration {
        self.0.0.lock().map_or(Duration::ZERO, |state| {
            state.paused_total + state.paused_since.map_or(Duration::ZERO, |s| s.elapsed())
        })
    }
    pub fn cancel(&self) {
        if let Ok(mut state) = self.0.0.lock() {
            state.cancelled = true;
            self.0.1.notify_all();
        }
    }
    pub(crate) fn is_paused(&self) -> bool {
        self.0.0.lock().is_ok_and(|s| s.paused)
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.0.lock().map_or(true, |s| s.cancelled)
    }
    pub fn checkpoint(&self) -> Result<()> {
        let mut state = self
            .0
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Ingest control lock poisoned"))?;
        while state.paused && !state.cancelled {
            state = self
                .0
                .1
                .wait(state)
                .map_err(|_| anyhow::anyhow!("Ingest control lock poisoned"))?;
        }
        ensure!(!state.cancelled, "Import cancelled");
        Ok(())
    }
}
/// Lifecycle of one import job.
///
/// ```text
/// Idle ─start─▶ Queued ─▶ Copying ⇄ Verifying ─▶ Finalizing ─▶ Indexing ─▶ Completed
///                  │         │  ▲                    │                       Failed
///                  │      pause resume               └──────────────────────▶ Cancelled
///                  │         ▼  │
///                  └──────▶ Paused ─cancel─▶ Cancelled
/// ```
///
/// Serialized as the same lowercase strings earlier releases wrote to manifests,
/// the catalog and the automation API (`""` for no job).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    #[serde(rename = "")]
    Idle,
    Queued,
    Copying,
    Verifying,
    Paused,
    Finalizing,
    Indexing,
    Completed,
    Failed,
    Cancelled,
}
impl Phase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::Queued => "queued",
            Self::Copying => "copying",
            Self::Verifying => "verifying",
            Self::Paused => "paused",
            Self::Finalizing => "finalizing",
            Self::Indexing => "indexing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
    /// A job owns the import worker: new jobs and app exit must wait or cancel.
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Copying
                | Self::Verifying
                | Self::Paused
                | Self::Finalizing
                | Self::Indexing
        )
    }
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
    /// The copy loop is moving bytes (a stale report of this kind must not
    /// override a pause the user already requested).
    pub const fn is_transferring(self) -> bool {
        matches!(self, Self::Copying | Self::Verifying)
    }
}
impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Progress {
    pub job_id: String,
    pub phase: Phase,
    pub completed: usize,
    pub skipped: usize,
    pub failed: usize,
    pub total: usize,
    pub files: usize,
    pub photos: usize,
    pub videos: usize,
    pub bytes: u64,
    pub total_bytes: u64,
    /// Bytes of the plan already handled (copied, or skipped/failed whole
    /// groups), so a byte-weighted bar never stalls behind one large video.
    #[serde(default)]
    pub transferred: u64,
    pub mb_per_second: f64,
    pub eta_seconds: Option<u64>,
    pub destinations: Vec<String>,
    pub errors: Vec<String>,
    pub manifest: Option<PathBuf>,
    pub library_root: Option<PathBuf>,
    /// Common parent of the destinations committed by this job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_folder: Option<PathBuf>,
    /// The scanned source this job reads (a card's mount root or a folder), so
    /// a view showing another card never mistakes this job's events for its own.
    #[serde(default)]
    pub source: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_sources: Vec<PathBuf>,
    /// Where the job reads now when the card came back at another mount point
    /// (a stale `EOS_DIGITAL` makes it `EOS_DIGITAL1`); `None` while it reads
    /// `source`. That path is this job's card too, never a new card.
    #[serde(default)]
    pub current_source: Option<PathBuf>,
    /// The card's filesystem UUID identity (`uuid:…`) when it has one, so the
    /// same card at any mount point is recognised as the copying card.
    #[serde(default)]
    pub volume: Option<String>,
    /// `source` relative to the card's mount root (empty for a whole card).
    #[serde(default)]
    pub volume_path: Option<PathBuf>,
    /// The source disappeared mid-copy (card pulled, reader unplugged): the job
    /// waits, paused, and continues by itself when the same source returns.
    #[serde(default)]
    pub source_missing: bool,
    /// Scan group IDs that failed, so "Retry failed" can plan exactly those.
    #[serde(default)]
    pub failed_ids: Vec<usize>,
    /// Primary source paths of the failed groups: "Retry failed" from another
    /// card's view or from History rescans the source and checks these.
    #[serde(default)]
    pub failed_sources: Vec<PathBuf>,
    /// Videos among `completed`, so results say "4 photos, 1 video".
    #[serde(default)]
    pub completed_videos: usize,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub progress: Progress,
    pub records: Vec<store::ImportRecord>,
}

pub(crate) fn source_time(file: &SourceFile) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(file.mtime_ns.max(0) as u64)
}
