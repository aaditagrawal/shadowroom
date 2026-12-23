//! Catalog actor and bounded background export/grouping work, independent of GPUI.
use crate::{
    catalog::{Catalog, ExportKind, ExportPlan},
    duplicates::{DuplicateJob, DuplicateScanState, ScanPhase},
    grouping::{GroupSamples, GroupingCache, GroupingMode, GroupingOptions},
    indexer::{Drive, IndexEvent, IndexJob, IndexOptions, Indexer, discover_drives},
    model::{Photo, PhotoDecision},
    settings::Settings,
    snapshot::{PhotoDelta, SnapshotBuilder},
};
use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded, unbounded};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// One coalescing wake-up for all producers of visible work. Data stays in
/// the existing channels and slots. A completion before the desktop starts
/// waiting is latched, and no worker holds this lock while waking GPUI.
#[derive(Default, Clone)]
pub struct UiWake(Arc<Mutex<WakeState>>);

#[derive(Default)]
struct WakeState {
    pending: bool,
    waiter: Option<std::task::Waker>,
}

impl UiWake {
    pub fn notify(&self) {
        let waiter = {
            let mut state = self.0.lock().unwrap();
            state.pending = true;
            state.waiter.take()
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }
    /// The desktop runs one poll task. Registering and checking for a
    /// completion must be atomic with respect to all the producers.
    pub fn ready(&self, waker: &std::task::Waker) -> bool {
        let mut state = self.0.lock().unwrap();
        if state.pending {
            true
        } else {
            state.waiter = Some(waker.clone());
            false
        }
    }
    /// Called *before* draining. Work arriving during the drain wakes the
    /// next wait, even if it raced with a timer firing.
    pub fn begin_poll(&self) {
        *self.0.lock().unwrap() = WakeState::default();
    }
}

/// Pending photo changes for the UI; see [`crate::snapshot`].
pub type PhotoSlot = Arc<Mutex<Option<PhotoDelta>>>;
pub type GroupSlot = Arc<Mutex<Option<Vec<Vec<i64>>>>>;

#[derive(Debug)]
pub enum IoCommand {
    Remote(crate::network::RemoteCommand),
    ConnectRemote(String),
    DisconnectRemote(String),
    IndexRemote {
        host: String,
        root: String,
    },
    SyncRemote {
        host: String,
        root: String,
    },
    CancelRemote(String),
    IngestScan(PathBuf),
    IngestScanFolders(Vec<PathBuf>),
    IngestScanCard(PathBuf),
    IngestRefreshSeen,
    IngestPlan(crate::ingest::IngestOptions),
    IngestStart(Arc<crate::ingest::worker::PlanSummary>),
    IngestPause,
    IngestResume,
    IngestCancel,
    IngestClearQueue,
    /// Hold (true) or release the import queue while the app is closing.
    IngestHoldQueue(bool),
    IngestDequeue(PathBuf),
    IngestHistory(usize),
    IngestMarkImported(Vec<usize>),
    Eject(PathBuf),
    Import(PathBuf),
    CancelImport,
    /// Explicit opt-in; an empty ID list scans all nontrashed catalog assets.
    ScanDuplicates {
        id: u64,
        ids: Vec<i64>,
    },
    CancelDuplicates,
    Decisions(Vec<PhotoDecision>),
    /// A frozen, explicitly confirmed local filesystem deletion plan.
    DeleteFiles(crate::deletion::DeletionPlan),
    /// Freeze these photos' files for the Rename dialog, off the actor
    /// thread; answered by [`IoEvent::RenamePrepared`] with `token`.
    PrepareRename {
        token: u64,
        ids: Vec<i64>,
        library_root: PathBuf,
    },
    /// A confirmed batch rename (or its Undo); answered by [`IoEvent::FilesRenamed`].
    RenameFiles(crate::rename::RenamePlan),
    /// Rename a local folder on disk; the catalog follows (`folders.rs`).
    /// `request` is echoed in [`IoEvent::FolderRenamed`].
    RenameFolder {
        request: u64,
        from: PathBuf,
        name: String,
    },
    Hash(i64, u64),
    Settings(Settings),
    Export(PathBuf, bool, Vec<i64>),
    ExportTracked {
        id: u64,
        destination: PathBuf,
        kind: ExportKind,
        ids: Vec<i64>,
    },
    Refresh,
    /// Rescan the library folder and folders opened in place against disk
    /// (sent when the window regains focus; throttled by the actor).
    Reconcile,
    Regroup,
    /// Change grouping for this session when preferences cannot be saved.
    PreviewGrouping(GroupingOptions),
    /// FIFO durability barrier without stopping indexing, exports or the actor.
    Flush(Sender<()>),
    /// FIFO barrier: ack only after earlier decisions/settings, all accepted
    /// exports finish, the export worker joins, and the final catalog flush.
    /// An error drops the ack sender and emits Error; caller must report that.
    Shutdown(Sender<()>),
}

#[derive(Debug)]
pub enum IoEvent {
    Remote(crate::network::HostSnapshot),
    RemoteRemoved(String),
    RemoteProvider(Arc<crate::media::RemotePreviewProvider>),
    Ingest(crate::ingest::worker::Event),
    /// A card was inserted: its mount root and volume identity.
    IngestDetected(PathBuf, String),
    Drives(Vec<Drive>),
    Status(String),
    Error(String),
    Busy(bool),
    /// One successful durable Decisions command (not one photo).
    Saved,
    /// One failed Decisions command; clears one pending-save indication too.
    SaveFailed(String),
    /// Terminal filesystem result, including partial failures and reconciliation.
    FilesDeleted(crate::deletion::DeletionReport),
    RenamePrepared {
        token: u64,
        result: std::result::Result<Arc<crate::rename::RenameSources>, String>,
    },
    /// Terminal rename result: moves in effect and catalog reconciliation.
    FilesRenamed(crate::rename::RenameReport),
    /// Terminal result of one [`IoCommand::RenameFolder`].
    FolderRenamed {
        request: u64,
        result: std::result::Result<crate::folders::FolderRename, String>,
    },
    /// Exact normalized snapshot successfully persisted by the preferences writer.
    PreferencesSaved(Settings),
    /// Pending preferences remain queued for retry; this never acknowledges durability.
    PreferencesFailed(String),
    DuplicateScan(DuplicateScanState),
    ExportJob {
        id: u64,
        state: JobState,
        completed: usize,
        error: Option<String>,
    },
}

/// Lifecycle of one tracked export: `Queued ─▶ Running ─▶ Completed | Failed`
/// (admission failures go straight to `Failed`). Serialized in lowercase for
/// the automation API.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Completed,
    Failed,
}
impl JobState {
    /// The job still holds work that a clean shutdown must wait for.
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(1);
/// Minimum spacing of full library reconciliations (launch, focus, drives).
const RECONCILE_INTERVAL: Duration = Duration::from_secs(3);
const SETTINGS_DEBOUNCE: Duration = Duration::from_millis(750);
const HASH_DEBOUNCE: Duration = Duration::from_millis(300);
const HASH_BATCH: usize = 32;
const GROUP_DEBOUNCE: Duration = Duration::from_millis(350);
const TELEMETRY_LIMIT: usize = 128;
const COMMAND_CAPACITY: usize = 1024;

/// Keep the first requested order even when a watcher and a focus change
/// both enqueue thousands of the same folders.
#[derive(Default)]
struct PendingRoots {
    queue: VecDeque<PathBuf>,
    pending: HashSet<PathBuf>,
}

impl PendingRoots {
    fn push_back(&mut self, path: PathBuf) {
        if self.pending.insert(path.clone()) {
            self.queue.push_back(path);
        }
    }
    fn pop_front(&mut self) -> Option<PathBuf> {
        let root = self.queue.pop_front()?;
        self.pending.remove(&root);
        Some(root)
    }
    fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
    fn clear(&mut self) {
        self.queue.clear();
        self.pending.clear();
    }
}

type Exporter = Arc<dyn Fn(ExportPlan) -> Result<usize> + Send + Sync>;
type PreferenceWriter = Arc<dyn Fn(&Settings) -> Result<()> + Send + Sync>;

/// A single replaceable photo snapshot and grouping result are shared with the
/// UI. Consume each with `try_lock().ok().and_then(|mut slot| slot.take())` once
/// per poll. Drain save acknowledgements first; defer photos while UI decisions
/// remain pending so an older snapshot cannot undo an optimistic local decision.
///
/// Folders indexed in place are reconciled with disk; the configured library
/// folder is reconciled too only by [`start_desktop_io`].
pub fn start_io(
    data: PathBuf,
    initial: Settings,
    import: Option<PathBuf>,
) -> (Sender<IoCommand>, Receiver<IoEvent>, PhotoSlot, GroupSlot) {
    start_io_with_exporter(
        data,
        initial,
        import,
        Arc::new(ExportPlan::execute),
        Arc::new(Settings::save_default),
    )
}

/// [`start_io`] for the desktop app: the library folder
/// (`Settings::ingest_library_root`) is also scanned on launch, on focus and
/// when it changes, so whatever it holds on disk is the library.
pub fn start_desktop_io(
    data: PathBuf,
    initial: Settings,
    import: Option<PathBuf>,
    ready: UiWake,
) -> (Sender<IoCommand>, Receiver<IoEvent>, PhotoSlot, GroupSlot) {
    DesktopCatalog::prepare(data).start(initial, import, ready)
}

type Launch = (Settings, Option<PathBuf>, UiWake);

/// Open an existing catalog while the desktop initializes its graphics
/// device and fonts. The owner must already hold the catalog lease. Wait
/// for the window's settings and recovery journal before creating a new
/// profile or starting any scanners, imports or other services.
pub struct DesktopCatalog {
    launch: Sender<Launch>,
    commands: Sender<IoCommand>,
    events: Receiver<IoEvent>,
    photos: PhotoSlot,
    groups: GroupSlot,
}

impl DesktopCatalog {
    pub fn prepare(data: PathBuf) -> Self {
        prepare_catalog(
            data,
            Arc::new(ExportPlan::execute),
            Arc::new(Settings::save_default),
            true,
        )
    }

