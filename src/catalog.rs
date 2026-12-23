use crate::model::{ColorLabel, Flag, Photo, PhotoDecision, PhotoSource, RemoteSource};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

// Explicit exports use the primary key in ID order, including scoped Picks.
// Only a whole-library Picks export needs to walk the flag index.
const EXPORT_SCOPE_QUERY: &str = "SELECT id,data,rating,flag,label,trashed FROM photos
    WHERE id IN (SELECT value FROM json_each(?1))
      AND trashed=0 AND (?2=0 OR flag='pick') ORDER BY id";
const EXPORT_BATCH_THRESHOLD: usize = 64;

fn validate_remote_path(path: &Path) -> Result<()> {
    anyhow::ensure!(
        !path.as_os_str().is_empty()
            && path
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        "Invalid remote relative path"
    );
    Ok(())
}

/// Staging tokens of syncs in progress in this process, never pruned.
fn live_stage_tokens() -> std::sync::MutexGuard<'static, HashSet<String>> {
    static LIVE: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    LIVE.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
/// A live remote staging token; see [`Catalog::remote_stage_token`].
#[derive(Debug)]
pub struct StageToken(String);
impl std::ops::Deref for StageToken {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}
impl Drop for StageToken {
    fn drop(&mut self) {
        live_stage_tokens().remove(&self.0);
    }
}
/// How [`Catalog::publish_remote_sync`] publishes a staged batch.
#[derive(Clone, Copy, Debug)]
pub struct RemotePublish<'a> {
    pub revision: u64,
    /// The agent's revision-history identity, stored with the cursor. None
    /// (older agent) keeps the stored identity.
    pub history: Option<&'a str>,
    /// Since revision zero: records not restaged become unavailable.
    pub full: bool,
    /// Rows the caller staged (sum of `stage_remote` results), verified.
    pub staged_rows: Option<usize>,
}

mod changes;
pub(crate) use changes::PhotoCursor;
mod export;
mod library;
pub use library::{ScanCleanup, SidecarSync};

