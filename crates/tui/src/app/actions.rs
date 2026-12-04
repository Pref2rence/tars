use super::{
    jobs::{Message, close_label, save_label},
    state::{App, Entry},
};
use crate::{input, transcript::Rows};
use causa::runtime::new_block_id;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tars_core::application::{ClosePolicy, ManagedSession, PreparedCreate, SaveStatus};
use tars_core::session::{SubmitRequest, WorkState};

pub(super) fn export_warning(importable: bool) -> &'static str {
    if importable {
        ""
    } else {
        " (exceeds the 64 MiB import limit; this version cannot import it directly)"
    }
}

pub(super) fn export(
    session: &ManagedSession,
    directory: &std::path::Path,
) -> Result<(String, bool), String> {
    let snapshot = session.read_materials().map_err(|e| e.to_string())?;
    let path = directory.join(format!("tars-recovery-{}.json", new_block_id().0));
    let context = snapshot.detached_context();
    let saved = tars_core::material::save_new(&path, &context).map_err(|e| e.to_string())?;
    Ok((path.display().to_string(), saved.importable))
}

impl App {
    pub(super) fn default_workspace_tools(&self) -> Vec<tars_core::definition::WorkspaceTool> {
        self.sandbox_status
            .as_ref()
            .map(tars_core::sandbox::SandboxStatus::is_available)
            .or_else(|| self.sandbox.as_ref().map(|check| check.available))
            .map(tars_core::config::default_tools_for_sandbox)
            .unwrap_or_else(tars_core::config::default_tools_for_current_platform)
    }

    pub(crate) fn active_or_cli_workspace(&self) -> Option<PathBuf> {
        self.entries
            .get(self.selected)
            .and_then(|entry| {
                entry
                    .session
                    .as_ref()
                    .and_then(|s| {
                        s.effective_definition()
                            .unwrap_or_else(|| s.definition())
                            .workspace_root
                    })
                    .or_else(|| entry.workspace_root.clone())
            })
            .or_else(|| self.options.workspace.clone())
    }

    pub(super) fn profile_matches_definition(
        &self,
        profile_name: &str,
        def: &tars_core::definition::SessionDefinition,
    ) -> bool {
        self.options
            .config
            .model_profiles()
            .get(profile_name)
            .is_some_and(|p| {
                p.provider == def.provider && p.available_models().iter().any(|m| m == &def.model)
            })
    }

    pub(super) fn unambiguous_profile_for_definition(
        &self,
        def: &tars_core::definition::SessionDefinition,
    ) -> Option<String> {
        let profiles = self.options.config.model_profiles();
        let matches: Vec<_> = profiles
            .values()
            .filter(|p| {
                p.provider == def.provider && p.available_models().iter().any(|m| m == &def.model)
            })
            .collect();
        match matches.as_slice() {
            [single] => Some(single.name.clone()),
            many if many.len() > 1 => {
                let endpoint_matches: Vec<_> = many
                    .iter()
                    .copied()
                    .filter(|p| p.endpoint == def.endpoint)
                    .collect();
                if let [single] = endpoint_matches.as_slice() {
                    Some(single.name.clone())
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub(super) fn infer_profile_for_definition(
        &self,
        def: &tars_core::definition::SessionDefinition,
        preferred_profile: Option<&str>,
    ) -> Option<String> {
        preferred_profile
            .filter(|name| self.profile_matches_definition(name, def))
            .map(str::to_owned)
            .or_else(|| {
                self.options
                    .profile
                    .as_deref()
                    .filter(|name| self.profile_matches_definition(name, def))
                    .map(str::to_owned)
            })
            .or_else(|| {
                self.options
                    .config
                    .default_profile()
                    .filter(|name| self.profile_matches_definition(name, def))
                    .map(str::to_owned)
            })
            .or_else(|| self.unambiguous_profile_for_definition(def))
    }

    pub(super) fn prepare_and_open_definition(
        &mut self,
        definition: tars_core::definition::SessionDefinition,
    ) -> Result<(String, String), String> {
        self.prepare_and_open_definition_with_profile(definition, None)
    }

    pub(super) fn prepare_and_open_definition_with_profile(
        &mut self,
        definition: tars_core::definition::SessionDefinition,
        explicit_profile: Option<String>,
    ) -> Result<(String, String), String> {
        let profile = explicit_profile
            .filter(|name| self.profile_matches_definition(name, &definition))
            .or_else(|| self.infer_profile_for_definition(&definition, None));
        let model = definition.model.clone();
        let prompt_cache = definition.prompt_cache;
        let code_execution = definition.code_execution;
        let workspace_root = definition.workspace_root.clone();
        let prepared = PreparedCreate::prepare_persistent(definition, None)
            .map_err(|error| error.to_string())?;
        let id = prepared.conversation_id().as_str().to_owned();
        let mut entry = Entry::new(id.clone(), model.clone());
        entry.profile = profile;
        entry.prompt_cache = prompt_cache;
        entry.code_execution = code_execution;
        entry.workspace_root = workspace_root;
        entry.config_generation = self.provider_config_generation;
        entry.prepared = Some(prepared);
        self.cancel_selected_user_shell();
        self.entries.push(entry);
        self.scratch_editor = input::editor();
        self.scratch_paste_store.clear();
        self.selected = self.entries.len() - 1;
        self.clear_session_overlays();
        self.seed_entry_from_history_cache(self.selected);
        self.refresh_size_flags();
        self.open();
        self.update_approval_guard();
        self.update_workspace_trust_guard();
        Ok((id, model))
    }

    pub(super) fn create_new_session(&mut self) {
        if self.quitting
            || self.confirmation.is_some()
            || self.folder_trust.is_some()
            || !self.capacity()
        {
            return;
        }
        let (definition, inherited_profile) = if let Some(entry) = self.entries.get(self.selected)
            && let Some(session) = entry.session.as_ref()
        {
            let mut current_def = session
                .effective_definition()
                .unwrap_or_else(|| session.definition());
            if entry.config_generation == self.provider_config_generation {
                let profile = session.active_profile().or_else(|| entry.profile.clone());
                self.apply_remembered_reasoning_effort(&mut current_def);
                (current_def, profile)
            } else if let Some(preset) = self.options.preset.clone() {
                let workspace_root = current_def
                    .workspace_root
                    .clone()
                    .or_else(|| self.active_or_cli_workspace())
                    .or_else(|| preset.workspace_root.clone())
                    .or_else(|| std::env::current_dir().ok());
                let tools = if !current_def.tools.is_empty() {
                    Some(current_def.tools.clone())
                } else if preset.tools.is_empty() && workspace_root.is_some() {
                    Some(self.default_workspace_tools())
                } else {
                    None
                };
                match self.resolve_preset_definition(
                    self.options.profile.as_deref(),
                    &preset,
                    workspace_root,
                    tools,
                ) {
                    Ok(mut definition) => {
                        definition.permission_mode = current_def.permission_mode;
                        if definition.model == current_def.model
                            && definition.reasoning_effort.is_none()
                        {
                            definition.reasoning_effort = current_def.reasoning_effort.clone();
                        }
                        self.apply_remembered_reasoning_effort(&mut definition);
                        let profile =
                            self.options.profile.clone().or_else(|| {
                                self.options.config.default_profile().map(str::to_owned)
                            });
                        (definition, profile)
                    }
                    Err(error) => {
                        self.notice = format!(
                            "Could not start fresh session: {} · Run /doctor or /provider",
                            crate::transcript::display_single_line(&error)
                        );
                        return;
                    }
                }
            } else {
                let profile = session.active_profile().or_else(|| entry.profile.clone());
                (current_def, profile)
            }
        } else if let Some(preset) = self.options.preset.clone() {
            let workspace_root = self
                .active_or_cli_workspace()
                .or_else(|| preset.workspace_root.clone())
                .or_else(|| std::env::current_dir().ok());
            let tools = if preset.tools.is_empty() && workspace_root.is_some() {
                Some(self.default_workspace_tools())
            } else {
                None
            };
            match self.resolve_preset_definition(
                self.options.profile.as_deref(),
                &preset,
                workspace_root,
                tools,
            ) {
                Ok(definition) => {
                    let profile = self
                        .options
                        .profile
                        .clone()
                        .or_else(|| self.options.config.default_profile().map(str::to_owned));
                    (definition, profile)
                }
                Err(error) => {
                    self.notice = format!(
                        "Could not start fresh session: {} · Run /doctor or /provider",
                        crate::transcript::display_single_line(&error)
                    );
                    return;
                }
            }
        } else if !self.options.no_config {
            self.notice = "No model provider configured yet; add one with /provider".into();
            self.open_provider_wizard();
            return;
        } else {
            self.notice =
                "No active session or model preset under --no-config; omit --no-config or pass --config FILE"
                    .into();
            return;
        };

        match self.prepare_and_open_definition_with_profile(definition, inherited_profile) {
            Ok((id, model)) => {
                let short_id = id.get(..8).unwrap_or(&id);
                self.notice = format!(
                    "Started fresh session {short_id} ({})",
                    crate::transcript::display_single_line(&model)
                );
            }
            Err(error) => {
                self.notice = format!(
                    "Could not start fresh session: {} · Run /doctor or /provider",
                    crate::transcript::display_single_line(&error)
                );
            }
        }
    }

    pub(super) fn apply_remembered_reasoning_effort(
        &self,
        definition: &mut tars_core::definition::SessionDefinition,
    ) {
        if self.options.no_config || definition.reasoning_effort.is_some() {
            return;
        }
        if let Some(remembered) = self
            .model_reasoning_preferences
            .get(definition.model.trim())
            && let Ok(valid) = tars_core::definition::validate_effort_for_model(
                remembered,
                definition.enabled_reasoning_efforts.as_deref(),
            )
        {
            definition.reasoning_effort = Some(valid);
        }
    }

    pub(super) fn persist_model_reasoning_preference(
        &mut self,
        model: String,
        effort: Option<String>,
    ) {
        let model = model.trim().to_owned();
        if model.is_empty() || model.chars().any(char::is_control) {
            return;
        }
        match effort {
            Some(val) => {
                self.model_reasoning_preferences
                    .insert(model.clone(), val.clone());
                let host = self.host.clone();
                if self.capacity() && tokio::runtime::Handle::try_current().is_ok() {
                    self.spawn_job(None, super::jobs::JobKind::ModelPreference, async move {
                        let _ = host.record_model_reasoning_effort(model, val).await;
                        Message::ModelPreferenceRecorded
                    });
                }
            }
            None => {
                self.model_reasoning_preferences.remove(&model);
                let host = self.host.clone();
                if self.capacity() && tokio::runtime::Handle::try_current().is_ok() {
                    self.spawn_job(None, super::jobs::JobKind::ModelPreference, async move {
                        let _ = host.clear_model_reasoning_effort(model).await;
                        Message::ModelPreferenceRecorded
                    });
                }
            }
        }
    }

    pub(super) fn resolve_preset_definition(
        &self,
        profile: Option<&str>,
        preset: &tars_core::definition::SessionDefinition,
        workspace_root: Option<PathBuf>,
        tools: Option<Vec<tars_core::definition::WorkspaceTool>>,
    ) -> Result<tars_core::definition::SessionDefinition, String> {
        let mut definition = if self.options.config.preset(profile).ok().flatten().is_some() {
            self.options
                .config
                .definition(
                    profile,
                    tars_core::config::DefinitionOverrides {
                        model: (!preset.model.trim().is_empty()).then(|| preset.model.clone()),
                        workspace_root,
                        tools,
                        code_execution_enabled: self.options.code_execution_enabled,
                        ..Default::default()
                    },
                )
                .map_err(|error| error.to_string())?
        } else {
            let mut definition = preset.clone();
            definition.workspace_root = workspace_root;
            if let Some(tools) = tools {
                definition.tools = tools;
            }
            definition
        };
        self.apply_remembered_reasoning_effort(&mut definition);
        Ok(definition)
    }

    pub(super) fn create_default_startup_session(&mut self) {
        if self.quitting
            || self.confirmation.is_some()
            || self.folder_trust.is_some()
            || self.panel.is_some()
            || !self.capacity()
        {
            return;
        }
        if self
            .entries
            .iter()
            .any(|entry| entry.session.is_some() || entry.busy.is_some())
        {
            return;
        }
        let Some(preset) = self.options.preset.clone() else {
            return;
        };
        let workspace_root = self
            .options
            .workspace
            .clone()
            .or_else(|| preset.workspace_root.clone())
            .or_else(|| std::env::current_dir().ok());
        let tools = if preset.tools.is_empty() && workspace_root.is_some() {
            Some(self.default_workspace_tools())
        } else {
            None
        };
        let definition = match self.resolve_preset_definition(
            self.options.profile.as_deref(),
            &preset,
            workspace_root,
            tools,
        ) {
            Ok(definition) => definition,
            Err(error) => {
                self.notice = format!(
                    "Could not start default session: {} · Run /doctor or /new",
                    crate::transcript::display_single_line(&error)
                );
                return;
            }
        };
        if let Err(error) = self.prepare_and_open_definition(definition) {
            self.notice = format!(
                "Could not start default session: {} · Run /doctor or /new",
                crate::transcript::display_single_line(&error)
            );
        }
    }

    pub(super) fn resume_command(&mut self, arg: &str) {
        self.clear_session_overlays();
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            self.pending_resume_selector = None;
            self.list();
            let selected = self
                .matching_sessions("")
                .iter()
                .position(|&index| index == self.selected)
                .unwrap_or(0);
            self.panel = Some(super::commands::Panel::Sessions {
                query: String::new(),
                selected,
                current_workspace_only: false,
            });
            return;
        }
        if !self.listing && !self.capacity() {
            return;
        }
        self.pending_resume_selector = Some(trimmed.to_owned());
        self.list();
    }

    pub(super) fn switch_profile_model(&mut self, profile_name: &str, model_id: Option<&str>) {
        if self.quitting || self.confirmation.is_some() || self.folder_trust.is_some() {
            return;
        }
        let trimmed = profile_name.trim();
        if trimmed.is_empty() || !self.options.config.model_profiles().contains_key(trimmed) {
            self.notice = format!(
                "Profile '{}' not found (or no profiles in config.toml); use /provider",
                crate::transcript::display_single_line(trimmed)
            );
            return;
        }
        let explicit_model = model_id
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned);
        if let Some(m) = &explicit_model
            && m.chars().any(char::is_control)
        {
            self.notice = "Model identifier must not contain control characters".into();
            return;
        }

        if let Some(entry) = self.entries.get(self.selected)
            && let Some(session) = entry.session.clone()
        {
            if entry.turn_in_flight || entry.busy == Some("submitting") {
                self.notice =
                    "Cannot switch models while a turn is running; wait or press Esc to interrupt"
                        .into();
                self.refresh_viewport_height();
                self.dirty = true;
                return;
            }
            if let Some(busy_label) = entry.busy {
                self.notice = format!(
                    "Cannot switch models while session is {busy_label}; wait for it to finish"
                );
                self.refresh_viewport_height();
                self.dirty = true;
                return;
            }
            let current_effective_def = session
                .effective_definition()
                .unwrap_or_else(|| session.definition());
            let mut resolved_def = match self.options.config.definition(
                Some(trimmed),
                tars_core::config::DefinitionOverrides {
                    model: explicit_model.clone(),
                    workspace_root: current_effective_def.workspace_root.clone(),
                    tools: (!current_effective_def.tools.is_empty())
                        .then(|| current_effective_def.tools.clone()),
                    code_execution_enabled: self.options.code_execution_enabled,
                    ..Default::default()
                },
            ) {
                Ok(definition) => definition,
                Err(error) => {
                    self.notice = format!(
                        "Could not switch to profile {}: {} · Run /doctor or /provider",
                        crate::transcript::display_single_line(trimmed),
                        crate::transcript::display_single_line(&error.to_string())
                    );
                    self.refresh_viewport_height();
                    self.dirty = true;
                    return;
                }
            };
            self.apply_remembered_reasoning_effort(&mut resolved_def);
            let target = tars_core::definition::ModelSwitchTarget::from_definition(
                Some(trimmed.to_owned()),
                &resolved_def,
            );
            match session.switch_model(target) {
                Ok(outcome) => {
                    let profile_preset = self
                        .options
                        .config
                        .definition(
                            Some(trimmed),
                            tars_core::config::DefinitionOverrides {
                                model: explicit_model,
                                code_execution_enabled: self.options.code_execution_enabled,
                                ..Default::default()
                            },
                        )
                        .ok();
                    let eff = session
                        .effective_definition()
                        .unwrap_or_else(|| resolved_def.clone());
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        entry.model = outcome.current_model.clone();
                        entry.profile = Some(trimmed.to_owned());
                        entry.prompt_cache = eff.prompt_cache;
                        entry.code_execution = eff.code_execution;
                        entry.updated_at_ms = session.updated_at_ms();
                        entry.config_generation = self.provider_config_generation;
                        if outcome.changed {
                            entry.notice.clear();
                        }
                    }
                    self.options.profile = Some(trimmed.to_owned());
                    self.options.preset = profile_preset.or(Some(resolved_def));
                    if !outcome.changed {
                        self.notice = format!(
                            "Already using profile {} ({}) in current session",
                            crate::transcript::display_single_line(trimmed),
                            crate::transcript::display_single_line(&outcome.current_model),
                        );
                    } else if outcome.stripped_sealed_blocks > 0 {
                        self.notice = format!(
                            "Stripped {} incompatible thinking block(s) for {} ({})",
                            outcome.stripped_sealed_blocks,
                            crate::transcript::display_single_line(trimmed),
                            crate::transcript::display_single_line(&outcome.current_model),
                        );
                    } else {
                        self.notice.clear();
                    }
                }
                Err(error) => {
                    self.notice = match error {
                        tars_core::application::ApplicationError::Session(
                            tars_core::session::SessionError::Busy { .. },
                        ) => "Cannot switch models while a turn is running; wait or press Esc to interrupt"
                            .into(),
                        tars_core::application::ApplicationError::Compacting => {
                            "Cannot switch models while session is compacting; wait for it to finish"
                                .into()
                        }
                        tars_core::application::ApplicationError::Saving => {
                            "Cannot switch models while session is saving; try again in a moment"
                                .into()
                        }
                        tars_core::application::ApplicationError::RewindBlocked(reason)
                        | tars_core::application::ApplicationError::ForkNotReady(reason) => {
                            format!(
                                "Cannot switch models: {}",
                                crate::transcript::display_single_line(&reason)
                            )
                        }
                        tars_core::application::ApplicationError::SaveBlocked(store_err) => {
                            format!(
                                "Cannot switch models while session save is blocked ({}); retry or export first",
                                crate::transcript::display_single_line(&store_err.to_string())
                            )
                        }
                        other => format!(
                            "Could not switch to profile {}: {} · Run /doctor or /provider",
                            crate::transcript::display_single_line(trimmed),
                            crate::transcript::display_single_line(&other.to_string())
                        ),
                    };
                }
            }
            self.refresh_viewport_height();
            self.dirty = true;
            return;
        }

        if !self.capacity() {
            return;
        }
        let active_or_cli_ws = self.active_or_cli_workspace();
        let base_def = match self.options.config.definition(
            Some(trimmed),
            tars_core::config::DefinitionOverrides {
                model: explicit_model.clone(),
                workspace_root: active_or_cli_ws.clone(),
                code_execution_enabled: self.options.code_execution_enabled,
                ..Default::default()
            },
        ) {
            Ok(definition) => definition,
            Err(error) => {
                self.notice = format!(
                    "Could not switch to profile {}: {} · Run /doctor or /provider",
                    crate::transcript::display_single_line(trimmed),
                    crate::transcript::display_single_line(&error.to_string())
                );
                return;
            }
        };
        let workspace_root = active_or_cli_ws
            .or_else(|| base_def.workspace_root.clone())
            .or_else(|| std::env::current_dir().ok());
        let needs_tools = base_def.tools.is_empty() && workspace_root.is_some();
        let mut definition = if base_def.workspace_root != workspace_root || needs_tools {
            let tools = needs_tools.then(|| self.default_workspace_tools());
            match self.options.config.definition(
                Some(trimmed),
                tars_core::config::DefinitionOverrides {
                    model: explicit_model.clone(),
                    workspace_root,
                    tools,
                    code_execution_enabled: self.options.code_execution_enabled,
                    ..Default::default()
                },
            ) {
                Ok(definition) => definition,
                Err(error) => {
                    self.notice = format!(
                        "Could not switch to profile {}: {} · Run /doctor or /provider",
                        crate::transcript::display_single_line(trimmed),
                        crate::transcript::display_single_line(&error.to_string())
                    );
                    return;
                }
            }
        } else {
            base_def
        };
        self.apply_remembered_reasoning_effort(&mut definition);
        match self
            .prepare_and_open_definition_with_profile(definition.clone(), Some(trimmed.to_owned()))
        {
            Ok((_id, _model)) => {
                let profile_preset = self
                    .options
                    .config
                    .definition(
                        Some(trimmed),
                        tars_core::config::DefinitionOverrides {
                            model: explicit_model,
                            code_execution_enabled: self.options.code_execution_enabled,
                            ..Default::default()
                        },
                    )
                    .ok();
                self.options.profile = Some(trimmed.to_owned());
                self.options.preset = profile_preset.or(Some(definition));
                self.notice.clear();
            }
            Err(error) => {
                self.notice = format!(
                    "Could not switch to profile {}: {} · Run /doctor or /provider",
                    crate::transcript::display_single_line(trimmed),
                    crate::transcript::display_single_line(&error)
                );
            }
        }
    }

    pub(super) fn list(&mut self) {
        if self.listing || !self.capacity() {
            return;
        }
        self.listing = true;
        let generation = self.list_generation;
        let host = self.host.clone();
        self.spawn_job(None, super::jobs::JobKind::List, async move {
            let (listed, prefs) = tokio::join!(host.list(), host.list_model_reasoning_efforts());
            Message::ListedWithPreferences(generation, listed, prefs.unwrap_or_default())
        });
    }
    pub(super) fn open(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let theme = self.theme();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.session.is_some() || entry.busy.is_some() {
            return;
        }
        // Reopen changes the UI instance key. Old completions can never update it.
        entry.clear_progress();
        entry.set_turn_error(None, 0, &theme);
        entry.tools = super::tool_progress::ToolView::default();
        entry.key.generation += 1;
        entry.approvals_rx = None;
        entry.clarifications_rx = None;
        entry.session_events_rx = None;
        entry.active_bg_count = 0;
        entry.child_progress.clear();
        entry.known_agent_names.clear();
        entry.viewed_agent_id = None;
        entry.viewed_agent_label = None;
        entry.viewed_agent_dirty = false;
        if let Some(tok) = entry.user_shell_cancel.take() {
            tok.cancel();
        }
        entry.user_shell_running = None;
        entry.user_shell_cards.clear();
        entry.rebuild_user_shell_lines(0, &theme);
        entry.pending_shell_context.clear();
        entry.approval_queue.clear();
        entry.approval_reason = None;
        entry.approval_scroll = 0;
        entry.clear_clarifications(Some("session reopened"));
        entry.workspace_rules_trust = None;
        entry.workspace_agents_trust = None;
        entry.workspace_mcp_trust = None;
        entry.mcp_servers.clear();
        entry.material_version = None;
        entry.requested_material_version = None;
        entry.superseded_material_version = None;
        entry.material_retry_after = None;
        entry.repair_job = None;
        entry.pending_repair_submit = None;
        entry.clear_history();
        entry.refreshing = false;
        entry.wrapping = false;
        entry.turn_in_flight = false;
        entry.turn_started_at = None;
        entry.scroll = None;
        entry.has_unread_output = false;
        entry.queued_prompts.clear();
        entry.queue_paused = false;
        entry.execution = "No work in this instance".into();
        entry.set_busy("opening", now);
        let key = entry.key.clone();
        let prepared = entry.prepared.clone();
        let host = self.host.clone();
        self.spawn_job(Some(key.clone()), super::jobs::JobKind::Open, async move {
            let result = match prepared {
                Some(prepared) => host.create(prepared).await,
                None => host.open(key.id.clone().into()).await,
            };
            Message::Opened(key, result)
        });
    }
    pub(super) fn submit(&mut self) {
        self.at_popup = None;
        if !self.capacity() {
            return;
        }
        let raw_text = self.active_editor().lines().join("\n");
        let text = self.expand_active_draft(&raw_text);
        if !text.contains('\n') {
            let trimmed = text.trim();
            if self.entries.get(self.selected).is_some()
                && (trimmed == "/image"
                    || trimmed.starts_with("/image ")
                    || trimmed.starts_with("/image\t"))
            {
                let entry = &mut self.entries[self.selected];
                if entry.viewed_agent_id.is_some() {
                    entry.notice =
                        "Viewing child agent (read-only); run /agents main to attach images".into();
                    return;
                }
                if entry.busy.is_some() {
                    entry.notice = "Input retained; wait for the current session operation".into();
                    return;
                }
                let arg = trimmed.strip_prefix("/image").unwrap_or("").trim();
                if self.image_command(arg)
                    && let Some(entry) = self.entries.get_mut(self.selected)
                {
                    entry.editor = input::editor();
                    entry.paste_store.clear();
                    entry.reset_history_cursor();
                }
                return;
            }
            if let Some(rest) = trimmed.strip_prefix('/') {
                let clean = rest.trim();
                if let Some(cmd_idx) = Self::exact_command_index(clean) {
                    *self.active_editor_mut() = input::editor();
                    self.clear_active_paste_store();
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        entry.reset_history_cursor();
                    }
                    self.command(cmd_idx, clean);
                    return;
                }
                self.refresh_custom_commands();
                let (word, raw_args) = clean
                    .split_once(char::is_whitespace)
                    .map_or((clean, ""), |(w, r)| (w, r.trim_start()));
                if let Some(custom_cmd) = self.custom_commands.commands.get(word).cloned() {
                    let expanded =
                        tars_core::commands::expand_command_template(&custom_cmd.body, raw_args);
                    if expanded.trim().is_empty() {
                        *self.active_editor_mut() = input::editor();
                        self.clear_active_paste_store();
                        if let Some(entry) = self.entries.get_mut(self.selected) {
                            entry.reset_history_cursor();
                        }
                        self.set_active_notice(format!(
                            "Custom command '/{}' expanded to an empty prompt.",
                            tars_core::permission::escape_untrusted_text(&custom_cmd.name)
                        ));
                        return;
                    }
                    self.submit_expanded_prompt(expanded, true);
                    return;
                }
                if let Some(skill_name) = word.strip_prefix("skill:") {
                    if let Some(prompt) = self.build_skill_command_prompt(skill_name, raw_args) {
                        self.submit_expanded_prompt(prompt, true);
                    }
                    return;
                }
            }
        }
        self.submit_expanded_prompt(text, true);
    }

