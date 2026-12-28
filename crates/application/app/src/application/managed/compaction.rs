use super::super::coordinator::CoordinatorError;
use super::super::entry::Entry;
use super::super::repair;
use super::super::saving;
use super::super::types::*;
use super::ManagedSession;
use causa::kernel::{CallControl, CancellationToken, ContextBlock};
use std::sync::Arc;
use tars_context::compact::{CompactionOutcome, CompactionRuntime, HistoryRecordEntry};
use tars_execution::session::WorkRef;
use tars_execution::usage::{SessionUsage, WorkUsage};

impl ManagedSession {
    /// Current effective `reasoning_effort` for this session.
    ///
    /// Returns the active runtime override when set, otherwise falls back to the
    /// frozen `SessionDefinition.reasoning_effort`. Returns `None` if unset or closed.
    pub fn reasoning_effort(&self) -> Option<String> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return None;
        }
        self.entry
            .with_root_unit(|unit| unit.engine.as_ref().map(|_| ()))
            .flatten()?;
        self.entry.current_reasoning_effort(&state)
    }

    /// Enabled standard thinking/reasoning effort levels for the active model.
    ///
    /// Returns all standard levels (`["low", "medium", "high", "xhigh", "max"]`)
    /// when unrestricted, or the configured subset (including empty when disabled).
    pub fn enabled_reasoning_efforts(&self) -> Vec<String> {
        let state = self.entry.lock();
        let restricted = self
            .entry
            .effective_definition(&state)
            .and_then(|def| def.enabled_reasoning_efforts);
        tars_kernel::definition::canonical_reasoning_efforts(restricted.as_deref())
    }

    /// Configured subset of thinking/reasoning effort levels for the active model,
    /// or `None` when unrestricted.
    pub fn restricted_reasoning_efforts(&self) -> Option<Vec<String>> {
        let state = self.entry.lock();
        self.entry
            .effective_definition(&state)
            .and_then(|def| def.enabled_reasoning_efforts)
    }

    /// Explicitly configured input modalities for the active model in canonical
    /// order (`["text", "image", "audio", "pdf"]`), or `None` when unrestricted.
    pub fn input_modalities(&self) -> Option<Vec<String>> {
        let state = self.entry.lock();
        self.entry
            .effective_definition(&state)
            .and_then(|def| def.input_modalities)
    }

    /// Whether the active model accepts `modality` (`None` preserves unrestricted behavior).
    pub fn supports_input_modality(&self, modality: &str) -> bool {
        let modalities = self.input_modalities();
        tars_kernel::definition::supports_input_modality(modalities.as_deref(), modality)
    }

    /// Replace or reset the running `reasoning_effort` override for this session.
    ///
    /// Passing `None` clears the runtime override and restores the frozen
    /// `SessionDefinition.reasoning_effort`. Passing `Some(value)` trims and
    /// validates `value` (including checking the active model's enabled effort
    /// list when restricted), rejecting invalid input with
    /// [`tars_kernel::definition::DefinitionError::InvalidReasoningEffort`] or
    /// [`tars_kernel::definition::DefinitionError::UnsupportedReasoningEffort`].
    /// When the effective effort changes on an idle persistent session, a save is initiated.
    pub fn set_reasoning_effort(
        &self,
        effort: Option<String>,
    ) -> Result<Option<String>, ApplicationError> {
        let mut state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        if state.forking > 0 {
            return Err(ApplicationError::ForkNotReady(
                "session is currently being forked".into(),
            ));
        }
        let effective_def = self
            .entry
            .effective_definition(&state)
            .ok_or(ApplicationError::InstanceGone)?;
        let normalized_input = match effort {
            Some(raw) => Some(tars_kernel::definition::validate_effort_for_model(
                &raw,
                effective_def.enabled_reasoning_efforts.as_deref(),
            )?),
            None => None,
        };
        let def_effort = effective_def.reasoning_effort;
        let slot = self
            .entry
            .with_root_unit(|unit| {
                unit.resources
                    .as_ref()
                    .map(|r| r.reasoning_effort_override())
            })
            .flatten()
            .ok_or(ApplicationError::InstanceGone)?;
        let prev_effective = self.entry.current_reasoning_effort(&state);
        let next_override = match normalized_input {
            Some(val) if Some(val.as_str()) != def_effort.as_deref() => Some(val),
            _ => None,
        };
        *slot.write().expect("reasoning_effort lock") = next_override;
        let new_effective = self.entry.current_reasoning_effort(&state);
        if prev_effective != new_effective
            && state.persistent
            && !self.entry.root_is_saving_work()
            && self.entry.root_active_work().is_none()
            && !state.has_pending_root_snapshot()
            && !state.compacting
            && !matches!(state.save, SaveStatus::SaveBlocked { .. })
            && state.lifecycle == Lifecycle::Open
        {
            saving::prepare(&self.entry, &mut state)?;
            self.entry.notify();
        }
        Ok(new_effective)
    }

    /// Replace the running automatic-compaction switch.
    ///
    /// Every new session starts from the frozen definition's value; the running
    /// value is stored only when it differs, and changing it in an idle
    /// persistent session starts a save.
    pub fn set_auto_compact(&self, enabled: bool) -> Result<(), ApplicationError> {
        self.update_compaction_settings(|runtime| {
            if runtime.settings().0 == enabled {
                return false;
            }
            runtime.set_auto_compact(enabled);
            true
        })
    }

    /// Replace the running trigger percentage; the supported range is 10..=95.
    pub fn set_compact_threshold(&self, threshold: u8) -> Result<(), ApplicationError> {
        if !(tars_kernel::definition::MIN_COMPACT_THRESHOLD
            ..=tars_kernel::definition::MAX_COMPACT_THRESHOLD)
            .contains(&threshold)
        {
            return Err(tars_kernel::definition::DefinitionError::InvalidCompactThreshold.into());
        }
        self.update_compaction_settings(|runtime| {
            if runtime.settings().1 == threshold {
                return false;
            }
            runtime.set_threshold(threshold);
            true
        })
    }

    fn update_compaction_settings(
        &self,
        apply: impl FnOnce(&CompactionRuntime) -> bool,
    ) -> Result<(), ApplicationError> {
        let mut state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        if state.forking > 0 {
            return Err(ApplicationError::ForkNotReady(
                "session is currently being forked".into(),
            ));
        }
        let runtime = self
            .entry
            .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.compaction()))
            .flatten()
            .ok_or(ApplicationError::CompactionUnavailable)?;
        if !apply(&runtime) {
            return Ok(());
        }
        if state.persistent
            && !self.entry.root_is_saving_work()
            && self.entry.root_active_work().is_none()
            && !state.has_pending_root_snapshot()
            && !state.compacting
            && !matches!(state.save, SaveStatus::SaveBlocked { .. })
            && state.lifecycle == Lifecycle::Open
        {
            saving::prepare(&self.entry, &mut state)?;
            self.entry.notify();
        }
        Ok(())
    }

    /// Current request-size estimate for the status display.
    ///
    /// The estimate combines the last upstream prompt size with the material
    /// added since that request. Returns `None` for a session without
    /// compaction history or after it closed.
    pub fn context_usage(&self) -> Option<ContextUsage> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return None;
        }
        self.entry
            .with_root_unit_mut(|unit| {
                let runtime = unit.resources.as_ref()?.compaction()?;
                let bytes = unit
                    .with_context(|context| {
                        self.entry.cloned_snapshot();
                        tars_context::compact::estimate::context_bytes(context)
                    })
                    .ok()?;
                let (auto_compact, compact_threshold) = runtime.settings();
                Some(ContextUsage {
                    estimate_tokens: runtime.usage().estimate(bytes),
                    context_window: runtime.window(),
                    auto_compact,
                    compact_threshold,
                })
            })
            .flatten()
    }

    /// Detailed category-by-category token breakdown for `/context`.
    ///
    /// Returns [`ApplicationError::Closed`] after close, [`ApplicationError::Closing`]
    /// while closing, [`ApplicationError::InstanceGone`] if the engine is absent, and
    /// `ApplicationError::Session(SessionError::Busy { .. })` while a turn is active.
    pub fn context_breakdown(
        &self,
    ) -> Result<tars_context::compact::ContextBreakdown, ApplicationError> {
        let state = self.entry.lock();
        match state.lifecycle {
            Lifecycle::Closed => return Err(ApplicationError::Closed),
            Lifecycle::Closing => return Err(ApplicationError::Closing),
            Lifecycle::Faulted => {
                return Err(state
                    .error
                    .clone()
                    .unwrap_or_else(|| ApplicationError::Faulted("worker lost materials".into())));
            }
            Lifecycle::Failed => {
                return Err(state
                    .error
                    .clone()
                    .unwrap_or(ApplicationError::InstanceGone));
            }
            Lifecycle::Opening | Lifecycle::InitializationBlocked => {
                return Err(ApplicationError::Saving);
            }
            Lifecycle::Open => {}
        }
        let definition = self
            .entry
            .effective_definition(&state)
            .ok_or(ApplicationError::InstanceGone)?;
        self.entry
            .with_root_unit_mut(|unit| {
                if unit.engine.is_none() {
                    return Err(ApplicationError::InstanceGone);
                }
                let runtime = unit.resources.as_ref().and_then(|r| r.compaction());
                let (upstream_anchor, context_window, auto_compact, compact_threshold) =
                    if let Some(runtime) = &runtime {
                        let (auto_compact, compact_threshold) = runtime.settings();
                        (
                            runtime.usage().snapshot_anchor(),
                            runtime.window(),
                            auto_compact,
                            compact_threshold,
                        )
                    } else {
                        (
                            None,
                            definition.context_window,
                            definition.auto_compact,
                            definition.compact_threshold,
                        )
                    };
                let breakdown = unit.with_context(|context| {
                    self.entry.cloned_snapshot();
                    tars_context::compact::estimate_context_breakdown(
                        context,
                        upstream_anchor,
                        context_window,
                        auto_compact,
                        compact_threshold,
                    )
                })?;
                Ok::<_, ApplicationError>(breakdown)
            })
            .ok_or(ApplicationError::InstanceGone)?
    }

    /// Cumulative model usage across this open session instance.
    ///
    /// Returns `None` after the session is closed.
    pub fn session_usage(&self) -> Option<SessionUsage> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return None;
        }
        let handle = self.entry.root_handle()?;
        Some(handle.session_usage())
    }

    /// Usage statistics for a specific retained work.
    ///
    /// Returns `None` if the work is unknown, already released when the
    /// retained-work sheet reached capacity, or after the session has closed.
    pub fn work_usage(&self, work: &WorkRef) -> Option<WorkUsage> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return None;
        }
        let handle = self.entry.root_handle()?;
        handle.work_usage(work)
    }

    /// Index of the rewrite records, in creation order.
    pub fn history(&self) -> Vec<HistoryRecordEntry> {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| unit.history_entries())
            .unwrap_or_default()
    }

    /// Read one history rewrite record for display; the current Context never includes it.
    pub fn read_history_record(
        &self,
        record_id: &str,
    ) -> Result<tars_context::compact::HistoryRecord, ApplicationError> {
        let (history, cached) = {
            let _state = self.entry.lock();
            let runtime = self
                .entry
                .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.compaction()))
                .flatten()
                .ok_or(ApplicationError::CompactionUnavailable)?;
            let history = runtime
                .artifact_reader()
                .ok_or(ApplicationError::CompactionUnavailable)?;
            let cached = runtime.get_written_record(record_id);
            (history, cached)
        };
        if let Some(record) = cached {
            return Ok((*record).clone());
        }
        history.read_record(record_id).map_err(|error| {
            ApplicationError::Store(Arc::new(
                tars_store_sqlite::history::context_error_to_store(error),
            ))
        })
    }

    /// Artifact store backed by this session's rewrite records and `.artifacts/` directory.
    #[cfg(test)]
    pub(crate) fn artifacts(&self) -> Option<tars_context::compact::HistoryArtifacts> {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| {
                unit.resources
                    .as_ref()
                    .and_then(|r| r.compaction())
                    .and_then(|runtime| runtime.artifacts())
            })
            .flatten()
    }

    /// Read the UTF-8 text of one spilled tool-output artifact (`artifact:<id>` or `<id>`) for display.
    pub fn read_spilled_artifact(&self, id: &str) -> Result<String, ApplicationError> {
        let artifact_id = id.strip_prefix("artifact:").unwrap_or(id).to_owned();
        let history = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            let runtime = self
                .entry
                .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.compaction()))
                .flatten()
                .ok_or(ApplicationError::CompactionUnavailable)?;
            runtime
                .history()
                .ok_or(ApplicationError::CompactionUnavailable)?
        };
        let bytes = history
            .read_spilled_artifact(&artifact_id, None)
            .map_err(|error| {
                ApplicationError::Store(Arc::new(
                    tars_store_sqlite::history::context_error_to_store(error),
                ))
            })?;
        String::from_utf8(bytes).map_err(|_| {
            ApplicationError::Store(Arc::new(tars_store_sqlite::StoreError::InvalidHistory(
                format!("artifact {id} is not valid UTF-8 text"),
            )))
        })
    }

    /// Read the UTF-8 text of one tool-output artifact (`artifact:<id>` or
    /// `<record id>/<block id>`) for display.
    pub fn read_artifact(&self, id: &str) -> Result<String, ApplicationError> {
        let artifacts = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            let runtime = self
                .entry
                .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.compaction()))
                .flatten()
                .ok_or(ApplicationError::CompactionUnavailable)?;
            runtime
                .artifacts()
                .ok_or(ApplicationError::CompactionUnavailable)?
        };
        let bytes = artifacts.read_blocking(id, None).map_err(|error| {
            ApplicationError::Store(Arc::new(
                tars_store_sqlite::history::context_error_to_store(error),
            ))
        })?;
        String::from_utf8(bytes).map_err(|_| {
            ApplicationError::Store(Arc::new(tars_store_sqlite::StoreError::InvalidHistory(
                format!("artifact {id} is not valid UTF-8 text"),
            )))
        })
    }

    /// Override the compaction runtime's wall-clock source for deterministic tests.
    #[cfg(test)]
    pub(crate) fn set_compaction_clock_for_test(&self, clock: Arc<dyn Fn() -> u64 + Send + Sync>) {
        let _state = self.entry.lock();
        if let Some(runtime) = self
            .entry
            .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.compaction()))
            .flatten()
        {
            runtime.set_clock(clock);
        }
    }

    /// History rewrite records written by this session in this process.
    pub fn written_history_records(&self) -> Vec<Arc<tars_context::compact::HistoryRecord>> {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| {
                unit.resources
                    .as_ref()
                    .and_then(|r| r.compaction())
                    .map(|runtime| runtime.written_records())
            })
            .flatten()
            .unwrap_or_default()
    }

    /// Number of record files this session has read.
    #[cfg(test)]
    pub(crate) fn record_reads(&self) -> usize {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| {
                unit.resources
                    .as_ref()
                    .and_then(|r| r.compaction())
                    .and_then(|runtime| runtime.history())
                    .map(|history| history.read_count())
            })
            .flatten()
            .unwrap_or(0)
    }

    /// Number of spilled artifact files this session has read.
    #[cfg(test)]
    pub(crate) fn artifact_reads(&self) -> usize {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| {
                unit.resources
                    .as_ref()
                    .and_then(|r| r.compaction())
                    .and_then(|runtime| runtime.history())
                    .map(|history| history.artifact_read_count())
            })
            .flatten()
            .unwrap_or(0)
    }

    /// Expand the current Context into the full conversation.
    ///
    /// Record files are read only for the inserted runs the expansion reaches;
    /// with `last_n` only the newest N blocks are produced. Unreadable records
    /// are reported in the result, not as an error.
    pub fn expanded_conversation(
        &self,
        last_n: Option<usize>,
    ) -> Result<tars_context::compact::ExpandedConversation, ApplicationError> {
        let snapshot = self.read_materials()?;
        let history = {
            let _state = self.entry.lock();
            self.entry
                .with_root_unit(|unit| unit.effective_history_store())
                .flatten()
        };
        Ok(expand_snapshot_with_history(
            snapshot.context.blocks(),
            &snapshot.history,
            last_n,
            history.as_deref(),
        ))
    }

    /// Expand the current Context of one agent (`agent_id`) in this open session
    /// into its full conversation.
    ///
    /// When `agent_id` matches the root entry agent
    /// (`self.target().conversation_id().as_str()`), this delegates to
    /// [`Self::expanded_conversation`]. For a child agent, it snapshots the idle
    /// child agent's Context and history index and reads any referenced rewrite
    /// records on the host's blocking storage pool so async callers never block
    /// the executor.
    pub async fn expanded_agent_conversation(
        &self,
        agent_id: &str,
        last_n: Option<usize>,
    ) -> Result<tars_context::compact::ExpandedConversation, ApplicationError> {
        if agent_id == self.entry.target.conversation_id.as_str() {
            let session = self.clone();
            return saving::io_semaphore(&self.entry.io, move || {
                session.expanded_conversation(last_n)
            })
            .await;
        }
        let coord = self
            .coordinator()
            .map_err(map_coordinator_error_for_history)?
            .clone();
        let io = self.entry.io.clone();
        let agent_id = agent_id.to_owned();
        saving::io_semaphore(&io, move || {
            let (snapshot, history_store) = coord
                .read_agent_materials_with_history(&agent_id)
                .map_err(map_coordinator_error_for_history)?;
            Ok::<_, ApplicationError>(expand_snapshot_with_history(
                snapshot.context.blocks(),
                &snapshot.history,
                last_n,
                history_store.as_deref(),
            ))
        })
        .await
    }

    /// Replace the current materials with a model-written brief and save it.
    ///
    /// When the brief chain is then over its budget it is merged too, as a
    /// second record.
    ///
    /// Refused while the session is busy or being saved, and while interrupted
    /// material still needs repair. A dropped future releases the compaction
    /// barrier; a record file written before the save failed is cleaned up on the next open.
    pub async fn compact(&self) -> Result<CompactionOutcome, ApplicationError> {
        let (runtime, version, context, pending_spilled_check) = {
            let mut state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing {
                return Err(ApplicationError::Closing);
            }
            self.entry.new_mutation(&state)?;
            let (runtime, context, pending_spilled_check) = self
                .entry
                .with_root_unit_mut(|unit| {
                    let runtime = unit
                        .resources
                        .as_ref()
                        .and_then(|r| r.compaction())
                        .ok_or(ApplicationError::CompactionUnavailable)?;
                    let history = unit.history_entries();
                    let artifacts = runtime.artifact_reader();
                    let check = unit.with_context(|context| {
                        self.entry.cloned_snapshot();
                        repair::PendingAdmissionCheck::prepare(
                            context,
                            &history,
                            artifacts,
                            Some(&self.entry.media_vault),
                        )
                    })?;
                    let deferred = if check.has_spilled_checks() {
                        if check.has_immediate_failure() {
                            // Even when spilled checks exist, reject structural/vault issues
                            // immediately without spawning a blocking task.
                            let empty_check = unit.with_context(|context| {
                                repair::PendingAdmissionCheck::prepare(
                                    context,
                                    &history,
                                    None,
                                    Some(&self.entry.media_vault),
                                )
                            })?;
                            if empty_check.has_immediate_failure()
                                && !empty_check.has_spilled_checks()
                            {
                                empty_check.finish()?;
                            }
                        }
                        Some(check)
                    } else {
                        check.finish()?;
                        None
                    };
                    let context = unit.with_context(|context| context.clone())?;
                    Ok::<_, ApplicationError>((runtime, context, deferred))
                })
                .ok_or(ApplicationError::InstanceGone)??;
            let version = self.entry.version(&state);
            state.compacting = true;
            self.entry.changed();
            (runtime, version, context, pending_spilled_check)
        };
        let guard = CompactingGuard { entry: &self.entry };
        if let Some(check) = pending_spilled_check {
            saving::io_semaphore(&self.entry.io, move || check.finish()).await?;
        }
        let control = CallControl::new(CancellationToken::new(), None);
        let rewrite = match runtime.manual_plan(&context, &control).await {
            Ok(rewrite) => rewrite,
            Err(reason) => {
                return Err(ApplicationError::Compaction(reason.name().to_owned()));
            }
        };
        let merge = runtime
            .manual_merge_plan(&rewrite, &context, &control)
            .await;
        let mut state = self.entry.lock();
        if state.lifecycle != Lifecycle::Open || state.closing.is_some() {
            return Err(if state.lifecycle == Lifecycle::Closed {
                ApplicationError::Closed
            } else {
                ApplicationError::Closing
            });
        }
        if self.entry.version(&state) != version {
            return Err(ApplicationError::StaleMaterial);
        }
        let (trigger, estimate_before, mut estimate_after) = (
            rewrite.trigger,
            rewrite.estimate_before,
            rewrite.estimate_after,
        );
        let mut candidate = context;
        let record = match runtime.commit_rewrite(&mut candidate, rewrite) {
            Ok(entry) => entry,
            Err(reason) => {
                return Err(ApplicationError::Compaction(reason.name().to_owned()));
            }
        };
        // A merge that cannot be committed leaves the summary on its own.
        let merged = merge.and_then(|merge| {
            let after = merge.estimate_after;
            let entry = runtime.commit_rewrite(&mut candidate, merge).ok()?;
            estimate_after = after;
            Some(entry)
        });
        let brief = tars_context::compact::segment::chain_briefs(candidate.blocks())
            .last()
            .map(|block| block.id())
            .expect("a committed summary leaves a brief in the chain");
        if let Err(error) = self.commit_materials(&mut state, candidate) {
            if let Some(merged) = &merged {
                runtime.rollback_record(&merged.record_id);
            }
            runtime.rollback_record(&record.record_id);
            return Err(error);
        }
        if let Some(reminder) = self
            .entry
            .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.reminder_runtime()))
            .flatten()
        {
            reminder.note_full_compaction();
        }
        drop(state);
        drop(guard);
        Ok(CompactionOutcome {
            trigger,
            estimate_before,
            estimate_after,
            record,
            merged,
            brief,
        })
    }

    /// Forget a terminal record after its associated persistence barrier is handled.
    pub fn forget(&self, work: &WorkRef) -> Result<(), ApplicationError> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if self.entry.root_active_work().as_ref() == Some(work) || self.entry.root_is_saving_work()
        {
            return Err(ApplicationError::SavePending);
        }
        self.entry
            .with_root_unit_mut(|unit| {
                unit.engine
                    .as_mut()
                    .ok_or(ApplicationError::InstanceGone)?
                    .forget(work)
                    .map_err(ApplicationError::from)
            })
            .ok_or(ApplicationError::InstanceGone)??;
        Ok(())
    }
}

