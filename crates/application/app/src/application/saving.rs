use super::entry::{Entry, State};
use super::host::HostInner;
use super::types::*;
use std::sync::Arc;
use tars_store_sqlite::{CommitResolution, PendingWriterKind, PreparedCommit, SavedSessionRecord};

pub(super) async fn root_precedes_coordinator(entry: &Entry) -> bool {
    let _writer_guard = entry.writer_gate.lock().await;
    let state = entry.lock();
    if state.pending.is_none() {
        return false;
    }
    let writer_pending = state
        .writer
        .as_ref()
        .map_or(PendingWriterKind::None, |writer| writer.pending_kind());
    root_goes_first(writer_pending, state.pending_attempted)
}

fn root_goes_first(writer_pending: PendingWriterKind, root_attempted: bool) -> bool {
    match writer_pending {
        PendingWriterKind::RootCommit => true,
        PendingWriterKind::Admit | PendingWriterKind::Outbox => false,
        PendingWriterKind::None => root_attempted,
    }
}

/// Running compaction values and history index for the next record.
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

/// Title and last-activity time for the next record over `context`. A
/// prepared commit it replaces may already be stored, so its time is a floor.
pub(super) fn next_metadata(
    state: &State,
    context: &causa::kernel::Context,
) -> (Option<String>, u64) {
    let floor = state
        .pending
        .as_ref()
        .map_or(0, |pending| pending.record.updated_at_ms);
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
) -> Result<SavedSessionRecord, ApplicationError> {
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
    let record = SavedSessionRecord::new_with_compaction(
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
    state.pending = Some(Arc::new(PreparedCommit::new(state.revision, record)?));
    if let Some(coord) = entry.coordinator.get() {
        let taken = coord.entry_inbox().take_consumed();
        state
            .pending_consumed
            .delivered_ids
            .extend(taken.delivered_ids);
        state.pending_consumed.dropped_ids.extend(taken.dropped_ids);
    }
    state.save_requested = true;
    state.pending_attempted = false;
    let coord_blocked = entry.coordinator.get().and_then(|c| c.save_blocked_error());
    if let Some(blocked_err) = coord_blocked {
        let commit_id = match &state.save {
            SaveStatus::SaveBlocked { commit_id, .. } => commit_id.clone(),
            _ => state
                .pending
                .as_ref()
                .map(|p| p.record.last_commit_id.clone())
                .unwrap_or_default(),
        };
        state.save = SaveStatus::SaveBlocked {
            error: blocked_err.clone(),
            commit_id,
            material_version: entry.version(state),
        };
        state.error = Some(ApplicationError::SaveBlocked(blocked_err));
    } else {
        state.save = SaveStatus::Dirty {
            base_revision: state.revision,
            material_version: entry.version(state),
        };
    }
    Ok(())
}

pub(super) async fn save(host: &Arc<HostInner>, entry: &Arc<Entry>) {
    let _writer_guard = entry.writer_gate.lock().await;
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
        state.save_requested = false;
        state.save_in_flight = true;
        let attempted = state.pending_attempted;
        state.pending_attempted = true;
        let mut pending = state.pending.clone().expect("pending save");
        if !attempted && pending.expected_revision != state.revision {
            let mut updated_record = pending.record.clone();
            updated_record.revision = state.revision.map_or(1, |r| r.saturating_add(1));
            if let Ok(rebuilt) = PreparedCommit::new(state.revision, updated_record) {
                pending = Arc::new(rebuilt);
                state.pending = Some(pending.clone());
            }
        }
        let consumed = state.pending_consumed.clone();
        let pending_checkpoints = state.pending_checkpoints.clone();
        if entry
            .coordinator
            .get()
            .and_then(|c| c.save_blocked_error())
            .is_none()
        {
            state.save = SaveStatus::Saving {
                commit_id: pending.record.last_commit_id.clone(),
                base_revision: pending.expected_revision,
                material_version: entry.version(&state),
            };
        }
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
                state.pending = None;
                if !committed_checkpoint_ids.is_empty() {
                    state.pending_checkpoints.retain(|cp| {
                        !committed_checkpoint_ids.contains(&cp.checkpoint.checkpoint_id)
                    });
                }
                let committed_consumed = std::mem::take(&mut state.pending_consumed);
                state.save_requested = false;
                let coord_blocked = entry.coordinator.get().and_then(|c| c.save_blocked_error());
                if let Some(blocked_err) = coord_blocked {
                    let commit_id = match &state.save {
                        SaveStatus::SaveBlocked { commit_id, .. } => commit_id.clone(),
                        _ => record.last_commit_id.clone(),
                    };
                    state.save = SaveStatus::SaveBlocked {
                        error: blocked_err.clone(),
                        commit_id,
                        material_version: entry.version(&state),
                    };
                    state.error = Some(ApplicationError::SaveBlocked(blocked_err));
                } else {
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
                if state.persistent
                    && !entry.root_is_saving_work()
                    && entry.root_active_work().is_none()
                    && state.closing != Some(ClosePolicy::DiscardLocal)
                    && entry.has_uncommitted_metadata_or_settings(&state)
                {
                    if let Err(error) = prepare(entry, &mut state) {
                        state.lifecycle = Lifecycle::Faulted;
                        state.error = Some(error);
                        state.fault = state.error.clone();
                    } else {
                        entry.wake.notify_one();
                    }
                }
            }
            Err(error) => {
                let pending_commit_id = state
                    .pending
                    .as_ref()
                    .expect("failed save retained")
                    .record
                    .last_commit_id
                    .clone();
                // Preflight failures can retry without resolving a write that never started.
                // A different pending writer operation also refused a new root write.
                state.pending_attempted = attempted
                    || (reached_writer
                        && !matches!(&*error, tars_store_sqlite::StoreError::PendingCommit));
                state.save = SaveStatus::SaveBlocked {
                    error: error.clone(),
                    commit_id: pending_commit_id,
                    material_version: entry.version(&state),
                };
                state.error = Some(ApplicationError::SaveBlocked(error));
                if state.closing == Some(ClosePolicy::Save) {
                    state.close_in_flight = false;
                } else if !state.initialized {
                    state.lifecycle = Lifecycle::InitializationBlocked;
                }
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
    drop(_writer_guard);
    entry.changed();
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

fn prepare_references(
    record: &SavedSessionRecord,
    history: Option<&dyn tars_context::ports::HistoryArchiveRepository>,
    media_vault: &tars_context::media::MediaVault,
) -> Result<Vec<tars_context::media::ManagedMediaBlob>, tars_store_sqlite::StoreError> {
    check_artifact_references(record, history, Some(media_vault))?;
    let media_refs = tars_context::media::collect_context_managed_media_refs(&record.context);
    media_vault
        .snapshot_blobs_for_refs(&media_refs)
        .map_err(|err| {
            let block_id = first_block_for_media_refs(&record.context, &media_refs);
            tars_store_sqlite::StoreError::References(Arc::new(
                crate::material::MaterialError::ReferenceUnavailable {
                    block_id,
                    source: std::io::Error::new(std::io::ErrorKind::NotFound, err.to_string()),
                },
            ))
        })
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

/// Deep check of the record's history, spilled artifact, and media references before
/// it is written: history references must name a record in the record's own
/// index whose file still exists and holds that original block; spilled artifact
/// references (`artifact:<id>`) must exist and be readable in SQLite `artifacts`;
/// managed `media:sha256:<64hex>` references must be present in `media_vault`.
/// Runs on the blocking pool.
fn check_artifact_references(
    record: &SavedSessionRecord,
    history: Option<&dyn tars_context::ports::HistoryArchiveRepository>,
    media_vault: Option<&tars_context::media::MediaVault>,
) -> Result<(), tars_store_sqlite::StoreError> {
    check_blocks_artifact_references(
        record.context.blocks(),
        &record.history,
        history,
        media_vault,
    )
}

pub(in crate::application) fn check_blocks_artifact_references(
    blocks: &[causa::kernel::ContextBlock],
    history_index: &[tars_context::compact::HistoryRecordEntry],
    history: Option<&dyn tars_context::ports::HistoryArchiveRepository>,
    media_vault: Option<&tars_context::media::MediaVault>,
) -> Result<(), tars_store_sqlite::StoreError> {
    let check_media = |block_id: causa::kernel::BlockId,
                       media: &causa::kernel::MediaRef|
     -> Result<(), tars_store_sqlite::StoreError> {
        let refused = |source: std::io::Error| {
            tars_store_sqlite::StoreError::References(Arc::new(
                crate::material::MaterialError::ReferenceUnavailable { block_id, source },
            ))
        };
        tars_context::media::validate_managed_media_ref(media).map_err(|err| {
            refused(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                err.to_string(),
            ))
        })?;
        if tars_context::media::is_managed_media_ref(&media.reference) {
            if let Some(vault) = media_vault
                && !vault.contains(&media.reference)
            {
                return Err(refused(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("missing managed media blob {}", media.reference),
                )));
            }
            return Ok(());
        }
        if let Ok(artifact_id) = tars_kernel::ids::parse_spilled_artifact_id(&media.reference) {
            let history = history.ok_or_else(|| {
                refused(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "media artifact reference {}: this session keeps no artifact store",
                        media.reference
                    ),
                ))
            })?;
            history
                .verify_spilled_artifact(artifact_id)
                .map_err(|error| match error {
                    tars_context::ports::ContextStoreError::NotFound(msg) => {
                        refused(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("media artifact reference {}: {msg}", media.reference),
                        ))
                    }
                    tars_context::ports::ContextStoreError::Io(kind) => {
                        refused(std::io::Error::other(format!(
                            "media artifact reference {}: {kind}",
                            media.reference
                        )))
                    }
                    other => refused(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("media artifact reference {}: {other}", media.reference),
                    )),
                })?;
        }
        Ok(())
    };

    for block in blocks {
        match block.content() {
            causa::kernel::BlockContent::Message { parts, .. } => {
                for part in parts {
                    if let causa::kernel::ContentPart::Media(media) = part {
                        check_media(block.id(), media)?;
                    }
                }
            }
            causa::kernel::BlockContent::ToolResult(result) => {
                for media in &result.media {
                    check_media(block.id(), media)?;
                }
                let Some(artifact) = &result.output.artifact else {
                    continue;
                };
                let refused = |source: std::io::Error| {
                    tars_store_sqlite::StoreError::References(Arc::new(
                        crate::material::MaterialError::ReferenceUnavailable {
                            block_id: block.id(),
                            source,
                        },
                    ))
                };
                let invalid = |reason: String| {
                    refused(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("history artifact reference {}: {reason}", artifact.id),
                    ))
                };
                if artifact
                    .id
                    .starts_with(tars_kernel::ids::ARTIFACT_ID_PREFIX)
                {
                    let artifact_id = tars_kernel::ids::parse_spilled_artifact_id(&artifact.id)
                        .map_err(|reason| invalid(reason.into()))?;
                    let history = history.ok_or_else(|| {
                        invalid("this session keeps no artifact directory".into())
                    })?;
                    history
                        .verify_spilled_artifact(artifact_id)
                        .map_err(|error| match error {
                            tars_context::ports::ContextStoreError::NotFound(msg) => {
                                refused(std::io::Error::new(
                                    std::io::ErrorKind::NotFound,
                                    format!("artifact reference {}: {msg}", artifact.id),
                                ))
                            }
                            tars_context::ports::ContextStoreError::Io(kind) => {
                                refused(std::io::Error::other(format!(
                                    "artifact reference {}: {kind}",
                                    artifact.id
                                )))
                            }
                            other => invalid(other.to_string()),
                        })?;
                    continue;
                }
                let (record_id, block_id) = tars_kernel::ids::parse_artifact_id(&artifact.id)
                    .map_err(|reason| invalid(reason.into()))?;
                if !history_index
                    .iter()
                    .any(|entry| entry.record_id == record_id)
                {
                    return Err(invalid(
                        "the record is not in this session's history index".into(),
                    ));
                }
                let history = history
                    .ok_or_else(|| invalid("this session keeps no history records".into()))?;
                history
                    .verify_artifact_reference(record_id, block_id)
                    .map_err(|error| match error {
                        tars_context::ports::ContextStoreError::NotFound(msg) => {
                            refused(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                format!("history artifact reference {}: {msg}", artifact.id),
                            ))
                        }
                        tars_context::ports::ContextStoreError::Io(kind) => {
                            refused(std::io::Error::other(format!(
                                "history artifact reference {}: {kind}",
                                artifact.id
                            )))
                        }
                        other => invalid(other.to_string()),
                    })?;
            }
            causa::kernel::BlockContent::ToolCall(_)
            | causa::kernel::BlockContent::ToolChange(_) => {}
        }
    }
    Ok(())
}

fn first_block_for_media_refs(
    context: &causa::kernel::Context,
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
            causa::kernel::BlockContent::ToolCall(_) | causa::kernel::BlockContent::ToolChange(_) => {}
        }
    }
    causa::kernel::BlockId::new(uuid::Uuid::nil())
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn sc05_retained_writer_operation_defines_recovery_order() {
        let cases = [
            (PendingWriterKind::None, false, false),
            (PendingWriterKind::None, true, true),
            (PendingWriterKind::RootCommit, false, true),
            (PendingWriterKind::RootCommit, true, true),
            (PendingWriterKind::Admit, false, false),
            (PendingWriterKind::Admit, true, false),
            (PendingWriterKind::Outbox, false, false),
            (PendingWriterKind::Outbox, true, false),
        ];
        for (writer, root_attempted, root_first) in cases {
            assert_eq!(
                root_goes_first(writer, root_attempted),
                root_first,
                "{writer:?} {root_attempted}"
            );
        }
    }
}