    pub(super) fn submit_user_shell(&mut self) {
        if !self.capacity() {
            return;
        }
        let raw_text = self.active_editor().lines().join("\n");
        let text = self.expand_active_draft(&raw_text);
        let trimmed = text.trim();
        let (silent, cmd_slice) = match trimmed.strip_prefix('!') {
            Some(rest) => (false, rest.trim()),
            None => (true, trimmed),
        };
        if cmd_slice.is_empty() {
            self.set_active_notice("Enter a shell command after !, or Esc to cancel");
            return;
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to run a shell command".into();
            return;
        };
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open a session first to run a shell command".into();
            return;
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Read-only child agent view; run /agents main first".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation".into();
            return;
        }
        if entry.user_shell_running.is_some() {
            entry.notice =
                "A user shell command is already running; Ctrl-B to background or Esc to cancel"
                    .into();
            return;
        }
        let cmd = cmd_slice.to_owned();
        let now = self.clock.now();
        let cancel = causa::kernel::CancellationToken::new();
        entry.editor = input::editor();
        entry.paste_store.clear();
        entry.reset_history_cursor();
        entry.user_shell_running = Some((cmd.clone(), now, silent));
        entry.user_shell_cancel = Some(cancel.clone());
        entry.notice = if silent {
            "Running local user shell (silent)… Ctrl-B background · Esc cancel".into()
        } else {
            "Running user shell (attached to next turn)… Ctrl-B background · Esc cancel".into()
        };
        let key = entry.key.clone();
        self.shell_mode = false;
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::RunUserShell,
            async move {
                let res = session.run_user_shell(cmd.clone(), None, cancel).await;
                Message::UserShellFinished(key, cmd, silent, res)
            },
        );
        self.refresh_viewport_height();
    }

    pub(super) fn background_active_command(&mut self) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "No active foreground command to move to background".into();
            return;
        };
        let Some(session) = entry.session.clone() else {
            entry.notice = "No active foreground command to move to background".into();
            return;
        };
        match session.background_active_command() {
            Ok(Some(cmd_id)) => {
                entry.active_bg_count = session.active_background_tasks();
                let has_running_tool_cmd = entry.tools.calls.iter().any(|call| {
                    call.tool_name == "run_command"
                        && call.phase == tars_core::session::ToolPhase::Running
                });
                if entry.user_shell_running.is_some() && !has_running_tool_cmd {
                    entry.user_shell_running = None;
                    entry.user_shell_cancel = None;
                }
                entry.notice = format!("Moved {cmd_id} to background");
                self.refresh_viewport_height();
            }
            Ok(None) => {
                entry.notice = "No active foreground command to move to background".into();
            }
            Err(err) => {
                entry.notice = format!(
                    "Background handoff failed: {}",
                    crate::transcript::display_single_line(&err.to_string())
                );
            }
        }
    }

    pub(super) fn cancel_selected_user_shell(&mut self) {
        if let Some(entry) = self.entries.get_mut(self.selected)
            && let Some(tok) = entry.user_shell_cancel.take()
        {
            tok.cancel();
        }
    }

    pub(super) fn submit_expanded_prompt(&mut self, text: String, clear_editor_on_submit: bool) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            if !text.trim().is_empty() {
                self.notice =
                    "No active session — type /new (or F2) to create one, or /sessions to resume"
                        .into();
            }
            return;
        };
        if entry.session.is_none() {
            if !text.trim().is_empty() {
                entry.notice =
                    "Session is not open — press /open (or F3) first, or /new to create one".into();
            }
            return;
        }
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to send input".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Input retained; wait for the current session operation".into();
            return;
        }
        let has_text = !text.trim().is_empty();
        let has_images = !entry.pending_images.is_empty();
        if !has_text && !has_images {
            return;
        }
        if entry.is_turn_running() {
            if entry.queued_prompts.len() >= super::state::MAX_QUEUED_PROMPTS {
                entry.notice = format!(
                    "Queue full (max {}); /queue to inspect or clear",
                    super::state::MAX_QUEUED_PROMPTS
                );
                return;
            }
            let images = std::mem::take(&mut entry.pending_images);
            let image_count = images.len();
            entry
                .queued_prompts
                .push_back(super::state::QueuedPrompt::new(text.clone(), images));
            if clear_editor_on_submit {
                entry.editor = input::editor();
                entry.paste_store.clear();
            }
            if !has_text {
                entry.reset_history_cursor();
            }
            let count = entry.queued_prompts.len();
            let image_suffix = if image_count > 0 && !has_text {
                format!(" with {image_count} image(s)")
            } else if image_count > 0 {
                format!(" (+{image_count} image(s))")
            } else {
                String::new()
            };
            entry.notice = if entry.queue_paused {
                format!("Queued message{image_suffix} ({count} waiting, paused); /queue to manage")
            } else {
                format!("Queued message{image_suffix} ({count} waiting); /queue to manage")
            };
            if has_text {
                self.record_input_history(self.selected, &text);
            }
            self.refresh_viewport_height();
            return;
        }
        let prompt_text = text.clone();
        let prompt =
            super::state::QueuedPrompt::new(text, std::mem::take(&mut entry.pending_images));
        match self.submit_prompt_at(self.selected, prompt, clear_editor_on_submit) {
            Ok(()) => {
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    entry.queue_paused = false;
                }
                self.refresh_viewport_height();
            }
            Err((err, returned)) => {
                let mut needs_repair_flow = false;
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    entry.pending_images = returned.images;
                    if let Some(reason) = &err {
                        if !clear_editor_on_submit {
                            entry.notice = retained_input_notice(reason);
                        }
                        if matches!(
                            reason,
                            tars_core::application::ApplicationError::Repair(
                                tars_core::application::RepairError::Materials(_)
                            )
                        ) {
                            needs_repair_flow = true;
                        }
                    }
                }
                if needs_repair_flow {
                    self.begin_submit_repair(self.selected, prompt_text, clear_editor_on_submit);
                }
                self.refresh_viewport_height();
            }
        }
    }

    pub(super) fn submit_text(&mut self, text: String, push_history: bool) {
        let _ = self.submit_text_at(self.selected, text, push_history);
    }

    pub(super) fn submit_text_at(
        &mut self,
        index: usize,
        text: String,
        push_history: bool,
    ) -> Result<(), tars_core::application::ApplicationError> {
        match self.submit_prompt_at(index, super::state::QueuedPrompt::from(text), push_history) {
            Ok(()) => Ok(()),
            Err((Some(reason), _)) => Err(reason),
            Err((None, _)) => Ok(()),
        }
    }

    pub(super) fn submit_prompt_at(
        &mut self,
        index: usize,
        prompt: super::state::QueuedPrompt,
        push_history: bool,
    ) -> Result<
        (),
        (
            Option<tars_core::application::ApplicationError>,
            super::state::QueuedPrompt,
        ),
    > {
        if !self.capacity() {
            return Err((None, prompt));
        }
        let theme = self.theme();
        let Some(entry) = self.entries.get_mut(index) else {
            return Err((None, prompt));
        };
        let Some(session) = entry.session.clone() else {
            return Err((None, prompt));
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to send input".into();
            return Err((None, prompt));
        }
        if entry.busy.is_some() {
            entry.notice = "Input retained; wait for the current session operation".into();
            return Err((None, prompt));
        }
        let has_text = !prompt.text.trim().is_empty();
        if !has_text && prompt.images.is_empty() {
            return Err((None, prompt));
        }
        let history_entry = prompt.text.clone();
        let shell_prefix = (!entry.pending_shell_context.is_empty())
            .then(|| entry.pending_shell_context.join("\n\n"));
        let submitted_text = match &shell_prefix {
            Some(prefix) if has_text => format!("{prefix}\n\n{}", prompt.text),
            Some(prefix) => prefix.clone(),
            None => prompt.text.clone(),
        };
        let progress = session.subscribe_progress();
        let submit_result = if prompt.images.is_empty() {
            let request = SubmitRequest {
                request_key: new_block_id().0.to_string(),
                blocks: vec![tars_core::application::text_input(submitted_text)],
            };
            session.submit(request).map_err(|rejected| rejected.reason)
        } else {
            let text_opt = (has_text || shell_prefix.is_some()).then_some(submitted_text.as_str());
            session.submit_with_images(new_block_id().0.to_string(), text_opt, &prompt.images)
        };
        match submit_result {
            Err(reason) => {
                if push_history {
                    entry.notice = retained_input_notice(&reason);
                }
                Err((Some(reason), prompt))
            }
            Ok(receipt) => {
                entry.pending_shell_context.clear();
                entry.set_turn_error(None, 0, &theme);
                if push_history {
                    entry.editor = input::editor();
                    entry.paste_store.clear();
                    entry.pending_images.clear();
                    if !has_text {
                        entry.reset_history_cursor();
                    }
                }
                let media_refs: Vec<causa::kernel::MediaRef> = prompt
                    .images
                    .iter()
                    .map(tars_core::media::PreparedImage::media_ref)
                    .collect();
                let echo_text = has_text.then_some(prompt.text.as_str());
                if entry.refreshing {
                    entry.superseded_material_version = entry.requested_material_version.clone();
                }
                entry.transcript = Arc::new(
                    entry
                        .transcript
                        .with_appended_user_echo(echo_text, &media_refs),
                );
                if entry.transcript.text.len() <= 64 * 1024 && self.view_width > 0 {
                    entry.rows = Some(Rows::wrap_with_thinking(
                        entry.transcript.clone(),
                        self.view_width,
                        &theme,
                        &entry.thinking,
                    ));
                } else {
                    entry.rows = None;
                }
                entry.turn_in_flight = true;
                entry.turn_started_at = Some(self.clock.now());
                entry.work = Some(receipt.work.clone());
                entry.bind_progress(progress);
                entry.execution = "Running".into();
                entry.notice = "Input accepted; Ctrl-C cancels this work".into();
                entry.scroll = None;
                entry.has_unread_output = false;
                let key = entry.key.clone();
                self.spawn_job(Some(key.clone()), super::jobs::JobKind::Work, async move {
                    let result = loop {
                        match session.wait(&receipt.work, Duration::from_secs(30)).await {
                            Ok(observation) => {
                                if let WorkState::Finished(result) = observation.state {
                                    break Ok((result, observation.tools));
                                }
                            }
                            Err(error) => break Err(error.to_string()),
                        }
                    };
                    Message::Finished(key, receipt.work, result)
                });
                if push_history && has_text {
                    self.record_input_history(index, &history_entry);
                }
                if index == self.selected && self.find.is_some() {
                    self.recompute_find_matches(false);
                }
                Ok(())
            }
        }
    }

    pub(super) fn check_folder_trust(&mut self, workspace: PathBuf) {
        if !self.capacity() {
            return;
        }
        let host = self.host.clone();
        let ws = workspace.clone();
        self.spawn_job(None, super::jobs::JobKind::CheckFolderTrust, async move {
            let meta_check = super::jobs::blocking({
                let ws = ws.clone();
                move || match std::fs::metadata(&ws) {
                    Ok(meta) if meta.is_dir() => Ok(std::fs::canonicalize(&ws).unwrap_or(ws)),
                    Ok(_) => Err(format!("not a directory: {}", ws.display())),
                    Err(err) => Err(format!("{}: {err}", ws.display())),
                }
            })
            .await;
            let check = match meta_check {
                Ok(Ok(canonical)) => match host.is_workspace_folder_trusted(&canonical).await {
                    Ok(true) => super::jobs::FolderTrustCheck::Trusted(canonical),
                    Ok(false) => super::jobs::FolderTrustCheck::Untrusted(None),
                    Err(err) => super::jobs::FolderTrustCheck::Untrusted(Some(err.to_string())),
                },
                Ok(Err(reason)) => super::jobs::FolderTrustCheck::InvalidWorkspace(reason),
                Err(err) => super::jobs::FolderTrustCheck::InvalidWorkspace(err.to_string()),
            };
            Message::FolderTrustChecked(workspace, check)
        });
    }

    /// Refresh the in-memory trusted workspace cache in the background without
    /// ever displaying [`FolderTrustWizard`] or writing `trusted_workspaces`.
    pub(super) fn refresh_folder_trust_cache(&mut self, workspace: PathBuf) {
        if !self.options.check_folder_trust
            || self.is_workspace_trusted_cached(&workspace)
            || tokio::runtime::Handle::try_current().is_err()
            || !self.capacity()
        {
            return;
        }
        let host = self.host.clone();
        let ws = workspace.clone();
        self.spawn_job(
            None,
            super::jobs::JobKind::CheckFolderTrustSilent,
            async move {
                let canonical = super::jobs::blocking({
                    let ws = ws.clone();
                    move || match std::fs::metadata(&ws) {
                        Ok(meta) if meta.is_dir() => Some(std::fs::canonicalize(&ws).unwrap_or(ws)),
                        _ => None,
                    }
                })
                .await
                .ok()
                .flatten();
                let trusted_canonical = match canonical {
                    Some(canon) => match host.is_workspace_folder_trusted(&canon).await {
                        Ok(true) => Some(canon),
                        Ok(false) | Err(_) => None,
                    },
                    None => None,
                };
                Message::FolderTrustCheckedSilent(workspace, trusted_canonical)
            },
        );
    }

    pub(super) fn finish_startup_after_trust(&mut self, invalid_workspace: Option<String>) {
        if !self.options.no_config && self.options.preset.is_some() {
            self.create_default_startup_session();
        } else if let Some(reason) = invalid_workspace {
            self.invalid_startup_workspace = true;
            self.notice = format!(
                "Invalid workspace: {} · run /new (F2) or pass --workspace",
                crate::transcript::display_single_line(&reason)
            );
        } else {
            self.notice =
                "No model configured · run /provider, /new (F2), or configure ~/.tars/config.toml"
                    .into();
        }
    }

    pub(super) fn confirm_folder_trust(&mut self) {
        if !self.capacity() {
            return;
        }
        let Some(wizard) = self.folder_trust.as_mut() else {
            return;
        };
        if wizard.saving || wizard.is_guarded(self.clock.now()) {
            return;
        }
        wizard.saving = true;
        wizard.error.clear();
        let workspace = wizard.workspace_root.clone();
        let host = self.host.clone();
        self.spawn_job(
            None,
            super::jobs::JobKind::TrustWorkspaceFolder,
            async move {
                let result = match host.trust_workspace_folder(&workspace).await {
                    Ok(()) => {
                        let ws_for_canon = workspace.clone();
                        let canonical =
                            super::jobs::blocking(move || std::fs::canonicalize(&ws_for_canon))
                                .await
                                .ok()
                                .and_then(Result::ok)
                                .unwrap_or_else(|| workspace.clone());
                        Ok(canonical)
                    }
                    Err(err) => Err(err.to_string()),
                };
                Message::FolderTrustSaved(workspace, result)
            },
        );
    }

    pub(super) fn show_trust_status(&mut self) {
        let active_session = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref());
        let (workspace_root, rules_line, agents_line, mcp_line) =
            if let Some(session) = active_session {
                let def = session
                    .effective_definition()
                    .unwrap_or_else(|| session.definition());
                let report = session.open_report();
                let rules_line = report.workspace_rules.file_path.as_ref().map(|path| {
                    let escaped =
                        tars_core::permission::escape_untrusted_text(&path.display().to_string());
                    let status = if session.workspace_rules_trusted() {
                        "Trusted (or not present)".to_owned()
                    } else {
                        format!(
                            "Not trusted ({} allow rule(s) pending)",
                            report.workspace_rules.allow_rules.len()
                        )
                    };
                    format!(".tars/permissions.toml ({escaped}): {status}")
                });
                let agents_line = report.workspace_agents.agents_dir.as_ref().map(|dir| {
                    let escaped_dir =
                        tars_core::permission::escape_untrusted_text(&dir.display().to_string());
                    let status = if report.workspace_agents.trusted {
                        "Trusted (or not present)".to_owned()
                    } else {
                        let names: Vec<String> = report
                            .workspace_agents
                            .untrusted_agents
                            .iter()
                            .map(|n| tars_core::permission::escape_untrusted_text(n))
                            .collect();
                        format!(
                            "Not trusted ({} pending: {})",
                            names.len(),
                            names.join(", ")
                        )
                    };
                    format!(".tars/agents/*.md ({escaped_dir}): {status}")
                });
                let mcp_line = report.workspace_mcp.file_path.as_ref().map(|path| {
                    let escaped =
                        tars_core::permission::escape_untrusted_text(&path.display().to_string());
                    let status = if let Some(reason) = &report.workspace_mcp.malformed_reason {
                        format!(
                            "Not trusted (malformed: {})",
                            tars_core::permission::escape_untrusted_text(reason)
                        )
                    } else if session.workspace_mcp_trusted() {
                        "Trusted (or not present)".to_owned()
                    } else {
                        let pending_count = session
                            .pending_workspace_mcp_trust()
                            .map_or(0, |p| p.servers.len());
                        format!("Not trusted ({pending_count} server(s) pending)")
                    };
                    format!(".tars/mcp.json ({escaped}): {status}")
                });
                (def.workspace_root, rules_line, agents_line, mcp_line)
            } else {
                let ws = self
                    .active_or_cli_workspace()
                    .or_else(|| self.startup_workspace_root())
                    .or_else(|| std::env::current_dir().ok());
                (ws, None, None, None)
            };

        let Some(workspace) = workspace_root else {
            self.panel = Some(super::commands::Panel::Info {
                title: super::commands::TRUST_PANEL_TITLE.into(),
                kind: super::commands::InfoKind::Plain,
                lines: vec![
                    "Workspace: none (not bound to a folder)".into(),
                    String::new(),
                    "Run 'tars trust revoke' to revoke folder trust".into(),
                ],
                scroll: 0,
            });
            return;
        };

        if !self.capacity() {
            return;
        }
        self.panel = Some(super::commands::Panel::Info {
            title: super::commands::TRUST_PANEL_TITLE.into(),
            kind: super::commands::InfoKind::Plain,
            lines: vec!["Loading workspace trust status...".into()],
            scroll: 0,
        });
        let host = self.host.clone();
        self.spawn_job(None, super::jobs::JobKind::LoadTrustStatus, async move {
            let folder_status = match host.is_workspace_folder_trusted(&workspace).await {
                Ok(true) => "Trusted".to_owned(),
                Ok(false) => "Not trusted".to_owned(),
                Err(err) => format!(
                    "Error checking folder trust: {}",
                    tars_core::permission::escape_untrusted_text(&err.to_string())
                ),
            };
            let escaped_ws =
                tars_core::permission::escape_untrusted_text(&workspace.display().to_string());
            let mut lines = vec![
                "Workspace path:".to_owned(),
                format!("  {escaped_ws}"),
                format!("Folder trust (trusted_workspaces): {folder_status}"),
            ];
            if let Some(rules) = rules_line {
                lines.push(rules);
            }
            if let Some(agents) = agents_line {
                lines.push(agents);
            }
            if let Some(mcp) = mcp_line {
                lines.push(mcp);
            }
            lines.push(String::new());
            lines.push("Run 'tars trust revoke' to revoke folder trust".into());
            Message::TrustStatusLoaded(lines)
        });
    }

    pub(super) fn run_doctor(&mut self) {
        if !self.capacity() {
            return;
        }
        self.panel = Some(super::commands::Panel::Info {
            title: super::commands::DOCTOR_PANEL_TITLE.into(),
            kind: super::commands::InfoKind::Plain,
            lines: vec!["Running diagnostics...".into()],
            scroll: 0,
        });
        let config = self.options.config.clone();
        let config_path = self.options.config_path.clone();
        let config_disabled = self.options.no_config;
        let profile = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.profile().map(str::to_owned))
            .or_else(|| self.options.profile.clone());
        let store_dir = self.options.store.clone();
        let recovery_dir = self.options.recovery_dir.clone();
        let active_def = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref())
            .map(|s| s.effective_definition().unwrap_or_else(|| s.definition()));
        let workspace_root = active_def
            .as_ref()
            .and_then(|def| def.workspace_root.clone());
        let active_tools = active_def.map(|def| def.tools);
        let sandbox_status = self.sandbox_status.clone();
        let external_tools = self.external_tools.clone();
        let user_rules_path = self.user_rules_path.clone();
        let credentials_path = self.credentials_path.clone();

        self.spawn_job(None, super::jobs::JobKind::Doctor, async move {
            let result = super::jobs::blocking(move || {
                let input = tars_core::doctor::DoctorInput {
                    version: env!("CARGO_PKG_VERSION"),
                    config: &config,
                    config_path: config_path.as_deref(),
                    config_disabled,
                    profile: profile.as_deref(),
                    store_dir: &store_dir,
                    recovery_dir: &recovery_dir,
                    workspace_root: workspace_root.as_deref(),
                    active_tools: active_tools.as_deref(),
                    sandbox: sandbox_status.as_ref(),
                    external_tools: external_tools.as_ref(),
                    user_rules_path: user_rules_path.as_deref(),
                    credentials_path: credentials_path.as_deref(),
                };
                tars_core::doctor::run_diagnostics(&input).format_lines()
            })
            .await;
            let lines = match result {
                Ok(lines) => lines,
                Err(error) => vec![format!("Failed to run diagnostics: {error}")],
            };
            Message::DoctorLoaded(lines)
        });
    }

    pub(super) fn run_init(&mut self) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session with a workspace first to run /init".into();
            return;
        };
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open a session with a workspace first to run /init".into();
            return;
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to run /init".into();
            return;
        }
        if entry.busy.is_some() || session.status().active_work.is_some() {
            entry.notice = "Wait for the current session operation before running /init".into();
            return;
        }
        let definition = session
            .effective_definition()
            .unwrap_or_else(|| session.definition());
        if definition.workspace_root.is_none() {
            entry.notice = "Bind a workspace to this session first to run /init".into();
            return;
        }
        let writable = definition.tools.iter().any(|tool| {
            matches!(
                tool,
                tars_core::definition::WorkspaceTool::WriteFile
                    | tars_core::definition::WorkspaceTool::EditFile
            )
        });
        self.submit_text(init_prompt(writable), false);
    }
    pub(super) fn trust_workspace_rules(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation".into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            return;
        };
        entry.workspace_rules_trust = None;
        entry.set_busy("trusting workspace rules", now);
        let key = entry.key.clone();
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::TrustWorkspaceRules,
            async move {
                let result = session.trust_workspace_rules().await;
                Message::WorkspaceRulesTrusted(key, result)
            },
        );
        self.update_workspace_trust_guard();
    }
    pub(super) fn trust_workspace_agents(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation".into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            return;
        };
        entry.workspace_agents_trust = None;
        entry.set_busy("trusting workspace agents", now);
        let key = entry.key.clone();
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::TrustWorkspaceAgents,
            async move {
                let result = session.trust_workspace_agents().await;
                Message::WorkspaceAgentsTrusted(key, result)
            },
        );
        self.update_workspace_trust_guard();
    }
    pub(super) fn trust_workspace_mcp(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation".into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            return;
        };
        entry.workspace_mcp_trust = None;
        entry.set_busy("trusting workspace MCP", now);
        let key = entry.key.clone();
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::TrustWorkspaceMcp,
            async move {
                let result = session
                    .trust_workspace_mcp(true)
                    .await
                    .map(|merged| (merged, session.mcp_status()));
                Message::WorkspaceMcpTrusted(key, result)
            },
        );
        self.update_workspace_trust_guard();
    }
    pub(super) fn set_active_notice(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.notice = msg;
        } else {
            self.notice = msg;
        }
    }

    pub(super) fn clear_active_notice(&mut self) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.notice.clear();
        } else {
            self.notice.clear();
        }
    }

    pub(super) fn cancel(&mut self) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            if let Some(tok) = entry.user_shell_cancel.as_ref() {
                tok.cancel();
                entry.notice = "Cancelling user shell command…".into();
                return;
            }
            if let Some(session) = &entry.session {
                if let Some(active) = session.status().active_work {
                    if let Some(work) = entry.work.as_ref().filter(|w| **w == active) {
                        entry.notice = match session.cancel(work) {
                            Ok(()) => "Cancellation requested; waiting for actual result".into(),
                            Err(e) => e.to_string(),
                        };
                    } else {
                        session.cancel_all_active();
                        entry.notice = "Cancellation requested for active background tasks".into();
                    }
                } else if session.active_finite_background_tasks() > 0
                    || session.has_active_execution()
                {
                    session.cancel_all_active();
                    entry.notice = "Cancellation requested for active background tasks".into();
                } else if entry.turn_in_flight
                    && let Some(work) = &entry.work
                {
                    entry.notice = match session.cancel(work) {
                        Ok(()) => "Cancellation requested; waiting for actual result".into(),
                        Err(e) => e.to_string(),
                    };
                }
            }
        }
    }

    pub(super) fn cancel_or_report_idle(&mut self, agent_name: &str) {
        let has_active = self.entries.get(self.selected).is_some_and(|entry| {
            entry.busy == Some("submitting")
                || entry
                    .session
                    .as_ref()
                    .is_some_and(ManagedSession::has_active_execution)
        });
        if has_active {
            self.cancel();
        } else if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.notice = format!(
                "Agent {} has no running operation",
                tars_core::permission::escape_untrusted_text(agent_name)
            );
        }
    }

    pub(super) fn model_completion_candidates(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let profiles = self.options.config.model_profiles();
        for name in profiles.keys() {
            if seen.insert(name.clone()) {
                out.push(name.clone());
            }
        }
        for profile in profiles.values() {
            for model in profile.available_models() {
                let qualified = format!("{}:{model}", profile.name);
                if seen.insert(qualified.clone()) {
                    out.push(qualified);
                }
            }
        }
        for profile in profiles.values() {
            for model in profile.available_models() {
                if seen.insert(model.clone()) {
                    out.push(model);
                }
            }
        }
        out
    }

    pub(super) fn active_at_completion_workspace(&self) -> Option<PathBuf> {
        if let Some(entry) = self.entries.get(self.selected) {
            entry.session.as_ref().and_then(|session| {
                session
                    .effective_definition()
                    .unwrap_or_else(|| session.definition())
                    .workspace_root
            })
        } else {
            self.options.workspace.clone()
        }
    }

    pub(super) fn sync_at_popup(&mut self) {
        let blocked = self.quitting
            || self.startup.is_some()
            || self.panel.is_some()
            || self.confirmation.is_some()
            || self.folder_trust.is_some()
            || self.shell_mode
            || self.find.as_ref().is_some_and(|f| f.editing)
            || self.entries.get(self.selected).is_some_and(|entry| {
                entry.workspace_rules_trust.is_some()
                    || entry.workspace_agents_trust.is_some()
                    || entry.workspace_mcp_trust.is_some()
                    || entry.has_pending_prompt()
                    || entry.viewed_agent_id.is_some()
            });
        if blocked {
            self.at_popup = None;
            return;
        }
        let Some(ws_root) = self.active_at_completion_workspace() else {
            self.at_popup = None;
            return;
        };
        let editor = self.active_editor();
        let cursor = editor.cursor();
        let Some(line) = editor.lines().get(cursor.0) else {
            self.at_popup = None;
            return;
        };
        let cursor_byte = input::char_col_to_byte(line, cursor.1);
        let before_cursor = &line[..cursor_byte];
        let token_start = before_cursor
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(idx, c)| idx + c.len_utf8());
        let token = &before_cursor[token_start..];
        let Some(prefix) = token.strip_prefix('@') else {
            self.at_popup = None;
            return;
        };
        let prev_selected = self
            .at_popup
            .as_ref()
            .filter(|popup| popup.query == prefix)
            .map_or(0, |popup| popup.selected);
        let candidates = tars_core::workspace::search_workspace_paths(&ws_root, prefix, 32);
        let selected = if candidates.is_empty() {
            0
        } else {
            prev_selected.min(candidates.len() - 1)
        };
        self.at_popup = Some(super::state::AtPopupState {
            query: prefix.to_owned(),
            candidates,
            selected,
            line_idx: cursor.0,
            token_start,
            cursor_byte,
        });
    }

    pub(super) fn accept_at_popup_candidate(&mut self) -> bool {
        let Some(popup) = self.at_popup.take() else {
            return false;
        };
        let Some(candidate) = popup
            .candidates
            .get(popup.selected.min(popup.candidates.len().saturating_sub(1)))
            .cloned()
        else {
            return false;
        };
        let suffix = if candidate.is_dir { "/" } else { " " };
        let replacement = format!("@{}{suffix}", candidate.relative_path);
        let replaced = input::replace_range_in_editor(
            self.active_editor_mut(),
            popup.line_idx,
            popup.token_start,
            popup.cursor_byte,
            &replacement,
        );
        if replaced {
            if let Some(entry) = self.entries.get_mut(self.selected) {
                entry.reset_history_cursor();
            }
            if candidate.is_dir {
                self.sync_at_popup();
            }
        }
        replaced
    }

    pub(super) fn open_find(&mut self, query: Option<&str>) {
        self.at_popup = None;
        let closed_history = self.history_search.take().is_some();
        match query {
            None => {
                if let Some(find) = &mut self.find {
                    find.editing = true;
                } else {
                    self.find = Some(super::state::FindState {
                        query: String::new(),
                        editing: true,
                        matches: Vec::new(),
                        current: 0,
                    });
                    self.refresh_viewport_height();
                    return;
                }
            }
            Some(arg) => {
                let had_find = self.find.is_some();
                self.find = Some(super::state::FindState {
                    query: arg.to_owned(),
                    editing: false,
                    matches: Vec::new(),
                    current: 0,
                });
                if !had_find || closed_history {
                    self.refresh_viewport_height();
                }
                self.recompute_find_matches(true);
                if let Some(find) = &mut self.find
                    && find.matches.is_empty()
                {
                    find.editing = true;
                }
                return;
            }
        }
        if closed_history {
            self.refresh_viewport_height();
        }
    }

    pub(super) fn load_prompt_history(&mut self) {
        if tokio::runtime::Handle::try_current().is_err() || !self.capacity() {
            return;
        }
        self.history_loading_seq = self.history_loading_seq.wrapping_add(1);
        let seq = self.history_loading_seq;
        let workspace_root = self.active_or_cli_workspace();
        let ws_for_job = workspace_root.clone();
        let host = self.host.clone();
        self.spawn_job(None, super::jobs::JobKind::LoadPromptHistory, async move {
            let result = host
                .list_prompt_history(
                    ws_for_job,
                    false,
                    tars_core::application::MAX_PROMPT_HISTORY_ENTRIES,
                )
                .await;
            Message::PromptHistoryLoaded {
                seq,
                workspace_root,
                result,
            }
        });
    }

    pub(super) fn on_prompt_history_loaded(
        &mut self,
        seq: u64,
        workspace_root: Option<PathBuf>,
        result: Result<
            Vec<tars_core::application::PromptHistoryItem>,
            tars_core::application::ApplicationError,
        >,
    ) {
        if seq != self.history_loading_seq {
            return;
        }
        let Ok(items) = result else {
            return;
        };
        let same_ws = workspaces_opt_match(
            self.history_cache_workspace.as_deref(),
            workspace_root.as_deref(),
        );
        let mut merged = Vec::with_capacity(items.len() + 4);
        if same_ws {
            for pending in &self.history_cache {
                if pending.id == 0
                    && !items.iter().any(|it| {
                        it.prompt_text == pending.prompt_text
                            && it.matches_workspace == pending.matches_workspace
                    })
                {
                    merged.push(pending.clone());
                }
            }
        }
        merged.extend(items);
        merged.truncate(tars_core::application::MAX_PROMPT_HISTORY_ENTRIES);
        self.history_cache = merged;
        self.history_cache_workspace = workspace_root.clone();

        for idx in 0..self.entries.len() {
            if self.entries[idx].history_cursor.is_none()
                && workspaces_opt_match(
                    self.entries[idx].effective_workspace_root().as_deref(),
                    workspace_root.as_deref(),
                )
            {
                seed_entry_input_history(&mut self.entries[idx], &self.history_cache);
            }
        }
    }

    pub(super) fn seed_entry_from_history_cache(&mut self, index: usize) {
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        if entry.history_cursor.is_some() || self.history_cache.is_empty() {
            return;
        }
        if workspaces_opt_match(
            entry.effective_workspace_root().as_deref(),
            self.history_cache_workspace.as_deref(),
        ) {
            seed_entry_input_history(entry, &self.history_cache);
        }
    }

    pub(super) fn record_input_history(&mut self, index: usize, text: &str) {
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        entry.push_input_history(text);
        let workspace_root = entry.effective_workspace_root();
        if let Some(cleaned) = sanitize_prompt_history_text(text) {
            if self.history_cache.is_empty() && self.history_cache_workspace.is_none() {
                self.history_cache_workspace = workspace_root.clone();
            }
            let matches_ws = workspaces_opt_match(
                self.history_cache_workspace.as_deref(),
                workspace_root.as_deref(),
            );
            self.history_cache.retain(|item| {
                !(item.prompt_text == cleaned && item.matches_workspace == matches_ws)
            });
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            self.history_cache.insert(
                0,
                tars_core::application::PromptHistoryItem {
                    id: 0,
                    matches_workspace: matches_ws,
                    prompt_text: cleaned,
                    created_at_ms: now_ms,
                },
            );
            self.history_cache
                .truncate(tars_core::application::MAX_PROMPT_HISTORY_ENTRIES);
        }
        if tokio::runtime::Handle::try_current().is_ok() && self.capacity() {
            let host = self.host.clone();
            let prompt_text = text.to_owned();
            self.spawn_job(
                None,
                super::jobs::JobKind::RecordPromptHistory,
                async move {
                    let _ = host
                        .record_prompt_history(workspace_root, prompt_text)
                        .await;
                    Message::PromptHistoryRecorded
                },
            );
        }
    }

    pub(super) fn toggle_history_search(&mut self) {
        if self.history_search.is_some() {
            self.close_history_search(true);
            return;
        }
        self.at_popup = None;
        let had_find = self.find.take().is_some();
        let saved_draft = self.active_editor().lines().join("\n");
        let cursor = self.active_editor().cursor();
        let saved_cursor = (cursor.0, cursor.1);
        let current_ws = self.active_or_cli_workspace();
        let current_workspace_only = current_ws.is_some();
        self.history_search = Some(super::state::HistorySearchState {
            query: String::new(),
            selected: 0,
            current_workspace_only,
            saved_draft,
            saved_cursor,
        });
        if !had_find {
            self.refresh_viewport_height();
        }
        if self.history_loading_seq == 0
            || !workspaces_opt_match(
                self.history_cache_workspace.as_deref(),
                current_ws.as_deref(),
            )
        {
            self.load_prompt_history();
        }
    }

    pub(super) fn close_history_search(&mut self, restore_draft: bool) {
        let Some(search) = self.history_search.take() else {
            return;
        };
        if restore_draft {
            let current_text = self.active_editor().lines().join("\n");
            let cursor = self.active_editor().cursor();
            let current_cursor = (cursor.0, cursor.1);
            if current_text != search.saved_draft || current_cursor != search.saved_cursor {
                input::set_editor_text_and_cursor(
                    self.active_editor_mut(),
                    &search.saved_draft,
                    search.saved_cursor,
                );
            }
        }
        self.refresh_viewport_height();
        self.sync_at_popup();
    }

    pub(crate) fn matching_history_items(
        &self,
        search: &super::state::HistorySearchState,
    ) -> Vec<&tars_core::application::PromptHistoryItem> {
        let has_ws = self.active_or_cli_workspace().is_some();
        let ws_only = search.current_workspace_only && has_ws;
        let needle = search.query.to_lowercase();
        self.history_cache
            .iter()
            .filter(|item| {
                (!ws_only || item.matches_workspace)
                    && (needle.is_empty() || item.prompt_text.to_lowercase().contains(&needle))
            })
            .collect()
    }

    pub(super) fn close_find(&mut self) {
        if self.find.take().is_some() {
            self.refresh_viewport_height();
        }
    }

    pub(super) fn recompute_find_matches(&mut self, reset_and_scroll: bool) {
        let Some(find) = &mut self.find else {
            return;
        };
        let mut matches = Vec::new();
        if !find.query.is_empty()
            && let Some(entry) = self.entries.get(self.selected)
        {
            let needle = find.query.to_lowercase();
            let history_len = entry.history_rows.as_ref().map_or(0, Rows::len);
            let current_len = entry.rows.as_ref().map_or(0, Rows::len);
            for index in 0..(history_len + current_len) {
                let row_text = if index < history_len {
                    entry
                        .history_rows
                        .as_ref()
                        .and_then(|rows| rows.row_text(index))
                } else {
                    entry
                        .rows
                        .as_ref()
                        .and_then(|rows| rows.row_text(index - history_len))
                };
                if row_text.is_some_and(|text| text.to_lowercase().contains(&needle)) {
                    matches.push(index);
                }
            }
        }
        find.matches = matches;
        if find.matches.is_empty() {
            find.current = 0;
            return;
        }
        if reset_and_scroll {
            find.current = 0;
            let match_row = find.matches[0];
            let viewport_height = self.viewport_height;
            if let Some(entry) = self.entries.get_mut(self.selected) {
                scroll_match_into_view(entry, viewport_height, match_row);
            }
        } else {
            find.current = find.current.min(find.matches.len() - 1);
        }
    }

    pub(super) fn step_find_match(&mut self, forward: bool) {
        let Some(find) = &mut self.find else {
            return;
        };
        if find.matches.is_empty() {
            return;
        }
        let len = find.matches.len();
        find.current = if forward {
            (find.current + 1) % len
        } else {
            find.current.checked_sub(1).unwrap_or(len - 1)
        };
        let match_row = find.matches[find.current];
        let viewport_height = self.viewport_height;
        if let Some(entry) = self.entries.get_mut(self.selected) {
            scroll_match_into_view(entry, viewport_height, match_row);
        }
    }

    pub(super) fn agent_completion_candidates(&self) -> Vec<String> {
        let Some(session) = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref())
        else {
            return Vec::new();
        };
        let agents = session.list_agents();
        let mut short_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for agent in &agents {
            let short = agent.agent_id.get(..8).unwrap_or(&agent.agent_id);
            *short_counts.entry(short).or_default() += 1;
        }
        let mut out = vec!["main".to_owned()];
        let mut seen = std::collections::HashSet::from(["main".to_owned()]);
        for agent in &agents {
            if !agent.name.is_empty()
                && !agent.name.chars().any(char::is_whitespace)
                && seen.insert(agent.name.clone())
            {
                out.push(agent.name.clone());
            }
            let short = agent.agent_id.get(..8).unwrap_or(&agent.agent_id);
            let id_candidate = if short_counts.get(short).copied().unwrap_or(0) > 1 {
                agent.agent_id.clone()
            } else {
                short.to_owned()
            };
            if seen.insert(id_candidate.clone()) {
                out.push(id_candidate);
            }
        }
        out
    }

    pub(super) fn resume_completion_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| entry.id().to_owned())
            .collect()
    }

    pub(super) fn complete_input(&mut self) {
        self.refresh_custom_commands();
        let candidates = self.model_completion_candidates();
        let agent_candidates = self.agent_completion_candidates();
        let resume_ids = self.resume_completion_ids();
        let slash_items = self.all_slash_command_items();
        let slash_candidates: Vec<input::SlashCommandCandidate<'_>> = slash_items
            .iter()
            .map(|item| input::SlashCommandCandidate {
                name: item.name.as_str(),
                takes_args: item.takes_args,
            })
            .collect();
        if let Some(entry) = self.entries.get(self.selected)
            && entry.viewed_agent_id.is_some()
        {
            return;
        }
        let workspace_root = self.entries.get(self.selected).map_or_else(
            || self.options.workspace.clone(),
            |entry| {
                entry.session.as_ref().and_then(|session| {
                    session
                        .effective_definition()
                        .unwrap_or_else(|| session.definition())
                        .workspace_root
                })
            },
        );
        let effort_choices = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref())
            .map(|session| {
                let mut choices = Vec::with_capacity(7);
                choices.push("off".to_owned());
                choices.extend(session.enabled_reasoning_efforts());
                choices.push("default".to_owned());
                choices
            })
            .unwrap_or_default();
        let ctx = input::CompletionContext {
            workspace_root: workspace_root.as_deref(),
            profile_names: &candidates,
            slash_commands: &slash_candidates,
            agent_candidates: &agent_candidates,
            resume_ids: &resume_ids,
            effort_choices: &effort_choices,
        };
        if let Some(entry) = self.entries.get_mut(self.selected) {
            let result = input::complete_editor(&mut entry.editor, &ctx);
            if matches!(result, input::CompleteResult::Modified { .. }) {
                entry.reset_history_cursor();
            }
            apply_completion_result(&mut entry.notice, result);
            return;
        }
        let result = input::complete_editor(&mut self.scratch_editor, &ctx);
        apply_completion_result(&mut self.notice, result);
    }
    pub(super) fn close(&mut self, index: usize, policy: ClosePolicy) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        if entry.busy.is_some() {
            return;
        }
        let Some(status) = self.host.lookup(&entry.id().into()) else {
            return;
        };
        if let Some(tok) = entry.user_shell_cancel.take() {
            tok.cancel();
        }
        entry.user_shell_running = None;
        entry.set_busy("closing", now);
        entry.approval_queue.clear();
        entry.approval_reason = None;
        entry.approval_scroll = 0;
        entry.clear_clarifications(Some("session closed"));
        entry.workspace_rules_trust = None;
        entry.workspace_agents_trust = None;
        entry.workspace_mcp_trust = None;
        entry.mcp_servers.clear();
        let host = self.host.clone();
        let key = entry.key.clone();
        self.spawn_job(Some(key.clone()), super::jobs::JobKind::Close, async move {
            Message::Closed(key, host.close(&status.target, policy).await)
        });
        if index == self.selected {
            self.clear_session_overlays();
        }
    }
    pub(super) fn retry(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.busy.is_some() {
            return;
        }
        if let Some(session) = entry.session.clone() {
            if !matches!(session.status().save, SaveStatus::SaveBlocked { .. }) {
                return;
            }
            // A failed Save close must be rejoined via close, not wait_saved on a
            // lifecycle that will disappear after releasing the store lock.
            if session.status().lifecycle == tars_core::application::Lifecycle::Closing {
                self.close(self.selected, ClosePolicy::Save);
                return;
            }
            entry.set_busy("retrying save", now);
            let key = entry.key.clone();
            self.spawn_job(Some(key.clone()), super::jobs::JobKind::Retry, async move {
                Message::Retried(key, session.retry_save().await)
            });
        } else if entry.prepared.is_some() {
            self.open();
        }
    }
    pub(super) fn export(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.busy.is_some() {
            return;
        }
        let Some(session) = entry.session.clone() else {
            entry.notice = "No opened material view; initial creation contains no input".into();
            return;
        };
        entry.set_busy("exporting", now);
        let key = entry.key.clone();
        let directory = self.options.recovery_dir.clone();
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::Export,
            async move {
                let result = super::jobs::blocking(move || export(&session, &directory))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                Message::Exported(key, result)
            },
        );
    }

    pub(super) fn export_markdown(&mut self, raw_path: &str) {
        if !self.capacity() {
            return;
        }
        let clock_now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to export Markdown".into();
            return;
        };
        if entry.busy.is_some() {
            entry.notice =
                "Wait for the current session operation before exporting Markdown".into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open a session first to export Markdown".into();
            return;
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let viewing_child = entry.viewed_agent_id.is_some();
        let target_agent_id = entry
            .viewed_agent_id
            .clone()
            .unwrap_or_else(|| entry.id().to_owned());
        let agent_label = if viewing_child {
            Some(
                entry
                    .viewed_agent_label
                    .clone()
                    .or_else(|| session.agent_snapshot(&target_agent_id).map(|s| s.name))
                    .unwrap_or_else(|| target_agent_id.clone()),
            )
        } else {
            None
        };
        let trimmed = raw_path.trim();
        let output_path = if trimmed.is_empty() {
            let short_id: String = entry.id().chars().take(8).collect();
            let filename = match &agent_label {
                Some(label) => {
                    let slug = sanitize_export_filename_segment(label);
                    format!("tars-export-{short_id}-{slug}-{now_ms}.md")
                }
                None => format!("tars-export-{short_id}-{now_ms}.md"),
            };
            self.options.recovery_dir.join(filename)
        } else {
            let Some(parsed) = crate::input::image::parse_single_image_path(trimmed) else {
                entry.notice = "Usage: /export-md [path]".into();
                return;
            };
            if parsed.contains('\0') {
                entry.notice = "Invalid Markdown export path".into();
                return;
            }
            if parsed == "~" || parsed.starts_with("~/") || parsed.contains("://") {
                let Some(resolved) = crate::input::image::resolve_local_path(&parsed, None) else {
                    entry.notice = format!(
                        "Invalid Markdown export path: {}",
                        tars_core::permission::escape_untrusted_text(&parsed)
                    );
                    return;
                };
                resolved
            } else {
                PathBuf::from(parsed)
            }
        };
        let conversation_id: tars_core::session::ConversationId = entry.id().into();
        let title = entry.title();
        let fallback_model = entry.model().to_owned();
        let host = self.host.clone();
        let key = entry.key.clone();
        entry.set_busy("exporting markdown", clock_now);
        entry.notice = "Exporting Markdown...".into();
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::ExportMarkdown,
            async move {
                let result = match session
                    .expanded_agent_conversation(&target_agent_id, None)
                    .await
                {
                    Ok(expanded) => {
                        let unreadable_count = expanded.unreadable_records.len();
                        let model = if viewing_child {
                            host.inspect_agent(&conversation_id, &target_agent_id)
                                .await
                                .ok()
                                .map(|insp| insp.definition.model)
                                .unwrap_or(fallback_model)
                        } else {
                            fallback_model
                        };
                        let options = tars_core::export::MarkdownExportOptions {
                            title,
                            model: Some(model),
                            agent_label,
                            exported_at_ms: Some(now_ms),
                            include_prelude: false,
                        };
                        let markdown = tars_core::export::render_conversation_markdown(
                            &conversation_id,
                            &expanded,
                            &options,
                        );
                        let write_path = output_path.clone();
                        match super::jobs::blocking(move || {
                            tars_core::export::save_markdown_new(&write_path, &markdown)
                        })
                        .await
                        {
                            Ok(Ok(())) => Ok((output_path, unreadable_count)),
                            Ok(Err(error)) => Err(error.to_string()),
                            Err(join_err) => Err(join_err.to_string()),
                        }
                    }
                    Err(
                        tars_core::application::ApplicationError::AgentBusy { .. }
                        | tars_core::application::ApplicationError::Session(
                            tars_core::session::SessionError::Busy { .. },
                        ),
                    ) => Err(
                        "Wait for the current turn to finish before exporting Markdown".to_owned(),
                    ),
                    Err(error) => Err(error.to_string()),
                };
                Message::MarkdownExported { key, result }
            },
        );
    }

    pub(super) fn copy_command(&mut self, arg: &str) {
        let tokens: Vec<&str> = arg.split_whitespace().collect();
        let target = match tokens.as_slice() {
            [] => CopyTarget::LastReply,
            [sub] if sub.eq_ignore_ascii_case("id") => CopyTarget::SessionId,
            [sub] if sub.eq_ignore_ascii_case("code") => CopyTarget::CodeBlock(None),
            [sub, raw_idx] if sub.eq_ignore_ascii_case("code") => match raw_idx.parse::<usize>() {
                Ok(0) => {
                    self.set_copy_notice(
                        "Code block #0 is invalid (1-based index required)".into(),
                    );
                    return;
                }
                Ok(n) => CopyTarget::CodeBlock(Some(n)),
                Err(_) => {
                    self.set_copy_notice("Usage: /copy [code [N] | id]".into());
                    return;
                }
            },
            _ => {
                self.set_copy_notice("Usage: /copy [code [N] | id]".into());
                return;
            }
        };

        let Some(entry) = self.entries.get(self.selected) else {
            self.set_copy_notice(match target {
                CopyTarget::SessionId => "No active session to copy ID from".into(),
                _ => "No active session".into(),
            });
            return;
        };

        if matches!(target, CopyTarget::SessionId) {
            let full_id = entry.id().to_owned();
            let short = full_id.get(..8).unwrap_or(&full_id).to_owned();
            match self.write_clipboard(full_id.as_bytes()) {
                Ok(()) => {
                    self.set_copy_notice(format!(
                        "Copied session ID {short} to clipboard via OSC 52"
                    ));
                }
                Err(error) => {
                    self.set_copy_notice(format!(
                        "Failed to copy session ID: {}",
                        crate::transcript::display_single_line(&error.to_string())
                    ));
                }
            }
            return;
        }

        let mut replies = if let Some(session) = entry.session.as_ref() {
            let context = match entry.viewed_agent_id.as_deref() {
                Some(agent_id) => session
                    .read_agent_materials(agent_id)
                    .ok()
                    .map(|snap| snap.context),
                None => session.read_materials().ok().map(|snap| snap.context),
            };
            context
                .map(|ctx| collect_assistant_replies_from_blocks(ctx.blocks()))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if replies.is_empty() {
            replies = collect_assistant_replies_from_transcript(&entry.transcript);
        }

        match target {
            CopyTarget::SessionId => unreachable!("handled above"),
            CopyTarget::LastReply => {
                let Some(reply) = replies.last() else {
                    self.set_copy_notice("No assistant reply to copy".into());
                    return;
                };
                let chars = reply.chars().count();
                match self.write_clipboard(reply.as_bytes()) {
                    Ok(()) => {
                        self.set_copy_notice(format!(
                            "Copied last reply ({chars} chars) to clipboard via OSC 52"
                        ));
                    }
                    Err(error) => {
                        self.set_copy_notice(format!(
                            "Failed to copy last reply: {}",
                            crate::transcript::display_single_line(&error.to_string())
                        ));
                    }
                }
            }
            CopyTarget::CodeBlock(index_opt) => {
                let Some(blocks) = replies
                    .iter()
                    .rev()
                    .map(|reply| extract_fenced_code_blocks(reply))
                    .find(|blocks| !blocks.is_empty())
                else {
                    self.set_copy_notice("No fenced code block found in assistant replies".into());
                    return;
                };
                let available = blocks.len();
                let (one_based_idx, (lang, code)) = match index_opt {
                    None => (available, &blocks[available - 1]),
                    Some(n) if n <= available => (n, &blocks[n - 1]),
                    Some(n) => {
                        self.set_copy_notice(format!(
                            "Code block #{n} not found ({available} available)"
                        ));
                        return;
                    }
                };
                let lines = if code.is_empty() {
                    0
                } else {
                    code.split('\n').count()
                };
                let chars = code.chars().count();
                match self.write_clipboard(code.as_bytes()) {
                    Ok(()) => {
                        let lang_prefix = lang
                            .as_deref()
                            .map(|l| format!("{l}, "))
                            .unwrap_or_default();
                        self.set_copy_notice(format!(
                            "Copied code block #{one_based_idx} ({lang_prefix}{lines} lines, {chars} chars) to clipboard via OSC 52"
                        ));
                    }
                    Err(error) => {
                        self.set_copy_notice(format!(
                            "Failed to copy code block: {}",
                            crate::transcript::display_single_line(&error.to_string())
                        ));
                    }
                }
            }
        }
    }

    pub(super) fn set_copy_notice(&mut self, message: String) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.notice = message;
        } else {
            self.notice = message;
        }
        self.dirty = true;
    }

    pub(super) fn switch_viewed_agent(&mut self, target_agent_id: &str) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        let Some(session) = entry.session.clone() else {
            self.notice = "Open a session first to switch agents".into();
            return;
        };
        if target_agent_id == entry.id() {
            if entry.viewed_agent_id.is_none() {
                entry.notice = "Already viewing main (entry) agent".into();
                return;
            }
            entry.viewed_agent_id = None;
            entry.viewed_agent_label = None;
            entry.viewed_agent_dirty = false;
            entry.requested_material_version = None;
            entry.material_version = None;
            entry.material_retry_after = None;
            entry.refreshing = false;
            entry.transcript = Arc::new(crate::transcript::Transcript::default());
            entry.rows = None;
            entry.scroll = None;
            entry.has_unread_output = false;
            entry.scroll_anchor = None;
            entry.clear_history();
            entry.notice.clear();
            self.dirty = true;
            self.clear_session_overlays();
            return;
        }
        let Some(snap) = session.agent_snapshot(target_agent_id) else {
            entry.notice = format!(
                "Agent '{}' is no longer available",
                tars_core::permission::escape_untrusted_text(target_agent_id)
            );
            return;
        };
        entry.viewed_agent_id = Some(snap.agent_id);
        entry.viewed_agent_label = Some(snap.name.clone());
        entry.viewed_agent_dirty = true;
        entry.refreshing = false;
        entry.transcript = Arc::new(crate::transcript::Transcript::default());
        entry.rows = None;
        entry.scroll = None;
        entry.has_unread_output = false;
        entry.scroll_anchor = None;
        entry.clear_history();
        entry.notice = format!(
            "Viewing child agent {} (read-only); run /agents main to return",
            tars_core::permission::escape_untrusted_text(&snap.name)
        );
        self.dirty = true;
        self.clear_session_overlays();
    }

    pub(super) fn switch_agent_by_selector(&mut self, selector: &str) {
        let Some(entry) = self.entries.get(self.selected) else {
            self.notice = "Open a session first to switch agents".into();
            return;
        };
        let Some(session) = entry.session.clone() else {
            self.notice = "Open a session first to switch agents".into();
            return;
        };
        let selector = selector.trim();
        if selector == "main" || selector == entry.id() {
            let root_id = entry.id().to_owned();
            self.switch_viewed_agent(&root_id);
            return;
        }
        let agents = session.list_agents();
        if let Some(exact_id) = agents.iter().find(|a| a.agent_id == selector) {
            let id = exact_id.agent_id.clone();
            self.switch_viewed_agent(&id);
            return;
        }
        let by_name: Vec<_> = agents.iter().filter(|a| a.name == selector).collect();
        match by_name.as_slice() {
            [] => {
                let needle = selector.to_ascii_lowercase();
                let by_prefix: Vec<_> = agents
                    .iter()
                    .filter(|a| a.agent_id.to_ascii_lowercase().starts_with(&needle))
                    .collect();
                match by_prefix.as_slice() {
                    [] => {
                        self.notice = format!(
                            "No agent matching '{}'",
                            tars_core::permission::escape_untrusted_text(selector)
                        );
                    }
                    [single] => {
                        let id = single.agent_id.clone();
                        self.switch_viewed_agent(&id);
                    }
                    _ => {
                        self.notice = format!(
                            "Multiple agents match prefix '{}'; use full agent_id or /agents panel",
                            tars_core::permission::escape_untrusted_text(selector)
                        );
                    }
                }
            }
            [single] => {
                let id = single.agent_id.clone();
                self.switch_viewed_agent(&id);
            }
            _ => {
                self.notice = format!(
                    "Multiple agents named '{}'; use agent_id or /agents panel",
                    tars_core::permission::escape_untrusted_text(selector)
                );
            }
        }
    }

    pub(super) fn poll(&mut self) {
        self.poll_startup();
        self.poll_progress();
        let now = self.clock.now();
        for entry in &mut self.entries {
            entry.sync_busy_started_at(now);
            if let Some(rx) = &mut entry.approvals_rx {
                let was_empty = entry.approval_queue.is_empty();
                while let Ok(request) = rx.try_recv() {
                    entry
                        .approval_queue
                        .push_back(super::state::PendingApproval::from_request(request));
                    self.dirty = true;
                }
                if was_empty && !entry.approval_queue.is_empty() {
                    entry.approval_reason = None;
                    entry.approval_scroll = 0;
                }
            }
            if let Some(rx) = &mut entry.clarifications_rx {
                while let Ok(request) = rx.try_recv() {
                    entry
                        .clarification_queue
                        .push_back(super::state::PendingClarification::from_request(request));
                    self.dirty = true;
                }
            }
            entry.tools.sync_human_wait(entry.has_pending_prompt(), now);
            if drain_session_events(entry, now) {
                self.dirty = true;
            }
            if let Some(status) = self.host.lookup(&entry.id().into()) {
                let label = format!("{:?} | {}", status.lifecycle, save_label(&status.save));
                if entry.status != label {
                    entry.status = label;
                    self.dirty = true;
                }
                if let Some(agent_id) = entry.viewed_agent_id.clone() {
                    if let Some(session) = entry.session.clone()
                        && entry.viewed_agent_dirty
                        && !entry.refreshing
                        && entry.busy != Some("closing")
                        && self.jobs.len() < super::state::MAX_JOBS
                    {
                        entry.viewed_agent_dirty = false;
                        entry.refreshing = true;
                        let key = entry.key.clone();
                        let read_id = agent_id.clone();
                        super::jobs::spawn_job(
                            &mut self.jobs,
                            Some(key.clone()),
                            super::jobs::JobKind::AgentMaterials,
                            async move {
                                let result =
                                    super::jobs::blocking(move || {
                                        match session.read_agent_materials(&read_id) {
                                        Ok(snap) => Ok(Arc::new(
                                            crate::transcript::Transcript::from_materials(
                                                &snap.context,
                                                &snap.history,
                                            ),
                                        )),
                                        Err(
                                            tars_core::application::CoordinatorError::AgentBusy {
                                                ..
                                            },
                                        ) => Err(super::jobs::AgentMaterialsError::Busy),
                                        Err(error) => Err(super::jobs::AgentMaterialsError::Failed(
                                            error.to_string(),
                                        )),
                                    }
                                    })
                                    .await
                                    .unwrap_or_else(|e| {
                                        Err(super::jobs::AgentMaterialsError::Failed(e.to_string()))
                                    });
                                Message::AgentMaterials(key, agent_id, result)
                            },
                        );
                    }
                } else {
                    let version = match &status.save {
                        SaveStatus::Saved {
                            material_version, ..
                        }
                        | SaveStatus::Saving {
                            material_version, ..
                        }
                        | SaveStatus::SaveBlocked {
                            material_version, ..
                        } => Some(material_version),
                        _ => None,
                    };
                    if let (Some(session), Some(version)) = (entry.session.clone(), version)
                        && entry.requested_material_version.as_ref() != Some(version)
                        && entry
                            .material_retry_after
                            .is_none_or(|retry| tokio::time::Instant::now() >= retry)
                        && !entry.refreshing
                        && entry.busy != Some("closing")
                        && entry.busy != Some("compacting")
                        && entry.busy != Some("rewinding")
                        && self.jobs.len() < super::state::MAX_JOBS
                    {
                        entry.refreshing = true;
                        entry.requested_material_version = Some(version.clone());
                        #[cfg(test)]
                        {
                            entry.material_reads += 1;
                        }
                        let key = entry.key.clone();
                        super::jobs::spawn_job(
                            &mut self.jobs,
                            Some(key.clone()),
                            super::jobs::JobKind::Materials,
                            async move {
                                let result = super::jobs::blocking(move || {
                                    super::jobs::MaterialView::read(&session)
                                })
                                .await
                                .unwrap_or_else(|e| Err(e.to_string()));
                                Message::Materials(key, result)
                            },
                        );
                    }
                }
            }
        }
        self.poll_history();
        let theme = self.theme();
        let mut wrap_job = None;
        if let Some(entry) = self.entries.get_mut(self.selected)
            && !entry.wrapping
            && self.jobs.len() < super::state::MAX_JOBS
        {
            let width = self.view_width;
            let history = entry.history.display();
            let current_stale = entry.rows.as_ref().is_none_or(|rows| {
                rows.width != width
                    || rows.theme != theme
                    || rows.thinking != entry.thinking
                    || !Arc::ptr_eq(&rows.transcript, &entry.transcript)
            });
            let history_stale = match (&entry.history_rows, &history) {
                (None, None) => false,
                (Some(rows), Some(display)) => {
                    rows.width != width
                        || rows.theme != theme
                        || rows.thinking != entry.thinking
                        || !Arc::ptr_eq(&rows.transcript, display)
                }
                _ => true,
            };
            if current_stale || history_stale {
                entry.wrapping = true;
                wrap_job = Some((
                    entry.key.clone(),
                    entry.transcript.clone(),
                    history,
                    entry.thinking.clone(),
                ));
            }
        }
        if let Some((key, transcript, history, thinking)) = wrap_job {
            let width = self.view_width;
            self.spawn_job(
                Some(key.clone()),
                super::jobs::JobKind::Wrapping,
                async move {
                    let current_thinking = thinking.clone();
                    let rows = super::jobs::blocking(move || {
                        Rows::wrap_with_thinking(transcript, width, &theme, &current_thinking)
                    })
                    .await
                    .expect("pure text layout");
                    let history_rows = match history {
                        Some(history) => Some(
                            super::jobs::blocking(move || {
                                Rows::wrap_with_thinking(history, width, &theme, &thinking)
                            })
                            .await
                            .expect("pure text layout"),
                        ),
                        None => None,
                    };
                    Message::Wrapped(key, rows, history_rows)
                },
            );
        }
        self.refresh_size_flags();
        self.update_approval_guard();
        self.update_workspace_trust_guard();
        self.update_repair_guard();
        self.update_folder_trust_guard();
        self.update_ctrl_c_exit_grace();
        self.try_dequeue_ready();
        let animating = self.startup.is_none()
            && self
                .entries
                .get(self.selected)
                .is_some_and(Entry::is_animating);
        if animating {
            self.tick_phase = (self.tick_phase + 1) % 2;
            if self.tick_phase == 0 {
                self.spinner_tick = self.spinner_tick.wrapping_add(1);
                self.dirty = true;
            }
        } else {
            self.tick_phase = 0;
        }
        if self.quitting {
            for index in 0..self.entries.len() {
                self.close(index, ClosePolicy::Save);
            }
            self.done = self
                .entries
                .iter()
                .all(|e| self.host.lookup(&e.id().into()).is_none())
                && self.jobs.is_empty();
        }
    }

    /// Read the next history record when the screen is not full or the user
    /// scrolled to the top of the loaded conversation.
    fn poll_history(&mut self) {
        if self.jobs.len() >= super::state::MAX_JOBS {
            return;
        }
        let theme = self.theme();
        let viewport_height = self.viewport_height;
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.session.is_none()
            || entry.viewed_agent_id.is_some()
            || entry.rows.is_none()
            || entry.wrapping
        {
            return;
        }
        if entry.history.loading() {
            return;
        }
        // Wait until the rows on screen match the cached history display, so a
        // fill-screen decision never runs ahead of a pending re-wrap.
        let display = entry.history.display();
        let history_ready = match (&display, &entry.history_rows) {
            (None, None) => true,
            (Some(display), Some(rows)) => {
                Arc::ptr_eq(&rows.transcript, display)
                    && rows.width == self.view_width
                    && rows.theme == theme
            }
            _ => false,
        };
        if !history_ready {
            return;
        }
        let fill_screen = entry.scroll.is_none() && entry.conversation_len() < viewport_height;
        let anchor_wanted = entry.history.wants_earlier() && entry.history.has_loaded();
        let Some(read) = entry.history.next_read(fill_screen) else {
            return;
        };
        if anchor_wanted {
            entry.history_anchor = Some(entry.scroll);
        }
        let Some(session) = entry.session.clone() else {
            entry.history.cancel_read();
            return;
        };
        let key = entry.key.clone();
        #[cfg(test)]
        {
            entry.record_reads += 1;
        }
        let record = read.record;
        super::jobs::spawn_job(
            &mut self.jobs,
            Some(key.clone()),
            super::jobs::JobKind::HistoryRead,
            async move {
                let id = record.clone();
                let result = super::jobs::blocking(move || {
                    session
                        .read_history_record(&id)
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
                Message::HistoryLoaded(key, record, result)
            },
        );
    }

    /// Replace the current materials with a model-written summary, as a job.
    pub(super) fn compact(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to compact its context".into();
            return;
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to compact".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation".into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open a session first to compact its context".into();
            return;
        };
        if session.status().active_work.is_some() {
            entry.notice =
                "Cannot compact the context while a work is running; cancel it first".into();
            return;
        }
        entry.set_busy("compacting", now);
        entry.notice = "Compacting the context; the replaced conversation stays on screen".into();
        let key = entry.key.clone();
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::Compact,
            async move {
                let result = match session.compact().await {
                    Ok(outcome) => {
                        let reader = session.clone();
                        super::jobs::blocking(move || {
                            Ok(super::jobs::CompactedReload {
                                outcome,
                                view: super::jobs::MaterialView::read(&reader)?,
                            })
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                    }
                    Err(error) => {
                        let hint = repair_action_hint(&error);
                        Err(format!("{error}{hint}"))
                    }
                };
                Message::Compacted(key, result)
            },
        );
    }

    pub async fn emergency_close(&mut self) -> Vec<String> {
        for entry in &mut self.entries {
            if let Some(tok) = entry.user_shell_cancel.take() {
                tok.cancel();
            }
            entry.user_shell_running = None;
        }
        self.jobs.abort_all();
        while self.jobs.join_next().await.is_some() {}
        let mut reports = Vec::new();
        for entry in &self.entries {
            let Some(status) = self.host.lookup(&entry.id().into()) else {
                continue;
            };
            match self.host.close(&status.target, ClosePolicy::Save).await {
                Ok(outcome) => reports.push(close_label(&outcome)),
                Err(error) => {
                    reports.push(format!("{}: save failed: {error}", entry.id()));
                    if let Some(session) = entry.session.clone() {
                        let dir: PathBuf = self.options.recovery_dir.clone();
                        reports.push(
                            match super::jobs::blocking(move || export(&session, &dir)).await {
                                Ok(Ok((path, importable))) => format!(
                                    "Recovery materials: {path}{}",
                                    export_warning(importable)
                                ),
                                other => format!("Recovery export failed: {other:?}"),
                            },
                        );
                    }
                    match self
                        .host
                        .close(&status.target, ClosePolicy::DiscardLocal)
                        .await
                    {
                        Ok(outcome) => reports.push(close_label(&outcome)),
                        Err(error) => reports.push(format!("Resource cleanup failed: {error}")),
                    }
                }
            }
        }
        reports
    }
    pub(super) fn apply_permission_mode(&mut self, mode: tars_core::permission::PermissionMode) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to change its permission mode".into();
            return;
        };
        let Some(session) = &entry.session else {
            self.notice = "Open a session first to change its permission mode".into();
            return;
        };
        match session.set_permission_mode(mode) {
            Ok((_new_mode, _)) => {
                self.notice.clear();
                self.dirty = true;
            }
            Err(error) => {
                self.notice = format!("Failed to set permission mode: {error}");
                self.dirty = true;
            }
        }
    }

    pub(super) fn cycle_permission_mode(&mut self) {
        let Some(entry) = self.entries.get(self.selected) else {
            self.notice = "Open a session first to change its permission mode".into();
            return;
        };
        let Some(session) = &entry.session else {
            self.notice = "Open a session first to change its permission mode".into();
            return;
        };
        let current_mode = session
            .permission_mode()
            .map_or(tars_core::permission::PermissionMode::Ask, |(m, _)| m);
        let next_mode = match current_mode {
            tars_core::permission::PermissionMode::Ask => {
                tars_core::permission::PermissionMode::AcceptEdits
            }
            tars_core::permission::PermissionMode::AcceptEdits => {
                tars_core::permission::PermissionMode::ReadOnly
            }
            tars_core::permission::PermissionMode::ReadOnly => {
                tars_core::permission::PermissionMode::Ask
            }
            tars_core::permission::PermissionMode::FullAccess => {
                tars_core::permission::PermissionMode::Ask
            }
        };
        self.apply_permission_mode(next_mode);
    }

    pub(super) fn try_dequeue_ready(&mut self) {
        if self.quitting
            || self.confirmation.is_some()
            || self.panel.is_some()
            || self.folder_trust.is_some()
            || self.jobs.len() >= super::state::MAX_JOBS
        {
            return;
        }
        for index in 0..self.entries.len() {
            let (session, eligible) = {
                let entry = &self.entries[index];
                let ok = !entry.queued_prompts.is_empty()
                    && !entry.queue_paused
                    && !entry.turn_in_flight
                    && entry.busy.is_none()
                    && entry.viewed_agent_id.is_none()
                    && !entry.has_pending_prompt()
                    && entry.workspace_rules_trust.is_none()
                    && entry.workspace_agents_trust.is_none()
                    && entry.workspace_mcp_trust.is_none()
                    && entry.repair_job.is_none();
                (entry.session.clone(), ok)
            };
            if !eligible {
                continue;
            }
            let Some(session) = session else {
                continue;
            };
            let status = session.status();
            if matches!(status.save, SaveStatus::SaveBlocked { .. }) {
                let entry = &mut self.entries[index];
                entry.queue_paused = true;
                let count = entry.queued_prompts.len();
                entry.notice = format!(
                    "Save blocked; {count} queued message(s) paused — /queue pop to edit or /queue clear"
                );
                self.dirty = true;
                continue;
            }
            if status.lifecycle != tars_core::application::Lifecycle::Open {
                if matches!(
                    status.lifecycle,
                    tars_core::application::Lifecycle::Closing
                        | tars_core::application::Lifecycle::Closed
                        | tars_core::application::Lifecycle::Faulted
                        | tars_core::application::Lifecycle::Failed
                ) {
                    self.entries[index].queue_paused = true;
                    self.dirty = true;
                }
                continue;
            }
            if status.active_work.is_some()
                || matches!(
                    status.save,
                    SaveStatus::Saving { .. } | SaveStatus::Dirty { .. }
                )
            {
                continue;
            }
            if session
                .inspect_repair(None)
                .is_ok_and(|insp| insp.diagnosis.unpaired_count > 0)
            {
                let entry = &mut self.entries[index];
                entry.queue_paused = true;
                let count = entry.queued_prompts.len();
                entry.notice = format!(
                    "Materials need repair; {count} queued message(s) paused — /repair or /queue pop"
                );
                self.dirty = true;
                continue;
            }
            let Some(next) = self.entries[index].queued_prompts.pop_front() else {
                continue;
            };
            match self.submit_prompt_at(index, next, false) {
                Ok(()) => {
                    self.dirty = true;
                }
                Err((None, returned)) => {
                    self.entries[index].queued_prompts.push_front(returned);
                }
                Err((Some(error), returned)) => {
                    self.entries[index].queued_prompts.push_front(returned);
                    if !matches!(
                        error,
                        tars_core::application::ApplicationError::Saving
                            | tars_core::application::ApplicationError::Session(
                                tars_core::session::SessionError::Busy { .. }
                            )
                    ) {
                        let entry = &mut self.entries[index];
                        entry.queue_paused = true;
                        let count = entry.queued_prompts.len();
                        let hint = repair_action_hint(&error);
                        entry.notice = format!(
                            "Auto-submit paused ({error}{hint}); {count} queued message(s) waiting — /queue pop or /queue clear"
                        );
                    }
                    self.dirty = true;
                }
            }
        }
    }

    pub(super) fn rename_command(&mut self, arg: &str) {
        if !self.capacity() {
            return;
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to rename it".into();
            return;
        };
        if entry.session.is_none() {
            entry.notice = "Open a session first to rename it".into();
            return;
        }
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to rename".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation before renaming".into();
            return;
        }
        if arg.is_empty() {
            let current = entry
                .title()
                .map(|t| {
                    format!(
                        " (current: \"{}\")",
                        tars_core::permission::escape_untrusted_text(&t)
                    )
                })
                .unwrap_or_default();
            entry.notice = format!("Usage: /rename <title> | /rename --clear{current}");
            return;
        }
        let raw_title = if arg == "--clear" { None } else { Some(arg) };
        let validated = match tars_core::validate_session_title(raw_title) {
            Ok(title) => title,
            Err(err) => {
                entry.notice = format!("Invalid title: {err}");
                return;
            }
        };
        let key = entry.key.clone();
        let id: tars_core::session::ConversationId = entry.id().into();
        let host = self.host.clone();
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::Rename,
            async move {
                let result = host.rename(id, validated).await;
                Message::Renamed(key, result)
            },
        );
    }

    pub(super) fn fork_command(&mut self, arg: &str) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a saved idle session first to fork it".into();
            return;
        };
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open a saved idle session first to fork it".into();
            return;
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to fork".into();
            return;
        }
        if entry.busy.is_some() || entry.is_turn_running() {
            entry.notice = "Wait for the current turn or operation to finish before forking".into();
            return;
        }
        let status = session.status();
        match &status.save {
            SaveStatus::NotTracked => {
                entry.notice = "Temporary sessions cannot be forked".into();
                return;
            }
            SaveStatus::SaveBlocked { .. } => {
                entry.notice =
                    "Cannot fork while session save is blocked; retry or export first".into();
                return;
            }
            SaveStatus::Dirty { .. } | SaveStatus::Saving { .. } => {
                entry.notice = "Session is still saving; try /fork again in a moment".into();
                return;
            }
            SaveStatus::Saved { .. } => {}
        }
        let raw_title = (!arg.is_empty()).then_some(arg);
        let validated = match tars_core::validate_session_title(raw_title) {
            Ok(title) => title,
            Err(err) => {
                entry.notice = format!("Invalid fork title: {err}");
                return;
            }
        };
        entry.set_busy("forking", now);
        entry.notice = "Forking session...".into();
        let key = entry.key.clone();
        let source_id: tars_core::session::ConversationId = entry.id().into();
        let host = self.host.clone();
        self.spawn_job(Some(key.clone()), super::jobs::JobKind::Fork, async move {
            let result = host.fork(source_id, validated).await;
            let listing = if let Ok(ref new_id) = result {
                host.list().await.ok().and_then(|list| {
                    list.into_iter()
                        .find(|item| item.conversation_id == *new_id)
                })
            } else {
                None
            };
            Message::Forked(key, result, listing.map(Box::new))
        });
    }

    pub(super) fn delete_session(&mut self, id: String) {
        if !self.capacity() {
            return;
        }
        if self
            .entries
            .iter()
            .any(|e| e.id() == id && (e.session.is_some() || e.busy.is_some()))
            || self.host.lookup(&id.as_str().into()).is_some()
        {
            self.notice = "Close this session before deleting (/close)".into();
            return;
        }
        let now = self.clock.now();
        self.list_generation = self.list_generation.saturating_add(1);
        self.recently_deleted.insert(id.clone());
        let key = if let Some(entry) = self.entries.iter_mut().find(|e| e.id() == id) {
            entry.set_busy("deleting", now);
            Some(entry.key.clone())
        } else {
            None
        };
        let host = self.host.clone();
        let conv_id: tars_core::session::ConversationId = id.clone().into();
        self.spawn_job(key, super::jobs::JobKind::Delete, async move {
            let result = host.delete(conv_id).await;
            Message::Deleted(id, result)
        });
    }

    pub(super) fn request_external_edit(&mut self) {
        if self.startup.is_some()
            || self.quitting
            || self.confirmation.is_some()
            || self.panel.is_some()
            || self.folder_trust.is_some()
        {
            return;
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to edit a prompt externally".into();
            return;
        };
        if entry.workspace_rules_trust.is_some()
            || entry.workspace_agents_trust.is_some()
            || entry.workspace_mcp_trust.is_some()
            || entry.has_pending_prompt()
        {
            return;
        }
        if entry.session.is_none() {
            entry.notice = "Open a session first to edit a prompt externally".into();
            return;
        }
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to edit".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation before editing".into();
            return;
        }
        let raw = entry.editor.lines().join("\n");
        let initial = entry.paste_store.expand(&raw);
        self.pending_external_edit = Some(super::state::PendingExternalEdit {
            key: entry.key.clone(),
            initial,
        });
    }

    pub(super) fn paste_clipboard(&mut self) {
        if !self.capacity() {
            return;
        }
        let key = self.entries.get(self.selected).map(|e| e.key.clone());
        let text_reader = self.clipboard_text_reader.clone();
        let image_reader = self.clipboard_image_reader.clone();
        self.spawn_job(
            key.clone(),
            super::jobs::JobKind::ReadClipboardImage,
            async move {
                let result = super::jobs::blocking(move || match text_reader() {
                    Ok(Some(text)) if !text.is_empty() => {
                        Ok(super::jobs::ClipboardPayload::Text(text))
                    }
                    Ok(_) => image_reader()
                        .map(super::jobs::ClipboardPayload::Image)
                        .map_err(super::jobs::ClipboardReadError::Image),
                    Err(err) => Err(super::jobs::ClipboardReadError::Text(err)),
                })
                .await
                .unwrap_or_else(|e| {
                    Err(super::jobs::ClipboardReadError::Image(format!(
                        "Clipboard read task failed: {e}"
                    )))
                });
                Message::ClipboardReady { key, result }
            },
        );
    }

    pub(super) fn apply_external_edit_result(
        &mut self,
        key: &super::state::Key,
        result: Result<String, String>,
    ) {
        self.dirty = true;
        let Some(entry) = self.entry_mut(key) else {
            return;
        };
        match result {
            Ok(new_text) => {
                input::set_editor_text(&mut entry.editor, &new_text, false);
                entry.paste_store.clear();
                entry.reset_history_cursor();
                entry.notice = if new_text.trim().is_empty() {
                    "External edit cleared draft".into()
                } else {
                    "Updated draft from external editor".into()
                };
                self.sync_at_popup();
            }
            Err(error) => {
                entry.notice = error;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn run_pending_external_edit_with<F>(&mut self, runner: F) -> bool
    where
        F: FnOnce(&str) -> Result<String, String>,
    {
        let Some(pending) = self.pending_external_edit.take() else {
            return false;
        };
        let result = runner(&pending.initial);
        self.apply_external_edit_result(&pending.key, result);
        true
    }
}

fn resolve_child_agent_name(entry: &mut Entry, agent_id: &str) -> String {
    if let Some(name) = entry.known_agent_names.get(agent_id) {
        return name.clone();
    }
    let resolved = entry
        .session
        .as_ref()
        .and_then(|session| session.agent_snapshot(agent_id))
        .map(|snap| crate::transcript::display_single_line(&snap.name))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            let short = agent_id.get(..8).unwrap_or(agent_id);
            crate::transcript::display_single_line(short)
        });
    entry
        .known_agent_names
        .insert(agent_id.to_owned(), resolved.clone());
    resolved
}

