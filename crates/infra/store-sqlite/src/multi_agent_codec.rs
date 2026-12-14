//! Row decoding, integer conversions, and idempotent replay verification for multi-agent SQLite state.

use crate::error::StoreError;
use crate::record::WireSessionUsage;
use crate::types::{
    AdmitOperationRequest, OutboxCommitRequest, OutboxCommitResult, StoredAgentRow,
    StoredOperationRow,
};
use causa::kernel::Context;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::sync::Arc;
use tars_context::material::{decode_stored, validate_managed_references};
use tars_execution::events::{
    AgentInteraction, EventDeliveryState, EventPriority, EventSourceKind, InboxEvent,
    OnParentComplete, OperationStatus, WakePolicy,
};
use tars_kernel::definition::SessionDefinition;
use tars_kernel::history::{HistoryRecordEntry, validate_history_index};

pub(crate) const SELECT_AGENT_COLS: &str = "
    session_id, agent_id, name, preset_name, interaction,
    definition_json, material_revision, context_json, history_index_json,
    usage_json, created_at_ms, updated_at_ms
";

pub(crate) const SELECT_OPERATION_COLS: &str = "
    operation_id, session_id, target_agent_id, parent_operation_id, parent_agent_id,
    source_block_id, dedup_fingerprint, execution_mode, on_parent_complete,
    depth, status, input_json, outcome_json, result_text, result_bytes,
    created_at_ms, finished_at_ms
";

/// Same column order as [`SELECT_OPERATION_COLS`], but terminal operations project
/// `NULL AS result_text` so reopen reconciliation never loads finished payloads.
/// Active statuses keep their `result_text`; every other column is untouched.
pub(crate) const SELECT_OPERATION_REOPEN_COLS: &str = "
    operation_id, session_id, target_agent_id, parent_operation_id, parent_agent_id,
    source_block_id, dedup_fingerprint, execution_mode, on_parent_complete,
    depth, status, input_json, outcome_json,
    CASE WHEN status IN ('completed', 'cancelled', 'failed', 'deadline', 'faulted', 'interrupted')
         THEN NULL ELSE result_text END AS result_text,
    result_bytes, created_at_ms, finished_at_ms
";

pub(crate) fn to_i64(value: u64, field: &str) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::InvalidDatabase(format!("{field} overflows i64")))
}

pub(crate) fn usize_to_i64(value: usize, field: &str) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::InvalidDatabase(format!("{field} overflows i64")))
}

pub(crate) fn from_i64_u64(value: i64, field: &str) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| StoreError::InvalidDatabase(format!("negative {field}")))
}

pub(crate) fn from_i64_u32(value: i64, field: &str) -> Result<u32, StoreError> {
    u32::try_from(value).map_err(|_| StoreError::InvalidDatabase(format!("invalid {field}")))
}

pub(crate) fn from_i64_usize(value: i64, field: &str) -> Result<usize, StoreError> {
    usize::try_from(value).map_err(|_| StoreError::InvalidDatabase(format!("negative {field}")))
}

pub(crate) struct ValidatedMaterials {
    pub(crate) context: Context,
    pub(crate) has_history: bool,
}

pub(crate) fn validate_agent_materials(
    definition_json: Option<&str>,
    context_json: &str,
    history_index_json: &str,
    usage_json: Option<&str>,
) -> Result<ValidatedMaterials, StoreError> {
    if let Some(def_json) = definition_json {
        let definition: SessionDefinition = serde_json::from_str(def_json)?;
        definition
            .validate()
            .map_err(|err| StoreError::Definition(Arc::new(err)))?;
    }
    let context: Context = decode_stored(context_json.as_bytes())?;
    let history: Vec<HistoryRecordEntry> = serde_json::from_str(history_index_json)?;
    validate_history_index(&history).map_err(StoreError::InvalidHistory)?;
    validate_managed_references(&context, &history)
        .map_err(|err| StoreError::References(Arc::new(err)))?;
    if let Some(usage_raw) = usage_json {
        let usage: WireSessionUsage = serde_json::from_str(usage_raw)?;
        usage.validate()?;
    }
    Ok(ValidatedMaterials {
        context,
        has_history: !history.is_empty(),
    })
}

