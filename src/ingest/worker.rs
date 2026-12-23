//! Bounded command dispatcher. Ingest work never holds up the catalog IO actor.
use super::store::SeenRecord;
use super::*;
use crate::service::{IoEvent, UiWake};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::{
    collections::BTreeSet,
    process::Command as ProcessCommand,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread::{self, JoinHandle},
};

#[derive(Clone, Debug)]
pub enum Command {
    Scan {
        path: PathBuf,
        auto: Option<IngestOptions>,
    },
    ScanCard {
        path: PathBuf,
        auto: Option<IngestOptions>,
    },
    /// A manual folder selection is always reviewed before copying.
    ScanFolders(Vec<PathBuf>),
    /// Check only the supplied deleted paths, or all known library copies
    /// when returning to Import or reconciling changes made outside the app.
    RefreshSeen(Option<Vec<PathBuf>>),
    Plan(IngestOptions),
    Start,
    /// Desktop approval is tied to the exact immutable plan it displayed.
    StartReviewed(Arc<PlanSummary>),
    Pause,
    Resume,
    /// Stop the running import only; the next queued card starts. With no
    /// import running it stops the scan instead.
    Cancel,
    /// What `Worker::send` turns a Cancel of the running import into: it
    /// stopped that job at once, and the dispatcher must never apply it to
    /// the next job (the one a queued card started meanwhile). The number is
    /// the job's launch.
    CancelJob(usize),
    /// Drop one waiting import (by its source) without touching the others.
    Dequeue(PathBuf),
    /// Drop the waiting imports and let the running one finish ("Clear queue",
    /// app exit).
    ClearQueue,
    /// While held (the app is closing), no waiting or new import starts; the
    /// queue is kept, so releasing it (the user stays) loses nothing.
    HoldQueue(bool),
    History(usize),
    MarkImported(Vec<usize>),
    Eject(PathBuf),
}
impl Command {
    fn is_scan(&self) -> bool {
        matches!(
            self,
            Self::Scan { .. } | Self::ScanCard { .. } | Self::ScanFolders(_)
        )
    }

