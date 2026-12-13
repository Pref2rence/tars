//! Transactional multi-agent outbox commit repository on [`Writer`].

use crate::codec::MAX_RECORD_BYTES;
use crate::connection::Writer;
use crate::error::{CommitStage, StoreError};
use crate::media::persist_and_verify_media_in_tx;
use crate::multi_agent_codec::{
    from_i64_u64, mark_events_consumed_in_tx, read_session_header, to_i64, usize_to_i64,
    validate_agent_materials, validate_event_ownership, verify_outbox_matches_db,
};
use crate::record::canonical_uuid;
use crate::schema::ImmediateTx;
use crate::types::{OutboxCommitRequest, OutboxCommitResult};
use rusqlite::{OptionalExtension, params};
use tars_execution::events::OperationStatus;

impl Writer {
    /// Atomically commit agent material updates, terminal operation state/result,
    /// new pending `agent_events`, delivered/dropped event transitions, and
    /// `sessions.revision` increment inside a single `BEGIN IMMEDIATE` transaction.
    pub fn commit_outbox(
        &self,
        req: &OutboxCommitRequest,
    ) -> Result<OutboxCommitResult, StoreError> {
        canonical_uuid(&req.commit_id)?;
        let updated_at_ms_i64 = to_i64(req.updated_at_ms, "updated_at_ms")?;

        if !req.delivered_event_ids.is_empty() && req.agent_update.is_none() {
            return Err(StoreError::InvalidDatabase(
                "delivered_event_ids requires an agent_update target".into(),
            ));
        }

        let mut total_bytes = 0usize;
        let validated_update = if let Some(agent_upd) = &req.agent_update {
            canonical_uuid(&agent_upd.agent_id)?;
            let agent_bytes = agent_upd.context_json.len()
                + agent_upd.history_index_json.len()
                + agent_upd.usage_json.as_deref().map_or(0, str::len);
            if agent_bytes > MAX_RECORD_BYTES {
                return Err(StoreError::RecordTooLarge {
                    limit: MAX_RECORD_BYTES,
                });
            }
            let materials = validate_agent_materials(
                None,
                &agent_upd.context_json,
                &agent_upd.history_index_json,
                agent_upd.usage_json.as_deref(),
            )?;
            total_bytes += agent_bytes;
            let plain_child =
                agent_upd.agent_id != self.session_id() && crate::idle_agents::eligible(&materials);
            Some((materials.context, plain_child))
        } else {
            None
        };
        if let Some(op_upd) = &req.operation_update {
            canonical_uuid(&op_upd.operation_id)?;
            if !op_upd.status.is_terminal() {
                return Err(StoreError::InvalidDatabase(format!(
                    "operation_update requires a terminal status, found {}",
                    op_upd.status
                )));
            }
            let op_bytes = op_upd.outcome_json.as_deref().map_or(0, str::len)
                + op_upd.result_text.as_deref().map_or(0, str::len);
            if op_bytes > MAX_RECORD_BYTES {
                return Err(StoreError::RecordTooLarge {
                    limit: MAX_RECORD_BYTES,
                });
            }
            total_bytes += op_bytes;
        }
        for event in &req.new_events {
            canonical_uuid(&event.target_agent_id)?;
            if event.payload_json.len() > MAX_RECORD_BYTES {
                return Err(StoreError::RecordTooLarge {
                    limit: MAX_RECORD_BYTES,
                });
            }
            total_bytes += event.payload_json.len();
        }
        if total_bytes > MAX_RECORD_BYTES {
            return Err(StoreError::RecordTooLarge {
                limit: MAX_RECORD_BYTES,
            });
        }

        let (mut state, conn) = self.lock_state_and_conn()?;
        if state.pending.is_some() || state.pending_admit.is_some() {
            return Err(StoreError::PendingCommit);
        }

        let (current_rev, current_last_commit_id) = read_session_header(&conn, self.session_id())?;

        if current_last_commit_id == req.commit_id {
            if let Some((pending_req, _)) = &state.pending_outbox
                && pending_req.commit_id == req.commit_id
                && pending_req != req
            {
                return Err(StoreError::CommitIdentityConflict);
            }
            let result = match &state.pending_outbox {
                Some((pending_req, Some(cached)))
                    if pending_req.commit_id == req.commit_id && pending_req == req =>
                {
                    cached.clone()
                }
                _ => verify_outbox_matches_db(&conn, self.session_id(), current_rev, req)?,
            };
            state.baseline = None;
            self.hit(CommitStage::Confirm)?;
            self.hit(CommitStage::Reply)?;
            state.pending_outbox = None;
            return Ok(result);
        }

        if let Some((pending_req, result)) = &state.pending_outbox {
            if pending_req.commit_id == req.commit_id {
                if pending_req != req {
                    return Err(StoreError::CommitIdentityConflict);
                }
                if result.is_some() {
                    return Err(StoreError::ConfirmationUnknown);
                }
            } else {
                return Err(StoreError::PendingCommit);
            }
        }

        if current_rev != req.expected_session_revision {
            return Err(StoreError::Conflict {
                expected: Some(req.expected_session_revision),
                actual: Some(current_rev),
            });
        }

        let tx = ImmediateTx::begin(&conn)?;

        if let Some(upd) = &req.agent_update {
            let actual: Option<i64> = conn
                .query_row(
                    "SELECT material_revision FROM agents WHERE session_id = ?1 AND agent_id = ?2",
                    params![self.session_id(), upd.agent_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(actual_rev_i64) = actual else {
                return Err(StoreError::InvalidDatabase(format!(
                    "missing agent {}",
                    upd.agent_id
                )));
            };
            let actual_rev = from_i64_u64(actual_rev_i64, "material_revision")?;
            if actual_rev != upd.expected_material_revision {
                return Err(StoreError::Conflict {
                    expected: Some(upd.expected_material_revision),
                    actual: Some(actual_rev),
                });
            }
        }

        let operation_is_active = if let Some(upd) = &req.operation_update {
            let current_status_raw: String = conn
                .query_row(
                    "SELECT status FROM operations WHERE session_id = ?1 AND operation_id = ?2",
                    params![self.session_id(), upd.operation_id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| {
                    StoreError::InvalidDatabase(format!("missing operation {}", upd.operation_id))
                })?;
            let current_status = current_status_raw
                .parse::<OperationStatus>()
                .map_err(|err| StoreError::InvalidDatabase(err.to_string()))?;
            Some(current_status.is_active())
        } else {
            None
        };

        let expected_agent_id = req.agent_update.as_ref().map(|upd| upd.agent_id.as_str());
        for &event_id in &req.delivered_event_ids {
            validate_event_ownership(&conn, self.session_id(), event_id, expected_agent_id)?;
        }
        for &event_id in &req.dropped_event_ids {
            validate_event_ownership(&conn, self.session_id(), event_id, expected_agent_id)?;
        }

        if state.pending_outbox.is_none() {
            state.pending_outbox = Some((req.clone(), None));
        }

        self.hit(CommitStage::Serialize)?;
        self.hit(CommitStage::Write)?;

        let next_session_revision = current_rev
            .checked_add(1)
            .ok_or(StoreError::InvalidRevision)?;
        let next_session_rev_i64 = to_i64(next_session_revision, "revision")?;

        let write_result: Result<OutboxCommitResult, StoreError> = (|| {
            let agent_material_revision = if let Some(upd) = &req.agent_update {
                let expected_mat_i64 = to_i64(upd.expected_material_revision, "material_revision")?;
                let next_mat = upd
                    .expected_material_revision
                    .checked_add(1)
                    .ok_or(StoreError::InvalidRevision)?;
                let next_mat_i64 = to_i64(next_mat, "material_revision")?;
                let changed = conn.execute(
                    "UPDATE agents
                     SET material_revision = ?4,
                         context_json = ?5,
                         history_index_json = ?6,
                         usage_json = ?7,
                         updated_at_ms = MAX(updated_at_ms, ?8)
                     WHERE session_id = ?1
                       AND agent_id = ?2
                       AND material_revision = ?3",
                    params![
                        self.session_id(),
                        upd.agent_id,
                        expected_mat_i64,
                        next_mat_i64,
                        upd.context_json,
                        upd.history_index_json,
                        upd.usage_json,
                        updated_at_ms_i64,
                    ],
                )?;
                if changed != 1 {
                    return Err(StoreError::Conflict {
                        expected: Some(upd.expected_material_revision),
                        actual: None,
                    });
                }
                if let Some((ctx, plain_child)) = &validated_update {
                    persist_and_verify_media_in_tx(
                        &conn,
                        self.session_id(),
                        &upd.agent_id,
                        ctx,
                        &upd.media_blobs,
                    )?;
                    if *plain_child {
                        crate::idle_agents::remember_written(
                            &conn,
                            self.session_id(),
                            &upd.agent_id,
                        )?;
                    }
                }
                Some(next_mat)
            } else {
                None
            };

            let operation_updated = match (&req.operation_update, operation_is_active) {
                (Some(upd), Some(true)) => {
                    let result_bytes_i64 = upd
                        .result_text
                        .as_ref()
                        .map(|text| usize_to_i64(text.len(), "result_bytes"))
                        .transpose()?;
                    let finished_at_i64 = to_i64(upd.finished_at_ms, "finished_at_ms")?;
                    conn.execute(
                        "UPDATE operations
                         SET status = ?3,
                             outcome_json = ?4,
                             result_text = ?5,
                             result_bytes = ?6,
                             finished_at_ms = ?7
                         WHERE session_id = ?1 AND operation_id = ?2",
                        params![
                            self.session_id(),
                            upd.operation_id,
                            upd.status.as_str(),
                            upd.outcome_json,
                            upd.result_text,
                            result_bytes_i64,
                            finished_at_i64,
                        ],
                    )?;
                    true
                }
                _ => false,
            };

            let mut inserted_event_ids = Vec::with_capacity(req.new_events.len());
            for event in &req.new_events {
                let event_created_i64 = to_i64(event.created_at_ms, "event.created_at_ms")?;
                conn.execute(
                    "INSERT INTO agent_events (
                        session_id, target_agent_id, priority, source_kind, source_id,
                        coalesce_key, wake_policy, payload_json, state, claimed_op_id,
                        created_at_ms, delivered_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', NULL, ?9, NULL)",
                    params![
                        self.session_id(),
                        event.target_agent_id,
                        event.priority.as_str(),
                        event.source_kind.as_str(),
                        event.source_id,
                        event.coalesce_key,
                        event.wake_policy.as_str(),
                        event.payload_json,
                        event_created_i64,
                    ],
                )?;
                inserted_event_ids.push(conn.last_insert_rowid());
            }

            mark_events_consumed_in_tx(
                &conn,
                self.session_id(),
                &req.delivered_event_ids,
                &req.dropped_event_ids,
                updated_at_ms_i64,
            )?;

            conn.execute(
                "UPDATE sessions
                 SET revision = ?2,
                     last_commit_id = ?3,
                     updated_at_ms = MAX(updated_at_ms, ?4)
                 WHERE session_id = ?1",
                params![
                    self.session_id(),
                    next_session_rev_i64,
                    req.commit_id,
                    updated_at_ms_i64,
                ],
            )?;

            Ok(OutboxCommitResult {
                session_revision: next_session_revision,
                agent_material_revision,
                operation_updated,
                inserted_event_ids,
            })
        })();

        let result = match write_result {
            Ok(res) => res,
            Err(err) => {
                state.pending_outbox = None;
                return Err(err);
            }
        };

        self.hit(CommitStage::Sync)?;
        self.hit(CommitStage::Replace)?;
        tx.commit()?;

        state.baseline = None;
        state.pending_outbox = Some((req.clone(), Some(result.clone())));
        self.record_write_bytes(total_bytes);
        self.hit(CommitStage::Confirm)?;
        self.hit(CommitStage::Reply)?;
        state.pending_outbox = None;

        Ok(result)
    }
}
