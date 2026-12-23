use super::*;
use shadowroom::ingest::{
    self, IngestGroup, IngestOptions, Progress, Scan,
    worker::{Event, PlanSummary, QueuedJob},
};
use shadowroom::kernels::desktop::SessionCounts;
use std::time::Instant;

mod captures;
mod deep_check;
mod loupe;
mod video;

/// A card may be remounted under a different name while its scan is open.
/// Keep using the full volume identity for matching, never for the UI label.
fn card_title(scan: &Scan, drives: &[Drive]) -> String {
    let uuid = scan.volume.strip_prefix("uuid:");
    let name = drives
        .iter()
        .find(|d| !scan.volume.is_empty() && d.volume == scan.volume)
        .map(|d| d.name.as_str())
        .or_else(|| scan.volume.strip_prefix("label:"))
        .filter(|s| !s.trim().is_empty())
        .or_else(|| scan.source.file_name().and_then(|n| n.to_str()));
    if let Some(name) =
        name.filter(|n| !n.trim().is_empty() && !uuid.is_some_and(|id| id.eq_ignore_ascii_case(n)))
    {
        return format!("Card “{name}”");
    }
    if let Some(id) = uuid
        .and_then(|id| id.get(id.len().saturating_sub(4)..))
        .filter(|s| !s.is_empty())
    {
        return format!("Card ending in {id}");
    }
    "This card".to_owned()
}

/// A row of the Import timeline: a day header, or one of its sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum TimelineRow {
    Day(usize),
    Session(usize, usize),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ImportMedia {
    #[default]
    All,
    Photos,
    Videos,
}

impl ImportMedia {
    fn matches(self, group: &IngestGroup) -> bool {
        match self {
            Self::All => true,
            Self::Photos => group.kind != "video",
            Self::Videos => group.kind == "video",
        }
    }

    fn count(self, total: usize, videos: usize) -> usize {
        match self {
            Self::All => total,
            Self::Photos => total - videos,
            Self::Videos => videos,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportPanel {
    Photos,
    Timeline,
    Destination,
}

const IMPORT_RESIZE_HANDLE: f32 = space::SM;
// GPUI seeks by measured height. Keep enough rows above the viewport for
// Page Up after a jump to the end, even when several jobs are unfolded.
const HISTORY_OVERDRAW: f32 = 1080.;
const INLINE_PROBLEMS: usize = 8;

fn problem_scroll() -> ListState {
    ListState::new(0, ListAlignment::Top, px(160.))
}

/// Source scan lifecycle of the Import view.
///
/// ```text
/// Idle ─request─▶ Scanning ─Scanned─▶ Ready
///                    │  ▲
///   enqueue/worker   │  └─request (rescan)
///   error            ▼
///                  Failed
/// ```
///
/// Every path out of `Scanning` is explicit: a scan that could not be queued, or
/// that the worker rejected or aborted, ends in `Failed` instead of leaving the
/// view (and plan/start gating) stuck on "scanning" forever.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ScanState {
    #[default]
    Idle,
    Scanning,
    Ready,
    Failed,
}

/// What a click or key does to the Import grid's current tile and import set.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GridPick {
    /// Plain click or arrow: move the current tile only.
    Focus,
    /// Ctrl/Cmd-click or a checkbox outside the highlight toggles one item.
    Toggle,
    /// Shift-click or Shift-arrow extends the highlight without changing checks.
    Range,
    /// Shift-click on a checkbox applies the anchor's check to the range.
    Paint,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum IngestMenu {
    Selection,
    /// Time gap that splits the timeline into sessions.
    Gap,
}

const SELECTIONS: [(&str, &str); 4] = [
    ("all", "All checked"),
    ("picks", "Picks"),
    ("except_rejects", "Everything except rejects"),
    ("rated", "Rated photos"),
];

/// The same geometry drives the visible panels and the virtualized grid.
#[derive(Clone, Copy)]
struct ImportLayout {
    timeline: f32,
    destination: f32,
    grid: f32,
}

impl ImportLayout {
    fn new(width: f32, timeline: f32, destination: f32) -> Self {
        let width = width.max(0.);
        let has_timeline = width >= 880.;
        let has_destination = width >= 600.;
        let destination = if has_destination {
            destination.clamp(240., (width - IMPORT_RESIZE_HANDLE - 212.).min(400.))
        } else {
            0.
        };
        let timeline = if has_timeline {
            timeline.clamp(
                136.,
                (width - destination - 2. * IMPORT_RESIZE_HANDLE - 212.).min(240.),
            )
        } else {
            0.
        };
        let handles = if has_timeline {
            IMPORT_RESIZE_HANDLE
        } else {
            0.
        } + if has_destination {
            IMPORT_RESIZE_HANDLE
        } else {
            0.
        };
        Self {
            timeline,
            destination,
            grid: (width - timeline - destination - handles).max(0.),
        }
    }

    fn columns(self, step: usize) -> usize {
        let cell = ui::thumbnail_metrics(step, true).0;
        ((self.grid - scrollbar::WIDTH - 2. * ui::BAR_INSET + space::SM) / (cell + space::SM))
            .floor()
            .clamp(1., 64.) as usize
    }
}

/// A movie may have a camera-generated JPEG (.THM), otherwise request a
/// still from the original clip. Both are displayed as videos in Import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IngestPreview {
    Photo,
    Thm,
    Video,
}

/// Keep scan batches cheap. A photo hidden by a filter or never scrolled
/// into view needs no formatted size, date, tooltip or shared text.
struct IngestCell {
    id: usize,
    /// Resolved once, then shared by session grouping and filtered time ranges.
    wall_time: chrono::NaiveDateTime,
    source: IngestPreview,
    labels: std::cell::OnceCell<IngestLabels>,
}

impl IngestCell {
    fn new(group: &IngestGroup, preview: &Photo) -> Self {
        Self {
            id: group.id,
            wall_time: ingest::naming::wall_time(group),
            source: if group.kind != "video" {
                IngestPreview::Photo
            } else if preview.path != group.primary.path {
                IngestPreview::Thm
            } else {
                IngestPreview::Video
            },
            labels: Default::default(),
        }
    }
}

#[derive(Clone)]
struct IngestLabels {
    name: SharedString,
    detail: SharedString,
    tip: SharedString,
    badge: Option<&'static str>,
    /// Chip on a tile imported before: "Imported 12 Oct" or "Marked imported".
    seen_label: Option<SharedString>,
}

impl IngestLabels {
    fn new(group: &IngestGroup) -> Self {
        // Badge only what differs from a plain still.
        let badge = if group.kind == "video" {
            Some("VIDEO")
        } else if let Some(companion) = &group.companion {
            Some(if shadowroom::heif::is_heif(&companion.path) {
                "RAW+HEIF"
            } else {
                "RAW+JPEG"
            })
        } else {
            None
        };
        let tip = group.seen.as_ref().map_or_else(
            || {
                group
                    .warning
                    .clone()
                    .unwrap_or_else(|| group.primary.path.display().to_string())
            },
            |s| {
                format!(
                    "Imported {} → {}",
                    chrono::DateTime::from_timestamp_millis(s.imported_at)
                        .map_or_else(|| "previously".into(), |t| t.format("%Y-%m-%d").to_string()),
                    s.destination
                        .as_ref()
                        .map_or_else(|| "marked by user".into(), |p| p.display().to_string())
                )
            },
        );
        // "Imported 12 Oct" for a copy, "Marked imported" for Mark as imported.
        let seen_label = group.seen.as_ref().map(|s| {
            if s.destination.is_none() {
                SharedString::from("Marked imported")
            } else {
                chrono::DateTime::from_timestamp_millis(s.imported_at)
                    .map_or_else(
                        || "Imported".to_owned(),
                        |t| {
                            format!(
                                "Imported {}",
                                t.with_timezone(&chrono::Local).format("%-d %b")
                            )
                        },
                    )
                    .into()
            }
        });
        Self {
            name: group.photo.filename.clone().into(),
            detail: copy::fmt_bytes(group.bytes()).into(),
            tip: tip.into(),
            badge,
            seen_label,
        }
    }
}

pub(super) struct ImportUi {
    pub open: bool,
    scan_state: ScanState,
    pub scan: Option<Arc<Scan>>,
    deep: deep_check::DeepCheck,
    pub items: Vec<IngestGroup>,
    /// Items checked for import, including checks retained behind a filter.
    pub selected: HashSet<usize>,
    focused: Option<usize>,
    grid_fit: Option<loupe::GridFit>,
    loupe: Option<loupe::ImportLoupe>,
    anchor: Option<usize>,
    /// Only the checks flipped by a Shift-checkbox gesture. A regular Shift
    /// selection just moves the endpoints and never snapshots the import set.
    painted: Vec<usize>,
    pub lookup: HashMap<usize, usize>,
    pub photo_lookup: HashMap<i64, usize>,
    pub previews: Vec<Photo>,
    /// Per-item render model, parallel to `items`. Rebuilt only when an item's
    /// seen state changes, so the grid never clones a group or formats per frame.
    cells: Vec<IngestCell>,
    pub visible: Vec<usize>,
    /// What the filters and counts read of `items`, in the same order.
    captures: captures::Captures,
    /// The visible members of those sessions, grouped under their day.
    pub timeline_days: Vec<ingest::TimelineDay>,
    /// Checked photos per day, and per session, parallel to `timeline_days`.
    pub timeline_selected: Vec<(usize, Vec<usize>)>,
    /// Visible videos, independent of check marks. Compute once per timeline,
    /// so hovering or painting a day never walks thousands of groups.
    timeline_videos: HashMap<TimelineRow, usize>,
    /// The list's rows: each day header, then its sessions unless collapsed.
    pub timeline_rows: Vec<TimelineRow>,
    /// Days (`YYYY-MM-DD`) folded to their header; kept across rescans.
    pub collapsed_days: HashSet<String>,
    pub new_only: bool,
    pub new_count: usize,
    media: ImportMedia,
    video_count: usize,
    new_videos: usize,
    pub photos: usize,
    pub videos: usize,
    pub bytes: u64,
    pub options: IngestOptions,
    /// Library, subfolder template, filename template, job code, backups
    /// (`;`-separated) and the video folder (`VIDEO_FIELD`).
    pub fields: [String; 6],
    pub active_field: Option<usize>,
    /// Replan on the next tick except while coalescing a burst of edits.
    plan_due: Option<Instant>,
    /// Editing drops approval immediately. A reply still has to arrive before
    /// the UI needs to submit the latest checks to the same serial worker.
    plan_in_flight: bool,
    pub plan: Option<Arc<PlanSummary>>,
    pub progress: Progress,
    pub history: Arc<Value>,
    pub show_history: bool,
    history_scroll: ListState,
    pub error: Option<String>,
    pub source: PathBuf,
    pub next_preview_id: i64,
    pub scroll: UniformListScrollHandle,
    pub timeline_scroll: UniformListScrollHandle,
    pub range: Option<(usize, usize)>,
    thumbnail_columns: usize,
    pub menu: Option<IngestMenu>,
    menu_index: usize,
    /// A click outside an open menu closes it; the same press must not reopen it.
    menu_dismissed: Option<(IngestMenu, Point<Pixels>)>,
    pub expected_plan: Option<IngestOptions>,
    panel: ImportPanel,
    timeline_width: f32,
    destination_width: f32,
    resizing: Option<(ImportPanel, f32, f32, f32)>,
    resize_moved: bool,
    suppress_resize_click: bool,
    /// Groups this session's job committed (and verified) from the current source.
    recent: HashSet<usize>,
    /// What the last job on the card shown did, above the footer until dismissed.
    outcome: Option<Outcome>,
    /// Results of jobs on other cards than the one shown (newest last), so
    /// card A's failures and Retry failed stay reachable while B is shown.
    elsewhere: Vec<Outcome>,
    /// The newest other-card result's error list is unfolded.
    elsewhere_details: bool,
    /// The current and other-card results can both be expanded.
    problem_scrolls: [ListState; 2],
    /// Tiles whose photo failed in the last job on this card, with the error.
    failed: HashMap<usize, SharedString>,
    /// "Retry failed" for a card not on screen: rescan it, then check exactly
    /// these source files (by path relative to the source) and start.
    retry_sources: Option<(PathBuf, HashSet<PathBuf>, String)>,
    /// An action waiting for its inline second click (Cancel, Mark as imported).
    confirm: Option<(IngestConfirm, Instant)>,
    /// Keyboard choice in an open confirmation: the safe button (Tab/arrows
    /// move it; Enter activates it). Off means the confirm button.
    confirm_keep: bool,
    /// Imports waiting for the running job (another card), in start order.
    pub queue: Vec<QueuedJob>,
    /// The card of the last job that completed: its sidebar row reads
    /// "Safe to eject" until it is ejected or another job starts. Where the
    /// job last read it (a card back at another mount point reads there).
    pub done_source: Option<PathBuf>,
    /// Filesystem identity of each mounted card (from drive discovery and
    /// insertion), so the copying card at another mount point is that card.
    pub volumes: HashMap<PathBuf, String>,
    /// A quit holds the queue (no card starts while closing). Escape releases
    /// it with every card still queued; only the close itself drops them.
    pub queue_held: bool,
    /// The card "Skip" cancelled: its result reads "Skipped".
    skipping: Option<PathBuf>,
    /// A quit cancelled the paused import as its last step before closing.
    pub cancel_sent_for_quit: bool,
    /// The failed job's error list is unfolded under its outcome.
    details_open: bool,
    /// "Retry failed" picked the failed photos: start once their plan is ready.
    start_when_planned: bool,
    /// History rows unfolded to show their errors and destinations, by job ID.
    history_open: HashMap<String, ListState>,
}

/// Where the user asked to look, independently of where the source is mounted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImportSource {
    Card,
    Folder,
}

impl ImportSource {
    fn command(self, path: PathBuf) -> IoCommand {
        match self {
            Self::Card => IoCommand::IngestScanCard(path),
            Self::Folder => IoCommand::IngestScan(path),
        }
    }
}

/// Actions that ask once, inline, before they run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum IngestConfirm {
    Cancel,
    Mark,
}

