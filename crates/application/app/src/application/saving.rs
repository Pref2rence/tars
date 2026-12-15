mod references;

use super::entry::{Entry, PendingPersistenceOp, State};
use super::host::HostInner;
use super::types::*;
use std::sync::Arc;
use tars_store_sqlite::{CommitResolution, PreparedCommit, StoredSessionSnapshot};

pub(in crate::application) use references::check_blocks_artifact_references;
use references::prepare_references;

/// Running compaction values and history index for the next snapshot.
pub(super) fn compaction_record(
    entry: &Entry,
    state: &State,
) -> (
    Option<bool>,
    Option<u8>,
    Vec<tars_context::compact::HistoryRecordEntry>,
) {
    let Some(runtime) = entry
        .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.compaction()))
        .flatten()
    else {
        return (None, None, Vec::new());
    };
    let history = runtime.entries();
    let Some(definition) = state.definition.as_ref() else {
        return (None, None, history);
    };
    let (auto_compact, compact_threshold) = runtime.record_overrides(definition);
    (auto_compact, compact_threshold, history)
}

/// Title and last-activity time for the next snapshot over `context`. Any queued
/// commit in the unified persistence queue acts as a monotonic timestamp floor.
pub(super) fn next_metadata(
    state: &State,
    context: &causa::kernel::Context,
) -> (Option<String>, u64) {
    let floor = state.max_queued_updated_at_ms();
    let (derived_title, updated_at_ms) = state.saved.next(context, floor);
    let title = match &state.desired_title {
        Some(explicit) => explicit.clone(),
        None => derived_title,
    };
    (title, updated_at_ms)
}

pub(super) fn build_record(
    entry: &Entry,
    state: &State,
    context: causa::kernel::Context,
) -> Result<StoredSessionSnapshot, ApplicationError> {
    let (current_mode, usage, prompt_anchor) = entry
        .with_root_unit(|unit| {
            (
                unit.permissions.as_ref().map(|p| p.get().0),
                unit.engine.as_ref().map(|e| e.session_usage()),
                unit.resources
                    .as_ref()
                    .and_then(|r| r.prompt_usage_anchor()),
            )
        })
        .unwrap_or((None, None, None));
    let (auto_compact, compact_threshold, history) = compaction_record(entry, state);
    let model_override = entry.current_model_override(state);
    let reasoning_effort_override = entry.reasoning_effort_record_override(state);
    let (title, updated_at_ms) = next_metadata(state, &context);
    let record = StoredSessionSnapshot::new_with_compaction(
        entry.target.conversation_id.as_str().to_owned(),
        uuid::Uuid::now_v7().to_string(),
        state.revision,
        state.definition.clone().expect("assembled definition"),
        context,
        current_mode,
        auto_compact,
        compact_threshold,
        history,
        usage,
        title,
        updated_at_ms,
    )?
    .with_prompt_anchor(prompt_anchor)
    .with_model_override(model_override)?
    .with_reasoning_effort(reasoning_effort_override)?;
    Ok(record)
}

pub(super) fn prepare(entry: &Entry, state: &mut State) -> Result<(), ApplicationError> {
    let context = entry
        .with_root_unit_mut(|unit| {
            unit.with_context(|context| {
                entry.cloned_snapshot();
                context.clone()
            })
        })
        .ok_or(ApplicationError::InstanceGone)??;
    let record = build_record(entry, state, context)?;
    let commit = Arc::new(PreparedCommit::new(state.revision, record)?);
    let consumed = entry
        .coordinator
        .get()
        .map(|coord| coord.entry_inbox().take_consumed())
        .unwrap_or_default();
    state.enqueue_root_snapshot(commit, consumed);
    let version = entry.version(state);
    match &mut state.save {
        SaveStatus::SaveBlocked {
            material_version, ..
        } => {
            *material_version = version;
        }
        _ => {
            state.save_requested = true;
            state.save = SaveStatus::Dirty {
                base_revision: state.revision,
                material_version: version,
            };
        }
    }
    Ok(())
}

/// Drain the unified ordered persistence queue under `entry.writer_gate` (supervisor entrypoint).
pub(in crate::application) async fn save(host: &Arc<HostInner>, entry: &Arc<Entry>) {
    let _writer_guard = entry.writer_gate.lock().await;
    let _ = drive_persistence_queue_locked(host, entry).await;
    drop(_writer_guard);
    entry.changed();
    if let Some(coord) = entry.coordinator.get() {
        coord.state_changed.notify_waiters();
        coord.wakeup_notify.notify_one();
    }
}