    /// Hand off without waiting for disk. An open failure is already on
    /// the event channel if the catalog worker has exited.
    pub fn start(
        self,
        settings: Settings,
        import: Option<PathBuf>,
        ready: UiWake,
    ) -> (Sender<IoCommand>, Receiver<IoEvent>, PhotoSlot, GroupSlot) {
        let _ = self.launch.send((settings, import, ready));
        (self.commands, self.events, self.photos, self.groups)
    }
}

fn start_io_with_exporter(
    data: PathBuf,
    initial: Settings,
    import: Option<PathBuf>,
    exporter: Exporter,
    preferences: PreferenceWriter,
) -> (Sender<IoCommand>, Receiver<IoEvent>, PhotoSlot, GroupSlot) {
    spawn_catalog(
        data,
        initial,
        import,
        exporter,
        preferences,
        false,
        UiWake::default(),
    )
}

fn spawn_catalog(
    data: PathBuf,
    initial: Settings,
    import: Option<PathBuf>,
    exporter: Exporter,
    preferences: PreferenceWriter,
    library: bool,
    ready: UiWake,
) -> (Sender<IoCommand>, Receiver<IoEvent>, PhotoSlot, GroupSlot) {
    prepare_catalog(data, exporter, preferences, library).start(initial, import, ready)
}

fn prepare_catalog(
    data: PathBuf,
    exporter: Exporter,
    preferences: PreferenceWriter,
    library: bool,
) -> DesktopCatalog {
    let (launch, configuration) = bounded(1);
    let (commands, incoming) = bounded(COMMAND_CAPACITY);
    // Only reliable lightweight acknowledgements/errors can exceed the telemetry
    // cap. Never block the decision writer on a paused/destroyed UI receiver.
    let (events, outgoing) = unbounded();
    let photos: PhotoSlot = Arc::new(Mutex::new(None));
    let groups: GroupSlot = Arc::new(Mutex::new(None));
    let photo_output = photos.clone();
    let group_output = groups.clone();
    thread::Builder::new()
        .name("shadowroom-catalog".into())
        .spawn(move || {
            run_catalog(
                data,
                configuration,
                incoming,
                events,
                photo_output,
                group_output,
                exporter,
                preferences,
                library,
            )
        })
        .expect("Start catalog worker");
    DesktopCatalog {
        launch,
        commands,
        events: outgoing,
        photos,
        groups,
    }
}

struct ExportRequest {
    id: Option<u64>,
    plan: ExportPlan,
    destination: PathBuf,
    kind: ExportKind,
}

/// The desktop's read-only import checks use the same database as the actor.
pub const CATALOG_FILE: &str = "catalog.sqlite3";

fn run_catalog(
    data: PathBuf,
    configuration: Receiver<Launch>,
    commands: Receiver<IoCommand>,
    events: Sender<IoEvent>,
    photos: PhotoSlot,
    groups: GroupSlot,
    exporter: Exporter,
    preferences_writer: PreferenceWriter,
    reconcile_library: bool,
) {
    let path = data.join(CATALOG_FILE);
    // First-run detection checks for a pre-existing database. Never race
    // that check by creating the file before the window is ready.
    let configured = if path.is_file() {
        None
    } else {
        let Ok(launch) = configuration.recv() else {
            return;
        };
        Some(launch)
    };
    let catalog = match Catalog::open(&path) {
        Ok(catalog) => catalog,
        Err(error) => {
            reliable(
                &events,
                IoEvent::Error(format!("Catalog could not open: {error:#}")),
            );
            return;
        }
    };
    let mut snapshots = SnapshotBuilder::default();
    let first = snapshots.refresh(&catalog, &HashMap::new());
    let Some((mut settings, import, ready)) = configured.or_else(|| configuration.recv().ok())
    else {
        return;
    };
    settings.normalize();
    let (remote_changed, remote_changes) = bounded(1);
    let mut network = match crate::network::RemoteService::new(
        data.clone(),
        catalog.clone(),
        events.clone(),
        // Kept here too, so that a stopped service cannot spin the receiver.
        remote_changed.clone(),
        settings.remote_cache_bytes(),
    ) {
        Ok(service) => Some(service),
        Err(error) => {
            reliable(
                &events,
                IoEvent::Error(format!("Network service: {error:#}")),
            );
            None
        }
    };
    // Queue the remote preview provider before publishing any remote rows.
    match first {
        Ok(first) => replace(&photos, first.delta),
        Err(error) => reliable(&events, IoEvent::Error(format!("Read catalog: {error:#}"))),
    }
    ready.notify();
    let grouping = GroupWorker::start_with_wake(groups, grouping_options(&settings), ready.clone());
    grouping.photos(snapshots.photos());
    // Unlike streaming changes from remote hosts, this signal follows the
    // import's terminal reconciliation. Never make Cull wait for the timer.
    // Keep a sender here so a stopped worker cannot spin the receiver.
    let (ingest_changed, ingest_changes) = bounded(1);
    let ingest = crate::ingest::worker::Worker::start_with_wake(
        catalog.clone(),
        events.clone(),
        ingest_changed.clone(),
        ready.clone(),
    );
    let refresh_seen = |removed| {
        if let Err(error) = ingest.send(crate::ingest::worker::Command::RefreshSeen(removed)) {
            reliable(
                &events,
                IoEvent::Error(format!("Refresh imported photos: {error:#}")),
            );
        }
    };
    let (exports, export_work) = bounded::<ExportRequest>(1);
    let (export_finished, export_completions) = unbounded::<()>();
    let export_events = events.clone();
    let export_ready = ready.clone();
    // Accepted exports drain gracefully. Their immutable input snapshots never
    // hold the catalog connection, including while Shutdown waits for completion.
    let export_worker = thread::Builder::new()
        .name("shadowroom-export".into())
        .spawn(move || {
            while let Ok(request) = export_work.recv() {
                export_job(&export_events, request.id, JobState::Running, 0, None);
                if request.id.is_some() {
                    export_ready.notify();
                }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    exporter(request.plan)
                }))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Export worker panicked")));
                reliable(
                    &export_events,
                    match result {
                        Ok(count) => {
                            export_job(
                                &export_events,
                                request.id,
                                JobState::Completed,
                                count,
                                None,
                            );
                            IoEvent::Status(format!(
                                "Exported {} to {}",
                                if request.kind.copies_originals() {
                                    self::count(count as u64, "file", "files")
                                } else {
                                    self::count(count as u64, "sidecar", "sidecars")
                                },
                                request.destination.display()
                            ))
                        }
                        Err(error) => {
                            let completed = error
                                .downcast_ref::<crate::catalog::ExportFailure>()
                                .map_or(0, |failure| failure.completed);
                            export_job(
                                &export_events,
                                request.id,
                                JobState::Failed,
                                completed,
                                Some(format!("{error:#}")),
                            );
                            IoEvent::Error(format!("Export: {error:#}"))
                        }
                    },
                );
                // Terminal events precede this private completion, so Shutdown
                // cannot acknowledge a job whose outcome has not been reported.
                let _ = export_finished.send(());
                export_ready.notify();
            }
        })
        .expect("Start export worker");

    let (drive_stopped, mut drive_wake) = std::io::pipe().expect("Create drive discovery signal");
    let drive_slot = Arc::new(Mutex::new(None));
    let drive_output = drive_slot.clone();
    // As for `ingest_changed`, the sender kept here outlives the worker.
    let (drives_found, drive_changes) = bounded(1);
    let drives_changed = drives_found.clone();
    thread::Builder::new()
        .name("shadowroom-drives".into())
        .spawn(move || {
            let mut watch = MountWatch::new(drive_stopped);
            let mut known = None;
            let mut wake = DriveWake::Asked;
            while wake != DriveWake::Stopped {
                let drives = discover_drives();
                // A label or camera folder can appear on a mounted drive
                // without another mount event.
                let again = if wake == DriveWake::Mounts {
                    Some(Duration::from_secs(1))
                } else if watch.mounts.is_none() || !drives.is_empty() {
                    Some(Duration::from_secs(5))
                } else {
                    None
                };
                if wake == DriveWake::Asked || known.as_ref() != Some(&drives) {
                    known = Some(drives.clone());
                    replace(&drive_output, drives);
                    let _ = drives_changed.try_send(());
                }
                wake = watch.wait(again);
            }
        })
        .expect("Start drive discovery worker");

    let mut last_snapshot = Instant::now();
    let mut pending_settings = None;
    let mut settings_at = Instant::now();
    let mut pending_hashes = HashMap::<i64, u64>::new();
    let mut hashes_at = Instant::now();
    let mut hash_retry_at = Instant::now();
    let mut job: Option<IndexJob> = None;
    let mut roots = PendingRoots::default();
    if let Some(path) = import {
        roots.push_back(path);
    }
    let mut seen_drives = HashSet::new();
    let mut index_dirty = false;
    let mut indexed_seen = 0;
    let mut terminal_progress = false;
    let mut refresh_needed = false;
    let mut status = None;
    let mut busy = None;
    let mut pending_drives = None;
    // Forward only actual changes, so an idle window is not repainted for an
    // identical list.
    let mut published_drives: Option<Vec<Drive>> = None;
    let mut shutdown = Vec::<Sender<()>>::new();
    let mut active_exports = 0usize;
    let mut duplicate_job: Option<DuplicateJob> = None;
    let no_scan = crossbeam_channel::never();
    let no_index = crossbeam_channel::never();
    // Disk is the source of truth: reconcile the library on launch, on focus
    // and when the watcher reports changes. These background scans are quiet
    // (no status or busy indication) and give way to user-requested work.
    let mut watcher = crate::library::Watcher::new();
    let mut library_roots: Vec<PathBuf> = Vec::new();
    let mut reconcile_requested = true;
    let mut reconcile_at: Option<Instant> = None;
    let mut reconcile_queue = PendingRoots::default();
    let mut job_quiet = false;

    'actor: loop {
        if remote_changes.try_recv().is_ok() {
            refresh_needed = true;
        }
        // Timer-driven work (debounces, index/duplicate/export progress, pending
        // telemetry, shutdown) needs the 25 ms tick; commands always wake at once.
        let idle = job.is_none()
            && roots.is_empty()
            && duplicate_job.is_none()
            && pending_settings.is_none()
            && pending_hashes.is_empty()
            && !index_dirty
            && !refresh_needed
            && active_exports == 0
            && shutdown.is_empty()
            && status.is_none()
            && busy.is_none()
            && pending_drives.is_none();
        // Settling and postponed library scans have no signal of their own.
        // Everything else an idle actor waits for wakes the select below.
        let postponed =
            reconcile_requested || !reconcile_queue.pending.is_empty() || watcher.pending();
        let wait = match (idle, postponed) {
            (true, false) => IDLE_WAKE,
            (true, true) => Duration::from_millis(250),
            _ => Duration::from_millis(25),
        };
        // Wake on index events too. Waiting for the tick once per small
        // directory used to add 25 ms per root during reconciliation.
        let completion = duplicate_job
            .as_ref()
            .map_or(&no_scan, DuplicateJob::completion);
        let index_events = job.as_ref().map_or(&no_index, |job| &job.events);
        let mut first_index = None;
        let mut import_finished = false;
        let first = crossbeam_channel::select_biased! {
            recv(commands) -> command => match command {
                Ok(command) => Some(command),
                Err(_) => break,
            },
            recv(completion) -> _ => None,
            recv(ingest_changes) -> _ => {
                import_finished = true;
                None
            },
            recv(index_events) -> event => {
                first_index = event.ok();
                None
            },
            recv(remote_changes) -> _ => {
                refresh_needed = true;
                None
            },
            recv(drive_changes) -> _ => None,
            recv(watcher.changes()) -> _ => None,
            default(wait) => None,
        };
        // Drain a finite batch so indexing and settings debouncing still progress.
        let mut batch: VecDeque<_> = first
            .into_iter()
            .chain(commands.try_iter())
            .take(128)
            .collect();
        while let Some(command) = batch.pop_front() {
            let command = match command {
                IoCommand::ConnectRemote(host) => {
                    IoCommand::Remote(crate::network::RemoteCommand::Connect(host))
                }
                IoCommand::DisconnectRemote(host) => {
                    IoCommand::Remote(crate::network::RemoteCommand::Disconnect(host))
                }
                IoCommand::IndexRemote { host, root } => {
                    IoCommand::Remote(crate::network::RemoteCommand::Index { host, root })
                }
                IoCommand::SyncRemote { host, root } => {
                    IoCommand::Remote(crate::network::RemoteCommand::Sync { host, root })
                }
                IoCommand::CancelRemote(host) => {
                    IoCommand::Remote(crate::network::RemoteCommand::Cancel(host))
                }
                command => command,
            };
            if job_quiet
                && matches!(
                    &command,
                    IoCommand::DeleteFiles(_)
                        | IoCommand::RenameFolder { .. }
                        | IoCommand::RenameFiles(_)
                )
            {
                // A background reconcile never blocks a file operation: stop
                // it now and rescan once the operation has finished.
                if let Some(index) = job.take() {
                    index.cancel();
                    let _ = index.join();
                }
                job_quiet = false;
                refresh_needed = true;
                reconcile_requested = true;
                reconcile_at = None;
            }
            match command {
                IoCommand::ConnectRemote(_)
                | IoCommand::DisconnectRemote(_)
                | IoCommand::IndexRemote { .. }
                | IoCommand::SyncRemote { .. }
                | IoCommand::CancelRemote(_) => unreachable!("remote command normalized"),
                IoCommand::Remote(command) => {
                    let result = network
                        .as_mut()
                        .ok_or_else(|| anyhow::anyhow!("Network service unavailable"))
                        .and_then(|service| service.command(command));
                    if let Err(error) = result {
                        reliable(&events, IoEvent::Error(format!("Network: {error:#}")));
                    }
                }
                IoCommand::IngestScan(_)
                | IoCommand::IngestScanCard(_)
                | IoCommand::IngestScanFolders(_)
                | IoCommand::IngestPlan(_)
                | IoCommand::IngestStart(_)
                | IoCommand::IngestPause
                | IoCommand::IngestResume
                | IoCommand::IngestCancel
                | IoCommand::IngestClearQueue
                | IoCommand::IngestHoldQueue(_)
                | IoCommand::IngestDequeue(_)
                | IoCommand::IngestHistory(_)
                | IoCommand::IngestMarkImported(_)
                | IoCommand::Eject(_) => {
                    use crate::ingest::worker::Command as Ingest;
                    let request = match command {
                        IoCommand::IngestScan(path) => Ingest::Scan { path, auto: None },
                        IoCommand::IngestScanCard(path) => Ingest::ScanCard { path, auto: None },
                        IoCommand::IngestScanFolders(paths) => Ingest::ScanFolders(paths),
                        IoCommand::IngestPlan(options) => Ingest::Plan(options),
                        IoCommand::IngestStart(plan) => Ingest::StartReviewed(plan),
                        IoCommand::IngestPause => Ingest::Pause,
                        IoCommand::IngestResume => Ingest::Resume,
                        IoCommand::IngestCancel => Ingest::Cancel,
                        IoCommand::IngestClearQueue => Ingest::ClearQueue,
                        IoCommand::IngestHoldQueue(hold) => Ingest::HoldQueue(hold),
                        IoCommand::IngestDequeue(source) => Ingest::Dequeue(source),
                        IoCommand::IngestHistory(limit) => Ingest::History(limit),
                        IoCommand::IngestMarkImported(ids) => Ingest::MarkImported(ids),
                        IoCommand::Eject(path) => Ingest::Eject(path),
                        _ => unreachable!(),
                    };
                    if let Err(error) = ingest.send(request) {
                        // Routed to the Import view so a scan or queued start never
                        // waits forever for a command the worker never received.
                        reliable(
                            &events,
                            IoEvent::Ingest(crate::ingest::worker::Event::Error(format!(
                                "{error:#}"
                            ))),
                        );
                    }
                }
                IoCommand::IngestRefreshSeen => refresh_seen(None),
                IoCommand::Import(path) => roots.push_back(path),
                IoCommand::CancelImport => {
                    roots.clear();
                    if let Some(index) = &job {
                        index.cancel();
                        status = Some("Stopping folder indexing…".into());
                    }
                }
                IoCommand::ScanDuplicates { id, mut ids } => {
                    let result = (|| -> Result<DuplicateJob> {
                        if !shutdown.is_empty() {
                            anyhow::bail!("The app is closing");
                        }
                        if duplicate_job.is_some() {
                            anyhow::bail!(
                                "A duplicate scan is already active; cancel it before starting another"
                            );
                        }
                        let snapshot = if ids.is_empty() {
                            catalog.photos()?
                        } else {
                            ids.sort_unstable();
                            ids.dedup();
                            let selected = catalog.photos_by_id(&ids)?;
                            if selected.len() != ids.len() {
                                anyhow::bail!("Duplicate scan contains an unknown photo ID");
                            }
                            selected
                        };
                        for photo in &snapshot {
                            photo.require_local("Duplicate scanning")?;
                        }
                        DuplicateJob::start(id, snapshot, catalog.path().into())
                    })();
                    match result {
                        Ok(job) => duplicate_job = Some(job),
                        Err(error) => {
                            reliable(
                                &events,
                                IoEvent::DuplicateScan(DuplicateScanState {
                                    id,
                                    phase: ScanPhase::Failed,
                                    errors: vec![format!("{error:#}")],
                                    ..Default::default()
                                }),
                            );
                            ready.notify();
                        }
                    }
                }
                IoCommand::CancelDuplicates => {
                    if let Some(job) = &duplicate_job {
                        job.cancel();
                    }
                }
                IoCommand::Decisions(decisions) => {
                    // Group commit: decisions queued behind one ~20 ms fsync share
                    // the next one. Only an adjacent run is merged, so every other
                    // command still observes exactly the decisions sent before it.
                    let mut run = vec![decisions];
                    while let Some(IoCommand::Decisions(_)) = batch.front() {
                        let Some(IoCommand::Decisions(next)) = batch.pop_front() else {
                            unreachable!()
                        };
                        run.push(next);
                    }
                    let results = save_decision_run(&catalog, &run);
                    // Invalidate before acknowledging: a queued pre-decision
                    // snapshot must never replace newly acknowledged UI state.
                    // The UI already applied these decisions. A discarded
                    // snapshot may also carry unrelated changes to resend.
                    if let Some(delta) = take(&photos) {
                        snapshots.withdraw(&delta);
                        refresh_needed = true;
                    }
                    // Only Trash changes the set of photos that can be grouped.
                    // Refresh before the next command (possibly a request to
                    // group a just-restored photo) and include pending hashes.
                    if run.iter().zip(&results).any(|(decisions, result)| {
                        result.is_ok() && decisions.iter().any(|d| snapshots.changes_membership(d))
                    }) {
                        publish_with_hashes(
                            &mut snapshots,
                            &catalog,
                            &photos,
                            &grouping,
                            &events,
                            &pending_hashes,
                        );
                    }
                    for result in results {
                        match result {
                            Ok(()) => reliable(&events, IoEvent::Saved),
                            Err(error) => reliable(
                                &events,
                                IoEvent::SaveFailed(format!("Decision was not saved: {error:#}")),
                            ),
                        }
                    }
                    // A whole adjacent run shares one foreground wake, after
                    // the catalog and each FIFO acknowledgement are ready.
                    ready.notify();
                }
                IoCommand::DeleteFiles(plan) => {
                    let ready = (|| -> Result<()> {
                        anyhow::ensure!(shutdown.is_empty(), "The app is closing");
                        anyhow::ensure!(
                            job.is_none() && roots.is_empty(),
                            "Wait for folder indexing before deleting files"
                        );
                        anyhow::ensure!(
                            !ingest.is_busy(),
                            "Wait for import work (including paused imports) before deleting files"
                        );
                        anyhow::ensure!(
                            active_exports == 0,
                            "Wait for exports before deleting files"
                        );
                        anyhow::ensure!(
                            duplicate_job.is_none(),
                            "Wait for duplicate scanning before deleting files"
                        );
                        flush_hashes(&catalog, &mut pending_hashes)?;
                        flush_preferences(
                            &preferences_writer,
                            &mut pending_settings,
                            &events,
                            &ready,
                        )?;
                        catalog
                            .flush()
                            .context("Save catalog before deleting files")?;
                        Ok(())
                    })();
                    let mut report = match ready {
                        Ok(()) => plan.execute(),
                        Err(error) => plan.failure_report(format!("No files changed: {error:#}")),
                    };
                    let removed = report.removed_catalog_paths();
                    if !removed.is_empty() {
                        if let Err(error) = catalog.reconcile_deleted_files(&removed) {
                            report.catalog_error = Some(format!(
                                "Files were removed, but catalog reconciliation failed: {error:#}. Refresh the source folder before continuing."
                            ));
                        }
                        // An old pre-delete snapshot must not resurrect a removed
                        // file or companion while the current snapshot publishes.
                        if let Some(delta) = take(&photos) {
                            snapshots.withdraw(&delta);
                        }
                        // Include partial successes. The worker rechecks actual
                        // destinations without rereading the source card.
                        refresh_seen(Some(removed));
                        refresh_needed = true;
                        last_snapshot = Instant::now() - SNAPSHOT_INTERVAL;
                    }
                    reliable(&events, IoEvent::FilesDeleted(report));
                }
                IoCommand::PrepareRename {
                    token,
                    ids,
                    library_root,
                } => {
                    // EXIF and folder reads stay off the actor; the plan is
                    // revalidated against disk when it executes.
                    let (catalog, sender) = (catalog.clone(), events.clone());
                    let prepared = ready.clone();
                    let spawned = thread::Builder::new()
                        .name("shadowroom-rename-prepare".into())
                        .spawn(move || {
                            let result = (|| -> Result<crate::rename::RenameSources> {
                                let photos = catalog.rename_candidates(&ids)?;
                                anyhow::ensure!(
                                    photos.len() == ids.len(),
                                    "Some selected photos are no longer in the catalog"
                                );
                                let mut roots = catalog.source_roots()?;
                                roots.push(library_root);
                                crate::rename::prepare_for_preview(&photos, &roots)
                            })();
                            reliable(
                                &sender,
                                IoEvent::RenamePrepared {
                                    token,
                                    result: result.map(Arc::new).map_err(|e| format!("{e:#}")),
                                },
                            );
                            prepared.notify();
                        });
                    if let Err(error) = spawned {
                        reliable(
                            &events,
                            IoEvent::RenamePrepared {
                                token,
                                result: Err(format!("Start rename preparation: {error}")),
                            },
                        );
                        ready.notify();
                    }
                }
                IoCommand::RenameFiles(plan) => {
                    let ready = (|| -> Result<()> {
                        anyhow::ensure!(shutdown.is_empty(), "The app is closing");
                        anyhow::ensure!(
                            job.is_none() && roots.is_empty(),
                            "Wait for folder indexing before renaming files"
                        );
                        anyhow::ensure!(
                            !ingest.is_busy(),
                            "Wait for import work (including paused imports) before renaming files"
                        );
                        anyhow::ensure!(
                            active_exports == 0,
                            "Wait for exports before renaming files"
                        );
                        anyhow::ensure!(
                            duplicate_job.is_none(),
                            "Wait for duplicate scanning before renaming files"
                        );
                        flush_hashes(&catalog, &mut pending_hashes)?;
                        catalog
                            .flush()
                            .context("Save catalog before renaming files")?;
                        Ok(())
                    })();
                    let mut report = match ready {
                        Ok(()) => plan.execute(),
                        Err(error) => crate::rename::RenameReport {
                            undo: plan.undo,
                            error: Some(format!("No files were renamed: {error:#}")),
                            ..Default::default()
                        },
                    };
                    if !report.completed.is_empty() {
                        if let Err(error) = catalog.relocate_files(&report.catalog_moves()) {
                            report.catalog_error = Some(format!(
                                "Files were renamed, but the catalog could not follow: {error:#}. Refresh the folder before continuing."
                            ));
                        }
                        // A pre-rename snapshot must not bring back old names.
                        if let Some(delta) = take(&photos) {
                            snapshots.withdraw(&delta);
                        }
                        refresh_needed = true;
                        last_snapshot = Instant::now() - SNAPSHOT_INTERVAL;
                    }
                    reliable(&events, IoEvent::FilesRenamed(report));
                }
                IoCommand::RenameFolder {
                    request,
                    from,
                    name,
                } => {
                    let result = (|| -> Result<crate::folders::FolderRename> {
                        anyhow::ensure!(shutdown.is_empty(), "The app is closing");
                        anyhow::ensure!(
                            job.is_none() && roots.is_empty(),
                            "Wait for folder indexing before renaming folders"
                        );
                        anyhow::ensure!(
                            !ingest.is_busy(),
                            "Wait for import work (including paused imports) before renaming folders"
                        );
                        anyhow::ensure!(
                            active_exports == 0,
                            "Wait for exports before renaming folders"
                        );
                        anyhow::ensure!(
                            duplicate_job.is_none(),
                            "Wait for duplicate scanning before renaming folders"
                        );
                        flush_hashes(&catalog, &mut pending_hashes)?;
                        catalog.rename_folder(&from, &name)
                    })();
                    if result.as_ref().is_ok_and(|renamed| renamed.photos > 0) {
                        // A queued pre-rename snapshot must not move photos back.
                        if let Some(delta) = take(&photos) {
                            snapshots.withdraw(&delta);
                        }
                        refresh_needed = true;
                        last_snapshot = Instant::now() - SNAPSHOT_INTERVAL;
                    }
                    reliable(
                        &events,
                        IoEvent::FolderRenamed {
                            request,
                            result: result.map_err(|error| format!("{error:#}")),
                        },
                    );
                }
                IoCommand::Hash(id, hash) => {
                    if pending_hashes.is_empty() {
                        hashes_at = Instant::now();
                    }
                    pending_hashes.insert(id, hash);
                    grouping.hash(id, hash);
                }
                IoCommand::Settings(mut next) => {
                    next.normalize();
                    if next.auto_discover_drives && !settings.auto_discover_drives {
                        seen_drives.clear();
                        let _ = drive_wake.write_all(&[0]);
                    }
                    if next.ingest_library_root != settings.ingest_library_root {
                        reconcile_requested = true;
                    }
                    if grouping_options(&next) != grouping_options(&settings) {
                        grouping.configure(grouping_options(&next), snapshots.photos());
                    }
                    if next.remote_cache_bytes() != settings.remote_cache_bytes()
                        && let Some(network) = &network
                    {
                        if let Err(error) = network.set_cache_budget(next.remote_cache_bytes()) {
                            reliable(
                                &events,
                                IoEvent::Error(format!("Remote cache budget: {error:#}")),
                            );
                        }
                    }
                    settings = next.clone();
                    pending_settings = Some(next);
                    settings_at = Instant::now();
                }
                IoCommand::Export(destination, picks, ids) => {
                    if queue_export(
                        &catalog,
                        &exports,
                        &events,
                        None,
                        destination,
                        ExportKind::from_picks(picks),
                        ids,
                        &settings.export_video_folder,
                        shutdown.is_empty(),
                    ) {
                        active_exports += 1;
                    } else {
                        ready.notify();
                    }
                }
                IoCommand::ExportTracked {
                    id,
                    destination,
                    kind,
                    ids,
                } => {
                    if queue_export(
                        &catalog,
                        &exports,
                        &events,
                        Some(id),
                        destination,
                        kind,
                        ids,
                        &settings.export_video_folder,
                        shutdown.is_empty(),
                    ) {
                        active_exports += 1;
                    } else {
                        ready.notify();
                    }
                }
                IoCommand::Refresh => {
                    refresh_needed = true;
                    refresh_seen(None);
                    last_snapshot = Instant::now() - SNAPSHOT_INTERVAL;
                }
                IoCommand::Reconcile => reconcile_requested = true,
                IoCommand::Regroup => {
                    grouping.configure(grouping_options(&settings), snapshots.photos())
                }
                IoCommand::PreviewGrouping(options) => {
                    grouping.configure(options, snapshots.photos())
                }
                IoCommand::Flush(ack) => {
                    let hash_result = flush_hashes(&catalog, &mut pending_hashes);
                    let settings_result = flush_preferences(
                        &preferences_writer,
                        &mut pending_settings,
                        &events,
                        &ready,
                    );
                    let catalog_result = catalog.flush();
                    match hash_result.and(settings_result).and(catalog_result) {
                        Ok(()) => {
                            let _ = ack.send(());
                        }
                        Err(error) => {
                            reliable(&events, IoEvent::Error(format!("Flush failed: {error:#}")))
                        }
                    }
                }
                IoCommand::Shutdown(ack) => {
                    // A failed close must leave queued preferences/hashes and a
                    // live actor available for the user's retry.
                    let hash_result = flush_hashes(&catalog, &mut pending_hashes);
                    let settings_result = flush_preferences(
                        &preferences_writer,
                        &mut pending_settings,
                        &events,
                        &ready,
                    );
                    let catalog_result = catalog.flush();
                    match hash_result.and(settings_result).and(catalog_result) {
                        Ok(()) => {
                            shutdown.push(ack);
                            roots.clear();
                            reconcile_queue.clear();
                            if let Some(job) = &duplicate_job {
                                job.cancel();
                            }
                            if let Some(index) = &job {
                                index.cancel();
                            }
                        }
                        Err(error) => reliable(
                            &events,
                            IoEvent::Error(format!("Shutdown flush failed: {error:#}")),
                        ),
                    }
                }
            }
        }

        if let Some(job) = &duplicate_job {
            let mut finished = job.is_finished();
            if let Some(state) = job.take_update() {
                finished |= !state.phase.is_active();
                if state.phase != ScanPhase::Running || events.len() < TELEMETRY_LIMIT {
                    reliable(&events, IoEvent::DuplicateScan(state));
                    ready.notify();
                }
            }
            if finished && let Err(error) = duplicate_job.take().unwrap().join() {
                reliable(
                    &events,
                    IoEvent::Error(format!("Duplicate scan: {error:#}")),
                );
                ready.notify();
            }
        }
        for () in export_completions.try_iter() {
            active_exports = active_exports.saturating_sub(1);
        }
        if !shutdown.is_empty() && active_exports == 0 && duplicate_job.is_none() {
            // Decisions/settings received during the export wait also need a
            // retryable barrier before any worker channels are closed.
            let hash_result = flush_hashes(&catalog, &mut pending_hashes);
            let settings_result =
                flush_preferences(&preferences_writer, &mut pending_settings, &events, &ready);
            let catalog_result = catalog.flush();
            if let Err(error) = hash_result.and(settings_result).and(catalog_result) {
                reliable(
                    &events,
                    IoEvent::Error(format!("Shutdown flush failed: {error:#}")),
                );
                shutdown.clear();
            } else {
                break 'actor;
            }
        }

        // Metadata never inserts an fsync ahead of already queued decisions.
        if !pending_hashes.is_empty()
            && commands.is_empty()
            && Instant::now() >= hash_retry_at
            && (pending_hashes.len() >= HASH_BATCH || hashes_at.elapsed() >= HASH_DEBOUNCE)
        {
            if let Err(error) = flush_hashes(&catalog, &mut pending_hashes) {
                reliable(
                    &events,
                    IoEvent::Error(format!("Visual hash batch: {error:#}")),
                );
                hash_retry_at = Instant::now() + HASH_DEBOUNCE;
            }
        }
        if pending_settings.is_some() && settings_at.elapsed() >= SETTINGS_DEBOUNCE {
            if flush_preferences(&preferences_writer, &mut pending_settings, &events, &ready)
                .is_err()
            {
                settings_at = Instant::now();
            }
        }

        if let Some(drives) = take(&drive_slot) {
            if published_drives.as_ref() != Some(&drives) {
                // Camera cards and other removable media get no sidecar writes.
                catalog.set_sidecar_read_only(
                    drives
                        .iter()
                        .filter(|drive| drive.removable)
                        .map(|drive| drive.path.clone())
                        .collect(),
                );
                // A drive came or went: its folders appear or hide.
                reconcile_requested = true;
            }
            let mounted: HashSet<_> = drives.iter().map(|drive| &drive.path).collect();
            seen_drives.retain(|path| mounted.contains(path));
            for drive in &drives {
                if seen_drives.insert(drive.path.clone())
                    && settings.auto_discover_drives
                    && shutdown.is_empty()
                    && drive.removable
                    && drive.photo_folders.iter().any(|p| {
                        p.file_name().is_some_and(|n| {
                            ["dcim", "private", "mp_root"]
                                .contains(&n.to_string_lossy().to_ascii_lowercase().as_str())
                        })
                    })
                    && !roots.pending.contains(&drive.path)
                {
                    let identity = drive.volume.clone();
                    if settings
                        .ingest_volumes
                        .get(&identity)
                        .is_some_and(|rule| rule == "deny")
                    {
                        continue;
                    }
                    match settings.ingest_on_insert.as_str() {
                        "ignore" => {}
                        "index_in_place" => roots.push_back(drive.path.clone()),
                        "auto" => {
                            // Announce the detection first so the UI's queued job is
                            // marked failed by the error if the worker rejects it.
                            reliable(
                                &events,
                                IoEvent::IngestDetected(drive.path.clone(), identity.clone()),
                            );
                            if let Err(error) =
                                ingest.send(crate::ingest::worker::Command::ScanCard {
                                    path: drive.path.clone(),
                                    auto: Some(crate::ingest::IngestOptions::from_settings(
                                        &settings,
                                    )),
                                })
                            {
                                reliable(
                                    &events,
                                    IoEvent::Ingest(crate::ingest::worker::Event::Error(format!(
                                        "Auto import: {error:#}"
                                    ))),
                                );
                            }
                        }
                        _ => reliable(
                            &events,
                            IoEvent::IngestDetected(drive.path.clone(), identity),
                        ),
                    }
                }
            }
            if published_drives.as_ref() != Some(&drives) {
                published_drives = Some(drives.clone());
                pending_drives = Some(drives);
            }
        }

        import_finished |= ingest_changes.try_recv().is_ok();
        refresh_needed |= import_finished;
        let mut finished = false;
        let mut first_page = false;
        if let Some(index) = &job {
            for _ in 0..128 {
                let event = match first_index
                    .take()
                    .map(Ok)
                    .unwrap_or_else(|| index.try_recv())
                {
                    Ok(event) => event,
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    Err(crossbeam_channel::TryRecvError::Disconnected) => {
                        // Joining below reports a worker panic.
                        finished = true;
                        break;
                    }
                };
                if job_quiet {
                    // Background reconciliation reports only through the
                    // published library; per-file warnings would repeat on
                    // every focus change.
                    match event {
                        IndexEvent::Progress(progress) => {
                            index_dirty |= progress.indexed > indexed_seen;
                            indexed_seen = progress.indexed;
                        }
                        IndexEvent::Finished(progress) | IndexEvent::Cancelled(progress) => {
                            index_dirty |= progress.indexed > indexed_seen
                                || progress.removed > 0
                                || progress.synced > 0;
                            indexed_seen = progress.indexed;
                            terminal_progress = true;
                            finished = true;
                        }
                        IndexEvent::Failed { .. } => finished = true,
                        IndexEvent::Started(_) | IndexEvent::Error { .. } => {}
                    }
                    continue;
                }
                match event {
                    IndexEvent::Started(path) => {
                        status = Some(format!("Indexing {}", path.display()));
                    }
                    IndexEvent::Progress(progress) => {
                        first_page |= indexed_seen == 0 && progress.indexed > 0;
                        status = Some(if progress.errors > 0 {
                            format!(
                                "Indexing · {} found · {}",
                                progress.scanned,
                                count(progress.errors, "error", "errors")
                            )
                        } else {
                            format!("Indexing · {} found", progress.scanned)
                        });
                        index_dirty |= progress.indexed > indexed_seen;
                        indexed_seen = progress.indexed;
                    }
                    IndexEvent::Finished(progress) | IndexEvent::Cancelled(progress) => {
                        index_dirty |= progress.indexed > indexed_seen
                            || progress.removed > 0
                            || progress.synced > 0;
                        indexed_seen = progress.indexed;
                        terminal_progress = true;
                        status = Some(index_summary(&progress));
                        finished = true;
                    }
                    IndexEvent::Error { path, message } => {
                        telemetry(
                            &events,
                            IoEvent::Error(format!("{}: {message}", path.display())),
                        );
                    }
                    IndexEvent::Failed { message, .. } => {
                        status = Some("Indexing failed".into());
                        reliable(&events, IoEvent::Error(message));
                        finished = true;
                    }
                }
            }
            if index.is_finished() && index.events.is_empty() {
                finished = true;
            }
        }
        if finished {
            if let Some(index) = job.take() {
                if let Err(error) = index.join() {
                    reliable(&events, IoEvent::Error(format!("Indexer: {error:#}")));
                }
            }
            // A known library can finish without changing a single row. Its
            // initial snapshot is already published; avoid another full load,
            // sort and regroup solely because a read-only scan completed.
            if !terminal_progress || index_dirty || refresh_needed {
                publish_with_hashes(
                    &mut snapshots,
                    &catalog,
                    &photos,
                    &grouping,
                    &events,
                    &pending_hashes,
                );
            }
            last_snapshot = Instant::now();
            index_dirty = false;
            refresh_needed = false;
            if !std::mem::take(&mut job_quiet) {
                busy = Some(false);
            }
        } else if first_page
            || import_finished
            || ((index_dirty || refresh_needed) && last_snapshot.elapsed() >= SNAPSHOT_INTERVAL)
        {
            publish_with_hashes(
                &mut snapshots,
                &catalog,
                &photos,
                &grouping,
                &events,
                &pending_hashes,
            );
            ready.notify();
            last_snapshot = Instant::now();
            index_dirty = false;
            refresh_needed = false;
        }
        if job.is_none() && shutdown.is_empty() {
            if let Some(path) = roots.pop_front() {
                indexed_seen = 0;
                terminal_progress = false;
                job = Some(Indexer::open_folder(
                    catalog.clone(),
                    path,
                    IndexOptions::default(),
                ));
                busy = Some(true);
            }
        }
        // Enqueue terminal state before waking the desktop. A waiter can
        // consume a snapshot immediately, including on an unchanged rescan.
        // Deliver delayed busy transitions even if telemetry was full.
        let mut wake_index = finished;
        if events.len() < TELEMETRY_LIMIT
            && let Some(value) = busy.take()
        {
            reliable(&events, IoEvent::Busy(value));
            wake_index = true;
        }
        if events.len() < TELEMETRY_LIMIT
            && let Some(value) = pending_drives.take()
        {
            reliable(&events, IoEvent::Drives(value));
            wake_index = true;
        }
        if events.len() < TELEMETRY_LIMIT
            && let Some(value) = status.take()
        {
            reliable(&events, IoEvent::Status(value));
        }
        if wake_index {
            ready.notify();
        }
        // Import jobs index their own output, so reconciliation waits for them.
        if job.is_none() && roots.is_empty() && shutdown.is_empty() && !ingest.is_busy() {
            let mut recheck_imports = false;
            if reconcile_requested
                && reconcile_at.is_none_or(|at| at.elapsed() >= RECONCILE_INTERVAL)
            {
                reconcile_requested = false;
                // After launch, focus and mount changes can reveal removals
                // or restorations on destinations outside the watched roots.
                recheck_imports = reconcile_at.is_some();
                reconcile_at = Some(Instant::now());
                let library = if reconcile_library {
                    settings.ingest_library_root.clone()
                } else {
                    PathBuf::new()
                };
                match crate::library::roots(&catalog, &library) {
                    Ok(found) => {
                        let mut present = Vec::new();
                        for root in found {
                            let changed = match crate::library::presence(&root) {
                                crate::library::Presence::Present => {
                                    reconcile_queue.push_back(root.clone());
                                    present.push(root.clone());
                                    Ok(0)
                                }
                                crate::library::Presence::Gone => {
                                    catalog.forget_deleted_folder(&root)
                                }
                                crate::library::Presence::Unavailable => {
                                    catalog.set_offline(&root, true)
                                }
                            };
                            match changed {
                                Ok(0) => {}
                                Ok(_) => refresh_needed = true,
                                Err(error) => telemetry(
                                    &events,
                                    IoEvent::Error(format!(
                                        "Reconcile {}: {error:#}",
                                        root.display()
                                    )),
                                ),
                            }
                        }
                        watcher.watch(&present);
                        library_roots = present;
                    }
                    Err(error) => telemetry(
                        &events,
                        IoEvent::Error(format!("Library folders: {error:#}")),
                    ),
                }
            }
            let changed = watcher.take_settled(&library_roots);
            if recheck_imports || !changed.is_empty() {
                refresh_seen(None);
            }
            for root in changed {
                reconcile_queue.push_back(root);
            }
            if let Some(root) = reconcile_queue.pop_front() {
                indexed_seen = 0;
                terminal_progress = false;
                job_quiet = true;
                job = Some(Indexer::start(
                    catalog.clone(),
                    root,
                    IndexOptions::default(),
                ));
            }
        }
    }

    if let Some(job) = duplicate_job {
        job.cancel();
        // This actor is a background thread. Join before the final flush/ack so
        // a scan cannot keep writing its local hash cache after app shutdown.
        if let Err(error) = job.join() {
            reliable(
                &events,
                IoEvent::Error(format!("Stop duplicate scan: {error:#}")),
            );
        }
    }
    if let Err(error) = ingest.stop() {
        reliable(&events, IoEvent::Error(format!("Stop ingest: {error:#}")));
    }
    drop(network);
    drop(exports);
    let export_result = export_worker
        .join()
        .map_err(|_| anyhow::anyhow!("Export worker did not stop cleanly"));
    drop(drive_wake);
    drop(grouping);
    if let Some(index) = job {
        index.cancel();
        if let Err(error) = index.join() {
            reliable(&events, IoEvent::Error(format!("Stop indexing: {error:#}")));
        }
    }
    let hash_result = flush_hashes(&catalog, &mut pending_hashes);
    let settings_result =
        flush_preferences(&preferences_writer, &mut pending_settings, &events, &ready);
    let flush_result = catalog.flush();
    match export_result
        .and(hash_result)
        .and(settings_result)
        .and(flush_result)
    {
        Ok(()) => {
            for ack in shutdown {
                let _ = ack.send(());
            }
        }
        Err(error) => reliable(
            &events,
            IoEvent::Error(format!("Shutdown flush failed: {error:#}")),
        ),
    }
}

