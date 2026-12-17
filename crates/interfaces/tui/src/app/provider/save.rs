use super::super::{
    App,
    commands::Panel,
    jobs::{JobKind, Message, blocking},
};
use super::validation::{
    FetchSecretSource, ProviderSavedState, SecretBox, ValidatedConnection, load_credential_cache,
    normalize_models_list, validate_model_limit_drafts, validate_step_2_fields,
};
use super::{ModelFetchStatus, ProviderWizardStep};
use std::collections::BTreeMap;
use std::sync::Arc;
use tars_config::{
    CredentialsStore, DiscoveredModel, ModelLimits, ProfileUpsertInput, default_config_path,
    fetch_available_models, upsert_profile_in_config,
};

impl App {
    pub(super) fn check_not_no_config(&mut self) -> bool {
        if self.options.no_config {
            if let Some(Panel::Provider(wizard)) = self.panel.as_mut() {
                wizard.clear_secret();
                wizard.error =
                    "Disabled under --no-config; omit --no-config or pass --config FILE".into();
            }
            self.notice =
                "Disabled under --no-config; omit --no-config or pass --config FILE".into();
            return false;
        }
        true
    }

    pub(super) fn advance_provider_to_step_3(&mut self) {
        if !self.check_not_no_config() {
            return;
        }
        let existing_names = self.credential_store_cache.clone();
        let target_config_path = self
            .options
            .config_path
            .clone()
            .or_else(default_config_path);
        let config = Arc::clone(&self.options.config);
        let Some(Panel::Provider(wizard)) = self.panel.as_mut() else {
            return;
        };
        if wizard.saving {
            return;
        }
        let Some(validated) =
            validate_step_2_fields(wizard, &config, &existing_names, target_config_path)
        else {
            return;
        };
        wizard.enter_step_3();
        let generation = wizard.fetch_generation;
        self.spawn_fetch_models(validated, generation);
    }

    pub(super) fn retry_fetch_provider_models(&mut self) {
        if !self.check_not_no_config() {
            return;
        }
        let existing_names = self.credential_store_cache.clone();
        let target_config_path = self
            .options
            .config_path
            .clone()
            .or_else(default_config_path);
        let config = Arc::clone(&self.options.config);
        let Some(Panel::Provider(wizard)) = self.panel.as_mut() else {
            return;
        };
        if wizard.saving {
            return;
        }
        let Some(validated) =
            validate_step_2_fields(wizard, &config, &existing_names, target_config_path)
        else {
            return;
        };
        wizard.error.clear();
        wizard.model_fetch_status = ModelFetchStatus::Fetching;
        wizard.fetch_generation = wizard.fetch_generation.wrapping_add(1);
        let generation = wizard.fetch_generation;
        self.spawn_fetch_models(validated, generation);
    }

    fn spawn_fetch_models(&mut self, validated: ValidatedConnection, generation: u64) {
        if tokio::runtime::Handle::try_current().is_err() || !self.capacity() {
            if let Some(Panel::Provider(wizard)) = self.panel.as_mut()
                && wizard.fetch_generation == generation
            {
                wizard.model_fetch_status = ModelFetchStatus::Idle;
            }
            return;
        }
        let secret_source = if !validated.trimmed_key.is_empty() {
            FetchSecretSource::Inline(SecretBox(validated.trimmed_key))
        } else if validated.has_store_cred {
            FetchSecretSource::Store {
                credentials_path: validated.credentials_path,
                credential_name: validated.store_cred_name,
            }
        } else if let Some(var_name) = validated.env_var_name {
            FetchSecretSource::Env(var_name)
        } else {
            FetchSecretSource::None
        };
        let provider = validated.provider;
        let endpoint = validated.endpoint;

        self.spawn_job(None, JobKind::FetchProviderModels, async move {
            let resolved_secret: Option<SecretBox> = match secret_source {
                FetchSecretSource::Inline(secret) => Some(secret),
                FetchSecretSource::Store {
                    credentials_path,
                    credential_name,
                } => blocking(move || {
                    CredentialsStore::load_optional(&credentials_path)
                        .ok()
                        .flatten()
                        .and_then(|store| store.get(&credential_name).map(str::to_owned))
                        .map(SecretBox)
                })
                .await
                .ok()
                .flatten(),
                FetchSecretSource::Env(var_name) => std::env::var(&var_name)
                    .ok()
                    .filter(|val| !val.trim().is_empty())
                    .map(SecretBox),
                FetchSecretSource::None => None,
            };
            let result = fetch_available_models(
                provider,
                endpoint.as_deref(),
                resolved_secret.as_ref().map(|s| s.0.as_str()),
            )
            .await
            .map_err(|err| err.to_string());
            drop(resolved_secret);
            Message::ProviderModelsFetched { generation, result }
        });
    }