/// Clears the compaction barrier even when the caller drops the future.
struct CompactingGuard<'a> {
    entry: &'a Entry,
}

impl Drop for CompactingGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.entry.lock();
        state.compacting = false;
        if state.persistent
            && !self.entry.root_is_saving_work()
            && self.entry.root_active_work().is_none()
            && !state.has_pending_root_snapshot()
            && !state.save_in_flight
            && !matches!(state.save, SaveStatus::SaveBlocked { .. })
            && (state.lifecycle == Lifecycle::Open || state.closing == Some(ClosePolicy::Save))
            && state.closing != Some(ClosePolicy::DiscardLocal)
            && state.forking == 0
            && self.entry.has_uncommitted_metadata_or_settings(&state)
        {
            if let Err(error) = saving::prepare(self.entry, &mut state) {
                state.lifecycle = Lifecycle::Faulted;
                state.error = Some(error);
                state.fault = state.error.clone();
                state.close_in_flight = state.closing == Some(ClosePolicy::DiscardLocal);
            } else {
                self.entry.notify();
                return;
            }
        }
        self.entry.changed();
    }
}

fn expand_snapshot_with_history(
    blocks: &[ContextBlock],
    history: &[HistoryRecordEntry],
    last_n: Option<usize>,
    history_store: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
) -> tars_context::compact::ExpandedConversation {
    tars_context::compact::expand_conversation(blocks, history, last_n, |id| match history_store {
        Some(store) => store.read_record(id),
        None => Err(tars_context::ports::ContextStoreError::InvalidHistory(
            "this session keeps no history records".into(),
        )),
    })
}

fn map_coordinator_error_for_history(err: CoordinatorError) -> ApplicationError {
    match err {
        CoordinatorError::Application(app_err) => app_err,
        CoordinatorError::UnknownAgent(_) => ApplicationError::NotFound,
        CoordinatorError::AgentBusy {
            agent_id,
            active_operation_id,
        } => ApplicationError::AgentBusy {
            agent_id,
            active_operation_id,
        },
        CoordinatorError::UnknownOperation(id) => ApplicationError::UnknownOperation(id),
        CoordinatorError::Store(store_err) => ApplicationError::Store(store_err),
        other => ApplicationError::Faulted(other.to_string()),
    }
}