/// Fallback wake-up of an idle actor. Commands, workers, drives and folder
/// changes wake it directly; this only bounds any missed-signal edge case.
const IDLE_WAKE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq)]
enum DriveWake {
    /// Publish the drives even if they are the same.
    Asked,
    Mounts,
    Timeout,
    Stopped,
}
/// Blocks the drive scan until it is worth repeating.
struct MountWatch {
    asked: std::io::PipeReader,
    /// The kernel flags this file when a file system is mounted or unmounted.
    /// Absent where there is no such file; the scan then repeats on a timer.
    mounts: Option<std::fs::File>,
}
impl MountWatch {
    fn new(asked: std::io::PipeReader) -> Self {
        Self {
            asked,
            mounts: std::fs::File::open("/proc/self/mountinfo").ok(),
        }
    }
    fn wait(&mut self, timeout: Option<Duration>) -> DriveWake {
        use std::os::fd::AsRawFd;
        let mut files = [
            libc::pollfd {
                fd: self.asked.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                // A negative descriptor is skipped.
                fd: self.mounts.as_ref().map_or(-1, |file| file.as_raw_fd()),
                events: libc::POLLPRI,
                revents: 0,
            },
        ];
        let timeout = timeout.map_or(-1, |timeout| timeout.as_millis() as libc::c_int);
        // SAFETY: `files` outlives the call and both descriptors stay open.
        let ready = unsafe { libc::poll(files.as_mut_ptr(), files.len() as _, timeout) };
        if ready < 0 {
            // Interrupted, or no memory: scan again without spinning.
            thread::sleep(Duration::from_millis(100));
            return DriveWake::Timeout;
        }
        if files[0].revents != 0 {
            return match self.asked.read(&mut [0; 16]) {
                Ok(1..) => DriveWake::Asked,
                _ => DriveWake::Stopped,
            };
        }
        if files[1].revents != 0 {
            return DriveWake::Mounts;
        }
        DriveWake::Timeout
    }
}

