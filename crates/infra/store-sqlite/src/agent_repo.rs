//! Multi-agent operation admission, reopen reconciliation, wakeup control, and read-only queries.

use crate::codec::MAX_RECORD_BYTES;
use crate::connection::{PendingAdmission, SessionStore, Writer};
use crate::error::{CommitStage, StoreError};
use crate::multi_agent_codec::{
    SELECT_AGENT_COLS, SELECT_OPERATION_COLS, SELECT_OPERATION_REOPEN_COLS, decode_agent_row,
    decode_inbox_event_row, decode_operation_row, find_dedup_operation, read_agent_with_conn,
    read_operation_with_conn, read_session_header, to_i64, validate_agent_materials,
    verify_admit_matches_db,
};
use crate::record::canonical_uuid;
use crate::schema::{self, ImmediateTx};
use crate::types::{
    AdmitOperationOutcome, AdmitOperationRequest, ReadAgentPage, ReopenReconcileSummary,
    StoredAgentRow, StoredOperationRow,
};
use rusqlite::{OptionalExtension, params};
use tars_execution::events::{
    EventSourceKind, InboxEvent, MAX_OPERATION_INPUT_BYTES, OperationStatus, slice_utf8_page,
};
use tars_kernel::time::current_time_ms;

impl Writer {
    /// Atomically admit a new operation (and optionally insert a new child agent)
    /// inside a single `BEGIN IMMEDIATE` transaction, checking source-block deduplication first.
    pub fn admit_operation(
        &self,
        req: &AdmitOperationRequest,
    ) -> Result<AdmitOperationOutcome, StoreError> {
        canonical_uuid(&req.commit_id)?;
        canonical_uuid(&req.operation_id)?;
        canonical_uuid(&req.target_agent_id)?;
        if let Some(parent_op_id) = &req.parent_operation_id {
            canonical_uuid(parent_op_id)?;
        }
        if let Some(parent_agent_id) = &req.parent_agent_id {
            canonical_uuid(parent_agent_id)?;
        }
        if req.input_json.len() > MAX_OPERATION_INPUT_BYTES {
            return Err(StoreError::RecordTooLarge {
                limit: MAX_OPERATION_INPUT_BYTES,
            });
        }

        let new_agent_bytes = if let Some(agent) = &req.new_agent {
            canonical_uuid(&agent.agent_id)?;
            if agent.agent_id != req.target_agent_id {
                return Err(StoreError::IdentityMismatch {
                    expected: req.target_agent_id.clone(),
                    actual: agent.agent_id.clone(),
                });
            }
            let total = agent.definition_json.len()
                + agent.context_json.len()
                + agent.history_index_json.len()
                + agent.usage_json.as_deref().map_or(0, str::len);
            if total > MAX_RECORD_BYTES {
                return Err(StoreError::RecordTooLarge {
                    limit: MAX_RECORD_BYTES,
                });
            }
            let _ = validate_agent_materials(
                Some(&agent.definition_json),
                &agent.context_json,
                &agent.history_index_json,
                agent.usage_json.as_deref(),
            )?;
            total
        } else {
            0
        };

        let created_at_ms_i64 = to_i64(req.created_at_ms, "created_at_ms")?;
        let depth_i64 = i64::from(req.depth);

        let (mut state, conn) = self.lock_state_and_conn()?;
        if state.pending.is_some() || state.pending_outbox.is_some() {
            return Err(StoreError::PendingCommit);
        }

        let (current_rev, current_last_commit_id) = read_session_header(&conn, self.session_id())?;

        if current_last_commit_id == req.commit_id {
            if let Some(pending) = &state.pending_admit
                && pending.request != *req
            {
                return Err(StoreError::CommitIdentityConflict);
            }
            let outcome = match &state.pending_admit {
                Some(PendingAdmission {
                    result: Some(cached),
                    ..
                }) => cached.clone(),
                _ => {
                    let existing_op = verify_admit_matches_db(&conn, self.session_id(), req)?;
                    AdmitOperationOutcome::Admitted {
                        operation: existing_op,
                        session_revision: current_rev,
                    }
                }
            };
            state.baseline = None;
            self.hit(CommitStage::Confirm)?;
            self.hit(CommitStage::Reply)?;
            state.pending_admit = None;
            return Ok(outcome);
        }

        if let Some(pending) = &state.pending_admit {
            if pending.request.commit_id != req.commit_id {
                return Err(StoreError::PendingCommit);
            }
            if pending.request != *req {
                return Err(StoreError::CommitIdentityConflict);
            }
            if pending.base_revision != current_rev || pending.result.is_some() {
                return Err(StoreError::ConfirmationUnknown);
            }
        }

        let tx = ImmediateTx::begin(&conn)?;

        if let Some(source_block_id) = &req.source_block_id
            && let Some(existing) = find_dedup_operation(
                &conn,
                self.session_id(),
                req.parent_operation_id.as_deref(),
                source_block_id,
            )?
        {
            tx.rollback()?;
            if existing.dedup_fingerprint == req.dedup_fingerprint {
                return Ok(AdmitOperationOutcome::Replayed(existing));
            }
            return Ok(AdmitOperationOutcome::DedupConflict { existing });
        }

        if let Some(parent_op_id) = &req.parent_operation_id {
            let parent_op_target: Option<String> = conn
                .query_row(
                    "SELECT target_agent_id FROM operations WHERE session_id = ?1 AND operation_id = ?2",
                    params![self.session_id(), parent_op_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(parent_op_target) = parent_op_target else {
                return Err(StoreError::InvalidDatabase(format!(
                    "parent operation {parent_op_id} not found in session {}",
                    self.session_id()
                )));
            };
            if let Some(parent_agent_id) = &req.parent_agent_id
                && parent_op_target != *parent_agent_id
            {
                return Err(StoreError::InvalidDatabase(format!(
                    "parent_agent_id {parent_agent_id} does not match parent operation target {parent_op_target}"
                )));
            }
        }

        if let Some(parent_agent_id) = &req.parent_agent_id {
            let parent_exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM agents WHERE session_id = ?1 AND agent_id = ?2",
                    params![self.session_id(), parent_agent_id],
                    |row| row.get(0),
                )
                .optional()?;
            if parent_exists.is_none() {
                return Err(StoreError::InvalidDatabase(format!(
                    "parent agent {parent_agent_id} not found in session {}",
                    self.session_id()
                )));
            }
        }

        let next_rev = current_rev
            .checked_add(1)
            .ok_or(StoreError::InvalidRevision)?;
        let next_rev_i64 = to_i64(next_rev, "revision")?;

        if state.pending_admit.is_none() {
            state.pending_admit = Some(PendingAdmission {
                request: req.clone(),
                base_revision: current_rev,
                result: None,
            });
        }

        self.hit(CommitStage::Serialize)?;
        self.hit(CommitStage::Write)?;

        let write_result: Result<StoredOperationRow, StoreError> = (|| {
            if let Some(agent) = &req.new_agent {
                let agent_created_i64 = to_i64(agent.created_at_ms, "agent.created_at_ms")?;
                let agent_updated_i64 = to_i64(agent.updated_at_ms, "agent.updated_at_ms")?;
                conn.execute(
                    "INSERT INTO agents (
                        session_id, agent_id, name, preset_name, interaction,
                        definition_json, material_revision, context_json, history_index_json,
                        usage_json, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        self.session_id(),
                        agent.agent_id,
                        agent.name,
                        agent.preset_name,
                        agent.interaction.as_str(),
                        agent.definition_json,
                        agent.context_json,
                        agent.history_index_json,
                        agent.usage_json,
                        agent_created_i64,
                        agent_updated_i64,
                    ],
                )?;
            }

            conn.execute(
                "INSERT INTO operations (
                    operation_id, session_id, target_agent_id, parent_operation_id, parent_agent_id,
                    source_block_id, dedup_fingerprint, execution_mode, on_parent_complete,
                    depth, status, input_json, outcome_json, result_text, result_bytes,
                    created_at_ms, finished_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'creating', ?11, NULL, NULL, NULL, ?12, NULL)",
                params![
                    req.operation_id,
                    self.session_id(),
                    req.target_agent_id,
                    req.parent_operation_id,
                    req.parent_agent_id,
                    req.source_block_id,
                    req.dedup_fingerprint,
                    req.execution_mode.as_str(),
                    req.on_parent_complete.as_str(),
                    depth_i64,
                    req.input_json,
                    created_at_ms_i64,
                ],
            )?;

            conn.execute(
                "UPDATE sessions
                 SET revision = ?2,
                     last_commit_id = ?3,
                     updated_at_ms = MAX(updated_at_ms, ?4)
                 WHERE session_id = ?1",
                params![
                    self.session_id(),
                    next_rev_i64,
                    req.commit_id,
                    created_at_ms_i64
                ],
            )?;

            read_operation_with_conn(&conn, self.session_id(), &req.operation_id)?.ok_or_else(
                || StoreError::InvalidDatabase("inserted operation missing before commit".into()),
            )
        })();

