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
    encode(a) == encode(b)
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
                transaction.execute(
                    "DELETE FROM photos WHERE id=?1 AND source_device IS NULL",
                    [old.id],
                )?;
                transaction.execute("DELETE FROM xmp_state WHERE path=?1", [&path])?;
                transaction.execute("DELETE FROM exact_hashes WHERE path=?1", [&path])?;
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
            let states = load_states(&connection, &lower, &upper)?;
            let mut statement = connection.prepare_cached(
                "SELECT path,id,rating,flag,label,trashed FROM photos WHERE source_device IS NULL AND path>=?1 AND path<?2",
            )?;
            let rows = statement
                .query_map(params![lower, upper], |row| {
                    Ok((
                        PathBuf::from(row.get::<_, String>(0)?),
                        decision_from_row(row, 1)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut stems: HashMap<PathBuf, usize> = HashMap::new();
            for (path, _) in &rows {
                if let Some(sidecar) = sidecar::sidecar_path(path) {
                    *stems.entry(sidecar).or_default() += 1;
                }
            }
            let mut states = states;
            rows.into_iter()
                .filter(|(path, _)| seen.contains(path))
                .map(|(path, decision)| {
                    let sidecar = sidecar::sidecar_path(&path)
                        .filter(|sidecar| stems.get(sidecar) == Some(&1))
                        .map(|sidecar| sidecar::locate(&sidecar));
                    let state = states.remove(&path);
                    Work {
                        path,
                        decision,
                        sidecar,
                        state,
                    }
                })
                .collect::<Vec<_>>()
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
        store_outcomes(&transaction, &work, outcomes, &mut sync)?;
        transaction.commit()?;
        Ok(sync)
    }

    fn outcomes(&self, work: &[Work], scan: bool) -> (Vec<Outcome>, SidecarSync) {
        let mut sync = SidecarSync::default();
        let outcomes = work
            .iter()
            .map(|item| {
                let outcome = self.sidecar_outcome(item, scan);
                match &outcome {
                    Outcome::Apply { .. } => sync.applied += 1,
                    Outcome::Failed => sync.failed += 1,
                    _ => {}
                }
                outcome
            })
            .collect();
        (outcomes, sync)
    }

    /// The sync rule for one photo; performs the sidecar read or write.
    fn sidecar_outcome(&self, item: &Work, scan: bool) -> Outcome {
        let Some(path) = &item.sidecar else {
            return Outcome::Keep;
        };
        let stored = |stamp: String, decision: PhotoDecision| Outcome::Store {
            stamp,
            decision,
            wrote: false,
        };
        let decision = item.decision;
        let current = sidecar::current_stamp(path);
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

fn load_states(
    connection: &Connection,
    lower: &str,
    upper: &str,
) -> Result<HashMap<PathBuf, (String, String)>> {
    let mut statement = connection
        .prepare_cached("SELECT path,stamp,decision FROM xmp_state WHERE path>=?1 AND path<?2")?;
    let rows = statement.query_map(params![lower, upper], |row| {
        Ok((
            PathBuf::from(row.get::<_, String>(0)?),
            (row.get(1)?, row.get(2)?),
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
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
        let sidecar = sidecar::sidecar_path(&path)
            .filter(|sidecar| {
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
            })
            .map(|sidecar| sidecar::locate(&sidecar));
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
