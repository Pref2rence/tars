use std::collections::{BTreeMap, HashSet};
use tars_config::{Config, DiscoveredModel, PROVIDER_PRESETS};
use tars_kernel::definition::{CredentialRef, Provider};

/// Cached read-only state of `credentials.toml` entry names (never secret values).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum CredentialStoreCache {
    /// Not yet loaded from disk.
    #[default]
    Unknown,
    /// Credentials store disabled (e.g., `--no-config` or unresolvable home dir).
    Unavailable,
    /// Successfully loaded sorted entry names without secret values.
    Loaded(Vec<String>),
    /// Store exists but failed validation (symlink, insecure permissions, syntax, or size).
    Error,
}

impl CredentialStoreCache {
    pub(crate) fn contains(&self, name: &str) -> bool {
        match self {
            Self::Loaded(names) => names.iter().any(|entry| entry == name),
            Self::Unknown | Self::Unavailable | Self::Error => false,
        }
    }
}

/// Active step of [`Panel::Provider`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProviderWizardStep {
    /// Entry step: list already-configured profiles with `+ Add model provider` at bottom.
    ConfiguredProviders,
    /// Add Step 1: pick one of the 7 built-in presets or Custom.
    SelectPreset,
    /// Configure connection, profile identity, and masked API key.
    Configure,
    /// Discover, filter, and multi-select models from the endpoint `/models` API.
    SelectModels,
    /// Step 4: configure explicit `max_output_tokens`, `context_window`, and `reasoning_efforts`.
    ConfigureModels,
}

/// Editable/selectable field kind in [`ProviderWizardStep::Configure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProviderFieldKind {
    Protocol,
    Endpoint,
    ProfileName,
    ApiKey,
}

/// Number of configurable slots per model in [`ProviderWizardStep::ConfigureModels`].
pub(crate) const MODEL_CONFIG_SLOT_COUNT: usize = 4;

/// Default `max_output_tokens` prefilled in Step 4 for Anthropic models when unset.
pub(crate) const DEFAULT_ANTHROPIC_MAX_OUTPUT_TOKENS: u32 = 8192;

/// Per-model draft values edited in [`ProviderWizardStep::ConfigureModels`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelLimitsDraft {
    pub(crate) max_output_tokens: String,
    pub(crate) context_window: String,
    /// Ordered toggle flags matching [`tars_kernel::definition::STANDARD_REASONING_EFFORTS`]
    /// (`["low", "medium", "high", "xhigh", "max"]`). Defaults to all enabled.
    pub(crate) efforts: [bool; 5],
    /// Optional explicit per-model `default_reasoning_effort` (`None` = `auto`).
    pub(crate) default_reasoning_effort: Option<String>,
    /// Optional explicit per-model `input_modalities` preserved losslessly across edits.
    pub(crate) input_modalities: Option<Vec<String>>,
    pub(crate) user_edited_max_tokens: bool,
    pub(crate) user_edited_context_window: bool,
    pub(crate) auto_prefilled_anthropic_max: bool,
}

impl Default for ModelLimitsDraft {
    fn default() -> Self {
        Self {
            max_output_tokens: String::new(),
            context_window: String::new(),
            efforts: [true; 5],
            default_reasoning_effort: None,
            input_modalities: None,
            user_edited_max_tokens: false,
            user_edited_context_window: false,
            auto_prefilled_anthropic_max: false,
        }
    }
}

impl ModelLimitsDraft {
    pub(crate) fn efforts_from_profile(efforts: &[String]) -> [bool; 5] {
        let mut flags = [false; 5];
        for (idx, standard) in tars_kernel::definition::STANDARD_REASONING_EFFORTS
            .iter()
            .enumerate()
        {
            flags[idx] = efforts.iter().any(|val| val.eq_ignore_ascii_case(standard));
        }
        flags
    }

    pub(crate) fn enabled_effort_names(&self) -> Vec<String> {
        tars_kernel::definition::STANDARD_REASONING_EFFORTS
            .iter()
            .enumerate()
            .filter(|&(idx, _)| self.efforts[idx])
            .map(|(_, name)| (*name).to_owned())
            .collect()
    }

    pub(crate) fn to_reasoning_efforts_option(&self) -> Option<Vec<String>> {
        if self.efforts.iter().all(|&enabled| enabled) {
            None
        } else {
            Some(self.enabled_effort_names())
        }
    }