/// The last job's result, in the panel: what is safe, what is left.
#[derive(Clone, Debug)]
pub(super) struct Outcome {
    /// The job that produced this result, independent of the next shoot's field.
    job_code: String,
    /// The card or first folder the job read.
    source: PathBuf,
    additional_sources: Vec<PathBuf>,
    tone: Tone,
    text: String,
    /// Offer to import the photos that are still selected.
    remaining: bool,
    /// Reveal the library separately from culling the job's verified photos.
    library: Option<PathBuf>,
    imported_photos: ImportedPhotos,
    /// Every error of a failed job, listed under Details instead of joined
    /// into one long line.
    errors: Vec<String>,
    /// Scan IDs of the photos that failed, for Retry failed.
    failed_ids: Vec<usize>,
    /// Their source files, for Retry failed after the card was rescanned.
    failed_sources: Vec<PathBuf>,
    /// The card's UUID identity and the source's place on it, so Retry
    /// failed finds the card wherever it is mounted now.
    volume: Option<String>,
    volume_path: Option<PathBuf>,
    /// The user skipped this card while it was out ("Skip CARD_A · start
    /// CARD_B"): it reads "Skipped", not "Cancelled".
    skipped: bool,
    /// The scan group each error line names, when it names one: a click on
    /// the line shows that tile.
    error_groups: Vec<Option<usize>>,
    /// The job's verified manifest (exact paths and BLAKE3 digests).
    manifest: Option<PathBuf>,
}
impl Outcome {
    /// Failed or cancelled with something left to do (not a success).
    fn needs_attention(&self) -> bool {
        self.tone != Tone::Success
    }
    /// The card this result belongs to is at `path` (`volume` is the
    /// identity of the drive there).
    fn of_card(&self, path: &Path, volume: Option<&str>) -> bool {
        self.source == path
            || self
                .volume
                .as_deref()
                .is_some_and(|own| volume == Some(own) && self.volume_path_is_root())
    }
    fn volume_path_is_root(&self) -> bool {
        self.volume_path
            .as_deref()
            .is_none_or(|inside| inside.as_os_str().is_empty())
    }
    /// Associate each problem with its tile, and each failed tile with its
    /// first problem. Walk the card once even if every destination failed.
    fn failed_tiles(&mut self, items: &[IngestGroup]) -> HashMap<usize, SharedString> {
        self.error_groups.clear();
        self.error_groups.resize(self.errors.len(), None);
        let mut pending = HashMap::<&str, Vec<usize>>::new();
        for (i, line) in self.errors.iter().enumerate() {
            // Both paths and the error message itself can contain ": ".
            // As before, the first matching group in scan order wins.
            for (end, _) in line.match_indices(": ") {
                pending.entry(&line[..end]).or_default().push(i);
            }
        }
        for group in items {
            if pending.is_empty() {
                break;
            }
            if let Some(indices) = pending.remove(group.primary.path.to_string_lossy().as_ref()) {
                for i in indices {
                    self.error_groups[i].get_or_insert(group.id);
                }
            }
        }
        let mut failed: HashMap<_, SharedString> = self
            .failed_ids
            .iter()
            .map(|&id| (id, "This photo failed to import".into()))
            .collect();
        for (group, line) in self.error_groups.iter().zip(&self.errors).rev() {
            if let Some(id) = group
                && let Some(tooltip) = failed.get_mut(id)
            {
                *tooltip = line.clone().into();
            }
        }
        failed
    }
}
impl ImportUi {
    pub fn new(settings: &Settings) -> Self {
        let options = IngestOptions::from_settings(settings);
        let fields = [
            options.library_root.to_string_lossy().into_owned(),
            options.folder_template.clone(),
            options.file_template.clone(),
            options.job_code.clone(),
            options
                .backup_roots
                .iter()
                .map(|p| p.to_string_lossy())
                .collect::<Vec<_>>()
                .join(";"),
            options.video_folder.clone(),
        ];
        Self {
            open: false,
            scan_state: ScanState::Idle,
            scan: None,
            deep: Default::default(),
            items: Vec::new(),
            selected: HashSet::new(),
            focused: None,
            grid_fit: None,
            loupe: None,
            anchor: None,
            painted: Vec::new(),
            lookup: HashMap::new(),
            photo_lookup: HashMap::new(),
            previews: Vec::new(),
            cells: Vec::new(),
            visible: Vec::new(),
            captures: Default::default(),
            timeline_days: Vec::new(),
            timeline_selected: Vec::new(),
            timeline_videos: HashMap::new(),
            timeline_rows: Vec::new(),
            collapsed_days: HashSet::new(),
            new_only: false,
            new_count: 0,
            media: ImportMedia::All,
            video_count: 0,
            new_videos: 0,
            photos: 0,
            videos: 0,
            bytes: 0,
            options,
            fields,
            active_field: None,
            plan_due: None,
            plan_in_flight: false,
            plan: None,
            progress: Progress::default(),
            history: Arc::new(json!({})),
            show_history: false,
            history_scroll: ListState::new(0, ListAlignment::Top, px(HISTORY_OVERDRAW)),
            error: None,
            source: PathBuf::new(),
            next_preview_id: -1,
            scroll: UniformListScrollHandle::new(),
            timeline_scroll: UniformListScrollHandle::new(),
            range: None,
            thumbnail_columns: 0,
            menu: None,
            menu_index: 0,
            menu_dismissed: None,
            expected_plan: None,
            panel: ImportPanel::Photos,
            timeline_width: ui::INGEST_TIMELINE_WIDTH,
            destination_width: ui::INGEST_DESTINATION_WIDTH,
            resizing: None,
            resize_moved: false,
            suppress_resize_click: false,
            recent: HashSet::new(),
            outcome: None,
            elsewhere: Vec::new(),
            elsewhere_details: false,
            problem_scrolls: [problem_scroll(), problem_scroll()],
            failed: HashMap::new(),
            retry_sources: None,
            confirm: None,
            confirm_keep: false,
            queue: Vec::new(),
            done_source: None,
            volumes: HashMap::new(),
            queue_held: false,
            skipping: None,
            cancel_sent_for_quit: false,
            details_open: false,
            start_when_planned: false,
            history_open: HashMap::new(),
        }
    }
    /// Whether `confirm` is armed and waiting for its answer. It stays until
    /// answered or dismissed (Escape), never on a timer: the prompt takes
    /// a few seconds to read.
    fn confirming(&self, what: IngestConfirm) -> bool {
        self.confirm.is_some_and(|(c, _)| c == what)
    }
    fn arm(&mut self, what: IngestConfirm) {
        self.confirm = Some((what, Instant::now()));
        self.confirm_keep = false;
    }
    /// Escape answers an open confirmation with its safe choice.
    pub fn dismiss_confirmation(&mut self) -> bool {
        self.confirm.take().is_some()
    }
    /// Cancel was clicked once and waits for the second click.
    pub fn cancel_pending(&self) -> bool {
        self.active() && self.confirming(IngestConfirm::Cancel)
    }
    fn tile_labels(&self, index: usize) -> IngestLabels {
        self.cells[index]
            .labels
            .get_or_init(|| IngestLabels::new(&self.items[index]))
            .clone()
    }
    fn append(&mut self, group: IngestGroup) {
        let index = self.items.len();
        let new = self.is_new(&group);
        if new {
            self.new_count += 1;
        }
        let mut photo = group.photo.clone();
        photo.id = self.next_preview_id;
        self.next_preview_id -= 1;
        if group.kind == "video" {
            self.video_count += 1;
            self.new_videos += usize::from(new);
            if let Some(thm) = group.sidecars.iter().find(|f| {
                f.path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("thm"))
            }) {
                photo.path = thm.path.clone();
                photo.modified_at = thm.mtime_ns / 1_000_000;
                photo.size_bytes = thm.size;
            }
        }
        self.photo_lookup.insert(photo.id, index);
        let cell = IngestCell::new(&group, &photo);
        self.previews.push(photo);
        self.lookup.insert(group.id, index);
        let shown = self.shown(&group);
        self.captures.push(&group, cell.wall_time, shown);
        self.cells.push(cell);
        if shown {
            self.visible.push(index);
        }
        let selected = group.selected.then_some(group.id);
        self.items.push(group);
        if let Some(id) = selected {
            self.select_count(index, true);
            self.selected.insert(id);
            self.captures.set_checked(index, true);
        }
    }
    fn clear_items(&mut self) {
        self.deep.reset();
        self.items.clear();
        self.selected.clear();
        self.focused = None;
        self.grid_fit = None;
        self.loupe = None;
        self.clear_highlight_range();
        self.lookup.clear();
        self.photo_lookup.clear();
        self.previews.clear();
        self.cells.clear();
        self.visible.clear();
        self.captures.clear();
        self.timeline_days.clear();
        self.timeline_selected.clear();
        self.timeline_videos.clear();
        self.timeline_rows.clear();
        self.new_count = 0;
        self.video_count = 0;
        self.new_videos = 0;
        self.photos = 0;
        self.videos = 0;
        self.bytes = 0;
        self.range = None;
    }
    fn is_new(&self, group: &IngestGroup) -> bool {
        group.seen.is_none() && !self.deep.exact(group.id)
    }
    /// A hidden check is remembered but excluded from the next import.
    fn shown(&self, group: &IngestGroup) -> bool {
        self.media.matches(group) && (!self.new_only || self.is_new(group))
    }
    /// Checked and shown: what Import copies and Mark as imported records.
    fn included(&self, id: usize) -> bool {
        self.selected.contains(&id)
            && self
                .lookup
                .get(&id)
                .is_some_and(|&index| self.shown(&self.items[index]))
    }
    /// The groups Import copies, in scan order.
    pub fn import_ids(&self) -> Vec<usize> {
        // The filtered grid already knows which groups are shown. A plan for
        // a few clips does not need to visit the card's thousands of stills.
        let mut ids = Vec::with_capacity(self.import_len());
        ids.extend(
            self.visible
                .iter()
                .filter(|&&index| self.captures.checked(index))
                .map(|&index| self.captures.ids[index]),
        );
        ids
    }
    pub fn import_len(&self) -> usize {
        self.photos + self.videos
    }
    /// How many groups the page shows (the "of M" in "N of M checked").
    pub fn shown_len(&self) -> usize {
        self.visible.len()
    }
    /// The import count and size, from the checked groups that are shown.
    fn recount(&mut self) {
        self.photos = 0;
        self.videos = 0;
        self.bytes = 0;
        for &index in &self.visible {
            if self.captures.checked(index) {
                if self.captures.video(index) {
                    self.videos += 1;
                } else {
                    self.photos += 1;
                }
                self.bytes += self.captures.bytes[index];
            }
        }
    }
    fn additional_sources(&self) -> &[PathBuf] {
        self.scan
            .as_ref()
            .map_or(&[], |scan| scan.additional_sources.as_slice())
    }
    /// Recluster only when the gap or effective day boundary changes.
    fn refresh_timeline(&mut self, gap_minutes: u32) {
        if self.scan.is_none() {
            return;
        }
        let day_start = self.options.grouping_hour();
        if self.captures.split_sessions(gap_minutes, day_start) {
            self.reshow();
        } else {
            self.set_timeline(ingest::timeline_from_times(
                self.cells.iter().map(|cell| (cell.id, cell.wall_time)),
                gap_minutes,
                day_start,
            ));
        }
    }
    pub fn set_timeline(&mut self, timeline: Vec<ingest::TimeGroup>) {
        self.captures.set_sessions(&timeline, &self.lookup);
        self.reshow();
    }
    /// The grid and the sessions follow both filters: hidden groups leave the
    /// grid, sessions keep only shown groups, and a session with none left
    /// is not listed.
    fn reshow(&mut self) {
        let exact = self.deep.exact_ids();
        let exact = exact.filter_map(|id| self.lookup.get(&id).copied());
        let sessions = self
            .captures
            .show(self.media, self.new_only, exact, &mut self.visible);
        // A running job can remove the displayed photo from New.
        if self.loupe.is_some() && self.focused_position().is_none() {
            self.loupe = None;
        }
        self.timeline_counts(&sessions);
    }
    /// The two independent filters apply to the grid, timeline and import plan.
    pub fn set_new_only(&mut self, new_only: bool) {
        self.set_filters(new_only, self.media);
    }
    fn set_filters(&mut self, new_only: bool, media: ImportMedia) {
        if (self.new_only, self.media) == (new_only, media) {
            return;
        }
        self.new_only = new_only;
        self.media = media;
        self.apply_filters();
    }
    fn apply_filters(&mut self) {
        self.start_when_planned = false;
        self.dismiss_confirmation();
        self.clear_highlight_range();
        self.range = None;
        // Switching to Photos on an all-photo card or New on a fresh
        // shoot changes the filter without changing any memberships.
        let all = self.items.len();
        if self.visible.len() != all
            || self.media.count(all, self.video_count) != all
            || (self.new_only && self.new_count != all)
        {
            self.reshow();
            self.recount();
        }
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.timeline_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.changed();
    }
    /// Check All / Uncheck All act on the shown groups only; checks on
    /// hidden ones are kept.
    fn check_shown(&mut self, check: bool) {
        // Membership and day boundaries are unchanged. Reuse the same
        // incremental counters as an individual checkbox, even for a
        // filtered handful of videos on a card with thousands of stills.
        for position in 0..self.visible.len() {
            self.set_checked(self.visible[position], check);
        }
        self.clear_highlight_range();
        self.checks_changed();
    }
    /// Lists the sessions that show anything under one header per day, in the
    /// order the days first appear.
    fn timeline_counts(&mut self, sessions: &[SessionCounts]) {
        self.timeline_days.clear();
        self.timeline_selected.clear();
        self.timeline_videos.clear();
        let mut headers = vec![None; self.captures.days.len()];
        let mut rows = Vec::with_capacity(sessions.len());
        for (session, found) in sessions.iter().enumerate() {
            if found.shown == 0 {
                rows.push(None);
                continue;
            }
            let day = self.captures.session_day(session);
            let d = *headers[day].get_or_insert_with(|| {
                self.timeline_days.push(ingest::TimelineDay {
                    day: self.captures.days[day].clone(),
                    sessions: Vec::new(),
                });
                self.timeline_selected.push((0, Vec::new()));
                self.timeline_days.len() - 1
            });
            let s = self.timeline_days[d].sessions.len();
            rows.push(Some((d, s)));
            self.timeline_days[d]
                .sessions
                .push(ingest::TimelineSession {
                    start: self.cells[found.first as usize].wall_time,
                    end: self.cells[found.last as usize].wall_time,
                    ids: Vec::with_capacity(found.shown as usize),
                });
            let checked = &mut self.timeline_selected[d];
            checked.0 += found.checked as usize;
            checked.1.push(found.checked as usize);
            if found.videos > 0 {
                let videos = found.videos as usize;
                self.timeline_videos
                    .insert(TimelineRow::Session(d, s), videos);
                *self.timeline_videos.entry(TimelineRow::Day(d)).or_default() += videos;
            }
        }
        self.captures.list_sessions(rows);
        for &index in &self.visible {
            if let Some((d, s)) = self.captures.row(index) {
                let ids = &mut self.timeline_days[d].sessions[s].ids;
                ids.push(self.captures.ids[index]);
            }
        }
        self.timeline_rows();
    }
    fn timeline_media_count(&self, row: TimelineRow, total: usize) -> String {
        let videos = self.timeline_videos.get(&row).copied().unwrap_or(0);
        copy::media_phrase(total - videos, videos)
    }
    /// Flattens days and their unfolded sessions into list rows.
    fn timeline_rows(&mut self) {
        self.timeline_rows.clear();
        for (d, day) in self.timeline_days.iter().enumerate() {
            self.timeline_rows.push(TimelineRow::Day(d));
            if !self.collapsed_days.contains(&day.day) {
                self.timeline_rows
                    .extend((0..day.sessions.len()).map(|s| TimelineRow::Session(d, s)));
            }
        }
    }
    /// Checked and listed photos under a timeline row.
    pub(super) fn timeline_row_counts(&self, row: TimelineRow) -> (usize, usize) {
        match row {
            TimelineRow::Day(d) => (
                self.timeline_selected.get(d).map_or(0, |c| c.0),
                self.timeline_days
                    .get(d)
                    .map_or(0, ingest::TimelineDay::total),
            ),
            TimelineRow::Session(d, s) => (
                self.timeline_selected
                    .get(d)
                    .and_then(|c| c.1.get(s))
                    .copied()
                    .unwrap_or(0),
                self.timeline_days
                    .get(d)
                    .and_then(|day| day.sessions.get(s))
                    .map_or(0, |s| s.ids.len()),
            ),
        }
    }
    /// Ids under a timeline row, in capture order.
    fn timeline_row_ids(&self, row: TimelineRow) -> Vec<usize> {
        match row {
            TimelineRow::Day(d) => self
                .timeline_days
                .get(d)
                .map(|day| day.ids().collect())
                .unwrap_or_default(),
            TimelineRow::Session(d, s) => self
                .timeline_days
                .get(d)
                .and_then(|day| day.sessions.get(s))
                .map(|s| s.ids.clone())
                .unwrap_or_default(),
        }
    }
    /// Checks a row's photos, or unchecks them all when every one is checked
    /// (a day checks every session under it). Returns the first id, so the
    /// grid can scroll to it.
    fn toggle_timeline_row(&mut self, row: TimelineRow) -> Option<usize> {
        let ids = self.timeline_row_ids(row);
        let (checked, total) = self.timeline_row_counts(row);
        let all = checked == total;
        let mut changed = false;
        for id in &ids {
            if let Some(&index) = self.lookup.get(id) {
                changed |= self.set_checked(index, !all);
            }
        }
        if changed {
            self.checks_changed();
        }
        ids.first().copied()
    }
    /// Folds or unfolds a day's sessions under its header.
    fn toggle_day_collapsed(&mut self, d: usize) {
        if let Some(day) = self.timeline_days.get(d) {
            if !self.collapsed_days.remove(&day.day) {
                self.collapsed_days.insert(day.day.clone());
            }
            self.timeline_rows();
        }
    }
    /// Merge only defaults that changed. A preference edit must not erase a
    /// shoot's job code, destinations, filters or checks. A job already handed
    /// to the worker owns an immutable plan.
    pub(super) fn update_defaults(&mut self, before: &Settings, after: &Settings) {
        let mut changed = false;
        let previous_hour = self.options.grouping_hour();
        for (index, old, new) in [
            (
                0,
                before.ingest_library_root.to_string_lossy(),
                after.ingest_library_root.to_string_lossy(),
            ),
            (
                1,
                before.ingest_folder_template.as_str().into(),
                after.ingest_folder_template.as_str().into(),
            ),
            (
                2,
                before.ingest_file_template.as_str().into(),
                after.ingest_file_template.as_str().into(),
            ),
            (
                VIDEO_FIELD,
                before.ingest_video_folder.as_str().into(),
                after.ingest_video_folder.as_str().into(),
            ),
        ] {
            if old != new {
                self.fields[index] = new.into_owned();
                changed = true;
            }
        }
        if before.ingest_backup_roots != after.ingest_backup_roots {
            self.fields[4] = after
                .ingest_backup_roots
                .iter()
                .map(|p| p.to_string_lossy())
                .collect::<Vec<_>>()
                .join(";");
            changed = true;
        }
        if before.ingest_include_videos != after.ingest_include_videos {
            self.options.include_videos = after.ingest_include_videos;
            changed = true;
        }
        if before.ingest_collision != after.ingest_collision {
            self.options.collision.clone_from(&after.ingest_collision);
            changed = true;
        }
        if before.ingest_day_start_hour != after.ingest_day_start_hour {
            self.options.day_start_hour = after.ingest_day_start_hour;
            changed = true;
        }
        if before.ingest_group_by_shoot_day != after.ingest_group_by_shoot_day {
            self.options.group_by_shoot_day = after.ingest_group_by_shoot_day;
            changed = true;
        }
        if before.ingest_restart_day_sequence != after.ingest_restart_day_sequence {
            self.options.restart_day_sequence = after.ingest_restart_day_sequence;
            changed = true;
        }
        if before.ingest_time_group_minutes != after.ingest_time_group_minutes
            || previous_hour != self.options.grouping_hour()
        {
            self.refresh_timeline(after.ingest_time_group_minutes);
        }
        if changed {
            self.changed();
        }
    }
    fn select_count(&mut self, index: usize, add: bool) {
        let group = &self.items[index];
        if !self.shown(group) {
            return;
        }
        let counter = if group.kind == "video" {
            &mut self.videos
        } else {
            &mut self.photos
        };
        let bytes = group.bytes();
        if add {
            *counter += 1;
            self.bytes += bytes;
        } else {
            *counter -= 1;
            self.bytes -= bytes;
        }
    }
    /// Adjust counters in place. The caller invalidates the plan once per gesture.
    fn set_checked(&mut self, index: usize, check: bool) -> bool {
        let id = self.items[index].id;
        let changed = if check {
            self.selected.insert(id)
        } else {
            self.selected.remove(&id)
        };
        if !changed {
            return false;
        }
        self.captures.set_checked(index, check);
        self.select_count(index, check);
        if let Some((d, s)) = self.captures.row(index) {
            let (day, sessions) = &mut self.timeline_selected[d];
            if check {
                *day += 1;
                sessions[s] += 1;
            } else {
                *day -= 1;
                sessions[s] -= 1;
            }
        }
        true
    }
    fn toggle(&mut self, id: usize) {
        if let Some(&index) = self.lookup.get(&id) {
            self.set_checked(index, !self.selected.contains(&id));
            self.checks_changed();
        }
    }
    /// Both append and reshow keep visible item indices in scan order.
    fn visible_position(&self, id: usize) -> Option<usize> {
        self.visible.binary_search(self.lookup.get(&id)?).ok()
    }
    /// The title, controls and footer take space out of the center pane.
    /// Counting them would start End with decodes above the visible rows.
    fn preload_rows(viewport: f32, center: f32, row_height: f32) -> usize {
        let height = if viewport > 0. { viewport } else { center };
        (height / row_height).ceil().clamp(1., 12.) as usize
    }
    /// Positions in the filtered list. Near End, keep a full screen above
    /// the final partial row. An already visible target keeps its queue.
    fn preload_positions(
        &self,
        target_row: usize,
        columns: usize,
        on_screen: usize,
    ) -> std::ops::Range<usize> {
        if self.thumbnail_columns == columns
            && self
                .range
                .is_some_and(|(start, end)| (start..end).contains(&target_row))
        {
            return 0..0;
        }
        let rows = self.visible.len().div_ceil(columns);
        let start = target_row.min(rows.saturating_sub(on_screen)) * columns;
        start..(start + on_screen * columns).min(self.visible.len())
    }
    pub(super) fn focused_position(&self) -> Option<usize> {
        self.visible_position(self.focused?)
    }
    pub(super) fn clear_highlight_range(&mut self) {
        self.anchor = self.focused;
        self.painted.clear();
    }
    /// Positions in the filtered grid, independent of the checkboxes.
    fn highlighted(&self) -> std::ops::Range<usize> {
        let Some(end) = self.focused_position() else {
            return 0..0;
        };
        let start = self
            .anchor
            .and_then(|id| self.visible_position(id))
            .unwrap_or(end);
        start.min(end)..start.max(end) + 1
    }
    fn highlighted_ids(&self) -> Vec<usize> {
        self.highlighted()
            .map(|p| self.items[self.visible[p]].id)
            .collect()
    }
    /// Shift-clicking a checkbox still paints the anchor's check state.
    /// Restore only the edits made by the last such click before repainting.
    fn paint_checks(&mut self, anchor: usize) {
        let mut painted = std::mem::take(&mut self.painted);
        let mut changed = !painted.is_empty();
        for id in painted.drain(..) {
            if let Some(&index) = self.lookup.get(&id) {
                self.set_checked(index, !self.selected.contains(&id));
            }
        }
        let check = self.selected.contains(&anchor);
        for p in self.highlighted() {
            let index = self.visible[p];
            if self.set_checked(index, check) {
                painted.push(self.items[index].id);
                changed = true;
            }
        }
        if changed {
            self.checks_changed();
        }
        self.painted = painted;
    }
    fn select_position(&mut self, position: usize, pick: GridPick) {
        let Some(&index) = self.visible.get(position) else {
            return;
        };
        let id = self.items[index].id;
        // A deliberate single focus on a tile already on screen may lead
        // to a Loupe open. A range, checkbox or jump to a new page does not.
        self.grid_fit = (pick == GridPick::Focus
            && self.loupe.is_none()
            && self.range.is_some_and(|(first, end)| {
                (first * self.thumbnail_columns..end * self.thumbnail_columns).contains(&position)
            }))
        .then(|| loupe::GridFit::Waiting(Instant::now()));
        match pick {
            GridPick::Focus | GridPick::Toggle => {
                self.focused = Some(id);
                self.clear_highlight_range();
                if pick == GridPick::Toggle {
                    self.toggle(id);
                }
            }
            GridPick::Range | GridPick::Paint => {
                let start = self
                    .anchor
                    .and_then(|id| self.visible_position(id))
                    .or_else(|| self.focused_position())
                    .unwrap_or(0);
                let anchor = self.items[self.visible[start]].id;
                self.anchor = Some(anchor);
                self.focused = Some(id);
                if pick == GridPick::Paint {
                    self.paint_checks(anchor);
                } else {
                    self.painted.clear();
                }
            }
        }
    }
    fn click_checkbox(&mut self, position: usize, shift: bool) {
        if shift {
            self.select_position(position, GridPick::Paint);
        } else if self.highlighted().contains(&position) {
            self.toggle_focused();
        } else {
            self.select_position(position, GridPick::Toggle);
        }
    }
    /// Space follows the same rule as a day or session checkbox. A mixed
    /// range becomes checked. Its next toggle clears the whole range.
    fn toggle_focused(&mut self) -> Option<usize> {
        let position = self.focused_position().or_else(|| {
            self.visible.first()?;
            self.select_position(0, GridPick::Focus);
            Some(0)
        })?;
        let range = self.highlighted();
        let check = !range
            .clone()
            .all(|p| self.selected.contains(&self.items[self.visible[p]].id));
        for p in range {
            self.set_checked(self.visible[p], check);
        }
        self.checks_changed();
        Some(position)
    }
    fn navigate(&mut self, key: &str, columns: usize, range: bool) -> Option<usize> {
        if self.visible.is_empty() {
            return None;
        }
        let focused = self.focused_position();
        let position = focused.unwrap_or(0);
        let delta = match key {
            "down" => columns as isize,
            "up" => -(columns as isize),
            "right" => 1,
            "left" => -1,
            "home" => -(position as isize),
            "end" => self.visible.len() as isize,
            _ => return None,
        };
        let target = if focused.is_none() && !range && key != "end" {
            0
        } else {
            position
                .saturating_add_signed(delta)
                .min(self.visible.len() - 1)
        };
        self.select_position(
            target,
            if range {
                GridPick::Range
            } else {
                GridPick::Focus
            },
        );
        Some(target)
    }
    /// Follow verified library changes without replacing the scan, moving
    /// the user's focus or resetting unrelated checks. A newly missing copy
    /// gets the same default check as a fresh scan. A restored copy loses it.
    fn seen_changed(&mut self, groups: Vec<(usize, Option<ingest::store::SeenRecord>)>) {
        let mut changed = false;
        let mut lost_last_copy = false;
        for (id, seen) in groups {
            let Some(&index) = self.lookup.get(&id) else {
                continue;
            };
            let group = &mut self.items[index];
            if group.seen == seen {
                continue;
            }
            let was_exact = self.deep.forget(id);
            changed = true;
            lost_last_copy |= self.progress.phase == Phase::Completed
                && group
                    .seen
                    .as_ref()
                    .is_some_and(|s| s.job_id == self.progress.job_id);
            self.recent.remove(&id);
            if group.seen.is_some() != seen.is_some() {
                let video = usize::from(group.kind == "video");
                if seen.is_none() {
                    self.new_count += 1;
                    self.new_videos += video;
                    self.selected.insert(id);
                    self.captures.set_checked(index, true);
                } else {
                    if !was_exact {
                        self.new_count -= 1;
                    }
                    self.new_videos -= video;
                    self.selected.remove(&id);
                    self.captures.set_checked(index, false);
                }
            }
            self.captures.set_seen(index, seen.is_some());
            group.seen = seen;
            self.cells[index] = IngestCell::new(group, &self.previews[index]);
        }
        if changed {
            // Keep the verified job in History, but retire its live "Safe to
            // eject" badge and shortcuts into a now-incomplete destination.
            self.deep.history_changed();
            if lost_last_copy {
                self.done_source = None;
                self.progress.imported_photos = Default::default();
                if self.outcome.as_ref().is_some_and(|o| !o.needs_attention()) {
                    self.outcome = None;
                }
            }
            self.clear_highlight_range();
            self.range = None;
            self.dismiss_confirmation();
            self.reshow();
            self.recount();
            self.changed();
        }
    }
    /// Groups recorded as imported, by a finished job or by Mark as imported.
    /// Only those groups change; every other checkbox keeps the user's choice.
    fn committed(&mut self, committed: Vec<(usize, ingest::store::SeenRecord)>) {
        let job = self.job_here();
        let mut visible_changed = false;
        for (id, seen) in committed {
            if job {
                self.recent.insert(id);
            }
            if let Some(&index) = self.lookup.get(&id) {
                if self.is_new(&self.items[index]) {
                    visible_changed |= self.new_only && self.media.matches(&self.items[index]);
                    self.new_count = self.new_count.saturating_sub(1);
                    if self.items[index].kind == "video" {
                        self.new_videos -= 1;
                    }
                }
                self.set_checked(index, false);
                self.deep.forget(id);
                self.items[index].seen = Some(seen);
                self.captures.set_seen(index, true);
                self.cells[index] = IngestCell::new(&self.items[index], &self.previews[index]);
            }
        }
        self.deep.history_changed();
        if visible_changed {
            self.clear_highlight_range();
            self.range = None;
            self.reshow();
        }
        if job {
            self.plan = None;
        } else {
            // Marked as imported: the selection shrank, so replan it. The
            // debounced tick never plans while an import is running.
            self.changed();
        }
    }
    /// Batches contain complete groups with stable IDs. The scanner only adjusts
    /// capture times and sorts before returning. Move each tile into that order
    /// in place, keeping its checks, focus, preview ID and already painted pixels.
    /// A batch dropped under backpressure still gets the scanner's defaults.
    fn scanned(&mut self, scan: Arc<Scan>, time_group_minutes: u32) {
        for (index, group) in scan.groups.iter().enumerate() {
            let from = if let Some(&from) = self.lookup.get(&group.id) {
                from
            } else {
                self.append(group.clone());
                self.items.len() - 1
            };
            if from != index {
                self.items.swap(index, from);
                self.previews.swap(index, from);
                self.cells.swap(index, from);
                self.captures.swap(index, from);
                for i in [index, from] {
                    self.lookup.insert(self.items[i].id, i);
                    self.photo_lookup.insert(self.previews[i].id, i);
                }
            }
            if self.items[index].capture_ms != group.capture_ms {
                self.items[index].capture_ms = group.capture_ms;
                self.cells[index].wall_time = ingest::naming::wall_time(group);
                self.captures.set_time(index, self.cells[index].wall_time);
            }
            self.items[index].selected = self.selected.contains(&group.id);
        }
        self.range = None;
        self.clear_highlight_range();
        self.source = scan.source.clone();
        self.scan = Some(scan);
        self.refresh_timeline(time_group_minutes);
        self.scan_state = ScanState::Ready;
        self.changed();
    }
    pub(super) fn invalidate_plan(&mut self) {
        self.changed();
    }
    fn changed(&mut self) {
        self.grid_fit = None;
        self.painted.clear();
        self.deep.undo.clear();
        // Never auto-start a retry after the photographer edits its selection
        // or names while the worker is planning it.
        self.start_when_planned = false;
        self.expected_plan = None;
        self.plan = None;
        self.plan_due = Some(Instant::now());
        self.error = None;
    }
    fn checks_changed(&mut self) {
        // The first change is immediate. If planning is already behind, let
        // adjacent toggles share one replacement without delaying their paint.
        let merging = self.plan_in_flight || self.plan_due.is_some();
        self.changed();
        if merging {
            self.plan_due = Some(Instant::now() + Duration::from_millis(20));
        }
    }
    fn plan_deadline(&self) -> Option<Instant> {
        self.plan_due.filter(|_| !self.plan_in_flight)
    }
    fn edited_field(&mut self) {
        self.changed();
        self.plan_due = Some(Instant::now() + Duration::from_millis(75));
    }
    fn finish_field_edit(&mut self) {
        if let Some(due) = &mut self.plan_due {
            *due = Instant::now();
        }
    }
    /// Only a response to the current manual request can satisfy Retry.
    /// Automatic card imports can show their own preview while they run.
    fn receive_plan(&mut self, summary: Arc<PlanSummary>, automatic: bool) -> bool {
        if !automatic {
            self.plan_in_flight = false;
        }
        let plan = &summary.plan;
        if self.scanning()
            || self.source != plan.source
            || self.additional_sources() != plan.additional_sources
        {
            return false;
        }
        if automatic {
            if !self.active() || self.expected_plan.is_some() || self.start_when_planned {
                return false;
            }
        } else if self.expected_plan.as_ref() != Some(&plan.options) {
            return false;
        }
        self.error = summary.error.clone();
        let startable = summary.ready && !plan.groups.is_empty();
        self.plan = Some(summary);
        !automatic && std::mem::take(&mut self.start_when_planned) && startable
    }
    /// The worker accepted these names, even if the job is waiting in the
    /// queue. A late acknowledgement must leave a newer shoot or edit alone.
    /// Return whether the list of recent job codes needs saving.
    fn accepted_job(&mut self, approved: &Arc<PlanSummary>, recent: &mut Vec<String>) -> bool {
        if self.plan.as_ref().is_some_and(|p| Arc::ptr_eq(p, approved)) {
            self.outcome = None;
            self.failed.clear();
            if self.active_field == Some(3) {
                self.active_field = None;
            }
            if !self.fields[3].is_empty() {
                self.fields[3].clear();
                self.options.job_code.clear();
                self.changed();
            }
        }
        let code = approved.plan.options.job_code.trim();
        if code.is_empty() || recent.first().is_some_and(|c| c == code) {
            return false;
        }
        recent.retain(|c| c != code);
        recent.insert(0, code.to_owned());
        recent.truncate(20);
        true
    }
    fn options(&mut self) -> IngestOptions {
        self.options.library_root = PathBuf::from(self.fields[0].trim());
        self.options.folder_template = self.fields[1].clone();
        self.options.file_template = self.fields[2].clone();
        self.options.job_code = self.fields[3].clone();
        self.options.backup_roots = self.fields[4]
            .split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .collect();
        self.options.video_folder = self.fields[VIDEO_FIELD].trim().to_owned();
        // Only shown checks import: with New on, a photo already imported
        // is never copied again, even if it was checked under All.
        self.options.selected_ids = Some(self.import_ids());
        self.options.clone()
    }
    pub fn active(&self) -> bool {
        self.progress.phase.is_active()
    }
    fn acknowledge_control(&mut self, progress: Progress) {
        // Terminal phases come from the job's own Progress event.
        let same_job = self.progress.job_id.is_empty()
            || progress.job_id.is_empty()
            || self.progress.job_id == progress.job_id;
        if self.active() && progress.phase.is_active() && same_job {
            if progress.job_id.is_empty() {
                self.progress.phase = progress.phase;
            } else {
                self.progress = progress;
            }
        }
    }
    fn update_progress(&mut self, mut progress: Progress) {
        if progress.job_id.is_empty() {
            self.progress.phase = progress.phase;
            return;
        }
        // A startup pause can be acknowledged before the copier assigns a job
        // ID. Match that first report by source, then use the assigned ID.
        let same_job = if self.progress.job_id.is_empty() {
            progress.source.is_some() && self.progress.source == progress.source
        } else {
            self.progress.job_id == progress.job_id
        };
        if (self.progress.phase == Phase::Paused && same_job && progress.phase.is_transferring())
            || (progress.source_missing && !progress.phase.is_terminal())
        {
            progress.phase = Phase::Paused;
        }
        self.progress = progress;
    }
    /// The running job reads the source this view shows (not another card
    /// scanned while it copies).
    pub fn job_here(&self) -> bool {
        self.active() && self.job_of(&self.source)
    }
    /// Whether the current or last job belongs to `source`. Older progress
    /// without a source is taken as the shown one.
    fn job_of(&self, source: &std::path::Path) -> bool {
        self.progress
            .source
            .as_deref()
            .is_none_or(|job| job == source)
    }
    /// This source waits behind the running job.
    pub fn queued(&self, source: &std::path::Path) -> bool {
        self.queue.iter().any(|job| {
            job.source == source || job.additional_sources.iter().any(|root| root == source)
        })
    }
    /// The identity of the card mounted at `path`, when it has a UUID.
    fn uuid_at(&self, path: &Path) -> Option<&str> {
        self.volumes
            .get(path)
            .map(String::as_str)
            .filter(|volume| volume.starts_with("uuid:"))
    }
    /// Whether `path` is the running job's card: the source it scanned, where
    /// it reads now, or the same card (by filesystem UUID) mounted at another
    /// path. Such a path is never scanned again or shown as a new card.
    pub fn copying_card(&self, path: &Path) -> bool {
        let p = &self.progress;
        self.active()
            && (p.source.as_deref() == Some(path)
                || p.additional_sources.iter().any(|root| root == path)
                || p.current_source.as_deref() == Some(path)
                || p.volume
                    .as_deref()
                    .is_some_and(|job| self.uuid_at(path) == Some(job)))
    }
    /// A card was inserted at `path`. Returns whether to scan it ("ask"
    /// mode). A second card is queued behind a running job by the worker, so
    /// a running job's progress is never replaced with a placeholder; the
    /// card being copied coming back (after a pull, maybe at another mount
    /// point) resumes its own job and is neither scanned nor announced.
    pub(super) fn card_detected(&mut self, path: PathBuf, volume: String, auto: bool) -> bool {
        if auto {
            self.open = true;
        }
        self.volumes.insert(path.clone(), volume);
        // The card whose import just finished, back at another mount point a
        // moment later, is not a new card either: its row says "Safe to
        // eject" and the view stays where it is.
        if self.just_finished_card(&path) {
            return false;
        }
        let copying = self.copying_card(&path);
        if !copying && auto && !self.active() {
            self.progress = Progress {
                phase: Phase::Queued,
                source: Some(path.clone()),
                ..Default::default()
            };
            self.source = path;
            return false;
        }
        !copying && !auto
    }
    /// The result "Retry failed" acts on: the shown card's, else the newest
    /// other card's, when photos failed in it.
    pub(super) fn retryable(&self) -> Option<&Outcome> {
        self.outcome
            .iter()
            .chain(self.elsewhere.iter().rev())
            .find(|o| !o.failed_ids.is_empty() || !o.failed_sources.is_empty())
    }
    /// Drive discovery changed: learn each card's identity. A finished card
    /// that left (pulled or ejected) is no longer "Safe to eject", and
    /// inserting it again later is a new insertion.
    pub(super) fn drives_changed(&mut self, drives: &[shadowroom::indexer::Drive]) {
        self.volumes = drives
            .iter()
            .map(|drive| (drive.path.clone(), drive.volume.clone()))
            .collect();
        if self
            .done_source
            .as_ref()
            .is_some_and(|done| !drives.iter().any(|drive| drive.path == *done))
        {
            self.done_source = None;
        }
    }
    /// Whether `path` is the card of the job that just completed (the last
    /// job, still marked "Safe to eject").
    fn just_finished_card(&self, path: &Path) -> bool {
        let p = &self.progress;
        p.phase == Phase::Completed
            && self.done_source.is_some()
            && (self.done_source.as_deref() == Some(path)
                || p.source.as_deref() == Some(path)
                || p.current_source.as_deref() == Some(path)
                || p.volume
                    .as_deref()
                    .is_some_and(|job| self.uuid_at(path) == Some(job)))
    }
    /// What a sidebar drive row adds to its name: the copy state of its card.
    pub fn drive_state(&self, path: &std::path::Path) -> Option<String> {
        if self.copying_card(path) {
            let percent = (copy::import_fraction(&self.progress) * 100.).round();
            return Some(match self.progress.phase {
                Phase::Paused => format!("Paused {percent:.0}%"),
                Phase::Finalizing | Phase::Indexing => "Finishing".into(),
                Phase::Queued => "Starting".into(),
                _ => format!("Copying {percent:.0}%"),
            });
        }
        if self.queued(path) {
            return Some("Queued".into());
        }
        if self.done_source.as_deref() == Some(path) || self.just_finished_card(path) {
            return Some("Safe to eject".into());
        }
        // A job on this card that stopped short: what is left to do.
        let volume = self.uuid_at(path);
        if let Some(outcome) = self
            .outcome
            .iter()
            .chain(self.elsewhere.iter())
            .find(|o| o.of_card(path, volume) && o.needs_attention())
        {
            let failed = outcome.failed_ids.len().max(outcome.failed_sources.len());
            return Some(if failed > 0 {
                format!("{} failed", copy::count(failed))
            } else if outcome.skipped {
                "Skipped".into()
            } else if outcome.tone == Tone::Info {
                "Cancelled".into()
            } else {
                "Stopped".into()
            });
        }
        (self.source == path && self.scan.is_some())
            .then(|| format!("{} new", copy::count(self.new_count)))
    }
    pub fn scanning(&self) -> bool {
        self.scan_state == ScanState::Scanning
    }
    /// Opens the view on `path`. Returns whether a scan should be queued.
    /// Another card scans (read-only) while a job copies, so it can be
    /// reviewed and queued; the card being copied is never scanned again, and
    /// the view keeps showing what it shows.
    fn request_scan(&mut self, path: PathBuf) -> bool {
        self.open = true;
        self.panel = ImportPanel::Photos;
        self.active_field = None;
        self.resizing = None;
        self.show_history = false;
        if self.copying_card(&path) {
            return false;
        }
        self.error = None;
        self.menu = None;
        self.confirm = None;
        self.loupe = None;
        self.start_when_planned = false;
        self.expected_plan = None;
        self.plan_in_flight = false;
        self.scan_state = ScanState::Scanning;
        self.source = path;
        self.plan = None;
        true
    }
    /// The scan never started (queue full or worker unavailable) or was aborted.
    fn scan_failed(&mut self, error: String) {
        self.plan_in_flight = false;
        if self.scan_state == ScanState::Scanning {
            self.scan_state = ScanState::Failed;
        }
        self.error = Some(error);
        self.retry_sources = None;
    }
    /// The worker refused to scan `path`: it is the card being copied (at a
    /// new mount point) or a card already queued. A view waiting for that
    /// scan goes back to what it showed instead of spinning. Returns whether
    /// it was waiting.
    fn scan_refused(&mut self, path: &Path) -> bool {
        if !(self.scanning() && self.source == path) {
            return false;
        }
        match self.scan.as_ref().map(|scan| scan.source.clone()) {
            Some(source) => {
                self.source = source;
                self.scan_state = ScanState::Ready;
            }
            None => {
                self.scan_state = ScanState::Idle;
                if let Some(source) = self.progress.source.clone().filter(|_| self.active()) {
                    self.source = source;
                }
            }
        }
        self.retry_sources = None;
        self.changed();
        true
    }
    /// Groups of the current scan whose primary file is one of `wanted`
    /// (paths relative to the source, or bare file names).
    fn groups_for_sources(&self, wanted: &HashSet<PathBuf>) -> Vec<usize> {
        self.items
            .iter()
            .filter(|group| {
                let path = &group.primary.path;
                wanted.contains(path.strip_prefix(&self.source).unwrap_or(path))
            })
            .map(|group| group.id)
            .collect()
    }
    /// Checks exactly `ids` (the photos that failed) and starts once their
    /// plan is ready; verified photos are never copied again.
    fn retry_select(&mut self, ids: Vec<usize>, job_code: String) {
        // An explicit retry must include failures hidden by a later filter.
        self.set_filters(false, ImportMedia::All);
        self.selected.clear();
        self.captures.uncheck_all();
        self.photos = 0;
        self.videos = 0;
        self.bytes = 0;
        for (day, sessions) in &mut self.timeline_selected {
            *day = 0;
            sessions.fill(0);
        }
        for id in ids {
            if let Some(&index) = self.lookup.get(&id) {
                self.set_checked(index, true);
            }
        }
        self.clear_highlight_range();
        self.outcome = None;
        self.details_open = false;
        self.changed();
        if self.import_len() > 0 {
            self.fields[3] = job_code;
            self.start_when_planned = true;
        }
    }
    /// A scan finished: a pending "Retry failed" picks its photos, and a
    /// result kept for this card finds its failed tiles in the new scan.
    fn attach_outcome(&mut self) {
        if let Some((source, wanted, job_code)) = self.retry_sources.take()
            && source == self.source
        {
            let ids = self.groups_for_sources(&wanted);
            self.retry_select(ids, job_code);
            return;
        }
        let volume = self.uuid_at(&self.source);
        let Some(outcome) = self.outcome.as_ref().filter(|o| {
            o.of_card(&self.source, volume) && o.additional_sources == self.additional_sources()
        }) else {
            return;
        };
        let failed_ids = (!outcome.failed_sources.is_empty()).then(|| {
            let wanted = outcome
                .failed_sources
                .iter()
                .map(|path| source_relative(path, &outcome.source))
                .collect();
            self.groups_for_sources(&wanted)
        });
        if let Some(outcome) = self.outcome.as_mut() {
            if let Some(ids) = failed_ids {
                outcome.failed_ids = ids;
            }
            self.failed = outcome.failed_tiles(&self.items);
        }
    }
}