    pub(super) fn quick_save_provider_step_2(&mut self) {
        if !self.check_not_no_config() {
            return;
        }
        let existing_names = self.credential_store_cache.clone();
        let target_config_path = self
            .options
            .config_path
            .clone()
            .or_else(default_config_path);
        let config = Arc::clone(&self.options.config);
        let Some(Panel::Provider(wizard)) = self.panel.as_mut() else {
            return;
        };
        if wizard.saving {
            return;
        }
        let Some(validated) =
            validate_step_2_fields(wizard, &config, &existing_names, target_config_path)
        else {
            return;
        };
        if wizard.selected_models.is_empty() {
            wizard.enter_step_3();
            let generation = wizard.fetch_generation;
            self.spawn_fetch_models(validated, generation);
            return;
        }
        let models = normalize_models_list(&wizard.selected_models);
        let Ok(models) = models else {
            wizard.enter_step_3();
            let generation = wizard.fetch_generation;
            self.spawn_fetch_models(validated, generation);
            return;
        };
        match validate_model_limit_drafts(wizard, &models) {
            Ok(limits) => self.save_provider_wizard(validated, models, limits),
            Err((field_cursor, msg)) => {
                wizard.enter_step_4(models);
                wizard.model_config_cursor = field_cursor;
                wizard.error = msg;
            }
        }
    }

    pub(super) fn confirm_provider_step_3(&mut self) {
        if !self.check_not_no_config() {
            return;
        }
        let existing_names = self.credential_store_cache.clone();
        let target_config_path = self
            .options
            .config_path
            .clone()
            .or_else(default_config_path);
        let config = Arc::clone(&self.options.config);
        let Some(Panel::Provider(wizard)) = self.panel.as_mut() else {
            return;
        };
        if wizard.saving {
            return;
        }
        let Some(_validated) =
            validate_step_2_fields(wizard, &config, &existing_names, target_config_path)
        else {
            return;
        };
        let candidates = wizard.visible_model_candidates();
        let highlighted = candidates.get(wizard.model_cursor);
        let custom_selected_without_toggle = !wizard.user_modified_selection
            && !wizard.has_existing_models
            && highlighted.is_some_and(|row| row.is_custom_entry);

        let raw_models: Vec<String> = if custom_selected_without_toggle {
            vec![highlighted.expect("checked above").id.clone()]
        } else if !wizard.selected_models.is_empty() {
            wizard.selected_models.clone()
        } else if let Some(candidate) = highlighted {
            vec![candidate.id.clone()]
        } else {
            let trimmed_query = wizard.model_query.trim();
            if !trimmed_query.is_empty()
                && !trimmed_query.chars().any(char::is_whitespace)
                && !trimmed_query.chars().any(char::is_control)
            {
                vec![trimmed_query.to_owned()]
            } else {
                wizard.error = "Select or enter at least one model".into();
                return;
            }
        };
        match normalize_models_list(&raw_models) {
            Ok(models) => {
                wizard.enter_step_4(models);
            }
            Err(err) => {
                wizard.error = err;
            }
        }
    }

