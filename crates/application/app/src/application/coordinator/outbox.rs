use super::delivery::InboxEventSource;
use super::fingerprint::*;
use super::state::*;
use crate::application::agent::ReleasedAgentRuntime;
use crate::application::entry::{Entry, PendingPersistenceOp};
use crate::application::saving;
use crate::application::types::*;
use causa::kernel::{CancellationToken, Context};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tars_context::compact::HistoryRecordEntry;
use tars_execution::events::{
    AgentNotificationPayload, BackgroundTaskKind, ConsumedInboxEvents,
    DEFAULT_NOTIFICATION_INLINE_MAX_BYTES, EventPriority, EventSourceKind, NewInboxEvent,
    OperationStatus, SessionEvent, WakePolicy, truncate_utf8_boundary,
};
use tars_execution::usage::SessionUsage;
use tars_store_sqlite::{
    AdmitOperationOutcome, AdmitOperationRequest, AgentMaterialUpdate, OperationTerminalUpdate,
    OutboxCommitRequest, StoreError, Writer,
};
use tokio::sync::Notify;

struct AppliedOpSettlement {
    operation_id: String,
    target_agent_id: String,
    parent_op_id: Option<String>,
    status: OperationStatus,
    reclaimed_single_work: Option<ReleasedAgentRuntime>,
    cascade_tokens: Vec<CancellationToken>,
    cascade_suppress_ids: Vec<String>,
    op_notify: Option<Arc<Notify>>,
}

impl SessionCoordinator {
    pub(in crate::application) async fn drive_head_reactive_admission(
        self: &Arc<Self>,
        entry: &Arc<Entry>,
        writer: &Arc<Writer>,
        admit_req: AdmitOperationRequest,
    ) -> Result<(), ApplicationError> {
        let w = writer.clone();
        let req_clone = admit_req.clone();
        match saving::write_io(&self.host, req_clone.commit_id.clone(), move || {
            w.admit_operation(&req_clone)
        })
        .await
        {
            Ok(AdmitOperationOutcome::Admitted {
                session_revision, ..
            }) => {
                let pending = {
                    let mut es = entry.lock();
                    let pending = match es.persistence_queue.pop_front() {
                        Some(PendingPersistenceOp::ReactiveAdmit(p)) => p,
                        _ => unreachable!("ReactiveAdmit expected at persistence_queue head"),
                    };
                    es.reflect_writer_revision(session_revision);
                    if es.persistence_queue.is_empty()
                        && matches!(
                            es.save,
                            SaveStatus::SaveBlocked { .. } | SaveStatus::Saving { .. }
                        )
                    {
                        es.save = SaveStatus::Saved {
                            revision: session_revision,
                            material_version: entry.version(&es),
                        };
                        es.error = None;
                    }
                    pending
                };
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
                entry.changed();
                self.state_changed.notify_waiters();
                Ok(())
            }
            Ok(AdmitOperationOutcome::Replayed(_))
            | Ok(AdmitOperationOutcome::DedupConflict { .. }) => {
                {
                    let mut es = entry.lock();
                    let pending = match es.persistence_queue.pop_front() {
                        Some(PendingPersistenceOp::ReactiveAdmit(p)) => p,
                        _ => unreachable!("ReactiveAdmit expected at persistence_queue head"),
                    };
                    if es.persistence_queue.is_empty()
                        && matches!(
                            es.save,
                            SaveStatus::SaveBlocked { .. } | SaveStatus::Saving { .. }
                        )
                    {
                        if let Some(rev) = es.revision {
                            es.save = SaveStatus::Saved {
                                revision: rev,
                                material_version: entry.version(&es),
                            };
                        } else {
                            es.save = SaveStatus::NotTracked;
                        }
                        es.error = None;
                    }
                    let mut state = self.state.lock().expect("coord lock");
                    rollback_child_reactive_wakeup(
                        &mut state,
                        &pending.admit_req.operation_id,
                        &pending.admit_req.target_agent_id,
                        &pending.drained,
                    );
                }
                entry.changed();
                self.state_changed.notify_waiters();
                Ok(())
            }
            Err(err) => {
                let retain_admit = writer.pending_kind()
                    == tars_store_sqlite::PendingWriterKind::Admit
                    || matches!(
                        &*err,
                        StoreError::CommitOutcomeUnknown { .. } | StoreError::Poisoned
                    );
                {
                    let mut es = entry.lock();
                    es.save = SaveStatus::SaveBlocked {
                        error: err.clone(),
                        commit_id: admit_req.commit_id,
                        material_version: entry.version(&es),
                    };
                    es.error = Some(ApplicationError::SaveBlocked(err.clone()));
                    if es.closing == Some(ClosePolicy::Save) {
                        es.close_in_flight = false;
                    }
                    let mut state = self.state.lock().expect("coord lock");
                    if !retain_admit {
                        let pending = match es.persistence_queue.pop_front() {
                            Some(PendingPersistenceOp::ReactiveAdmit(p)) => p,
                            _ => unreachable!("ReactiveAdmit expected at persistence_queue head"),
                        };
                        rollback_child_reactive_wakeup(
                            &mut state,
                            &pending.admit_req.operation_id,
                            &pending.admit_req.target_agent_id,
                            &pending.drained,
                        );
                    }
                }
                self.settle_parked_outbox_operations(entry);
                entry.changed();
                self.state_changed.notify_waiters();
                Err(ApplicationError::SaveBlocked(err))
            }
        }
    }

