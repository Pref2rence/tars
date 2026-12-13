//! Additive, rebuildable archive reference cache keyed by `history_records`.
use crate::error::StoreError;
use rusqlite::Connection;

/// `archive_refs` plus one eviction trigger per write verb on `history_records`.
const ARCHIVE_OBJECTS: i64 = 4;

/// Install the archive reference cache, rebuilding it whenever it is incomplete.
///
/// Every entry is derived from a rewrite record and can be recomputed, so the
/// table is always safe to drop. The caller must be in autocommit mode: a
/// healthy database costs one read of `sqlite_master` and no write lock, while
/// a repair recreates whatever is missing in one batch.
pub(crate) fn ensure_archive_index(conn: &Connection) -> Result<(), StoreError> {
    let objects: i64 = conn.query_row(
        "SELECT (SELECT count(*) FROM sqlite_master WHERE type='table' AND name='archive_refs')
              + (SELECT count(*) FROM sqlite_master
                 WHERE type='trigger' AND tbl_name='history_records'
                 AND name IN ('archive_refs_insert','archive_refs_update','archive_refs_delete'))",
        [],
        |row| row.get(0),
    )?;
    if objects == ARCHIVE_OBJECTS {
        return Ok(());
    }
    let tx = super::ImmediateTx::begin(conn)?;
    conn.execute_batch(
        r"
        CREATE TABLE IF NOT EXISTS archive_refs (
            session_id TEXT NOT NULL,
            agent_id   TEXT NOT NULL,
            record_id  TEXT NOT NULL,
            refs_json  TEXT NOT NULL,
            checksum   BLOB NOT NULL,
            PRIMARY KEY (session_id, agent_id, record_id),
            FOREIGN KEY (session_id, agent_id, record_id)
                REFERENCES history_records(session_id, agent_id, record_id) ON DELETE CASCADE
        ) WITHOUT ROWID;
        -- A missing trigger means records changed while the cache was blind:
        -- drop every entry instead of trusting partially stale rows.
        DELETE FROM archive_refs;
        -- Cascades and REPLACE remove rows without firing triggers (foreign_keys
        -- off, recursive_triggers off), so each verb evicts the keys it can see
        -- and eviction never depends on the FK being enforced.
        CREATE TRIGGER IF NOT EXISTS archive_refs_insert AFTER INSERT ON history_records
        BEGIN
            DELETE FROM archive_refs
             WHERE session_id=NEW.session_id AND agent_id=NEW.agent_id
               AND record_id=NEW.record_id;
        END;
        -- Any column may change: the refs are extracted from document_json, and
        -- an UPDATE may also move the row to another key.
        CREATE TRIGGER IF NOT EXISTS archive_refs_update AFTER UPDATE ON history_records
        BEGIN
            DELETE FROM archive_refs
             WHERE session_id=OLD.session_id AND agent_id=OLD.agent_id
               AND record_id=OLD.record_id;
            DELETE FROM archive_refs
             WHERE session_id=NEW.session_id AND agent_id=NEW.agent_id
               AND record_id=NEW.record_id;
        END;
        CREATE TRIGGER IF NOT EXISTS archive_refs_delete AFTER DELETE ON history_records
        BEGIN
            DELETE FROM archive_refs
             WHERE session_id=OLD.session_id AND agent_id=OLD.agent_id
               AND record_id=OLD.record_id;
        END;
    ",
    )?;
    tx.commit()
}
