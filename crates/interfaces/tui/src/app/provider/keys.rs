use super::super::{
    App,
    commands::Panel,
    jobs::{JobKind, Message, blocking},
};
use super::validation::load_credential_cache;
use super::{
    CredentialStoreCache, MODEL_CONFIG_SLOT_COUNT, ProviderFieldKind, ProviderWizardState,
    ProviderWizardStep,
};
use crate::input;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tars_config::PROVIDER_PRESETS;

impl App {
    pub(crate) fn refresh_cached_credential_names(&mut self) {
        let Some(path) = self.credentials_path.clone() else {
            self.credential_store_cache = CredentialStoreCache::Unavailable;
            return;
        };
        if tokio::runtime::Handle::try_current().is_err() || !self.capacity() {
            return;
        }
        self.spawn_job(None, JobKind::LoadCredentialNames, async move {
            let cache = blocking(move || load_credential_cache(&path))
                .await
                .unwrap_or(CredentialStoreCache::Error);
            Message::CredentialNamesLoaded(cache)
        });
    }

    pub(crate) fn open_provider_wizard(&mut self) {
        if self.options.no_config {
            self.notice =
                "Disabled under --no-config; omit --no-config or pass --config FILE".into();
            return;
        }
        self.panel = Some(Panel::Provider(Box::new(ProviderWizardState::new())));
        self.refresh_cached_credential_names();
    }

    pub(in super::super) fn provider_key(&mut self, key: KeyEvent) {
        let Some(Panel::Provider(mut wizard)) = self.panel.take() else {
            return;
        };
        if key.kind != KeyEventKind::Press {
            self.panel = Some(Panel::Provider(wizard));
            return;
        }
        if key.code == KeyCode::Esc {
            match wizard.step {
                ProviderWizardStep::ConfiguredProviders => {
                    wizard.clear_secret();
                    return;
                }
                ProviderWizardStep::SelectPreset => {
                    wizard.back_to_configured();
                    self.panel = Some(Panel::Provider(wizard));
                    return;
                }
                ProviderWizardStep::Configure => {
                    if wizard.saving {
                        self.panel = Some(Panel::Provider(wizard));
                        return;
                    }
                    if wizard.editing_existing {
                        wizard.back_to_configured();
                    } else {
                        wizard.back_to_step_1();
                    }
                    self.panel = Some(Panel::Provider(wizard));
                    return;
                }
                ProviderWizardStep::SelectModels => {
                    if wizard.saving {
                        self.panel = Some(Panel::Provider(wizard));
                        return;
                    }
                    wizard.back_to_step_2();
                    self.panel = Some(Panel::Provider(wizard));
                    return;
                }
                ProviderWizardStep::ConfigureModels => {
                    if wizard.saving {
                        self.panel = Some(Panel::Provider(wizard));
                        return;
                    }
                    wizard.back_to_step_3();
                    self.panel = Some(Panel::Provider(wizard));
                    return;
                }
            }
        }
        if wizard.saving {
            self.panel = Some(Panel::Provider(wizard));
            return;
        }

        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);