    pub(crate) fn default_choices(&self) -> Vec<Option<String>> {
        let mut choices = Vec::with_capacity(7);
        choices.push(None);
        choices.push(Some("off".to_owned()));
        for name in self.enabled_effort_names() {
            choices.push(Some(name));
        }
        choices
    }

    pub(crate) fn cycle_default_effort(&mut self, forward: bool) {
        let choices = self.default_choices();
        let current_idx = choices
            .iter()
            .position(|c| match (c, &self.default_reasoning_effort) {
                (None, None) => true,
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => false,
            })
            .unwrap_or(0);
        let next_idx = if forward {
            (current_idx + 1) % choices.len()
        } else {
            (current_idx + choices.len() - 1) % choices.len()
        };
        self.default_reasoning_effort = choices[next_idx].clone();
    }

    pub(crate) fn prune_default_effort(&mut self) {
        let Some(current) = self.default_reasoning_effort.as_deref() else {
            return;
        };
        if current.eq_ignore_ascii_case("off") || current.eq_ignore_ascii_case("none") {
            return;
        }
        let allowed = self.enabled_effort_names();
        if !allowed.iter().any(|val| val.eq_ignore_ascii_case(current)) {
            self.default_reasoning_effort = None;
        }
    }

    pub(crate) fn summary_efforts(&self) -> String {
        let enabled = self.enabled_effort_names();
        if enabled.len() == tars_kernel::definition::STANDARD_REASONING_EFFORTS.len() {
            "all".to_owned()
        } else if enabled.is_empty() {
            "none".to_owned()
        } else {
            enabled.join(",")
        }
    }
}

/// Asynchronous `/models` fetch status in [`ProviderWizardStep::SelectModels`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ModelFetchStatus {
    #[default]
    Idle,
    Fetching,
    Loaded,
    Failed(String),
}

/// One selectable row in Step 3 (`SelectModels`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelCandidateRow {
    pub(crate) id: String,
    pub(crate) display_name: Option<String>,
    pub(crate) owned_by: Option<String>,
    pub(crate) context_window: Option<u64>,
    pub(crate) is_custom_entry: bool,
}

/// State for `/provider`: manage configured profiles, add presets, select models, and set limits.
pub(crate) struct ProviderWizardState {
    pub(crate) step: ProviderWizardStep,
    pub(crate) configured_cursor: usize,
    pub(crate) selected_preset: usize,
    pub(crate) editing_existing: bool,
    pub(crate) is_custom: bool,
    pub(crate) preset_label: String,
    pub(crate) preset_endpoint: Option<String>,
    pub(crate) preset_requires_api_key: bool,
    pub(crate) provider: Provider,
    pub(crate) profile_name: String,
    pub(crate) initial_profile_name: String,
    pub(crate) endpoint: String,
    pub(crate) api_key: String,
    pub(crate) ollama_default_hint: bool,
    pub(crate) active_field: usize,
    pub(crate) saving: bool,
    pub(crate) error: String,
    pub(crate) existing_credential: Option<CredentialRef>,
    pub(crate) suggested_model: Option<String>,
    pub(crate) has_existing_models: bool,
    pub(crate) user_modified_selection: bool,
    pub(crate) model_fetch_status: ModelFetchStatus,
    pub(crate) fetched_models: Vec<DiscoveredModel>,
    pub(crate) model_query: String,
    pub(crate) model_cursor: usize,
    pub(crate) selected_models: Vec<String>,
    pub(crate) pending_models: Vec<String>,
    pub(crate) model_limit_drafts: BTreeMap<String, ModelLimitsDraft>,
    pub(crate) model_config_cursor: usize,
    pub(crate) effort_cursor: usize,
    pub(crate) notice: String,
    pub(crate) fetch_generation: u64,
}

impl Drop for ProviderWizardState {
    fn drop(&mut self) {
        clear_secret(&mut self.api_key);
    }
}