/// Minimal read-set for an incremental scan; avoids deserializing every Photo.
pub(crate) struct IndexedFile {
    pub modified_at: i64,
    pub size_bytes: u64,
    pub companion_path: Option<PathBuf>,
    pub companion_modified_at: i64,
    pub companion_size_bytes: u64,
    pub metadata_version: u32,
}
/// One row of [`Catalog::photo_revisions`].
pub struct PhotoRevision {
    /// Changes whenever `data` is written; never reused within a catalog.
    pub revision: i64,
    pub decision: PhotoDecision,
    /// Parsed only when requested; carries the same decisions.
    pub photo: Option<Photo>,
}
#[derive(Clone)]
pub struct Catalog {
    pub(crate) connection: Arc<Mutex<Connection>>,
    // Guarded by the connection lock. Clones share one temporary change set.
    photo_epoch: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) ingest_lock: Arc<Mutex<()>>,
    pub(crate) library: Arc<library::LibraryState>,
    path: PathBuf,
}
impl Catalog {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let mut db = Connection::open(path).context("Open local photo catalog")?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA mmap_size=268435456;")?;
        // A new library pays for just one FULL-synchronous commit. A failed
        // upgrade leaves the previous schema and decisions intact.
        let connection = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        connection.execute_batch("
          CREATE TABLE IF NOT EXISTS photos (
            id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, modified_at INTEGER NOT NULL,
            size_bytes INTEGER NOT NULL, rating INTEGER NOT NULL DEFAULT 0 CHECK(rating BETWEEN 0 AND 5),
            flag TEXT NOT NULL DEFAULT 'none', label TEXT NOT NULL DEFAULT '', data TEXT NOT NULL);
          CREATE INDEX IF NOT EXISTS photos_flag ON photos(flag);
          CREATE INDEX IF NOT EXISTS photos_companion ON photos(json_extract(data,'$.companion_path')) WHERE json_extract(data,'$.companion_path') IS NOT NULL;
          CREATE TABLE IF NOT EXISTS sources(path TEXT PRIMARY KEY);")?;
        // An independent decision column preserves Trash through metadata refresh
        // and in-place JPEG→RAW promotion. Old catalogs migrate without rewriting
        // metadata blobs or retiring IDs.
        let columns = connection
            .prepare("PRAGMA table_info(photos)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !columns.iter().any(|c| c == "trashed") {
            connection.execute_batch("ALTER TABLE photos ADD COLUMN trashed INTEGER NOT NULL DEFAULT 0 CHECK(trashed IN (0,1));")?;
        }
        // Add source columns independently of the metadata JSON. Existing IDs,
        // path uniqueness and decisions remain untouched during migration.
        if !columns.iter().any(|c| c == "source_device") {
            connection.execute_batch("
                ALTER TABLE photos ADD COLUMN source_device TEXT;
                ALTER TABLE photos ADD COLUMN source_root TEXT;
                ALTER TABLE photos ADD COLUMN source_volume TEXT;
                ALTER TABLE photos ADD COLUMN source_relative TEXT;
                CREATE UNIQUE INDEX photos_remote_identity ON photos(source_device,source_root,source_volume,source_relative) WHERE source_device IS NOT NULL;")?;
        }
        // A catalog-wide counter stamps every metadata write, so snapshots
        // reparse only rows whose `data` changed. Triggers live in the file:
        // older builds that write `data` keep the stamps current, and they
        // never read the extra column. Existing rows keep revision 0, which
        // no write after this migration produces.
        if !columns.iter().any(|c| c == "data_rev") {
            connection.execute_batch(
                "ALTER TABLE photos ADD COLUMN data_rev INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        connection.execute_batch("CREATE TABLE IF NOT EXISTS photo_revision(id INTEGER PRIMARY KEY CHECK(id=1),value INTEGER NOT NULL);
            INSERT OR IGNORE INTO photo_revision(id,value) VALUES(1,0);
            CREATE TRIGGER IF NOT EXISTS photos_data_rev_insert AFTER INSERT ON photos BEGIN
              UPDATE photo_revision SET value=value+1 WHERE id=1;
              UPDATE photos SET data_rev=(SELECT value FROM photo_revision WHERE id=1) WHERE id=NEW.id;
            END;
            CREATE TRIGGER IF NOT EXISTS photos_data_rev_update AFTER UPDATE OF data ON photos BEGIN
              UPDATE photo_revision SET value=value+1 WHERE id=1;
              UPDATE photos SET data_rev=(SELECT value FROM photo_revision WHERE id=1) WHERE id=NEW.id;
            END;")?;
        connection.execute_batch("CREATE TABLE IF NOT EXISTS remote_cursors(device TEXT,root TEXT,revision INTEGER NOT NULL,PRIMARY KEY(device,root));
            CREATE TABLE IF NOT EXISTS remote_stage(token TEXT,path TEXT,data TEXT,PRIMARY KEY(token,path));")?;
        // Nullable and ignored by older versions, which update only revision.
        let cursor_columns = connection
            .prepare("PRAGMA table_info(remote_cursors)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !cursor_columns.iter().any(|c| c == "history") {
            connection.execute_batch("ALTER TABLE remote_cursors ADD COLUMN history TEXT;")?;
        }
        connection.execute_batch("CREATE TABLE IF NOT EXISTS exact_hashes(path TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,sample TEXT NOT NULL,full_hash TEXT);")?;
        crate::folders::migrate(&connection)?;
        crate::ingest::store::migrate(&connection)?;
        library::migrate(&connection)?;
        connection.commit()?;
        Ok(Self {
            ingest_lock: Arc::new(Mutex::new(())),
            library: Arc::default(),
            connection: Arc::new(Mutex::new(db)),
            photo_epoch: Arc::default(),
            path: path.to_path_buf(),
        })
    }
    /// Runs after queued decisions have committed, on a background actor.
    pub fn flush(&self) -> Result<()> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let (busy, _, _): (i64, i64, i64) =
            conn.query_row("PRAGMA wal_checkpoint(FULL)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        if busy != 0 {
            bail!(
                "Catalog checkpoint blocked by another reader; committed decisions remain durable in the WAL"
            );
        }
        Ok(())
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn register_source(&self, path: &Path) -> Result<()> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        conn.execute(
            "INSERT OR IGNORE INTO sources(path) VALUES(?1)",
            [path.canonicalize()?.to_string_lossy()],
        )?;
        Ok(())
    }
    /// Compatibility entry point for picks and generated XMP exports.
    pub fn prepare_export(
        &self,
        destination: &Path,
        picks: bool,
        ids: &[i64],
    ) -> Result<ExportPlan> {
        self.prepare_export_kind(destination, ExportKind::from_picks(picks), ids)
    }

    /// Capture decisions before dispatch. Only Picks can use an empty scope
    /// to mean the whole catalog. A selection must resolve in full.
    pub fn prepare_export_kind(
        &self,
        destination: &Path,
        kind: ExportKind,
        ids: &[i64],
    ) -> Result<ExportPlan> {
        if kind == ExportKind::Selection && ids.is_empty() {
            bail!("Select at least one photo to export");
        }
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let mut photos = Vec::new();
        if kind == ExportKind::Picks && ids.is_empty() {
            // The flag index limits snapshot work to the actual export set.
            let mut stmt = conn.prepare_cached("SELECT id,data,rating,flag,label,trashed FROM photos WHERE flag='pick' AND trashed=0 ORDER BY id")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                photos.push(photo_from_row(row)?);
            }
        } else {
            let mut selected = ids.to_vec();
            selected.sort_unstable();
            selected.dedup();
            if selected.len() >= EXPORT_BATCH_THRESHOLD {
                // One read snapshot for the batch. Preserve the first missing
                // selection error even if a later photo has damaged metadata.
                let mut stmt = conn.prepare_cached(EXPORT_SCOPE_QUERY)?;
                let mut rows = stmt.query(params![
                    serde_json::to_string(&selected)?,
                    kind == ExportKind::Picks
                ])?;
                while let Some(row) = rows.next()? {
                    if kind == ExportKind::Selection
                        && selected.get(photos.len()) != Some(&row.get::<_, i64>(0)?)
                    {
                        break;
                    }
                    photos.push(photo_from_row(row)?);
                }
            } else {
                // A handful of IDs avoids JSON and temporary IN-list setup.
                let mut stmt = conn.prepare_cached(if kind == ExportKind::Picks {
                    "SELECT id,data,rating,flag,label,trashed FROM photos WHERE id=?1 AND flag='pick' AND trashed=0"
                } else {
                    "SELECT id,data,rating,flag,label,trashed FROM photos WHERE id=?1 AND trashed=0"
                })?;
                for &id in &selected {
                    let mut rows = stmt.query([id])?;
                    if let Some(row) = rows.next()? {
                        photos.push(photo_from_row(row)?);
                    } else if kind == ExportKind::Selection {
                        break;
                    }
                }
            }
            if kind == ExportKind::Selection && photos.len() != selected.len() {
                bail!(
                    "A selected photo is missing or in Trash. Check the selection and try again."
                );
            }
        }
        let mut stmt = conn.prepare("SELECT path FROM sources")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut source_roots = Vec::new();
        for row in rows {
            source_roots.push(PathBuf::from(row?));
        }
        for photo in &photos {
            photo.require_local("Export and XMP writing")?;
        }
        Ok(ExportPlan {
            photos,
            destination: destination.to_path_buf(),
            video_destination: None,
            kind,
            source_roots,
        })
    }
    pub(crate) fn fingerprints(
        &self,
        root: &Path,
    ) -> Result<std::collections::HashMap<PathBuf, IndexedFile>> {
        let root = root
            .to_str()
            .context("Source root is not valid UTF-8")?
            .trim_end_matches('/');
        // The path UNIQUE index supplies exactly this root's descendants. '/' sorts
        // immediately before '0', so this range also includes arbitrary UTF-8 names.
        let lower = format!("{root}/");
        let upper = format!("{root}0");
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        // Decode the small fingerprint read-set in one pass over borrowed JSON.
        // Multiple json_extract expressions repeatedly traverse the same blob.
        #[derive(Default, serde::Deserialize)]
        #[serde(default)]
        struct MetadataFingerprint {
            companion_path: Option<PathBuf>,
            companion_modified_at: i64,
            companion_size_bytes: u64,
            metadata_version: u32,
        }
        let mut stmt = conn.prepare_cached(
            "SELECT path,modified_at,size_bytes,data FROM photos WHERE source_device IS NULL AND path>=?1 AND path<?2",
        )?;
        let mut rows = stmt.query(params![lower, upper])?;
        let mut entries = HashMap::new();
        while let Some(row) = rows.next()? {
            let metadata: MetadataFingerprint = serde_json::from_str(row.get_ref(3)?.as_str()?)?;
            entries.insert(
                PathBuf::from(row.get_ref(0)?.as_str()?),
                IndexedFile {
                    modified_at: row.get(1)?,
                    size_bytes: row.get::<_, i64>(2)? as u64,
                    companion_path: metadata.companion_path,
                    companion_modified_at: metadata.companion_modified_at,
                    companion_size_bytes: metadata.companion_size_bytes,
                    metadata_version: metadata.metadata_version,
                },
            );
        }
        Ok(entries)
    }
    pub fn photos(&self) -> Result<Vec<Photo>> {
        self.read_photos(
            "SELECT id,data,rating,flag,label,trashed FROM photos WHERE offline=0 ORDER BY id",
            [],
        )
    }

    /// Same snapshot as `photos`, restricted to the requested IDs. One bound
    /// array keeps even large selections in a single SQLite read transaction.
    /// IN probes the primary key and returns each existing ID at most once.
    pub(crate) fn photos_by_id(&self, ids: &[i64]) -> Result<Vec<Photo>> {
        self.read_photos(
            "SELECT id,data,rating,flag,label,trashed FROM photos
             WHERE offline=0 AND id IN (SELECT value FROM json_each(?1)) ORDER BY id",
            [serde_json::to_string(ids)?],
        )
    }

    fn read_photos(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Photo>> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let mut stmt = conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;
        let mut photos = Vec::new();
        let mut reader = PhotoReader::default();
        while let Some(row) = rows.next()? {
            reader.push(row, |photo| photos.push(photo))?;
        }
        reader.finish(|photo| photos.push(photo))?;
        Ok(photos)
    }
    /// Every photo in ID order with its metadata revision and decisions;
    /// `data` is parsed only for rows where `reparse(id, revision)` holds.
    /// Parsed rows equal the corresponding [`Catalog::photos`] rows.
    pub fn photo_revisions(
        &self,
        reparse: impl FnMut(i64, i64) -> bool,
    ) -> Result<Vec<PhotoRevision>> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        changes::read_revisions(&conn, None, reparse)
    }
    pub fn set_rating(&self, id: i64, rating: u8) -> Result<()> {
        if rating > 5 {
            bail!("Rating must be between 0 and 5");
        }
        self.update(id, "rating", &rating.to_string())
    }
    /// Reconcile only paths actually removed by an explicit filesystem action.
    /// A partial photo-group operation may leave its original in place: retain
    /// that record and its decisions, but retire the missing companion pointer.
    /// Filesystem operations must finish before this transaction begins.
    pub fn reconcile_deleted_files(&self, paths: &[PathBuf]) -> Result<usize> {
        if paths.is_empty() {
            return Ok(0);
        }
        let mut removed = HashSet::new();
        for path in paths {
            match fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("Check removed photo path"),
                Ok(_) => bail!(
                    "A file reappeared at {}; its catalog record was retained",
                    path.display()
                ),
            }
            removed.insert(path.clone());
        }
        let _ingest = self
            .ingest_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Ingest lock poisoned"))?;
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let transaction = connection.transaction()?;
        let mut original_ids = Vec::new();
        let mut companions = Vec::new();
        {
            // Both branches use the existing path/companion indices, so a small
            // deletion does not deserialize an entire large catalog.
            let mut statement = transaction.prepare("SELECT id,path,data FROM photos WHERE source_device IS NULL AND (path=?1 OR json_extract(data,'$.companion_path')=?1)")?;
            let mut seen = HashSet::new();
            for removed_path in &removed {
                let mut rows = statement.query([removed_path.to_string_lossy()])?;
                while let Some(row) = rows.next()? {
                    let id: i64 = row.get(0)?;
                    if !seen.insert(id) {
                        continue;
                    }
                    let path = PathBuf::from(row.get::<_, String>(1)?);
                    if removed.contains(&path) {
                        original_ids.push(id);
                        continue;
                    }
                    let mut metadata: serde_json::Value =
                        serde_json::from_str(row.get_ref(2)?.as_str()?)?;
                    let companion = metadata
                        .get("companion_path")
                        .and_then(serde_json::Value::as_str);
                    if companion.is_some_and(|path| removed.contains(Path::new(path))) {
                        let object = metadata
                            .as_object_mut()
                            .context("Photo metadata is not an object")?;
                        object.insert("companion_path".into(), serde_json::Value::Null);
                        object.insert("companion_size_bytes".into(), 0.into());
                        object.insert("companion_modified_at".into(), 0.into());
                        object.insert("metadata_version".into(), 0.into());
                        companions.push((id, serde_json::to_string(&metadata)?));
                    }
                }
            }
        }
        {
            let mut delete = transaction
                .prepare_cached("DELETE FROM photos WHERE id=?1 AND source_device IS NULL")?;
            for id in &original_ids {
                delete.execute([id])?;
            }
            let mut update = transaction.prepare_cached(
                "UPDATE photos SET data=?1 WHERE id=?2 AND source_device IS NULL",
            )?;
            for (id, data) in companions {
                update.execute(params![data, id])?;
            }
            let mut forget_hash =
                transaction.prepare_cached("DELETE FROM exact_hashes WHERE path=?1")?;
            for path in removed {
                forget_hash.execute([path.to_string_lossy()])?;
            }
        }
        transaction.commit()?;
        Ok(original_ids.len())
    }
    pub fn set_flag(&self, id: i64, flag: Flag) -> Result<()> {
        self.update(id, "flag", flag.as_str())
    }
    pub fn set_label(&self, id: i64, label: ColorLabel) -> Result<()> {
        self.update(id, "label", label.as_str())
    }
    fn update(&self, id: i64, column: &str, value: &str) -> Result<()> {
        let _sidecars = self.sidecar_guard()?;
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = conn.transaction()?;
        if tx.execute(
            &format!("UPDATE photos SET {column}=?1 WHERE id=?2"),
            params![value, id],
        )? == 0
        {
            bail!("Photo {id} does not exist");
        }
        // Sidecar mirroring is best effort and shares this commit.
        let _ = self.mirror_decisions(&tx, &[id]);
        tx.commit()?;
        Ok(())
    }
    /// Metadata batches preserve all user decisions when a source changes.
    pub fn upsert_photos(&self, photos: &[Photo]) -> Result<usize> {
        self.index_batch(photos, None)
    }
    /// An interactive scan can register its canonical source atomically
    /// with its first photos, using a single FULL-synchronous commit.
    pub(crate) fn index_batch(&self, photos: &[Photo], source: Option<&Path>) -> Result<usize> {
        for photo in photos {
            photo.require_local("Local indexing")?;
        }
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = conn.transaction()?;
        if let Some(root) = source {
            tx.execute(
                "INSERT OR IGNORE INTO sources(path) VALUES(?1)",
                [root.to_string_lossy()],
            )?;
        }
        {
            let mut existing = tx.prepare_cached("SELECT id FROM photos WHERE path=?1")?;
            let mut owner=tx.prepare_cached("SELECT id FROM photos WHERE source_device IS NULL AND json_extract(data,'$.companion_path')=?1 AND path<>?2 LIMIT 1")?;
            let mut promote = tx.prepare_cached(
                "UPDATE photos SET path=?1,modified_at=?2,size_bytes=?3,data=?4 WHERE id=?5",
            )?;
            let mut upsert=tx.prepare_cached("INSERT INTO photos(path,modified_at,size_bytes,data) VALUES(?1,?2,?3,?4) ON CONFLICT(path) DO UPDATE SET modified_at=excluded.modified_at,size_bytes=excluded.size_bytes,data=excluded.data")?;
            // A shared companion gets at most one deterministic owner per batch.
            let mut ordered: Vec<_> = photos.iter().collect();
            ordered.sort_by(|a, b| a.path.cmp(&b.path));
            for photo in ordered {
                let path = photo.path.to_string_lossy();
                let source_id: Option<i64> = existing
                    .query_row([path.as_ref()], |r| r.get(0))
                    .optional()?;
                let mut metadata = std::borrow::Cow::Borrowed(photo);
                let mut promotion = None;
                if let Some(companion) = &photo.companion_path {
                    let companion_path = companion.to_string_lossy();
                    let companion_id: Option<i64> = existing
                        .query_row([companion_path.as_ref()], |r| r.get(0))
                        .optional()?;
                    let claimed: Option<i64> = owner
                        .query_row(params![companion_path.as_ref(), path.as_ref()], |r| {
                            r.get(0)
                        })
                        .optional()?;
                    if companion == &photo.path
                        || claimed.is_some()
                        || (source_id.is_some() && companion_id.is_some())
                    {
                        // Already-distinct identities may have history/outbox writes.
                        // Keep both records and their decisions; never retire an ID.
                        let independent = metadata.to_mut();
                        independent.companion_path = None;
                        independent.companion_size_bytes = 0;
                        independent.companion_modified_at = 0;
                    } else if source_id.is_none() {
                        promotion = companion_id;
                    }
                }
                // A folder renamed outside Shadowroom: continue the photo's
                // record (ID and decisions) at its new path.
                if promotion.is_none()
                    && source_id.is_none()
                    && let Some((id, old)) = crate::folders::renamed_record(&tx, photo)?
                {
                    crate::folders::follow_path(&tx, &old, &photo.path)?;
                    promotion = Some(id);
                }
                let data = serde_json::to_string(metadata.as_ref())?;
                if let Some(id) = promotion {
                    // Promote the JPEG record in place: undo, selection and delayed
                    // decision writes continue to address the same logical photo.
                    promote.execute(params![
                        path.as_ref(),
                        photo.modified_at,
                        photo.size_bytes as i64,
                        data,
                        id
                    ])?;
                } else {
                    upsert.execute(params![
                        path.as_ref(),
                        photo.modified_at,
                        photo.size_bytes as i64,
                        data
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(photos.len())
    }
    pub fn remote_revision(&self, device: &str, root: &str) -> Result<u64> {
        Ok(self.remote_cursor(device, root)?.0)
    }
    /// The stored sync cursor and the agent revision-history identity it
    /// belongs to (None: never synced, or synced with an older agent).
    pub fn remote_cursor(&self, device: &str, root: &str) -> Result<(u64, Option<String>)> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        Ok(conn
            .query_row(
                "SELECT revision,history FROM remote_cursors WHERE device=?1 AND root=?2",
                params![device, root],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((0, None)))
    }
    /// Staging is durable and bounded by batches, but invisible until terminal sync.
    pub fn stage_remote(
        &self,
        token: &str,
        device: &str,
        root: &str,
        records: &[crate::remote::protocol::PhotoRecord],
        deleted: &[PathBuf],
    ) -> Result<usize> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = conn.transaction()?;
        // Rows this batch added (a path restaged in the same sync replaces
        // its row). Summed by the caller and verified at publish.
        let mut added = 0;
        {
            let mut insert_new = tx.prepare_cached(
                "INSERT OR IGNORE INTO remote_stage(token,path,data) VALUES(?1,?2,?3)",
            )?;
            let mut replace =
                tx.prepare_cached("UPDATE remote_stage SET data=?3 WHERE token=?1 AND path=?2")?;
            let mut insert = |path: std::borrow::Cow<'_, str>, data: Option<String>| {
                let inserted = insert_new.execute(params![token, path, data])?;
                if inserted == 0 {
                    replace.execute(params![token, path, data])?;
                }
                added += inserted;
                anyhow::Ok(())
            };
            for record in records {
                anyhow::ensure!(
                    record.key.root_id == root,
                    "Remote record belongs to a different root"
                );
                validate_remote_path(&record.key.relative_path)?;
                if let Some(path) = &record.key.companion_path {
                    validate_remote_path(path)?;
                }
                let k = &record.key;
                let mut photo = record.metadata.clone();
                photo.id = 0;
                photo.path = k.relative_path.clone();
                photo.folder = k
                    .relative_path
                    .parent()
                    .unwrap_or(Path::new(""))
                    .to_string_lossy()
                    .into();
                photo.companion_path = k.companion_path.clone();
                photo.size_bytes = k.size_bytes;
                photo.modified_at = k.modified_at;
                photo.companion_size_bytes = k.companion_size_bytes;
                photo.companion_modified_at = k.companion_modified_at;
                photo.rating = 0;
                photo.flag = Flag::None;
                photo.label = ColorLabel::None;
                photo.trashed = false;
                photo.source = PhotoSource::Remote(RemoteSource {
                    device_id: device.into(),
                    root_id: root.into(),
                    volume_id: k.volume_id.clone(),
                    relative_path: k.relative_path.clone(),
                    size_bytes: k.size_bytes,
                    modified_at: k.modified_at,
                    companion_path: k.companion_path.clone(),
                    companion_size_bytes: k.companion_size_bytes,
                    companion_modified_at: k.companion_modified_at,
                    available: true,
                });
                insert(
                    k.relative_path.to_string_lossy(),
                    Some(serde_json::to_string(&photo)?),
                )?;
            }
            for path in deleted {
                validate_remote_path(path)?;
                insert(path.to_string_lossy(), None)?;
            }
        }
        tx.commit()?;
        Ok(added)
    }
    pub fn discard_remote_stage(&self, token: &str) -> Result<()> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        conn.execute("DELETE FROM remote_stage WHERE token=?1", [token])?;
        Ok(())
    }
    /// A fresh staging token, registered as live in this process until
    /// dropped. Its fixed-width hexadecimal creation time sorts tokens by age,
    /// so [`Catalog::prune_remote_stage`] can retire batches that a crashed or
    /// killed sync left behind.
    pub fn remote_stage_token() -> StageToken {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let token = format!("{now:016x}{:032x}", rand::random::<u128>());
        live_stage_tokens().insert(token.clone());
        StageToken(token)
    }
    /// Delete staging batches whose token is older than `max_age` and not live
    /// in this process. The age must exceed the longest sync so that another
    /// process's live sync keeps its rows; a wall-clock jump can still defeat
    /// that, which [`Catalog::publish_remote_sync`]'s row count detects. Tokens
    /// of the older random-only format are left untouched.
    pub fn prune_remote_stage(&self, max_age: std::time::Duration) -> Result<usize> {
        let cutoff = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .saturating_sub(max_age.as_secs());
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = conn.transaction()?;
        let stale: Vec<String> = tx
            .prepare("SELECT DISTINCT token FROM remote_stage WHERE length(token)=48 AND token<?1")?
            .query_map([format!("{cutoff:016x}")], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let live = live_stage_tokens();
        let mut pruned = 0;
        for token in stale.iter().filter(|token| !live.contains(*token)) {
            pruned += tx.execute("DELETE FROM remote_stage WHERE token=?1", [token])?;
        }
        drop(live);
        tx.commit()?;
        Ok(pruned)
    }
    /// [`Catalog::publish_remote_sync`] without the staged-row check.
    pub fn finish_remote_sync(
        &self,
        token: &str,
        device: &str,
        root: &str,
        revision: u64,
        full: bool,
    ) -> Result<()> {
        self.publish_remote_sync(
            token,
            device,
            root,
            &RemotePublish {
                revision,
                history: None,
                full,
                staged_rows: None,
            },
        )
    }
    /// Metadata, tombstones and cursor publish atomically. SQL decision columns
    /// are deliberately absent from the conflict update. A perceptual hash
    /// computed locally for an unchanged remote file survives a resync from an
    /// agent that has none for it, so it is never decoded and hashed again.
    /// With `staged_rows`, a batch that lost rows (pruned by another process
    /// after a clock jump) fails instead of publishing a partial sync.
    pub fn publish_remote_sync(
        &self,
        token: &str,
        device: &str,
        root: &str,
        publish: &RemotePublish,
    ) -> Result<()> {
        let RemotePublish {
            revision,
            history,
            full,
            staged_rows,
        } = *publish;
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = conn.transaction()?;
        if let Some(expected) = staged_rows {
            let staged: i64 = tx.query_row(
                "SELECT count(*) FROM remote_stage WHERE token=?1",
                [token],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                staged as usize == expected,
                "Remote sync staging lost rows ({staged} of {expected}); sync again"
            );
        }
        if full {
            tx.execute("UPDATE photos SET data=json_set(data,'$.source.available',json('false')) WHERE source_device=?1 AND source_root=?2", params![device,root])?;
        }
        tx.execute("UPDATE photos SET data=json_set(data,'$.source.available',json('false')) WHERE source_device=?1 AND source_root=?2 AND source_relative IN (SELECT path FROM remote_stage WHERE token=?3 AND data IS NULL)", params![device,root,token])?;
        tx.execute("INSERT INTO photos(path,modified_at,size_bytes,data,source_device,source_root,source_volume,source_relative)
            SELECT 'remote:'||hex(?2)||':'||hex(?3)||':'||hex(json_extract(data,'$.source.volume_id'))||':'||hex(path),json_extract(data,'$.modified_at'),json_extract(data,'$.size_bytes'),data,?2,?3,json_extract(data,'$.source.volume_id'),path
            FROM remote_stage WHERE token=?1 AND data IS NOT NULL
            ON CONFLICT(path) DO UPDATE SET modified_at=excluded.modified_at,size_bytes=excluded.size_bytes,data=CASE
              WHEN json_extract(excluded.data,'$.dhash') IS NULL
                AND json_extract(photos.data,'$.dhash') IS NOT NULL
                AND photos.modified_at=excluded.modified_at AND photos.size_bytes=excluded.size_bytes
                AND (photos.data->'$.companion_path') IS (excluded.data->'$.companion_path')
                AND (photos.data->'$.companion_size_bytes') IS (excluded.data->'$.companion_size_bytes')
                AND (photos.data->'$.companion_modified_at') IS (excluded.data->'$.companion_modified_at')
              THEN json_set(excluded.data,'$.dhash',json(photos.data->'$.dhash'))
              ELSE excluded.data END", params![token,device,root])?;
        tx.execute("INSERT INTO remote_cursors(device,root,revision,history) VALUES(?1,?2,?3,?4) ON CONFLICT(device,root) DO UPDATE SET revision=excluded.revision,history=COALESCE(excluded.history,remote_cursors.history)", params![device,root,revision,history])?;
        tx.execute("DELETE FROM remote_stage WHERE token=?1", [token])?;
        tx.commit()?;
        Ok(())
    }
    pub fn set_decisions(&self, decisions: &[PhotoDecision]) -> Result<()> {
        if decisions.iter().any(|d| d.rating > 5) {
            bail!("Rating must be between 0 and 5");
        }
        // Held across the commit and the sidecar writes, so a library scan
        // cannot apply an older sidecar over this decision in between.
        let _sidecars = self.sidecar_guard()?;
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE photos SET rating=?1,flag=?2,label=?3,trashed=?4 WHERE id=?5",
            )?;
            for d in decisions {
                if stmt.execute(params![
                    d.rating,
                    d.flag.as_str(),
                    d.label.as_str(),
                    d.trashed,
                    d.id
                ])? == 0
                {
                    bail!("Photo {} does not exist", d.id);
                }
            }
        }
        // Mirror to XMP sidecars inside the same commit (one fsync per save).
        // Best effort: read-only media and foreign sidecars keep the decision
        // in the catalog only.
        let ids: Vec<_> = decisions.iter().map(|d| d.id).collect();
        let _ = self.mirror_decisions(&tx, &ids);
        tx.commit()?;
        Ok(())
    }
    pub fn set_dhash(&self, id: i64, hash: u64) -> Result<()> {
        self.set_dhashes(&[(id, hash)])
    }
    pub fn set_visual_hash(&self, id: i64, hash: u64) -> Result<()> {
        self.set_dhashes(&[(id, hash)])
    }
    /// Rebuildable metadata shares one commit per batch and never changes decision
    /// columns. Missing IDs from an obsolete snapshot are harmless stale results.
    pub fn set_dhashes(&self, hashes: &[(i64, u64)]) -> Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        // Hashes are rebuildable, so their commits skip the WAL fsync (about
        // 20 ms each on a real disk) that decisions need. WAL+NORMAL remains
        // crash-consistent; the next FULL decision commit or checkpoint
        // (Flush/Shutdown) syncs these frames too.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let result = Self::write_dhashes(&mut conn, hashes);
        let restored = conn.pragma_update(None, "synchronous", "FULL");
        result?;
        restored?;
        Ok(())
    }
    fn write_dhashes(conn: &mut Connection, hashes: &[(i64, u64)]) -> Result<()> {
        let tx = conn.transaction()?;
        {
            let mut select = tx.prepare_cached("SELECT data FROM photos WHERE id=?1")?;
            let mut update = tx.prepare_cached("UPDATE photos SET data=?1 WHERE id=?2")?;
            for &(id, hash) in hashes {
                let data: String = match select.query_row([id], |row| row.get(0)) {
                    Ok(data) => data,
                    Err(rusqlite::Error::QueryReturnedNoRows) => continue,
                    Err(error) => return Err(error.into()),
                };
                // Patch the JSON object rather than reconstructing Photo: retain
                // metadata fields introduced by a newer application version.
                let mut metadata: serde_json::Value = serde_json::from_str(&data)?;
                metadata
                    .as_object_mut()
                    .context("Photo metadata is not an object")?
                    .insert("dhash".into(), serde_json::Value::from(hash));
                update.execute(params![serde_json::to_string(&metadata)?, id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn export_xmp(&self, ids: &[i64], destination: &Path) -> Result<usize> {
        self.prepare_export(destination, false, ids)?.execute()
    }
    pub fn export_picks(&self, destination: &Path) -> Result<usize> {
        self.prepare_export(destination, true, &[])?.execute()
    }
}

// SQLite owns these bytes until rows.next(): deserialize in place instead of
// allocating a temporary JSON String and two decision Strings for every row.
fn photo_from_row(row: &rusqlite::Row<'_>) -> Result<Photo> {
    let mut photo: Photo = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
    decision_columns(row)?.apply_to(&mut photo);
    Ok(photo)
}

/// The decision of a row that starts with `id,data,rating,flag,label,trashed`.
fn decision_columns(row: &rusqlite::Row<'_>) -> rusqlite::Result<PhotoDecision> {
    Ok(PhotoDecision {
        id: row.get(0)?,
        rating: row.get(2)?,
        flag: Flag::from(row.get_ref(3)?.as_str()?),
        label: ColorLabel::from(row.get_ref(4)?.as_str()?),
        trashed: row.get(5)?,
    })
}

/// [`photo_from_row`] for many rows. Photos arrive in row order, up to one
/// batch late, and an error is that of the first bad row.
#[derive(Default)]
struct PhotoReader {
    rows: crate::kernels::catalog::PhotoRows,
    decisions: Vec<PhotoDecision>,
}
impl PhotoReader {
    fn push(&mut self, row: &rusqlite::Row<'_>, mut each: impl FnMut(Photo)) -> Result<()> {
        if !crate::kernels::available() {
            each(photo_from_row(row)?);
            return Ok(());
        }
        let decision = row
            .get_ref(1)
            .and_then(|data| Ok(data.as_str()?))
            .and_then(|json| {
                self.rows.push(json);
                decision_columns(row)
            });
        match decision {
            Ok(decision) => self.decisions.push(decision),
            Err(error) => {
                self.finish(each)?;
                return Err(error.into());
            }
        }
        if self.rows.is_full() {
            self.finish(each)?;
        }
        Ok(())
    }
    fn finish(&mut self, mut each: impl FnMut(Photo)) -> Result<()> {
        let mut decisions = self.decisions.drain(..);
        self.rows.finish(|mut photo| {
            if let Some(decision) = decisions.next() {
                decision.apply_to(&mut photo);
                each(photo);
            }
        })?;
        Ok(())
    }
}

/// Which originals to copy, or whether to generate decision sidecars instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Picks,
    Selection,
    Xmp,
}

impl ExportKind {
    pub(crate) fn from_picks(picks: bool) -> Self {
        if picks { Self::Picks } else { Self::Xmp }
    }

    pub fn copies_originals(self) -> bool {
        matches!(self, Self::Picks | Self::Selection)
    }
}

/// A decision snapshot that is safe to move to a dedicated export worker.
pub struct ExportPlan {
    photos: Vec<Photo>,
    destination: PathBuf,
    /// Where exported videos go instead of `destination` ("Videos go to").
    video_destination: Option<PathBuf>,
    kind: ExportKind,
    source_roots: Vec<PathBuf>,
}
/// Machine-readable partial completion details carried through anyhow errors.
#[derive(Debug)]
pub struct ExportFailure {
    pub completed: usize,
    pub manifest_path: PathBuf,
    pub message: String,
}
impl std::fmt::Display for ExportFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}; manifest: {}",
            self.message,
            self.manifest_path.display()
        )
    }
}
impl std::error::Error for ExportFailure {}
impl ExportPlan {
    /// Sends videos to `folder` ("Videos go to"): empty keeps them with
    /// the photos, a relative folder is a subfolder of the export folder, an
    /// absolute one (`~/Videos/…`) a folder of its own. XMP exports ignore it.
    pub fn with_video_folder(mut self, folder: &str) -> Result<Self> {
        let route =
            crate::videos::resolve(folder, &self.destination, crate::videos::home().as_deref())?;
        self.video_destination =
            (route != crate::videos::VideoRoute::WithPhotos).then(|| route.root(&self.destination));
        Ok(self)
    }
    /// The folder videos go to, when it is not the export folder.
    pub fn video_destination(&self) -> Option<&Path> {
        self.video_destination.as_deref()
    }
    /// The videos' folder, only when this export copies any.
    fn videos_to(&self) -> Option<&Path> {
        self.video_destination.as_deref().filter(|_| {
            self.kind.copies_originals()
                && self.photos.iter().any(|p| crate::videos::is_video(&p.path))
        })
    }
    pub fn execute(self) -> Result<usize> {
        self.execute_with_sync(&|_, file| Ok(file.sync_all()?))
    }
    fn execute_with_sync(self, sync: &export::SyncFile<'_>) -> Result<usize> {
        for photo in &self.photos {
            photo.require_local("Export and XMP writing")?;
        }
        for destination in std::iter::once(self.destination.as_path()).chain(self.videos_to()) {
            validate_destination(&self.photos, destination)?;
            let resolved = resolved_path(destination)?;
            if self
                .source_roots
                .iter()
                .any(|root| resolved.starts_with(root))
            {
                bail!("Export destination must be outside imported source roots");
            }
        }
        if self.kind.copies_originals() {
            self.copy_originals(sync)
        } else {
            self.write_xmp(sync)
        }
    }
    fn write_xmp(&self, sync: &export::SyncFile<'_>) -> Result<usize> {
        let destination = &self.destination;
        fs::create_dir_all(destination)?;
        let running = reserve_manifest(destination, "shadowroom-xmp-manifest.json", "xmp")?;
        let manifest_path = running.path.clone();
        let mut count = 0;
        let mut manifest = Vec::with_capacity(self.photos.len());
        export::deliver(self, sync, |mut group| {
            let written = group.status == GroupStatus::Verified;
            count += usize::from(written);
            let file = group.files.pop().expect("one generated sidecar");
            manifest.push(XmpEntry {
                photo_id: group.photo_id,
                source: group.original,
                sidecar: file
                    .destination
                    .as_deref()
                    .filter(|_| written)
                    .and_then(Path::file_name)
                    .map(|name| name.to_string_lossy().into_owned()),
                status: if written {
                    XmpStatus::Written
                } else {
                    XmpStatus::Failed
                },
                bytes: written.then_some(file.bytes as usize),
                blake3: if written { file.blake3 } else { None },
                error: group.error,
            });
        });
        let failures = manifest.len() - count;
        persist_manifest(&running, &manifest).with_context(|| ExportFailure {
            completed: count,
            manifest_path: manifest_path.clone(),
            message: format!("{count} sidecars completed; manifest could not be finalized"),
        })?;
        if failures > 0 {
            return Err(ExportFailure {
                completed: count,
                manifest_path,
                message: format!("XMP export completed {count} sidecars; {failures} failed"),
            }
            .into());
        }
        Ok(count)
    }
    fn copy_originals(&self, sync: &export::SyncFile<'_>) -> Result<usize> {
        let destination = &self.destination;
        fs::create_dir_all(destination)?;
        let (name, mode, label) = if self.kind == ExportKind::Selection {
            (
                "shadowroom-selection-manifest.json",
                "selection",
                "Selection",
            )
        } else {
            ("shadowroom-picks-manifest.json", "picks", "Picks")
        };
        let videos = self.videos_to();
        if let Some(videos) = videos {
            fs::create_dir_all(videos)?;
        }
        let running = reserve_manifest(destination, name, mode)?;
        let manifest_path = running.path.clone();
        let mut report = PicksReport {
            schema_version: 1,
            state: ManifestState::Completed,
            completed_files: 0,
            completed_groups: 0,
            failed_groups: 0,
            groups: Vec::with_capacity(self.photos.len()),
        };
        export::deliver(self, sync, |group| {
            if group.status == GroupStatus::Verified {
                report.completed_groups += 1;
                report.completed_files += group.files.len();
            } else {
                report.failed_groups += 1;
            }
            report.groups.push(group);
        });
        if report.failed_groups > 0 {
            report.state = ManifestState::PartialFailure;
        }
        // The manifest may live on a different volume from the videos.
        // Persist both directories before acknowledging the export.
        videos
            .map(sync_export_directory)
            .transpose()
            .and_then(|_| persist_manifest(&running, &report))
            .with_context(|| ExportFailure {
                completed: report.completed_files,
                manifest_path: manifest_path.clone(),
                message: format!(
                    "{} files completed; manifest could not be finalized",
                    report.completed_files
                ),
            })?;
        if report.failed_groups > 0 {
            return Err(ExportFailure {
                completed: report.completed_files,
                manifest_path,
                message: format!(
                    "{label} export completed {} verified files in {} groups; {} groups failed",
                    report.completed_files, report.completed_groups, report.failed_groups
                ),
            }
            .into());
        }
        Ok(report.completed_files)
    }
}

/// Export manifest `state`. These strings are a file format read by users and
/// scripts; serde keeps them byte-identical to earlier releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ManifestState {
    Running,
    Completed,
    PartialFailure,
}
/// Picks manifest group `status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum GroupStatus {
    Verified,
    Failed,
}
/// Picks manifest file `status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum FileStatus {
    NotAttempted,
    Verified,
    Failed,
    RolledBack,
    CleanupFailed,
}
/// Picks manifest file `kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum FileKind {
    /// A primary or companion listed when sidecar discovery failed.
    Media,
    Original,
    Companion,
    Sidecar,
}
/// XMP manifest entry `status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum XmpStatus {
    Written,
    Failed,
}
/// One XMP manifest entry; failed entries keep `"sidecar": null` and omit
/// `bytes`/`blake3`, written entries omit `error`, as earlier releases did.
#[derive(Serialize, serde::Deserialize)]
struct XmpEntry {
    photo_id: i64,
    source: PathBuf,
    sidecar: Option<String>,
    status: XmpStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blake3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}
