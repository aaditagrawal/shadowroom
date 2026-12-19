//! The actor takes many snapshots during a scan. Keep a connection-local set
//! of changed IDs so that a small batch doesn't require reading the library.
//! Temporary triggers share their writer's transaction, including rollbacks,
//! without adding a persistent log or changing files opened by older builds.

use super::{
    Catalog, ColorLabel, Connection, Flag, PhotoDecision, PhotoRevision, Result, photo_from_row,
};
use std::{
    collections::HashSet,
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

const TRACK: &str = "
    CREATE TEMP TABLE snapshot_changes(id INTEGER PRIMARY KEY);
    CREATE TEMP TRIGGER snapshot_insert AFTER INSERT ON main.photos BEGIN
        INSERT INTO snapshot_changes VALUES (NEW.id) ON CONFLICT DO NOTHING;
    END;
    CREATE TEMP TRIGGER snapshot_delete AFTER DELETE ON main.photos BEGIN
        INSERT INTO snapshot_changes VALUES (OLD.id) ON CONFLICT DO NOTHING;
    END;
    CREATE TEMP TRIGGER snapshot_update
    AFTER UPDATE OF id,data,rating,flag,label,trashed,offline ON main.photos BEGIN
        INSERT INTO snapshot_changes VALUES (NEW.id) ON CONFLICT DO NOTHING;
        INSERT INTO snapshot_changes SELECT OLD.id WHERE OLD.id<>NEW.id ON CONFLICT DO NOTHING;
    END;";

const ALL: &str =
    "SELECT id,data,rating,flag,label,trashed,data_rev FROM photos WHERE offline=0 ORDER BY id";
const SOME: &str = "SELECT id,data,rating,flag,label,trashed,data_rev FROM photos
     WHERE id IN (SELECT value FROM json_each(?1)) AND offline=0 ORDER BY id";

#[derive(Default)]
pub(crate) struct PhotoCursor {
    connection: Weak<AtomicU64>,
    epoch: u64,
    data_version: i64,
}

pub(crate) struct Changes {
    /// None covers the whole library. IDs in scope absent from rows were
    /// removed or went offline, including previously withdrawn removals.
    pub scope: Option<HashSet<i64>>,
    pub rows: Vec<PhotoRevision>,
}

impl Catalog {
    pub(crate) fn photo_changes(
        &self,
        cursor: &mut PhotoCursor,
        extra: impl Iterator<Item = i64>,
        mut reparse: impl FnMut(i64, i64) -> bool,
    ) -> Result<Changes> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        let tx = conn.transaction()?;
        let epoch = self.photo_epoch.load(Ordering::Relaxed);
        if epoch == 0 {
            tx.execute_batch(TRACK)?;
        }
        // data_version covers writes via other connections, which cannot
        // fire these TEMP triggers. If another builder drained our set or
        // we switched connections, start from a complete snapshot as well.
        let version = tx.query_row("PRAGMA main.data_version", [], |row| row.get(0))?;
        let connection = Arc::downgrade(&self.photo_epoch);
        let current = cursor.connection.ptr_eq(&connection)
            && cursor.epoch == epoch
            && cursor.data_version == version;
        let scope = if current {
            let mut ids: HashSet<i64> = extra.collect();
            let mut stmt = tx.prepare_cached("SELECT id FROM temp.snapshot_changes")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                ids.insert(row.get(0)?);
            }
            Some(ids)
        } else {
            None
        };
        let rows = read_revisions(&tx, scope.as_ref(), |id, revision| {
            !current || reparse(id, revision)
        })?;
        // Parsing, draining and the cursor advance are one operation. A
        // malformed row must not discard pending changes on a failed read.
        tx.execute("DELETE FROM temp.snapshot_changes", [])?;
        tx.commit()?;
        let epoch = self.photo_epoch.fetch_add(1, Ordering::Relaxed) + 1;
        *cursor = PhotoCursor {
            connection,
            epoch,
            data_version: version,
        };
        Ok(Changes { scope, rows })
    }
}

pub(super) fn read_revisions(
    conn: &Connection,
    ids: Option<&HashSet<i64>>,
    mut reparse: impl FnMut(i64, i64) -> bool,
) -> Result<Vec<PhotoRevision>> {
    if ids.is_some_and(HashSet::is_empty) {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare_cached(if ids.is_some() { SOME } else { ALL })?;
    let mut rows = match ids {
        Some(ids) => stmt.query([serde_json::to_string(ids)?])?,
        None => stmt.query([])?,
    };
    let mut result = Vec::with_capacity(ids.map_or(0, HashSet::len));
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        let revision = row.get(6)?;
        let (decision, photo) = if reparse(id, revision) {
            let photo = photo_from_row(row)?;
            (PhotoDecision::from(&photo), Some(photo))
        } else {
            (
                PhotoDecision {
                    id,
                    rating: row.get(2)?,
                    flag: Flag::from(row.get_ref(3)?.as_str()?),
                    label: ColorLabel::from(row.get_ref(4)?.as_str()?),
                    trashed: row.get(5)?,
                },
                None,
            )
        };
        result.push(PhotoRevision {
            revision,
            decision,
            photo,
        });
    }
    Ok(result)
}