    pub(super) fn confirm_provider_step_4(&mut self) {
        if !self.check_not_no_config() {
            return;
        }
        let existing_names = self.credential_store_cache.clone();
        let target_config_path = self
            .options
            .config_path
            .clone()
            .or_else(default_config_path);
        let config = Arc::clone(&self.options.config);
        let Some(Panel::Provider(wizard)) = self.panel.as_mut() else {
            return;
        };
        if wizard.saving {
            return;
        }
        let Some(validated) =
            validate_step_2_fields(wizard, &config, &existing_names, target_config_path)
        else {
            wizard.back_to_step_2();
            return;
        };
        let Ok(models) = normalize_models_list(&wizard.pending_models) else {
            wizard.back_to_step_3();
            return;
        };
        match validate_model_limit_drafts(wizard, &models) {
            Ok(limits) => self.save_provider_wizard(validated, models, limits),
            Err((field_cursor, msg)) => {
                wizard.model_config_cursor = field_cursor;
                wizard.error = msg;
            }
        }
    }

    fn save_provider_wizard(
        &mut self,
        validated: ValidatedConnection,
        normalized_models: Vec<String>,
        model_limits: BTreeMap<String, ModelLimits>,
    ) {
        if !self.capacity() {
            return;
        }
        let Some(Panel::Provider(wizard)) = self.panel.as_mut() else {
            return;
        };
        if normalized_models.is_empty() {
            wizard.error = "Select or enter at least one model".into();
            return;
        }

        let (secret_box, credential_name) = if !validated.trimmed_key.is_empty() {
            (
                Some(SecretBox(validated.trimmed_key)),
                validated.profile_name.clone(),
            )
        } else if validated.has_store_cred {
            (None, validated.store_cred_name)
        } else if let Some(var) = &validated.env_var_name {
            wizard.error = format!(
                "Enter an API key to migrate env:{var} into credentials.toml (Esc to go back)"
            );
            return;
        } else {
            wizard.error = "API key is required".into();
            return;
        };

        wizard.clear_secret();
        wizard.saving = true;
        wizard.error.clear();

        let primary_model = normalized_models[0].clone();
        let input = ProfileUpsertInput {
            profile_name: validated.profile_name.clone(),
            provider: validated.provider,
            model: primary_model,
            models: normalized_models,
            credential: credential_name,
            endpoint: validated.endpoint,
            max_output_tokens: None,
            context_window: None,
            model_limits,
            clear_profile_limits: true,
        };
        let config_path = validated.config_path;
        let credentials_path = validated.credentials_path;
        let profile_name = validated.profile_name;

        self.spawn_job(None, JobKind::SaveProvider, async move {
            let res = blocking(move || -> Result<ProviderSavedState, String> {
                if let Some(secret) = secret_box {
                    CredentialsStore::set(&credentials_path, &profile_name, &secret.0)
                        .map_err(|e| e.to_string())?;
                }
                let config =
                    upsert_profile_in_config(&config_path, &input).map_err(|e| e.to_string())?;
                let credential_cache = load_credential_cache(&credentials_path);
                Ok(ProviderSavedState {
                    config_path,
                    credentials_path,
                    profile_name,
                    config,
                    credential_cache,
                })
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|inner| inner);
            Message::ProviderSaved(res)
        });
    }

    pub(in super::super) fn provider_models_fetched(
        &mut self,
        generation: u64,
        result: Result<Vec<DiscoveredModel>, String>,
    ) {
        let Some(Panel::Provider(wizard)) = self.panel.as_mut() else {
            return;
        };
        if wizard.step != ProviderWizardStep::SelectModels || wizard.fetch_generation != generation
        {
            return;
        }
        match result {
            Ok(models) => {
                wizard.model_fetch_status = ModelFetchStatus::Loaded;
                wizard.fetched_models = models;
                if !wizard.has_existing_models
                    && !wizard.user_modified_selection
                    && !wizard.fetched_models.is_empty()
                    && let Some(suggested) = &wizard.suggested_model
                {
                    if wizard.fetched_models.iter().any(|m| m.id == *suggested) {
                        wizard.selected_models = vec![suggested.clone()];
                    } else {
                        wizard.selected_models.clear();
                    }
                }
                wizard.model_cursor = 0;
                wizard.error.clear();
            }
            Err(err) => {
                let escaped = tars_governance::escape_untrusted_text(&err);
                wizard.model_fetch_status = ModelFetchStatus::Failed(escaped);
                wizard.model_cursor = 0;
            }
        }
    }

    pub(in super::super) fn provider_saved(&mut self, result: Result<ProviderSavedState, String>) {
        match result {
            Ok(saved) => {
                self.provider_config_generation += 1;
                self.options.config = Arc::new(saved.config);
                self.options.config_path = Some(saved.config_path.clone());
                self.options.profile = Some(saved.profile_name.clone());
                self.options.preset = match (
                    self.options.config.preset(Some(&saved.profile_name)),
                    self.options.code_execution_enabled.is_some()
                        || self.options.web_search_enabled.is_some(),
                ) {
                    (Ok(Some(_)), true) => self
                        .options
                        .config
                        .definition(
                            Some(&saved.profile_name),
                            tars_config::DefinitionOverrides {
                                code_execution_enabled: self.options.code_execution_enabled,
                                web_search: self.options.web_search_enabled,
                                ..Default::default()
                            },
                        )
                        .ok(),
                    (Ok(preset), _) => preset,
                    (Err(_), _) => None,
                };
                self.options.credentials_path = Some(saved.credentials_path.clone());
                self.credentials_path = Some(saved.credentials_path.clone());
                self.user_rules_path = self
                    .options
                    .config
                    .config_dir()
                    .map(|dir| dir.join("permissions.toml"));
                self.credential_store_cache = saved.credential_cache;

                // Update runtime config in place so existing open entries in
                // HostInner.entries remain registered and saveable.
                self.host.update_runtime_config(
                    self.credentials_path.clone(),
                    self.user_rules_path.clone(),
                    self.options.config.model_profiles(),
                );
                let _ = self
                    .host
                    .update_web_search_config(self.options.config.web_search().cloned());

                if matches!(self.panel, Some(Panel::Provider(_))) {
                    self.panel = None;
                }

                let has_open_or_busy = self
                    .entries
                    .iter()
                    .any(|e| e.session.is_some() || e.busy.is_some());
                let trust_blocks_autostart = self.folder_trust.is_some()
                    || self.invalid_startup_workspace
                    || (self.options.check_folder_trust
                        && self.startup_workspace_root().is_some()
                        && self.trusted_workspace.is_none());

                if !has_open_or_busy
                    && !trust_blocks_autostart
                    && !self.quitting
                    && self.confirmation.is_none()
                    && let Some(preset) = self.options.preset.clone()
                {
                    let workspace_root = self
                        .trusted_workspace
                        .clone()
                        .or_else(|| self.options.workspace.clone())
                        .or_else(|| preset.workspace_root.clone())
                        .or_else(|| {
                            (!self.options.check_folder_trust)
                                .then(|| std::env::current_dir().ok())
                                .flatten()
                        });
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
                            if let Err(err) = self.prepare_and_open_definition(definition) {
                                self.notice = format!(
                                    "Saved provider {} · could not auto-open session: {} · run /new",
                                    crate::transcript::display_single_line(&saved.profile_name),
                                    crate::transcript::display_single_line(&err),
                                );
                            } else {
                                self.notice = format!(
                                    "Saved provider {} · started session",
                                    crate::transcript::display_single_line(&saved.profile_name),
                                );
                            }
                        }
                        Err(err) => {
                            self.notice = format!(
                                "Saved provider {} · could not auto-open session: {} · run /new",
                                crate::transcript::display_single_line(&saved.profile_name),
                                crate::transcript::display_single_line(&err),
                            );
                        }
                    }
                } else {
                    self.notice = format!(
                        "Saved provider {} · ready for /new or /model",
                        crate::transcript::display_single_line(&saved.profile_name),
                    );
                }
            }
            Err(err) => {
                let escaped = tars_governance::escape_untrusted_text(&err);
                if let Some(Panel::Provider(wizard)) = self.panel.as_mut() {
                    wizard.saving = false;
                    wizard.error = escaped;
                } else {
                    self.notice = format!("Failed to save provider: {escaped}");
                }
            }
        }
    }
}