fn repair_action_hint(error: &tars_core::application::ApplicationError) -> &'static str {
    if matches!(error, tars_core::application::ApplicationError::Repair(_)) {
        " — press F7 or run /repair"
    } else {
        ""
    }
}

fn retained_input_notice(error: &tars_core::application::ApplicationError) -> String {
    match error {
        tars_core::application::ApplicationError::Repair(
            tars_core::application::RepairError::Materials(diag),
        ) if diag.unpaired_count > 0 => format!(
            "Input retained: {} interrupted tool call(s) need repair — press F7 or run /repair",
            diag.unpaired_count
        ),
        tars_core::application::ApplicationError::Repair(
            tars_core::application::RepairError::Materials(diag),
        ) => format!(
            "Input retained: {} material issue(s) need repair — press F7 or run /repair",
            diag.issue_count
        ),
        tars_core::application::ApplicationError::Repair(_) => {
            format!("Input retained: {error} — press F7 or run /repair")
        }
        _ => format!("Input retained: {error}"),
    }
}

fn upsert_child_agent_progress(
    entry: &mut Entry,
    agent_id: &str,
    operation_id: &str,
    status_label: Option<String>,
    now: std::time::Instant,
) {
    let name = resolve_child_agent_name(entry, agent_id);
    if let Some(existing) = entry
        .child_progress
        .iter_mut()
        .find(|child| child.agent_id == agent_id)
    {
        existing.name = name;
        let op_changed = existing.operation_id != operation_id;
        if op_changed {
            existing.operation_id = operation_id.to_owned();
            existing.started_at = now;
        }
        if let Some(label) = status_label {
            existing.status_label = label;
        } else if op_changed {
            existing.status_label = "Running".to_owned();
        }
    } else {
        entry
            .child_progress
            .push(super::state::ChildAgentLiveState {
                agent_id: agent_id.to_owned(),
                name,
                operation_id: operation_id.to_owned(),
                status_label: status_label.unwrap_or_else(|| "Running".to_owned()),
                started_at: now,
            });
    }
}