/// Explicit `ManagedSession::retry_save` entrypoint draining the unified FIFO queue.
pub(super) async fn retry_persistence_queue(entry: &Arc<Entry>) -> Result<(), ApplicationError> {
    let host = {
        let state = entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if let Some(fault) = &state.fault {
            return Err(fault.clone());
        }
        if state.closing == Some(ClosePolicy::DiscardLocal) {
            return Err(ApplicationError::Closing);
        }
        if !state.persistent {
            return Ok(());
        }
        entry
            .coordinator
            .get()
            .map(|c| c.host.clone())
            .ok_or(ApplicationError::Saving)?
    };
    let _writer_guard = entry.writer_gate.lock().await;
    {
        let mut state = entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if let Some(fault) = &state.fault {
            return Err(fault.clone());
        }
        if state.closing == Some(ClosePolicy::DiscardLocal) {
            return Err(ApplicationError::Closing);
        }
        if state.persistence_queue.is_empty()
            && matches!(state.save, SaveStatus::SaveBlocked { .. })
        {
            if entry.has_uncommitted_metadata_or_settings(&state)
                && !entry.root_is_saving_work()
                && entry.root_active_work().is_none()
                && (state.lifecycle == Lifecycle::Open || state.closing == Some(ClosePolicy::Save))
            {
                state.error = None;
                if let Some(rev) = state.revision {
                    state.save = SaveStatus::Saved {
                        revision: rev,
                        material_version: entry.version(&state),
                    };
                }
                prepare(entry, &mut state)?;
                if state.closing.is_some() {
                    state.close_in_flight = true;
                }
            } else {
                if let Some(rev) = state.revision {
                    state.save = SaveStatus::Saved {
                        revision: rev,
                        material_version: entry.version(&state),
                    };
                } else {
                    state.save = SaveStatus::NotTracked;
                }
                state.error = None;
                if state.closing.is_some() {
                    state.close_in_flight = true;
                    entry.wake.notify_one();
                }
            }
        }
    }
    let res = drive_persistence_queue_locked(&host, entry).await;
    if res.is_ok() {
        let mut state = entry.lock();
        if state.closing.is_some() && !state.close_in_flight {
            state.close_in_flight = true;
            entry.wake.notify_one();
        }
    }
    drop(_writer_guard);
    entry.changed();
    if let Some(coord) = entry.coordinator.get() {
        coord.state_changed.notify_waiters();
        coord.wakeup_notify.notify_one();
    }
    res
}

struct InFlightSaveGuard<'a>(&'a Entry);

impl Drop for InFlightSaveGuard<'_> {
    fn drop(&mut self) {
        self.0.lock().save_in_flight = false;
    }
}

/// Drain `Entry::State.persistence_queue` in strict FIFO order while caller holds `entry.writer_gate`.
pub(in crate::application) async fn drive_persistence_queue_locked(
    host: &Arc<HostInner>,
    entry: &Arc<Entry>,
) -> Result<(), ApplicationError> {
    loop {
        enum NextHead {
            Empty,
            AbortClosing,
            Root,
            AbandonedAdmit(
                Arc<tars_store_sqlite::Writer>,
                tars_store_sqlite::AdmitOperationRequest,
            ),
            ReactiveAdmit(
                Arc<tars_store_sqlite::Writer>,
                tars_store_sqlite::AdmitOperationRequest,
            ),
            Outbox(Arc<tars_store_sqlite::Writer>),
        }

        let head = {
            let mut state = entry.lock();
            state.save_requested = false;
            if let Some(fault) = &state.fault {
                return Err(fault.clone());
            }
            if state.lifecycle == Lifecycle::Faulted {
                return Err(state
                    .error
                    .clone()
                    .unwrap_or_else(|| ApplicationError::Faulted("session is faulted".into())));
            }
            if state.closing == Some(ClosePolicy::DiscardLocal) {
                NextHead::AbortClosing
            } else if !state.persistent || state.writer.is_none() {
                NextHead::Empty
            } else {
                let writer = state.writer.clone().expect("persistent writer");
                match state.persistence_queue.front() {
                    None => NextHead::Empty,
                    Some(PendingPersistenceOp::RootSnapshot(_)) => NextHead::Root,
                    Some(PendingPersistenceOp::AbandonedAdmit(req)) => {
                        NextHead::AbandonedAdmit(writer, req.clone())
                    }
                    Some(PendingPersistenceOp::ReactiveAdmit(pending)) => {
                        NextHead::ReactiveAdmit(writer, pending.admit_req.clone())
                    }
                    Some(PendingPersistenceOp::Outbox { .. }) => NextHead::Outbox(writer),
                }
            }
        };

        match head {
            NextHead::AbortClosing => return Err(ApplicationError::Closing),
            NextHead::Empty => {
                let mut state = entry.lock();
                if state.persistent
                    && !entry.root_is_saving_work()
                    && entry.root_active_work().is_none()
                    && state.closing != Some(ClosePolicy::DiscardLocal)
                    && !matches!(state.save, SaveStatus::SaveBlocked { .. })
                    && entry.has_uncommitted_metadata_or_settings(&state)
                {
                    if let Err(error) = prepare(entry, &mut state) {
                        state.lifecycle = Lifecycle::Faulted;
                        state.error = Some(error.clone());
                        state.fault = Some(error.clone());
                        return Err(error);
                    }
                    continue;
                }
                return Ok(());
            }
            NextHead::Root => {
                let _in_flight = InFlightSaveGuard(entry);
                drive_head_root_snapshot(host, entry).await?;
            }
            NextHead::AbandonedAdmit(writer, req) => {
                entry.lock().save_in_flight = true;
                let _in_flight = InFlightSaveGuard(entry);
                let Some(coord) = entry.coordinator.get() else {
                    return Err(ApplicationError::InstanceGone);
                };
                coord
                    .drive_head_abandoned_admission(entry, &writer, req)
                    .await?;
            }
            NextHead::ReactiveAdmit(writer, req) => {
                entry.lock().save_in_flight = true;
                let _in_flight = InFlightSaveGuard(entry);
                let Some(coord) = entry.coordinator.get() else {
                    return Err(ApplicationError::InstanceGone);
                };
                coord
                    .drive_head_reactive_admission(entry, &writer, req)
                    .await?;
            }
            NextHead::Outbox(writer) => {
                entry.lock().save_in_flight = true;
                let _in_flight = InFlightSaveGuard(entry);
                let Some(coord) = entry.coordinator.get() else {
                    return Err(ApplicationError::InstanceGone);
                };
                coord.drive_head_outbox(entry, &writer).await?;
            }
        }
    }
}