        match wizard.step {
            ProviderWizardStep::ConfiguredProviders => {
                let profiles = self.options.config.model_profiles();
                let names: Vec<String> = profiles.keys().cloned().collect();
                let total = names.len() + 1;
                wizard.configured_cursor = wizard.configured_cursor.min(total - 1);
                match key.code {
                    KeyCode::Up => {
                        wizard.configured_cursor = wizard.configured_cursor.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        wizard.configured_cursor = (wizard.configured_cursor + 1).min(total - 1);
                    }
                    KeyCode::Char('k' | 'K') if no_ctrl_alt => {
                        wizard.configured_cursor = wizard.configured_cursor.saturating_sub(1);
                    }
                    KeyCode::Char('j' | 'J') if no_ctrl_alt => {
                        wizard.configured_cursor = (wizard.configured_cursor + 1).min(total - 1);
                    }
                    KeyCode::Enter if no_ctrl_alt => {
                        if let Some(name) = names.get(wizard.configured_cursor) {
                            wizard.enter_edit_existing(name, &self.options.config);
                        } else {
                            wizard.enter_select_preset();
                        }
                    }
                    _ => {}
                }
                self.panel = Some(Panel::Provider(wizard));
            }
            ProviderWizardStep::SelectPreset => {
                let total = PROVIDER_PRESETS.len() + 1;
                match key.code {
                    KeyCode::Up => {
                        wizard.selected_preset = wizard.selected_preset.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        wizard.selected_preset = (wizard.selected_preset + 1).min(total - 1);
                    }
                    KeyCode::Char('k' | 'K') if no_ctrl_alt => {
                        wizard.selected_preset = wizard.selected_preset.saturating_sub(1);
                    }
                    KeyCode::Char('j' | 'J') if no_ctrl_alt => {
                        wizard.selected_preset = (wizard.selected_preset + 1).min(total - 1);
                    }
                    KeyCode::Enter if no_ctrl_alt => {
                        wizard.enter_step_2(&self.options.config);
                    }
                    _ => {}
                }
                self.panel = Some(Panel::Provider(wizard));
            }
            ProviderWizardStep::Configure => {
                if input::control(key, 's') {
                    self.panel = Some(Panel::Provider(wizard));
                    self.quick_save_provider_step_2();
                    return;
                }
                if key.code == KeyCode::Enter && no_ctrl_alt {
                    self.panel = Some(Panel::Provider(wizard));
                    self.advance_provider_to_step_3();
                    return;
                }
                let fields = wizard.fields();
                let count = fields.len();
                wizard.active_field = wizard.active_field.min(count.saturating_sub(1));
                let active_kind = fields[wizard.active_field];

                match key.code {
                    KeyCode::Tab | KeyCode::Down => {
                        wizard.active_field = (wizard.active_field + 1) % count;
                    }
                    KeyCode::BackTab | KeyCode::Up => {
                        wizard.active_field = (wizard.active_field + count - 1) % count;
                    }
                    KeyCode::Left if active_kind == ProviderFieldKind::Protocol && no_ctrl_alt => {
                        wizard.cycle_protocol(false);
                    }
                    KeyCode::Right | KeyCode::Char(' ')
                        if active_kind == ProviderFieldKind::Protocol && no_ctrl_alt =>
                    {
                        wizard.cycle_protocol(true);
                    }
                    KeyCode::Backspace if active_kind != ProviderFieldKind::Protocol => {
                        match active_kind {
                            ProviderFieldKind::Protocol => {}
                            ProviderFieldKind::Endpoint => {
                                wizard.endpoint.pop();
                            }
                            ProviderFieldKind::ProfileName => {
                                wizard.profile_name.pop();
                            }
                            ProviderFieldKind::ApiKey => {
                                wizard.api_key.pop();
                                wizard.ollama_default_hint = false;
                            }
                        }
                    }
                    KeyCode::Char(c)
                        if active_kind != ProviderFieldKind::Protocol
                            && no_ctrl_alt
                            && !c.is_control() =>
                    {
                        match active_kind {
                            ProviderFieldKind::Protocol => {}
                            ProviderFieldKind::Endpoint => wizard.endpoint.push(c),
                            ProviderFieldKind::ProfileName => wizard.profile_name.push(c),
                            ProviderFieldKind::ApiKey => {
                                wizard.api_key.push(c);
                                wizard.ollama_default_hint = false;
                            }
                        }
                    }
                    _ => {}
                }
                self.panel = Some(Panel::Provider(wizard));
            }
            ProviderWizardStep::SelectModels => {
                if input::control(key, 'r') {
                    self.panel = Some(Panel::Provider(wizard));
                    self.retry_fetch_provider_models();
                    return;
                }
                if key.code == KeyCode::Enter && no_ctrl_alt {
                    self.panel = Some(Panel::Provider(wizard));
                    self.confirm_provider_step_3();
                    return;
                }
                let candidates = wizard.visible_model_candidates();
                let count = candidates.len();
                wizard.model_cursor = wizard.model_cursor.min(count.saturating_sub(1));
                match key.code {
                    KeyCode::Up => {
                        wizard.model_cursor = wizard.model_cursor.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        if count > 0 {
                            wizard.model_cursor = (wizard.model_cursor + 1).min(count - 1);
                        }
                    }
                    KeyCode::Char(' ') if no_ctrl_alt => {
                        if let Some(candidate) = candidates.get(wizard.model_cursor) {
                            wizard.user_modified_selection = true;
                            if wizard.selected_models.iter().any(|m| m == &candidate.id) {
                                wizard.selected_models.retain(|m| m != &candidate.id);
                            } else {
                                wizard.selected_models.push(candidate.id.clone());
                            }
                            wizard.error.clear();
                        }
                    }
                    KeyCode::Backspace => {
                        wizard.model_query.pop();
                        wizard.model_cursor = 0;
                        wizard.error.clear();
                    }
                    KeyCode::Char(c) if no_ctrl_alt && !c.is_control() && c != ' ' => {
                        wizard.model_query.push(c);
                        wizard.model_cursor = 0;
                        wizard.error.clear();
                    }
                    _ => {}
                }
                self.panel = Some(Panel::Provider(wizard));
            }
            ProviderWizardStep::ConfigureModels => {
                if input::control(key, 's') || (key.code == KeyCode::Enter && no_ctrl_alt) {
                    self.panel = Some(Panel::Provider(wizard));
                    self.confirm_provider_step_4();
                    return;
                }
                let model_count = wizard.pending_models.len();
                let total_fields = model_count * MODEL_CONFIG_SLOT_COUNT;
                if total_fields == 0 {
                    wizard.back_to_step_3();
                    self.panel = Some(Panel::Provider(wizard));
                    return;
                }
                wizard.model_config_cursor = wizard.model_config_cursor.min(total_fields - 1);
                wizard.effort_cursor = wizard.effort_cursor.min(4);

                if input::control(key, 'a') {
                    if let Some((source_id, _)) = wizard.focused_model_slot_target() {
                        let mut source = wizard
                            .model_limit_drafts
                            .get(&source_id)
                            .cloned()
                            .unwrap_or_default();
                        source.user_edited_max_tokens = true;
                        source.user_edited_context_window = true;
                        source.auto_prefilled_anthropic_max = false;
                        for model_id in &wizard.pending_models {
                            wizard
                                .model_limit_drafts
                                .insert(model_id.clone(), source.clone());
                        }
                        wizard.error.clear();
                        let escaped = crate::transcript::display_single_line(&source_id);
                        wizard.notice = format!(
                            "Applied settings from {escaped} to {} model(s)",
                            model_count
                        );
                    }
                    self.panel = Some(Panel::Provider(wizard));
                    return;
                }

                if input::control(key, 'n') || key.code == KeyCode::PageDown {
                    let cur_model = wizard.model_config_cursor / MODEL_CONFIG_SLOT_COUNT;
                    let slot = wizard.model_config_cursor % MODEL_CONFIG_SLOT_COUNT;
                    let next_model = (cur_model + 1) % model_count;
                    wizard.model_config_cursor = next_model * MODEL_CONFIG_SLOT_COUNT + slot;
                    wizard.notice.clear();
                    self.panel = Some(Panel::Provider(wizard));
                    return;
                }

                if input::control(key, 'p') || key.code == KeyCode::PageUp {
                    let cur_model = wizard.model_config_cursor / MODEL_CONFIG_SLOT_COUNT;
                    let slot = wizard.model_config_cursor % MODEL_CONFIG_SLOT_COUNT;
                    let prev_model = (cur_model + model_count - 1) % model_count;
                    wizard.model_config_cursor = prev_model * MODEL_CONFIG_SLOT_COUNT + slot;
                    wizard.notice.clear();
                    self.panel = Some(Panel::Provider(wizard));
                    return;
                }

                match key.code {
                    KeyCode::Tab | KeyCode::Down => {
                        wizard.model_config_cursor =
                            (wizard.model_config_cursor + 1) % total_fields;
                        wizard.notice.clear();
                    }
                    KeyCode::BackTab | KeyCode::Up => {
                        wizard.model_config_cursor =
                            (wizard.model_config_cursor + total_fields - 1) % total_fields;
                        wizard.notice.clear();
                    }
                    KeyCode::Left if no_ctrl_alt => {
                        if let Some((model_id, slot)) = wizard.focused_model_slot_target() {
                            match slot {
                                2 => {
                                    wizard.effort_cursor = (wizard.effort_cursor + 4) % 5;
                                    wizard.notice.clear();
                                }
                                3 => {
                                    let draft =
                                        wizard.model_limit_drafts.entry(model_id).or_default();
                                    draft.cycle_default_effort(false);
                                    wizard.error.clear();
                                    wizard.notice.clear();
                                }
                                _ => {}
                            }
                        }
                    }
                    KeyCode::Right if no_ctrl_alt => {
                        if let Some((model_id, slot)) = wizard.focused_model_slot_target() {
                            match slot {
                                2 => {
                                    wizard.effort_cursor = (wizard.effort_cursor + 1) % 5;
                                    wizard.notice.clear();
                                }
                                3 => {
                                    let draft =
                                        wizard.model_limit_drafts.entry(model_id).or_default();
                                    draft.cycle_default_effort(true);
                                    wizard.error.clear();
                                    wizard.notice.clear();
                                }
                                _ => {}
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        if let Some((model_id, slot)) = wizard.focused_model_slot_target() {
                            let draft = wizard.model_limit_drafts.entry(model_id).or_default();
                            match slot {
                                0 => {
                                    draft.max_output_tokens.pop();
                                    draft.user_edited_max_tokens = true;
                                    draft.auto_prefilled_anthropic_max = false;
                                }
                                1 => {
                                    draft.context_window.pop();
                                    draft.user_edited_context_window = true;
                                }
                                3 => {
                                    draft.default_reasoning_effort = None;
                                }
                                _ => {}
                            }
                            wizard.error.clear();
                            wizard.notice.clear();
                        }
                    }
                    KeyCode::Char(c) if no_ctrl_alt && !c.is_control() => {
                        if let Some((model_id, slot)) = wizard.focused_model_slot_target() {
                            let draft = wizard.model_limit_drafts.entry(model_id).or_default();
                            match slot {
                                0 => {
                                    draft.max_output_tokens.push(c);
                                    draft.user_edited_max_tokens = true;
                                    draft.auto_prefilled_anthropic_max = false;
                                    wizard.error.clear();
                                    wizard.notice.clear();
                                }
                                1 => {
                                    draft.context_window.push(c);
                                    draft.user_edited_context_window = true;
                                    wizard.error.clear();
                                    wizard.notice.clear();
                                }
                                2 => {
                                    match c {
                                        'h' | 'H' => {
                                            wizard.effort_cursor = (wizard.effort_cursor + 4) % 5;
                                        }
                                        'l' | 'L' => {
                                            wizard.effort_cursor = (wizard.effort_cursor + 1) % 5;
                                        }
                                        ' ' => {
                                            let idx = wizard.effort_cursor;
                                            draft.efforts[idx] = !draft.efforts[idx];
                                            draft.prune_default_effort();
                                        }
                                        '1'..='5' => {
                                            let idx = (c as usize) - ('1' as usize);
                                            wizard.effort_cursor = idx;
                                            draft.efforts[idx] = !draft.efforts[idx];
                                            draft.prune_default_effort();
                                        }
                                        'a' | 'A' => {
                                            draft.efforts = [true; 5];
                                        }
                                        'n' | 'N' => {
                                            draft.efforts = [false; 5];
                                            draft.prune_default_effort();
                                        }
                                        _ => {}
                                    }
                                    wizard.error.clear();
                                    wizard.notice.clear();
                                }
                                3 => {
                                    match c {
                                        'h' | 'H' => draft.cycle_default_effort(false),
                                        'l' | 'L' | ' ' => draft.cycle_default_effort(true),
                                        'd' | 'D' | '0' => draft.default_reasoning_effort = None,
                                        _ => {}
                                    }
                                    wizard.error.clear();
                                    wizard.notice.clear();
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                self.panel = Some(Panel::Provider(wizard));
            }
        }
    }
}
