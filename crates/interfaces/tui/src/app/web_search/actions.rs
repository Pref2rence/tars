use super::super::{
    App, Entry,
    commands::Panel,
    jobs::{JobKind, Message, blocking},
    provider::{CredentialStoreCache, SecretBox, load_credential_cache},
};
use super::{
    SessionSearchSetting, ValidatedWebSearchSave, WebSearchField, WebSearchPanelState,
    WebSearchSavedState, WebSearchStep,
};
use crate::input;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::sync::Arc;
use tars_config::{CredentialsStore, default_config_path, upsert_web_search_in_config};
use tars_kernel::definition::{
    CredentialRef, DEEPSEEK_SEARCH_API_ENDPOINT, SessionDefinition, WebSearchConfig,
    is_deepseek_official_endpoint,
};

impl App {
    pub(crate) fn active_effective_definition(&self) -> Option<SessionDefinition> {
        let entry = self.entries.get(self.selected)?;
        entry
            .session
            .as_ref()
            .map(|session| {
                session
                    .effective_definition()
                    .unwrap_or_else(|| session.definition())
            })
            .or_else(|| entry.prepared.as_ref().map(|p| p.definition().clone()))
    }

    pub(crate) fn web_search_status_for_entry(&self, entry: &Entry) -> String {
        let def = entry
            .session
            .as_ref()
            .map(|s| s.effective_definition().unwrap_or_else(|| s.definition()))
            .or_else(|| entry.prepared.as_ref().map(|p| p.definition().clone()));
        let Some(def) = def else {
            return match self.options.web_search_enabled {
                Some(false) => "off (CLI override)".into(),
                _ => self.describe_client_search_backend(None),
            };
        };
        self.describe_web_search_for_definition(&def)
    }

    pub(crate) fn describe_web_search_for_definition(&self, def: &SessionDefinition) -> String {
        if def.web_search == Some(false) {
            return "off (session disabled)".into();
        }
        if def.has_native_web_search() {
            return format!(
                "native server search ({} extra_tools)",
                def.provider.as_str()
            );
        }
        self.describe_client_search_backend(Some(def))
    }

    pub(crate) fn current_backend_display_name(&self) -> String {
        let Some(ws) = self.options.config.web_search() else {
            return "DeepSeek Search".to_owned();
        };
        match ws.endpoint.as_deref() {
            Some(ep) if !is_deepseek_official_endpoint(Some(ep)) => {
                format!("Custom ({})", crate::transcript::display_single_line(ep))
            }
            _ => "DeepSeek Search".to_owned(),
        }
    }

    pub(crate) fn describe_client_search_backend(&self, def: Option<&SessionDefinition>) -> String {
        let ws = self.options.config.web_search();
        if ws.is_some_and(|cfg| cfg.enabled == Some(false)) {
            return "off ([web_search].enabled = false)".into();
        }
        let endpoint = ws
            .map(WebSearchConfig::effective_deepseek_endpoint)
            .unwrap_or_else(|| DEEPSEEK_SEARCH_API_ENDPOINT.to_owned());
        let short_ep = crate::transcript::display_single_line(&endpoint);

        if let Some(cred) = ws.and_then(|cfg| cfg.credential.as_ref()) {
            return self.format_credential_status(cred, &short_ep);
        }

        if let Some(def) = def
            && is_deepseek_official_endpoint(def.endpoint.as_deref())
        {
            return self.format_credential_status(&def.credential, &short_ep);
        }

        let profiles = self.options.config.model_profiles();
        if let Some(ds) = profiles
            .get("deepseek")
            .filter(|p| is_deepseek_official_endpoint(p.endpoint.as_deref()))
        {
            return self.format_credential_status(&ds.credential, &short_ep);
        }
        for profile in profiles.values() {
            if is_deepseek_official_endpoint(profile.endpoint.as_deref()) {
                return self.format_credential_status(&profile.credential, &short_ep);
            }
        }
        format!("{short_ep} · API key not configured")
    }