    pub(in crate::application) async fn drive_head_outbox(
        &self,
        entry: &Arc<Entry>,
        writer: &Arc<Writer>,
    ) -> Result<(), ApplicationError> {
        let media_snapshot_pending = {
            let mut es = entry.lock();
            let current_rev = es.revision.unwrap_or(0);
            match es.persistence_queue.front_mut() {
                Some(PendingPersistenceOp::Outbox { item, .. }) => {
                    if item.deferred_before_write
                        && item.req.expected_session_revision < current_rev
                    {
                        item.req.expected_session_revision = current_rev;
                    }
                    item.media_snapshot_pending.clone()
                }
                _ => unreachable!("Outbox expected at persistence_queue head"),
            }
        };

        if let Some((vault, media_refs, block_id)) = media_snapshot_pending {
            match saving::io(&self.host, move || {
                vault
                    .snapshot_blobs_for_refs(&media_refs)
                    .map_err(|err| map_outbox_media_error(block_id, err))
            })
            .await
            {
                Ok(blobs) => {
                    let mut es = entry.lock();
                    if let Some(PendingPersistenceOp::Outbox { item, .. }) =
                        es.persistence_queue.front_mut()
                    {
                        if let Some(upd) = &mut item.req.agent_update {
                            upd.media_blobs = blobs;
                        }
                        item.media_snapshot_pending = None;
                    }
                }
                Err(ApplicationError::Store(err)) => {
                    self.fail_head_outbox(entry, err.clone());
                    return Err(ApplicationError::SaveBlocked(err));
                }
                Err(other) => return Err(other),
            }
        }

        let req_clone = {
            let es = entry.lock();
            match es.persistence_queue.front() {
                Some(PendingPersistenceOp::Outbox { item, .. }) => item.req.clone(),
                _ => unreachable!("Outbox expected at persistence_queue head"),
            }
        };
        let w = writer.clone();
        match saving::write_io(&self.host, req_clone.commit_id.clone(), move || {
            w.commit_outbox(&req_clone)
        })
        .await
        {
            Ok(res) => {
                let (settled_op, delivery) = {
                    let mut entry_state = entry.lock();
                    let (item, clear_agent_saving, op_settlement) =
                        match entry_state.persistence_queue.pop_front() {
                            Some(PendingPersistenceOp::Outbox {
                                item,
                                clear_agent_saving,
                                op_settlement,
                            }) => (item, clear_agent_saving, op_settlement),
                            _ => unreachable!("Outbox expected at persistence_queue head"),
                        };
                    entry_state.reflect_writer_revision(res.session_revision);
                    if entry_state.persistence_queue.is_empty()
                        && matches!(
                            entry_state.save,
                            SaveStatus::SaveBlocked { .. } | SaveStatus::Saving { .. }
                        )
                    {
                        entry_state.save = SaveStatus::Saved {
                            revision: res.session_revision,
                            material_version: entry.version(&entry_state),
                        };
                        entry_state.error = None;
                    }
                    let mut state = self.state.lock().expect("coord lock");
                    if let Some(upd) = &item.req.agent_update
                        && let Some(unit) = state.agents.get_mut(&upd.agent_id)
                        && let Some(mat_rev) = res.agent_material_revision
                    {
                        unit.material_revision = mat_rev;
                    }
                    if let Some(agent_id) = &clear_agent_saving
                        && let Some(unit) = state.agents.get_mut(agent_id)
                    {
                        unit.saving = false;
                    }
                    let settled_op = op_settlement.map(|op| {
                        apply_op_settlement_locked(&mut state, *op, res.agent_material_revision)
                    });
                    let delivery = self.stage_inbox_delivery(
                        &entry_state,
                        &mut state,
                        &item.req.new_events,
                        &res.inserted_event_ids,
                    );
                    (settled_op, delivery)
                };
                if let Some(mut settled) = settled_op {
                    self.publish_op_settlement_pre_delivery(&mut settled);
                    self.publish_inbox_delivery(delivery);
                    self.publish_op_settlement_post_delivery(settled);
                } else {
                    self.publish_inbox_delivery(delivery);
                }
                entry.changed();
                self.state_changed.notify_waiters();
                Ok(())
            }
            Err(err) => {
                self.fail_head_outbox(entry, err.clone());
                Err(ApplicationError::SaveBlocked(err))
            }
        }
    }