fn child_progress_label(update: &tars_core::session::ProgressUpdate) -> Option<String> {
    use tars_core::session::{ProgressUpdate, ToolPhase};
    let raw = match update {
        ProgressUpdate::ModelStarted | ProgressUpdate::Reasoning { .. } => "Thinking".to_owned(),
        ProgressUpdate::Text { .. } => "Generating".to_owned(),
        ProgressUpdate::ModelOutputReady => "Processing".to_owned(),
        ProgressUpdate::ToolCallDelta { .. } => return None,
        ProgressUpdate::Compaction(_) => "Compacting".to_owned(),
        ProgressUpdate::Tool(call) => match call.phase {
            ToolPhase::Waiting | ToolPhase::Running => {
                let verb = if call.phase == ToolPhase::Waiting {
                    "Waiting"
                } else {
                    "Running"
                };
                let parsed_args =
                    serde_json::from_str::<serde_json::Value>(&call.arguments_summary).ok();
                let (title, target) = crate::transcript::friendly_tool_title_and_target(
                    &call.tool_name,
                    parsed_args.as_ref(),
                    Some(&call.arguments_summary),
                    None,
                );
                match target {
                    Some(target) if !target.is_empty() => format!("{verb} {title} ({target})"),
                    _ => format!("{verb} {title}"),
                }
            }
            _ => "Processing".to_owned(),
        },
    };
    let sanitized = crate::transcript::display_single_line(&raw);
    (!sanitized.is_empty()).then_some(sanitized)
}

