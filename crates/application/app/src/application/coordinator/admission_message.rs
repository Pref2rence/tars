use super::fingerprint::*;
use super::state::*;
use super::types::*;
use crate::application::saving;
use crate::application::types::*;
use crate::definition::permission_mode_rank;
use crate::events::{
    AgentInteraction, BackgroundTaskKind, BackgroundTaskRegistration, MAX_OPERATION_INPUT_BYTES,
    MAX_PROMPT_BYTES, OperationExecutionMode, OperationStatus, SessionEvent, TaskLifecyclePolicy,
    slice_utf8_page,
};
use crate::policy::PermissionMode;
use crate::store::{AdmitOperationOutcome, AdmitOperationRequest, StoredOperationRow};
use causa::kernel::CancellationToken;
use std::sync::Arc;

impl SessionCoordinator {
    /// Send follow-up instructions to an existing `Reusable` idle agent.
    pub(crate) async fn message_agent_operation(
        self: &Arc<Self>,
        req: MessageAgentRequest,
    ) -> Result<SpawnAgentOutcome, CoordinatorError> {
        self.run_supervised_admission_with_cancel(None, move |coord| async move {
            coord.message_agent_admit_and_launch(req).await
        })
        .await
    }

    /// Send follow-up instructions with cooperative cancellation bound to `cancel` for sync waits.
    pub(crate) async fn message_agent_with_cancel(
        self: &Arc<Self>,
        req: MessageAgentRequest,
        cancel: CancellationToken,
    ) -> Result<SpawnAgentOutcome, CoordinatorError> {
        self.run_supervised_admission_with_cancel(Some(cancel), move |coord| async move {
            coord.message_agent_admit_and_launch(req).await
        })
        .await
    }

    async fn message_agent_admit_and_launch(
        self: &Arc<Self>,
        req: MessageAgentRequest,
    ) -> Result<AdmittedOutcome, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        self.check_open_and_unblocked(&entry)?;

        if req.prompt.len() > MAX_PROMPT_BYTES {
            return Err(CoordinatorError::PromptTooLarge {
                bytes: req.prompt.len(),
                limit: MAX_PROMPT_BYTES,
            });
        }
        let fingerprint = fingerprint_message(&req)?;

        // 1. Dedup check BEFORE capacity / busy / SingleWork / repair checks (AC03).
        self.load_for_admission(
            req.caller_operation_id.as_deref(),
            req.source_block_id.as_deref(),
        )
        .await?;
        if let Some(source_block_id) = &req.source_block_id
            && let Some(receipt) = self.lookup_dedup_receipt(
                req.caller_operation_id.as_deref(),
                source_block_id,
                &fingerprint,
            )?
        {
            let outcome = self.await_replay(receipt, req.execution_mode).await?;
            return Ok(AdmittedOutcome::Immediate(outcome));
        }

        // 2. Validate isolation, depth, concurrency, reusability, idle, repair, and capability coverage.
        if req.caller_agent_id == req.target_agent_id {
            return Err(CoordinatorError::SelfDelegation);
        }