    // A read-only background refresh must not cause a concurrent Catalog
    // deletion to be refused as "wait for import work". The deletion
    // queues its own targeted check behind any refresh already in flight.
    fn blocks_file_changes(&self) -> bool {
        !matches!(self, Self::RefreshSeen(_))
    }
}
#[derive(Clone, Debug)]
pub enum Event {
    Scanning(PathBuf),
    /// The card is being copied, possibly at a new mount point. Nothing scans.
    Busy(PathBuf),
    /// At least one requested root belongs to a waiting import. Report the
    /// first requested path so the view can restore the scan it was showing.
    QueuedSource(PathBuf),
    Batch(Vec<IngestGroup>),
    Scanned(Arc<Scan>),
    Plan(Arc<PlanSummary>),
    /// A card-insertion job chooses its own names. Its preview must never
    /// satisfy a manual request or trigger a retry in the open view.
    AutomaticPlan(Arc<PlanSummary>),
    /// The exact reviewed plan passed admission and will run now or wait in
    /// the queue. An automatic import never consumes the user's job code.
    Accepted(Arc<PlanSummary>),
    Progress(Progress),
    /// Acknowledges a pause or resume with the job's real progress: `Paused`
    /// while paused, otherwise the phase the job resumed into.
    Control(Progress),
    History(serde_json::Value),
    Marked(usize),
    /// Groups of the scan of `source` recorded as imported. A view showing
    /// another card (scanned while this job copies) must not apply them.
    Committed {
        source: PathBuf,
        groups: Vec<(usize, SeenRecord)>,
    },
    /// Changes to the open scan only. Group IDs are scoped to that scan.
    SeenChanged {
        source: PathBuf,
        groups: Vec<(usize, Option<SeenRecord>)>,
    },
    /// Imports waiting for the running job, in the order they will start.
    Queue(Vec<QueuedJob>),
    Ejected(PathBuf),
    Error(String),
}
/// An import accepted while another job copies; it starts when that job ends.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueuedJob {
    pub source: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_sources: Vec<PathBuf>,
    pub volume: String,
    pub photos: usize,
    pub videos: usize,
    pub bytes: u64,
}
impl QueuedJob {
    fn of(plan: &IngestPlan) -> Self {
        Self {
            source: plan.source.clone(),
            additional_sources: plan.additional_sources.clone(),
            volume: plan
                .groups
                .first()
                .map(|g| g.group.volume.clone())
                .unwrap_or_default(),
            photos: plan.photos,
            videos: plan.videos,
            bytes: plan.bytes,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanSummary {
    pub plan: IngestPlan,
    pub space: Vec<super::copy::SpaceProjection>,
    pub ready: bool,
    pub error: Option<String>,
}

#[derive(Default)]
struct Admission {
    /// The first outstanding scan owns scan_control, even while it waits
    /// for the dispatcher. Later scans take it over one at a time.
    scans: usize,
}

pub struct Worker {
    tx: Sender<Command>,
    control: Control,
    /// Scans read only; they never share the copy job's pause/cancel state, so
    /// a second card can be scanned while a job copies.
    scan_control: Control,
    /// Bumped by every ClearQueue: queued imports from before it never start,
    /// even when the running job ends before the dispatcher reads it.
    cancel_epoch: Arc<AtomicUsize>,
    /// Bumped by every job start, so a Cancel names the job it stopped.
    launches: Arc<AtomicUsize>,
    admission: Arc<Mutex<Admission>>,
    /// Set by HoldQueue: queued imports wait even after the running one ends.
    held: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    activity: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}
impl Worker {
    pub fn start(catalog: Catalog, events: Sender<IoEvent>, changed: Sender<()>) -> Self {
        Self::start_with_wake(catalog, events, changed, UiWake::default())
    }
    pub(crate) fn start_with_wake(
        catalog: Catalog,
        tx: Sender<IoEvent>,
        changed: Sender<()>,
        ready: UiWake,
    ) -> Self {
        Self::spawn(
            catalog,
            Events { tx, ready },
            changed,
            Arc::new(DefaultHooks),
        )
    }
    /// A worker whose copy jobs run through `hooks` (fault injection in tests).
    #[cfg(test)]
    pub(super) fn start_with_hooks(
        catalog: Catalog,
        events: Sender<IoEvent>,
        changed: Sender<()>,
        hooks: Arc<dyn CopyHooks>,
    ) -> Self {
        Self::spawn(catalog, events.into(), changed, hooks)
    }
    fn spawn(
        catalog: Catalog,
        events: Events,
        changed: Sender<()>,
        hooks: Arc<dyn CopyHooks>,
    ) -> Self {
        let (tx, rx) = bounded(32);
        let control = Control::default();
        let worker_control = control.clone();
        let scan_control = Control::default();
        let worker_scan_control = scan_control.clone();
        let cancel_epoch = Arc::new(AtomicUsize::new(0));
        let worker_epoch = cancel_epoch.clone();
        let admission = Arc::new(Mutex::new(Admission::default()));
        let worker_admission = admission.clone();
        let launches = Arc::new(AtomicUsize::new(0));
        let worker_launches = launches.clone();
        let held = Arc::new(AtomicBool::new(false));
        let worker_held = held.clone();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop_worker = stopping.clone();
        let activity = Arc::new(AtomicUsize::new(0));
        let worker_activity = activity.clone();
        let thread = thread::Builder::new()
            .name("shadowroom-ingest".into())
            .spawn(move || {
                run(
                    catalog,
                    events,
                    changed,
                    rx,
                    Lanes {
                        control: worker_control,
                        scan: worker_scan_control,
                        cancel_epoch: worker_epoch,
                        launches: worker_launches,
                        admission: worker_admission,
                        held: worker_held,
                        hooks,
                    },
                    stop_worker,
                    worker_activity,
                )
            })
            .expect("Start ingest worker");
        Self {
            tx,
            control,
            scan_control,
            cancel_epoch,
            launches,
            admission,
            held,
            stopping,
            activity,
            thread: Some(thread),
        }
    }
    pub fn send(&self, command: Command) -> Result<()> {
        // Cancellation is immediate even while a scan reads bounded metadata,
        // and so are pause and resume: a second card's scan may be running on
        // the dispatcher, but the copy job must answer at once (the
        // acknowledgement follows from the dispatcher).
        let mut admission = self.admission.lock().unwrap();
        let scanning = command.is_scan();
        if scanning && admission.scans == 0 {
            // Reset before admission. A cancel after send succeeds must
            // survive slow path checks and the before_scan hook.
            self.scan_control.reset();
        }
        // The final copy report precedes indexing. The last snapshot can
        // still say Indexing after finish, or briefly look terminal before it.
        let copying =
            || self.control.snapshot().phase != Phase::Idle && !self.control.is_finished();
        let command = match command {
            // Cancel stops the copying card, or the scan when nothing copies;
            // a second card being scanned (or queued) is left alone. It is
            // applied here, once, and the dispatcher only learns which job it
            // stopped: by the time it reads the command, that job may have
            // ended and a queued card started on the same control.
            Command::Cancel if copying() => {
                let job = self.launches.load(Ordering::Acquire);
                self.control.cancel();
                Command::CancelJob(job)
            }
            Command::Cancel => {
                self.scan_control.cancel();
                Command::Cancel
            }
            command => command,
        };
        match command {
            Command::ClearQueue => {
                self.cancel_epoch.fetch_add(1, Ordering::AcqRel);
            }
            // Immediate, so a job ending before the dispatcher reads the
            // command cannot start the next card.
            Command::HoldQueue(hold) => self.held.store(hold, Ordering::Release),
            Command::Pause if copying() => self.control.pause(),
            Command::Resume if copying() => self.control.resume(),
            _ => {}
        }
        let busy = command.blocks_file_changes();
        if busy {
            self.activity.fetch_add(1, Ordering::AcqRel);
        }
        if let Err(error) = self.tx.try_send(command) {
            if busy {
                self.activity.fetch_sub(1, Ordering::AcqRel);
            }
            return Err(error).context("Import command queue is full or disconnected");
        }
        if scanning {
            admission.scans += 1;
        }
        Ok(())
    }
    /// Includes accepted-but-not-started commands and paused copy jobs.
    pub fn is_busy(&self) -> bool {
        self.activity.load(Ordering::Acquire) != 0
    }
    pub fn stop(mut self) -> Result<()> {
        self.stopping.store(true, Ordering::Release);
        self.control.cancel();
        self.scan_control.cancel();
        drop(self.tx);
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("Ingest worker panicked"))?;
        }
        Ok(())
    }
}
struct Activity(Arc<AtomicUsize>);
impl Activity {
    fn start(activity: &Arc<AtomicUsize>) -> Self {
        activity.fetch_add(1, Ordering::AcqRel);
        Self(activity.clone())
    }
}
impl Drop for Activity {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
/// Signals the dispatcher when the job thread ends, however it ends.
struct Done(Option<Sender<()>>);
impl Drop for Done {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            let _ = done.try_send(());
        }
    }
}
#[derive(Clone)]
struct Events {
    tx: Sender<IoEvent>,
    ready: UiWake,
}
#[cfg(test)]
impl From<Sender<IoEvent>> for Events {
    fn from(tx: Sender<IoEvent>) -> Self {
        Self {
            tx,
            ready: UiWake::default(),
        }
    }
}
fn emit(events: &Events, event: Event) {
    emit_io(events, IoEvent::Ingest(event));
}
fn emit_io(events: &Events, event: IoEvent) {
    if events.tx.send(event).is_ok() {
        events.ready.notify();
    }
}
/// The dispatcher's controls: the copy job's, the scans', and the queue
/// generation that retires queued imports.
struct Lanes {
    control: Control,
    scan: Control,
    cancel_epoch: Arc<AtomicUsize>,
    launches: Arc<AtomicUsize>,
    admission: Arc<Mutex<Admission>>,
    held: Arc<AtomicBool>,
    hooks: Arc<dyn CopyHooks>,
}
/// The running copy job and the imports waiting for it.
struct Jobs {
    running: Option<JoinHandle<Vec<(usize, SeenRecord)>>>,
    /// Source of the running job: a scan or import of it is refused.
    sources: Vec<PathBuf>,
    /// Volume of the running job: the same card mounted at another path is
    /// that job's card too (it resumes there), never a new card to scan.
    volume: Option<String>,
    /// Waiting imports, each with the cancel generation it was accepted in and
    /// an activity guard (app exit and deletion wait for queued work too).
    queue: std::collections::VecDeque<(Arc<PlanSummary>, usize, Activity)>,
}
impl Jobs {
    fn summary(&self) -> Vec<QueuedJob> {
        self.queue
            .iter()
            .map(|(summary, _, _)| QueuedJob::of(&summary.plan))
            .collect()
    }
    fn busy_with(&self, path: &Path, hooks: &dyn CopyHooks) -> bool {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        self.sources
            .iter()
            .any(|source| source.starts_with(&path) || path.starts_with(source))
            || self
                .volume
                .as_deref()
                .filter(|volume| volume.starts_with("uuid:"))
                .is_some_and(|volume| hooks.volume_mounts(volume).contains(&path))
    }
    fn queued(&self, path: &Path) -> bool {
        self.queue.iter().any(|(summary, _, _)| {
            summary
                .plan
                .sources()
                .any(|source| source.starts_with(path) || path.starts_with(source))
        })
    }
}
fn run(
    catalog: Catalog,
    events: Events,
    changed: Sender<()>,
    incoming: Receiver<Command>,
    lanes: Lanes,
    stopping: Arc<AtomicBool>,
    activity: Arc<AtomicUsize>,
) {
    let control = lanes.control;
    let scan_control = lanes.scan;
    match catalog.ingest_reconcile_abandoned() {
        Ok(count) if count > 0 => {
            if let Ok(history) = catalog.ingest_history(100) {
                emit(&events, Event::History(history));
            }
        }
        Err(error) => emit(
            &events,
            Event::Error(format!("Recover abandoned ingest history: {error:#}")),
        ),
        _ => {}
    }
    // Shared with the UI, which only reads it. The first change afterwards makes a copy.
    let mut scanned: Option<Arc<Scan>> = None;
    // Previously imported groups whose primary was missing at the last
    // check. Truly new groups need no history lookup on a library refresh.
    let mut missing = HashSet::new();
    let mut planned: Option<Arc<PlanSummary>> = None;
    // A job can update the scan while its last reviewed plan still exists.
    let mut scan_changed = false;
    let mut jobs = Jobs {
        running: None,
        sources: Vec::new(),
        volume: None,
        queue: std::collections::VecDeque::new(),
    };
    // A finished job wakes the dispatcher, which starts the next queued import.
    let (done_tx, done_rx) = bounded::<()>(4);
    let launch = |summary: Arc<PlanSummary>, jobs: &mut Jobs, guard: Activity| {
        let plan = &summary.plan;
        // A Cancel read from now on names an earlier job unless it was sent
        // after this job became the active one.
        lanes.launches.fetch_add(1, Ordering::AcqRel);
        control.reset();
        jobs.sources = plan.sources().cloned().collect();
        jobs.volume = plan
            .groups
            .first()
            .filter(|_| plan.additional_sources.is_empty())
            .map(|g| g.group.volume.clone());
        // A pause/resume acknowledged before the job thread first
        // reports must read as active, never as `Idle`.
        control.report(&Progress {
            phase: Phase::Queued,
            source: Some(plan.source.clone()),
            additional_sources: plan.additional_sources.clone(),
            ..Progress::default()
        });
        jobs.running = Some(start_job_with_hooks_and_activity(
            summary,
            catalog.clone(),
            control.clone(),
            events.clone(),
            changed.clone(),
            lanes.hooks.clone(),
            Some(guard),
            Some(done_tx.clone()),
        ));
    };
    // The job ended (or was cancelled), or the queue was released: start
    // the oldest import still waiting, unless Clear queue since it was
    // queued retired it, or the queue is held (the app is closing).
    let start_next = |jobs: &mut Jobs| {
        if jobs.running.is_some() || jobs.queue.is_empty() || lanes.held.load(Ordering::Acquire) {
            return;
        }
        let epoch = lanes.cancel_epoch.load(Ordering::Acquire);
        while let Some((summary, accepted, guard)) = jobs.queue.pop_front() {
            if accepted != epoch {
                continue;
            }
            match super::copy::preflight(&summary.plan, &NativeFsStats) {
                Ok(_) => {
                    let _admission = lanes.admission.lock().unwrap();
                    if accepted != lanes.cancel_epoch.load(Ordering::Acquire) {
                        continue;
                    }
                    if lanes.held.load(Ordering::Acquire) {
                        jobs.queue.push_front((summary, accepted, guard));
                        break;
                    }
                    launch(summary, jobs, guard);
                    break;
                }
                Err(error) => emit(
                    &events,
                    Event::Error(format!(
                        "Queued import of {} cannot start: {error:#}",
                        summary.plan.source.display()
                    )),
                ),
            }
        }
        emit(&events, Event::Queue(jobs.summary()));
    };
    loop {
        let command = crossbeam_channel::select! {
            recv(incoming) -> command => match command {
                Ok(command) => Some(command),
                Err(_) => break,
            },
            recv(done_rx) -> _ => None,
        };
        if stopping.load(Ordering::Acquire) {
            break;
        }
        if jobs
            .running
            .as_ref()
            .is_some_and(|j| j.is_finished() || control.is_finished())
        {
            // The copier reports commits directly to the UI. Keep the
            // dispatcher's scan in sync too, so a later deletion can find
            // the new destination without rescanning the source card.
            let committed = jobs.running.take().unwrap().join();
            if let Ok(committed) = committed
                && let Some(scan) = &mut scanned
                && jobs.sources.first() == Some(&scan.source)
                && jobs.sources[1..] == scan.additional_sources
            {
                let mut committed: HashMap<_, _> = committed.into_iter().collect();
                for group in &mut Arc::make_mut(scan).groups {
                    if let Some(seen) = committed.remove(&group.id) {
                        scan_changed = true;
                        group.seen = Some(seen);
                        group.selected = false;
                        missing.remove(&group.id);
                    }
                }
            }
            jobs.sources.clear();
            jobs.volume = None;
        }
        let Some(command) = command else {
            start_next(&mut jobs);
            continue;
        };
        let _command_activity = command
            .blocks_file_changes()
            .then(|| Activity(activity.clone()));
        let scanning = command.is_scan();
        let result = (|| -> Result<()> {
            match command {
                Command::Scan { .. } | Command::ScanCard { .. } | Command::ScanFolders(_) => {
                    let (paths, auto, card_scan) = match command {
                        Command::ScanFolders(paths) => (paths, None, false),
                        Command::Scan { path, auto } => (vec![path], auto, false),
                        Command::ScanCard { path, auto } => (vec![path], auto, true),
                        _ => unreachable!(),
                    };
                    let path = paths.first().context("Choose at least one import folder")?;
                    // A queued plan owns the group IDs of its original scan.
                    // Reusing a root with a different selection of folders
                    // could otherwise mark unrelated files as committed.
                    if !jobs.queue.is_empty()
                        && paths.iter().any(|root| {
                            jobs.queued(&root.canonicalize().unwrap_or_else(|_| root.clone()))
                        })
                    {
                        emit(&events, Event::QueuedSource(path.clone()));
                        return Ok(());
                    }
                    if paths
                        .iter()
                        .any(|root| jobs.busy_with(root, lanes.hooks.as_ref()))
                    {
                        // The card being copied came back (reinserted after a
                        // pull): its job continues by itself; never rescan it
                        // or queue it twice. The app hears so, and a view
                        // waiting for this scan goes back to what it showed.
                        emit(&events, Event::Busy(path.clone()));
                        return Ok(());
                    }
                    lanes.hooks.before_scan(path);
                    scanned = None;
                    missing.clear();
                    planned = None;
                    emit(&events, Event::Scanning(path.clone()));
                    let mut callback = |batch: &[IngestGroup]| {
                        if events.tx.len() < 32 {
                            emit(&events, Event::Batch(batch.to_vec()));
                        }
                    };
                    let result = scan_internal(
                        paths.iter().map(PathBuf::as_path),
                        &catalog,
                        &mut callback,
                        &scan_control,
                        card_scan,
                        |id| {
                            missing.insert(id);
                        },
                    )?;
                    let result = Arc::new(result);
                    emit(&events, Event::Scanned(result.clone()));
                    scanned = Some(result);
                    if let Some(options) = auto {
                        let summary =
                            make_plan(scanned.as_ref().unwrap(), options, &catalog, None)?;
                        emit(&events, Event::AutomaticPlan(summary.clone()));
                        let plan = &summary.plan;
                        ensure!(!plan.groups.is_empty(), "No new media to import");
                        super::copy::preflight(plan, &NativeFsStats)?;
                        let admission = lanes.admission.lock().unwrap();
                        if jobs.running.is_some() || lanes.held.load(Ordering::Acquire) {
                            jobs.queue.push_back((
                                summary,
                                lanes.cancel_epoch.load(Ordering::Acquire),
                                Activity::start(&activity),
                            ));
                            drop(admission);
                            emit(&events, Event::Queue(jobs.summary()));
                        } else {
                            launch(summary, &mut jobs, Activity::start(&activity));
                        }
                    }
                }
                Command::RefreshSeen(removed) => {
                    let Some(scan) = scanned.as_mut() else {
                        return Ok(());
                    };
                    if jobs.sources.contains(&scan.source) {
                        return Ok(());
                    }
                    let groups =
                        refresh_seen(scan, &catalog, &mut missing, removed, &scan_control)?;
                    if !groups.is_empty() {
                        planned = None;
                        emit(
                            &events,
                            Event::SeenChanged {
                                source: scan.source.clone(),
                                groups,
                            },
                        );
                    }
                }
                Command::Plan(options) => {
                    // Planning is pure plus free-space reads, so a second card
                    // can be planned (and queued) while a job copies.
                    // A failed replacement request must not leave the old plan startable.
                    let previous = planned.take();
                    let scan = scanned.as_mut().context("Scan a source folder first")?;
                    // Snapshot the latest cull decisions after all earlier IO commands.
                    let mut decisions = catalog.ingest_source_decisions(&scan.source)?;
                    for root in &scan.additional_sources {
                        decisions.extend(catalog.ingest_source_decisions(root)?);
                    }
                    // Source decisions are an overlay on the scan's defaults.
                    // A deleted row may uncover a companion, or remove the
                    // last decision entirely. Both invalidate a previous plan.
                    let empty = crate::model::PhotoDecision::from(&Photo::default());
                    let mut changed = Vec::new();
                    for (index, group) in scan.groups.iter().enumerate() {
                        let decision = decisions
                            .get(&group.primary.path)
                            .or_else(|| {
                                group
                                    .companion
                                    .as_ref()
                                    .and_then(|f| decisions.get(&f.path))
                            })
                            .copied()
                            .unwrap_or(empty);
                        if crate::model::PhotoDecision::from(&group.photo) != decision {
                            changed.push((index, decision));
                        }
                    }
                    if !changed.is_empty() {
                        scan_changed = true;
                        let groups = &mut Arc::make_mut(scan).groups;
                        for (index, decision) in changed {
                            let photo = &mut groups[index].photo;
                            photo.id = decision.id;
                            photo.rating = decision.rating;
                            photo.flag = decision.flag;
                            photo.label = decision.label;
                            photo.trashed = decision.trashed;
                        }
                    }
                    let summary =
                        make_plan(scan, options, &catalog, previous.filter(|_| !scan_changed))?;
                    emit(&events, Event::Plan(summary.clone()));
                    planned = Some(summary);
                    scan_changed = false;
                }
                Command::Start | Command::StartReviewed(_) => {
                    let summary = planned.as_ref().context("Compute an import plan first")?;
                    if let Command::StartReviewed(reviewed) = &command {
                        ensure!(
                            Arc::ptr_eq(summary, reviewed),
                            "The import changed. Review its new names before importing"
                        );
                    }
                    let accepted = || {
                        if matches!(command, Command::StartReviewed(_)) {
                            emit(&events, Event::Accepted(summary.clone()));
                        }
                    };
                    let plan = &summary.plan;
                    ensure!(!plan.groups.is_empty(), "No media selected for import");
                    super::copy::preflight(plan, &NativeFsStats)?;
                    let admission = lanes.admission.lock().unwrap();
                    if jobs.running.is_some() || lanes.held.load(Ordering::Acquire) {
                        ensure!(
                            !plan
                                .sources()
                                .any(|root| jobs.busy_with(root, lanes.hooks.as_ref())),
                            "This source is already importing"
                        );
                        ensure!(
                            !plan.sources().any(|root| jobs.queued(root)),
                            "This source is already queued"
                        );
                        jobs.queue.push_back((
                            summary.clone(),
                            lanes.cancel_epoch.load(Ordering::Acquire),
                            Activity::start(&activity),
                        ));
                        drop(admission);
                        accepted();
                        emit(&events, Event::Queue(jobs.summary()));
                    } else {
                        // A very short job can report progress immediately.
                        // Acknowledge before the copier can publish anything.
                        accepted();
                        launch(summary.clone(), &mut jobs, Activity::start(&activity));
                    }
                }
                Command::Pause => {
                    ensure!(jobs.running.is_some(), "No active import");
                    control.pause();
                    emit(&events, Event::Control(control.snapshot()));
                }
                Command::Resume => {
                    ensure!(jobs.running.is_some(), "No active import");
                    control.resume();
                    emit(&events, Event::Control(control.snapshot()));
                }
                // A scan's cancel was immediate in `Worker::send`.
                Command::Cancel => {}
                Command::CancelJob(job) => {
                    // Already stopped in `Worker::send`; its end starts the
                    // next queued card, which this Cancel never touches.
                    if jobs.running.is_some() && lanes.launches.load(Ordering::Acquire) == job {
                        control.cancel();
                    }
                }
                Command::Dequeue(source) => {
                    let before = jobs.queue.len();
                    jobs.queue
                        .retain(|(summary, _, _)| summary.plan.source != source);
                    if jobs.queue.len() != before {
                        emit(&events, Event::Queue(jobs.summary()));
                    }
                }
                Command::ClearQueue => {
                    if !jobs.queue.is_empty() {
                        jobs.queue.clear();
                        emit(&events, Event::Queue(Vec::new()));
                    }
                }
                // Holding was immediate in `Worker::send`; a release starts
                // the next card when nothing copies.
                Command::HoldQueue(_) => start_next(&mut jobs),
                Command::History(limit) => {
                    emit(&events, Event::History(catalog.ingest_history(limit)?))
                }
                Command::MarkImported(ids) => {
                    ensure!(jobs.running.is_none(), "Cannot mark files during import");
                    let scan = scanned.as_mut().context("Scan a source folder first")?;
                    let ids: HashSet<_> = ids.into_iter().collect();
                    ensure!(
                        !ids.is_empty()
                            && ids.is_subset(&scan.groups.iter().map(|group| group.id).collect()),
                        "Choose valid scan group IDs to mark"
                    );
                    let selected: Vec<_> = scan
                        .groups
                        .iter()
                        .filter(|g| ids.contains(&g.id))
                        .cloned()
                        .collect();
                    let count = catalog.ingest_mark_imported(&selected)?;
                    scan_changed = true;
                    let mut marked = Vec::new();
                    for group in &mut Arc::make_mut(scan).groups {
                        if ids.contains(&group.id) {
                            group.seen = catalog.ingest_seen(group)?;
                            missing.remove(&group.id);
                            group.selected = false;
                            if let Some(seen) = &group.seen {
                                marked.push((group.id, seen.clone()));
                            }
                        }
                    }
                    planned = None;
                    // Update only the marked groups. Re-sending the whole scan would
                    // reset every other checkbox the user changed to scan defaults.
                    emit(
                        &events,
                        Event::Committed {
                            source: scan.source.clone(),
                            groups: marked,
                        },
                    );
                    emit(&events, Event::Marked(count));
                }
                Command::Eject(path) => {
                    // Another card than the one copying may go: it is not read.
                    let path_key = path.canonicalize().unwrap_or_else(|_| path.clone());
                    ensure!(
                        !jobs.busy_with(&path, lanes.hooks.as_ref())
                            && !jobs.queue.iter().any(|(summary, _, _)| summary
                                .plan
                                .sources()
                                .any(|source| source.starts_with(&path_key))),
                        "Import is still using the device; wait for completion before ejecting"
                    );
                    eject(&path)?;
                    emit(&events, Event::Ejected(path));
                }
            }
            Ok(())
        })();
        if scanning {
            let mut admission = lanes.admission.lock().unwrap();
            admission.scans -= 1;
            if admission.scans > 0 {
                scan_control.reset();
            }
        }
        if let Err(error) = result {
            emit(&events, Event::Error(format!("{error:#}")));
        }
    }
    control.cancel();
    jobs.queue.clear();
    if let Some(job) = jobs.running {
        let _ = job.join();
    }
}
fn refresh_seen(
    scan: &mut Arc<Scan>,
    catalog: &Catalog,
    missing: &mut HashSet<usize>,
    removed: Option<Vec<PathBuf>>,
    control: &Control,
) -> Result<Vec<(usize, Option<SeenRecord>)>> {
    let removed = removed.map(|paths| paths.into_iter().collect::<HashSet<_>>());
    let sources: Vec<_> = std::iter::once(scan.source.clone())
        .chain(scan.additional_sources.iter().cloned())
        .collect();
    let mut moves = relocate::Search::new(&sources, control);
    let mut changes = Vec::new();
    for (index, group) in scan.groups.iter().enumerate() {
        let path = group.seen.as_ref().and_then(|s| s.destination.as_ref());
        let check = match &removed {
            Some(paths) => path.is_some_and(|p| paths.contains(p)),
            None => {
                missing.contains(&group.id)
                    || path.is_some_and(|p| crate::library::verifiably_missing(p))
            }
        };
        if !check {
            continue;
        }
        // There may be another verified import of this file, or an explicit
        // mark, in an older job. Never erase history to make an item new.
        // Our own deletion already identified the removed paths. Avoid
        // walking a whole library in response to an ordinary Trash action.
        // A previous scan already searched for missing originals. Refresh
        // their receipts and cached paths cheaply on each view switch. A
        // newly missing path or a fresh source scan can search for moves.
        let search = (removed.is_none() && path.is_some()).then_some(&mut moves);
        let seen = catalog.ingest_match(group, search, || {})?;
        if seen != group.seen {
            changes.push((index, seen));
        }
    }
    moves.save(catalog)?;
    // Apply only after every lookup succeeded. The worker and UI must see
    // the same set of updates, even if a query fails halfway through.
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    let scan = Arc::make_mut(scan);
    for (index, seen) in &mut changes {
        let group = &mut scan.groups[*index];
        *index = group.id;
        group.selected = seen.is_none();
        group.seen.clone_from(seen);
        if group.selected {
            missing.insert(group.id);
        } else {
            missing.remove(&group.id);
        }
    }
    Ok(changes)
}