impl ProviderWizardState {
    pub(crate) fn new() -> Self {
        Self {
            step: ProviderWizardStep::ConfiguredProviders,
            configured_cursor: 0,
            selected_preset: 0,
            editing_existing: false,
            is_custom: false,
            preset_label: String::new(),
            preset_endpoint: None,
            preset_requires_api_key: true,
            provider: Provider::OpenAiChat,
            profile_name: String::new(),
            initial_profile_name: String::new(),
            endpoint: String::new(),
            api_key: String::new(),
            ollama_default_hint: false,
            active_field: 0,
            saving: false,
            error: String::new(),
            existing_credential: None,
            suggested_model: None,
            has_existing_models: false,
            user_modified_selection: false,
            model_fetch_status: ModelFetchStatus::Idle,
            fetched_models: Vec::new(),
            model_query: String::new(),
            model_cursor: 0,
            selected_models: Vec::new(),
            pending_models: Vec::new(),
            model_limit_drafts: BTreeMap::new(),
            model_config_cursor: 0,
            effort_cursor: 0,
            notice: String::new(),
            fetch_generation: 0,
        }
    }

    pub(crate) fn clear_secret(&mut self) {
        clear_secret(&mut self.api_key);
        self.ollama_default_hint = false;
    }

    pub(crate) fn enter_select_preset(&mut self) {
        self.clear_secret();
        self.editing_existing = false;
        self.is_custom = false;
        self.error.clear();
        self.saving = false;
        self.step = ProviderWizardStep::SelectPreset;
    }

    fn seed_limit_drafts_from_profile(&mut self, profile: &tars_config::ModelProfile) {
        for model_id in profile.available_models() {
            let eff_max = profile.effective_max_output_tokens(&model_id);
            let eff_cw = profile.effective_context_window(&model_id);
            let max_output_tokens = eff_max.map(|v| v.to_string()).unwrap_or_default();
            let context_window = eff_cw.map(|v| v.to_string()).unwrap_or_default();
            let efforts = ModelLimitsDraft::efforts_from_profile(
                &profile.effective_reasoning_efforts(&model_id),
            );
            let default_reasoning_effort = profile
                .limits_for(&model_id)
                .and_then(|limits| limits.default_reasoning_effort.clone());
            let input_modalities = profile.effective_input_modalities(&model_id);
            self.model_limit_drafts.insert(
                model_id,
                ModelLimitsDraft {
                    max_output_tokens,
                    context_window,
                    efforts,
                    default_reasoning_effort,
                    input_modalities,
                    user_edited_max_tokens: eff_max.is_some(),
                    user_edited_context_window: eff_cw.is_some(),
                    auto_prefilled_anthropic_max: false,
                },
            );
        }
    }

    pub(crate) fn enter_edit_existing(&mut self, profile_name: &str, config: &Config) {
        self.clear_secret();
        self.error.clear();
        self.saving = false;
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.model_fetch_status = ModelFetchStatus::Idle;
        self.fetched_models.clear();
        self.model_query.clear();
        self.model_cursor = 0;
        self.selected_models.clear();
        self.pending_models.clear();
        self.model_limit_drafts.clear();
        self.model_config_cursor = 0;
        self.existing_credential = None;
        self.suggested_model = None;
        self.has_existing_models = false;
        self.user_modified_selection = false;

        let profiles = config.model_profiles();
        let Some(existing) = profiles.get(profile_name) else {
            self.enter_select_preset();
            return;
        };
        let preset_requires_api_key = tars_config::find_provider_preset(profile_name)
            .is_none_or(|preset| preset.requires_api_key);
        self.editing_existing = true;
        self.is_custom = false;
        self.preset_label = profile_name.to_owned();
        self.preset_endpoint = None;
        self.preset_requires_api_key = preset_requires_api_key;
        self.provider = existing.provider;
        self.profile_name = profile_name.to_owned();
        self.initial_profile_name = profile_name.to_owned();
        self.endpoint = existing.endpoint.clone().unwrap_or_default();
        self.existing_credential = Some(existing.credential.clone());
        let avail = existing.available_models();
        self.has_existing_models = !avail.is_empty();
        self.selected_models = avail;
        self.seed_limit_drafts_from_profile(existing);
        self.active_field = 0;
        self.step = ProviderWizardStep::Configure;
    }

