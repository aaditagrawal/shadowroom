//! Disk reconciliation for the local library: the folders on disk are the
//! source of truth and this catalog is a rebuildable cache of them.
//!
//! - [`Catalog::finish_scan`] removes rows whose files a completed scan proved
//!   gone (carrying decisions across a detected rename/move) and shows rows
//!   hidden while their folder was unavailable again.
//! - [`Catalog::set_offline`] hides rows under an unavailable (unmounted)
//!   folder without forgetting their decisions.
//! - Decisions mirror to XMP sidecars (see [`crate::sidecar`]); the `xmp_state`
//!   table remembers which sidecar version and decision were last in sync, so a
//!   sidecar edited by another application wins and a database-only decision is
//!   written out (which also migrates decisions made before sidecars existed).
use super::Catalog;
use crate::{
    model::{ColorLabel, Flag, PhotoDecision},
    sidecar,
};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, RwLock},
};

#[derive(Default)]
pub(crate) struct LibraryState {
    /// Serializes decision commits with sidecar reads/writes, so an external
    /// sidecar edit and an in-app decision cannot interleave.
    sidecar_lock: Mutex<()>,
    /// Folders where sidecars are read but never written (camera cards and
    /// other removable media).
    read_only: RwLock<Vec<PathBuf>>,
}

pub(super) fn migrate(connection: &Connection) -> Result<()> {
    let columns = connection
        .prepare("PRAGMA table_info(photos)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|c| c == "offline") {
        // Older builds ignore the column and show every row, as before.
        connection.execute_batch(
            "ALTER TABLE photos ADD COLUMN offline INTEGER NOT NULL DEFAULT 0 CHECK(offline IN (0,1));",
        )?;
    }
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS xmp_state(path TEXT PRIMARY KEY,stamp TEXT NOT NULL,decision TEXT NOT NULL);",
    )?;
    Ok(())
}

/// Path range `[root/, root0)` selecting exactly the root's descendants.
pub(crate) fn root_range(root: &Path) -> Result<(String, String)> {
    let root = root
        .to_str()
        .context("Library folder is not valid UTF-8")?
        .trim_end_matches('/');
    Ok((format!("{root}/"), format!("{root}0")))
}

fn encode(decision: &PhotoDecision) -> String {
    if let Some(text) = crate::kernels::catalog::decision_text(decision) {
        return text;
    }
    format!(
        "{}|{}|{}|{}",
        decision.rating,
        decision.flag.as_str(),
        decision.label.as_str(),
        u8::from(decision.trashed)
    )
}

