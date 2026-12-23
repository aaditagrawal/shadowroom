//! Optional exact check of a frozen Import scan. The card is streamed once.
//! Receipts and cached fingerprints can narrow the search, but a match always
//! requires reading a distinct, complete, currently available copy.
use super::{CHUNK, SAMPLE, Source, fingerprint, stopped};
use crate::{
    ingest::{IngestGroup, Scan, SourceFile},
    kernels::files as kernel,
};
use anyhow::{Context, Result, ensure};
use blake3::Hash;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant, UNIX_EPOCH},
};

#[derive(Clone, Debug, Default)]
pub struct Progress {
    /// Counts restart when moving from source groups to library candidates.
    pub checked: usize,
    pub total: usize,
    pub bytes_read: u64,
    pub comparing: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub matches: HashMap<usize, PathBuf>,
    pub uncertain: HashMap<usize, String>,
    /// Source still groups attempted, including unreadable groups.
    pub checked: usize,
    /// Inaccessible or changed local candidates, independent of card count.
    pub unavailable: usize,
    /// One explanation per candidate path, even if a sidecar and the
    /// original both failed. A candidate need not match any source photo.
    pub skipped: BTreeMap<PathBuf, SkippedCopy>,
    pub bytes_read: u64,
}

#[derive(Clone, Debug)]
pub struct SkippedCopy {
    pub origin: &'static str,
    /// The affected companion, sidecar or folder, if different from the key.
    pub related: Option<PathBuf>,
    pub reason: String,
}

fn read_problem(error: &anyhow::Error) -> String {
    use std::io::ErrorKind;
    match error.downcast_ref::<std::io::Error>() {
        Some(e) if e.kind() == ErrorKind::NotFound => "Path not found".into(),
        Some(e) if e.kind() == ErrorKind::PermissionDenied => "Permission denied".into(),
        Some(e) => e.to_string(),
        None => error.to_string(),
    }
}

impl Report {
    fn skip(&mut self, target: &Target, path: &Path, reason: impl Into<String>) {
        self.skipped
            .entry(target.path.clone())
            .or_insert_with(|| SkippedCopy {
                origin: match (target.catalog_id, target.receipt) {
                    (Some(_), Some(_)) => "Catalog and import history",
                    (Some(_), None) => "Catalog",
                    _ => "Import history",
                },
                related: (path != target.path).then(|| path.to_owned()),
                reason: reason.into(),
            });
        self.unavailable = self.skipped.len();
    }
}

const HISTORY: &str = "Import history exists, but a complete local copy could not be verified.";
const PARTIAL: &str = "The original matches, but a companion or sidecar is missing or different.";
const CHANGED: &str = "Files or catalog entries changed during the check. Scan again.";

struct Work<'a> {
    progress: Progress,
    send: &'a mut dyn FnMut(Progress),
    last: Instant,
    cancelled: &'a AtomicBool,
    buffer: Vec<u8>,
    roots: Vec<&'a Path>,
    #[cfg(unix)]
    card_files: HashSet<(u64, u64)>,
}

fn checkpoint(cancelled: &AtomicBool) -> Result<()> {
    ensure!(!stopped(cancelled), "Import duplicate check cancelled");
    Ok(())
}

type Prefix = (u64, Hash);

struct Digest {
    file: Source,
    hash: Hash,
    prefix: Prefix,
}

struct Wanted<'a> {
    group: &'a IngestGroup,
    /// Same order as IngestGroup::files (original, optional pair, attachments).
    files: Vec<Digest>,
}

/// A RAW can occur on several cards with different companion edits. Look
/// up the matching pair directly instead of trying every card for each copy.
struct Originals<'a> {
    prefix: Prefix,
    by_companion: HashMap<Option<Hash>, Vec<Wanted<'a>>>,
    historical: bool,
    partial: bool,
}

impl Work<'_> {
    fn tick(&mut self, force: bool) -> Result<()> {
        checkpoint(self.cancelled)?;
        if force || self.last.elapsed() >= Duration::from_millis(100) {
            (self.send)(self.progress.clone());
            self.last = Instant::now();
            checkpoint(self.cancelled)?;
        }
        Ok(())
    }

    fn on_card(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
    }

    fn snapshot(&mut self, path: &Path, card: Option<&SourceFile>) -> Result<(Source, bool)> {
        checkpoint(self.cancelled)?;
        ensure!(
            path.is_absolute()
                && self.on_card(path) == card.is_some()
                && path.canonicalize()? == path,
            "Path is indirect or overlaps the import source"
        );
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_file() && metadata.len() != 0,
            "Expected a regular, nonempty file"
        );
        #[cfg(unix)]
        let precise = {
            use std::os::unix::fs::MetadataExt;
            let inode = (metadata.dev(), metadata.ino());
            if card.is_some() {
                self.card_files.insert(inode);
            } else {
                ensure!(
                    !self.card_files.contains(&inode),
                    "Same file as the import source"
                );
            }
            // A same-size rewrite with preserved mtime can beat coarse
            // filesystem timestamps. Ignore the hash cache on those volumes.
            metadata.ctime_nsec() % 1_000_000 != 0
        };
        #[cfg(not(unix))]
        let precise = false;
        if let Some(expected) = card {
            let ns = metadata
                .modified()?
                .duration_since(UNIX_EPOCH)
                .map_or(0, |t| t.as_nanos().min(i64::MAX as u128) as i64);
            ensure!(
                metadata.len() == expected.size && ns == expected.mtime_ns,
                "Source changed since the scan"
            );
        }
        Ok((
            Source {
                path: path.into(),
                size: metadata.len(),
                fingerprint: fingerprint(&metadata)?,
            },
            precise,
        ))
    }

    /// On the card, derive the prefix filter from the same streaming read.
    /// A cold library miss costs at most SAMPLE bytes when prefixes differ.
    fn read(
        &mut self,
        file: Source,
        allowed: Option<&HashMap<Prefix, usize>>,
    ) -> Result<Option<Digest>> {
        let mut reader = file.open()?;
        let mut hasher = blake3::Hasher::new();
        let mut remaining = file.size;
        let mut prefix = None;
        while remaining != 0 {
            self.tick(false)?;
            let limit = if prefix.is_none() && allowed.is_some() {
                SAMPLE
            } else {
                CHUNK
            };
            let len = remaining.min(limit as u64) as usize;
            let bytes = &mut self.buffer[..len];
            reader.read_exact(bytes)?;
            self.progress.bytes_read += len as u64;
            if prefix.is_none() {
                let key = (file.size, blake3::hash(&bytes[..len.min(SAMPLE)]));
                if allowed.is_some_and(|set| !set.contains_key(&key)) {
                    return Ok(None);
                }
                prefix = Some(key);
            }
            if file.size > SAMPLE as u64 {
                hasher.update(bytes);
            }
            remaining -= len as u64;
        }
        ensure!(
            fingerprint(&reader.metadata()?)? == file.fingerprint,
            "File changed while reading"
        );
        file.validate()?;
        let prefix = prefix.context("Empty file")?;
        Ok(Some(Digest {
            hash: if file.size <= SAMPLE as u64 {
                prefix.1
            } else {
                hasher.finalize()
            },
            file,
            prefix,
        }))
    }

    /// `None` when no known copy has the size of the original. Its files are
    /// opened, and known to be on the card, but not read.
    fn source<'g>(
        &mut self,
        group: &'g IngestGroup,
        sizes: Option<&HashSet<u64>>,
    ) -> Result<Option<Wanted<'g>>> {
        group.photo.require_local("Import duplicate check")?;
        let unknown = sizes.is_some_and(|sizes| !sizes.contains(&group.primary.size));
        let mut files = Vec::with_capacity(2 + group.sidecars.len());
        for member in group.files() {
            let (file, _) = self.snapshot(&member.path, Some(member))?;
            if unknown {
                // A damaged card or missing permission shows here.
                file.open()?;
            } else {
                files.push(self.read(file, None)?.context("Incomplete source")?);
            }
        }
        Ok((!unknown).then_some(Wanted { group, files }))
    }
}