    fn fail_head_outbox(&self, entry: &Entry, error: Arc<StoreError>) {
        let settled = {
            let mut es = entry.lock();
            let (commit_id, keep_existing_blocker) = match es.persistence_queue.front_mut() {
                Some(PendingPersistenceOp::Outbox { item, .. }) => {
                    let refused_before_write = item.media_snapshot_pending.is_some()
                        || matches!(&*error, StoreError::PendingCommit);
                    let keep_existing_blocker = matches!(&*error, StoreError::PendingCommit);
                    item.deferred_before_write &= refused_before_write;
                    (item.req.commit_id.clone(), keep_existing_blocker)
                }
                _ => unreachable!("Outbox expected at persistence_queue head"),
            };
            if !keep_existing_blocker || !matches!(es.save, SaveStatus::SaveBlocked { .. }) {
                es.save = SaveStatus::SaveBlocked {
                    error: error.clone(),
                    commit_id,
                    material_version: entry.version(&es),
                };
                es.error = Some(ApplicationError::SaveBlocked(error));
            }
            if es.closing == Some(ClosePolicy::Save) {
                es.close_in_flight = false;
            }
            let mut state = self.state.lock().expect("coord lock");
            drain_parked_outbox_settlements_locked(&mut es, &mut state)
        };
        for mut op in settled {
            self.publish_op_settlement_pre_delivery(&mut op);
            self.publish_op_settlement_post_delivery(op);
        }
        entry.changed();
        self.state_changed.notify_waiters();
    }

    pub(in crate::application) fn settle_parked_outbox_operations(&self, entry: &Entry) {
        let settled = {
            let mut es = entry.lock();
            let mut state = self.state.lock().expect("coord lock");
            drain_parked_outbox_settlements_locked(&mut es, &mut state)
        };
        for mut op in settled {
            self.publish_op_settlement_pre_delivery(&mut op);
            self.publish_op_settlement_post_delivery(op);
        }
    }

    fn publish_op_settlement_pre_delivery(&self, settled: &mut AppliedOpSettlement) {
        drop(settled.reclaimed_single_work.take());
        let _ = self
            .background_tasks
            .transition(&settled.operation_id, settled.status);
        self.bus.publish(SessionEvent::BackgroundTaskChanged {
            session_id: self.session_id.clone(),
            task_id: settled.operation_id.clone(),
            kind: BackgroundTaskKind::AgentOperation,
            status: settled.status,
        });
        self.bus.publish(SessionEvent::OperationStateChanged {
            session_id: self.session_id.clone(),
            operation_id: settled.operation_id.clone(),
            target_agent_id: settled.target_agent_id.clone(),
            parent_operation_id: settled.parent_op_id.clone(),
            status: settled.status,
        });
    }