    pub(crate) fn enter_step_2(&mut self, config: &Config) {
        self.clear_secret();
        self.error.clear();
        self.saving = false;
        self.editing_existing = false;
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.model_fetch_status = ModelFetchStatus::Idle;
        self.fetched_models.clear();
        self.model_query.clear();
        self.model_cursor = 0;
        self.selected_models.clear();
        self.pending_models.clear();
        self.model_limit_drafts.clear();
        self.model_config_cursor = 0;
        self.existing_credential = None;
        self.suggested_model = None;
        self.has_existing_models = false;
        self.user_modified_selection = false;

        let profiles = config.model_profiles();
        if let Some(preset) = PROVIDER_PRESETS.get(self.selected_preset) {
            self.is_custom = false;
            self.preset_label = preset.label.to_owned();
            self.preset_endpoint = preset.endpoint.map(str::to_owned);
            self.preset_requires_api_key = preset.requires_api_key;
            self.provider = preset.provider;
            self.profile_name = preset.id.to_owned();
            self.initial_profile_name = preset.id.to_owned();
            self.suggested_model =
                (!preset.suggested_model.is_empty()).then(|| preset.suggested_model.to_owned());

            if let Some(existing) = profiles.get(preset.id) {
                self.endpoint = existing
                    .endpoint
                    .clone()
                    .unwrap_or_else(|| preset.endpoint.unwrap_or_default().to_owned());
                self.existing_credential = Some(existing.credential.clone());
                let avail = existing.available_models();
                self.has_existing_models = !avail.is_empty();
                self.selected_models = avail;
                self.seed_limit_drafts_from_profile(existing);
            } else {
                self.endpoint = preset.endpoint.unwrap_or_default().to_owned();
                if preset.id == "ollama" {
                    self.api_key = "ollama".to_owned();
                    self.ollama_default_hint = true;
                }
            }
            // Start focus on API Key (index 1) for key-requiring presets, or ProfileName (index 0) for ollama.
            self.active_field = if preset.requires_api_key { 1 } else { 0 };
        } else {
            self.is_custom = true;
            self.preset_label = "Custom provider".to_owned();
            self.preset_endpoint = None;
            self.preset_requires_api_key = true;
            self.provider = Provider::OpenAiChat;
            self.profile_name = "custom".to_owned();
            self.initial_profile_name = "custom".to_owned();
            self.endpoint.clear();
            self.active_field = 0;
        }
        self.step = ProviderWizardStep::Configure;
    }

    pub(crate) fn enter_step_3(&mut self) {
        self.step = ProviderWizardStep::SelectModels;
        self.error.clear();
        self.model_query.clear();
        self.model_cursor = 0;
        self.fetched_models.clear();
        self.user_modified_selection = false;
        self.model_fetch_status = ModelFetchStatus::Fetching;
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        if self.selected_models.is_empty()
            && let Some(suggested) = &self.suggested_model
        {
            self.selected_models.push(suggested.clone());
        }
    }

    pub(crate) fn enter_step_4(&mut self, models: Vec<String>) {
        self.pending_models = models;
        let is_anthropic = self.provider == Provider::Anthropic;
        for model_id in &self.pending_models {
            let discovered_cw = self
                .fetched_models
                .iter()
                .find(|m| m.id == *model_id)
                .and_then(|m| m.context_window);
            let draft = self.model_limit_drafts.entry(model_id.clone()).or_default();
            if draft.context_window.is_empty()
                && !draft.user_edited_context_window
                && let Some(cw) = discovered_cw
            {
                draft.context_window = cw.to_string();
            }
            if is_anthropic {
                if draft.max_output_tokens.is_empty() && !draft.user_edited_max_tokens {
                    draft.max_output_tokens = DEFAULT_ANTHROPIC_MAX_OUTPUT_TOKENS.to_string();
                    draft.auto_prefilled_anthropic_max = true;
                }
            } else if draft.auto_prefilled_anthropic_max && !draft.user_edited_max_tokens {
                draft.max_output_tokens.clear();
                draft.auto_prefilled_anthropic_max = false;
            }
        }
        self.model_config_cursor = 0;
        self.effort_cursor = 0;
        self.error.clear();
        self.notice.clear();
        self.step = ProviderWizardStep::ConfigureModels;
    }

    pub(crate) fn back_to_step_2(&mut self) {
        self.step = ProviderWizardStep::Configure;
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.model_fetch_status = ModelFetchStatus::Idle;
        self.error.clear();
    }

    pub(crate) fn back_to_step_3(&mut self) {
        self.step = ProviderWizardStep::SelectModels;
        self.error.clear();
    }