fn drain_session_events(entry: &mut Entry, now: std::time::Instant) -> bool {
    const MAX_SESSION_EVENTS_PER_TICK: usize = 64;
    let Some(mut rx) = entry.session_events_rx.take() else {
        return false;
    };
    let mut dirty = false;
    let mut closed = false;
    for _ in 0..MAX_SESSION_EVENTS_PER_TICK {
        match rx.try_recv() {
            Ok(ev) => {
                use tars_core::events::{OperationStatus, SessionEvent};
                match ev.as_ref() {
                    SessionEvent::AgentRegistered { agent_id, name, .. } => {
                        if agent_id != entry.id() {
                            let clean = crate::transcript::display_single_line(name);
                            entry
                                .known_agent_names
                                .insert(agent_id.clone(), clean.clone());
                            if let Some(child) = entry
                                .child_progress
                                .iter_mut()
                                .find(|c| c.agent_id == *agent_id)
                            {
                                child.name = clean;
                            }
                        }
                        if let Some(session) = &entry.session {
                            entry.active_bg_count = session.active_background_tasks();
                        }
                    }
                    SessionEvent::BackgroundTaskChanged { .. }
                    | SessionEvent::InboxEventChanged { .. }
                    | SessionEvent::SessionLifecycleChanged { .. } => {
                        if let Some(session) = &entry.session {
                            entry.active_bg_count = session.active_background_tasks();
                        }
                    }
                    SessionEvent::OperationStateChanged {
                        target_agent_id,
                        operation_id,
                        status,
                        ..
                    } => {
                        if let Some(session) = &entry.session {
                            entry.active_bg_count = session.active_background_tasks();
                        }
                        if target_agent_id == entry.id()
                            && entry
                                .work
                                .as_ref()
                                .is_none_or(|w| w.turn_id.0 != *operation_id)
                        {
                            if *status == OperationStatus::Running {
                                entry.execution = "Running (background wakeup)".into();
                                entry.turn_started_at.get_or_insert(now);
                            } else if status.is_terminal() {
                                entry.execution = match status {
                                    OperationStatus::Completed => {
                                        "Completed (background wakeup)".into()
                                    }
                                    other => format!("Background wakeup: {other}"),
                                };
                                entry.turn_started_at = None;
                                entry.requested_material_version = None;
                            }
                        } else if target_agent_id != entry.id() {
                            if status.is_terminal() {
                                entry.child_progress.retain(|child| {
                                    !(child.agent_id == *target_agent_id
                                        && (child.operation_id == *operation_id
                                            || child.operation_id.is_empty()))
                                });
                            } else {
                                let label = if *status == OperationStatus::Creating {
                                    Some("Starting".to_owned())
                                } else {
                                    entry
                                        .child_progress
                                        .iter()
                                        .find(|c| {
                                            c.agent_id == *target_agent_id
                                                && c.operation_id == *operation_id
                                        })
                                        .map(|c| c.status_label.clone())
                                        .or_else(|| Some("Running".to_owned()))
                                };
                                upsert_child_agent_progress(
                                    entry,
                                    target_agent_id,
                                    operation_id,
                                    label,
                                    now,
                                );
                            }
                        }
                        if entry.viewed_agent_id.as_deref() == Some(target_agent_id.as_str()) {
                            entry.viewed_agent_dirty = true;
                        }
                    }
                    SessionEvent::AutoWakeupLimitReached {
                        agent_id,
                        max_auto_wakeups,
                        ..
                    } => {
                        if agent_id == entry.id() {
                            entry.notice = format!(
                                "Auto-wakeup limit ({max_auto_wakeups}) reached; remaining notifications queued for next turn"
                            );
                        } else {
                            entry.notice = format!(
                                "Agent {} reached auto-wakeup limit ({max_auto_wakeups}); remaining notifications queued",
                                tars_core::permission::escape_untrusted_text(agent_id)
                            );
                        }
                    }
                    SessionEvent::AgentProgress {
                        agent_id,
                        operation_id,
                        progress,
                        ..
                    } => {
                        if agent_id != entry.id() {
                            let already_idle = entry
                                .session
                                .as_ref()
                                .and_then(|s| s.agent_snapshot(agent_id))
                                .is_some_and(|snap| snap.active_operation_id.is_none());
                            if !already_idle {
                                let label = child_progress_label(&progress.update);
                                upsert_child_agent_progress(
                                    entry,
                                    agent_id,
                                    operation_id,
                                    label,
                                    now,
                                );
                            }
                        }
                    }
                }
                dirty = true;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                if let Some(session) = &entry.session {
                    entry.active_bg_count = session.active_background_tasks();
                    let agents = session.list_agents();
                    for snap in &agents {
                        if snap.agent_id != entry.id() {
                            entry.known_agent_names.insert(
                                snap.agent_id.clone(),
                                crate::transcript::display_single_line(&snap.name),
                            );
                        }
                    }
                    entry.child_progress.retain(|child| {
                        agents.iter().any(|snap| {
                            snap.agent_id == child.agent_id && snap.active_operation_id.is_some()
                        })
                    });
                    for snap in agents {
                        if snap.agent_id != entry.id()
                            && let Some(op_id) = snap.active_operation_id
                            && !entry
                                .child_progress
                                .iter()
                                .any(|child| child.agent_id == snap.agent_id)
                        {
                            entry
                                .child_progress
                                .push(super::state::ChildAgentLiveState {
                                    agent_id: snap.agent_id,
                                    name: crate::transcript::display_single_line(&snap.name),
                                    operation_id: op_id,
                                    status_label: "Running".to_owned(),
                                    started_at: now,
                                });
                        }
                    }
                    if entry.execution == "Running (background wakeup)"
                        && session.status().active_work.is_none()
                        && session
                            .agent_snapshot(entry.id())
                            .is_none_or(|snap| snap.active_operation_id.is_none())
                    {
                        entry.execution = "Completed (background wakeup)".into();
                        entry.turn_started_at = None;
                        entry.requested_material_version = None;
                    }
                    if let Some(agent_id) = entry.viewed_agent_id.as_deref() {
                        entry.viewed_agent_label =
                            session.agent_snapshot(agent_id).map(|snap| snap.name);
                        entry.viewed_agent_dirty = true;
                    }
                }
                dirty = true;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                closed = true;
                break;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
        }
    }
    if !closed {
        entry.session_events_rx = Some(rx);
    }
    dirty
}

fn init_prompt(writable: bool) -> String {
    let base = "\
Inspect this workspace and prepare a concise, accurate `AGENTS.md` for future coding agents working in this repository.

First explore the workspace using your available read-only tools:
1. Build, test, lint, and formatting commands (check manifest/config files such as `Cargo.toml`, `package.json`, `Makefile`, CI workflows, etc.).
2. Architecture and directory/module layout (crates, packages, key entry points, and layer boundaries).
3. Important coding conventions, safety/error-handling rules, and test patterns.
4. Existing `AGENTS.md` (if present at the workspace root).";

    if writable {
        format!(
            "{base}\n\n\
Then create `AGENTS.md` at the workspace root (or update it if it already exists, preserving any existing user rules and verified constraints). Keep it factual, concise, and grounded only in files you directly observed."
        )
    } else {
        format!(
            "{base}\n\n\
Note: File write/edit tools are disabled in this session. Do not attempt to modify files; instead, output a concise, ready-to-save `AGENTS.md` draft directly in your response, grounded only in files you directly observed."
        )
    }
}

fn sanitize_export_filename_segment(raw: &str) -> String {
    let mut slug: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    while slug.ends_with('_') {
        slug.pop();
    }
    if slug.is_empty() {
        "agent".to_owned()
    } else {
        slug
    }
}

enum CopyTarget {
    LastReply,
    CodeBlock(Option<usize>),
    SessionId,
}

fn collect_assistant_replies_from_blocks(blocks: &[causa::kernel::ContextBlock]) -> Vec<String> {
    let mut replies = Vec::new();
    for block in blocks {
        if let Some(source) = block.meta().source.as_deref()
            && tars_core::is_synthetic_user_source(source)
        {
            continue;
        }
        let causa::kernel::BlockContent::Message {
            role: causa::kernel::Role::Assistant,
            parts,
        } = block.content()
        else {
            continue;
        };
        let mut buf = String::new();
        let mut seen_media = false;
        for part in parts {
            match part {
                causa::kernel::ContentPart::Text(text) => {
                    if seen_media
                        && !buf.is_empty()
                        && !buf.ends_with('\n')
                        && !text.0.starts_with('\n')
                    {
                        buf.push('\n');
                    }
                    seen_media = false;
                    buf.push_str(&text.0);
                }
                causa::kernel::ContentPart::Media(_) => {
                    seen_media = true;
                }
                causa::kernel::ContentPart::Sealed(_) => {}
            }
        }
        if !buf.trim().is_empty() {
            replies.push(buf);
        }
    }
    replies
}

fn is_assistant_role_header(header: &str) -> bool {
    let clean = header.trim().trim_start_matches('●').trim();
    if clean.eq_ignore_ascii_case("assistant") || clean.eq_ignore_ascii_case("model") {
        return true;
    }
    if clean.is_empty()
        || clean.eq_ignore_ascii_case("system")
        || clean.eq_ignore_ascii_case("user")
        || clean.starts_with("Context summary")
        || crate::transcript::is_prelude_notice_text(clean)
        || clean.starts_with("Skill")
        || clean.starts_with("Task notification")
        || clean.starts_with("System reminder")
    {
        return false;
    }
    true
}

fn collect_assistant_replies_from_transcript(
    transcript: &crate::transcript::Transcript,
) -> Vec<String> {
    use crate::transcript::TranscriptSegment;
    let segments = &transcript.segments;
    let mut replies = Vec::new();
    let mut idx = 0;
    while idx < segments.len() {
        let (header_is_assistant, clean_empty) = match &segments[idx] {
            TranscriptSegment::AssistantHeader => (true, true),
            TranscriptSegment::RoleHeader(header) => (
                is_assistant_role_header(header),
                header.trim().trim_start_matches('●').trim().is_empty(),
            ),
            _ => {
                idx += 1;
                continue;
            }
        };
        idx += 1;
        let mut buf = String::new();
        let mut saw_markdown = false;
        while idx < segments.len() {
            match &segments[idx] {
                TranscriptSegment::MarkdownBody(body) => {
                    saw_markdown = true;
                    if !buf.is_empty() && !buf.ends_with('\n') && !body.starts_with('\n') {
                        buf.push('\n');
                    }
                    buf.push_str(body);
                    idx += 1;
                }
                TranscriptSegment::PlainBody(body) => {
                    if !buf.is_empty() && !buf.ends_with('\n') && !body.starts_with('\n') {
                        buf.push('\n');
                    }
                    buf.push_str(body);
                    idx += 1;
                }
                _ => break,
            }
        }
        if (header_is_assistant || (clean_empty && saw_markdown)) && !buf.trim().is_empty() {
            replies.push(buf);
        }
    }
    replies
}

fn extract_fenced_code_blocks(markdown: &str) -> Vec<(Option<String>, String)> {
    use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(markdown, options);
    let mut blocks = Vec::new();
    let mut active: Option<(Option<String>, String)> = None;
    for event in parser {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let lang = info
                    .split_whitespace()
                    .next()
                    .filter(|s| !s.is_empty())
                    .map(crate::transcript::display_single_line);
                active = Some((lang, String::new()));
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) => {
                active = None;
            }
            Event::Text(text) => {
                if let Some((_, buf)) = &mut active {
                    buf.push_str(&text);
                }
            }
            Event::Html(html) => {
                if let Some((_, buf)) = &mut active {
                    buf.push_str(&html);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some((_, buf)) = &mut active {
                    buf.push('\n');
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, raw)) = active.take() {
                    let code = raw
                        .strip_suffix("\r\n")
                        .or_else(|| raw.strip_suffix('\n'))
                        .unwrap_or(&raw)
                        .to_owned();
                    blocks.push((lang, code));
                }
            }
            _ => {}
        }
    }
    blocks
}