fn decision_from_row(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<PhotoDecision> {
    Ok(PhotoDecision {
        id: row.get(first)?,
        rating: row.get(first + 1)?,
        flag: Flag::from(row.get_ref(first + 2)?.as_str()?),
        label: ColorLabel::from(row.get_ref(first + 3)?.as_str()?),
        trashed: row.get(first + 4)?,
    })
}

fn same_decision(a: &PhotoDecision, b: &PhotoDecision) -> bool {
    a.rating == b.rating && a.flag == b.flag && a.label == b.label && a.trashed == b.trashed
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanCleanup {
    /// Rows removed because their files no longer exist.
    pub removed: usize,
    /// Removed rows whose decisions moved to the same file at a new path.
    pub moved: usize,
    /// Rows shown again because their folder is available.
    pub restored: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SidecarSync {
    /// Decisions changed from sidecars edited outside Shadowroom.
    pub applied: usize,
    pub written: usize,
    pub failed: usize,
}

struct Work {
    path: PathBuf,
    decision: PhotoDecision,
    sidecar: Option<PathBuf>,
    state: Option<(String, String)>,
}

enum Outcome {
    Keep,
    Store {
        stamp: String,
        decision: PhotoDecision,
        wrote: bool,
    },
    Apply {
        stamp: String,
        decision: PhotoDecision,
    },
    Failed,
}

impl Catalog {
    /// Every folder indexed so far (in place, or as an import destination).
    pub fn sources(&self) -> Result<Vec<PathBuf>> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let mut statement = connection.prepare_cached("SELECT path FROM sources ORDER BY path")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        Ok(rows
            .map(|row| row.map(PathBuf::from))
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Sidecars below these folders are read but never written.
    pub fn set_sidecar_read_only(&self, folders: Vec<PathBuf>) {
        if let Ok(mut read_only) = self.library.read_only.write() {
            *read_only = folders;
        }
    }

    pub(crate) fn sidecar_guard(&self) -> Result<std::sync::MutexGuard<'_, ()>> {
        self.library
            .sidecar_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Sidecar lock poisoned"))
    }

    fn writable(&self, path: &Path) -> bool {
        self.library
            .read_only
            .read()
            .map(|folders| !folders.iter().any(|folder| path.starts_with(folder)))
            .unwrap_or(false)
    }

    /// Hide (or show) every local row under `root`, keeping its decisions.
    /// Used while a folder or drive is unavailable; returns the rows changed.
    pub fn set_offline(&self, root: &Path, offline: bool) -> Result<usize> {
        let (lower, upper) = root_range(root)?;
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        Ok(connection.execute(
            "UPDATE photos SET offline=?1 WHERE offline<>?1 AND source_device IS NULL AND path>=?2 AND path<?3",
            params![offline, lower, upper],
        )?)
    }

    /// Remove rows under a folder that was deleted from disk. Only rows whose
    /// file is verifiably absent are removed.
    pub fn forget_deleted_folder(&self, root: &Path) -> Result<usize> {
        let (lower, upper) = root_range(root)?;
        let paths: Vec<PathBuf> = {
            let connection = self
                .connection
                .lock()
                .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
            let mut statement = connection.prepare(
                "SELECT path FROM photos WHERE source_device IS NULL AND path>=?1 AND path<?2",
            )?;
            statement
                .query_map(params![lower, upper], |row| row.get::<_, String>(0))?
                .map(|path| path.map(PathBuf::from))
                .collect::<rusqlite::Result<_>>()?
        };
        Ok(self.finish_scan(root, &paths, &[], false)?.removed)
    }

    /// Completes a scan of `root`: rows for `missing` paths whose files are
    /// gone are removed. A gone row whose size and modification time match
    /// exactly one newly indexed path in `inserted` is a rename or move: its
    /// decisions move to that path when the new row has none of its own.
    /// With `restore`, rows hidden while the folder was offline are shown.
    pub(crate) fn finish_scan(
        &self,
        root: &Path,
        missing: &[PathBuf],
        inserted: &[PathBuf],
        restore: bool,
    ) -> Result<ScanCleanup> {
        let mut cleanup = ScanCleanup::default();
        let (lower, upper) = root_range(root)?;
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let transaction = connection.transaction()?;
        {
            let mut select = transaction.prepare_cached(
                "SELECT size_bytes,modified_at,id,rating,flag,label,trashed FROM photos WHERE path=?1 AND source_device IS NULL",
            )?;
            let mut gone = Vec::new();
            for path in missing {
                // Checked again here: only an explicit NotFound retires a record.
                match fs::symlink_metadata(path) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    _ => continue,
                }
                if let Some(row) = select
                    .query_row([path.to_string_lossy()], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            decision_from_row(row, 2)?,
                        ))
                    })
                    .optional()?
                {
                    gone.push((path, row));
                }
            }
            let mut arrivals: HashMap<(i64, i64), Vec<(PathBuf, PhotoDecision)>> = HashMap::new();
            if !gone.is_empty() {
                for path in inserted {
                    if let Some((size, modified, decision)) = select
                        .query_row([path.to_string_lossy()], |row| {
                            Ok((row.get(0)?, row.get(1)?, decision_from_row(row, 2)?))
                        })
                        .optional()?
                    {
                        arrivals
                            .entry((size, modified))
                            .or_default()
                            .push((path.clone(), decision));
                    }
                }
            }
            let mut departures: HashMap<(i64, i64), usize> = HashMap::new();
            for (_, (size, modified, _)) in &gone {
                *departures.entry((*size, *modified)).or_default() += 1;
            }
            let mut decide = transaction.prepare_cached(
                "UPDATE photos SET rating=?1,flag=?2,label=?3,trashed=?4 WHERE id=?5",
            )?;
            let mut delete = transaction
                .prepare_cached("DELETE FROM photos WHERE id=?1 AND source_device IS NULL")?;
            let mut forget_state =
                transaction.prepare_cached("DELETE FROM xmp_state WHERE path=?1")?;
            let mut forget_hash =
                transaction.prepare_cached("DELETE FROM exact_hashes WHERE path=?1")?;
            for (path, (size, modified, old)) in &gone {
                let key = (*size, *modified);
                if departures.get(&key) == Some(&1)
                    && let Some([(_, new)]) = arrivals.get(&key).map(Vec::as_slice)
                {
                    if !sidecar::has_decision(new) && sidecar::has_decision(old) {
                        decide.execute(params![
                            old.rating,
                            old.flag.as_str(),
                            old.label.as_str(),
                            old.trashed,
                            new.id
                        ])?;
                    }
                    cleanup.moved += 1;
                }
                let path = path.to_string_lossy();
                delete.execute([old.id])?;
                forget_state.execute([&path])?;
                forget_hash.execute([&path])?;
                cleanup.removed += 1;
            }
        }
        if restore {
            cleanup.restored = transaction.execute(
                "UPDATE photos SET offline=0 WHERE offline=1 AND source_device IS NULL AND path>=?1 AND path<?2",
                params![lower, upper],
            )?;
        }
        transaction.commit()?;
        Ok(cleanup)
    }

    /// Two-way sync of decisions and sidecars for the scanned photos under
    /// `root` (`seen` are their original paths).
    pub(crate) fn sync_sidecars_under(
        &self,
        root: &Path,
        seen: &HashSet<PathBuf>,
    ) -> Result<SidecarSync> {
        let (lower, upper) = root_range(root)?;
        let _guard = self.sidecar_guard()?;
        let work = {
            let connection = self
                .connection
                .lock()
                .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
            let mut statement = connection.prepare_cached(
                "SELECT p.path,p.id,p.rating,p.flag,p.label,p.trashed,x.stamp,x.decision
                 FROM photos p LEFT JOIN xmp_state x ON x.path=p.path
                 WHERE p.source_device IS NULL AND p.path>=?1 AND p.path<?2
                 ORDER BY p.path",
            )?;
            let mut rows = statement.query(params![lower, upper])?;
            let mut work = Vec::with_capacity(seen.len());
            // Compute each sidecar name once. Even an unseen sibling makes
            // the name ambiguous. Leave the filesystem outside the DB lock.
            let mut stems = HashMap::with_capacity(seen.len());
            while let Some(row) = rows.next()? {
                let path = PathBuf::from(row.get::<_, String>(0)?);
                let decision = decision_from_row(row, 1)?;
                let Some(name) = sidecar::sidecar_path(&path) else {
                    continue;
                };
                let std::collections::hash_map::Entry::Vacant(entry) =
                    stems.entry(name).and_modify(|index| *index = None)
                else {
                    continue;
                };
                if seen.contains(&path) {
                    entry.insert(Some(work.len()));
                    let state = match row.get::<_, Option<String>>(6)? {
                        Some(stamp) => Some((stamp, row.get(7)?)),
                        None => None,
                    };
                    work.push(Work {
                        path,
                        decision,
                        sidecar: None,
                        state,
                    });
                } else {
                    entry.insert(None);
                }
            }
            for (name, index) in stems {
                if let Some(i) = index {
                    work[i].sidecar = Some(name);
                }
            }
            work
        };
        self.apply_sidecar_work(work, true)
    }

    /// Mirrors these photos' committed-in-`transaction` decisions to their
    /// sidecars and records the result in the same transaction, so a decision
    /// save stays one commit. The caller holds [`Catalog::sidecar_guard`] and
    /// commits; sidecar failures never fail the decision.
    pub(crate) fn mirror_decisions(
        &self,
        transaction: &Connection,
        ids: &[i64],
    ) -> Result<SidecarSync> {
        let work = write_work(transaction, ids)?;
        let (outcomes, mut sync) = self.outcomes(&work, false);
        store_outcomes(transaction, &work, outcomes, &mut sync)?;
        Ok(sync)
    }

    fn apply_sidecar_work(&self, work: Vec<Work>, scan: bool) -> Result<SidecarSync> {
        let (outcomes, mut sync) = self.outcomes(&work, scan);
        if outcomes
            .iter()
            .all(|outcome| matches!(outcome, Outcome::Keep | Outcome::Failed))
        {
            return Ok(sync);
        }
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let transaction = connection.transaction()?;
        if work.len() >= 32
            && outcomes.iter().all(|outcome| {
                matches!(outcome, Outcome::Store {stamp, decision, wrote: false}
                if stamp.is_empty() && !sidecar::has_decision(decision))
            })
        {
            // The first scan of an untouched shoot records one identical
            // marker per photo. Keep one transaction and bound each binding.
            let mut store = transaction.prepare_cached(
                "INSERT INTO xmp_state(path,stamp,decision)
                 SELECT value,'',?2 FROM json_each(?1) WHERE 1
                 ON CONFLICT(path) DO UPDATE SET stamp=excluded.stamp,decision=excluded.decision",
            )?;
            let empty = encode(&work[0].decision);
            for chunk in work.chunks(256) {
                let paths: Vec<_> = chunk.iter().map(|item| &item.path).collect();
                store.execute(params![serde_json::to_string(&paths)?, empty])?;
            }
        } else {
            store_outcomes(&transaction, &work, outcomes, &mut sync)?;
        }
        transaction.commit()?;
        Ok(sync)
    }

    fn outcomes(&self, work: &[Work], scan: bool) -> (Vec<Outcome>, SidecarSync) {
        let mut sync = SidecarSync::default();
        let mut outcomes = Vec::with_capacity(work.len());
        for folder in work.chunk_by(|a, b| a.path.parent() == b.path.parent()) {
            let mut listing = scan.then(|| Sidecars::list(folder)).flatten();
            if listing.as_ref().is_some_and(|l| l.0.is_empty()) && is_pristine(folder) {
                // Keep the empty stamp as a durable sync marker. It distinguishes
                // a later failed decision write from a pre-XMP catalog decision.
                outcomes.extend(folder.iter().map(|item| {
                    if item.sidecar.is_some() && item.state.is_none() {
                        Outcome::Store {
                            stamp: String::new(),
                            decision: item.decision,
                            wrote: false,
                        }
                    } else {
                        Outcome::Keep
                    }
                }));
                continue;
            }
            for item in folder {
                let outcome = self.sidecar_outcome(item, scan, listing.as_ref());
                match &outcome {
                    Outcome::Store { wrote: true, .. } => {
                        if let (Some(listing), Some(path)) = (&mut listing, &item.sidecar) {
                            listing.0.extend(Sidecars::key(path));
                        }
                    }
                    Outcome::Apply { .. } => sync.applied += 1,
                    Outcome::Failed => sync.failed += 1,
                    _ => {}
                }
                outcomes.push(outcome);
            }
        }
        (outcomes, sync)
    }

    /// The sync rule for one photo; performs the sidecar read or write.
    /// `listing` can prove without a lookup that the photo has no sidecar.
    fn sidecar_outcome(&self, item: &Work, scan: bool, listing: Option<&Sidecars>) -> Outcome {
        let Some(candidate) = &item.sidecar else {
            return Outcome::Keep;
        };
        let (path, metadata) = match listing {
            Some(listing) if listing.lacks(candidate) => (candidate.into(), None),
            _ => sidecar::locate_with_metadata(candidate),
        };
        let path = path.as_ref();
        let stored = |stamp: String, decision: PhotoDecision| Outcome::Store {
            stamp,
            decision,
            wrote: false,
        };
        let decision = item.decision;
        let current = metadata
            .filter(fs::Metadata::is_file)
            .map(|m| sidecar::stamp(&m));
        let in_sync = item.state.as_ref().is_some_and(|(stamp, _)| {
            Some(stamp) == current.as_ref() || (stamp.is_empty() && current.is_none())
        });
        let write = |decision: PhotoDecision, current: Option<String>| -> Outcome {
            if current.is_none() && !sidecar::has_decision(&decision) {
                return stored(String::new(), decision);
            }
            if !self.writable(path) {
                return stored(current.unwrap_or_default(), decision);
            }
            match sidecar::write(path, &decision) {
                Ok(stamp) => Outcome::Store {
                    stamp,
                    decision,
                    wrote: true,
                },
                // Another application's sidecar is left alone; the catalog
                // keeps this decision.
                Err(error) if error.is::<sidecar::NotOwned>() => {
                    stored(current.unwrap_or_default(), decision)
                }
                Err(_) => Outcome::Failed,
            }
        };
        if in_sync || !scan {
            let synced = item
                .state
                .as_ref()
                .is_some_and(|(_, old)| *old == encode(&decision));
            return if in_sync && synced {
                Outcome::Keep
            } else {
                write(decision, current)
            };
        }
        // The sidecar changed outside Shadowroom, or this photo was never synced.
        match current {
            Some(stamp) => match sidecar::read(path) {
                Ok(found) => {
                    let next = found.decision.apply(decision);
                    if item.state.is_none() && sidecar::has_decision(&decision) {
                        // Decisions made before sidecars existed: the catalog
                        // wins once, and only Shadowroom's own sidecar is updated.
                        if found.owned && !same_decision(&next, &decision) {
                            write(decision, Some(stamp))
                        } else {
                            stored(stamp, decision)
                        }
                    } else if same_decision(&next, &decision) {
                        stored(stamp, decision)
                    } else {
                        Outcome::Apply {
                            stamp,
                            decision: next,
                        }
                    }
                }
                Err(_) => stored(stamp, decision),
            },
            None if item.state.is_none() => write(decision, None),
            // The sidecar was deleted outside Shadowroom: keep the decision in
            // the catalog and write a new sidecar only when it next changes.
            None => stored(String::new(), decision),
        }
    }
}

