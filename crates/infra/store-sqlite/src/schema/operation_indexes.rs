//! Additive, rebuildable indexes and per-session summaries for v9 databases.
use crate::error::StoreError;
use rusqlite::Connection;

// A necessary condition only. Escaped discriminators must reach the application
// parser. Never store or infer permission decisions in the totals cache.
pub(crate) const SPAWN_CANDIDATE: &str =
    r"(instr(input_json,'spawn_agent')>0 OR instr(input_json,'\u')>0)";

pub(crate) fn install(conn: &Connection) -> Result<(), StoreError> {
    // The caller holds BEGIN IMMEDIATE. If a trigger or table disappeared,
    // discard all snapshots that may have missed writes before reinstalling.
    let objects: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name IN
         ('operation_totals','operation_delta','operation_append','operation_edit','operation_remove',
          'idx_operations_active_session','idx_operations_spawn_candidates')", [], |r|r.get(0))?;
    if objects == 7 {
        return Ok(());
    }
    conn.execute_batch(&format!(
        r"
        CREATE INDEX IF NOT EXISTS idx_operations_active_session ON operations(session_id)
            WHERE status IN ('creating','running');
        CREATE INDEX IF NOT EXISTS idx_operations_spawn_candidates
            ON operations(session_id,target_agent_id,created_at_ms DESC,operation_id DESC)
            WHERE {SPAWN_CANDIDATE};
        CREATE TABLE IF NOT EXISTS operation_totals (
            session_id TEXT PRIMARY KEY REFERENCES sessions(session_id) ON DELETE CASCADE,
            totals TEXT NOT NULL, digest TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS operation_delta (
            session_id TEXT NOT NULL REFERENCES operation_totals(session_id) ON DELETE CASCADE,
            operation_id TEXT NOT NULL,
            PRIMARY KEY(session_id,operation_id)
        ) WITHOUT ROWID;
        DELETE FROM operation_delta;
        DELETE FROM operation_totals;
        CREATE TRIGGER IF NOT EXISTS operation_append AFTER INSERT ON operations
        WHEN EXISTS(SELECT 1 FROM operation_totals WHERE session_id=NEW.session_id)
        BEGIN
            INSERT INTO operation_delta VALUES(NEW.session_id, NEW.operation_id);
        END;
        CREATE TRIGGER IF NOT EXISTS operation_edit AFTER UPDATE ON operations
        WHEN OLD.session_id IS NOT NEW.session_id OR OLD.operation_id IS NOT NEW.operation_id
             OR NOT EXISTS(SELECT 1 FROM operation_delta
                           WHERE session_id=OLD.session_id AND operation_id=OLD.operation_id)
        BEGIN
            DELETE FROM operation_totals WHERE session_id IN (OLD.session_id, NEW.session_id);
        END;
        CREATE TRIGGER IF NOT EXISTS operation_remove AFTER DELETE ON operations
        BEGIN
            DELETE FROM operation_totals WHERE session_id=OLD.session_id;
        END;
    "
    ))?;
    Ok(())
}
