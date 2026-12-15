use super::super::types::*;
use super::super::{checkpoints, repair, saving};
use super::ManagedSession;
use causa::kernel::{Context, ContextBlock};
use std::sync::Arc;
use std::time::Duration;
use tars_execution::session::{SessionError, SubmitRequest, WorkObservation, WorkReceipt, WorkRef};
use tars_store_sqlite::PreparedCommit;

impl ManagedSession {
    /// Submit text and/or verified raster images in a single user turn.
    ///
    /// Performs lifecycle, admission, and quota validation before updating the
    /// session media vault, rolling back any newly added keys if low-level
    /// submission fails.
    pub fn submit_with_images(
        &self,
        request_key: impl Into<String>,
        text: Option<&str>,
        images: &[tars_context::media::PreparedImage],
    ) -> Result<WorkReceipt, ApplicationError> {
        let media_refs: Vec<causa::kernel::MediaRef> = images
            .iter()
            .map(tars_context::media::PreparedImage::media_ref)
            .collect();
        let block = tars_context::media::multimodal_input(text, &media_refs)?;
        let request = SubmitRequest {
            request_key: request_key.into(),
            blocks: vec![block],
        };
        self.submit_inner(request, Some(images))
            .map_err(|rejection| rejection.reason)
    }

    /// Export this open idle session's detached Context and any referenced
    /// `media:sha256:*` blobs to a sidecar material bundle without overwriting an
    /// existing file.
    pub fn export_materials_with_media(
        &self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<crate::material::ExportedMaterials, ApplicationError> {
        let snapshot = self.read_materials()?;
        let detached = snapshot.detached_context();
        let refs = tars_context::media::collect_context_managed_media_refs(&detached);
        let blobs = self.entry.media_vault.snapshot_blobs_for_refs(&refs)?;
        let blob_map: std::collections::BTreeMap<String, Vec<u8>> = blobs
            .into_iter()
            .map(|(reference, bytes)| (reference, bytes.to_vec()))
            .collect();
        Ok(crate::material::save_new_with_media(
            path, &detached, &blob_map,
        )?)
    }

    /// Replay a retained key first; otherwise synchronously admit under the save barrier.
    pub fn submit(&self, request: SubmitRequest) -> Result<WorkReceipt, ManagedSubmitRejection> {
        self.submit_inner(request, None)
    }

    fn submit_inner(
        &self,
        request: SubmitRequest,
        images_to_admit: Option<&[tars_context::media::PreparedImage]>,
    ) -> Result<WorkReceipt, ManagedSubmitRejection> {
        let pending_spilled_req = if images_to_admit.is_none() {
            match collect_request_spilled_media(&request.blocks, &self.entry.media_vault) {
                Ok(spilled) => spilled,
                Err(reason) => return Err(ManagedSubmitRejection { reason, request }),
            }
        } else {
            Vec::new()
        };

        let (mut state, handle, discovered_prelude) = loop {
            let state = self.entry.lock();
            let handle = self.entry.root_handle().expect("published handle");
            if let Some(result) = handle.inspect_request(&request) {
                return result.map_err(|reason| ManagedSubmitRejection {
                    reason: reason.into(),
                    request,
                });
            }
            if let Err(reason) = self.entry.new_mutation(&state) {
                return Err(ManagedSubmitRejection { reason, request });
            }
            let (check_res, artifacts) = self
                .entry
                .with_root_unit_mut(|unit| {
                    let history = unit.history_entries();
                    let artifacts = unit.effective_history_store();
                    let check_res = unit.with_context(|context| {
                        (
                            repair::PendingAdmissionCheck::prepare(
                                context,
                                &history,
                                artifacts.clone(),
                                Some(&self.entry.media_vault),
                            ),
                            tars_context::prelude::has_prelude(context.blocks()),
                        )
                    });
                    (check_res, artifacts)
                })
                .expect("published root unit");
            let (check, has_prelude) = match check_res {
                Ok(pair) => pair,
                Err(error) => {
                    return Err(ManagedSubmitRejection {
                        reason: error.into(),
                        request,
                    });
                }
            };
            if !check.has_spilled_checks() && pending_spilled_req.is_empty() && !has_prelude {
                if let Err(err) = check.finish() {
                    return Err(ManagedSubmitRejection {
                        reason: err.into(),
                        request,
                    });
                }
                break (state, handle, None);
            }
            if check.has_immediate_failure() && !check.has_spilled_checks() {
                let err = check
                    .finish()
                    .expect_err("immediate failure without spilled checks must fail");
                return Err(ManagedSubmitRejection {
                    reason: err.into(),
                    request,
                });
            }

            let checked_version = self.entry.version(&state);
            let persistent = state.persistent;
            let definition = self
                .entry
                .effective_definition(&state)
                .expect("published definition");
            let current_mode = self
                .entry
                .with_root_unit(|unit| unit.permissions.as_ref().map(|p| p.get().0))
                .flatten()
                .unwrap_or_else(|| definition.initial_permission_mode());
            let trusted_workspace_agents = state.trusted_workspace_agents.clone();
            let discovered_dirs_snapshot = self
                .entry
                .discovered_instruction_dirs
                .lock()
                .expect("discovered instruction dirs lock")
                .clone();
            drop(state);

            if let Err(err) = check.finish() {
                return Err(ManagedSubmitRejection {
                    reason: err.into(),
                    request,
                });
            }
            if let Err(reason) =
                verify_request_spilled_media(&pending_spilled_req, artifacts.as_deref())
            {
                return Err(ManagedSubmitRejection { reason, request });
            }
            let discovered = if has_prelude {
                let mut runtime_state = tars_context::prelude::PreludeRuntimeState::from_definition(
                    &definition,
                    current_mode,
                    persistent,
                );
                runtime_state.discovered_instruction_dirs = discovered_dirs_snapshot;
                let (discovered_registry, mut diagnostics) =
                    tars_context::prelude::discover_skills_for_prelude(
                        &definition.prelude,
                        &runtime_state,
                    );
                let agent_registry = if definition.prelude.agents_enabled {
                    let discovery = tars_catalog::agents::AgentDiscovery::discover(
                        definition.prelude.config_dir.as_deref(),
                        &definition.prelude.agent_dirs,
                        &trusted_workspace_agents,
                    );
                    diagnostics.extend(
                        discovery
                            .diagnostics
                            .into_iter()
                            .map(tars_context::prelude::PreludeDiagnostic::from),
                    );
                    discovery.registry
                } else {
                    tars_catalog::agents::AgentRegistry::new()
                };
                Some((
                    definition,
                    persistent,
                    runtime_state,
                    discovered_registry,
                    agent_registry,
                    diagnostics,
                ))
            } else {
                None
            };

            let state = self.entry.lock();
            let handle = self.entry.root_handle().expect("published handle");
            if let Some(result) = handle.inspect_request(&request) {
                return result.map_err(|reason| ManagedSubmitRejection {
                    reason: reason.into(),
                    request,
                });
            }
            if let Err(reason) = self.entry.new_mutation(&state) {
                return Err(ManagedSubmitRejection { reason, request });
            }
            if self.entry.version(&state) != checked_version {
                continue;
            }
            break (state, handle, discovered);
        };

        // Retained works that a caller has already read keep the sheet full.
        // Release the oldest eligible ones before the low-level capacity gate;
        // unread results and unclaimed batches stay observable/repairable.
        let capacity = state
            .definition
            .as_ref()
            .expect("published definition")
            .retained_work_capacity;
        let forget_res = self
            .entry
            .with_root_unit_mut(|unit| {
                let engine = unit.engine.as_mut().expect("published engine");
                loop {
                    if engine.retained_count() < capacity {
                        break;
                    }
                    let candidate = engine
                        .retained()
                        .into_iter()
                        .find(|work| work.finished && work.read && !work.uncommitted)
                        .map(|work| work.work);
                    let Some(candidate) = candidate else {
                        break;
                    };
                    engine.forget(&candidate)?;
                }
                Ok::<(), SessionError>(())
            })
            .expect("published root unit");
        if let Err(error) = forget_res {
            return Err(ManagedSubmitRejection {
                reason: error.into(),
                request,
            });
        }
        let model_profiles = self.entry.model_profiles.clone();
        let skill_registry = self.entry.skill_registry.clone();
        let prelude_evaluation = self
            .entry
            .with_root_unit_mut(|unit| {
                let loaded_skills = unit.resources.as_ref().map(|r| r.loaded_skills.clone());
                unit.with_context(|context| {
                    let blocks = context.blocks();
                    if let Some(loaded_skills) = loaded_skills {
                        loaded_skills.sync_from_context(blocks);
                    }
                    let (
                        definition,
                        persistent,
                        runtime_state,
                        discovered_registry,
                        agent_registry,
                        diagnostics,
                    ) = discovered_prelude?;
                    if !tars_context::prelude::has_prelude(blocks) {
                        return None;
                    }
                    let include_load_skill =
                        definition.prelude.skills_enabled && !discovered_registry.is_empty();
                    let budget = prelude_budget_config(&definition, persistent, include_load_skill);
                    Some(
                        tars_context::prelude::evaluate_dynamic_updates_with_registries(
                            blocks,
                            &definition.prelude,
                            &runtime_state,
                            &budget,
                            discovered_registry,
                            agent_registry,
                            &model_profiles,
                            diagnostics,
                        ),
                    )
                })
            })
            .expect("published root unit");
        let (prelude_updates, update_diagnostics, next_registry, next_agent_registry) =
            match prelude_evaluation {
                Ok(Some(update)) => (
                    update.blocks,
                    update.diagnostics,
                    Some(update.registry),
                    Some(update.agent_registry),
                ),
                Ok(None) => (Vec::new(), Vec::new(), None, None),
                Err(error) => {
                    return Err(ManagedSubmitRejection {
                        reason: error.into(),
                        request,
                    });
                }
            };
        let added_media_keys = if let Some(images) = images_to_admit {
            match self.entry.media_vault.insert_batch_with_added(images) {
                Ok((_, added_keys)) => added_keys,
                Err(error) => {
                    return Err(ManagedSubmitRejection {
                        reason: error.into(),
                        request,
                    });
                }
            }
        } else {
            Vec::new()
        };
        if let Some(next_registry) = next_registry {
            *skill_registry.write().expect("skill registry lock") = next_registry;
        }
        if let Some(next_agent_registry) = next_agent_registry {
            *self
                .entry
                .agent_registry
                .write()
                .expect("agent registry lock") = next_agent_registry;
        }
        let pre_turn_res = self
            .entry
            .with_root_unit_mut(|unit| {
                if let Some(wt) = unit.resources.as_ref().and_then(|r| r.workspace_tools()) {
                    let _ = wt.take_staged_checkpoint_files();
                }
                let count = unit.with_context(|context| context.blocks().len())?;
                let history = unit.history_entries();
                Ok::<_, SessionError>((count, history))
            })
            .expect("published root unit");
        let (pre_turn_block_count, pre_turn_history) = match pre_turn_res {
            Ok(pair) => pair,
            Err(error) => {
                return Err(ManagedSubmitRejection {
                    reason: error.into(),
                    request,
                });
            }
        };
        let pre_turn_anchor_blocks = request.blocks.clone();
        let pre_turn_prelude_updates = prelude_updates.clone();
        let receipt = match handle.submit_with_prelude_updates(request, prelude_updates) {
            Ok(receipt) => receipt,
            Err(failure) => {
                self.entry.media_vault.remove_keys(&added_media_keys);
                return Err(ManagedSubmitRejection {
                    reason: failure.reason.into(),
                    request: failure.request,
                });
            }
        };
        let turn_seq = state.next_checkpoint_turn();
        state.pending_turn_anchor = Some(checkpoints::build_pending_anchor(
            receipt.work.clone(),
            turn_seq,
            &pre_turn_anchor_blocks,
            &pre_turn_prelude_updates,
            pre_turn_block_count,
            &pre_turn_history,
        ));
        state.prelude_diagnostics = update_diagnostics;
        // The supervisor already exists. This synchronous registration holds the
        // application gate until it captures and confirms this work's materials.
        state.root_work_seq = state.root_work_seq.saturating_add(1);
        state.last_root_work = Some(receipt.work.clone());
        if state.persistent {
            state.save = SaveStatus::Dirty {
                base_revision: state.revision,
                material_version: self.entry.version(&state),
            };
        }
        if let Some(coord) = self.entry.coordinator.get() {
            coord.note_entry_user_submit(&receipt.work);
        }
        self.entry.notify();
        Ok(receipt)
    }
    /// Read the original low-level result without synthesizing persistence outcomes.
    pub fn observe(&self, work: &WorkRef) -> Result<WorkObservation, SessionError> {
        let _state = self.entry.lock();
        self.entry
            .root_handle()
            .expect("published handle")
            .observe(work)
    }
    /// Wait a finite time for the original work; abandoning this wait cancels nothing.
    pub async fn wait(
        &self,
        work: &WorkRef,
        timeout: Duration,
    ) -> Result<WorkObservation, SessionError> {
        let handle = {
            let _state = self.entry.lock();
            self.entry.root_handle().expect("published handle")
        };
        handle.wait(work, timeout).await
    }
    /// Request cooperative cancellation without changing a finished result.
    pub fn cancel(&self, work: &WorkRef) -> Result<(), SessionError> {
        let handle = {
            let _state = self.entry.lock();
            self.entry.root_handle().expect("published handle")
        };
        handle.cancel(work)?;
        if let Some(coord) = self.entry.coordinator.get() {
            coord.cancel_children_of_root_work(work);
        }
        Ok(())
    }
    /// Copy actual idle materials, including while save is blocked, for recovery/export.
    pub fn read_materials(&self) -> Result<MaterialSnapshot, ApplicationError> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if let Some(work) = self.entry.root_active_work()
            && state.pending.is_none()
            && state.fault.is_none()
        {
            return Err(SessionError::Busy { work }.into());
        }
        let version = self.entry.version(&state);
        // Read together under the entry lock: with no work running, no rewrite
        // can land between the Context and its index.
        let (history, context) = self
            .entry
            .with_root_unit_mut(|unit| {
                if unit.engine.is_none() {
                    return Err(ApplicationError::InstanceGone);
                }
                let history = unit.history_entries();
                let context = unit.with_context(|context| {
                    self.entry.cloned_snapshot();
                    context.clone()
                })?;
                Ok::<_, ApplicationError>((history, context))
            })
            .ok_or(ApplicationError::InstanceGone)??;
        Ok(MaterialSnapshot {
            version,
            context,
            history,
        })
    }
    /// Atomically replace all blocks if the instance generation and admission gate match.
    /// Invalid identities leave the actual context unchanged; no arbitrary callbacks run.
    pub fn edit(
        &self,
        base: MaterialVersion,
        blocks: Vec<ContextBlock>,
    ) -> Result<MaterialVersion, ApplicationError> {
        let mut state = self.entry.lock();
        if base.target != self.entry.target {
            return Err(ApplicationError::StaleInstance);
        }
        if base != self.entry.version(&state) {
            return Err(ApplicationError::StaleMaterial);
        }
        self.entry.new_mutation(&state)?;
        // Validate the complete replacement and persistent snapshot before
        // mutating the engine. Every ordinary rejection leaves materials intact.
        let mut candidate = self
            .entry
            .with_root_unit_mut(|unit| {
                unit.with_context(|context| {
                    self.entry.cloned_snapshot();
                    context.clone()
                })
            })
            .ok_or(ApplicationError::InstanceGone)??;
        let len = candidate.blocks().len();
        candidate
            .edit()
            .replace(0..len, blocks)
            .commit()
            .map_err(|failure| SessionError::ContextEdit(failure.reason))?;
        self.commit_materials(&mut state, candidate)
    }

