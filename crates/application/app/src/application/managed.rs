mod agents;
mod compaction;
mod governance;
mod shell;
mod work;

#[cfg(test)]
use super::coordinator::CoordinatorConfig;
use super::coordinator::CoordinatorError;
use super::entry::Entry;
use super::saving;
use super::types::*;
use crate::definition::{
    ModelSwitchOutcome, ModelSwitchTarget, SessionDefinition, SessionModelOverride,
};
use crate::session::{SessionError, WorkProgress};
use std::sync::Arc;

/// Cloneable view permanently bound to one instance, without low-level mutation access.
#[derive(Clone)]
pub struct ManagedSession {
    pub(super) entry: Arc<Entry>,
}
impl ManagedSession {
    /// Read the instance's active permission mode and revision.
    ///
    /// For instances assembled without permission state (such as test fixtures),
    /// this returns `None`.
    pub fn permission_mode(&self) -> Option<(crate::permission::PermissionMode, u64)> {
        let state = self.entry.lock();
        state.permissions.as_ref().map(|p| p.get())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn workspace_tools(&self) -> Option<Arc<crate::tools::WorkspaceTools>> {
        let state = self.entry.lock();
        state
            .owner
            .as_ref()
            .and_then(|owner| owner.workspace_tools())
    }

    /// Replace command approval rules on the instance's permission hub during test runs.
    #[cfg(test)]
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub(crate) fn set_command_rules(&self, rules: crate::permission::CommandRuleSet) {
        let state = self.entry.lock();
        if let Some(permissions) = &state.permissions {
            permissions.set_rules(rules);
        }
    }

    /// Append an extra before processor after the permission processor during test runs.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn add_test_before_processor(
        &self,
        processor: Arc<dyn causa::kernel::ToolBatchProcessor>,
    ) {
        let state = self.entry.lock();
        if let Some(owner) = &state.owner {
            owner.add_test_before_processor(processor);
        }
    }