fn is_completion_notice(notice: &str) -> bool {
    notice.starts_with("Commands: ")
        || notice.starts_with("Paths: ")
        || notice.starts_with("Profiles: ")
        || notice.starts_with("Models: ")
        || notice.starts_with("Image: ")
        || notice.starts_with("Copy: ")
        || notice.starts_with("Effort: ")
        || notice.starts_with("Thinking: ")
        || notice.starts_with("Notify: ")
        || notice.starts_with("Theme: ")
        || notice.starts_with("Mode: ")
        || notice.starts_with("Auto-compact: ")
        || notice.starts_with("Rules: ")
        || notice.starts_with("Agents: ")
        || notice.starts_with("Sessions: ")
        || notice.starts_with("Subcommands: ")
        || notice.starts_with("Usage: ")
        || notice.starts_with("Open a session ")
        || notice.starts_with("No saved sessions")
        || notice.starts_with("No matching ")
        || notice.starts_with("No workspace ")
        || notice.starts_with("Invalid workspace ")
}

fn apply_completion_result(target: &mut String, result: input::CompleteResult) {
    match result {
        input::CompleteResult::None => {}
        input::CompleteResult::Modified { notice } => {
            if let Some(notice) = notice {
                *target = notice;
            } else if is_completion_notice(target) {
                target.clear();
            }
        }
        input::CompleteResult::Notice(notice) => {
            *target = notice;
        }
    }
}