#[derive(Serialize, serde::Deserialize)]
struct RunningManifest {
    schema_version: u32,
    state: ManifestState,
    mode: String,
    note: String,
}

#[derive(Serialize, serde::Deserialize)]
struct PicksReport {
    schema_version: u32,
    state: ManifestState,
    completed_files: usize,
    completed_groups: usize,
    failed_groups: usize,
    groups: Vec<GroupReport>,
}
#[derive(Serialize, serde::Deserialize)]
struct GroupReport {
    photo_id: i64,
    original: PathBuf,
    basename: Option<String>,
    status: GroupStatus,
    error: Option<String>,
    files: Vec<FileReport>,
}
#[derive(Serialize, serde::Deserialize)]
struct FileReport {
    source: PathBuf,
    destination: Option<PathBuf>,
    kind: FileKind,
    status: FileStatus,
    bytes: u64,
    blake3: Option<String>,
    output_retained: bool,
    error: Option<String>,
}
struct GroupMember {
    source: PathBuf,
    suffix: OsString,
    kind: FileKind,
}
struct ReservedOutput {
    path: PathBuf,
    file: Option<Arc<fs::File>>,
}

/// Numbers verified in this export for one exact destination and primary
/// filename. Zero is the unsuffixed name. Recheck gaps with create_new:
/// an earlier pair may have skipped a name that a single photo can use.
#[derive(Default)]
struct ExportNumbers {
    // A unique filename or an uninterrupted sequence needs no allocation.
    first_free: usize,
    runs: Vec<std::ops::Range<usize>>,
    #[cfg(test)]
    attempts: std::cell::Cell<usize>,
}