fn make_plan(
    scan: &Scan,
    options: IngestOptions,
    catalog: &Catalog,
    previous: Option<Arc<PlanSummary>>,
) -> Result<Arc<PlanSummary>> {
    // Never change a plan retained by a queued job, the UI or StartReviewed.
    // Every successful request returns a fresh Arc, even when names are reused.
    let previous = previous
        .filter(|summary| summary.ready)
        .and_then(Arc::into_inner)
        .map(|summary| summary.plan);
    let plan = plan_with_previous(scan, options, catalog.ingest_sequences()?, previous)?;
    // The common case only needs one set of filesystem probes. Invalid
    // plans still show how much space each destination would need.
    let (space, error) = match super::copy::preflight(&plan, &NativeFsStats) {
        Ok(space) => (space, None),
        Err(e) => (
            super::copy::space(&plan, &NativeFsStats)?,
            Some(format!("{e:#}")),
        ),
    };
    // Keep a single copy of every expanded name, source and group across
    // the UI, planning worker, queue and copy thread.
    Ok(Arc::new(PlanSummary {
        ready: error.is_none(),
        error,
        plan,
        space,
    }))
}

/// The recursive indexer skips hidden/system names and never descends through
/// links. Keep an explicit scan for any such child, or if its parent had errors.
fn already_indexed(folder: &Path, finished: &HashSet<&Path>) -> bool {
    let Some(parent) = folder.ancestors().skip(1).find(|p| finished.contains(p)) else {
        return false;
    };
    folder
        .strip_prefix(parent)
        .is_ok_and(|relative| relative.iter().all(indexer::allowed_name))
        && folder.canonicalize().is_ok_and(|path| path == folder)
}