/// One result per Decisions command, in order. A run commits in one
/// transaction; if that fails, each command is retried alone so one invalid
/// command (e.g. a photo removed meanwhile) cannot fail its neighbours.
fn save_decision_run(catalog: &Catalog, run: &[Vec<PhotoDecision>]) -> Vec<Result<()>> {
    if run.len() > 1 {
        let all: Vec<_> = run.iter().flatten().copied().collect();
        if catalog.set_decisions(&all).is_ok() {
            return run.iter().map(|_| Ok(())).collect();
        }
    }
    run.iter()
        .map(|decisions| catalog.set_decisions(decisions))
        .collect()
}

fn flush_hashes(catalog: &Catalog, pending: &mut HashMap<i64, u64>) -> Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    let hashes: Vec<_> = pending.iter().map(|(&id, &hash)| (id, hash)).collect();
    catalog.set_dhashes(&hashes)?;
    pending.clear();
    Ok(())
}

fn flush_preferences(
    writer: &PreferenceWriter,
    pending: &mut Option<Settings>,
    events: &Sender<IoEvent>,
    ready: &UiWake,
) -> Result<()> {
    let Some(preferences) = pending.as_ref() else {
        return Ok(());
    };
    let result = match writer(preferences) {
        Ok(()) => {
            reliable(events, IoEvent::PreferencesSaved(preferences.clone()));
            *pending = None;
            Ok(())
        }
        Err(error) => {
            reliable(
                events,
                IoEvent::PreferencesFailed(format!("Preferences were not saved: {error:#}")),
            );
            Err(error)
        }
    };
    ready.notify();
    result
}

fn reliable(events: &Sender<IoEvent>, event: IoEvent) {
    let _ = events.send(event);
}
fn export_job(
    events: &Sender<IoEvent>,
    id: Option<u64>,
    state: JobState,
    completed: usize,
    error: Option<String>,
) {
    if let Some(id) = id {
        reliable(
            events,
            IoEvent::ExportJob {
                id,
                state,
                completed,
                error,
            },
        );
    }
}
fn queue_export(
    catalog: &Catalog,
    exports: &Sender<ExportRequest>,
    events: &Sender<IoEvent>,
    id: Option<u64>,
    destination: PathBuf,
    kind: ExportKind,
    ids: Vec<i64>,
    video_folder: &str,
    accepting: bool,
) -> bool {
    let failure = if !accepting {
        Some("Shutdown is waiting for accepted exports; new exports are not accepted.".into())
    } else if exports.is_full() {
        Some("Export queue is full; wait for the running export before starting another.".into())
    } else {
        match catalog
            .prepare_export_kind(&destination, kind, &ids)
            .and_then(|plan| plan.with_video_folder(video_folder))
        {
            Ok(plan) => {
                // Emit queued before dispatch so a fast worker cannot report
                // running/completed ahead of its queued transition.
                export_job(events, id, JobState::Queued, 0, None);
                match exports.try_send(ExportRequest {
                    id,
                    plan,
                    destination,
                    kind,
                }) {
                    Ok(()) => {
                        telemetry(
                            events,
                            IoEvent::Status("Export queued; decisions continue saving.".into()),
                        );
                        None
                    }
                    Err(TrySendError::Full(_)) => Some("Export queue is full.".into()),
                    Err(TrySendError::Disconnected(_)) => Some("Export worker stopped.".into()),
                }
            }
            Err(error) => Some(format!("Export: {error:#}")),
        }
    };
    if let Some(message) = failure {
        export_job(events, id, JobState::Failed, 0, Some(message.clone()));
        reliable(events, IoEvent::Error(message));
        false
    } else {
        true
    }
}
fn telemetry(events: &Sender<IoEvent>, event: IoEvent) {
    if events.len() < TELEMETRY_LIMIT {
        let _ = events.send(event);
    }
}

fn replace<T>(slot: &Arc<Mutex<Option<T>>>, value: T) {
    // Drop obsolete snapshots outside the lock to keep UI try_lock inexpensive.
    let old = slot
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .replace(value);
    drop(old);
}
fn take<T>(slot: &Arc<Mutex<Option<T>>>) -> Option<T> {
    slot.lock().unwrap_or_else(|p| p.into_inner()).take()
}

#[cfg(test)]
fn publish(
    snapshots: &mut SnapshotBuilder,
    catalog: &Catalog,
    output: &PhotoSlot,
    grouping: &GroupWorker,
    events: &Sender<IoEvent>,
) {
    publish_with_hashes(
        snapshots,
        catalog,
        output,
        grouping,
        events,
        &HashMap::new(),
    );
}

/// Publish only what changed since the previous snapshot. Unchanged rows are
/// neither reparsed nor resent, and the grouping input is rebuilt only when a
/// field it reads changed.
fn publish_with_hashes(
    snapshots: &mut SnapshotBuilder,
    catalog: &Catalog,
    output: &PhotoSlot,
    grouping: &GroupWorker,
    events: &Sender<IoEvent>,
    hashes: &HashMap<i64, u64>,
) {
    match snapshots.refresh(catalog, hashes) {
        Ok(refresh) => {
            if !refresh.grouping_hashes.is_empty() {
                // Same streams and positions. Advance the snapshot epoch
                // while retaining the worker's unaffected components.
                grouping.update(true, |input| input.hashes.extend(refresh.grouping_hashes));
            } else if refresh.regroup {
                grouping.photos(snapshots.photos());
            }
            // A pending empty startup snapshot is the UI's signal to finish
            // opening the catalog. An unchanged rescan must leave it intact.
            if !refresh.required && refresh.delta.is_empty() {
                return;
            }
            // Fold new changes into the delta the UI still has to apply.
            let mut delta = refresh.delta;
            if let Some(mut pending) = take(output) {
                pending.merge(delta);
                delta = pending;
            }
            replace(output, delta);
        }
        Err(error) => reliable(events, IoEvent::Error(format!("Read catalog: {error:#}"))),
    }
}

pub fn grouping_options(settings: &Settings) -> GroupingOptions {
    GroupingOptions {
        mode: match settings.grouping_mode.as_str() {
            "time" => GroupingMode::Time,
            "visual" => GroupingMode::Visual,
            "burst" => GroupingMode::Burst,
            _ => GroupingMode::Off,
        },
        gap_ms: settings.burst_gap_ms,
        hamming_distance: settings.visual_threshold,
        ..GroupingOptions::default()
    }
}

struct GroupInput {
    /// Bumped only when the photo snapshot or options change: groups computed
    /// for an older epoch describe a different catalog and must not publish.
    /// Hash arrivals refine the current epoch; a result that predates some of
    /// them is still valid, and the worker runs again for the rest.
    epoch: u64,
    photos: Option<GroupSamples>,
    /// Off can skip collecting an entire snapshot. Keep any hashes that
    /// arrive after that snapshot until a mode actually needs the samples.
    deferred: bool,
    /// Direct user requests interrupt background hash batching.
    requested: bool,
    hashes: HashMap<i64, u64>,
    options: GroupingOptions,
}
struct GroupWorker {
    input: Arc<Mutex<GroupInput>>,
    wake: Sender<()>,
    output: GroupSlot,
}

