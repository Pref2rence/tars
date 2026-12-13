use super::fingerprint::*;
use super::state::*;
use super::types::*;
use crate::application::agent::{AgentDescriptor, AgentUnit};
use crate::application::types::*;
use crate::definition::{
    SessionDefinition, check_permission_mode_narrowing, narrow_child_definition,
    permission_mode_rank,
};
use crate::events::{
    BackgroundTaskKind, BackgroundTaskRegistration, MAX_OPERATION_INPUT_BYTES, MAX_PROMPT_BYTES,
    OperationExecutionMode, OperationStatus, SessionEvent, TaskLifecyclePolicy,
};
use crate::policy::PermissionMode;
use crate::store::{AdmitOperationOutcome, AdmitOperationRequest, NewAgentRow, StoreError};
use crate::usage::SessionUsage;
use causa::kernel::CancellationToken;
use std::sync::Arc;

impl SessionCoordinator {
    #[cfg(test)]
    pub(crate) fn pending_spawn_reservations_for_test(&self, caller_agent_id: &str) -> usize {
        self.state
            .lock()
            .expect("coord lock")
            .pending_caller_ops
            .get(caller_agent_id)
            .copied()
            .unwrap_or(0)
    }

    /// Spawn a new child agent and admit its initial operation.
    pub(crate) async fn spawn_agent_operation(
        self: &Arc<Self>,
        req: SpawnAgentRequest,
    ) -> Result<SpawnAgentOutcome, CoordinatorError> {
        self.run_supervised_admission_with_cancel(None, move |coord| async move {
            coord.spawn_agent_admit_and_launch(req).await
        })
        .await
    }

    /// Spawn a new child agent with cooperative cancellation bound to `cancel` for sync waits.
    pub(crate) async fn spawn_agent_with_cancel(
        self: &Arc<Self>,
        req: SpawnAgentRequest,
        cancel: CancellationToken,
    ) -> Result<SpawnAgentOutcome, CoordinatorError> {
        self.run_supervised_admission_with_cancel(Some(cancel), move |coord| async move {
            coord.spawn_agent_admit_and_launch(req).await
        })
        .await
    }