    pub(crate) fn back_to_configured(&mut self) {
        self.clear_secret();
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.model_fetch_status = ModelFetchStatus::Idle;
        self.fetched_models.clear();
        self.selected_models.clear();
        self.pending_models.clear();
        self.model_limit_drafts.clear();
        self.model_config_cursor = 0;
        self.existing_credential = None;
        self.suggested_model = None;
        self.has_existing_models = false;
        self.user_modified_selection = false;
        self.model_query.clear();
        self.model_cursor = 0;
        self.editing_existing = false;
        self.is_custom = false;
        self.error.clear();
        self.saving = false;
        self.step = ProviderWizardStep::ConfiguredProviders;
    }

    pub(crate) fn back_to_step_1(&mut self) {
        self.clear_secret();
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.model_fetch_status = ModelFetchStatus::Idle;
        self.fetched_models.clear();
        self.selected_models.clear();
        self.pending_models.clear();
        self.model_limit_drafts.clear();
        self.model_config_cursor = 0;
        self.existing_credential = None;
        self.suggested_model = None;
        self.has_existing_models = false;
        self.user_modified_selection = false;
        self.model_query.clear();
        self.model_cursor = 0;
        self.editing_existing = false;
        self.error.clear();
        self.saving = false;
        self.step = ProviderWizardStep::SelectPreset;
    }

    pub(crate) fn effective_existing_credential(&self, config: &Config) -> Option<CredentialRef> {
        let current_name = self.profile_name.trim();
        if current_name == self.initial_profile_name
            && let Some(cred) = &self.existing_credential
        {
            return Some(cred.clone());
        }
        config
            .model_profiles()
            .get(current_name)
            .map(|profile| profile.credential.clone())
    }

    pub(crate) fn fields(&self) -> Vec<ProviderFieldKind> {
        if self.is_custom {
            vec![
                ProviderFieldKind::Protocol,
                ProviderFieldKind::Endpoint,
                ProviderFieldKind::ProfileName,
                ProviderFieldKind::ApiKey,
            ]
        } else if self.editing_existing {
            vec![
                ProviderFieldKind::Protocol,
                ProviderFieldKind::Endpoint,
                ProviderFieldKind::ApiKey,
            ]
        } else {
            vec![ProviderFieldKind::ProfileName, ProviderFieldKind::ApiKey]
        }
    }

    pub(crate) fn current_field(&self) -> Option<ProviderFieldKind> {
        if self.step != ProviderWizardStep::Configure {
            return None;
        }
        let fields = self.fields();
        fields
            .get(self.active_field.min(fields.len().saturating_sub(1)))
            .copied()
    }

    pub(crate) fn masked_api_key(&self) -> String {
        "•".repeat(self.api_key.chars().count())
    }

    pub(crate) fn cycle_protocol(&mut self, forward: bool) {
        const PROTOCOLS: [Provider; 3] = [
            Provider::OpenAiChat,
            Provider::OpenAiResponses,
            Provider::Anthropic,
        ];
        let idx = PROTOCOLS
            .iter()
            .position(|&p| p == self.provider)
            .unwrap_or(0);
        let next_idx = if forward {
            (idx + 1) % PROTOCOLS.len()
        } else {
            (idx + PROTOCOLS.len() - 1) % PROTOCOLS.len()
        };
        let next = PROTOCOLS[next_idx];
        self.provider = next;
    }

    pub(crate) fn accepts_text_paste(&self) -> bool {
        if self.saving {
            return false;
        }
        match self.step {
            ProviderWizardStep::ConfiguredProviders | ProviderWizardStep::SelectPreset => false,
            ProviderWizardStep::Configure => !matches!(
                self.current_field(),
                None | Some(ProviderFieldKind::Protocol)
            ),
            ProviderWizardStep::SelectModels => true,
            ProviderWizardStep::ConfigureModels => {
                matches!(self.focused_model_slot_target(), Some((_, 0 | 1)))
            }
        }
    }

