use super::protocol::*;
use crate::{
    catalog::Catalog,
    indexer::{self, IndexEvent, IndexOptions, Indexer},
    media::MediaPipeline,
    model::Photo,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct AgentOptions {
    pub state_dir: PathBuf,
    pub roots: Vec<PathBuf>,
    pub discover_drives: bool,
    pub workers: usize,
    pub jpeg_cache_bytes: u64,
    /// Shared media working-set admission budget, including cached pixels and
    /// in-flight decodes. Native RAW estimates for 24 MP exceed 512 MiB.
    pub decode_budget_bytes: usize,
    /// How long to wait for a previous agent on the same state directory to
    /// release it before failing; see [`STATE_LOCK_WAIT`].
    pub state_lock_wait: Duration,
}
impl AgentOptions {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            roots: Vec::new(),
            discover_drives: true,
            workers: 4,
            jpeg_cache_bytes: 4 * 1024 * 1024 * 1024,
            decode_budget_bytes: 2 * 1024 * 1024 * 1024,
            state_lock_wait: STATE_LOCK_WAIT,
        }
    }
}
#[derive(Default, Serialize, Deserialize)]
struct Manifest {
    revision: u64,
    records: BTreeMap<PathBuf, PhotoRecord>,
    deleted: BTreeMap<PathBuf, u64>,
    /// Identity of this revision history, reported in `Synced`. Created with
    /// the manifest; manifests written by older agents gain one on load.
    #[serde(default)]
    history: Option<String>,
}
struct Root {
    info: RemoteRoot,
    catalog: Catalog,
    manifest_path: PathBuf,
    manifest: Mutex<Manifest>,
    indexing: IndexLock,
}
/// Serializes index/analyze per root. Waiters block on a condition variable;
/// cancellation and session end wake them (see [`State::wake_waiters`]).
#[derive(Default)]
struct IndexLock {
    busy: Mutex<bool>,
    changed: Condvar,
}
struct IndexGuard<'a>(&'a IndexLock);
impl Drop for IndexGuard<'_> {
    fn drop(&mut self) {
        *self.0.busy.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.0.changed.notify_all();
    }
}
impl IndexLock {
    fn acquire(&self, stop: &AtomicBool) -> Result<IndexGuard<'_>> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            // Checked under the mutex that `wake` takes, so a cancellation
            // between this check and the wait cannot be missed.
            check(stop)?;
            if !*busy {
                *busy = true;
                return Ok(IndexGuard(self));
            }
            busy = self.changed.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
    }
    fn wake(&self) {
        let _busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        self.changed.notify_all();
    }
}
struct State {
    _state_lock: File,
    hello: Hello,
    roots: Vec<Root>,
    media: MediaPipeline,
    jpeg_cache: super::client::PreviewCache,
}
pub struct Agent {
    state: Arc<State>,
    workers: usize,
}
type Stops = Arc<Mutex<HashMap<u64, Arc<Control>>>>;
struct Work {
    id: u64,
    request: Request,
    control: Arc<Control>,
}
/// Longest a windowed stream waits with no credit at all. Session end and
/// cancellation wake it at once; this frees the worker (one of four) when a
/// live client stopped consuming without its Cancel reaching the agent. A
/// client returns credit each FLOW_WINDOW/2 frames it consumes, so only a
/// consumer stalled this long on half a window gives up its stream.
const CREDIT_WAIT: Duration = Duration::from_secs(60);
/// Per-request cancellation plus the optional credit window of its stream.
struct Control {
    stop: Arc<AtomicBool>,
    /// None: unwindowed (legacy client or non-metadata request).
    credit: Mutex<Option<u64>>,
    changed: Condvar,
    credit_wait: Duration,
}
impl Control {
    fn new(window: Option<u32>) -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            credit: Mutex::new(window.map(u64::from)),
            changed: Condvar::new(),
            credit_wait: CREDIT_WAIT,
        }
    }
    fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _credit = self.credit.lock().unwrap_or_else(|e| e.into_inner());
        self.changed.notify_all();
    }
    fn grant(&self, frames: u32) {
        let mut credit = self.credit.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(credit) = credit.as_mut() {
            *credit = credit.saturating_add(u64::from(frames));
            self.changed.notify_all();
        }
    }
    /// Whether [`Self::acquire`] would return without blocking.
    fn ready(&self) -> bool {
        let credit = self.credit.lock().unwrap_or_else(|e| e.into_inner());
        credit.is_none_or(|available| available > 0)
    }
    /// Take one frame of credit, blocking while the window is exhausted, for
    /// at most `credit_wait` without any grant (each grant ends this wait).
    fn acquire(&self) -> Result<()> {
        let deadline = Instant::now() + self.credit_wait;
        let mut credit = self.credit.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            check(&self.stop)?;
            match credit.as_mut() {
                None => return Ok(()),
                Some(available) if *available > 0 => {
                    *available -= 1;
                    return Ok(());
                }
                Some(_) => (),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(
                !remaining.is_zero(),
                "Client stopped returning stream credit"
            );
            credit = self
                .changed
                .wait_timeout(credit, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}
/// Records copied out of the manifest per lock hold while streaming Photos, so
/// a huge listing is never cloned whole and refreshes are not blocked by writes.
const PHOTOS_CHUNK: usize = 256;

// Keep the existing single-frame JPEG transport bounded while encoding, too.
// Checking only after encoding allowed an oversized representation to grow
// until the encoder finished, even though it could never be transmitted.
#[derive(Default)]
struct JpegPayload(Vec<u8>);
impl Write for JpegPayload {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_PAYLOAD.saturating_sub(self.0.len()) {
            return Err(std::io::Error::other(
                "Preview exceeds protocol payload limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// IndexJob's public Drop cancels but does not join. Keep the source worker
// inside the agent lifecycle even when a protocol write fails mid-index.
struct JoinedIndex(Option<crate::indexer::IndexJob>);
impl std::ops::Deref for JoinedIndex {
    type Target = crate::indexer::IndexJob;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}
impl JoinedIndex {
    fn join(mut self) -> Result<()> {
        self.0.take().unwrap().join()
    }
}
impl Drop for JoinedIndex {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            job.cancel();
            let _ = job.join();
        }
    }
}

impl Agent {
    /// Validate storage before creating it: the agent never stores state on a served root.
    /// `discover_drives=false` is useful for explicit allowlists and isolated tests.
    pub fn new(options: AgentOptions) -> Result<Self> {
        ensure!(
            options.decode_budget_bytes > 0,
            "Decode budget must be positive"
        );
        let mut paths = options.roots;
        if options.discover_drives {
            paths.extend(indexer::discover_drives().into_iter().map(|d| d.path));
        }
        let mut paths = paths
            .into_iter()
            .map(|p| p.canonicalize())
            .collect::<std::io::Result<Vec<_>>>()?;
        paths.sort();
        paths.dedup();
        let state_dir = resolve_future_dir(&options.state_dir)?;
        for root in &paths {
            ensure!(root.is_dir(), "Root must be a directory");
            ensure!(
                !state_dir.starts_with(root),
                "Agent state must be outside photo roots"
            );
            ensure!(root.to_str().is_some(), "Roots must be valid UTF-8");
        }
        fs::create_dir_all(&state_dir)?;
        let state_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(state_dir.join("agent.lock"))?;
        lock_state(&state_lock, options.state_lock_wait)?;
        let device_id = device_id(&state_dir)?;
        let mut roots: Vec<Root> = Vec::new();
        for path in paths {
            let (volume_id, identity_kind, mount, filesystem_root) = volume_identity(&path);
            let suffix = filesystem_root.join(path.strip_prefix(&mount).unwrap_or(&path));
            let id = blake3::hash(&serde_json::to_vec(&(&volume_id, suffix))?)
                .to_hex()
                .to_string();
            ensure!(
                roots.iter().all(|r| r.info.id != id),
                "Ambiguous duplicate root identity; configure distinct roots or filesystem UUIDs"
            );
            let info = RemoteRoot {
                id: id.clone(),
                volume_id,
                identity_kind,
                label: path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                path,
            };
            let manifest_path = state_dir.join(format!("{id}.json"));
            let manifest = match fs::read(&manifest_path) {
                Ok(bytes) => {
                    serde_json::from_slice(&bytes).context("Read remote revision manifest")?
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Manifest::default(),
                Err(e) => return Err(e.into()),
            };
            let mut manifest: Manifest = manifest;
            if manifest.history.is_none() {
                // Persist at once: an identity that changed on every restart
                // would force needless full resyncs.
                manifest.history = Some(format!("{:032x}", rand::random::<u128>()));
                atomic_write(&manifest_path, &serde_json::to_vec(&manifest)?)?;
            }
            roots.push(Root {
                info,
                catalog: Catalog::open(&state_dir.join(format!("{id}.sqlite")))?,
                manifest_path,
                manifest: Mutex::new(manifest),
                indexing: IndexLock::default(),
            });
        }
        let jpeg_cache = super::client::PreviewCache::new(
            state_dir.join(format!("jpeg-v{PREVIEW_CACHE_VERSION}")),
        )?;
        jpeg_cache.defer_budget(options.jpeg_cache_bytes);
        let hostname = std::env::var("HOSTNAME")
            .ok()
            .or_else(|| {
                std::process::Command::new("hostname")
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            })
            .unwrap_or_else(|| "unknown".into());
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            app_version: env!("CARGO_PKG_VERSION").into(),
            device_id,
            hostname,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            capabilities: vec![
                "index".into(),
                "analyze".into(),
                "revision_sync".into(),
                "jpeg_preview".into(),
                format!(
                    "{RENDERING_CAPABILITY_PREFIX}{}",
                    crate::media::rendering_namespace()
                ),
                "preview_jpeg_first_v4".into(),
                "read_range".into(),
                "cancel".into(),
                "read_only".into(),
                FLOW_CONTROL_CAPABILITY.into(),
            ],
        };
        Ok(Self {
            workers: options.workers.clamp(1, 4),
            state: Arc::new(State {
                _state_lock: state_lock,
                hello,
                roots,
                media: MediaPipeline::new(state_dir.join("media"), options.decode_budget_bytes),
                jpeg_cache,
            }),
        })
    }
    /// Runs until EOF. stdout must contain protocol bytes only. Four bounded workers
    /// service pipelined requests while this reader handles cancellation immediately.
    pub fn serve<R: Read, W: Write + Send>(&self, mut reader: R, writer: W) -> Result<()> {
        let writer = Mutex::new(writer);
        let stops: Stops = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = crossbeam_channel::bounded::<Work>(MAX_IN_FLIGHT);
        thread::scope(|scope| -> Result<()> {
            let mut handles = Vec::new();
            for _ in 0..self.workers {
                let rx = rx.clone();
                let stops = stops.clone();
                let writer = &writer;
                let state = &self.state;
                handles.push(scope.spawn(move || {
                    while let Ok(work) = rx.recv() {
                        let result = state.handle(&work, writer);
                        if let Err(error) = result {
                            let code = if work.control.stop.load(Ordering::Relaxed) {
                                "cancelled"
                            } else {
                                "request_failed"
                            };
                            let _ = send(
                                writer,
                                work.id,
                                true,
                                Response::Error {
                                    code: code.into(),
                                    message: format!("{error:#}"),
                                },
                                Vec::new(),
                            );
                        }
                        stops.lock().unwrap().remove(&work.id);
                    }
                }));
            }
            let mut negotiated = false;
            // Set by a client that opted into credit-windowed metadata streams.
            let mut window: Option<u32> = None;
            let result = (|| -> Result<()> {
                while let Some(frame) = read_frame::<Request>(&mut reader)? {
                    let id = frame.header.id;
                    ensure!(
                        id != 0 && frame.header.done && frame.payload.is_empty(),
                        "Invalid request envelope"
                    );
                    if let Request::Hello {
                        protocol_version, ..
                    } = &frame.header.message
                    {
                        if *protocol_version != PROTOCOL_VERSION {
                            send(
                                &writer,
                                id,
                                true,
                                Response::Error {
                                    code: "version_mismatch".into(),
                                    message: format!("Agent requires protocol {PROTOCOL_VERSION}"),
                                },
                                vec![],
                            )?;
                            continue;
                        }
                        ensure!(!negotiated, "Hello already negotiated");
                        send(
                            &writer,
                            id,
                            true,
                            Response::Hello(self.state.hello.clone()),
                            vec![],
                        )?;
                        negotiated = true;
                        continue;
                    }
                    if !negotiated {
                        send(
                            &writer,
                            id,
                            true,
                            Response::Error {
                                code: "hello_required".into(),
                                message: "Negotiate hello first".into(),
                            },
                            vec![],
                        )?;
                        continue;
                    }
                    match frame.header.message {
                        Request::FlowControl { window: frames } => {
                            ensure!(frames > 0, "Flow-control window must be positive");
                            window = Some(frames);
                            continue;
                        }
                        Request::Credit { request_id, frames } => {
                            // Credit for a finished request is harmless and ignored.
                            if let Some(control) = stops.lock().unwrap().get(&request_id) {
                                control.grant(frames);
                            }
                            continue;
                        }
                        _ => (),
                    }
                    if let Request::Cancel { request_id } = frame.header.message {
                        if let Some(control) = stops.lock().unwrap().get(&request_id) {
                            control.cancel();
                        }
                        self.state.wake_waiters();
                        send(
                            &writer,
                            id,
                            true,
                            Response::Cancelled { request_id },
                            vec![],
                        )?;
                        continue;
                    }
                    let control =
                        Arc::new(Control::new(window.filter(|_| {
                            matches!(frame.header.message, Request::Photos { .. })
                        })));
                    {
                        let mut active = stops.lock().unwrap();
                        ensure!(!active.contains_key(&id), "Duplicate active request id");
                        if active.len() >= MAX_IN_FLIGHT {
                            send(
                                &writer,
                                id,
                                true,
                                Response::Error {
                                    code: "busy".into(),
                                    message: "Too many requests".into(),
                                },
                                vec![],
                            )?;
                            continue;
                        }
                        active.insert(id, control.clone());
                    }
                    if tx
                        .try_send(Work {
                            id,
                            request: frame.header.message,
                            control,
                        })
                        .is_err()
                    {
                        stops.lock().unwrap().remove(&id);
                        send(
                            &writer,
                            id,
                            true,
                            Response::Error {
                                code: "busy".into(),
                                message: "Request queue full".into(),
                            },
                            vec![],
                        )?;
                    }
                }
                Ok(())
            })();
            for control in stops.lock().unwrap().values() {
                control.cancel();
            }
            self.state.wake_waiters();
            drop(tx);
            for handle in handles {
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("Agent worker panicked"))?;
            }
            // A peer may close while a cancellation acknowledgement is being
            // sent. Workers have already been stopped and joined; a closed
            // transport is an ordinary end of session, not a protocol failure.
            match result {
                Err(error)
                    if error.chain().any(|cause| {
                        cause.downcast_ref::<std::io::Error>().is_some_and(|e| {
                            matches!(
                                e.kind(),
                                std::io::ErrorKind::BrokenPipe
                                    | std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::ConnectionAborted
                            ) || (negotiated && e.kind() == std::io::ErrorKind::UnexpectedEof)
                        })
                    }) =>
                {
                    Ok(())
                }
                result => result,
            }
        })
    }
}
/// Upper bound on one blocking wait for media completions. Decoder completion
/// and buffer releases wake waiters immediately; this bounds cancellation
/// latency and a completion that races the caller's last check.
const MEDIA_WAIT: Duration = Duration::from_millis(50);
/// How long a starting agent waits for a previous agent on the same state
/// directory to release it. A reconnect starts the new agent while the old one
/// may still be exiting (ssh noticing EOF, workers joining a cancelled decode),
/// and a concurrent fork elsewhere in the process can briefly hold a duplicate
/// of the lock descriptor until its exec. Both release within moments; a
/// genuinely concurrent second agent still fails after this bound.
const STATE_LOCK_WAIT: Duration = Duration::from_secs(5);
fn lock_state(file: &File, wait: Duration) -> Result<()> {
    let deadline = Instant::now() + wait;
    let mut nap = Duration::from_millis(5);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(nap);
                nap = (nap * 2).min(Duration::from_millis(100));
            }
            Err(fs::TryLockError::WouldBlock) => bail!(
                "Agent state directory is already in use; one stdio agent per state directory is supported"
            ),
            Err(fs::TryLockError::Error(error)) => {
                return Err(error).context("Lock agent state directory");
            }
        }
    }
}
fn send(
    writer: &Mutex<impl Write>,
    id: u64,
    done: bool,
    message: Response,
    payload: Vec<u8>,
) -> Result<()> {
    write_frame(
        &mut *writer
            .lock()
            .map_err(|_| anyhow::anyhow!("Writer poisoned"))?,
        &Frame::new(id, done, message, payload),
    )?;
    Ok(())
}
/// Streams small frames with one write per [`BATCH_BYTES`], and never holds
/// finished frames back while it waits for credit.
fn send_chunk(writer: &Mutex<impl Write>, work: &Work, chunk: Vec<Response>) -> Result<()> {
    const BATCH_BYTES: usize = 64 * 1024;
    let write = |batch: &mut Vec<u8>| -> Result<()> {
        if !batch.is_empty() {
            let mut writer = writer
                .lock()
                .map_err(|_| anyhow::anyhow!("Writer poisoned"))?;
            writer.write_all(batch)?;
            writer.flush()?;
            batch.clear();
        }
        Ok(())
    };
    let mut batch = Vec::new();
    for message in chunk {
        if batch.len() >= BATCH_BYTES || !work.control.ready() {
            write(&mut batch)?;
        }
        work.control.acquire()?;
        push_header(&mut batch, &Frame::new(work.id, false, message, vec![]))?;
    }
    write(&mut batch)
}
fn check(stop: &AtomicBool) -> Result<()> {
    ensure!(!stop.load(Ordering::Relaxed), "Request cancelled");
    Ok(())
}
impl State {
    /// Wake every request blocked on a per-root index lock so it re-checks
    /// its cancellation flag.
    fn wake_waiters(&self) {
        for root in &self.roots {
            root.indexing.wake();
        }
    }
    fn root(&self, id: &str) -> Result<&Root> {
        self.roots
            .iter()
            .find(|r| r.info.id == id)
            .context("Unknown root id")
    }
    fn handle(&self, work: &Work, writer: &Mutex<impl Write>) -> Result<()> {
        let id = work.id;
        let stop = &*work.control.stop;
        check(stop)?;
        let response = match &work.request {
            Request::ListRoots => Response::Roots {
                roots: self.roots.iter().map(|r| r.info.clone()).collect(),
            },
            Request::Ping => Response::Pong,
            Request::Stat { root, path } => {
                let metadata = fs::metadata(confined(&self.root(root)?.info.path, path)?)?;
                Response::Stat {
                    size_bytes: metadata.len(),
                    modified_at: mtime(&metadata),
                    is_dir: metadata.is_dir(),
                }
            }
            Request::ReadRange {
                root,
                path,
                offset,
                len,
            } => {
                ensure!(*len <= MAX_RANGE, "Range exceeds 1 MiB limit");
                offset.checked_add(*len as u64).context("Range overflow")?;
                let mut file = File::open(confined(&self.root(root)?.info.path, path)?)?;
                ensure!(file.metadata()?.is_file(), "Range requires regular file");
                file.seek(SeekFrom::Start(*offset))?;
                let mut bytes = Vec::new();
                file.take(*len as u64).read_to_end(&mut bytes)?;
                check(stop)?;
                return send(writer, id, true, Response::Range, bytes);
            }
            Request::Photos {
                root,
                since_revision,
            } => {
                let root = self.root(root)?;
                let (revision, history) = {
                    let manifest = root.manifest.lock().unwrap();
                    ensure!(
                        *since_revision <= manifest.revision,
                        "Revision ahead of agent; reset since_revision to zero"
                    );
                    (manifest.revision, manifest.history.clone())
                };
                // Stream in bounded chunks, releasing the lock between them.
                // A refresh between chunks is safe: each path is sent in some
                // real state, and every change after `revision` (the cursor the
                // client stores) has a higher revision, so the next incremental
                // sync delivers it again.
                let since = *since_revision;
                let current = since == revision;
                let mut after = None;
                while !current
                    && let Some(chunk) = root.chunk_after(
                        &mut after,
                        |m| &m.records,
                        |_, r| (r.revision > since).then(|| Response::Photo(r.clone())),
                    )
                {
                    send_chunk(writer, work, chunk)?;
                }
                let mut after = None;
                while !current
                    && let Some(chunk) = root.chunk_after(
                        &mut after,
                        |m| &m.deleted,
                        |path, r| {
                            (*r > since).then(|| Response::Deleted {
                                relative_path: path.clone(),
                            })
                        },
                    )
                {
                    send_chunk(writer, work, chunk)?;
                }
                Response::Synced { revision, history }
            }
            Request::Index { root } => {
                let root = self.root(root)?;
                let _guard = root.indexing.acquire(stop)?;
                confined(&root.info.path, Path::new(""))?;
                // The indexer observes this request's stop flag itself at file
                // and folder boundaries, so this loop blocks on events alone.
                let job = JoinedIndex(Some(Indexer::start_cancellable(
                    root.catalog.clone(),
                    root.info.path.clone(),
                    IndexOptions::default(),
                    work.control.stop.clone(),
                )));
                let mut summary = IndexSummary::default();
                loop {
                    match job.events.recv() {
                        Ok(event) => {
                            let (p, phase, done, cancelled) = match event {
                                IndexEvent::Started(_) => {
                                    send(
                                        writer,
                                        id,
                                        false,
                                        Response::Progress(Progress {
                                            phase: "started".into(),
                                            ..Progress::default()
                                        }),
                                        vec![],
                                    )?;
                                    continue;
                                }
                                IndexEvent::Progress(p) => (p, "indexing", false, false),
                                IndexEvent::Finished(p) => (p, "finished", true, false),
                                IndexEvent::Cancelled(p) => (p, "cancelled", true, true),
                                IndexEvent::Error { path, message } => {
                                    let relative =
                                        path.strip_prefix(&root.info.path).unwrap_or(&path);
                                    send(
                                        writer,
                                        id,
                                        false,
                                        Response::Error {
                                            code: "index_warning".into(),
                                            message: format!("{}: {message}", relative.display()),
                                        },
                                        vec![],
                                    )?;
                                    continue;
                                }
                                IndexEvent::Failed { message, os_error } => {
                                    let code = match os_error {
                                        Some(libc::EPERM) => "index_operation_not_permitted",
                                        Some(libc::EACCES) => "index_permission_denied",
                                        _ => "index_failed",
                                    };
                                    return send(
                                        writer,
                                        id,
                                        true,
                                        Response::Error {
                                            code: code.into(),
                                            message,
                                        },
                                        vec![],
                                    );
                                }
                            };
                            summary.progress = Progress {
                                scanned: p.scanned,
                                indexed: p.indexed,
                                unchanged: p.unchanged,
                                errors: p.errors,
                                elapsed_ms: p.elapsed_ms,
                                phase: phase.into(),
                            };
                            send(
                                writer,
                                id,
                                false,
                                Response::Progress(summary.progress.clone()),
                                vec![],
                            )?;
                            if done {
                                summary.cancelled = cancelled;
                                break;
                            }
                        }
                        Err(_) => bail!("Indexer ended without completion"),
                    }
                }
                job.join()?;
                summary.cancelled |= stop.load(Ordering::Relaxed);
                if !summary.cancelled {
                    summary.revision = root.refresh_manifest(summary.progress.errors == 0)?;
                } else {
                    summary.revision = root.manifest.lock().unwrap().revision;
                }
                return send(writer, id, true, Response::Indexed(summary), vec![]);
            }
            Request::Analyze { root } => {
                let root = self.root(root)?;
                let _guard = root.indexing.acquire(stop)?;
                // Thumbnails decoded here also warm the agent's preview cache, so
                // later client thumbnail requests are served without decoding.
                let missing: Vec<_> = root
                    .catalog
                    .photos()?
                    .into_iter()
                    .filter(|p| {
                        p.dhash.is_none() && !p.trashed && p.path.starts_with(&root.info.path)
                    })
                    .collect();
                let started = Instant::now();
                let mut progress = Progress {
                    phase: "analyzing".into(),
                    scanned: missing.len() as u64,
                    ..Progress::default()
                };
                send(
                    writer,
                    id,
                    false,
                    Response::Progress(progress.clone()),
                    vec![],
                )?;
                let kind = crate::media::PreviewKind::Thumbnail;
                for batch in missing.chunks(8) {
                    let mut jobs = Vec::with_capacity(batch.len());
                    for p in batch {
                        let path = p.preview_path().to_path_buf();
                        match fs::metadata(&path) {
                            Ok(meta) if meta.is_file() => {
                                let (modified, size) = (mtime(&meta), meta.len());
                                self.media.request_with_size(&path, modified, size, kind);
                                jobs.push((p.id, path, modified, size));
                            }
                            _ => progress.errors += 1,
                        }
                    }
                    let mut hashes = Vec::with_capacity(jobs.len());
                    for (photo, path, modified, size) in jobs {
                        let deadline = Instant::now() + Duration::from_secs(120);
                        loop {
                            check(stop)?;
                            if let Some(preview) =
                                self.media.get_with_size(&path, modified, size, kind)
                            {
                                hashes.push((photo, preview.dhash));
                                break;
                            }
                            if self
                                .media
                                .error_with_size(&path, modified, size, kind)
                                .is_some()
                                || Instant::now() > deadline
                            {
                                progress.errors += 1;
                                break;
                            }
                            self.media.request_with_size(&path, modified, size, kind);
                            self.media.wait_for_change(MEDIA_WAIT);
                        }
                    }
                    root.catalog.set_dhashes(&hashes)?;
                    progress.indexed += hashes.len() as u64;
                    progress.elapsed_ms = started.elapsed().as_millis() as u64;
                    send(
                        writer,
                        id,
                        false,
                        Response::Progress(progress.clone()),
                        vec![],
                    )?;
                }
                progress.phase = "finished".into();
                let revision = root.refresh_manifest(false)?;
                return send(
                    writer,
                    id,
                    true,
                    Response::Indexed(IndexSummary {
                        progress,
                        revision,
                        cancelled: false,
                    }),
                    vec![],
                );
            }
            Request::Preview {
                key,
                kind,
                max_bytes,
            } => {
                ensure!(
                    *max_bytes > 0 && *max_bytes <= MAX_PAYLOAD,
                    "Preview byte budget outside bounds"
                );
                let root = self.root(&key.root_id)?;
                ensure!(
                    key.volume_id == root.info.volume_id,
                    "Volume identity mismatch"
                );
                let (photo, dhash) = {
                    let manifest = root.manifest.lock().unwrap();
                    let record = manifest
                        .records
                        .get(&key.relative_path)
                        .context("Photo not indexed")?;
                    ensure!(record.key == *key, "Stale photo key; sync metadata again");
                    (record.metadata.id, record.metadata.dhash)
                };
                let path = confined(&root.info.path, &key.relative_path)?;
                let companion = key.companion_path.is_some();
                let preview_path = match &key.companion_path {
                    Some(companion) => confined(&root.info.path, companion)?,
                    None => path.clone(),
                };
                let meta = fs::metadata(&path)?;
                ensure!(
                    meta.is_file()
                        && meta.len() == key.size_bytes
                        && mtime(&meta) == key.modified_at,
                    "Source changed; re-index first"
                );
                let (size, modified) = if companion {
                    (key.companion_size_bytes, key.companion_modified_at)
                } else {
                    (key.size_bytes, key.modified_at)
                };
                let pm = fs::metadata(&preview_path)?;
                ensure!(
                    pm.is_file() && pm.len() == size && mtime(&pm) == modified,
                    "Preview source changed; re-index first"
                );
                if let Some(cached) = self.jpeg_cache.get_for_renderer(
                    &self.hello.device_id,
                    key,
                    *kind,
                    *max_bytes,
                    self.hello.rendering_namespace(),
                )? {
                    check(stop)?;
                    return send(writer, id, true, cached.response(), cached.jpeg);
                }
                let start = Instant::now();
                let preview = loop {
                    check(stop)?;
                    ensure!(
                        start.elapsed() < Duration::from_secs(120),
                        "Preview decode timeout"
                    );
                    if let Some(preview) =
                        self.media
                            .get_with_size(&preview_path, modified, size, *kind)
                    {
                        break preview;
                    }
                    if let Some(error) =
                        self.media
                            .error_with_size(&preview_path, modified, size, *kind)
                    {
                        bail!("{}", error.message);
                    }
                    self.media
                        .request_with_size(&preview_path, modified, size, *kind);
                    self.media.wait_for_change(MEDIA_WAIT);
                };
                ensure!(
                    *kind != crate::media::PreviewKind::Full
                        || (preview.width, preview.height)
                            == (preview.source_width, preview.source_height),
                    "Full preview is not at source resolution"
                );
                ensure!(
                    preview.rgba.len() as u64
                        == u64::from(preview.width) * u64::from(preview.height) * 4,
                    "Invalid preview pixels"
                );
                // Charge RGB/resize copies and bounded JPEG Vec growth to the
                // same budget as media decodes; no unaccounted sensor-sized
                // buffers are admitted just because decoding has completed.
                let encode_bytes = preview
                    .rgba
                    .len()
                    .checked_mul(3)
                    .and_then(|n| n.checked_add(2 * MAX_PAYLOAD))
                    .context("JPEG working memory estimate overflow")?;
                let admission = Instant::now();
                let _encode_memory = loop {
                    check(stop)?;
                    if let Some(permit) = self.media.reserve_display_bytes(encode_bytes) {
                        break permit;
                    }
                    ensure!(
                        admission.elapsed() < Duration::from_millis(500),
                        "JPEG working memory requires approximately {} MiB; increase decode budget",
                        encode_bytes.div_ceil(1024 * 1024)
                    );
                    self.media.wait_for_change(MEDIA_WAIT);
                };
                // Convert borrowed RGBA directly: cloning the full RGBA buffer
                // before conversion added another large sensor-sized allocation.
                let mut rgb = image::RgbImage::from_raw(
                    preview.width,
                    preview.height,
                    rgb_from_rgba(&preview.rgba),
                )
                .context("Invalid preview pixels")?;
                let edge = match kind {
                    crate::media::PreviewKind::Thumbnail => Some(384),
                    crate::media::PreviewKind::Fit => Some(2560),
                    crate::media::PreviewKind::Full => None,
                };
                if let Some(edge) = edge {
                    if rgb.width().max(rgb.height()) > edge {
                        rgb = image::DynamicImage::ImageRgb8(rgb)
                            .resize(edge, edge, image::imageops::FilterType::Triangle)
                            .to_rgb8();
                    }
                }
                // Publish the media pipeline hash through the existing catalog API.
                // The next index revision exports it; no extra source read is needed.
                // Skip the FULL-synchronous write when the indexed record already
                // carries this hash (every repeat Fit/Full decode of a photo).
                if dhash != Some(preview.dhash) {
                    root.catalog.set_dhash(photo, preview.dhash)?;
                }
                let mut payload = JpegPayload::default();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut payload, 85)
                    .encode_image(&rgb)?;
                let bytes = payload.0;
                let mut note = format!(
                    "{}Remote JPEG (quality 85) · {} × {} pixels",
                    if *kind == crate::media::PreviewKind::Full {
                        "Full resolution · "
                    } else {
                        ""
                    },
                    rgb.width(),
                    rgb.height(),
                );
                if companion {
                    note.push_str(" · paired companion");
                }
                if preview.embedded_raw {
                    note.push_str(" · embedded RAW preview");
                }
                if let Some(source_note) = &preview.rendering_note {
                    note.push_str(" · ");
                    note.push_str(source_note);
                }
                let result = super::client::PreviewResult {
                    jpeg: bytes,
                    width: rgb.width(),
                    height: rgb.height(),
                    cache_hit: false,
                    rendered_raw: preview.rendered_raw,
                    embedded_raw: preview.embedded_raw,
                    rendering_note: Some(note),
                };
                // Keep one canonical fixed-quality representation. A smaller
                // byte budget fails explicitly instead of resizing a Full image.
                self.jpeg_cache.put_for_renderer(
                    &self.hello.device_id,
                    key,
                    *kind,
                    &result,
                    self.hello.rendering_namespace(),
                )?;
                ensure!(result.jpeg.len() <= *max_bytes, "Preview exceeds max_bytes");
                check(stop)?;
                return send(writer, id, true, result.response(), result.jpeg);
            }
            _ => bail!("Unexpected control request"),
        };
        check(stop)?;
        send(writer, id, true, response, vec![])
    }
}
/// The colours of packed RGBA pixels.
fn rgb_from_rgba(rgba: &[u8]) -> Vec<u8> {
    if let Some(rgb) = crate::kernels::services::rgb_from_rgba(rgba) {
        return rgb;
    }
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    for pixel in rgba.chunks_exact(4) {
        rgb.extend_from_slice(&pixel[..3]);
    }
    rgb
}
impl Root {
    /// Up to [`PHOTOS_CHUNK`] selected entries of one manifest map after
    /// `after`, copied under one short lock hold; advances `after`. None once
    /// no selected entry remains.
    fn chunk_after<V>(
        &self,
        after: &mut Option<PathBuf>,
        map: fn(&Manifest) -> &BTreeMap<PathBuf, V>,
        select: impl Fn(&PathBuf, &V) -> Option<Response>,
    ) -> Option<Vec<Response>> {
        use std::ops::Bound;
        let manifest = self.manifest.lock().unwrap();
        let map = map(&manifest);
        let range = match after.as_ref() {
            Some(last) => map.range::<PathBuf, _>((Bound::Excluded(last), Bound::Unbounded)),
            None => map.range::<PathBuf, _>(..),
        };
        let mut chunk = Vec::new();
        let mut last = None;
        for (path, value) in range {
            if let Some(response) = select(path, value) {
                chunk.push(response);
                last = Some(path);
                if chunk.len() == PHOTOS_CHUNK {
                    break;
                }
            }
        }
        *after = Some(last?.clone());
        Some(chunk)
    }
    fn refresh_manifest(&self, allow_deletions: bool) -> Result<u64> {
        let photos = self.catalog.photos()?;
        // A root that moved leaves no record confined to it.
        let root = &self.info.path;
        let mut folders = root
            .canonicalize()
            .is_ok_and(|path| path == *root)
            .then(ConfinedFolders::default);
        let mut records = BTreeMap::new();
        for mut p in photos {
            let Ok(relative) = p.path.strip_prefix(root) else {
                continue;
            };
            let relative = relative.to_path_buf();
            if !folders
                .as_mut()
                .is_some_and(|folders| folders.file(root, &relative).is_ok_and(|file| file))
            {
                continue;
            }
            let companion = p
                .companion_path
                .as_deref()
                .and_then(|p| p.strip_prefix(root).ok())
                .map(Path::to_path_buf);
            if let (Some(path), Some(folders)) = (&companion, &mut folders) {
                folders.file(root, path)?;
            }
            let key = PhotoKey {
                root_id: self.info.id.clone(),
                volume_id: self.info.volume_id.clone(),
                relative_path: relative.clone(),
                size_bytes: p.size_bytes,
                modified_at: p.modified_at,
                companion_path: companion.clone(),
                companion_size_bytes: p.companion_size_bytes,
                companion_modified_at: p.companion_modified_at,
            };
            p.path = relative.clone();
            p.companion_path = companion;
            p.folder = relative
                .parent()
                .unwrap_or(Path::new(""))
                .to_string_lossy()
                .into_owned();
            records.insert(
                relative,
                PhotoRecord {
                    key,
                    metadata: p,
                    revision: 0,
                },
            );
        }
        let mut manifest = self.manifest.lock().unwrap();
        let revision = manifest
            .revision
            .checked_add(1)
            .context("Revision overflow")?;
        // Both maps are sorted by path, so one pass over each finds the
        // changes. Unchanged records keep the revision clients already have.
        let mut changed = false;
        let mut missing = Vec::new();
        let mut old = manifest.records.iter().peekable();
        for (path, record) in &mut records {
            while let Some(gone) = old.next_if(|(before, _)| *before < path) {
                missing.push(gone);
            }
            let same = old
                .next_if(|(before, _)| *before == path)
                .filter(|(_, old)| {
                    old.key == record.key && same_json(&old.metadata, &record.metadata)
                });
            record.revision = same.map_or(revision, |(_, old)| old.revision);
            changed |= same.is_none();
        }
        missing.extend(old);
        // An unreadable directory is not evidence that its files were deleted.
        // Publish valid additions/changes, but retain unseen records until a
        // complete error-free scan can confirm removals.
        changed |= allow_deletions && !missing.is_empty();
        if !changed {
            return Ok(manifest.revision);
        }
        let mut deleted = manifest.deleted.clone();
        if allow_deletions {
            deleted.extend(
                missing
                    .into_iter()
                    .map(|(path, _)| (path.clone(), revision)),
            );
        } else {
            let missing: Vec<_> = missing
                .into_iter()
                .map(|(path, record)| (path.clone(), record.clone()))
                .collect();
            records.extend(missing);
        }
        deleted.retain(|path, _| !records.contains_key(path));
        let next = Manifest {
            revision,
            records,
            deleted,
            history: manifest.history.clone(),
        };
        atomic_write(&self.manifest_path, &serde_json::to_vec(&next)?)?;
        *manifest = next;
        Ok(revision)
    }
}
/// Whether both serialize to the same JSON. Equal values nearly always do, and
/// comparing those is much cheaper; the few exceptions are checked first.
fn same_json(a: &Photo, b: &Photo) -> bool {
    let bits = |p: &Photo| [p.aperture, p.focal_length].map(|value| value.map(f64::to_bits));
    fn companion(p: &Photo) -> Option<&std::ffi::OsStr> {
        p.companion_path.as_deref().map(Path::as_os_str)
    }
    (bits(a) == bits(b)
        && a.path.as_os_str() == b.path.as_os_str()
        && companion(a) == companion(b)
        && !a.is_remote()
        && a == b)
        || serde_json::to_vec(a).ok() == serde_json::to_vec(b).ok()
}
/// [`confined`] for many files of one root whose own path was just checked.
/// Folders are checked once.
#[derive(Default)]
struct ConfinedFolders(HashSet<PathBuf>);
impl ConfinedFolders {
    /// Whether the path is a regular file; an error if `confined` would refuse it.
    fn file(&mut self, root: &Path, relative: &Path) -> Result<bool> {
        ensure!(!relative.is_absolute(), "Absolute paths are forbidden");
        let mut path = root.to_path_buf();
        let mut names = relative.components().peekable();
        let mut file = None;
        while let Some(name) = names.next() {
            match name {
                Component::Normal(name) => path.push(name),
                Component::CurDir => continue,
                _ => bail!("Parent traversal is forbidden"),
            }
            let last = names.peek().is_none();
            if !last && self.0.contains(&path) {
                continue;
            }
            let kind = fs::symlink_metadata(&path)?.file_type();
            ensure!(!kind.is_symlink(), "Symlinks are forbidden");
            if last {
                file = Some(kind.is_file());
            } else {
                self.0.insert(path.clone());
            }
        }
        Ok(file.unwrap_or(false))
    }
}
/// Canonical prefix checking plus rejecting every symlink component prevents
/// static symlink escapes. Filesystem mutation by a hostile local user is outside
/// the SSH account trust boundary (see the race limitation in NETWORK.md).
fn confined(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(!relative.is_absolute(), "Absolute paths are forbidden");
    ensure!(
        root.canonicalize()? == root,
        "Root moved or became a symlink"
    );
    let mut path = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                path.push(part);
                ensure!(
                    !fs::symlink_metadata(&path)?.file_type().is_symlink(),
                    "Symlinks are forbidden"
                );
            }
            Component::CurDir => (),
            _ => bail!("Parent traversal is forbidden"),
        }
    }
    let canonical = path.canonicalize()?;
    ensure!(canonical.starts_with(root), "Path escapes root");
    Ok(canonical)
}
fn resolve_future_dir(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    ensure!(
        !absolute
            .components()
            .any(|c| matches!(c, Component::ParentDir)),
        "State path may not contain .."
    );
    let mut ancestor = absolute.as_path();
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        suffix.push(
            ancestor
                .file_name()
                .context("Invalid state directory")?
                .to_os_string(),
        );
        ancestor = ancestor.parent().context("Invalid state parent")?;
    }
    let mut result = ancestor.canonicalize()?;
    for part in suffix.into_iter().rev() {
        result.push(part);
    }
    Ok(result)
}
fn mtime(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    replace(path, bytes, true)
}
/// `durable` also waits until the file survives a power loss. Skip that only
/// for files that are checked when read and can be fetched or made again.
pub(super) fn replace(path: &Path, bytes: &[u8], durable: bool) -> Result<()> {
    let temp = path.with_extension(format!("tmp-{}", rand::random::<u128>()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        if durable {
            file.sync_all()?;
        }
        fs::rename(&temp, path)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent().filter(|_| durable) {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
fn device_id(dir: &Path) -> Result<String> {
    // Hard-link publication is atomic and never replaces another session's id.
    let path = dir.join("device-id");
    if !path.exists() {
        let temporary = dir.join(format!("device-id-{}", rand::random::<u128>()));
        let id = format!("{:032x}", rand::random::<u128>());
        fs::write(&temporary, id)?;
        let result = fs::hard_link(&temporary, &path);
        let _ = fs::remove_file(temporary);
        if let Err(e) = result {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e.into());
            }
        }
    }
    let id = fs::read_to_string(path)?;
    ensure!(
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid persisted device id"
    );
    Ok(id)
}
fn volume_identity(path: &Path) -> (String, String, PathBuf, PathBuf) {
    #[cfg(target_os = "linux")]
    if let Ok(mounts) = fs::read_to_string("/proc/self/mountinfo") {
        let mut matched: Option<(PathBuf, PathBuf, PathBuf)> = None;
        for line in mounts.lines() {
            let Some((left, right)) = line.split_once(" - ") else {
                continue;
            };
            let Some(mount) = left.split_whitespace().nth(4) else {
                continue;
            };
            let mount = PathBuf::from(unescape(mount));
            if path.starts_with(&mount)
                && matched
                    .as_ref()
                    .is_none_or(|(p, _, _)| mount.as_os_str().len() > p.as_os_str().len())
            {
                matched = Some((
                    mount,
                    PathBuf::from(unescape(right.split_whitespace().nth(1).unwrap_or(""))),
                    PathBuf::from(unescape(left.split_whitespace().nth(3).unwrap_or("/"))),
                ));
            }
        }
        if let Some((mount, source, filesystem_root)) = matched {
            for (directory, kind) in [
                ("/dev/disk/by-uuid", "uuid"),
                ("/dev/disk/by-label", "label"),
            ] {
                if let Ok(entries) = fs::read_dir(directory) {
                    for entry in entries.flatten() {
                        if source
                            .canonicalize()
                            .ok()
                            .is_some_and(|p| entry.path().canonicalize().ok().as_ref() == Some(&p))
                        {
                            return (
                                format!("{kind}:{}", entry.file_name().to_string_lossy()),
                                kind.into(),
                                mount,
                                filesystem_root,
                            );
                        }
                    }
                }
            }
            return (
                format!("mount:{}", mount.display()),
                "mount_path".into(),
                mount,
                filesystem_root,
            );
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(output) = std::process::Command::new("diskutil")
        .args(["info", "-plist"])
        .arg(path)
        .output()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        let value = |key: &str| -> Option<String> {
            let rest = text.split_once(&format!("<key>{key}</key>"))?.1;
            Some(
                rest.split_once("<string>")?
                    .1
                    .split_once("</string>")?
                    .0
                    .to_owned(),
            )
        };
        if let (Some(uuid), Some(mount)) = (value("VolumeUUID"), value("MountPoint")) {
            return (
                format!("uuid:{uuid}"),
                "uuid".into(),
                PathBuf::from(mount),
                PathBuf::from("/"),
            );
        }
    }
    (
        format!("mount:{}", path.display()),
        "mount_path".into(),
        path.to_path_buf(),
        PathBuf::from("/"),
    )
}
#[cfg(target_os = "linux")]
fn unescape(s: &str) -> String {
    s.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_renderer_namespaces_exclude_legacy_and_other_engine_jpegs() {
        use crate::media::PreviewKind;
        let temp = tempfile::tempdir().unwrap();
        let photos = temp.path().join("photos");
        fs::create_dir(&photos).unwrap();
        image::RgbImage::from_pixel(2, 2, image::Rgb([240u8, 20, 30]))
            .save(photos.join("photo.jpg"))
            .unwrap();
        let mut options = AgentOptions::new(temp.path().join("state"));
        options.discover_drives = false;
        options.roots.push(photos);
        let mut agent = Agent::new(options).unwrap();
        assert_eq!(
            agent.state.hello.rendering_namespace(),
            Some(crate::media::rendering_namespace().as_str())
        );
        let root = agent.state.roots[0].info.id.clone();
        let control = Arc::new(Control::new(None));
        agent
            .state
            .handle(
                &Work {
                    id: 1,
                    request: Request::Index { root },
                    control: control.clone(),
                },
                &Mutex::new(Vec::new()),
            )
            .unwrap();
        let key = agent.state.roots[0]
            .manifest
            .lock()
            .unwrap()
            .records
            .values()
            .next()
            .unwrap()
            .key
            .clone();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&image::RgbImage::from_pixel(
                2,
                2,
                image::Rgb([0u8, 0, 250]),
            ))
            .unwrap();
        let stale = super::super::client::PreviewResult {
            jpeg,
            width: 2,
            height: 2,
            cache_hit: false,
            rendered_raw: false,
            embedded_raw: false,
            rendering_note: Some("obsolete renderer".into()),
        };
        let device = agent.state.hello.device_id.clone();
        let first_namespace = agent.state.hello.rendering_namespace().unwrap().to_owned();
        agent
            .state
            .jpeg_cache
            .put_for_renderer(&device, &key, PreviewKind::Fit, &stale, None)
            .unwrap();
        let request = Work {
            id: 2,
            request: Request::Preview {
                key: key.clone(),
                kind: PreviewKind::Fit,
                max_bytes: MAX_PAYLOAD,
            },
            control,
        };
        let output = Mutex::new(Vec::new());
        agent.state.handle(&request, &output).unwrap();
        let first = read_frame::<Response>(&mut &output.into_inner().unwrap()[..])
            .unwrap()
            .unwrap();
        assert_ne!(first.payload, stale.jpeg);
        agent
            .state
            .jpeg_cache
            .put_for_renderer(
                &device,
                &key,
                PreviewKind::Fit,
                &stale,
                Some(&first_namespace),
            )
            .unwrap();
        let state = Arc::get_mut(&mut agent.state).unwrap();
        state
            .hello
            .capabilities
            .retain(|capability| !capability.starts_with(RENDERING_CAPABILITY_PREFIX));
        state
            .hello
            .capabilities
            .push(format!("{RENDERING_CAPABILITY_PREFIX}another-build"));
        let output = Mutex::new(Vec::new());
        agent.state.handle(&request, &output).unwrap();
        let second = read_frame::<Response>(&mut &output.into_inner().unwrap()[..])
            .unwrap()
            .unwrap();
        assert_ne!(second.payload, stale.jpeg);
        assert_eq!(
            agent
                .state
                .jpeg_cache
                .get_for_renderer(
                    &device,
                    &key,
                    PreviewKind::Fit,
                    MAX_PAYLOAD,
                    Some("another-build")
                )
                .unwrap()
                .unwrap()
                .jpeg,
            second.payload
        );
    }

    #[test]
    fn folders_checked_once_refuse_what_single_checks_refuse() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("root");
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir(root.join("plain.jpg.d")).unwrap();
        for file in ["top.jpg", "a/one.jpg", "a/b/two.jpg"] {
            fs::write(root.join(file), "x").unwrap();
        }
        std::os::unix::fs::symlink(root.join("a"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("top.jpg"), root.join("a/link.jpg")).unwrap();
        let mut folders = ConfinedFolders::default();
        for _ in 0..2 {
            for path in [
                "top.jpg",
                "a/one.jpg",
                "./a/./one.jpg",
                "a//b/two.jpg",
                "a/b/missing.jpg",
                "a/b",
                "",
                ".",
                "link/one.jpg",
                "a/link.jpg",
                "../root/top.jpg",
                "a/../top.jpg",
                "/etc/passwd",
                "top.jpg/x",
                "plain.jpg.d",
            ] {
                let path = Path::new(path);
                let expected = confined(&root, path);
                let actual = folders.file(&root, path);
                assert_eq!(actual.is_ok(), expected.is_ok(), "{path:?}");
                if let (Ok(file), Ok(path)) = (actual, expected) {
                    assert_eq!(file, path.is_file(), "{path:?}");
                }
            }
        }
    }

    #[test]
    fn records_differ_exactly_when_their_json_does() {
        let photo = Photo {
            path: "a/b.jpg".into(),
            aperture: Some(2.8),
            ..Photo::default()
        };
        let with = |change: fn(&mut Photo)| {
            let mut photo = photo.clone();
            change(&mut photo);
            photo
        };
        let cases = [
            photo.clone(),
            with(|p| p.path = "a//b.jpg".into()),
            with(|p| p.companion_path = Some("a/c.jpg".into())),
            with(|p| p.companion_path = Some("a/./c.jpg".into())),
            with(|p| p.aperture = Some(f64::NAN)),
            with(|p| p.aperture = None),
            with(|p| p.aperture = Some(0.0)),
            with(|p| p.aperture = Some(-0.0)),
            with(|p| p.rating = 3),
            with(|p| p.dhash = Some(0)),
        ];
        for a in &cases {
            for b in &cases {
                let json = serde_json::to_string(a).unwrap() == serde_json::to_string(b).unwrap();
                assert_eq!(same_json(a, b), json, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn photos_stream_in_chunks_with_tombstones_and_respect_the_credit_window() {
        let temp = tempfile::tempdir().unwrap();
        let photos = temp.path().join("photos");
        fs::create_dir(&photos).unwrap();
        let mut options = AgentOptions::new(temp.path().join("state"));
        options.discover_drives = false;
        options.roots.push(photos);
        let agent = Agent::new(options).unwrap();
        let root = &agent.state.roots[0];
        {
            let mut manifest = root.manifest.lock().unwrap();
            for i in 0..PHOTOS_CHUNK * 2 + 7 {
                let path = PathBuf::from(format!("p{i:04}.jpg"));
                manifest.records.insert(
                    path.clone(),
                    PhotoRecord {
                        key: PhotoKey {
                            root_id: root.info.id.clone(),
                            volume_id: root.info.volume_id.clone(),
                            relative_path: path,
                            size_bytes: 1,
                            modified_at: 1,
                            companion_path: None,
                            companion_size_bytes: 0,
                            companion_modified_at: 0,
                        },
                        metadata: Default::default(),
                        revision: 1 + (i % 3) as u64,
                    },
                );
            }
            for i in 0..PHOTOS_CHUNK + 3 {
                manifest
                    .deleted
                    .insert(format!("gone{i:04}.jpg").into(), 1 + (i % 3) as u64);
            }
            manifest.revision = 3;
        }
        let stream = |since_revision, control: Arc<Control>| {
            let output = Mutex::new(Vec::new());
            agent
                .state
                .handle(
                    &Work {
                        id: 1,
                        request: Request::Photos {
                            root: root.info.id.clone(),
                            since_revision,
                        },
                        control,
                    },
                    &output,
                )
                .unwrap();
            let bytes = output.into_inner().unwrap();
            let mut reader = &bytes[..];
            let (mut photos, mut deleted, mut synced) = (Vec::new(), Vec::new(), None);
            while let Some(frame) = read_frame::<Response>(&mut reader).unwrap() {
                match frame.header.message {
                    Response::Photo(p) => photos.push(p.key.relative_path),
                    Response::Deleted { relative_path } => deleted.push(relative_path),
                    Response::Synced { revision, .. } => synced = Some(revision),
                    other => panic!("unexpected {other:?}"),
                }
            }
            (photos, deleted, synced)
        };
        let (all, gone, synced) = stream(0, Arc::new(Control::new(None)));
        assert_eq!(synced, Some(3));
        assert_eq!(all.len(), PHOTOS_CHUNK * 2 + 7);
        assert!(all.windows(2).all(|w| w[0] < w[1]), "ordered, no repeats");
        assert_eq!(gone.len(), PHOTOS_CHUNK + 3);
        let (newer, gone_newer, _) = stream(2, Arc::new(Control::new(None)));
        assert_eq!(newer.len(), (PHOTOS_CHUNK * 2 + 7) / 3);
        assert_eq!(gone_newer.len(), (PHOTOS_CHUNK + 3) / 3);
        // A windowed stream waits for credit; the reader's grants release it.
        let control = Arc::new(Control::new(Some(10)));
        let granter = {
            let control = control.clone();
            thread::spawn(move || {
                for _ in 0..200 {
                    thread::sleep(Duration::from_millis(1));
                    control.grant(10);
                }
            })
        };
        let (windowed, _, synced) = stream(0, control.clone());
        granter.join().unwrap();
        assert_eq!(windowed, all);
        assert_eq!(synced, Some(3));
        // Without credit, cancellation (as from the reader) ends the wait.
        let control = Arc::new(Control::new(Some(0)));
        let canceller = {
            let control = control.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                control.cancel();
            })
        };
        let error = control.acquire().unwrap_err();
        canceller.join().unwrap();
        assert!(error.to_string().contains("cancelled"));
        // A lost Cancel: no credit and no cancellation frees the worker after
        // the bounded credit wait instead of pinning it.
        let mut abandoned = Control::new(Some(0));
        abandoned.credit_wait = Duration::from_millis(50);
        let started = Instant::now();
        let error = abandoned.acquire().unwrap_err();
        assert!(error.to_string().contains("credit"), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn revision_history_identity_is_stable_until_the_manifest_is_lost() {
        let temp = tempfile::tempdir().unwrap();
        let photos = temp.path().join("photos");
        fs::create_dir(&photos).unwrap();
        let open = || {
            let mut options = AgentOptions::new(temp.path().join("state"));
            options.discover_drives = false;
            options.roots.push(photos.clone());
            Agent::new(options).unwrap()
        };
        let synced = |agent: &Agent| {
            let output = Mutex::new(Vec::new());
            agent
                .state
                .handle(
                    &Work {
                        id: 1,
                        request: Request::Photos {
                            root: agent.state.roots[0].info.id.clone(),
                            since_revision: 0,
                        },
                        control: Arc::new(Control::new(None)),
                    },
                    &output,
                )
                .unwrap();
            match read_frame::<Response>(&mut &output.into_inner().unwrap()[..])
                .unwrap()
                .unwrap()
                .header
                .message
            {
                Response::Synced { history, .. } => history.unwrap(),
                other => panic!("unexpected {other:?}"),
            }
        };
        let agent = open();
        let first = synced(&agent);
        let manifest_path = agent.state.roots[0].manifest_path.clone();
        drop(agent);
        assert_eq!(synced(&open()), first, "persisted across restart");
        // A manifest from an older agent gains an identity, persisted once.
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        legacy.as_object_mut().unwrap().remove("history");
        fs::write(&manifest_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let upgraded = synced(&open());
        assert_ne!(upgraded, first);
        assert_eq!(synced(&open()), upgraded);
        // A lost manifest starts a new history.
        fs::remove_file(&manifest_path).unwrap();
        assert_ne!(synced(&open()), upgraded);
    }

    #[test]
    fn jpeg_payload_rejects_growth_before_crossing_frame_limit() {
        let mut payload = JpegPayload(vec![0; MAX_PAYLOAD - 1]);
        payload.write_all(&[1]).unwrap();
        assert_eq!(payload.0.len(), MAX_PAYLOAD);
        assert!(
            payload
                .write_all(&[2])
                .unwrap_err()
                .to_string()
                .contains("payload limit")
        );
        assert_eq!(payload.0.len(), MAX_PAYLOAD);
        let mut wire = Vec::new();
        write_frame(
            &mut wire,
            &Frame::new(
                1,
                true,
                Response::Preview {
                    width: 1,
                    height: 1,
                    mime: "image/jpeg".into(),
                    rendered_raw: true,
                    embedded_raw: false,
                    rendering_note: Some("Full resolution · Remote JPEG".into()),
                },
                payload.0,
            ),
        )
        .unwrap();
        let length = u32::from_le_bytes(wire[..4].try_into().unwrap()) as usize;
        assert!(length <= MAX_FRAME);
    }
}
