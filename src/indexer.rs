//! Read-only, cancellable scanning. EXIF reads headers; image pixels are decoded lazily by media workers.
use crate::{
    catalog::{Catalog, IndexedFile},
    kernels::ingest::{ExifExtra, Pairing},
    model::{Photo, parse_capture_offset},
};
use anyhow::{Context, Result, bail};
use crossbeam_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, UNIX_EPOCH},
};

const METADATA_VERSION: u32 = 3;

#[derive(Clone, Debug)]
pub struct IndexOptions {
    pub pair_raw_jpeg: bool,
    pub read_exif: bool,
    pub batch_size: usize,
}
impl Default for IndexOptions {
    fn default() -> Self {
        Self {
            pair_raw_jpeg: true,
            read_exif: true,
            batch_size: 512,
        }
    }
}
#[derive(Clone, Debug, Default)]
pub struct IndexProgress {
    pub scanned: u64,
    pub indexed: u64,
    pub unchanged: u64,
    pub errors: u64,
    /// Records retired because their files are gone from disk.
    pub removed: u64,
    /// Decisions taken from XMP sidecars edited outside Shadowroom, plus rows
    /// shown again because their folder came back.
    pub synced: u64,
    pub current_path: PathBuf,
    pub elapsed_ms: u64,
}
#[derive(Clone, Debug)]
pub enum IndexEvent {
    Started(PathBuf),
    Progress(IndexProgress),
    Error {
        path: PathBuf,
        message: String,
    },
    Failed {
        message: String,
        os_error: Option<i32>,
    },
    Finished(IndexProgress),
    Cancelled(IndexProgress),
}
pub struct IndexJob {
    pub events: Receiver<IndexEvent>,
    cancelled: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl IndexJob {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }
    pub fn try_recv(&self) -> std::result::Result<IndexEvent, crossbeam_channel::TryRecvError> {
        self.events.try_recv()
    }
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<IndexEvent, crossbeam_channel::RecvTimeoutError> {
        self.events.recv_timeout(timeout)
    }
    pub fn join(mut self) -> Result<()> {
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("Indexer thread panicked"))?;
        }
        Ok(())
    }
}
impl Drop for IndexJob {
    fn drop(&mut self) {
        self.cancel();
    }
}
/// Cancellation sampled at natural work boundaries (each directory entry,
/// file and batch), never by a timer: the job's own flag plus an optional
/// caller-owned flag, such as a remote request's stop flag.
#[derive(Clone, Copy)]
struct Cancel<'a> {
    own: &'a AtomicBool,
    external: Option<&'a AtomicBool>,
}
impl Cancel<'_> {
    fn is_set(&self) -> bool {
        self.own.load(Ordering::Relaxed)
            || self
                .external
                .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }
}
pub struct Indexer;
impl Indexer {
    pub fn start(catalog: Catalog, root: PathBuf, options: IndexOptions) -> IndexJob {
        Self::spawn(catalog, root, options, None, false)
    }
    /// Show the first page of a user-opened folder as soon as it is durable.
    /// Import verification and unattended rechecks keep their original batching.
    pub(crate) fn open_folder(catalog: Catalog, root: PathBuf, options: IndexOptions) -> IndexJob {
        Self::spawn(catalog, root, options, None, true)
    }
    /// Like [`Indexer::start`], but also stops (emitting `Cancelled`) once
    /// `external` is set, so the owner can block on `events` instead of
    /// polling to forward its own cancellation into [`IndexJob::cancel`].
    pub fn start_cancellable(
        catalog: Catalog,
        root: PathBuf,
        options: IndexOptions,
        external: Arc<AtomicBool>,
    ) -> IndexJob {
        Self::spawn(catalog, root, options, Some(external), false)
    }
    fn spawn(
        catalog: Catalog,
        root: PathBuf,
        options: IndexOptions,
        external: Option<Arc<AtomicBool>>,
        interactive: bool,
    ) -> IndexJob {
        let (sender, events) = crossbeam_channel::unbounded();
        let cancelled = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let done = finished.clone();
        let thread = thread::Builder::new()
            .name("shadowroom-index".into())
            .spawn(move || {
                let _ = sender.send(IndexEvent::Started(root.clone()));
                let cancel = Cancel {
                    own: &stop,
                    external: external.as_deref(),
                };
                if let Err(error) = scan(&catalog, &root, &options, cancel, &sender, interactive) {
                    let _ = sender.send(IndexEvent::Failed {
                        message: format!("{error:#}"),
                        os_error: error
                            .downcast_ref::<std::io::Error>()
                            .and_then(std::io::Error::raw_os_error),
                    });
                }
                done.store(true, Ordering::Release);
            })
            .expect("Create indexer thread");
        IndexJob {
            events,
            cancelled,
            finished,
            thread: Some(thread),
        }
    }
}
fn scan(
    catalog: &Catalog,
    root: &Path,
    options: &IndexOptions,
    stop: Cancel<'_>,
    sender: &Sender<IndexEvent>,
    interactive: bool,
) -> Result<()> {
    let root = root
        .canonicalize()
        .with_context(|| format!("Open source {}", root.display()))?;
    if !root.is_dir() {
        bail!("Index root must be a directory");
    }
    if catalog.path().canonicalize()?.starts_with(&root) {
        bail!("Catalog must be on internal application storage, outside the source being indexed");
    }
    if !interactive {
        catalog.register_source(&root)?;
    }
    let existing = catalog.fingerprints(&root)?;
    let mut progress = IndexProgress::default();
    let start = Instant::now();
    let mut last = Instant::now();
    let mut batch = IndexBatch {
        photos: Vec::with_capacity(options.batch_size.clamp(1, 1024)),
        last_flush: start,
        first_page: interactive.then_some(&root),
    };
    let mut directories = vec![root.clone()];
    // What this scan saw on disk, so records of vanished files can be retired.
    let mut seen = HashSet::new();
    let mut listed = HashSet::new();
    let mut root_entries = 0usize;
    while let Some(directory) = directories.pop() {
        if stop.is_set() {
            break;
        }
        let mut paths = Vec::new();
        let mut children = Vec::new();
        let is_root = directory == root;
        match fs::read_dir(&directory) {
            Ok(entries) => {
                listed.insert(directory.clone());
                for file in entries {
                    if stop.is_set() {
                        break;
                    }
                    if is_root {
                        root_entries += 1;
                    }
                    match file {
                        Ok(file) => {
                            if !allowed_name(&file.file_name()) {
                                continue;
                            }
                            match file.file_type() {
                                Ok(kind) if kind.is_dir() => children.push(file.path()),
                                Ok(kind) if kind.is_file() => {
                                    let path = file.path();
                                    if let Some(format) = still_format(&path) {
                                        seen.insert(path.clone());
                                        let kind = match format {
                                            "RAW" => Pairing::Raw,
                                            "JPEG" => Pairing::Jpeg,
                                            "HEIF" => Pairing::Heif,
                                            _ => Pairing::Other,
                                        };
                                        paths.push(FolderEntry { path, file, kind });
                                    } else if extension(&path) == "avif" {
                                        report_error(
                                            sender,
                                            &mut progress,
                                            &path,
                                            "Unsupported preview format; original left untouched"
                                                .into(),
                                        )
                                    }
                                }
                                Ok(_) => {}
                                Err(error) => report_error(
                                    sender,
                                    &mut progress,
                                    &file.path(),
                                    error.to_string(),
                                ),
                            }
                        }
                        Err(error) => {
                            report_error(sender, &mut progress, &directory, error.to_string())
                        }
                    }
                }
            }
            Err(error) if is_root => {
                return Err(error).with_context(|| format!("Read source {}", root.display()));
            }
            Err(error) => report_error(sender, &mut progress, &directory, error.to_string()),
        }
        children.sort_by(|a, b| b.cmp(a));
        directories.extend(children);
        process_folder(
            catalog,
            paths,
            options,
            &existing,
            stop,
            sender,
            &mut progress,
            &mut batch,
            start,
            &mut last,
        )?;
        send_progress(sender, &mut progress, start, &mut last);
    }
    if !batch.photos.is_empty() || batch.first_page.is_some() {
        // Keep empty folders registered too, so the watcher can notice
        // photos added to them later.
        progress.indexed += catalog.index_batch(&batch.photos, batch.first_page)? as u64;
    }
    // A completely empty folder that used to hold photos is far more likely an
    // unmounted mount point than a deliberate deletion: keep its records.
    if !stop.is_set() && (root_entries > 0 || existing.is_empty()) {
        let missing: Vec<PathBuf> = existing
            .keys()
            .filter(|path| !seen.contains(*path) && vanished(path, &root, &listed))
            .cloned()
            .collect();
        let inserted: Vec<PathBuf> = if missing.is_empty() {
            Vec::new()
        } else {
            seen.iter()
                .filter(|path| !existing.contains_key(*path))
                .cloned()
                .collect()
        };
        let cleanup = catalog.finish_scan(&root, &missing, &inserted, true)?;
        progress.removed += cleanup.removed as u64;
        progress.synced += cleanup.restored as u64;
    }
    match catalog.sync_sidecars_under(&root, &seen) {
        Ok(sync) => progress.synced += sync.applied as u64,
        Err(error) => report_error(
            sender,
            &mut progress,
            &root,
            format!("Sync XMP sidecars: {error:#}"),
        ),
    }
    progress.elapsed_ms = start.elapsed().as_millis() as u64;
    let event = if stop.is_set() {
        IndexEvent::Cancelled(progress)
    } else {
        IndexEvent::Finished(progress)
    };
    let _ = sender.send(event);
    Ok(())
}
/// Whether a cataloged file under `root` is verifiably gone: the filesystem
/// answers NotFound (permission and I/O errors never count), the file lies
/// below a folder this scan listed successfully, and no skipped (hidden or
/// system) folder lies between them.
fn vanished(path: &Path, root: &Path, listed: &HashSet<PathBuf>) -> bool {
    if !matches!(fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return false;
    }
    let Some(relative) = path.strip_prefix(root).ok().and_then(Path::parent) else {
        return false;
    };
    if relative
        .components()
        .any(|component| !allowed_name(component.as_os_str()))
    {
        return false;
    }
    path.ancestors()
        .skip(1)
        .take_while(|folder| folder.starts_with(root))
        .any(|folder| listed.contains(folder))
}
pub(crate) fn allowed_name(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    !name.starts_with('.')
        && ![
            "$recycle.bin",
            "system volume information",
            "lost+found",
            "windows",
            "program files",
            "node_modules",
            "target",
        ]
        .iter()
        .any(|skip| name.eq_ignore_ascii_case(skip))
}
struct IndexBatch<'a> {
    photos: Vec<Photo>,
    last_flush: Instant,
    first_page: Option<&'a Path>,
}
// Keep a fast scan to one commit per page, but publish the first usable
// photos on a slow card even if reading 32 headers would take seconds.
fn first_page_ready(count: usize, elapsed: Duration) -> bool {
    count >= 32 || (count > 0 && elapsed >= Duration::from_millis(50))
}