pub(crate) fn decode_agent_row<C: rusqlite::types::FromSql>(
    row: &Row<'_>,
) -> Result<StoredAgentRow<C>, StoreError> {
    let interaction_raw: String = row.get(4)?;
    let interaction = interaction_raw
        .parse::<AgentInteraction>()
        .map_err(|err| StoreError::InvalidDatabase(err.to_string()))?;
    let material_revision = from_i64_u64(row.get(6)?, "material_revision")?;
    let created_at_ms = from_i64_u64(row.get(10)?, "created_at_ms")?;
    let updated_at_ms = from_i64_u64(row.get(11)?, "updated_at_ms")?;

    Ok(StoredAgentRow {
        session_id: row.get(0)?,
        agent_id: row.get(1)?,
        name: row.get(2)?,
        preset_name: row.get(3)?,
        interaction,
        definition_json: row.get(5)?,
        material_revision,
        context_json: row.get(7)?,
        history_index_json: row.get(8)?,
        deferred_media: Vec::new(),
        usage_json: row.get(9)?,
        created_at_ms,
        updated_at_ms,
    })
}

pub(crate) fn decode_operation_row(row: &Row<'_>) -> Result<StoredOperationRow, StoreError> {
    let execution_mode_raw: String = row.get(7)?;
    if !matches!(execution_mode_raw.as_str(), "background" | "sync") {
        return Err(StoreError::InvalidDatabase(format!(
            "unknown operation execution mode: '{execution_mode_raw}' (expected 'sync' or 'background')"
        )));
    }
    let on_parent_complete_raw: String = row.get(8)?;
    let on_parent_complete = on_parent_complete_raw
        .parse::<OnParentComplete>()
        .map_err(|err| StoreError::InvalidDatabase(err.to_string()))?;
    let depth = from_i64_u32(row.get(9)?, "depth")?;
    let status_raw: String = row.get(10)?;
    let status = status_raw
        .parse::<OperationStatus>()
        .map_err(|err| StoreError::InvalidDatabase(err.to_string()))?;
    let result_bytes = row
        .get::<_, Option<i64>>(14)?
        .map(|val| from_i64_usize(val, "result_bytes"))
        .transpose()?;
    let created_at_ms = from_i64_u64(row.get(15)?, "created_at_ms")?;
    let finished_at_ms = row
        .get::<_, Option<i64>>(16)?
        .map(|val| from_i64_u64(val, "finished_at_ms"))
        .transpose()?;

    Ok(StoredOperationRow {
        operation_id: row.get(0)?,
        session_id: row.get(1)?,
        target_agent_id: row.get(2)?,
        parent_operation_id: row.get(3)?,
        parent_agent_id: row.get(4)?,
        source_block_id: row.get(5)?,
        dedup_fingerprint: row.get(6)?,
        on_parent_complete,
        depth,
        status,
        input_json: row.get(11)?,
        outcome_json: row.get(12)?,
        result_text: row.get(13)?,
        result_bytes,
        created_at_ms,
        finished_at_ms,
    })
}