/// No decision here was made or synced yet, so without sidecars there is
/// nothing to do.
fn is_pristine(folder: &[Work]) -> bool {
    let empty = encode(&folder[0].decision);
    folder.iter().all(|item| {
        !sidecar::has_decision(&item.decision)
            && item
                .state
                .as_ref()
                .is_none_or(|(stamp, prior)| stamp.is_empty() && *prior == empty)
    })
}

/// The sidecars in one folder, by lower-case name. One fresh listing beats two
/// negative metadata lookups per photo. It is never cached across scans.
struct Sidecars(HashSet<String>);
impl Sidecars {
    /// None unless the listing is complete and names compare reliably. Also
    /// bounds the work for a small selection in a large folder.
    fn list(folder: &[Work]) -> Option<Self> {
        if folder.len() < 32 {
            return None;
        }
        let mut names = HashSet::new();
        for (index, entry) in fs::read_dir(folder[0].path.parent()?).ok()?.enumerate() {
            let name = entry.ok()?.file_name();
            if index >= folder.len().saturating_mul(8) {
                return None;
            }
            if sidecar::is_sidecar_name(Path::new(&name)) {
                names.insert(Self::key(Path::new(&name))?);
            }
        }
        Some(Self(names))
    }
    /// Filesystems fold letter case, and some normalize Unicode in ways of
    /// their own, so only ASCII names have a key.
    fn key(path: &Path) -> Option<String> {
        let name = path.file_name()?.to_str()?;
        name.is_ascii().then(|| name.to_ascii_lowercase())
    }
    fn lacks(&self, sidecar: &Path) -> bool {
        Self::key(sidecar).is_some_and(|name| !self.0.contains(&name))
    }
}

