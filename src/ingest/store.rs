//! Catalog-backed history and counters; one shared SQLite connection, no per-file opens.
use super::{IngestGroup, IngestPlan, Phase, SequenceState};
use crate::{
    catalog::Catalog,
    model::{PhotoDecision, PhotoSource, SourceIdentity},
};
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

pub(crate) fn migrate(connection: &Transaction<'_>) -> Result<()> {
    connection.execute_batch("
        CREATE TABLE IF NOT EXISTS ingest_log(
          id INTEGER PRIMARY KEY, source_volume TEXT NOT NULL, source_relative TEXT NOT NULL,
          original_filename TEXT NOT NULL, size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL,
          capture_ms INTEGER, capture_kind TEXT NOT NULL, content_hash TEXT,
          destinations TEXT NOT NULL, backups TEXT NOT NULL, job_id TEXT NOT NULL,
          imported_at INTEGER NOT NULL, data TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS ingest_hash ON ingest_log(content_hash) WHERE content_hash IS NOT NULL;
        CREATE INDEX IF NOT EXISTS ingest_capture ON ingest_log(original_filename,size,capture_ms);
        CREATE INDEX IF NOT EXISTS ingest_mtime ON ingest_log(original_filename,size,mtime_ns);
        CREATE INDEX IF NOT EXISTS ingest_recent ON ingest_log(imported_at);
        CREATE TABLE IF NOT EXISTS ingest_locations(
          record_id INTEGER PRIMARY KEY REFERENCES ingest_log(id) ON DELETE CASCADE,
          path TEXT NOT NULL, fingerprint TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS ingest_jobs(
          id TEXT PRIMARY KEY, started INTEGER NOT NULL, finished INTEGER, source TEXT NOT NULL,
          options TEXT NOT NULL, counts TEXT NOT NULL, bytes INTEGER NOT NULL DEFAULT 0,
          errors TEXT NOT NULL, verification TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS ingest_jobs_recent ON ingest_jobs(started DESC);
        CREATE TABLE IF NOT EXISTS ingest_sequences(key TEXT PRIMARY KEY,value INTEGER NOT NULL CHECK(value>=0));")?;
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenRecord {
    pub record_id: i64,
    pub imported_at: i64,
    pub destination: Option<PathBuf>,
    pub job_id: String,
    pub matched_by: String,
}
/// The two IDs are from different tables. A clip has a receipt but no photo.
#[derive(Debug)]
pub(crate) struct CommittedIds {
    pub record_id: i64,
    pub photo: Option<(i64, SourceIdentity)>,
}

fn match_kind(group: &IngestGroup, exact_capture: bool) -> &'static str {
    if group.content_hash.is_some() {
        "hash"
    } else if exact_capture {
        "capture"
    } else {
        "mtime_timezone"
    }
}
impl SeenRecord {
    pub(super) fn committed(group: &IngestGroup, id: i64, record: &ImportRecord) -> Self {
        Self {
            record_id: id,
            imported_at: record.imported_at,
            destination: record.destinations.first().cloned(),
            job_id: record.job_id.clone(),
            matched_by: match_kind(group, record.capture_kind != "mtime").into(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileRecord {
    pub source: PathBuf,
    pub relative: PathBuf,
    pub size: u64,
    pub mtime_ns: i64,
    pub blake3: String,
    pub destinations: Vec<PathBuf>,
    pub existed: Vec<bool>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportRecord {
    pub source_volume: String,
    pub source_relative: PathBuf,
    pub original_filename: String,
    pub size: u64,
    pub mtime_ns: i64,
    pub capture_ms: i64,
    pub capture_kind: String,
    pub content_hash: Option<String>,
    pub destinations: Vec<PathBuf>,
    pub backups: Vec<PathBuf>,
    pub job_id: String,
    pub imported_at: i64,
    pub files: Vec<FileRecord>,
    pub marked: bool,
}
impl ImportRecord {
    pub fn marked(group: &IngestGroup) -> Self {
        Self {
            source_volume: group.volume.clone(),
            source_relative: group.relative_path.clone(),
            original_filename: group.photo.filename.clone(),
            size: group.primary.size,
            mtime_ns: group.primary.mtime_ns,
            capture_ms: group.capture_ms,
            capture_kind: group.capture_kind.clone(),
            content_hash: group.content_hash.clone(),
            destinations: Vec::new(),
            backups: Vec::new(),
            job_id: "marked".into(),
            imported_at: chrono::Utc::now().timestamp_millis(),
            files: Vec::new(),
            marked: true,
        }
    }
}
// Bind the source as one row. With parameters directly in the OR predicate,
// Fedora SQLite can recompile even a cached statement for every new photo.
// CROSS JOIN keeps that row first and probes the (original_filename, size)
// index prefix. Exact capture outranks any later timezone-only match.
const METADATA_MATCH: &str = "WITH probe(filename, bytes, capture, earliest, latest, stamp, step)
    AS (VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7))
    SELECT id, imported_at, json_extract(destinations, '$[0]'), job_id,
           coalesce(capture_ms = probe.capture AND capture_kind <> 'mtime', 0) AS exact_capture
    FROM probe CROSS JOIN ingest_log
    WHERE original_filename = probe.filename AND size = probe.bytes
      AND ((capture_ms = probe.capture AND capture_kind <> 'mtime')
           OR (mtime_ns BETWEEN probe.earliest AND probe.latest
               AND (mtime_ns - probe.stamp) % probe.step = 0))
    ORDER BY exact_capture DESC, imported_at DESC, id DESC";

// Without a capture time the first arm of the OR can never match. Removing it
// lets ingest_mtime seek directly to the day range, even across many cards
// that reused the same filenames and file sizes.
const MTIME_MATCH: &str = "WITH probe(filename, bytes, earliest, latest, stamp, step)
    AS (VALUES (?1, ?2, ?3, ?4, ?5, ?6))
    SELECT id, imported_at, json_extract(destinations, '$[0]'), job_id, 0
    FROM probe CROSS JOIN ingest_log
    WHERE original_filename = probe.filename AND size = probe.bytes
      AND mtime_ns BETWEEN probe.earliest AND probe.latest
      AND (mtime_ns - probe.stamp) % probe.step = 0
    ORDER BY imported_at DESC, id DESC";
const DAY_NS: i64 = 86_400_000_000_000;
const QUARTER_HOUR_NS: i64 = 900_000_000_000;

impl Catalog {
    pub fn ingest_sequences(&self) -> Result<SequenceState> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let mut state = SequenceState::default();
        let mut query = connection.prepare_cached("SELECT key,value FROM ingest_sequences")?;
        for row in query.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
        })? {
            let (key, value) = row?;
            if key == "stored" {
                state.stored = value;
            } else if let Some(day) = key.strip_prefix("day:") {
                state.days.insert(day.into(), value);
            }
        }
        Ok(state)
    }
    /// Strongest available match wins. Hash mismatch never downgrades to metadata.
    /// Timezone matching checks every candidate; it does not use LIMIT 1 before the predicate.
    ///
    /// The first destination is the primary library file, matching the first
    /// source file and content hash. A surviving sidecar, JPEG companion or
    /// backup cannot hide a missing primary. Explicit marks and temporarily
    /// unavailable drives still count. See docs/LIBRARY.md.
    pub fn ingest_seen(&self, group: &IngestGroup) -> Result<Option<SeenRecord>> {
        self.ingest_match(group, None, || {})
    }
    /// Remember missing matches so an open scan can notice a file restored
    /// from Trash without querying history again for every new photo.
    pub(super) fn ingest_match(
        &self,
        group: &IngestGroup,
        mut search: Option<&mut super::relocate::Search<'_>>,
        mut missing: impl FnMut(),
    ) -> Result<Option<SeenRecord>> {
        const HASH: &str = "SELECT id,imported_at,json_extract(destinations,'$[0]'),job_id,0
            FROM ingest_log WHERE content_hash=?1 ORDER BY imported_at DESC,id DESC";
        let capture = (group.capture_kind != "mtime").then_some(group.capture_ms);
        let mtime = group.primary.mtime_ns;
        let earliest = mtime.saturating_sub(DAY_NS);
        let latest = mtime.saturating_add(DAY_NS);
        let (sql, args): (_, &[&dyn rusqlite::ToSql]) = match &group.content_hash {
            Some(hash) => (HASH, &[hash]),
            None if capture.is_none() => (
                MTIME_MATCH,
                &[
                    &group.photo.filename,
                    &group.primary.size,
                    &earliest,
                    &latest,
                    &mtime,
                    &QUARTER_HOUR_NS,
                ],
            ),
            None => (
                METADATA_MATCH,
                &[
                    &group.photo.filename,
                    &group.primary.size,
                    &capture,
                    &earliest,
                    &latest,
                    &mtime,
                    &QUARTER_HOUR_NS,
                ],
            ),
        };
        // Do not hold the shared SQLite connection while touching a
        // potentially slow or disconnected filesystem.
        let mut candidates = {
            let connection = self
                .connection
                .lock()
                .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
            let mut statement = connection.prepare_cached(sql)?;
            statement
                .query_map(args, |row| {
                    Ok(SeenRecord {
                        record_id: row.get(0)?,
                        imported_at: row.get(1)?,
                        destination: row.get::<_, Option<String>>(2)?.map(PathBuf::from),
                        job_id: row.get(3)?,
                        matched_by: match_kind(group, row.get(4)?).into(),
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        // Prefer an intact original or an explicit mark. Only look for moves
        // if every matching job's primary has actually gone missing.
        if let Some(index) = candidates.iter().position(|candidate| {
            !candidate
                .destination
                .as_deref()
                .is_some_and(crate::library::verifiably_missing)
        }) {
            return Ok(Some(candidates.swap_remove(index)));
        }
        if !candidates.is_empty() {
            for mut candidate in candidates {
                if let Some(path) =
                    super::relocate::find(self, &candidate, group, search.as_deref_mut())?
                {
                    candidate.destination = Some(path);
                    return Ok(Some(candidate));
                }
            }
            missing();
        }
        Ok(None)
    }
    pub fn ingest_previous(&self, group: &IngestGroup) -> Result<Option<ImportRecord>> {
        let Some(seen) = self.ingest_seen(group)? else {
            return Ok(None);
        };
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let data: String = connection.query_row(
            "SELECT data FROM ingest_log WHERE id=?1",
            [seen.record_id],
            |row| row.get(0),
        )?;
        drop(connection);
        let mut record: ImportRecord = serde_json::from_str(&data)?;
        if let Some(path) = seen.destination {
            super::relocate::use_location(&mut record, &path);
        }
        Ok(Some(record))
    }
    /// Read only the job code, folder template and file template. A job's
    /// selected_ids can contain every photo on the card. Missing, malformed
    /// or legacy options provide no evidence of a changed naming intent.
    pub(super) fn ingest_job_naming(&self, job: &str) -> Result<Option<[String; 3]>> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let projected: Option<String> = connection
            .prepare_cached(
                "SELECT json_extract(options, '$.job_code', '$.folder_template', '$.file_template')
                 FROM ingest_jobs WHERE id=?1 AND json_valid(options)",
            )?
            .query_row([job], |row| row.get(0))
            .optional()?;
        Ok(projected.and_then(|fields| serde_json::from_str(&fields).ok()))
    }
    pub fn ingest_source_decisions(
        &self,
        source: &Path,
    ) -> Result<HashMap<PathBuf, PhotoDecision>> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let root = source.to_string_lossy();
        let root = root.trim_end_matches('/');
        let mut query = connection.prepare_cached("SELECT path,id,rating,flag,label,trashed FROM photos WHERE source_device IS NULL AND path>=?1 AND path<?2")?;
        let mut result = HashMap::new();
        for row in query.query_map(params![format!("{root}/"), format!("{root}0")], |r| {
            Ok((
                PathBuf::from(r.get::<_, String>(0)?),
                PhotoDecision {
                    id: r.get(1)?,
                    rating: r.get(2)?,
                    flag: crate::model::Flag::from(r.get::<_, String>(3)?.as_str()),
                    label: crate::model::ColorLabel::from(r.get::<_, String>(4)?.as_str()),
                    trashed: r.get(5)?,
                },
            ))
        })? {
            let (path, decision) = row?;
            result.insert(path, decision);
        }
        Ok(result)
    }
    pub fn ingest_begin(&self, id: &str, plan: &IngestPlan) -> Result<()> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let progress = super::Progress {
            job_id: id.into(),
            phase: Phase::Copying,
            total: plan.groups.len(),
            total_bytes: plan.bytes,
            library_root: Some(plan.options.library_root.clone()),
            ..Default::default()
        };
        connection.execute("INSERT INTO ingest_jobs(id,started,source,options,counts,errors,verification) VALUES(?1,?2,?3,?4,?5,'[]','running')", params![id, chrono::Utc::now().timestamp_millis(), plan.source.to_string_lossy(), serde_json::to_string(&plan.options)?, serde_json::to_string(&progress)?])?;
        Ok(())
    }
    /// Called before the worker accepts commands. The shared job lease prevents
    /// reconciliation from treating another job on this Catalog as abandoned.
    pub(crate) fn ingest_reconcile_abandoned(&self) -> Result<usize> {
        let _lease = self
            .ingest_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Ingest job lock poisoned"))?;
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = connection.transaction()?;
        let jobs = tx.prepare("SELECT id,counts FROM ingest_jobs WHERE verification IN ('running','finalizing') AND finished IS NULL")?
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, counts) in &jobs {
            let mut progress: super::Progress = serde_json::from_str(counts).unwrap_or_default();
            progress.job_id = id.clone();
            progress.phase = Phase::Failed;
            progress.completed = 0;
            progress.skipped = 0;
            progress.failed = 0;
            progress.files = 0;
            progress.photos = 0;
            progress.videos = 0;
            progress.bytes = 0;
            let data = tx
                .prepare("SELECT data FROM ingest_log WHERE job_id=?1 ORDER BY id")?
                .query_map([id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for data in &data {
                let record: ImportRecord = serde_json::from_str(data)?;
                if record
                    .files
                    .iter()
                    .any(|file| file.existed.iter().any(|exists| !exists))
                {
                    progress.completed += 1;
                } else {
                    progress.skipped += 1;
                }
                progress.files += record.files.len();
                for file in &record.files {
                    progress.bytes = progress
                        .bytes
                        .checked_add(file.size)
                        .ok_or_else(|| anyhow::anyhow!("Recovered ingest size overflow"))?;
                }
                if record
                    .files
                    .first()
                    .is_some_and(|f| super::is_video(&f.source))
                {
                    progress.videos += 1;
                } else if !record.files.is_empty() {
                    progress.photos += 1;
                }
            }
            progress.total = progress.total.max(data.len());
            progress.errors.push("Import job was interrupted or its final history update failed; committed groups were retained; unfinished work was not inferred".into());
            tx.execute("UPDATE ingest_jobs SET finished=?2,counts=?3,bytes=?4,errors=?5,verification='failed' WHERE id=?1 AND verification IN ('running','finalizing') AND finished IS NULL", params![id, chrono::Utc::now().timestamp_millis(), serde_json::to_string(&progress)?, progress.bytes, serde_json::to_string(&progress.errors)?])?;
        }
        tx.commit()?;
        Ok(jobs.len())
    }
    pub fn ingest_finish(&self, progress: &super::Progress) -> Result<()> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let finished =
            (progress.phase != Phase::Finalizing).then(|| chrono::Utc::now().timestamp_millis());
        connection.execute("UPDATE ingest_jobs SET finished=?2,counts=?3,bytes=?4,errors=?5,verification=?6 WHERE id=?1", params![progress.job_id, finished, serde_json::to_string(progress)?, progress.bytes, serde_json::to_string(&progress.errors)?, progress.phase.as_str()])?;
        Ok(())
    }
    /// Files are verified, published and synced before this transaction. A failed
    /// commit causes the caller to roll back the batch's new filesystem entries.
    /// Counters and photo decisions are committed with the import records, never
    /// during planning. One transaction (one WAL sync) covers the whole batch.
    pub(crate) fn ingest_commit_batch(
        &self,
        items: &[(&ImportRecord, Option<&IngestGroup>, Option<&str>)],
    ) -> Result<Vec<CommittedIds>> {
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = connection.transaction()?;
        let mut ids = Vec::with_capacity(items.len());
        for &(record, group, day) in items {
            ids.push(insert_record(&tx, record, group, day)?);
        }
        tx.commit()?;
        Ok(ids)
    }
    /// All-or-nothing: a failure marks none of the groups, so the worker's scan
    /// state (refreshed only on success) never disagrees with the catalog.
    pub fn ingest_mark_imported(&self, groups: &[IngestGroup]) -> Result<usize> {
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = connection.transaction()?;
        for group in groups {
            insert_record(&tx, &ImportRecord::marked(group), None, None)?;
        }
        tx.commit()?;
        Ok(groups.len())
    }
}
fn insert_record(
    tx: &rusqlite::Transaction<'_>,
    record: &ImportRecord,
    group: Option<&IngestGroup>,
    day: Option<&str>,
) -> Result<CommittedIds> {
    // Statement::insert captures the receipt rowid before any counter or photo writes.
    let record_id = tx
        .prepare_cached(
            "INSERT INTO ingest_log(source_volume,source_relative,original_filename,size,mtime_ns,
            capture_ms,capture_kind,content_hash,destinations,backups,job_id,imported_at,data)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        )?
        .insert(params![
            record.source_volume,
            record.source_relative.to_string_lossy(),
            record.original_filename,
            record.size,
            record.mtime_ns,
            record.capture_ms,
            record.capture_kind,
            record.content_hash,
            serde_json::to_string(&record.destinations)?,
            serde_json::to_string(&record.backups)?,
            record.job_id,
            record.imported_at,
            serde_json::to_string(record)?,
        ])?;
    if let Some(day) = day {
        let mut increment = tx.prepare_cached(
            "INSERT INTO ingest_sequences(key,value) VALUES(?1,1) ON CONFLICT(key) DO UPDATE SET value=value+1",
        )?;
        for key in ["stored".to_string(), format!("day:{day}")] {
            increment.execute([key])?;
        }
    }
    let mut ids = CommittedIds {
        record_id,
        photo: None,
    };
    if let Some(group) = group.filter(|g| g.kind == "photo")
        && let Some(file) = record.files.first()
    {
        let mut photo = group.photo.clone();
        photo.source = PhotoSource::Local;
        photo.id = 0;
        photo.path = file.destinations[0].clone();
        photo.filename = photo
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        photo.folder = photo
            .path
            .parent()
            .unwrap_or(Path::new(""))
            .to_string_lossy()
            .into_owned();
        photo.companion_path = group
            .companion
            .as_ref()
            .and_then(|companion| record.files.iter().find(|f| f.source == companion.path))
            .and_then(|f| f.destinations.first())
            .cloned();
        // The primary gets its own row below. As in folder indexing, keep
        // independently cataloged JPEGs and established RAW owners intact.
        // A verified copy alone never transfers another photo's decisions.
        if let Some(companion) = &photo.companion_path
            && tx
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM photos WHERE path=?1)
                         OR EXISTS(SELECT 1 FROM photos WHERE source_device IS NULL
                                   AND json_extract(data,'$.companion_path')=?1 AND path<>?2)",
                )?
                .query_one(
                    params![companion.to_string_lossy(), photo.path.to_string_lossy()],
                    |row| row.get::<_, bool>(0),
                )?
        {
            photo.companion_path = None;
            photo.companion_modified_at = 0;
            photo.companion_size_bytes = 0;
            // It may have supplied some of the fields.
            photo.metadata_version = 0;
        }
        // A verified pre-existing destination keeps its catalog identity on
        // conflict. Neither the source ID nor last_insert_rowid identifies it.
        let photo_id = tx
            .prepare_cached(
                "INSERT INTO photos(path,modified_at,size_bytes,data,rating,flag,label,trashed)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(path) DO UPDATE SET
             data=excluded.data,modified_at=excluded.modified_at,size_bytes=excluded.size_bytes
             RETURNING id",
            )?
            .query_one(
                params![
                    photo.path.to_string_lossy(),
                    photo.modified_at,
                    photo.size_bytes,
                    serde_json::to_string(&photo)?,
                    photo.rating,
                    photo.flag.as_str(),
                    photo.label.as_str(),
                    photo.trashed,
                ],
                |row| row.get(0),
            )?;
        ids.photo = Some((photo_id, SourceIdentity::local(&photo)));
        if group.photo.id != 0 {
            tx.prepare_cached(
                "UPDATE photos SET rating=?2,flag=?3,label=?4,trashed=?5 WHERE path=?1",
            )?
            .execute(params![
                photo.path.to_string_lossy(),
                photo.rating,
                photo.flag.as_str(),
                photo.label.as_str(),
                photo.trashed
            ])?;
        }
    }
    Ok(ids)
}

// Both History and job completion load this page.
// Scanning ingest_recent backwards orders equal timestamps by descending rowid
// (ingest_log.id), so SQLite can stop at LIMIT without sorting receipt JSON.
const RECENT_RECORDS: &str =
    "SELECT data FROM ingest_log ORDER BY imported_at DESC,id DESC LIMIT ?1";
const RECENT_JOBS: &str =
    "SELECT id,started,finished,source,options,counts,bytes,errors,verification
    FROM ingest_jobs ORDER BY started DESC LIMIT ?1";

struct HistoryJob {
    id: String,
    started: i64,
    finished: Option<i64>,
    source: String,
    options: String,
    counts: String,
    bytes: u64,
    errors: String,
    verification: String,
}

impl HistoryJob {
    fn into_value(self) -> Value {
        // Legacy job fields may be malformed. Receipts below remain strict.
        let parse = |text: &str| serde_json::from_str(text).unwrap_or(Value::Null);
        Value::Object(Map::from_iter([
            ("id".into(), self.id.into()),
            ("started".into(), self.started.into()),
            ("finished".into(), self.finished.into()),
            ("source".into(), self.source.into()),
            ("options".into(), parse(&self.options)),
            ("counts".into(), parse(&self.counts)),
            ("bytes".into(), self.bytes.into()),
            ("errors".into(), parse(&self.errors)),
            ("verification".into(), self.verification.into()),
        ]))
    }
}

impl Catalog {
    pub fn ingest_history(&self, limit: usize) -> Result<Value> {
        let limit = limit.min(1000);
        let (jobs, records, count) = {
            let connection = self
                .connection
                .lock()
                .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
            let mut query = connection.prepare_cached(RECENT_JOBS)?;
            let jobs = query
                .query_map([limit], |row| {
                    Ok(HistoryJob {
                        id: row.get(0)?,
                        started: row.get(1)?,
                        finished: row.get(2)?,
                        source: row.get(3)?,
                        options: row.get(4)?,
                        counts: row.get(5)?,
                        bytes: row.get(6)?,
                        errors: row.get(7)?,
                        verification: row.get(8)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut query = connection.prepare_cached(RECENT_RECORDS)?;
            let records = query
                .query_map([limit], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let count: u64 =
                connection.query_row("SELECT count(*) FROM ingest_log", [], |row| row.get(0))?;
            (jobs, records, count)
        };
        // Each job may include thousands of selected_ids. Release the catalog
        // before parsing, then move the arrays into the response exactly once.
        let jobs = jobs.into_iter().map(HistoryJob::into_value).collect();
        let records = records
            .into_iter()
            .map(|s| serde_json::from_str(&s))
            .collect::<serde_json::Result<Vec<_>>>()?;
        Ok(Value::Object(Map::from_iter([
            ("jobs".into(), Value::Array(jobs)),
            ("records".into(), Value::Array(records)),
            ("total_imported_groups".into(), count.into()),
        ])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{Connection, StatementStatus};

    fn seed_history(db: &Connection, count: usize, padding: usize) -> Result<()> {
        // Include ties and out-of-order rows so taking the largest IDs alone fails.
        db.execute(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<?1)
             INSERT INTO ingest_log(source_volume,source_relative,original_filename,size,
                 mtime_ns,capture_kind,destinations,backups,job_id,imported_at,data)
             SELECT 'card','image','IMG'||n,10000+n,100000+n,'mtime','[]','[]',
                 'job-'||((n+99)/100),CASE WHEN n%10=0 THEN 0 ELSE n/4 END,
                 json_object('receipt',n,'details',printf('%0*d',?2,0)) FROM seq",
            params![count, padding],
        )?;
        db.execute(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<?1)
             INSERT INTO ingest_jobs(id,started,source,options,counts,errors,verification)
             SELECT 'job-'||n,n,'card','{}','{}','[]','completed' FROM seq",
            [count.div_ceil(100)],
        )?;
        Ok(())
    }

    fn check_history(catalog: &Catalog) -> Result<()> {
        let page = catalog.ingest_history(3)?;
        assert_eq!(page["total_imported_groups"], 2000);
        assert_eq!(page["jobs"][0]["id"], "job-20");
        assert_eq!(page["records"][0]["receipt"], 1999);
        assert_eq!(page["records"][1]["receipt"], 1998);
        assert_eq!(page["records"][2]["receipt"], 1997);
        let db = catalog.connection.lock().unwrap();
        for sql in [RECENT_RECORDS, RECENT_JOBS] {
            let mut query = db.prepare(sql)?;
            let rows = query
                .query_map([3], |_| Ok(()))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(rows.len(), 3);
            assert_eq!(query.get_status(StatementStatus::Sort), 0);
            // SQLite can count steps along an ordered index as scan steps.
            assert!(query.get_status(StatementStatus::FullscanStep) <= 3);
            assert!(query.get_status(StatementStatus::VmStep) < 1024);
        }
        Ok(())
    }

    #[test]
    fn history_reads_only_the_latest_page_on_new_and_upgraded_catalogs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("catalog.db");
        let catalog = Catalog::open(&path)?;
        seed_history(&catalog.connection.lock().unwrap(), 2000, 0)?;
        check_history(&catalog)?;
        // Reopen the same populated tables with the pre-index schema.
        catalog
            .connection
            .lock()
            .unwrap()
            .execute_batch("DROP INDEX ingest_recent; DROP INDEX ingest_jobs_recent;")?;
        drop(catalog);
        check_history(&Catalog::open(&path)?)
    }

    #[test]
    fn history_keeps_full_selections_legacy_nulls_and_strict_receipt_errors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let catalog = Catalog::open(&dir.path().join("catalog.db"))?;
        let options = serde_json::json!({
            "job_code": "Réception",
            "selected_ids": (0..12_000).rev().collect::<Vec<_>>(),
            "backup_roots": ["/backup"]
        });
        {
            let db = catalog.connection.lock().unwrap();
            seed_history(&db, 2, 0)?;
            db.execute_batch(
                "UPDATE ingest_jobs SET options='{',counts='bad',errors='[';
                 UPDATE ingest_log SET data=json_object('receipt',id);",
            )?;
            db.execute(
                r#"INSERT INTO ingest_jobs(id,started,finished,source,options,counts,bytes,errors,verification)
                   VALUES('latest',2,3,'card2',?1,'{"completed":1}',5000000000,'["disk"]','failed')"#,
                [options.to_string()],
            )?;
        }
        assert_eq!(
            catalog.ingest_history(2)?,
            serde_json::json!({
                "jobs": [
                    {"id":"latest","started":2,"finished":3,"source":"card2",
                     "options":options,"counts":{"completed":1},"bytes":5_000_000_000u64,
                     "errors":["disk"],"verification":"failed"},
                    {"id":"job-1","started":1,"finished":null,"source":"card",
                     "options":null,"counts":null,"bytes":0,"errors":null,"verification":"completed"}
                ],
                "records":[{"receipt":2},{"receipt":1}],
                "total_imported_groups":2
            })
        );
        catalog
            .connection
            .lock()
            .unwrap()
            .execute("UPDATE ingest_log SET data='invalid' WHERE id=1", [])?;
        assert_eq!(catalog.ingest_history(1)?["total_imported_groups"], 2);
        let error = catalog.ingest_history(2).unwrap_err();
        assert!(error.is::<serde_json::Error>());
        Ok(())
    }

    #[test]
    #[ignore = "compares History before and after migration on 100,000 synthetic receipts"]
    fn bench_ingest_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("catalog.db");
        let catalog = Catalog::open(&path)?;
        {
            let db = catalog.connection.lock().unwrap();
            db.execute_batch("DROP INDEX ingest_recent; DROP INDEX ingest_jobs_recent;")?;
            seed_history(&db, 100_000, 1300)?;
        }
        let measure = |catalog: &Catalog, label: &str| -> Result<_> {
            let expected = catalog.ingest_history(100)?;
            for _ in 0..3 {
                let start = std::time::Instant::now();
                let page = catalog.ingest_history(100)?;
                eprintln!("History {label}: {:?}", start.elapsed());
                assert_eq!(page, expected);
            }
            Ok(expected)
        };
        let before = measure(&catalog, "unindexed")?;
        drop(catalog);
        assert_eq!(measure(&Catalog::open(&path)?, "indexed")?, before);
        Ok(())
    }

    #[test]
    fn metadata_lookups_reuse_one_indexed_query_when_the_inputs_change() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        let tx = db.transaction()?;
        migrate(&tx)?;
        tx.execute_batch(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<256)
             INSERT INTO ingest_log(source_volume,source_relative,original_filename,size,
                 mtime_ns,capture_ms,capture_kind,destinations,backups,job_id,imported_at,data)
             SELECT 'card','image','IMG'||n,10000+n,100000+n,2000+n,'exif','[]','[]','job',n,'{}'
             FROM seq;",
        )?;
        let mut lookup = tx.prepare_cached(METADATA_MATCH)?;
        for index in 1..=512 {
            let capture = (index % 2 == 0).then_some(2000 + index);
            let matched = lookup
                .query_row(
                    params![
                        format!("IMG{index}"),
                        10000 + index,
                        capture,
                        0,
                        200000,
                        100000 + index,
                        900_000_000_000i64
                    ],
                    |row| Ok((row.get::<_, i32>(1)?, row.get::<_, bool>(4)?)),
                )
                .optional()?;
            assert_eq!(
                matched,
                (index <= 256).then_some((index, capture.is_some()))
            );
        }
        assert_eq!(lookup.get_status(StatementStatus::FullscanStep), 0);
        assert_eq!(lookup.get_status(StatementStatus::RePrepare), 0);
        Ok(())
    }

    #[test]
    fn mtime_lookups_bound_reused_names_by_day_and_keep_all_timezone_matches() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        let tx = db.transaction()?;
        migrate(&tx)?;
        // Three receipts per shoot, with and without EXIF. The third receipt
        // predates the first two, which tie. Other shoots are three days apart.
        tx.execute(
            "WITH RECURSIVE seq(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM seq WHERE n<1023)
             INSERT INTO ingest_log(source_volume,source_relative,original_filename,size,
                 mtime_ns,capture_ms,capture_kind,destinations,backups,job_id,imported_at,data)
             SELECT 'card','image','A.JPG',42,(n/3)*3*?1,CASE WHEN n%2=0 THEN 100 END,
                 CASE WHEN n%2=0 THEN 'exif' ELSE 'mtime' END,'[]','[]','job',
                 CASE WHEN n%3=2 THEN 9 ELSE 10 END,'{}' FROM seq",
            [DAY_NS],
        )?;
        tx.execute_batch("ANALYZE")?;
        let mut lookup = tx.prepare_cached(MTIME_MATCH)?;
        for stamp in [
            -DAY_NS,
            -QUARTER_HOUR_NS,
            0,
            QUARTER_HOUR_NS,
            DAY_NS,
            -1,
            1,
            -DAY_NS - QUARTER_HOUR_NS,
            DAY_NS + QUARTER_HOUR_NS,
        ] {
            let rows = lookup
                .query_map(
                    params![
                        "A.JPG",
                        42,
                        stamp - DAY_NS,
                        stamp + DAY_NS,
                        stamp,
                        QUARTER_HOUR_NS
                    ],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(4)?)),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if stamp.abs() <= DAY_NS && stamp % QUARTER_HOUR_NS == 0 {
                assert_eq!(rows, [(2, false), (1, false), (3, false)]);
            } else {
                assert!(rows.is_empty());
            }
        }
        assert_eq!(lookup.get_status(StatementStatus::FullscanStep), 0);
        assert_eq!(lookup.get_status(StatementStatus::RePrepare), 0);
        // A prefix-only index search still visits all 1,024 same-name rows
        // per query without counting a single full scan step.
        assert!(lookup.get_status(StatementStatus::VmStep) < 4096);
        Ok(())
    }
}