async fn drive_head_root_snapshot(
    host: &Arc<HostInner>,
    entry: &Arc<Entry>,
) -> Result<(), ApplicationError> {
    let (
        writer,
        pending,
        consumed,
        pending_checkpoints,
        attempted,
        history_store,
        entry_agent_id,
        media_vault,
    ) = {
        let mut state = entry.lock();
        state.save_in_flight = true;
        let current_revision = state.revision;
        let (attempted, pending, consumed) = match state.persistence_queue.front_mut() {
            Some(PendingPersistenceOp::RootSnapshot(root)) => {
                let attempted = root.attempted;
                root.attempted = true;
                if !attempted && root.commit.expected_revision != current_revision {
                    let mut updated_record = root.commit.record.clone();
                    updated_record.revision = current_revision.map_or(1, |r| r.saturating_add(1));
                    if let Ok(rebuilt) = PreparedCommit::new(current_revision, updated_record) {
                        root.commit = Arc::new(rebuilt);
                    }
                }
                (attempted, root.commit.clone(), root.consumed.clone())
            }
            _ => unreachable!("RootSnapshot expected at persistence_queue head"),
        };
        let pending_checkpoints = state.pending_checkpoints.clone();
        state.save = SaveStatus::Saving {
            commit_id: pending.record.last_commit_id.clone(),
            base_revision: pending.expected_revision,
            material_version: entry.version(&state),
        };
        entry.changed();
        let history_store = entry
            .with_root_unit(|unit| unit.effective_history_store())
            .flatten();
        (
            state.writer.clone().expect("persistent writer"),
            pending,
            consumed,
            pending_checkpoints,
            attempted,
            history_store,
            entry.target.conversation_id.as_str().to_owned(),
            entry.media_vault.clone(),
        )
    };
    let committed_checkpoint_ids: Vec<String> = pending_checkpoints
        .iter()
        .map(|cp| cp.checkpoint.checkpoint_id.clone())
        .collect();
    // Both the supervisor and blocking closure own the writer. Dropping a wait
    // cannot release the OS lock while serialization/replacement may still run.
    let commit_id = pending.record.last_commit_id.clone();
    let result = write_io(host, commit_id, move || {
        if attempted {
            match writer.resolve_commit(&pending)? {
                CommitResolution::Applied(record) => return Ok(Ok(*record)),
                CommitResolution::NotApplied => {}
            }
        }
        let media_blobs =
            match prepare_references(&pending.record, history_store.as_deref(), &media_vault) {
                Ok(blobs) => blobs,
                Err(error) => return Ok(Err(error)),
            };
        writer
            .commit_with_consumed_events_media_and_checkpoints(
                &pending,
                &entry_agent_id,
                &consumed.delivered_ids,
                &consumed.dropped_ids,
                &media_blobs,
                &pending_checkpoints,
            )
            .map(Ok)
    })
    .await;
    let (result, reached_writer) = match result {
        Ok(Ok(record)) => (Ok(record), true),
        Ok(Err(error)) => (Err(Arc::new(error)), attempted),
        Err(error) => (Err(error), true),
    };
    let mut just_opened = false;
    let mut sync_after_save = None;
    let mut ret = Ok(());
    {
        let mut state = entry.lock();
        state.save_in_flight = false;
        match result {
            Ok(record) => {
                let was_initialized = state.initialized;
                state.revision = Some(record.revision);
                state.saved = tars_store_sqlite::RecordMetadata::of(&record);
                let initial_mode = state
                    .definition
                    .as_ref()
                    .map(tars_kernel::definition::SessionDefinition::initial_permission_mode)
                    .unwrap_or(tars_kernel::policy::PermissionMode::Ask);
                state.saved_effective_mode = Some(record.permission_mode.unwrap_or(initial_mode));
                if let Some(definition) = &state.definition {
                    let effective_def =
                        definition.with_model_override(record.model_override.as_ref());
                    let comp = (
                        record.auto_compact.unwrap_or(definition.auto_compact),
                        record
                            .compact_threshold
                            .unwrap_or(definition.compact_threshold),
                    );
                    let effort = record
                        .reasoning_effort
                        .clone()
                        .or_else(|| effective_def.reasoning_effort.clone());
                    state.saved_compaction_settings = Some(comp);
                    state.saved_reasoning_effort = Some(effort);
                    state.saved_model_override = Some(record.model_override.clone());
                }
                let committed_consumed = match state.persistence_queue.pop_front() {
                    Some(PendingPersistenceOp::RootSnapshot(root)) => root.consumed,
                    _ => unreachable!("RootSnapshot expected at persistence_queue head"),
                };
                if !committed_checkpoint_ids.is_empty() {
                    state.pending_checkpoints.retain(|cp| {
                        !committed_checkpoint_ids.contains(&cp.checkpoint.checkpoint_id)
                    });
                }
                if state.persistence_queue.is_empty() {
                    state.save = SaveStatus::Saved {
                        revision: record.revision,
                        material_version: entry.version(&state),
                    };
                    state.error = None;
                }
                state.initialized = true;
                if state.closing.is_none() {
                    state.lifecycle = Lifecycle::Open;
                    if !was_initialized {
                        just_opened = true;
                    }
                }
                sync_after_save = Some((Some(record.revision), committed_consumed));
                entry.with_root_unit_mut(|unit| {
                    unit.material_revision = record.revision;
                    unit.saving = false;
                });
            }
            Err(error) => {
                let pending_commit_id = match state.persistence_queue.front_mut() {
                    Some(PendingPersistenceOp::RootSnapshot(root)) => {
                        // Preflight failures can retry without resolving a write that never started.
                        // A different pending writer operation also refused a new root write.
                        root.attempted = attempted
                            || (reached_writer
                                && !matches!(
                                    &*error,
                                    tars_store_sqlite::StoreError::PendingCommit
                                ));
                        root.commit.record.last_commit_id.clone()
                    }
                    _ => unreachable!("RootSnapshot expected at persistence_queue head"),
                };
                state.save = SaveStatus::SaveBlocked {
                    error: error.clone(),
                    commit_id: pending_commit_id,
                    material_version: entry.version(&state),
                };
                state.error = Some(ApplicationError::SaveBlocked(error.clone()));
                if state.closing == Some(ClosePolicy::Save) {
                    state.close_in_flight = false;
                } else if !state.initialized {
                    state.lifecycle = Lifecycle::InitializationBlocked;
                }
                ret = Err(ApplicationError::SaveBlocked(error));
            }
        }
    }
    if let Some((rev, committed_consumed)) = sync_after_save
        && let Some(coord) = entry.coordinator.get()
    {
        coord.note_entry_save_completed(rev, &committed_consumed);
        if just_opened {
            coord.publish_lifecycle(Lifecycle::Open);
        }
    }
    if ret.is_err()
        && let Some(coord) = entry.coordinator.get()
    {
        coord.settle_parked_outbox_operations(entry);
    }
    entry.changed();
    ret
}