/// The photos to mirror after a decision change, read in the caller's
/// transaction.
fn write_work(connection: &Connection, ids: &[i64]) -> Result<Vec<Work>> {
    let mut row = connection.prepare_cached(
        "SELECT path,id,rating,flag,label,trashed FROM photos WHERE id=?1 AND source_device IS NULL AND offline=0",
    )?;
    let mut state =
        connection.prepare_cached("SELECT stamp,decision FROM xmp_state WHERE path=?1")?;
    let mut siblings = connection.prepare_cached(
        "SELECT path FROM photos WHERE source_device IS NULL AND path>=?1 AND path<?2",
    )?;
    let mut seen = HashSet::new();
    let mut work = Vec::new();
    for id in ids {
        if !seen.insert(*id) {
            continue;
        }
        let Some((path, decision)) = row
            .query_row([id], |row| {
                Ok((
                    PathBuf::from(row.get::<_, String>(0)?),
                    decision_from_row(row, 1)?,
                ))
            })
            .optional()?
        else {
            continue;
        };
        // Another original with the same stem in the folder would share the
        // sidecar name; such photos keep decisions in the catalog only.
        let sidecar = sidecar::sidecar_path(&path).filter(|sidecar| {
            let Some(prefix) = sidecar.to_str().and_then(|s| s.strip_suffix("xmp")) else {
                return false;
            };
            let upper = format!("{}/", prefix.trim_end_matches('.'));
            siblings
                .query_map(params![prefix, upper], |row| row.get::<_, String>(0))
                .map(|rows| {
                    rows.filter_map(|row| row.ok())
                        .filter(|other| {
                            sidecar::sidecar_path(Path::new(other)).as_ref() == Some(sidecar)
                        })
                        .count()
                        == 1
                })
                .unwrap_or(false)
        });
        let state = state
            .query_row([path.to_string_lossy()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        work.push(Work {
            path,
            decision,
            sidecar,
            state,
        });
    }
    Ok(work)
}

fn store_outcomes(
    connection: &Connection,
    work: &[Work],
    outcomes: Vec<Outcome>,
    sync: &mut SidecarSync,
) -> Result<()> {
    let mut store = connection.prepare_cached(
        "INSERT INTO xmp_state(path,stamp,decision) VALUES(?1,?2,?3) ON CONFLICT(path) DO UPDATE SET stamp=excluded.stamp,decision=excluded.decision",
    )?;
    let mut decide = connection.prepare_cached(
        "UPDATE photos SET rating=?1,flag=?2,label=?3,trashed=?4 WHERE id=?5 AND source_device IS NULL",
    )?;
    for (item, outcome) in work.iter().zip(outcomes) {
        let (stamp, decision) = match outcome {
            Outcome::Keep | Outcome::Failed => continue,
            Outcome::Store {
                stamp,
                decision,
                wrote,
            } => {
                sync.written += usize::from(wrote);
                (stamp, decision)
            }
            Outcome::Apply { stamp, decision } => {
                decide.execute(params![
                    decision.rating,
                    decision.flag.as_str(),
                    decision.label.as_str(),
                    decision.trashed,
                    decision.id
                ])?;
                (stamp, decision)
            }
        };
        store.execute(params![
            item.path.to_string_lossy(),
            stamp,
            encode(&decision)
        ])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Photo;

    /// Replaces the two lookups per photo; must not hide a sidecar of any spelling.
    #[test]
    fn folder_listing_finds_every_sidecar_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let (catalog, root, seen) = shoot(dir.path(), 40);
        let folder = root.join("shoot-000");
        fs::write(folder.join("frame-00003.XMP"), "<a xmp:Rating=\"3\"/>").unwrap();
        fs::write(folder.join("frame-00005.xmp"), "<a xmp:Rating=\"5\"/>").unwrap();
        let sync = catalog.sync_sidecars_under(&root, &seen).unwrap();
        assert_eq!((sync.applied, sync.written, sync.failed), (2, 0, 0));
        fs::write(folder.join("frame-00004.xmp"), "<a xmp:Rating=\"4\"/>").unwrap();
        // A name outside ASCII turns the listing off, not the lookups.
        fs::write(folder.join("été.xmp"), "").unwrap();
        fs::remove_file(folder.join("frame-00005.xmp")).unwrap();
        let sync = catalog.sync_sidecars_under(&root, &seen).unwrap();
        assert_eq!((sync.applied, sync.written, sync.failed), (1, 0, 0));
        let ratings: Vec<_> = catalog.photos().unwrap()[3..6]
            .iter()
            .map(|photo| photo.rating)
            .collect();
        assert_eq!(ratings, [3, 4, 5], "a deleted sidecar keeps its rating");
    }

    fn shoot(dir: &Path, count: usize) -> (Catalog, PathBuf, HashSet<PathBuf>) {
        let catalog = Catalog::open(&dir.join("catalog.db")).unwrap();
        let root = dir.join("library");
        let photos: Vec<_> = (0..count)
            .map(|i| {
                let folder = root.join(format!("shoot-{:03}", i / 100));
                if i % 100 == 0 {
                    fs::create_dir_all(&folder).unwrap();
                }
                let filename = format!("frame-{i:05}.ORF");
                let path = folder.join(&filename);
                fs::write(&path, []).unwrap();
                Photo {
                    path,
                    filename,
                    folder: folder.to_string_lossy().into_owned(),
                    ..Default::default()
                }
            })
            .collect();
        catalog.upsert_photos(&photos).unwrap();
        let seen = photos.into_iter().map(|p| p.path).collect();
        (catalog, root, seen)
    }

    #[test]
    fn pristine_scan_preserves_external_edits_after_a_failed_write_and_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let (catalog, root, seen) = shoot(dir.path(), 100);
        let sync = || catalog.sync_sidecars_under(&root, &seen).unwrap();
        assert_eq!(sync(), SidecarSync::default());
        let changes = || catalog.connection.lock().unwrap().total_changes();
        let before = changes();
        assert_eq!(sync(), SidecarSync::default());
        assert_eq!(changes(), before);
        let folder = root.join("shoot-000");
        let photo = || {
            catalog
                .photos()
                .unwrap()
                .into_iter()
                .find(|p| p.filename == "frame-00001.ORF")
                .unwrap()
        };
        let mut decision = PhotoDecision::from(&photo());
        decision.rating = 5;
        // The database commits, but the removed folder prevents XMP creation.
        let offline = root.join("offline");
        fs::rename(&folder, &offline).unwrap();
        catalog.set_decisions(&[decision]).unwrap();
        assert_eq!(photo().rating, 5);
        fs::rename(offline, &folder).unwrap();
        let upper = folder.join("frame-00001.XMP");
        let lower = folder.join("frame-00001.xmp");
        let foreign = r#"<rdf:Description xmp:Rating="3" xmp:Label="Red"/>"#;
        fs::write(&upper, foreign).unwrap();
        assert_eq!(sync().applied, 1);
        assert_eq!(photo().rating, 3);
        decision.rating = 4;
        catalog.set_decisions(&[decision]).unwrap();
        assert_eq!(fs::read_to_string(&upper).unwrap(), foreign);
        assert_eq!(sync().applied, 0);
        assert_eq!(photo().rating, 4);
        fs::remove_file(&upper).unwrap();
        assert_eq!(sync().written, 0);
        assert_eq!(sync().written, 0);
        assert!(!upper.exists() && !lower.exists());
        decision.rating = 2;
        catalog.set_decisions(&[decision]).unwrap();
        let written = sidecar::read(&lower).unwrap();
        assert!(written.owned);
        assert_eq!(written.decision.rating, Some(2));
    }

    #[test]
    fn pristine_scan_finds_new_uppercase_xmp_and_honours_read_only_media() {
        let dir = tempfile::tempdir().unwrap();
        let (catalog, root, seen) = shoot(dir.path(), 40);
        let sync = || catalog.sync_sidecars_under(&root, &seen).unwrap();
        assert_eq!(sync(), SidecarSync::default());
        let folder = root.join("shoot-000");
        let upper = folder.join("frame-00000.XMP");
        let original = PhotoDecision {
            id: 0,
            rating: 1,
            flag: Flag::Pick,
            label: ColorLabel::Green,
            trashed: false,
        };
        sidecar::write(&upper, &original).unwrap();
        assert_eq!(sync().applied, 1);
        let mut decision = PhotoDecision::from(
            &catalog
                .photos()
                .unwrap()
                .into_iter()
                .find(|p| p.filename == "frame-00000.ORF")
                .unwrap(),
        );
        assert_eq!(decision.rating, 1);
        catalog.set_sidecar_read_only(vec![folder.clone()]);
        decision.rating = 2;
        catalog.set_decisions(&[decision]).unwrap();
        assert_eq!(sidecar::read(&upper).unwrap().decision.rating, Some(1));
        catalog.set_sidecar_read_only(Vec::new());
        decision.rating = 3;
        catalog.set_decisions(&[decision]).unwrap();
        assert_eq!(sidecar::read(&upper).unwrap().decision.rating, Some(3));
        let names: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| sidecar::is_sidecar_name(Path::new(name)))
            .collect();
        assert_eq!(names, [upper.file_name().unwrap()]);
    }

    #[test]
    fn pristine_scan_counts_unseen_siblings_and_migrates_only_unambiguous_decisions() {
        let dir = tempfile::tempdir().unwrap();
        let (catalog, root, seen) = shoot(dir.path(), 100);
        let folder = root.join("shoot-000");
        // One sibling sorts before its seen original and the other after.
        for filename in ["frame-00000.TIF", "frame-00001.DNG"] {
            let path = folder.join(filename);
            fs::write(&path, []).unwrap();
            catalog
                .upsert_photos(&[Photo {
                    path,
                    filename: filename.into(),
                    ..Default::default()
                }])
                .unwrap();
        }
        let sync = || catalog.sync_sidecars_under(&root, &seen).unwrap();
        assert_eq!(sync(), SidecarSync::default());
        {
            let db = catalog.connection.lock().unwrap();
            let markers: usize = db
                .query_row("SELECT count(*) FROM xmp_state", [], |row| row.get(0))
                .unwrap();
            assert_eq!(markers, 98);
            db.execute("DELETE FROM xmp_state", []).unwrap();
            db.execute(
                "UPDATE photos SET rating=4 WHERE path=?1",
                [folder.join("frame-00002.ORF").to_string_lossy()],
            )
            .unwrap();
        }
        for n in [0, 1] {
            fs::write(
                folder.join(format!("frame-{n:05}.xmp")),
                r#"<x xmp:Rating="5"/>"#,
            )
            .unwrap();
        }
        let result = sync();
        assert_eq!((result.applied, result.written), (0, 1));
        assert_eq!(
            sidecar::read(&folder.join("frame-00002.xmp"))
                .unwrap()
                .decision
                .rating,
            Some(4)
        );
    }

    #[test]
    fn pristine_sync_rolls_back_every_marker_on_a_late_database_error() {
        let dir = tempfile::tempdir().unwrap();
        let (catalog, root, seen) = shoot(dir.path(), 300);
        catalog.connection.lock().unwrap().execute_batch(
            "CREATE TRIGGER reject_state BEFORE INSERT ON xmp_state
             WHEN NEW.path LIKE '%frame-00290.ORF' BEGIN SELECT RAISE(ABORT,'late marker failure'); END;"
        ).unwrap();
        let error = catalog.sync_sidecars_under(&root, &seen).unwrap_err();
        assert!(error.to_string().contains("late marker failure"));
        let markers: usize = catalog
            .connection
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM xmp_state", [], |row| row.get(0))
            .unwrap();
        assert_eq!(markers, 0);
    }

    #[test]
    #[ignore = "10k sidecar sync workload"]
    fn bench_absent_sidecars() {
        let dir = tempfile::tempdir_in(
            std::env::var_os("SHADOWROOM_INDEX_BENCH_DIR").unwrap_or_else(|| "/tmp".into()),
        )
        .unwrap();
        let (catalog, root, seen) = shoot(dir.path(), 10_000);
        for pass in 0..8 {
            if pass < 3 {
                catalog
                    .connection
                    .lock()
                    .unwrap()
                    .execute("DELETE FROM xmp_state", [])
                    .unwrap();
            }
            let changes = || catalog.connection.lock().unwrap().total_changes();
            let before = changes();
            let start = std::time::Instant::now();
            let sync = catalog.sync_sidecars_under(&root, &seen).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(sync, SidecarSync::default());
            eprintln!(
                "BENCH sidecars 10000 pass={pass} elapsed={elapsed:?} writes={}",
                changes() - before
            );
        }
    }
}