/// Owned solely by the grouping thread. A hash-only pass can refine the
/// cache without allocating a catalog-sized result or replacing the slot.
#[derive(Default)]
struct GroupState {
    epoch: Option<u64>,
    cache: GroupingCache,
}

impl GroupState {
    fn apply(
        &mut self,
        epoch: u64,
        replacement: Option<GroupSamples>,
        hashes: HashMap<i64, u64>,
        options: GroupingOptions,
    ) -> Option<Vec<Vec<i64>>> {
        // A new epoch withdrew any pending result, so always supply its own
        // first result, including an empty catalog or a switch to Off.
        let fresh = self.epoch.replace(epoch) != Some(epoch);
        // Retain hashes even in Off and Time. Switching to a visual mode
        // must see all analysis completed since the last catalog snapshot.
        let changed = if replacement.is_none() && self.cache.options() == options {
            self.cache.apply_hashes(hashes).groups
        } else {
            if let Some(photos) = replacement {
                self.cache = GroupingCache::from_samples(photos);
            }
            self.cache.record_hashes(hashes);
            self.cache.configure(options);
            true
        };
        (fresh || changed).then(|| match options.mode {
            GroupingMode::Off => Vec::new(),
            _ => self.cache.groups(),
        })
    }
}

/// Coalesce only until an absolute deadline: a steady stream of preview hashes
/// must not postpone provisional time-based groups until the whole scan ends.
fn wait_for_group_batch(
    mut remaining: impl FnMut() -> Option<Duration>,
    mut receive: impl FnMut(Duration) -> Result<(), crossbeam_channel::RecvTimeoutError>,
) -> bool {
    while let Some(wait) = remaining() {
        match receive(wait) {
            Ok(()) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return false,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => return true,
        }
    }
    true
}

