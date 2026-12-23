//! Read-only source scanning, pure naming plans, durable verified ingest.
mod copy;
pub mod naming;
mod relocate;
pub mod store;
#[cfg(test)]
mod tests;
pub mod worker;

use crate::{
    catalog::Catalog,
    indexer,
    kernels::{self, ingest::ExifExtra},
    model::{Flag, Photo, SourceIdentity},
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Group folder dates and timeline sessions by the daily counter's day.
    /// Filename dates and time tokens always use the camera clock.
    pub group_by_shoot_day: bool,
    /// Start each capture day's sequence at 1 in this job. Does not reset
    /// the catalog's counters, including those used for other imports.
    pub restart_day_sequence: bool,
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
            group_by_shoot_day: settings.ingest_group_by_shoot_day,
            restart_day_sequence: settings.ingest_restart_day_sequence,
            collision: settings.ingest_collision.clone(),
            include_videos: settings.ingest_include_videos,
            video_folder: settings.ingest_video_folder.clone(),
            selection: "all".into(),
            min_rating: 1,
            selected_ids: None,
            imported_at_ms: Utc::now().timestamp_millis(),
        }
    }
    /// Folders and the timeline use midnight unless the photographer opts in.
    pub fn grouping_hour(&self) -> u8 {
        if self.group_by_shoot_day {
            self.day_start_hour
        } else {
            0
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

/// Calendar-day sessions for callers without a configured shoot day.
pub fn timeline(scan: &Scan, gap_minutes: u32) -> Vec<TimeGroup> {
    timeline_with_day_start(scan, gap_minutes, 0)
}

/// Session gaps and labels use the original camera clock. A session can cross
/// midnight, but never the boundary used for folder dates.
pub fn timeline_with_day_start(
    scan: &Scan,
    gap_minutes: u32,
    day_start_hour: u8,
) -> Vec<TimeGroup> {
    timeline_from_times(
        scan.groups.iter().map(|g| (g.id, naming::wall_time(g))),
        gap_minutes,
        day_start_hour,
    )
}

/// The scanner already sorted the captures. Link adjacent shots within the
/// gap, breaking the chain at every change of day. A whole session may be
/// longer than the gap. The desktop can reuse its camera times across edits.
pub fn timeline_from_times(
    captures: impl IntoIterator<Item = (usize, chrono::NaiveDateTime)>,
    gap_minutes: u32,
    day_start_hour: u8,
) -> Vec<TimeGroup> {
    let captures: Vec<_> = captures.into_iter().collect();
    if let Some(groups) = kernels::ingest::timeline(&captures, gap_minutes, day_start_hour) {
        return groups;
    }
    let mut groups: Vec<TimeGroup> = Vec::new();
    let gap = chrono::Duration::minutes(i64::from(gap_minutes.max(1)));
    let mut last: Option<(chrono::NaiveDateTime, chrono::NaiveDate)> = None;
    for (id, time) in captures {
        let day = naming::shoot_date(time, day_start_hour);
        if last.is_none_or(|(previous, previous_day)| {
            previous_day != day || (time - previous).abs() > gap
        }) {
            groups.push(TimeGroup {
                month: day.format("%Y-%m").to_string(),
                day: day.to_string(),
                label: time.format("%H:%M").to_string(),
                ids: Vec::new(),
            });
        }
        groups.last_mut().expect("time group").ids.push(id);
        last = Some((time, day));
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
pub fn plan(scan: &Scan, options: IngestOptions, sequences: SequenceState) -> Result<IngestPlan> {
    plan_with_previous(scan, options, sequences, None)
}

/// Only the dispatcher can provide an exclusively owned plan for this same
/// scan, with all source decisions and duplicate classifications unchanged.
pub(crate) fn plan_with_previous(
    scan: &Scan,
    options: IngestOptions,
    mut sequences: SequenceState,
    previous: Option<IngestPlan>,
) -> Result<IngestPlan> {
    options.validate()?;
    let route = options.video_route()?;
    if options.restart_day_sequence {
        sequences.days.clear();
    }
    let mut previous_groups = Vec::new();
    let mut keeps_names = false;
    let timeline = match previous {
        Some(mut old) if old.options.grouping_hour() == options.grouping_hour() => {
            if old.sequences == sequences && old.options.same_inputs_except_checks(&options, &route)
            {
                if old.options.selected_ids == options.selected_ids {
                    old.options = options;
                    old.update_examples(&route);
                    return Ok(old);
                }
                keeps_names = !options.selection_affects_names();
            }
            previous_groups = old.groups;
            old.timeline
        }
        _ => timeline_with_day_start(scan, 60, options.grouping_hour()),
    };
    let mut previous_groups = previous_groups.into_iter().peekable();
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
    let included = |group: &IngestGroup| {
        let decision = &group.photo;
        selected
            .as_ref()
            .map_or(group.selected, |ids| ids.contains(&group.id))
            && (group.kind != "video" || options.include_videos)
            && !decision.trashed
            && match options.selection.as_str() {
                "picks" => decision.flag == Flag::Pick,
                "except_rejects" => decision.flag != Flag::Reject,
                "rated" => decision.rating >= options.min_rating,
                _ => true,
            }
    };
    // Checking names that stay as they are is quicker than making them again in a small import.
    let mut names = if keeps_names && scan.groups.len() < 2000 {
        None
    } else {
        let chosen = scan.groups.iter().filter(|group| included(group));
        kernels::ingest::plan_names(chosen, &options, &route, &sequences)
    };
    let mut groups = Vec::new();
    let mut seconds = HashMap::<i64, u64>::new();
    let mut library_paths = PlanPaths::default();
    let mut video_paths = PlanPaths::default();
    let mut photos = 0;
    let mut videos = 0;
    let mut bytes = 0u64;
    let mut files = 0;
    for group in &scan.groups {
        // Both arrays follow scan order. Advance even when this group is now unchecked.
        let previous = previous_groups.next_if(|old| old.group.id == group.id);
        if !included(group) {
            continue;
        }
        let planned = if let Some(names) = &mut names {
            names.next(group, previous)
        } else {
            let letter = seconds
                .entry(group.capture_ms.div_euclid(1000))
                .or_default();
            let session = groups.len() as u64;
            let previous = previous.filter(|p| keeps_names && !p.may_have_collision_suffix());
            let mut planned = match previous {
                Some(mut old) => {
                    old.session = session;
                    old.letter = *letter;
                    old
                }
                None => name_group(group, &options, &sequences, session, *letter)?,
            };
            // Videos in a folder of their own share no names with the library.
            if group.kind == "video" && route.separate_root().is_some() {
                video_paths.reserve(&mut planned);
            } else {
                library_paths.reserve(&mut planned);
            }
            sequences.stored += 1;
            *sequences.days.entry(planned.day.clone()).or_default() += 1;
            *letter += 1;
            planned
        };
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
    let mut plan = IngestPlan {
        source: scan.source.clone(),
        additional_sources: scan.additional_sources.clone(),
        options,
        sequences: initial,
        groups,
        photos,
        videos,
        bytes,
        files,
        example: None,
        video_example: None,
        timeline,
    };
    plan.update_examples(&route);
    Ok(plan)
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
    // Each example is a full destination path, under the root it is written to.
    fn update_examples(&mut self, route: &crate::videos::VideoRoute) {
        let first = |video: bool| {
            self.groups
                .iter()
                .find(|g| (g.group.kind == "video") == video)
                .and_then(|g| g.files.first())
                .map(|f| video_root(route, &self.options.library_root, video).join(&f.relative))
        };
        self.video_example = (*route != crate::videos::VideoRoute::WithPhotos)
            .then(|| first(true))
            .flatten();
        self.example = first(false).or_else(|| first(true));
    }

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
    let (mut folder, stem, day) = context.expand_names()?;
    if group.kind == "video"
        && let crate::videos::VideoRoute::Subfolder(sub) = options.video_route()?
    {
        folder = sub.join(folder);
    }
    let mut used = HashSet::new();
    let count = 1 + usize::from(group.companion.is_some()) + group.sidecars.len();
    let mut files = Vec::with_capacity(count);
    for source in group.files() {
        let suffix = naming::member_suffix(&source.path, group);
        let mut name = format!("{}{suffix}", stem.display());
        let mut alternate = 0;
        while count > 1 && !used.insert(name.to_lowercase()) {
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
        day,
        session,
        letter,
    })
}

// Split before folding. "a.raw.xmp" can become either "a-1.raw.xmp"
// (extension-style sidecar) or "a.raw-1.xmp" (stem "a.raw").
type MemberName = (String, String);

#[derive(Default)]
struct PlanPaths {
    taken: HashSet<String>,
    // At least one of these members blocks each positive number below the
    // bound. Other companions can change without invalidating that fact.
    next: HashMap<Vec<MemberName>, usize>,
}
impl PlanPaths {
    /// Reserve the whole group or report the first conflicting member.
    fn try_reserve(&mut self, files: &[PlannedFile]) -> Result<(), usize> {
        let key = |file: &PlannedFile| file.relative.to_string_lossy().to_lowercase();
        if let [file] = files {
            return self.taken.insert(key(file)).then_some(()).ok_or(0);
        }
        let mut names = Vec::with_capacity(files.len());
        for (i, name) in files.iter().map(key).enumerate() {
            if self.taken.contains(&name) {
                return Err(i);
            }
            names.push(name);
        }
        self.taken.extend(names);
        Ok(())
    }

    fn reserve(&mut self, planned: &mut PlannedGroup) {
        let Err(first) = self.try_reserve(&planned.files) else {
            return;
        };
        let member = |i: usize| {
            let file = &planned.files[i];
            let suffix = naming::member_suffix(&file.source.path, &planned.group);
            let path = file.relative.to_string_lossy();
            let base = path.strip_suffix(&suffix).unwrap_or(&path);
            (base.to_lowercase(), suffix.to_lowercase())
        };
        let mut blockers = vec![member(first)];
        let mut known = self.next.get(&blockers).copied().unwrap_or(1);
        let mut number = known;
        loop {
            // A literal stem like "a-2" or a different companion set can
            // have claimed the next number since we last saw these names.
            let files = suffixed(&planned.files, &planned.group, number);
            let Err(i) = self.try_reserve(&files) else {
                self.next.insert(blockers, number + 1);
                planned.files = files;
                return;
            };
            // Only members that blocked numbered candidates are needed to
            // justify the skip. Keep the key independent of their order.
            if number == 1 {
                blockers.clear();
            }
            let blocked = member(i);
            if let Err(index) = blockers.binary_search(&blocked) {
                // Save the run we just ruled out before another member joins
                // the key, so e.g. a long run of literal RAW names is scanned once.
                if number > known {
                    self.next.insert(blockers.clone(), number);
                }
                blockers.insert(index, blocked);
                known = self.next.get(&blockers).copied().unwrap_or(1);
            }
            number = (number + 1).max(known);
        }
    }
}

impl PlannedGroup {
    /// A collision adds "-<number>" to *every* member (see suffixed).
    /// Re-expand any possible match, including literal names like A-1,
    /// since an unchecked earlier group may have freed the unsuffixed name.
    /// Reused names still go through PlanPaths for newly checked conflicts.
    fn may_have_collision_suffix(&self) -> bool {
        self.files[0].relative.file_name().is_none_or(|name| {
            name.as_encoded_bytes()
                .windows(2)
                .any(|pair| pair[0] == b'-' && pair[1].is_ascii_digit())
        })
    }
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
    scan_internal([path], catalog, batch, control, false, |_| {})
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
        |_| {},
    )
}
pub fn scan_card(
    path: &Path,
    catalog: &Catalog,
    batch: impl FnMut(&[IngestGroup]),
    control: &Control,
) -> Result<Scan> {
    scan_internal([path], catalog, batch, control, true, |_| {})
}
fn scan_internal<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    catalog: &Catalog,
    mut batch: impl FnMut(&[IngestGroup]),
    control: &Control,
    card: bool,
    mut missing: impl FnMut(usize),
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
    let mut moves = relocate::Search::new(&sources, control);
    let mut published = 0;
    // Each directory is enumerated once. Queue its children in filesystem order
    // for the same depth-first IDs, publishing complete groups before descending.
    let mut directories: Vec<_> = sources.iter().cloned().zip(&volumes).rev().collect();
    let mut extensions = HashMap::new();
    while let Some((directory, volume)) = directories.pop() {
        control.checkpoint()?;
        let card_root = card && selected.contains(&directory);
        let first_child = directories.len();
        let mut by_stem = BTreeMap::<String, Vec<ScanCandidate>>::new();
        let mut sidecars = HashMap::<String, Vec<SourceFile>>::new();
        let mut proxies = Vec::new();
        let mut warnings = Vec::new();
        // A queued child may have been replaced by a symlink since its parent
        // was scanned. Do not follow it even as the root of this shallow walk.
        let mut children = walkdir::WalkDir::new(directory)
            .follow_links(false)
            .follow_root_links(false)
            .max_depth(1)
            .into_iter();
        // The first item describes the directory itself. A failed stat here
        // is distinct from a failure opening its contents below.
        if let Some(Err(error)) = children.next() {
            result.warnings.push(error.to_string());
            continue;
        }
        for (position, entry) in children.enumerate() {
            control.checkpoint()?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    // Keep both the directory-open and walk diagnostics without
                    // opening the directory again. Card roots only had the latter.
                    if !card_root
                        && error.depth() == 0
                        && let (Some(path), Some(cause)) = (error.path(), error.io_error())
                    {
                        result.warnings.push(format!("{}: {cause}", path.display()));
                    }
                    warnings.push((position, error.to_string()));
                    continue;
                }
            };
            if entry.file_type().is_dir() {
                // Explicit descendants get their own walk, even when normally
                // excluded by name (such as a selected Screenshots folder).
                if allowed(&entry)
                    && !selected.contains(entry.path())
                    && (!card_root
                        || ["dcim", "private", "mp_root"]
                            .iter()
                            .any(|name| entry.file_name().eq_ignore_ascii_case(name)))
                {
                    directories.push((entry.into_path(), volume));
                }
                continue;
            }
            if card_root
                || !entry.file_type().is_file()
                || entry.file_name().as_encoded_bytes().starts_with(b".")
            {
                continue;
            }
            let path = entry.into_path();
            let known = scan_kind(&path, &mut extensions);
            // Pairing needs every name, but the first screen need not wait
            // for a stat of every still on the card. Clips and sidecars must
            // be resolved now so LRV and extension-style attachments work.
            if let Some(
                kind @ (ScanKind::Raw | ScanKind::Jpeg | ScanKind::Heif | ScanKind::Photo),
            ) = known
            {
                by_stem
                    .entry(scan_stem(&path))
                    .or_default()
                    .push(ScanCandidate::Still {
                        kind,
                        position,
                        path,
                    });
                continue;
            }
            let Some(file) = scan_file(path, position, known.is_some(), &mut warnings) else {
                continue;
            };
            let kind = if let Some(kind) = known {
                kind
            } else if file.size >= 64 * 1024
                && crate::videos::sniff_path(&file.path).is_some_and(crate::videos::is_video_mime)
            {
                // The bounded MIME read already checked readability. Never cache
                // a sniffed result for other files with the same extension.
                ScanKind::Video
            } else {
                continue;
            };
            let stem = scan_stem(&file.path);
            let member = ScanMember {
                kind,
                position,
                file,
            };
            if matches!(
                known,
                Some(ScanKind::Video | ScanKind::Proxy | ScanKind::Sidecar)
            ) {
                member.check_readable(&mut warnings);
            }
            match kind {
                ScanKind::Sidecar => sidecars.entry(stem).or_default().push(member.file),
                ScanKind::Proxy => proxies.push((stem, member)),
                _ => by_stem
                    .entry(stem)
                    .or_default()
                    .push(ScanCandidate::Clip(member)),
            }
        }
        directories[first_child..].reverse();
        // Only a main clip makes an LRV a sidecar. Resolve this before claiming
        // sidecars by name, including those named after a file's full basename.
        for (stem, proxy) in proxies {
            control.checkpoint()?;
            if by_stem.get(&stem).is_some_and(|files| {
                files.iter().any(
                    |f| matches!(f, ScanCandidate::Clip(member) if member.kind == ScanKind::Video),
                )
            }) {
                sidecars.entry(stem).or_default().push(proxy.file);
            } else {
                by_stem
                    .entry(stem)
                    .or_default()
                    .push(ScanCandidate::Clip(proxy));
            }
        }
        for files in sidecars.values_mut() {
            control.checkpoint()?;
            files.sort_by(|a, b| a.path.cmp(&b.path));
        }
        let mut claimed = HashSet::new();
        let mut media = Vec::new();
        for (stem, candidates) in by_stem {
            // Resolve the entire stem before choosing a RAW or companion. A
            // missing, empty or replaced member cannot claim its sidecars.
            for candidate in candidates {
                control.checkpoint()?;
                media.push(match candidate {
                    ScanCandidate::Still {
                        kind,
                        position,
                        path,
                    } => {
                        let Some(file) = scan_file(path, position, true, &mut warnings) else {
                            continue;
                        };
                        ScanMember {
                            kind,
                            position,
                            file,
                        }
                    }
                    ScanCandidate::Clip(member) => member,
                });
            }
            // RAW first, then JPEG, then all other media in path order.
            media.sort_by(|a, b| {
                a.kind
                    .rank()
                    .cmp(&b.kind.rank())
                    .then_with(|| a.file.path.cmp(&b.file.path))
            });
            while !media.is_empty() {
                control.checkpoint()?;
                let main = media.remove(0);
                let paired = if main.kind == ScanKind::Raw {
                    media
                        .iter()
                        .position(|f| matches!(f.kind, ScanKind::Jpeg | ScanKind::Heif))
                        .map(|n| media.remove(n))
                } else {
                    None
                };
                let primary = &main.file;
                let companion = paired.as_ref().map(|f| &f.file);
                let attached = if sidecars.is_empty() {
                    Vec::new()
                } else {
                    let names = std::iter::once(primary).chain(companion).map(|f| {
                        f.path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase()
                    });
                    let files = sidecars
                        .get(&stem)
                        .into_iter()
                        .chain(names.filter_map(|key| sidecars.get(&key)))
                        .flatten()
                        .filter(|file| !claimed.contains(&file.path))
                        .cloned()
                        .collect::<Vec<_>>();
                    claimed.extend(files.iter().map(|file| file.path.clone()));
                    files
                };
                let video = matches!(main.kind, ScanKind::Video | ScanKind::Proxy);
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
                    companion_path: companion.map(|f| f.path.clone()),
                    companion_size_bytes: companion.map_or(0, |f| f.size),
                    companion_modified_at: companion.map_or(0, |f| f.mtime_ns / 1_000_000),
                    ..Default::default()
                };
                let mut make = String::new();
                let mut serial = String::new();
                let mut warning = None;
                if !video {
                    match main.read_exif(&mut photo, &mut warnings) {
                        Ok(Some(extra)) => {
                            photo.metadata_version = indexer::exif_version(&photo, extra.sensor);
                            make = extra.make;
                            serial = extra.serial;
                        }
                        Ok(None) => {}
                        Err(error) => warning = Some(format!("Metadata: {error:#}")),
                    }
                    if let Some(member) = &paired {
                        if !indexer::metadata_incomplete(&photo) {
                            member.check_readable(&mut warnings);
                        } else {
                            let mut fallback = Photo::default();
                            match member.read_exif(&mut fallback, &mut warnings) {
                                Ok(Some(_)) => {
                                    indexer::fill_missing_metadata(&mut photo, &fallback)
                                }
                                Ok(None) => {}
                                Err(_) => photo.metadata_version = 0,
                            }
                        }
                    }
                }
                if let Some(decision) = decisions
                    .get(&primary.path)
                    .or_else(|| companion.and_then(|f| decisions.get(&f.path)))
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
                    primary: main.file,
                    companion: paired.map(|f| f.file),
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
                group.seen =
                    catalog.ingest_match(&group, Some(&mut moves), || missing(group.id))?;
                group.selected = group.seen.is_none();
                result.groups.push(group);
                // Start thumbnail work as soon as the first tiles have their
                // pair, sidecars and history. Amortize later UI notifications.
                let batch_size = if published == 0 { 16 } else { 128 };
                if result.groups.len() - published >= batch_size {
                    batch(&result.groups[published..]);
                    published = result.groups.len();
                }
            }
        }
        // Photo opens happen in group order. Report their failures in the
        // original directory order alongside video, sidecar and stat warnings.
        warnings.sort_unstable_by_key(|(position, _)| *position);
        result.warnings.extend(warnings.into_iter().map(|(_, w)| w));
        if published < result.groups.len() {
            batch(&result.groups[published..]);
            published = result.groups.len();
        }
        control.checkpoint()?;
    }
    moves.save(catalog)?;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanKind {
    Raw,
    Jpeg,
    Heif,
    Photo,
    Video,
    Proxy,
    Sidecar,
}

impl ScanKind {
    fn rank(self) -> u8 {
        match self {
            Self::Raw => 0,
            Self::Jpeg => 1,
            _ => 2,
        }
    }
}

// Reuse the shared format registries once per recognized extension spelling.
// Unknown extensions must still go through the size and MIME checks per file.
fn scan_kind(
    path: &Path,
    extensions: &mut HashMap<std::ffi::OsString, ScanKind>,
) -> Option<ScanKind> {
    let ext = path.extension()?;
    if let Some(&kind) = extensions.get(ext) {
        return Some(kind);
    }
    let kind = if indexer::is_photo(path) {
        match extension(path).as_str() {
            "jpg" | "jpeg" => ScanKind::Jpeg,
            "heif" | "heic" | "hif" => ScanKind::Heif,
            _ if indexer::is_raw(path) => ScanKind::Raw,
            _ => ScanKind::Photo,
        }
    } else if is_video(path) {
        if extension(path) == "lrv" {
            ScanKind::Proxy
        } else {
            ScanKind::Video
        }
    } else if is_sidecar(path) {
        ScanKind::Sidecar
    } else {
        return None;
    };
    extensions.insert(ext.to_owned(), kind);
    Some(kind)
}

struct ScanMember {
    kind: ScanKind,
    position: usize,
    file: SourceFile,
}

enum ScanCandidate {
    Still {
        kind: ScanKind,
        position: usize,
        path: PathBuf,
    },
    Clip(ScanMember),
}

fn scan_stem(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

fn scan_file(
    path: PathBuf,
    position: usize,
    known: bool,
    warnings: &mut Vec<(usize, String)>,
) -> Option<SourceFile> {
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return None,
        Err(error) => {
            if known {
                warnings.push((position, format!("{}: {error}", path.display())));
            }
            return None;
        }
    };
    if known && metadata.len() == 0 {
        warnings.push((position, format!("Zero-length file: {}", path.display())));
        return None;
    }
    Some(SourceFile {
        path,
        size: metadata.len(),
        mtime_ns: modified_ns(&metadata),
    })
}

impl ScanMember {
    fn check_readable(&self, warnings: &mut Vec<(usize, String)>) {
        if let Err(error) = fs::File::open(&self.file.path) {
            // Retain the member so copy rolls back the whole group on failure.
            let message = format!("Unreadable {}: {error}", self.file.path.display());
            warnings.push((self.position, message));
        }
    }

    fn read_exif(
        &self,
        photo: &mut Photo,
        warnings: &mut Vec<(usize, String)>,
    ) -> Result<Option<ExifExtra>> {
        // A bounded EXIF read (including no EXIF) already opens the file.
        // Only an I/O error needs a probe to distinguish open and read failures.
        let path = &self.file.path;
        fs::File::open(path)
            .map_err(anyhow::Error::from)
            .and_then(|mut file| indexer::exif_into(path, &mut file, photo, indexer::is_raw(path)))
            .inspect_err(|error| {
                if error.is::<std::io::Error>() {
                    self.check_readable(warnings);
                }
            })
    }
}

#[cfg(test)]
mod scan_tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, PathBuf, Catalog) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let folder = root.join("source");
        fs::create_dir(&folder).unwrap();
        let catalog = Catalog::open(&root.join("catalog.sqlite3")).unwrap();
        (temp, folder, catalog)
    }

    #[test]
    fn scan_orders_pairs_and_sidecars_and_sniffs_each_unknown_file() {
        let (_temp, root, catalog) = fixture();
        for name in [
            "solo.LRV",
            "a.HiF",
            "A.OrF",
            "A.JpEg",
            "A.nef",
            "A.MOV",
            "A.XMP",
            "A.THM",
            "a.NEF.xmp",
            "a.jpeg.aae",
            "clip.LrV",
            "broken.jpg",
        ] {
            fs::write(root.join(name), b"readable, no EXIF").unwrap();
        }
        for (name, brand, size) in [
            ("clip.dat", b"isom", 65536),
            ("still.dat", b"heic", 65536),
            ("tiny.dat", b"isom", 65535),
            ("unnamed", b"isom", 65536),
        ] {
            let mut bytes = b"\0\0\0\x18ftyp".to_vec();
            bytes.extend_from_slice(brand);
            bytes.resize(size, 0);
            fs::write(root.join(name), bytes).unwrap();
        }
        let mut streamed = Vec::new();
        let result = scan(
            &root,
            &catalog,
            |batch| {
                for group in batch {
                    assert_eq!(group.id, streamed.len());
                    streamed.push((
                        group.kind.clone(),
                        group
                            .files()
                            .map(|file| file.path.clone())
                            .collect::<Vec<_>>(),
                    ));
                }
            },
            &Control::default(),
        )
        .unwrap();
        assert!(result.warnings.is_empty());
        let group = |kind: &str, names: &[&str]| {
            (
                kind.to_owned(),
                names.iter().map(|name| root.join(name)).collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            streamed,
            [
                group(
                    "photo",
                    &["A.OrF", "A.JpEg", "A.THM", "A.XMP", "a.jpeg.aae"]
                ),
                group("photo", &["A.nef", "a.HiF", "a.NEF.xmp"]),
                group("video", &["A.MOV"]),
                group("photo", &["broken.jpg"]),
                group("video", &["clip.dat", "clip.LrV"]),
                group("video", &["solo.LRV"]),
                group("video", &["unnamed"]),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn scan_checks_later_stills_when_their_stem_is_reached_before_pairing() {
        let (temp, root, catalog) = fixture();
        let outside = temp.path().join("outside.jpg");
        fs::write(&outside, b"outside").unwrap();
        for n in 0..19 {
            for ext in ["ORF", "JPG", "XMP"] {
                fs::write(root.join(format!("p{n:02}.{ext}")), b"initial").unwrap();
            }
        }
        let mut batches = Vec::new();
        let scan = scan(
            &root,
            &catalog,
            |batch| {
                if batches.is_empty() {
                    assert_eq!(batch.len(), 16);
                    assert!(batch.iter().all(|g| g.files().count() == 3));
                    // A camera can still be writing to the end of a large
                    // directory when its first complete groups are published.
                    fs::write(root.join("p16.JPG"), b"finished jpeg").unwrap();
                    fs::write(root.join("p17.ORF"), b"").unwrap();
                    fs::remove_file(root.join("p18.JPG")).unwrap();
                    std::os::unix::fs::symlink(&outside, root.join("p18.JPG")).unwrap();
                }
                batches.push(batch.len());
            },
            &Control::default(),
        )
        .unwrap();
        assert_eq!(batches, [16, 3]);
        let by_id = |id| scan.groups.iter().find(|g| g.id == id).unwrap();
        let paired = by_id(16);
        assert_eq!(paired.companion.as_ref().unwrap().size, 13);
        assert_eq!(paired.photo.companion_size_bytes, 13);
        for (id, stem, ext) in [(17, "p17", "JPG"), (18, "p18", "ORF")] {
            let single = by_id(id);
            assert_eq!(single.primary.path, root.join(format!("{stem}.{ext}")));
            assert!(single.companion.is_none());
            assert_eq!(single.sidecars.len(), 1);
            assert_eq!(single.sidecars[0].path, root.join(format!("{stem}.XMP")));
        }
        assert_eq!(
            scan.warnings,
            [format!(
                "Zero-length file: {}",
                root.join("p17.ORF").display()
            )]
        );
    }

    #[cfg(unix)]
    #[test]
    fn scan_does_not_follow_a_queued_folder_replaced_by_a_symlink() {
        let (temp, root, catalog) = fixture();
        let child = root.join("child");
        fs::create_dir(&child).unwrap();
        fs::write(root.join("first.mov"), b"clip").unwrap();
        fs::write(temp.path().join("outside.mov"), b"unselected").unwrap();
        let result = scan(
            &root,
            &catalog,
            |_| {
                fs::remove_dir(&child).unwrap();
                std::os::unix::fs::symlink(temp.path(), &child).unwrap();
            },
            &Control::default(),
        )
        .unwrap();
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0].photo.filename, "first.mov");
    }

    #[test]
    fn scan_streams_complete_first_tiles_then_larger_batches_and_honors_cancellation() {
        let (_temp, root, catalog) = fixture();
        for name in ["first.orf", "first.jpg", "first.xmp"] {
            fs::write(root.join(name), b"photo without EXIF").unwrap();
        }
        let marked = scan(&root, &catalog, |_| {}, &Control::default()).unwrap();
        catalog.ingest_mark_imported(&marked.groups).unwrap();
        for n in 0..144 {
            fs::write(root.join(format!("video{n:03}.mov")), b"video").unwrap();
        }
        let mut batches = Vec::new();
        let mut next_id = 0;
        let result = scan(
            &root,
            &catalog,
            |batch| {
                if batches.is_empty() {
                    let first = &batch[0];
                    assert_eq!(first.files().count(), 3);
                    assert_eq!(first.seen.as_ref().unwrap().matched_by, "mtime_timezone");
                    assert!(!first.selected);
                }
                for group in batch {
                    assert_eq!(group.id, next_id);
                    assert_eq!(group.selected, group.id != 0);
                    next_id += 1;
                }
                batches.push(batch.len());
            },
            &Control::default(),
        )
        .unwrap();
        assert_eq!(batches, [16, 128, 1]);
        assert_eq!(result.groups.len(), next_id);

        let control = Control::default();
        let error = scan(
            &root,
            &catalog,
            |batch| {
                assert_eq!(batch.len(), 16);
                control.cancel();
            },
            &control,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "Import cancelled");
    }

    #[test]
    fn scan_honors_cancellation_from_the_last_batch() {
        let (_temp, root, catalog) = fixture();
        fs::write(root.join("first.mov"), b"clip").unwrap();
        let control = Control::default();
        let error = scan(&root, &catalog, |_| control.cancel(), &control).unwrap_err();
        assert_eq!(error.to_string(), "Import cancelled");
    }

    #[cfg(unix)]
    #[test]
    fn scan_retains_unreadable_members_even_when_companion_metadata_is_skipped() {
        use exif::{Field, In, Tag, Value, experimental::Writer};
        use std::os::unix::fs::PermissionsExt;

        let (_temp, root, catalog) = fixture();
        let text = |s: &str| Value::Ascii(vec![s.as_bytes().to_vec()]);
        let number = |num| Value::Rational(vec![exif::Rational { num, denom: 1 }]);
        let fields = [
            (Tag::ImageWidth, Value::Long(vec![640])),
            (Tag::ImageLength, Value::Long(vec![480])),
            (Tag::Orientation, Value::Short(vec![1])),
            (Tag::Model, text("Camera")),
            (Tag::LensModel, text("Lens")),
            (Tag::PhotographicSensitivity, Value::Short(vec![200])),
            (Tag::FNumber, number(4)),
            (Tag::ExposureTime, number(1)),
            (Tag::FocalLength, number(50)),
            (Tag::DateTimeOriginal, text("2025:09:01 11:30:00")),
            (Tag::OffsetTimeOriginal, text("+05:30")),
        ]
        .map(|(tag, value)| Field {
            tag,
            ifd_num: In::PRIMARY,
            value,
        });
        let mut writer = Writer::new();
        for field in &fields {
            writer.push_field(field);
        }
        let mut tiff = std::io::Cursor::new(Vec::new());
        writer.write(&mut tiff, true).unwrap();
        fs::write(root.join("full.ORF"), tiff.get_ref()).unwrap();
        fs::write(root.join("fallback.JPG"), tiff.get_ref()).unwrap();
        fs::write(root.join("empty.ORF"), b"no metadata").unwrap();
        let unreadable = [
            "full.JPG",
            "fallback.ORF",
            "empty.heic",
            "clip.MOV",
            "clip.xmp",
        ];
        for name in unreadable {
            let path = root.join(name);
            fs::write(&path, b"locked").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        }
        let expected: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter_map(|path| {
                let error = fs::File::open(&path).err()?;
                Some(format!("Unreadable {}: {error}", path.display()))
            })
            .collect();
        if expected.is_empty() {
            return; // Elevated test runners can bypass file permissions.
        }
        let result = scan(&root, &catalog, |_| {}, &Control::default()).unwrap();
        assert_eq!(result.groups.len(), 4);
        assert_eq!(result.warnings, expected);
        for name in unreadable {
            let path = root.join(name);
            assert!(
                result
                    .groups
                    .iter()
                    .flat_map(IngestGroup::files)
                    .any(|f| f.path == path)
            );
        }
        let find = |name| {
            result
                .groups
                .iter()
                .find(|g| g.photo.filename == name)
                .unwrap()
        };
        assert!(!indexer::metadata_incomplete(&find("full.ORF").photo));
        assert_eq!(find("fallback.ORF").capture_kind, "offset");
        assert_eq!(find("fallback.ORF").capture_ms, find("full.ORF").capture_ms);
    }
    #[test]
    fn imported_rows_match_an_index_of_the_library_without_reading_complete_headers_again() {
        use exif::{Field, In, Rational, Tag, Value, experimental::Writer};
        let (_temp, root, catalog) = fixture();
        let text = |value: &str| Value::Ascii(vec![value.as_bytes().to_vec()]);
        let size = [
            (Tag::ImageWidth, Value::Long(vec![640])),
            (Tag::ImageLength, Value::Long(vec![480])),
        ];
        let base = [
            (Tag::Orientation, Value::Short(vec![6])),
            (Tag::Model, text("Camera")),
            (Tag::DateTimeOriginal, text("2025:09:01 11:30:00")),
        ];
        let rest = [
            (Tag::LensModel, text("Lens")),
            (Tag::PhotographicSensitivity, Value::Short(vec![200])),
            (
                Tag::FNumber,
                Value::Rational(vec![Rational { num: 4, denom: 1 }]),
            ),
            (Tag::OffsetTimeOriginal, text("+05:30")),
        ];
        let tiff = |parts: &[&[(Tag, Value)]]| {
            let fields: Vec<_> = parts
                .concat()
                .into_iter()
                .map(|(tag, value)| Field {
                    tag,
                    ifd_num: In::PRIMARY,
                    value,
                })
                .collect();
            let mut writer = Writer::new();
            fields.iter().for_each(|field| writer.push_field(field));
            let mut tiff = std::io::Cursor::new(Vec::new());
            writer.write(&mut tiff, true).unwrap();
            tiff.into_inner()
        };
        let mut plain = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(32, 24)
            .write_to(&mut plain, image::ImageFormat::Jpeg)
            .unwrap();
        let plain = plain.into_inner();
        let jpeg = |tiff: &[u8]| {
            let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1];
            bytes.extend((tiff.len() as u16 + 8).to_be_bytes());
            bytes.extend(b"Exif\0\0");
            bytes.extend(tiff);
            bytes.extend(&plain[2..]);
            bytes
        };
        let full = tiff(&[&size, &base, &rest]);
        let short = tiff(&[&size, &base]);
        let sizeless = tiff(&[&base, &rest]);
        let unrotated = tiff(&[&size, &rest]);
        // The first word is what the import alone settles.
        let files: [(bool, &str, Vec<u8>); 16] = [
            (true, "alone.JPG", jpeg(&full)),
            (true, "short.jpeg", jpeg(&short)),
            (false, "sizeless.jpg", jpeg(&sizeless)),
            (false, "unrotated.jpg", jpeg(&unrotated)),
            (false, "plain.jpg", plain.clone()),
            (false, "broken.jpg", b"broken".to_vec()),
            (true, "pair.ORF", full.clone()),
            (false, "pair.JPG", jpeg(&short)),
            (true, "filled.ORF", short.clone()),
            (false, "filled.JPG", jpeg(&full)),
            (false, "sized.ORF", sizeless.clone()),
            (false, "sized.JPG", jpeg(&full)),
            (false, "damaged.ORF", short.clone()),
            (false, "damaged.JPG", b"broken".to_vec()),
            (true, "alone.ARW.arw", full.clone()),
            (false, "still.PNG", b"broken".to_vec()),
        ];
        for (_, name, bytes) in &files {
            fs::write(root.join(name), bytes).unwrap();
        }
        let library = root.with_file_name("library");
        fs::create_dir(&library).unwrap();
        let options = IngestOptions {
            library_root: library.clone(),
            folder_template: String::new(),
            file_template: "{original}".into(),
            backup_roots: Vec::new(),
            ..Default::default()
        };
        let scanned = scan(&root, &catalog, |_| {}, &Control::default()).unwrap();
        let plan = plan(&scanned, options, SequenceState::default()).unwrap();
        execute(&plan, &catalog, &Control::default(), |_| {}).unwrap();

        let index = |catalog: &Catalog| {
            let index = indexer::Indexer::start(
                catalog.clone(),
                library.clone(),
                indexer::IndexOptions::default(),
            );
            let unchanged = loop {
                match index.recv_timeout(Duration::from_secs(60)).unwrap() {
                    indexer::IndexEvent::Finished(progress) => break progress.unchanged,
                    indexer::IndexEvent::Failed { message, .. } => panic!("{message}"),
                    _ => {}
                }
            };
            index.join().unwrap();
            let mut photos = catalog.photos().unwrap();
            photos.sort_by(|a, b| a.path.cmp(&b.path));
            photos.iter_mut().for_each(|photo| photo.id = 0);
            (unchanged, photos)
        };
        let fresh = Catalog::open(&root.with_file_name("fresh.sqlite3")).unwrap();
        let (unchanged, photos) = index(&catalog);
        assert_eq!(photos, index(&fresh).1);
        assert_eq!(unchanged, files.iter().filter(|file| file.0).count() as u64);
    }
}