pub(super) async fn write_io<T: Send + 'static>(
    host: &Arc<HostInner>,
    commit_id: String,
    operation: impl FnOnce() -> Result<T, tars_store_sqlite::StoreError> + Send + 'static,
) -> Result<T, Arc<tars_store_sqlite::StoreError>> {
    match io(host, operation).await {
        Ok(reply) => Ok(reply),
        Err(ApplicationError::Store(error)) => Err(error),
        Err(error) => Err(Arc::new(
            tars_store_sqlite::StoreError::CommitOutcomeUnknown {
                commit_id,
                reason: error.to_string(),
            },
        )),
    }
}

pub(super) async fn io<T: Send + 'static>(
    host: &Arc<HostInner>,
    operation: impl FnOnce() -> Result<T, tars_store_sqlite::StoreError> + Send + 'static,
) -> Result<T, ApplicationError> {
    io_semaphore(&host.io, operation).await
}

pub(super) async fn io_semaphore<T: Send + 'static, E: Into<ApplicationError> + Send + 'static>(
    semaphore: &Arc<tokio::sync::Semaphore>,
    operation: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<T, ApplicationError> {
    let permit = semaphore
        .clone()
        .acquire_owned()
        .await
        .expect("host semaphore remains open");
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    })
    .await
    .map_err(|error| ApplicationError::Faulted(format!("storage task failed: {error}")))?
    .map_err(Into::into)
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::application::coordinator::QueuedOutbox;
    use crate::application::tests::support::definition;
    use causa::kernel::Context;
    use std::collections::BTreeMap;
    use tars_execution::events::ConsumedInboxEvents;
    use tars_execution::session::ConversationId;
    use tars_store_sqlite::OutboxCommitRequest;
    use tokio::sync::Semaphore;

    fn test_entry() -> Entry {
        let id = uuid::Uuid::now_v7().to_string();
        Entry::new(
            SessionTarget {
                host: uuid::Uuid::now_v7(),
                generation: uuid::Uuid::now_v7(),
                conversation_id: ConversationId::from(id),
            },
            None,
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            None,
            Arc::new(Semaphore::new(2)),
            BTreeMap::new(),
        )
    }

    fn root_commit(session_id: &str, commit_id: &str, updated_at_ms: u64) -> Arc<PreparedCommit> {
        let snap = StoredSessionSnapshot::new(
            session_id.to_owned(),
            commit_id.to_owned(),
            None,
            definition(),
            Context::new(),
            None,
            None,
            updated_at_ms,
        )
        .unwrap();
        Arc::new(PreparedCommit::new(None, snap).unwrap())
    }

    #[test]
    fn unified_persistence_queue_preserves_fifo_order_and_coalesces_unattempted_tail_root() {
        let entry = test_entry();
        let sid = entry.target.conversation_id.as_str().to_owned();
        let mut state = entry.lock();

        // 1. Outbox queued first stays ahead of subsequent root snapshot.
        state
            .persistence_queue
            .push_back(PendingPersistenceOp::Outbox {
                item: QueuedOutbox {
                    req: OutboxCommitRequest {
                        commit_id: "outbox-1".into(),
                        expected_session_revision: 1,
                        updated_at_ms: 1_500,
                        agent_update: None,
                        operation_update: None,
                        new_events: Vec::new(),
                        delivered_event_ids: Vec::new(),
                        dropped_event_ids: Vec::new(),
                    },
                    deferred_before_write: true,
                    media_snapshot_pending: None,
                },
                clear_agent_saving: None,
                op_settlement: None,
            });

        let root_id_1 = uuid::Uuid::now_v7().to_string();
        let root_id_2 = uuid::Uuid::now_v7().to_string();
        let mut c1 = ConsumedInboxEvents::default();
        c1.delivered_ids.push(10);
        state.enqueue_root_snapshot(root_commit(&sid, &root_id_1, 1_600), c1);
        assert_eq!(state.persistence_queue.len(), 2);

        // 2. Unattempted trailing RootSnapshot coalesces commit + consumed IDs in place.
        let mut c2 = ConsumedInboxEvents::default();
        c2.dropped_ids.push(20);
        state.enqueue_root_snapshot(root_commit(&sid, &root_id_2, 1_700), c2);
        assert_eq!(state.persistence_queue.len(), 2);
        assert_eq!(state.max_queued_updated_at_ms(), 1_700);
        assert!(matches!(
            &state.persistence_queue[0],
            PendingPersistenceOp::Outbox { item, .. } if item.req.commit_id == "outbox-1"
        ));
        match &state.persistence_queue[1] {
            PendingPersistenceOp::RootSnapshot(root) => {
                assert_eq!(root.commit.record.last_commit_id, root_id_2);
                assert_eq!(root.consumed.delivered_ids, vec![10]);
                assert_eq!(root.consumed.dropped_ids, vec![20]);
            }
            _ => panic!("expected coalesced trailing RootSnapshot"),
        }
    }
}
