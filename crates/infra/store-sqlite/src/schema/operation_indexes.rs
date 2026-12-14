//! Additive, rebuildable indexes and per-session summaries for v9 databases.
use crate::error::StoreError;
use rusqlite::Connection;

// A necessary condition only. Escaped discriminators must reach the application
// parser. Never store or infer permission decisions in the totals cache.
pub(crate) const SPAWN_CANDIDATE: &str =
    r"(instr(input_json,'spawn_agent')>0 OR instr(input_json,'\u')>0)";

// REPLACE can silently delete several rows, even across sessions. Look up
// each unique key before SQLite removes the rows. NULL source keys never
// collide. The rowid probe also covers explicit rowid writes.
const CONFLICTS: &str = "
    SELECT session_id, rowid AS victim FROM operations WHERE operation_id=NEW.operation_id
    UNION ALL SELECT session_id, rowid FROM operations WHERE rowid=NEW.rowid
    UNION ALL SELECT session_id, rowid FROM operations WHERE session_id=NEW.session_id
        AND parent_operation_id=NEW.parent_operation_id AND source_block_id=NEW.source_block_id";

fn installed(conn: &Connection) -> Result<bool, StoreError> {
    let objects: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE
             (type='table' AND name IN ('operation_totals','operation_delta') AND tbl_name=name)
          OR (type='index' AND tbl_name='operations'
              AND name IN ('idx_operations_active_session','idx_operations_spawn_candidates'))
          OR (type='trigger' AND tbl_name='operations'
              AND name IN ('operation_replace','operation_append','operation_update_replace',
                           'operation_edit','operation_remove'))",
        [],
        |r| r.get(0),
    )?;
    Ok(objects == 9) // two tables, two indexes, five triggers
}

pub(crate) fn install(conn: &Connection) -> Result<(), StoreError> {
    // Under BEGIN IMMEDIATE, discard snapshots from incomplete installations
    // and from v9 databases that predate the two replacement guards.
    if installed(conn)? {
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
        CREATE TRIGGER IF NOT EXISTS operation_replace BEFORE INSERT ON operations
        WHEN EXISTS({CONFLICTS})
        BEGIN
            DELETE FROM operation_totals WHERE session_id IN (
                SELECT session_id FROM ({CONFLICTS})
            );
        END;
        CREATE TRIGGER IF NOT EXISTS operation_append AFTER INSERT ON operations
        WHEN EXISTS(SELECT 1 FROM operation_totals WHERE session_id=NEW.session_id)
        BEGIN
            INSERT INTO operation_delta VALUES(NEW.session_id, NEW.operation_id);
        END;
        CREATE TRIGGER IF NOT EXISTS operation_update_replace BEFORE UPDATE ON operations
        WHEN OLD.operation_id IS NOT NEW.operation_id OR OLD.rowid IS NOT NEW.rowid
             OR OLD.session_id IS NOT NEW.session_id
             OR OLD.parent_operation_id IS NOT NEW.parent_operation_id
             OR OLD.source_block_id IS NOT NEW.source_block_id
        BEGIN
            DELETE FROM operation_totals WHERE session_id IN (
                SELECT session_id FROM ({CONFLICTS}) WHERE victim<>OLD.rowid
            );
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
    // IF NOT EXISTS can leave a same-named trigger on a different table.
    if !installed(conn)? {
        return Err(StoreError::InvalidDatabase(
            "invalid operation cache schema".into(),
        ));
    }
    Ok(())
}