        self.load_idle_for_admission(&req.caller_agent_id).await?;
        self.load_idle_for_admission(&req.target_agent_id).await?;
        let operation_id = uuid::Uuid::now_v7().to_string();
        let counts_as_child = req.target_agent_id != self.entry_agent_id;
        let mut verified_target_gen: Option<u64> = None;
        let (depth, root_turn_id, effective_timeout_secs, created_at_ms) = loop {
            let pending_spilled = {
                let entry_state = entry.lock();
                self.check_open_entry_state(&entry_state)?;
                let mut state = self.state.lock().expect("coord lock");
                if let Some(err) = &state.save_blocked {
                    return Err(ApplicationError::SaveBlocked(err.clone()).into());
                }
                let entry_unit = state.agents.get(&self.entry_agent_id);
                let entry_live_mode = entry_unit
                    .and_then(|u| u.permissions.as_ref().map(|p| p.get().0))
                    .or_else(|| {
                        entry_state
                            .definition
                            .as_ref()
                            .map(|d| d.initial_permission_mode())
                    })
                    .unwrap_or(PermissionMode::Ask);
                let entry_effective_def = entry_unit
                    .and_then(|u| {
                        u.runtime_model_slot
                            .as_ref()
                            .map(|s| s.effective_definition())
                    })
                    .or_else(|| {
                        entry_state.definition.as_ref().map(|def| {
                            def.with_model_override(
                                entry_state
                                    .saved_model_override
                                    .as_ref()
                                    .and_then(|o| o.as_ref()),
                            )
                        })
                    });

                // Ancestor cycle detection.
                if req.target_agent_id == self.entry_agent_id {
                    return Err(CoordinatorError::DelegationCycle);
                }
                if has_ancestor_agent(
                    &state.operations,
                    req.caller_operation_id.as_deref(),
                    &req.target_agent_id,
                ) {
                    return Err(CoordinatorError::DelegationCycle);
                }

                let caller_unit = state
                    .agents
                    .get(&req.caller_agent_id)
                    .ok_or_else(|| CoordinatorError::UnknownAgent(req.caller_agent_id.clone()))?;
                let target_unit = state
                    .agents
                    .get(&req.target_agent_id)
                    .ok_or_else(|| CoordinatorError::UnknownAgent(req.target_agent_id.clone()))?;

                // Depth check (`message_agent` never resets depth).
                let (depth, root_turn_id) = match &req.caller_operation_id {
                    Some(parent_op_id) => {
                        let parent_op = state.operations.get(parent_op_id).ok_or_else(|| {
                            CoordinatorError::UnknownOperation(parent_op_id.clone())
                        })?;
                        if parent_op.target_agent_id != req.caller_agent_id {
                            return Err(CoordinatorError::CrossAgentOperation {
                                expected_agent_id: parent_op.target_agent_id.clone(),
                                actual_agent_id: req.caller_agent_id.clone(),
                            });
                        }
                        (parent_op.depth + 1, parent_op.root_turn_id.clone())
                    }
                    None => {
                        let root_turn_id = if req.caller_agent_id == self.entry_agent_id {
                            state.active_root_turn.clone()
                        } else {
                            None
                        };
                        (caller_unit.depth + 1, root_turn_id)
                    }
                };

                if depth > state.config.max_delegation_depth {
                    return Err(CoordinatorError::DepthExceeded {
                        depth,
                        max_depth: state.config.max_delegation_depth,
                    });
                }

                // Reusability check (`SingleWork` rejects after initial work or while active).
                if target_unit.descriptor.interaction == AgentInteraction::SingleWork {
                    let any_prior_op = state
                        .operations
                        .values()
                        .any(|op| op.target_agent_id == req.target_agent_id);
                    if target_unit.confirmed_work_count > 0
                        || target_unit.active_operation_id.is_some()
                        || any_prior_op
                    {
                        return Err(CoordinatorError::NotReusable(req.target_agent_id.clone()));
                    }
                }

                // Idle check (no implicit queueing).
                if let Some(active_op) = &target_unit.active_operation_id {
                    return Err(CoordinatorError::AgentBusy {
                        agent_id: req.target_agent_id.clone(),
                        active_operation_id: active_op.clone(),
                    });
                }
                if !target_unit.is_idle_for_wakeup() {
                    return Err(CoordinatorError::AgentBusy {
                        agent_id: req.target_agent_id.clone(),
                        active_operation_id: "saving_or_compacting".to_owned(),
                    });
                }

                // Repair check (in-memory scan under lock; spilled artifacts verified outside locks).
                let check = target_unit.prepare_admission_check().map_err(|()| {
                    CoordinatorError::AgentNeedsRepair(req.target_agent_id.clone())
                })?;
                if check.has_immediate_failure() {
                    return Err(CoordinatorError::AgentNeedsRepair(
                        req.target_agent_id.clone(),
                    ));
                }
                if check.has_spilled_checks() && verified_target_gen != Some(target_unit.generation)
                {
                    Some((target_unit.generation, check))
                } else {
                    // Capability compatibility check: caller's capabilities must cover target's.
                    let caller_def = if req.caller_agent_id == self.entry_agent_id {
                        entry_effective_def
                            .unwrap_or_else(|| caller_unit.descriptor.definition.clone())
                    } else {
                        caller_unit.descriptor.definition.clone()
                    };
                    let clamp_to_entry = |mode: PermissionMode| {
                        if permission_mode_rank(mode) <= permission_mode_rank(entry_live_mode) {
                            mode
                        } else {
                            entry_live_mode
                        }
                    };
                    let caller_live_mode = if req.caller_agent_id == self.entry_agent_id {
                        entry_live_mode
                    } else {
                        caller_unit.permissions.as_ref().map_or_else(
                            || clamp_to_entry(caller_def.initial_permission_mode()),
                            |p| p.get().0,
                        )
                    };
                    let target_def = &target_unit.descriptor.definition;
                    let target_live_mode = target_unit.permissions.as_ref().map_or_else(
                        || clamp_to_entry(target_def.initial_permission_mode()),
                        |p| p.get().0,
                    );

                    verify_capability_coverage(
                        &caller_def,
                        caller_live_mode,
                        target_def,
                        target_live_mode,
                        req.timeout_secs,
                        req.max_rounds,
                    )?;

                    let effective_timeout = match (req.timeout_secs, target_def.work_timeout_secs) {
                        (Some(t), Some(tt)) => t.min(tt),
                        (Some(t), None) => t,
                        (None, Some(t)) => t,
                        (None, None) => match caller_def.work_timeout_secs {
                            Some(pt) => state.config.default_operation_timeout_secs.min(pt),
                            None => state.config.default_operation_timeout_secs,
                        },
                    };
                    let effective_timeout = caller_def
                        .work_timeout_secs
                        .map_or(effective_timeout, |pt| effective_timeout.min(pt));

                    // Atomically reserve concurrency & the target agent as the final step before
                    // releasing Coordinator::state so early errors never re-lock `state`.
                    reserve_concurrency_slot_in_state(
                        &mut state,
                        &req.caller_agent_id,
                        &self.entry_agent_id,
                        counts_as_child,
                    )?;
                    let target_unit_mut = state
                        .agents
                        .get_mut(&req.target_agent_id)
                        .expect("checked target agent exists");
                    target_unit_mut.active_operation_id = Some(operation_id.clone());

                    break (
                        depth,
                        root_turn_id,
                        effective_timeout,
                        crate::time::current_time_ms(),
                    );
                }
            };

            if let Some((gen_to_check, check)) = pending_spilled {
                match saving::io_semaphore(&self.entry_io_or_host(), move || check.finish()).await {
                    Ok(()) => {
                        verified_target_gen = Some(gen_to_check);
                    }
                    Err(ApplicationError::Repair(_)) => {
                        return Err(CoordinatorError::AgentNeedsRepair(
                            req.target_agent_id.clone(),
                        ));
                    }
                    Err(other) => return Err(other.into()),
                }
            }
        };

