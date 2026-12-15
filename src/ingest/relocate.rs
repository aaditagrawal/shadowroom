//! Reconnect a missing verified import to a file moved within its original
//! library. Import receipts are immutable. Only resolved paths are cached.
use super::{
    Control, IngestGroup, copy,
    store::{FileRecord, ImportRecord, SeenRecord},
};
use crate::{catalog::Catalog, duplicates::fingerprint};
use anyhow::Result;
use rusqlite::params;
use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    ffi::OsStr,
    fs,
    hash::{Hash, Hasher},
    path::{Component, Path, PathBuf},
};
use walkdir::WalkDir;

#[cfg(test)]
thread_local! {
    /// Fallback walks and member reads performed on this scanner thread.
    pub(super) static WORK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

/// Shared by all missing groups in a scan, never held across scans.
pub(super) struct Search<'a> {
    sources: &'a [PathBuf],
    control: &'a Control,
    trees: HashMap<PathBuf, Tree>,
    last: HashMap<PathBuf, PathBuf>,
    resolved: Vec<(i64, PathBuf, String)>,
}

impl<'a> Search<'a> {
    pub(super) fn new(sources: &'a [PathBuf], control: &'a Control) -> Self {
        Self {
            sources,
            control,
            trees: HashMap::new(),
            last: HashMap::new(),
            resolved: Vec::new(),
        }
    }

    /// One commit for the entire scan. No filesystem work under the DB lock.
    pub(super) fn save(self, catalog: &Catalog) -> Result<()> {
        if self.resolved.is_empty() {
            return Ok(());
        }
        self.control.checkpoint()?;
        let mut db = catalog
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = db.transaction()?;
        {
            let mut write = tx.prepare_cached(
                "INSERT INTO ingest_locations(record_id,path,fingerprint) VALUES(?1,?2,?3)
                 ON CONFLICT(record_id) DO UPDATE SET path=excluded.path,fingerprint=excluded.fingerprint",
            )?;
            for (id, path, stamp) in self.resolved {
                write.execute(params![id, path.to_string_lossy(), stamp])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

fn eligible(component: &OsStr) -> bool {
    let s = component.as_encoded_bytes();
    !s.starts_with(b".")
        && !s.eq_ignore_ascii_case(b"$RECYCLE.BIN")
        && !s.eq_ignore_ascii_case(b"System Volume Information")
}

fn name_key(name: &OsStr) -> u64 {
    let mut h = DefaultHasher::new();
    name.hash(&mut h);
    h.finish()
}

/// A compact fallback for locations the catalog has not indexed yet. Keep
/// each directory once, plus a name hash and directory number per entry.
/// A hash collision only proposes an extra directory. The name, length and
/// BLAKE3 checks below must still pass. Never open unrelated media.
struct Tree {
    folders: Vec<PathBuf>,
    names: Vec<(u64, usize)>,
}

impl Tree {
    fn read(root: &Path, sources: &[PathBuf], control: &Control) -> Result<Self> {
        #[cfg(test)]
        WORK.set((WORK.get().0 + 1, WORK.get().1));
        let mut folders = Vec::new();
        let mut names = Vec::new();
        let mut parents = Vec::new();
        let entries = WalkDir::new(root)
            .follow_root_links(false)
            .same_file_system(true)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0
                    || (eligible(e.file_name())
                        && (!e.file_type().is_dir() || !sources.iter().any(|s| s == e.path())))
            });
        for (n, entry) in entries.enumerate() {
            if n % 128 == 0 {
                control.checkpoint()?;
            }
            let Ok(entry) = entry else { continue };
            if entry.file_type().is_dir() {
                parents.truncate(entry.depth());
                parents.push(folders.len());
                folders.push(entry.into_path());
            } else if entry.file_type().is_file() && entry.depth() > 0 {
                if let Some(&parent) = parents.get(entry.depth() - 1) {
                    names.push((name_key(entry.file_name()), parent));
                }
            }
        }
        names.sort_unstable();
        Ok(Self { folders, names })
    }

    fn candidates<'a>(&'a self, name: &'a OsStr) -> impl Iterator<Item = PathBuf> + 'a {
        let key = name_key(name);
        let start = self.names.partition_point(|&(k, _)| k < key);
        self.names[start..]
            .iter()
            .take_while(move |&&(k, _)| k == key)
            .map(move |&(_, n)| self.folders[n].join(name))
    }
}

fn library_root(file: &FileRecord) -> Option<&Path> {
    let path = file.destinations.first()?;
    if !path.is_absolute()
        || !path.ends_with(&file.relative)
        || file.relative.as_os_str().is_empty()
        || !file
            .relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let root = path.ancestors().nth(file.relative.components().count())?;
    root.parent().map(|_| root)
}

struct Moved<'a> {
    root: &'a Path,
    source: &'a Path,
    primary: &'a FileRecord,
    companion: Option<&'a FileRecord>,
}

impl Moved<'_> {
    fn members<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = (&'a FileRecord, PathBuf)> {
        std::iter::once((self.primary, path.to_path_buf())).chain(self.companion.into_iter().map(
            move |file| {
                (
                    file,
                    path.with_file_name(file.relative.file_name().unwrap()),
                )
            },
        ))
    }