    // Called only with the application gate held, after the caller validates
    // its baseline and the complete immutable candidate.
    pub(in crate::application) fn commit_materials(
        &self,
        state: &mut super::super::entry::State,
        candidate: Context,
    ) -> Result<MaterialVersion, ApplicationError> {
        let next = self
            .entry
            .with_root_unit(|unit| unit.generation)
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| ApplicationError::Faulted("material generation exhausted".into()))?;
        let pending = if state.persistent {
            self.entry.cloned_snapshot();
            let record = saving::build_record(&self.entry, state, candidate.clone())?;
            Some(Arc::new(PreparedCommit::new(state.revision, record)?))
        } else {
            None
        };
        self.entry
            .with_root_unit_mut(|unit| {
                unit.with_context(|context| *context = candidate)?;
                unit.generation = next;
                Ok::<_, SessionError>(())
            })
            .ok_or(ApplicationError::InstanceGone)??;
        if let Some(pending) = pending {
            state.pending = Some(pending);
            state.pending_attempted = false;
            state.save_requested = true;
            state.save = SaveStatus::Dirty {
                base_revision: state.revision,
                material_version: self.entry.version(state),
            };
        }
        self.entry.notify();
        Ok(self.entry.version(state))
    }
    /// Wait for the entry root commit/save barrier without checking child outboxes.
    pub(super) async fn wait_entry_saved(&self) -> Result<SaveStatus, ApplicationError> {
        loop {
            let changed = self.entry.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let state = self.entry.lock();
                if let Some(error) = &state.fault {
                    return Err(error.clone());
                }
                if !state.save_requested {
                    if let SaveStatus::SaveBlocked { error, .. } = &state.save {
                        return Err(ApplicationError::SaveBlocked(error.clone()));
                    }
                    if self.entry.root_active_work().is_none()
                        && !self.entry.root_is_saving_work()
                        && matches!(
                            state.save,
                            SaveStatus::Saved { .. } | SaveStatus::NotTracked
                        )
                    {
                        return Ok(state.save.clone());
                    }
                    if state.lifecycle == Lifecycle::Closed {
                        return Err(ApplicationError::Closed);
                    }
                }
            }
            changed.await;
        }
    }

    async fn wait_root_commit_settled(&self) -> Result<(), ApplicationError> {
        loop {
            let changed = self.entry.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let state = self.entry.lock();
                if let Some(error) = &state.fault {
                    return Err(error.clone());
                }
                if !state.save_requested && !state.save_in_flight {
                    if state.pending.is_none() {
                        return Ok(());
                    }
                    if let SaveStatus::SaveBlocked { error, .. } = &state.save {
                        return Err(ApplicationError::SaveBlocked(error.clone()));
                    }
                    if state.lifecycle == Lifecycle::Closed {
                        return Err(ApplicationError::Closed);
                    }
                }
            }
            changed.await;
        }
    }

    fn trigger_root_retry_save(&self, allow_close: bool) -> Result<(), ApplicationError> {
        let mut state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.pending.is_some() && matches!(state.save, SaveStatus::SaveBlocked { .. }) {
            state.save_requested = true;
            state.error = None;
            if allow_close && state.closing.is_some() {
                state.close_in_flight = true;
            }
            self.entry.notify();
        } else if state.pending.is_none() && matches!(state.save, SaveStatus::SaveBlocked { .. }) {
            if state
                .desired_title
                .as_ref()
                .is_some_and(|desired| desired != &state.saved.title)
                && !self.entry.root_is_saving_work()
                && self.entry.root_active_work().is_none()
                && state.lifecycle == Lifecycle::Open
            {
                saving::prepare(&self.entry, &mut state)?;
                if allow_close && state.closing.is_some() {
                    state.close_in_flight = true;
                }
                self.entry.notify();
                return Ok(());
            }
            if let Some(rev) = state.revision {
                state.save = SaveStatus::Saved {
                    revision: rev,
                    material_version: self.entry.version(&state),
                };
            } else {
                state.save = SaveStatus::NotTracked;
            }
            state.error = None;
            if allow_close && state.closing.is_some() {
                state.close_in_flight = true;
                self.entry.notify();
            }
            self.entry.changed();
        } else if allow_close && state.closing.is_some() && !state.close_in_flight {
            state.close_in_flight = true;
            self.entry.notify();
        }
        Ok(())
    }

    /// Wait for this instance's current execution/save barrier to settle.
    pub async fn wait_saved(&self) -> Result<SaveStatus, ApplicationError> {
        self.wait_entry_saved().await?;
        if let Some(coord) = self.entry.coordinator.get() {
            loop {
                let notified = coord.state_changed.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if let Some(err) = coord.save_blocked_error() {
                    return Err(ApplicationError::SaveBlocked(err));
                }
                if !coord.has_pending_child_saves() {
                    break;
                }
                notified.await;
            }
        }
        self.wait_entry_saved().await
    }
    /// Confirm or retry pending commits, preserving work if the retry waiter is dropped.
    pub async fn retry_save(&self) -> Result<SaveStatus, ApplicationError> {
        let session = self.clone();
        tokio::spawn(async move { session.drive_save_retry().await })
            .await
            .map_err(|error| {
                ApplicationError::Faulted(format!("save retry task failed: {error}"))
            })?
    }

    async fn drive_save_retry(&self) -> Result<SaveStatus, ApplicationError> {
        let retry_guard = self.entry.save_retry_gate.lock().await;
        if saving::root_precedes_coordinator(&self.entry).await {
            self.trigger_root_retry_save(false)?;
            self.wait_root_commit_settled().await?;
        }
        if let Some(coord) = self.entry.coordinator.get()
            && (coord.has_pending_child_saves() || coord.save_blocked_error().is_some())
        {
            coord.retry_pending_outboxes(&self.entry).await?;
        }
        self.trigger_root_retry_save(true)?;
        self.wait_root_commit_settled().await?;
        drop(retry_guard);
        self.wait_saved().await
    }

    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_writer_fault_hook(&self, hook: Option<tars_store_sqlite::FaultHook>) {
        if let Some(writer) = &self.entry.lock().writer {
            writer.set_fault_hook(hook);
        }
    }

    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn pending_commit_id(&self) -> Option<String> {
        self.entry
            .lock()
            .pending
            .as_ref()
            .map(|p| p.record.last_commit_id.clone())
    }

    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn pending_commit_permission_mode(
        &self,
    ) -> Option<Option<tars_governance::PermissionMode>> {
        self.entry
            .lock()
            .pending
            .as_ref()
            .map(|p| p.record.permission_mode)
    }
}

