use super::delivery::InboxEventSource;
use super::fingerprint::*;
use super::state::*;
use crate::application::entry::Entry;
use crate::application::saving;
use crate::application::types::*;
use crate::compact::HistoryRecordEntry;
use crate::events::{
    AgentNotificationPayload, BackgroundTaskKind, ConsumedInboxEvents,
    DEFAULT_NOTIFICATION_INLINE_MAX_BYTES, EventPriority, EventSourceKind, NewInboxEvent,
    OperationExecutionMode, OperationStatus, SessionEvent, WakePolicy, truncate_utf8_boundary,
};
use crate::store::{
    AdmitOperationOutcome, AgentMaterialUpdate, OperationTerminalUpdate, OutboxCommitRequest,
    StoreError,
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
        let _writer_guard = self.writer_gate.lock().await;
        let Some(writer) = entry.lock().writer.clone() else {
            return Ok(());
        };
        if entry.lock().closing == Some(ClosePolicy::DiscardLocal) {
            return Err(ApplicationError::Closing);
        }
        self.recover_abandoned_admission(entry, &writer).await?;
        loop {
            let next_admit = {
                let mut state = self.state.lock().expect("coord lock");
                state.pending_admits.pop_front()
            };
            if let Some(pending) = next_admit {
                let w = writer.clone();
                let req_clone = pending.admit_req.clone();
                match saving::write_io(&self.host, req_clone.commit_id.clone(), move || {
                    w.admit_operation(&req_clone)
                })
                .await
                {
                    Ok(AdmitOperationOutcome::Admitted {
                        session_revision, ..
                    }) => {
                        entry.lock().reflect_writer_revision(session_revision);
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
                    Err(err) => {
                        let retain_admit = writer.pending_kind()
                            == crate::store::PendingWriterKind::Admit
                            || matches!(
                                &*err,
                                StoreError::CommitOutcomeUnknown { .. } | StoreError::Poisoned
                            );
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
                }
            }

            // Read entry revision BEFORE acquiring Coordinator::state to preserve
            // the global Entry::state -> Coordinator::state lock ordering.
            let current_rev = entry.lock().revision.unwrap_or(0);
            let mut next_item = {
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
            if let Some((vault, media_refs, block_id)) = next_item.media_snapshot_pending.clone() {
                match saving::io(&self.host, move || {
                    vault
                        .snapshot_blobs_for_refs(&media_refs)
                        .map_err(|err| map_outbox_media_error(block_id, err))
                })
                .await
                {
                    Ok(blobs) => {
                        if let Some(upd) = &mut next_item.req.agent_update {
                            upd.media_blobs = blobs;
                        }
                        next_item.media_snapshot_pending = None;
                    }
                    Err(ApplicationError::Store(err)) => {
                        self.block_outbox(entry, next_item, err.clone(), true);
                        return Err(ApplicationError::SaveBlocked(err));
                    }
                    Err(other) => return Err(other),
                }
            }
            let w = writer.clone();
            let req_clone = next_item.req.clone();
            match saving::write_io(&self.host, req_clone.commit_id.clone(), move || {
                w.commit_outbox(&req_clone)
            })
            .await
            {
                Ok(res) => {
                    let delivery = {
                        let mut entry_state = entry.lock();
                        entry_state.reflect_writer_revision(res.session_revision);
                        let mut state = self.state.lock().expect("coord lock");
                        if let Some(upd) = &next_item.req.agent_update
                            && let Some(unit) = state.agents.get_mut(&upd.agent_id)
                            && let Some(mat_rev) = res.agent_material_revision
                        {
                            unit.material_revision = mat_rev;
                        }
                        self.stage_inbox_delivery(
                            &entry_state,
                            &mut state,
                            &next_item.req.new_events,
                            &res.inserted_event_ids,
                        )
                    };
                    self.publish_inbox_delivery(delivery);
                }
                Err(err) => {
                    self.block_outbox(entry, next_item, err.clone(), true);
                    return Err(ApplicationError::SaveBlocked(err));
                }
            }
        }
    }

    pub(super) fn block_outbox(
        &self,
        entry: &Entry,
        mut item: QueuedOutbox,
        error: Arc<StoreError>,
        retrying: bool,
    ) {
        let refused_before_write =
            item.media_snapshot_pending.is_some() || matches!(&*error, StoreError::PendingCommit);
        let keep_existing_blocker = matches!(&*error, StoreError::PendingCommit);
        item.deferred_before_write &= refused_before_write;
        let mut es = entry.lock();
        if !keep_existing_blocker || !matches!(es.save, SaveStatus::SaveBlocked { .. }) {
            es.save = SaveStatus::SaveBlocked {
                error: error.clone(),
                commit_id: item.req.commit_id.clone(),
                material_version: entry.version(&es),
            };
            es.error = Some(ApplicationError::SaveBlocked(error.clone()));
        }
        let mut state = self.state.lock().expect("coord lock");
        if !keep_existing_blocker || state.save_blocked.is_none() {
            state.save_blocked = Some(error);
        }
        if retrying {
            state.pending_outboxes.push_front(item);
        } else {
            state.pending_outboxes.push_back(item);
        }
        drop(state);
        drop(es);
        entry.changed();
        self.state_changed.notify_waiters();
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
        mut updated_materials: Option<(Context, Vec<HistoryRecordEntry>, SessionUsage)>,
        consumed: ConsumedInboxEvents,
        force_suppress_wake: bool,
    ) {
        let finished_at_ms = crate::time::current_time_ms();

        // Determine wake policy and prepare NewInboxEvent if Background.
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
                || execution_mode == OperationExecutionMode::Sync
            {
                WakePolicy::SuppressWake
            } else {
                WakePolicy::WakeIfIdle
            };

            if execution_mode == OperationExecutionMode::Background
                && let Some(parent_id) = parent_agent_id
            {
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

        let mut inserted_event_ids = Vec::new();
        let mut new_material_revision: Option<u64> = None;

        let writer_for_outbox = if self.persistent {
            entry.lock().writer.clone()
        } else {
            None
        };
        let _writer_guard = if writer_for_outbox.is_some() {
            Some(self.writer_gate.lock().await)
        } else {
            None
        };
        if let Some(writer) = writer_for_outbox {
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
                        let wire_usage = crate::store::WireSessionUsage::from_session_usage(&usage);
                        let usage_json = (!wire_usage.is_empty())
                            .then(|| serde_json::to_string(&wire_usage))
                            .transpose()
                            .map_err(StoreError::from)?;
                        let media_refs = crate::media::collect_context_managed_media_refs(&ctx);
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
                                crate::media::MediaError::MissingMedia {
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

            if let Some(pre_err) = prewrite_media_err {
                self.block_outbox(
                    entry,
                    QueuedOutbox {
                        req: outbox_req,
                        deferred_before_write: true,
                        media_snapshot_pending: pending_media_snapshot,
                    },
                    pre_err,
                    false,
                );
            } else {
                let w = writer.clone();
                let req_clone = outbox_req.clone();
                match saving::write_io(&self.host, req_clone.commit_id.clone(), move || {
                    w.commit_outbox(&req_clone)
                })
                .await
                {
                    Ok(out) => {
                        entry.lock().reflect_writer_revision(out.session_revision);
                        new_material_revision = out.agent_material_revision;
                        inserted_event_ids = out.inserted_event_ids;
                    }
                    Err(store_err) => {
                        self.block_outbox(
                            entry,
                            QueuedOutbox {
                                req: outbox_req,
                                deferred_before_write: true,
                                media_snapshot_pending: None,
                            },
                            store_err,
                            false,
                        );
                    }
                }
            }
        } else if new_event.is_some() {
            // Transient session: synthesize a unique positive local event_id.
            inserted_event_ids.push(self.transient_event_seq.fetch_add(1, Ordering::Relaxed));
        }

        // Update in-memory agent & operation state, push parent inbox event, and collect child cascade.
        let mut reclaimed_single_work = None;
        let (cascade_tokens, cascade_suppress_ids, op_notify, parent_op_id, delivery) = {
            let entry_state = entry.lock();
            let mut state = self.state.lock().expect("coord lock");
            if let Some(unit) = state.agents.get_mut(target_agent_id) {
                let has_updated_materials = updated_materials.is_some();
                if let Some((ctx, hist, usage)) = updated_materials {
                    unit.context = ctx;
                    unit.history = hist;
                    unit.usage = usage;
                    unit.generation = unit.generation.saturating_add(1);
                    unit.wakeup_repair_blocked_gen = None;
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
                if unit.descriptor.interaction == crate::events::AgentInteraction::SingleWork {
                    reclaimed_single_work = Some(unit.release_runtime());
                }
            }

            let mut op_notify = None;
            let mut parent_op_id = None;
            if let Some(op) = state.operations.get_mut(operation_id) {
                if !op.status.is_terminal() {
                    op.status = status;
                    op.output = OperationOutput::Resident(result_text);
                    op.error = error;
                    op.finished_at_ms = Some(finished_at_ms);
                }
                op_notify = op.runtime.take().map(|runtime| runtime.completion_notify);
                parent_op_id = op.parent_operation_id.clone();
            }

            // Child cascade (AC07).
            let (cascade_tokens, cascade_suppress_ids) = if status == OperationStatus::Completed {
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
                        if let Some(runtime) = &child_op.runtime {
                            tokens.push(runtime.cancel_token.clone());
                        }
                    }
                }
                suppress_in_memory_events_for_sources(&mut state.agents, &subtree);
                (tokens, subtree)
            };
            let delivery = self.stage_inbox_delivery(
                &entry_state,
                &mut state,
                new_event.as_slice(),
                &inserted_event_ids,
            );

            state.active_tasks.remove(operation_id);
            (
                cascade_tokens,
                cascade_suppress_ids,
                op_notify,
                parent_op_id,
                delivery,
            )
        };
        drop(reclaimed_single_work);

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
        self.publish_inbox_delivery(delivery);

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

fn map_outbox_media_error(
    block_id: causa::kernel::BlockId,
    err: crate::media::MediaError,
) -> StoreError {
    let kind = match &err {
        crate::media::MediaError::MissingMedia { .. } => std::io::ErrorKind::NotFound,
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