/// Every size a copy can have: catalogued photos in any state, and imports
/// with a hash. A photo of another size has no match and no import history,
/// so its card files need not be read.
fn known_sizes(db: &Connection) -> rusqlite::Result<HashSet<u64>> {
    db.prepare(
        "SELECT size_bytes FROM photos WHERE source_device IS NULL
         UNION SELECT size FROM ingest_log WHERE content_hash IS NOT NULL",
    )?
    .query_map([], |row| row.get(0))?
    .collect()
}

struct Target {
    path: PathBuf,
    size: u64,
    companion: Option<PathBuf>,
    catalog_id: Option<i64>,
    receipt: Option<(i64, Hash)>,
}

fn eligible(path: &Path, work: &Work<'_>) -> bool {
    path.is_absolute() && kept_place(path) && !work.on_card(path)
}

/// Whether an absolute path avoids every Trash folder. Never trust `..`.
fn kept_place(path: &Path) -> bool {
    if let Some(kept) = kernel::kept_place(path) {
        return kept;
    }
    !path.components().any(|part| match part {
        Component::ParentDir => true,
        Component::Normal(name) => {
            let bytes = name.as_encoded_bytes();
            bytes.starts_with(b".Trash") || bytes.eq_ignore_ascii_case(b"$RECYCLE.BIN")
        }
        _ => false,
    }) && !path.ancestors().any(|dir| dir.ends_with("Trash/files"))
}

fn current_row(db: &Connection, path: &Path) -> Result<Option<(i64, Option<PathBuf>)>> {
    Ok(db
        .prepare_cached(
            "SELECT id,json_extract(data,'$.companion_path') FROM photos
        WHERE path=?1 AND source_device IS NULL AND trashed=0 AND offline=0",
        )?
        .query_row([path.to_string_lossy()], |r| {
            Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.map(PathBuf::from)))
        })
        .optional()?)
}

// Both OR terms use existing indexes: UNIQUE(path) and photos_companion.
// Keep the expression identical to the one in the partial companion index.
const BLOCKED: &str = "SELECT EXISTS(SELECT 1 FROM photos
    WHERE (path=?1 OR json_extract(data,'$.companion_path')=?1)
    AND (trashed<>0 OR offline<>0 OR source_device IS NOT NULL))";

/// An old receipt must never bypass a later decision to put the item
/// (including an independently catalogued companion) in Trash.
fn blocked(db: &Connection, path: &Path) -> Result<bool> {
    Ok(db
        .prepare_cached(BLOCKED)?
        .query_row([path.to_string_lossy()], |row| row.get(0))?)
}

impl Target {
    fn current(&self, db: &Connection) -> Result<bool> {
        if let Some(id) = self.catalog_id {
            if current_row(db, &self.path)? != Some((id, self.companion.clone())) {
                return Ok(false);
            }
        } else if let Some((id, hash)) = self.receipt {
            let live: bool = db
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM ingest_log l
                LEFT JOIN ingest_locations m ON m.record_id=l.id
                WHERE l.id=?1 AND l.content_hash=?2 AND
                (json_extract(l.destinations,'$[0]')=?3 OR m.path=?3))",
                )?
                .query_row(
                    params![id, hash.to_hex().as_str(), self.path.to_string_lossy()],
                    |row| row.get(0),
                )?;
            if !live || blocked(db, &self.path)? {
                return Ok(false);
            }
        }
        if let Some(companion) = &self.companion
            && blocked(db, companion)?
        {
            return Ok(false);
        }
        Ok(true)
    }
}

/// Only use a verified move within the receipt's original library. Never
/// substitute a backup or start a second recursive library scan.
fn moved_primary(
    original: &Path,
    relative: Option<&str>,
    moved: Option<String>,
) -> Option<PathBuf> {
    let (moved, relative) = (moved?, relative?);
    match kernel::moved_primary(original, relative, &moved) {
        Some(true) => return Some(moved.into()),
        Some(false) => return None,
        None => {}
    }
    let path = PathBuf::from(moved);
    let relative = Path::new(relative);
    if relative.as_os_str().is_empty()
        || !original.ends_with(relative)
        || !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    let root = original.ancestors().nth(relative.components().count())?;
    (root.parent().is_some() && path.starts_with(root) && path.file_name() == original.file_name())
        .then_some(path)
}

fn pair_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ["jpg", "jpeg", "heic", "heif", "hif"]
            .iter()
            .any(|x| ext.eq_ignore_ascii_case(x))
    })
}

/// Read only compact columns during the one catalog pass. History lookups use
/// the existing content_hash index. No source I/O or progress callback runs
/// while this snapshot is open.
fn candidates(
    db: &Connection,
    work: &Work<'_>,
    wanted: &mut HashMap<Hash, Originals<'_>>,
) -> Result<Vec<Target>> {
    let sizes: HashSet<_> = wanted.values().map(|original| original.prefix.0).collect();
    let mut paths = HashMap::new();
    let tx = db.unchecked_transaction()?;
    {
        let mut query = tx.prepare(
            "SELECT id,size_bytes,path FROM photos WHERE source_device IS NULL AND trashed=0 AND offline=0",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            checkpoint(work.cancelled)?;
            let size: u64 = row.get(1)?;
            if !sizes.contains(&size) {
                continue;
            }
            let path = Path::new(row.get_ref(2)?.as_str()?);
            if !eligible(path, work) {
                continue;
            }
            // Access JSON for the companion only after verifying the original.
            paths.insert(
                path.to_owned(),
                Target {
                    path: path.into(),
                    size,
                    companion: None,
                    catalog_id: Some(row.get(0)?),
                    receipt: None,
                },
            );
        }
    }
    {
        let mut query = tx.prepare("SELECT l.id,l.destinations,m.path,
            CASE WHEN m.path IS NOT NULL AND json_valid(l.data) THEN json_extract(l.data,'$.files[0].relative') END
            FROM ingest_log l LEFT JOIN ingest_locations m ON m.record_id=l.id
            WHERE l.content_hash=?1 ORDER BY l.imported_at DESC,l.id DESC")?;
        for (hash, originals) in wanted {
            checkpoint(work.cancelled)?;
            let mut rows = query.query([hash.to_hex().as_str()])?;
            while let Some(row) = rows.next()? {
                checkpoint(work.cancelled)?;
                originals.historical = true;
                let Ok(files) = serde_json::from_str::<Vec<PathBuf>>(row.get_ref(1)?.as_str()?)
                else {
                    continue;
                };
                let Some(original) = files.first() else {
                    continue;
                };
                let relative: Option<String> = row.get(3)?;
                let moved = moved_primary(original, relative.as_deref(), row.get(2)?);
                for path in std::iter::once(original).chain(moved.iter()) {
                    if !eligible(path, work) {
                        continue;
                    }
                    let receipt = Some((row.get(0)?, *hash));
                    if let Some(target) = paths.get_mut(path) {
                        if target.receipt.is_none() {
                            target.receipt = receipt;
                        }
                        continue;
                    }
                    if blocked(&tx, path)? {
                        continue;
                    }
                    let companion = files
                        .get(1)
                        .filter(|file| pair_path(file))
                        .and_then(|file| file.file_name())
                        .map(|name| path.with_file_name(name));
                    paths.insert(
                        path.clone(),
                        Target {
                            path: path.clone(),
                            size: originals.prefix.0,
                            companion,
                            catalog_id: None,
                            receipt,
                        },
                    );
                }
            }
        }
    }
    tx.commit()?;
    let mut targets: Vec<_> = paths.into_values().collect();
    // Receipts tend to succeed on the first try. Keep equal candidates in a
    // deterministic order, including catalogs with multiple identical copies.
    if let Some(order) = target_order(&targets) {
        let mut found: Vec<_> = targets.into_iter().map(Some).collect();
        return Ok(order
            .into_iter()
            .filter_map(|i| found[i as usize].take())
            .collect());
    }
    targets.sort_unstable_by(by_receipt_and_path);
    Ok(targets)
}

fn by_receipt_and_path(a: &Target, b: &Target) -> std::cmp::Ordering {
    b.receipt
        .is_some()
        .cmp(&a.receipt.is_some())
        .then_with(|| a.path.cmp(&b.path))
}

/// Positions in the order of [`by_receipt_and_path`].
fn target_order(targets: &[Target]) -> Option<Vec<u32>> {
    if targets.len() < 2 || !kernel::available() {
        return None;
    }
    let mut keys = kernel::List::with_capacity(targets.len(), targets.len() * 64);
    for target in targets {
        let class = 1 + u8::from(target.receipt.is_none());
        keys.push(&[&[class], target.path.as_os_str().as_encoded_bytes()]);
    }
    kernel::order_paths(keys)
}

fn key(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

fn attachment(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ["xmp", "aae", "thm", "wav", "mp3", "log", "lrv"]
            .iter()
            .any(|x| ext.eq_ignore_ascii_case(x))
    })
}

