mod agents;
mod compaction;
mod governance;
mod shell;
mod work;

use super::coordinator::CoordinatorError;
#[cfg(test)]
use super::coordinator::CoordinatorSettings;
use super::entry::Entry;
use super::saving;
use super::types::*;
use std::sync::Arc;
use tars_execution::session::{SessionError, WorkProgress};
use tars_kernel::definition::{
    ModelSwitchOutcome, ModelSwitchTarget, SessionDefinition, SessionModelOverride,
};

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
    pub fn permission_mode(&self) -> Option<(tars_governance::PermissionMode, u64)> {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| unit.permissions.as_ref().map(|p| p.get()))
            .flatten()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn workspace_tools(&self) -> Option<Arc<tars_tools::WorkspaceTools>> {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.workspace_tools()))
            .flatten()
    }

    /// Replace command approval rules on the instance's permission hub during test runs.
    #[cfg(test)]
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub(crate) fn set_command_rules(&self, rules: tars_governance::CommandRuleSet) {
        let _state = self.entry.lock();
        self.entry.with_root_unit(|unit| {
            if let Some(permissions) = &unit.permissions {
                permissions.set_rules(rules);
            }
        });
    }

    /// Append an extra before processor after the permission processor during test runs.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn add_test_before_processor(
        &self,
        processor: Arc<dyn causa::kernel::ToolBatchProcessor>,
    ) {
        let _state = self.entry.lock();
        self.entry.with_root_unit(|unit| {
            if let Some(resources) = &unit.resources {
                resources.add_test_before_processor(processor);
            }
        });
    }

    /// Register a test hook invoked after `prepare` and before live re-decision in `ToolPolicyProcessor`.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_test_after_prepare_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        let _state = self.entry.lock();
        self.entry.with_root_unit(|unit| {
            if let Some(resources) = &unit.resources {
                resources.set_test_after_prepare_hook(hook);
            }
        });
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
        let _state = self.entry.lock();
        self.entry
            .root_handle()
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
        self.entry
            .with_root_unit(|unit| unit.engine.as_ref().map(|_| ()))
            .flatten()?;
        self.entry.effective_definition(&state)
    }

    /// Name of the active model profile when switched to a named profile, or `None`.
    pub fn active_profile(&self) -> Option<String> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return None;
        }
        self.entry
            .with_root_unit(|unit| unit.engine.as_ref().map(|_| ()))
            .flatten()?;
        self.entry
            .current_model_override(&state)
            .and_then(|cfg| cfg.profile)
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
            let slot = self
                .entry
                .with_root_unit(|unit| {
                    unit.engine
                        .as_ref()
                        .and(unit.runtime_model_slot.as_ref())
                        .cloned()
                })
                .flatten()
                .ok_or(ApplicationError::InstanceGone)?;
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
            let initial_generation = self.entry.version(&state).generation;
            (
                base_def,
                current_override,
                current_effective_def,
                slot,
                credentials_path,
                initial_generation,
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
        if self.entry.version(&state).generation != initial_generation
            || slot.model_override() != current_override
        {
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
            let mut candidate = self
                .entry
                .with_root_unit_mut(|unit| {
                    unit.with_context(|context| {
                        self.entry.cloned_snapshot();
                        context.clone()
                    })
                })
                .ok_or(ApplicationError::InstanceGone)??;
            let blocks = candidate.blocks();
            let stripped_count = blocks
                .iter()
                .filter(|b| tars_context::compact::sealed::has_sealed(b))
                .count();
            if stripped_count > 0 {
                let mut new_blocks = Vec::with_capacity(blocks.len());
                for block in blocks {
                    if tars_context::compact::sealed::has_sealed(block) {
                        if let Some(stripped) = tars_context::compact::sealed::without_sealed(block)
                        {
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

        self.entry.with_root_unit(|unit| {
            let resources = unit.resources.as_ref().expect("published resources");
            if identity_changed {
                *resources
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
            if let Some(compaction) = resources.compaction() {
                compaction.update_model_config(&effective_def, gateways.summary);
            }
            if cross_model || stripped_sealed_blocks > 0 {
                resources.reset_prompt_usage();
            }
        });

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
    /// Validates the title first via [`tars_store_sqlite::validate_session_title`].
    /// On an idle persistent session, immediately prepares a save commit; if a
    /// turn or earlier save is in flight, records the desired title so it is
    /// reconciled and persisted as soon as the in-flight operation completes.
    pub fn rename(&self, title: Option<String>) -> Result<Option<String>, ApplicationError> {
        let validated = tars_store_sqlite::validate_session_title(title.as_deref())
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
        if self
            .entry
            .with_root_unit(|unit| unit.engine.is_none())
            .unwrap_or(true)
        {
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
        Ok(validated)
    }
    /// Creation timestamp in milliseconds since Unix epoch, if derived from UUIDv7 ID.
    pub fn created_at_ms(&self) -> Option<u64> {
        tars_kernel::time::created_at_from_id(self.entry.target.conversation_id.as_str())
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
    pub fn prelude_diagnostics(&self) -> Vec<tars_context::prelude::PreludeDiagnostic> {
        self.entry.lock().prelude_diagnostics.clone()
    }

    /// Clone handle to this session's in-memory [`tars_context::media::MediaVault`].
    pub fn media_vault(&self) -> Arc<tars_context::media::MediaVault> {
        self.entry.media_vault.clone()
    }

    /// Retained-work capacity and current use, for status displays.
    pub fn work_capacity(&self) -> Option<WorkCapacity> {
        let state = self.entry.lock();
        let used = self
            .entry
            .with_root_unit(|unit| unit.engine.as_ref().map(|e| e.retained_count()))
            .flatten()?;
        let capacity = state
            .definition
            .as_ref()
            .map(|definition| definition.retained_work_capacity)?;
        Some(WorkCapacity { used, capacity })
    }

    /// Running compaction settings, when this session keeps history.
    pub fn compaction_settings(&self) -> Option<CompactionSettings> {
        let _state = self.entry.lock();
        let runtime = self
            .entry
            .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.compaction()))
            .flatten()?;
        let (auto_compact, compact_threshold) = runtime.settings();
        Some(CompactionSettings {
            auto_compact,
            compact_threshold,
            context_window: runtime.window(),
        })
    }

    /// Toggle session-level web search (`Some(true)` = on, `Some(false)` = off,
    /// `None` = revert to profile/default), updating `extra_tools` and saving in place.
    pub fn set_web_search(
        &self,
        enabled: Option<bool>,
    ) -> Result<ModelSwitchOutcome, ApplicationError> {
        let base_def = self.definition();
        let current_effective_def = self
            .effective_definition()
            .unwrap_or_else(|| base_def.clone());
        let active_profile = self.active_profile();
        let mut target =
            ModelSwitchTarget::from_definition(active_profile.clone(), &current_effective_def);
        target.web_search = enabled;
        if enabled.is_some() {
            tars_kernel::definition::apply_web_search_to_extra_tools(
                target.provider,
                target.endpoint.as_deref(),
                enabled,
                &mut target.extra_tools,
            );
        } else {
            let matched_profile = active_profile.as_deref().and_then(|name| {
                self.entry
                    .coordinator
                    .get()
                    .and_then(|coord| coord.host.model_profiles().get(name).cloned())
                    .filter(|p| p.provider == target.provider && p.endpoint == target.endpoint)
            });
            if let Some(profile) = matched_profile {
                target.extra_tools = profile.extra_tools.clone();
                tars_kernel::definition::apply_web_search_to_extra_tools(
                    profile.provider,
                    profile.endpoint.as_deref(),
                    profile.web_search,
                    &mut target.extra_tools,
                );
                target.web_search = profile.web_search;
            } else if base_def.provider == target.provider && base_def.endpoint == target.endpoint {
                target.extra_tools = base_def.extra_tools.clone();
                target.web_search = base_def.web_search;
            } else {
                target
                    .extra_tools
                    .retain(|tool| !tars_kernel::definition::is_native_web_search_tool(tool));
            }
        }
        self.switch_model(target)
    }

    /// Sorted snapshot of skills currently available in this open session.
    ///
    /// Returns an empty vector after the session closes or if the engine is absent.
    pub fn available_skills(&self) -> Vec<tars_catalog::skills::SkillEntry> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Vec::new();
        }
        let has_engine = self
            .entry
            .with_root_unit(|unit| unit.engine.is_some())
            .unwrap_or(false);
        if !has_engine {
            return Vec::new();
        }
        let guard = self
            .entry
            .skill_registry
            .read()
            .expect("skill registry lock");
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
    pub(crate) fn set_coordinator_config(&self, config: CoordinatorSettings) {
        if let Some(coord) = self.entry.coordinator.get() {
            coord.set_config(config);
        }
    }
}