        let mut concurrency_guard =
            ConcurrencyReservationGuard::new(self, &req.caller_agent_id, counts_as_child);
        let mut reservation = TargetAgentReservation {
            coord: self.clone(),
            target_agent_id: req.target_agent_id.clone(),
            operation_id: operation_id.clone(),
            committed: false,
        };

        let input_json = serialize_message_input(&req)?;
        if input_json.len() > MAX_OPERATION_INPUT_BYTES {
            return Err(CoordinatorError::InputTooLarge {
                bytes: input_json.len(),
                limit: MAX_OPERATION_INPUT_BYTES,
            });
        }

        let commit_id = uuid::Uuid::now_v7().to_string();
        let writer = if self.persistent {
            entry.lock().writer.clone()
        } else {
            None
        };

        if let Some(writer) = writer {
            let _writer_guard = self.writer_gate.lock().await;
            self.check_open_and_unblocked(&entry)?;
            if let Some(source_block_id) = &req.source_block_id
                && let Some(receipt) = self.lookup_dedup_receipt(
                    req.caller_operation_id.as_deref(),
                    source_block_id,
                    &fingerprint,
                )?
            {
                drop(_writer_guard);
                let outcome = self.await_replay(receipt, req.execution_mode).await?;
                return Ok(AdmittedOutcome::Immediate(outcome));
            }

            let admit_req = AdmitOperationRequest {
                commit_id,
                operation_id: operation_id.clone(),
                target_agent_id: req.target_agent_id.clone(),
                parent_operation_id: req.caller_operation_id.clone(),
                parent_agent_id: Some(req.caller_agent_id.clone()),
                source_block_id: req.source_block_id.clone(),
                dedup_fingerprint: Some(fingerprint.clone()),
                execution_mode: req.execution_mode,
                on_parent_complete: req.on_parent_complete,
                depth,
                input_json,
                created_at_ms,
                new_agent: None,
            };

            let admit_res = self
                .persist_explicit_admission(&entry, writer, admit_req)
                .await
                .map_err(CoordinatorError::from)?;
            match admit_res {
                AdmitOperationOutcome::DedupConflict { existing } => {
                    return Err(CoordinatorError::DedupConflict {
                        existing_operation_id: existing.operation_id,
                    });
                }
                AdmitOperationOutcome::Replayed(existing) => {
                    drop(_writer_guard);
                    let outcome = self
                        .handle_replayed_row(existing, req.execution_mode)
                        .await?;
                    return Ok(AdmittedOutcome::Immediate(outcome));
                }
                AdmitOperationOutcome::Admitted {
                    session_revision, ..
                } => {
                    entry.lock().reflect_writer_revision(session_revision);
                }
            }
        }