fn collect_request_spilled_media(
    blocks: &[ContextBlock],
    media_vault: &tars_context::media::MediaVault,
) -> Result<Vec<(String, String)>, ApplicationError> {
    let mut spilled = Vec::new();
    let mut check = |media: &causa::kernel::MediaRef| -> Result<(), ApplicationError> {
        tars_context::media::validate_managed_media_ref(media)?;
        if tars_context::media::is_managed_media_ref(&media.reference) {
            if !media_vault.contains(&media.reference) {
                return Err(tars_context::media::MediaError::MissingMedia {
                    reference: media.reference.clone(),
                }
                .into());
            }
            return Ok(());
        }
        if let Ok(artifact_id) = tars_kernel::ids::parse_spilled_artifact_id(&media.reference) {
            spilled.push((media.reference.clone(), artifact_id.to_owned()));
        }
        Ok(())
    };
    for block in blocks {
        match block.content() {
            causa::kernel::BlockContent::Message { parts, .. } => {
                for part in parts {
                    if let causa::kernel::ContentPart::Media(media) = part {
                        check(media)?;
                    }
                }
            }
            causa::kernel::BlockContent::ToolResult(result) => {
                for media in &result.media {
                    check(media)?;
                }
            }
            causa::kernel::BlockContent::ToolCall(_)
            | causa::kernel::BlockContent::ToolChange(_) => {}
        }
    }
    Ok(spilled)
}

fn verify_request_spilled_media(
    spilled: &[(String, String)],
    artifacts: Option<&dyn tars_context::ports::HistoryArchiveRepository>,
) -> Result<(), ApplicationError> {
    for (reference, artifact_id) in spilled {
        if artifacts.is_none_or(|store| store.verify_spilled_artifact(artifact_id).is_err()) {
            return Err(tars_context::media::MediaError::MissingMedia {
                reference: reference.clone(),
            }
            .into());
        }
    }
    Ok(())
}