fn scroll_match_into_view(entry: &mut Entry, viewport_height: usize, match_row: usize) {
    let height = viewport_height.max(1);
    let viewport = entry.viewport(height);
    let visible_rows = height.saturating_sub(viewport.reserved).max(1);
    let view_end = viewport.start.saturating_add(visible_rows);
    if match_row < viewport.start || match_row >= view_end {
        let target = match_row.saturating_sub(visible_rows / 3).min(viewport.end);
        entry.scroll = (target < viewport.end).then_some(target);
        if entry.scroll.is_none() {
            entry.has_unread_output = false;
        }
        entry.scroll_anchor = None;
    }
}

pub(crate) fn workspaces_match(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn workspaces_opt_match(a: Option<&std::path::Path>, b: Option<&std::path::Path>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(pa), Some(pb)) => workspaces_match(pa, pb),
        _ => false,
    }
}

fn sanitize_prompt_history_text(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned: String = normalized
        .chars()
        .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let max_bytes = tars_core::application::MAX_PROMPT_HISTORY_BYTES;
    if trimmed.len() <= max_bytes {
        return Some(trimmed.to_owned());
    }
    let mut end = max_bytes;
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = trimmed[..end].trim();
    (!truncated.is_empty()).then(|| truncated.to_owned())
}