/// Source and mount point of each line of `/proc/mounts`.
#[cfg(target_os = "linux")]
pub(crate) fn mount_points(mounts: &str) -> Vec<[String; 2]> {
    if let Some(rows) = kernels::ingest::mounts(mounts) {
        return rows;
    }
    mounts
        .lines()
        .filter_map(|row| {
            let mut fields = row.split_whitespace();
            let (source, mount) = (fields.next()?, fields.next()?);
            let mount = mount.replace("\\040", " ").replace("\\134", "\\");
            Some([source.to_owned(), mount])
        })
        .collect()
}

/// Use a block-volume UUID when available, label as fallback; folder identity is
/// intentionally independent of the current mount prefix. Seen lookup never needs it.
pub fn volume_identity(path: &Path) -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
            let mut best = (0, String::new());
            for [source, mount] in mount_points(&mounts) {
                if path.starts_with(&mount) && mount.len() >= best.0 {
                    best = (mount.len(), source);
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
    /// Sent with the terminal worker event for an explicit retry. History
    /// already stores this in the approved options, outside progress counts.
    #[serde(skip)]
    pub job_code: String,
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
    /// Committed primary stills for this job's terminal UI event. Require
    /// both the catalog ID and the verified library files to still match.
    #[serde(skip)]
    pub imported_photos: Arc<HashMap<i64, SourceIdentity>>,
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