    fn stamp(&self, path: &Path, sources: &[PathBuf]) -> Option<String> {
        if path == self.source
            || path.file_name() != self.primary.relative.file_name()
            || sources.iter().any(|s| path.starts_with(s))
            || !path
                .strip_prefix(self.root)
                .ok()?
                .components()
                .all(|part| matches!(part, Component::Normal(s) if eligible(s)))
        {
            return None;
        }
        let mut stamp = String::new();
        for (file, member) in self.members(path) {
            let metadata = fs::symlink_metadata(&member).ok()?;
            if !metadata.is_file() || metadata.len() != file.size {
                return None;
            }
            stamp.push_str(&fingerprint(&metadata).ok()?);
            stamp.push('|');
        }
        // Destination roots are canonical at import. Refuse any new alias
        // in the parent chain, including one pointing outside the library.
        let parent = path.parent()?;
        (parent.canonicalize().ok()? == parent).then_some(stamp)
    }

    fn verify(
        &self,
        path: &Path,
        sources: &[PathBuf],
        control: &Control,
    ) -> Result<Option<String>> {
        control.checkpoint()?;
        let Some(stamp) = self.stamp(path, sources) else {
            return Ok(None);
        };
        for (file, member) in self.members(path) {
            let Ok(expected) = blake3::Hash::from_hex(&file.blake3) else {
                return Ok(None);
            };
            #[cfg(test)]
            WORK.set((WORK.get().0, WORK.get().1 + 1));
            if copy::verify_interruptible(&member, file.size, &expected, control).is_err() {
                control.checkpoint()?;
                return Ok(None);
            }
        }
        // Do not cache a path replaced while its data was being checked.
        Ok(self.stamp(path, sources).filter(|after| after == &stamp))
    }
}

/// Ordinary history lookups and verified-copy retries can use a cached
/// location, but only a scan or refresh may initiate a library search.
pub(super) fn find(
    catalog: &Catalog,
    seen: &SeenRecord,
    group: &IngestGroup,
    search: Option<&mut Search<'_>>,
) -> Result<Option<PathBuf>> {
    let (data, cached) = {
        let db = catalog
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        db.prepare_cached(
            "SELECT l.data,m.path,m.fingerprint FROM ingest_log l
             LEFT JOIN ingest_locations m ON m.record_id=l.id WHERE l.id=?1",
        )?
        .query_row([seen.record_id], |row| {
            let path: Option<String> = row.get(1)?;
            let stamp: Option<String> = row.get(2)?;
            Ok((row.get::<_, String>(0)?, path.zip(stamp)))
        })?
    };
    let record: ImportRecord = serde_json::from_str(&data)?;
    let Some(primary) = record.files.first() else {
        return Ok(None);
    };
    let Some(root) = library_root(primary) else {
        return Ok(None);
    };
    let Some(old) = primary
        .destinations
        .first()
        .filter(|p| Some(*p) == seen.destination.as_ref())
    else {
        return Ok(None);
    };
    let Some(name) = old.file_name() else {
        return Ok(None);
    };
    let companion = record.files.get(1).filter(|file| {
        file.relative
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"))
    });
    let moved = Moved {
        root,
        primary,
        companion,
        source: &group.primary.path,
    };
    let sources = search.as_ref().map_or(&[][..], |s| s.sources);
    if let Some((path, stamp)) = cached {
        let path = PathBuf::from(path);
        if moved.stamp(&path, sources).as_ref() == Some(&stamp) {
            return Ok(Some(path));
        }
    }
    let Some(search) = search else {
        return Ok(None);
    };
    if sources.iter().any(|s| root.starts_with(s)) || !root.canonicalize().is_ok_and(|p| p == root)
    {
        return Ok(None);
    }
    let previous = old.parent().unwrap();
    let sibling = search.last.get(previous).map(|parent| parent.join(name));
    let mut tried = std::collections::HashSet::new();
    let mut check = |path: PathBuf| -> Result<Option<PathBuf>> {
        if path != *old
            && tried.insert(path.clone())
            && let Some(stamp) = moved.verify(&path, sources, search.control)?
        {
            search
                .last
                .insert(previous.to_path_buf(), path.parent().unwrap().to_path_buf());
            search.resolved.push((seen.record_id, path.clone(), stamp));
            return Ok(Some(path));
        }
        Ok(None)
    };
    if let Some(path) = sibling
        && let Some(path) = check(path)?
    {
        return Ok(Some(path));
    }
    // Prefer the existing basename index when Catalog has seen the new
    // folder. Dropping the connection before I/O also keeps culling responsive.
    let indexed = {
        let db = catalog
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        db.prepare_cached(&crate::folders::RENAME_CANDIDATES)?
            .query_map(
                params![
                    primary.size as i64,
                    primary.mtime_ns / 1_000_000,
                    name.to_string_lossy()
                ],
                |row| row.get::<_, String>(1),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for path in indexed {
        if let Some(path) = check(PathBuf::from(path))? {
            return Ok(Some(path));
        }
    }
    let tree = match search.trees.entry(root.into()) {
        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(Tree::read(root, sources, search.control)?)
        }
    };
    for path in tree.candidates(name) {
        if let Some(path) = check(path)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Retain the archival receipt and every backup path. The normal retry
/// verifier checks each source, companion, sidecar and backup at copy time.
pub(super) fn use_location(record: &mut ImportRecord, path: &Path) {
    let Some(old) = record.destinations.first() else {
        return;
    };
    if old == path {
        return;
    }
    let Some(parent) = path.parent() else { return };
    let Some(previous) = old.parent().map(Path::to_owned) else {
        return;
    };
    for target in record.destinations.iter_mut().chain(
        record
            .files
            .iter_mut()
            .filter_map(|f| f.destinations.first_mut()),
    ) {
        if target.parent() == Some(&previous)
            && let Some(name) = target.file_name()
        {
            *target = parent.join(name);
        }
    }
}