impl ExportNumbers {
    fn candidates(&self) -> impl Iterator<Item = usize> + '_ {
        self.candidates_from(0)
    }

    fn candidates_from(&self, start: usize) -> impl Iterator<Item = usize> + '_ {
        const LIMIT: usize = 100_000;
        let mut next = self.first_free.max(start);
        let candidates = self
            .runs
            .iter()
            .cloned()
            .chain(std::iter::once(LIMIT..LIMIT))
            .flat_map(move |taken| {
                let available = next..taken.start;
                next = next.max(taken.end);
                available
            });
        #[cfg(test)]
        let candidates = candidates.inspect(|_| self.attempts.set(self.attempts.get() + 1));
        candidates
    }

    fn verified(&mut self, number: usize) {
        if number == self.first_free {
            self.first_free += 1;
            if self
                .runs
                .first()
                .is_some_and(|run| run.start == self.first_free)
            {
                self.first_free = self.runs.remove(0).end;
            }
            return;
        }
        let mut run = number..number + 1;
        let first = self.runs.partition_point(|used| used.end < number);
        let mut end = first;
        // Merge either neighbour, or both if we just filled a gap.
        while let Some(used) = self.runs.get(end)
            && used.start <= run.end
        {
            run.start = run.start.min(used.start);
            run.end = run.end.max(used.end);
            end += 1;
        }
        self.runs.splice(first..end, [run]);
    }
}

#[derive(Default)]
struct SidecarCache {
    directories: HashMap<PathBuf, HashMap<Vec<u8>, Vec<PathBuf>>>,
}
impl SidecarCache {
    fn related(&mut self, media: &Path) -> Result<Vec<(PathBuf, OsString)>> {
        let parent = media.parent().context("Source has no parent directory")?;
        if !self.directories.contains_key(parent) {
            let mut entries: HashMap<Vec<u8>, Vec<PathBuf>> = HashMap::new();
            for entry in fs::read_dir(parent)
                .with_context(|| format!("Discover sidecars in {}", parent.display()))?
            {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("xmp") || ext.eq_ignore_ascii_case("aae")
                }) {
                    let kind = entry.file_type()?;
                    if kind.is_file() || kind.is_symlink() {
                        entries
                            .entry(
                                path.file_name()
                                    .unwrap()
                                    .as_encoded_bytes()
                                    .to_ascii_lowercase(),
                            )
                            .or_default()
                            .push(path);
                    }
                }
            }
            for paths in entries.values_mut() {
                paths.sort();
            }
            self.directories.insert(parent.into(), entries);
        }
        let entries = &self.directories[parent];
        let stem = media.file_stem().context("Source has no stem")?;
        let filename = media.file_name().context("Source has no filename")?;
        let mut result = Vec::new();
        for base in [stem, filename] {
            for ext in ["xmp", "aae"] {
                let mut candidate = base.to_os_string();
                candidate.push(".");
                candidate.push(ext);
                if let Some(matches) =
                    entries.get(&candidate.as_encoded_bytes().to_ascii_lowercase())
                {
                    for path in matches {
                        let mut suffix = OsString::new();
                        if base == filename && filename != stem {
                            suffix.push(".");
                            suffix.push(media.extension().unwrap_or_default());
                        }
                        suffix.push(".");
                        suffix.push(path.extension().unwrap_or_default());
                        result.push((path.clone(), suffix));
                    }
                }
            }
        }
        Ok(result)
    }
}

/// Unique sidecars (.xmp/.aae) for one group of originals and companions.
pub fn export_sidecar_count<'a>(media: impl IntoIterator<Item = &'a Path>) -> usize {
    export_sidecar_count_by_group([media])
}

/// Count output files, matching the exporter's per-photo deduplication. A
/// RAW and its companion share one sidecar, but separate photos with the
/// same stem each receive a copy. Unreadable folders contribute none.
pub fn export_sidecar_count_by_group<'a>(
    groups: impl IntoIterator<Item = impl IntoIterator<Item = &'a Path>>,
) -> usize {
    let mut cache = SidecarCache::default();
    let mut seen = HashSet::new();
    let mut count = 0;
    for media in groups {
        seen.clear();
        for path in media {
            for (sidecar, _) in cache.related(path).unwrap_or_default() {
                seen.insert(sidecar);
            }
        }
        count += seen.len();
    }
    count
}

fn group_members(photo: &Photo, cache: &mut SidecarCache) -> Result<Vec<GroupMember>> {
    let mut members = Vec::new();
    let mut seen = HashSet::new();
    for (index, media) in std::iter::once(&photo.path)
        .chain(photo.companion_path.iter())
        .enumerate()
    {
        if seen.insert(media.clone()) {
            let mut suffix = OsString::new();
            if let Some(ext) = media.extension() {
                suffix.push(".");
                suffix.push(ext);
            }
            members.push(GroupMember {
                source: media.clone(),
                suffix,
                kind: if index == 0 {
                    FileKind::Original
                } else {
                    FileKind::Companion
                },
            });
        }
    }
    for media in std::iter::once(&photo.path).chain(photo.companion_path.iter()) {
        for (source, suffix) in cache.related(media)? {
            if seen.insert(source.clone()) {
                members.push(GroupMember {
                    source,
                    suffix,
                    kind: FileKind::Sidecar,
                });
            }
        }
    }
    // Case-insensitive suffix uniqueness also works on case-folding destinations.
    let mut suffixes = HashSet::new();
    for member in &mut members {
        if !suffixes.insert(member.suffix.as_encoded_bytes().to_ascii_lowercase()) {
            let original = member.suffix.clone();
            for alternative in 1..100_000 {
                let mut suffix = OsString::from(format!(".alternate-{alternative}"));
                suffix.push(&original);
                if suffixes.insert(suffix.as_encoded_bytes().to_ascii_lowercase()) {
                    member.suffix = suffix;
                    break;
                }
            }
        }
    }
    Ok(members)
}

struct Reservation {
    number: usize,
    basename: OsString,
    outputs: Vec<ReservedOutput>,
}

fn reserve_group(
    destination: &Path,
    stem: &OsStr,
    members: &[GroupMember],
    generated: bool,
    candidates: impl Iterator<Item = usize>,
) -> Result<Option<Reservation>> {
    for number in candidates {
        let mut basename = stem.to_os_string();
        if number > 0 {
            basename.push(format!("-{number}"));
        }
        let mut outputs = Vec::new();
        let mut collision = false;
        for member in members {
            let mut filename = basename.clone();
            filename.push(&member.suffix);
            let path = destination.join(filename);
            match OpenOptions::new()
                .read(!generated)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => outputs.push(ReservedOutput {
                    path,
                    file: Some(Arc::new(file)),
                }),
                Err(error) => {
                    let cleanup = rollback_outputs(&mut outputs);
                    if !cleanup.is_empty() {
                        bail!(
                            "Could not clean {} own reservations after collision/error",
                            cleanup.len()
                        );
                    }
                    if error.kind() == std::io::ErrorKind::AlreadyExists {
                        collision = true;
                        break;
                    }
                    return Err(error).with_context(|| format!("Reserve {}", path.display()));
                }
            }
        }
        if !collision {
            return Ok(Some(Reservation {
                number,
                basename,
                outputs,
            }));
        }
    }
    Ok(None)
}

fn rollback_outputs(outputs: &mut [ReservedOutput]) -> Vec<(PathBuf, String)> {
    let mut failures = Vec::new();
    for output in outputs {
        let owned = output.file.take();
        let identity = owned.as_ref().and_then(|file| file.metadata().ok());
        let current = fs::symlink_metadata(&output.path);
        let matches = match (&identity, &current) {
            (Some(original), Ok(current)) => same_file(original, current),
            (_, Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                continue;
            }
            _ => false,
        };
        drop(owned);
        if !matches {
            failures.push((
                output.path.clone(),
                "Reserved output changed; left untouched".into(),
            ));
            continue;
        }
        if let Err(error) = fs::remove_file(&output.path) {
            failures.push((output.path.clone(), error.to_string()));
        }
    }
    failures
}
#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}
#[cfg(not(unix))]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.is_file()
        && b.is_file()
        && a.created()
            .ok()
            .is_some_and(|time| b.created().ok() == Some(time))
        && a.len() == b.len()
        && a.modified().ok() == b.modified().ok()
}

fn same_snapshot(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    let unchanged = same_file(before, after)
        && before.len() == after.len()
        && before.modified().ok() == after.modified().ok();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        unchanged && before.ctime() == after.ctime() && before.ctime_nsec() == after.ctime_nsec()
    }
    #[cfg(not(unix))]
    {
        unchanged
    }
}

fn copy_source(
    source: &Path,
    output: &mut impl Write,
    mut after_chunk: impl FnMut() -> Result<()>,
) -> Result<(fs::Metadata, blake3::Hash)> {
    let mut input = crate::fsutil::open_regular(source)?;
    let before = input.metadata()?;
    if !before.is_file() {
        bail!("Source is not a regular file");
    }
    let mut hasher = blake3::Hasher::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let remaining = before.len().saturating_sub(bytes);
        let length = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
        let read = input.read(&mut buffer[..length])?;
        if read == 0 {
            break;
        }
        if read as u64 > remaining {
            bail!("Source grew while copying");
        }
        output.write_all(&buffer[..read])?;
        hasher.update(&buffer[..read]);
        bytes += read as u64;
        after_chunk()?;
    }
    let after = input.metadata()?;
    if bytes != before.len()
        || !same_snapshot(&before, &after)
        || !same_snapshot(&before, &fs::symlink_metadata(source)?)
    {
        bail!("Source changed while copying");
    }
    Ok((before, hasher.finalize()))
}
pub(crate) fn verify_file(
    path: &Path,
    expected_bytes: u64,
    expected_hash: &blake3::Hash,
) -> Result<()> {
    let file = crate::fsutil::open_regular(path)?;
    verify_contents(file, path, expected_bytes, expected_hash)
}
fn verify_contents(
    file: fs::File,
    path: &Path,
    expected_bytes: u64,
    expected_hash: &blake3::Hash,
) -> Result<()> {
    if file.metadata()?.len() != expected_bytes {
        bail!("Export verification size mismatch for {}", path.display());
    }
    let mut file = file.take(expected_bytes.saturating_add(1));
    let mut hash = blake3::Hasher::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        bytes += read as u64;
    }
    if bytes != expected_bytes || hash.finalize() != *expected_hash {
        bail!("Export verification failed for {}", path.display());
    }
    Ok(())
}

struct RunningFile {
    path: PathBuf,
    file: fs::File,
    stamp: fs::Metadata,
}

fn cleanup_single(path: PathBuf, file: fs::File, error: anyhow::Error) -> anyhow::Error {
    let cleanup = rollback_outputs(&mut [ReservedOutput {
        path,
        file: Some(Arc::new(file)),
    }]);
    if cleanup.is_empty() {
        error
    } else {
        error.context(format!("Could not clean export reservation: {cleanup:?}"))
    }
}

fn reserve_manifest(destination: &Path, name: &str, mode: &str) -> Result<RunningFile> {
    let initial = serde_json::to_vec_pretty(&RunningManifest {
        schema_version: 1,
        state: ManifestState::Running,
        mode: mode.into(),
        note: "Export in progress; final per-file results replace this record on completion."
            .into(),
    })?;
    let (_, path, mut file) = unique_file(&destination.join(name), &ExportNumbers::default())?;
    // Make the running record discoverable after a crash before allowing
    // any member of the first window to appear in the destination.
    let stamp = (|| -> Result<_> {
        file.write_all(&initial)?;
        file.sync_all()?;
        sync_export_directory(destination)?;
        Ok(file.metadata()?)
    })();
    match stamp {
        Ok(stamp) => Ok(RunningFile { path, file, stamp }),
        Err(error) => Err(cleanup_single(path, file, error)).context("Initialize export manifest"),
    }
}

fn sync_export_directory(directory: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let mut current = Some(directory);
        while let Some(path) = current {
            fs::File::open(path)
                .and_then(|file| file.sync_all())
                .with_context(|| format!("Sync output directory {}", path.display()))?;
            current = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(|| {
                    (!path.is_absolute() && path != Path::new(".")).then_some(Path::new("."))
                });
        }
    }
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

// As with settings::atomic_write, sync a private sibling before atomic
// publication and sync the entire directory chain afterwards. An export
// may replace only its own still-running manifest, never a new occupant.
fn persist_manifest(running: &RunningFile, value: &impl Serialize) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    let parent = running
        .path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    for _ in 0..32 {
        let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(
            ".shadowroom-export.{}.{nonce}.tmp",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&temporary) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        let publish = (|| -> Result<()> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            anyhow::ensure!(
                same_snapshot(&file.metadata()?, &fs::symlink_metadata(&temporary)?)
                    && same_snapshot(&running.stamp, &running.file.metadata()?)
                    && same_snapshot(&running.stamp, &fs::symlink_metadata(&running.path)?),
                "Export manifest changed before publication"
            );
            fs::rename(&temporary, &running.path)?;
            Ok(())
        })();
        if let Err(error) = publish {
            return Err(cleanup_single(temporary, file, error));
        }
        return sync_export_directory(parent);
    }
    bail!("Could not create a unique temporary export manifest")
}

fn validate_destination(photos: &[Photo], destination: &Path) -> Result<()> {
    let folders: std::collections::HashSet<_> = photos
        .iter()
        .flat_map(|p| std::iter::once(&p.path).chain(p.companion_path.iter()))
        .filter_map(|path| path.parent())
        .collect();
    check_export_destination(folders, destination)
}