    /// Register a test hook invoked after `prepare` and before live re-decision in `ToolPolicyProcessor`.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_test_after_prepare_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        let state = self.entry.lock();
        if let Some(owner) = &state.owner {
            owner.set_test_after_prepare_hook(hook);
        }
    }

    /// Register a test hook invoked after `prepare` on an already-assembled child agent.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_test_agent_after_prepare_hook(
        &self,
        agent_id: &str,
        hook: Arc<dyn Fn() + Send + Sync>,
    ) {
        if let Some(coord) = self.entry.coordinator.get() {
            coord.set_test_agent_after_prepare_hook(agent_id, hook);
        }
    }
    /// Subscribe to this instance's bounded, temporary model observations.
    /// Subscribe before submit; late subscriptions have no history. Capacity is
    /// 128 observations, each text fragment at most 16 KiB. `Lagged` does not
    /// affect reliable work results, cancellation, material return or saving.
    pub fn subscribe_progress(&self) -> tokio::sync::broadcast::Receiver<Arc<WorkProgress>> {
        self.entry
            .lock()
            .handle
            .as_ref()
            .expect("published handle")
            .subscribe_progress()
    }

    /// Exact instance target for privileged host operations.
    pub fn target(&self) -> SessionTarget {
        self.entry.target.clone()
    }
    /// Frozen definition used by this instance's actual assembly.
    pub fn definition(&self) -> SessionDefinition {
        self.entry
            .lock()
            .definition
            .clone()
            .expect("published definition")
    }

    /// Effective execution definition with any active [`SessionModelOverride`] overlaid.
    ///
    /// Unlike [`Self::definition`], this reflects any live or persisted mid-session
    /// model switch. Returns `None` after the session closes or before assembly completes.
    pub fn effective_definition(&self) -> Option<SessionDefinition> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return None;
        }
        state.owner.as_ref()?;
        state.effective_definition()
    }

    /// Name of the active model profile when switched to a named profile, or `None`.
    pub fn active_profile(&self) -> Option<String> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return None;
        }
        state.owner.as_ref()?;
        state.current_model_override().and_then(|cfg| cfg.profile)
    }

    /// Switch the active model, profile, protocol, gateway, or generation settings
    /// in place on an idle session while keeping [`Self::definition`] immutable.
    ///
    /// Validates `target`, resolves credentials, and constructs the new protocol
    /// gateways eagerly before mutating any state so validation, credential, or
    /// gateway failures leave the session untouched. Refuses active turns,
    /// compaction, rewind, fork, `SaveBlocked`, or uncommitted saves.
    ///
    /// When `(previous_provider, previous_model) != (target.provider, target.model)`,
    /// strips incompatible `ContentPart::Sealed` parts from `Context` (dropping
    /// pure-thinking blocks), resets single-turn `UsageTracker` estimates (preserving
    /// cumulative `UsageHub`), and persists everything in one atomic commit.
    pub fn switch_model(
        &self,
        target: ModelSwitchTarget,
    ) -> Result<ModelSwitchOutcome, ApplicationError> {
        target.validate()?;

        let (
            base_def,
            current_override,
            current_effective_def,
            slot,
            credentials_path,
            initial_generation,
        ) = {
            let state = self.entry.lock();
            self.entry.new_mutation(&state)?;
            if state.closing.is_some() {
                return Err(ApplicationError::Closing);
            }
            let base_def = state
                .definition
                .clone()
                .ok_or(ApplicationError::InstanceGone)?;
            let _ = state.owner.as_ref().ok_or(ApplicationError::InstanceGone)?;
            let slot = state
                .runtime_model_slot
                .as_ref()
                .ok_or(ApplicationError::InstanceGone)?
                .clone();
            let current_override = slot.model_override();
            let current_effective_def = slot.effective_definition();
            let current_effective_override = SessionModelOverride::from_definition(
                current_override.as_ref().and_then(|o| o.profile.clone()),
                &current_effective_def,
            );
            if target == current_effective_override {
                return Ok(ModelSwitchOutcome {
                    changed: false,
                    previous_model: current_effective_def.model.clone(),
                    previous_provider: current_effective_def.provider,
                    current_model: current_effective_def.model,
                    current_provider: current_effective_def.provider,
                    stripped_sealed_blocks: 0,
                });
            }
            let credentials_path = self
                .entry
                .coordinator
                .get()
                .map(|coord| coord.host.credentials_path())
                .unwrap_or_else(|| slot.credentials_path());
            (
                base_def,
                current_override,
                current_effective_def,
                slot,
                credentials_path,
                state.generation,
            )
        };

        let effective_def = base_def.with_model_override(Some(&target));
        let gateways = slot
            .build_gateways(&effective_def, credentials_path.as_deref())
            .map_err(ApplicationError::Assembly)?;

        let mut state = self.entry.lock();
        self.entry.new_mutation(&state)?;
        if state.closing.is_some() {
            return Err(ApplicationError::Closing);
        }
        if state.generation != initial_generation || slot.model_override() != current_override {
            return Err(ApplicationError::StaleMaterial);
        }

        let prev_provider = current_effective_def.provider;
        let prev_model = current_effective_def.model;
        let prev_profile = current_override.and_then(|o| o.profile);
        let cross_model =
            (prev_provider, prev_model.as_str()) != (target.provider, target.model.as_str());
        let identity_changed = cross_model || prev_profile != target.profile;
        let normalized_override = target.normalized_against(&base_def);

        let (candidate_to_commit, stripped_sealed_blocks) = if cross_model {
            let mut candidate = state
                .owner
                .as_mut()
                .expect("published owner")
                .with_context(|context| {
                    self.entry.cloned_snapshot();
                    context.clone()
                })?;
            let blocks = candidate.blocks();
            let stripped_count = blocks
                .iter()
                .filter(|b| crate::compact::sealed::has_sealed(b))
                .count();
            if stripped_count > 0 {
                let mut new_blocks = Vec::with_capacity(blocks.len());
                for block in blocks {
                    if crate::compact::sealed::has_sealed(block) {
                        if let Some(stripped) = crate::compact::sealed::without_sealed(block) {
                            new_blocks.push(stripped);
                        }
                    } else {
                        new_blocks.push(block.clone());
                    }
                }
                let len = blocks.len();
                candidate
                    .edit()
                    .replace(0..len, new_blocks)
                    .commit()
                    .map_err(|failure| SessionError::ContextEdit(failure.reason))?;
                (Some(candidate), stripped_count)
            } else {
                (None, 0)
            }
        } else {
            (None, 0)
        };

        let owner = state.owner.as_ref().expect("published owner");
        if identity_changed {
            *owner
                .reasoning_effort_override()
                .write()
                .expect("reasoning_effort lock") = None;
        }
        slot.update(
            normalized_override,
            effective_def.clone(),
            gateways.main,
            gateways.summary.clone(),
        );
        if let Some(compaction) = owner.compaction() {
            compaction.update_model_config(&effective_def, gateways.summary);
        }
        if cross_model || stripped_sealed_blocks > 0 {
            owner.reset_prompt_usage();
        }

        if let Some(candidate) = candidate_to_commit {
            self.commit_materials(&mut state, candidate)?;
        } else if state.persistent && !matches!(state.save, SaveStatus::SaveBlocked { .. }) {
            saving::prepare(&self.entry, &mut state)?;
            self.entry.notify();
        }

        Ok(ModelSwitchOutcome {
            changed: true,
            previous_model: prev_model,
            previous_provider: prev_provider,
            current_model: effective_def.model,
            current_provider: effective_def.provider,
            stripped_sealed_blocks,
        })
    }
    /// Read execution, lifecycle and save progress independently.
    pub fn status(&self) -> SessionStatus {
        self.entry.status()
    }
    /// Current session title: live explicit rename if set, otherwise the last stored title.
    pub fn title(&self) -> Option<String> {
        let state = self.entry.lock();
        match &state.desired_title {
            Some(title) => title.clone(),
            None => state.saved.title.clone(),
        }
    }

    /// Set or clear (`None`) this open session's title (`WF01`).
    ///
    /// Validates the title first via [`crate::store::validate_session_title`].
    /// On an idle persistent session, immediately prepares a save commit; if a
    /// turn or earlier save is in flight, records the desired title so it is
    /// reconciled and persisted as soon as the in-flight operation completes.
    pub fn rename(&self, title: Option<String>) -> Result<Option<String>, ApplicationError> {
        let validated = crate::store::validate_session_title(title.as_deref())
            .map_err(super::host::map_workflow_store_error)?;
        let mut state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        if let Some(fault) = &state.fault {
            return Err(fault.clone());
        }
        if state.lifecycle == Lifecycle::Faulted {
            return Err(state
                .error
                .clone()
                .unwrap_or_else(|| ApplicationError::Faulted("session is faulted".into())));
        }
        if state.owner.is_none() {
            return Err(ApplicationError::InstanceGone);
        }
        if state.forking > 0 {
            return Err(ApplicationError::ForkNotReady(
                "session is currently being forked".into(),
            ));
        }
        let prev_title = match &state.desired_title {
            Some(current) => current.clone(),
            None => state.saved.title.clone(),
        };
        state.desired_title = Some(validated.clone());
        if prev_title != validated
            && state.persistent
            && state.active.is_none()
            && state.pending.is_none()
            && !state.compacting
            && !matches!(state.save, SaveStatus::SaveBlocked { .. })
            && state.lifecycle == Lifecycle::Open
        {
            saving::prepare(&self.entry, &mut state)?;
            self.entry.notify();
        }
        Ok(validated)
    }
    /// Creation timestamp in milliseconds since Unix epoch, if derived from UUIDv7 ID.
    pub fn created_at_ms(&self) -> Option<u64> {
        crate::time::created_at_from_id(self.entry.target.conversation_id.as_str())
    }
    /// Last-activity time of the last stored record, in Unix milliseconds;
    /// the creation time before the first record is stored.
    pub fn updated_at_ms(&self) -> u64 {
        self.entry.lock().saved.updated_at_ms
    }
    /// Facts learned while this instance was opened.
    pub fn open_report(&self) -> OpenReport {
        self.entry.lock().open_report.clone()
    }

    /// Non-fatal prelude diagnostics recorded during preparation or the most recent submit.
    pub fn prelude_diagnostics(&self) -> Vec<crate::prelude::PreludeDiagnostic> {
        self.entry.lock().prelude_diagnostics.clone()
    }

    /// Clone handle to this session's in-memory [`crate::media::MediaVault`].
    pub fn media_vault(&self) -> Arc<crate::media::MediaVault> {
        self.entry.media_vault.clone()
    }

    /// Retained-work capacity and current use, for status displays.
    pub fn work_capacity(&self) -> Option<WorkCapacity> {
        let state = self.entry.lock();
        let owner = state.owner.as_ref()?;
        let capacity = state
            .definition
            .as_ref()
            .map(|definition| definition.retained_work_capacity)?;
        Some(WorkCapacity {
            used: owner.retained_count(),
            capacity,
        })
    }

    /// Running compaction settings, when this session keeps history.
    pub fn compaction_settings(&self) -> Option<CompactionSettings> {
        let state = self.entry.lock();
        let runtime = state.owner.as_ref().and_then(|owner| owner.compaction())?;
        let (auto_compact, compact_threshold) = runtime.settings();
        Some(CompactionSettings {
            auto_compact,
            compact_threshold,
            context_window: runtime.window(),
        })
    }

    /// Sorted snapshot of skills currently available in this open session.
    ///
    /// Returns an empty vector after the session closes or if the owner is absent.
    pub fn available_skills(&self) -> Vec<crate::skills::SkillEntry> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Vec::new();
        }
        let Some(owner) = state.owner.as_ref() else {
            return Vec::new();
        };
        let registry = owner.skill_registry();
        let guard = registry.read().expect("skill registry lock");
        guard.iter().cloned().collect()
    }

    pub(super) fn coordinator(
        &self,
    ) -> Result<&Arc<super::coordinator::SessionCoordinator>, CoordinatorError> {
        self.entry
            .coordinator
            .get()
            .ok_or(CoordinatorError::Application(
                ApplicationError::InstanceGone,
            ))
    }

    /// Override coordinator configuration during unit and integration tests.
    #[cfg(test)]
    pub(crate) fn set_coordinator_config(&self, config: CoordinatorConfig) {
        if let Some(coord) = self.entry.coordinator.get() {
            coord.set_config(config);
        }
    }
}