/// Enumerate each relevant folder at most once. A source attachment arriving
/// after Scan cannot be silently left behind. A library attachment must have
/// the same role, including the extension in a name like A.ORF.xmp.
#[derive(Default)]
struct Folder {
    attachments: HashMap<String, Option<PathBuf>>,
    added: HashSet<String>,
}
impl Folder {
    fn read(path: &Path, known: Option<&HashSet<&Path>>, cancelled: &AtomicBool) -> Result<Self> {
        let mut index = Self::default();
        for entry in fs::read_dir(path)? {
            checkpoint(cancelled)?;
            let path = entry?.path();
            if let Some(known) = known {
                if !known.contains(path.as_path())
                    && (attachment(&path) || pair_path(&path))
                    && let Some(stem) = path.file_stem()
                {
                    index.added.insert(stem.to_string_lossy().to_lowercase());
                }
            } else if attachment(&path) {
                index
                    .attachments
                    .entry(key(&path))
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(path));
            }
        }
        Ok(index)
    }
    fn unchanged(&self, group: &IngestGroup) -> bool {
        [
            group.primary.path.file_stem(),
            group.primary.path.file_name(),
            group.companion.as_ref().and_then(|f| f.path.file_name()),
        ]
        .into_iter()
        .flatten()
        .all(|name| !self.added.contains(&name.to_string_lossy().to_lowercase()))
    }
}

struct Hit<'a> {
    target: Target,
    files: Vec<Source>,
    groups: Vec<Wanted<'a>>,
}

/// A primary can be common to many cards and several edits. Open each
/// companion or sidecar of this candidate at most once, including failures.
struct Members<'a, 'b> {
    target: &'a Target,
    files: HashMap<PathBuf, Option<Digest>>,
    folders: &'a mut HashMap<PathBuf, Result<Folder, String>>,
    problem: Option<(PathBuf, String)>,
    work: &'a mut Work<'b>,
}

impl Members<'_, '_> {
    fn hash(&mut self, path: &Path) -> Option<Hash> {
        let digest = self.files.entry(path.to_path_buf()).or_insert_with(|| {
            match self
                .work
                .snapshot(path, None)
                .and_then(|(file, _)| self.work.read(file, None))
            {
                Ok(digest) => digest,
                Err(error) => {
                    self.problem
                        .get_or_insert_with(|| (path.to_owned(), read_problem(&error)));
                    None
                }
            }
        });
        digest.as_ref().map(|actual| actual.hash)
    }

    fn attachments_match(&mut self, item: &Wanted<'_>) -> bool {
        if item.group.sidecars.is_empty() {
            return true;
        }
        let Some(parent) = self.target.path.parent() else {
            return false;
        };
        let Some(stem) = self.target.path.file_stem() else {
            return false;
        };
        let mut used = HashSet::new();
        let expected = &item.files[1 + usize::from(item.group.companion.is_some())..];
        for (source, expected) in item.group.sidecars.iter().zip(expected) {
            let suffix = crate::ingest::naming::member_suffix(&source.path, item.group);
            let name = format!("{}{suffix}", stem.to_string_lossy()).to_lowercase();
            let folder = self.folders.entry(parent.to_owned()).or_insert_with(|| {
                Folder::read(parent, None, self.work.cancelled).map_err(|e| read_problem(&e))
            });
            let folder = match folder {
                Ok(folder) => folder,
                Err(reason) => {
                    self.problem
                        .get_or_insert_with(|| (parent.to_owned(), reason.clone()));
                    return false;
                }
            };
            let Some(path) = folder.attachments.get(&name).and_then(Clone::clone) else {
                return false;
            };
            if !used.insert(name) || self.hash(&path) != Some(expected.hash) {
                return false;
            }
        }
        true
    }
}

fn retire<K: Eq + std::hash::Hash>(counts: &mut HashMap<K, usize>, key: &K) {
    if let Some(count) = counts.get_mut(key) {
        *count -= 1;
        if *count == 0 {
            counts.remove(key);
        }
    }
}