        let cancel_token = CancellationToken::new();
        let op_record = OperationRecord {
            operation_id: operation_id.clone(),
            target_agent_id: req.target_agent_id.clone(),
            parent_operation_id: req.caller_operation_id.clone(),
            parent_agent_id: Some(req.caller_agent_id.clone()),
            root_turn_id,
            dedup_fingerprint: Some(fingerprint),
            execution_mode: req.execution_mode,
            on_parent_complete: req.on_parent_complete,
            depth,
            status: OperationStatus::Creating,
            output: OperationOutput::Resident(None),
            error: None,
            finished_at_ms: None,
            runtime: Some(OperationRuntime::new(cancel_token.clone())),
            suppress_wake: false,
        };
        let receipt = op_record.to_receipt(false);

        {
            let mut state = self.state.lock().expect("coord lock");
            let Some(target_unit) = state.agents.get_mut(&req.target_agent_id) else {
                drop(state);
                return Err(CoordinatorError::UnknownAgent(req.target_agent_id.clone()));
            };
            if target_unit.active_operation_id.as_deref() != Some(operation_id.as_str()) {
                let active_operation_id =
                    target_unit.active_operation_id.clone().unwrap_or_default();
                drop(state);
                return Err(CoordinatorError::AgentBusy {
                    agent_id: req.target_agent_id.clone(),
                    active_operation_id,
                });
            }
            if let Some(source_block_id) = &req.source_block_id {
                state.dedup_index.insert(
                    (req.caller_operation_id.clone(), source_block_id.clone()),
                    operation_id.clone(),
                );
            }
            state.operations.insert(operation_id.clone(), op_record);
            reservation.committed = true;
            concurrency_guard.commit_under_lock(&mut state);
        }

        if req.execution_mode == OperationExecutionMode::Background {
            let _ = self.background_tasks.register(BackgroundTaskRegistration {
                task_id: operation_id.clone(),
                kind: BackgroundTaskKind::AgentOperation,
                owner_agent_id: req.caller_agent_id.clone(),
                parent_operation_id: req.caller_operation_id.clone(),
                policy: TaskLifecyclePolicy::Finite {
                    on_parent_complete: req.on_parent_complete,
                },
                status: OperationStatus::Creating,
                cancel_token,
                created_at_ms,
            });
            self.bus.publish(SessionEvent::BackgroundTaskChanged {
                session_id: self.session_id.clone(),
                task_id: operation_id.clone(),
                kind: BackgroundTaskKind::AgentOperation,
                status: OperationStatus::Creating,
            });
        }

        self.bus.publish(SessionEvent::OperationStateChanged {
            session_id: self.session_id.clone(),
            operation_id: operation_id.clone(),
            target_agent_id: req.target_agent_id,
            parent_operation_id: req.caller_operation_id,
            status: OperationStatus::Creating,
        });

        self.spawn_operation_task(
            operation_id.clone(),
            req.prompt,
            effective_timeout_secs,
            req.max_rounds,
            req.coalesce_key,
            None,
        );