fn index_imported_photos(
    catalog: &Catalog,
    photos: &HashMap<i64, SourceIdentity>,
    control: &Control,
    events: &Events,
) {
    if control.is_cancelled() {
        return;
    }
    // Only stills need metadata and XMP. A dedicated video root can contain
    // unrelated shoots and should not become a catalog source.
    let folders: BTreeSet<_> = photos
        .values()
        .filter_map(|p| p.primary.0.parent())
        .collect();
    let mut finished = HashSet::new();
    for folder in folders {
        if control.is_cancelled() {
            break;
        }
        if already_indexed(folder, &finished) {
            continue;
        }
        let index = indexer::Indexer::start(
            catalog.clone(),
            folder.to_owned(),
            indexer::IndexOptions::default(),
        );
        let complete = loop {
            if control.is_cancelled() {
                index.cancel();
            }
            match index.recv_timeout(Duration::from_millis(50)) {
                Ok(indexer::IndexEvent::Finished(progress)) => break progress.errors == 0,
                Ok(indexer::IndexEvent::Failed { message, .. }) => {
                    // Ingest errors fail the current source scan, which may
                    // already belong to another card. This is a catalog error.
                    emit_io(
                        events,
                        IoEvent::Error(format!(
                            "Index imported files in {}: {message}",
                            folder.display()
                        )),
                    );
                    break false;
                }
                Ok(indexer::IndexEvent::Cancelled(_))
                | Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break false,
                _ => {}
            }
        };
        if let Err(error) = index.join() {
            emit_io(
                events,
                IoEvent::Error(format!(
                    "Index imported files in {}: {error:#}",
                    folder.display()
                )),
            );
        } else if complete {
            finished.insert(folder);
        }
    }
}