pub(crate) fn decode_inbox_event_row(row: &Row<'_>) -> Result<InboxEvent, StoreError> {
    let priority_raw: String = row.get(3)?;
    let priority = priority_raw
        .parse::<EventPriority>()
        .map_err(|err| StoreError::InvalidDatabase(err.to_string()))?;
    let source_kind_raw: String = row.get(4)?;
    let source_kind = source_kind_raw
        .parse::<EventSourceKind>()
        .map_err(|err| StoreError::InvalidDatabase(err.to_string()))?;
    let wake_policy_raw: String = row.get(7)?;
    let wake_policy = wake_policy_raw
        .parse::<WakePolicy>()
        .map_err(|err| StoreError::InvalidDatabase(err.to_string()))?;
    let state_raw: String = row.get(9)?;
    let state = state_raw
        .parse::<EventDeliveryState>()
        .map_err(|err| StoreError::InvalidDatabase(err.to_string()))?;
    let created_at_ms = from_i64_u64(row.get(11)?, "created_at_ms")?;
    let delivered_at_ms = row
        .get::<_, Option<i64>>(12)?
        .map(|val| from_i64_u64(val, "delivered_at_ms"))
        .transpose()?;

    Ok(InboxEvent {
        event_id: row.get(0)?,
        session_id: row.get(1)?,
        target_agent_id: row.get(2)?,
        priority,
        source_kind,
        source_id: row.get(5)?,
        coalesce_key: row.get(6)?,
        wake_policy,
        payload_json: row.get(8)?,
        state,
        claimed_op_id: row.get(10)?,
        created_at_ms,
        delivered_at_ms,
    })
}