/// A queued card's name ("CARD_B").
fn queued_name(job: &QueuedJob) -> String {
    if !job.additional_sources.is_empty() {
        return plural(1 + job.additional_sources.len(), "folder", "folders");
    }
    job.source.file_name().map_or_else(
        || job.source.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Preserve the full identity of failures in other selected folders. Only
/// single-card retries can rebase a path onto a different mount.
fn source_relative(path: &Path, source: &Path) -> PathBuf {
    path.strip_prefix(source).unwrap_or(path).to_path_buf()
}

/// A failed History row as a result that "Retry failed" can act on: its
/// source and the files that failed (rows from before failed files were
/// recorded offer no retry).
fn history_outcome(job: &Value) -> Option<Outcome> {
    if job["verification"].as_str() != Some("failed") {
        return None;
    }
    let failed_sources: Vec<PathBuf> = job["counts"]["failed_sources"]
        .as_array()?
        .iter()
        .filter_map(|path| path.as_str().map(PathBuf::from))
        .collect();
    if failed_sources.is_empty() {
        return None;
    }
    Some(Outcome {
        job_code: job["options"]["job_code"]
            .as_str()
            .unwrap_or_default()
            .into(),
        source: PathBuf::from(job["source"].as_str()?),
        additional_sources: serde_json::from_value(job["counts"]["additional_sources"].clone())
            .unwrap_or_default(),
        tone: Tone::Warning,
        text: String::new(),
        remaining: false,
        library: None,
        imported_photos: Default::default(),
        errors: Vec::new(),
        failed_ids: Vec::new(),
        failed_sources,
        volume: None,
        volume_path: None,
        skipped: false,
        error_groups: Vec::new(),
        manifest: None,
    })
}
impl Workspace {
    /// "Retry failed" for a job's result: on the card shown, check exactly the
    /// photos that failed; for another card (or a History row), rescan that
    /// card first, then check them. Either way the import starts once planned
    /// (or queues behind a running job).
    fn retry_outcome(&mut self, outcome: &Outcome) {
        let ui = &self.import_ui;
        if ui.job_here() || ui.copying_card(&outcome.source) || ui.scanning() {
            return;
        }
        let wanted: HashSet<PathBuf> = outcome
            .failed_sources
            .iter()
            .map(|path| source_relative(path, &outcome.source))
            .collect();
        if ui.source == outcome.source
            && ui.scan.is_some()
            && ui.additional_sources() == outcome.additional_sources
        {
            let ids = if wanted.is_empty() {
                outcome.failed_ids.clone()
            } else {
                ui.groups_for_sources(&wanted)
            };
            if ids.is_empty() {
                return;
            }
            self.import_ui.open = true;
            self.import_ui.retry_select(ids, outcome.job_code.clone());
            return;
        }
        if wanted.is_empty() {
            return;
        }
        // Where the card is now: a card with a filesystem UUID is found by it
        // at whatever mount point it came back on (the old path may be a
        // stale, empty directory); anything else must still be where it was.
        let location = match outcome.volume.as_deref() {
            Some(volume) => self
                .import_ui
                .volumes
                .iter()
                .filter(|(_, v)| v.as_str() == volume)
                .map(|(mount, _)| match outcome.volume_path.as_deref() {
                    Some(inside) if !inside.as_os_str().is_empty() => mount.join(inside),
                    _ => mount.clone(),
                })
                .min(),
            None => outcome.source.exists().then(|| outcome.source.clone()),
        };
        let Some(location) = location else {
            self.announce(
                format!(
                    "Insert {} to retry its failed photos",
                    outcome.source.file_name().map_or_else(
                        || outcome.source.display().to_string(),
                        |n| n.to_string_lossy().into_owned()
                    )
                ),
                Tone::Warning,
            );
            return;
        };
        if self.import_ui.copying_card(&location) {
            return;
        }
        self.import_ui
            .elsewhere
            .retain(|o| o.source != outcome.source);
        // A folder import may have selected a mount root and included files
        // outside DCIM. Only the recorded failed paths will be checked.
        self.import_ui.retry_sources = Some((location.clone(), wanted, outcome.job_code.clone()));
        self.scan_import_folders(
            std::iter::once(location)
                .chain(outcome.additional_sources.iter().cloned())
                .collect(),
        );
    }
    /// A desktop notification for a finished import or export, only while the
    /// window is in the background (the in-window notice covers the rest) and
    /// unless turned off in Preferences → Import.
    pub(super) fn notify_desktop(&self, summary: &str, body: &str) {
        if self.settings.ingest_notify
            && !self.window_active
            && let Err(error) = desktop_notification(summary, body)
        {
            eprintln!("Desktop notification unavailable: {error}");
        }
    }
    pub(super) fn cancel_ingest_resize(&mut self) -> bool {
        let Some((panel, _, _, preferred)) = self.import_ui.resizing.take() else {
            return false;
        };
        self.import_ui.suppress_resize_click = true;
        if panel == ImportPanel::Timeline {
            self.import_ui.timeline_width = preferred;
        } else {
            self.import_ui.destination_width = preferred;
        }
        true
    }

    fn finish_ingest_resize(&mut self) {
        if self.import_ui.resizing.take().is_some() && self.import_ui.resize_moved {
            self.import_ui.suppress_resize_click = true;
        }
    }

    fn move_ingest_resize(&mut self, event: &MouseMoveEvent, cx: &mut gpui::Context<Self>) {
        if !event.dragging() {
            self.finish_ingest_resize();
            return;
        }
        if let Some((panel, origin, width, _)) = self.import_ui.resizing {
            let delta = f32::from(event.position.x) - origin;
            self.import_ui.resize_moved |= delta.abs() >= 1.;
            if panel == ImportPanel::Timeline {
                self.import_ui.timeline_width = (width + delta).clamp(136., 240.);
            } else {
                self.import_ui.destination_width = (width - delta).clamp(240., 400.);
            }
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn ingest_layout_state(&self) -> Value {
        let layout = self.ingest_layout();
        let page = &self.import_ui;
        let mut days = Vec::new();
        let mut sessions = Vec::new();
        let counts = |row| {
            let (selected, total) = page.timeline_row_counts(row);
            let videos = page.timeline_videos.get(&row).copied().unwrap_or(0);
            json!({
                "total":total, "photos":total - videos, "videos":videos,
                "selected":selected, "state":selection_icon(selected, total)
            })
        };
        for (d, day) in page.timeline_days.iter().enumerate() {
            let mut summary = counts(TimelineRow::Day(d));
            summary["day"] = json!(day.day);
            summary["sessions"] = json!(day.sessions.len());
            summary["collapsed"] = json!(page.collapsed_days.contains(&day.day));
            days.push(summary);
            for (s, session) in day.sessions.iter().enumerate() {
                let mut summary = counts(TimelineRow::Session(d, s));
                summary["day"] = json!(day.day);
                summary["range"] = json!(session.range_label());
                sessions.push(summary);
            }
        }
        json!({
            "timeline_width":layout.timeline, "destination_width":layout.destination, "grid_width":layout.grid,
            "history":page.show_history,
            "history_top":page.show_history.then(|| page.history_scroll.logical_scroll_top().item_ix),
            "history_rows":page.history_scroll.item_count(),
            "history_expanded":page.history_open.iter().map(|(job, errors)| (
                job, (errors.viewport_bounds().size.height > px(0.)).then(|| errors.logical_scroll_top().item_ix)
            )).collect::<HashMap<_, _>>(),
            "deep_check":page.deep.status(),
            "panel":match page.panel { ImportPanel::Photos => "grid", ImportPanel::Timeline => "timeline", ImportPanel::Destination => "destination" },
            "resizing":page.resizing.is_some(), "columns":self.ingest_columns(), "selected_ids":page.selected,
            "focused_id":page.focused, "highlighted_ids":page.highlighted_ids(), "active_field":page.active_field,
            "row_height":ui::thumbnail_metrics(self.grid_size, true).2,
            "preview":self.ingest_loupe_state(),
            "active_text":page.active_field.map(|i| &page.fields[i]),
            "scroll_offset":f32::from(page.scroll.0.borrow().base_handle.offset().y), "visible_rows":page.range,
            "media":match page.media { ImportMedia::All => "all", ImportMedia::Photos => "photos", ImportMedia::Videos => "videos" },
            "new_only":page.new_only, "new_count":page.media.count(page.new_count, page.new_videos), "shown":page.shown_len(),
            "time_groups":sessions, "time_days":days, "timeline_rows":page.timeline_rows.len()
        })
    }

    /// "Open Folder…": index the folder where it is and show it for culling.
    /// Nothing is copied; Import can still copy it later (cull first).
    pub(super) fn open_in_place(&mut self, path: PathBuf) {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        self.import_ui.open = false;
        self.import_ui.show_history = false;
        self.import_ui.active_field = None;
        if !self.enqueue(IoCommand::Import(path.clone())) {
            self.error = Some(format!("Could not open {name}; try again").into());
            return;
        }
        self.show_ingest_folder(&path);
        // The next Open Folder starts here.
        self.settings
            .extra
            .insert("last_open_dir".into(), json!(path.to_string_lossy()));
        self.save_settings();
        self.announce(
            format!("Opening {name} · culling in place, nothing is copied"),
            Tone::Info,
        );
    }
    fn removable_root(&self, path: &Path) -> bool {
        self.drives
            .iter()
            .any(|drive| drive.removable && drive.path == path)
    }

    /// "Import from Card…" keeps its folder fallback when no card is available.
    pub(super) fn import_from_card(&mut self, cx: &mut gpui::Context<Self>) {
        let card = self
            .drives
            .iter()
            .find(|drive| drive.removable && !self.import_ui.copying_card(&drive.path))
            .map(|drive| drive.path.clone());
        if let Some(path) = card {
            self.show_import_source(path, cx);
        } else {
            self.import_from_folder(None, cx);
        }
    }

    pub(super) fn scan_import_folders(&mut self, mut paths: Vec<PathBuf>) {
        if paths.len() == 1 {
            self.scan_for_import(paths.remove(0), ImportSource::Folder);
            return;
        }
        let Some(first) = paths.first() else { return };
        if paths.iter().any(|root| self.import_ui.copying_card(root)) {
            self.announce(
                "One of these folders is already being imported",
                Tone::Warning,
            );
            return;
        }
        if self.import_ui.request_scan(first.clone())
            && !self.enqueue(IoCommand::IngestScanFolders(paths))
        {
            self.import_ui
                .scan_failed("The scan could not be queued. Try again.".into());
        }
        self.palette_revision = self.palette_revision.wrapping_add(1);
    }

    /// A folder can be a mount root too. Only a device request limits the
    /// scan to DCIM, PRIVATE and MP_ROOT.
    pub(super) fn scan_for_import(&mut self, path: PathBuf, source: ImportSource) {
        if self.import_ui.request_scan(path.clone()) && !self.enqueue(source.command(path)) {
            self.import_ui
                .scan_failed("The scan could not be queued; try again".into());
        }
        self.palette_revision = self.palette_revision.wrapping_add(1);
    }
    /// The worker answered a scan with "busy": say why nothing scans.
    fn scan_refused(&mut self, path: PathBuf) {
        let queued = self.import_ui.queued(&path);
        if !queued
            && self.import_ui.active()
            && let Some(volume) = self.import_ui.progress.volume.clone()
        {
            // The worker matched it to the copying card by its UUID.
            self.import_ui.volumes.insert(path.clone(), volume);
        }
        if self.import_ui.scan_refused(&path) {
            let name = path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            if queued {
                self.announce(format!("{name} is already queued"), Tone::Info);
            } else {
                self.announce(
                    format!("{name} is the card being imported · its import continues"),
                    Tone::Info,
                );
            }
        }
    }
    pub(super) fn ingest_event(&mut self, event: Event) {
        match event {
            Event::Scanning(path) => {
                self.import_ui.clear_items();
                // Either result can move to the other card's panel. A new
                // job must start at its first error even for equal row counts.
                self.import_ui.problem_scrolls = [problem_scroll(), problem_scroll()];
                self.import_ui.details_open = false;
                self.import_ui.elsewhere_details = false;
                self.import_ui.media = ImportMedia::All;
                self.import_ui.recent.clear();
                self.import_ui.failed.clear();
                // The card leaving the view keeps an unfinished result in
                // the footer; a card coming back gets its own result again.
                let volume = self.import_ui.uuid_at(&path).map(str::to_owned);
                let volume = volume.as_deref();
                if let Some(outcome) = self.import_ui.outcome.take()
                    && outcome.needs_attention()
                    && !outcome.of_card(&path, volume)
                {
                    self.import_ui
                        .elsewhere
                        .retain(|o| o.source != outcome.source);
                    self.import_ui.elsewhere.push(outcome);
                }
                if let Some(index) = self
                    .import_ui
                    .elsewhere
                    .iter()
                    .position(|o| o.of_card(&path, volume))
                {
                    self.import_ui.outcome = Some(self.import_ui.elsewhere.remove(index));
                }
                self.import_ui.scan = None;
                self.import_ui.plan = None;
                self.import_ui.source = path;
                self.import_ui.scan_state = ScanState::Scanning;
                self.import_ui.error = None;
            }
            Event::Busy(path) => self.scan_refused(path),
            Event::QueuedSource(path) => {
                if self.import_ui.scan_refused(&path) {
                    self.announce(
                        "A folder in this selection is already queued for import",
                        Tone::Info,
                    );
                }
            }
            Event::Batch(groups) => {
                let first_visible = self.import_ui.visible.is_empty();
                for group in groups {
                    self.import_ui.append(group);
                }
                // Let workers use the time until the next layout. The actual
                // viewport will reconcile any changed sort order after scanning.
                if first_visible && !self.import_ui.visible.is_empty() {
                    self.preload_import_page(0);
                }
            }
            Event::Scanned(scan) => {
                self.import_ui
                    .scanned(scan, self.settings.ingest_time_group_minutes);
                self.import_ui.attach_outcome();
            }
            Event::Plan(plan) => {
                if self.import_ui.receive_plan(plan, false)
                    && let Err(error) = self.ingest_api("ingest_start", &json!({}))
                {
                    self.error = Some(error.into());
                }
            }
            Event::AutomaticPlan(plan) => {
                self.import_ui.receive_plan(plan, true);
            }
            Event::Accepted(approved) => {
                if self
                    .import_ui
                    .accepted_job(&approved, &mut self.settings.ingest_job_codes)
                {
                    self.save_settings();
                }
            }
            Event::Control(progress) => self.import_ui.acknowledge_control(progress),
            Event::Progress(progress) => {
                let was_completed = self.import_ui.progress.phase == Phase::Completed
                    && self.import_ui.progress.job_id == progress.job_id;
                let was_active = self.import_ui.active();
                let was_missing = self.import_ui.progress.source_missing;
                self.import_ui.update_progress(progress);
                // A new job (the next queued card) owns the copier now.
                if self.import_ui.active() {
                    self.import_ui.done_source = None;
                }
                let p = self.import_ui.progress.clone();
                let p = &p;
                // Whether the job reads the card this view shows; a second card
                // scanned while it copies keeps its own selection and outcome.
                let here = self.import_ui.job_of(&self.import_ui.source.clone());
                let card = copy::source_name(p);
                // The open Import view on this card already says so in its footer.
                if p.source_missing && !was_missing {
                    let text = copy::import_progress(p);
                    // The moment a walk-away photographer most needs to know.
                    self.notify_desktop(
                        "Import paused",
                        &format!(
                            "{card} was removed · {} of {} verified · reinsert it to continue",
                            copy::count(p.completed + p.skipped),
                            copy::count(p.total)
                        ),
                    );
                    if !(here && self.import_ui.open) {
                        self.announce_action(
                            text,
                            Tone::Warning,
                            "Show Import",
                            Cmd::Ingest("show".into()),
                            "",
                        );
                    }
                } else if was_missing && !p.source_missing && p.phase.is_active() {
                    self.notify_desktop("Import continues", &format!("{card} is back"));
                    self.announce(format!("{card} is back · import continues"), Tone::Info);
                }
                self.status = if p.phase == Phase::Completed {
                    copy::import_result(p)
                } else {
                    copy::import_progress(p)
                };
                // The job's result stays in the panel: what is safe, what is left.
                if was_active && p.phase.is_terminal() {
                    let remaining = if here { self.import_ui.import_len() } else { 0 };
                    let source = p.source.clone().unwrap_or_default();
                    let skipped = self.import_ui.skipping.take().is_some_and(|s| s == source);
                    let mut outcome = match p.phase {
                        Phase::Completed => Outcome {
                            source,
                            job_code: p.job_code.clone(),
                            additional_sources: p.additional_sources.clone(),
                            tone: Tone::Success,
                            text: copy::import_result(p),
                            remaining: false,
                            library: p.library_root.clone(),
                            imported_photos: p.imported_photos.clone(),
                            errors: Vec::new(),
                            failed_ids: Vec::new(),
                            failed_sources: Vec::new(),
                            volume: p.volume.clone(),
                            volume_path: p.volume_path.clone(),
                            skipped: false,
                            error_groups: Vec::new(),
                            manifest: p.manifest.clone(),
                        },
                        Phase::Cancelled if skipped => Outcome {
                            source,
                            job_code: p.job_code.clone(),
                            additional_sources: p.additional_sources.clone(),
                            tone: Tone::Info,
                            text: copy::import_skipped(p),
                            remaining: false,
                            library: None,
                            imported_photos: Default::default(),
                            errors: Vec::new(),
                            failed_ids: Vec::new(),
                            failed_sources: Vec::new(),
                            volume: p.volume.clone(),
                            volume_path: p.volume_path.clone(),
                            skipped: true,
                            error_groups: Vec::new(),
                            manifest: p.manifest.clone(),
                        },
                        Phase::Cancelled => Outcome {
                            source,
                            job_code: p.job_code.clone(),
                            additional_sources: p.additional_sources.clone(),
                            tone: Tone::Info,
                            text: if remaining > 0 {
                                format!(
                                    "{} · {} still selected",
                                    copy::import_result(p),
                                    copy::count(remaining)
                                )
                            } else {
                                copy::import_result(p)
                            },
                            remaining: remaining > 0,
                            library: None,
                            imported_photos: Default::default(),
                            errors: Vec::new(),
                            failed_ids: Vec::new(),
                            failed_sources: Vec::new(),
                            volume: p.volume.clone(),
                            volume_path: p.volume_path.clone(),
                            skipped: false,
                            error_groups: Vec::new(),
                            manifest: p.manifest.clone(),
                        },
                        _ => Outcome {
                            source,
                            job_code: p.job_code.clone(),
                            additional_sources: p.additional_sources.clone(),
                            tone: Tone::Warning,
                            text: copy::import_result(p),
                            remaining: remaining > 0 && p.failed_ids.is_empty(),
                            library: None,
                            imported_photos: Default::default(),
                            errors: if p.errors.is_empty() {
                                vec![
                                    "Import failed; inspect Import History for the photos it committed"
                                        .to_owned(),
                                ]
                            } else {
                                p.errors.clone()
                            },
                            failed_ids: p.failed_ids.clone(),
                            failed_sources: p.failed_sources.clone(),
                            volume: p.volume.clone(),
                            volume_path: p.volume_path.clone(),
                            skipped: false,
                            error_groups: Vec::new(),
                            manifest: p.manifest.clone(),
                        },
                    };
                    let summary = outcome.text.clone();
                    let tone = outcome.tone;
                    self.notify_desktop(
                        if tone == Tone::Success {
                            "Import finished"
                        } else if p.phase == Phase::Cancelled {
                            "Import cancelled"
                        } else {
                            "Import needs attention"
                        },
                        &format!("{card} · {summary}"),
                    );
                    if here {
                        // Failed tiles carry the error, and each error line
                        // knows its tile.
                        let ui = &mut self.import_ui;
                        ui.failed = outcome.failed_tiles(&ui.items);
                        ui.outcome = Some(outcome);
                        ui.problem_scrolls[0] = problem_scroll();
                        ui.details_open = false;
                        ui.confirm = None;
                        // Committed groups left the selection; plan what remains.
                        if ui.plan.is_none() {
                            ui.expected_plan = None;
                            ui.plan_due = Some(Instant::now());
                        }
                    } else if outcome.needs_attention() {
                        // Another card is on screen: keep this card's result
                        // (Details, Retry failed) in the footer until dismissed.
                        let ui = &mut self.import_ui;
                        ui.elsewhere.retain(|o| o.source != outcome.source);
                        ui.elsewhere.push(outcome);
                        ui.problem_scrolls[1] = problem_scroll();
                        ui.elsewhere_details = false;
                    }
                    if p.phase == Phase::Failed && !self.import_ui.open {
                        // The panel holds the grouped errors (or, for another
                        // card, its footer band does); outside it, one line
                        // says what happened and where the details are.
                        self.announce_action(
                            format!("{card} · {summary}"),
                            Tone::Warning,
                            "Show Import",
                            Cmd::Ingest("show".into()),
                            "",
                        );
                    }
                }
                if p.phase == Phase::Completed && !was_completed {
                    let p = &self.import_ui.progress;
                    // Where the job last read the card: a card that came back
                    // at another mount point is ejected (and marked safe) there.
                    let source = p.current_source.clone().or_else(|| p.source.clone());
                    self.import_ui.done_source = source.clone();
                    let root = p.imported_folder.clone();
                    let imported = p.imported_photos.clone();
                    // The verified-offload sentence is the one that earns trust:
                    // show it once, with a way to the new photos.
                    let text = if here {
                        self.status.clone()
                    } else {
                        format!("{card} · {}", self.status)
                    };
                    // Behind an open Import view on this card, the catalog moves
                    // to the new photos (seen when Import closes). Anywhere else
                    // the view stays where the user is; the notice offers them.
                    let behind_panel = self.import_ui.open && here;
                    match root.clone() {
                        _ if !behind_panel && !imported.is_empty() => self.announce_action(
                            text,
                            Tone::Success,
                            "Show",
                            Cmd::CullImported(imported.clone()),
                            "",
                        ),
                        Some(root) => self.announce_action(
                            text,
                            Tone::Success,
                            "Reveal",
                            Cmd::RevealPath(root),
                            "",
                        ),
                        None => self.announce(text, Tone::Success),
                    }
                    if self.settings.eject_after_ingest
                        && self.import_ui.progress.additional_sources.is_empty()
                        && let Some(source) = source
                        && self.removable_root(&source)
                    {
                        self.enqueue(IoCommand::Eject(source));
                    }
                    if behind_panel && !imported.is_empty() {
                        self.show_imported_photos(imported);
                    }
                }
            }
            Event::Queue(queue) => {
                let grew = queue.len() > self.import_ui.queue.len();
                self.import_ui.queue = queue;
                if grew && let Some(job) = self.import_ui.queue.last() {
                    let name = job.source.file_name().map_or_else(
                        || job.source.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    );
                    self.announce(
                        format!(
                            "Queued {} from {name} · starts when the current import finishes",
                            copy::media_count(job.photos, job.videos)
                        ),
                        Tone::Info,
                    );
                }
            }
            Event::History(history) => {
                let jobs = history["jobs"].as_array().map_or(&[][..], Vec::as_slice);
                self.import_ui.history_scroll.reset(jobs.len());
                // Forget cached rows when a job falls off the current page.
                if !self.import_ui.history_open.is_empty() {
                    let ids: HashSet<_> =
                        jobs.iter().filter_map(|job| job["id"].as_str()).collect();
                    self.import_ui
                        .history_open
                        .retain(|id, _| ids.contains(id.as_str()));
                }
                self.import_ui.history = Arc::new(history);
            }
            Event::Committed { source, groups } => {
                // A job for another card than the one shown changes nothing here.
                if source == self.import_ui.source {
                    self.import_ui.committed(groups);
                }
            }
            Event::SeenChanged { source, groups } => {
                if self
                    .import_ui
                    .scan
                    .as_ref()
                    .is_some_and(|s| s.source == source)
                {
                    self.import_ui.seen_changed(groups);
                }
            }
            Event::Marked(count) => self.announce(
                format!(
                    "Marked {} as imported · source unchanged",
                    plural(count, "photo", "photos")
                ),
                Tone::Success,
            ),
            Event::Ejected(path) => self.announce(
                format!(
                    "Ejected {} · safe to remove",
                    path.file_name().map_or_else(
                        || path.display().to_string(),
                        |name| name.to_string_lossy().into_owned()
                    )
                ),
                Tone::Success,
            ),
            Event::Error(error) => {
                if self.import_ui.progress.phase == Phase::Queued {
                    self.import_ui.progress.phase = Phase::Failed;
                }
                self.error = Some(format!("Import: {error}").into());
                self.import_ui.scan_failed(error);
            }
        }
        self.palette_revision = self.palette_revision.wrapping_add(1);
    }
    /// Let the regular poll timer wake for the last edit in a burst. A save
    /// or an earlier plan already wakes the poll on completion, so don't
    /// keep waking for an expired deadline while admission is blocked.
    pub(super) fn ingest_plan_deadline(&self) -> Option<Instant> {
        self.import_ui.plan_deadline().filter(|_| {
            self.import_ui.scan.is_some()
                && self.outbox.is_empty()
                && self.awaiting == 0
                && self.unsaved.is_empty()
                && !self.import_ui.scanning()
                && !self.import_ui.job_here()
                && !self.import_ui.queued(&self.import_ui.source)
        })
    }
    fn ingest_plan_due(&self) -> bool {
        self.ingest_plan_deadline()
            .is_some_and(|due| due <= Instant::now())
    }
    /// A checkbox, timeline action or completed edit need not wait for the
    /// next periodic poll. The poll still owns admission and coalesces bursts.
    fn wake_ingest_plan(&self) {
        if self.ingest_plan_due() {
            self.poll_wake.ready.notify();
        }
    }
    fn submit_ingest_plan(&mut self, options: IngestOptions) -> bool {
        self.import_ui.plan_due = None;
        self.import_ui.expected_plan = Some(options.clone());
        if self.enqueue(IoCommand::IngestPlan(options)) {
            self.import_ui.plan_in_flight = true;
            true
        } else {
            self.import_ui.expected_plan = None;
            self.import_ui.error = Some("Plan was not queued".into());
            false
        }
    }
    /// Respect the decision save barrier before issuing one up-to-date plan.
    pub(super) fn ingest_tick(&mut self) -> bool {
        let check_changed = self.import_ui.poll_deep_check();
        if self.ingest_plan_due() {
            let options = self.import_ui.options();
            if !self.submit_ingest_plan(options) {
                return true;
            }
        }
        check_changed || self.prepare_focused_import_fit()
    }
    fn reset_ingest_view(&mut self) {
        self.mode = ViewMode::Grid;
        self.reference = None;
        self.filter = Filter::All;
        self.min_rating = 0;
        self.duplicates_only = false;
        self.label_filter = None;
        self.bursts_only = false;
        self.camera_filter = None;
        self.reference_focus = false;
    }

    /// Only confirmed moves or removals can change a job. A later snapshot
    /// could contain a different photo that reused a deleted row's ID.
    pub(super) fn update_import_paths(&mut self, mut update: impl FnMut(&mut ImportedPhotos)) {
        if let Some(active) = &mut self.import_scope {
            update(active);
            // A pending save can defer the matching snapshot. An intervening
            // view switch must not restore a cached, pre-operation selection.
            self.decision_membership_changed = true;
        }
        if let Some(result) = &mut self.import_ui.outcome
            && !result.imported_photos.is_empty()
        {
            update(&mut result.imported_photos);
        }
        if let Some(Cmd::CullImported(paths)) = self
            .feedback
            .flash
            .as_mut()
            .and_then(|notice| notice.action.as_mut())
            .map(|button| &mut button.cmd)
        {
            update(paths);
        }
    }

    pub(super) fn show_imported_photos(&mut self, imported: ImportedPhotos) {
        // The first photo snapshot can arrive after the completion notice.
        // Preserve this exact set even while none of its rows are visible.
        self.reset_ingest_view();
        self.scope = None;
        self.import_scope = Some(imported);
        self.multi.clear();
        self.selection_anchor = None;
        self.review_subset = None;
        self.review_selection = None;
        self.selected = 0;
        self.grid_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.rebuild(None);
        self.read_ahead();
    }

    pub(super) fn show_ingest_folder(&mut self, folder: &Path) {
        let canonical = folder.canonicalize().ok();
        let folder = canonical.as_deref().unwrap_or(folder);
        self.reset_ingest_view();
        let folder = folder.to_string_lossy();
        self.folder_toggles.insert(folder.to_string());
        self.scope_folder(format!("{FOLDER_TREE_SCOPE}{folder}"));
    }
    pub(super) fn ingest_api(
        &mut self,
        method: &str,
        params: &Value,
    ) -> std::result::Result<Value, String> {
        match method {
            "ingest_scan" => {
                let path = PathBuf::from(params["path"].as_str().ok_or("path required")?);
                // Another card scans while a job copies; the copying one never.
                if self.import_ui.copying_card(&path) {
                    return Err("This source is importing now".into());
                }
                let source = if self.removable_root(&path) {
                    ImportSource::Card
                } else {
                    ImportSource::Folder
                };
                self.scan_for_import(path, source);
                if !self.import_ui.scanning() {
                    return Err(self
                        .import_ui
                        .error
                        .clone()
                        .unwrap_or_else(|| "Scan was not queued".into()));
                }
            }
            "ingest_plan" => {
                if !self.unsaved.is_empty() || self.awaiting > 0 || !self.outbox.is_empty() {
                    return Err("Wait for cull decisions to finish saving before planning".into());
                }
                if self.import_ui.scanning() {
                    return Err("Wait for the scan to finish".into());
                }
                let mut value = serde_json::to_value(IngestOptions::from_settings(&self.settings))
                    .map_err(|e| e.to_string())?;
                for (key, val) in params["options"].as_object().ok_or("options required")? {
                    value[key] = val.clone();
                }
                let options: IngestOptions =
                    serde_json::from_value(value).map_err(|e| e.to_string())?;
                let previous_hour = self.import_ui.options.grouping_hour();
                self.import_ui.options = options.clone();
                if previous_hour != options.grouping_hour() {
                    self.import_ui
                        .refresh_timeline(self.settings.ingest_time_group_minutes);
                }
                self.import_ui.fields = [
                    options.library_root.to_string_lossy().into_owned(),
                    options.folder_template.clone(),
                    options.file_template.clone(),
                    options.job_code.clone(),
                    options
                        .backup_roots
                        .iter()
                        .map(|p| p.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(";"),
                    options.video_folder.clone(),
                ];
                self.import_ui.plan = None;
                self.import_ui.error = None;
                if !self.submit_ingest_plan(options) {
                    return Err("Plan was not queued".into());
                }
            }
            "ingest_start" => {
                if self.import_ui.deep.running() {
                    return Err("Finish or cancel Deep Check before importing".into());
                }
                if !self.unsaved.is_empty() || self.awaiting > 0 || !self.outbox.is_empty() {
                    return Err("Wait for cull decisions to finish saving before importing".into());
                }
                if self.import_ui.job_here() {
                    return Err("An import is already running".into());
                }
                if self.import_ui.active() && self.import_ui.queued(&self.import_ui.source) {
                    return Err("This source is already queued".into());
                }
                let reviewed = self
                    .import_ui
                    .plan
                    .as_ref()
                    .filter(|p| p.ready && !p.plan.groups.is_empty())
                    .cloned()
                    .ok_or("A valid nonempty import plan is required")?;
                if self.import_ui.active() {
                    // Another card copies: the worker queues this one behind it
                    // and reports the queue; the running job's progress stays.
                    if !self.enqueue(IoCommand::IngestStart(reviewed)) {
                        return Err("Import was not queued".into());
                    }
                    return Ok(json!({"accepted":true,"queued":true,"poll":"ingest_status"}));
                }
                self.import_ui.progress = Progress {
                    phase: Phase::Queued,
                    source: Some(self.import_ui.source.clone()),
                    additional_sources: self.import_ui.additional_sources().to_vec(),
                    ..Default::default()
                };
                if !self.enqueue(IoCommand::IngestStart(reviewed)) {
                    self.import_ui.progress.phase = Phase::Failed;
                    return Err("Import was not queued".into());
                }
            }
            "ingest_status" => {
                let start = params["offset"]
                    .as_u64()
                    .unwrap_or(0)
                    .min(usize::MAX as u64) as usize;
                let limit = params["limit"].as_u64().unwrap_or(100).min(1000) as usize;
                let items: Vec<_> = self.import_ui.items.iter().skip(start).take(limit).map(|g| json!({"id":g.id,"path":g.primary.path,"filename":g.photo.filename,"kind":g.kind,"size":g.bytes(),"capture_ms":g.capture_ms,"capture_kind":g.capture_kind,"selected":self.import_ui.selected.contains(&g.id),"seen":g.seen,"warning":g.warning,"companion":g.companion,"sidecars":g.sidecars})).collect();
                let plan = self.import_ui.plan.as_ref().map(|s| json!({"ready":s.ready,"error":s.error,"photos":s.plan.photos,"videos":s.plan.videos,"files":s.plan.files,"bytes":s.plan.bytes,"example":s.plan.example,"video_example":s.plan.video_example,"space":s.space,"options":s.plan.options,"examples":s.plan.groups.iter().take(5).map(|g| &g.files).collect::<Vec<_>>()}));
                let outcome = |o: &Outcome| json!({"source":o.source,"text":o.text,"failed_ids":o.failed_ids,"failed_sources":o.failed_sources,"errors":o.errors});
                return Ok(
                    json!({"scanning":self.import_ui.scanning(),"source":self.import_ui.source,"additional_sources":self.import_ui.additional_sources(),"total":self.import_ui.items.len(),"items":items,"plan":plan,"progress":self.import_ui.progress,"queue":self.import_ui.queue,"error":self.import_ui.error,"history":self.import_ui.history.as_ref(),"warnings":self.import_ui.scan.as_ref().map(|s| &s.warnings),"clock":self.import_ui.scan.as_ref().map(|s| s.clock),
                        "outcome":self.import_ui.outcome.as_ref().map(outcome),"elsewhere":self.import_ui.elsewhere.iter().map(outcome).collect::<Vec<_>>(),"failed_tiles":self.import_ui.failed.keys().collect::<Vec<_>>(),
                        "queue_held":self.import_ui.queue_held,
                        "drives":self.drives.iter().map(|d| json!({"path":d.path,"volume":d.volume,"state":self.import_ui.drive_state(&d.path)})).collect::<Vec<_>>()}),
                );
            }
            "ingest_cancel" => {
                self.enqueue(IoCommand::IngestCancel);
            }
            // Retry failed for a card: its result in the view, kept for
            // another card, or its latest failed History row.
            "ingest_retry_failed" => {
                let source = params["source"].as_str().map(PathBuf::from);
                let ui = &self.import_ui;
                let outcome = ui
                    .outcome
                    .iter()
                    .chain(ui.elsewhere.iter().rev())
                    .find(|o| source.as_ref().is_none_or(|s| *s == o.source))
                    .cloned()
                    .or_else(|| {
                        ui.history["jobs"].as_array()?.iter().find_map(|job| {
                            history_outcome(job)
                                .filter(|o| source.as_ref().is_none_or(|s| *s == o.source))
                        })
                    })
                    .ok_or("No failed import to retry")?;
                self.retry_outcome(&outcome);
            }
            "ingest_dequeue" => {
                self.enqueue(IoCommand::IngestDequeue(PathBuf::from(
                    params["path"].as_str().ok_or("path required")?,
                )));
            }
            "ingest_clear_queue" => {
                self.enqueue(IoCommand::IngestClearQueue);
            }
            "ingest_pause" => {
                self.enqueue(IoCommand::IngestPause);
            }
            "ingest_resume" => {
                self.enqueue(IoCommand::IngestResume);
            }
            "ingest_history" => {
                self.enqueue(IoCommand::IngestHistory(
                    params["limit"].as_u64().unwrap_or(100).min(1000) as usize,
                ));
            }
            "ingest_mark_imported" => {
                let ids = params["ids"]
                    .as_array()
                    .ok_or("ids required")?
                    .iter()
                    .map(|v| v.as_u64().map(|v| v as usize).ok_or("Invalid group ID"))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                self.enqueue(IoCommand::IngestMarkImported(ids));
            }
            "eject" => {
                self.enqueue(IoCommand::Eject(PathBuf::from(
                    params["path"].as_str().ok_or("path required")?,
                )));
            }
            _ => return Err("Unknown ingest method".into()),
        }
        Ok(json!({"accepted":true,"poll":"ingest_status"}))
    }
    fn set_import_day_start(&mut self, hour: u8) {
        self.settings.ingest_day_start_hour = hour;
        let ui = &mut self.import_ui;
        ui.options.day_start_hour = hour;
        if ui.options.group_by_shoot_day {
            ui.refresh_timeline(self.settings.ingest_time_group_minutes);
        }
        ui.changed();
        self.save_settings();
    }
    pub(super) fn ingest_action(&mut self, action: &str, cx: &mut gpui::Context<Self>) {
        if let Some(action) = action.strip_prefix("deep:") {
            self.deep_action(action);
            self.wake_ingest_plan();
            cx.notify();
            return;
        }
        if let Some(action) = action.strip_prefix("preview:") {
            self.ingest_loupe_action(action);
            self.wake_ingest_plan();
            cx.notify();
            return;
        }
        if action != "show" && self.import_ui.loupe.is_some() {
            self.close_ingest_loupe();
        }
        match action {
            "show" => {
                // History is a separate page; Show always returns to the panel.
                self.import_ui.show_history = false;
                if self
                    .preferences_draft
                    .as_ref()
                    .is_some_and(|draft| draft.changed())
                {
                    self.error = Some(
                        "Apply or cancel your preference changes before opening Import".into(),
                    );
                    return;
                }
                self.close_preferences();
                if !self.import_ui.open
                    && self.import_ui.scan.is_some()
                    && !self.import_ui.job_here()
                {
                    self.enqueue(IoCommand::IngestRefreshSeen);
                }
                self.import_ui.open = true;
                if !self.import_ui.job_here() {
                    self.import_ui.changed();
                }
            }
            "details" => self.import_ui.details_open = !self.import_ui.details_open,
            // Import exactly the photos that failed; verified ones stay skipped.
            "retry_failed" => {
                if let Some(outcome) = self.import_ui.outcome.clone() {
                    self.retry_outcome(&outcome);
                }
            }
            // From the palette: the shown card's failures, else the newest
            // other card's.
            "retry_failed_any" => match self.import_ui.retryable().cloned() {
                Some(outcome) => {
                    self.import_ui.open = true;
                    self.retry_outcome(&outcome);
                }
                None => self.announce("No failed photos to retry", Tone::Info),
            },
            // The other card's result in the footer.
            "elsewhere:retry" => {
                if let Some(outcome) = self.import_ui.elsewhere.last().cloned() {
                    self.retry_outcome(&outcome);
                }
            }
            "elsewhere:details" => {
                self.import_ui.elsewhere_details = !self.import_ui.elsewhere_details;
            }
            "elsewhere:dismiss" => {
                self.import_ui.elsewhere.pop();
                self.import_ui.problem_scrolls[1] = problem_scroll();
                self.import_ui.elsewhere_details = false;
            }
            action if action.starts_with("history_retry:") => {
                let id = &action["history_retry:".len()..];
                let job = self.import_ui.history["jobs"]
                    .as_array()
                    .and_then(|jobs| jobs.iter().find(|job| job["id"].as_str() == Some(id)))
                    .and_then(history_outcome);
                if let Some(outcome) = job {
                    self.import_ui.show_history = false;
                    self.retry_outcome(&outcome);
                }
            }
            // A Details line: show the tile it names.
            action if action.starts_with("show_group:") => {
                let Ok(id) = action["show_group:".len()..].parse::<usize>() else {
                    return;
                };
                if let Some(&index) = self.import_ui.lookup.get(&id)
                    && !self.import_ui.shown(&self.import_ui.items[index])
                {
                    self.import_ui.set_filters(false, ImportMedia::All);
                }
                if let Some(position) = self.import_ui.visible_position(id) {
                    self.import_ui.panel = ImportPanel::Photos;
                    self.import_ui.select_position(position, GridPick::Focus);
                    self.ingest_scroll_to_position(position);
                }
            }
            action if action.starts_with("history_row:") => {
                let id = &action["history_row:".len()..];
                if let Some(index) = self.import_ui.history["jobs"]
                    .as_array()
                    .and_then(|jobs| jobs.iter().position(|job| job["id"].as_str() == Some(id)))
                {
                    if self.import_ui.history_open.remove(id).is_none() {
                        self.import_ui
                            .history_open
                            .insert(id.to_owned(), problem_scroll());
                    }
                    // Only this row changed height. Keep the other measured
                    // jobs and the current scroll position.
                    self.import_ui.history_scroll.splice(index..index + 1, 1);
                }
            }
            "notify:on" | "notify:off" => {
                self.settings.ingest_notify = action == "notify:on";
                self.save_settings();
            }
            "history" => {
                // The command palette can open History from either preview.
                // Hand over both drawing and keyboard focus.
                self.close_ingest_loupe();
                self.import_ui.deep.hide_report();
                self.import_ui.active_field = None;
                self.import_ui.dismiss_confirmation();
                self.import_ui.menu = None;
                self.import_ui.show_history = true;
                self.import_ui.open = true;
                self.enqueue(IoCommand::IngestHistory(100));
            }
            // History's Close returns to the Import tab; anywhere else Import
            // is left for the photos (it is a tab, and keeps its state).
            "close" if self.import_ui.show_history => self.import_ui.show_history = false,
            "close" => self.leave_import(),
            "panel:photos" => {
                self.import_ui.panel = ImportPanel::Photos;
                self.import_ui.active_field = None;
            }
            "panel:timeline" => {
                self.import_ui.panel = ImportPanel::Timeline;
                self.import_ui.active_field = None;
            }
            "panel:destination" => self.import_ui.panel = ImportPanel::Destination,
            "plan" => {
                if !self.import_ui.job_here() {
                    let options = self.import_ui.options();
                    if let Err(error) = self.ingest_api("ingest_plan", &json!({"options": options}))
                    {
                        self.import_ui.error = Some(error);
                    }
                }
            }
            // Both act on the shown photos and leave hidden ones as they are.
            "all" | "none" => self.import_ui.check_shown(action == "all"),
            "toggle_range" => {
                self.import_ui.active_field = None;
                if self.import_ui.highlighted().len() > 1 {
                    self.import_ui.toggle_focused();
                }
            }
            action if action.starts_with("backup_remove:") => {
                if let Ok(index) = action[14..].parse::<usize>() {
                    let mut backups: Vec<&str> = self.import_ui.fields[4]
                        .split(';')
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .collect();
                    if index < backups.len() {
                        backups.remove(index);
                        self.import_ui.fields[4] = backups.join(";");
                        self.import_ui.active_field = None;
                        self.import_ui.changed();
                    }
                }
            }
            "new" => self.import_ui.set_new_only(!self.import_ui.new_only),
            "media:all" | "media:photos" | "media:videos" => {
                let media = match action {
                    "media:photos" => ImportMedia::Photos,
                    "media:videos" => ImportMedia::Videos,
                    _ => ImportMedia::All,
                };
                self.import_ui.set_filters(self.import_ui.new_only, media);
            }
            "videos:include" | "videos:skip" => {
                self.import_ui.options.include_videos = action == "videos:include";
                self.import_ui.changed();
            }
            "collision:suffix" | "collision:skip" => {
                self.import_ui.options.collision = action[10..].into();
                self.import_ui.changed();
            }
            "gap" => {
                self.settings.ingest_time_group_minutes =
                    match self.settings.ingest_time_group_minutes {
                        15 => 30,
                        30 => 60,
                        60 => 120,
                        _ => 15,
                    };
                self.import_ui
                    .refresh_timeline(self.settings.ingest_time_group_minutes);
                self.save_settings();
            }
            "cull" => {
                self.import_ui.open = false;
                self.import_ui.active_field = None;
                let source = self.import_ui.source.clone();
                if !self.enqueue(IoCommand::Import(source.clone())) {
                    return;
                }
                self.show_ingest_folder(&source);
                self.announce_action(
                    "Cull in place, then import Picks, Except rejects or Rated",
                    Tone::Info,
                    "Show Import",
                    Cmd::Ingest("show".into()),
                    "",
                );
            }
            "picks" => {
                self.import_ui.open = true;
                self.import_ui.options.selection = "picks".into();
                self.import_ui.changed();
            }
            action if action.starts_with("selection:") => {
                if let Some((value, _)) = SELECTIONS.iter().find(|(v, _)| *v == &action[10..]) {
                    self.import_ui.options.selection = (*value).into();
                    self.import_ui.menu = None;
                    self.import_ui.changed();
                }
            }
            action if action.starts_with("rating:") => {
                if let Ok(rating) = action[7..].parse::<u8>() {
                    self.import_ui.options.min_rating = rating.clamp(1, 5);
                    self.import_ui.changed();
                }
            }
            "mark" => {
                // Recording photos as imported without copying them is how a
                // never-copied photo gets left on a card: ask once, inline.
                if self.import_ui.import_len() == 0 {
                    self.announce("Check photos or videos to mark as imported", Tone::Warning);
                } else if self.import_ui.confirming(IngestConfirm::Mark) {
                    self.import_ui.confirm = None;
                    self.enqueue(IoCommand::IngestMarkImported(self.import_ui.import_ids()));
                } else {
                    self.import_ui.arm(IngestConfirm::Mark);
                }
            }
            "mark:keep" | "cancel:keep" => self.import_ui.confirm = None,
            // From the palette: the same question as the button, in the
            // Import view where it is answered.
            "cancel_now" => {
                if self.import_ui.active() {
                    self.import_ui.open = true;
                    self.import_ui.arm(IngestConfirm::Cancel);
                } else {
                    self.announce("No import is running", Tone::Info);
                }
            }
            "remaining" => {
                // Continuing this job reuses its names, unless a new code
                // was explicitly entered. Wait for the matching plan.
                let code = self.import_ui.outcome.take().map(|o| o.job_code);
                if let Some(code) =
                    code.filter(|c| !c.is_empty() && self.import_ui.fields[3].is_empty())
                {
                    self.import_ui.fields[3] = code;
                    self.import_ui.changed();
                    self.import_ui.start_when_planned = true;
                } else {
                    self.ingest_action("start", cx);
                }
            }
            "dismiss_outcome" => self.import_ui.outcome = None,
            "focus_job" => {
                self.import_ui.menu = None;
                self.import_ui.active_field = Some(3);
                if self.ingest_layout().destination == 0. {
                    self.import_ui.panel = ImportPanel::Destination;
                }
                self.text_edit.focus(&self.import_ui.fields[3]);
            }
            action if action.starts_with("gap:") => {
                self.import_ui.menu = None;
                if let Ok(minutes) = action[4..].parse::<u32>() {
                    self.settings.ingest_time_group_minutes = minutes;
                    self.import_ui.refresh_timeline(minutes);
                    self.save_settings();
                }
            }
            "show:everything" => self.import_ui.set_filters(false, ImportMedia::All),
            "show:all" | "show:new" => {
                if self.import_ui.new_only != (action == "show:new") {
                    self.ingest_action("new", cx);
                }
            }
            action if action.starts_with("insert:") => {
                self.settings.ingest_on_insert = action[7..].into();
                self.save_settings();
            }
            action if action.starts_with("day:") => {
                if let Ok(hour) = action[4..].parse::<u8>() {
                    self.set_import_day_start(hour % 24);
                }
            }
            "auto_eject:on" | "auto_eject:off" => {
                self.settings.eject_after_ingest = action == "auto_eject:on";
                self.save_settings();
            }
            "start" => {
                self.import_ui.confirm = None;
                if let Err(error) = self.ingest_api("ingest_start", &json!({})) {
                    self.error = Some(error.into());
                }
            }
            "pause" if !self.import_ui.active() => {
                self.announce("No import is running", Tone::Info);
            }
            "pause" => {
                self.enqueue(if self.import_ui.progress.phase == Phase::Paused {
                    IoCommand::IngestResume
                } else {
                    IoCommand::IngestPause
                });
            }
            "cancel" => {
                // Cancelling a long copy by accident is costly: the button asks
                // once ("Cancel import?") and the confirm button cancels.
                if self.import_ui.confirming(IngestConfirm::Cancel) {
                    self.import_ui.confirm = None;
                    self.enqueue(IoCommand::IngestCancel);
                } else if self.import_ui.active() {
                    self.import_ui.arm(IngestConfirm::Cancel);
                }
            }
            // The card is out and another waits: give up on this card (its
            // verified photos stay imported) and start the next one now.
            "skip" => {
                if self.import_ui.active()
                    && self.import_ui.progress.source_missing
                    && let Some(next) = self.import_ui.queue.first()
                {
                    let next = queued_name(next);
                    let card = copy::source_name(&self.import_ui.progress);
                    self.import_ui.confirm = None;
                    self.import_ui.skipping = self.import_ui.progress.source.clone();
                    self.enqueue(IoCommand::IngestCancel);
                    self.announce(
                        format!(
                            "Skipped {card} · its verified photos stay imported · {next} starts"
                        ),
                        Tone::Info,
                    );
                }
            }
            action if action.starts_with("dequeue:") => {
                let source = PathBuf::from(&action["dequeue:".len()..]);
                if self.import_ui.queued(&source) {
                    self.enqueue(IoCommand::IngestDequeue(source));
                }
            }
            "clear_queue" => {
                if !self.import_ui.queue.is_empty() {
                    self.enqueue(IoCommand::IngestClearQueue);
                }
            }
            "eject" => {
                self.enqueue(IoCommand::Eject(self.import_ui.source.clone()));
            }
            "insert" => {
                self.settings.ingest_on_insert = match self.settings.ingest_on_insert.as_str() {
                    "ask" => "auto",
                    "auto" => "index_in_place",
                    "index_in_place" => "ignore",
                    _ => "ask",
                }
                .into();
                self.save_settings();
            }
            "day" => {
                self.set_import_day_start((self.settings.ingest_day_start_hour + 1) % 24);
            }
            "auto_eject" => {
                self.settings.eject_after_ingest = !self.settings.eject_after_ingest;
                self.save_settings();
            }
            "remember" => {
                if let Some(scan) = &self.import_ui.scan {
                    let volume = scan.volume.clone();
                    let rule = if self
                        .settings
                        .ingest_volumes
                        .get(&volume)
                        .is_some_and(|r| r == "deny")
                    {
                        "allow"
                    } else {
                        "deny"
                    };
                    self.settings.ingest_volumes.insert(volume, rule.into());
                    self.save_settings();
                }
            }
            action if action.starts_with("job:") => {
                self.import_ui.fields[3] = action[4..].to_string();
                self.import_ui.active_field = None;
                self.import_ui.changed();
            }
            _ => {}
        }
        if matches!(
            action,
            "new" | "media:all" | "media:photos" | "media:videos" | "show:everything"
        ) {
            self.preload_import_page(0);
        }
        self.wake_ingest_plan();
        cx.notify();
    }
    pub(super) fn ingest_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        if !self.import_ui.open {
            return false;
        }
        if self.import_ui.deep.viewing {
            self.deep_key(event, cx);
            self.wake_ingest_plan();
            cx.notify();
            return true;
        }
        if self.import_ui.show_history {
            // History owns the keyboard. Space and Ctrl+Enter must never
            // toggle or start an import in the grid behind this list.
            let list = &self.import_ui.history_scroll;
            let line = px(45. * ui::text_scale());
            let page =
                (list.viewport_bounds().size.height - line).clamp(line, px(HISTORY_OVERDRAW));
            match event.keystroke.key.as_str() {
                "home" => list.scroll_to(ListOffset {
                    item_ix: 0,
                    offset_in_item: px(0.),
                }),
                "end" => list.scroll_to(ListOffset {
                    item_ix: list.item_count(),
                    offset_in_item: px(0.),
                }),
                "up" => list.scroll_by(-line),
                "down" => list.scroll_by(line),
                "pageup" => list.scroll_by(-page),
                "pagedown" => list.scroll_by(page),
                _ => return true,
            }
            cx.notify();
            return true;
        }
        if let Some(menu) = self.import_ui.menu {
            let options = self.ingest_menu_options(menu);
            let m = event.keystroke.modifiers;
            if !m.control && !m.platform && !m.alt {
                match event.keystroke.key.as_str() {
                    "up" => self.import_ui.menu_index = self.import_ui.menu_index.saturating_sub(1),
                    "down" => {
                        self.import_ui.menu_index =
                            (self.import_ui.menu_index + 1).min(options.len().saturating_sub(1))
                    }
                    "enter" | "space" => {
                        if let Some(option) = options.get(self.import_ui.menu_index) {
                            let action = option.action.clone();
                            self.ingest_action(&action, cx);
                        }
                    }
                    _ => {}
                }
                cx.notify();
                return true;
            }
        }
        // An open confirmation answers Enter (the ringed button), with
        // Tab or the arrows moving between its two buttons.
        if let Some((what, _)) = self.import_ui.confirm {
            let m = event.keystroke.modifiers;
            if !m.control && !m.platform && !m.alt {
                match event.keystroke.key.as_str() {
                    "tab" | "left" | "right" => {
                        self.import_ui.confirm_keep = !self.import_ui.confirm_keep;
                        cx.notify();
                        return true;
                    }
                    "enter" | "space" => {
                        let action = match (what, self.import_ui.confirm_keep) {
                            (IngestConfirm::Mark, false) => "mark",
                            (IngestConfirm::Mark, true) => "mark:keep",
                            (IngestConfirm::Cancel, false) => "cancel",
                            (IngestConfirm::Cancel, true) => "cancel:keep",
                        };
                        self.ingest_action(action, cx);
                        return true;
                    }
                    _ => {}
                }
            }
        }
        if let Some(field) = self.import_ui.active_field {
            let layout = self.ingest_layout();
            let hidden = if layout.destination == 0. {
                self.import_ui.panel != ImportPanel::Destination
            } else {
                layout.timeline == 0. && self.import_ui.panel == ImportPanel::Timeline
            };
            if hidden {
                self.import_ui.active_field = None;
                return true;
            }
            let key = event.keystroke.key.as_str();
            let modifiers = event.keystroke.modifiers;
            let primary = modifiers.control || modifiers.platform;
            if key == "tab" {
                self.import_ui.finish_field_edit();
                let next = next_field(field, modifiers.shift);
                self.import_ui.active_field = Some(next);
                self.text_edit.focus(&self.import_ui.fields[next]);
            } else if primary && key == "enter" {
                // Ctrl/Cmd+Return starts the import from anywhere in the view.
                self.import_ui.active_field = None;
                self.ingest_action("start", cx);
            } else if key == "enter" {
                self.import_ui.finish_field_edit();
                self.import_ui.active_field = None;
            } else if self
                .text_edit
                .key(&mut self.import_ui.fields[field], event, cx)
            {
                self.import_ui.edited_field();
            }
            cx.notify();
        } else {
            let key = event.keystroke.key.as_str();
            let m = event.keystroke.modifiers;
            let primary = m.control || m.platform;
            let plain = !primary && !m.alt;
            if self.import_ui.loupe.is_some() && self.ingest_loupe_key(event, cx) {
                cx.notify();
            } else if plain
                && !m.shift
                && key == "d"
                && !event.is_held
                && !self.import_ui.show_history
                && self.import_ui.loupe.is_none()
            {
                self.ingest_action("deep:open", cx);
            } else if plain && !m.shift && key == "enter" && !event.is_held {
                self.ingest_loupe_action("open");
                cx.notify();
            } else if primary && key == "enter" {
                if !self.import_ui.job_here() {
                    self.ingest_action("start", cx);
                }
            } else if primary && key == "a" {
                self.ingest_action("all", cx);
            } else if plain && key == "tab" {
                // Tab moves from the grid into the fields (Job code first).
                self.close_ingest_loupe();
                let field = if m.shift {
                    FIELD_ORDER[FIELD_ORDER.len() - 1]
                } else {
                    FIELD_ORDER[0]
                };
                if self.ingest_layout().destination == 0. {
                    self.import_ui.panel = ImportPanel::Destination;
                }
                self.import_ui.menu = None;
                self.import_ui.active_field = Some(field);
                self.text_edit.focus(&self.import_ui.fields[field]);
                cx.notify();
            } else if plain && !m.shift && key == "j" {
                self.ingest_action("focus_job", cx);
            } else if plain && !m.shift && key == "space" && !event.is_held {
                let columns = self.ingest_columns();
                if let Some(target) = self.import_ui.toggle_focused() {
                    self.import_ui
                        .scroll
                        .scroll_to_item(target / columns, ScrollStrategy::Center);
                }
                cx.notify();
            } else if plain && !self.import_ui.visible.is_empty() {
                let columns = self.ingest_columns();
                let Some(target) = self.import_ui.navigate(key, columns, m.shift) else {
                    return true;
                };
                if matches!(key, "home" | "end") {
                    self.preload_import_page(target / columns);
                }
                self.import_ui
                    .scroll
                    .scroll_to_item(target / columns, ScrollStrategy::Center);
                cx.notify();
            }
        }
        self.wake_ingest_plan();
        true
    }
    /// `tip` for text that is already shared, without copying it per frame.
    fn shared_tip(
        &self,
        label: SharedString,
        preview: bool,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let tip = Tip {
            label,
            keys: if preview {
                "Enter".into()
            } else {
                SharedString::default()
            },
            font: self.settings.interface_font.clone().into(),
            fg: self.text(),
            muted: self.muted(),
            bg: self.c("elevated_surface.background", "#1b1b1b"),
            border: self.c("border.variant", "#333333"),
        };
        // Format only when the pointer dwells, not once per tile per frame.
        move |_, cx| {
            cx.new(|_| {
                let mut tip = tip.clone();
                if preview {
                    tip.label = format!("{}\nDouble-click to preview", tip.label).into();
                }
                tip
            })
            .into()
        }
    }
    /// One row of the Import timeline. A day header carries the fold toggle,
    /// the day's checkbox and total; its sessions sit indented on a guide
    /// line with their time range, checkbox and count. A click checks or
    /// unchecks the row's photos and scrolls the grid to them.
    fn ingest_timeline_row(&self, index: usize, cx: &mut gpui::Context<Self>) -> AnyElement {
        const ROW_HEIGHT: f32 = 30.;
        const FOLD_WIDTH: f32 = 16.;
        let Some(&row) = self.import_ui.timeline_rows.get(index) else {
            return div().h(px(ROW_HEIGHT)).into_any_element();
        };
        let (selected, total) = self.import_ui.timeline_row_counts(row);
        let days = &self.import_ui.timeline_days;
        let base = div()
            .w_full()
            .h(px(ROW_HEIGHT))
            .px(px(space::SM))
            .flex()
            .items_center()
            .gap(px(space::XS))
            .min_w(px(0.))
            .overflow_hidden()
            .cursor_pointer()
            .hover(|s| s.bg(self.hover_bg()));
        // The label yields; the count never clips (R4-io-10).
        let label = |text: String| {
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(text)
        };
        let count = |color: Hsla| {
            div()
                .flex_shrink_0()
                .pl(px(space::SM))
                .text_size(ui::font(ui::text::LABEL))
                .text_color(color)
                .child(copy::count(total))
        };
        let toggle = move |this: &mut Self, cx: &mut gpui::Context<Self>| {
            if let Some(&row) = this.import_ui.timeline_rows.get(index) {
                if let Some(first) = this.import_ui.toggle_timeline_row(row)
                    && let Some(position) = this.import_ui.visible_position(first)
                {
                    this.ingest_scroll_to_position(position);
                }
                this.wake_ingest_plan();
                cx.notify();
            }
        };
        match row {
            TimelineRow::Day(d) => {
                let day = &days[d];
                // The year only when the list spans more than one.
                let one_year = days.first().zip(days.last()).is_some_and(|(a, b)| {
                    a.day.get(..4).is_some() && a.day.get(..4) == b.day.get(..4)
                });
                let date = chrono::NaiveDate::parse_from_str(&day.day, "%Y-%m-%d").map_or_else(
                    |_| day.day.clone(),
                    |date| {
                        date.format(if one_year { "%a %-d %b" } else { "%-d %b %Y" })
                            .to_string()
                    },
                );
                let collapsed = self.import_ui.collapsed_days.contains(&day.day);
                let sessions = day.sessions.len();
                base.id(("ingest-day", index))
                    .when(d > 0, |s| s.border_t_1().border_color(self.border()))
                    .text_color(self.text())
                    .child(
                        div()
                            .id(("ingest-day-fold", index))
                            .w(px(FOLD_WIDTH))
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .child(icon(
                                if collapsed { "chevron" } else { "down" },
                                self.icon_muted(),
                            ))
                            .tooltip(self.tip(
                                &if collapsed {
                                    format!("Show {}", plural(sessions, "session", "sessions"))
                                } else {
                                    "Fold this day's sessions".to_string()
                                },
                                "",
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.import_ui.toggle_day_collapsed(d);
                                cx.stop_propagation();
                                cx.notify();
                            })),
                    )
                    .child(icon(selection_icon(selected, total), self.icon_muted()))
                    .child(label(date))
                    .child(count(self.text()))
                    .tooltip(self.tip(
                        &format!(
                            "{} · {} in {} · check or uncheck the whole day",
                            day.day,
                            self.import_ui.timeline_media_count(row, total),
                            plural(sessions, "session", "sessions")
                        ),
                        "",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| toggle(this, cx)))
                    .into_any_element()
            }
            TimelineRow::Session(d, s) => {
                let session = &days[d].sessions[s];
                let range = session.range_label();
                let clock = if self.import_ui.options.grouping_hour() == 0 {
                    range.clone()
                } else if session.start.date() == session.end.date() {
                    format!("{} · {range}", session.start.date())
                } else {
                    format!(
                        "{} – {}",
                        session.start.format("%Y-%m-%d %H:%M"),
                        session.end.format("%Y-%m-%d %H:%M")
                    )
                };
                base.id(("ingest-session", index))
                    .relative()
                    // Indented past the fold toggle, under the day's checkbox,
                    // on a guide line that ties the sessions to their day.
                    .pl(px(space::SM + FOLD_WIDTH + space::XS))
                    .text_size(ui::font(ui::text::LABEL))
                    .text_color(self.muted())
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(space::SM + FOLD_WIDTH / 2.))
                            .w(px(1.))
                            .bg(self.border()),
                    )
                    .child(icon(selection_icon(selected, total), self.icon_muted()))
                    .child(label(range))
                    .child(count(self.muted()))
                    .tooltip(self.tip(
                        &format!(
                            "{} · {clock} · check or uncheck this session",
                            self.import_ui.timeline_media_count(row, total)
                        ),
                        "",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| toggle(this, cx)))
                    .into_any_element()
            }
        }
    }
    /// Timeline and issue links jump to a position in the filtered grid.
    fn ingest_scroll_to_position(&mut self, position: usize) {
        let row = position / self.ingest_columns();
        self.preload_import_page(row);
        self.import_ui
            .scroll
            .scroll_to_item(row, ScrollStrategy::Top);
    }
    fn ingest_layout(&self) -> ImportLayout {
        ImportLayout::new(
            self.center_size.0,
            self.import_ui.timeline_width,
            self.import_ui.destination_width,
        )
    }
    pub(super) fn ingest_columns(&self) -> usize {
        self.ingest_layout().columns(self.grid_size)
    }

    fn showing_import_grid(&self) -> bool {
        let page = &self.import_ui;
        if !page.open || page.show_history || page.loupe.is_some() || page.deep.viewing {
            return false;
        }
        let layout = self.ingest_layout();
        (layout.timeline > 0. || page.panel != ImportPanel::Timeline)
            && (layout.destination > 0. || page.panel != ImportPanel::Destination)
    }

    pub(super) fn ingest_grid_active(&self) -> bool {
        self.showing_import_grid()
            && self.import_ui.menu.is_none()
            && self.import_ui.confirm.is_none()
            && !self.import_ui.items.is_empty()
    }

    /// A fresh scan, filter or long jump has predictable visible rows.
    /// Limit speculative work to one screen. Never read an inserted card's
    /// previews behind the active Catalog or a source hidden by a filter.
    fn preload_import_page(&self, target_row: usize) {
        let page = &self.import_ui;
        if !self.showing_import_grid() || page.visible.is_empty() {
            return;
        }
        let columns = self.ingest_columns();
        let viewport = page.scroll.0.borrow().base_handle.bounds().size.height;
        let on_screen = ImportUi::preload_rows(
            viewport.into(),
            self.center_size.1,
            ui::thumbnail_metrics(self.grid_size, true).2,
        );
        let positions = page.preload_positions(target_row, columns, on_screen);
        if positions.is_empty() {
            return;
        }
        let mut missing = page.visible[positions].iter().filter_map(|&index| {
            let p = &page.previews[index];
            (page.cells[index].source != IngestPreview::Video
                && !self.has_texture(p, PreviewKind::Thumbnail))
            .then_some(p)
        });
        // A warm page needs no extra queue reset before the normal grid pass.
        if let Some(first) = missing.next() {
            self.media.request_import_thumbnails(
                std::iter::once(first).chain(missing),
                std::iter::empty(),
                true,
            );
        }
    }
    /// Visible cells with an image source, a resident image, and a finished
    /// thumbnail. Count textures, since a completed decode can still be
    /// waiting for its display copy and an offscreen prefetch isn't visible.
    pub(super) fn ingest_thumbnail_counts(&self) -> (usize, usize, usize) {
        let page = &self.import_ui;
        let Some((start, end)) = page.range.filter(|_| page.open && page.loupe.is_none()) else {
            return (0, 0, 0);
        };
        let mut total = 0;
        let mut ready = 0;
        let mut refined = 0;
        let columns = page.thumbnail_columns;
        for pos in start * columns..(end * columns).min(page.visible.len()) {
            let index = page.visible[pos];
            total += 1;
            let photo = &page.previews[index];
            let (mtime, size) = (preview_mtime(photo), preview_size(photo));
            let resident = |tier| self.textures.contains_key(&(photo.id, tier, mtime, size));
            let final_image = resident(0);
            refined += usize::from(final_image);
            ready += usize::from(final_image || resident(CAMERA_TIER));
        }
        (total, ready, refined)
    }
    fn ingest_grid(&self, cx: &mut gpui::Context<Self>) -> AnyElement {
        let columns = self.ingest_columns();
        let (_, image_height, row_height) = ui::thumbnail_metrics(self.grid_size, true);
        let rows = self.import_ui.visible.len().div_ceil(columns);
        if rows == 0 && !self.import_ui.scanning() && !self.import_ui.items.is_empty() {
            let message = match (self.import_ui.media, self.import_ui.new_only) {
                (ImportMedia::Photos, true) => "No new photos",
                (ImportMedia::Videos, true) => "No new videos",
                (ImportMedia::Photos, false) => "No photos on this source",
                (ImportMedia::Videos, false) => "No videos on this source",
                (ImportMedia::All, _) => "No new photos or videos",
            };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(space::SM))
                .text_color(self.muted())
                .child(message)
                .child(self.button(
                    "ingest-reset-filters",
                    "Show everything",
                    "",
                    Cmd::Ingest("show:everything".into()),
                    false,
                    cx,
                ))
                .into_any_element();
        }
        let list = uniform_list(
            "ingest-grid",
            rows,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                if grid_measurement(&range, rows, row_height, &this.import_ui.scroll) {
                    return vec![div().h(px(row_height)).w_full()];
                }
                let viewport = (range.start, range.end);
                let highlighted = this.import_ui.highlighted();
                let changed = this.import_ui.range != Some(viewport)
                    || this.import_ui.thumbnail_columns != columns;
                if changed {
                    this.import_ui.grid_fit = None;
                }
                let mut missing = Vec::new();
                // Lend the previews out, like the catalog grid: texture_photo needs
                // `&mut self` but never reads them synchronously.
                let mut previews = std::mem::take(&mut this.import_ui.previews);
                let mut prepared = this.focused_import_texture(&previews, cx);
                let rows = range
                    .map(|row| {
                        let mut line = div()
                            .h(px(row_height))
                            .w_full()
                            .flex()
                            .gap(px(space::SM))
                            .px(px(ui::BAR_INSET))
                            .pt(px(space::SM))
                            .children(prepared.take());
                        for col in 0..columns {
                            if let Some(&index) = this.import_ui.visible.get(row * columns + col) {
                                // Format once on first use, then share the tile text.
                                let photo = &mut previews[index];
                                this.use_video_if_thm_failed(index, photo, PreviewKind::Thumbnail);
                                let id = this.import_ui.cells[index].id;
                                let source = this.import_ui.cells[index].source;
                                let cell = this.import_ui.tile_labels(index);
                                let seen = cell.seen_label.is_some();
                                let selected = this.import_ui.selected.contains(&id);
                                let texture = this.texture_photo(photo, PreviewKind::Thumbnail, cx);
                                if texture.as_ref().is_none_or(|t| t.3.camera_thumbnail) {
                                    missing.push(index);
                                }
                                let mut image = div()
                                    .w_full()
                                    .h(px(image_height))
                                    .relative()
                                    .bg(this.canvas_bg())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .overflow_hidden();
                                if let Some((texture, _, _, _, _, _)) = texture {
                                    image = image.child(
                                        img(texture)
                                            .absolute()
                                            .inset_0()
                                            .size_full()
                                            .object_fit(ObjectFit::Contain),
                                    );
                                } else if source != IngestPreview::Photo {
                                    image = image.child(this.video_placeholder());
                                } else {
                                    image = image.child(icon("camera", this.icon_muted()));
                                }
                                if let Some(badge) = cell.badge {
                                    image = image.child(
                                        div()
                                            .absolute()
                                            .bottom(px(3.))
                                            .right(px(4.))
                                            .px(px(space::XS))
                                            .bg(this.scrim())
                                            .text_color(this.scrim_text())
                                            .text_size(ui::font(ui::text::MICRO))
                                            .child(badge),
                                    );
                                }
                                // Imported in this job: done and verified, so a
                                // success check at full strength. Imported before:
                                // a dated chip on a receded tile.
                                let recent = this.import_ui.recent.contains(&id);
                                let failed = this.import_ui.failed.get(&id).cloned();
                                if let Some(error) = failed.clone() {
                                    // Failed in the last job: never mistaken for a
                                    // new photo, with the reason on hover.
                                    // Photo-overlay ink: the text in the overlay
                                    // text colour (>= 4.5:1 on the plate in every
                                    // theme), only the glyph in the reject ink.
                                    let ink = this.scrim_flag(Flag::Reject);
                                    image = image.child(
                                        div()
                                            .id(("ingest-failed", index))
                                            .absolute()
                                            .top(px(3.))
                                            .left(px(4.))
                                            .flex()
                                            .items_center()
                                            .gap(px(2.))
                                            .px(px(space::XS))
                                            .bg(this.scrim())
                                            .text_color(this.scrim_text())
                                            .text_size(ui::font(ui::text::MICRO))
                                            .child(icon("warning", ink).size(px(12.)))
                                            .child("Failed")
                                            .tooltip(this.shared_tip(error, false)),
                                    );
                                } else if recent {
                                    image = image.child(
                                        div()
                                            .absolute()
                                            .top(px(3.))
                                            .left(px(4.))
                                            .flex()
                                            .items_center()
                                            .gap(px(2.))
                                            .px(px(space::XS))
                                            .bg(this.scrim())
                                            .text_color(this.scrim_text())
                                            .text_size(ui::font(ui::text::MICRO))
                                            // The pick ink is the overlay's own
                                            // "good" colour, legible on the plate
                                            // in light themes too.
                                            .child(
                                                icon("check", this.scrim_flag(Flag::Pick))
                                                    .size(px(12.)),
                                            )
                                            .child("Verified"),
                                    );
                                } else if let Some(seen) = this
                                    .import_ui
                                    .deep
                                    .badge(id)
                                    .map(SharedString::from)
                                    .or_else(|| cell.seen_label.clone())
                                {
                                    image = image.child(
                                        div()
                                            .absolute()
                                            .top(px(3.))
                                            .left(px(4.))
                                            .px(px(space::XS))
                                            .bg(this.scrim())
                                            .text_color(this.scrim_text())
                                            .text_size(ui::font(ui::text::MICRO))
                                            .child(seen),
                                    );
                                }
                                let current = this.import_ui.focused == Some(id);
                                let position = row * columns + col;
                                let in_range = highlighted.contains(&position);
                                line = line.child(
                                    div()
                                        .id(("ingest-item", index))
                                        .relative()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .overflow_hidden()
                                        .border_1()
                                        // Keep the check separate from the selection.
                                        // The focused end has a second, thicker outline.
                                        .border_color(if failed.is_some() {
                                            this.c("error", "#d46a6a")
                                        } else if in_range {
                                            this.accent()
                                        } else {
                                            this.border()
                                        })
                                        .when(in_range, |s| s.bg(this.selected_bg()))
                                        .when(seen && !recent && !in_range, |s| s.opacity(0.45))
                                        .cursor_pointer()
                                        .tooltip(this.shared_tip(cell.tip, true))
                                        .child(image.when(!selected && !seen, |s| s.opacity(0.6)))
                                        .child(
                                            div()
                                                .px(px(space::SM))
                                                .py(px(space::XS))
                                                .flex()
                                                .gap(px(space::XS))
                                                .text_color(if selected {
                                                    this.text()
                                                } else {
                                                    this.muted()
                                                })
                                                .child(
                                                    icon(
                                                        if selected {
                                                            "selected"
                                                        } else {
                                                            "select"
                                                        },
                                                        if selected {
                                                            this.text()
                                                        } else {
                                                            this.icon_muted()
                                                        },
                                                    )
                                                    .id(("ingest-checkbox", index))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(
                                                        move |this, event: &ClickEvent, _, cx| {
                                                            this.import_ui.active_field = None;
                                                            this.import_ui.click_checkbox(
                                                                position,
                                                                event.modifiers().shift,
                                                            );
                                                            this.wake_ingest_plan();
                                                            cx.stop_propagation();
                                                            cx.notify();
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    div()
                                                        .min_w(px(0.))
                                                        .text_ellipsis()
                                                        .whitespace_normal()
                                                        .line_clamp(1)
                                                        .overflow_hidden()
                                                        .child(cell.name),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .px(px(space::SM))
                                                .text_size(ui::font(ui::text::LABEL))
                                                .text_color(this.muted())
                                                .child(cell.detail),
                                        )
                                        .when(current, |s| {
                                            s.child(
                                                div()
                                                    .absolute()
                                                    .inset_0()
                                                    .border_2()
                                                    .border_color(this.accent()),
                                            )
                                        })
                                        .on_click(cx.listener(
                                            move |this, event: &ClickEvent, _, cx| {
                                                this.import_ui.active_field = None;
                                                let m = event.modifiers();
                                                this.import_ui.select_position(
                                                    position,
                                                    if m.shift {
                                                        GridPick::Range
                                                    } else if m.control || m.platform {
                                                        GridPick::Toggle
                                                    } else {
                                                        GridPick::Focus
                                                    },
                                                );
                                                if event.click_count() == 2 && !m.modified() {
                                                    this.ingest_loupe_action("open");
                                                }
                                                this.wake_ingest_plan();
                                                cx.notify();
                                            },
                                        )),
                                );
                            } else {
                                line = line.child(div().flex_1());
                            }
                        }
                        line
                    })
                    .collect();
                if changed || !missing.is_empty() {
                    // Read ahead by at most two rows, only in the direction of
                    // travel. A viewport change drops unstarted grid work while
                    // active decodes and writes for the same source can finish.
                    let up = this.import_ui.range.is_some_and(|old| viewport.0 < old.0);
                    let ahead = (0..if changed { columns * 2 } else { 0 }).filter_map(|offset| {
                        let position = if up {
                            (viewport.0 * columns).checked_sub(offset + 1)?
                        } else {
                            viewport.1 * columns + offset
                        };
                        let index = *this.import_ui.visible.get(position)?;
                        let photo = &previews[index];
                        // Decode movie frames only when visible. THM files
                        // are ordinary small JPEGs and safe to read ahead.
                        (this.import_ui.cells[index].source != IngestPreview::Video
                            && !this.has_texture(photo, PreviewKind::Thumbnail))
                        .then_some(photo)
                    });
                    if this.media.request_import_thumbnails(
                        missing.iter().map(|&index| &previews[index]),
                        ahead,
                        changed,
                    ) {
                        this.import_ui.range = Some(viewport);
                        this.import_ui.thumbnail_columns = columns;
                    } else {
                        this.texture_retry = true;
                    }
                }
                this.import_ui.previews = previews;
                rows
            }),
        )
        .track_scroll(self.import_ui.scroll.clone())
        .size_full()
        .into_any_element();
        let grid = self.scrollable_list("ingest-scrollbar", &self.import_ui.scroll, list, cx);
        self.thumbnail_grid(grid, cx)
    }
    fn ingest_panel_handle(&self, panel: ImportPanel, cx: &gpui::Context<Self>) -> AnyElement {
        let hover = self.hover_bg();
        div()
            .id(if panel == ImportPanel::Timeline {
                "ingest-timeline-resize"
            } else {
                "ingest-destination-resize"
            })
            .w(px(IMPORT_RESIZE_HANDLE))
            .h_full()
            .flex_shrink_0()
            .cursor(CursorStyle::ResizeLeftRight)
            .hover(move |s| s.bg(hover))
            .tooltip(self.tip("Drag to resize; double-click to reset", ""))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let layout = this.ingest_layout();
                    let width = if panel == ImportPanel::Timeline {
                        layout.timeline
                    } else {
                        layout.destination
                    };
                    let preferred = if panel == ImportPanel::Timeline {
                        this.import_ui.timeline_width
                    } else {
                        this.import_ui.destination_width
                    };
                    this.import_ui.resizing =
                        Some((panel, f32::from(event.position.x), width, preferred));
                    this.import_ui.resize_moved = false;
                    this.import_ui.suppress_resize_click = false;
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if this.import_ui.suppress_resize_click {
                    this.import_ui.suppress_resize_click = false;
                    return;
                }
                if event.click_count() == 2 {
                    if panel == ImportPanel::Timeline {
                        this.import_ui.timeline_width = ui::INGEST_TIMELINE_WIDTH;
                    } else {
                        this.import_ui.destination_width = ui::INGEST_DESTINATION_WIDTH;
                    }
                    cx.notify();
                }
            }))
            .on_mouse_move(
                cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                    this.move_ingest_resize(event, cx)
                }),
            )
            .into_any_element()
    }
    /// Where the first planned video goes, when videos have a folder of
    /// their own: relative to the library when inside it, else in full.
    fn ingest_video_example(&self) -> Option<String> {
        let plan = self.import_ui.plan.as_ref()?;
        let path = plan.plan.video_example.as_ref()?;
        let root = std::path::Path::new(self.import_ui.fields[0].trim());
        Some(
            path.strip_prefix(root)
                .map(|r| format!("…/{}", r.display()))
                .unwrap_or_else(|_| path.display().to_string()),
        )
    }
    fn ingest_menu_options(&self, menu: IngestMenu) -> Vec<MenuOption> {
        match menu {
            IngestMenu::Selection => SELECTIONS
                .iter()
                .map(|(value, label)| MenuOption {
                    label: label.to_string(),
                    detail: String::new(),
                    action: format!("selection:{value}"),
                    active: self.import_ui.options.selection == *value,
                })
                .collect(),
            IngestMenu::Gap => [15u32, 30, 60, 120]
                .into_iter()
                .map(|minutes| MenuOption {
                    label: format!("Split sessions after {minutes} min"),
                    detail: "Photos closer together than this stay in one session".into(),
                    action: format!("gap:{minutes}"),
                    active: self.settings.ingest_time_group_minutes == minutes,
                })
                .collect(),
        }
    }
    fn ingest_heading(&self, label: &str, first: bool) -> Div {
        self.section_header(label.to_owned())
            .flex_shrink_0()
            .px(px(space::SM))
            .when(!first, |s| {
                s.mt(px(space::SM))
                    .pt(px(space::LG))
                    .border_t_1()
                    .border_color(self.border())
            })
    }
    fn ingest_label(&self, label: &str) -> Div {
        div()
            .text_size(ui::font(ui::text::LABEL))
            .text_color(self.muted())
            .child(label.to_owned())
    }
    fn ingest_hint(&self, hint: &str) -> Div {
        div()
            .text_size(ui::font(ui::text::LABEL))
            .line_height(px(ui::scaled(14.)))
            .text_color(self.muted())
            .child(hint.to_owned())
    }
    fn ingest_field(&self, n: usize, label: &str, cx: &gpui::Context<Self>) -> Div {
        let active = self.import_ui.active_field == Some(n);
        let text = &self.import_ui.fields[n];
        let hit = (n == 3).then(text_input::FieldHit::default);
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .min_w(px(0.))
            .px(px(space::SM))
            .gap(px(space::XS))
            .child(self.ingest_label(label))
            .child(
                div()
                    .id(("ingest-field", n))
                    .h(px(ui::scaled(ui::FIELD_HEIGHT)))
                    .flex_shrink_0()
                    .min_w(px(0.))
                    .p(px(ui::FIELD_INSET))
                    .border_1()
                    .border_color(if active {
                        self.accent()
                    } else {
                        self.control_border()
                    })
                    .bg(self.bg())
                    .overflow_hidden()
                    .cursor(CursorStyle::IBeam)
                    .child(self.input_text(
                        &if (n == 0 || n == 4) && !active {
                            // Paths keep their root and last folders: "/home/…/Pictures/Library".
                            text.split(';')
                                .map(|p| copy::middle_path(p.trim(), self.ingest_field_chars()))
                                .collect::<Vec<_>>()
                                .join("; ")
                        } else {
                            text.clone()
                        },
                        match n {
                            3 => "e.g. Iceland-2026",
                            4 => "None",
                            _ => "",
                        },
                        active,
                        hit.clone(),
                    ))
                    .tooltip(self.tip(text, ""))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.import_ui.menu = None;
                        this.import_ui.active_field = Some(n);
                        let text = &this.import_ui.fields[n];
                        if let Some(hit) = &hit {
                            this.text_edit.click(text, hit, event);
                        } else if event.click_count() >= 2 {
                            this.text_edit.select_all(text);
                        } else {
                            this.text_edit.focus(text);
                        }
                        cx.notify();
                    })),
            )
    }
    fn ingest_link(
        &self,
        id: impl Into<ElementId>,
        label: &str,
        cx: &gpui::Context<Self>,
        on_click: impl Fn(&mut Self, &mut gpui::Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let hover = self.text();
        div()
            .id(id)
            .flex_shrink_0()
            .cursor_pointer()
            .text_size(ui::font(ui::text::LABEL))
            .text_color(self.muted())
            .hover(move |s| s.text_color(hover))
            .child(label.to_owned())
            .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
    }
    /// Field-styled trigger whose menu drops below it, floating above the panel.
    fn ingest_dropdown(
        &self,
        menu: IngestMenu,
        label: &str,
        value: &str,
        width: f32,
        cx: &gpui::Context<Self>,
    ) -> Div {
        let open = self.import_ui.menu == Some(menu);
        let hover = self.hover_bg();
        let id = match menu {
            IngestMenu::Selection => "ingest-selection",
            IngestMenu::Gap => "ingest-gap",
        };
        let trigger = div()
            .id(id)
            .h(px(ui::scaled(ui::FIELD_HEIGHT)))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(space::SM))
            .px(px(ui::FIELD_INSET))
            .border_1()
            .border_color(if open { self.accent() } else { self.border() })
            .bg(self.bg())
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(
                div()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(value.to_owned()),
            )
            .child(icon("down", self.icon_muted()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let dismissed = this
                        .import_ui
                        .menu_dismissed
                        .take()
                        .is_some_and(|(m, at)| m == menu && at == event.position);
                    if dismissed || this.import_ui.menu == Some(menu) {
                        this.import_ui.menu = None;
                    } else {
                        this.import_ui.menu = Some(menu);
                        this.import_ui.active_field = None;
                        this.import_ui.menu_index = this
                            .ingest_menu_options(menu)
                            .iter()
                            .position(|o| o.active)
                            .unwrap_or(0);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        let mut column = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .min_w(px(0.))
            .px(px(space::SM))
            .gap(px(space::XS))
            .when(!label.is_empty(), |s| s.child(self.ingest_label(label)))
            .child(trigger);
        if open {
            // The shared menu surface and its one shadow (R5-design-05).
            let mut list = self
                .menu_surface()
                .id("ingest-menu")
                .w(px(width))
                .max_h(px(360.))
                .overflow_y_scroll()
                .mt(px(space::XS))
                .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if this.import_ui.menu == Some(menu) {
                        this.import_ui.menu = None;
                        this.import_ui.menu_dismissed = Some((menu, event.position));
                        cx.notify();
                    }
                }));
            let selected_bg = self.selected_bg();
            for (index, option) in self.ingest_menu_options(menu).into_iter().enumerate() {
                let action = option.action.clone();
                let highlighted = self.import_ui.menu_index == index;
                list = list.child(
                    div()
                        .id(("ingest-menu-option", index))
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .px(px(space::SM))
                        .py(px(space::XS + 1.))
                        .min_h(px(ui::CONTROL_HEIGHT))
                        .cursor_pointer()
                        .when(highlighted, |s| s.bg(selected_bg))
                        .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                            if this.import_ui.menu_index != index {
                                this.import_ui.menu_index = index;
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .w(px(16.))
                                .flex_shrink_0()
                                .when(option.active, |s| s.child(icon("check", self.accent()))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .child(option.label)
                                .when(!option.detail.is_empty(), |s| {
                                    s.child(
                                        div()
                                            .text_size(ui::font(ui::text::LABEL))
                                            .text_color(self.muted())
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(option.detail),
                                    )
                                }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ingest_action(&action, cx);
                        })),
                );
            }
            column = column.child(
                div().relative().w_full().h(px(0.)).child(
                    deferred(
                        anchored()
                            .anchor(Corner::TopLeft)
                            .snap_to_window_with_margin(px(space::SM))
                            .child(list),
                    )
                    .with_priority(1),
                ),
            );
        }
        column
    }
    fn ingest_choice_row(
        &self,
        label: &str,
        id: &str,
        options: impl IntoIterator<Item = (String, Cmd, bool)>,
        cx: &gpui::Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(space::SM))
            .px(px(space::SM))
            .child(self.ingest_label(label))
            .child(self.choices(id, options, cx))
    }
    /// Characters a path field shows before it is shortened in the middle.
    fn ingest_field_chars(&self) -> usize {
        let layout = self.ingest_layout();
        let width = if layout.destination == 0. {
            self.center_size.0
        } else {
            layout.destination
        };
        ((width - 2. * (ui::BAR_INSET + space::SM + ui::FIELD_INSET)) / 7.4).max(16.) as usize
    }
    /// Display name of the volume holding `root`: a mounted drive's name,
    /// else "this disk" (never the folder's own name, which reads as a disk
    /// called "Library").
    fn volume_name(&self, root: &std::path::Path) -> String {
        self.drives
            .iter()
            .filter(|drive| root.starts_with(&drive.path))
            .max_by_key(|drive| drive.path.as_os_str().len())
            .map(|drive| drive.name.clone())
            .unwrap_or_else(|| "this disk".into())
    }
    /// One destination (library or backup): its path, what this import needs
    /// there and the space left, with a bar for this import's share.
    fn ingest_space_row(
        &self,
        index: usize,
        capacity: &ingest::SpaceProjection,
        labeled: bool,
        cx: &gpui::Context<Self>,
    ) -> Div {
        let error = self.c("error", "#d46a6a");
        let volume = self.volume_name(&capacity.root);
        // A video folder on the library's disk shares its free space above.
        let with_library = capacity.videos
            && self.import_ui.plan.as_ref().is_some_and(|plan| {
                plan.space
                    .first()
                    .is_some_and(|library| library.filesystem == capacity.filesystem)
            });
        let text = if with_library && capacity.sufficient {
            format!(
                "Videos need {} · same disk as the library",
                copy::fmt_bytes(capacity.required)
            )
        } else if capacity.sufficient {
            format!(
                "Needs {} · {} free on {volume} ({} after)",
                copy::fmt_bytes(capacity.filesystem_required),
                copy::fmt_bytes(capacity.available),
                copy::fmt_bytes(capacity.remaining)
            )
        } else {
            format!(
                "Not enough space on {volume}: needs {}, {} free",
                copy::fmt_bytes(capacity.filesystem_required),
                copy::fmt_bytes(capacity.available)
            )
        };
        let share = (capacity.filesystem_required as f64 / capacity.available.max(1) as f64)
            .clamp(0.01, 1.) as f32;
        let path = capacity.root.to_string_lossy();
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .px(px(space::SM))
            .gap(px(space::XS))
            // The library's path is already in its field above: name each
            // destination only once backups make the rows ambiguous.
            .when(labeled, |s| {
                s.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .child(
                            div()
                                .id(("ingest-space-path", index))
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(ui::font(ui::text::LABEL))
                                .child(format!(
                                    "{} · {}",
                                    if capacity.videos {
                                        "Videos"
                                    } else if index == 0 {
                                        "Library"
                                    } else {
                                        "Backup"
                                    },
                                    copy::middle_path(
                                        &path,
                                        self.ingest_field_chars().saturating_sub(10)
                                    )
                                ))
                                .tooltip(self.tip(&path, "")),
                        )
                        .when(index > 0 && !capacity.videos, |s| {
                            s.child(
                                self.compact_button(
                                    ("ingest-backup-remove", index),
                                    "",
                                    "close",
                                    Cmd::Ingest(format!("backup_remove:{}", index - 1)),
                                    false,
                                    cx,
                                )
                                .tooltip(self.tip("Remove this backup destination", "")),
                            )
                        }),
                )
            })
            .child(
                div()
                    .text_size(ui::font(ui::text::LABEL))
                    .text_color(if capacity.sufficient {
                        self.muted()
                    } else {
                        error
                    })
                    .child(text),
            )
            .child(
                // A neutral track with this import's share of the free space.
                div().h(px(3.)).w_full().bg(self.border()).child(
                    div()
                        .h_full()
                        .w(relative(share))
                        .bg(if capacity.sufficient {
                            self.accent()
                        } else {
                            error
                        }),
                ),
            )
    }
    fn ingest_destination(&self, width: f32, cx: &gpui::Context<Self>) -> AnyElement {
        let inner = (width - 2. * (ui::BAR_INSET + space::SM)).max(160.);
        let options = &self.import_ui.options;
        // The per-shoot field first: everything else rarely changes.
        let mut job = self.ingest_field(3, "Job code", cx);
        if !self.settings.ingest_job_codes.is_empty() {
            let mut recent = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(space::XS))
                .child(self.ingest_hint("Recent"));
            for (index, code) in self.settings.ingest_job_codes.iter().take(5).enumerate() {
                let action = format!("job:{code}");
                recent = recent.child(
                    self.button(
                        ("ingest-job", index),
                        code,
                        "",
                        Cmd::Ingest(action),
                        false,
                        cx,
                    )
                    .h(px(ui::COMPACT_CONTROL_HEIGHT))
                    .border_color(self.border()),
                );
            }
            job = job.child(recent);
        } else {
            job = job.child(self.ingest_hint("For {job} and {_job} · J jumps here"));
        }
        let mut panel = div()
            .id("ingest-destination")
            .w(px(width))
            .min_w(px(0.))
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .overflow_y_scroll()
            .p(px(ui::BAR_INSET))
            .pb(px(space::XL))
            .flex()
            .flex_col()
            .gap(px(space::MD))
            .child(self.ingest_heading("Job", true))
            .child(job)
            .child(self.ingest_heading("Destination", false))
            .child(
                self.ingest_field(0, "Library folder", cx)
                    .child(self.ingest_link(
                        "ingest-pick-library",
                        "Choose folder…",
                        cx,
                        |this, cx| this.ingest_picker(0, cx),
                    )),
            )
            .child(
                self.ingest_field(4, "Backup copies (optional)", cx)
                    .child(
                        self.ingest_hint("Each backup is read back and checked like the library."),
                    )
                    .child(self.ingest_link(
                        "ingest-pick-backup",
                        "+ Add backup folder…",
                        cx,
                        |this, cx| this.ingest_picker(4, cx),
                    )),
            );
        if let Some(plan) = &self.import_ui.plan {
            let labeled = plan.space.len() > 1;
            for (index, capacity) in plan.space.iter().enumerate() {
                panel = panel.child(self.ingest_space_row(index, capacity, labeled, cx));
            }
        }
        panel = panel.child(
            self.button(
                "ingest-preferences",
                "Naming & destinations…",
                "",
                Cmd::RevealPreference("ingest_file_template"),
                false,
                cx,
            )
            .border_color(self.border()),
        );
        let example = self.import_ui.plan.as_ref().map_or_else(
            || "Shown once the import is planned".into(),
            |plan| {
                plan.plan.example.as_ref().map_or_else(
                    || "Select a photo to preview its name".into(),
                    // Relative to the library root: the folder/file pattern is what matters.
                    |p| {
                        let root = std::path::Path::new(&self.import_ui.fields[0]);
                        p.strip_prefix(root)
                            .map(|r| format!("…/{}", r.display()))
                            .unwrap_or_else(|_| p.display().to_string())
                    },
                )
            },
        );
        panel = panel.child(
            div()
                .id("ingest-example")
                .flex()
                .flex_col()
                .flex_shrink_0()
                .mx(px(space::SM))
                .p(px(space::SM))
                .gap(px(space::XS))
                .bg(self.c("elevated_surface.background", "#1b1b1b"))
                .child(self.ingest_label("Example"))
                .child(
                    div()
                        .min_w(px(0.))
                        .text_size(ui::font(ui::text::LABEL))
                        .whitespace_normal()
                        .child(example.clone()),
                )
                .when_some(self.ingest_video_example(), |s, videos| {
                    s.child(
                        div()
                            .id("ingest-video-example")
                            .min_w(px(0.))
                            .text_size(ui::font(ui::text::LABEL))
                            .whitespace_normal()
                            .child(format!("Videos: {videos}")),
                    )
                })
                .tooltip(self.tip(&example, "")),
        );
        if import_preferences::uses_daily_number(
            &self.import_ui.fields[1],
            &self.import_ui.fields[2],
        ) {
            let restart = options.restart_day_sequence;
            // An automation plan can supply a temporary template that isn't
            // present in the Preferences draft. Reveal the template in that case.
            let key = if import_preferences::uses_daily_number(
                &self.settings.ingest_folder_template,
                &self.settings.ingest_file_template,
            ) {
                "ingest_restart_day_sequence"
            } else {
                "ingest_file_template"
            };
            panel = panel.child(
                self.compact_button(
                    "ingest-day-sequence",
                    if restart {
                        "Daily numbering · Start at 1…"
                    } else {
                        "Daily numbering · Continue…"
                    },
                    "",
                    Cmd::RevealPreference(key),
                    false,
                    cx,
                )
                .text_size(ui::font(ui::text::LABEL))
                .text_color(self.muted()),
            );
        }
        let selection = SELECTIONS
            .iter()
            .find(|(value, _)| *value == options.selection)
            .map_or(options.selection.as_str(), |(_, label)| label);
        panel = panel
            .child(self.ingest_heading("Options", false))
            .child(self.ingest_dropdown(IngestMenu::Selection, "Import", selection, inner, cx));
        if options.selection == "rated" {
            let mut stars = div().flex().flex_shrink_0();
            for rating in 1..=5u8 {
                stars = stars.child(self.star(
                    ("ingest-rating", rating as usize),
                    rating <= options.min_rating,
                    Cmd::Ingest(format!("rating:{rating}")),
                    cx,
                ));
            }
            panel = panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .px(px(space::SM))
                    .child(self.ingest_label("Minimum rating"))
                    .child(stars),
            );
        }
        panel = panel
            .child(self.ingest_choice_row(
                "Videos",
                "ingest-videos",
                [
                    (
                        "Include".into(),
                        Cmd::Ingest("videos:include".into()),
                        options.include_videos,
                    ),
                    (
                        "Skip".into(),
                        Cmd::Ingest("videos:skip".into()),
                        !options.include_videos,
                    ),
                ],
                cx,
            ))
            .child(self.ingest_choice_row(
                "Name already taken",
                "ingest-collision",
                [
                    (
                        "Add suffix".into(),
                        Cmd::Ingest("collision:suffix".into()),
                        options.collision == "suffix",
                    ),
                    (
                        "Skip".into(),
                        Cmd::Ingest("collision:skip".into()),
                        options.collision == "skip",
                    ),
                ],
                cx,
            ))
            .child(self.ingest_heading("More", false));
        let mut more = div()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .gap(px(space::XS))
            .px(px(space::SM));
        for (action, label, tip) in [
            (
                "cull",
                "Cull in place first",
                "Pick and rate photos in place before importing your picks or rated photos",
            ),
            ("eject", "Eject card", "Safely eject the source volume"),
        ] {
            if (action == "eject" && !self.removable_root(&self.import_ui.source))
                || (matches!(action, "eject" | "cull")
                    && !self.import_ui.additional_sources().is_empty())
            {
                continue;
            }
            more = more.child(
                self.button(
                    SharedString::from(format!("ingest-{action}")),
                    label,
                    "",
                    Cmd::Ingest(action.into()),
                    false,
                    cx,
                )
                .border_color(self.border())
                .tooltip(self.tip(tip, "")),
            );
        }
        panel = panel.child(more);
        // Mark as imported records photos without copying them: it asks first,
        // with the count and what it means for the next scan of this card.
        let count = copy::media_phrase(self.import_ui.photos, self.import_ui.videos);
        let marking = self.import_ui.confirming(IngestConfirm::Mark);
        let mut mark = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(space::XS))
            .px(px(space::SM));
        if marking {
            mark = mark
                .child(div().text_size(ui::font(ui::text::LABEL)).whitespace_normal().child(format!(
                    "Mark {count} as already imported? Nothing is copied. These items appear dimmed and unchecked on the next scan."
                )))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(space::XS))
                        .child(self.confirm_button(
                            self.action_button(
                                "ingest-mark-keep",
                                "Cancel",
                                Cmd::Ingest("mark:keep".into()),
                                ButtonKind::Secondary,
                                false,
                                cx,
                            ),
                            true,
                        ))
                        .child(self.confirm_button(
                            self.action_button(
                                "ingest-mark-confirm",
                                &format!("Mark {count} as imported"),
                                Cmd::Ingest("mark".into()),
                                ButtonKind::DestructiveQuiet,
                                false,
                                cx,
                            ),
                            false,
                        )),
                );
        } else {
            mark = mark.child(
                self.ingest_link(
                    "ingest-mark",
                    "Mark selected as imported…",
                    cx,
                    |this, cx| this.ingest_action("mark", cx),
                )
                .tooltip(self.tip("Record checked items as imported without copying them", "")),
            );
        }
        panel.child(mark).into_any_element()
    }
    fn ingest_selection_controls(&self, cx: &gpui::Context<Self>) -> AnyElement {
        let page = &self.import_ui;
        let all = page.media.count(page.items.len(), page.video_count);
        let new = page.media.count(page.new_count, page.new_videos);
        // Keep each set of related controls together when the toolbar wraps.
        let group = || {
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(space::XS))
        };
        let status = group()
            .child(
                self.segment(
                    "ingest-show-all",
                    &format!("All {}", copy::count(all)),
                    Cmd::Ingest("show:all".into()),
                    !page.new_only,
                    cx,
                )
                .tooltip(self.tip("Show new and previously imported items", "")),
            )
            .child(
                self.segment(
                    "ingest-new",
                    &format!("New {}", copy::count(new)),
                    Cmd::Ingest("show:new".into()),
                    page.new_only,
                    cx,
                )
                .tooltip(self.tip("Show and import only items new to the library", "")),
            );
        let media = group().children(
            [
                (
                    "all",
                    "All media",
                    ImportMedia::All,
                    "Show photos and videos",
                ),
                (
                    "photos",
                    "Photos",
                    ImportMedia::Photos,
                    "Show and import only photos, including paired files",
                ),
                (
                    "videos",
                    "Videos",
                    ImportMedia::Videos,
                    "Show and import only videos",
                ),
            ]
            .into_iter()
            .map(|(action, label, filter, tip)| {
                self.segment(
                    SharedString::from(format!("ingest-media-{action}")),
                    label,
                    Cmd::Ingest(format!("media:{action}")),
                    page.media == filter,
                    cx,
                )
                .tooltip(self.tip(tip, ""))
            }),
        );
        let checks = group()
            .child(
                self.button(
                    "ingest-all",
                    "Check All",
                    "",
                    Cmd::Ingest("all".into()),
                    false,
                    cx,
                )
                .tooltip(self.tip("Check every visible item and keep hidden checks", "⌘A")),
            )
            .child(
                self.button(
                    "ingest-none",
                    "Uncheck All",
                    "",
                    Cmd::Ingest("none".into()),
                    false,
                    cx,
                )
                .tooltip(self.tip("Uncheck every visible item and keep hidden checks", "")),
            );
        div()
            .flex()
            .flex_wrap()
            .min_w(px(0.))
            .items_center()
            .gap(px(space::SM))
            .child(status)
            .when(self.center_size.0 >= ui::scaled(650.), |row| {
                row.child(self.control_divider())
            })
            .child(media)
            .when(self.center_size.0 >= ui::scaled(650.), |row| {
                row.child(self.control_divider())
            })
            .child(checks)
            .into_any_element()
    }
    pub(super) fn ingest_view(&mut self, cx: &mut gpui::Context<Self>) -> AnyElement {
        if self.import_ui.deep.viewing {
            return self.deep_check_view(cx);
        }
        if self.import_ui.loupe.is_some()
            && let Some(position) = self.import_ui.focused_position()
        {
            return self.ingest_loupe(position, cx);
        }
        if self.import_ui.show_history {
            let history = self.import_ui.history.clone();
            let loaded = history["jobs"].is_array();
            let jobs_len = history["jobs"].as_array().map_or(0, Vec::len);
            let empty = (jobs_len == 0).then(|| {
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(space::MD))
                    .text_center()
                    .child(
                        div()
                            .text_size(ui::font(ui::text::DISPLAY))
                            .font_weight(FontWeight::MEDIUM)
                            .child(if loaded {
                                "No imports yet"
                            } else {
                                "Loading history…"
                            }),
                    )
                    .when(loaded, |s| {
                        s.child(div().text_color(self.muted()).child(
                            "Imports you run from a card or folder appear here with their verification result.",
                        ))
                        .child(
                            self.button(
                                "ingest-history-import",
                                copy::IMPORT_FROM_FOLDER,
                                "folder",
                                Cmd::ImportFolder,
                                false,
                                cx,
                            )
                            .border_1()
                            .border_color(self.c("border.variant", "#333333")),
                        )
                    })
            });
            if let Some(empty) = empty {
                return div()
                    .flex_1()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .p(px(ui::PANEL_INSET))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child("Import History")
                            .child(self.button(
                                "ingest-history-close",
                                "Close",
                                "close",
                                Cmd::Ingest("close".into()),
                                false,
                                cx,
                            )),
                    )
                    .child(empty)
                    .into_any_element();
            }
            return div()
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .overflow_hidden()
                .flex()
                .flex_col()
                .p(px(ui::PANEL_INSET))
                .gap(px(space::MD))
                .child(
                    // Title and Close on one row, centred, as in the Import header.
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child("Import History")
                        .child(self.button(
                            "ingest-history-close",
                            "Close",
                            "close",
                            Cmd::Ingest("close".into()),
                            false,
                            cx,
                        )),
                )
                .child(
                    gpui::list(
                        self.import_ui.history_scroll.clone(),
                        cx.processor(move |this, index, _, cx| {
                            this.ingest_history_row(index, &history["jobs"][index], cx)
                        }),
                    )
                    .w_full()
                    .flex_1()
                    .min_h(px(0.)),
                )
                .into_any_element();
        }
        // No source chosen yet: the tab offers the cards, drives and folders.
        if self.import_ui.scan.is_none()
            && !self.import_ui.scanning()
            && self.import_ui.items.is_empty()
            && self.import_ui.progress.phase == Phase::Idle
        {
            return self.import_sources(cx);
        }
        let layout = self.ingest_layout();
        let narrow = layout.destination == 0.;
        let focus_timeline = layout.timeline == 0. && self.import_ui.panel == ImportPanel::Timeline;
        let focus_destination = narrow && self.import_ui.panel == ImportPanel::Destination;
        let timeline = uniform_list(
            "ingest-timeline",
            self.import_ui.timeline_rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|index| this.ingest_timeline_row(index, cx))
                    .collect()
            }),
        )
        .track_scroll(self.import_ui.timeline_scroll.clone())
        .size_full()
        .flex_1()
        .min_h(px(0.));
        let timeline = self.scrollable_list(
            "ingest-timeline-scrollbar",
            &self.import_ui.timeline_scroll,
            timeline.into_any_element(),
            cx,
        );
        let label = self.import_ui.plan.as_ref().map_or_else(
            || {
                copy::import_label(
                    self.import_ui.photos,
                    self.import_ui.videos,
                    self.import_ui.bytes,
                )
            },
            |s| copy::import_label(s.plan.photos, s.plan.videos, s.plan.bytes),
        );
        let destination = self.ingest_destination(
            if focus_destination {
                self.center_size.0.max(0.)
            } else {
                layout.destination
            },
            cx,
        );
        let additional = self.import_ui.additional_sources();
        let title = if additional.is_empty() {
            self.import_ui
                .source
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        } else {
            plural(1 + additional.len(), "folder", "folders")
        };
        let short = self.center_size.1 < 360.;
        let split_controls = self.center_size.0 < ui::scaled(1240.) || short;
        let source_label = format!(
            "Import from {title}{}",
            if self.import_ui.scanning() {
                " · scanning…"
            } else {
                ""
            }
        );
        let timeline_panel = div()
            .w(px(if focus_timeline {
                self.center_size.0.max(0.)
            } else {
                layout.timeline
            }))
            .h_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .border_r_1()
            .border_color(self.border())
            .child(
                div()
                    .h(px(TOOLBAR_HEIGHT))
                    .flex_shrink_0()
                    .p(px(ui::BAR_INSET))
                    .border_b_1()
                    .border_color(self.border())
                    .child(
                        self.ingest_dropdown(
                            IngestMenu::Gap,
                            "",
                            &format!("Gap · {} min", self.settings.ingest_time_group_minutes),
                            220.,
                            cx,
                        )
                        .px(px(0.)),
                    ),
            )
            .child(timeline);
        let mut body = div()
            .flex()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden();
        if focus_timeline {
            body = body.child(timeline_panel);
        } else if focus_destination {
            body = body.child(destination);
        } else {
            if layout.timeline > 0. {
                body = body
                    .child(timeline_panel)
                    .child(self.ingest_panel_handle(ImportPanel::Timeline, cx));
            }
            body = body.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .h_full()
                    .overflow_hidden()
                    .child(self.ingest_grid(cx)),
            );
            if layout.destination > 0. {
                body = body
                    .child(self.ingest_panel_handle(ImportPanel::Destination, cx))
                    .child(destination);
            }
        }
        let folder_button = || {
            self.button(
                "ingest-import-folder",
                copy::IMPORT_FROM_FOLDER,
                "folder",
                Cmd::ImportFolder,
                false,
                cx,
            )
            .tooltip(self.tip("Choose another folder to scan for import", "⌘I"))
        };
        let mut controls = div()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .min_w(px(0.))
            .gap(px(space::SM))
            .p(px(ui::BAR_INSET))
            .border_b_1()
            .border_color(self.border());
        if short {
            controls = controls
                .child(folder_button())
                .children(self.deep_check_button(cx));
        }
        if split_controls {
            controls = controls.child(self.ingest_selection_controls(cx));
        }
        if layout.timeline == 0. {
            let mut tabs = div()
                .flex()
                .flex_shrink_0()
                .gap(px(space::XS))
                .child(self.button(
                    "ingest-panel-photos",
                    "Grid",
                    "",
                    Cmd::Ingest("panel:photos".into()),
                    !focus_timeline && !focus_destination,
                    cx,
                ))
                .child(self.button(
                    "ingest-panel-timeline",
                    "Timeline",
                    "",
                    Cmd::Ingest("panel:timeline".into()),
                    focus_timeline,
                    cx,
                ));
            if narrow {
                tabs = tabs.child(self.button(
                    "ingest-panel-destination",
                    "Destination",
                    "",
                    Cmd::Ingest("panel:destination".into()),
                    focus_destination,
                    cx,
                ));
            }
            controls = controls.child(tabs);
        }
        let footer = self.ingest_footer(narrow, &label, cx);
        div()
            .id("ingest-root")
            .flex_1()
            .h_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .when(!short, |s| {
                s.child(
                    div()
                        .h(px(TOOLBAR_HEIGHT))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .pl(px(ui::PANEL_INSET))
                        .pr(px(ui::BAR_INSET))
                        .py(px(ui::BAR_INSET))
                        .border_b_1()
                        .border_color(self.border())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_ellipsis()
                                .whitespace_normal()
                                .line_clamp(1)
                                .id("import-source-list")
                                .child(source_label.clone())
                                .tooltip(
                                    self.tip(
                                        &std::iter::once(&self.import_ui.source)
                                            .chain(additional)
                                            .map(|path| path.display().to_string())
                                            .collect::<Vec<_>>()
                                            .join("\n"),
                                        "",
                                    ),
                                ),
                        )
                        .when(!self.import_ui.visible.is_empty(), |s| {
                            s.child(self.ingest_preview_button(cx))
                        })
                        .child(folder_button())
                        .children(self.deep_check_button(cx))
                        .when(!split_controls, |s| {
                            s.child(self.ingest_selection_controls(cx))
                        })
                        .child(
                            self.button(
                                "ingest-history-open",
                                "History",
                                "files",
                                Cmd::Ingest("history".into()),
                                false,
                                cx,
                            )
                            .tooltip(self.tip("Past imports and their verification", "")),
                        ),
                )
            })
            .when(split_controls || layout.timeline == 0., |s| {
                s.child(controls)
            })
            .child(body)
            .child(footer)
            .on_mouse_move(
                cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                    this.move_ingest_resize(event, cx)
                }),
            )
            .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, _, _| {
                if event.button == MouseButton::Left {
                    this.finish_ingest_resize();
                }
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.finish_ingest_resize()),
            )
            .into_any_element()
    }
    /// Small sets of problems keep their natural height. For a full card
    /// of failures, shape only the wrapped lines in or near the viewport.
    fn ingest_error_rows(
        &self,
        scroll: &ListState,
        count: usize,
        cx: &gpui::Context<Self>,
        line: impl Fn(&Self, usize, &gpui::Context<Self>) -> AnyElement + 'static,
    ) -> AnyElement {
        if count <= INLINE_PROBLEMS {
            return div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .flex_shrink_0()
                .children((0..count).map(|row| line(self, row, cx)))
                .into_any_element();
        }
        if scroll.item_count() != count {
            scroll.reset(count);
        }
        gpui::list(
            scroll.clone(),
            cx.processor(move |this, row, _, cx| {
                div()
                    .w_full()
                    .pb(px(2.))
                    .child(line(this, row, cx))
                    .into_any_element()
            }),
        )
        .w_full()
        .h(px(150.))
        .flex_shrink_0()
        .into_any_element()
    }

    /// One Import History job: when, from which card, how much, where to, and
    /// whether every copy verified. A click unfolds its destinations and
    /// errors with Reveal and Open manifest.
    fn ingest_history_row(&self, n: usize, job: &Value, cx: &gpui::Context<Self>) -> AnyElement {
        let id = job["id"].as_str().unwrap_or_default().to_owned();
        let open = self.import_ui.history_open.get(&id);
        let counts = &job["counts"];
        let count = |key: &str| counts[key].as_u64().unwrap_or(0) as usize;
        let started = job["started"]
            .as_i64()
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|time| time.with_timezone(&chrono::Local));
        let this_year = chrono::Local::now().format("%Y").to_string();
        let date = started.map_or_else(String::new, |time| {
            let year = time.format("%Y").to_string();
            time.format(if year == this_year {
                "%a %-d %b · %H:%M"
            } else {
                "%a %-d %b %Y · %H:%M"
            })
            .to_string()
        });
        let source = job["source"].as_str().unwrap_or_default();
        let volume = std::path::Path::new(source)
            .file_name()
            .map_or_else(|| source.to_owned(), |n| n.to_string_lossy().into_owned());
        let verification = job["verification"].as_str().unwrap_or_default();
        let live = (verification == "running" || verification == "finalizing")
            && self.import_ui.active()
            && self.import_ui.progress.job_id == id;
        let mut amount = if live {
            // The running job: how far it is, never "0 photos".
            // No noun on the total: a job mixes photos and videos.
            let p = &self.import_ui.progress;
            format!(
                "{} of {}",
                copy::count(p.completed + p.skipped + p.failed),
                copy::count(p.total)
            )
        } else if matches!(verification, "running" | "finalizing") {
            format!(
                "{} of {}",
                copy::count(count("completed")),
                copy::count(count("total"))
            )
        } else if counts.get("completed_videos").is_some() {
            let videos = count("completed_videos").min(count("completed"));
            copy::media_count(count("completed") - videos, videos)
        } else {
            // Rows written before videos were counted apart.
            let photos = count("photos") + count("videos");
            plural(photos.max(count("completed")), "photo", "photos")
        };
        if let Some(bytes) = job["bytes"].as_u64().filter(|b| *b > 0) {
            amount.push_str(&format!(" · {}", copy::fmt_bytes(bytes)));
        }
        let library = job["options"]["library_root"]
            .as_str()
            .or_else(|| counts["library_root"].as_str())
            .unwrap_or_default()
            .to_owned();
        let backups: Vec<String> = job["options"]["backup_roots"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str().map(str::to_owned))
            .collect();
        let mut destination = format!(
            "→ {}",
            std::path::Path::new(&library)
                .file_name()
                .map_or_else(|| library.clone(), |n| n.to_string_lossy().into_owned())
        );
        if !backups.is_empty() {
            destination.push_str(&format!(
                " + {}",
                plural(backups.len(), "backup", "backups")
            ));
        }
        let success = self.c("success", "#7fbf7f");
        let error = self.c("error", "#d46a6a");
        let (chip, chip_color) = match verification {
            "completed" => ("Verified".to_owned(), success),
            "failed" if count("failed") > 0 => (format!("Failed · {}", count("failed")), error),
            "failed" => ("Failed".to_owned(), error),
            "cancelled" => ("Cancelled".to_owned(), self.muted()),
            _ => ("In progress".to_owned(), self.muted()),
        };
        let skipped = count("skipped");
        let toggle = format!("history_row:{id}");
        let hover = self.hover_bg();
        let mut row = div()
            .id(("ingest-history-row", n))
            .w_full()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .min_w(px(0.))
            .border_b_1()
            .border_color(self.border())
            .child(
                div()
                    .id(("ingest-history-summary", n))
                    .flex()
                    .items_center()
                    .gap(px(space::SM))
                    .min_h(px(44.))
                    .px(px(space::SM))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(
                        icon(
                            if open.is_some() { "down" } else { "chevron" },
                            self.icon_muted(),
                        )
                        .size(px(12.)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("{date} · {volume} · {amount}")),
                            )
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(ui::font(ui::text::LABEL))
                                    .text_color(self.muted())
                                    .child(if skipped > 0 {
                                        format!(
                                            "{destination} · {} already in library",
                                            copy::count(skipped)
                                        )
                                    } else {
                                        destination
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(space::XS))
                            .px(px(space::SM))
                            .h(px(ui::COMPACT_CONTROL_HEIGHT))
                            .border_1()
                            .border_color(chip_color)
                            .text_size(ui::font(ui::text::LABEL))
                            .text_color(chip_color)
                            .when(chip == "Verified", |s| {
                                s.child(icon("check", chip_color).size(px(12.)))
                            })
                            .child(chip),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ingest_action(&toggle, cx);
                        cx.notify();
                    })),
            );
        if let Some(scroll) = open {
            let errors = job["errors"].as_array().map_or(&[][..], Vec::as_slice);
            let manifest = counts["manifest"].as_str().map(PathBuf::from);
            // Only an open row offers Retry. A later verified job from the
            // same source already retried it. Resolve paths on click.
            let retry = verification == "failed"
                && job["source"].is_string()
                && counts["failed_sources"]
                    .as_array()
                    .is_some_and(|paths| paths.iter().any(Value::is_string))
                && !self.import_ui.history["jobs"]
                    .as_array()
                    .is_some_and(|jobs| {
                        jobs.iter().take(n).any(|newer| {
                            newer["source"] == job["source"] && newer["verification"] == "completed"
                        })
                    });
            let paths = std::iter::once(("Library", library.clone()))
                .chain(backups.iter().map(|b| ("Backup", b.clone())))
                .filter(|(_, p)| !p.is_empty());
            row = row.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XS))
                    .pl(px(space::LG))
                    .pr(px(space::SM))
                    .pb(px(space::SM))
                    .text_size(ui::font(ui::text::LABEL))
                    .children(paths.map(|(label, path)| {
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(self.muted())
                            .child(format!("{label} · {}", copy::middle_path(&path, 72)))
                    }))
                    .child(
                        div()
                            .text_color(self.muted())
                            .child(format!("From {}", copy::middle_path(source, 72))),
                    )
                    .when(!errors.is_empty(), |s| {
                        s.child(
                            div()
                                .id(("ingest-history-errors", n))
                                // GPUI dispatches a list's wheel handler before
                                // its children. Exclude the outer hitbox here.
                                .when(errors.len() > INLINE_PROBLEMS, |s| s.occlude())
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .max_h(px(160.))
                                .overflow_y_scroll()
                                .p(px(space::XS))
                                .border_1()
                                .border_color(self.border())
                                .child(self.ingest_error_rows(scroll, errors.len(), cx, move |this, row, _| {
                                    let message = this.import_ui.history["jobs"][n]["errors"][row]
                                        .as_str().unwrap_or_default();
                                    div().whitespace_normal().text_color(error).child(message.to_owned()).into_any_element()
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .gap(px(space::XS))
                            .when(!library.is_empty(), |s| {
                                s.child(
                                    self.action_button(
                                        ("ingest-history-reveal", n),
                                        "Reveal",
                                        Cmd::RevealPath(PathBuf::from(&library)),
                                        ButtonKind::Secondary,
                                        false,
                                        cx,
                                    )
                                    .tooltip(self.tip("Show the library folder", "")),
                                )
                            })
                            .when_some(manifest, |s, manifest| {
                                s.child(
                                    self.action_button(
                                        ("ingest-history-manifest", n),
                                        "Show Manifest",
                                        Cmd::RevealPath(manifest),
                                        ButtonKind::Secondary,
                                        false,
                                        cx,
                                    )
                                    .tooltip(self.tip(
                                        "Show the job's manifest (exact paths and BLAKE3 digests) in the file manager",
                                        "",
                                    )),
                                )
                            })
                            .when(retry, |s| {
                                s.child(
                                    self.action_button(
                                        ("ingest-history-retry", n),
                                        "Retry Failed",
                                        Cmd::Ingest(format!("history_retry:{id}")),
                                        ButtonKind::Secondary,
                                        self.import_ui.scanning(),
                                        cx,
                                    )
                                    .tooltip(self.tip(
                                        "Scan this card again and import only the photos that failed",
                                        "",
                                    )),
                                )
                            }),
                    ),
            );
        }
        row.into_any_element()
    }
    /// Why Import cannot start yet, or None when it can.
    fn ingest_blocker(&self) -> Option<&'static str> {
        if self.import_ui.scanning() {
            Some("Wait for the scan to finish")
        } else if self.import_ui.deep.running() {
            Some("Finish or cancel Deep Check before importing")
        } else if self.import_ui.active() && self.import_ui.queued(&self.import_ui.source) {
            Some("Already queued: it starts when the current import finishes")
        } else if self.import_ui.import_len() == 0 {
            Some("Check the photos or videos to import")
        } else if self.import_ui.photos == 0 && !self.import_ui.options.include_videos {
            Some("Choose Videos → Include in Options to import videos")
        } else if !self.unsaved.is_empty() || self.awaiting > 0 || !self.outbox.is_empty() {
            Some("Wait for cull decisions to finish saving")
        } else if self.import_ui.error.is_some() {
            Some("Fix the problem shown above Import")
        } else {
            match &self.import_ui.plan {
                None => Some("Checking the destination…"),
                Some(plan) if !plan.ready => Some("The destination needs attention"),
                Some(plan) if plan.plan.groups.is_empty() => Some("Nothing to import"),
                Some(_) => None,
            }
        }
    }
    /// The one filled button in the Import view: what it copies and how much,
    /// with its own icon and the shortcut that starts it.
    fn ingest_primary(
        &self,
        label: &str,
        disabled: bool,
        cx: &gpui::Context<Self>,
    ) -> Stateful<Div> {
        let accent = self.accent();
        let on = self.text_on(accent);
        div()
            .id("ingest-start")
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(space::SM))
            .h(px(ui::CONTROL_HEIGHT + 4.))
            .px(px(space::MD))
            .bg(accent)
            .text_color(on)
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .occlude()
            .child(icon("import", on))
            .child(label.to_owned())
            // The shortcut in full ink (a faded hint fell under 4.5:1 on the
            // dark accent), set apart by a thin rule and regular weight.
            .child(div().w(px(1.)).h(px(14.)).bg(on).opacity(0.5))
            .child(
                div()
                    .text_size(ui::font(ui::text::LABEL))
                    .font_weight(FontWeight::NORMAL)
                    .child(if cfg!(target_os = "macos") {
                        "⌘↵"
                    } else {
                        "Ctrl+Enter"
                    }),
            )
            .when(disabled, |s| s.opacity(0.45))
            .when(!disabled, |s| {
                s.cursor_pointer()
                    .hover(|s| s.opacity(0.88))
                    .on_click(cx.listener(|this, _, _, cx| this.ingest_action("start", cx)))
            })
    }
    /// A button of an inline confirmation: the one Enter activates wears the
    /// focus ring, always (as in the delete dialog), with the keys taught.
    fn confirm_button(&self, button: Stateful<Div>, keep: bool) -> Stateful<Div> {
        let focused = self.import_ui.confirm_keep == keep;
        button
            .relative()
            .when(focused, |s| s.child(self.focus_ring_overlay()))
            .tooltip(self.tip(
                if keep {
                    "Keep things as they are · Tab or arrows switch"
                } else {
                    "Confirm · Tab or arrows switch"
                },
                if keep { "Esc" } else { "Enter" },
            ))
    }
    /// The failed photos are exactly what is checked: the primary button
    /// retries them, and the result offers no second button for it.
    fn retry_is_primary(&self) -> bool {
        let ui = &self.import_ui;
        ui.outcome.as_ref().is_some_and(|outcome| {
            !outcome.failed_ids.is_empty()
                && !ui.active()
                && outcome.failed_ids.len() == ui.import_len()
                && outcome.failed_ids.iter().all(|&id| ui.included(id))
        })
    }
    /// A job's result: this card's (`elsewhere` false) with its follow-ups,
    /// or another card's unfinished one, named, with Details and Retry failed.
    /// The error list unfolds under it, one line per problem; a line that
    /// names a photo of this card shows its tile when clicked.
    fn ingest_outcome_band(
        &self,
        outcome: &Outcome,
        elsewhere: bool,
        retry_is_primary: bool,
        cx: &gpui::Context<Self>,
    ) -> AnyElement {
        let ui_state = &self.import_ui;
        let warning = self.c("warning", WARNING_FALLBACK);
        let (glyph, color) = match outcome.tone {
            Tone::Success => ("check", self.c("success", "#7fbf7f")),
            Tone::Warning => ("warning", warning),
            // Cancelled or skipped: neutral, never the "verified" check.
            Tone::Info => ("stop", self.icon_muted()),
        };
        let (prefix, details_open, details, retry, dismiss) = if elsewhere {
            (
                format!(
                    "{} · ",
                    outcome.source.file_name().map_or_else(
                        || outcome.source.display().to_string(),
                        |n| n.to_string_lossy().into_owned()
                    )
                ),
                ui_state.elsewhere_details,
                "elsewhere:details",
                "elsewhere:retry",
                "elsewhere:dismiss",
            )
        } else {
            (
                String::new(),
                ui_state.details_open,
                "details",
                "retry_failed",
                "dismiss_outcome",
            )
        };
        let key = if elsewhere { "other" } else { "this" };
        let row = div()
            .id(SharedString::from(format!("ingest-outcome-{key}")))
            .flex()
            .items_center()
            .gap(px(space::SM))
            .px(px(space::SM))
            .min_h(px(ui::CONTROL_HEIGHT))
            .bg(self.c("elevated_surface.background", "#1b1b1b"))
            .child(icon(glyph, color))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .whitespace_normal()
                    .line_clamp(2)
                    .child(format!("{prefix}{}", outcome.text)),
            )
            .when_some(outcome.library.clone().filter(|_| !elsewhere), |s, root| {
                s.child(
                    self.action_button(
                        "ingest-outcome-reveal",
                        "Reveal",
                        Cmd::RevealPath(root),
                        ButtonKind::Secondary,
                        false,
                        cx,
                    )
                    .tooltip(self.tip("Show the library folder in the file manager", "")),
                )
                .when(!outcome.imported_photos.is_empty(), |s| s.child(self.action_button(
                    "ingest-outcome-cull",
                    "Cull Imported Photos",
                    Cmd::CullImported(outcome.imported_photos.clone()),
                    ButtonKind::Secondary,
                    false,
                    cx,
                )))
            })
            .when(outcome.remaining && !elsewhere, |s| {
                s.child(self.action_button(
                    "ingest-remaining",
                    "Import Remaining",
                    Cmd::Ingest("remaining".into()),
                    ButtonKind::Secondary,
                    self.ingest_blocker().is_some(),
                    cx,
                ))
            })
            .when(!outcome.errors.is_empty(), |s| {
                s.child(
                    self.action_button(
                        SharedString::from(format!("ingest-outcome-details-{key}")),
                        if details_open {
                            "Hide details"
                        } else {
                            "Details"
                        },
                        Cmd::Ingest(details.into()),
                        ButtonKind::Secondary,
                        false,
                        cx,
                    )
                    .tooltip(self.tip("List every problem with its file", "")),
                )
            })
            .when(
                (!outcome.failed_ids.is_empty() || (elsewhere && !outcome.failed_sources.is_empty()))
                    && !retry_is_primary,
                |s| {
                    s.child(
                        self.action_button(
                            SharedString::from(format!("ingest-retry-failed-{key}")),
                            "Retry Failed",
                            Cmd::Ingest(retry.into()),
                            ButtonKind::Secondary,
                            ui_state.job_here() || ui_state.scanning(),
                            cx,
                        )
                        .tooltip(self.tip(
                            if elsewhere {
                                "Scan this card again and import only the photos that failed"
                            } else {
                                "Import only the photos that failed; verified photos are not copied again"
                            },
                            "",
                        )),
                    )
                },
            )
            .when_some(
                outcome
                    .manifest
                    .clone()
                    .filter(|_| outcome.tone != Tone::Success),
                |s, manifest| {
                    s.child(
                        self.action_button(
                            SharedString::from(format!("ingest-show-manifest-{key}")),
                            "Show Manifest",
                            Cmd::RevealPath(manifest),
                            ButtonKind::Secondary,
                            false,
                            cx,
                        )
                        .tooltip(self.tip(
                            "Show the job's manifest (exact paths and BLAKE3 digests) in the file manager",
                            "",
                        )),
                    )
                },
            )
            .child(
                self.compact_button(
                    SharedString::from(format!("ingest-outcome-dismiss-{key}")),
                    "",
                    "close",
                    Cmd::Ingest(dismiss.into()),
                    false,
                    cx,
                )
                .tooltip(self.tip("Dismiss", "")),
            );
        if !(details_open && !outcome.errors.is_empty()) {
            return row.into_any_element();
        }
        let hover = self.hover_bg();
        let lines = self.ingest_error_rows(
            &ui_state.problem_scrolls[usize::from(elsewhere)],
            outcome.errors.len(),
            cx,
            move |this, n, cx| {
                let outcome = if elsewhere {
                    this.import_ui.elsewhere.last()
                } else {
                    this.import_ui.outcome.as_ref()
                };
                let Some((outcome, problem)) =
                    outcome.and_then(|o| o.errors.get(n).map(|e| (o, e)))
                else {
                    return div().into_any_element();
                };
                let group = outcome
                    .error_groups
                    .get(n)
                    .copied()
                    .flatten()
                    .filter(|_| !elsewhere);
                div()
                    .id((SharedString::from(format!("ingest-outcome-error-{key}")), n))
                    .min_w(px(0.))
                    .whitespace_normal()
                    .child(problem.clone())
                    .when_some(group, |s, id| {
                        s.cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .tooltip(this.tip("Show this photo", ""))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ingest_action(&format!("show_group:{id}"), cx);
                            }))
                    })
                    .into_any_element()
            },
        );
        div()
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .child(row)
            .child(
                div()
                    .id(SharedString::from(format!("ingest-outcome-errors-{key}")))
                    .flex()
                    .flex_col()
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .px(px(space::SM))
                    .py(px(space::XS))
                    .gap(px(2.))
                    .text_size(ui::font(ui::text::LABEL))
                    .border_1()
                    .border_color(self.border())
                    .child(lines),
            )
            .into_any_element()
    }
    /// A job copying another card: what it does, and that this one waits.
    fn ingest_other_job_band(&self) -> AnyElement {
        let progress = &self.import_ui.progress;
        let warning = self.c("warning", WARNING_FALLBACK);
        let missing = progress.source_missing;
        let line = if missing {
            copy::import_progress(progress)
        } else {
            format!(
                "{} · {}",
                copy::source_name(progress),
                copy::import_progress(progress)
            )
        };
        div()
            .id("ingest-other-job")
            .flex()
            .items_center()
            .gap(px(space::SM))
            .px(px(space::SM))
            .text_size(ui::font(ui::text::LABEL))
            .text_color(if missing { warning } else { self.muted() })
            .child(icon(
                if missing { "warning" } else { "import" },
                self.icon_muted(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(line.clone()),
            )
            .child(
                div()
                    .w(px(72.))
                    .h(px(4.))
                    .flex_shrink_0()
                    .bg(self.border())
                    .child(
                        div()
                            .h_full()
                            .w(relative(copy::import_fraction(progress)))
                            .bg(self.accent()),
                    ),
            )
            .tooltip(self.tip(&line, ""))
            .into_any_element()
    }
    /// The cards waiting behind this job: the next one with its ✕, and
    /// "Clear queue" when more than one waits.
    fn ingest_queue_band(&self, cx: &gpui::Context<Self>) -> AnyElement {
        let queue = &self.import_ui.queue;
        let next = &queue[0];
        let mut line = format!(
            "Next: {} · {} · {}",
            queued_name(next),
            copy::media_count(next.photos, next.videos),
            copy::fmt_bytes(next.bytes)
        );
        if queue.len() > 1 {
            line.push_str(&format!(" · {} more queued", copy::count(queue.len() - 1)));
        }
        div()
            .id("ingest-queue")
            .flex()
            .items_center()
            .gap(px(space::SM))
            .px(px(space::SM))
            .text_size(ui::font(ui::text::LABEL))
            .text_color(self.muted())
            .child(icon("import", self.icon_muted()).size(px(12.)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(line.clone()),
            )
            .when(queue.len() > 1, |s| {
                s.child(
                    self.action_button(
                        "ingest-clear-queue",
                        "Clear Queue",
                        Cmd::Ingest("clear_queue".into()),
                        ButtonKind::Secondary,
                        false,
                        cx,
                    )
                    .tooltip(self.tip("Drop every queued card; the running import continues", "")),
                )
            })
            .child(
                self.compact_button(
                    "ingest-dequeue-next",
                    "",
                    "close",
                    Cmd::Ingest(format!("dequeue:{}", next.source.display())),
                    false,
                    cx,
                )
                .tooltip(self.tip(&format!("Remove {} from the queue", queued_name(next)), "")),
            )
            .into_any_element()
    }
    /// Footer of the Import view: the last job's outcome, the plan problem,
    /// the guarantees, then either the running job's progress or the summary
    /// and the primary Import button.
    fn ingest_footer(&self, narrow: bool, label: &str, cx: &gpui::Context<Self>) -> AnyElement {
        let ui_state = &self.import_ui;
        // A job copying another card leaves this card's footer to its own
        // review and Queue button, with that job summarized above it.
        let active = ui_state.job_here();
        let error = self.c("error", "#d46a6a");
        let warning = self.c("warning", WARNING_FALLBACK);
        let mut footer = div()
            .id("ingest-footer")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .min_w(px(0.))
            .gap(px(space::XS))
            .p(px(ui::BAR_INSET))
            .border_t_1()
            .border_color(self.border());
        // At most two stacked bands above the action row, by importance: a
        // plan problem, this card's result, the job copying another card,
        // another card's unfinished result, this job's queue, then the
        // guarantees. Whatever is left out stays in the status bar or History.
        let retry_is_primary = self.retry_is_primary();
        let mut bands: Vec<AnyElement> = Vec::new();
        if let Some(problem) = ui_state.error.as_ref().filter(|_| !active) {
            bands.push(
                div()
                    .id("ingest-error")
                    .flex()
                    .items_center()
                    .gap(px(space::SM))
                    .px(px(space::SM))
                    .text_color(error)
                    .child(icon("warning", error))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .line_clamp(2)
                            .child(problem.clone()),
                    )
                    .tooltip(self.tip(problem, ""))
                    .into_any_element(),
            );
        }
        if let Some(outcome) = ui_state.outcome.as_ref().filter(|_| !active) {
            bands.push(self.ingest_outcome_band(outcome, false, retry_is_primary, cx));
        }
        if ui_state.active() && !active {
            bands.push(self.ingest_other_job_band());
        }
        if let Some(outcome) = ui_state
            .elsewhere
            .last()
            .filter(|o| o.source != ui_state.source)
        {
            bands.push(self.ingest_outcome_band(outcome, true, false, cx));
        }
        if active && !ui_state.queue.is_empty() {
            bands.push(self.ingest_queue_band(cx));
        }
        if bands.len() < 2 {
            // What the engine guarantees, said once where the decision is made.
            bands.push(
                div()
                    .id("ingest-trust")
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .px(px(space::SM))
                    .text_size(ui::font(ui::text::LABEL))
                    .text_color(self.muted())
                    .child(icon("check", self.icon_muted()).size(px(12.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .line_clamp(2)
                            .child("Copies are read back and checked · originals stay unchanged · existing files are never overwritten"),
                    )
                    .tooltip(self.tip(
                        "Every copy is verified with BLAKE3 after writing, on the library and each backup. The source is opened read-only, and names that are taken get a suffix (or are skipped).",
                        "",
                    ))
                    .into_any_element(),
            );
        }
        footer = footer.children(bands.into_iter().take(2));
        let mut row = div()
            .flex()
            .when(narrow, |s| s.flex_col())
            .min_w(px(0.))
            .gap(px(space::SM))
            .items_center();
        let mut actions = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(space::XS))
            .when(narrow, |s| s.w_full().justify_end());
        if active {
            let progress = &ui_state.progress;
            let (skipped, failed) = copy::import_exceptions(progress);
            let line = copy::import_progress(progress);
            row = row.child(
                div()
                    .id("ingest-progress")
                    .when(!narrow, |s| s.flex_1())
                    .when(narrow, |s| s.w_full())
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(space::XS))
                    .px(px(space::SM))
                    .child(
                        div()
                            .flex()
                            .min_w(px(0.))
                            .gap(px(space::XS))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(
                                div()
                                    .min_w(px(0.))
                                    .text_ellipsis()
                                    .overflow_hidden()
                                    .when(progress.source_missing, |s| s.text_color(warning))
                                    .child(line.clone()),
                            )
                            // Identical files already in the library are the
                            // engine's safe deduplication, not a problem.
                            .when_some(skipped, |s, text| {
                                s.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(self.muted())
                                        .child(format!("· {text}")),
                                )
                            })
                            .when_some(failed, |s, text| {
                                s.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(error)
                                        .child(format!("· {text}")),
                                )
                            }),
                    )
                    .child(
                        div().h(px(4.)).w_full().bg(self.border()).child(
                            div()
                                .h_full()
                                .w(relative(copy::import_fraction(progress)))
                                .bg(self.accent()),
                        ),
                    )
                    .tooltip(self.tip(&line, "")),
            );
            if ui_state.confirming(IngestConfirm::Cancel) {
                actions = actions
                    .child(
                        div()
                            .text_size(ui::font(ui::text::LABEL))
                            .text_color(self.muted())
                            .child(match ui_state.queue.first() {
                                None => "Verified photos stay imported.".to_owned(),
                                Some(next) => format!(
                                    "Verified photos stay imported; {} starts next.",
                                    queued_name(next)
                                ),
                            }),
                    )
                    .child(self.confirm_button(
                        self.action_button(
                            "ingest-cancel-keep",
                            "Keep importing",
                            Cmd::Ingest("cancel:keep".into()),
                            ButtonKind::Secondary,
                            false,
                            cx,
                        ),
                        true,
                    ))
                    .child(self.confirm_button(
                        self.action_button(
                            "ingest-cancel",
                            "Cancel Import",
                            Cmd::Ingest("cancel".into()),
                            ButtonKind::DestructiveQuiet,
                            false,
                            cx,
                        ),
                        false,
                    ));
            } else {
                actions = actions
                    // While the card is out the job resumes by itself on
                    // reinsertion; Resume would have nothing to read.
                    .when(!progress.source_missing, |s| {
                        s.child(self.action_button(
                            "ingest-pause",
                            if progress.phase == Phase::Paused {
                                "Resume"
                            } else {
                                "Pause"
                            },
                            Cmd::Ingest("pause".into()),
                            ButtonKind::Secondary,
                            false,
                            cx,
                        ))
                    })
                    // The card is out and another waits: start that one now.
                    .when_some(
                        ui_state.queue.first().filter(|_| progress.source_missing),
                        |s, next| {
                            let card = copy::source_name(progress);
                            let next = queued_name(next);
                            s.child(
                                self.action_button(
                                    "ingest-skip",
                                    &format!("Skip {card} · Start {next}"),
                                    Cmd::Ingest("skip".into()),
                                    ButtonKind::Secondary,
                                    false,
                                    cx,
                                )
                                .tooltip(self.tip(
                                    &format!(
                                        "Stop waiting for {card}; its verified photos stay imported and {next} starts now"
                                    ),
                                    "",
                                )),
                            )
                        },
                    )
                    .child(
                        self.action_button(
                            "ingest-cancel",
                            "Cancel…",
                            Cmd::Ingest("cancel".into()),
                            ButtonKind::Secondary,
                            false,
                            cx,
                        )
                        .tooltip(self.tip(
                            &match ui_state.queue.first() {
                                None => "Stop after the current photo; verified photos stay imported".to_owned(),
                                Some(next) => format!(
                                    "Stop this card after the current photo; verified photos stay imported and {} starts next",
                                    queued_name(next)
                                ),
                            },
                            "",
                        )),
                    );
            }
        } else {
            // Where the photos go, in place of engine words like "Plan ready".
            let library = std::path::Path::new(ui_state.fields[0].trim());
            let root = library.file_name().map_or_else(
                || library.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            let target = ui_state
                .plan
                .as_ref()
                .and_then(|plan| plan.plan.example.as_ref())
                .and_then(|example| example.parent()?.strip_prefix(library).ok())
                .filter(|sub| !sub.as_os_str().is_empty())
                .map_or_else(|| root.clone(), |sub| format!("{root}/{}", sub.display()));
            let backups = ui_state.fields[4]
                .split(';')
                .filter(|p| !p.trim().is_empty())
                .count();
            let mut summary = format!(
                "{} of {} checked · → {target}",
                ui_state.import_len(),
                ui_state.shown_len()
            );
            if backups > 0 {
                summary.push_str(&format!(" · +{}", plural(backups, "backup", "backups")));
            }
            if let Some(videos) = ui_state
                .plan
                .as_ref()
                .filter(|plan| plan.plan.videos > 0)
                .and_then(|plan| plan.plan.video_folder())
            {
                let name = videos.file_name().map_or_else(
                    || videos.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                summary.push_str(&format!(" · videos → {name}"));
            }
            if ui_state.scanning() {
                summary = format!("Scanning · {} found so far", ui_state.items.len());
            }
            let blocker = self.ingest_blocker();
            let highlighted = ui_state.highlighted().len();
            if highlighted > 1 {
                row = row.child(
                    self.button(
                        "ingest-toggle-range",
                        &format!("Toggle {} selected", copy::count(highlighted)),
                        "",
                        Cmd::Ingest("toggle_range".into()),
                        false,
                        cx,
                    )
                    .tooltip(self.tip(
                        "Check the selected items, or uncheck them if all are checked",
                        "Space",
                    )),
                );
            }
            row = row.child(
                div()
                    .id("ingest-summary")
                    .when(!narrow, |s| s.flex_1())
                    .when(narrow, |s| s.w_full())
                    .min_w(px(0.))
                    .h(px(ui::CONTROL_HEIGHT))
                    .flex()
                    .items_center()
                    .px(px(space::SM))
                    .text_color(self.muted())
                    .overflow_hidden()
                    .tooltip(self.tip(&format!("{summary}\n{}", library.display()), ""))
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_ellipsis()
                            .whitespace_normal()
                            .line_clamp(1)
                            .child(summary),
                    ),
            );
            // While another card copies, the same button queues this one;
            // after a failure with exactly the failed photos checked, it is
            // the one Retry button.
            let label = if ui_state.active() {
                if ui_state.queued(&ui_state.source) {
                    format!("Queued · after {}", copy::source_name(&ui_state.progress))
                } else {
                    format!("Queue {}", label.strip_prefix("Import ").unwrap_or(label))
                }
            } else if self.retry_is_primary() {
                format!(
                    "Retry {} · {}",
                    copy::media_count(ui_state.photos, ui_state.videos),
                    copy::fmt_bytes(ui_state.bytes)
                )
            } else {
                label.to_owned()
            };
            let tip = match blocker {
                Some(blocker) => blocker.to_owned(),
                None if ui_state.active() => format!(
                    "{label} · starts by itself when {} finishes",
                    copy::source_name(&ui_state.progress)
                ),
                None => label.clone(),
            };
            if ui_state.active() && ui_state.queued(&ui_state.source) {
                // Queued: a statement in full ink, not a dimmed button, with
                // its own ✕ inside it.
                actions = actions.child(
                    div()
                        .id("ingest-queued")
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(space::SM))
                        .h(px(ui::CONTROL_HEIGHT + 4.))
                        .pl(px(space::MD))
                        .pr(px(space::XS))
                        .border_1()
                        .border_color(self.border())
                        .whitespace_nowrap()
                        // Waiting to import, not done: never the check.
                        .child(icon("import", self.icon_muted()))
                        .child(
                            div()
                                .id("ingest-queued-text")
                                .child(format!(
                                    "Queued · starts after {}",
                                    copy::source_name(&ui_state.progress)
                                ))
                                .tooltip(self.tip(
                                    "Starts by itself when the running import ends or is cancelled",
                                    "",
                                )),
                        )
                        .child(
                            self.compact_button(
                                "ingest-dequeue",
                                "",
                                "close",
                                Cmd::Ingest(format!("dequeue:{}", ui_state.source.display())),
                                false,
                                cx,
                            )
                            .tooltip(self.tip("Remove this card from the queue", "")),
                        ),
                );
                // The running card is out and this one is next: start it now.
                if ui_state.progress.source_missing
                    && ui_state
                        .queue
                        .first()
                        .is_some_and(|next| next.source == ui_state.source)
                {
                    let card = copy::source_name(&ui_state.progress);
                    actions = actions.child(
                        self.action_button(
                            "ingest-skip-to-this",
                            &format!(
                                "Skip {card} · Start {}",
                                queued_name(&ui_state.queue[0])
                            ),
                            Cmd::Ingest("skip".into()),
                            ButtonKind::Secondary,
                            false,
                            cx,
                        )
                        .tooltip(self.tip(
                            &format!(
                                "Stop waiting for {card}; its verified photos stay imported and this card starts now"
                            ),
                            "",
                        )),
                    );
                }
            } else {
                actions = actions.child(
                    self.ingest_primary(&label, blocker.is_some(), cx)
                        .tooltip(self.tip(&tip, "⌘Enter")),
                );
            }
        }
        if self.showing_import_grid() {
            row = row.child(self.grid_size_control(cx));
        }
        footer.child(row.child(actions)).into_any_element()
    }
    fn ingest_picker(&mut self, field: usize, cx: &mut gpui::Context<Self>) {
        let initial = match field {
            4 => PathBuf::from(self.import_ui.fields[4].split(';').next().unwrap_or("")),
            _ => PathBuf::from(&self.import_ui.fields[field]),
        };
        self.show_path_picker(super::folder_picker::Purpose::Ingest(field), initial, cx);
    }
    pub(super) fn apply_ingest_path(&mut self, field: usize, path: &std::path::Path) {
        if field >= self.import_ui.fields.len() {
            return;
        }
        if field == 4 && !self.import_ui.fields[4].is_empty() {
            self.import_ui.fields[4].push(';');
            self.import_ui.fields[4].push_str(&path.to_string_lossy());
        } else {
            self.import_ui.fields[field] = path.to_string_lossy().into_owned();
        }
        self.import_ui.active_field = Some(field);
        self.refocus_ingest_field();
        self.import_ui.changed();
    }
    pub(super) fn refocus_ingest_field(&mut self) {
        if let Some(field) = self.import_ui.active_field {
            self.text_edit.focus(&self.import_ui.fields[field]);
        }
    }
    pub(super) fn ingest_preferences(
        &self,
        window: &Window,
        cx: &gpui::Context<Self>,
    ) -> AnyElement {
        let settings = self.preference_settings();
        // Register tab stops in the same order as the visible controls.
        let defaults = self.import_defaults_view(window, cx);
        // Any hour in one click: two rows of twelve.
        let hours = |id: &str, range: std::ops::Range<u8>| {
            self.pref_choices(
                id,
                range.map(|hour| {
                    (
                        format!("{hour:02}"),
                        Cmd::Ingest(format!("day:{hour}")),
                        settings.ingest_day_start_hour == hour,
                    )
                }),
                false,
                window,
                cx,
            )
        };
        let day = div()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(space::XS))
            .child(hours("pref-ingest-day-am", 0..12))
            .child(hours("pref-ingest-day-pm", 12..24));
        let dates = self.pref_choices(
            "pref-ingest-dates",
            [("Capture date", false), ("Shoot day", true)].map(|(label, enabled)| {
                (
                    label.to_owned(),
                    Cmd::ImportPreference(import_preferences::Action::GroupByShootDay(enabled)),
                    settings.ingest_group_by_shoot_day == enabled,
                )
            }),
            false,
            window,
            cx,
        );
        let date_hint = if settings.ingest_day_start_hour == 0 {
            "At midnight both choices use the capture date. Filenames always keep it.".to_owned()
        } else {
            format!(
                "Shoot day groups photos before {:02}:00 with the previous day. Filenames keep the capture date.",
                settings.ingest_day_start_hour
            )
        };
        let drives = {
            self.pref_choices(
                "pref-drives",
                [
                    (
                        "Manual".to_string(),
                        Cmd::SetAutoDrives(false),
                        !settings.auto_discover_drives,
                    ),
                    (
                        "Automatic".to_string(),
                        Cmd::SetAutoDrives(true),
                        settings.auto_discover_drives,
                    ),
                ],
                false,
                window,
                cx,
            )
        };
        const INSERT: [(&str, &str, &str); 4] = [
            ("ask", "Ask", "Open Import for the card and wait for you."),
            (
                "auto",
                "Import automatically",
                "Start importing new photos to the library as soon as a card is inserted.",
            ),
            (
                "index_in_place",
                "Cull in place",
                "Index the card where it is so you can pick and rate before importing.",
            ),
            ("ignore", "Ignore", "Do nothing when a card is inserted."),
        ];
        let mode = INSERT
            .iter()
            .find(|(value, _, _)| *value == settings.ingest_on_insert)
            .unwrap_or(&INSERT[0]);
        let insert = div()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(space::XS))
            .child(self.pref_choices(
                "pref-ingest-insert",
                INSERT.iter().map(|(value, label, _)| {
                    (
                        (*label).to_owned(),
                        Cmd::Ingest(format!("insert:{value}")),
                        settings.ingest_on_insert == *value,
                    )
                }),
                false,
                window,
                cx,
            ))
            .child(
                div()
                    .text_size(ui::font(ui::text::LABEL))
                    .text_color(self.muted())
                    .child(mode.2),
            );
        let mut body = div()
            .flex()
            .flex_col()
            .child(defaults)
            .child(self.section_header("Overnight shoots".to_owned()).mt(px(space::MD)))
            .child(self.preference_row(
                "Day begins",
                &format!(
                    "Daily numbering resets at {:02}:00 on the camera clock.",
                    settings.ingest_day_start_hour
                ),
                day.into_any_element(),
            ))
            .child(self.highlight_preference(
                "ingest_group_by_shoot_day",
                self.preference_row("Folder and timeline dates", &date_hint, dates),
            ))
            .child(self.section_header("Card handling".to_owned()).mt(px(space::MD)))
            .child(self.preference_row("Drives", "Discover mounted cards and photo drives", drives))
            .child(self.preference_row(
                "On card insertion",
                "What happens when a memory card or camera is connected",
                insert.into_any_element(),
            ))
            .child(self.preference_row(
                "Eject after import",
                "Safely eject the card once every copy is verified",
                self.pref_choices(
                    "pref-ingest-eject",
                    [
                        (
                            "Off".to_owned(),
                            Cmd::Ingest("auto_eject:off".into()),
                            !settings.eject_after_ingest,
                        ),
                        (
                            "On".to_owned(),
                            Cmd::Ingest("auto_eject:on".into()),
                            settings.eject_after_ingest,
                        ),
                    ],
                    false,
                    window,
                    cx,
                ),
            ))
            .child(self.preference_row(
                "Notify when done",
                "A desktop notification when an import or export finishes or needs attention (a card was removed, an export failed) while Shadowroom is in the background",
                self.pref_choices(
                    "pref-ingest-notify",
                    [
                        (
                            "Off".to_owned(),
                            Cmd::Ingest("notify:off".into()),
                            !settings.ingest_notify,
                        ),
                        (
                            "On".to_owned(),
                            Cmd::Ingest("notify:on".into()),
                            settings.ingest_notify,
                        ),
                    ],
                    false,
                    window,
                    cx,
                ),
            ));
        // A saved exception is only relevant while insertion handling is active.
        // Switching to Manual hides it without forgetting the per-card choice.
        if settings.auto_discover_drives
            && settings.ingest_on_insert != "ignore"
            && let Some(scan) = &self.import_ui.scan
            && scan.card
        {
            let denied = settings
                .ingest_volumes
                .get(&scan.volume)
                .is_some_and(|rule| rule == "deny");
            body = body.child(self.preference_row(
                &card_title(scan, &self.drives),
                "Ignore only this card during automatic discovery. You can still import it manually.",
                self.pref_choices(
                    "pref-ingest-remember",
                    [
                        (
                            "Offer".to_owned(),
                            Cmd::Ingest(if denied { "remember" } else { "" }.into()),
                            !denied,
                        ),
                        (
                            "Ignore".to_owned(),
                            Cmd::Ingest(if denied { "" } else { "remember" }.into()),
                            denied,
                        ),
                    ],
                    false,
                    window,
                    cx,
                ),
            ));
        }
        // Export has no options panel of its own: its video folder is here.
        let exported = settings.export_video_folder.trim();
        let own_folder = !exported.is_empty()
            && (exported.starts_with('~') || std::path::Path::new(exported).is_absolute());
        body = body.child(self.preference_row(
            "Exported videos",
            &format!(
                "Where Export picks puts picked videos · {}",
                video_folder_detail(exported, "export folder")
            ),
            self.pref_choices(
                "pref-export-videos",
                [
                    (
                        "With photos".to_owned(),
                        Cmd::ImportPreference(import_preferences::Action::ExportVideos(false)),
                        exported.is_empty(),
                    ),
                    (
                        "Videos subfolder".to_owned(),
                        Cmd::ImportPreference(import_preferences::Action::ExportVideos(true)),
                        !exported.is_empty() && !own_folder,
                    ),
                    (
                        "Folder…".to_owned(),
                        Cmd::ImportPreference(import_preferences::Action::Choose(
                            import_preferences::Destination::ExportVideos,
                        )),
                        own_folder,
                    ),
                ],
                false,
                window,
                cx,
            ),
        ));
        body.into_any_element()
    }
}

