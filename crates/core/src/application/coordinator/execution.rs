use super::fingerprint::*;
use super::state::*;
use crate::application::saving;
use crate::application::types::*;
use crate::events::{
    BackgroundTaskKind, ConsumedInboxEvents, DrainedNotification, OnParentComplete,
    OperationExecutionMode, OperationStatus, SessionEvent, TASK_NOTIFICATION_SOURCE,
};
use crate::session::{SubmitRequest, WorkRef, WorkResult, WorkState};
use crate::store::{AgentMaterialUpdate, OutboxCommitRequest};
use causa::kernel::{BlockContent, BlockMeta, Context, ContextBlock, ControlError, Role};
use causa::runtime::{TurnInterruption, TurnResult, new_block_id};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::broadcast;

impl SessionCoordinator {
    pub(super) fn spawn_operation_task(
        self: &Arc<Self>,
        operation_id: String,
        prompt: String,
        timeout_secs: u64,
        max_rounds_override: Option<u32>,
        coalesce_key: Option<String>,
        pre_drained: Option<DrainedNotification>,
    ) {
        let coord = self.clone();
        let op_id_for_map = operation_id.clone();
        let handle = tokio::spawn(async move {
            coord
                .run_operation(
                    operation_id,
                    prompt,
                    timeout_secs,
                    max_rounds_override,
                    coalesce_key,
                    pre_drained,
                )
                .await;
        });
        let mut state = self.state.lock().expect("coord lock");
        // Always track already-admitted operations rather than aborting so shutdown settles
        // them cleanly as `Cancelled` in SQLite and in-memory state.
        state.active_tasks.insert(op_id_for_map, handle);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_child_material_save(
        self: &Arc<Self>,
        writer: Arc<crate::store::Writer>,
        agent_id: String,
        expected_material_revision: u64,
        candidate: Context,
        history_index_json: String,
        usage_json: Option<String>,
        media_blobs: Vec<crate::media::ManagedMediaBlob>,
    ) {
        let coord = self.clone();
        tokio::spawn(async move {
            let context_json = match serde_json::to_string(&candidate) {
                Ok(json) => json,
                Err(_) => {
                    let mut state = coord.state.lock().expect("coord lock");
                    if let Some(unit) = state.agents.get_mut(&agent_id) {
                        unit.saving = false;
                    }
                    state.child_saves_in_flight = state.child_saves_in_flight.saturating_sub(1);
                    coord.state_changed.notify_waiters();
                    return;
                }
            };
            let _writer_guard = coord.writer_gate.lock().await;
            let expected_session_revision = coord
                .entry
                .upgrade()
                .and_then(|e| e.lock().revision)
                .unwrap_or(0);
            let req = OutboxCommitRequest {
                commit_id: uuid::Uuid::now_v7().to_string(),
                expected_session_revision,
                updated_at_ms: crate::time::current_time_ms(),
                agent_update: Some(AgentMaterialUpdate {
                    agent_id: agent_id.clone(),
                    expected_material_revision,
                    context_json,
                    history_index_json,
                    usage_json,
                    media_blobs,
                }),
                operation_update: None,
                new_events: Vec::new(),
                delivered_event_ids: Vec::new(),
                dropped_event_ids: Vec::new(),
            };
            let w = writer.clone();
            let req_clone = req.clone();
            let res = saving::io(&coord.host, move || w.commit_outbox(&req_clone)).await;
            match res {
                Ok(out) => {
                    if let Some(entry) = coord.entry.upgrade() {
                        entry.lock().revision = Some(out.session_revision);
                    }
                    let mut state = coord.state.lock().expect("coord lock");
                    if let Some(unit) = state.agents.get_mut(&agent_id) {
                        if let Some(mat_rev) = out.agent_material_revision {
                            unit.material_revision = mat_rev;
                        }
                        unit.saving = false;
                    }
                    state.child_saves_in_flight = state.child_saves_in_flight.saturating_sub(1);
                }
                Err(ApplicationError::Store(err)) => {
                    let deferred_before_write =
                        matches!(&*err, crate::store::StoreError::PendingCommit);
                    if let Some(entry) = coord.entry.upgrade() {
                        let mut es = entry.lock();
                        es.save = SaveStatus::SaveBlocked {
                            error: err.clone(),
                            commit_id: req.commit_id.clone(),
                            material_version: entry.version(&es),
                        };
                        es.error = Some(ApplicationError::SaveBlocked(err.clone()));
                        entry.changed();
                    }
                    let mut state = coord.state.lock().expect("coord lock");
                    state.save_blocked = Some(err);
                    state.pending_outboxes.push_back(QueuedOutbox {
                        req,
                        deferred_before_write,
                    });
                    if let Some(unit) = state.agents.get_mut(&agent_id) {
                        unit.saving = false;
                    }
                    state.child_saves_in_flight = state.child_saves_in_flight.saturating_sub(1);
                }
                Err(_) => {
                    let mut state = coord.state.lock().expect("coord lock");
                    if let Some(unit) = state.agents.get_mut(&agent_id) {
                        unit.saving = false;
                    }
                    state.child_saves_in_flight = state.child_saves_in_flight.saturating_sub(1);
                }
            }
            coord.wakeup_notify.notify_one();
            coord.state_changed.notify_waiters();
        });
    }

    pub(super) fn restore_pre_drained(
        &self,
        target_agent_id: &str,
        pre_drained: Option<&DrainedNotification>,
    ) {
        if let Some(drained) = pre_drained {
            let state = self.state.lock().expect("coord lock");
            if let Some(unit) = state.agents.get(target_agent_id) {
                unit.inbox.restore_drained(drained);
            }
        }
    }

    async fn run_operation(
        self: &Arc<Self>,
        operation_id: String,
        prompt: String,
        timeout_secs: u64,
        max_rounds_override: Option<u32>,
        coalesce_key: Option<String>,
        pre_drained: Option<DrainedNotification>,
    ) {
        let Some(entry) = self.entry.upgrade() else {
            return;
        };

        // Step A: Pre-run cancellation check while in `creating`.
        let (pre_cancelled, target_agent_id, parent_agent_id, execution_mode, cancel_token) = {
            let state = self.state.lock().expect("coord lock");
            let Some(op) = state.operations.get(&operation_id) else {
                return;
            };
            let parent_cancelled = match &op.parent_operation_id {
                Some(pid) => state.operations.get(pid).is_some_and(|p| {
                    matches!(
                        p.status,
                        OperationStatus::Cancelled
                            | OperationStatus::Failed
                            | OperationStatus::Deadline
                            | OperationStatus::Faulted
                            | OperationStatus::Interrupted
                    ) || (p.status == OperationStatus::Completed
                        && op.on_parent_complete == OnParentComplete::Cancel)
                }),
                None => false,
            };
            let cancelled = op.cancel_token.is_cancelled()
                || self.shutdown.load(Ordering::SeqCst)
                || parent_cancelled;
            (
                cancelled,
                op.target_agent_id.clone(),
                op.parent_agent_id.clone(),
                op.execution_mode,
                op.cancel_token.clone(),
            )
        };

        if pre_cancelled {
            self.restore_pre_drained(&target_agent_id, pre_drained.as_ref());
            self.settle_operation(
                &entry,
                &operation_id,
                &target_agent_id,
                parent_agent_id.as_deref(),
                execution_mode,
                OperationStatus::Cancelled,
                None,
                None,
                coalesce_key,
                None,
                ConsumedInboxEvents::default(),
                true,
            )
            .await;
            return;
        }

        // Step B: Transition `creating -> running`.
        let writer = if self.persistent {
            entry.lock().writer.clone()
        } else {
            None
        };
        if let Some(writer) = writer {
            let _writer_guard = self.writer_gate.lock().await;
            let op_id_clone = operation_id.clone();
            let now_ms = crate::time::current_time_ms();
            match saving::io(&self.host, move || {
                writer.transition_operation_running(&op_id_clone, now_ms)
            })
            .await
            {
                Ok(true) => {}
                Ok(false) | Err(_) => {
                    drop(_writer_guard);
                    self.restore_pre_drained(&target_agent_id, pre_drained.as_ref());
                    self.settle_operation(
                        &entry,
                        &operation_id,
                        &target_agent_id,
                        parent_agent_id.as_deref(),
                        execution_mode,
                        OperationStatus::Cancelled,
                        None,
                        None,
                        coalesce_key,
                        None,
                        ConsumedInboxEvents::default(),
                        true,
                    )
                    .await;
                    return;
                }
            }
        }

        let (cancelled_during_transition, parent_op_id) = {
            let mut state = self.state.lock().expect("coord lock");
            let mut parent_op_id = None;
            if let Some(op) = state.operations.get_mut(&operation_id) {
                op.status = OperationStatus::Running;
                parent_op_id = op.parent_operation_id.clone();
            }
            (
                cancel_token.is_cancelled() || self.shutdown.load(Ordering::SeqCst),
                parent_op_id,
            )
        };
        if execution_mode == OperationExecutionMode::Background {
            let _ = self
                .background_tasks
                .transition(&operation_id, OperationStatus::Running);
            self.bus.publish(SessionEvent::BackgroundTaskChanged {
                session_id: self.session_id.clone(),
                task_id: operation_id.clone(),
                kind: BackgroundTaskKind::AgentOperation,
                status: OperationStatus::Running,
            });
        }
        self.bus.publish(SessionEvent::OperationStateChanged {
            session_id: self.session_id.clone(),
            operation_id: operation_id.clone(),
            target_agent_id: target_agent_id.clone(),
            parent_operation_id: parent_op_id,
            status: OperationStatus::Running,
        });

        if cancelled_during_transition {
            self.restore_pre_drained(&target_agent_id, pre_drained.as_ref());
            self.settle_operation(
                &entry,
                &operation_id,
                &target_agent_id,
                parent_agent_id.as_deref(),
                execution_mode,
                OperationStatus::Cancelled,
                None,
                None,
                coalesce_key,
                None,
                ConsumedInboxEvents::default(),
                true,
            )
            .await;
            return;
        }

        // Step C: Lazy assembly for child agent if `owner` is `None`.
        let needs_assembly = {
            let state = self.state.lock().expect("coord lock");
            state
                .agents
                .get(&target_agent_id)
                .is_some_and(|u| u.owner.is_none())
        };
        if needs_assembly
            && let Err(err_msg) = self
                .lazy_assemble_child(&entry, &target_agent_id, &operation_id)
                .await
        {
            self.restore_pre_drained(&target_agent_id, pre_drained.as_ref());
            self.settle_operation(
                &entry,
                &operation_id,
                &target_agent_id,
                parent_agent_id.as_deref(),
                execution_mode,
                OperationStatus::Failed,
                None,
                Some(err_msg),
                coalesce_key,
                None,
                ConsumedInboxEvents::default(),
                false,
            )
            .await;
            return;
        }

        // Step D: Submit work to the agent's `Session` and bridge progress.
        let submit_res: Result<
            (
                crate::session::SessionHandle,
                WorkRef,
                usize,
                ActiveOperationSlotGuard,
            ),
            String,
        > = {
            let mut state = self.state.lock().expect("coord lock");
            let Some(unit) = state.agents.get_mut(&target_agent_id) else {
                return;
            };
            unit.set_approval_origin(&operation_id);
            let Some(handle) = unit.handle.clone() else {
                if let Some(drained) = &pre_drained {
                    unit.inbox.restore_drained(drained);
                }
                return;
            };
            let start_block_len = unit.context.blocks().len();
            let block = if pre_drained.is_none() {
                ContextBlock::new(
                    new_block_id(),
                    BlockContent::text(Role::User, prompt.clone()),
                    BlockMeta::from_source("user"),
                )
            } else {
                ContextBlock::new(
                    new_block_id(),
                    BlockContent::text(Role::User, prompt.clone()),
                    BlockMeta::from_source(TASK_NOTIFICATION_SOURCE),
                )
            };
            let max_rounds = max_rounds_override.map(|r| {
                crate::definition::min_limit(Some(r), unit.descriptor.definition.max_model_rounds)
                    .unwrap_or(r)
            });
            match handle.submit_with_max_rounds(
                SubmitRequest {
                    request_key: operation_id.clone(),
                    blocks: vec![block],
                },
                max_rounds,
            ) {
                Ok(receipt) => {
                    unit.active_work = Some(receipt.work.clone());
                    *unit.active_op_slot.lock().expect("active op slot lock") =
                        Some(operation_id.clone());
                    let slot_guard = ActiveOperationSlotGuard(unit.active_op_slot.clone());
                    Ok((handle, receipt.work, start_block_len, slot_guard))
                }
                Err(rejection) => {
                    if let Some(drained) = &pre_drained {
                        unit.inbox.restore_drained(drained);
                    }
                    Err(rejection.reason.to_string())
                }
            }
        };
        let (handle, work_ref, start_block_len, _op_slot_guard) = match submit_res {
            Ok(res) => res,
            Err(err_msg) => {
                self.settle_operation(
                    &entry,
                    &operation_id,
                    &target_agent_id,
                    parent_agent_id.as_deref(),
                    execution_mode,
                    OperationStatus::Failed,
                    None,
                    Some(err_msg),
                    coalesce_key,
                    None,
                    ConsumedInboxEvents::default(),
                    false,
                )
                .await;
                return;
            }
        };

        let mut progress_rx = handle.subscribe_progress();
        let bus = self.bus.clone();
        let session_id = self.session_id.clone();
        let agent_id_for_prog = target_agent_id.clone();
        let op_id_for_prog = operation_id.clone();
        let work_for_prog = work_ref.clone();
        let progress_task = tokio::spawn(async move {
            loop {
                match progress_rx.recv().await {
                    Ok(progress) => {
                        if progress.work == work_for_prog {
                            bus.publish(SessionEvent::AgentProgress {
                                session_id: session_id.clone(),
                                agent_id: agent_id_for_prog.clone(),
                                operation_id: op_id_for_prog.clone(),
                                progress: (*progress).clone(),
                            });
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        // Step E: Wait for work completion, cooperative cancellation, or deadline.
        let timeout = Duration::from_secs(timeout_secs.max(1));
        let deadline_sleep = tokio::time::sleep(timeout);
        tokio::pin!(deadline_sleep);

        let mut timed_out = false;
        let wait_fut = handle.wait(&work_ref, timeout + Duration::from_secs(5));
        tokio::pin!(wait_fut);

        tokio::select! {
            _ = &mut wait_fut => {}
            _ = cancel_token.cancelled() => {
                let _ = handle.cancel(&work_ref);
                let _ = handle.wait_finished(&work_ref).await;
            }
            _ = &mut deadline_sleep => {
                timed_out = true;
                let _ = handle.cancel(&work_ref);
                let _ = handle.wait_finished(&work_ref).await;
            }
        }
        progress_task.abort();

        // Step F: Capture returned materials, result text, and consumed inbox events.
        let observation = handle.observe(&work_ref).ok();
        let (status, result_text, error, updated_materials, total_consumed) = {
            let mut state = self.state.lock().expect("coord lock");
            let Some(unit) = state.agents.get_mut(&target_agent_id) else {
                return;
            };
            let mut consumed = pre_drained
                .as_ref()
                .map_or_else(ConsumedInboxEvents::default, |d| d.consumed.clone());
            let extra = unit.inbox.take_consumed();
            consumed.delivered_ids.extend(extra.delivered_ids);
            consumed.dropped_ids.extend(extra.dropped_ids);

            let owner = unit.owner.as_mut().expect("assembled child owner");
            let captured = owner.with_context(|ctx| {
                (
                    ctx.clone(),
                    extract_turn_assistant_text(ctx, start_block_len),
                )
            });
            let history = owner.history_entries();
            let usage = owner.session_usage();
            let work_res = observation.and_then(|obs| match obs.state {
                WorkState::Finished(res) => Some(res),
                _ => None,
            });
            let (status, mut result_text, error) = match (work_res.as_deref(), timed_out) {
                (Some(WorkResult::Run(TurnResult::Completed { final_output })), _) => {
                    let final_text = final_output.response.text().to_owned();
                    let text = if !final_text.is_empty() {
                        Some(final_text)
                    } else {
                        None
                    };
                    (OperationStatus::Completed, text, None)
                }
                (
                    Some(WorkResult::Run(TurnResult::Interrupted {
                        cause: TurnInterruption::DeadlineExceeded { .. },
                    }))
                    | Some(WorkResult::StoppedBeforeRun(ControlError::TimedOut)),
                    _,
                ) => (
                    OperationStatus::Deadline,
                    None,
                    Some("operation deadline exceeded".to_owned()),
                ),
                (
                    Some(WorkResult::Run(TurnResult::Interrupted {
                        cause: TurnInterruption::Cancelled { .. },
                    }))
                    | Some(WorkResult::StoppedBeforeRun(ControlError::Cancelled)),
                    true,
                ) => (
                    OperationStatus::Deadline,
                    None,
                    Some("operation deadline exceeded".to_owned()),
                ),
                (
                    Some(WorkResult::Run(TurnResult::Interrupted {
                        cause: TurnInterruption::Cancelled { .. },
                    }))
                    | Some(WorkResult::StoppedBeforeRun(ControlError::Cancelled)),
                    false,
                ) => (OperationStatus::Cancelled, None, None),
                (Some(res @ WorkResult::Run(TurnResult::Interrupted { .. })), _) => {
                    let out = crate::application::WorkOutcome::of(res);
                    (OperationStatus::Failed, None, Some(out.summary))
                }
                (Some(WorkResult::AssemblyFailed(err)), _) => {
                    (OperationStatus::Failed, None, Some(err.to_string()))
                }
                (Some(WorkResult::Faulted(fault)), _) => {
                    (OperationStatus::Faulted, None, Some(fault.to_string()))
                }
                (None, true) => (
                    OperationStatus::Deadline,
                    None,
                    Some("operation deadline exceeded".to_owned()),
                ),
                (None, false) => (
                    OperationStatus::Faulted,
                    None,
                    Some("worker finished without observation".to_owned()),
                ),
            };

            let updated_materials = match captured {
                Ok((ctx, fallback_text)) => {
                    if result_text.is_none() && !fallback_text.is_empty() {
                        result_text = Some(fallback_text);
                    }
                    unit.confirmed_work_count = unit.confirmed_work_count.saturating_add(1);
                    Some((ctx, history, usage))
                }
                Err(_) => None,
            };
            // Evict oldest read finished work if retained sheet reached capacity.
            let capacity = unit.descriptor.definition.retained_work_capacity;
            while owner.retained_count() >= capacity {
                let candidate = owner
                    .retained()
                    .into_iter()
                    .find(|w| w.finished && w.read && !w.uncommitted)
                    .map(|w| w.work);
                let Some(candidate) = candidate else {
                    break;
                };
                if owner.forget(&candidate).is_err() {
                    break;
                }
            }
            unit.active_work = None;

            (status, result_text, error, updated_materials, consumed)
        };

        self.settle_operation(
            &entry,
            &operation_id,
            &target_agent_id,
            parent_agent_id.as_deref(),
            execution_mode,
            status,
            result_text,
            error,
            coalesce_key,
            updated_materials,
            total_consumed,
            false,
        )
        .await;
    }
}