fn seed_entry_input_history(
    entry: &mut Entry,
    cache: &[tars_core::application::PromptHistoryItem],
) {
    let seeded: Vec<String> = cache
        .iter()
        .filter(|item| item.matches_workspace)
        .take(super::state::MAX_INPUT_HISTORY)
        .map(|item| item.prompt_text.clone())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let local = std::mem::take(&mut entry.input_history);
    let local_set: std::collections::HashSet<&str> = local.iter().map(String::as_str).collect();
    let mut merged =
        Vec::with_capacity((seeded.len() + local.len()).min(super::state::MAX_INPUT_HISTORY));
    for item in seeded {
        if !local_set.contains(item.as_str())
            && merged.last().map(String::as_str) != Some(item.as_str())
        {
            merged.push(item);
        }
    }
    for item in local {
        if merged.last().map(String::as_str) != Some(item.as_str()) {
            merged.push(item);
        }
    }
    if merged.len() > super::state::MAX_INPUT_HISTORY {
        let drop_count = merged.len() - super::state::MAX_INPUT_HISTORY;
        merged.drain(..drop_count);
    }
    entry.input_history = merged;
}

#[cfg(test)]
mod tests {
    #[test]
    fn export_warning_names_the_import_boundary() {
        assert_eq!(super::export_warning(true), "");
        let warning = super::export_warning(false);
        assert!(warning.contains("64 MiB"));
        assert!(warning.contains("cannot import"));
    }

    #[test]
    fn collect_assistant_replies_skips_system_reminders_in_blocks_and_transcript() {
        use causa::kernel::{BlockContent, BlockMeta, ContextBlock, Role};

        let blocks = vec![
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::text(
                    Role::User,
                    "<system-reminder>\n[permission-mode]\nMode changed.\n</system-reminder>",
                ),
                BlockMeta::from_source(tars_core::SYSTEM_REMINDER_SOURCE),
            ),
            // Even a hypothetical assistant-role block tagged as system-reminder is skipped.
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::text(Role::Assistant, "synthetic reminder body"),
                BlockMeta::from_source("tars:system-reminder:lsp"),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::text(Role::Assistant, "Real assistant reply"),
                BlockMeta::from_source("assistant"),
            ),
        ];

        assert_eq!(
            super::collect_assistant_replies_from_blocks(&blocks),
            vec!["Real assistant reply".to_owned()]
        );

        let expanded = crate::transcript::Transcript::from_history_blocks(&[
            blocks[0].clone(),
            blocks[2].clone(),
        ]);
        assert_eq!(
            super::collect_assistant_replies_from_transcript(&expanded),
            vec!["Real assistant reply".to_owned()]
        );
        assert!(!super::is_assistant_role_header(
            "● System reminder · tars:system-reminder"
        ));
    }
}
