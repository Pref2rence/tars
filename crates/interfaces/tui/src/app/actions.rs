use super::{
    jobs::Message,
    state::{App, Entry},
};
use crate::input;
use causa::runtime::new_block_id;
use std::path::PathBuf;
use tars_app::application::{ManagedSession, PreparedCreate};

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
    let saved = tars_app::material::save_new(&path, &context).map_err(|e| e.to_string())?;
    Ok((path.display().to_string(), saved.importable))
}

impl App {
    pub(super) fn default_workspace_tools(&self) -> Vec<tars_kernel::definition::WorkspaceTool> {
        self.sandbox_status
            .as_ref()
            .map(tars_sandbox::SandboxStatus::is_available)
            .or_else(|| self.sandbox.as_ref().map(|check| check.available))
            .map(tars_config::default_tools_for_sandbox)
            .unwrap_or_else(tars_config::default_tools_for_current_platform)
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
        def: &tars_kernel::definition::SessionDefinition,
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
        def: &tars_kernel::definition::SessionDefinition,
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
        def: &tars_kernel::definition::SessionDefinition,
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
        definition: tars_kernel::definition::SessionDefinition,
    ) -> Result<(String, String), String> {
        self.prepare_and_open_definition_with_profile(definition, None)
    }

    pub(super) fn prepare_and_open_definition_with_profile(
        &mut self,
        definition: tars_kernel::definition::SessionDefinition,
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
        definition: &mut tars_kernel::definition::SessionDefinition,
    ) {
        if self.options.no_config || definition.reasoning_effort.is_some() {
            return;
        }
        if let Some(remembered) = self
            .model_reasoning_preferences
            .get(definition.model.trim())
            && let Ok(valid) = tars_kernel::definition::validate_effort_for_model(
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
        preset: &tars_kernel::definition::SessionDefinition,
        workspace_root: Option<PathBuf>,
        tools: Option<Vec<tars_kernel::definition::WorkspaceTool>>,
    ) -> Result<tars_kernel::definition::SessionDefinition, String> {
        let mut definition = if self.options.config.preset(profile).ok().flatten().is_some() {
            self.options
                .config
                .definition(
                    profile,
                    tars_config::DefinitionOverrides {
                        model: (!preset.model.trim().is_empty()).then(|| preset.model.clone()),
                        workspace_root,
                        tools,
                        code_execution_enabled: self.options.code_execution_enabled,
                        web_search: self.options.web_search_enabled,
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
                tars_config::DefinitionOverrides {
                    model: explicit_model.clone(),
                    workspace_root: current_effective_def.workspace_root.clone(),
                    tools: (!current_effective_def.tools.is_empty())
                        .then(|| current_effective_def.tools.clone()),
                    code_execution_enabled: self.options.code_execution_enabled,
                    web_search: self.options.web_search_enabled,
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
            let target = tars_kernel::definition::ModelSwitchTarget::from_definition(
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
                            tars_config::DefinitionOverrides {
                                model: explicit_model,
                                code_execution_enabled: self.options.code_execution_enabled,
                                web_search: self.options.web_search_enabled,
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
                        tars_app::application::ApplicationError::Session(
                            tars_execution::session::SessionError::Busy { .. },
                        ) => "Cannot switch models while a turn is running; wait or press Esc to interrupt"
                            .into(),
                        tars_app::application::ApplicationError::Compacting => {
                            "Cannot switch models while session is compacting; wait for it to finish"
                                .into()
                        }
                        tars_app::application::ApplicationError::Saving => {
                            "Cannot switch models while session is saving; try again in a moment"
                                .into()
                        }
                        tars_app::application::ApplicationError::RewindBlocked(reason)
                        | tars_app::application::ApplicationError::ForkNotReady(reason) => {
                            format!(
                                "Cannot switch models: {}",
                                crate::transcript::display_single_line(&reason)
                            )
                        }
                        tars_app::application::ApplicationError::SaveBlocked(store_err) => {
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
            tars_config::DefinitionOverrides {
                model: explicit_model.clone(),
                workspace_root: active_or_cli_ws.clone(),
                code_execution_enabled: self.options.code_execution_enabled,
                web_search: self.options.web_search_enabled,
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
                tars_config::DefinitionOverrides {
                    model: explicit_model.clone(),
                    workspace_root,
                    tools,
                    code_execution_enabled: self.options.code_execution_enabled,
                    web_search: self.options.web_search_enabled,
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
                        tars_config::DefinitionOverrides {
                            model: explicit_model,
                            code_execution_enabled: self.options.code_execution_enabled,
                            web_search: self.options.web_search_enabled,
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
}

mod export_copy;
mod helpers;
mod poll_ops;
mod search_completion;
mod session_edit;
mod submission;
#[cfg(test)]
mod tests;
mod trust_doctor;

pub(crate) use helpers::workspaces_match;