pub(crate) fn read_agent_with_conn(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
) -> Result<Option<StoredAgentRow>, StoreError> {
    let sql =
        format!("SELECT {SELECT_AGENT_COLS} FROM agents WHERE session_id = ?1 AND agent_id = ?2");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![session_id, agent_id])?;
    match rows.next()? {
        Some(row) => Ok(Some(decode_agent_row(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn read_operation_with_conn(
    conn: &Connection,
    session_id: &str,
    operation_id: &str,
) -> Result<Option<StoredOperationRow>, StoreError> {
    let sql = format!(
        "SELECT {SELECT_OPERATION_COLS} FROM operations WHERE session_id = ?1 AND operation_id = ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![session_id, operation_id])?;
    match rows.next()? {
        Some(row) => Ok(Some(decode_operation_row(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn find_dedup_operation(
    conn: &Connection,
    session_id: &str,
    parent_operation_id: Option<&str>,
    source_block_id: &str,
) -> Result<Option<StoredOperationRow>, StoreError> {
    let sql = format!(
        "SELECT {SELECT_OPERATION_COLS}
         FROM operations
         WHERE session_id = ?1
           AND parent_operation_id IS ?2
           AND source_block_id = ?3
         LIMIT 1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![session_id, parent_operation_id, source_block_id])?;
    match rows.next()? {
        Some(row) => Ok(Some(decode_operation_row(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn read_session_header(
    conn: &Connection,
    session_id: &str,
) -> Result<(u64, String), StoreError> {
    let (rev_i64, last_commit_id): (i64, String) = conn
        .query_row(
            "SELECT revision, last_commit_id FROM sessions WHERE session_id = ?1",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::InvalidDatabase(format!("missing session {session_id}")))?;
    Ok((from_i64_u64(rev_i64, "revision")?, last_commit_id))
}

pub(crate) fn verify_admit_matches_db(
    conn: &Connection,
    session_id: &str,
    req: &AdmitOperationRequest,
) -> Result<StoredOperationRow, StoreError> {
    let Some(existing_op) = read_operation_with_conn(conn, session_id, &req.operation_id)? else {
        return Err(StoreError::CommitIdentityConflict);
    };
    let existing_mode: Option<String> = conn
        .query_row(
            "SELECT CAST(execution_mode AS TEXT) FROM operations WHERE session_id = ?1 AND operation_id = ?2",
            params![session_id, &req.operation_id],
            |row| row.get(0),
        )
        .optional()?;
    let op_matches = existing_mode.as_deref() == Some("background")
        && existing_op.target_agent_id == req.target_agent_id
        && existing_op.parent_operation_id == req.parent_operation_id
        && existing_op.parent_agent_id == req.parent_agent_id
        && existing_op.source_block_id == req.source_block_id
        && existing_op.dedup_fingerprint == req.dedup_fingerprint
        && existing_op.on_parent_complete == req.on_parent_complete
        && existing_op.depth == req.depth
        && existing_op.input_json == req.input_json
        && existing_op.created_at_ms == req.created_at_ms;
    if !op_matches {
        return Err(StoreError::CommitIdentityConflict);
    }

    if let Some(agent) = &req.new_agent {
        let Some(existing_agent) = read_agent_with_conn(conn, session_id, &agent.agent_id)? else {
            return Err(StoreError::CommitIdentityConflict);
        };
        let agent_matches = existing_agent.name == agent.name
            && existing_agent.preset_name == agent.preset_name
            && existing_agent.interaction == agent.interaction
            && existing_agent.definition_json == agent.definition_json
            && existing_agent.context_json == agent.context_json
            && existing_agent.history_index_json == agent.history_index_json
            && existing_agent.usage_json == agent.usage_json
            && existing_agent.created_at_ms == agent.created_at_ms;
        if !agent_matches {
            return Err(StoreError::CommitIdentityConflict);
        }
    }

    Ok(existing_op)
}

pub(crate) fn verify_outbox_matches_db(
    conn: &Connection,
    session_id: &str,
    session_revision: u64,
    req: &OutboxCommitRequest,
) -> Result<OutboxCommitResult, StoreError> {
    let expected_next_rev = req
        .expected_session_revision
        .checked_add(1)
        .ok_or(StoreError::InvalidRevision)?;
    if session_revision != expected_next_rev {
        return Err(StoreError::CommitIdentityConflict);
    }

    let agent_material_revision = if let Some(upd) = &req.agent_update {
        let Some(agent_row) = read_agent_with_conn(conn, session_id, &upd.agent_id)? else {
            return Err(StoreError::CommitIdentityConflict);
        };
        let expected_mat = upd
            .expected_material_revision
            .checked_add(1)
            .ok_or(StoreError::InvalidRevision)?;
        if agent_row.material_revision != expected_mat
            || agent_row.context_json != upd.context_json
            || agent_row.history_index_json != upd.history_index_json
            || agent_row.usage_json != upd.usage_json
        {
            return Err(StoreError::CommitIdentityConflict);
        }
        Some(expected_mat)
    } else {
        None
    };

    let operation_updated = if let Some(upd) = &req.operation_update {
        let Some(op_row) = read_operation_with_conn(conn, session_id, &upd.operation_id)? else {
            return Err(StoreError::CommitIdentityConflict);
        };
        if op_row.status.is_active() {
            return Err(StoreError::CommitIdentityConflict);
        }
        if op_row.status == upd.status
            && op_row.outcome_json == upd.outcome_json
            && op_row.result_text == upd.result_text
            && op_row.finished_at_ms == Some(upd.finished_at_ms)
        {
            true
        } else if op_row.finished_at_ms.is_some_and(|ts| {
            ts < upd.finished_at_ms || (ts == upd.finished_at_ms && op_row.status != upd.status)
        }) {
            false
        } else {
            return Err(StoreError::CommitIdentityConflict);
        }
    } else {
        false
    };

    for &event_id in &req.delivered_event_ids {
        let row_info: Option<(String, String)> = conn
            .query_row(
                "SELECT target_agent_id, state FROM agent_events WHERE session_id = ?1 AND event_id = ?2",
                params![session_id, event_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((target, state_str)) = row_info else {
            return Err(StoreError::CommitIdentityConflict);
        };
        if let Some(upd) = &req.agent_update
            && target != upd.agent_id
        {
            return Err(StoreError::CommitIdentityConflict);
        }
        if state_str != EventDeliveryState::Delivered.as_str() {
            return Err(StoreError::CommitIdentityConflict);
        }
    }

    for &event_id in &req.dropped_event_ids {
        let row_info: Option<(String, String)> = conn
            .query_row(
                "SELECT target_agent_id, state FROM agent_events WHERE session_id = ?1 AND event_id = ?2",
                params![session_id, event_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((target, state_str)) = row_info else {
            return Err(StoreError::CommitIdentityConflict);
        };
        if let Some(upd) = &req.agent_update
            && target != upd.agent_id
        {
            return Err(StoreError::CommitIdentityConflict);
        }
        if state_str != EventDeliveryState::Dropped.as_str() {
            return Err(StoreError::CommitIdentityConflict);
        }
    }

    let mut inserted_event_ids = Vec::with_capacity(req.new_events.len());
    if !req.new_events.is_empty() {
        let limit_i64 = usize_to_i64(req.new_events.len(), "new_events.len")?;
        let mut stmt = conn.prepare(
            "SELECT
                event_id, session_id, target_agent_id, priority, source_kind,
                source_id, coalesce_key, wake_policy, payload_json, state,
                claimed_op_id, created_at_ms, delivered_at_ms
             FROM agent_events
             WHERE session_id = ?1
             ORDER BY event_id DESC
             LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![session_id, limit_i64])?;
        let mut fetched = Vec::with_capacity(req.new_events.len());
        while let Some(row) = rows.next()? {
            fetched.push(decode_inbox_event_row(row)?);
        }
        if fetched.len() != req.new_events.len() {
            return Err(StoreError::CommitIdentityConflict);
        }
        fetched.reverse();
        for (stored, expected) in fetched.iter().zip(req.new_events.iter()) {
            if stored.target_agent_id != expected.target_agent_id
                || stored.priority != expected.priority
                || stored.source_kind != expected.source_kind
                || stored.source_id != expected.source_id
                || stored.coalesce_key != expected.coalesce_key
                || stored.wake_policy != expected.wake_policy
                || stored.payload_json != expected.payload_json
                || stored.created_at_ms != expected.created_at_ms
            {
                return Err(StoreError::CommitIdentityConflict);
            }
            inserted_event_ids.push(stored.event_id);
        }
    }

    Ok(OutboxCommitResult {
        session_revision,
        agent_material_revision,
        operation_updated,
        inserted_event_ids,
    })
}

pub(crate) fn validate_event_ownership(
    conn: &Connection,
    session_id: &str,
    event_id: i64,
    expected_agent_id: Option<&str>,
) -> Result<(), StoreError> {
    let target: Option<String> = conn
        .query_row(
            "SELECT target_agent_id FROM agent_events WHERE session_id = ?1 AND event_id = ?2",
            params![session_id, event_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(target_agent_id) = target else {
        return Err(StoreError::InvalidDatabase(format!(
            "event {event_id} not found in session {session_id}"
        )));
    };
    if let Some(expected) = expected_agent_id
        && target_agent_id != expected
    {
        return Err(StoreError::InvalidDatabase(format!(
            "event {event_id} belongs to agent {target_agent_id}, not {expected}"
        )));
    }
    Ok(())
}

pub(crate) fn mark_events_consumed_in_tx(
    conn: &Connection,
    session_id: &str,
    delivered_event_ids: &[i64],
    dropped_event_ids: &[i64],
    updated_at_ms_i64: i64,
) -> Result<(), StoreError> {
    for &event_id in delivered_event_ids {
        conn.execute(
            "UPDATE agent_events
             SET state = 'delivered',
                 delivered_at_ms = ?3
             WHERE session_id = ?1
               AND event_id = ?2
               AND state IN ('pending', 'claimed')",
            params![session_id, event_id, updated_at_ms_i64],
        )?;
    }

    for &event_id in dropped_event_ids {
        conn.execute(
            "UPDATE agent_events
             SET state = 'dropped'
             WHERE session_id = ?1
               AND event_id = ?2
               AND state IN ('pending', 'claimed')",
            params![session_id, event_id],
        )?;
    }
    Ok(())
}