#[cfg(test)]
pub(super) fn start_job_with_hooks(
    plan: IngestPlan,
    catalog: Catalog,
    control: Control,
    events: Sender<IoEvent>,
    changed: Sender<()>,
    hooks: Arc<dyn CopyHooks>,
) -> JoinHandle<Vec<(usize, SeenRecord)>> {
    let summary = Arc::new(PlanSummary {
        plan,
        space: Vec::new(),
        ready: true,
        error: None,
    });
    start_job_with_hooks_and_activity(
        summary,
        catalog,
        control,
        events.into(),
        changed,
        hooks,
        None,
        None,
    )
}
#[allow(clippy::too_many_arguments)]
fn start_job_with_hooks_and_activity(
    summary: Arc<PlanSummary>,
    catalog: Catalog,
    control: Control,
    events: Events,
    changed: Sender<()>,
    hooks: Arc<dyn CopyHooks>,
    activity: Option<Activity>,
    done: Option<Sender<()>>,
) -> JoinHandle<Vec<(usize, SeenRecord)>> {
    thread::Builder::new()
        .name("shadowroom-ingest-copy".into())
        .spawn(move || {
            let _activity = activity;
            let plan = &summary.plan;
            // Wakes the dispatcher once every event of this job is sent.
            let _done = Done(done);
            let mut latest = Progress {
                total: plan.groups.len(),
                total_bytes: plan.bytes,
                library_root: Some(plan.options.library_root.clone()),
                source: Some(plan.source.clone()),
                additional_sources: plan.additional_sources.clone(),
                phase: Phase::Queued,
                ..Default::default()
            };
            control.report(&latest);
            let mut committed = Vec::new();
            let mut missing = HashSet::new();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::copy::execute_with_commits(
                    plan,
                    &catalog,
                    &control,
                    &NativeFsStats,
                    hooks.as_ref(),
                    |progress| {
                        latest = progress.clone();
                        control.report(progress);
                        if events.tx.len() < 64 && !progress.phase.is_terminal() {
                            emit(&events, Event::Progress(progress.clone()));
                        }
                    },
                    |group, id, record| {
                        // Another process could remove an early group while a
                        // long job is still copying. Only then look for an older
                        // intact primary or an explicit mark in the ledger.
                        if let Some(path) = record.destinations.first()
                            && crate::library::verifiably_missing(path)
                        {
                            missing.insert(path.clone());
                            if let Ok(Some(seen)) = catalog.ingest_seen(group) {
                                committed.push((group.id, seen));
                            }
                        } else {
                            committed.push((group.id, SeenRecord::committed(group, id, record)));
                        }
                    },
                )
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Import worker panicked")));
            match result {
                Ok((mut report, verified)) => {
                    emit(
                        &events,
                        Event::Committed {
                            source: plan.source.clone(),
                            groups: committed.clone(),
                        },
                    );
                    let mut indexing = report.progress.clone();
                    indexing.phase = Phase::Indexing;
                    indexing.imported_photos = Arc::default();
                    control.report(&indexing);
                    emit(&events, Event::Progress(indexing));
                    // Keep the historical common parent of all primary destinations
                    // for Reveal and automation, independently of the stills to cull.
                    let folders = report
                        .records
                        .iter()
                        .filter_map(|r| r.destinations.first()?.parent());
                    report.progress.imported_folder = folders
                        .clone()
                        .min()
                        .zip(folders.max())
                        .and_then(|(first, last)| {
                            first.ancestors().find(|parent| last.starts_with(parent))
                        })
                        .map(Path::to_path_buf);
                    index_imported_photos(
                        &catalog,
                        &report.progress.imported_photos,
                        &control,
                        &events,
                    );
                    if !missing.is_empty() {
                        Arc::make_mut(&mut report.progress.imported_photos)
                            .retain(|_, identity| !missing.contains(&identity.primary.0));
                    }
                    let _ = changed.try_send(());
                    if let Ok(history) = catalog.ingest_history(100) {
                        emit(&events, Event::History(history));
                    }
                    verified.retain_valid(&mut report);
                    control.finish();
                    report.progress.job_code.clone_from(&plan.options.job_code);
                    emit(&events, Event::Progress(report.progress));
                    committed
                }
                Err(error) => {
                    // Job failures are terminal; ancillary command errors remain
                    // ordinary Event::Error diagnostics in the dispatcher.
                    latest.phase = Phase::Failed;
                    latest.job_code.clone_from(&plan.options.job_code);
                    latest.errors.push(format!("{error:#}"));
                    let _ = changed.try_send(());
                    control.finish();
                    emit(&events, Event::Progress(latest));
                    emit(&events, Event::Error(format!("{error:#}")));
                    Vec::new()
                }
            }
        })
        .expect("Start import copy worker")
}
/// Only discovered removable mount roots are eligible. A temp directory is never
/// passed to a system eject command, including through automation.
pub fn eject(path: &Path) -> Result<()> {
    let path = path.canonicalize()?;
    let drive = indexer::discover_drives()
        .into_iter()
        .find(|d| d.removable && d.path.canonicalize().ok().as_ref() == Some(&path))
        .context("Eject unsupported: path is not a discovered removable volume mount root")?;
    let _ = drive;
    #[cfg(target_os = "linux")]
    {
        let output = ProcessCommand::new("gio")
            .args(["mount", "-e"])
            .arg(&path)
            .output()
            .context("Run gio mount -e (install a desktop volume manager)")?;
        ensure!(
            output.status.success(),
            "Eject failed (device may be busy): {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let output = ProcessCommand::new("diskutil")
            .arg("eject")
            .arg(&path)
            .output()?;
        ensure!(
            output.status.success(),
            "Eject failed (device may be busy): {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        anyhow::bail!("Eject is unsupported on this platform")
    }
}

#[cfg(test)]
mod busy_tests {
    use super::*;

    fn wait_for(rx: &Receiver<IoEvent>, wanted: impl Fn(&Event) -> bool) -> Event {
        loop {
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                IoEvent::Ingest(event) if wanted(&event) => return event,
                IoEvent::Ingest(Event::Error(error)) | IoEvent::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
    }

    #[test]
    fn cancel_after_copy_stops_the_slow_scan_but_not_the_next_one() -> Result<()> {
        struct SlowScan {
            slow: PathBuf,
            started: Sender<()>,
            release: Receiver<()>,
        }
        impl CopyHooks for SlowScan {
            fn before_scan(&self, path: &Path) {
                if path == self.slow {
                    self.started.send(()).unwrap();
                    self.release.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            }
        }
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let catalog = Catalog::open(&root.join("catalog.db"))?;
        let [a, b, c] = ["a", "b", "c"].map(|name| root.join(name));
        for folder in [&a, &b, &c] {
            fs::create_dir(folder)?;
            fs::write(folder.join("clip.mov"), b"video")?;
        }
        let (events, rx) = crossbeam_channel::unbounded();
        let (changed, _) = bounded(1);
        let (started, entered) = bounded(1);
        let (release, go) = bounded(1);
        let worker = Worker::start_with_hooks(
            catalog,
            events,
            changed,
            Arc::new(SlowScan {
                slow: b.clone(),
                started,
                release: go,
            }),
        );
        worker.send(Command::Scan {
            path: a,
            auto: Some(IngestOptions {
                library_root: root.join("library"),
                include_videos: true,
                ..Default::default()
            }),
        })?;
        let terminal = wait_for(
            &rx,
            |e| matches!(e, Event::Progress(p) if p.phase.is_terminal()),
        );
        assert!(matches!(terminal, Event::Progress(p) if p.phase == Phase::Completed));
        worker.send(Command::Scan {
            path: b,
            auto: None,
        })?;
        entered.recv_timeout(Duration::from_secs(5))?;
        worker.send(Command::Scan {
            path: c.clone(),
            auto: None,
        })?;
        worker.send(Command::Cancel)?;
        release.send(())?;
        let result = wait_for(&rx, |e| matches!(e, Event::Scanned(_) | Event::Error(_)));
        assert!(matches!(result, Event::Error(message) if message == "Import cancelled"));
        let next = wait_for(&rx, |e| matches!(e, Event::Scanned(_)));
        assert!(matches!(next, Event::Scanned(scan) if scan.source == c && scan.groups.len() == 1));
        worker.stop()
    }

    #[test]
    fn post_copy_index_errors_do_not_fail_the_current_scan_and_cancel_skips_roots() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let catalog = Catalog::open(&root.join("catalog.db"))?;
        let photos = [("gone/a.jpg", 1), ("missing/b.jpg", 2)]
            .into_iter()
            .map(|(name, id)| {
                (
                    id,
                    SourceIdentity {
                        primary: (root.join(name), 0, 1),
                        companion: None,
                    },
                )
            })
            .collect();
        let (tx, rx) = crossbeam_channel::unbounded();
        let events = Events::from(tx);
        let control = Control::default();
        index_imported_photos(&catalog, &photos, &control, &events);
        for _ in 0..2 {
            assert!(
                matches!(rx.try_recv()?, IoEvent::Error(message) if message.contains("Index imported files"))
            );
        }
        control.cancel();
        index_imported_photos(&catalog, &photos, &control, &events);
        assert!(rx.is_empty());
        Ok(())
    }

    #[test]
    fn disappearing_source_decisions_fall_back_to_the_companion_then_defaults() -> Result<()> {
        use crate::model::{ColorLabel, PhotoDecision};
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let source = root.join("card");
        fs::create_dir(&source)?;
        let catalog = Catalog::open(&root.join("catalog.db"))?;
        for name in ["A.ORF", "A.JPG"] {
            let path = source.join(name);
            fs::write(&path, b"photo")?;
            catalog.upsert_photos(&[Photo {
                path,
                filename: name.into(),
                ..Default::default()
            }])?;
        }
        let photos = catalog.photos()?;
        let id = |name: &str| {
            photos
                .iter()
                .find(|p| p.path == source.join(name))
                .unwrap()
                .id
        };
        let primary = PhotoDecision {
            id: id("A.ORF"),
            rating: 5,
            flag: Flag::Pick,
            label: ColorLabel::Green,
            trashed: false,
        };
        let companion = PhotoDecision {
            id: id("A.JPG"),
            rating: 1,
            flag: Flag::Reject,
            label: ColorLabel::Red,
            trashed: false,
        };
        catalog.set_decisions(&[primary, companion])?;
        let (events, rx) = crossbeam_channel::unbounded();
        let (changed, _) = bounded(1);
        let worker = Worker::start(catalog.clone(), events, changed);
        worker.send(Command::Scan {
            path: source,
            auto: None,
        })?;
        wait_for(&rx, |e| matches!(e, Event::Scanned(_)));
        let review = || -> Result<Option<PhotoDecision>> {
            worker.send(Command::Plan(IngestOptions {
                library_root: root.join("library"),
                ..Default::default()
            }))?;
            let Event::Plan(summary) = wait_for(&rx, |e| matches!(e, Event::Plan(_))) else {
                unreachable!()
            };
            Ok(summary
                .plan
                .groups
                .first()
                .map(|g| PhotoDecision::from(&g.group.photo)))
        };
        let remove = |id| {
            catalog
                .connection
                .lock()
                .unwrap()
                .execute("DELETE FROM photos WHERE id=?1", [id])
        };
        assert_eq!(review()?, Some(primary));
        remove(primary.id)?;
        assert_eq!(review()?, Some(companion));
        catalog.set_decisions(&[PhotoDecision {
            trashed: true,
            ..companion
        }])?;
        assert_eq!(review()?, None);
        remove(companion.id)?;
        assert_eq!(review()?, Some(PhotoDecision::from(&Photo::default())));
        worker.stop()
    }

    #[test]
    fn recursive_index_coverage_respects_skipped_names_and_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let finished = HashSet::from([root.as_path()]);
        for (name, covered) in [
            ("day1/morning", true),
            ("day1/.private/afternoon", false),
            ("target/evening", false),
        ] {
            let folder = root.join(name);
            fs::create_dir_all(&folder).unwrap();
            assert_eq!(already_indexed(&folder, &finished), covered);
            assert!(!already_indexed(&folder, &HashSet::new()));
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("day1"), root.join("linked")).unwrap();
            assert!(!already_indexed(&root.join("linked/morning"), &finished));
        }
    }

    struct Mounted(Vec<PathBuf>);
    impl CopyHooks for Mounted {
        fn volume_mounts(&self, volume: &str) -> Vec<PathBuf> {
            if volume == "uuid:7E57-CA4D" {
                self.0.clone()
            } else {
                Vec::new()
            }
        }
    }

    fn jobs(volume: &str) -> Jobs {
        Jobs {
            running: None,
            sources: vec![PathBuf::from("/run/media/u/EOS_DIGITAL")],
            volume: Some(volume.into()),
            queue: std::collections::VecDeque::new(),
        }
    }

    #[test]
    fn a_multi_folder_job_protects_every_source_and_its_mount() {
        let mut copying = jobs("");
        let hooks = Mounted(vec![]);
        copying.sources.push("/run/media/u/SECOND/shoot".into());
        for path in [
            "/run/media/u/SECOND",
            "/run/media/u/SECOND/shoot",
            "/run/media/u/SECOND/shoot/day1",
        ] {
            assert!(copying.busy_with(Path::new(path), &hooks));
        }
        assert!(!copying.busy_with(Path::new("/run/media/u/SECOND/another"), &hooks));
    }

    #[test]
    fn the_copying_card_at_a_new_mount_point_is_busy_not_a_new_card() {
        let moved = PathBuf::from("/run/media/u/EOS_DIGITAL1");
        let hooks = Mounted(vec![moved.clone()]);
        let copying = jobs("uuid:7E57-CA4D");
        assert!(copying.busy_with(Path::new("/run/media/u/EOS_DIGITAL"), &hooks));
        assert!(copying.busy_with(&moved, &hooks));
        assert!(!copying.busy_with(Path::new("/run/media/u/CARD_B"), &hooks));
        // A label is not an identity: the same name may be another card.
        let label = jobs("label:EOS_DIGITAL");
        assert!(!label.busy_with(&moved, &Mounted(vec![moved.clone()])));
    }
}