    /// Look up the caller agent's frozen definition and current live permission mode.
    pub(crate) fn caller_definition_and_mode(
        &self,
        caller_agent_id: &str,
    ) -> Result<(SessionDefinition, PermissionMode), CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        self.load_idle(caller_agent_id)?;
        let entry_state = entry.lock();
        let state = self.state.lock().expect("coord lock");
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
        let caller_unit = state
            .agents
            .get(caller_agent_id)
            .ok_or_else(|| CoordinatorError::UnknownAgent(caller_agent_id.to_owned()))?;
        let caller_def = if caller_agent_id == self.entry_agent_id {
            entry_unit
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
                })
                .unwrap_or_else(|| caller_unit.descriptor.definition.clone())
        } else {
            caller_unit.descriptor.definition.clone()
        };
        let caller_live_mode = if caller_agent_id == self.entry_agent_id {
            entry_live_mode
        } else {
            caller_unit.permissions.as_ref().map_or_else(
                || {
                    let init = caller_def.initial_permission_mode();
                    if permission_mode_rank(init) <= permission_mode_rank(entry_live_mode) {
                        init
                    } else {
                        entry_live_mode
                    }
                },
                |p| p.get().0,
            )
        };
        Ok((caller_def, caller_live_mode))
    }

    pub(super) async fn run_supervised_admission_with_cancel<F, Fut>(
        self: &Arc<Self>,
        cancel: Option<CancellationToken>,
        op: F,
    ) -> Result<SpawnAgentOutcome, CoordinatorError>
    where
        F: FnOnce(Arc<Self>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<AdmittedOutcome, CoordinatorError>>
            + Send
            + 'static,
    {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        {
            let mut state = self.state.lock().expect("coord lock");
            state.admissions_in_flight += 1;
        }
        let coord = self.clone();
        tokio::spawn(async move {
            let _guard = AdmissionInFlightGuard(coord.clone());
            let res = op(coord).await;
            let _ = tx.send(res);
        });
        let admitted = match cancel.as_ref() {
            Some(token) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => {
                        let coord = self.clone();
                        tokio::spawn(async move {
                            if let Ok(Ok(AdmittedOutcome::WaitSync(op_id))) = rx.await {
                                let _ = coord.cancel_agent(&op_id).await;
                            }
                        });
                        return Err(CoordinatorError::Cancelled);
                    }
                    res = &mut rx => res.map_err(|_| CoordinatorError::Application(ApplicationError::Closing))??,
                }
            }
            None => rx
                .await
                .map_err(|_| CoordinatorError::Application(ApplicationError::Closing))??,
        };
        match admitted {
            AdmittedOutcome::Immediate(outcome) => Ok(outcome),
            AdmittedOutcome::WaitSync(operation_id) => match cancel {
                Some(token) => {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => {
                            let _ = self.cancel_agent(&operation_id).await;
                            Err(CoordinatorError::Cancelled)
                        }
                        res = self.wait_operation_outcome(&operation_id) => {
                            Ok(SpawnAgentOutcome::Completed(res?))
                        }
                    }
                }
                None => {
                    let outcome = self.wait_operation_outcome(&operation_id).await?;
                    Ok(SpawnAgentOutcome::Completed(outcome))
                }
            },
        }
    }

    async fn spawn_agent_admit_and_launch(
        self: &Arc<Self>,
        req: SpawnAgentRequest,
    ) -> Result<AdmittedOutcome, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        self.check_open_and_unblocked(&entry)?;

        // 1. Check prompt and input size bounds before touching storage.
        if req.prompt.len() > MAX_PROMPT_BYTES {
            return Err(CoordinatorError::PromptTooLarge {
                bytes: req.prompt.len(),
                limit: MAX_PROMPT_BYTES,
            });
        }
        let fingerprint = fingerprint_spawn(&req)?;

        // 2. Dedup check BEFORE capacity / busy / repair checks (AC03).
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

        self.load_idle_for_admission(&req.caller_agent_id).await?;
        // 3. Validate caller, depth, concurrency, and narrowing (`child <= parent`).
        let (
            caller_def,
            caller_live_mode,
            depth,
            root_turn_id,
            child_def,
            child_mcp_scope,
            effective_timeout_secs,
            created_at_ms,
        ) = {
            let entry_state = entry.lock();
            let mut state = self.state.lock().expect("coord lock");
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
            let caller_unit = state
                .agents
                .get(&req.caller_agent_id)
                .ok_or_else(|| CoordinatorError::UnknownAgent(req.caller_agent_id.clone()))?;

            let (depth, root_turn_id) = match &req.caller_operation_id {
                Some(parent_op_id) => {
                    let parent_op = state
                        .operations
                        .get(parent_op_id)
                        .ok_or_else(|| CoordinatorError::UnknownOperation(parent_op_id.clone()))?;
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

            let caller_includes_workspace = caller_unit.mcp_scope.includes_workspace();
            let caller_def = if req.caller_agent_id == self.entry_agent_id {
                entry_effective_def.unwrap_or_else(|| caller_unit.descriptor.definition.clone())
            } else {
                caller_unit.descriptor.definition.clone()
            };
            let caller_live_mode = if req.caller_agent_id == self.entry_agent_id {
                entry_live_mode
            } else {
                caller_unit.permissions.as_ref().map_or_else(
                    || {
                        let init = caller_def.initial_permission_mode();
                        if permission_mode_rank(init) <= permission_mode_rank(entry_live_mode) {
                            init
                        } else {
                            entry_live_mode
                        }
                    },
                    |p| p.get().0,
                )
            };

            let mut effective_narrowing = req.narrowing.clone();
            if let Some(max_rounds) = req.max_rounds {
                if let Some(narrowed_rounds) = effective_narrowing.max_model_rounds {
                    if max_rounds > narrowed_rounds {
                        return Err(CoordinatorError::CapabilityMismatch(
                            "requested max_rounds exceeds narrowing.max_model_rounds".into(),
                        ));
                    }
                } else {
                    effective_narrowing.max_model_rounds = Some(max_rounds);
                }
            }
            if let (Some(req_t), Some(narrow_t)) =
                (req.timeout_secs, effective_narrowing.work_timeout_secs)
                && req_t > narrow_t
            {
                return Err(CoordinatorError::CapabilityMismatch(
                    "requested timeout_secs exceeds narrowing.work_timeout_secs".into(),
                ));
            }
            let effective_timeout = match (req.timeout_secs, effective_narrowing.work_timeout_secs)
            {
                (Some(t), Some(nt)) => Some(t.min(nt)),
                (Some(t), None) => Some(t),
                (None, Some(t)) => Some(t),
                (None, None) => Some(match caller_def.work_timeout_secs {
                    Some(parent_t) => state.config.default_operation_timeout_secs.min(parent_t),
                    None => state.config.default_operation_timeout_secs,
                }),
            };
            if effective_narrowing.work_timeout_secs.is_none() {
                effective_narrowing.work_timeout_secs = effective_timeout;
            }

            let child_def = narrow_child_definition(&caller_def, &effective_narrowing)?;
            check_permission_mode_narrowing(caller_live_mode, child_def.initial_permission_mode())?;
            let child_mcp_scope = crate::mcp::McpServerScope::new(
                child_def.mcp_servers.iter().map(|s| s.id.clone()),
                caller_includes_workspace && effective_narrowing.mcp_server_ids.is_none(),
            );

            // Reserve concurrency slot only as the final fallible step under `state`
            // and wrap it in a guard AFTER `state` unlocks so early returns never re-lock `state`.
            reserve_concurrency_slot_in_state(
                &mut state,
                &req.caller_agent_id,
                &self.entry_agent_id,
                true,
            )?;

            (
                caller_def,
                caller_live_mode,
                depth,
                root_turn_id,
                child_def,
                child_mcp_scope,
                effective_timeout.unwrap_or(state.config.default_operation_timeout_secs),
                crate::time::current_time_ms(),
            )
        };
        let mut concurrency_guard =
            ConcurrencyReservationGuard::new(self, &req.caller_agent_id, true);
        let _ = (caller_def, caller_live_mode);

        let initial_context = build_initial_child_context(req.role_prompt.as_deref());
        let input_json = serialize_spawn_input(&req)?;
        if input_json.len() > MAX_OPERATION_INPUT_BYTES {
            return Err(CoordinatorError::InputTooLarge {
                bytes: input_json.len(),
                limit: MAX_OPERATION_INPUT_BYTES,
            });
        }

        let agent_id = uuid::Uuid::now_v7().to_string();
        let operation_id = uuid::Uuid::now_v7().to_string();
        let commit_id = uuid::Uuid::now_v7().to_string();
        let definition_json = serde_json::to_string(&child_def)
            .map_err(|err| CoordinatorError::Store(Arc::new(StoreError::from(err))))?;
        let context_json = serde_json::to_string(&initial_context)
            .map_err(|err| CoordinatorError::Store(Arc::new(StoreError::from(err))))?;

        let descriptor = AgentDescriptor {
            agent_id: agent_id.clone(),
            name: req.name.clone(),
            preset_name: req.preset_name.clone(),
            interaction: req.interaction,
            definition: child_def,
            role_prompt: req.role_prompt.clone(),
            created_at_ms,
        };

        let store_root = self
            .persistent
            .then(|| self.host.store.as_ref().map(|s| s.root().to_path_buf()))
            .flatten();

        // 4. Persist admission (`status = 'creating'`) under `writer_gate` if persistent.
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
                target_agent_id: agent_id.clone(),
                parent_operation_id: req.caller_operation_id.clone(),
                parent_agent_id: Some(req.caller_agent_id.clone()),
                source_block_id: req.source_block_id.clone(),
                dedup_fingerprint: Some(fingerprint.clone()),
                execution_mode: req.execution_mode,
                on_parent_complete: req.on_parent_complete,
                depth,
                input_json,
                created_at_ms,
                new_agent: Some(NewAgentRow {
                    agent_id: agent_id.clone(),
                    name: req.name.clone(),
                    preset_name: req.preset_name.clone(),
                    interaction: req.interaction,
                    definition_json,
                    context_json,
                    history_index_json: "[]".to_owned(),
                    usage_json: None,
                    created_at_ms,
                    updated_at_ms: created_at_ms,
                }),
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

        // 5. Register in memory, BackgroundTaskRegistry, and publish Plane 2 events.
        let mut unit = AgentUnit::new(
            &self.session_id,
            descriptor,
            depth,
            0,
            initial_context,
            Vec::new(),
            SessionUsage::default(),
            Vec::new(),
            0,
            store_root.as_deref(),
        );
        unit.mcp_scope = child_mcp_scope;
        unit.active_operation_id = Some(operation_id.clone());

        let cancel_token = CancellationToken::new();
        let op_record = OperationRecord {
            operation_id: operation_id.clone(),
            target_agent_id: agent_id.clone(),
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
            if let Some(source_block_id) = &req.source_block_id {
                state.dedup_index.insert(
                    (req.caller_operation_id.clone(), source_block_id.clone()),
                    operation_id.clone(),
                );
            }
            state.agent_order.push(agent_id.clone());
            state.agents.insert(agent_id.clone(), unit);
            state.operations.insert(operation_id.clone(), op_record);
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

        self.bus.publish(SessionEvent::AgentRegistered {
            session_id: self.session_id.clone(),
            agent_id: agent_id.clone(),
            name: req.name,
            preset_name: req.preset_name,
            interaction: req.interaction,
        });
        self.bus.publish(SessionEvent::OperationStateChanged {
            session_id: self.session_id.clone(),
            operation_id: operation_id.clone(),
            target_agent_id: agent_id,
            parent_operation_id: req.caller_operation_id,
            status: OperationStatus::Creating,
        });

        // 6. Spawn supervised execution task. Dropping this caller's future never aborts it.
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
}
