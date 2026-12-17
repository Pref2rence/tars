mod actions;

use super::{
    App,
    provider::{CredentialStoreCache, clear_secret},
};
use std::path::PathBuf;
use tars_config::Config;
use tars_kernel::definition::{
    CredentialRef, MAX_WEB_SEARCH_RESULTS, MAX_WEB_SEARCH_TIMEOUT_SECS, WebSearchConfig,
    WebSearchProviderKind, is_deepseek_official_endpoint, valid_credential_name,
    valid_environment_name, valid_http_endpoint,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebSearchStep {
    Overview,
    SelectBackend,
    Configure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionSearchSetting {
    Default,
    On,
    Off,
}

impl SessionSearchSetting {
    pub(crate) fn from_option(value: Option<bool>) -> Self {
        match value {
            None => Self::Default,
            Some(true) => Self::On,
            Some(false) => Self::Off,
        }
    }

    pub(crate) const fn as_option(self) -> Option<bool> {
        match self {
            Self::Default => None,
            Self::On => Some(true),
            Self::Off => Some(false),
        }
    }

    pub(crate) const fn short_label(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Default => "auto",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Default => "auto (default)",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    pub(crate) const fn cycle(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::On, true) | (Self::Default, false) => Self::Off,
            (Self::Off, true) | (Self::On, false) => Self::Default,
            (Self::Default, true) | (Self::Off, false) => Self::On,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebSearchCredentialMode {
    Auto,
    Store,
    Environment,
}

impl WebSearchCredentialMode {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto (DeepSeek profile)",
            Self::Store => "credentials.toml (API key)",
            Self::Environment => "api_key_env",
        }
    }

    pub(crate) const fn cycle(self, forward: bool, allow_auto: bool) -> Self {
        if !allow_auto {
            return match self {
                Self::Store => Self::Environment,
                Self::Environment | Self::Auto => Self::Store,
            };
        }
        match (self, forward) {
            (Self::Store, true) | (Self::Auto, false) => Self::Environment,
            (Self::Environment, true) | (Self::Store, false) => Self::Auto,
            (Self::Auto, true) | (Self::Environment, false) => Self::Store,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebSearchField {
    BackendEnabled,
    Endpoint,
    CredentialMode,
    CredentialTarget,
    ApiKey,
    MaxResults,
    TimeoutSecs,
}

pub(crate) struct WebSearchSavedState {
    pub(crate) config_path: PathBuf,
    pub(crate) credentials_path: PathBuf,
    pub(crate) config: Config,
    pub(crate) credential_cache: CredentialStoreCache,
}

struct ValidatedWebSearchSave {
    config_path: PathBuf,
    credentials_path: PathBuf,
    config: WebSearchConfig,
    inline_secret: Option<(String, String)>,
}

pub(crate) struct WebSearchPanelState {
    pub(crate) step: WebSearchStep,
    pub(crate) overview_cursor: usize,
    pub(crate) selected_preset: usize,
    pub(crate) editing_existing: bool,
    pub(crate) is_custom: bool,
    pub(crate) session_setting: SessionSearchSetting,
    pub(crate) backend_enabled: SessionSearchSetting,
    pub(crate) endpoint: String,
    pub(crate) cred_mode: WebSearchCredentialMode,
    pub(crate) credential_name: String,
    pub(crate) env_var: String,
    pub(crate) api_key: String,
    pub(crate) max_results: String,
    pub(crate) timeout_secs: String,
    pub(crate) existing_summary_max_chars: Option<usize>,
    pub(crate) active_field: usize,
    pub(crate) saving: bool,
    pub(crate) error: String,
}

impl Drop for WebSearchPanelState {
    fn drop(&mut self) {
        self.clear_secret();
    }
}

pub(crate) fn has_custom_backend_configured(config: &Config) -> bool {
    config
        .web_search()
        .and_then(|ws| ws.endpoint.as_deref())
        .is_some_and(|ep| !is_deepseek_official_endpoint(Some(ep)))
}

pub(crate) fn has_official_deepseek_profile(config: &Config) -> bool {
    let profiles = config.model_profiles();
    profiles
        .values()
        .any(|p| is_deepseek_official_endpoint(p.endpoint.as_deref()))
}

impl WebSearchPanelState {
    pub(crate) fn from_app(app: &App) -> Self {
        let session_opt = app
            .active_effective_definition()
            .map(|def| def.web_search)
            .unwrap_or(app.options.web_search_enabled);
        let session_setting = SessionSearchSetting::from_option(session_opt);
        let mut state = Self {
            step: WebSearchStep::Overview,
            overview_cursor: 0,
            selected_preset: usize::from(has_custom_backend_configured(&app.options.config)),
            editing_existing: false,
            is_custom: false,
            session_setting,
            backend_enabled: SessionSearchSetting::Default,
            endpoint: String::new(),
            cred_mode: WebSearchCredentialMode::Auto,
            credential_name: "deepseek".to_owned(),
            env_var: "DEEPSEEK_API_KEY".to_owned(),
            api_key: String::new(),
            max_results: String::new(),
            timeout_secs: String::new(),
            existing_summary_max_chars: None,
            active_field: 0,
            saving: false,
            error: String::new(),
        };
        state.seed_from_config(app.options.config.web_search());
        state
    }

    fn seed_from_config(&mut self, cfg: Option<&WebSearchConfig>) {
        let existing = cfg.cloned().unwrap_or_default();
        let (cred_mode, credential_name, env_var) = match existing.credential {
            Some(CredentialRef::Store(name)) => (
                WebSearchCredentialMode::Store,
                name,
                "DEEPSEEK_API_KEY".to_owned(),
            ),
            Some(CredentialRef::Environment(var)) => (
                WebSearchCredentialMode::Environment,
                "deepseek".to_owned(),
                var,
            ),
            None => (
                WebSearchCredentialMode::Auto,
                "deepseek".to_owned(),
                "DEEPSEEK_API_KEY".to_owned(),
            ),
        };
        self.backend_enabled = SessionSearchSetting::from_option(existing.enabled);
        self.endpoint = existing.endpoint.unwrap_or_default();
        self.cred_mode = cred_mode;
        self.credential_name = credential_name;
        self.env_var = env_var;
        self.max_results = existing
            .max_results
            .map(|v| v.to_string())
            .unwrap_or_default();
        self.timeout_secs = existing
            .timeout_secs
            .map(|v| v.to_string())
            .unwrap_or_default();
        self.existing_summary_max_chars = existing.summary_max_chars;
    }

    pub(crate) fn clear_secret(&mut self) {
        clear_secret(&mut self.api_key);
    }

    pub(crate) fn masked_api_key(&self) -> String {
        "•".repeat(self.api_key.chars().count())
    }

    pub(crate) fn backend_preset_count(&self, config: &Config) -> usize {
        if has_custom_backend_configured(config) {
            3
        } else {
            2
        }
    }

    fn enter_select_backend(&mut self, config: &Config) {
        self.clear_secret();
        self.editing_existing = false;
        self.error.clear();
        self.saving = false;
        self.selected_preset = usize::from(has_custom_backend_configured(config));
        self.step = WebSearchStep::SelectBackend;
    }

    fn enter_configure_from_selection(&mut self, config: &Config) {
        self.clear_secret();
        self.error.clear();
        self.saving = false;
        let has_existing_custom = has_custom_backend_configured(config);

        if self.selected_preset == 0 {
            // DeepSeek Search (official)
            self.is_custom = false;
            self.editing_existing = config.web_search().is_some() && !has_existing_custom;
            if let Some(existing) = config.web_search() {
                self.seed_from_config(Some(existing));
            }
            self.backend_enabled = SessionSearchSetting::On;
            if self.endpoint.is_empty()
                || !is_deepseek_official_endpoint(Some(self.endpoint.as_str()))
            {
                self.endpoint.clear();
            }
            if config
                .web_search()
                .and_then(|c| c.credential.as_ref())
                .is_none()
            {
                if has_official_deepseek_profile(config) {
                    self.cred_mode = WebSearchCredentialMode::Auto;
                } else {
                    self.cred_mode = WebSearchCredentialMode::Store;
                    self.credential_name = "deepseek".to_owned();
                }
            }
            // Focus API Key field immediately when using credentials.toml so user can type key right away.
            self.active_field = self
                .fields()
                .iter()
                .position(|f| *f == WebSearchField::ApiKey)
                .unwrap_or(0);
        } else if has_existing_custom && self.selected_preset == 1 {
            // Existing custom backend
            self.is_custom = true;
            self.editing_existing = true;
            self.seed_from_config(config.web_search());
            self.backend_enabled = SessionSearchSetting::On;
            if self.cred_mode == WebSearchCredentialMode::Auto {
                self.cred_mode = WebSearchCredentialMode::Store;
                self.credential_name = "web_search".to_owned();
            }
            self.active_field = self
                .fields()
                .iter()
                .position(|f| *f == WebSearchField::ApiKey)
                .unwrap_or(1);
        } else {
            // + Add custom search provider
            self.is_custom = true;
            self.editing_existing = false;
            self.endpoint.clear();
            self.backend_enabled = SessionSearchSetting::On;
            self.cred_mode = WebSearchCredentialMode::Store;
            self.credential_name = "web_search".to_owned();
            self.env_var = "WEB_SEARCH_API_KEY".to_owned();
            self.max_results.clear();
            self.timeout_secs.clear();
            self.active_field = self
                .fields()
                .iter()
                .position(|f| *f == WebSearchField::Endpoint)
                .unwrap_or(0);
        }
        self.step = WebSearchStep::Configure;
    }

    fn back_to_overview(&mut self) {
        self.clear_secret();
        self.error.clear();
        self.saving = false;
        self.editing_existing = false;
        self.step = WebSearchStep::Overview;
    }

    fn back_to_select_backend(&mut self) {
        self.clear_secret();
        self.error.clear();
        self.saving = false;
        self.step = WebSearchStep::SelectBackend;
    }

    pub(crate) fn fields(&self) -> Vec<WebSearchField> {
        let mut fields = vec![
            WebSearchField::BackendEnabled,
            WebSearchField::Endpoint,
            WebSearchField::CredentialMode,
        ];
        match self.cred_mode {
            WebSearchCredentialMode::Auto => {}
            WebSearchCredentialMode::Store => {
                fields.push(WebSearchField::CredentialTarget);
                fields.push(WebSearchField::ApiKey);
            }
            WebSearchCredentialMode::Environment => {
                fields.push(WebSearchField::CredentialTarget);
            }
        }
        fields.push(WebSearchField::MaxResults);
        fields.push(WebSearchField::TimeoutSecs);
        fields
    }

    fn current_field(&self) -> WebSearchField {
        let fields = self.fields();
        let idx = self.active_field.min(fields.len().saturating_sub(1));
        fields[idx]
    }

    pub(crate) fn accepts_text_paste(&self) -> bool {
        if self.saving || self.step != WebSearchStep::Configure {
            return false;
        }
        match self.current_field() {
            WebSearchField::BackendEnabled | WebSearchField::CredentialMode => false,
            WebSearchField::CredentialTarget => self.cred_mode != WebSearchCredentialMode::Auto,
            WebSearchField::Endpoint
            | WebSearchField::ApiKey
            | WebSearchField::MaxResults
            | WebSearchField::TimeoutSecs => true,
        }
    }

    pub(crate) fn paste_single_line(&mut self, text: &str) {
        if self.saving || self.step != WebSearchStep::Configure {
            return;
        }
        let cleaned: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if cleaned.is_empty() {
            return;
        }
        match self.current_field() {
            WebSearchField::Endpoint => self.endpoint.push_str(&cleaned),
            WebSearchField::CredentialTarget => match self.cred_mode {
                WebSearchCredentialMode::Store => self.credential_name.push_str(&cleaned),
                WebSearchCredentialMode::Environment => self.env_var.push_str(&cleaned),
                WebSearchCredentialMode::Auto => return,
            },
            WebSearchField::ApiKey => self.api_key.push_str(&cleaned),
            WebSearchField::MaxResults => {
                self.max_results
                    .extend(cleaned.chars().filter(char::is_ascii_digit));
            }
            WebSearchField::TimeoutSecs => {
                self.timeout_secs
                    .extend(cleaned.chars().filter(char::is_ascii_digit));
            }
            WebSearchField::BackendEnabled | WebSearchField::CredentialMode => return,
        }
        self.error.clear();
    }

    fn cycle_field(&mut self, forward: bool) -> bool {
        match self.current_field() {
            WebSearchField::BackendEnabled => {
                self.backend_enabled = self.backend_enabled.cycle(forward);
                self.error.clear();
                true
            }
            WebSearchField::CredentialMode => {
                let previous = self.cred_mode;
                self.cred_mode = self.cred_mode.cycle(forward, !self.is_custom);
                if previous == WebSearchCredentialMode::Store
                    && self.cred_mode != WebSearchCredentialMode::Store
                {
                    self.clear_secret();
                }
                let max_idx = self.fields().len().saturating_sub(1);
                self.active_field = self.active_field.min(max_idx);
                self.error.clear();
                true
            }
            WebSearchField::Endpoint
            | WebSearchField::CredentialTarget
            | WebSearchField::ApiKey
            | WebSearchField::MaxResults
            | WebSearchField::TimeoutSecs => false,
        }
    }

    fn active_text_mut(&mut self) -> Option<&mut String> {
        match self.current_field() {
            WebSearchField::Endpoint => Some(&mut self.endpoint),
            WebSearchField::CredentialTarget => match self.cred_mode {
                WebSearchCredentialMode::Store => Some(&mut self.credential_name),
                WebSearchCredentialMode::Environment => Some(&mut self.env_var),
                WebSearchCredentialMode::Auto => None,
            },
            WebSearchField::ApiKey => Some(&mut self.api_key),
            WebSearchField::MaxResults => Some(&mut self.max_results),
            WebSearchField::TimeoutSecs => Some(&mut self.timeout_secs),
            WebSearchField::BackendEnabled | WebSearchField::CredentialMode => None,
        }
    }

    fn build_validated(
        &mut self,
        credential_cache: &CredentialStoreCache,
        target_config_path: Option<PathBuf>,
    ) -> Result<ValidatedWebSearchSave, String> {
        let Some(config_path) = target_config_path else {
            return Err("Cannot resolve config.toml path; pass --config FILE".into());
        };
        let Some(credentials_path) = tars_config::credentials_path_for_config(Some(&config_path))
        else {
            return Err("Cannot resolve credentials.toml path".into());
        };

        let endpoint_trimmed = self.endpoint.trim();
        let endpoint = if endpoint_trimmed.is_empty() {
            if self.is_custom {
                return Err("Custom provider requires an https:// or http:// endpoint URL".into());
            }
            None
        } else {
            if !valid_http_endpoint(endpoint_trimmed) {
                return Err("Endpoint must be a valid http:// or https:// URL".into());
            }
            Some(endpoint_trimmed.to_owned())
        };

        let mut inline_secret_save: Option<(String, String)> = None;
        let credential = match self.cred_mode {
            WebSearchCredentialMode::Auto => None,
            WebSearchCredentialMode::Store => {
                let name = self.credential_name.trim().to_owned();
                if !valid_credential_name(&name) {
                    return Err(
                        "Credential name must be 1–64 ASCII letters/digits/'_'/'-' starting with letter/digit"
                            .into(),
                    );
                }
                let trimmed_key = self.api_key.trim().to_owned();
                if trimmed_key.chars().any(char::is_control) {
                    return Err("API key must not contain control characters".into());
                }
                if !trimmed_key.is_empty() {
                    inline_secret_save = Some((name.clone(), trimmed_key));
                } else if matches!(credential_cache, CredentialStoreCache::Loaded(_))
                    && !credential_cache.contains(&name)
                {
                    return Err(format!(
                        "Stored credential '{name}' does not exist yet; enter an API key below"
                    ));
                }
                Some(CredentialRef::Store(name))
            }
            WebSearchCredentialMode::Environment => {
                let var = self.env_var.trim().to_owned();
                if !valid_environment_name(&var) {
                    return Err(
                        "Environment variable name must match [A-Za-z_][A-Za-z0-9_]*".into(),
                    );
                }
                Some(CredentialRef::Environment(var))
            }
        };

        let max_results_trimmed = self.max_results.trim();
        let max_results = if max_results_trimmed.is_empty() {
            None
        } else {
            let parsed = max_results_trimmed
                .parse::<usize>()
                .map_err(|_| format!("Max results must be 1..={MAX_WEB_SEARCH_RESULTS}"))?;
            if parsed == 0 || parsed > MAX_WEB_SEARCH_RESULTS {
                return Err(format!("Max results must be 1..={MAX_WEB_SEARCH_RESULTS}"));
            }
            Some(parsed)
        };

        let timeout_trimmed = self.timeout_secs.trim();
        let timeout_secs = if timeout_trimmed.is_empty() {
            None
        } else {
            let parsed = timeout_trimmed.parse::<u64>().map_err(|_| {
                format!("Timeout must be 1..={MAX_WEB_SEARCH_TIMEOUT_SECS} seconds")
            })?;
            if parsed == 0 || parsed > MAX_WEB_SEARCH_TIMEOUT_SECS {
                return Err(format!(
                    "Timeout must be 1..={MAX_WEB_SEARCH_TIMEOUT_SECS} seconds"
                ));
            }
            Some(parsed)
        };

        let cfg = WebSearchConfig {
            enabled: self.backend_enabled.as_option(),
            provider: WebSearchProviderKind::Deepseek,
            endpoint,
            credential,
            max_results,
            timeout_secs,
            summary_max_chars: self.existing_summary_max_chars,
        };
        cfg.validate().map_err(|err| err.to_string())?;
        Ok(ValidatedWebSearchSave {
            config_path,
            credentials_path,
            config: cfg,
            inline_secret: inline_secret_save,
        })
    }
}