/// The export folder rule, for checking a destination before an export is
/// queued (the folder picker runs it off the UI thread): the destination must
/// not be inside any of `folders`, the folders that hold original photos.
pub fn check_export_destination<'a>(
    folders: impl IntoIterator<Item = &'a Path>,
    destination: &Path,
) -> Result<()> {
    // Resolve existing ancestors so symlinks and not-yet-created subdirectories cannot bypass the check.
    let destination = resolved_path(destination)?;
    for parent in folders {
        let parent = resolved_path(parent)?;
        if destination.starts_with(parent) {
            bail!("Export destination must be outside original photo folders");
        }
    }
    Ok(())
}
fn resolved_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    // Existing folders (including source folders) need only one realpath.
    // Keep explicit parent traversal on the component-wise path: platforms
    // can otherwise collapse `..` before resolving an ancestor symlink.
    if !absolute
        .components()
        .any(|part| part == std::path::Component::ParentDir)
        && let Ok(resolved) = absolute.canonicalize()
    {
        return Ok(resolved);
    }
    let mut result = PathBuf::new();
    // Resolve in component order: lexical normalization alone is incorrect for
    // `symlink/..`, but retaining missing `new/../source` permits guard bypasses.
    for component in absolute.components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                result.push(component.as_os_str());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::Normal(part) => {
                result.push(part);
                match fs::symlink_metadata(&result) {
                    Ok(_) => result = result.canonicalize()?,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).with_context(|| format!("Resolve {}", result.display()));
                    }
                }
            }
        }
    }
    Ok(result)
}
fn unique_file(path: &Path, numbers: &ExportNumbers) -> Result<(usize, PathBuf, fs::File)> {
    for n in numbers.candidates() {
        let candidate = if n == 0 {
            path.to_path_buf()
        } else {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let ext = path
                .extension()
                .map(|s| format!(".{}", s.to_string_lossy()))
                .unwrap_or_default();
            path.with_file_name(format!("{stem}-{n}{ext}"))
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((n, candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    bail!("Too many filename collisions")
}
#[cfg(test)]
mod tests {
    #[test]
    fn first_page_failure_rolls_back_source_and_rows_together() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let catalog = Catalog::open(&root.join("catalog.sqlite3")).unwrap();
        let page = ["a.jpg", "b.jpg"].map(|name| Photo {
            path: root.join(name),
            ..Default::default()
        });
        catalog
            .connection
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TEMP TRIGGER fail_second BEFORE INSERT ON main.photos
             WHEN (SELECT count(*) FROM photos) = 1 BEGIN
               SELECT RAISE(ABORT, 'second photo failed');
             END;",
            )
            .unwrap();
        let error = catalog.index_batch(&page, Some(&root)).unwrap_err();
        assert!(
            error.to_string().contains("second photo failed"),
            "{error:#}"
        );
        assert!(catalog.sources().unwrap().is_empty());
        assert!(catalog.photos().unwrap().is_empty());
        catalog
            .connection
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_second")
            .unwrap();
        assert_eq!(catalog.index_batch(&page, Some(&root)).unwrap(), 2);
        assert_eq!(catalog.sources().unwrap(), [root]);
        assert_eq!(catalog.photos().unwrap().len(), 2);
    }

    #[test]
    fn file_deletion_reconciliation_preserves_surviving_decisions_and_retires_missing_companions() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let raw = root.join("a.nef");
        let jpeg = root.join("a.jpg");
        let other = root.join("b.jpg");
        for path in [&raw, &jpeg, &other] {
            fs::write(path, b"disposable fixture").unwrap();
        }
        let catalog = Catalog::open(&root.join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[
                Photo {
                    path: raw.clone(),
                    companion_path: Some(jpeg.clone()),
                    companion_size_bytes: 18,
                    ..Default::default()
                },
                Photo {
                    path: other.clone(),
                    ..Default::default()
                },
            ])
            .unwrap();
        let before = catalog.photos().unwrap();
        let raw_id = before.iter().find(|photo| photo.path == raw).unwrap().id;
        catalog
            .set_decisions(&[PhotoDecision {
                id: raw_id,
                rating: 4,
                flag: Flag::Pick,
                label: ColorLabel::Blue,
                trashed: true,
            }])
            .unwrap();
        fs::remove_file(&jpeg).unwrap();
        assert_eq!(
            catalog
                .reconcile_deleted_files(std::slice::from_ref(&jpeg))
                .unwrap(),
            0
        );
        let remaining = catalog.photos().unwrap();
        let photo = remaining.iter().find(|photo| photo.id == raw_id).unwrap();
        assert!(photo.companion_path.is_none());
        assert_eq!(photo.companion_size_bytes, 0);
        assert_eq!(photo.rating, 4);
        assert_eq!(photo.flag, Flag::Pick);
        assert_eq!(photo.label, ColorLabel::Blue);
        assert!(photo.trashed);
        fs::remove_file(&raw).unwrap();
        assert_eq!(catalog.reconcile_deleted_files(&[raw]).unwrap(), 1);
        assert_eq!(catalog.photos().unwrap().len(), 1);
        assert_eq!(catalog.photos().unwrap()[0].path, other);
        assert!(
            catalog
                .reconcile_deleted_files(std::slice::from_ref(&other))
                .is_err()
        );
        assert_eq!(catalog.photos().unwrap().len(), 1);
    }
    #[test]
    fn rebuildable_hash_commits_restore_full_sync_for_decisions() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&directory.path().join("catalog.sqlite3")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: directory.path().join("a.jpg"),
                ..Default::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        let synchronous = || -> i64 {
            catalog
                .connection
                .lock()
                .unwrap()
                .query_row("PRAGMA synchronous", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(synchronous(), 2);
        catalog.set_dhashes(&[(id, 7), (id + 100, 8)]).unwrap();
        assert_eq!(synchronous(), 2);
        assert_eq!(catalog.photos().unwrap()[0].dhash, Some(7));
        // A failed hash batch still restores durable decision commits.
        catalog
            .connection
            .lock()
            .unwrap()
            .execute_batch("ALTER TABLE photos RENAME TO renamed")
            .unwrap();
        assert!(catalog.set_dhashes(&[(id, 9)]).is_err());
        assert_eq!(synchronous(), 2);
    }
    #[test]
    #[ignore]
    fn catalog_performance_harness() {
        use std::time::Instant;
        let dir = tempfile::tempdir_in(
            std::env::var_os("SHADOWROOM_INDEX_BENCH_DIR").unwrap_or_else(|| "/tmp".into()),
        )
        .unwrap();
        let path = dir.path().join("catalog.db");
        let mut catalog = Catalog::open(&path).unwrap();
        let mut start = 0;
        for count in [10_000, 100_000] {
            let photos: Vec<_> = (start..count)
                .map(|index| Photo {
                    path: format!("/bench/shoot/folder{:03}/frame{index:06}.nef", index / 100)
                        .into(),
                    filename: format!("frame{index:06}.nef"),
                    folder: format!("/bench/shoot/folder{:03}", index / 100),
                    camera: "Bench camera".into(),
                    lens: "Bench lens".into(),
                    width: 6000,
                    height: 4000,
                    modified_at: 1704067200000 + index,
                    captured_at: Some(1704067200000 + index),
                    size_bytes: 60 * 1024 * 1024,
                    metadata_version: 2,
                    ..Default::default()
                })
                .collect();
            let started = Instant::now();
            for batch in photos.chunks(1024) {
                catalog.upsert_photos(batch).unwrap();
            }
            eprintln!(
                "BENCH catalog insert {} rows: {:?}",
                count - start,
                started.elapsed()
            );
            drop(photos);
            drop(catalog);
            let started = Instant::now();
            catalog = Catalog::open(&path).unwrap();
            eprintln!("BENCH catalog open {count}: {:?}", started.elapsed());
            for pass in 0..3 {
                let started = Instant::now();
                let photos = catalog.photos().unwrap();
                eprintln!(
                    "BENCH catalog load {count} pass={pass}: {:?}",
                    started.elapsed()
                );
                assert_eq!(photos.len(), count as usize);
                std::hint::black_box(photos);
                let started = Instant::now();
                let prints = catalog.fingerprints(Path::new("/bench/shoot")).unwrap();
                eprintln!(
                    "BENCH fingerprints {count} pass={pass}: {:?}",
                    started.elapsed()
                );
                assert_eq!(prints.len(), count as usize);
            }
            if count == 100_000 {
                catalog.set_flag(1, Flag::Pick).unwrap();
                let started = Instant::now();
                for _ in 0..10 {
                    assert_eq!(
                        catalog
                            .prepare_export(Path::new("/unused"), false, &[1])
                            .unwrap()
                            .photos
                            .len(),
                        1
                    );
                }
                eprintln!(
                    "BENCH 100k catalog 10 single-ID export plans: {:?}",
                    started.elapsed()
                );
                let started = Instant::now();
                for _ in 0..10 {
                    assert_eq!(
                        catalog
                            .prepare_export(Path::new("/unused"), true, &[])
                            .unwrap()
                            .photos
                            .len(),
                        1
                    );
                }
                eprintln!(
                    "BENCH 100k catalog 10 one-pick export plans: {:?}",
                    started.elapsed()
                );
                for mmap in [0, 268_435_456, 0, 268_435_456] {
                    catalog
                        .connection
                        .lock()
                        .unwrap()
                        .pragma_update(None, "mmap_size", mmap)
                        .unwrap();
                    let started = Instant::now();
                    for _ in 0..3 {
                        std::hint::black_box(catalog.photos().unwrap());
                        std::hint::black_box(
                            catalog.fingerprints(Path::new("/bench/shoot")).unwrap(),
                        );
                    }
                    eprintln!(
                        "BENCH catalog mmap={mmap}, 3x(load+fingerprints): {:?}",
                        started.elapsed()
                    );
                }
            }
            start = count;
        }
    }
    use super::*;
    #[test]
    fn existing_export_folders_still_respect_source_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let inside = source.join("nested");
        let sibling = dir.path().join("source-copy");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir(&sibling).unwrap();
        assert_eq!(
            resolved_path(&source.join("./nested")).unwrap(),
            inside.canonicalize().unwrap()
        );
        assert!(check_export_destination([source.as_path()], &inside).is_err());
        assert!(check_export_destination([source.as_path()], &source).is_err());
        check_export_destination([source.as_path()], &sibling).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn export_checks_existing_aliases_missing_descendants_and_broken_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let nested = source.join("nested");
        let alias = dir.path().join("alias");
        let broken = dir.path().join("broken");
        fs::create_dir_all(&nested).unwrap();
        symlink(&nested, &alias).unwrap();
        symlink(dir.path().join("missing"), &broken).unwrap();
        for destination in [&alias, &alias.join("future"), &alias.join("..")] {
            assert!(check_export_destination([source.as_path()], destination).is_err());
        }
        assert!(check_export_destination([alias.as_path()], &nested).is_err());
        assert!(resolved_path(&broken).is_err());
        assert!(resolved_path(&broken.join("future")).is_err());
        assert!(!nested.join("future").exists());
    }

    #[test]
    fn nonexistent_parent_traversal_cannot_bypass_source_destination_guard() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.jpg"), b"original").unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: source.join("a.jpg"),
                ..Photo::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        catalog.set_flag(id, Flag::Pick).unwrap();
        let sneaky = dir.path().join("not-yet-created/../source/export");
        assert!(catalog.export_picks(&sneaky).is_err());
        assert!(!dir.path().join("not-yet-created").exists());
        assert!(!source.join("export").exists());
    }
    #[cfg(unix)]
    #[test]
    fn symlink_then_parent_uses_actual_target_parent() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("source/nested");
        fs::create_dir_all(&nested).unwrap();
        let links = dir.path().join("links");
        fs::create_dir(&links).unwrap();
        std::os::unix::fs::symlink(&nested, links.join("alias")).unwrap();
        assert_eq!(
            resolved_path(&links.join("alias/../new")).unwrap(),
            dir.path().canonicalize().unwrap().join("source/new")
        );
    }
    #[test]
    fn flattened_export_rechecks_sidecar_gaps_and_rolled_back_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        for name in ["same.xmp", "same-2.xmp"] {
            fs::write(out.join(name), b"external").unwrap();
        }
        let mut photos = Vec::new();
        for (id, name, paired, xmp) in [
            (1, "same.nef", true, true),
            (2, "same.nef", true, false), // Missing JPEG after reserving number zero.
            (3, "same.nef", false, false),
            (4, "same.nef", true, true),
            (5, "same.nef", false, false),
            (6, "same-4.nef", false, false),
            (7, "same.nef", false, false),
            (8, "same.jpg", false, false),
        ] {
            let source = dir.path().join(id.to_string());
            fs::create_dir(&source).unwrap();
            let path = source.join(name);
            fs::write(&path, id.to_string()).unwrap();
            let companion_path = paired.then(|| source.join("same.jpg"));
            if let Some(jpeg) = &companion_path
                && id != 2
            {
                fs::write(jpeg, b"companion").unwrap();
            }
            if xmp {
                fs::write(source.join("same.xmp"), b"edit").unwrap();
            }
            photos.push(Photo {
                id,
                path,
                companion_path,
                ..Default::default()
            });
        }
        let plan = ExportPlan {
            photos,
            destination: out.clone(),
            video_destination: None,
            kind: ExportKind::Selection,
            source_roots: Vec::new(),
        };
        let error = plan.execute().unwrap_err();
        let failure = error.downcast_ref::<ExportFailure>().unwrap();
        let report: PicksReport =
            serde_json::from_slice(&fs::read(&failure.manifest_path).unwrap()).unwrap();
        assert_eq!(report.failed_groups, 1);
        assert_eq!(report.groups[1].files[0].status, FileStatus::RolledBack);
        let names: Vec<_> = report
            .groups
            .iter()
            .map(|g| g.basename.as_deref().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "same-1", "same", "same", "same-3", "same-2", "same-4", "same-5", "same"
            ]
        );
        assert_eq!(fs::read(out.join("same.nef")).unwrap(), b"3");
        assert_eq!(fs::read(out.join("same.jpg")).unwrap(), b"8");
        assert_eq!(fs::read(out.join("same-2.xmp")).unwrap(), b"external");
        assert_eq!(fs::read(out.join("same-3.xmp")).unwrap(), b"edit");
    }

    #[test]
    fn verified_export_numbers_merge_gaps_and_keep_the_collision_limit() {
        let mut numbers = ExportNumbers::default();
        for number in [1, 3, 5, 4, 2, 7] {
            numbers.verified(number);
        }
        assert_eq!(
            numbers.candidates().take(4).collect::<Vec<_>>(),
            [0, 6, 8, 9]
        );
        numbers.verified(0);
        numbers.verified(6);
        assert_eq!(numbers.candidates().next(), Some(8));
        for number in 8..99_999 {
            numbers.verified(number);
        }
        assert_eq!(numbers.candidates().collect::<Vec<_>>(), [99_999]);
        numbers.verified(99_999);
        assert_eq!(numbers.candidates().next(), None);
    }

    #[test]
    fn generated_sidecars_skip_verified_numbers_and_retry_external_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("same.xmp");
        fs::write(&path, b"external").unwrap();
        let mut numbers = ExportNumbers::default();
        let photo = Photo {
            path: "same.nef".into(),
            ..Default::default()
        };
        let write = |bytes: &[u8], numbers: &mut ExportNumbers| {
            let group = export::single(
                &photo,
                dir.path(),
                &mut SidecarCache::default(),
                numbers,
                Some(bytes),
            );
            assert_eq!(group.status, GroupStatus::Verified);
            group.files[0].destination.clone().unwrap()
        };
        let one = write(b"first", &mut numbers);
        assert_eq!(one, dir.path().join("same-1.xmp"));
        assert_eq!(fs::read(&path).unwrap(), b"external");
        fs::remove_file(&path).unwrap();
        assert_eq!(write(b"second", &mut numbers), path);
        let two = write(b"third", &mut numbers);
        assert_eq!(two, dir.path().join("same-2.xmp"));
        assert_eq!(numbers.attempts.get(), 4);
        assert_eq!(fs::read(one).unwrap(), b"first");
    }

    #[test]
    #[ignore = "filesystem comparison of repeated flattened names, including copy, sync and verification"]
    fn benchmark_flattened_export() {
        const COUNT: usize = 512;
        let dir = tempfile::tempdir().unwrap();
        let photos: Vec<_> = (0..COUNT)
            .map(|i| {
                let folder = dir.path().join(i.to_string());
                fs::create_dir(&folder).unwrap();
                let path = folder.join("frame.jpg");
                fs::write(&path, i.to_le_bytes()).unwrap();
                Photo {
                    path,
                    ..Default::default()
                }
            })
            .collect();
        for xmp in [false, true] {
            for reuse in [false, true] {
                let out = dir.path().join(format!("xmp-{xmp}-reuse-{reuse}"));
                fs::create_dir(&out).unwrap();
                let mut sidecars = SidecarCache::default();
                let mut numbers = ExportNumbers::default();
                let mut attempts = 0;
                let start = std::time::Instant::now();
                for (i, photo) in photos.iter().enumerate() {
                    if !reuse {
                        numbers = ExportNumbers::default();
                    }
                    let bytes = i.to_le_bytes();
                    let group = export::single(
                        photo,
                        &out,
                        &mut sidecars,
                        &mut numbers,
                        xmp.then_some(&bytes),
                    );
                    assert_eq!(group.status, GroupStatus::Verified);
                    attempts += numbers.attempts.take();
                }
                eprintln!(
                    "xmp={xmp} reuse={reuse} attempts={attempts} elapsed={:?}",
                    start.elapsed()
                );
                assert_eq!(
                    attempts,
                    if reuse {
                        COUNT
                    } else {
                        COUNT * (COUNT + 1) / 2
                    }
                );
                for i in 0..COUNT {
                    let suffix = if i == 0 {
                        String::new()
                    } else {
                        format!("-{i}")
                    };
                    let ext = if xmp { "xmp" } else { "jpg" };
                    assert_eq!(
                        fs::read(out.join(format!("frame{suffix}.{ext}"))).unwrap(),
                        i.to_le_bytes()
                    );
                }
            }
        }
    }

    #[test]
    fn paired_export_reserves_one_collision_suffix_and_verifies_existing_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("out");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&destination).unwrap();
        for (name, bytes) in [
            ("capture.nef", b"raw".as_slice()),
            ("capture.jpg", b"jpeg"),
            ("capture.XMP", b"adobe"),
            ("capture.nef.xmp", b"darktable raw"),
            ("capture.jpg.xmp", b"darktable jpeg"),
            ("capture.AAE", b"apple edits"),
        ] {
            fs::write(source.join(name), bytes).unwrap();
        }
        // Colliding with the second reserved member must also remove the first
        // tentative reservation and choose one suffix for every group member.
        fs::write(destination.join("capture.jpg"), b"existing destination").unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: source.join("capture.nef"),
                companion_path: Some(source.join("capture.jpg")),
                ..Photo::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        catalog.set_flag(id, Flag::Pick).unwrap();
        // The picker's header counts the same sidecars the export copies.
        let (nef, jpg) = (source.join("capture.nef"), source.join("capture.jpg"));
        assert_eq!(export_sidecar_count([nef.as_path(), jpg.as_path()]), 4);
        assert_eq!(catalog.export_picks(&destination).unwrap(), 6);
        assert!(!destination.join("capture.nef").exists());
        assert_eq!(
            fs::read(destination.join("capture.jpg")).unwrap(),
            b"existing destination"
        );
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(destination.join("shadowroom-picks-manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["completed_files"], 6);
        assert_eq!(manifest["groups"][0]["basename"], "capture-1");
        for file in manifest["groups"][0]["files"].as_array().unwrap() {
            let original = Path::new(file["source"].as_str().unwrap());
            let output = Path::new(file["destination"].as_str().unwrap());
            assert!(
                output
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("capture-1.")
            );
            let bytes = fs::read(original).unwrap();
            assert_eq!(fs::read(output).unwrap(), bytes);
            assert_eq!(file["blake3"], blake3::hash(&bytes).to_hex().as_str());
            assert_eq!(file["status"], "verified");
        }
        assert_eq!(
            fs::read(destination.join("capture-1.nef.xmp")).unwrap(),
            b"darktable raw"
        );
        assert_eq!(fs::read(source.join("capture.nef")).unwrap(), b"raw");
        // A repeat exports a fresh coordinated group, preserving its old report.
        assert_eq!(catalog.export_picks(&destination).unwrap(), 6);
        assert!(destination.join("capture-2.nef").exists());
        assert!(
            destination
                .join("shadowroom-picks-manifest-1.json")
                .exists()
        );
    }
    #[test]
    fn failing_companion_rolls_back_only_its_group_and_reports_partial_success() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("out");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(source.join("good.jpg"), b"good").unwrap();
        fs::write(source.join("broken.nef"), b"raw").unwrap();
        fs::write(destination.join("untouched.txt"), b"keep").unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog")).unwrap();
        // Counts below exclude Shadowroom's own decision sidecars.
        catalog.set_sidecar_read_only(vec![source.clone()]);
        catalog
            .upsert_photos(&[
                Photo {
                    path: source.join("good.jpg"),
                    ..Photo::default()
                },
                Photo {
                    path: source.join("broken.nef"),
                    companion_path: Some(source.join("broken.jpg")),
                    ..Photo::default()
                },
            ])
            .unwrap();
        for photo in catalog.photos().unwrap() {
            catalog.set_flag(photo.id, Flag::Pick).unwrap();
        }
        let error = format!("{:#}", catalog.export_picks(&destination).unwrap_err());
        assert!(error.contains("1 verified files"));
        assert!(error.contains("manifest:"));
        assert_eq!(fs::read(destination.join("good.jpg")).unwrap(), b"good");
        assert_eq!(
            fs::read(destination.join("untouched.txt")).unwrap(),
            b"keep"
        );
        assert!(!destination.join("broken.nef").exists());
        assert!(!destination.join("broken.jpg").exists());
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(destination.join("shadowroom-picks-manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["completed_groups"], 1);
        assert_eq!(manifest["failed_groups"], 1);
        let failed = manifest["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["status"] == "failed")
            .unwrap();
        assert_eq!(failed["files"][0]["status"], "rolled_back");
        assert_eq!(failed["files"][1]["status"], "failed");
        assert!(
            failed["files"]
                .as_array()
                .unwrap()
                .iter()
                .all(|f| f["output_retained"] == false)
        );
        assert_eq!(fs::read(source.join("broken.nef")).unwrap(), b"raw");
    }
    #[test]
    fn destination_verification_rejects_modified_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("copy.jpg");
        fs::write(&output, b"good").unwrap();
        let hash = blake3::hash(b"good");
        verify_file(&output, 4, &hash).unwrap();
        fs::write(&output, b"evil").unwrap();
        assert!(verify_file(&output, 4, &hash).is_err());
        fs::write(&output, b"good plus extra").unwrap();
        assert!(verify_file(&output, 4, &hash).is_err());
    }
    #[test]
    fn export_manifest_enums_keep_their_file_format_strings_and_round_trip() {
        use serde_json::{Value, json};
        let cases = [
            (json!(ManifestState::Running), "running"),
            (json!(ManifestState::Completed), "completed"),
            (json!(ManifestState::PartialFailure), "partial_failure"),
            (json!(GroupStatus::Verified), "verified"),
            (json!(GroupStatus::Failed), "failed"),
            (json!(FileStatus::NotAttempted), "not_attempted"),
            (json!(FileStatus::Verified), "verified"),
            (json!(FileStatus::Failed), "failed"),
            (json!(FileStatus::RolledBack), "rolled_back"),
            (json!(FileStatus::CleanupFailed), "cleanup_failed"),
            (json!(FileKind::Media), "media"),
            (json!(FileKind::Original), "original"),
            (json!(FileKind::Companion), "companion"),
            (json!(FileKind::Sidecar), "sidecar"),
            (json!(XmpStatus::Written), "written"),
            (json!(XmpStatus::Failed), "failed"),
        ];
        for (value, text) in cases {
            assert_eq!(value, Value::from(text));
        }
        let report = PicksReport {
            schema_version: 1,
            state: ManifestState::PartialFailure,
            completed_files: 1,
            completed_groups: 0,
            failed_groups: 1,
            groups: vec![GroupReport {
                photo_id: 7,
                original: "/src/a.nef".into(),
                basename: Some("a".into()),
                status: GroupStatus::Failed,
                error: Some("boom".into()),
                files: vec![FileReport {
                    source: "/src/a.nef".into(),
                    destination: Some("/out/a.nef".into()),
                    kind: FileKind::Original,
                    status: FileStatus::RolledBack,
                    bytes: 3,
                    blake3: None,
                    output_retained: false,
                    error: None,
                }],
            }],
        };
        let text = serde_json::to_string(&report).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["state"], "partial_failure");
        assert_eq!(value["groups"][0]["status"], "failed");
        assert_eq!(value["groups"][0]["files"][0]["status"], "rolled_back");
        assert_eq!(value["groups"][0]["files"][0]["kind"], "original");
        let back: PicksReport = serde_json::from_str(&text).unwrap();
        assert_eq!(serde_json::to_string(&back).unwrap(), text);
        // Legacy manifests written with plain strings parse into the enums.
        let legacy: RunningManifest = serde_json::from_value(
            json!({"schema_version":1,"state":"running","mode":"picks","note":"n"}),
        )
        .unwrap();
        assert_eq!(legacy.state, ManifestState::Running);
        let written = json!(XmpEntry {
            photo_id: 1,
            source: "/a.jpg".into(),
            sidecar: Some("a.xmp".into()),
            status: XmpStatus::Written,
            bytes: Some(4),
            blake3: Some("h".into()),
            error: None,
        });
        assert_eq!(
            written,
            json!({"photo_id":1,"source":"/a.jpg","sidecar":"a.xmp","status":"written","bytes":4,"blake3":"h"})
        );
        let failed = json!(XmpEntry {
            photo_id: 1,
            source: "/a.jpg".into(),
            sidecar: None,
            status: XmpStatus::Failed,
            bytes: None,
            blake3: None,
            error: Some("e".into()),
        });
        assert_eq!(
            failed,
            json!({"photo_id":1,"source":"/a.jpg","sidecar":null,"status":"failed","error":"e"})
        );
    }
    #[test]
    fn export_copy_stops_at_its_source_snapshot_when_the_source_keeps_growing() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("growing.jpg");
        let target = dir.path().join("copy.jpg");
        fs::write(&source, vec![7; 64 * 1024]).unwrap();
        let mut output = fs::File::create(&target).unwrap();
        let mut chunks = 0;
        let result = copy_source(&source, &mut output, || {
            chunks += 1;
            OpenOptions::new()
                .append(true)
                .open(&source)?
                .write_all(b"more")?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(chunks, 1);
        assert_eq!(output.metadata().unwrap().len(), 64 * 1024);
    }
    #[test]
    fn export_copy_rejects_path_replacement_with_the_same_size_and_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.jpg");
        let target = dir.path().join("copy.jpg");
        fs::write(&source, b"old").unwrap();
        let old_time = fs::metadata(&source).unwrap().modified().unwrap();
        let mut output = fs::File::create(&target).unwrap();
        let result = copy_source(&source, &mut output, || {
            fs::rename(&source, dir.path().join("previous"))?;
            fs::write(&source, b"new")?;
            fs::File::options()
                .write(true)
                .open(&source)?
                .set_times(fs::FileTimes::new().set_modified(old_time))?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(source).unwrap(), b"new");
    }
    #[test]
    fn rejected_xmp_preserves_prior_stars() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fs::create_dir(&source).unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog")).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: source.join("a.nef"),
                ..Photo::default()
            }])
            .unwrap();
        let id = catalog.photos().unwrap()[0].id;
        catalog.set_rating(id, 4).unwrap();
        catalog.set_flag(id, Flag::Reject).unwrap();
        let destination = dir.path().join("out");
        catalog.export_xmp(&[id], &destination).unwrap();
        let xml = fs::read_to_string(destination.join("a.xmp")).unwrap();
        assert!(xml.contains("xmp:Rating=\"-1\""));
        assert!(xml.contains("shadowroom:PriorRating=\"4\""));
    }
    #[test]
    fn decisions_survive_reindex_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("catalog.db");
        let c = Catalog::open(&db).unwrap();
        let mut p = Photo {
            path: dir.path().join("image.jpg"),
            ..Photo::default()
        };
        c.upsert_photos(&[p.clone()]).unwrap();
        let id = c.photos().unwrap()[0].id;
        c.set_rating(id, 5).unwrap();
        c.set_flag(id, Flag::Pick).unwrap();
        p.width = 4000;
        c.upsert_photos(&[p]).unwrap();
        c.flush().unwrap();
        drop(c);
        let c = Catalog::open(&db).unwrap();
        let p = c.photos().unwrap().remove(0);
        assert_eq!(p.rating, 5);
        assert_eq!(p.flag, Flag::Pick);
        assert_eq!(p.width, 4000);
    }
    #[test]
    fn selection_loads_only_requested_online_rows_in_id_order_with_decisions() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.db")).unwrap();
        let rows = ["a.jpg", "b.jpg", "offline/c.jpg", "d.jpg"].map(|name| Photo {
            path: dir.path().join(name),
            ..Default::default()
        });
        catalog.upsert_photos(&rows).unwrap();
        let photos = catalog.photos().unwrap();
        let [a, b, offline, other] =
            rows.map(|row| photos.iter().find(|p| p.path == row.path).unwrap());
        let mut decision = PhotoDecision::from(b);
        decision.trashed = true;
        decision.rating = 4;
        catalog.set_decisions(&[decision]).unwrap();
        assert_eq!(
            catalog
                .set_offline(&dir.path().join("offline"), true)
                .unwrap(),
            1
        );
        // A damaged, unrelated record must never be deserialized by this read.
        catalog
            .connection
            .lock()
            .unwrap()
            .execute(
                "UPDATE photos SET data='{\"width\":\"bad\"}' WHERE id=?1",
                [other.id],
            )
            .unwrap();
        assert!(catalog.photos().is_err());
        assert!(catalog.photos_by_id(&[]).unwrap().is_empty());
        let selected = catalog
            .photos_by_id(&[b.id, i64::MAX, a.id, b.id, offline.id])
            .unwrap();
        let mut expected = [a.id, b.id];
        expected.sort_unstable();
        assert_eq!(selected.iter().map(|p| p.id).collect::<Vec<_>>(), expected);
        let second = selected.iter().find(|p| p.id == b.id).unwrap();
        assert_eq!(second.rating, 4);
        assert!(second.trashed);
    }

    #[test]
    fn export_queries_preserve_selection_order_deduplication_and_trash_filter() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("catalog.db")).unwrap();
        catalog
            .upsert_photos(
                &(0..3)
                    .map(|index| Photo {
                        path: format!("/source/{index}.jpg").into(),
                        ..Default::default()
                    })
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        let mut decisions: Vec<_> = catalog
            .photos()
            .unwrap()
            .iter()
            .map(PhotoDecision::from)
            .collect();
        decisions[1].trashed = true;
        decisions[1].flag = Flag::Pick;
        decisions[2].flag = Flag::Pick;
        catalog.set_decisions(&decisions).unwrap();
        let ids: Vec<_> = decisions.iter().map(|d| d.id).collect();
        let plan = catalog
            .prepare_export(
                Path::new("/unused"),
                false,
                &[ids[2], ids[1], ids[0], ids[2], i64::MAX],
            )
            .unwrap();
        assert_eq!(
            plan.photos.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![ids[0], ids[2]]
        );
        assert_eq!(plan.photos[1].flag, Flag::Pick);
        // Picks export: no ids means every pick in the catalog; ids scope it
        // (the current view) and still require the captured Pick flag.
        let picks = |scope: &[i64]| {
            catalog
                .prepare_export(Path::new("/unused"), true, scope)
                .unwrap()
                .photos
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(picks(&[]), vec![ids[2]]);
        assert!(picks(&[ids[0]]).is_empty());
        assert_eq!(picks(&[ids[2], ids[1], ids[0]]), vec![ids[2]]);
        for invalid in [vec![], vec![ids[0], ids[1]], vec![ids[0], i64::MAX]] {
            assert!(
                catalog
                    .prepare_export_kind(
                        &dir.path().join("invalid"),
                        ExportKind::Selection,
                        &invalid
                    )
                    .is_err()
            );
        }
        assert!(!dir.path().join("invalid").exists());
        assert!(
            catalog
                .prepare_export(Path::new("/unused"), false, &[])
                .unwrap()
                .photos
                .is_empty()
        );
    }
    #[test]
    fn batched_export_scopes_preserve_order_flags_and_selection_errors() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        let out = dir.path().join("out");
        let photos: Vec<_> = (0..EXPORT_BATCH_THRESHOLD + 6)
            .map(|i| Photo {
                path: dir.path().join(format!("shot{i}.jpg")),
                ..Default::default()
            })
            .collect();
        catalog.upsert_photos(&photos).unwrap();
        catalog.connection.lock().unwrap().execute_batch(
            "UPDATE photos SET rating=id%6, flag=CASE WHEN id%2=0 OR id=1 THEN 'pick' ELSE 'none' END,
                trashed=(id=1);"
        ).unwrap();
        let mut expected = catalog.photos().unwrap();
        let outside = expected.pop().unwrap();
        assert_eq!(outside.flag, Flag::Pick);
        let removed = expected.remove(0);
        assert!(removed.trashed);
        let read = |kind, ids: &[i64]| {
            catalog
                .prepare_export_kind(&out, kind, ids)
                .map(|plan| plan.photos)
        };
        let mut ids: Vec<_> = expected.iter().rev().map(|p| p.id).collect();
        ids.extend([ids[0], ids[3]]);
        assert_eq!(read(ExportKind::Selection, &ids).unwrap(), expected);
        for missing in [removed.id, i64::MIN, i64::MAX] {
            ids.push(missing);
            assert!(
                read(ExportKind::Selection, &ids)
                    .unwrap_err()
                    .to_string()
                    .contains("missing or in Trash")
            );
            ids.pop();
        }
        ids.extend([removed.id, i64::MIN, i64::MAX]);
        assert_eq!(read(ExportKind::Xmp, &ids).unwrap(), expected);
        expected.retain(|p| p.flag == Flag::Pick);
        assert_eq!(read(ExportKind::Picks, &ids).unwrap(), expected);
        assert!(read(ExportKind::Picks, &[]).unwrap().contains(&outside));

        sync(&catalog, &[remote_record("remote.jpg", 100, None)], 1, true);
        let remote = catalog
            .photos()
            .unwrap()
            .into_iter()
            .find(Photo::is_remote)
            .unwrap();
        catalog
            .connection
            .lock()
            .unwrap()
            .execute("UPDATE photos SET flag='pick' WHERE id=?1", [remote.id])
            .unwrap();
        ids.retain(|id| *id != removed.id && *id > 0 && *id != i64::MAX);
        ids.push(remote.id);
        for kind in [ExportKind::Picks, ExportKind::Selection, ExportKind::Xmp] {
            assert!(
                read(kind, &ids)
                    .unwrap_err()
                    .to_string()
                    .contains("remote photos")
            );
        }
        assert!(!out.exists());
    }

    #[test]
    fn batched_export_uses_primary_keys_without_sorting_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        let conn = catalog.connection.lock().unwrap();
        let mut query = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {EXPORT_SCOPE_QUERY}"))
            .unwrap();
        let ids = serde_json::to_string(&(1..=3000).collect::<Vec<_>>()).unwrap();
        for picks in [false, true] {
            let plan = query
                .query_map(params![ids, picks], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n");
            assert!(
                plan.contains("SEARCH photos USING INTEGER PRIMARY KEY"),
                "{plan}"
            );
            assert!(
                !plan.contains("SCAN photos") && !plan.contains("TEMP B-TREE FOR ORDER BY"),
                "{plan}"
            );
        }
    }

    #[test]
    fn selection_export_copies_only_explicit_groups_without_changing_decisions() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let out = dir.path().join("out");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&out).unwrap();
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        catalog.set_sidecar_read_only(vec![source.clone()]);
        let mut ids = Vec::new();
        for name in ["a.orf", "b.jpg", "c.jpg", "d.jpg"] {
            let path = source.join(name);
            fs::write(&path, name).unwrap();
            catalog
                .upsert_photos(&[Photo {
                    path: path.clone(),
                    companion_path: (name == "a.orf").then(|| source.join("a.jpg")),
                    ..Photo::default()
                }])
                .unwrap();
            ids.push(
                catalog
                    .photos()
                    .unwrap()
                    .iter()
                    .find(|p| p.path == path)
                    .unwrap()
                    .id,
            );
        }
        fs::write(source.join("a.jpg"), b"companion").unwrap();
        fs::write(source.join("a.XMP"), b"sidecar").unwrap();
        fs::write(out.join("a.jpg"), b"keep").unwrap();
        catalog.set_flag(ids[1], Flag::Reject).unwrap();
        catalog.set_flag(ids[2], Flag::Pick).unwrap();
        catalog.set_flag(ids[3], Flag::Pick).unwrap();
        let decisions = || {
            catalog
                .photos()
                .unwrap()
                .iter()
                .map(PhotoDecision::from)
                .collect::<Vec<_>>()
        };
        let before = decisions();
        let selected = [ids[2], ids[0], ids[1], ids[0]];
        assert!(
            catalog
                .prepare_export_kind(&source.join("out"), ExportKind::Selection, &selected)
                .unwrap()
                .execute()
                .is_err()
        );
        assert!(!source.join("out").exists());
        let plan = catalog
            .prepare_export_kind(&out, ExportKind::Selection, &selected)
            .unwrap();
        assert_eq!(plan.execute().unwrap(), 5);
        assert_eq!(decisions(), before);
        assert_eq!(fs::read(out.join("a.jpg")).unwrap(), b"keep");
        assert_eq!(fs::read(out.join("a-1.orf")).unwrap(), b"a.orf");
        assert_eq!(fs::read(out.join("a-1.jpg")).unwrap(), b"companion");
        assert_eq!(fs::read(out.join("a-1.XMP")).unwrap(), b"sidecar");
        assert_eq!(fs::read(out.join("b.jpg")).unwrap(), b"b.jpg");
        assert_eq!(fs::read(out.join("c.jpg")).unwrap(), b"c.jpg");
        assert!(!out.join("d.jpg").exists());
        assert!(!out.join("shadowroom-picks-manifest.json").exists());
        let report: PicksReport = serde_json::from_slice(
            &fs::read(out.join("shadowroom-selection-manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(report.state, ManifestState::Completed);
        assert_eq!(report.completed_groups, 3);
        assert!(
            report
                .groups
                .iter()
                .all(|group| group.status == GroupStatus::Verified)
        );
    }
    #[test]
    fn export_snapshot_and_duplicate_sidecar_mapping() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::open(&dir.path().join("db")).unwrap();
        // Counts below exclude Shadowroom's own decision sidecars.
        c.set_sidecar_read_only(vec![dir.path().to_path_buf()]);
        for folder in ["first", "second"] {
            fs::create_dir(dir.path().join(folder)).unwrap();
            let path = dir.path().join(folder).join("same.jpg");
            fs::write(&path, b"original").unwrap();
            c.upsert_photos(&[Photo {
                path,
                ..Default::default()
            }])
            .unwrap();
        }
        let photos = c.photos().unwrap();
        let ids: Vec<_> = photos.iter().map(|p| p.id).collect();
        for id in &ids {
            c.set_flag(*id, Flag::Pick).unwrap();
        }
        let picks = c
            .prepare_export(&dir.path().join("picks"), true, &[])
            .unwrap();
        for id in &ids {
            c.set_flag(*id, Flag::Reject).unwrap();
        }
        assert_eq!(picks.execute().unwrap(), 2);
        let out = dir.path().join("xmp");
        assert_eq!(c.export_xmp(&ids, &out).unwrap(), 2);
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(out.join("shadowroom-xmp-manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest.as_array().unwrap().len(), 2);
        assert_ne!(manifest[0]["sidecar"], manifest[1]["sidecar"]);
        assert_eq!(
            c.connection
                .lock()
                .unwrap()
                .query_row("PRAGMA synchronous", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        c.flush().unwrap();
    }
    #[test]
    fn incremental_readset_is_scoped_to_source() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::open(&dir.path().join("db")).unwrap();
        for path in ["/photos/a.jpg", "/photos/sub/β.jpg", "/photosevil/b.jpg"] {
            c.upsert_photos(&[Photo {
                path: PathBuf::from(path),
                modified_at: 123,
                companion_path: Some(PathBuf::from("/photos/a.jpeg")),
                ..Default::default()
            }])
            .unwrap();
        }
        let fingerprints = c.fingerprints(Path::new("/photos")).unwrap();
        assert_eq!(fingerprints.len(), 2);
        assert_eq!(
            fingerprints[Path::new("/photos/sub/β.jpg")].modified_at,
            123
        );
        assert_eq!(
            fingerprints[Path::new("/photos/a.jpg")].companion_path,
            Some(PathBuf::from("/photos/a.jpeg"))
        );
    }
    #[test]
    fn jpeg_to_raw_promotion_preserves_id_and_history_writes() {
        use crate::indexer::{IndexOptions, Indexer};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("card");
        fs::create_dir(&root).unwrap();
        let jpeg = root.join("frame.jpg");
        let raw = root.join("frame.nef");
        fs::write(&jpeg, b"jpeg").unwrap();
        let db = dir.path().join("catalog.db");
        let catalog = Catalog::open(&db).unwrap();
        let options = IndexOptions {
            read_exif: false,
            ..Default::default()
        };
        Indexer::start(catalog.clone(), root.clone(), options.clone())
            .join()
            .unwrap();
        let original = catalog.photos().unwrap().remove(0);
        let before = PhotoDecision::from(&original);
        let rated = PhotoDecision {
            rating: 4,
            flag: Flag::Pick,
            label: ColorLabel::Blue,
            trashed: true,
            ..before
        };
        catalog.set_decisions(&[rated]).unwrap();
        fs::write(&raw, b"raw").unwrap();
        Indexer::start(catalog.clone(), root, options)
            .join()
            .unwrap();
        let photos = catalog.photos().unwrap();
        assert_eq!(photos.len(), 1);
        let paired = &photos[0];
        assert_eq!(paired.id, original.id);
        assert_eq!(paired.path, fs::canonicalize(&raw).unwrap());
        assert_eq!(
            paired.companion_path,
            Some(fs::canonicalize(&jpeg).unwrap())
        );
        assert_eq!(PhotoDecision::from(paired), rated);
        // Undo and a delayed outbox write captured before import both still work.
        catalog.set_decisions(&[before]).unwrap();
        assert_eq!(PhotoDecision::from(&catalog.photos().unwrap()[0]), before);
        catalog.set_decisions(&[rated]).unwrap();
        drop(catalog);
        let reopened = Catalog::open(&db).unwrap();
        assert_eq!(PhotoDecision::from(&reopened.photos().unwrap()[0]), rated);
    }
    #[test]
    fn a_late_schema_error_rolls_back_the_entire_upgrade() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog.db");
        let old = Connection::open(&path).unwrap();
        // Simulate an incompatible table discovered late in setup.
        old.execute_batch(
            "CREATE TABLE ingest_log(legacy TEXT); INSERT INTO ingest_log VALUES('keep');",
        )
        .unwrap();
        assert!(Catalog::open(&path).is_err());
        let names = old
            .prepare("SELECT name FROM sqlite_master WHERE type='table'")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(names, ["ingest_log"]);
        let legacy: String = old
            .query_row("SELECT legacy FROM ingest_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(legacy, "keep");
    }

    #[test]
    fn old_catalog_migrates_trash_and_reindex_exports_preserve_the_decision() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("old.sqlite3");
        let source = directory.path().join("original.jpg");
        fs::write(&source, b"unchanged original").unwrap();
        let old = Connection::open(&database).unwrap();
        old.execute_batch("CREATE TABLE photos(id INTEGER PRIMARY KEY,path TEXT NOT NULL UNIQUE,modified_at INTEGER NOT NULL,size_bytes INTEGER NOT NULL,rating INTEGER NOT NULL DEFAULT 0,flag TEXT NOT NULL DEFAULT 'none',label TEXT NOT NULL DEFAULT '',data TEXT NOT NULL);").unwrap();
        let photo = Photo {
            path: source.clone(),
            ..Default::default()
        };
        old.execute(
            "INSERT INTO photos(id,path,modified_at,size_bytes,data) VALUES(77,?1,0,18,?2)",
            params![
                source.to_string_lossy(),
                serde_json::to_string(&photo).unwrap()
            ],
        )
        .unwrap();
        drop(old);
        let catalog = Catalog::open(&database).unwrap();
        let before = PhotoDecision::from(&catalog.photos().unwrap()[0]);
        assert_eq!(before.id, 77);
        assert!(!before.trashed);
        let trashed = PhotoDecision {
            flag: Flag::Pick,
            rating: 5,
            trashed: true,
            ..before
        };
        catalog.set_decisions(&[trashed]).unwrap();
        catalog.upsert_photos(&[photo]).unwrap();
        assert_eq!(PhotoDecision::from(&catalog.photos().unwrap()[0]), trashed);
        assert_eq!(
            catalog
                .export_picks(&directory.path().join("copies"))
                .unwrap(),
            0
        );
        assert_eq!(
            catalog
                .export_xmp(&[77], &directory.path().join("xmp"))
                .unwrap(),
            0
        );
        drop(catalog);
        let reopened = Catalog::open(&database).unwrap();
        assert_eq!(PhotoDecision::from(&reopened.photos().unwrap()[0]), trashed);
        reopened.set_decisions(&[before]).unwrap();
        assert!(!reopened.photos().unwrap()[0].trashed);
        assert_eq!(fs::read(source).unwrap(), b"unchanged original");
    }
    /// A catalog written before metadata revisions opens, keeps its rows at
    /// revision 0, and stamps every later write; statements of the previous
    /// release still work on the migrated file and keep revisions current.
    #[test]
    fn catalog_without_revisions_migrates_and_stays_writable_by_older_statements() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("previous-release.sqlite3");
        let old = Connection::open(&database).unwrap();
        // The previous release's schema (trash and source columns, no data_rev).
        old.execute_batch("CREATE TABLE photos(id INTEGER PRIMARY KEY,path TEXT NOT NULL UNIQUE,modified_at INTEGER NOT NULL,size_bytes INTEGER NOT NULL,rating INTEGER NOT NULL DEFAULT 0 CHECK(rating BETWEEN 0 AND 5),flag TEXT NOT NULL DEFAULT 'none',label TEXT NOT NULL DEFAULT '',data TEXT NOT NULL,trashed INTEGER NOT NULL DEFAULT 0 CHECK(trashed IN (0,1)),source_device TEXT,source_root TEXT,source_volume TEXT,source_relative TEXT);").unwrap();
        for (id, name) in [(3, "a.jpg"), (9, "b.jpg")] {
            let photo = Photo {
                path: format!("/old/{name}").into(),
                filename: name.into(),
                camera: "Old".into(),
                ..Default::default()
            };
            old.execute(
                "INSERT INTO photos(id,path,modified_at,size_bytes,data,rating) VALUES(?1,?2,0,1,?3,4)",
                params![id, format!("/old/{name}"), serde_json::to_string(&photo).unwrap()],
            )
            .unwrap();
        }
        drop(old);

        let catalog = Catalog::open(&database).unwrap();
        let revisions = |catalog: &Catalog| -> Vec<(i64, i64)> {
            catalog
                .photo_revisions(|_, _| false)
                .unwrap()
                .iter()
                .map(|row| (row.decision.id, row.revision))
                .collect()
        };
        assert_eq!(revisions(&catalog), vec![(3, 0), (9, 0)]);
        let full = catalog.photos().unwrap();
        let parsed: Vec<Photo> = catalog
            .photo_revisions(|_, _| true)
            .unwrap()
            .into_iter()
            .map(|row| row.photo.unwrap())
            .collect();
        assert_eq!(parsed, full);
        assert_eq!(full[0].rating, 4);
        assert_eq!(full[1].camera, "Old");

        // Decisions are not metadata; hash and metadata writes are.
        catalog
            .set_decisions(&[PhotoDecision {
                rating: 1,
                ..PhotoDecision::from(&full[0])
            }])
            .unwrap();
        assert_eq!(revisions(&catalog), vec![(3, 0), (9, 0)]);
        catalog.set_dhashes(&[(9, 5)]).unwrap();
        let after_hash = revisions(&catalog);
        assert_eq!(after_hash[0], (3, 0));
        assert!(after_hash[1].1 > 0);
        drop(catalog);

        // The previous release's own statements on the migrated file.
        let old = Connection::open(&database).unwrap();
        old.execute(
            "INSERT INTO photos(path,modified_at,size_bytes,data) VALUES('/old/c.jpg',0,1,'{}')",
            [],
        )
        .unwrap();
        old.execute(
            "UPDATE photos SET data='{\"camera\":\"New\"}' WHERE id=3",
            [],
        )
        .unwrap();
        let rows: Vec<(i64, String)> = old
            .prepare("SELECT id,data FROM photos ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows.len(), 3);
        drop(old);

        // Reopening is idempotent and every write got a distinct new revision.
        let reopened = Catalog::open(&database).unwrap();
        let stamped = revisions(&reopened);
        assert_eq!(stamped.len(), 3);
        assert!(stamped.iter().all(|&(_, revision)| revision > 0));
        let mut distinct: Vec<_> = stamped.iter().map(|&(_, revision)| revision).collect();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), 3);
        assert_eq!(reopened.photos().unwrap()[0].camera, "New");
    }
    #[test]
    fn distinct_raw_and_jpeg_ids_are_never_deleted_or_decision_merged() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        let raw = dir.path().join("frame.nef");
        let jpeg = dir.path().join("frame.jpg");
        catalog
            .upsert_photos(&[
                Photo {
                    path: raw.clone(),
                    ..Default::default()
                },
                Photo {
                    path: jpeg.clone(),
                    ..Default::default()
                },
            ])
            .unwrap();
        let photos = catalog.photos().unwrap();
        let raw_id = photos.iter().find(|p| p.path == raw).unwrap().id;
        let jpeg_id = photos.iter().find(|p| p.path == jpeg).unwrap().id;
        let decisions = [
            PhotoDecision {
                id: raw_id,
                rating: 5,
                flag: Flag::Pick,
                label: ColorLabel::Blue,
                trashed: false,
            },
            PhotoDecision {
                id: jpeg_id,
                rating: 1,
                flag: Flag::Reject,
                label: ColorLabel::Green,
                trashed: false,
            },
        ];
        catalog.set_decisions(&decisions).unwrap();
        catalog
            .upsert_photos(&[Photo {
                path: raw.clone(),
                companion_path: Some(jpeg.clone()),
                ..Default::default()
            }])
            .unwrap();
        let photos = catalog.photos().unwrap();
        assert_eq!(photos.len(), 2);
        for decision in decisions {
            assert_eq!(
                PhotoDecision::from(photos.iter().find(|p| p.id == decision.id).unwrap()),
                decision
            );
        }
        assert!(
            photos
                .iter()
                .find(|p| p.id == raw_id)
                .unwrap()
                .companion_path
                .is_none()
        );
        catalog.set_decisions(&decisions).unwrap();
    }
    #[test]
    fn one_jpeg_has_only_one_deterministic_raw_owner() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&dir.path().join("db")).unwrap();
        let jpeg = dir.path().join("frame.jpg");
        let first = dir.path().join("frame.arw");
        let second = dir.path().join("frame.nef");
        catalog
            .upsert_photos(&[
                Photo {
                    path: second,
                    companion_path: Some(jpeg.clone()),
                    ..Default::default()
                },
                Photo {
                    path: first.clone(),
                    companion_path: Some(jpeg),
                    ..Default::default()
                },
            ])
            .unwrap();
        let photos = catalog.photos().unwrap();
        assert_eq!(photos.len(), 2);
        let owners: Vec<_> = photos
            .iter()
            .filter(|p| p.companion_path.is_some())
            .collect();
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].path, first);
    }
    #[test]
    fn decisions_batch_is_atomic_and_pair_coalesces() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::open(&dir.path().join("db")).unwrap();
        let jpg = dir.path().join("a.jpg");
        c.upsert_photos(&[Photo {
            path: jpg.clone(),
            ..Default::default()
        }])
        .unwrap();
        let id = c.photos().unwrap()[0].id;
        c.set_rating(id, 4).unwrap();
        c.set_flag(id, Flag::Pick).unwrap();
        let result = c.set_decisions(&[
            PhotoDecision {
                id,
                rating: 1,
                flag: Flag::Reject,
                label: ColorLabel::Blue,
                trashed: false,
            },
            PhotoDecision {
                id: 9999,
                rating: 0,
                flag: Flag::None,
                label: ColorLabel::None,
                trashed: false,
            },
        ]);
        assert!(result.is_err());
        assert_eq!(c.photos().unwrap()[0].rating, 4);
        c.upsert_photos(&[Photo {
            path: dir.path().join("a.nef"),
            companion_path: Some(jpg),
            ..Default::default()
        }])
        .unwrap();
        let photos = c.photos().unwrap();
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].rating, 4);
        assert_eq!(photos[0].flag, Flag::Pick);
    }
    #[test]
    fn exports_never_overwrite_and_sources_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fs::create_dir(&source).unwrap();
        let original = source.join("a.jpg");
        fs::write(&original, b"original").unwrap();
        let c = Catalog::open(&dir.path().join("c.db")).unwrap();
        c.upsert_photos(&[Photo {
            path: original.clone(),
            ..Photo::default()
        }])
        .unwrap();
        let id = c.photos().unwrap()[0].id;
        c.set_flag(id, Flag::Pick).unwrap();
        assert!(c.export_picks(&source).is_err());
        let out = dir.path().join("out");
        c.export_picks(&out).unwrap();
        c.export_picks(&out).unwrap();
        assert_eq!(fs::read(out.join("a-1.jpg")).unwrap(), b"original");
        assert_eq!(fs::read(original).unwrap(), b"original");
        c.export_xmp(&[id], &out).unwrap();
        let xml = fs::read_to_string(out.join("a.xmp")).unwrap();
        assert!(xml.contains("shadowroom:Flag=\"pick\""));
    }

    fn remote_record(
        path: &str,
        modified_at: i64,
        dhash: Option<u64>,
    ) -> crate::remote::protocol::PhotoRecord {
        crate::remote::protocol::PhotoRecord {
            key: crate::remote::protocol::PhotoKey {
                root_id: "root".into(),
                volume_id: "volume".into(),
                relative_path: path.into(),
                size_bytes: 10,
                modified_at,
                companion_path: None,
                companion_size_bytes: 0,
                companion_modified_at: 0,
            },
            metadata: Photo {
                dhash,
                ..Photo::default()
            },
            revision: 1,
        }
    }
    fn sync(
        c: &Catalog,
        records: &[crate::remote::protocol::PhotoRecord],
        revision: u64,
        full: bool,
    ) {
        let token = Catalog::remote_stage_token();
        c.stage_remote(&token, "device", "root", records, &[])
            .unwrap();
        c.finish_remote_sync(&token, "device", "root", revision, full)
            .unwrap();
    }
    fn dhash_of(c: &Catalog, path: &str) -> Option<u64> {
        c.photos()
            .unwrap()
            .into_iter()
            .find(|p| p.path == Path::new(path))
            .unwrap()
            .dhash
    }

    #[test]
    fn remote_resync_keeps_local_hashes_of_unchanged_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::open(&dir.path().join("c.db")).unwrap();
        sync(
            &c,
            &[
                remote_record("same.jpg", 1, None),
                remote_record("changed.jpg", 1, None),
                remote_record("agent.jpg", 1, None),
            ],
            1,
            true,
        );
        // Hashes computed locally from fetched previews; full u64 range.
        let local = u64::MAX - 5;
        let ids: Vec<_> = c.photos().unwrap().iter().map(|p| p.id).collect();
        c.set_dhashes(&ids.iter().map(|&id| (id, local)).collect::<Vec<_>>())
            .unwrap();
        // A full resync from an agent with no hashes resends every record.
        sync(
            &c,
            &[
                remote_record("same.jpg", 1, None),
                remote_record("changed.jpg", 2, None),
                remote_record("agent.jpg", 1, Some(7)),
            ],
            2,
            true,
        );
        assert_eq!(dhash_of(&c, "same.jpg"), Some(local));
        assert_eq!(dhash_of(&c, "changed.jpg"), None);
        assert_eq!(dhash_of(&c, "agent.jpg"), Some(7));
        assert!(c.photos().unwrap().iter().all(|p| match &p.source {
            PhotoSource::Remote(source) => source.available,
            PhotoSource::Local => false,
        }));
    }

    /// Remote metadata sync cost per staging batch size (FULL-synchronous
    /// commits). Set SHADOWROOM_INDEX_BENCH_DIR to a real disk, not tmpfs.
    #[test]
    #[ignore]
    fn remote_sync_staging_harness() {
        use std::time::Instant;
        let base = std::env::var_os("SHADOWROOM_INDEX_BENCH_DIR").unwrap_or_else(|| "/tmp".into());
        let records: Vec<_> = (0..20_000)
            .map(|i| remote_record(&format!("shoot/f{:03}/p{i:06}.jpg", i / 500), 1, Some(i)))
            .collect();
        for batch in [128, 512, 2048] {
            let dir = tempfile::tempdir_in(&base).unwrap();
            let c = Catalog::open(&dir.path().join("c.db")).unwrap();
            let started = Instant::now();
            let token = Catalog::remote_stage_token();
            for chunk in records.chunks(batch) {
                c.stage_remote(&token, "device", "root", chunk, &[])
                    .unwrap();
            }
            let staged = started.elapsed();
            c.finish_remote_sync(&token, "device", "root", 1, true)
                .unwrap();
            eprintln!(
                "batch {batch}: stage {staged:?}, total {:?}",
                started.elapsed()
            );
        }
    }

    #[test]
    fn abandoned_remote_staging_is_pruned_without_touching_live_batches() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::open(&dir.path().join("c.db")).unwrap();
        let record = [remote_record("a.jpg", 1, None)];
        let abandoned = format!("{:016x}{:032x}", 1u64, 5u128);
        let legacy = format!("{:032x}", 6u128);
        let live = Catalog::remote_stage_token();
        for token in [abandoned.as_str(), &legacy, &live] {
            c.stage_remote(token, "device", "root", &record, &[])
                .unwrap();
        }
        assert_eq!(
            c.prune_remote_stage(std::time::Duration::from_secs(24 * 3600))
                .unwrap(),
            1
        );
        let conn = c.connection.lock().unwrap();
        let mut remaining: Vec<String> = conn
            .prepare("SELECT token FROM remote_stage ORDER BY token")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        remaining.sort();
        let mut expected = vec![legacy, live.to_string()];
        expected.sort();
        assert_eq!(remaining, expected);
    }

    #[test]
    fn live_staging_survives_a_clock_jump_and_lost_rows_fail_the_publish() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::open(&dir.path().join("c.db")).unwrap();
        // A sync in progress whose token looks ancient (wall clock jumped).
        let old = format!("{:016x}{:032x}", 2u64, 9u128);
        live_stage_tokens().insert(old.clone());
        let live = StageToken(old);
        let rows = c
            .stage_remote(
                &live,
                "device",
                "root",
                &[
                    remote_record("a.jpg", 1, None),
                    remote_record("b.jpg", 1, None),
                ],
                &[],
            )
            .unwrap();
        assert_eq!(rows, 2);
        // Restaging a path replaces its row rather than adding one.
        let rows = rows
            + c.stage_remote(&live, "device", "root", &[], &["a.jpg".into()])
                .unwrap();
        assert_eq!(rows, 2);
        assert_eq!(
            c.prune_remote_stage(std::time::Duration::from_secs(60))
                .unwrap(),
            0
        );
        // Another process pruning it anyway is detected before publishing.
        c.connection
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM remote_stage WHERE token=?1 AND path='b.jpg'",
                [&*live],
            )
            .unwrap();
        let publish = RemotePublish {
            revision: 5,
            history: None,
            full: true,
            staged_rows: Some(rows),
        };
        let error = c
            .publish_remote_sync(&live, "device", "root", &publish)
            .unwrap_err();
        assert!(error.to_string().contains("lost rows"), "{error:#}");
        assert_eq!(c.remote_revision("device", "root").unwrap(), 0);
        assert!(c.photos().unwrap().is_empty());
        // Once the token is dropped it is prunable like any abandoned batch.
        drop(live);
        assert_eq!(
            c.prune_remote_stage(std::time::Duration::from_secs(60))
                .unwrap(),
            1
        );
    }
}
