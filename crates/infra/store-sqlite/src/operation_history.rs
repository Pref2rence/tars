//! Derived v9 data. Older writers also fire the triggers. Only append-only
//! deltas can extend a snapshot; edits to a folded row force revalidation.
use crate::connection::Writer;
use crate::error::StoreError;
use crate::multi_agent_codec::{SELECT_OPERATION_REOPEN_COLS, decode_operation_row};
use crate::schema::{ImmediateTx, operation_indexes::SPAWN_CANDIDATE};
use crate::sha256_hex;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;

type Totals = BTreeMap<String, (usize, u32)>;

fn cached(conn: &Connection, id: &str) -> Result<Option<Totals>, StoreError> {
    let row: Option<(Vec<u8>, Vec<u8>)> = conn
        .query_row(
            "SELECT CAST(totals AS BLOB), CAST(digest AS BLOB) FROM operation_totals WHERE session_id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(json, digest)| {
        if sha256_hex(&json).as_bytes() != digest {
            return None;
        }
        serde_json::from_slice(&json).ok()
    }))
}

fn refresh(conn: &Connection, id: &str) -> Result<Totals, StoreError> {
    let snapshot = cached(conn, id)?;
    let incremental = snapshot.is_some();
    let mut totals = snapshot.unwrap_or_default();
    let source = if incremental {
        // Drive point lookups from the delta, never the session/target index.
        "operation_delta CROSS JOIN operations USING(operation_id,session_id)
         WHERE operation_delta.session_id=?1"
    } else {
        "operations WHERE session_id=?1"
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT {SELECT_OPERATION_REOPEN_COLS} FROM {source}"
    ))?;
    let mut rows = stmt.query([id])?;
    let mut changed = false;
    while let Some(row) = rows.next()? {
        let op = decode_operation_row(row)?;
        let (count, depth) = totals.entry(op.target_agent_id).or_default();
        *count += 1;
        *depth = (*depth).max(op.depth);
        changed = true;
    }
    if !incremental || changed {
        let json = serde_json::to_string(&totals)?;
        conn.execute("DELETE FROM operation_delta WHERE session_id=?1", [id])?;
        conn.execute(
            "INSERT INTO operation_totals(session_id,totals,digest) VALUES(?1,?2,?3)
            ON CONFLICT(session_id) DO UPDATE SET totals=excluded.totals,digest=excluded.digest",
            params![id, json, sha256_hex(json.as_bytes())],
        )?;
    }
    Ok(totals)
}

impl Writer {
    /// For a nonempty session after reconciliation, validate new operations and resolve
    /// the newest valid spawn for each target in the same SQLite snapshot.
    pub fn operation_history<T>(
        &self,
        parse: impl Fn(&str, Option<&str>) -> Option<T>,
        mut visit: impl FnMut(String, usize, u32, Option<T>),
    ) -> Result<(), StoreError> {
        let (_state, conn) = self.lock_state_and_conn()?;
        let tx = ImmediateTx::begin(&conn)?;
        let totals = refresh(&conn, self.session_id())?;
        let mut stmt = conn.prepare(&format!(
            "SELECT input_json,parent_agent_id FROM operations INDEXED BY idx_operations_spawn_candidates
             WHERE session_id=?1 AND target_agent_id=?2 AND {SPAWN_CANDIDATE}
             ORDER BY created_at_ms DESC,operation_id DESC"
        ))?;
        for (agent, (count, depth)) in totals {
            let mut rows = stmt.query(params![self.session_id(), agent])?;
            let mut spawn = None;
            while let Some(row) = rows.next()? {
                let input: String = row.get(0)?;
                let parent: Option<String> = row.get(1)?;
                spawn = parse(&input, parent.as_deref());
                if spawn.is_some() {
                    break;
                }
            }
            visit(agent, count, depth, spawn);
        }
        tx.commit()
    }

    #[cfg(test)]
    pub(crate) fn operation_totals(&self) -> Result<Vec<(String, usize, u32)>, StoreError> {
        let mut rows = Vec::new();
        self.operation_history(
            |_, _| None::<()>,
            |id, count, depth, _| rows.push((id, count, depth)),
        )?;
        Ok(rows)
    }
}
