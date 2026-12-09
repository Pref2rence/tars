use super::fingerprint::*;
use super::state::*;
use crate::application::entry::Entry;
use crate::application::saving;
use crate::application::types::*;
use crate::compact::HistoryRecordEntry;
use crate::events::{
    AgentNotificationPayload, BackgroundTaskKind, ConsumedInboxEvents,
    DEFAULT_NOTIFICATION_INLINE_MAX_BYTES, EventDeliveryState, EventPriority, EventSourceKind,
    InboxEvent, NewInboxEvent, OperationExecutionMode, OperationStatus, SessionEvent, WakePolicy,
    truncate_utf8_boundary,
};
use crate::store::{
    AdmitOperationOutcome, AgentMaterialUpdate, OperationTerminalUpdate, OutboxCommitRequest,
};
use crate::usage::SessionUsage;
use causa::kernel::Context;
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl SessionCoordinator {
    pub(crate) async fn retry_pending_outboxes(
        self: &Arc<Self>,
        entry: &Arc<Entry>,
    ) -> Result<(), ApplicationError> {
        let writer = {
            let state = entry.lock();
            state.writer.clone()
        };
        let Some(writer) = writer else {
            return Ok(());
        };
        let _writer_guard = self.writer_gate.lock().await;
        loop {
            let next_admit = {
                let mut state = self.state.lock().expect("coord lock");
                state.pending_admits.pop_front()
            };
            if let Some(pending) = next_admit {
                let w = writer.clone();
                let req_clone = pending.admit_req.clone();
                match saving::io(&self.host, move || w.admit_operation(&req_clone)).await {
                    Ok(AdmitOperationOutcome::Admitted {
                        session_revision, ..
                    }) => {
                        entry.lock().revision = Some(session_revision);
                        let op_id = pending.admit_req.operation_id;
                        let target_agent_id = pending.admit_req.target_agent_id;
                        self.bus.publish(SessionEvent::OperationStateChanged {
                            session_id: self.session_id.clone(),
                            operation_id: op_id.clone(),
                            target_agent_id,
                            parent_operation_id: None,
                            status: OperationStatus::Creating,
                        });
                        self.spawn_operation_task(
                            op_id,
                            pending.prompt,
                            pending.timeout_secs,
                            None,
                            None,
                            Some(pending.drained),
                        );
                        self.state_changed.notify_waiters();
                        continue;
                    }
                    Ok(AdmitOperationOutcome::Replayed(_))
                    | Ok(AdmitOperationOutcome::DedupConflict { .. }) => {
                        let mut state = self.state.lock().expect("coord lock");
                        rollback_child_reactive_wakeup(
                            &mut state,
                            &pending.admit_req.operation_id,
                            &pending.admit_req.target_agent_id,
                            &pending.drained,
                        );
                        drop(state);
                        self.state_changed.notify_waiters();
                        continue;
                    }
                    Err(ApplicationError::Store(err)) => {
                        let retain_admit =
                            writer.pending_kind() == crate::store::PendingWriterKind::Admit;
                        {
                            let mut es = entry.lock();
                            es.save = SaveStatus::SaveBlocked {
                                error: err.clone(),
                                commit_id: pending.admit_req.commit_id.clone(),
                                material_version: entry.version(&es),
                            };
                            es.error = Some(ApplicationError::SaveBlocked(err.clone()));
                            entry.changed();
                            let mut state = self.state.lock().expect("coord lock");
                            if retain_admit {
                                state.pending_admits.push_front(pending);
                            } else {
                                rollback_child_reactive_wakeup(
                                    &mut state,
                                    &pending.admit_req.operation_id,
                                    &pending.admit_req.target_agent_id,
                                    &pending.drained,
                                );
                            }
                            state.save_blocked = Some(err.clone());
                        }
                        self.state_changed.notify_waiters();
                        return Err(ApplicationError::SaveBlocked(err));
                    }
                    Err(other) => {
                        let mut state = self.state.lock().expect("coord lock");
                        if writer.pending_kind() == crate::store::PendingWriterKind::Admit {
                            state.pending_admits.push_front(pending);
                        } else {
                            rollback_child_reactive_wakeup(
                                &mut state,
                                &pending.admit_req.operation_id,
                                &pending.admit_req.target_agent_id,
                                &pending.drained,
                            );
                        }
                        drop(state);
                        self.state_changed.notify_waiters();
                        return Err(other);
                    }
                }
            }

            // Read entry revision BEFORE acquiring Coordinator::state to preserve
            // the global Entry::state -> Coordinator::state lock ordering.
            let current_rev = entry.lock().revision.unwrap_or(0);
            let next_item = {
                let mut state = self.state.lock().expect("coord lock");
                let Some(mut item) = state.pending_outboxes.pop_front() else {
                    state.save_blocked = None;
                    drop(state);
                    let mut es = entry.lock();
                    if es.pending.is_none() && matches!(es.save, SaveStatus::SaveBlocked { .. }) {
                        if let Some(rev) = es.revision {
                            es.save = SaveStatus::Saved {
                                revision: rev,
                                material_version: entry.version(&es),
                            };
                        } else {
                            es.save = SaveStatus::NotTracked;
                        }
                        es.error = None;
                        entry.changed();
                    }
                    drop(es);
                    self.wakeup_notify.notify_one();
                    self.state_changed.notify_waiters();
                    return Ok(());
                };
                if item.deferred_before_write && item.req.expected_session_revision < current_rev {
                    item.req.expected_session_revision = current_rev;
                }
                item
            };
            let w = writer.clone();
            let req_clone = next_item.req.clone();
            match saving::io(&self.host, move || w.commit_outbox(&req_clone)).await {
                Ok(res) => {
                    entry.lock().revision = Some(res.session_revision);
                    let mut state = self.state.lock().expect("coord lock");
                    if let Some(upd) = &next_item.req.agent_update
                        && let Some(unit) = state.agents.get_mut(&upd.agent_id)
                        && let Some(mat_rev) = res.agent_material_revision
                    {
                        unit.material_revision = mat_rev;
                    }
                }
                Err(ApplicationError::Store(err)) => {
                    let requeued = QueuedOutbox {
                        deferred_before_write: matches!(
                            &*err,
                            crate::store::StoreError::PendingCommit
                        ),
                        req: next_item.req,
                    };
                    let mut state = self.state.lock().expect("coord lock");
                    state.pending_outboxes.push_front(requeued);
                    state.save_blocked = Some(err.clone());
                    drop(state);
                    self.state_changed.notify_waiters();
                    return Err(ApplicationError::SaveBlocked(err));
                }
                Err(other) => return Err(other),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn settle_operation(
        &self,
        entry: &Arc<Entry>,
        operation_id: &str,
        target_agent_id: &str,
        parent_agent_id: Option<&str>,
        execution_mode: OperationExecutionMode,
        status: OperationStatus,
        result_text: Option<String>,
        error: Option<String>,
        coalesce_key: Option<String>,
        updated_materials: Option<(Context, Vec<HistoryRecordEntry>, SessionUsage)>,
        consumed: ConsumedInboxEvents,
        force_suppress_wake: bool,
    ) {
        let finished_at_ms = crate::time::current_time_ms();

        // Determine wake policy and prepare NewInboxEvent if Background.
        let (new_event, agent_name) = {
            let entry_state = entry.lock();
            let entry_closing = matches!(
                entry_state.lifecycle,
                Lifecycle::Closing | Lifecycle::Closed | Lifecycle::Faulted
            ) || entry_state.closing.is_some();
            drop(entry_state);

            let state = self.state.lock().expect("coord lock");
            let op = state.operations.get(operation_id);
            let op_suppress = op.is_some_and(|o| o.suppress_wake);
            let parent_dead = op
                .and_then(|o| o.parent_operation_id.as_deref())
                .and_then(|pid| state.operations.get(pid))
                .is_some_and(|p| p.status.is_terminal() && p.status != OperationStatus::Completed);
            let agent_name = state
                .agents
                .get(target_agent_id)
                .map_or_else(|| target_agent_id.to_owned(), |u| u.descriptor.name.clone());

            let wake_policy = if force_suppress_wake
                || op_suppress
                || parent_dead
                || entry_closing
                || self.shutdown.load(Ordering::SeqCst)
                || execution_mode == OperationExecutionMode::Sync
            {
                WakePolicy::SuppressWake
            } else {
                WakePolicy::WakeIfIdle
            };

            let new_event = if execution_mode == OperationExecutionMode::Background
                && let Some(parent_id) = parent_agent_id
            {
                let full_text = result_text.as_deref().unwrap_or("");
                let (summary_prefix, truncated) =
                    truncate_utf8_boundary(full_text, DEFAULT_NOTIFICATION_INLINE_MAX_BYTES);
                let payload = AgentNotificationPayload {
                    operation_id: operation_id.to_owned(),
                    agent_id: target_agent_id.to_owned(),
                    agent_name: agent_name.clone(),
                    status,
                    summary_text: summary_prefix.to_owned(),
                    total_bytes: full_text.len(),
                    truncated,
                    error: error.clone(),
                };
                let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
                Some(NewInboxEvent {
                    target_agent_id: parent_id.to_owned(),
                    priority: EventPriority::Normal,
                    source_kind: EventSourceKind::AgentOperation,
                    source_id: operation_id.to_owned(),
                    coalesce_key,
                    wake_policy,
                    payload_json,
                    created_at_ms: finished_at_ms,
                })
            } else {
                None
            };
            (new_event, agent_name)
        };
        let _ = agent_name;

        let outcome_json = serde_json::to_string(&OperationOutcomeJson {
            error: error.clone(),
        })
        .ok();

        let mut inserted_event: Option<InboxEvent> = None;
        let mut new_material_revision: Option<u64> = None;

        let writer_for_outbox = if self.persistent {
            entry.lock().writer.clone()
        } else {
            None
        };
        if let Some(writer) = writer_for_outbox {
            let _writer_guard = self.writer_gate.lock().await;
            let expected_session_revision = entry.lock().revision.unwrap_or(0);
            let (expected_material_revision, media_vault) = {
                let state = self.state.lock().expect("coord lock");
                let unit = state.agents.get(target_agent_id);
                (
                    unit.map_or(0, |u| u.material_revision),
                    unit.map(|u| u.media_vault.clone()),
                )
            };
            let agent_update = if let Some((ctx, hist, usage)) = &updated_materials {
                let context_json = serde_json::to_string(ctx).unwrap_or_else(|_| "{}".into());
                let history_index_json =
                    serde_json::to_string(hist).unwrap_or_else(|_| "[]".into());
                let wire_usage = crate::store::WireSessionUsage::from_session_usage(usage);
                let usage_json = (!wire_usage.is_empty())
                    .then(|| serde_json::to_string(&wire_usage).ok())
                    .flatten();
                let media_refs = crate::media::collect_context_managed_media_refs(ctx);
                let media_blobs = media_vault
                    .as_ref()
                    .and_then(|vault| vault.snapshot_blobs_for_refs(&media_refs).ok())
                    .unwrap_or_default();
                Some(AgentMaterialUpdate {
                    agent_id: target_agent_id.to_owned(),
                    expected_material_revision,
                    context_json,
                    history_index_json,
                    usage_json,
                    media_blobs,
                })
            } else {
                None
            };

            let (delivered_event_ids, dropped_event_ids) = if agent_update.is_some() {
                (consumed.delivered_ids.clone(), consumed.dropped_ids.clone())
            } else {
                (Vec::new(), Vec::new())
            };

            let outbox_req = OutboxCommitRequest {
                commit_id: uuid::Uuid::now_v7().to_string(),
                expected_session_revision,
                updated_at_ms: finished_at_ms,
                agent_update,
                operation_update: Some(OperationTerminalUpdate {
                    operation_id: operation_id.to_owned(),
                    status,
                    outcome_json,
                    result_text: result_text.clone(),
                    finished_at_ms,
                }),
                new_events: new_event.iter().cloned().collect(),
                delivered_event_ids,
                dropped_event_ids,
            };

            let w = writer.clone();
            let req_clone = outbox_req.clone();
            match saving::io(&self.host, move || w.commit_outbox(&req_clone)).await {
                Ok(out) => {
                    entry.lock().revision = Some(out.session_revision);
                    new_material_revision = out.agent_material_revision;
                    if let Some(&event_id) = out.inserted_event_ids.first()
                        && let Some(ev) = &new_event
                    {
                        inserted_event = Some(InboxEvent {
                            event_id,
                            session_id: self.session_id.clone(),
                            target_agent_id: ev.target_agent_id.clone(),
                            priority: ev.priority,
                            source_kind: ev.source_kind,
                            source_id: ev.source_id.clone(),
                            coalesce_key: ev.coalesce_key.clone(),
                            wake_policy: ev.wake_policy,
                            payload_json: ev.payload_json.clone(),
                            state: EventDeliveryState::Pending,
                            claimed_op_id: None,
                            created_at_ms: ev.created_at_ms,
                            delivered_at_ms: None,
                        });
                    }
                }
                Err(ApplicationError::Store(store_err)) => {
                    // AC11: Enter SaveBlocked WITHOUT killing other running child agents!
                    let deferred_before_write =
                        matches!(&*store_err, crate::store::StoreError::PendingCommit);
                    {
                        let mut es = entry.lock();
                        es.save = SaveStatus::SaveBlocked {
                            error: store_err.clone(),
                            commit_id: outbox_req.commit_id.clone(),
                            material_version: entry.version(&es),
                        };
                        es.error = Some(ApplicationError::SaveBlocked(store_err.clone()));
                        entry.changed();
                    }
                    let mut state = self.state.lock().expect("coord lock");
                    state.save_blocked = Some(store_err);
                    state.pending_outboxes.push_back(QueuedOutbox {
                        req: outbox_req,
                        deferred_before_write,
                    });
                }
                Err(_) => {}
            }
        } else if let Some(ev) = &new_event {
            // Transient session: synthesize a unique positive local event_id.
            let next_id = self.transient_event_seq.fetch_add(1, Ordering::Relaxed);
            inserted_event = Some(InboxEvent {
                event_id: next_id,
                session_id: self.session_id.clone(),
                target_agent_id: ev.target_agent_id.clone(),
                priority: ev.priority,
                source_kind: ev.source_kind,
                source_id: ev.source_id.clone(),
                coalesce_key: ev.coalesce_key.clone(),
                wake_policy: ev.wake_policy,
                payload_json: ev.payload_json.clone(),
                state: EventDeliveryState::Pending,
                claimed_op_id: None,
                created_at_ms: ev.created_at_ms,
                delivered_at_ms: None,
            });
        }

        // Update in-memory agent & operation state, push parent inbox event, and collect child cascade.
        let (mut cascade_tokens, mut cascade_suppress_ids, op_notify, parent_op_id) = {
            let mut state = self.state.lock().expect("coord lock");
            if let Some(unit) = state.agents.get_mut(target_agent_id) {
                let has_updated_materials = updated_materials.is_some();
                if let Some((ctx, hist, usage)) = updated_materials {
                    unit.context = ctx;
                    unit.history = hist;
                    unit.usage = usage;
                    unit.generation = unit.generation.saturating_add(1);
                }
                if let Some(mat_rev) = new_material_revision {
                    unit.material_revision = mat_rev;
                }
                if unit.active_operation_id.as_deref() == Some(operation_id) {
                    unit.active_operation_id = None;
                }
                unit.active_work = None;
                unit.saving = false;
                if has_updated_materials {
                    remove_consumed_from_pending(&mut unit.pending_events, &consumed);
                }
            }

            let mut op_notify = None;
            let mut parent_op_id = None;
            if let Some(op) = state.operations.get_mut(operation_id) {
                if !op.status.is_terminal() {
                    op.status = status;
                    op.result_text = result_text;
                    op.error = error;
                    op.finished_at_ms = Some(finished_at_ms);
                }
                op_notify = Some(op.completion_notify.clone());
                parent_op_id = op.parent_operation_id.clone();
            }

            // Re-check suppression after awaiting commit_outbox in case cancel_all_active,
            // cancel_agent, or session shutdown raced with the outbox write.
            let should_suppress_wake = force_suppress_wake
                || self.shutdown.load(Ordering::SeqCst)
                || state.operations.get(operation_id).is_some_and(|op| {
                    op.suppress_wake
                        || op
                            .parent_operation_id
                            .as_deref()
                            .and_then(|pid| state.operations.get(pid))
                            .is_some_and(|p| {
                                p.suppress_wake
                                    || (p.status.is_terminal()
                                        && p.status != OperationStatus::Completed)
                            })
                });
            let mut late_suppressed_source = None;
            if let Some(inbox_ev) = inserted_event.as_mut() {
                if should_suppress_wake && inbox_ev.wake_policy == WakePolicy::WakeIfIdle {
                    inbox_ev.wake_policy = WakePolicy::SuppressWake;
                    late_suppressed_source = Some(operation_id.to_owned());
                }
                if let Some(parent_unit) = state.agents.get_mut(&inbox_ev.target_agent_id) {
                    parent_unit.inbox.enqueue(inbox_ev.clone());
                    parent_unit.pending_events.push(inbox_ev.clone());
                }
            }

            // Child cascade (AC07).
            let (cascade_tokens, mut cascade_suppress_ids) = if status == OperationStatus::Completed
            {
                let state_ref = &mut *state;
                collect_normal_completion_cascade(
                    &mut state_ref.operations,
                    &mut state_ref.agents,
                    operation_id,
                )
            } else {
                let subtree = collect_operation_subtree(&state.operations, operation_id);
                let mut tokens = Vec::new();
                for id in &subtree {
                    if id == operation_id {
                        continue;
                    }
                    if let Some(child_op) = state.operations.get_mut(id) {
                        child_op.suppress_wake = true;
                        if child_op.status.is_active() {
                            tokens.push(child_op.cancel_token.clone());
                        }
                    }
                }
                suppress_in_memory_events_for_sources(&mut state.agents, &subtree);
                (tokens, subtree)
            };
            if let Some(source_id) = late_suppressed_source
                && !cascade_suppress_ids.contains(&source_id)
            {
                cascade_suppress_ids.push(source_id);
            }

            state.active_tasks.remove(operation_id);
            (
                cascade_tokens,
                cascade_suppress_ids,
                op_notify,
                parent_op_id,
            )
        };
        let _ = (&mut cascade_tokens, &mut cascade_suppress_ids);

        if execution_mode == OperationExecutionMode::Background {
            let _ = self.background_tasks.transition(operation_id, status);
            self.bus.publish(SessionEvent::BackgroundTaskChanged {
                session_id: self.session_id.clone(),
                task_id: operation_id.to_owned(),
                kind: BackgroundTaskKind::AgentOperation,
                status,
            });
        }
        self.bus.publish(SessionEvent::OperationStateChanged {
            session_id: self.session_id.clone(),
            operation_id: operation_id.to_owned(),
            target_agent_id: target_agent_id.to_owned(),
            parent_operation_id: parent_op_id,
            status,
        });
        if let Some(ev) = inserted_event {
            self.bus.publish(SessionEvent::InboxEventChanged {
                session_id: self.session_id.clone(),
                target_agent_id: ev.target_agent_id,
                event_id: ev.event_id,
                state: ev.state,
                wake_policy: ev.wake_policy,
            });
        }

        for token in cascade_tokens {
            token.cancel();
        }
        self.suppress_events_sync_best_effort(&cascade_suppress_ids);

        if let Some(notify) = op_notify {
            notify.notify_waiters();
        }
        self.state_changed.notify_waiters();
        self.wakeup_notify.notify_one();
    }

    pub(super) fn suppress_events_sync_best_effort(&self, source_ids: &[String]) {
        if !self.persistent || source_ids.is_empty() {
            return;
        }
        let Some(entry) = self.entry.upgrade() else {
            return;
        };
        let Some(writer) = entry.lock().writer.clone() else {
            return;
        };
        // Non-blocking best-effort SQLite wake suppression tracked by utility_tasks so
        // `wait_all_tasks_settled` awaits completion before releasing the writer OS lock.
        let ids = source_ids.to_vec();
        let gate = self.writer_gate.clone();
        let host = self.host.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(async move {
                let _g = gate.lock().await;
                let _ = saving::io(&host, move || {
                    for id in &ids {
                        let _ = writer.suppress_pending_wakeups_for_source(
                            EventSourceKind::AgentOperation,
                            id,
                        );
                    }
                    Ok(())
                })
                .await;
            });
            let mut state = self.state.lock().expect("coord lock");
            state.utility_tasks.retain(|h| !h.is_finished());
            state.utility_tasks.push(task);
        }
    }
}