        match req.execution_mode {
            OperationExecutionMode::Background => Ok(AdmittedOutcome::Immediate(
                SpawnAgentOutcome::Background(receipt),
            )),
            OperationExecutionMode::Sync => Ok(AdmittedOutcome::WaitSync(operation_id)),
        }
    }

    pub(crate) async fn read_agent(
        &self,
        operation_id: &str,
        offset_bytes: usize,
        limit_bytes: usize,
    ) -> Result<ReadAgentResult, CoordinatorError> {
        if let Some(entry) = self.entry.upgrade() {
            let lifecycle = entry.lock().lifecycle;
            if lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed.into());
            }
        }

        // Check in-memory first for active/queued operations (including SaveBlocked settled ops).
        let in_mem = {
            let state = self.state.lock().expect("coord lock");
            state.operations.get(operation_id).and_then(|op| {
                let OperationOutput::Resident(text) = &op.output else {
                    return None;
                };
                Some((
                    op.target_agent_id.clone(),
                    op.status,
                    text.clone(),
                    op.error.clone(),
                ))
            })
        };

        if self.persistent
            && let Some(store) = self.host.store.clone()
        {
            let session_id = self.session_id.clone();
            let op_id = operation_id.to_owned();
            let page_res = saving::io_semaphore(&self.entry_io_or_host(), move || {
                store.read_agent_output_page(&session_id, &op_id, offset_bytes, limit_bytes)
            })
            .await
            .map_err(CoordinatorError::from)?;

            if let Some(read_page) = page_res {
                // If SQLite still shows active because an outbox commit is queued behind SaveBlocked,
                // prefer the settled in-memory terminal result if available.
                if read_page.operation.status.is_active()
                    && let Some((ref target_agent_id, status, ref result_text, ref error)) = in_mem
                    && status.is_terminal()
                {
                    let page = slice_utf8_page(
                        result_text.as_deref().unwrap_or(""),
                        offset_bytes,
                        limit_bytes,
                    );
                    return Ok(ReadAgentResult {
                        operation_id: operation_id.to_owned(),
                        target_agent_id: target_agent_id.clone(),
                        status,
                        page,
                        error: error.clone(),
                    });
                }
                let error =
                    parse_error_from_outcome_json(read_page.operation.outcome_json.as_deref())
                        .or_else(|| in_mem.and_then(|(_, _, _, e)| e));
                return Ok(ReadAgentResult {
                    operation_id: read_page.operation.operation_id,
                    target_agent_id: read_page.operation.target_agent_id,
                    status: read_page.operation.status,
                    page: read_page.page,
                    error,
                });
            }
        }

        let Some((target_agent_id, status, result_text, error)) = in_mem else {
            return Err(CoordinatorError::UnknownOperation(operation_id.to_owned()));
        };
        let page = slice_utf8_page(
            result_text.as_deref().unwrap_or(""),
            offset_bytes,
            limit_bytes,
        );
        Ok(ReadAgentResult {
            operation_id: operation_id.to_owned(),
            target_agent_id,
            status,
            page,
            error,
        })
    }

    /// Initiate cooperative cancellation of `operation_id` and its entire descendant subtree,
    /// awaiting true settlement while preserving any already-won terminal status.
    pub(crate) async fn cancel_agent(
        &self,
        operation_id: &str,
    ) -> Result<OperationOutcome, CoordinatorError> {
        let (outcome, _) = self.cancel_operation_inner(operation_id).await?;
        Ok(outcome)
    }

    /// Cooperatively cancel `operation_id` (and any active descendants), returning `Ok(true)` if
    /// `operation_id` was active when cancellation was initiated or `Ok(false)` if it was already
    /// terminal.
    pub(crate) async fn cancel_operation(
        &self,
        operation_id: &str,
    ) -> Result<bool, CoordinatorError> {
        let (_, was_active) = self.cancel_operation_inner(operation_id).await?;
        Ok(was_active)
    }

    async fn cancel_operation_inner(
        &self,
        operation_id: &str,
    ) -> Result<(OperationOutcome, bool), CoordinatorError> {
        self.load_for_cancel(operation_id).await?;
        let (was_active, wait_ids, tokens, suppress_ids) = {
            let mut state = self.state.lock().expect("coord lock");
            let was_active = state
                .operations
                .get(operation_id)
                .ok_or_else(|| CoordinatorError::UnknownOperation(operation_id.to_owned()))?
                .status
                .is_active();
            let subtree = collect_operation_subtree(&state.operations, operation_id);
            let mut tokens = Vec::new();
            let mut wait_ids = Vec::new();
            for id in &subtree {
                if let Some(op) = state.operations.get_mut(id) {
                    op.suppress_wake = true;
                    if let Some(runtime) = &op.runtime {
                        tokens.push(runtime.cancel_token.clone());
                        wait_ids.push(id.clone());
                    }
                }
            }
            suppress_in_memory_events_for_sources(&mut state.agents, &subtree);
            (was_active, wait_ids, tokens, subtree)
        };

        for token in tokens {
            token.cancel();
        }
        if !suppress_ids.is_empty() {
            self.suppress_events_sync_best_effort(&suppress_ids);
            self.wakeup_notify.notify_one();
        }

        for id in wait_ids {
            let _ = self.wait_operation_outcome(&id).await;
        }
        Ok((self.wait_operation_outcome(operation_id).await?, was_active))
    }

    pub(super) fn lookup_dedup_receipt(
        &self,
        parent_operation_id: Option<&str>,
        source_block_id: &str,
        fingerprint: &str,
    ) -> Result<Option<OperationReceipt>, CoordinatorError> {
        let key = (
            parent_operation_id.map(str::to_owned),
            source_block_id.to_owned(),
        );
        let state = self.state.lock().expect("coord lock");
        let Some(operation) = state
            .dedup_index
            .get(&key)
            .and_then(|id| state.operations.get(id))
        else {
            return Ok(None);
        };
        if operation.dedup_fingerprint.as_deref() != Some(fingerprint) {
            return Err(CoordinatorError::DedupConflict {
                existing_operation_id: operation.operation_id.clone(),
            });
        }
        Ok(Some(operation.to_receipt(true)))
    }

    pub(super) async fn await_replay(
        &self,
        receipt: OperationReceipt,
        execution_mode: OperationExecutionMode,
    ) -> Result<SpawnAgentOutcome, CoordinatorError> {
        match execution_mode {
            OperationExecutionMode::Background => Ok(SpawnAgentOutcome::Background(receipt)),
            OperationExecutionMode::Sync => {
                let outcome = self.wait_operation_outcome(&receipt.operation_id).await?;
                Ok(SpawnAgentOutcome::Completed(outcome))
            }
        }
    }

    pub(super) async fn handle_replayed_row(
        &self,
        row: StoredOperationRow,
        execution_mode: OperationExecutionMode,
    ) -> Result<SpawnAgentOutcome, CoordinatorError> {
        self.await_replay(
            OperationReceipt {
                agent_id: row.target_agent_id,
                operation_id: row.operation_id,
                status: row.status,
                replayed: true,
            },
            execution_mode,
        )
        .await
    }

    pub(super) async fn wait_operation_outcome(
        &self,
        operation_id: &str,
    ) -> Result<OperationOutcome, CoordinatorError> {
        let notify = {
            let state = self.state.lock().expect("coord lock");
            let op = state
                .operations
                .get(operation_id)
                .ok_or_else(|| CoordinatorError::UnknownOperation(operation_id.to_owned()))?;
            match &op.output {
                OperationOutput::Stored => None,
                OperationOutput::Resident(text) if op.status.is_terminal() => {
                    return Ok(op.to_outcome(text.clone()));
                }
                OperationOutput::Resident(_) => Some(
                    op.runtime
                        .as_ref()
                        .expect("active operation")
                        .completion_notify
                        .clone(),
                ),
            }
        };
        let Some(notify) = notify else {
            return self.stored_outcome(operation_id).await;
        };
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let state = self.state.lock().expect("coord lock");
                let op = state
                    .operations
                    .get(operation_id)
                    .ok_or_else(|| CoordinatorError::UnknownOperation(operation_id.to_owned()))?;
                if op.status.is_terminal()
                    && let OperationOutput::Resident(text) = &op.output
                {
                    return Ok(op.to_outcome(text.clone()));
                }
            }
            notified.await;
        }
    }

    // Replayed sync calls and cancellation need the full result. Never hold the
    // coordinator lock during SQLite I/O or cache the payload after returning.
    async fn stored_outcome(
        &self,
        operation_id: &str,
    ) -> Result<OperationOutcome, CoordinatorError> {
        let store = self
            .host
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let session = self.session_id.clone();
        let id = operation_id.to_owned();
        let row = saving::io_semaphore(&self.entry_io_or_host(), move || {
            store.read_operation(&session, &id)
        })
        .await?
        .ok_or_else(|| CoordinatorError::UnknownOperation(operation_id.to_owned()))?;
        let state = self.state.lock().expect("coord lock");
        let op = state
            .operations
            .get(operation_id)
            .ok_or_else(|| CoordinatorError::UnknownOperation(operation_id.to_owned()))?;
        if row.status != op.status || row.target_agent_id != op.target_agent_id {
            return Err(Arc::new(crate::store::StoreError::InvalidDatabase(
                "restored operation changed".into(),
            ))
            .into());
        }
        Ok(op.to_outcome(row.result_text))
    }
}