impl GroupWorker {
    #[cfg(test)]
    fn start(output: GroupSlot, options: GroupingOptions) -> Self {
        Self::start_with_wake(output, options, UiWake::default())
    }
    fn start_with_wake(output: GroupSlot, options: GroupingOptions, ready: UiWake) -> Self {
        Self::start_with_delay(output, options, ready, GROUP_DEBOUNCE)
    }
    fn start_with_delay(
        output: GroupSlot,
        options: GroupingOptions,
        ready: UiWake,
        delay: Duration,
    ) -> Self {
        let input = Arc::new(Mutex::new(GroupInput {
            epoch: 0,
            photos: None,
            requested: false,
            deferred: false,
            hashes: HashMap::new(),
            options,
        }));
        let work = input.clone();
        let result = output.clone();
        let (wake, receive) = bounded(1);
        thread::Builder::new()
            .name("shadowroom-grouping".into())
            .spawn(move || {
                let mut state = GroupState::default();
                while receive.recv().is_ok() {
                    let deadline = Instant::now() + delay;
                    if !wait_for_group_batch(
                        || {
                            if work.lock().unwrap_or_else(|p| p.into_inner()).requested {
                                None
                            } else {
                                deadline.checked_duration_since(Instant::now())
                            }
                        },
                        |remaining| receive.recv_timeout(remaining),
                    ) {
                        return;
                    }
                    let (epoch, replacement, hashes, options) = {
                        let mut next = work.lock().unwrap_or_else(|p| p.into_inner());
                        next.requested = false;
                        let hashes = if next.deferred {
                            HashMap::new()
                        } else {
                            std::mem::take(&mut next.hashes)
                        };
                        (next.epoch, next.photos.take(), hashes, next.options)
                    };
                    let Some(groups) = state.apply(epoch, replacement, hashes, options) else {
                        // Leave an unconsumed provisional result available.
                        continue;
                    };
                    let current = work.lock().unwrap_or_else(|p| p.into_inner());
                    if epoch == current.epoch {
                        let old = result
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .replace(groups);
                        // Release both locks before waking the UI or freeing
                        // the old partition. The next update can proceed.
                        drop(current);
                        ready.notify();
                        drop(old);
                    }
                }
            })
            .expect("Start grouping worker");
        Self {
            input,
            wake,
            output,
        }
    }
    fn update(&self, new_epoch: bool, update: impl FnOnce(&mut GroupInput)) {
        let mut state = self.input.lock().unwrap_or_else(|p| p.into_inner());
        update(&mut state);
        if !new_epoch && state.deferred {
            return;
        }
        // Withdraw unconsumed groups only when they describe an older epoch;
        // discarding them on every hash starved the UI while analysis streamed.
        let obsolete = new_epoch.then(|| {
            state.epoch = state.epoch.wrapping_add(1);
            take(&self.output)
        });
        drop(state);
        drop(obsolete);
        let _ = self.wake.try_send(());
    }
    fn photos(&self, photos: &[Photo]) {
        self.update(true, |input| {
            input.deferred = input.options.mode == GroupingMode::Off;
            input.photos = Some(if input.deferred {
                GroupSamples::default()
            } else {
                GroupSamples::new(photos.iter().filter(|p| !p.trashed))
            });
            input.hashes.clear();
        });
    }
    fn hash(&self, id: i64, hash: u64) {
        self.update(false, |input| {
            input.hashes.insert(id, hash);
        });
    }
    fn configure(&self, options: GroupingOptions, photos: &[Photo]) {
        self.update(true, |input| {
            if input.deferred && options.mode != GroupingMode::Off {
                input.photos = Some(GroupSamples::new(photos.iter().filter(|p| !p.trashed)));
                input.deferred = false;
            }
            input.options = options;
            input.requested = true;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_scans_wait_until_asked_or_stopped() {
        let (asked, mut wake) = std::io::pipe().unwrap();
        let mut watch = MountWatch::new(asked);
        // Mounts of other programs may come and go meanwhile.
        let mut next = |timeout: u64| {
            loop {
                match watch.wait(Some(Duration::from_millis(timeout))) {
                    DriveWake::Mounts => {}
                    other => break other,
                }
            }
        };
        assert!(next(20) == DriveWake::Timeout);
        wake.write_all(&[0]).unwrap();
        wake.write_all(&[0]).unwrap();
        assert!(next(5000) == DriveWake::Asked);
        assert!(next(20) == DriveWake::Timeout);
        drop(wake);
        assert!(next(5000) == DriveWake::Stopped);
    }
    use crate::model::{ColorLabel, Flag};

    #[test]
    fn cancelled_window_does_not_create_a_profile_or_start_services() {
        for existing in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join(CATALOG_FILE);
            if existing {
                Catalog::open(&path).unwrap();
            }
            let pending = DesktopCatalog::prepare(root.path().to_owned());
            drop(pending.launch);
            assert!(matches!(
                pending.events.recv_timeout(Duration::from_secs(5)),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected)
            ));
            assert_eq!(path.exists(), existing);
            assert!(!root.path().join("remote-previews").exists());
        }
    }

    #[test]
    fn prepared_catalog_hands_off_the_snapshot_and_its_live_cursor() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join(CATALOG_FILE);
        let catalog = Catalog::open(&db).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: root.path().join("test.jpg"),
                ..Default::default()
            }])
            .unwrap();
        let expected = catalog.photos().unwrap();
        let pending = DesktopCatalog::prepare(root.path().to_owned());
        let settings = Settings {
            ingest_library_root: root.path().join("empty-library"),
            ..Settings::default()
        };
        let (commands, _events, photos, _) = pending.start(settings, None, UiWake::default());
        flush(&commands);
        assert_eq!(take(&photos).unwrap().upserts, expected);
        let id = expected[0].id;
        commands
            .send(IoCommand::Decisions(vec![decision(id, 4)]))
            .unwrap();
        shutdown(&commands);
        assert_eq!(catalog.photos().unwrap()[0].rating, 4);
    }

    fn deletion_result(events: &Receiver<IoEvent>) -> crate::deletion::DeletionReport {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let event = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if let IoEvent::FilesDeleted(report) = event {
                return report;
            }
        }
    }
    #[test]
    fn pending_roots_are_fifo_and_allow_requeue_after_pop_or_cancel() {
        let mut roots = PendingRoots::default();
        for name in ["a", "b", "a", "c", "a", "b"] {
            roots.push_back(name.into());
        }
        assert_eq!(roots.pop_front(), Some("a".into()));
        roots.push_back("a".into());
        for name in ["b", "c", "a"] {
            assert_eq!(roots.pop_front(), Some(name.into()));
        }
        assert!(roots.is_empty());
        roots.push_back("a".into());
        roots.clear();
        roots.push_back("a".into());
        assert_eq!(roots.pop_front(), Some("a".into()));
        assert!(roots.is_empty());
    }

    #[test]
    fn confirmed_file_deletion_waits_for_prior_decisions_and_reconciles_catalog() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = root.join("fixture.jpg");
        std::fs::write(&path, b"disposable fixture").unwrap();
        let catalog = Catalog::open(&root.join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: path.clone(),
                ..Default::default()
            }])
            .unwrap();
        let photos = catalog.photos().unwrap();
        let plan = crate::deletion::DeletionPlan::prepare(
            &photos,
            crate::deletion::DeletionMode::Permanent,
        )
        .unwrap();
        let (commands, events, _, _) = start_io(root.clone(), Settings::default(), None);
        commands
            .send(IoCommand::Decisions(vec![decision(photos[0].id, 4)]))
            .unwrap();
        commands.send(IoCommand::DeleteFiles(plan)).unwrap();
        let report = deletion_result(&events);
        assert!(report.is_success(), "{report:?}");
        assert_eq!(report.completed_file_count(), 1);
        assert!(!path.exists());
        assert!(catalog.photos().unwrap().is_empty());
        shutdown(&commands);
    }
    #[test]
    fn folder_rename_keeps_decisions_and_publishes_the_new_paths() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let folder = root.join("2026-11-27");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("fixture.jpg");
        std::fs::write(&path, b"disposable fixture").unwrap();
        let catalog = Catalog::open(&root.join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: path.clone(),
                folder: folder.to_string_lossy().into(),
                ..Default::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        let (commands, events, photo_slot, _) = start_io(root.clone(), Settings::default(), None);
        commands
            .send(IoCommand::Decisions(vec![decision(id, 4)]))
            .unwrap();
        commands
            .send(IoCommand::RenameFolder {
                request: 7,
                from: folder.clone(),
                name: "2026-11-27_Thanksgiving".into(),
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let renamed = loop {
            let event = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if let IoEvent::FolderRenamed { request, result } = event {
                assert_eq!(request, 7);
                break result.unwrap();
            }
        };
        let new = root.join("2026-11-27_Thanksgiving");
        assert_eq!((renamed.to.as_path(), renamed.photos), (new.as_path(), 1));
        assert!(new.join("fixture.jpg").is_file() && !folder.exists());
        let photo = &catalog.photos().unwrap()[0];
        assert_eq!((photo.id, photo.rating), (id, 4));
        assert_eq!(photo.path, new.join("fixture.jpg"));
        // The UI receives the moved row under the same ID.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let published = photo_slot.lock().unwrap().as_ref().and_then(|delta| {
                delta
                    .upserts
                    .iter()
                    .find(|p| p.id == id && p.path == new.join("fixture.jpg"))
                    .cloned()
            });
            if published.is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "renamed row was never published");
            std::thread::sleep(Duration::from_millis(10));
        }
        shutdown(&commands);
    }
    #[test]
    fn failed_durability_barrier_leaves_every_file_and_catalog_record_untouched() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = root.join("fixture.jpg");
        std::fs::write(&path, b"disposable fixture").unwrap();
        let catalog = Catalog::open(&root.join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: path.clone(),
                ..Default::default()
            }])
            .unwrap();
        let plan = crate::deletion::DeletionPlan::prepare(
            &catalog.photos().unwrap(),
            crate::deletion::DeletionMode::Permanent,
        )
        .unwrap();
        let failing = Arc::new(AtomicBool::new(true));
        let writer_failing = failing.clone();
        let (commands, events, _, _) = start_io_with_exporter(
            root,
            Settings::default(),
            None,
            Arc::new(ExportPlan::execute),
            Arc::new(move |_| {
                anyhow::ensure!(
                    !writer_failing.load(Ordering::Acquire),
                    "fixture preferences storage failed"
                );
                Ok(())
            }),
        );
        commands
            .send(IoCommand::Settings(Settings::default()))
            .unwrap();
        commands.send(IoCommand::DeleteFiles(plan)).unwrap();
        let report = deletion_result(&events);
        assert!(!report.is_success());
        assert_eq!(report.completed_file_count(), 0);
        assert!(
            report
                .error
                .unwrap()
                .contains("fixture preferences storage failed")
        );
        assert!(path.exists());
        assert_eq!(catalog.photos().unwrap().len(), 1);
        failing.store(false, Ordering::Release);
        shutdown(&commands);
    }

    fn decision(id: i64, rating: u8) -> PhotoDecision {
        PhotoDecision {
            id,
            rating,
            flag: Flag::Pick,
            label: ColorLabel::Green,
            trashed: false,
        }
    }
    fn shutdown(commands: &Sender<IoCommand>) {
        let (ack, done) = bounded(1);
        commands.send(IoCommand::Shutdown(ack)).unwrap();
        done.recv_timeout(Duration::from_secs(3)).unwrap();
    }
    fn flush(commands: &Sender<IoCommand>) {
        let (ack, done) = bounded(1);
        commands.send(IoCommand::Flush(ack)).unwrap();
        done.recv_timeout(Duration::from_secs(3)).unwrap();
    }
    fn wal_commits(catalog: &Catalog) -> usize {
        let mut path = catalog.path().as_os_str().to_os_string();
        path.push("-wal");
        let bytes = std::fs::read(PathBuf::from(path)).unwrap();
        let page = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let page = if page == 1 { 65536 } else { page };
        bytes[32..]
            .chunks_exact(page + 24)
            .filter(|frame| u32::from_be_bytes(frame[4..8].try_into().unwrap()) != 0)
            .count()
    }
    #[test]
    fn hash_burst_uses_few_commits_preserves_decisions_and_flushes_latest_values() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        let photos: Vec<_> = (0..100)
            .map(|i| Photo {
                path: dir.path().join(format!("photo-{i}.jpg")),
                ..Photo::default()
            })
            .collect();
        catalog.upsert_photos(&photos).unwrap();
        let photos = catalog.photos().unwrap();
        let target = photos[50].id;
        let connection = rusqlite::Connection::open(catalog.path()).unwrap();
        let raw: String = connection
            .query_row("SELECT data FROM photos WHERE id=?1", [target], |row| {
                row.get(0)
            })
            .unwrap();
        let mut metadata: serde_json::Value = serde_json::from_str(&raw).unwrap();
        metadata["future_metadata"] = serde_json::json!({"keep":true});
        connection
            .execute(
                "UPDATE photos SET data=?1 WHERE id=?2",
                rusqlite::params![serde_json::to_string(&metadata).unwrap(), target],
            )
            .unwrap();
        let before = wal_commits(&catalog);
        let (commands, events, _, _) = start_io_with_exporter(
            dir.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Settings::default()
            },
            None,
            Arc::new(ExportPlan::execute),
            Arc::new(|_| Ok(())),
        );
        for (index, photo) in photos.iter().enumerate() {
            commands
                .send(IoCommand::Hash(photo.id, u64::MAX - photo.id as u64))
                .unwrap();
            if index == 50 {
                commands
                    .send(IoCommand::Decisions(vec![decision(target, 5)]))
                    .unwrap();
            }
        }
        // The most recent sparse update wins, including values outside signed SQLite integers.
        commands.send(IoCommand::Hash(target, u64::MAX)).unwrap();
        flush(&commands);
        let after = wal_commits(&catalog);
        assert!(
            after.saturating_sub(before) <= 6,
            "hash burst made {} commits",
            after.saturating_sub(before)
        );
        let saved = catalog.photos().unwrap();
        for photo in saved {
            assert_eq!(
                photo.dhash,
                Some(if photo.id == target {
                    u64::MAX
                } else {
                    u64::MAX - photo.id as u64
                })
            );
            if photo.id == target {
                assert_eq!(photo.rating, 5);
                assert_eq!(photo.flag, Flag::Pick);
                assert_eq!(photo.label, ColorLabel::Green);
            }
        }
        let raw: String = connection
            .query_row("SELECT data FROM photos WHERE id=?1", [target], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&raw).unwrap()["future_metadata"]["keep"],
            true
        );
        assert_eq!(
            events
                .try_iter()
                .filter(|e| matches!(e, IoEvent::Saved))
                .count(),
            1
        );
        // Shutdown also drains a sub-threshold pending hash without waiting for debounce.
        commands.send(IoCommand::Hash(target, 7)).unwrap();
        shutdown(&commands);
        assert_eq!(
            Catalog::open(catalog.path())
                .unwrap()
                .photos()
                .unwrap()
                .into_iter()
                .find(|p| p.id == target)
                .unwrap()
                .dhash,
            Some(7)
        );
    }
    #[test]
    fn failed_shutdown_keeps_preferences_queued_and_acknowledges_actual_saved_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let failed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let failure = failed.clone();
        let written = Arc::new(Mutex::new(Vec::<Settings>::new()));
        let output = written.clone();
        let writer: PreferenceWriter = Arc::new(move |settings| {
            if failure.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("simulated preference failure");
            }
            output.lock().unwrap().push(settings.clone());
            Ok(())
        });
        let (commands, events, _, _) = start_io_with_exporter(
            dir.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Settings::default()
            },
            None,
            Arc::new(ExportPlan::execute),
            writer,
        );
        let mut preferences = Settings {
            interface_font: "Geist Mono".into(),
            auto_discover_drives: false,
            ..Settings::default()
        };
        preferences.normalize();
        commands
            .send(IoCommand::Settings(preferences.clone()))
            .unwrap();
        let (ack, done) = bounded(1);
        commands.send(IoCommand::Shutdown(ack)).unwrap();
        assert!(matches!(
            done.recv_timeout(Duration::from_secs(3)),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
        let failures: Vec<_> = events.try_iter().collect();
        assert!(failures.iter().any(
            |e| matches!(e,IoEvent::PreferencesFailed(message) if message.contains("simulated"))
        ));
        assert!(
            !failures
                .iter()
                .any(|e| matches!(e, IoEvent::PreferencesSaved(_)))
        );
        failed.store(false, std::sync::atomic::Ordering::SeqCst);
        flush(&commands);
        let acknowledged: Vec<_> = events
            .try_iter()
            .filter_map(|e| match e {
                IoEvent::PreferencesSaved(value) => Some(value),
                _ => None,
            })
            .collect();
        assert_eq!(acknowledged, vec![preferences.clone()]);
        assert_eq!(*written.lock().unwrap(), acknowledged);
        preferences.theme = "Shadowroom Light".into();
        commands
            .send(IoCommand::Settings(preferences.clone()))
            .unwrap();
        shutdown(&commands);
        assert!(
            events
                .try_iter()
                .any(|e| matches!(e,IoEvent::PreferencesSaved(saved) if saved==preferences))
        );
        assert_eq!(written.lock().unwrap().len(), 2);
    }
    #[test]
    fn unchanged_import_does_not_reload_but_explicit_refresh_does() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("card");
        std::fs::create_dir(&root).unwrap();
        image::RgbImage::new(4, 3)
            .save(root.join("frame.bmp"))
            .unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        Indexer::start(catalog.clone(), root.clone(), IndexOptions::default())
            .join()
            .unwrap();
        let (commands, events, photos, _) = start_io_with_exporter(
            dir.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Default::default()
            },
            None,
            Arc::new(ExportPlan::execute),
            Arc::new(|_| Ok(())),
        );
        flush(&commands); // initial publication precedes command processing
        assert_eq!(take(&photos).unwrap().upserts.len(), 1);
        commands.send(IoCommand::Import(root.clone())).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if matches!(
                events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap(),
                IoEvent::Busy(false)
            ) {
                break;
            }
        }
        assert!(take(&photos).is_none());
        // An explicit refresh rereads the catalog and publishes changes made
        // by another writer (an unchanged catalog publishes nothing).
        let id = catalog.photos().unwrap()[0].id;
        catalog.set_decisions(&[decision(id, 4)]).unwrap();
        commands.send(IoCommand::Refresh).unwrap();
        flush(&commands);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(snapshot) = take(&photos) {
                assert_eq!(snapshot.upserts.len(), 1);
                assert_eq!(snapshot.upserts[0].rating, 4);
                assert!(snapshot.removed.is_empty());
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        // Changed metadata still publishes on completion, even without an
        // intermediate progress event on a very short scan.
        image::RgbImage::new(5, 4)
            .save(root.join("frame.bmp"))
            .unwrap();
        commands.send(IoCommand::Import(root)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if matches!(
                events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap(),
                IoEvent::Busy(false)
            ) {
                break;
            }
        }
        assert_eq!(take(&photos).unwrap().upserts[0].width, 5);
        shutdown(&commands);
    }
    #[test]
    fn unchanged_rescan_preserves_the_empty_startup_signal_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join(CATALOG_FILE)).unwrap();
        let photos: PhotoSlot = Arc::new(Mutex::new(None));
        let grouping = GroupWorker::start(Default::default(), GroupingOptions::default());
        let (events, _receiver) = unbounded();
        let mut snapshots = SnapshotBuilder::default();
        let mut refresh = || publish(&mut snapshots, &catalog, &photos, &grouping, &events);
        refresh();
        refresh();
        assert!(take(&photos).unwrap().is_empty());
        refresh();
        assert!(take(&photos).is_none());
    }

    #[test]
    fn restoring_and_trashing_update_group_membership_before_the_next_command() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join(CATALOG_FILE)).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: dir.path().join("restored.jpg"),
                ..Photo::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        let trash = PhotoDecision {
            trashed: true,
            ..decision(id, 1)
        };
        catalog.set_decisions(&[trash]).unwrap();
        let (commands, _events, photos, groups) = start_io(
            dir.path().into(),
            Settings {
                grouping_mode: "off".into(),
                ..Settings::default()
            },
            None,
        );
        flush(&commands);
        assert!(take(&photos).unwrap().upserts[0].trashed);
        for change in [decision(id, 2), trash] {
            commands.send(IoCommand::Decisions(vec![change])).unwrap();
            commands
                .send(IoCommand::PreviewGrouping(GroupingOptions {
                    mode: GroupingMode::Time,
                    ..GroupingOptions::default()
                }))
                .unwrap();
            flush(&commands);
            let delta = take(&photos).unwrap();
            assert_eq!(PhotoDecision::from(&delta.upserts[0]), change);
            let deadline = Instant::now() + Duration::from_secs(3);
            let groups = loop {
                if let Some(result) = take(&groups) {
                    break result;
                }
                assert!(
                    Instant::now() < deadline,
                    "missing groups after Trash change"
                );
                thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(
                groups,
                if change.trashed {
                    vec![]
                } else {
                    vec![vec![id]]
                }
            );
        }
        shutdown(&commands);
    }

    #[test]
    fn snapshot_slot_retains_only_the_latest_and_sort_is_worker_side() {
        let slot: PhotoSlot = Arc::new(Mutex::new(None));
        for revision in 0..1000 {
            replace(
                &slot,
                PhotoDelta {
                    upserts: vec![Photo {
                        id: revision,
                        ..Photo::default()
                    }],
                    removed: Vec::new(),
                },
            );
        }
        assert_eq!(take(&slot).unwrap().upserts[0].id, 999);
        assert!(take(&slot).is_none());
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        for (name, time) in [("c.jpg", 2), ("b.jpg", 1), ("a.jpg", 1)] {
            catalog
                .upsert_photos(&[Photo {
                    path: dir.path().join(name),
                    modified_at: time,
                    ..Photo::default()
                }])
                .unwrap();
        }
        let output: GroupSlot = Arc::new(Mutex::new(None));
        let grouping = GroupWorker::start(output, GroupingOptions::default());
        let (events, _) = unbounded();
        let mut snapshots = SnapshotBuilder::default();
        publish(&mut snapshots, &catalog, &slot, &grouping, &events);
        let mut photos = Vec::new();
        crate::snapshot::apply_delta(&mut photos, &HashMap::new(), take(&slot).unwrap());
        assert_eq!(
            photos
                .iter()
                .map(|p| p.path.file_name().unwrap().to_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["a.jpg", "b.jpg", "c.jpg"]
        );
    }
    #[test]
    fn decisions_remain_responsive_while_shutdown_waits_for_all_exports() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: dir.path().join("source.jpg"),
                ..Photo::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        let (entered, started) = bounded(2);
        let (release, blocked) = bounded::<()>(1);
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        struct WorkerLifetime(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for WorkerLifetime {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let lifetime = WorkerLifetime(stopped.clone());
        let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let written = writes.clone();
        let exporter: Exporter = Arc::new(move |_| {
            let _worker_lifetime = &lifetime;
            entered.send(()).unwrap();
            let _ = blocked.recv();
            written.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(1)
        });
        let preference_path = dir.path().join("settings.json");
        let preference_output = preference_path.clone();
        let (commands, events, _, _) = start_io_with_exporter(
            dir.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Settings::default()
            },
            None,
            exporter,
            Arc::new(move |settings| settings.save(&preference_output)),
        );
        commands
            .send(IoCommand::ExportTracked {
                id: 1,
                destination: dir.path().join("export"),
                kind: ExportKind::Xmp,
                ids: vec![id],
            })
            .unwrap();
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        commands
            .send(IoCommand::Decisions(vec![decision(id, 5)]))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                IoEvent::Saved => break,
                IoEvent::SaveFailed(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert_eq!(catalog.photos().unwrap()[0].rating, 5);
        commands
            .send(IoCommand::Settings(Settings {
                interface_font: "DM Mono".into(),
                auto_discover_drives: false,
                ..Settings::default()
            }))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !preference_path.exists() {
            assert!(
                Instant::now() < deadline,
                "preferences blocked behind export"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            Settings::load(&preference_path).unwrap().interface_font,
            "DM Mono"
        );
        // One queued export must drain too. Shutdown cannot detach either job,
        // and the catalog actor must keep saving decisions while it waits.
        commands
            .send(IoCommand::ExportTracked {
                id: 2,
                destination: dir.path().join("queued-export"),
                kind: ExportKind::Xmp,
                ids: vec![id],
            })
            .unwrap();
        let (ack, done) = bounded(1);
        commands.send(IoCommand::Shutdown(ack)).unwrap();
        assert!(matches!(
            done.recv_timeout(Duration::from_millis(100)),
            Err(crossbeam_channel::RecvTimeoutError::Timeout)
        ));
        commands
            .send(IoCommand::Decisions(vec![decision(id, 3)]))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                IoEvent::Saved => break,
                IoEvent::SaveFailed(error) => panic!("{error}"),
                _ => {}
            }
        }
        assert_eq!(catalog.photos().unwrap()[0].rating, 3);
        flush(&commands);
        release.send(()).unwrap();
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(
            done.recv_timeout(Duration::from_millis(100)),
            Err(crossbeam_channel::RecvTimeoutError::Timeout)
        ));
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            stopped.load(std::sync::atomic::Ordering::SeqCst),
            "acknowledgement preceded export worker exit"
        );
        let mut completed: Vec<_> = events
            .try_iter()
            .filter_map(|event| match event {
                IoEvent::ExportJob { id, state, .. } if state == JobState::Completed => Some(id),
                _ => None,
            })
            .collect();
        completed.sort_unstable();
        assert_eq!(completed, vec![1, 2]);
        assert_eq!(
            Catalog::open(catalog.path()).unwrap().photos().unwrap()[0].rating,
            3
        );
    }
    #[test]
    fn fifo_shutdown_flushes_all_earlier_decisions_without_consuming_ack_events() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: dir.path().join("a.jpg"),
                ..Photo::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        let (commands, events, _, _) = start_io(
            dir.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Settings::default()
            },
            None,
        );
        for i in 0..200 {
            commands
                .send(IoCommand::Decisions(vec![decision(id, (i % 6) as u8)]))
                .unwrap();
        }
        shutdown(&commands);
        assert_eq!(catalog.photos().unwrap()[0].rating, 1);
        assert_eq!(
            events
                .try_iter()
                .filter(|e| matches!(e, IoEvent::Saved))
                .count(),
            200
        );
    }
    #[test]
    fn flush_is_a_fifo_barrier_and_keeps_actor_alive() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: dir.path().join("a.jpg"),
                ..Photo::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        let preference_path = dir.path().join("settings.json");
        let output = preference_path.clone();
        let (commands, events, _, _) = start_io_with_exporter(
            dir.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Settings::default()
            },
            None,
            Arc::new(ExportPlan::execute),
            Arc::new(move |settings| settings.save(&output)),
        );
        commands
            .send(IoCommand::Settings(Settings {
                interface_font: "Geist Mono".into(),
                auto_discover_drives: false,
                ..Settings::default()
            }))
            .unwrap();
        commands
            .send(IoCommand::Decisions(vec![decision(id, 4)]))
            .unwrap();
        let (ack, done) = bounded(1);
        commands.send(IoCommand::Flush(ack)).unwrap();
        done.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            Settings::load(&preference_path).unwrap().interface_font,
            "Geist Mono"
        );
        assert_eq!(catalog.photos().unwrap()[0].rating, 4);
        assert!(events.try_iter().any(|e| matches!(e, IoEvent::Saved)));
        commands
            .send(IoCommand::Decisions(vec![decision(id, 2)]))
            .unwrap();
        shutdown(&commands);
        assert_eq!(catalog.photos().unwrap()[0].rating, 2);
    }
    #[test]
    fn decisions_preferences_and_exports_wake_the_desktop_with_results_ready() {
        use std::task::{Wake, Waker};
        struct Signal(Sender<()>);
        impl Wake for Signal {
            fn wake(self: Arc<Self>) {
                let _ = self.0.try_send(());
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join(CATALOG_FILE)).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: dir.path().join("a.jpg"),
                ..Default::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        let settings = Settings {
            auto_discover_drives: false,
            grouping_mode: "off".into(),
            ..Default::default()
        };
        let ready = UiWake::default();
        let (release, blocked) = bounded::<()>(1);
        let (commands, events, photos, _) = spawn_catalog(
            dir.path().into(),
            settings.clone(),
            None,
            Arc::new(move |_| {
                blocked.recv()?;
                Ok(1)
            }),
            Arc::new(|_| Ok(())),
            false,
            ready.clone(),
        );
        flush(&commands);
        // Consume the initial snapshot so the decision cannot trigger a
        // later snapshot wake by withdrawing a pending delta.
        take(&photos).unwrap();
        ready.begin_poll();
        let (signal, notified) = bounded(1);
        let waker = Waker::from(Arc::new(Signal(signal)));
        let wait_for = |expected: fn(&IoEvent) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                // No timer polls: inspect events only when the desktop wakes.
                if !ready.ready(&waker) {
                    notified
                        .recv_deadline(deadline)
                        .expect("missing desktop wake");
                }
                ready.begin_poll();
                if events.try_iter().any(|event| expected(&event)) {
                    break;
                }
            }
        };
        commands
            .send(IoCommand::Decisions(vec![decision(id, 4)]))
            .unwrap();
        wait_for(|event| matches!(event, IoEvent::Saved));
        commands.send(IoCommand::Settings(settings)).unwrap();
        flush(&commands);
        wait_for(|event| matches!(event, IoEvent::PreferencesSaved(_)));

        let export = |id, ids| IoCommand::ExportTracked {
            id,
            ids,
            destination: dir.path().join("out"),
            kind: ExportKind::Selection,
        };
        commands.send(export(1, vec![id])).unwrap();
        wait_for(|event| {
            matches!(
                event,
                IoEvent::ExportJob {
                    id: 1,
                    state: JobState::Running,
                    ..
                }
            )
        });
        // The worker cannot finish until after its first wake was drained.
        release.send(()).unwrap();
        wait_for(|event| {
            matches!(
                event,
                IoEvent::ExportJob {
                    id: 1,
                    state: JobState::Completed,
                    completed: 1,
                    ..
                }
            )
        });
        commands.send(export(2, Vec::new())).unwrap();
        wait_for(|event| {
            matches!(
                event,
                IoEvent::ExportJob {
                    id: 2,
                    state: JobState::Failed,
                    ..
                }
            )
        });
        let folder = dir.path().join("empty");
        std::fs::create_dir(&folder).unwrap();
        for _ in 0..2 {
            commands.send(IoCommand::Import(folder.clone())).unwrap();
            wait_for(|event| matches!(event, IoEvent::Busy(false)));
        }
        shutdown(&commands);
    }

    #[test]
    fn selected_jobs_wake_the_desktop_and_duplicates_respect_the_requested_scope() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&directory.path().join(CATALOG_FILE)).unwrap();
        let photos = ["a.jpg", "b.jpg", "c.jpg"].map(|name| {
            let path = directory.path().join(name);
            std::fs::write(&path, b"same image").unwrap();
            Photo {
                path,
                ..Default::default()
            }
        });
        catalog.upsert_photos(&photos).unwrap();
        let ids: Vec<_> = catalog.photos().unwrap().iter().map(|p| p.id).collect();
        let ready = UiWake::default();
        let (commands, events, _, _) = spawn_catalog(
            directory.path().into(),
            Settings {
                auto_discover_drives: false,
                grouping_mode: "off".into(),
                ..Default::default()
            },
            None,
            Arc::new(ExportPlan::execute),
            Arc::new(Settings::save_default),
            false,
            ready.clone(),
        );
        flush(&commands);
        // Drain only on a wake, just as the desktop does between timer ticks.
        let result = |command| {
            ready.begin_poll();
            commands.send(command).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                while !ready.ready(std::task::Waker::noop()) {
                    assert!(Instant::now() < deadline, "no wake for command result");
                    thread::sleep(Duration::from_millis(1));
                }
                ready.begin_poll();
                for event in events.try_iter() {
                    match &event {
                        IoEvent::DuplicateScan(scan) if !scan.phase.is_active() => return event,
                        IoEvent::RenamePrepared { .. } => return event,
                        _ => {}
                    }
                }
            }
        };
        let rename = result(IoCommand::PrepareRename {
            token: 4,
            ids: vec![ids[0]],
            library_root: directory.path().into(),
        });
        assert!(
            matches!(rename, IoEvent::RenamePrepared { token: 4, result: Ok(s) } if s.sources.len() == 1)
        );
        let scan = |id, ids| match result(IoCommand::ScanDuplicates { id, ids }) {
            IoEvent::DuplicateScan(scan) if scan.id == id => scan,
            _ => panic!("expected scan {id}"),
        };
        let selected = scan(1, vec![ids[2], ids[0], ids[2]]);
        assert_eq!(selected.phase, ScanPhase::Completed);
        assert_eq!(selected.total, 2);
        assert_eq!(selected.groups, [vec![ids[0], ids[2]]]);
        let missing = scan(2, vec![ids[0], i64::MAX]);
        assert_eq!(missing.phase, ScanPhase::Failed);
        assert!(missing.errors[0].contains("unknown photo ID"));
        let all = scan(3, Vec::new());
        assert_eq!(all.phase, ScanPhase::Completed);
        assert_eq!(all.total, 3);
        assert_eq!(all.groups, [ids]);
        shutdown(&commands);
    }

    #[test]
    fn decisions_stay_responsive_during_duplicate_reads_and_shutdown_joins_scan() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&directory.path().join("catalog.sqlite3")).unwrap();
        let mut source_photos = Vec::new();
        for name in ["a.raw", "b.raw"] {
            let path = directory.path().join(name);
            let file = std::fs::File::create(&path).unwrap();
            file.set_len(1024 * 1024 * 1024).unwrap();
            source_photos.push(Photo {
                path,
                ..Default::default()
            });
        }
        catalog.upsert_photos(&source_photos).unwrap();
        let id = catalog.photos().unwrap()[0].id;
        let (commands, events, _, _) = start_io(
            directory.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Default::default()
            },
            None,
        );
        commands
            .send(IoCommand::ScanDuplicates {
                id: 42,
                ids: Vec::new(),
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let event = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if matches!(event, IoEvent::DuplicateScan(ref state) if state.stage == crate::duplicates::ScanStage::Verifying && state.phase == ScanPhase::Running)
            {
                break;
            }
        }
        let trashed = PhotoDecision {
            trashed: true,
            ..decision(id, 4)
        };
        commands.send(IoCommand::Decisions(vec![trashed])).unwrap();
        loop {
            match events.recv_timeout(Duration::from_secs(3)).unwrap() {
                IoEvent::Saved => break,
                IoEvent::DuplicateScan(state) => assert_ne!(
                    state.phase,
                    ScanPhase::Completed,
                    "decision writer waited for the entire source scan"
                ),
                _ => {}
            }
        }
        shutdown(&commands);
        assert_eq!(PhotoDecision::from(&catalog.photos().unwrap()[0]), trashed);
        assert!(events.try_iter().any(|event| matches!(event,IoEvent::DuplicateScan(state) if state.id==42 && state.phase==ScanPhase::Cancelled)));
        for photo in source_photos {
            assert_eq!(
                std::fs::metadata(photo.path).unwrap().len(),
                1024 * 1024 * 1024
            );
        }
    }
    #[test]
    fn continuous_group_notifications_cannot_extend_the_batch_deadline() {
        let budget = Duration::from_millis(350);
        let mut elapsed = Duration::ZERO;
        let mut waits = Vec::new();
        // A wake is always ready. Advance an injected monotonic clock rather
        // than depending on scheduler speed or asserting wall-clock latency.
        assert!(wait_for_group_batch(
            || {
                let remaining = budget.checked_sub(elapsed);
                elapsed += Duration::from_millis(100);
                remaining.filter(|wait| !wait.is_zero())
            },
            |remaining| {
                waits.push(remaining);
                Ok(())
            },
        ));
        assert_eq!(waits, [350, 250, 150, 50].map(Duration::from_millis));
        assert!(!wait_for_group_batch(
            || Some(budget),
            |_| Err(crossbeam_channel::RecvTimeoutError::Disconnected),
        ));
    }
    #[test]
    fn grouping_skips_unchanged_hash_batches_and_preserves_epoch_results() {
        let photos = || {
            GroupSamples::new(
                [10, 20, 30]
                    .map(|id| Photo {
                        id,
                        modified_at: if id == 30 { 20_000 } else { id },
                        ..Default::default()
                    })
                    .iter(),
            )
        };
        let mut state = GroupState::default();
        let opts = |mode| GroupingOptions {
            mode,
            hamming_distance: 0,
            ..Default::default()
        };
        let burst = opts(GroupingMode::Burst);
        let visual = opts(GroupingMode::Visual);
        let time = opts(GroupingMode::Time);
        let off = opts(GroupingMode::Off);
        let together = || Some(vec![vec![10, 20], vec![30]]);
        let singles = || Some(vec![vec![10], vec![20], vec![30]]);
        let none = HashMap::new;
        assert_eq!(state.apply(1, Some(photos()), none(), burst), together());
        // No changes to membership for a provisional burst, an isolated
        // photo, a repeat, an unknown ID or an extra coalesced wake.
        for update in [(10, 0), (30, 1), (10, 0), (999, 0)] {
            assert_eq!(state.apply(1, None, [update].into(), burst), None);
        }
        assert_eq!(state.apply(1, None, none(), burst), None);
        // The first hash above must still affect the next comparison.
        assert_eq!(state.apply(1, None, [(20, 1)].into(), burst), singles());
        assert_eq!(state.apply(1, None, [(20, 0)].into(), burst), together());
        // Explicit regroup withdrew the old result, even with equal options.
        assert_eq!(state.apply(2, None, none(), burst), together());
        assert_eq!(state.apply(3, None, none(), off), Some(vec![]));
        assert_eq!(state.apply(3, None, [(10, 2)].into(), off), None);
        assert_eq!(state.apply(4, None, none(), time), together());
        assert_eq!(state.apply(4, None, [(20, 2)].into(), time), None);
        assert_eq!(state.apply(5, None, none(), visual), together());
        // A replacement discards previous hash evidence, even for reused IDs.
        assert_eq!(state.apply(6, Some(photos()), none(), visual), singles());
        assert_eq!(state.apply(6, None, [(10, 7)].into(), visual), None);
        assert_eq!(state.apply(6, None, [(20, 7)].into(), visual), together());
        assert_eq!(
            state.apply(7, Some(GroupSamples::default()), none(), visual),
            Some(vec![])
        );
        assert_eq!(state.apply(7, None, [(20, 5)].into(), visual), None);
    }

    #[test]
    #[ignore]
    fn bench_group_publication() {
        // Isolate result materialization from setup, debounce, and UI work.
        // Adjacent photos are similar, so the provisional bursts all survive.
        let options = GroupingOptions {
            mode: GroupingMode::Burst,
            ..Default::default()
        };
        let photos: Vec<_> = (0..6208)
            .map(|id| Photo {
                id,
                captured_at: Some((id / 8) * 15_000 + (id % 8) * 120),
                ..Default::default()
            })
            .collect();
        for always_publish in [true, false] {
            let mut state = GroupState::default();
            let initial = state
                .apply(
                    1,
                    Some(GroupSamples::new(photos.iter())),
                    HashMap::new(),
                    options,
                )
                .unwrap();
            assert_eq!(initial.len(), photos.len() / 8);
            let mut published = 0;
            let start = Instant::now();
            for batch in photos.chunks(32) {
                let hashes = batch.iter().map(|p| (p.id, (p.id / 8) as u64)).collect();
                let result = state
                    .apply(1, None, hashes, options)
                    .or_else(|| always_publish.then(|| state.cache.groups()));
                if std::hint::black_box(result).is_some() {
                    published += 1;
                }
            }
            let elapsed = start.elapsed();
            let batches = photos.len().div_ceil(32);
            assert_eq!(published, if always_publish { batches } else { 0 });
            eprintln!(
                "{published}/{batches} results in {elapsed:?}, {:?} per batch",
                elapsed / batches as u32
            );
        }
    }

    #[test]
    fn explicit_grouping_interrupts_batching_and_retains_deferred_hashes() {
        let output: GroupSlot = Arc::new(Mutex::new(None));
        let off = GroupingOptions::default();
        let visual = GroupingOptions {
            mode: GroupingMode::Visual,
            hamming_distance: 0,
            ..off
        };
        let photos = [1, 2, 3].map(|id| Photo {
            id,
            trashed: id == 3,
            ..Photo::default()
        });
        // A background pass cannot finish within the test window. Only an
        // explicit request can publish the result we wait for.
        let worker = GroupWorker::start_with_delay(
            output.clone(),
            off,
            UiWake::default(),
            Duration::from_secs(60),
        );
        let check = |mode, expected: Vec<Vec<i64>>| {
            worker.configure(mode, &photos);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(groups) = take(&output) {
                    assert_eq!(groups, expected);
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "explicit request waited for the background batch"
                );
                thread::sleep(Duration::from_millis(1));
            }
        };
        worker.photos(&photos);
        worker.hash(1, 7);
        check(off, vec![]);
        worker.hash(2, 7);
        check(visual, vec![vec![1, 2]]);
        check(off, vec![]);
        worker.hash(2, 9);
        check(visual, vec![vec![1], vec![2]]);
        check(off, vec![]);
        worker.photos(&photos);
        // A later catalog replacement supersedes any old hash evidence.
        worker.hash(1, 9);
        check(visual, vec![vec![1], vec![2]]);
    }

    #[test]
    fn grouping_replaces_obsolete_work_and_applies_hashes_off_ui_thread() {
        let output: GroupSlot = Arc::new(Mutex::new(None));
        let ready = UiWake::default();
        let grouping = GroupWorker::start_with_wake(
            output.clone(),
            GroupingOptions {
                mode: GroupingMode::Visual,
                gap_ms: 1000,
                hamming_distance: 0,
                ..GroupingOptions::default()
            },
            ready.clone(),
        );
        grouping.photos(&[Photo {
            id: 100,
            ..Photo::default()
        }]);
        grouping.photos(&[
            Photo {
                id: 1,
                ..Photo::default()
            },
            Photo {
                id: 2,
                ..Photo::default()
            },
        ]);
        grouping.hash(1, 0);
        grouping.hash(2, 0);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready.ready(std::task::Waker::noop()) {
            assert!(Instant::now() < deadline, "grouping did not wake the UI");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(take(&output), Some(vec![vec![1, 2]]));
    }

    #[test]
    fn published_groups_preserve_clock_and_remote_boundaries() {
        use crate::remote::protocol::{PhotoKey, PhotoRecord};
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        let photos: Vec<_> = ["offset", "camera_local", "", "mtime"]
            .into_iter()
            .cycle()
            .take(8)
            .enumerate()
            .map(|(i, clock)| Photo {
                path: dir.path().join(format!("photo-{i}.jpg")),
                folder: "same folder".into(),
                camera: "same camera".into(),
                captured_at: (clock != "mtime").then_some(1_700_000_000_000),
                capture_time_kind: clock.into(),
                modified_at: 1_700_000_000_000,
                dhash: Some(0),
                ..Photo::default()
            })
            .collect();
        catalog.upsert_photos(&photos).unwrap();
        for (device, root) in [("a", "one"), ("b", "one"), ("a", "two")] {
            let records: Vec<_> = (0..2)
                .map(|i| PhotoRecord {
                    key: PhotoKey {
                        root_id: root.into(),
                        volume_id: "card".into(),
                        relative_path: format!("same folder/remote-{i}.jpg").into(),
                        size_bytes: 1,
                        modified_at: 1_700_000_000_000,
                        companion_path: None,
                        companion_size_bytes: 0,
                        companion_modified_at: 0,
                    },
                    metadata: photos[0].clone(),
                    revision: 1,
                })
                .collect();
            catalog
                .stage_remote("sync", device, root, &records, &[])
                .unwrap();
            catalog
                .finish_remote_sync("sync", device, root, 1, true)
                .unwrap();
        }
        for mode in [
            GroupingMode::Time,
            GroupingMode::Visual,
            GroupingMode::Burst,
        ] {
            let options = GroupingOptions {
                mode,
                ..GroupingOptions::default()
            };
            let output: GroupSlot = Arc::new(Mutex::new(None));
            let grouping = GroupWorker::start(output.clone(), options);
            let photos: PhotoSlot = Arc::new(Mutex::new(None));
            let (events, _) = unbounded();
            let mut snapshots = SnapshotBuilder::default();
            publish(&mut snapshots, &catalog, &photos, &grouping, &events);
            let expected = crate::grouping::group_photos(snapshots.photos(), options);
            assert_eq!(expected.len(), 7);
            assert!(expected.iter().all(|group| group.len() == 2));
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(actual) = take(&output) {
                    assert_eq!(actual, expected, "{mode:?} lost grouping provenance");
                    break;
                }
                assert!(Instant::now() < deadline, "grouping did not complete");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    #[test]
    fn tracked_export_reports_ordered_transitions_and_partial_file_count() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("good.jpg"), b"good").unwrap();
        std::fs::write(source.join("missing.nef"), b"raw").unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        // File counts below exclude Shadowroom's own decision sidecars.
        catalog.set_sidecar_read_only(vec![source.clone()]);
        catalog
            .upsert_photos(&[
                Photo {
                    path: source.join("good.jpg"),
                    ..Photo::default()
                },
                Photo {
                    path: source.join("missing.nef"),
                    companion_path: Some(source.join("missing.jpg")),
                    ..Photo::default()
                },
            ])
            .unwrap();
        for photo in catalog.photos().unwrap() {
            catalog.set_flag(photo.id, Flag::Pick).unwrap();
        }
        let (commands, events, _, _) = start_io(
            dir.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Settings::default()
            },
            None,
        );
        commands
            .send(IoCommand::ExportTracked {
                id: 7,
                destination: dir.path().join("out"),
                kind: ExportKind::Picks,
                ids: vec![],
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut states = Vec::new();
        loop {
            if let IoEvent::ExportJob {
                id,
                state,
                completed,
                error,
            } = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                assert_eq!(id, 7);
                states.push(state);
                if state == JobState::Failed {
                    assert_eq!(completed, 1);
                    assert!(error.unwrap().contains("manifest:"));
                    break;
                }
            }
        }
        assert_eq!(
            states,
            vec![JobState::Queued, JobState::Running, JobState::Failed]
        );
        shutdown(&commands);
    }
    #[test]
    fn tracked_export_queue_is_bounded_and_failure_is_reliable() {
        let dir = tempfile::tempdir().unwrap();
        let (release, blocked) = bounded::<()>(2);
        let exporter: Exporter = Arc::new(move |_| {
            blocked.recv().unwrap();
            Ok(2)
        });
        let (commands, events, _, _) = start_io_with_exporter(
            dir.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Settings::default()
            },
            None,
            exporter,
            Arc::new(|_| Ok(())),
        );
        let request = |id| IoCommand::ExportTracked {
            id,
            destination: dir.path().join(format!("out-{id}")),
            kind: ExportKind::Xmp,
            ids: vec![],
        };
        commands.send(request(1)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut transitions = HashMap::<u64, Vec<JobState>>::new();
        loop {
            if let IoEvent::ExportJob { id, state, .. } = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                transitions.entry(id).or_default().push(state);
                if id == 1 && state == JobState::Running {
                    break;
                }
            }
        }
        commands.send(request(2)).unwrap();
        commands.send(request(3)).unwrap();
        loop {
            if let IoEvent::ExportJob {
                id,
                state,
                completed,
                error,
            } = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                transitions.entry(id).or_default().push(state);
                if id == 3 {
                    assert_eq!(state, JobState::Failed);
                    assert_eq!(completed, 0);
                    assert!(error.unwrap().contains("queue is full"));
                    break;
                }
            }
        }
        release.send(()).unwrap();
        release.send(()).unwrap();
        while transitions
            .get(&2)
            .is_none_or(|states| states.last() != Some(&JobState::Completed))
        {
            if let IoEvent::ExportJob {
                id,
                state,
                completed,
                error,
            } = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                if state == JobState::Completed {
                    assert_eq!(completed, 2);
                    assert!(error.is_none());
                }
                transitions.entry(id).or_default().push(state);
            }
        }
        assert_eq!(
            transitions[&1],
            vec![JobState::Queued, JobState::Running, JobState::Completed]
        );
        assert_eq!(
            transitions[&2],
            vec![JobState::Queued, JobState::Running, JobState::Completed]
        );
        assert_eq!(transitions[&3], vec![JobState::Failed]);
        shutdown(&commands);
    }

    #[test]
    fn decision_runs_share_a_commit_and_isolate_an_invalid_command() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        let photos: Vec<_> = (0..3)
            .map(|i| Photo {
                path: dir.path().join(format!("photo-{i}.jpg")),
                ..Photo::default()
            })
            .collect();
        catalog.upsert_photos(&photos).unwrap();
        let ids: Vec<_> = catalog.photos().unwrap().iter().map(|p| p.id).collect();
        let before = wal_commits(&catalog);
        let run = vec![
            vec![decision(ids[0], 1)],
            vec![decision(ids[0], 3), decision(ids[1], 2)],
            vec![decision(ids[2], 4)],
        ];
        assert!(save_decision_run(&catalog, &run).iter().all(Result::is_ok));
        assert_eq!(wal_commits(&catalog) - before, 1);
        let ratings = |catalog: &Catalog| -> Vec<u8> {
            let mut photos = catalog.photos().unwrap();
            photos.sort_by_key(|p| p.id);
            photos.iter().map(|p| p.rating).collect()
        };
        // Later commands in a run win, exactly as sequential commits would.
        assert_eq!(ratings(&catalog), vec![3, 2, 4]);
        let run = vec![
            vec![decision(ids[0], 5)],
            vec![decision(ids[1], 5), decision(i64::MAX, 5)],
            vec![decision(ids[2], 5)],
        ];
        let results = save_decision_run(&catalog, &run);
        assert!(results[0].is_ok() && results[1].is_err() && results[2].is_ok());
        // The failed command is atomic: its valid member was not applied.
        assert_eq!(ratings(&catalog), vec![5, 2, 5]);
    }
    /// Realistic metadata so JSON parsing cost matches an indexed library.
    fn bench_photo(index: i64) -> Photo {
        Photo {
            path: format!("/bench/shoot/folder{:03}/frame{index:06}.nef", index / 100).into(),
            filename: format!("frame{index:06}.nef"),
            folder: format!("/bench/shoot/folder{:03}", index / 100),
            camera: "NIKON Z 8".into(),
            lens: "NIKKOR Z 24-120mm f/4 S".into(),
            width: 8256,
            height: 5504,
            iso: Some(400),
            aperture: Some(4.0),
            shutter: "1/500".into(),
            focal_length: Some(70.0),
            orientation: 1,
            modified_at: 1704067200000 + index,
            captured_at: Some(1704067200000 + (index / 8) * 15_000 + (index % 8) * 120),
            captured_offset: Some("+05:30".into()),
            capture_time_kind: "offset".into(),
            size_bytes: 60 * 1024 * 1024,
            metadata_version: 2,
            companion_path: Some(
                format!("/bench/shoot/folder{:03}/frame{index:06}.jpg", index / 100).into(),
            ),
            companion_size_bytes: 12 * 1024 * 1024,
            companion_modified_at: 1704067200000 + index,
            dhash: (index % 3 != 0).then_some(index as u64 / 8),
            ..Default::default()
        }
    }

    /// Actor-side snapshot refresh cost (catalog read, sort, grouping input,
    /// slot hand-off) for the refresh shapes seen in practice. Run with
    /// `--release -- --ignored --nocapture bench_snapshot_refresh`.
    #[test]
    #[ignore]
    fn bench_snapshot_refresh() {
        fn best(mut run: impl FnMut() -> Duration) -> Duration {
            (0..5).map(|_| run()).min().unwrap()
        }
        for n in [10_000i64, 50_000] {
            let dir = tempfile::tempdir().unwrap();
            let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
            let photos: Vec<_> = (0..n).map(bench_photo).collect();
            let started = Instant::now();
            for batch in photos.chunks(1024) {
                catalog.upsert_photos(batch).unwrap();
            }
            eprintln!("BENCH {n}: upsert all {:?}", started.elapsed());
            let worker = GroupWorker::start(
                Arc::new(Mutex::new(None)),
                GroupingOptions {
                    mode: GroupingMode::Burst,
                    ..Default::default()
                },
            );
            let slot: PhotoSlot = Arc::new(Mutex::new(None));
            let (events, _rx) = unbounded();
            let mut snapshots = SnapshotBuilder::default();
            let mut refresh = || {
                let started = Instant::now();
                publish(&mut snapshots, &catalog, &slot, &worker, &events);
                let elapsed = started.elapsed();
                std::hint::black_box(take(&slot));
                elapsed
            };
            eprintln!("BENCH {n}: cold refresh {:?}", refresh());
            eprintln!("BENCH {n}: unchanged refresh {:?}", best(&mut refresh));
            let mut next = n;
            let indexing = best(|| {
                let batch: Vec<_> = (next..next + 500).map(bench_photo).collect();
                next += 500;
                catalog.upsert_photos(&batch).unwrap();
                refresh()
            });
            eprintln!("BENCH {n}: refresh after 500 indexed {indexing:?}");
            let mut round = 0u8;
            let decided = best(|| {
                round += 1;
                let decisions: Vec<_> = (1..=100).map(|id| decision(id, round % 6)).collect();
                catalog.set_decisions(&decisions).unwrap();
                refresh()
            });
            eprintln!("BENCH {n}: refresh after 100 decisions {decided:?}");
            let hashed = best(|| {
                round += 1;
                let hashes: Vec<_> = (1..=32).map(|id| (id * 7, u64::from(round))).collect();
                catalog.set_dhashes(&hashes).unwrap();
                refresh()
            });
            eprintln!("BENCH {n}: refresh after 32 hashes {hashed:?}");
        }
    }

    #[test]
    #[ignore]
    fn bench_service_50k() {
        let dir = tempfile::tempdir_in(
            std::env::var_os("SHADOWROOM_INDEX_BENCH_DIR").unwrap_or_else(|| "/tmp".into()),
        )
        .unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        let photos: Vec<_> = (0..50_000i64)
            .map(|index| Photo {
                path: format!("/bench/shoot/folder{:03}/frame{index:06}.nef", index / 100).into(),
                filename: format!("frame{index:06}.nef"),
                folder: format!("/bench/shoot/folder{:03}", index / 100),
                camera: "Bench camera".into(),
                lens: "Bench lens".into(),
                width: 6000,
                height: 4000,
                modified_at: 1704067200000 + index,
                captured_at: Some(1704067200000 + (index / 8) * 15_000 + (index % 8) * 120),
                capture_time_kind: "offset".into(),
                size_bytes: 60 * 1024 * 1024,
                metadata_version: 2,
                dhash: Some(index as u64 / 8),
                ..Default::default()
            })
            .collect();
        for batch in photos.chunks(1024) {
            catalog.upsert_photos(batch).unwrap();
        }
        let groups_tx: GroupSlot = Arc::new(Mutex::new(None));
        let worker = GroupWorker::start(
            groups_tx.clone(),
            GroupingOptions {
                mode: GroupingMode::Burst,
                ..Default::default()
            },
        );
        let photo_slot: PhotoSlot = Arc::new(Mutex::new(None));
        let (events, _rx) = unbounded();
        for pass in 0..3 {
            let started = Instant::now();
            publish(
                &mut SnapshotBuilder::default(),
                &catalog,
                &photo_slot,
                &worker,
                &events,
            );
            eprintln!("BENCH publish 50k pass={pass}: {:?}", started.elapsed());
        }
        let started = Instant::now();
        std::hint::black_box(catalog.photos().unwrap());
        eprintln!("BENCH photos() 50k: {:?}", started.elapsed());
        let started = Instant::now();
        for i in 0..100 {
            catalog
                .set_decisions(&[decision(1 + i, (i % 5) as u8)])
                .unwrap();
        }
        eprintln!("BENCH 100 single-decision commits: {:?}", started.elapsed());
        let started = Instant::now();
        let all: Vec<_> = (0..100)
            .map(|i| decision(1 + i, (i % 5) as u8 + 1))
            .collect();
        catalog.set_decisions(&all).unwrap();
        eprintln!("BENCH 1 commit of 100 decisions: {:?}", started.elapsed());
        let started = Instant::now();
        for i in 0..1000 {
            catalog.set_dhashes(&[(1 + i, 7)]).unwrap();
        }
        eprintln!("BENCH 1000 single dhash commits: {:?}", started.elapsed());
        let hashes: Vec<_> = (0..5000).map(|i| (1 + i, 9u64)).collect();
        let started = Instant::now();
        for chunk in hashes.chunks(32) {
            catalog.set_dhashes(chunk).unwrap();
        }
        eprintln!(
            "BENCH 5000 dhashes in batches of 32: {:?}",
            started.elapsed()
        );
        let started = Instant::now();
        catalog.flush().unwrap();
        eprintln!("BENCH checkpoint: {:?}", started.elapsed());
        let started = Instant::now();
        std::hint::black_box(
            catalog
                .prepare_export(
                    std::path::Path::new("/unused"),
                    false,
                    &(1..=5000).collect::<Vec<_>>(),
                )
                .unwrap(),
        );
        eprintln!("BENCH export plan 5000 ids: {:?}", started.elapsed());
        drop(worker);
        drop(catalog);
        let (commands, events, _, _) = start_io_with_exporter(
            dir.path().into(),
            Settings {
                auto_discover_drives: false,
                ..Settings::default()
            },
            None,
            Arc::new(ExportPlan::execute),
            Arc::new(|_| Ok(())),
        );
        flush(&commands);
        while events.try_recv().is_ok() {}
        let started = Instant::now();
        for i in 0..200 {
            commands
                .send(IoCommand::Decisions(vec![decision(
                    1 + i % 50,
                    (i % 5) as u8,
                )]))
                .unwrap();
        }
        let mut saved = 0;
        while saved < 200 {
            if let IoEvent::Saved = events.recv_timeout(Duration::from_secs(30)).unwrap() {
                saved += 1;
            }
        }
        eprintln!(
            "BENCH actor: 200 queued Decisions commands acknowledged in {:?}",
            started.elapsed()
        );
        shutdown(&commands);
    }
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Finished-index status: plural-correct, and silent about zero counts.
fn index_summary(progress: &crate::indexer::IndexProgress) -> String {
    let mut parts = Vec::new();
    if progress.indexed > 0 || progress.unchanged == 0 {
        parts.push(format!(
            "Indexed {}",
            count(progress.indexed, "photo", "photos")
        ));
    }
    if progress.unchanged > 0 {
        parts.push(format!(
            "{} up to date",
            count(progress.unchanged, "photo", "photos")
        ));
    }
    if progress.errors > 0 {
        parts.push(count(progress.errors, "error", "errors"));
    }
    parts.join(" · ")
}