fn compare<'g>(
    db: &Connection,
    work: &mut Work<'_>,
    targets: Vec<Target>,
    mut wanted: HashMap<Hash, Originals<'g>>,
    report: &mut Report,
) -> Result<Vec<Hit<'g>>> {
    let mut folders = HashMap::new();
    let mut hits = Vec::new();
    let mut prefixes = HashMap::new();
    let mut sizes = HashMap::<u64, usize>::new();
    for original in wanted.values() {
        *prefixes.entry(original.prefix).or_default() += 1;
        *sizes.entry(original.prefix.0).or_default() += 1;
    }
    let mut cached = db.prepare_cached(
        "SELECT full_hash FROM exact_hashes
        WHERE path=?1 AND fingerprint=?2 AND full_hash IS NOT NULL",
    )?;
    work.progress.comparing = true;
    work.progress.checked = 0;
    work.progress.total = targets.len();
    work.tick(true)?;
    for mut target in targets {
        work.tick(false)?;
        work.progress.checked += 1;
        if !sizes.contains_key(&target.size) {
            continue;
        }
        let (file, precise) = match work.snapshot(&target.path, None) {
            Ok(file) => file,
            Err(error) => {
                checkpoint(work.cancelled)?;
                report.skip(&target, &target.path, read_problem(&error));
                continue;
            }
        };
        if file.size != target.size {
            report.skip(
                &target,
                &target.path,
                "File size changed since it was recorded",
            );
            continue;
        }
        // Cached negatives are only useful with the *current* fingerprint.
        // Even a precise positive never substitutes for reading the copy.
        if precise {
            let previous = cached
                .query_row(
                    params![target.path.to_string_lossy(), file.fingerprint],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(hash) = previous.and_then(|s| Hash::from_hex(s).ok())
                && !wanted.contains_key(&hash)
            {
                continue;
            }
        }
        let primary = match work.read(file, Some(&prefixes)) {
            Ok(Some(primary)) => primary,
            Ok(None) => continue,
            Err(error) => {
                checkpoint(work.cancelled)?;
                report.skip(&target, &target.path, read_problem(&error));
                continue;
            }
        };
        if target.catalog_id.is_none()
            && !target.receipt.is_some_and(|(_, hash)| hash == primary.hash)
        {
            continue;
        }
        let Some(original) = wanted.get_mut(&primary.hash) else {
            continue;
        };
        original.partial = true;
        if let Some(id) = target.catalog_id {
            let Some((_, companion)) = current_row(db, &target.path)?.filter(|row| row.0 == id)
            else {
                report.skip(
                    &target,
                    &target.path,
                    "Catalog entry changed during the check",
                );
                continue;
            };
            target.companion = companion;
        }
        let mut members = Members {
            target: &target,
            files: HashMap::new(),
            problem: None,
            folders: &mut folders,
            work,
        };
        let pair = if let Some(path) = &target.companion {
            if path == &target.path
                || path.parent() != target.path.parent()
                || (original.by_companion.len() == 1 && original.by_companion.contains_key(&None))
            {
                continue;
            }
            let Some(hash) = members.hash(path) else {
                if let Some((failed, reason)) = members.problem {
                    report.skip(&target, &failed, reason);
                }
                continue;
            };
            Some(hash)
        } else {
            None
        };
        let Some(groups) = original.by_companion.remove(&pair) else {
            continue;
        };
        let mut matched = Vec::new();
        let mut missing = Vec::new();
        for item in groups {
            checkpoint(members.work.cancelled)?;
            if members.attachments_match(&item) {
                matched.push(item);
            } else {
                missing.push(item);
            }
        }
        if let Some((failed, reason)) = members.problem {
            report.skip(&target, &failed, reason);
        }
        if !missing.is_empty() {
            original.by_companion.insert(pair, missing);
        }
        if original.by_companion.is_empty() {
            wanted.remove(&primary.hash);
            retire(&mut sizes, &target.size);
            retire(&mut prefixes, &primary.prefix);
        }
        if !matched.is_empty() {
            let files = std::iter::once(primary.file)
                .chain(members.files.into_values().flatten().map(|d| d.file))
                .collect();
            hits.push(Hit {
                target,
                files,
                groups: matched,
            });
        }
    }
    work.tick(true)?;
    for original in wanted.into_values() {
        for item in original.by_companion.into_values().flatten() {
            checkpoint(work.cancelled)?;
            if original.partial {
                report.uncertain.insert(item.group.id, PARTIAL.into());
            } else if original.historical || item.group.seen.is_some() {
                report.uncertain.insert(item.group.id, HISTORY.into());
            }
        }
    }
    Ok(hits)
}

fn stable(file: &Source) -> bool {
    file.validate().is_ok() && file.path.canonicalize().is_ok_and(|path| path == file.path)
}

fn finish(
    scan: &Scan,
    db: &Connection,
    work: &Work<'_>,
    hits: Vec<Hit<'_>>,
    report: &mut Report,
) -> Result<()> {
    let known: HashSet<_> = scan
        .groups
        .iter()
        .flat_map(|g| g.files())
        .map(|s| s.path.as_path())
        .collect();
    let mut folders = HashMap::new();
    let mut pending = Vec::new();
    for hit in hits {
        checkpoint(work.cancelled)?;
        let changed = hit.files.iter().find(|file| !stable(file));
        if let Some(file) = changed {
            report.skip(
                &hit.target,
                &file.path,
                "File changed or became unavailable during the check",
            );
        }
        let mut ids = Vec::new();
        for item in hit.groups {
            checkpoint(work.cancelled)?;
            let group = item.group;
            let unchanged = group.primary.path.parent().is_some_and(|parent| {
                folders
                    .entry(parent.to_owned())
                    .or_insert_with(|| Folder::read(parent, Some(&known), work.cancelled).ok())
                    .as_ref()
                    .is_some_and(|dir| dir.unchanged(group))
            });
            if changed.is_none() && unchanged && item.files.iter().all(|d| stable(&d.file)) {
                ids.push(group.id);
            } else {
                report.uncertain.insert(group.id, CHANGED.into());
            }
        }
        if !ids.is_empty() {
            pending.push((hit.target, ids));
        }
    }
    // A catalog edit, remote identity change, or Trash during a long read
    // invalidates the proposal. No filesystem calls in this read transaction.
    let tx = db.unchecked_transaction()?;
    for (target, ids) in pending {
        checkpoint(work.cancelled)?;
        let current = target.current(&tx)?;
        if !current {
            report.skip(
                &target,
                &target.path,
                "Catalog entry or import history changed during the check",
            );
        }
        for id in ids {
            if current {
                report.uncertain.remove(&id);
                report.matches.insert(id, target.path.clone());
            } else {
                report.uncertain.insert(id, CHANGED.into());
            }
        }
    }
    tx.commit()?;
    checkpoint(work.cancelled)
}