    fn format_credential_status(&self, cred: &CredentialRef, endpoint: &str) -> String {
        match cred {
            CredentialRef::Store(name) => {
                let display_name = crate::transcript::display_single_line(name);
                match &self.credential_store_cache {
                    CredentialStoreCache::Loaded(_)
                        if !self.credential_store_cache.contains(name) =>
                    {
                        format!("{endpoint} · missing credential '{display_name}'")
                    }
                    CredentialStoreCache::Error => {
                        format!("{endpoint} · cred:{display_name} (store error)")
                    }
                    CredentialStoreCache::Unavailable => "credentials store unavailable".to_owned(),
                    CredentialStoreCache::Loaded(_) | CredentialStoreCache::Unknown => {
                        format!("{endpoint} · cred:{display_name}")
                    }
                }
            }
            CredentialRef::Environment(var) => {
                let display_var = crate::transcript::display_single_line(var);
                if std::env::var_os(var).is_some_and(|v| !v.is_empty()) {
                    format!("{endpoint} · env:{display_var}")
                } else {
                    format!("{endpoint} · env var {display_var} unset")
                }
            }
        }
    }

    pub(in super::super) fn web_search_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            self.panel = Some(Panel::WebSearch(Box::new(WebSearchPanelState::from_app(
                self,
            ))));
            self.refresh_cached_credential_names();
            return;
        }
        if trimmed.eq_ignore_ascii_case("on") {
            let _ = self.apply_session_web_search(SessionSearchSetting::On);
        } else if trimmed.eq_ignore_ascii_case("off") {
            let _ = self.apply_session_web_search(SessionSearchSetting::Off);
        } else if trimmed.eq_ignore_ascii_case("default") || trimmed.eq_ignore_ascii_case("auto") {
            let _ = self.apply_session_web_search(SessionSearchSetting::Default);
        } else {
            self.set_active_notice("Usage: /web_search [on | off | default]");
        }
        self.dirty = true;
    }

    fn apply_session_web_search(&mut self, setting: SessionSearchSetting) -> Result<(), String> {
        let has_open_session = self
            .entries
            .get(self.selected)
            .and_then(|e| e.session.as_ref())
            .is_some();
        if !has_open_session {
            self.options.web_search_enabled = setting.as_option();
            self.set_active_notice(format!(
                "Default web search override for new sessions: {}",
                setting.label()
            ));
            return Ok(());
        }
        let session = self
            .entries
            .get(self.selected)
            .and_then(|e| e.session.clone())
            .expect("checked open session");
        match session.set_web_search(setting.as_option()) {
            Ok(_) => {
                let eff = session
                    .effective_definition()
                    .unwrap_or_else(|| session.definition());
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    entry.updated_at_ms = session.updated_at_ms();
                }
                let summary = self.describe_web_search_for_definition(&eff);
                self.set_active_notice(format!("Web search: {summary}"));
                Ok(())
            }
            Err(err) => {
                let msg = format!("Could not update session web search: {err}");
                self.set_active_notice(msg.clone());
                Err(msg)
            }
        }
    }

    pub(in super::super) fn web_search_panel_key(&mut self, key: KeyEvent) {
        let Some(Panel::WebSearch(mut state)) = self.panel.take() else {
            return;
        };
        if key.kind != KeyEventKind::Press {
            self.panel = Some(Panel::WebSearch(state));
            return;
        }
        if key.code == KeyCode::Esc {
            match state.step {
                WebSearchStep::Overview => {
                    state.clear_secret();
                    return;
                }
                WebSearchStep::SelectBackend => {
                    state.back_to_overview();
                    self.panel = Some(Panel::WebSearch(state));
                    return;
                }
                WebSearchStep::Configure => {
                    if state.saving {
                        self.panel = Some(Panel::WebSearch(state));
                        return;
                    }
                    state.back_to_select_backend();
                    self.panel = Some(Panel::WebSearch(state));
                    return;
                }
            }
        }
        if state.saving {
            self.panel = Some(Panel::WebSearch(state));
            return;
        }

        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);

        match state.step {
            WebSearchStep::Overview => {
                state.overview_cursor = state.overview_cursor.min(1);
                match key.code {
                    KeyCode::Up | KeyCode::Char('k' | 'K') if no_ctrl_alt => {
                        state.overview_cursor = 0;
                    }
                    KeyCode::Down | KeyCode::Char('j' | 'J') if no_ctrl_alt => {
                        state.overview_cursor = 1;
                    }
                    KeyCode::Left if no_ctrl_alt && state.overview_cursor == 0 => {
                        state.session_setting = state.session_setting.cycle(false);
                        state.error.clear();
                    }
                    KeyCode::Right | KeyCode::Char(' ')
                        if no_ctrl_alt && state.overview_cursor == 0 =>
                    {
                        state.session_setting = state.session_setting.cycle(true);
                        state.error.clear();
                    }
                    KeyCode::Enter if no_ctrl_alt => match state.overview_cursor {
                        0 => {
                            let chosen = state.session_setting;
                            state.clear_secret();
                            let _ = self.apply_session_web_search(chosen);
                            return;
                        }
                        _ => {
                            if self.options.no_config {
                                state.error =
                                    "Backend edits disabled under --no-config; omit --no-config or pass --config FILE".into();
                            } else {
                                state.enter_select_backend(&self.options.config);
                            }
                        }
                    },
                    _ => {}
                }
                self.panel = Some(Panel::WebSearch(state));
            }
            WebSearchStep::SelectBackend => {
                let count = state.backend_preset_count(&self.options.config);
                state.selected_preset = state.selected_preset.min(count.saturating_sub(1));
                match key.code {
                    KeyCode::Up | KeyCode::Char('k' | 'K') if no_ctrl_alt => {
                        state.selected_preset = state.selected_preset.saturating_sub(1);
                    }
                    KeyCode::Down | KeyCode::Char('j' | 'J') if no_ctrl_alt => {
                        state.selected_preset = (state.selected_preset + 1).min(count - 1);
                    }
                    KeyCode::Enter if no_ctrl_alt => {
                        state.enter_configure_from_selection(&self.options.config);
                    }
                    _ => {}
                }
                self.panel = Some(Panel::WebSearch(state));
            }
            WebSearchStep::Configure => {
                if input::control(key, 's') || (key.code == KeyCode::Enter && no_ctrl_alt) {
                    self.save_web_search_panel(state);
                    return;
                }
                let field_count = state.fields().len();
                match key.code {
                    KeyCode::Up if no_ctrl_alt => {
                        state.active_field = state.active_field.saturating_sub(1);
                    }
                    KeyCode::Down if no_ctrl_alt => {
                        state.active_field =
                            (state.active_field + 1).min(field_count.saturating_sub(1));
                    }
                    KeyCode::Tab if no_ctrl_alt && field_count > 0 => {
                        state.active_field = (state.active_field + 1) % field_count;
                    }
                    KeyCode::BackTab if field_count > 0 => {
                        state.active_field = (state.active_field + field_count - 1) % field_count;
                    }
                    KeyCode::Left if no_ctrl_alt => {
                        state.cycle_field(false);
                    }
                    KeyCode::Right if no_ctrl_alt => {
                        state.cycle_field(true);
                    }
                    KeyCode::Char(' ') if no_ctrl_alt && state.cycle_field(true) => {}
                    KeyCode::Backspace if no_ctrl_alt => {
                        if let Some(text) = state.active_text_mut() {
                            text.pop();
                            state.error.clear();
                        }
                    }
                    KeyCode::Char(ch) if no_ctrl_alt && !ch.is_control() => {
                        let is_numeric = matches!(
                            state.current_field(),
                            WebSearchField::MaxResults | WebSearchField::TimeoutSecs
                        );
                        if is_numeric && !ch.is_ascii_digit() {
                            state.error = "Enter digits only".into();
                        } else if let Some(text) = state.active_text_mut() {
                            text.push(ch);
                            state.error.clear();
                        }
                    }
                    _ => {}
                }
                self.panel = Some(Panel::WebSearch(state));
            }
        }
    }

    fn save_web_search_panel(&mut self, mut state: Box<WebSearchPanelState>) {
        if self.options.no_config {
            state.clear_secret();
            state.error =
                "Disabled under --no-config; omit --no-config or pass --config FILE".into();
            self.panel = Some(Panel::WebSearch(state));
            return;
        }
        let target_config_path = self
            .options
            .config_path
            .clone()
            .or_else(default_config_path);
        let ValidatedWebSearchSave {
            config_path,
            credentials_path,
            config: web_search_cfg,
            inline_secret,
        } = match state.build_validated(&self.credential_store_cache, target_config_path) {
            Ok(validated) => validated,
            Err(err) => {
                state.error = err;
                self.panel = Some(Panel::WebSearch(state));
                return;
            }
        };
        if tokio::runtime::Handle::try_current().is_err() || !self.capacity() {
            state.error = "Cannot save right now (worker capacity full)".into();
            self.panel = Some(Panel::WebSearch(state));
            return;
        }

        state.saving = true;
        state.error.clear();
        let secret_box = inline_secret.map(|(name, raw)| (name, SecretBox(raw)));
        state.clear_secret();
        self.panel = Some(Panel::WebSearch(state));

        self.spawn_job(None, JobKind::SaveWebSearch, async move {
            let result = blocking(move || -> Result<WebSearchSavedState, String> {
                if let Some((cred_name, secret)) = secret_box {
                    CredentialsStore::set(&credentials_path, &cred_name, &secret.0)
                        .map_err(|e| format!("Could not save credentials.toml: {e}"))?;
                }
                let config = upsert_web_search_in_config(&config_path, &web_search_cfg)
                    .map_err(|e| format!("Could not update config.toml: {e}"))?;
                let credential_cache = load_credential_cache(&credentials_path);
                Ok(WebSearchSavedState {
                    config_path,
                    credentials_path,
                    config,
                    credential_cache,
                })
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            Message::WebSearchSaved(result)
        });
    }

    pub(in super::super) fn web_search_saved(
        &mut self,
        result: Result<WebSearchSavedState, String>,
    ) {
        match result {
            Ok(saved) => {
                self.options.config = Arc::new(saved.config);
                self.options.config_path = Some(saved.config_path);
                self.options.credentials_path = Some(saved.credentials_path.clone());
                self.credentials_path = Some(saved.credentials_path);
                self.credential_store_cache = saved.credential_cache;

                self.host.update_runtime_config(
                    self.credentials_path.clone(),
                    self.user_rules_path.clone(),
                    self.options.config.model_profiles(),
                );
                let _ = self
                    .host
                    .update_web_search_config(self.options.config.web_search().cloned());

                if matches!(self.panel, Some(Panel::WebSearch(_))) {
                    self.panel = None;
                }

                if let Some(entry) = self.entries.get(self.selected) {
                    let summary = self.web_search_status_for_entry(entry);
                    self.set_active_notice(format!("Saved [web_search] · {summary}"));
                } else {
                    let summary = self.describe_client_search_backend(None);
                    self.set_active_notice(format!("Saved [web_search] · {summary}"));
                }
                self.refresh_viewport_height();
                self.dirty = true;
            }
            Err(err) => {
                if let Some(Panel::WebSearch(state)) = self.panel.as_mut() {
                    state.saving = false;
                    state.error = err;
                } else {
                    self.notice = err;
                }
                self.dirty = true;
            }
        }
    }
}