struct FolderEntry {
    path: PathBuf,
    // Pair by name first. A large flat folder can show its first page
    // without stat'ing every remaining file or opening them on cancellation.
    file: fs::DirEntry,
    kind: Pairing,
}
/// The files of a folder in path order, each with its index in `files`. A RAW file comes with the
/// place in that order of the first JPEG, or else HEIF, with its stem.
pub(crate) fn folder_order(files: &[(&Path, Pairing)]) -> Vec<(usize, Option<usize>)> {
    if let Some(order) = crate::kernels::ingest::pair_names(files) {
        return order;
    }
    let mut sorted: Vec<_> = (files.iter().enumerate())
        .map(|(index, &(path, kind))| (path, kind, index))
        .collect();
    sorted.sort_unstable_by_key(|file| file.0);
    // Insert JPEGs first, then HEIFs, in native path order.
    let mut processed = HashMap::new();
    for wanted in [Pairing::Jpeg, Pairing::Heif] {
        for (place, &(path, kind, _)) in sorted.iter().enumerate() {
            if kind == wanted {
                processed.entry(stem(path)).or_insert(place);
            }
        }
    }
    sorted
        .into_iter()
        .map(|(path, kind, index)| {
            let raw = kind == Pairing::Raw && !processed.is_empty();
            (
                index,
                raw.then(|| processed.get(&stem(path)).copied()).flatten(),
            )
        })
        .collect()
}
fn process_folder(
    catalog: &Catalog,
    paths: Vec<FolderEntry>,
    options: &IndexOptions,
    existing: &HashMap<PathBuf, IndexedFile>,
    stop: Cancel<'_>,
    sender: &Sender<IndexEvent>,
    progress: &mut IndexProgress,
    batch: &mut IndexBatch<'_>,
    start: Instant,
    last: &mut Instant,
) -> Result<()> {
    if stop.is_set() {
        return Ok(());
    }
    let files: Vec<_> = paths.iter().map(|e| (e.path.as_path(), e.kind)).collect();
    let order = folder_order(&files);
    let mut entries: Vec<_> = paths.into_iter().map(Some).collect();
    let (paths, partners): (Vec<_>, Vec<_>) = order
        .into_iter()
        .filter_map(|(index, partner)| Some((entries[index].take()?, partner)))
        .unzip();
    // Each claimed companion is processed only with its owner.
    let mut pairs = HashMap::new();
    if options.pair_raw_jpeg {
        // Preserve independently cataloged IDs and established companion owners.
        let independent: HashSet<_> = paths
            .iter()
            .zip(&partners)
            .filter(|(entry, _)| entry.kind == Pairing::Raw && existing.contains_key(&entry.path))
            .filter_map(|(_, partner)| *partner)
            .filter(|&jpeg| existing.contains_key(&paths[jpeg].path))
            .collect();
        let mut raws: Vec<_> = paths
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.kind == Pairing::Raw)
            .map(|(index, entry)| {
                let companion = partners[index];
                let owns = companion.is_some_and(|jpeg| {
                    existing
                        .get(&entry.path)
                        .is_some_and(|old| old.companion_path.as_ref() == Some(&paths[jpeg].path))
                });
                (index, companion, owns)
            })
            .collect();
        // The places already follow the order of the paths.
        raws.sort_unstable_by_key(|&(place, _, owns)| (!owns, place));
        let mut claimed = HashSet::new();
        for (raw, companion, _) in raws {
            if let Some(jpeg) = companion {
                if !independent.contains(&jpeg) && claimed.insert(jpeg) {
                    pairs.insert(raw, jpeg);
                }
            }
        }
    }
    let companions: HashSet<_> = pairs.values().copied().collect();
    for (index, entry) in paths.iter().enumerate() {
        if stop.is_set() {
            break;
        }
        let path = &entry.path;
        progress.scanned += 1;
        progress.current_path.clone_from(path);
        if companions.contains(&index) {
            continue;
        }
        let companion_index = pairs.get(&index).copied();
        let companion = companion_index.map(|index| paths[index].path.clone());
        let metadata = match entry.file.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                report_error(sender, progress, path, error.to_string());
                continue;
            }
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let companion_metadata =
            companion_index.and_then(|index| paths[index].file.metadata().ok());
        let companion_size_bytes = companion_metadata.as_ref().map(|m| m.len()).unwrap_or(0);
        let companion_modified_at = companion_metadata
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if let Some(old) = existing.get(path) {
            if old.size_bytes == metadata.len()
                && old.modified_at == modified
                && old.companion_path == companion
                && old.companion_size_bytes == companion_size_bytes
                && old.companion_modified_at == companion_modified_at
                && (!options.read_exif || old.metadata_version == METADATA_VERSION)
            {
                progress.unchanged += 1;
                continue;
            }
        }
        let mut photo = Photo {
            filename: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            folder: path
                .parent()
                .unwrap_or(Path::new(""))
                .to_string_lossy()
                .into_owned(),
            path: path.clone(),
            modified_at: modified,
            size_bytes: metadata.len(),
            orientation: 1,
            metadata_version: if options.read_exif {
                METADATA_VERSION
            } else {
                0
            },
            companion_path: companion,
            companion_size_bytes,
            companion_modified_at,
            ..Photo::default()
        };
        if options.read_exif {
            if let Err(error) = read_metadata(&mut photo) {
                report_error(sender, progress, path, format!("Read metadata: {error:#}"));
            }
        }
        batch.photos.push(photo);
        // Amortize FULL-synchronized commits on fast media. Slow sources keep
        // the earlier 64-photo latency rather than waiting for a larger batch.
        if (batch.first_page.is_some()
            && first_page_ready(batch.photos.len(), batch.last_flush.elapsed()))
            || batch.photos.len() >= options.batch_size.clamp(1, 1024)
            || (batch.photos.len() >= 64
                && batch.last_flush.elapsed() >= Duration::from_millis(150))
        {
            progress.indexed += catalog.index_batch(&batch.photos, batch.first_page)? as u64;
            batch.photos.clear();
            batch.last_flush = Instant::now();
            if batch.first_page.take().is_some() {
                progress.elapsed_ms = start.elapsed().as_millis() as u64;
                let _ = sender.send(IndexEvent::Progress(progress.clone()));
                *last = Instant::now();
            } else {
                send_progress(sender, progress, start, last);
            }
        }
    }
    Ok(())
}
fn send_progress(
    sender: &Sender<IndexEvent>,
    progress: &mut IndexProgress,
    start: Instant,
    last: &mut Instant,
) {
    if last.elapsed() >= Duration::from_millis(150) {
        progress.elapsed_ms = start.elapsed().as_millis() as u64;
        let _ = sender.send(IndexEvent::Progress(progress.clone()));
        *last = Instant::now();
    }
}
fn report_error(
    sender: &Sender<IndexEvent>,
    progress: &mut IndexProgress,
    path: &Path,
    message: String,
) {
    progress.errors += 1;
    if progress.errors <= 100 {
        let _ = sender.send(IndexEvent::Error {
            path: path.to_path_buf(),
            message,
        });
    }
}
fn stem(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}
fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
pub fn is_raw(path: &Path) -> bool {
    still_format(path) == Some("RAW")
}
fn is_raw_extension(extension: &str) -> bool {
    matches!(
        extension,
        "raw"
            | "arw"
            | "cr2"
            | "cr3"
            | "nef"
            | "nrw"
            | "dng"
            | "raf"
            | "orf"
            | "rw2"
            | "pef"
            | "srw"
            | "rwl"
            | "3fr"
            | "fff"
            | "iiq"
            | "mos"
            | "sr2"
            | "srf"
            | "x3f"
            | "kdc"
            | "dcr"
            | "mrw"
            | "erf"
            | "bay"
            | "mef"
            | "mdc"
            | "cap"
            | "obm"
            | "ptx"
            | "pxn"
            | "qtk"
            | "rdc"
            | "sti"
    )
}
pub fn is_photo(path: &Path) -> bool {
    still_format(path).is_some()
}
/// Share extension handling between discovery and the Catalog tile. The
/// longest supported suffix is "btiff". Neither path needs a heap allocation.
pub fn still_format(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.as_encoded_bytes();
    let mut buffer = [0_u8; 5];
    let lower = buffer.get_mut(..ext.len())?;
    lower.copy_from_slice(ext);
    lower.make_ascii_lowercase();
    match std::str::from_utf8(lower).ok()? {
        "jpg" | "jpeg" => Some("JPEG"),
        "png" => Some("PNG"),
        "tif" | "tiff" | "btf" | "btiff" | "tf8" => Some("TIFF"),
        "webp" => Some("WebP"),
        "bmp" => Some("BMP"),
        "heic" | "heif" | "hif" => Some("HEIF"),
        "jxl" => Some("JXL"),
        ext if is_raw_extension(ext) => Some("RAW"),
        _ => None,
    }
}
const METADATA_READ_LIMIT: usize = 2 * 1024 * 1024;
// JPEG dimensions need a complete header through the first start of scan.
// Skip APP/COM payloads by length: camera thumbnails and multi-segment ICC
// profiles can put the frame far beyond the read budget. EXIF is read separately.
fn jpeg_header(input: &mut BufReader<impl Read + Seek>) -> Option<Vec<u8>> {
    let mut soi = [0; 2];
    input.read_exact(&mut soi).ok()?;
    if soi != [0xff, 0xd8] {
        return None;
    }
    let mut header = Vec::with_capacity(1024);
    header.extend(soi);
    loop {
        let mut marker = [0; 4];
        input.read_exact(&mut marker[..2]).ok()?;
        while marker[1] == 0xff {
            input.read_exact(&mut marker[1..2]).ok()?;
        }
        if marker[0] != 0xff || matches!(marker[1], 0 | 1 | 0xd0..=0xd9) {
            return None;
        }
        input.read_exact(&mut marker[2..]).ok()?;
        let length = u16::from_be_bytes([marker[2], marker[3]]).checked_sub(2)?;
        if matches!(marker[1], 0xe0..=0xef | 0xfe) {
            input.seek_relative(i64::from(length)).ok()?;
            continue;
        }
        if header.len() + marker.len() + usize::from(length) > METADATA_READ_LIMIT {
            return None;
        }
        header.extend(marker);
        let start = header.len();
        header.resize(start + usize::from(length), 0);
        input.read_exact(&mut header[start..]).ok()?;
        if marker[1] == 0xda {
            // Require a complete SOS segment before validating its contents.
            return ((6..=12).contains(&length) && length == 4 + 2 * u16::from(header[start]))
                .then_some(header);
        }
    }
}
fn image_dimensions_from(path: &Path, file: &mut (impl Read + Seek)) -> Result<(u32, u32)> {
    let format = image::ImageFormat::from_path(path)?;
    file.rewind()?;
    if format == image::ImageFormat::Jpeg {
        // image's JPEG decoder buffers its entire input, even for dimensions.
        let mut input = BufReader::new(MetadataReader {
            file,
            remaining: METADATA_READ_LIMIT,
        });
        if let Some(header) = jpeg_header(&mut input) {
            // Keep image's scan/component validation, but only buffer this
            // bounded header. A SOF-only decoder can accept an invalid SOS.
            return Ok(
                image::ImageReader::with_format(std::io::Cursor::new(header), format)
                    .into_dimensions()?,
            );
        }
        // Unusual marker layout. Retry on the original bytes, charging both
        // passes to one read budget even when the decoder rewinds.
        let remaining = input.into_inner().remaining;
        file.rewind()?;
        let input = BufReader::new(file.take(remaining as u64));
        return Ok(image::ImageReader::with_format(input, format).into_dimensions()?);
    }
    Ok(image::ImageReader::with_format(BufReader::new(file), format).into_dimensions()?)
}
fn read_metadata(photo: &mut Photo) -> Result<()> {
    let mut failure = None;
    photo.orientation = 0;
    let mut source = fs::File::open(&photo.path);
    match source
        .as_mut()
        .map_err(|error| anyhow::anyhow!("{error}"))
        .and_then(|file| {
            let path = photo.path.clone();
            exif_into(&path, file, photo, is_raw(&path))
        }) {
        Ok(Some(extra)) => {
            if let Some((width, height)) = extra.sensor {
                photo.width = width;
                photo.height = height;
            }
        }
        Ok(None) => {}
        Err(error) => failure = Some(error),
    }
    if crate::heif::is_heif(&photo.path) {
        match crate::heif::inspect_file(&photo.path) {
            Ok(info) => {
                photo.width = info.width;
                photo.height = info.height;
                photo.orientation = 1;
            }
            Err(error) => {
                if failure.is_none() {
                    failure = Some(error);
                }
            }
        }
    } else if crate::jxl::is_jxl(&photo.path) {
        match crate::jxl::inspect_file(&photo.path) {
            Ok(info) => {
                photo.width = info.width;
                photo.height = info.height;
                photo.orientation = 1;
            }
            Err(error) => {
                if failure.is_none() {
                    failure = Some(error);
                }
            }
        }
    } else if crate::tiff_media::is_tiff(&photo.path) {
        match crate::tiff_media::inspect_file(&photo.path) {
            Ok(info) => {
                photo.width = info.width;
                photo.height = info.height;
                photo.orientation = u32::from(info.orientation);
            }
            Err(error) => {
                if failure.is_none() {
                    failure = Some(error);
                }
            }
        }
    } else if !is_raw(&photo.path) && (photo.width == 0 || photo.height == 0) {
        if let Ok((width, height)) = source
            .as_mut()
            .map_err(|error| anyhow::anyhow!("{error}"))
            .and_then(|file| image_dimensions_from(&photo.path, file))
        {
            if photo.width == 0 {
                photo.width = width;
            }
            if photo.height == 0 {
                photo.height = height;
            }
        }
    }
    // Preserve original RAW dimensions/exposure/time. A processed or reduced
    // paired JPEG/HEIF can only supply fields that the bounded RAW header lacks.
    if let Some(companion) = photo
        .companion_path
        .as_ref()
        .filter(|_| metadata_incomplete(photo))
    {
        let mut fallback = Photo::default();
        let mut source = fs::File::open(companion);
        match source
            .as_mut()
            .map_err(|error| anyhow::anyhow!("{error}"))
            .and_then(|file| exif_into(companion, file, &mut fallback, false))
        {
            Ok(_) => {}
            Err(error) => {
                if failure.is_none() {
                    failure = Some(error);
                }
            }
        }
        if crate::heif::is_heif(companion) {
            match crate::heif::inspect_file(companion) {
                Ok(info) => {
                    fallback.width = info.width;
                    fallback.height = info.height;
                    fallback.orientation = 1;
                }
                Err(error) => {
                    if failure.is_none() {
                        failure = Some(error);
                    }
                }
            }
        } else if (photo.width == 0 && fallback.width == 0)
            || (photo.height == 0 && fallback.height == 0)
        {
            if let Ok((width, height)) = source
                .as_mut()
                .map_err(|error| anyhow::anyhow!("{error}"))
                .and_then(|file| image_dimensions_from(companion, file))
            {
                if fallback.width == 0 {
                    fallback.width = width;
                }
                if fallback.height == 0 {
                    fallback.height = height;
                }
            }
        }
        fill_missing_metadata(photo, &fallback);
    }
    photo.orientation = photo.orientation.max(1);
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(())
}
pub(crate) fn metadata_incomplete(photo: &Photo) -> bool {
    photo.width == 0
        || photo.height == 0
        || photo.orientation == 0
        || photo.camera.is_empty()
        || photo.lens.is_empty()
        || photo.iso.is_none()
        || photo.aperture.is_none()
        || photo.shutter.is_empty()
        || photo.focal_length.is_none()
        || photo.captured_at.is_none()
        || photo.captured_offset.is_none()
}
pub(crate) fn fill_missing_metadata(photo: &mut Photo, fallback: &Photo) {
    if photo.width == 0 {
        photo.width = fallback.width;
    }
    if photo.height == 0 {
        photo.height = fallback.height;
    }
    if photo.orientation == 0 {
        photo.orientation = fallback.orientation;
    }
    if photo.camera.is_empty() {
        photo.camera = fallback.camera.clone();
    }
    if photo.lens.is_empty() {
        photo.lens = fallback.lens.clone();
    }
    if photo.shutter.is_empty() {
        photo.shutter = fallback.shutter.clone();
    }
    photo.iso = photo.iso.or(fallback.iso);
    photo.aperture = photo.aperture.or(fallback.aperture);
    photo.focal_length = photo.focal_length.or(fallback.focal_length);
    if photo.captured_at.is_none() {
        photo.captured_at = fallback.captured_at;
        photo.captured_offset = fallback.captured_offset.clone();
        photo.capture_time_kind = fallback.capture_time_kind.clone();
    } else if photo.capture_time_kind == "camera_local" && photo.captured_offset.is_none() {
        // Offset may be present only in the JPEG. Apply it to the authoritative
        // RAW clock/subseconds, rather than replacing them with the JPEG date.
        if let Some(offset) = fallback
            .captured_offset
            .as_deref()
            .and_then(parse_capture_offset)
        {
            photo.captured_at = photo
                .captured_at
                .and_then(|time| time.checked_sub(i64::from(offset.local_minus_utc()) * 1000));
            photo.captured_offset = fallback.captured_offset.clone();
            photo.capture_time_kind = "offset".into();
        }
    }
}
// DNG/NEF TIFF containers can put a reduced preview in IFD0 and source pixels
// in SubIFDs. Inspect only the already-read prefix; never seek into pixel data.
fn raw_sensor_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let little = match data.get(..4)? {
        [b'I', b'I', 42, 0] => true,
        [b'M', b'M', 0, 42] => false,
        _ => return None,
    };
    let u16_at = |offset: usize| {
        let bytes: [u8; 2] = data.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let u32_at = |offset: usize| {
        let bytes: [u8; 4] = data.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    let mut pending = vec![u32_at(4)? as usize];
    let mut visited = HashSet::new();
    let mut best = None;
    while let Some(offset) = pending.pop() {
        if visited.len() >= 64 {
            break;
        }
        if offset == 0 || !visited.insert(offset) {
            continue;
        }
        let Some(count) = u16_at(offset) else {
            continue;
        };
        let mut width = 0;
        let mut height = 0;
        let mut photometric = 0;
        let mut reduced = false;
        for index in 0..usize::from(count).min(512) {
            let position = offset + 2 + index * 12;
            let (Some(tag), Some(kind), Some(count)) =
                (u16_at(position), u16_at(position + 2), u32_at(position + 4))
            else {
                break;
            };
            let scalar = if count == 1 {
                match kind {
                    3 => u16_at(position + 8).map(u32::from),
                    4 | 13 => u32_at(position + 8),
                    _ => None,
                }
            } else {
                None
            };
            match tag {
                254 => reduced = scalar.is_some_and(|value| value & 1 != 0),
                256 => width = scalar.unwrap_or(0),
                257 => height = scalar.unwrap_or(0),
                262 => photometric = scalar.unwrap_or(0),
                330 if matches!(kind, 4 | 13) && count <= 32 => {
                    if let Some(start) = if count == 1 {
                        Some(position + 8)
                    } else {
                        u32_at(position + 8).map(|offset| offset as usize)
                    } {
                        for child in 0..count as usize {
                            if let Some(child) = u32_at(start + child * 4) {
                                pending.push(child as usize);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !reduced && matches!(photometric, 32803 | 34892) && width > 0 && height > 0 {
            if best.is_none_or(|(w, h)| {
                u64::from(width) * u64::from(height) > u64::from(w) * u64::from(h)
            }) {
                best = Some((width, height));
            }
        }
        if let Some(next) = u32_at(offset + 2 + usize::from(count) * 12) {
            if next != 0 {
                pending.push(next as usize);
            }
        }
    }
    best
}
pub(crate) fn read_exif_bounded(path: &Path) -> Result<Option<exif::Exif>> {
    read_exif_from(path, &mut fs::File::open(path)?)
}

// Find the first FF that isn't a stuffed FF 00 in the compressed data.
// Leave a terminal FF to the caller, which can read across a buffer boundary.
fn jpeg_marker_offset(bytes: &[u8]) -> Option<usize> {
    if let Some(offset) = crate::kernels::ingest::jpeg_marker(bytes) {
        return offset;
    }
    let first = memchr::memchr(0xff, bytes)?;
    if bytes.get(first + 1) != Some(&0) {
        return Some(first);
    }
    // Real scans can contain thousands of FF 00 pairs per MiB. Check 64
    // adjacent pairs at once so LLVM can vectorize the search. The extra
    // byte is lookahead and starts the next block.
    let mut offset = first + 2;
    while let Some(block) = bytes[offset..].first_chunk::<65>() {
        let mut found = false;
        for i in 0..64 {
            found |= (block[i] == 0xff) & (block[i + 1] != 0);
        }
        if found {
            break;
        }
        offset += 64;
    }
    let rest = &bytes[offset..];
    memchr::memchr_iter(0xff, rest)
        .find(|&i| rest.get(i + 1) != Some(&0))
        .map(|i| offset + i)
}

// The caller consumed SOI and capped the reader. Stay on small reads for
// headers. Only ask for larger blocks once we reach compressed scan data,
// where APP1 can still occur between scans or before EOI.
fn jpeg_exif(mut input: impl BufRead) -> Result<Vec<u8>, exif::Error> {
    if let Some(exif) = jpeg_exif_before_scan(&mut input)? {
        return Ok(exif);
    }
    let mut scans = BufReader::with_capacity(32 * 1024, input);
    loop {
        if let Some(exif) = jpeg_exif_before_scan(&mut scans)? {
            return Ok(exif);
        }
    }
}

// None means we consumed a Start of Scan header. EOI and malformed
// segments still terminate the entire search, even in progressive files.
fn jpeg_exif_before_scan(input: &mut impl BufRead) -> Result<Option<Vec<u8>>, exif::Error> {
    use exif::Error;
    fn marker(input: &mut impl BufRead) -> std::io::Result<u8> {
        loop {
            let buf = match input.fill_buf() {
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            let n = buf.len();
            if n == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            // Skip stuffed FF 00 bytes in place, without a temporary allocation
            // per occurrence. A final FF can straddle the buffer boundary.
            if let Some(i) = jpeg_marker_offset(buf) {
                input.consume(i + 1);
                let mut code = [0xff];
                while code[0] == 0xff {
                    input.read_exact(&mut code)?;
                }
                return Ok(code[0]);
            }
            input.consume(n);
        }
    }
    let read_error = jpeg_read_error;
    loop {
        let code = marker(input).map_err(read_error)?;
        match code {
            0 | 1 | 0xd0..=0xd7 => continue,
            0xd8 => return Err(Error::InvalidFormat("Unexpected SOI")),
            0xd9 => return Err(Error::NotFound("JPEG")),
            _ => {}
        }
        let mut length = [0; 2];
        input.read_exact(&mut length).map_err(read_error)?;
        let mut len = u16::from_be_bytes(length)
            .checked_sub(2)
            .ok_or(Error::InvalidFormat("Invalid segment length"))?;
        if code == 0xe1 && len >= 6 {
            let mut id = [0; 6];
            input.read_exact(&mut id).map_err(read_error)?;
            len -= 6;
            if id == *b"Exif\0\0" {
                let mut payload = vec![0; usize::from(len)];
                input.read_exact(&mut payload).map_err(read_error)?;
                return Ok(Some(payload));
            }
        }
        // Read through unrelated segments so they count against the budget.
        // A short segment will hit EOF at the start of the next iteration.
        std::io::copy(&mut input.by_ref().take(len.into()), &mut std::io::sink())
            .map_err(read_error)?;
        if code == 0xda {
            return Ok(None);
        }
    }
}

fn jpeg_read_error(err: std::io::Error) -> exif::Error {
    match err.kind() {
        std::io::ErrorKind::UnexpectedEof => exif::Error::InvalidFormat("Broken JPEG file"),
        _ => exif::Error::Io(err),
    }
}

/// EXIF data read from a file, before its fields are looked up.
enum ExifData {
    /// The start of a TIFF or RAW file. Its readable part counts even when the rest is damaged.
    Prefix(Vec<u8>),
    /// A JPEG's record, which must be sound as a whole.
    Record(Vec<u8>),
    Parsed(exif::Exif),
}
impl ExifData {
    fn parse(self) -> Result<exif::Exif, exif::Error> {
        let mut reader = exif::Reader::new();
        match self {
            Self::Prefix(bytes) => reader
                .continue_on_error(true)
                .read_raw(bytes)
                .or_else(|e| e.distill_partial_result(|_| {})),
            Self::Record(bytes) => reader.read_raw(bytes),
            Self::Parsed(exif) => Ok(exif),
        }
    }
}

/// `None` for a file without EXIF data, or a RAW file with an unknown structure.
fn known_exif<T>(path: &Path, parsed: Result<T, exif::Error>) -> Result<Option<T>> {
    match parsed {
        Ok(exif) => Ok(Some(exif)),
        Err(exif::Error::NotFound(_)) => Ok(None),
        Err(exif::Error::InvalidFormat(_)) if is_raw(path) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn read_exif_from(
    path: &Path,
    file: &mut (impl Read + Seek),
) -> Result<Option<exif::Exif>> {
    match read_exif_data(path, file)? {
        Some(data) => known_exif(path, data.parse()),
        None => Ok(None),
    }
}

/// The metadata version of a row with nothing but the EXIF fields of its own file. The indexer
/// reads files again unless those are all that it would store.
pub(crate) fn exif_version(photo: &Photo, sensor: Option<(u32, u32)>) -> u32 {
    let format = still_format(&photo.path);
    let complete = matches!(format, Some("JPEG" | "RAW"))
        && photo.width > 0
        && photo.height > 0
        && photo.orientation > 0
        && sensor.is_none_or(|size| size == (photo.width, photo.height));
    if complete { METADATA_VERSION } else { 0 }
}

/// Copies the EXIF fields of a file to `photo`. Returns `None` when it has none.
pub(crate) fn exif_into(
    path: &Path,
    file: &mut (impl Read + Seek),
    photo: &mut Photo,
    raw: bool,
) -> Result<Option<ExifExtra>> {
    let Some(data) = read_exif_data(path, file)? else {
        return Ok(None);
    };
    let read = match &data {
        ExifData::Prefix(bytes) => crate::kernels::ingest::apply_exif(photo, bytes, true, raw),
        ExifData::Record(bytes) => crate::kernels::ingest::apply_exif(photo, bytes, false, raw),
        ExifData::Parsed(_) => None,
    };
    if read.is_some() {
        return Ok(read);
    }
    let Some(exif) = known_exif(path, data.parse())? else {
        return Ok(None);
    };
    apply_exif(photo, &exif);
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
    Ok(Some(ExifExtra {
        make: text(exif::Tag::Make),
        serial: text(exif::Tag::BodySerialNumber),
        sensor: raw.then(|| raw_sensor_dimensions(exif.buf())).flatten(),
    }))
}

fn read_exif_data(path: &Path, file: &mut (impl Read + Seek)) -> Result<Option<ExifData>> {
    let ext = extension(path);
    if ext == "bmp" || crate::jxl::is_jxl(path) {
        return Ok(None);
    }
    // The initial read usually contains the entire JPEG EXIF segment.
    // Other containers retain their four-byte probe and their own limits.
    let mut page;
    let mut signature = [0; 4];
    let probe: &mut [u8] = if matches!(ext.as_str(), "jpg" | "jpeg") {
        page = [0; 8192];
        &mut page
    } else {
        &mut signature
    };
    let n = file.read(probe)?;
    let prefix = &probe[..n];
    let Some(&magic) = prefix.first_chunk::<4>() else {
        return Ok(None);
    };
    // The EXIF reader supports Classic TIFF only. BigTIFF dimensions and
    // orientation are read by the bounded first-IFD inspector instead.
    if magic == [b'I', b'I', 43, 0] || magic == [b'M', b'M', 0, 43] {
        return Ok(None);
    }
    let data = if magic == [b'I', b'I', 42, 0] || magic == [b'M', b'M', 0, 42] {
        // Start with one page and extend sequentially only to referenced IFDs
        // and tag values. Keep the old 256 KiB ceiling and partial EXIF behavior.
        // A TIFF with a JPEG extension may already have supplied IFD data.
        let prefix = read_tiff_prefix(&mut prefix[4..].chain(file), magic)?;
        Ok(ExifData::Prefix(prefix))
    } else if magic.starts_with(&[0xff, 0xd8]) {
        // Retain the first marker from the format probe without reopening or
        // rewinding the file. Include the probe itself in the read budget.
        let mut tail = MetadataReader {
            file,
            remaining: METADATA_READ_LIMIT - n,
        };
        let start = &prefix[2..];
        if let Some((from, len)) = crate::kernels::ingest::jpeg_exif_at(start) {
            let known = &start[from..start.len().min(from + len)];
            let mut record = vec![0; len];
            record[..known.len()].copy_from_slice(known);
            tail.read_exact(&mut record[known.len()..])
                .map(|()| ExifData::Record(record))
                .map_err(jpeg_read_error)
        } else {
            jpeg_exif(start.chain(BufReader::new(tail))).map(ExifData::Record)
        }
    } else {
        file.seek(SeekFrom::Start(0))?;
        exif::Reader::new()
            .read_from_container(&mut BufReader::new(MetadataReader {
                file,
                remaining: METADATA_READ_LIMIT,
            }))
            .map(ExifData::Parsed)
    };
    known_exif(path, data)
}
const TIFF_PREFIX_LIMIT: usize = 256 * 1024;
fn extend_tiff_prefix(
    file: &mut impl Read,
    bytes: &mut Vec<u8>,
    end: usize,
) -> std::io::Result<()> {
    // For a short final page the requested tag may already be present.
    // Rounding first would issue another EOF read for every such tag.
    if end <= bytes.len() {
        return Ok(());
    }
    let end = end.saturating_add(4095).min(TIFF_PREFIX_LIMIT) & !4095;
    if end > bytes.len() {
        file.take((end - bytes.len()) as u64).read_to_end(bytes)?;
    }
    Ok(())
}
fn read_tiff_prefix(file: &mut impl Read, magic: [u8; 4]) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(4096);
    bytes.extend_from_slice(&magic);
    extend_tiff_prefix(file, &mut bytes, 4096)?;
    let mut at_end = bytes.len() < 4096;
    // The kernel starts over for every page. Cameras need a few; the walk below
    // keeps its place in a file made to need many.
    for _ in 0..8 {
        let Some(need) = crate::kernels::ingest::tiff_prefix(&bytes, at_end) else {
            break;
        };
        let Some(need) = need else {
            return Ok(bytes);
        };
        extend_tiff_prefix(file, &mut bytes, need)?;
        at_end = bytes.len() < need;
    }
    let little = magic[0] == b'I';
    let word = |data: &[u8], at: usize| -> Option<usize> {
        let value = data.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(value)
        } else {
            u16::from_be_bytes(value)
        } as usize)
    };
    let long = |data: &[u8], at: usize| -> Option<usize> {
        let value = data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(value)
        } else {
            u32::from_be_bytes(value)
        } as usize)
    };
    let mut pending = vec![long(&bytes, 4).unwrap_or(0)];
    let mut visited = HashSet::new();
    while let Some(offset) = pending.pop() {
        if offset == 0 || offset >= TIFF_PREFIX_LIMIT || !visited.insert(offset) {
            continue;
        }
        // Unusual/malicious chains retain the old bounded-prefix fallback.
        if visited.len() > 64 {
            extend_tiff_prefix(file, &mut bytes, TIFF_PREFIX_LIMIT)?;
            break;
        }
        extend_tiff_prefix(file, &mut bytes, offset + 2)?;
        let Some(count) = word(&bytes, offset) else {
            continue;
        };
        let end = offset + 2 + count * 12;
        extend_tiff_prefix(file, &mut bytes, end + 4)?;
        if let Some(next) = long(&bytes, end) {
            pending.push(next);
        }
        for index in 0..count {
            let at = offset + 2 + index * 12;
            if at + 12 > bytes.len() {
                break;
            }
            let tag = word(&bytes, at).unwrap();
            let kind = word(&bytes, at + 2).unwrap();
            let count = long(&bytes, at + 4).unwrap();
            let unit = match kind {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => 0,
            };
            // TIFF counts are u32; use u64 for 32-bit targets and bad offsets.
            let size = count as u64 * unit as u64;
            let value_at = if size > 4 {
                long(&bytes, at + 8).unwrap()
            } else {
                at + 8
            };
            if size > 4 {
                let required = (value_at as u64 + size).min(TIFF_PREFIX_LIMIT as u64) as usize;
                extend_tiff_prefix(file, &mut bytes, required)?;
            }
            if matches!(tag, 34665 | 34853 | 40965) && count > 0 {
                let child = match kind {
                    1 => bytes.get(value_at).map(|v| usize::from(*v)),
                    3 => word(&bytes, value_at),
                    4 => long(&bytes, value_at),
                    _ => None,
                };
                if let Some(child) = child {
                    pending.push(child);
                }
            } else if tag == 330 && matches!(kind, 4 | 13) && count <= 32 {
                for child in 0..count {
                    if let Some(child) = value_at
                        .checked_add(child * 4)
                        .and_then(|at| long(&bytes, at))
                    {
                        pending.push(child);
                    }
                }
            }
        }
    }
    Ok(bytes)
}
struct MetadataReader<'a, R> {
    file: &'a mut R,
    remaining: usize,
}
impl<R: Read> Read for MetadataReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            return Err(std::io::Error::other(
                "EXIF metadata read exceeded 2 MiB safety limit",
            ));
        }
        let length = buffer.len().min(self.remaining);
        let n = self.file.read(&mut buffer[..length])?;
        self.remaining -= n;
        Ok(n)
    }
}
impl<R: Seek> Seek for MetadataReader<'_, R> {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(position)
    }
}
pub(crate) fn apply_exif(photo: &mut Photo, exif: &exif::Exif) {
    use exif::{In, Tag, Value};
    let field = |tag| exif.get_field(tag, In::PRIMARY);
    let number = |tag| field(tag).and_then(|f| f.value.get_uint(0));
    let rational = |tag| {
        field(tag).and_then(|f| match &f.value {
            Value::Rational(v) => v.first().map(|r| r.to_f64()),
            _ => None,
        })
    };
    let text = |tag| {
        field(tag)
            .map(|f| match &f.value {
                Value::Ascii(v) => v
                    .first()
                    .map(|v| {
                        String::from_utf8_lossy(v)
                            .trim_matches('\0')
                            .trim()
                            .to_owned()
                    })
                    .unwrap_or_default(),
                _ => f.display_value().with_unit(exif).to_string(),
            })
            .unwrap_or_default()
    };
    photo.width = number(Tag::PixelXDimension)
        .or_else(|| number(Tag::ImageWidth))
        .unwrap_or(photo.width);
    photo.height = number(Tag::PixelYDimension)
        .or_else(|| number(Tag::ImageLength))
        .unwrap_or(photo.height);
    photo.orientation = number(Tag::Orientation)
        .filter(|n| (1..=8).contains(n))
        .unwrap_or(photo.orientation);
    let model = text(Tag::Model);
    if !model.is_empty() {
        photo.camera = model;
    }
    let lens = text(Tag::LensModel);
    if !lens.is_empty() {
        photo.lens = lens;
    }
    photo.iso = number(Tag::PhotographicSensitivity).or(photo.iso);
    photo.aperture = rational(Tag::FNumber).or(photo.aperture);
    photo.focal_length = rational(Tag::FocalLength).or(photo.focal_length);
    let shutter = text(Tag::ExposureTime);
    if !shutter.is_empty() {
        photo.shutter = shutter;
    }
    let date = text(Tag::DateTimeOriginal);
    let subsec = text(Tag::SubSecTimeOriginal);
    let offset = text(Tag::OffsetTimeOriginal);
    apply_capture_time(photo, parse_capture_time(&date, &subsec, &offset), offset);
}
pub(crate) fn apply_capture_time(photo: &mut Photo, time: Option<i64>, offset: String) {
    if let Some(time) = time {
        photo.captured_at = Some(time);
        photo.captured_offset = parse_capture_offset(&offset).map(|_| offset);
        photo.capture_time_kind = if photo.captured_offset.is_some() {
            "offset"
        } else {
            "camera_local"
        }
        .into();
    }
}
pub(crate) fn parse_capture_time(date: &str, subsec: &str, offset: &str) -> Option<i64> {
    let base = chrono::NaiveDateTime::parse_from_str(date, "%Y:%m:%d %H:%M:%S").ok()?;
    let fraction: String = subsec
        .chars()
        .take_while(char::is_ascii_digit)
        .take(3)
        .collect();
    let ms = fraction.parse::<i64>().unwrap_or(0)
        * 10i64.pow(3u32.saturating_sub(fraction.len() as u32));
    let offset_seconds = parse_capture_offset(offset)
        .map(|offset| i64::from(offset.local_minus_utc()))
        .unwrap_or(0);
    Some(base.and_utc().timestamp_millis() + ms - offset_seconds * 1000)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drive {
    pub name: String,
    pub path: PathBuf,
    pub removable: bool,
    pub photo_folders: Vec<PathBuf>,
    /// Filesystem identity (`uuid:…`, else `label:…`), so the same card at
    /// another mount point is recognised.
    #[serde(default)]
    pub volume: String,
}
/// Mounted source candidates only. Indexing a Drive.path scans the whole selected drive.
pub fn discover_drives() -> Vec<Drive> {
    let mut paths: Vec<(PathBuf, bool)> = Vec::new();
    #[cfg(target_os = "linux")]
    if let Ok(mounts) = fs::read_to_string("/proc/self/mountinfo") {
        use std::sync::{Mutex, OnceLock};
        static REMOVABLE: OnceLock<Mutex<HashMap<(String, String), bool>>> = OnceLock::new();
        let mut cached = REMOVABLE
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        paths.extend(
            removable_mounts(&mounts, &mut cached, Path::new("/sys/dev/block"))
                .into_iter()
                .map(|path| (path, true)),
        );
    }
    #[cfg(target_os = "macos")]
    if let Ok(entries) = fs::read_dir("/Volumes") {
        for entry in entries.flatten() {
            // APFS system, recovery and update volumes are never photo sources.
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.')
                || matches!(
                    name.as_str(),
                    "Recovery"
                        | "Preboot"
                        | "VM"
                        | "Update"
                        | "Data"
                        | "xarts"
                        | "iSCPreboot"
                        | "Hardware"
                )
            {
                continue;
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && entry
                    .path()
                    .canonicalize()
                    .is_ok_and(|p| p != Path::new("/"))
            {
                paths.push((entry.path(), true));
            }
        }
    }
    let mut drives = Vec::new();
    let mut seen = HashSet::new();
    for (path, removable) in paths {
        if !seen.insert(path.clone()) {
            continue;
        }
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let photo_folders = [
            "DCIM", "dcim", "Pictures", "Photos", "photos", "PRIVATE", "private", "MP_ROOT",
            "mp_root",
        ]
        .iter()
        .map(|p| path.join(p))
        .filter(|p| p.is_dir())
        .collect();
        let volume = crate::ingest::volume_identity(&path);
        drives.push(Drive {
            name,
            path,
            removable,
            photo_folders,
            volume,
        });
    }
    drives.sort_by(|a, b| a.path.cmp(&b.path));
    drives
}
/// Mount ID, device number, source and mount point of the volumes on block devices.
#[cfg(target_os = "linux")]
pub(crate) fn block_mounts(mounts: &str) -> Vec<[String; 4]> {
    if let Some(rows) = crate::kernels::ingest::mounts(mounts) {
        return rows;
    }
    mounts
        .lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let source = right.split_whitespace().nth(1)?;
            let mut fields = left.split_whitespace();
            let (id, device, mount) = (fields.next()?, fields.nth(1)?, fields.nth(1)?);
            source.starts_with("/dev/").then(|| {
                let source = unescape_mount(source);
                [
                    id.to_owned(),
                    device.to_owned(),
                    source,
                    unescape_mount(mount),
                ]
            })
        })
        .collect()
}
#[cfg(target_os = "linux")]
fn removable_mounts(
    mounts: &str,
    cached: &mut HashMap<(String, String), bool>,
    sys_block: &Path,
) -> Vec<PathBuf> {
    let mut live = HashSet::new();
    let mut paths = Vec::new();
    for [id, device, source, mount] in block_mounts(mounts) {
        // Internal disks also live under /mnt, /media and /run/media. Only
        // hardware evidence should opt a volume into auto-import and eject.
        let key = (id, device);
        if *cached.entry(key.clone()).or_insert_with(|| {
            let block = sys_block.join(&key.1).canonicalize().or_else(|_| {
                // Filesystems such as Btrfs can report an anonymous device
                // number in mountinfo. Resolve the source block node instead.
                use std::os::unix::fs::MetadataExt;
                let dev = fs::metadata(&source)?.rdev();
                sys_block
                    .join(format!("{}:{}", libc::major(dev), libc::minor(dev)))
                    .canonicalize()
            });
            block.is_ok_and(|path| removable_device(&path))
        }) {
            paths.push(PathBuf::from(mount));
        }
        live.insert(key);
    }
    cached.retain(|key, _| live.contains(key));
    paths
}
#[cfg(target_os = "linux")]
fn removable_device(sys_path: &Path) -> bool {
    // A USB SSD may report removable=0. For a partition the removable
    // attribute belongs to its parent disk.
    if sys_path.components().any(|part| {
        part.as_os_str()
            .to_str()
            .and_then(|s| s.strip_prefix("usb"))
            .is_some_and(|n| n.parse::<u32>().is_ok())
    }) || sys_path
        .ancestors()
        .take(2)
        .any(|node| fs::read_to_string(node.join("removable")).is_ok_and(|s| s.trim() == "1"))
    {
        return true;
    }
    // Device mapper (e.g. an unlocked encrypted SD card) hides the bus.
    // Require every backing device to be external before offering eject.
    let Ok(entries) = fs::read_dir(sys_path.join("slaves")) else {
        return false;
    };
    let mut found = false;
    for entry in entries {
        let Ok(path) = entry.and_then(|e| e.path().canonicalize()) else {
            return false;
        };
        if !removable_device(&path) {
            return false;
        }
        found = true;
    }
    found
}
fn unescape_mount(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            out.push((bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + bytes[i + 3] - b'0');
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[test]
    fn drive_discovery_uses_backing_devices_even_under_media_mounts() {
        use std::os::unix::fs::symlink;

        let sys = tempfile::tempdir().unwrap();
        let root = sys.path();
        let block = |device: &str, dir: &str, removable: &str| {
            let node = root.join(dir);
            fs::create_dir_all(&node).unwrap();
            fs::write(node.parent().unwrap().join("removable"), removable).unwrap();
            symlink(&node, root.join(device)).unwrap();
            node
        };
        let fixed = block("259:1", "pci/nvme0n1/nvme0n1p1", "0\n");
        block("8:1", "pci/ata1/sda/sda1", "0\n");
        let usb = block("8:17", "pci/usb2/2-1/sdb/sdb1", "0\n");
        block("179:1", "pci/mmcblk0/mmcblk0p1", "1\n");
        let mapped = root.join("253:0/slaves");
        fs::create_dir_all(&mapped).unwrap();
        symlink(&usb, mapped.join("sdb1")).unwrap();
        let mounts = r"11 1 259:1 / /mnt/nvme1 rw - ext4 /dev/nvme0n1p1 rw
12 1 8:1 / /media/sata1 rw - ext4 /dev/sda1 rw
13 1 8:1 / /run/media/me/sata2 rw - ext4 /dev/sda1 rw
14 1 8:17 / /run/media/me/Photo\040SSD rw - ext4 /dev/sdb1 rw
15 1 179:1 / /cards/SD rw - vfat /dev/mmcblk0p1 rw
16 1 253:0 / /mnt/Unlocked rw - ext4 /dev/mapper/photos rw
17 1 0:23 / /media/unknown rw - ext4 /dev/shadowroom-test-missing rw
18 1 0:24 / /mnt/fake rw - tmpfs tmpfs rw";
        let mut cache = HashMap::new();
        assert_eq!(
            removable_mounts(mounts, &mut cache, root),
            ["/run/media/me/Photo SSD", "/cards/SD", "/mnt/Unlocked"].map(PathBuf::from)
        );
        // A volume mapped over both internal and external disks isn't ejectable.
        symlink(fixed, mapped.join("nvme0n1p1")).unwrap();
        assert!(removable_mounts("", &mut cache, root).is_empty());
        assert!(cache.is_empty());
        assert_eq!(
            removable_mounts(mounts, &mut cache, root),
            ["/run/media/me/Photo SSD", "/cards/SD"].map(PathBuf::from)
        );
    }

    // Run serially so /proc/self/io counts only this workload's metadata reads.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn index_performance_harness() {
        let dir = tempfile::tempdir_in(
            std::env::var_os("SHADOWROOM_INDEX_BENCH_DIR").unwrap_or_else(|| "/tmp".into()),
        )
        .unwrap();
        let raw = dir.path().join("template.nef");
        fs::write(
            &raw,
            tiff_with_metadata(
                6000,
                4000,
                "Bench camera",
                "Bench lens",
                "2024:01:01 06:30:00",
                "+05:30",
                100,
            ),
        )
        .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&raw)
            .unwrap()
            .set_len(60 * 1024 * 1024)
            .unwrap();
        let rchar = || -> u64 {
            fs::read_to_string("/proc/self/io")
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix("rchar: ").and_then(|n| n.parse().ok()))
                .unwrap()
        };
        let before = rchar();
        let started = Instant::now();
        for _ in 0..2000 {
            assert!(read_exif_bounded(&raw).unwrap().is_some());
        }
        eprintln!(
            "BENCH metadata 2000x60MiB TIFF: {:?}, rchar={}",
            started.elapsed(),
            rchar() - before
        );
        let root = dir.path().join("card");
        fs::create_dir(&root).unwrap();
        let jpeg = dir.path().join("template.jpg");
        image::RgbImage::new(32, 24).save(&jpeg).unwrap();
        for folder in 0..200 {
            let path = root.join(format!("folder{folder:03}"));
            fs::create_dir(&path).unwrap();
            for image in 0..40 {
                fs::hard_link(&raw, path.join(format!("frame{image:03}.nef"))).unwrap();
                fs::hard_link(&jpeg, path.join(format!("frame{image:03}.jpg"))).unwrap();
            }
            for item in 0..20 {
                fs::write(path.join(format!("note{item}.txt")), b"ignored").unwrap();
            }
        }
        let catalog = Catalog::open(&dir.path().join("catalog.db")).unwrap();
        for pass in 0..3 {
            let before = rchar();
            let started = Instant::now();
            let job = Indexer::start(catalog.clone(), root.clone(), IndexOptions::default());
            let receiver = job.events.clone();
            job.join().unwrap();
            let mut done = None;
            let mut events = 0;
            for event in receiver.try_iter() {
                events += 1;
                if let IndexEvent::Finished(progress) = event {
                    done = Some(progress);
                }
            }
            let done = done.expect("successful scan");
            assert_eq!(done.errors, 0);
            assert_eq!(done.scanned, 16000);
            assert_eq!(done.indexed + done.unchanged, 8000);
            eprintln!(
                "BENCH tree pass={pass}: {:?}, rchar={}, indexed={}, unchanged={}, events={events}",
                started.elapsed(),
                rchar() - before,
                done.indexed,
                done.unchanged
            );
        }
        let started = Instant::now();
        for _ in 0..100 {
            std::hint::black_box(discover_drives());
        }
        eprintln!("BENCH discovery 100 ticks: {:?}", started.elapsed());
    }
    #[test]
    fn heif_is_indexed_without_a_codec_and_raw_pairing_prefers_jpeg() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("card");
        fs::create_dir(&root).unwrap();
        for name in [
            "paired.arw",
            "paired.HEIC",
            "both.nef",
            "both.jpg",
            "both.heif",
            "alone.heic",
        ] {
            fs::write(root.join(name), b"synthetic no pixels").unwrap();
        }
        let catalog = Catalog::open(&directory.path().join("db")).unwrap();
        let options = IndexOptions {
            read_exif: false,
            ..Default::default()
        };
        Indexer::start(catalog.clone(), root.clone(), options.clone())
            .join()
            .unwrap();
        let photos = catalog.photos().unwrap();
        assert_eq!(photos.len(), 4);
        let paired = photos.iter().find(|p| p.filename == "paired.arw").unwrap();
        assert_eq!(
            paired.companion_path.as_ref().unwrap().file_name().unwrap(),
            "paired.HEIC"
        );
        let both = photos.iter().find(|p| p.filename == "both.nef").unwrap();
        assert_eq!(
            both.companion_path.as_ref().unwrap().file_name().unwrap(),
            "both.jpg"
        );
        assert!(photos.iter().any(|p| p.filename == "both.heif"));
        assert!(photos.iter().any(|p| p.filename == "alone.heic"));
        let id = paired.id;
        fs::write(root.join("paired.HEIC"), b"changed HEIF companion length").unwrap();
        Indexer::start(catalog.clone(), root.clone(), options.clone())
            .join()
            .unwrap();
        let paired = catalog
            .photos()
            .unwrap()
            .into_iter()
            .find(|p| p.id == id)
            .unwrap();
        assert_eq!(paired.companion_size_bytes, 29);
        let job = Indexer::start(catalog, root, options);
        let events = job.events.clone();
        job.join().unwrap();
        assert!(events.try_iter().any(
            |event| matches!(event,IndexEvent::Finished(p) if p.unchanged==4 && p.indexed==0)
        ));
    }
    #[test]
    fn separately_cataloged_raw_heif_ids_are_preserved() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("card");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("frame.dng"), b"raw").unwrap();
        fs::write(root.join("frame.heif"), b"heif").unwrap();
        let catalog = Catalog::open(&directory.path().join("db")).unwrap();
        Indexer::start(
            catalog.clone(),
            root.clone(),
            IndexOptions {
                read_exif: false,
                pair_raw_jpeg: false,
                ..Default::default()
            },
        )
        .join()
        .unwrap();
        let before: HashMap<_, _> = catalog
            .photos()
            .unwrap()
            .into_iter()
            .map(|p| (p.path, p.id))
            .collect();
        Indexer::start(
            catalog.clone(),
            root,
            IndexOptions {
                read_exif: false,
                ..Default::default()
            },
        )
        .join()
        .unwrap();
        let after = catalog.photos().unwrap();
        assert_eq!(after.len(), 2);
        for photo in after {
            assert_eq!(before.get(&photo.path), Some(&photo.id));
            assert!(photo.companion_path.is_none());
        }
    }
    #[test]
    fn incremental_pairing_and_hidden_skips() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("card");
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join("A.NEF"), b"raw").unwrap();
        fs::write(root.join("A.JPG"), b"jpeg").unwrap();
        fs::write(root.join(".hidden/secret.jpg"), b"hidden").unwrap();
        let c = Catalog::open(&dir.path().join("catalog.db")).unwrap();
        let options = IndexOptions {
            read_exif: false,
            ..Default::default()
        };
        Indexer::start(c.clone(), root.clone(), options.clone())
            .join()
            .unwrap();
        let photos = c.photos().unwrap();
        assert_eq!(photos.len(), 1);
        assert_eq!(
            photos[0].companion_path,
            Some(fs::canonicalize(root.join("A.JPG")).unwrap())
        );
        let job = Indexer::start(c.clone(), root, options);
        let receiver = job.events.clone();
        job.join().unwrap();
        let events: Vec<_> = receiver.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e,IndexEvent::Finished(p) if p.unchanged==1 && p.indexed==0))
        );
    }
    #[test]
    fn existing_independent_pair_keeps_both_ids_and_refreshes_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("card");
        fs::create_dir(&root).unwrap();
        let raw = root.join("frame.nef");
        let jpeg = root.join("frame.jpg");
        fs::write(&raw, b"raw").unwrap();
        fs::write(&jpeg, b"jpeg").unwrap();
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        Indexer::start(
            catalog.clone(),
            root.clone(),
            IndexOptions {
                read_exif: false,
                pair_raw_jpeg: false,
                ..Default::default()
            },
        )
        .join()
        .unwrap();
        let before: HashMap<_, _> = catalog
            .photos()
            .unwrap()
            .into_iter()
            .map(|p| (p.path, p.id))
            .collect();
        fs::write(&jpeg, b"updated jpeg bytes").unwrap();
        Indexer::start(
            catalog.clone(),
            root,
            IndexOptions {
                read_exif: false,
                ..Default::default()
            },
        )
        .join()
        .unwrap();
        let photos = catalog.photos().unwrap();
        assert_eq!(photos.len(), 2);
        for photo in photos {
            assert_eq!(before.get(&photo.path), Some(&photo.id));
            assert!(photo.companion_path.is_none());
            if photo.path == jpeg {
                assert_eq!(photo.size_bytes, 18);
            }
        }
    }
    #[test]
    fn multiple_raw_variants_share_no_companion_and_reindex_stays_incremental() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("card");
        fs::create_dir(&root).unwrap();
        for name in ["frame.nef", "frame.arw", "frame.jpg"] {
            fs::write(root.join(name), b"photo").unwrap();
        }
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        let options = IndexOptions {
            read_exif: false,
            ..Default::default()
        };
        Indexer::start(catalog.clone(), root.clone(), options.clone())
            .join()
            .unwrap();
        let photos = catalog.photos().unwrap();
        assert_eq!(photos.len(), 2);
        let owners: Vec<_> = photos
            .iter()
            .filter(|p| p.companion_path.is_some())
            .collect();
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].filename, "frame.arw");
        let job = Indexer::start(catalog, root, options);
        let events = job.events.clone();
        job.join().unwrap();
        assert!(events.try_iter().any(
            |event| matches!(event,IndexEvent::Finished(p) if p.unchanged==2 && p.indexed==0)
        ));
    }
    fn test_jpeg() -> Vec<u8> {
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes)
            .encode_image(&image::RgbImage::new(33, 23))
            .unwrap();
        bytes
    }

    fn app1(tiff: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xe1];
        bytes.extend(u16::try_from(tiff.len() + 8).unwrap().to_be_bytes());
        bytes.extend(b"Exif\0\0");
        bytes.extend(tiff);
        bytes
    }

    #[test]
    fn jpeg_marker_search_keeps_pairs_across_blocks_and_final_ff() {
        for spacing in [2, 7, 63, 64, 65, 123] {
            for end in 0usize..260 {
                let mut bytes = vec![0; end];
                for i in (0..end.saturating_sub(1)).step_by(spacing) {
                    bytes[i] = 0xff;
                }
                assert_eq!(jpeg_marker_offset(&bytes), None);
                bytes.push(0xff);
                assert_eq!(jpeg_marker_offset(&bytes), Some(end));
                bytes.extend([0xe1, 0xff, 0xd9]);
                assert_eq!(jpeg_marker_offset(&bytes), Some(end));
            }
        }
    }

    #[test]
    fn jpeg_probe_preserves_other_signatures_and_limits_header_reads() {
        let mut tiff = tiff_with_metadata(33, 23, "model", "", "2026:01:01 01:20:00", "", 100);
        let read = |name: &str, file: &mut CountReads<'_>| {
            read_exif_from(Path::new(name), file).unwrap().unwrap()
        };
        // The suffix controls the read size, while the bytes decide the format.
        let mut renamed = CountReads::new(&tiff);
        assert_eq!(read("frame.jPeG", &mut renamed).buf(), tiff);
        let mut jpeg = vec![0xff, 0xd8];
        jpeg.extend(app1(&tiff));
        assert_eq!(read("frame.orf", &mut CountReads::new(&jpeg)).buf(), tiff);

        // APP1 extends past the first page, but still precedes any scan.
        tiff.resize(10 * 1024, 0);
        jpeg.truncate(2);
        jpeg.extend(app1(&tiff));
        jpeg.resize(128 * 1024, 0);
        let mut file = CountReads::new(&jpeg);
        assert_eq!(read("frame.jpg", &mut file).buf(), tiff);
        assert!(file.bytes <= 16 * 1024);
    }

    #[test]
    fn jpeg_multiple_scans_keep_late_exif_at_refill_boundaries() {
        let tiff = tiff_with_metadata(33, 23, "late", "", "2026:01:01 01:20:00", "", 100);
        for end in [8191, 8192, 8193, 40959, 40960, 40961, 106495] {
            let mut jpeg = vec![0xff, 0xd8, 0xff, 0xda, 0, 2];
            while jpeg.len() + 2 <= end {
                jpeg.extend([0xff, 0]);
            }
            jpeg.resize(end, 0);
            jpeg.extend([0xff, 0xd0, 0xff, 0xda, 0, 2, 0xff, 0, 0xe1]);
            jpeg.extend(app1(&tiff));
            let mut file = CountReads::new(&jpeg);
            let exif = read_exif_from(Path::new("scan.jpg"), &mut file)
                .unwrap()
                .unwrap();
            assert_eq!(exif.buf(), tiff, "end {end}");
        }
    }

    #[test]
    fn jpeg_exif_matches_container_reader_across_marker_boundaries() {
        let mut jpeg = test_jpeg();
        assert_eq!(jpeg.split_off(jpeg.len() - 2), [0xff, 0xd9]);
        // Entropy stuffing, restart, padding, TEM and an unrelated APP1
        // containing marker-like bytes must not hide or impersonate EXIF.
        jpeg.extend([0xff, 0, 0xe1, 0xff, 0xd3, 0xff, 0xff, 1]);
        jpeg.extend([0xff, 0xe1, 0, 10, 0xff, 0xd9, 0xff, 0xe1, 0, 0, 0, 0]);
        let last_scan = jpeg.len();
        let tiff = tiff_with_metadata(
            33,
            23,
            "camera",
            "lens",
            "2025:01:01 12:00:00",
            "+05:30",
            200,
        );
        jpeg.extend(app1(&tiff));
        jpeg.extend([0xff, 0xd9]);
        let comparable = |parsed: Result<exif::Exif, exif::Error>| {
            parsed
                .map(|meta| meta.buf().to_vec())
                .map_err(|err| format!("{err:?}"))
        };
        for end in (4..last_scan).step_by(17).chain(last_scan..=jpeg.len()) {
            let reference = comparable(
                exif::Reader::new().read_from_container(&mut std::io::Cursor::new(&jpeg[..end])),
            );
            for size in [1, 2, 7, 127, 8192] {
                let input = BufReader::with_capacity(size, &jpeg[2..end]);
                assert_eq!(
                    comparable(jpeg_exif(input).and_then(|b| exif::Reader::new().read_raw(b))),
                    reference,
                    "end {end}, buffer {size}"
                );
            }
        }
        let mut file = CountReads::new(&jpeg);
        let metadata = read_exif_from(Path::new("late.jpg"), &mut file)
            .unwrap()
            .unwrap();
        assert_eq!(metadata.buf(), tiff);
    }

    #[test]
    fn jpeg_exif_stops_at_the_first_record_or_end_marker() {
        let tiff = tiff_with_metadata(33, 23, "first", "", "2026:01:01 01:20:00", "", 100);
        let mut data = vec![0xff, 0xd8];
        data.extend(app1(&tiff));
        data.extend(app1(b"broken"));
        data.resize(METADATA_READ_LIMIT, 0);
        let mut file = CountReads::new(&data);
        let path = Path::new("tagged.JPG");
        assert_eq!(
            read_exif_from(path, &mut file).unwrap().unwrap().buf(),
            tiff
        );
        assert_eq!(file.calls, 1);
        assert!(file.bytes <= 8192);
        data.splice(2..2, [0xff, 0xd9]);
        assert!(
            read_exif_from(path, &mut CountReads::new(&data))
                .unwrap()
                .is_none()
        );
        for truncated in [
            b"\xff\xd8\xff\xd8".as_slice(),
            b"\xff\xd8\xff\xe1\x00\x01",
            b"\xff\xd8\xff\xe0\x00\x06xx",
        ] {
            assert!(read_exif_from(path, &mut CountReads::new(truncated)).is_err());
        }
    }

    #[test]
    fn jpeg_exif_preserves_the_read_limit_including_the_probe() {
        let app = app1(b"II\x2a\0\x08\0\0\0\0\0\0\0\0\0");
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xda, 0, 2];
        bytes.resize(METADATA_READ_LIMIT - app.len(), 0);
        bytes.extend(app);
        let path = Path::new("limit.jpg");
        let mut file = CountReads::new(&bytes);
        assert!(read_exif_from(path, &mut file).unwrap().is_some());
        assert_eq!(file.bytes, METADATA_READ_LIMIT);
        assert!(file.calls <= 66, "{} reads", file.calls);

        bytes.insert(6, 0);
        let mut file = CountReads::new(&bytes);
        assert!(matches!(
            read_exif_from(path, &mut file),
            Err(err) if err.to_string().contains("2 MiB safety limit")
        ));
        assert_eq!(file.bytes, METADATA_READ_LIMIT);
    }

    struct CountReads<'a> {
        cursor: std::io::Cursor<&'a [u8]>,
        bytes: usize,
        calls: usize,
        eof_reads: usize,
    }
    impl<'a> CountReads<'a> {
        fn new(bytes: &'a [u8]) -> Self {
            Self {
                cursor: std::io::Cursor::new(bytes),
                bytes: 0,
                calls: 0,
                eof_reads: 0,
            }
        }
    }
    impl Read for CountReads<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let n = self.cursor.read(buffer)?;
            self.calls += 1;
            self.bytes += n;
            if n == 0 && !buffer.is_empty() {
                self.eof_reads += 1;
            }
            Ok(n)
        }
    }
    impl Seek for CountReads<'_> {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            self.cursor.seek(position)
        }
    }
    #[test]
    fn jpeg_dimensions_read_only_headers_and_bound_the_legacy_fallback() {
        let probe = |bytes: &[u8]| {
            let mut input = CountReads::new(bytes);
            input.cursor.set_position(37); // A preceding EXIF read moved the file.
            let result = image_dimensions_from(Path::new("frame.JpEg"), &mut input);
            (result, input.bytes)
        };
        let mut bytes = test_jpeg();
        bytes.resize(3 * METADATA_READ_LIMIT, 0);
        let (result, read) = probe(&bytes);
        assert_eq!(result.unwrap(), (33, 23));
        assert!(read <= 16 * 1024, "read {read} bytes");

        // A large multi-segment application payload can push SOF past 2 MiB.
        // Ignore embedded marker bytes and jump straight to the next segment.
        let mut large_header = vec![0xff, 0xd8];
        for _ in 0..34 {
            large_header.extend([0xff, 0xe2, 0xff, 0xff]);
            large_header.resize(large_header.len() + 65533, 0xff);
        }
        large_header.extend_from_slice(&test_jpeg()[2..]);
        let (result, read) = probe(&large_header);
        assert_eq!(result.unwrap(), (33, 23));
        assert!(read <= 512 * 1024, "read {read} bytes");

        // Preserve image's handling of reserved JPEG extension markers.
        bytes.splice(2..2, [0xff, 0xf0, 0, 4, 0, 1]);
        assert!(jpeg_decoder::Decoder::new(&bytes[..]).read_info().is_err());
        let (result, read) = probe(&bytes);
        assert_eq!(result.unwrap(), (33, 23));
        assert!(read <= 16 * 1024, "read {read} bytes");

        bytes[2..].fill(0);
        let (result, read) = probe(&bytes);
        assert!(result.is_err());
        assert!(read <= METADATA_READ_LIMIT, "read {read} bytes");
    }
    #[test]
    fn jpeg_dimensions_reject_incomplete_frame_and_scan_headers() {
        use std::io::Cursor;
        let bytes = test_jpeg();
        let scan = bytes.windows(2).position(|b| b == [0xff, 0xda]).unwrap();
        let length = u16::from_be_bytes([bytes[scan + 2], bytes[scan + 3]]) as usize;
        let header_end = scan + 2 + length;
        for len in [0, 1, 2, 12, scan, scan + 2, header_end - 1, header_end] {
            let prefix = &bytes[..len];
            let legacy =
                image::ImageReader::with_format(Cursor::new(prefix), image::ImageFormat::Jpeg)
                    .into_dimensions();
            assert_eq!(
                image_dimensions_from(Path::new("test.jpg"), &mut Cursor::new(prefix)).ok(),
                legacy.ok(),
                "prefix of {len} bytes"
            );
        }
        let mut invalid = bytes.clone();
        invalid[scan + 5] = 0xfe; // A complete SOS naming a component absent from SOF.
        assert!(
            image::ImageReader::with_format(Cursor::new(&invalid), image::ImageFormat::Jpeg)
                .into_dimensions()
                .is_err()
        );
        assert!(image_dimensions_from(Path::new("test.jpg"), &mut Cursor::new(invalid)).is_err());
    }
    #[test]
    fn adaptive_tiff_prefix_matches_full_bounded_parser() {
        fn check(bytes: &[u8]) -> usize {
            use std::io::Cursor;
            let mut input = Cursor::new(&bytes[4..]);
            let prefix = read_tiff_prefix(&mut input, bytes[..4].try_into().unwrap()).unwrap();
            assert!(prefix.len() <= TIFF_PREFIX_LIMIT);
            let parse = |bytes: Vec<u8>| {
                let mut reader = exif::Reader::new();
                reader.continue_on_error(true);
                reader
                    .read_raw(bytes)
                    .or_else(|error| error.distill_partial_result(|_| {}))
                    .map(|exif| {
                        let mut photo = Photo::default();
                        apply_exif(&mut photo, &exif);
                        (
                            serde_json::to_value(photo).unwrap(),
                            raw_sensor_dimensions(exif.buf()),
                        )
                    })
                    .ok()
            };
            assert_eq!(
                parse(prefix.clone()),
                parse(bytes[..bytes.len().min(TIFF_PREFIX_LIMIT)].to_vec())
            );
            prefix.len()
        }
        let mut bytes = tiff_with_metadata(
            6000,
            4000,
            "Camera",
            "Lens",
            "2024:01:01 06:30:00",
            "+05:30",
            100,
        );
        let mut short = CountReads::new(&bytes[4..]);
        let prefix = read_tiff_prefix(&mut short, bytes[..4].try_into().unwrap()).unwrap();
        assert_eq!(prefix, bytes);
        assert_eq!(short.eof_reads, 1, "re-read a short page for each EXIF tag");
        bytes.resize(1024 * 1024, 0);
        assert_eq!(check(&bytes), 4096);
        // Relocate the complete root IFD while keeping its tag-value offsets
        // and EXIF child pointer unchanged. This requires multiple prefix pages.
        let mut distant = bytes.clone();
        distant[4..8].copy_from_slice(&120_000u32.to_le_bytes());
        distant[120_000..120_066].copy_from_slice(&bytes[8..74]);
        assert!(check(&distant) >= 120_066);
        // Big-endian TIFF, source dimensions and an out-of-line ASCII model.
        let mut big = vec![b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 3];
        for (tag, kind, count, value) in [
            (256u16, 4u16, 1u32, 6000u32),
            (257, 4, 1, 4000),
            (272, 2, 7, 20_000),
        ] {
            big.extend(tag.to_be_bytes());
            big.extend(kind.to_be_bytes());
            big.extend(count.to_be_bytes());
            big.extend(value.to_be_bytes());
        }
        big.extend(0u32.to_be_bytes());
        big.resize(512 * 1024, 0);
        big[20_000..20_007].copy_from_slice(b"Camera\0");
        check(&big);
        // Corrupt counts, offsets, truncation and cycles retain partial tags
        // without unbounded reads, arithmetic overflow or infinite traversal.
        for pointer in [0u32, 1, 4095, 262_140, 262_144, u32::MAX] {
            let mut bad = bytes.clone();
            bad[4..8].copy_from_slice(&pointer.to_le_bytes());
            check(&bad);
        }
        let mut bad = bytes.clone();
        bad[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
        check(&bad);
        let mut cycle = bytes.clone();
        cycle[70..74].copy_from_slice(&8u32.to_le_bytes());
        check(&cycle);
        for length in [4, 7, 9, 31, 73, 100] {
            check(&bytes[..length]);
        }
    }
    #[test]
    fn raw_exif_reads_only_bounded_header() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.nef");
        let mut bytes = vec![b'I', b'I', 42, 0, 8, 0, 0, 0, 3, 0];
        for (tag, kind, value) in [(256u16, 4u16, 6000u32), (257, 4, 4000), (274, 3, 6)] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(kind.to_le_bytes());
            bytes.extend(1u32.to_le_bytes());
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(0u32.to_le_bytes());
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(&bytes).unwrap();
        file.set_len(256 * 1024 * 1024).unwrap();
        drop(file);
        let exif = read_exif_bounded(&path).unwrap().unwrap();
        assert!(exif.buf().len() <= 256 * 1024);
        let mut photo = Photo::default();
        apply_exif(&mut photo, &exif);
        assert_eq!(
            (photo.width, photo.height, photo.orientation),
            (6000, 4000, 6)
        );
        assert_eq!(fs::metadata(&path).unwrap().len(), 256 * 1024 * 1024);
    }
    fn tiff_with_metadata(
        width: u32,
        height: u32,
        model: &str,
        lens: &str,
        date: &str,
        offset: &str,
        iso: u16,
    ) -> Vec<u8> {
        fn ascii(text: &str) -> Vec<u8> {
            let mut bytes = text.as_bytes().to_vec();
            bytes.push(0);
            bytes
        }
        fn append_ifd(bytes: &mut Vec<u8>, entries: &[(u16, u16, Vec<u8>)]) -> usize {
            let start = bytes.len();
            bytes.extend((entries.len() as u16).to_le_bytes());
            bytes.resize(start + 2 + entries.len() * 12 + 4, 0);
            for (index, (tag, kind, data)) in entries.iter().enumerate() {
                let pos = start + 2 + index * 12;
                bytes[pos..pos + 2].copy_from_slice(&tag.to_le_bytes());
                bytes[pos + 2..pos + 4].copy_from_slice(&kind.to_le_bytes());
                let width = match kind {
                    3 => 2,
                    4 => 4,
                    _ => 1,
                };
                let count = data.len() / width;
                bytes[pos + 4..pos + 8].copy_from_slice(&(count as u32).to_le_bytes());
                if data.len() <= 4 {
                    bytes[pos + 8..pos + 8 + data.len()].copy_from_slice(data);
                } else {
                    let offset = bytes.len() as u32;
                    bytes[pos + 8..pos + 12].copy_from_slice(&offset.to_le_bytes());
                    bytes.extend(data);
                }
            }
            start
        }
        let mut bytes = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
        let root = append_ifd(
            &mut bytes,
            &[
                (256, 4, width.to_le_bytes().to_vec()),
                (257, 4, height.to_le_bytes().to_vec()),
                (274, 3, 6u16.to_le_bytes().to_vec()),
                (272, 2, ascii(model)),
                (34665, 4, 0u32.to_le_bytes().to_vec()),
            ],
        );
        let mut tags = vec![
            (36867, 2, ascii(date)),
            (37521, 2, ascii("125")),
            (34855, 3, iso.to_le_bytes().to_vec()),
        ];
        if !lens.is_empty() {
            tags.push((42036, 2, ascii(lens)));
        }
        if !offset.is_empty() {
            tags.push((36881, 2, ascii(offset)));
        }
        let exif = append_ifd(&mut bytes, &tags) as u32;
        let pointer = root + 2 + 4 * 12 + 8;
        bytes[pointer..pointer + 4].copy_from_slice(&exif.to_le_bytes());
        bytes
    }
    #[test]
    fn jpeg_dimensions_keep_exif_orientation_and_only_fill_missing_raw_fields() {
        let dir = tempfile::tempdir().unwrap();
        let jpeg = dir.path().join("frame.JPG");
        let raw = dir.path().join("frame.nef");
        let mut bytes = test_jpeg();
        // Put APP1 after SOF, where read_info has already returned. The EXIF
        // has orientation and a lens, but no dimensions.
        let scan = bytes.windows(2).position(|b| b == [0xff, 0xda]).unwrap();
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend(tiff_with_metadata(
            0,
            0,
            "JPEG camera",
            "JPEG lens",
            "2024:01:01 06:30:00",
            "+05:30",
            200,
        ));
        let mut app1 = vec![0xff, 0xe1];
        app1.extend(((payload.len() + 2) as u16).to_be_bytes());
        app1.extend(payload);
        bytes.splice(scan..scan, app1);
        fs::write(&jpeg, bytes).unwrap();
        let mut single = Photo {
            path: jpeg.clone(),
            ..Default::default()
        };
        read_metadata(&mut single).unwrap();
        assert_eq!(
            (single.width, single.height, single.orientation),
            (33, 23, 6)
        );
        assert_eq!(single.lens, "JPEG lens");

        for (width, height, expected) in [
            (6000, 4000, (6000, 4000)),
            (6000, 0, (6000, 23)),
            (0, 4000, (33, 4000)),
            (0, 0, (33, 23)),
        ] {
            fs::write(
                &raw,
                tiff_with_metadata(
                    width,
                    height,
                    "RAW camera",
                    "",
                    "2024:01:02 00:00:00",
                    "",
                    100,
                ),
            )
            .unwrap();
            let mut pair = Photo {
                path: raw.clone(),
                companion_path: Some(jpeg.clone()),
                ..Default::default()
            };
            read_metadata(&mut pair).unwrap();
            assert_eq!((pair.width, pair.height), expected);
            assert_eq!(pair.camera, "RAW camera");
            assert_eq!(pair.lens, "JPEG lens");
            assert_eq!(pair.iso, Some(100));
            assert_eq!(pair.capture_display(), "2024-01-02 00:00:00.125 +05:30");
        }
    }
    #[test]
    fn raw_pair_keeps_source_dimensions_camera_and_capture_time() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("card");
        fs::create_dir(&root).unwrap();
        let raw = root.join("paired.nef");
        let jpeg = root.join("paired.jpg");
        let mut file = fs::File::create(&raw).unwrap();
        file.write_all(&tiff_with_metadata(
            6000,
            4000,
            "RAW camera",
            "",
            "2024:01:01 06:30:00",
            "+05:30",
            100,
        ))
        .unwrap();
        file.set_len(256 * 1024 * 1024).unwrap();
        drop(file);
        image::RgbImage::new(1200, 800).save(&jpeg).unwrap();
        let original = fs::read(&jpeg).unwrap();
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend(tiff_with_metadata(
            1200,
            800,
            "JPEG camera",
            "JPEG lens",
            "1999:01:01 00:00:00",
            "-08:00",
            800,
        ));
        let mut paired = vec![0xff, 0xd8, 0xff, 0xe1];
        paired.extend(((payload.len() + 2) as u16).to_be_bytes());
        paired.extend(payload);
        paired.extend_from_slice(&original[2..]);
        fs::write(&jpeg, paired).unwrap();
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        Indexer::start(catalog.clone(), root.clone(), IndexOptions::default())
            .join()
            .unwrap();
        let mut photo = catalog.photos().unwrap().remove(0);
        assert_eq!((photo.width, photo.height), (6000, 4000));
        assert_eq!(photo.camera, "RAW camera");
        assert_eq!(photo.lens, "JPEG lens");
        assert_eq!(photo.iso, Some(100));
        assert_eq!(photo.captured_offset.as_deref(), Some("+05:30"));
        assert_eq!(photo.capture_time_kind, "offset");
        assert_eq!(photo.capture_display(), "2024-01-01 06:30:00.125 +05:30");
        assert_eq!(photo.orientation, 6);
        assert_eq!(photo.metadata_version, METADATA_VERSION);
        // Old extraction revisions are refreshed once even when files are unchanged.
        catalog
            .set_flag(photo.id, crate::model::Flag::Pick)
            .unwrap();
        photo.width = 1200;
        photo.metadata_version = 0;
        catalog.upsert_photos(&[photo]).unwrap();
        Indexer::start(catalog.clone(), root, IndexOptions::default())
            .join()
            .unwrap();
        let refreshed = catalog.photos().unwrap().remove(0);
        assert_eq!(refreshed.width, 6000);
        assert_eq!(refreshed.flag, crate::model::Flag::Pick);
        assert_eq!(refreshed.metadata_version, METADATA_VERSION);
    }
    #[test]
    fn raw_subifd_dimensions_are_read_from_existing_prefix() {
        let mut bytes = vec![b'I', b'I', 42, 0, 8, 0, 0, 0, 3, 0];
        for (tag, value) in [(256u16, 640u32), (257, 480), (330, 50)] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(4u16.to_le_bytes());
            bytes.extend(1u32.to_le_bytes());
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(0u32.to_le_bytes());
        assert_eq!(bytes.len(), 50);
        bytes.extend(3u16.to_le_bytes());
        for (tag, value) in [(256u16, 6048u32), (257, 4024), (262, 32803)] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(4u16.to_le_bytes());
            bytes.extend(1u32.to_le_bytes());
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(0u32.to_le_bytes());
        assert_eq!(raw_sensor_dimensions(&bytes), Some((6048, 4024)));
        bytes.truncate(52);
        assert_eq!(raw_sensor_dimensions(&bytes), None);
    }
    #[test]
    fn missing_raw_offset_uses_jpeg_offset_without_replacing_raw_clock() {
        let mut raw = Photo {
            captured_at: parse_capture_time("2024:01:01 06:30:00", "125", ""),
            capture_time_kind: "camera_local".into(),
            ..Default::default()
        };
        let jpeg = Photo {
            captured_at: Some(0),
            captured_offset: Some("+05:30".into()),
            capture_time_kind: "offset".into(),
            ..Default::default()
        };
        fill_missing_metadata(&mut raw, &jpeg);
        assert_eq!(raw.capture_display(), "2024-01-01 06:30:00.125 +05:30");
        let base = parse_capture_time("2024:01:01 00:00:00", "", "bad");
        assert_eq!(base, Some(1704067200000));
    }
    #[test]
    fn initial_scan_flushes_on_either_page_size_or_header_latency() {
        assert!(!first_page_ready(0, Duration::from_secs(5)));
        assert!(!first_page_ready(31, Duration::from_millis(49)));
        assert!(first_page_ready(32, Duration::ZERO));
        assert!(first_page_ready(1, Duration::from_millis(50)));
    }
    #[test]
    fn opening_a_folder_announces_committed_first_page_before_completion() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pictures");
        fs::create_dir(&root).unwrap();
        for n in 0..80 {
            fs::write(root.join(format!("{n:02}.jpg")), b"fixture").unwrap();
        }
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        let job = Indexer::open_folder(
            catalog.clone(),
            root,
            IndexOptions {
                read_exif: false,
                ..Default::default()
            },
        );
        let mut first = None;
        let mut last = None;
        for event in job.events.iter() {
            match event {
                IndexEvent::Progress(p) if p.indexed > 0 && first.is_none() => {
                    assert!(catalog.photos().unwrap().len() >= p.indexed as usize);
                    first = Some(p.indexed);
                }
                IndexEvent::Finished(p) => last = Some(p.indexed),
                _ => {}
            }
        }
        job.join().unwrap();
        assert!(matches!(first, Some(1..=32)));
        assert_eq!(last, Some(80));
        assert_eq!(
            catalog.sources().unwrap(),
            [dir.path().join("pictures").canonicalize().unwrap()]
        );
    }
    #[test]
    fn opening_an_empty_folder_registers_it_for_later_scans() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pictures");
        fs::create_dir(&root).unwrap();
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        let job = Indexer::open_folder(catalog.clone(), root.clone(), IndexOptions::default());
        assert!(
            job.events
                .iter()
                .any(|e| matches!(e, IndexEvent::Finished(_)))
        );
        job.join().unwrap();
        assert_eq!(catalog.sources().unwrap(), [root.canonicalize().unwrap()]);
        assert!(catalog.photos().unwrap().is_empty());
    }
    #[test]
    fn cancellation_emits_terminal_event() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("card");
        fs::create_dir(&root).unwrap();
        let c = Catalog::open(&dir.path().join("db")).unwrap();
        let (sender, receiver) = crossbeam_channel::unbounded();
        let cancelled = AtomicBool::new(true);
        scan(
            &c,
            &root,
            &IndexOptions::default(),
            Cancel {
                own: &cancelled,
                external: None,
            },
            &sender,
            false,
        )
        .unwrap();
        assert!(matches!(
            receiver.try_recv().unwrap(),
            IndexEvent::Cancelled(_)
        ));
    }
    #[test]
    fn capture_fraction_and_offset() {
        assert_eq!(
            parse_capture_time("2024:01:01 01:00:00", "5", "+01:00"),
            Some(1704067200500)
        );
        assert_eq!(unescape_mount("/media/My\\040Card"), "/media/My Card");
    }
    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(dir.path().join("outside.jpg"), b"outside").unwrap();
        symlink(dir.path().join("outside.jpg"), root.join("linked.jpg")).unwrap();
        let c = Catalog::open(&dir.path().join("c.db")).unwrap();
        Indexer::start(
            c.clone(),
            root,
            IndexOptions {
                read_exif: false,
                ..Default::default()
            },
        )
        .join()
        .unwrap();
        assert!(c.photos().unwrap().is_empty());
    }
}