/// Compare every still, including previously imported and unchecked groups.
/// Never write a cache, mark a photo seen, change selection, or infer a match
/// from an unavailable destination. Call on a worker, not the UI thread.
pub fn check(
    scan: &Scan,
    database: &Path,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(Progress),
) -> Result<Report> {
    let mut report = Report::default();
    let mut work = Work {
        progress: Progress {
            total: scan.groups.iter().filter(|g| g.kind == "photo").count(),
            ..Default::default()
        },
        send: &mut progress,
        last: Instant::now(),
        cancelled,
        buffer: vec![0; CHUNK],
        roots: std::iter::once(scan.source.as_path())
            .chain(scan.additional_sources.iter().map(PathBuf::as_path))
            .collect(),
        #[cfg(unix)]
        card_files: HashSet::new(),
    };
    work.tick(true)?;
    let mut wanted = HashMap::<Hash, Originals<'_>>::new();
    let mut ids = HashSet::new();
    let open = || -> Result<Connection> {
        let db = Connection::open_with_flags(
            database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .context("Open catalog for the Import duplicate check")?;
        db.busy_timeout(Duration::from_millis(100))?;
        Ok(db)
    };
    // Without the sizes every source is read.
    let known = || known_sizes(&open().ok()?).ok();
    let mut add = |work: &mut Work<'_>,
                   report: &mut Report,
                   group,
                   sizes: Option<&HashSet<u64>>|
     -> Result<bool> {
        match work.source(group, sizes) {
            Ok(Some(item)) => {
                let primary = &item.files[0];
                let pair = item.group.companion.as_ref().map(|_| item.files[1].hash);
                let original = wanted.entry(primary.hash).or_insert_with(|| Originals {
                    prefix: primary.prefix,
                    by_companion: HashMap::new(),
                    historical: false,
                    partial: false,
                });
                original.by_companion.entry(pair).or_default().push(item);
            }
            Ok(None) => return Ok(false),
            Err(error) => {
                checkpoint(cancelled)?;
                report
                    .uncertain
                    .insert(group.id, format!("Cannot verify the source. {error}"));
            }
        }
        Ok(true)
    };
    let sizes = known();
    let mut unread = Vec::new();
    for group in scan.groups.iter().filter(|g| g.kind == "photo") {
        ensure!(ids.insert(group.id), "Repeated photo ID in import scan");
        if !add(&mut work, &mut report, group, sizes.as_ref())? {
            unread.push(group);
        }
        work.progress.checked += 1;
        work.tick(false)?;
    }
    report.checked = work.progress.checked;
    work.tick(true)?;
    // Reading a card takes minutes. Look again for copies that arrived since.
    let sizes = (!unread.is_empty()).then(known).flatten();
    for group in unread {
        if !add(&mut work, &mut report, group, sizes.as_ref())? && group.seen.is_some() {
            report.uncertain.insert(group.id, HISTORY.into());
        }
    }
    if !wanted.is_empty() {
        let db = open()?;
        let targets = candidates(&db, &work, &mut wanted)?;
        let hits = compare(&db, &mut work, targets, wanted, &mut report)?;
        finish(scan, &db, &work, hits, &mut report)?;
    }
    report.bytes_read = work.progress.bytes_read;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        catalog::Catalog,
        ingest::{self, Control, IngestOptions},
        model::Photo,
    };
    use std::sync::atomic::Ordering;

    use crate::kernels::files::testing;

    #[test]
    fn import_paths_match_the_rust_rules() {
        let mut rng = testing::random(14);
        let parts = [
            "/",
            "/",
            "/",
            ".",
            "..",
            "Trash",
            "files",
            ".Trash",
            ".Trash-1",
            ".trash",
            "$recycle.BIN",
            "$RECYCLE.BIN",
            "a",
            "Trash/files",
        ];
        for _ in 0..40_000 {
            let path = PathBuf::from(format!("/{}", testing::join(&mut rng, &parts, 8)));
            testing::same(|| kept_place(&path));
        }
        let parts = ["/", "/", "lib", "job", "a.jpg", "a.jpg", ".", ".."];
        let mut found = 0;
        for i in 0..60_000 {
            let relative = testing::join(&mut rng, &parts, 4);
            let root = ["", "/lib", "/lib/sub", "/"][i % 4];
            let original = match i % 3 {
                0 => format!("{root}/{}", testing::join(&mut rng, &parts, 6)),
                _ => format!("{root}/{relative}"),
            };
            let moved = match i % 5 {
                0 => testing::join(&mut rng, &parts, 6),
                1 => format!("{root}a.jpg"),
                _ => format!("{root}/{}/a.jpg", testing::join(&mut rng, &parts, 2)),
            };
            let result = testing::same(|| {
                moved_primary(Path::new(&original), Some(&relative), Some(moved.clone()))
            });
            found += usize::from(result.is_some());
        }
        assert!(found > 300, "{found}");
    }

    fn targets(rng: &mut rand::rngs::StdRng, count: usize) -> Vec<Target> {
        (0..count)
            .map(|i| Target {
                path: format!(
                    "/photos/{}/{}{i}.jpg",
                    ["2026", "2026-05", "2026 05", "2026.05", "é"]
                        [rand::Rng::random_range(rng, 0..5)],
                    testing::join(rng, &["a/", "a-/", "a b/", "A/"], 3)
                )
                .into(),
                size: 1,
                companion: None,
                catalog_id: None,
                receipt: rand::Rng::random_bool(rng, 0.2).then(|| (1, blake3::hash(b""))),
            })
            .collect()
    }

    #[test]
    fn candidate_order_matches_the_rust_order() {
        let mut rng = testing::random(15);
        for count in 0..200 {
            let mut targets = targets(&mut rng, count);
            let order = target_order(&targets);
            assert_eq!(order.is_some(), kernel::available() && count > 1);
            let Some(order) = order else { continue };
            let sorted: Vec<_> = order
                .iter()
                .map(|&i| targets[i as usize].path.clone())
                .collect();
            targets.sort_unstable_by(by_receipt_and_path);
            assert!(targets.iter().map(|t| &t.path).eq(&sorted));
            targets[count / 2].path = "/photos//unusual/./name".into();
            assert_eq!(target_order(&targets), None);
        }
    }

    #[test]
    #[ignore = "compare the kernels with Rust using --release --ignored --nocapture"]
    fn benchmark_import_kernels() {
        let path = Path::new("/home/me/Pictures/2026/2026-05-28 Harbour walk/IMG_1234.CR3");
        testing::time("kept place x1000", 500, || {
            for _ in 0..1000 {
                assert!(kept_place(std::hint::black_box(path)));
            }
        });
        let moved = "/home/me/Pictures/2026/Harbour/IMG_1234.CR3".to_owned();
        testing::time("moved primary x1000", 500, || {
            for _ in 0..1000 {
                let relative = Some("2026-05-28 Harbour walk/IMG_1234.CR3");
                std::hint::black_box(moved_primary(path, relative, Some(moved.clone()))).unwrap();
            }
        });
        for count in [1000, 100_000] {
            let mut rng = testing::random(16);
            let targets = std::cell::RefCell::new(targets(&mut rng, count));
            // Both sides include moving the candidates into place.
            testing::time(&format!("order {count} candidates"), 15, || {
                let mut all = targets.borrow_mut();
                let shuffle = all.len() / 3 + 1;
                all.rotate_left(shuffle);
                if let Some(order) = target_order(&all) {
                    let mut found: Vec<_> =
                        std::mem::take(&mut *all).into_iter().map(Some).collect();
                    all.extend(order.into_iter().filter_map(|i| found[i as usize].take()));
                } else {
                    all.sort_unstable_by(by_receipt_and_path);
                }
            });
        }
    }

    #[test]
    fn sources_of_an_unknown_size_are_checked_but_not_read() {
        let f = Fixture::new();
        fs::write(f.card.join("new.jpg"), b"never seen before").unwrap();
        fs::write(f.card.join("old.jpg"), b"photo").unwrap();
        fs::write(f.card.join("gone.jpg"), b"will disappear").unwrap();
        let copy = f.copy("copy.jpg", b"photo");
        let mut scan = f.scan();
        let id = |scan: &Scan, name: &str| {
            let group = scan.groups.iter().find(|g| g.primary.path.ends_with(name));
            group.unwrap().id
        };
        let report = f.check(&scan);
        assert_eq!(report.checked, 3);
        assert_eq!(report.bytes_read, 2 * 5);
        assert_eq!(
            report.matches,
            HashMap::from([(id(&scan, "old.jpg"), copy)])
        );
        assert!(report.uncertain.is_empty());

        // Import history and unreadable sources keep their explanations.
        let new = id(&scan, "new.jpg");
        for group in scan.groups.iter_mut().filter(|g| g.id == new) {
            group.seen = Some(crate::ingest::store::SeenRecord {
                record_id: 1,
                imported_at: 1,
                destination: None,
                job_id: String::new(),
                matched_by: "capture".into(),
            });
        }
        fs::remove_file(f.card.join("gone.jpg")).unwrap();
        let report = f.check(&scan);
        assert_eq!(report.uncertain[&new], HISTORY);
        assert!(report.uncertain[&id(&scan, "gone.jpg")].starts_with("Cannot verify the source."));
        assert_eq!(report.bytes_read, 2 * 5);

        // A file that cannot be opened is reported too. Root opens any file.
        use std::os::unix::fs::PermissionsExt;
        let locked = f.card.join("locked.jpg");
        fs::write(&locked, b"another size altogether").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&locked).is_err() {
            let scan = f.scan();
            let report = f.check(&scan);
            let locked = &report.uncertain[&id(&scan, "locked.jpg")];
            assert!(locked.starts_with("Cannot verify the source."));
        }
    }

    #[test]
    fn a_copy_that_arrives_during_the_check_is_still_found() {
        let f = Fixture::new();
        for i in 0..3 {
            fs::write(f.card.join(format!("{i}.jpg")), format!("photo {i}")).unwrap();
        }
        fs::write(f.card.join("late.jpg"), b"a photo that arrives late").unwrap();
        let scan = f.scan();
        let mut copy = None;
        let mut updates = 0;
        let report = check(&scan, f.catalog.path(), &AtomicBool::new(false), |_| {
            // The second update follows the last source.
            updates += 1;
            if updates == 2 {
                copy = Some(f.copy("late.jpg", b"a photo that arrives late"));
            }
        })
        .unwrap();
        assert!(copy.is_some());
        assert_eq!(report.matches.into_values().next(), copy);
    }

    #[test]
    fn a_hard_link_to_an_unread_source_is_not_a_copy() {
        let f = Fixture::new();
        // The companion has a known size, the original does not.
        fs::write(f.card.join("a.CR3"), b"unknown original").unwrap();
        fs::write(f.card.join("b.jpg"), b"known").unwrap();
        let link = f.library.join("link.jpg");
        fs::hard_link(f.card.join("b.jpg"), &link).unwrap();
        f.index(&link, None);
        let report = f.check(&f.scan());
        assert!(report.matches.is_empty());
        assert_eq!(
            report.skipped[&link].reason,
            "Same file as the import source"
        );
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        card: PathBuf,
        library: PathBuf,
        catalog: Catalog,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
            let card = temp.path().join("card");
            let library = temp.path().join("library");
            fs::create_dir(&card).unwrap();
            fs::create_dir(&library).unwrap();
            let catalog = Catalog::open(&temp.path().join("catalog.sqlite")).unwrap();
            Self {
                _temp: temp,
                card,
                library,
                catalog,
            }
        }
        fn scan(&self) -> Scan {
            ingest::scan(&self.card, &self.catalog, |_| {}, &Control::default()).unwrap()
        }
        fn index(&self, path: &Path, companion: Option<&Path>) {
            self.catalog
                .upsert_photos(&[Photo {
                    path: path.into(),
                    size_bytes: path.metadata().unwrap().len(),
                    companion_path: companion.map(PathBuf::from),
                    companion_size_bytes: companion.map_or(0, |p| p.metadata().unwrap().len()),
                    ..Photo::default()
                }])
                .unwrap();
        }
        fn copy(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.library.join(name);
            fs::write(&path, bytes).unwrap();
            self.index(&path, None);
            path
        }
        fn check(&self, scan: &Scan) -> Report {
            check(scan, self.catalog.path(), &AtomicBool::new(false), |_| {}).unwrap()
        }
        fn version(&self) -> i64 {
            self.catalog
                .connection
                .lock()
                .unwrap()
                .query_row("PRAGMA data_version", [], |row| row.get(0))
                .unwrap()
        }
    }

    #[test]
    fn all_stills_including_marks_and_unchecked_copies_are_checked_without_writes() {
        let f = Fixture::new();
        for name in ["one.JPG", "two.JPG"] {
            fs::write(f.card.join(name), b"photo").unwrap();
        }
        fs::write(f.card.join("three.JPG"), b"not copied yet").unwrap();
        fs::write(f.card.join("video.MOV"), b"photo").unwrap();
        f.catalog.ingest_mark_imported(&f.scan().groups).unwrap();
        let mut scan = f.scan();
        assert!(scan.groups.iter().all(|g| !g.selected && g.seen.is_some()));
        // IDs belong to the scan, not to the filtered list or source row order.
        for item in &mut scan.groups {
            item.id += 100;
        }
        let copy = f.copy("renamed.jpg", b"photo");
        let before = serde_json::to_value(&scan).unwrap();
        let version = f.version();
        let mut updates = Vec::new();
        let report = check(&scan, f.catalog.path(), &AtomicBool::new(false), |p| {
            updates.push(p)
        })
        .unwrap();
        assert_eq!(report.checked, 3);
        assert_eq!(report.matches.len(), 2);
        assert_eq!(report.uncertain.len(), 1);
        for item in &scan.groups {
            match item.photo.filename.as_str() {
                "video.MOV" => assert!(
                    !report.matches.contains_key(&item.id)
                        && !report.uncertain.contains_key(&item.id)
                ),
                "three.JPG" => assert!(report.uncertain.contains_key(&item.id)),
                _ => assert_eq!(report.matches.get(&item.id), Some(&copy)),
            }
        }
        // No copy has the size of three.JPG, so it is not read.
        assert_eq!(report.bytes_read, 3 * 5);
        assert_eq!(updates.first().unwrap().total, 3);
        assert!(updates.iter().any(|p| !p.comparing && p.checked == 3));
        let end = updates.last().unwrap();
        assert!(end.comparing && end.total == 1 && end.checked == 1);
        assert_eq!(end.bytes_read, report.bytes_read);
        assert!(
            updates
                .windows(2)
                .all(|p| p[0].bytes_read <= p[1].bytes_read)
        );
        assert_eq!(f.version(), version);
        assert_eq!(serde_json::to_value(&scan).unwrap(), before);
    }

    #[test]
    fn renamed_raw_pair_needs_every_attachment_and_a_byte_identical_companion() {
        let f = Fixture::new();
        fs::write(f.card.join("A.ORF"), b"raw").unwrap();
        fs::write(f.card.join("A.JPG"), b"jpg").unwrap();
        fs::write(f.card.join("A.ORF.xmp"), b"raw edits").unwrap();
        fs::write(f.card.join("A.XMP"), b"shared edits").unwrap();
        let scan = f.scan();
        let raw = f.library.join("renamed.orf");
        let jpeg = f.library.join("renamed.jpg");
        fs::write(&raw, b"raw").unwrap();
        fs::write(&jpeg, b"bad").unwrap();
        fs::write(f.library.join("renamed.xmp"), b"shared edits").unwrap();
        f.index(&raw, Some(&jpeg));
        let incomplete = || {
            let result = f.check(&scan);
            assert!(result.matches.is_empty());
            assert!(result.uncertain.contains_key(&0));
        };
        incomplete();
        fs::write(&jpeg, b"jpg").unwrap();
        incomplete();
        let attachment = f.library.join("renamed.orf.XMP");
        fs::write(&attachment, b"raw edits").unwrap();
        assert_eq!(f.check(&scan).matches.get(&0), Some(&raw));
        fs::write(&attachment, b"new edits").unwrap();
        incomplete();
        fs::write(&attachment, b"raw edits").unwrap();
        fs::write(&jpeg, b"bad").unwrap();
        incomplete();
        fs::remove_file(&jpeg).unwrap();
        incomplete();
        fs::write(&jpeg, b"jpg").unwrap();
        fs::remove_file(f.card.join("A.JPG")).unwrap();
        incomplete();
    }

    #[test]
    fn unpaired_card_and_paired_catalog_or_the_reverse_are_only_partial_matches() {
        let f = Fixture::new();
        let original = f.card.join("original.ORF");
        fs::write(&original, b"raw").unwrap();
        let copy = f.library.join("copy.ORF");
        let jpeg = copy.with_extension("JPG");
        fs::write(&copy, b"raw").unwrap();
        fs::write(&jpeg, b"jpeg").unwrap();
        f.index(&copy, Some(&jpeg));
        let first = f.check(&f.scan());
        assert!(first.matches.is_empty());
        assert_eq!(first.uncertain[&0], PARTIAL);
        fs::write(original.with_extension("JPG"), b"jpeg").unwrap();
        fs::remove_file(&jpeg).unwrap();
        f.index(&copy, None);
        let second = f.check(&f.scan());
        assert!(second.matches.is_empty());
        assert_eq!(second.uncertain[&0], PARTIAL);
    }

    #[test]
    fn receipt_trash_lookup_uses_both_catalog_indexes() {
        let f = Fixture::new();
        let db = f.catalog.connection.lock().unwrap();
        let plans = db
            .prepare(&format!("EXPLAIN QUERY PLAN {BLOCKED}"))
            .unwrap()
            .query_map(["/library/A.JPG"], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n");
        assert!(!plans.contains("SCAN photos"), "{plans}");
        assert!(
            plans.contains("photos_companion") && plans.matches("SEARCH photos").count() == 2,
            "{plans}"
        );
    }

    #[test]
    fn repeated_raws_match_only_their_own_jpeg_variants() {
        let f = Fixture::new();
        for name in ["one", "two", "three"] {
            fs::write(f.card.join(format!("{name}.ORF")), b"original").unwrap();
            fs::write(f.card.join(format!("{name}.JPG")), name.as_bytes()).unwrap();
        }
        for name in ["one", "two"] {
            let raw = f.library.join(format!("renamed-{name}.ORF"));
            let jpeg = raw.with_extension("JPG");
            fs::write(&raw, b"original").unwrap();
            fs::write(&jpeg, name.as_bytes()).unwrap();
            f.index(&raw, Some(&jpeg));
        }
        let scan = f.scan();
        let result = f.check(&scan);
        assert_eq!(result.matches.len(), 2);
        for group in &scan.groups {
            let name = group.primary.path.file_stem().unwrap().to_str().unwrap();
            if name == "three" {
                assert!(result.uncertain.contains_key(&group.id));
            } else {
                assert_eq!(
                    result.matches[&group.id],
                    f.library.join(format!("renamed-{name}.ORF"))
                );
            }
        }
        assert_eq!(result.bytes_read, 5 * 8 + 4 * 3 + 5);
    }

    #[test]
    fn new_source_sidecar_or_companion_after_scan_requires_review() {
        let f = Fixture::new();
        fs::write(f.card.join("A.ORF"), b"raw").unwrap();
        f.copy("copy.ORF", b"raw");
        let scan = f.scan();
        assert_eq!(f.check(&scan).matches.len(), 1);
        for name in ["A.XmP", "a.ORF.xmp", "a.wav", "a.jpeg"] {
            let path = f.card.join(name);
            fs::write(&path, b"new").unwrap();
            let report = f.check(&scan);
            assert!(report.matches.is_empty(), "{name}");
            assert!(report.uncertain.contains_key(&0), "{name}");
            fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn never_match_any_selected_root_a_hard_link_or_a_symlink() {
        let f = Fixture::new();
        let a = f.card.join("one.jpg");
        fs::write(&a, b"sample").unwrap();
        let second = f.card.with_file_name("second");
        fs::create_dir(&second).unwrap();
        let b = second.join("two.jpg");
        fs::write(&b, b"sample").unwrap();
        f.index(&a, None);
        f.index(&b, None);
        #[cfg(unix)]
        {
            let hard = f.library.join("same.jpg");
            fs::hard_link(&a, &hard).unwrap();
            f.index(&hard, None);
            let link = f.library.join("link.jpg");
            std::os::unix::fs::symlink(&a, &link).unwrap();
            f.index(&link, None);
            let parent = f.library.join("link");
            std::os::unix::fs::symlink(&second, &parent).unwrap();
            f.index(&parent.join("two.jpg"), None);
        }
        let scan = ingest::scan_folders(
            &[f.card.clone(), second],
            &f.catalog,
            |_| {},
            &Control::default(),
        )
        .unwrap();
        let report = f.check(&scan);
        assert_eq!(report.checked, 2);
        assert!(report.matches.is_empty());
        assert_eq!(report.bytes_read, 12);
    }

    #[test]
    fn skipped_library_paths_have_reasons_and_are_separate_from_source_counts() {
        let f = Fixture::new();
        fs::write(f.card.join("source.JPG"), b"photo").unwrap();
        let missing = f.copy("01-old-name.jpg", b"other");
        let resized = f.copy("02-new-size.jpg", b"other");
        let exact = f.copy("03-matching.jpg", b"photo");
        fs::remove_file(&missing).unwrap();
        fs::write(&resized, b"edited").unwrap();
        let scan = f.scan();
        let report = f.check(&scan);
        assert_eq!(report.checked, 1);
        assert_eq!(report.matches.get(&0), Some(&exact));
        assert!(report.uncertain.is_empty());
        assert_eq!(report.unavailable, 2);
        assert_eq!(report.skipped.len(), 2);
        assert_eq!(report.skipped[&missing].origin, "Catalog");
        assert_eq!(report.skipped[&missing].reason, "Path not found");
        assert!(report.skipped[&resized].reason.contains("size changed"));
        assert!(!report.skipped.contains_key(&exact));
        assert_eq!(report.bytes_read, 10);
        fs::write(missing, b"other").unwrap();
        fs::write(resized, b"other").unwrap();
        let second = f.check(&scan);
        assert!(second.skipped.is_empty());
        assert_eq!(second.unavailable, 0);
        assert_eq!(second.matches, report.matches);
    }

    #[test]
    fn missing_companion_identifies_the_failed_file_without_turning_it_into_a_match() {
        let f = Fixture::new();
        fs::write(f.card.join("source.ORF"), b"raw").unwrap();
        fs::write(f.card.join("source.JPG"), b"jpeg").unwrap();
        let raw = f.library.join("existing.ORF");
        let jpg = raw.with_extension("JPG");
        fs::write(&raw, b"raw").unwrap();
        fs::write(&jpg, b"jpeg").unwrap();
        f.index(&raw, Some(&jpg));
        fs::remove_file(&jpg).unwrap();
        let report = f.check(&f.scan());
        assert_eq!(report.checked, 1);
        assert!(report.matches.is_empty());
        assert_eq!(report.uncertain.len(), 1);
        assert_eq!(report.unavailable, 1);
        assert_eq!(report.skipped[&raw].related.as_ref(), Some(&jpg));
        assert_eq!(report.skipped[&raw].reason, "Path not found");
    }

    #[test]
    fn io_diagnostics_keep_the_underlying_cause() {
        let denied =
            anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                .context("Open copy");
        assert_eq!(read_problem(&denied), "Permission denied");
    }

    #[test]
    fn remote_trashed_and_offline_photos_never_count_as_copies() {
        let f = Fixture::new();
        fs::write(f.card.join("a.jpg"), b"sample").unwrap();
        let scan = f.scan();
        for name in ["remote.jpg", "trash.jpg", "offline.jpg"] {
            f.copy(name, b"sample");
        }
        f.catalog
            .connection
            .lock()
            .unwrap()
            .execute_batch(
                "UPDATE photos SET trashed=1 WHERE path LIKE '%/trash.jpg';
             UPDATE photos SET source_device='remote' WHERE path LIKE '%/remote.jpg';
             UPDATE photos SET offline=1 WHERE path LIKE '%/offline.jpg';",
            )
            .unwrap();
        let report = f.check(&scan);
        assert!(report.matches.is_empty());
        assert_eq!(report.bytes_read, 6);
        assert!(report.skipped.is_empty());
    }

    #[test]
    fn actual_receipt_from_another_source_can_verify_an_uncatalogued_pair_but_not_a_backup() {
        let f = Fixture::new();
        fs::write(f.card.join("old.ORF"), b"original").unwrap();
        fs::write(f.card.join("old.JPG"), b"jpeg").unwrap();
        let plan = ingest::plan(
            &f.scan(),
            IngestOptions {
                library_root: f.library.clone(),
                backup_roots: vec![f.card.with_file_name("backup")],
                folder_template: String::new(),
                file_template: "renamed-{original}".into(),
                ..Default::default()
            },
            Default::default(),
        )
        .unwrap();
        let result = ingest::execute(&plan, &f.catalog, &Control::default(), |_| {}).unwrap();
        let receipt = &result.records[0];
        let path = &receipt.destinations[0];
        let sibling = &receipt.destinations[1];
        let other = f.card.with_file_name("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("new.ORF"), b"original").unwrap();
        fs::write(other.join("new.JPG"), b"jpeg").unwrap();
        let scan = ingest::scan(&other, &f.catalog, |_| {}, &Control::default()).unwrap();
        assert!(scan.groups[0].seen.is_none());
        assert_eq!(f.check(&scan).matches.get(&0), Some(path));
        f.catalog
            .connection
            .lock()
            .unwrap()
            .execute("UPDATE photos SET trashed=1", [])
            .unwrap();
        assert!(f.check(&scan).matches.is_empty());
        f.catalog
            .connection
            .lock()
            .unwrap()
            .execute("DELETE FROM photos", [])
            .unwrap();
        assert_eq!(f.check(&scan).matches.get(&0), Some(path));
        fs::write(sibling, b"edit").unwrap();
        let report = f.check(&scan);
        assert!(report.matches.is_empty());
        assert!(report.uncertain.contains_key(&0));
        fs::write(sibling, b"jpeg").unwrap();
        let nested = f.library.join("new_job");
        fs::create_dir(&nested).unwrap();
        let moved = nested.join(path.file_name().unwrap());
        fs::rename(path, &moved).unwrap();
        fs::rename(sibling, nested.join(sibling.file_name().unwrap())).unwrap();
        // Normal Import on the original source records the verified move.
        assert_eq!(
            f.scan().groups[0]
                .seen
                .as_ref()
                .unwrap()
                .destination
                .as_ref(),
            Some(&moved)
        );
        assert_eq!(f.check(&scan).matches.get(&0), Some(&moved));
        fs::remove_file(&moved).unwrap();
        assert!(receipt.backups.iter().all(|f| f.exists()));
        let report = f.check(&scan);
        assert!(report.matches.is_empty());
        assert!(report.uncertain.contains_key(&0));
        assert_eq!(report.unavailable, 2);
        for file in [path, &moved] {
            assert_eq!(report.skipped[file].origin, "Import history");
            assert_eq!(report.skipped[file].reason, "Path not found");
        }
    }

    #[test]
    fn revalidate_after_progress_for_changes_to_card_copy_or_catalog() {
        for which in 0..4 {
            let f = Fixture::new();
            let original = f.card.join("source.JPG");
            fs::write(&original, b"photo").unwrap();
            let copy = f.copy("other.jpg", b"photo");
            let scan = f.scan();
            let mut changed = false;
            let report = check(&scan, f.catalog.path(), &AtomicBool::new(false), |p| {
                if changed || !p.comparing || p.checked != p.total {
                    return;
                }
                changed = true;
                match which {
                    0 | 1 => {
                        let path = if which == 0 { &original } else { &copy };
                        let mtime = fs::metadata(path).unwrap().modified().unwrap();
                        fs::write(path, b"other").unwrap();
                        fs::File::options()
                            .write(true)
                            .open(path)
                            .unwrap()
                            .set_modified(mtime)
                            .unwrap();
                    }
                    2 => {
                        f.catalog
                            .connection
                            .lock()
                            .unwrap()
                            .execute("UPDATE photos SET trashed=1", [])
                            .unwrap();
                    }
                    _ => fs::write(f.card.join("source.XMP"), b"added").unwrap(),
                }
            })
            .unwrap();
            assert!(changed);
            assert!(report.matches.is_empty(), "{which}");
            assert!(report.uncertain.contains_key(&0), "{which}");
        }
    }

    #[test]
    fn full_reads_are_pruned_by_size_prefix_and_cache_but_positives_are_verified() {
        let f = Fixture::new();
        let bytes = vec![0x5a; CHUNK + 123];
        fs::write(f.card.join("original.jpg"), &bytes).unwrap();
        f.copy("0-size.jpg", b"different size");
        let mut other = bytes.clone();
        other[0] = 0;
        f.copy("1-prefix.jpg", &other);
        let cached = f.copy("2-negative.jpg", &other);
        let negative = blake3::hash(&other);
        other[0] = bytes[0];
        other[SAMPLE + 1] = 0;
        let false_positive = f.copy("3-wrong-digest.jpg", &other);
        let valid = f.copy("4-real.jpg", &bytes);
        for (path, hash) in [
            (&cached, negative),
            (&false_positive, blake3::hash(&bytes)),
            (&valid, blake3::hash(&bytes)),
        ] {
            f.catalog.connection.lock().unwrap().execute(
                "INSERT INTO exact_hashes(path,fingerprint,sample,full_hash) VALUES(?1,?2,'',?3)",
                params![path.to_string_lossy(),fingerprint(&path.metadata().unwrap()).unwrap(),hash.to_hex().as_str()]).unwrap();
        }
        let report = f.check(&f.scan());
        assert_eq!(report.matches.get(&0), Some(&valid));
        #[cfg(unix)]
        let precise = {
            use std::os::unix::fs::MetadataExt;
            cached.metadata().unwrap().ctime_nsec() % 1_000_000 != 0
        };
        #[cfg(not(unix))]
        let precise = false;
        let misses = if precise { 1 } else { 2 };
        assert_eq!(
            report.bytes_read,
            (3 * bytes.len() + misses * SAMPLE) as u64
        );
    }

    #[test]
    fn cancellation_stops_before_reading_or_returning_partial_results() {
        let f = Fixture::new();
        fs::write(f.card.join("photo.jpg"), b"photo").unwrap();
        f.copy("copy.jpg", b"photo");
        let scan = f.scan();
        for phase in 0..3 {
            let stop = AtomicBool::new(phase == 0);
            let result = check(&scan, f.catalog.path(), &stop, |p| {
                if (phase == 1 && !p.comparing) || (phase == 2 && p.comparing) {
                    stop.store(true, Ordering::Release);
                }
            });
            assert!(result.unwrap_err().to_string().contains("cancelled"));
        }
    }

    #[test]
    #[ignore = "time a card of new photos with --release --ignored --nocapture"]
    fn benchmark_card_of_new_photos() {
        let f = Fixture::new();
        for i in 0..64usize {
            fs::write(
                f.card.join(format!("{i}.CR3")),
                vec![i as u8; (8 << 20) + i],
            )
            .unwrap();
        }
        for i in 0..100 {
            f.copy(&format!("{i}.jpg"), format!("copy {i}").as_bytes());
        }
        let scan = f.scan();
        for _ in 0..4 {
            let start = Instant::now();
            let report = f.check(&scan);
            assert!(report.matches.is_empty() && report.uncertain.is_empty());
            eprintln!(
                "64 new photos of 8 MiB: {} bytes read, {:?}",
                report.bytes_read,
                start.elapsed()
            );
        }
    }

    #[test]
    #[ignore = "synthetic 10k source and 100k unrelated library rows"]
    fn large_import_check_work() {
        let f = Fixture::new();
        let mut photos = Vec::new();
        for i in 0..10_000u64 {
            fs::write(f.card.join(format!("source-{i}.jpg")), i.to_le_bytes()).unwrap();
            if i % 10 == 0 {
                let path = f.library.join(format!("copy-{i}.jpg"));
                fs::write(&path, i.to_le_bytes()).unwrap();
                photos.push(Photo {
                    path,
                    size_bytes: 8,
                    ..Default::default()
                });
            }
        }
        f.catalog.upsert_photos(&photos).unwrap();
        f.catalog.connection.lock().unwrap().execute_batch(
            "WITH RECURSIVE ids(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM ids WHERE i<100000)
             INSERT INTO photos(path,size_bytes,modified_at,data) SELECT '/unavailable/'||i, 30000000+i, 0, '{}' FROM ids;"
        ).unwrap();
        let scan = f.scan();
        for _ in 0..3 {
            let start = Instant::now();
            let mut updates = 0;
            let mut candidates = 0;
            let report = check(&scan, f.catalog.path(), &AtomicBool::new(false), |p| {
                updates += 1;
                if p.comparing {
                    candidates = p.total;
                }
            })
            .unwrap();
            eprintln!(
                "10k stills, 101k catalog rows, {candidates} candidates, {updates} updates, {} bytes, {:?}",
                report.bytes_read,
                start.elapsed()
            );
            assert_eq!(
                (report.checked, report.matches.len(), report.unavailable),
                (10_000, 1000, 0)
            );
            assert_eq!(candidates, 1000);
            assert_eq!(report.bytes_read, 88_000);
        }
    }
}