        let operation = match write_result {
            Ok(op) => op,
            Err(err) => {
                state.pending_admit = None;
                return Err(err);
            }
        };

        self.hit(CommitStage::Sync)?;
        self.hit(CommitStage::Replace)?;
        tx.commit()?;

        let outcome = AdmitOperationOutcome::Admitted {
            operation,
            session_revision: next_rev,
        };
        state.baseline = None;
        state
            .pending_admit
            .as_mut()
            .expect("staged admission")
            .result = Some(outcome.clone());
        self.record_write_bytes(req.input_json.len() + new_agent_bytes);
        self.hit(CommitStage::Confirm)?;
        self.hit(CommitStage::Reply)?;
        state.pending_admit = None;

        Ok(outcome)
    }

    /// Confirm the exact admission in SQLite without performing it again.
    /// If its original caller has already received an error, settle a recovered
    /// operation as interrupted before releasing the writer's admission barrier.
    pub fn confirm_admission(
        &self,
        req: &AdmitOperationRequest,
        abandoned_at_ms: Option<u64>,
    ) -> Result<Option<AdmitOperationOutcome>, StoreError> {
        let (mut state, conn) = self.lock_state_and_conn()?;
        if state.pending.is_some() || state.pending_outbox.is_some() {
            return Err(StoreError::PendingCommit);
        }
        if let Some(pending) = &state.pending_admit
            && pending.request != *req
        {
            return Err(StoreError::PendingCommit);
        }
        self.hit(CommitStage::Confirm)?;
        let (session_revision, commit_id) = read_session_header(&conn, self.session_id())?;
        if commit_id != req.commit_id {
            if let Some(pending) = &state.pending_admit
                && (pending.base_revision != session_revision || pending.result.is_some())
            {
                return Err(StoreError::ConfirmationUnknown);
            }
            if read_operation_with_conn(&conn, self.session_id(), &req.operation_id)?.is_some() {
                return Err(StoreError::ConfirmationUnknown);
            }
            state.pending_admit = None;
            return Ok(None);
        }

        let mut operation = verify_admit_matches_db(&conn, self.session_id(), req)?;
        if let Some(finished_at_ms) = abandoned_at_ms {
            match operation.status {
                OperationStatus::Interrupted => {}
                OperationStatus::Creating => {
                    let tx = ImmediateTx::begin(&conn)?;
                    conn.execute(
                        "UPDATE operations SET status = 'interrupted', finished_at_ms = ?3
                 WHERE session_id = ?1 AND operation_id = ?2 AND status = 'creating'",
                        params![
                            self.session_id(),
                            req.operation_id,
                            to_i64(finished_at_ms, "finished_at_ms")?
                        ],
                    )?;
                    tx.commit()?;
                    operation.status = OperationStatus::Interrupted;
                    operation.finished_at_ms = Some(finished_at_ms);
                }
                _ => return Err(StoreError::ConfirmationUnknown),
            }
        } else if operation.status != OperationStatus::Creating {
            return Err(StoreError::ConfirmationUnknown);
        }
        state.pending_admit = None;
        state.baseline = None;
        Ok(Some(AdmitOperationOutcome::Admitted {
            operation,
            session_revision,
        }))
    }

    /// Transition an admitted operation from `creating` to `running`.
    ///
    /// Returns `Ok(true)` if transitioned, or `Ok(false)` if the operation does not
    /// exist in `creating` state (for example, already cancelled before startup).
    pub fn transition_operation_running(
        &self,
        operation_id: &str,
        updated_at_ms: u64,
    ) -> Result<bool, StoreError> {
        canonical_uuid(operation_id)?;
        let _ = updated_at_ms;
        let (_state, conn) = self.lock_state_and_conn()?;
        let tx = ImmediateTx::begin(&conn)?;
        let changed = conn.execute(
            "UPDATE operations
             SET status = 'running'
             WHERE session_id = ?1 AND operation_id = ?2 AND status = 'creating'",
            params![self.session_id(), operation_id],
        )?;
        tx.commit()?;
        Ok(changed == 1)
    }

    /// Reset any crashed `claimed` events back to `pending`, downgrade `wake_if_idle`
    /// pending events to `deliver_on_next_turn`, and mark stale `creating`/`running`
    /// operations as `interrupted` inside one `BEGIN IMMEDIATE` transaction.
    pub fn reconcile_on_reopen(&self, now_ms: u64) -> Result<ReopenReconcileSummary, StoreError> {
        let now_ms_i64 = to_i64(now_ms, "now_ms")?;
        let (_state, conn) = self.lock_state_and_conn()?;
        let tx = ImmediateTx::begin(&conn)?;

        let reset_claimed_events = conn.execute(
            "UPDATE agent_events
             SET state = 'pending',
                 claimed_op_id = NULL
             WHERE session_id = ?1 AND state = 'claimed'",
            params![self.session_id()],
        )?;
        let downgraded_wakeups = conn.execute(
            "UPDATE agent_events
             SET wake_policy = 'deliver_on_next_turn'
             WHERE session_id = ?1
               AND state = 'pending'
               AND wake_policy = 'wake_if_idle'",
            params![self.session_id()],
        )?;
        // An empty session must not install indexes over unrelated sessions.
        let has_operations: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operations WHERE session_id=?1)",
            [self.session_id()],
            |row| row.get(0),
        )?;
        let interrupted_operations = if has_operations {
            schema::operation_indexes::install(&conn)?;
            conn.execute(
                "UPDATE operations INDEXED BY idx_operations_active_session
             SET status = 'interrupted',
                 finished_at_ms = COALESCE(finished_at_ms, ?2)
             WHERE session_id = ?1
               AND status IN ('creating', 'running')",
                params![self.session_id(), now_ms_i64],
            )?
        } else {
            0
        };
        tx.commit()?;
        Ok(ReopenReconcileSummary {
            has_operations,
            reset_claimed_events,
            downgraded_wakeups,
            interrupted_operations,
        })
    }

    /// Reset any crashed `claimed` events back to `pending` and downgrade `wake_if_idle`
    /// pending events to `deliver_on_next_turn` so reopening a session never auto-wakes.
    pub fn downgrade_pending_wakeups_on_reopen(&self) -> Result<usize, StoreError> {
        Ok(self
            .reconcile_on_reopen(current_time_ms())?
            .downgraded_wakeups)
    }

    /// Downgrade `wake_if_idle` pending events for `target_agent_id` to `deliver_on_next_turn`
    /// (for example, when `max_auto_wakeups` is reached), returning the affected `event_id`s.
    pub fn downgrade_agent_wakeups(&self, target_agent_id: &str) -> Result<Vec<i64>, StoreError> {
        canonical_uuid(target_agent_id)?;
        let (_state, conn) = self.lock_state_and_conn()?;
        let tx = ImmediateTx::begin(&conn)?;
        let mut stmt = conn.prepare(
            "SELECT event_id
             FROM agent_events
             WHERE session_id = ?1
               AND target_agent_id = ?2
               AND state = 'pending'
               AND wake_policy = 'wake_if_idle'
             ORDER BY event_id ASC",
        )?;
        let ids: Vec<i64> = stmt
            .query_map(params![self.session_id(), target_agent_id], |row| {
                row.get(0)
            })?
            .collect::<Result<Vec<i64>, _>>()?;
        drop(stmt);
        if !ids.is_empty() {
            conn.execute(
                "UPDATE agent_events
                 SET wake_policy = 'deliver_on_next_turn'
                 WHERE session_id = ?1
                   AND target_agent_id = ?2
                   AND state = 'pending'
                   AND wake_policy = 'wake_if_idle'",
                params![self.session_id(), target_agent_id],
            )?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Downgrade pending/claimed events emitted by `(source_kind, source_id)` to `suppress_wake`.
    pub fn suppress_pending_wakeups_for_source(
        &self,
        source_kind: EventSourceKind,
        source_id: &str,
    ) -> Result<usize, StoreError> {
        let (_state, conn) = self.lock_state_and_conn()?;
        let tx = ImmediateTx::begin(&conn)?;
        let changed = conn.execute(
            "UPDATE agent_events
             SET wake_policy = 'suppress_wake'
             WHERE session_id = ?1
               AND source_kind = ?2
               AND source_id = ?3
               AND state IN ('pending', 'claimed')
               AND wake_policy != 'suppress_wake'",
            params![self.session_id(), source_kind.as_str(), source_id],
        )?;
        tx.commit()?;
        Ok(changed)
    }

    /// Downgrade pending/claimed events targeting `target_agent_id` to `suppress_wake`.
    pub fn suppress_pending_wakeups_for_target(
        &self,
        target_agent_id: &str,
    ) -> Result<usize, StoreError> {
        canonical_uuid(target_agent_id)?;
        let (_state, conn) = self.lock_state_and_conn()?;
        let tx = ImmediateTx::begin(&conn)?;
        let changed = conn.execute(
            "UPDATE agent_events
             SET wake_policy = 'suppress_wake'
             WHERE session_id = ?1
               AND target_agent_id = ?2
               AND state IN ('pending', 'claimed')
               AND wake_policy != 'suppress_wake'",
            params![self.session_id(), target_agent_id],
        )?;
        tx.commit()?;
        Ok(changed)
    }
}

impl SessionStore {
    /// List all agent rows belonging to `session_id` via a lock-free WAL snapshot.
    pub fn list_agents(&self, session_id: &str) -> Result<Vec<StoredAgentRow>, StoreError> {
        self.list_agents_filtered(session_id, false)
    }

    /// List all non-entry child agent rows belonging to `session_id` via a lock-free WAL snapshot.
    pub fn list_child_agents(&self, session_id: &str) -> Result<Vec<StoredAgentRow>, StoreError> {
        self.list_agents_filtered(session_id, true)
    }

    fn list_agents_filtered(
        &self,
        session_id: &str,
        exclude_entry: bool,
    ) -> Result<Vec<StoredAgentRow>, StoreError> {
        canonical_uuid(session_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(Vec::new());
        };
        let filter = if exclude_entry {
            "session_id = ?1 AND agent_id != ?1"
        } else {
            "session_id = ?1"
        };
        let sql = format!(
            "SELECT {SELECT_AGENT_COLS}
             FROM agents
             WHERE {filter}
             ORDER BY created_at_ms ASC, agent_id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![session_id])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(decode_agent_row(row)?);
        }
        Ok(out)
    }

    /// Read one agent row via a lock-free WAL snapshot.
    pub fn read_agent_row(
        &self,
        session_id: &str,
        agent_id: &str,
    ) -> Result<Option<StoredAgentRow>, StoreError> {
        canonical_uuid(session_id)?;
        canonical_uuid(agent_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(None);
        };
        read_agent_with_conn(&conn, session_id, agent_id)
    }

    /// Read one operation row via a lock-free WAL snapshot.
    pub fn read_operation(
        &self,
        session_id: &str,
        operation_id: &str,
    ) -> Result<Option<StoredOperationRow>, StoreError> {
        canonical_uuid(session_id)?;
        canonical_uuid(operation_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(None);
        };
        read_operation_with_conn(&conn, session_id, operation_id)
    }

    /// Read the given operation and its ancestors, without terminal output.
    /// UNION on IDs bounds recursion even if the graph contains a cycle.
    pub fn read_operation_lineage(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<Vec<StoredOperationRow>, StoreError> {
        self.read_operation_relatives(session_id, id, false)
    }

    /// Cancel needs descendants for wake suppression, plus the caller chain
    /// so that every cached node still has its ancestors for cycle checks.
    pub fn read_operation_branch(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<Vec<StoredOperationRow>, StoreError> {
        self.read_operation_relatives(session_id, id, true)
    }

    fn read_operation_relatives(
        &self,
        session_id: &str,
        id: &str,
        descendants: bool,
    ) -> Result<Vec<StoredOperationRow>, StoreError> {
        canonical_uuid(session_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(Vec::new());
        };
        let mut stmt = conn.prepare(&format!(
            "WITH RECURSIVE
             ancestors(id, parent) AS (
                 SELECT operation_id, parent_operation_id FROM operations WHERE session_id=?1 AND operation_id=?2
                 UNION
                 SELECT o.operation_id, o.parent_operation_id FROM ancestors a
                 CROSS JOIN operations o ON o.operation_id=a.parent WHERE o.session_id=?1
             ),
             descendants(id) AS (
                 SELECT operation_id FROM operations WHERE ?3 AND session_id=?1 AND operation_id=?2
                 UNION
                 SELECT o.operation_id FROM descendants d
                 CROSS JOIN operations o INDEXED BY idx_operations_parent
                 ON o.parent_operation_id=d.id WHERE o.session_id=?1
             )
             SELECT {SELECT_OPERATION_REOPEN_COLS} FROM operations
             WHERE operation_id IN (SELECT id FROM ancestors UNION SELECT id FROM descendants)"
        ))?;
        let mut rows = stmt.query(params![session_id, id, descendants])?;
        let mut records = Vec::new();
        while let Some(row) = rows.next()? {
            records.push(decode_operation_row(row)?);
        }
        Ok(records)
    }

    /// Read the operation admitted for the exact `parent` and `source` pair.
    ///
    /// Legacy stores keep several roots for one source block because NULL
    /// parents stay distinct, so `parent: None` still yields the newest root:
    /// `created_at_ms` wins and `operation_id` breaks timestamp ties.
    pub fn read_operation_by_source(
        &self,
        session_id: &str,
        parent: Option<&str>,
        source: &str,
    ) -> Result<Option<StoredOperationRow>, StoreError> {
        canonical_uuid(session_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT {SELECT_OPERATION_REOPEN_COLS} FROM operations
             WHERE session_id = ?1 AND parent_operation_id IS ?2 AND source_block_id = ?3
             ORDER BY created_at_ms DESC, operation_id DESC LIMIT 1"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![session_id, parent, source])?;
        rows.next()?.map(decode_operation_row).transpose()
    }

    /// List all operations belonging to `session_id` via a lock-free WAL snapshot.
    pub fn list_operations(&self, session_id: &str) -> Result<Vec<StoredOperationRow>, StoreError> {
        let mut rows = Vec::new();
        self.visit_operations(
            session_id,
            SELECT_OPERATION_COLS,
            "created_at_ms ASC, operation_id ASC",
            |row| rows.push(row),
        )?;
        Ok(rows)
    }

    /// Pass each row in reopen order to the visitor.
    /// Stream newest first per target (descending operation ID breaks ties).
    /// Apply the same validation as
    /// [`Self::list_operations`], omitting terminal result text. Discard
    /// accumulated state on error. Fetch finished output with
    /// [`Self::read_operation`] and ancestry with [`Self::read_operation_lineage`].
    pub fn visit_operations_for_reopen(
        &self,
        session_id: &str,
        visit: impl FnMut(StoredOperationRow),
    ) -> Result<(), StoreError> {
        self.visit_operations(
            session_id,
            SELECT_OPERATION_REOPEN_COLS,
            "target_agent_id DESC, created_at_ms DESC, operation_id DESC",
            visit,
        )
    }

    fn visit_operations(
        &self,
        session_id: &str,
        columns: &str,
        order: &str,
        mut visit: impl FnMut(StoredOperationRow),
    ) -> Result<(), StoreError> {
        canonical_uuid(session_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(());
        };
        let sql =
            format!("SELECT {columns} FROM operations WHERE session_id = ?1 ORDER BY {order}");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![session_id])?;
        while let Some(row) = rows.next()? {
            visit(decode_operation_row(row)?);
        }
        Ok(())
    }

    /// Read one operation's metadata and a UTF-8 safe output slice via a lock-free WAL snapshot.
    pub fn read_agent_output_page(
        &self,
        session_id: &str,
        operation_id: &str,
        offset_bytes: usize,
        limit_bytes: usize,
    ) -> Result<Option<ReadAgentPage>, StoreError> {
        let Some(operation) = self.read_operation(session_id, operation_id)? else {
            return Ok(None);
        };
        let text = operation.result_text.as_deref().unwrap_or("");
        let page = slice_utf8_page(text, offset_bytes, limit_bytes);
        Ok(Some(ReadAgentPage { operation, page }))
    }

    /// List pending `agent_events` targeting `target_agent_id` via a lock-free WAL snapshot.
    pub fn list_pending_inbox_events(
        &self,
        session_id: &str,
        target_agent_id: &str,
    ) -> Result<Vec<InboxEvent>, StoreError> {
        canonical_uuid(session_id)?;
        canonical_uuid(target_agent_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(Vec::new());
        };
        let mut stmt = conn.prepare(
            "SELECT
                event_id, session_id, target_agent_id, priority, source_kind,
                source_id, coalesce_key, wake_policy, payload_json, state,
                claimed_op_id, created_at_ms, delivered_at_ms
             FROM agent_events
             WHERE session_id = ?1
               AND target_agent_id = ?2
               AND state = 'pending'
             ORDER BY event_id ASC",
        )?;
        let mut rows = stmt.query(params![session_id, target_agent_id])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(decode_inbox_event_row(row)?);
        }
        Ok(out)
    }

    /// List all pending `agent_events` in `session_id` grouped by `target_agent_id`
    /// via a single lock-free WAL snapshot query. Each group is ordered by
    /// `event_id` ascending; agents without pending events are omitted.
    pub fn pending_inbox_by_agent(
        &self,
        session_id: &str,
    ) -> Result<std::collections::HashMap<String, Vec<InboxEvent>>, StoreError> {
        canonical_uuid(session_id)?;
        let mut by_agent = std::collections::HashMap::new();
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(by_agent);
        };
        let mut stmt = conn.prepare(
            "SELECT
                event_id, session_id, target_agent_id, priority, source_kind,
                source_id, coalesce_key, wake_policy, payload_json, state,
                claimed_op_id, created_at_ms, delivered_at_ms
             FROM agent_events
             WHERE session_id = ?1
               AND state = 'pending'
             ORDER BY target_agent_id ASC, event_id ASC",
        )?;
        let mut rows = stmt.query(params![session_id])?;
        while let Some(row) = rows.next()? {
            let event = decode_inbox_event_row(row)?;
            by_agent
                .entry(event.target_agent_id.clone())
                .or_default()
                .push(event);
        }
        Ok(by_agent)
    }
}