pub(super) struct MenuOption {
    label: String,
    detail: String,
    action: String,
    active: bool,
}

/// Posts a notification through the desktop's own service: `notify-send`
/// (freedesktop notifications) on Linux, Notification Center through
/// `osascript` on macOS. The helper runs detached and is reaped off the UI
/// thread.
fn desktop_notification(summary: &str, body: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let quote = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
        let mut command = std::process::Command::new("osascript");
        command.arg("-e").arg(format!(
            "display notification \"{}\" with title \"Shadowroom\" subtitle \"{}\"",
            quote(body),
            quote(summary)
        ));
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = {
        let mut command = std::process::Command::new("notify-send");
        command
            .arg("--app-name=Shadowroom")
            .arg("--icon=app.shadowroom.Shadowroom")
            // GNOME groups and attributes a post by its desktop entry.
            .arg("--hint=string:desktop-entry:app.shadowroom.Shadowroom")
            .arg("--")
            .arg(summary)
            .arg(body);
        command
    };
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::thread::Builder::new()
        .name("shadowroom-notify".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

fn selection_icon(selected: usize, total: usize) -> &'static str {
    if selected == 0 {
        "select"
    } else if selected == total {
        "selected"
    } else {
        "partial"
    }
}

/// The sidebar holds only the fields people change per shoot. Keep the
/// original field numbers for automation clients and existing keyboard users.
const FIELD_ORDER: [usize; 3] = [3, 0, 4];
const VIDEO_FIELD: usize = 5;

/// How a "Videos go to" folder reads in Preferences.
fn video_folder_detail(folder: &str, destination: &str) -> String {
    let folder = folder.trim();
    if folder.is_empty() {
        return format!("With the photos in the {destination}");
    }
    if folder.starts_with('~') || std::path::Path::new(folder).is_absolute() {
        return format!("In their own folder: {}", copy::middle_path(folder, 48));
    }
    // A relative folder never reaches the destination check: only its form matters.
    match shadowroom::videos::resolve(folder, std::path::Path::new("/"), None) {
        Ok(_) => format!(
            "In {}/ inside the {destination}",
            folder.trim_start_matches("./").trim_end_matches('/')
        ),
        Err(error) => format!("{error:#}"),
    }
}

fn next_field(field: usize, back: bool) -> usize {
    let at = FIELD_ORDER.iter().position(|&f| f == field).unwrap_or(0);
    let next = (if back {
        at + FIELD_ORDER.len() - 1
    } else {
        at + 1
    }) % FIELD_ORDER.len();
    FIELD_ORDER[next]
}

#[cfg(test)]
mod responsive_tests {
    #[test]
    fn card_preference_identifies_a_remounted_or_unnamed_card() {
        let mut scan = super::Scan {
            source: "/media/7e57-ca4d".into(),
            volume: "uuid:7E57-CA4D".into(),
            card: true,
            ..Default::default()
        };
        let drive = super::Drive {
            name: "EOS_DIGITAL".into(),
            path: "/media/EOS_DIGITAL".into(),
            volume: scan.volume.clone(),
            removable: true,
            photo_folders: vec![],
        };
        assert_eq!(super::card_title(&scan, &[]), "Card ending in CA4D");
        assert_eq!(super::card_title(&scan, &[drive]), "Card “EOS_DIGITAL”");
        scan.volume = "label:WORK".into();
        assert_eq!(super::card_title(&scan, &[]), "Card “WORK”");
        scan.source = "/".into();
        scan.volume.clear();
        assert_eq!(super::card_title(&scan, &[]), "This card");
    }

    use super::{
        GridPick, IMPORT_RESIZE_HANDLE, ImportLayout, ImportUi, ingest, selection_icon, space, ui,
    };

    #[test]
    fn startup_pause_survives_first_copy_progress() {
        use super::{Phase, Progress};
        let mut state = ImportUi::new(&shadowroom::settings::Settings::default());
        state.progress = Progress {
            source: Some("/card".into()),
            phase: Phase::Queued,
            ..Progress::default()
        };
        state.acknowledge_control(Progress {
            phase: Phase::Paused,
            ..state.progress.clone()
        });

        let copying = Progress {
            job_id: "first-job".into(),
            phase: Phase::Copying,
            total: 3,
            ..state.progress.clone()
        };
        state.update_progress(copying.clone());
        assert_eq!(state.progress.phase, Phase::Paused);
        assert_eq!(state.progress.job_id, copying.job_id);
        assert_eq!(state.progress.total, 3);

        state.acknowledge_control(copying.clone());
        assert_eq!(state.progress.phase, Phase::Copying);

        state.acknowledge_control(Progress {
            phase: Phase::Paused,
            ..copying.clone()
        });
        state.update_progress(Progress {
            phase: Phase::Cancelled,
            ..copying.clone()
        });
        assert_eq!(state.progress.phase, Phase::Cancelled);

        state.progress = Progress {
            source: Some("/other-card".into()),
            phase: Phase::Paused,
            ..Progress::default()
        };
        state.update_progress(copying);
        assert_eq!(state.progress.phase, Phase::Copying);
    }

    pub(super) fn import_fixture() -> ImportUi {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("photos");
        std::fs::create_dir(&source).unwrap();
        for index in 0..12 {
            image::RgbImage::new(4, 4)
                .save(source.join(format!("{index:02}.png")))
                .unwrap();
        }
        let catalog = shadowroom::catalog::Catalog::open(&temp.path().join("catalog.db")).unwrap();
        let scan = ingest::scan(&source, &catalog, |_| {}, &ingest::Control::default()).unwrap();
        let mut state = ImportUi::new(&shadowroom::settings::Settings::default());
        for group in &scan.groups {
            state.append(group.clone());
        }
        state.set_timeline(ingest::timeline(&scan, 60));
        state
    }

    #[test]
    fn choosing_a_mounted_folder_requests_a_full_scan_without_starting_a_copy() {
        use super::{ImportSource, IngestConfirm, IoCommand};
        let path = std::path::PathBuf::from("/run/media/me/Camera");
        let mut state = ImportUi::new(&shadowroom::settings::Settings::default());
        assert!(state.card_detected(path.clone(), "uuid:camera".into(), false));
        state.scanned(
            std::sync::Arc::new(ingest::Scan {
                source: path.clone(),
                card: true,
                ..Default::default()
            }),
            60,
        );
        state.arm(IngestConfirm::Mark);
        state.start_when_planned = true;
        assert!(state.request_scan(path.clone()));
        assert!(state.open && state.scanning());
        assert!(!state.start_when_planned && state.confirm.is_none());
        assert!(matches!(
            ImportSource::Folder.command(path.clone()),
            IoCommand::IngestScan(root) if root == path
        ));
        assert!(matches!(
            ImportSource::Card.command(path.clone()),
            IoCommand::IngestScanCard(root) if root == path
        ));
    }

    #[test]
    fn scan_requests_always_leave_scanning_and_never_rescan_the_copying_card() {
        use super::{Phase, ScanState};
        use std::path::PathBuf;
        let mut state = ImportUi::new(&shadowroom::settings::Settings::default());
        assert!(state.request_scan(PathBuf::from("/card")));
        assert!(state.scanning());
        // Queue full / worker error: the view must not stay "scanning" forever.
        state.scan_failed("queue full".into());
        assert!(!state.scanning());
        assert_eq!(state.scan_state, ScanState::Failed);
        assert!(state.request_scan(PathBuf::from("/card")));
        assert!(state.scanning());
        state.scan_state = ScanState::Ready;
        state.progress.phase = Phase::Copying;
        state.progress.source = Some(PathBuf::from("/card"));
        // The card being copied is never scanned again: the view stays.
        assert!(!state.request_scan(PathBuf::from("/card")));
        assert_eq!(state.source, PathBuf::from("/card"));
        assert!(!state.scanning());
        assert!(state.job_here());
        // An unrelated worker error after a finished scan keeps the scan usable.
        state.scan_failed("eject failed".into());
        assert_eq!(state.scan_state, ScanState::Ready);
        // A second card scans while the first copies, to be reviewed and queued.
        assert!(state.request_scan(PathBuf::from("/card-b")));
        assert!(state.scanning());
        assert_eq!(state.source, PathBuf::from("/card-b"));
        assert!(state.active() && !state.job_here());
    }

    /// R5-io-01: card A is copying, pulled, and comes back as EOS_DIGITAL1
    /// (a stale EOS_DIGITAL directory took its old name) while card B is
    /// shown. The app treats the new path as the copying card everywhere.
    #[test]
    fn the_copying_card_back_at_another_mount_point_is_that_card_not_a_new_one() {
        use super::{Phase, ScanState};
        use std::path::{Path, PathBuf};
        let old = PathBuf::from("/run/media/u/EOS_DIGITAL");
        let moved = PathBuf::from("/run/media/u/EOS_DIGITAL1");
        let card_b = PathBuf::from("/run/media/u/CARD_B");
        let mut state = ImportUi::new(&shadowroom::settings::Settings::default());
        state.progress.phase = Phase::Paused;
        state.progress.source_missing = true;
        state.progress.source = Some(old.clone());
        state.progress.volume = Some("uuid:7E57-CA4D".into());
        state.progress.transferred = 40;
        state.progress.total_bytes = 100;
        state.source = card_b.clone();
        state.scan_state = ScanState::Ready;
        // "When a card is inserted: Ask": the card is announced with its
        // identity before the job has followed it there.
        assert!(!state.card_detected(moved.clone(), "uuid:7E57-CA4D".into(), false));
        assert_eq!(state.source, card_b);
        assert_eq!(state.scan_state, ScanState::Ready);
        assert!(state.copying_card(&moved));
        // The sidebar row, a scan request and Ctrl+Shift+I all see it so.
        assert_eq!(state.drive_state(&moved).as_deref(), Some("Paused 40%"));
        assert!(!state.request_scan(moved.clone()));
        assert_eq!(state.source, card_b);
        assert!(!state.scanning());
        state.progress.phase = Phase::Copying;
        state.progress.source_missing = false;
        assert_eq!(state.drive_state(&moved).as_deref(), Some("Copying 40%"));
        // Auto mode: no placeholder replaces the running job's progress.
        assert!(!state.card_detected(moved.clone(), "uuid:7E57-CA4D".into(), true));
        assert_eq!(state.progress.source.as_deref(), Some(old.as_path()));
        // A label is not an identity: a same-named card is another card.
        let other = PathBuf::from("/run/media/u/EOS_DIGITAL2");
        assert!(state.card_detected(other.clone(), "label:EOS_DIGITAL".into(), false));
        assert!(!state.copying_card(&other));
        // Where the job reads now (from its progress) counts without an identity.
        state.volumes.clear();
        state.progress.current_source = Some(moved.clone());
        assert!(state.copying_card(&moved));
        assert!(!state.copying_card(Path::new("/run/media/u/CARD_C")));
        // Finished: the card is safe to eject where it is now.
        state.progress.phase = Phase::Completed;
        state.done_source = state.progress.current_source.clone();
        assert!(!state.copying_card(&moved));
        assert_eq!(state.drive_state(&moved).as_deref(), Some("Safe to eject"));
        // Detected a moment after it finished: still not a new card.
        assert!(!state.card_detected(moved.clone(), "uuid:7E57-CA4D".into(), false));
        assert_eq!(state.source, card_b);
        // Once it has left, inserting it again later is a new insertion.
        state.drives_changed(&[]);
        assert_eq!(state.done_source, None);
        assert!(state.card_detected(moved.clone(), "uuid:7E57-CA4D".into(), false));
    }

    /// A scan the worker refused (the copying card, or a queued card) puts the
    /// view back on what it showed instead of leaving it on "Scanning".
    #[test]
    fn a_refused_scan_returns_to_the_card_shown() {
        use super::{Phase, ScanState};
        use std::path::PathBuf;
        let temp = tempfile::tempdir().unwrap();
        let shown = temp.path().canonicalize().unwrap().join("CARD_B");
        std::fs::create_dir(&shown).unwrap();
        image::RgbImage::new(4, 4)
            .save(shown.join("00.png"))
            .unwrap();
        let catalog = shadowroom::catalog::Catalog::open(&temp.path().join("c.db")).unwrap();
        let scan = ingest::scan(&shown, &catalog, |_| {}, &ingest::Control::default()).unwrap();
        let mut state = ImportUi::new(&shadowroom::settings::Settings::default());
        state.scanned(std::sync::Arc::new(scan), 60);
        state.progress.phase = Phase::Copying;
        state.progress.source = Some(PathBuf::from("/run/media/u/EOS_DIGITAL"));
        let moved = PathBuf::from("/run/media/u/EOS_DIGITAL1");
        assert!(state.request_scan(moved.clone()));
        assert!(state.scanning());
        // Another path's refusal changes nothing.
        assert!(!state.scan_refused(&PathBuf::from("/elsewhere")));
        assert!(state.scan_refused(&moved));
        assert_eq!(state.source, shown);
        assert_eq!(state.scan_state, ScanState::Ready);
        // Nothing was shown yet: the view idles on the copying card.
        let mut empty = ImportUi::new(&shadowroom::settings::Settings::default());
        empty.progress = state.progress.clone();
        assert!(empty.request_scan(moved.clone()));
        assert!(empty.scan_refused(&moved));
        assert_eq!(empty.scan_state, ScanState::Idle);
        assert_eq!(empty.source, PathBuf::from("/run/media/u/EOS_DIGITAL"));
    }

    #[test]
    fn drive_rows_show_copying_queued_and_done_states() {
        use super::Phase;
        use shadowroom::ingest::worker::QueuedJob;
        use std::path::{Path, PathBuf};
        let mut state = ImportUi::new(&shadowroom::settings::Settings::default());
        state.progress.phase = Phase::Copying;
        state.progress.source = Some(PathBuf::from("/media/A"));
        state.progress.transferred = 40;
        state.progress.total_bytes = 100;
        state.queue = vec![QueuedJob {
            source: PathBuf::from("/media/B"),
            additional_sources: Vec::new(),
            volume: "label:B".into(),
            photos: 3,
            videos: 0,
            bytes: 9,
        }];
        assert_eq!(
            state.drive_state(Path::new("/media/A")).as_deref(),
            Some("Copying 40%")
        );
        assert_eq!(
            state.drive_state(Path::new("/media/B")).as_deref(),
            Some("Queued")
        );
        assert_eq!(state.drive_state(Path::new("/media/C")), None);
        state.progress.phase = Phase::Paused;
        state.progress.source_missing = true;
        assert_eq!(
            state.drive_state(Path::new("/media/A")).as_deref(),
            Some("Paused 40%")
        );
        state.progress.phase = Phase::Completed;
        state.done_source = Some(PathBuf::from("/media/A"));
        assert_eq!(
            state.drive_state(Path::new("/media/A")).as_deref(),
            Some("Safe to eject")
        );
    }

    #[test]
    fn a_failed_cards_result_finds_its_tiles_and_retry_checks_exactly_those() {
        use super::{Outcome, Tone, source_relative};
        use std::collections::HashSet;
        use std::path::{Path, PathBuf};
        let mut state = import_fixture();
        let source = state.items[0].primary.path.parent().unwrap().to_path_buf();
        state.source = source.clone();
        let broken = state.items[3].clone();
        let line = format!(
            "{}: Input/output error (os error 5)",
            broken.primary.path.display()
        );
        let outcome = Outcome {
            job_code: "Hike".into(),
            source: source.clone(),
            additional_sources: Vec::new(),
            tone: Tone::Warning,
            text: "Import stopped · 11 photos of 12 imported and verified · 1 failed".into(),
            remaining: false,
            library: None,
            imported_photos: Default::default(),
            errors: vec![line.clone(), "Manifest: disk full".into()],
            // Scan IDs from an older scan of this card: re-derived from paths.
            failed_ids: vec![99],
            failed_sources: vec![broken.primary.path.clone()],
            volume: None,
            volume_path: None,
            skipped: false,
            error_groups: Vec::new(),
            manifest: None,
        };
        // Another card is shown: the result stays reachable, and the card's
        // sidebar row says what is left.
        state.elsewhere.push(outcome.clone());
        assert_eq!(state.drive_state(&source).as_deref(), Some("1 failed"));
        // Back on this card: the failed tile and its error line find each other.
        state.elsewhere.clear();
        state.outcome = Some(outcome);
        state.attach_outcome();
        let attached = state.outcome.as_ref().unwrap();
        assert_eq!(attached.failed_ids, vec![broken.id]);
        assert_eq!(attached.error_groups, vec![Some(broken.id), None]);
        assert_eq!(
            state.failed.get(&broken.id).map(|e| e.to_string()),
            Some(line)
        );
        assert_eq!(state.failed.len(), 1);
        // Retry failed from another view or from History: after the rescan,
        // exactly the failed photo is checked and the import starts once planned.
        let wanted: HashSet<PathBuf> =
            std::iter::once(source_relative(&broken.primary.path, &source)).collect();
        assert_eq!(wanted.iter().next().unwrap(), Path::new("03.png"));
        state.retry_sources = Some((source.clone(), wanted, "Hike".into()));
        state.attach_outcome();
        assert_eq!(state.selected, HashSet::from([broken.id]));
        assert_eq!((state.photos, state.videos), (1, 0));
        assert!(state.start_when_planned);
        assert_eq!(state.options().job_code, "Hike");
        assert!(state.outcome.is_none());
        assert!(state.retry_sources.is_none());
    }

    #[test]
    fn failed_import_lines_allow_delimiters_in_paths_and_keep_the_first_reason() {
        let mut page = import_fixture();
        page.items[0].primary.path = "/Card: A/a.jpg".into();
        page.items[1].primary.path = "/Card".into();
        let first = page.items[0].id;
        let second = page.items[1].id;
        let mut outcome = super::history_outcome(&serde_json::json!({
            "source":"/Card", "verification":"failed",
            "counts":{"failed_sources":["/Card: A/a.jpg","/Card"]}
        }))
        .unwrap();
        outcome.failed_ids = vec![first, second, page.items[2].id];
        outcome.errors = vec![
            "/Card: A/a.jpg: library: full".into(),
            "/Card: disk error".into(),
            "/Card: A/a.jpg: another issue".into(),
            "Manifest: disk full".into(),
            "No path in this line".into(),
        ];
        let failed = outcome.failed_tiles(&page.items);
        assert_eq!(
            outcome.error_groups,
            [Some(first), Some(second), Some(first), None, None]
        );
        assert_eq!(failed[&first].as_ref(), outcome.errors[0]);
        assert_eq!(failed[&second].as_ref(), outcome.errors[1]);
        assert_eq!(
            failed[&page.items[2].id].as_ref(),
            "This photo failed to import"
        );
        outcome.errors.truncate(1);
        outcome.failed_tiles(&page.items);
        assert_eq!(outcome.error_groups, [Some(first)]);
        page.items.swap(0, 1);
        outcome.failed_tiles(&page.items);
        assert_eq!(outcome.error_groups, [Some(second)]);
    }

    /// Time the actual filter and session-gap handlers, excluding disk and paint.
    #[test]
    #[ignore]
    fn benchmark_import_timeline_filters() {
        use super::ImportMedia::{All, Photos, Videos};
        use shadowroom::settings::Settings;
        use std::{hint::black_box, sync::Arc, time::Instant};

        let listed = |page: &ImportUi| {
            let days = black_box(&page.timeline_days);
            days.iter().map(ingest::TimelineDay::total).sum::<usize>()
        };
        let base = import_fixture();
        let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T23:45:00+05:30")
            .unwrap()
            .timestamp_millis();
        for count in [5_000usize, 50_000] {
            let mut scan = ingest::Scan::default();
            for i in 0..count {
                let mut g = base.items[i % base.items.len()].clone();
                g.id = count - i - 1;
                g.capture_ms = start + (i as i64 * 18 + (i / 100) as i64 * 5_400) * 1_000;
                g.photo.captured_offset = Some("+05:30".into());
                if i % 20 == 0 {
                    g.kind = "video".into();
                }
                scan.groups.push(g);
            }
            let short = Settings::default();
            let long = Settings {
                ingest_time_group_minutes: 120,
                ..short.clone()
            };
            let mut page = ImportUi::new(&short);
            page.scanned(Arc::new(scan), 60);
            let sessions = page.timeline_rows.len();
            for trial in 0..12 {
                let mut micros = Vec::new();
                for (media, size) in [
                    (Videos, count / 20),
                    (Photos, count * 19 / 20),
                    (All, count),
                ] {
                    let now = Instant::now();
                    page.set_filters(false, media);
                    micros.push(now.elapsed().as_micros());
                    assert_eq!(listed(&page), size);
                    assert_eq!(page.import_len(), size);
                }
                for (from, to) in [(&short, &long), (&long, &short)] {
                    let now = Instant::now();
                    page.update_defaults(from, to);
                    micros.push(now.elapsed().as_micros());
                    assert_eq!(listed(&page), count);
                }
                assert_eq!(page.timeline_rows.len(), sessions);
                if trial >= 2 {
                    println!("timeline_us {count} {micros:?}");
                }
            }
        }
    }

    /// Run with `cargo test --release --bin shadowroom benchmark_import
    /// -- --ignored --nocapture`. Only times the data used by the Import UI.
    #[test]
    #[ignore]
    fn benchmark_import_tiles_and_checked_ids() {
        use std::{collections::HashMap, hint::black_box, time::Instant};
        let base = import_fixture();
        let mut page = ImportUi::new(&Default::default());
        let mut outcome = super::history_outcome(&serde_json::json!({
            "source":"/Card", "verification":"failed",
            "counts":{"failed_sources":["/Card/frame.jpg"]}
        }))
        .unwrap();
        for id in 0..12_000 {
            let mut group = base.items[id % base.items.len()].clone();
            group.id = id;
            group.primary.path = format!("/Card/DCIM/100CANON/IMG_{id:05}.JPG").into();
            if id % 1000 == 0 {
                group.kind = "video".into();
                group.primary.path.set_extension("MOV");
            }
            if id % 4 == 3 {
                outcome.failed_ids.push(id);
                outcome
                    .errors
                    .push(format!("{}: copy failed", group.primary.path.display()));
            }
            page.append(group);
        }
        page.set_filters(false, super::ImportMedia::Videos);
        let previous_ids = || {
            page.items
                .iter()
                .filter(|group| page.shown(group) && page.selected.contains(&group.id))
                .map(|group| group.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(page.import_ids(), previous_ids());
        assert_eq!(page.import_len(), 12);
        for _ in 0..3 {
            let started = Instant::now();
            for _ in 0..200 {
                black_box(previous_ids());
            }
            let before = started.elapsed() / 200;
            let started = Instant::now();
            for _ in 0..200 {
                black_box(page.import_ids());
            }
            println!(
                "12 checked clips in 12k groups: previous {before:?}, current {:?}",
                started.elapsed() / 200
            );

            let started = Instant::now();
            let groups: Vec<_> = outcome
                .errors
                .iter()
                .map(|line| {
                    page.items
                        .iter()
                        .find(|group| {
                            line.strip_prefix(group.primary.path.to_string_lossy().as_ref())
                                .is_some_and(|rest| rest.starts_with(": "))
                        })
                        .map(|group| group.id)
                })
                .collect();
            let tiles: HashMap<_, gpui::SharedString> = outcome
                .failed_ids
                .iter()
                .map(|&id| {
                    let text = outcome
                        .errors
                        .iter()
                        .zip(&groups)
                        .find(|(_, group)| **group == Some(id))
                        .map_or_else(
                            || "This photo failed to import".to_owned(),
                            |(line, _)| line.clone(),
                        );
                    (id, text.into())
                })
                .collect();
            let before = started.elapsed();
            let started = Instant::now();
            let failed = outcome.failed_tiles(&page.items);
            let after = started.elapsed();
            assert_eq!(tiles, failed);
            assert_eq!(groups, outcome.error_groups);
            println!("3000 failed tiles in 12k groups: previous {before:?}, current {after:?}");
        }
    }

    #[test]
    fn history_rows_offer_retry_only_for_recorded_failed_files() {
        use super::history_outcome;
        let failed = serde_json::json!({"id":"j1","source":"/media/A","verification":"failed",
            "counts":{"failed":1,"failed_sources":["/media/A/DCIM/IMG_0003.JPG"]}});
        let outcome = history_outcome(&failed).unwrap();
        assert_eq!(outcome.source, std::path::PathBuf::from("/media/A"));
        assert_eq!(outcome.failed_sources.len(), 1);
        // Older rows (no file list), verified and cancelled rows: no retry.
        let old = serde_json::json!({"id":"j0","source":"/media/A","verification":"failed","counts":{"failed":1}});
        assert!(history_outcome(&old).is_none());
        let verified = serde_json::json!({"id":"j2","source":"/media/A","verification":"completed",
            "counts":{"failed_sources":["/media/A/x.jpg"]}});
        assert!(history_outcome(&verified).is_none());
    }

    /// Leaves nothing checked, as Uncheck all does.
    fn uncheck_all(state: &mut ImportUi) {
        let ids: Vec<_> = state.selected.iter().copied().collect();
        for id in ids {
            state.toggle(id);
        }
    }

    #[test]
    fn import_jumps_use_filtered_positions_and_preload_at_most_one_screen() {
        let mut page = ImportUi::new(&Default::default());
        assert_eq!(ImportUi::preload_rows(0., 1128., 184.), 7);
        let measured = ImportUi::preload_rows(971., 1128., 184.);
        assert_eq!(measured, 6);
        assert_eq!(ImportUi::preload_rows(2710., 2800., 184.), 12);
        page.visible = (0..3337).map(|n| 2 * n).collect();
        page.lookup = (0..6674).map(|n| (9000 - n, n)).collect();
        page.thumbnail_columns = 6;
        page.range = Some((0, 6));
        assert_eq!(page.visible_position(8999), None);
        assert_eq!(page.visible_position(9001), None);
        assert_eq!(page.visible_position(9000 - 6000), Some(3000));
        assert!(page.preload_positions(4, 6, 6).is_empty());
        assert_eq!(page.preload_positions(500, 6, 6), 3000..3036);
        assert_eq!(page.preload_positions(556, 6, measured), 3306..3337);
        assert_eq!(page.preload_positions(0, 4, 6), 0..24);
        page.range = None;
        page.visible.truncate(1);
        assert_eq!(page.preload_positions(0, 6, 6), 0..1);
        page.visible.clear();
        assert!(page.preload_positions(0, 6, 6).is_empty());
    }

    #[test]
    fn bulk_checks_update_only_visible_counters_and_keep_session_membership() {
        let mut page = import_fixture();
        let hidden = page.items[0].id;
        page.committed(vec![(
            hidden,
            ingest::store::SeenRecord {
                record_id: 1,
                imported_at: 0,
                destination: None,
                job_id: String::new(),
                matched_by: String::new(),
            },
        )]);
        page.toggle(hidden);
        page.set_new_only(true);
        let sessions = page.timeline_days.clone();
        let bytes = page.bytes;
        assert!(bytes > 0);
        for check in [false, false, true, true] {
            page.check_shown(check);
            assert!(page.selected.contains(&hidden));
            assert_eq!(page.timeline_days, sessions);
            assert_eq!(page.bytes, if check { bytes } else { 0 });
            let n = if check { 11 } else { 0 };
            assert_eq!((page.photos, page.videos), (n, 0));
            assert_eq!(page.timeline_selected.iter().map(|c| c.0).sum::<usize>(), n);
            assert_eq!(
                page.timeline_selected
                    .iter()
                    .flat_map(|c| &c.1)
                    .sum::<usize>(),
                n
            );
            assert_eq!(page.import_ids().len(), n);
        }
    }

    #[test]
    fn plain_clicks_and_arrows_move_the_current_tile_without_changing_the_import() {
        let mut state = import_fixture();
        let all = state.selected.clone();
        assert_eq!(all.len(), 12);
        let ids: Vec<_> = state.items.iter().map(|g| g.id).collect();
        state.select_position(3, GridPick::Focus);
        assert_eq!(state.focused, Some(ids[3]));
        assert_eq!(state.navigate("right", 3, false), Some(4));
        assert_eq!(state.navigate("right", 3, false), Some(5));
        assert_eq!(state.navigate("down", 3, false), Some(8));
        assert_eq!(state.selected, all, "looking never shrinks the import");
        assert_eq!(state.focused, Some(ids[8]));
        // Space (and the checkbox / Ctrl-click) toggles only the current tile.
        assert_eq!(state.toggle_focused(), Some(8));
        assert_eq!(state.selected.len(), 11);
        assert!(!state.selected.contains(&ids[8]));
        assert_eq!(state.photos, 11);
        state.select_position(8, GridPick::Toggle);
        assert_eq!(state.selected, all);
        assert_eq!(
            state.timeline_selected.iter().map(|c| c.0).sum::<usize>(),
            12
        );
    }

    #[test]
    fn shift_checkbox_counts_shrink_and_survive_filtered_positions() {
        let mut state = import_fixture();
        uncheck_all(&mut state);
        let ids: Vec<_> = state.items.iter().map(|g| g.id).collect();
        state.select_position(2, GridPick::Toggle);
        state.select_position(6, GridPick::Paint);
        assert_eq!(state.selected, ids[2..=6].iter().copied().collect());
        assert_eq!(state.photos, 5);
        assert!(state.timeline_selected.iter().any(|c| c.0 > 0));
        assert!((0..state.timeline_days.len()).any(|d| {
            let (n, total) = state.timeline_row_counts(super::TimelineRow::Day(d));
            selection_icon(n, total) == "partial"
        }));
        // Shrinking the range restores the photos that left it.
        state.select_position(2, GridPick::Paint);
        assert_eq!(state.selected, [ids[2]].into_iter().collect());
        assert_eq!(state.photos, 1);
        state.visible = vec![2, 4, 6, 8, 10];
        state.select_position(2, GridPick::Paint);
        assert_eq!(
            state.selected,
            [ids[2], ids[4], ids[6]].into_iter().collect()
        );
        assert_eq!(state.photos, 3);
        assert_eq!(
            state.timeline_selected.iter().map(|c| c.0).sum::<usize>(),
            3
        );
    }

    #[test]
    fn a_range_from_an_unchecked_anchor_leaves_photos_out() {
        let mut state = import_fixture();
        let ids: Vec<_> = state.items.iter().map(|g| g.id).collect();
        state.select_position(4, GridPick::Toggle);
        assert!(!state.selected.contains(&ids[4]));
        state.select_position(7, GridPick::Paint);
        assert_eq!(state.selected.len(), 8);
        assert!(ids[4..=7].iter().all(|id| !state.selected.contains(id)));
        assert_eq!(state.photos, 8);
    }

    #[test]
    fn first_shift_navigation_establishes_an_anchor_and_range_reverses() {
        let mut state = import_fixture();
        let ids: Vec<_> = state.items.iter().map(|g| g.id).collect();
        state.plan_due = None;
        assert_eq!(state.navigate("down", 3, true), Some(3));
        assert_eq!(state.anchor, Some(ids[0]));
        assert_eq!(state.highlighted_ids(), ids[..=3]);
        assert_eq!(state.navigate("down", 3, true), Some(6));
        assert_eq!(state.highlighted_ids(), ids[..=6]);
        assert_eq!(state.navigate("up", 3, true), Some(3));
        assert_eq!(state.highlighted_ids(), ids[..=3]);
        assert_eq!(state.import_ids(), ids);
        assert!(state.plan_due.is_none());
        assert!(state.painted.is_empty());
        state.toggle_focused();
        assert_eq!(state.import_ids(), ids[4..]);
        assert_eq!(state.photos, 8);
        assert_eq!(
            state.timeline_selected.iter().map(|c| c.0).sum::<usize>(),
            8
        );
        assert!(state.plan_due.is_some());
        assert_eq!(state.navigate("end", 3, true), Some(11));
        assert_eq!(state.highlighted_ids(), ids);
        assert_eq!(state.photos, 8);
        // A mixed range checks all its items.
        state.toggle_focused();
        assert_eq!(state.import_ids(), ids);
        assert!((0..state.timeline_days.len()).all(|d| {
            let (n, total) = state.timeline_row_counts(super::TimelineRow::Day(d));
            n == total
        }));
        // A plain arrow ends the range without touching the import.
        assert_eq!(state.navigate("left", 3, false), Some(10));
        assert_eq!(state.photos, 12);
        assert_eq!(state.highlighted_ids(), [ids[10]]);
    }

    #[test]
    fn range_crosses_anchor_and_checkbox_outside_collapses_it() {
        let mut page = import_fixture();
        let ids: Vec<_> = page.items.iter().map(|g| g.id).collect();
        page.select_position(7, GridPick::Focus);
        page.select_position(10, GridPick::Range);
        page.select_position(3, GridPick::Range);
        assert_eq!(page.highlighted_ids(), ids[3..=7]);
        page.click_checkbox(5, false);
        assert_eq!(page.focused, Some(ids[3]));
        assert_eq!(page.highlighted_ids(), ids[3..=7]);
        assert_eq!(page.import_ids(), [&ids[..3], &ids[8..]].concat());
        page.click_checkbox(11, false);
        assert_eq!(page.highlighted_ids(), [ids[11]]);
        assert_eq!(page.import_ids(), [&ids[..3], &ids[8..11]].concat());
        page.select_position(8, GridPick::Range);
        page.clear_highlight_range();
        assert_eq!(page.highlighted_ids(), [ids[8]]);
        assert_eq!(page.photos, 6);
    }

    #[test]
    fn navigation_starts_at_first_visible_photo_and_ignores_hidden_anchors() {
        let mut state = import_fixture();
        uncheck_all(&mut state);
        let ids: Vec<_> = state.items.iter().map(|g| g.id).collect();
        assert_eq!(state.navigate("down", 3, false), Some(0));
        assert_eq!(state.focused, Some(ids[0]));
        assert!(state.selected.is_empty());
        state.select_position(2, GridPick::Toggle);
        state.select_position(4, GridPick::Toggle);
        assert_eq!(state.selected, [ids[2], ids[4]].into_iter().collect());
        state.anchor = Some(ids[0]);
        state.visible = vec![2, 4, 6, 8, 10];
        state.navigate("down", 2, true);
        assert_eq!(state.anchor, Some(ids[4]));
        assert_eq!(state.highlighted_ids(), [ids[4], ids[6], ids[8]]);
        assert_eq!(state.selected, [ids[2], ids[4]].into_iter().collect());
        state.toggle_focused();
        assert_eq!(
            state.selected,
            [ids[2], ids[4], ids[6], ids[8]].into_iter().collect()
        );
        state.visible.clear();
        assert_eq!(state.navigate("end", 3, true), None);
        assert_eq!(state.toggle_focused(), None);
    }

    #[test]
    fn overnight_filter_keeps_the_session_checks_and_clocks_when_the_cutoff_moves() {
        use super::{ImportMedia, TimelineRow};
        use shadowroom::settings::Settings;
        let before = Settings::default();
        let mut page = ImportUi::new(&before);
        let mut groups = import_fixture().items;
        groups.truncate(4);
        for (g, (id, stamp)) in groups.iter_mut().zip([
            (17, "2026-12-31T23:25:00+05:30"),
            (2, "2027-01-01T00:15:00+05:30"),
            (91, "2027-01-01T01:05:00+05:30"),
            (9, "2027-01-01T03:00:00+05:30"),
        ]) {
            g.id = id;
            g.capture_ms = chrono::DateTime::parse_from_rfc3339(stamp)
                .unwrap()
                .timestamp_millis();
            g.photo.captured_offset = Some("+05:30".into());
            if id == 2 {
                g.kind = "video".into();
            }
        }
        // A partial scan sends tiles out of order. Its provisional time is
        // corrected before the scanner hands off the sorted groups.
        let mut early = groups[2].clone();
        early.capture_ms += 86_400_000;
        page.append(early);
        page.scanned(
            std::sync::Arc::new(ingest::Scan {
                groups,
                ..Default::default()
            }),
            60,
        );
        page.fields[3] = "Party".into();
        page.toggle(91);
        let approved = page.options();
        let checks = page.selected.clone();
        assert_eq!(page.timeline_days[0].total(), 1);
        page.set_filters(false, ImportMedia::Photos);
        let mut shoot = before.clone();
        shoot.ingest_group_by_shoot_day = true;
        page.update_defaults(&before, &shoot);
        assert_eq!(page.timeline_days[0].day, "2026-12-31");
        assert_eq!(page.timeline_days[0].sessions.len(), 1);
        let session = &page.timeline_days[0].sessions[0];
        assert_eq!(session.ids, [17, 91]);
        assert_eq!(session.range_label(), "23:25–01:05");
        assert_eq!(page.timeline_row_counts(TimelineRow::Day(0)), (1, 2));
        assert_eq!(page.timeline_days[1].sessions[0].range_label(), "03:00");
        assert_eq!(page.options().job_code, "Party");
        assert!(!approved.group_by_shoot_day && page.options().group_by_shoot_day);
        let mut earlier = shoot.clone();
        earlier.ingest_day_start_hour = 1;
        page.update_defaults(&shoot, &earlier);
        assert_eq!(page.timeline_days[0].total(), 1);
        page.set_filters(false, ImportMedia::All);
        assert_eq!(page.timeline_days[0].total(), 2);
        page.update_defaults(&earlier, &before);
        assert_eq!(page.timeline_days[0].total(), 1);
        assert_eq!(page.selected, checks);
        assert_eq!(page.options().selected_ids, approved.selected_ids);
    }

    #[test]
    fn daily_numbering_change_replans_only_the_unapproved_shoot() {
        let before = shadowroom::settings::Settings::default();
        let mut state = import_fixture();
        state.fields[2] = "{date}_{seq_day:4}".into();
        state.fields[3] = "Trip".into();
        state.toggle(state.items[0].id);
        let approved = state.options();
        state.expected_plan = Some(approved.clone());
        state.plan_due = None;
        let mut after = before.clone();
        after.ingest_restart_day_sequence = true;
        state.update_defaults(&before, &after);
        assert!(state.expected_plan.is_none());
        assert!(state.plan_due.is_some());
        let next = state.options();
        assert!(next.restart_day_sequence);
        assert!(!approved.restart_day_sequence);
        assert_eq!(next.selected_ids, approved.selected_ids);
        assert_eq!(next.job_code, approved.job_code);
        assert_eq!(next.file_template, approved.file_template);
        state.update_defaults(&after, &before);
        assert_eq!(state.options(), approved);
    }

    #[test]
    fn applying_import_preferences_keeps_the_current_shoot() {
        let before = shadowroom::settings::Settings::default();
        let mut state = import_fixture();
        state.fields[0] = "/this-shoot".into();
        state.fields[3] = "Trip".into();
        state.fields[4] = "/backup".into();
        state.options.selection = "rated".into();
        state.options.min_rating = 3;
        state.toggle(state.items[0].id);
        let checked = state.selected.clone();
        let mut after = before.clone();
        after.ingest_file_template = "{job}-{original}".into();
        after.ingest_video_folder = "Clips/".into();
        state.update_defaults(&before, &after);
        let plan = state.options();
        assert_eq!(plan.library_root.to_str(), Some("/this-shoot"));
        assert_eq!(plan.job_code, "Trip");
        assert_eq!(plan.backup_roots[0].to_str(), Some("/backup"));
        assert_eq!(plan.file_template, "{job}-{original}");
        assert_eq!(plan.video_folder, "Clips/");
        assert_eq!((plan.selection.as_str(), plan.min_rating), ("rated", 3));
        assert_eq!(checked, state.selected);
        assert!(state.plan_due.is_some());
    }

    fn reviewed_job(state: &mut ImportUi) -> std::sync::Arc<super::PlanSummary> {
        let scan = ingest::Scan {
            groups: state.items.clone(),
            ..Default::default()
        };
        let options = state.options();
        state.expected_plan = Some(options.clone());
        let approved = std::sync::Arc::new(super::PlanSummary {
            plan: ingest::plan(&scan, options, Default::default()).unwrap(),
            space: Vec::new(),
            ready: true,
            error: None,
        });
        state.plan = Some(approved.clone());
        approved
    }

    #[test]
    fn rapid_checks_paint_now_but_only_request_the_latest_replacement_plan() {
        use std::time::Instant;
        let mut page = import_fixture();
        reviewed_job(&mut page);
        let all = page.import_ids();
        page.toggle_focused();
        assert_eq!(page.import_ids(), all[1..]);
        assert!(
            page.plan_deadline().unwrap() <= Instant::now(),
            "first toggle is immediate"
        );
        let old = reviewed_job(&mut page);
        page.plan = None;
        page.plan_due = None;
        page.plan_in_flight = true;

        page.toggle_focused();
        assert_eq!(page.import_ids(), all);
        page.toggle_focused();
        assert_eq!(page.import_ids(), all[1..]);
        let due = page.plan_due.unwrap();
        assert!(page.expected_plan.is_none() && page.plan.is_none());
        assert!(page.plan_deadline().is_none());
        assert!(!page.receive_plan(old.clone(), true));
        assert!(
            page.plan_deadline().is_none(),
            "a card preview is unrelated"
        );
        // Even though two toggles restored the old IDs, the old approval is
        // stale. The next tick must capture current options and decisions.
        assert!(!page.receive_plan(old, false));
        assert!(page.plan.is_none() && !page.start_when_planned);
        assert_eq!(page.plan_deadline(), Some(due));
        assert_eq!(page.options().selected_ids.unwrap(), all[1..]);
        page.plan_in_flight = true;
        page.scan_failed("worker rejected the request".into());
        assert_eq!(page.plan_deadline(), Some(due));
    }

    #[test]
    fn replacement_wakes_at_the_last_edit_and_approves_only_the_final_ids() {
        use super::{ACTIVE_POLL, GridPick, IDLE_POLL, PollWake};
        use std::time::{Duration, Instant};
        let mut page = import_fixture();
        let all = page.import_ids();
        page.select_position(0, GridPick::Toggle);
        let stale = reviewed_job(&mut page);
        page.plan_due = None;
        page.plan_in_flight = true;
        page.select_position(0, GridPick::Toggle);
        page.select_position(1, GridPick::Toggle);
        let due = page.plan_due.unwrap();
        let now = due - Duration::from_millis(12);
        assert_eq!(
            PollWake::delay(false, now, page.plan_deadline()),
            ACTIVE_POLL
        );
        assert!(!page.receive_plan(stale, false));
        assert!(page.plan.is_none(), "same count, different IDs");
        assert_eq!(
            PollWake::delay(false, now, page.plan_deadline()),
            Duration::from_millis(12)
        );
        assert_eq!(
            PollWake::delay(false, due, page.plan_deadline()),
            Duration::ZERO
        );
        assert_eq!(PollWake::delay(true, Instant::now(), None), IDLE_POLL);
        assert_eq!(
            PollWake::delay(false, now, Some(now + IDLE_POLL)),
            ACTIVE_POLL
        );
        let current = reviewed_job(&mut page);
        page.plan = None;
        page.plan_due = None;
        page.plan_in_flight = true;
        assert!(!page.receive_plan(current, false));
        let mut expected = all;
        expected.remove(1);
        assert_eq!(
            page.plan.unwrap().plan.options.selected_ids.as_ref(),
            Some(&expected)
        );
    }

    #[test]
    fn completing_a_field_only_expedites_a_pending_plan_and_rejects_stale_results() {
        let mut page = import_fixture();
        let old = reviewed_job(&mut page);
        page.finish_field_edit();
        assert!(page.plan_due.is_none());
        assert!(page.plan.is_some());
        page.fields[3] = "Edited shoot".into();
        page.edited_field();
        page.finish_field_edit();
        assert!(page.plan_due.unwrap() <= std::time::Instant::now());
        assert!(!page.receive_plan(old, false));
        assert!(page.plan.is_none());
        assert!(!page.start_when_planned);
        assert_eq!(page.options().job_code, "Edited shoot");
    }

    #[test]
    fn stale_plan_during_a_copy_cannot_replace_edits_or_start_a_retry() {
        use super::{Phase, Progress};
        let mut state = import_fixture();
        state.progress = Progress {
            phase: Phase::Copying,
            source: Some("/other-card".into()),
            ..Default::default()
        };
        state.fields[3] = "Old".into();
        let old = reviewed_job(&mut state);
        state.fields[3] = "New".into();
        state.edited_field();
        assert!(!state.receive_plan(old.clone(), false));
        assert!(state.plan.is_none());
        state.retry_select(vec![state.items[0].id], "New".into());
        let next = reviewed_job(&mut state);
        state.plan = None;
        assert!(!state.receive_plan(old, false));
        assert!(!state.receive_plan(next.clone(), true));
        assert!(state.plan.is_none());
        assert!(state.start_when_planned);
        assert!(state.receive_plan(next.clone(), false));
        assert!(!state.start_when_planned);
        assert!(std::sync::Arc::ptr_eq(state.plan.as_ref().unwrap(), &next));
        state.changed();
        assert!(!state.receive_plan(next.clone(), true));
        assert!(std::sync::Arc::ptr_eq(state.plan.as_ref().unwrap(), &next));
    }

    #[test]
    fn accepted_job_preserves_later_edits_and_remembers_only_the_approved_code() {
        let mut state = import_fixture();
        state.fields[3] = " First ".into();
        let first = reviewed_job(&mut state);
        state.fields[3] = "Second".into();
        state.active_field = Some(3);
        state.edited_field();
        let next = reviewed_job(&mut state);
        let mut recent = vec!["Other".into(), "First".into()];
        assert!(state.accepted_job(&first, &mut recent));
        assert_eq!(recent, ["First", "Other"]);
        assert_eq!(state.fields[3], "Second");
        assert_eq!(state.options.job_code, "Second");
        assert_eq!(state.active_field, Some(3));
        assert!(std::sync::Arc::ptr_eq(state.plan.as_ref().unwrap(), &next));
        assert!(!state.accepted_job(&first, &mut recent));
    }

    #[test]
    fn accepted_job_clears_only_the_next_shoot_and_explicit_retry_keeps_its_name() {
        let mut state = import_fixture();
        state.fields[3] = "Oléron – 風".into();
        state.active_field = Some(3);
        let approved = reviewed_job(&mut state);
        let selected = state.selected.clone();
        let mut recent = Vec::new();
        assert!(state.accepted_job(&approved, &mut recent));
        assert_eq!(recent, ["Oléron – 風"]);
        assert_eq!(approved.plan.options.job_code, "Oléron – 風");
        assert_eq!(state.active_field, None);
        assert_eq!(state.fields[3], "");
        assert_eq!(state.options.job_code, "");
        assert!(state.expected_plan.is_none());
        assert_eq!(state.options().job_code, "");
        assert_eq!(state.selected, selected);
        assert!(state.plan_due.unwrap() <= std::time::Instant::now());
        state.retry_select(
            vec![state.items[0].id],
            approved.plan.options.job_code.clone(),
        );
        assert!(state.start_when_planned);
        assert_eq!(state.options().job_code, "Oléron – 風");
        state.edited_field();
        assert!(
            !state.start_when_planned,
            "manual edits cancel retry auto-start"
        );
    }

    #[test]
    fn tab_order_starts_at_the_job_code() {
        use super::next_field;
        assert_eq!(next_field(3, false), 0);
        assert_eq!(next_field(0, false), 4);
        assert_eq!(next_field(4, false), 3);
        assert_eq!(next_field(3, true), 4);
    }

    /// Data-side cost of one Import grid frame (36 visible tiles) over a 5k plan:
    /// the former per-tile `IngestGroup`/`Photo` clone plus text formatting
    /// against the cached cell model. Run with
    /// `cargo test --release --bins grid_cell_frame_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn grid_cell_frame_cost() {
        use std::{hint::black_box, time::Instant};
        let base = import_fixture();
        let mut state = ImportUi::new(&shadowroom::settings::Settings::default());
        for n in 0..5000 {
            let mut group = base.items[n % base.items.len()].clone();
            group.id = n;
            group.primary.path = format!("/card/DCIM/100CANON/IMG_{n:05}.CR3").into();
            group.photo.filename = format!("IMG_{n:05}.CR3");
            state.append(group);
        }
        let frames = 2000;
        let visible: Vec<usize> = (2400..2436).collect();
        let started = Instant::now();
        for _ in 0..frames {
            for &index in &visible {
                // The removed per-frame work, verbatim in substance.
                let group = state.items[index].clone();
                let photo = state.previews[index].clone();
                let tip = group.seen.as_ref().map_or_else(
                    || {
                        group
                            .warning
                            .clone()
                            .unwrap_or_else(|| group.primary.path.display().to_string())
                    },
                    |s| s.job_id.clone(),
                );
                let detail = format!("{:.1} MB", group.bytes() as f64 / 1_000_000.);
                let name: gpui::SharedString = group.photo.filename.clone().into();
                let tip: gpui::SharedString = tip.as_str().to_owned().into();
                black_box((&group, &photo, tip, detail, name));
            }
        }
        let before = started.elapsed();
        let started = Instant::now();
        for _ in 0..frames {
            for &index in &visible {
                let cell = state.tile_labels(index);
                black_box((&state.previews[index], cell));
            }
        }
        let after = started.elapsed();
        println!(
            "grid cell data per frame (36 tiles, 5k plan): before {:?}, after {:?}",
            before / frames,
            after / frames
        );
    }

    #[test]
    fn marking_groups_keeps_other_choices_and_refreshes_only_marked_tiles() {
        let mut state = import_fixture();
        let ids: Vec<_> = state.items.iter().map(|g| g.id).collect();
        // The user deselects everything, then checks three tiles.
        for &id in &ids {
            if state.selected.contains(&id) {
                state.toggle(id);
            }
        }
        for &id in &ids[3..6] {
            state.toggle(id);
        }
        state.new_only = true;
        let seen = ingest::store::SeenRecord {
            record_id: 1,
            imported_at: 0,
            destination: None,
            job_id: String::new(),
            matched_by: String::new(),
        };
        let new_before = state.new_count;
        assert!(state.cells.iter().all(|c| c.labels.get().is_none()));
        assert!(state.tile_labels(4).seen_label.is_none());
        assert!(state.cells[4].labels.get().is_some());
        state.committed(vec![(ids[4], seen)]);
        assert_eq!(state.selected, [ids[3], ids[5]].into_iter().collect());
        assert_eq!(state.photos, 2);
        assert_eq!(
            state.timeline_selected.iter().map(|c| c.0).sum::<usize>(),
            2
        );
        assert_eq!(state.new_count, new_before - 1);
        assert!(state.tile_labels(4).seen_label.is_some());
        assert!(state.tile_labels(3).seen_label.is_none());
        assert!(!state.visible.contains(&4));
        assert!(state.plan_due.is_some(), "a mark must trigger a replan");
    }

    #[test]
    fn unchanged_membership_filters_still_apply_to_incoming_batches_and_invalidate_plans() {
        use super::ImportMedia::{All, Photos};
        let mut page = import_fixture();
        let visible = page.visible.clone();
        let selected = page.import_ids();
        let bytes = page.bytes;
        page.expected_plan = Some(page.options());
        page.plan_due = None;
        page.start_when_planned = true;
        page.set_filters(true, Photos);
        assert!(page.expected_plan.is_none() && page.plan_due.is_some());
        assert!(!page.start_when_planned);
        assert_eq!(page.visible, visible);
        assert_eq!(page.import_ids(), selected);
        assert_eq!(page.bytes, bytes);
        let mut clip = page.items[0].clone();
        clip.id = 20;
        clip.kind = "video".into();
        page.append(clip);
        let mut seen = page.items[1].clone();
        seen.id = 21;
        seen.seen = Some(ingest::store::SeenRecord {
            record_id: 1,
            imported_at: 0,
            destination: None,
            job_id: String::new(),
            matched_by: String::new(),
        });
        page.append(seen);
        assert_eq!(page.visible, visible);
        assert_eq!(page.import_ids(), selected);
        assert_eq!(page.bytes, bytes);
        page.set_filters(true, All);
        assert_eq!(page.import_len(), selected.len() + 1);
        assert_eq!(page.import_ids().last(), Some(&20));
        page.set_new_only(false);
        assert_eq!(page.import_len(), selected.len() + 2);
        assert_eq!(page.import_ids().last(), Some(&21));
    }

    #[test]
    fn mixed_import_filters_checks_plans_and_timeline_count_media_groups() {
        use super::ImportMedia::{All, Photos, Videos};
        use super::TimelineRow::{Day, Session};
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        for n in 0..242 {
            std::fs::write(source.join(format!("photo-{n}.bmp")), b"still").unwrap();
        }
        for name in [
            "pair.ARW", "pair.JPG", "pair.XMP", "clip.MOV", "clip.THM", "clip.LRV",
        ] {
            std::fs::write(source.join(name), name).unwrap();
        }
        let catalog = shadowroom::catalog::Catalog::open(&temp.path().join("catalog.db")).unwrap();
        let scan = ingest::scan(&source, &catalog, |_| {}, &ingest::Control::default()).unwrap();
        let clip = scan.groups.iter().find(|g| g.kind == "video").unwrap();
        let clip_id = clip.id;
        let clip_bytes = clip.bytes();
        assert_eq!(clip.files().count(), 3);
        let pair = scan.groups.iter().find(|g| g.companion.is_some()).unwrap();
        assert_eq!(pair.files().count(), 3);
        let mut page = ImportUi::new(&Default::default());
        // The user chooses Videos while batches are still arriving.
        page.append(clip.clone());
        page.set_filters(false, Videos);
        page.scanned(std::sync::Arc::new(scan), 60);
        page.fields[0] = temp.path().join("library").to_string_lossy().into_owned();
        assert_eq!(page.shown_len(), 1);
        assert_eq!((page.photos, page.videos, page.bytes), (0, 1, clip_bytes));
        let options = page.options();
        assert_eq!(options.selected_ids, Some(vec![clip_id]));
        let plan = ingest::plan(page.scan.as_ref().unwrap(), options, Default::default()).unwrap();
        assert_eq!((plan.photos, plan.videos, plan.files), (0, 1, 3));
        assert_eq!(page.timeline_media_count(Session(0, 0), 1), "1 video");
        page.toggle_timeline_row(Day(0));
        assert!(page.import_ids().is_empty());
        page.set_filters(false, All);
        // Hover counts refer to visible groups, including unchecked ones.
        for row in [Day(0), Session(0, 0)] {
            let (checked, total) = page.timeline_row_counts(row);
            assert_eq!((checked, total), (243, 244));
            assert_eq!(
                page.timeline_media_count(row, total),
                "243 photos and 1 video"
            );
        }
        page.set_filters(false, Photos);
        assert_eq!((page.shown_len(), page.import_len()), (243, 243));
        let options = page.options();
        let plan = ingest::plan(page.scan.as_ref().unwrap(), options, Default::default()).unwrap();
        assert_eq!((plan.photos, plan.videos, plan.files), (243, 0, 245));
        assert_eq!(page.timeline_media_count(Day(0), 243), "243 photos");
        page.check_shown(false);
        page.set_filters(true, Videos);
        assert_eq!(page.import_len(), 0);
        page.check_shown(true);
        assert_eq!(page.import_ids(), [clip_id]);
        page.committed(vec![(
            clip_id,
            ingest::store::SeenRecord {
                record_id: 1,
                imported_at: 0,
                destination: None,
                job_id: String::new(),
                matched_by: String::new(),
            },
        )]);
        assert!(page.visible.is_empty());
        assert!(page.timeline_days.is_empty());
        assert_eq!((page.video_count, page.new_videos), (1, 0));
        page.set_new_only(false);
        assert_eq!((page.shown_len(), page.import_len()), (1, 0));
        page.set_filters(false, Photos);
        page.retry_select(vec![clip_id, usize::MAX, clip_id], String::new());
        assert_eq!(page.import_ids(), [clip_id]);
        assert_eq!(page.selected.len(), 1);
        assert_eq!((page.photos, page.videos), (0, 1));
        assert_eq!(page.timeline_row_counts(Day(0)), (1, 244));
        assert_eq!(page.bytes, page.items[page.lookup[&clip_id]].bytes());
        assert!(page.start_when_planned);
    }

    #[test]
    fn new_filter_restores_deleted_photos_to_the_same_session_and_plan() {
        use super::ImportMedia::{All, Videos};
        use super::TimelineRow::Day;
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("card");
        std::fs::create_dir(&source).unwrap();
        for name in ["A.ORF", "A.JPG", "B.MOV", "C.JPG"] {
            std::fs::write(source.join(name), name).unwrap();
        }
        let catalog = shadowroom::catalog::Catalog::open(&temp.path().join("catalog.db")).unwrap();
        let scan = ingest::scan(&source, &catalog, |_| {}, &ingest::Control::default()).unwrap();
        let pair = scan
            .groups
            .iter()
            .find(|g| g.companion.is_some())
            .unwrap()
            .id;
        let clip = scan.groups.iter().find(|g| g.kind == "video").unwrap().id;
        let mut page = ImportUi::new(&Default::default());
        page.scanned(std::sync::Arc::new(scan), 60);
        page.check_shown(false);
        let seen = ingest::store::SeenRecord {
            record_id: 1,
            imported_at: 0,
            destination: Some("/library/wrong/A.ORF".into()),
            job_id: "old".into(),
            matched_by: "capture".into(),
        };
        page.committed(vec![(pair, seen.clone()), (clip, seen.clone())]);
        page.recent.extend([pair, clip]);
        page.progress.phase = super::Phase::Completed;
        page.progress.job_id = seen.job_id.clone();
        page.done_source = Some(page.source.clone());
        page.progress.imported_photos = [(
            1,
            shadowroom::model::SourceIdentity {
                primary: ("/library/wrong.bmp".into(), 1, 8),
                companion: None,
            },
        )]
        .into_iter()
        .collect::<std::collections::HashMap<_, _>>()
        .into();
        page.set_new_only(true);
        assert_eq!((page.shown_len(), page.import_len()), (1, 0));
        page.plan_due = None;
        page.expected_plan = Some(page.options());
        page.seen_changed(vec![(pair, None), (clip, None)]);
        assert!(page.plan_due.is_some() && page.expected_plan.is_none());
        assert_eq!((page.new_count, page.new_videos), (3, 1));
        assert_eq!(page.timeline_row_counts(Day(0)), (2, 3));
        assert_eq!((page.photos, page.videos), (1, 1));
        assert!(page.recent.is_empty());
        assert!(page.done_source.is_none() && page.progress.imported_photos.is_empty());
        assert!(page.tile_labels(page.lookup[&pair]).seen_label.is_none());
        assert_eq!(page.import_ids().len(), 2);
        assert!(page.included(pair) && page.included(clip));
        page.set_filters(true, Videos);
        assert_eq!(page.options().selected_ids, Some(vec![clip]));
        page.seen_changed(vec![(clip, Some(seen.clone()))]);
        assert!(page.visible.is_empty() && page.timeline_days.is_empty());
        assert_eq!((page.new_count, page.new_videos), (2, 0));
        page.set_filters(true, All);
        assert_eq!(page.import_ids(), [pair]);
        page.seen_changed(vec![(pair, Some(seen))]);
        assert_eq!(page.timeline_row_counts(Day(0)), (0, 1));
        assert!(page.import_ids().is_empty());
    }

    #[test]
    fn new_only_filters_sessions_counts_and_the_import_set_and_all_restores_checks() {
        use super::TimelineRow::{Day, Session};
        let mut state = import_fixture();
        let ids: Vec<_> = state.items.iter().map(|g| g.id).collect();
        let session = |day: &str, label: &str, ids: &[usize]| ingest::TimeGroup {
            month: day[..7].into(),
            day: day.into(),
            label: label.into(),
            ids: ids.to_vec(),
        };
        // Fri: 09:45 (all imported before) and 12:30 (one imported); Sat: new.
        state.set_timeline(vec![
            session("2026-11-27", "09:45", &ids[0..4]),
            session("2026-11-27", "12:30", &ids[4..8]),
            session("2026-11-28", "08:00", &ids[8..12]),
        ]);
        let seen = || ingest::store::SeenRecord {
            record_id: 1,
            imported_at: 0,
            destination: None,
            job_id: String::new(),
            matched_by: String::new(),
        };
        state.committed(ids[0..5].iter().map(|&id| (id, seen())).collect());
        // Under All the user checks two imported photos again on purpose.
        state.toggle(ids[0]);
        state.toggle(ids[1]);
        assert_eq!(state.import_len(), 9);
        assert_eq!(state.photos, 9);
        let all_bytes = state.bytes;
        state.plan = None;
        state.plan_due = None;

        state.set_new_only(true);
        // The session with nothing new is gone; the others count new only.
        let sessions: Vec<_> = state
            .timeline_days
            .iter()
            .flat_map(|day| day.sessions.iter().map(|s| s.ids.as_slice()))
            .collect();
        assert_eq!(sessions, [&ids[5..8], &ids[8..12]]);
        let days: Vec<_> = state.timeline_days.iter().map(|d| d.day.as_str()).collect();
        assert_eq!(days, ["2026-11-27", "2026-11-28"]);
        assert_eq!(state.timeline_row_counts(Day(0)), (3, 3));
        assert_eq!(state.timeline_row_counts(Day(1)), (4, 4));
        assert_eq!(state.timeline_selected, [(3, vec![3]), (4, vec![4])]);
        // Grid, counts, size and the import set: new photos only.
        assert_eq!(state.visible.len(), 7);
        assert_eq!((state.shown_len(), state.import_len()), (7, 7));
        assert_eq!((state.photos, state.videos), (7, 0));
        let new_bytes: u64 = state.items[5..].iter().map(|g| g.bytes()).sum();
        assert_eq!(state.bytes, new_bytes);
        assert!(state.bytes < all_bytes);
        assert_eq!(state.import_ids(), ids[5..].to_vec());
        assert_eq!(state.options().selected_ids, Some(ids[5..].to_vec()));
        assert!(
            !state.included(ids[0]),
            "imported photos never import under New"
        );
        assert!(state.plan_due.is_some(), "switching must replan");
        // Uncheck All / Check All touch only the shown photos.
        state.check_shown(false);
        assert_eq!((state.import_len(), state.photos, state.bytes), (0, 0, 0));
        assert!(
            state
                .options()
                .selected_ids
                .is_some_and(|ids| ids.is_empty())
        );
        assert_eq!(state.timeline_selected, [(0, vec![0]), (0, vec![0])]);
        state.check_shown(true);
        assert_eq!(state.import_len(), 7);

        // All again: every session, and the hidden checks are back.
        state.set_new_only(false);
        assert_eq!(state.timeline_days[0].sessions.len(), 2);
        assert_eq!(state.timeline_days[1].sessions.len(), 1);
        assert_eq!(state.timeline_selected, [(5, vec![2, 3]), (4, vec![4])]);
        assert_eq!(state.timeline_row_counts(Day(0)), (5, 8));
        assert_eq!(state.timeline_row_counts(Session(0, 0)), (2, 4));
        assert_eq!(state.visible.len(), 12);
        assert_eq!((state.shown_len(), state.import_len()), (12, 9));
        assert_eq!(state.photos, 9);
        assert!(state.included(ids[0]) && state.included(ids[1]));
    }

    #[test]
    fn marking_under_new_drops_a_session_left_with_nothing_new() {
        let mut state = import_fixture();
        let ids: Vec<_> = state.items.iter().map(|g| g.id).collect();
        state.set_timeline(vec![
            ingest::TimeGroup {
                month: "2026-11".into(),
                day: "2026-11-27".into(),
                label: "09:45".into(),
                ids: ids[..6].to_vec(),
            },
            ingest::TimeGroup {
                month: "2026-11".into(),
                day: "2026-11-27".into(),
                label: "12:30".into(),
                ids: ids[6..].to_vec(),
            },
        ]);
        state.set_new_only(true);
        let seen = ingest::store::SeenRecord {
            record_id: 1,
            imported_at: 0,
            destination: None,
            job_id: String::new(),
            matched_by: String::new(),
        };
        state.committed(ids[..6].iter().map(|&id| (id, seen.clone())).collect());
        assert_eq!(state.timeline_days.len(), 1);
        assert_eq!(state.timeline_days[0].sessions.len(), 1);
        assert_eq!(state.timeline_days[0].sessions[0].ids, ids[6..]);
        assert_eq!(
            state.timeline_row_counts(super::TimelineRow::Day(0)),
            (6, 6)
        );
        assert_eq!(
            (state.shown_len(), state.import_len(), state.photos),
            (6, 6, 6)
        );
        assert_eq!(state.visible.len(), 6);
    }

    #[test]
    fn import_loupe_follows_the_filtered_groups_and_preserves_hidden_checks() {
        let mut page = import_fixture();
        let hidden = page.items[2].id;
        let shown = page.items[3].id;
        let seen = ingest::store::SeenRecord {
            record_id: 1,
            imported_at: 0,
            destination: None,
            job_id: String::new(),
            matched_by: String::new(),
        };
        page.committed(vec![(hidden, seen.clone())]);
        page.toggle(hidden);
        page.set_new_only(true);
        let before = page.selected.clone();
        page.preview_focused(1);
        assert_eq!(page.focused_position(), Some(1));
        page.preview_navigate("right");
        assert_eq!(page.focused, Some(shown));
        assert_eq!(page.selected, before);
        page.toggle_focused();
        assert!(!page.selected.contains(&shown));
        assert!(page.selected.contains(&hidden));
        page.preview_navigate("end");
        page.preview_navigate("right");
        assert_eq!(page.focused_position(), Some(page.shown_len() - 1));
        let last = page.focused.unwrap();
        page.committed(vec![(last, seen)]);
        assert!(page.loupe.is_none(), "New no longer shows that source");
        page.clear_items();
        page.preview_focused(0);
        assert!(page.loupe.is_none());
    }

    #[test]
    fn import_loupe_keeps_the_source_and_texture_ids_when_streamed_tiles_are_sorted() {
        let mut groups = import_fixture().items;
        let mut page = ImportUi::new(&Default::default());
        // Delivered out of capture-time order, with omitted batches in between.
        for i in [8, 10, 5, 1] {
            page.append(groups[i].clone());
        }
        let focused = groups[10].id;
        let preview_id = page.previews[1].id;
        page.preview_focused(1);
        page.toggle_focused();
        groups[10].capture_ms += 1;
        let scan = std::sync::Arc::new(ingest::Scan {
            groups,
            ..Default::default()
        });
        page.scanned(scan.clone(), 60);
        assert!(page.loupe.is_some());
        assert_eq!(page.focused, Some(focused));
        assert_eq!(page.focused_position(), Some(10));
        assert_eq!(page.previews[10].id, preview_id);
        assert!(!page.selected.contains(&focused));
        assert_eq!(page.import_len(), scan.groups.len() - 1);
        for (i, group) in scan.groups.iter().enumerate() {
            assert_eq!(page.items[i].capture_ms, group.capture_ms);
            assert_eq!(page.items[i].id, group.id);
            assert_eq!(page.cells[i].id, group.id);
            assert_eq!(page.previews[i].path, group.photo.path);
            assert_eq!(page.lookup[&group.id], i);
            assert_eq!(page.photo_lookup[&page.previews[i].id], i);
        }
        page.clear_items();
        assert!(page.loupe.is_none());
    }

    #[test]
    fn completing_a_scan_preserves_choices_from_batches_and_defaults_unseen_groups() {
        let fixture = import_fixture();
        let mut groups = fixture.items;
        groups[0].selected = false;
        let mut state = ImportUi::new(&shadowroom::settings::Settings::default());
        state.append(groups[0].clone());
        state.append(groups[1].clone());
        state.toggle(groups[0].id); // explicitly select a default-unselected group
        state.toggle(groups[1].id); // explicitly deselect a default-selected group
        state.scanned(
            std::sync::Arc::new(ingest::Scan {
                groups: groups.clone(),
                ..Default::default()
            }),
            60,
        );
        let expected: std::collections::HashSet<_> = groups
            .iter()
            .filter(|g| g.id == groups[0].id || (g.id != groups[1].id && g.selected))
            .map(|g| g.id)
            .collect();
        assert_eq!(state.selected, expected);
        assert_eq!(state.photos, expected.len());
        assert_eq!(
            state.timeline_selected.iter().map(|c| c.0).sum::<usize>(),
            expected.len()
        );
        assert_eq!(state.cells.len(), state.items.len());
        assert!(!state.scanning());
        assert!(state.plan_due.is_some());
    }

    #[test]
    fn hidden_import_panels_do_not_consume_grid_width() {
        for width in [0., 320., 599., 600., 879., 880., 1280.] {
            let layout = ImportLayout::new(width, 160., 304.);
            assert_eq!(layout.timeline > 0., width >= 880.);
            assert_eq!(layout.destination > 0., width >= 600.);
            let handles = if layout.timeline > 0. {
                IMPORT_RESIZE_HANDLE
            } else {
                0.
            } + if layout.destination > 0. {
                IMPORT_RESIZE_HANDLE
            } else {
                0.
            };
            assert_eq!(
                layout.timeline + layout.destination + layout.grid + handles,
                width
            );
        }
    }

    #[test]
    fn resized_import_panels_leave_room_for_grid_cells_and_gaps() {
        for width in [320., 599., 600., 879., 880., 1024., 1920.] {
            for timeline in [0., 160., 1000.] {
                for destination in [0., 304., 1000.] {
                    let layout = ImportLayout::new(width, timeline, destination);
                    for step in 0..=ui::GRID_SIZE_MAX {
                        let columns = layout.columns(step) as f32;
                        let width = ui::thumbnail_metrics(step, true).0;
                        let cells = columns * width + (columns - 1.) * space::SM;
                        assert!(columns == 1. || cells + 2. * ui::BAR_INSET <= layout.grid);
                        assert!((1..=64).contains(&layout.columns(step)));
                    }
                }
            }
        }
    }
}