    pub(crate) fn paste_single_line(&mut self, text: &str) {
        if self.saving {
            return;
        }
        let sanitized: String = text.chars().filter(|c| !c.is_control()).collect();
        if sanitized.is_empty() {
            return;
        }
        match self.step {
            ProviderWizardStep::ConfiguredProviders | ProviderWizardStep::SelectPreset => {}
            ProviderWizardStep::Configure => {
                let Some(field) = self.current_field() else {
                    return;
                };
                match field {
                    ProviderFieldKind::Protocol => return,
                    ProviderFieldKind::Endpoint => self.endpoint.push_str(&sanitized),
                    ProviderFieldKind::ProfileName => self.profile_name.push_str(&sanitized),
                    ProviderFieldKind::ApiKey => {
                        self.api_key.push_str(&sanitized);
                        self.ollama_default_hint = false;
                    }
                }
                self.error.clear();
            }
            ProviderWizardStep::SelectModels => {
                self.model_query.push_str(&sanitized);
                self.model_cursor = 0;
                self.error.clear();
            }
            ProviderWizardStep::ConfigureModels => {
                if let Some((model_id, slot)) = self.focused_model_slot_target() {
                    let draft = self.model_limit_drafts.entry(model_id).or_default();
                    match slot {
                        0 => {
                            draft.max_output_tokens.push_str(&sanitized);
                            draft.user_edited_max_tokens = true;
                            draft.auto_prefilled_anthropic_max = false;
                        }
                        1 => {
                            draft.context_window.push_str(&sanitized);
                            draft.user_edited_context_window = true;
                        }
                        _ => return,
                    }
                    self.error.clear();
                    self.notice.clear();
                }
            }
        }
    }

    pub(crate) fn focused_model_slot_target(&self) -> Option<(String, usize)> {
        if self.pending_models.is_empty() {
            return None;
        }
        let total = self.pending_models.len() * MODEL_CONFIG_SLOT_COUNT;
        let idx = self.model_config_cursor.min(total - 1);
        let model_id = self
            .pending_models
            .get(idx / MODEL_CONFIG_SLOT_COUNT)?
            .clone();
        Some((model_id, idx % MODEL_CONFIG_SLOT_COUNT))
    }

    pub(crate) fn visible_model_candidates(&self) -> Vec<ModelCandidateRow> {
        let configured_cw = |model_id: &str| {
            self.model_limit_drafts
                .get(model_id)
                .and_then(|d| d.context_window.trim().parse::<u64>().ok())
                .filter(|&w| w > 0)
        };
        let mut base: Vec<ModelCandidateRow> =
            Vec::with_capacity(self.fetched_models.len() + self.selected_models.len() + 1);
        let mut seen = HashSet::new();
        for model in &self.fetched_models {
            if seen.insert(model.id.clone()) {
                base.push(ModelCandidateRow {
                    id: model.id.clone(),
                    display_name: model.display_name.clone(),
                    owned_by: model.owned_by.clone(),
                    context_window: model.context_window.or_else(|| configured_cw(&model.id)),
                    is_custom_entry: false,
                });
            }
        }
        for selected in &self.selected_models {
            if seen.insert(selected.clone()) {
                base.push(ModelCandidateRow {
                    id: selected.clone(),
                    display_name: None,
                    owned_by: None,
                    context_window: configured_cw(selected),
                    is_custom_entry: false,
                });
            }
        }
        if self.fetched_models.is_empty()
            && let Some(suggested) = &self.suggested_model
            && seen.insert(suggested.clone())
        {
            base.push(ModelCandidateRow {
                id: suggested.clone(),
                display_name: None,
                owned_by: None,
                context_window: configured_cw(suggested),
                is_custom_entry: false,
            });
        }

        let trimmed = self.model_query.trim();
        let query_lower = trimmed.to_lowercase();
        let mut filtered: Vec<ModelCandidateRow> = base
            .into_iter()
            .filter(|row| {
                query_lower.is_empty()
                    || row.id.to_lowercase().contains(&query_lower)
                    || row
                        .display_name
                        .as_deref()
                        .is_some_and(|name| name.to_lowercase().contains(&query_lower))
            })
            .collect();

        if !trimmed.is_empty()
            && !trimmed.chars().any(char::is_whitespace)
            && !trimmed.chars().any(char::is_control)
            && !filtered.iter().any(|row| row.id == trimmed)
        {
            filtered.push(ModelCandidateRow {
                id: trimmed.to_owned(),
                display_name: None,
                owned_by: None,
                context_window: None,
                is_custom_entry: true,
            });
        }
        filtered
    }
}

/// Overwrite heap capacity with NUL bytes before dropping/clearing a secret buffer.
mod keys;
mod save;
mod validation;

pub(crate) use validation::{ProviderSavedState, SecretBox, clear_secret, load_credential_cache};
