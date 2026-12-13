//! Verification markers for archived images. Older clients may use REPLACE
//! with recursive triggers or foreign keys disabled, so evict on INSERT too.
use crate::error::StoreError;
use rusqlite::Connection;

pub(crate) fn ensure(conn: &Connection) -> Result<(), StoreError> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE (type='table' AND name='verified_media')
         OR (type='trigger' AND tbl_name='artifacts'
             AND name IN ('media_insert','media_update','media_delete'))",
        [],
        |row| row.get(0),
    )?;
    if count == 4 {
        return Ok(());
    }
    let tx = super::ImmediateTx::begin(conn)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS verified_media (
            session_id TEXT NOT NULL, agent_id TEXT NOT NULL, artifact_id TEXT NOT NULL,
            size INTEGER NOT NULL, checksum BLOB NOT NULL,
            PRIMARY KEY (session_id, agent_id, artifact_id),
            FOREIGN KEY (session_id, agent_id, artifact_id)
                REFERENCES artifacts(session_id, agent_id, artifact_id) ON DELETE CASCADE
        ) WITHOUT ROWID;
        DELETE FROM verified_media;
        CREATE TRIGGER IF NOT EXISTS media_insert AFTER INSERT ON artifacts BEGIN
            DELETE FROM verified_media WHERE session_id=NEW.session_id
                AND agent_id=NEW.agent_id AND artifact_id=NEW.artifact_id;
        END;
        CREATE TRIGGER IF NOT EXISTS media_update AFTER UPDATE ON artifacts BEGIN
            DELETE FROM verified_media WHERE session_id=OLD.session_id
                AND agent_id=OLD.agent_id AND artifact_id=OLD.artifact_id;
            DELETE FROM verified_media WHERE session_id=NEW.session_id
                AND agent_id=NEW.agent_id AND artifact_id=NEW.artifact_id;
        END;
        CREATE TRIGGER IF NOT EXISTS media_delete AFTER DELETE ON artifacts BEGIN
            DELETE FROM verified_media WHERE session_id=OLD.session_id
                AND agent_id=OLD.agent_id AND artifact_id=OLD.artifact_id;
        END;",
    )?;
    tx.commit()
}