    fn publish_op_settlement_post_delivery(&self, settled: AppliedOpSettlement) {
        for token in settled.cascade_tokens {
            token.cancel();
        }
        self.suppress_events_sync_best_effort(&settled.cascade_suppress_ids);
        if let Some(notify) = settled.op_notify {
            notify.notify_waiters();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn settle_operation(
        &self,
        entry: &Arc<Entry>,
        operation_id: &str,
        target_agent_id: &str,
        parent_agent_id: Option<&str>,
        status: OperationStatus,
        result_text: Option<String>,
        error: Option<String>,
        coalesce_key: Option<String>,
        mut updated_materials: Option<(Context, Vec<HistoryRecordEntry>, SessionUsage)>,
        consumed: ConsumedInboxEvents,
        force_suppress_wake: bool,
    ) {
        let finished_at_ms = tars_kernel::time::current_time_ms();

        // Determine wake policy and prepare NewInboxEvent for the parent agent.
        let new_event = {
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
                || status != OperationStatus::Completed
                || op_suppress
                || parent_dead
                || entry_closing
                || self.shutdown.load(Ordering::SeqCst)
            {
                WakePolicy::SuppressWake
            } else {
                WakePolicy::WakeIfIdle
            };

            if let Some(parent_id) = parent_agent_id {
                let full_text = result_text.as_deref().unwrap_or("");
                let (summary_prefix, truncated) =
                    truncate_utf8_boundary(full_text, DEFAULT_NOTIFICATION_INLINE_MAX_BYTES);
                let payload = AgentNotificationPayload {
                    operation_id: operation_id.to_owned(),
                    agent_id: target_agent_id.to_owned(),
                    agent_name,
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
            }
        };

        let outcome_json = serde_json::to_string(&OperationOutcomeJson {
            error: error.clone(),
        })
        .ok();

        let has_writer = self.persistent && entry.lock().writer.is_some();
        let _writer_guard = if has_writer {
            Some(self.writer_gate.lock().await)
        } else {
            None
        };

        if has_writer {
            let expected_session_revision = entry.lock().revision.unwrap_or(0);
            let (expected_material_revision, media_vault) = {
                let state = self.state.lock().expect("coord lock");
                let unit = state.agents.get(target_agent_id);
                (
                    unit.map_or(0, |u| u.material_revision),
                    unit.map(|u| u.media_vault.clone()),
                )
            };
            let (agent_update, prewrite_media_err, pending_media_snapshot) =
                if let Some((ctx, hist, usage)) = updated_materials.take() {
                    let target_id_owned = target_agent_id.to_owned();
                    let vault_for_io = media_vault.clone();
                    match saving::io(&self.host, move || {
                        let context_json = serde_json::to_string(&ctx).map_err(StoreError::from)?;
                        let history_index_json =
                            serde_json::to_string(&hist).map_err(StoreError::from)?;
                        let wire_usage =
                            tars_store_sqlite::WireSessionUsage::from_session_usage(&usage);
                        let usage_json = (!wire_usage.is_empty())
                            .then(|| serde_json::to_string(&wire_usage))
                            .transpose()
                            .map_err(StoreError::from)?;
                        let media_refs =
                            tars_context::media::collect_context_managed_media_refs(&ctx);
                        let first_block_id = first_media_block_id(&ctx, &media_refs);
                        let blobs_res = if media_refs.is_empty() {
                            Ok(Vec::new())
                        } else if let Some(vault) = &vault_for_io {
                            vault
                                .snapshot_blobs_for_refs(&media_refs)
                                .map_err(|err| map_outbox_media_error(first_block_id, err))
                        } else {
                            Err(map_outbox_media_error(
                                first_block_id,
                                tars_context::media::MediaError::MissingMedia {
                                    reference: media_refs
                                        .iter()
                                        .next()
                                        .cloned()
                                        .unwrap_or_default(),
                                },
                            ))
                        };
                        Ok((
                            (ctx, hist, usage),
                            target_id_owned,
                            context_json,
                            history_index_json,
                            usage_json,
                            media_refs,
                            first_block_id,
                            blobs_res,
                        ))
                    })
                    .await
                    {
                        Ok((
                            restored_triple,
                            agent_id,
                            context_json,
                            history_index_json,
                            usage_json,
                            media_refs,
                            first_block_id,
                            blobs_res,
                        )) => {
                            updated_materials = Some(restored_triple);
                            match blobs_res {
                                Ok(media_blobs) => (
                                    Some(AgentMaterialUpdate {
                                        agent_id,
                                        expected_material_revision,
                                        context_json,
                                        history_index_json,
                                        usage_json,
                                        media_blobs,
                                    }),
                                    None,
                                    None,
                                ),
                                Err(err) => {
                                    let pending = media_vault
                                        .map(|vault| (vault, media_refs, first_block_id));
                                    (
                                        Some(AgentMaterialUpdate {
                                            agent_id,
                                            expected_material_revision,
                                            context_json,
                                            history_index_json,
                                            usage_json,
                                            media_blobs: Vec::new(),
                                        }),
                                        Some(Arc::new(err)),
                                        pending,
                                    )
                                }
                            }
                        }
                        Err(ApplicationError::Store(err)) => (None, Some(err), None),
                        Err(other) => (
                            None,
                            Some(Arc::new(StoreError::InvalidDatabase(other.to_string()))),
                            None,
                        ),
                    }
                } else {
                    (None, None, None)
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

            let settlement = PendingOperationSettlement {
                operation_id: operation_id.to_owned(),
                target_agent_id: target_agent_id.to_owned(),
                status,
                result_text,
                error,
                finished_at_ms,
                updated_materials,
                consumed,
            };

            let should_drive = {
                let mut es = entry.lock();
                let already_blocked = matches!(es.save, SaveStatus::SaveBlocked { .. });
                if let Some(pre_err) = &prewrite_media_err
                    && !already_blocked
                {
                    es.save = SaveStatus::SaveBlocked {
                        error: pre_err.clone(),
                        commit_id: outbox_req.commit_id.clone(),
                        material_version: entry.version(&es),
                    };
                    es.error = Some(ApplicationError::SaveBlocked(pre_err.clone()));
                }
                es.persistence_queue
                    .push_back(PendingPersistenceOp::Outbox {
                        item: QueuedOutbox {
                            req: outbox_req,
                            deferred_before_write: true,
                            media_snapshot_pending: pending_media_snapshot,
                        },
                        clear_agent_saving: None,
                        op_settlement: Some(Box::new(settlement)),
                    });
                !already_blocked && prewrite_media_err.is_none()
            };

            if should_drive {
                let _ = saving::drive_persistence_queue_locked(&self.host, entry).await;
            } else {
                self.settle_parked_outbox_operations(entry);
            }
            drop(_writer_guard);
            entry.changed();
            self.state_changed.notify_waiters();
            self.wakeup_notify.notify_one();
            return;
        }

        // Transient session: synthesize a unique positive local event_id and settle directly.
        let inserted_event_ids: Vec<i64> = if new_event.is_some() {
            vec![self.transient_event_seq.fetch_add(1, Ordering::Relaxed)]
        } else {
            Vec::new()
        };
        let settlement = PendingOperationSettlement {
            operation_id: operation_id.to_owned(),
            target_agent_id: target_agent_id.to_owned(),
            status,
            result_text,
            error,
            finished_at_ms,
            updated_materials,
            consumed,
        };
        let (mut settled, delivery) = {
            let entry_state = entry.lock();
            let mut state = self.state.lock().expect("coord lock");
            let settled = apply_op_settlement_locked(&mut state, settlement, None);
            let delivery = self.stage_inbox_delivery(
                &entry_state,
                &mut state,
                new_event.as_slice(),
                &inserted_event_ids,
            );
            (settled, delivery)
        };
        self.publish_op_settlement_pre_delivery(&mut settled);
        self.publish_inbox_delivery(delivery);
        self.publish_op_settlement_post_delivery(settled);
        self.state_changed.notify_waiters();
        self.wakeup_notify.notify_one();
    }

    pub(super) fn suppress_events_sync_best_effort(&self, source_ids: &[String]) {
        let sources: Vec<_> = source_ids
            .iter()
            .map(|id| (EventSourceKind::AgentOperation, id.clone()))
            .collect();
        self.suppress_inbox_sources_sync_best_effort(&sources);
    }

    pub(super) fn suppress_inbox_sources_sync_best_effort(&self, sources: &[InboxEventSource]) {
        if !self.persistent || sources.is_empty() {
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
        let sources = sources.to_vec();
        let gate = self.writer_gate.clone();
        let host = self.host.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(async move {
                let _g = gate.lock().await;
                let _ = saving::io(&host, move || {
                    for (kind, id) in &sources {
                        let _ = writer.suppress_pending_wakeups_for_source(*kind, id);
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

fn drain_parked_outbox_settlements_locked(
    entry_state: &mut crate::application::entry::State,
    coord_state: &mut CoordinatorState,
) -> Vec<AppliedOpSettlement> {
    let mut settled = Vec::new();
    for op in &mut entry_state.persistence_queue {
        if let PendingPersistenceOp::Outbox {
            clear_agent_saving,
            op_settlement,
            ..
        } = op
        {
            if let Some(agent_id) = clear_agent_saving.take()
                && let Some(unit) = coord_state.agents.get_mut(&agent_id)
            {
                unit.saving = false;
            }
            if let Some(settlement) = op_settlement.take() {
                settled.push(apply_op_settlement_locked(coord_state, *settlement, None));
            }
        }
    }
    settled
}

fn apply_op_settlement_locked(
    state: &mut CoordinatorState,
    settlement: PendingOperationSettlement,
    new_material_revision: Option<u64>,
) -> AppliedOpSettlement {
    let mut reclaimed_single_work = None;
    if let Some(unit) = state.agents.get_mut(&settlement.target_agent_id) {
        let has_updated_materials = settlement.updated_materials.is_some();
        if let Some((ctx, hist, usage)) = settlement.updated_materials {
            unit.context = ctx;
            unit.history = hist;
            unit.usage = usage;
            unit.generation = unit.generation.saturating_add(1);
            unit.wakeup_repair_blocked_gen = None;
        }
        if let Some(mat_rev) = new_material_revision {
            unit.material_revision = mat_rev;
        }
        if unit.active_operation_id.as_deref() == Some(settlement.operation_id.as_str()) {
            unit.active_operation_id = None;
        }
        unit.active_work = None;
        unit.saving = false;
        if has_updated_materials {
            remove_consumed_from_pending(&mut unit.pending_events, &settlement.consumed);
        }
        if unit.descriptor.interaction == tars_execution::events::AgentInteraction::SingleWork {
            reclaimed_single_work = Some(unit.release_runtime());
        }
    }

    let mut op_notify = None;
    let mut parent_op_id = None;
    if let Some(op) = state.operations.get_mut(&settlement.operation_id) {
        if !op.status.is_terminal() {
            op.status = settlement.status;
            op.output = OperationOutput::Resident(settlement.result_text);
            op.error = settlement.error;
            op.finished_at_ms = Some(settlement.finished_at_ms);
        }
        op_notify = op.runtime.take().map(|runtime| runtime.completion_notify);
        parent_op_id = op.parent_operation_id.clone();
    }

    // Child cascade (AC07).
    let (cascade_tokens, cascade_suppress_ids) = if settlement.status == OperationStatus::Completed
    {
        collect_normal_completion_cascade(
            &mut state.operations,
            &mut state.agents,
            &settlement.operation_id,
        )
    } else {
        let subtree = collect_operation_subtree(&state.operations, &settlement.operation_id);
        let mut tokens = Vec::new();
        for id in &subtree {
            if id == &settlement.operation_id {
                continue;
            }
            if let Some(child_op) = state.operations.get_mut(id) {
                child_op.suppress_wake = true;
                if let Some(runtime) = &child_op.runtime {
                    tokens.push(runtime.cancel_token.clone());
                }
            }
        }
        suppress_in_memory_events_for_sources(&mut state.agents, &subtree);
        (tokens, subtree)
    };

    state.active_tasks.remove(&settlement.operation_id);
    AppliedOpSettlement {
        operation_id: settlement.operation_id,
        target_agent_id: settlement.target_agent_id,
        parent_op_id,
        status: settlement.status,
        reclaimed_single_work,
        cascade_tokens,
        cascade_suppress_ids,
        op_notify,
    }
}

fn map_outbox_media_error(
    block_id: causa::kernel::BlockId,
    err: tars_context::media::MediaError,
) -> StoreError {
    let kind = match &err {
        tars_context::media::MediaError::MissingMedia { .. } => std::io::ErrorKind::NotFound,
        _ => std::io::ErrorKind::InvalidData,
    };
    StoreError::References(Arc::new(
        crate::material::MaterialError::ReferenceUnavailable {
            block_id,
            source: std::io::Error::new(kind, err.to_string()),
        },
    ))
}

fn first_media_block_id(
    context: &Context,
    refs: &std::collections::BTreeSet<String>,
) -> causa::kernel::BlockId {
    for block in context.blocks() {
        match block.content() {
            causa::kernel::BlockContent::Message { parts, .. } => {
                if parts.iter().any(|part| {
                    matches!(part, causa::kernel::ContentPart::Media(m) if refs.contains(&m.reference))
                }) {
                    return block.id();
                }
            }
            causa::kernel::BlockContent::ToolResult(result) => {
                if result.media.iter().any(|m| refs.contains(&m.reference)) {
                    return block.id();
                }
            }
            causa::kernel::BlockContent::ToolCall(_)
            | causa::kernel::BlockContent::ToolChange(_) => {}
        }
    }
    causa::kernel::BlockId::new(uuid::Uuid::nil())
}
