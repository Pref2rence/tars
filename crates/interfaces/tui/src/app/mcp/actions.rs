use super::super::{
    App,
    commands::Panel,
    jobs::{JobKind, Message, blocking},
    state,
};
use super::{McpAddField, McpAddForm, McpPanelState};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tars_app::application::Lifecycle;
use tars_config::{list_configured_mcp_servers, resolve_mcp_config_path, upsert_mcp_server};

impl App {
    pub(crate) fn open_mcp_panel(&mut self) {
        let entry = self.entries.get(self.selected);
        let session = entry.and_then(|e| e.session.as_ref());
        let session_key = entry.map(|e| e.key.clone());
        let session_statuses = session
            .map(|s| s.mcp_status())
            .or_else(|| entry.map(|e| e.mcp_servers.clone()))
            .unwrap_or_default();
        let deferred_ids = session
            .map(|s| s.deferred_mcp_servers())
            .unwrap_or_default();
        let session_definitions = session
            .map(|s| {
                s.effective_definition()
                    .unwrap_or_else(|| s.definition())
                    .mcp_servers
            })
            .unwrap_or_default();
        let workspace_report = session.map(|s| s.open_report().workspace_mcp);
        let workspace_pending_servers = session
            .and_then(|s| s.pending_workspace_mcp_trust())
            .map(|p| p.servers)
            .unwrap_or_default();

        let active_profile = entry.and_then(|e| {
            e.session
                .as_ref()
                .and_then(|s| s.active_profile())
                .or_else(|| e.profile().map(str::to_owned))
        });
        let selected_ids = self
            .options
            .config
            .selected_mcp_ids(
                active_profile
                    .as_deref()
                    .or(self.options.profile.as_deref()),
            )
            .unwrap_or_default();

        let (config_path, config_path_error, configured_entries) = if self.options.no_config {
            (
                None,
                Some("Global mcp.json is disabled under --no-config".to_owned()),
                Vec::new(),
            )
        } else {
            match resolve_mcp_config_path(&self.options.config) {
                Ok(path) => match list_configured_mcp_servers(&path, &selected_ids) {
                    Ok(entries) => (Some(path), None, entries),
                    Err(err) => (Some(path), Some(err.to_string()), Vec::new()),
                },
                Err(err) => (None, Some(err.to_string()), Vec::new()),
            }
        };

        self.panel = Some(Panel::Mcp(Box::new(McpPanelState {
            session_key,
            config_path,
            config_path_error,
            selected_ids,
            session_statuses,
            deferred_ids,
            session_definitions,
            configured_entries,
            workspace_report,
            workspace_pending_servers,
            selected: 0,
            expanded: false,
            detail_scroll: 0,
            busy: None,
            error: None,
            notice: None,
            add_form: None,
        })));
    }

    pub(in super::super) fn mcp_panel_key(&mut self, key: KeyEvent) {
        let Some(Panel::Mcp(mut panel)) = self.panel.take() else {
            return;
        };
        if key.kind != KeyEventKind::Press {
            self.panel = Some(Panel::Mcp(panel));
            return;
        }

        if panel.add_form.is_some() {
            self.mcp_add_form_key(panel, key);
            return;
        }

        match key.code {
            KeyCode::Esc => {
                return;
            }
            KeyCode::Up | KeyCode::Char('k')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                let count = panel.rows().len();
                if count > 0 {
                    panel.selected = panel.selected.saturating_sub(1);
                    panel.detail_scroll = 0;
                }
            }
            KeyCode::Down | KeyCode::Char('j')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                let count = panel.rows().len();
                if count > 0 {
                    panel.selected = (panel.selected + 1).min(count - 1);
                    panel.detail_scroll = 0;
                }
            }
            KeyCode::Enter => {
                if !panel.rows().is_empty() {
                    panel.expanded = !panel.expanded;
                    panel.detail_scroll = 0;
                }
            }
            KeyCode::PageUp => {
                if panel.expanded {
                    panel.detail_scroll = panel.detail_scroll.saturating_sub(5);
                }
            }
            KeyCode::PageDown => {
                if panel.expanded {
                    let max = panel.detail_lines_for_selected().len().saturating_sub(1);
                    panel.detail_scroll = panel.detail_scroll.saturating_add(5).min(max);
                }
            }
            KeyCode::Char('a')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if panel.busy.is_none() {
                    panel.error = None;
                    panel.notice = None;
                    panel.add_form = Some(McpAddForm::default());
                }
            }
            KeyCode::Char('r')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.trigger_mcp_reconnect(&mut panel);
            }
            KeyCode::Char(' ')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.trigger_mcp_toggle(&mut panel);
            }
            _ => {}
        }

        self.panel = Some(Panel::Mcp(panel));
    }

    fn mcp_add_form_key(&mut self, mut panel: Box<McpPanelState>, key: KeyEvent) {
        let Some(mut form) = panel.add_form.take() else {
            self.panel = Some(Panel::Mcp(panel));
            return;
        };

        if form.saving {
            panel.add_form = Some(form);
            self.panel = Some(Panel::Mcp(panel));
            return;
        }

        if key.code == KeyCode::Esc {
            panel.error = None;
            self.panel = Some(Panel::Mcp(panel));
            return;
        }

        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let field_count = form.fields().len();

        let is_backtab = key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT));

        if is_backtab || (key.code == KeyCode::Up && no_ctrl_alt) {
            form.active_field = form.active_field.checked_sub(1).unwrap_or(field_count - 1);
            panel.add_form = Some(form);
            self.panel = Some(Panel::Mcp(panel));
            return;
        }
        if (key.code == KeyCode::Tab || key.code == KeyCode::Down) && no_ctrl_alt {
            form.active_field = (form.active_field + 1) % field_count;
            panel.add_form = Some(form);
            self.panel = Some(Panel::Mcp(panel));
            return;
        }

        let current_field = form.current_field();
        if matches!(
            current_field,
            McpAddField::Transport | McpAddField::Approval
        ) && no_ctrl_alt
            && matches!(
                key.code,
                KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
            )
        {
            match current_field {
                McpAddField::Transport => form.toggle_transport(),
                McpAddField::Approval => form.cycle_approval(key.code != KeyCode::Left),
                _ => {}
            }
            form.error = None;
            panel.add_form = Some(form);
            self.panel = Some(Panel::Mcp(panel));
            return;
        }

        if (key.code == KeyCode::Enter && no_ctrl_alt)
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('s' | 'S')))
        {
            if self.options.no_config {
                form.error = Some(
                    "Cannot save mcp.json under --no-config; omit --no-config or pass --config FILE"
                        .to_owned(),
                );
                panel.add_form = Some(form);
                self.panel = Some(Panel::Mcp(panel));
                return;
            }
            let Some(path) = panel.config_path.clone() else {
                form.error = Some(
                    panel
                        .config_path_error
                        .clone()
                        .unwrap_or_else(|| "Cannot resolve mcp.json path".to_owned()),
                );
                panel.add_form = Some(form);
                self.panel = Some(Panel::Mcp(panel));
                return;
            };
            let config = match form.build_config() {
                Ok(cfg) => cfg,
                Err(err) => {
                    form.error = Some(err);
                    panel.add_form = Some(form);
                    self.panel = Some(Panel::Mcp(panel));
                    return;
                }
            };
            if !self.capacity() {
                form.error =
                    Some("Background operation capacity reached; retry shortly".to_owned());
                panel.add_form = Some(form);
                self.panel = Some(Panel::Mcp(panel));
                return;
            }
            form.saving = true;
            form.error = None;
            let server_id = config.id.clone();
            let selected_ids = panel.selected_ids.clone();
            panel.add_form = Some(form);
            self.panel = Some(Panel::Mcp(panel));
            self.spawn_job(None, JobKind::SaveMcpServer, async move {
                let res = blocking(move || {
                    upsert_mcp_server(&path, &config).map_err(|err| err.to_string())?;
                    list_configured_mcp_servers(&path, &selected_ids).map_err(|err| err.to_string())
                })
                .await
                .map_err(|err| err.to_string())
                .and_then(|inner| inner);
                Message::McpServerSaved {
                    server_id,
                    result: res,
                }
            });
            return;
        }

        if key.code == KeyCode::Backspace && no_ctrl_alt {
            form.pop_char();
        } else if let KeyCode::Char(c) = key.code
            && no_ctrl_alt
            && !c.is_control()
        {
            let mut buf = [0u8; 4];
            form.push_str(c.encode_utf8(&mut buf));
        }

        panel.add_form = Some(form);
        self.panel = Some(Panel::Mcp(panel));
    }

    fn active_mcp_session(
        &self,
        panel: &McpPanelState,
    ) -> Result<(state::Key, tars_app::application::ManagedSession), String> {
        let Some(entry) = self.entries.get(self.selected) else {
            return Err("Open a session first to manage live MCP servers".to_owned());
        };
        if panel
            .session_key
            .as_ref()
            .is_some_and(|key| *key != entry.key)
        {
            return Err("Selected session changed; reopen /mcp".to_owned());
        }
        if entry.busy.is_some() {
            return Err("Wait for the current session operation".to_owned());
        }
        let Some(session) = entry.session.clone() else {
            return Err("Open a session first to manage live MCP servers".to_owned());
        };
        let lifecycle = session.status().lifecycle;
        if matches!(
            lifecycle,
            Lifecycle::Closing | Lifecycle::Closed | Lifecycle::Faulted
        ) {
            return Err(format!(
                "Session is {lifecycle:?}; cannot modify MCP servers"
            ));
        }
        Ok((entry.key.clone(), session))
    }

    fn trigger_mcp_reconnect(&mut self, panel: &mut McpPanelState) {
        if panel.busy.is_some() {
            return;
        }
        let Some(row) = panel.selected_row() else {
            return;
        };
        if !row.in_session {
            panel.error = Some(format!(
                "Server '{}' is configured in mcp.json only (not attached to this session)",
                tars_governance::escape_untrusted_text(&row.id)
            ));
            return;
        }
        let (key, session) = match self.active_mcp_session(panel) {
            Ok(pair) => pair,
            Err(err) => {
                panel.error = Some(err);
                return;
            }
        };
        if !self.capacity() {
            return;
        }
        let server_id = row.id;
        panel.error = None;
        panel.notice = None;
        panel.busy = Some(format!(
            "Reconnecting '{}'…",
            tars_governance::escape_untrusted_text(&server_id)
        ));
        let id_for_job = server_id.clone();
        let key_for_job = key.clone();
        self.spawn_job(Some(key), JobKind::ReconnectMcp, async move {
            let result = session
                .reconnect_mcp(&id_for_job)
                .await
                .map(|status| (status, session.mcp_status()));
            Message::McpReconnected {
                key: key_for_job,
                server_id: id_for_job,
                result,
            }
        });
    }

    fn trigger_mcp_toggle(&mut self, panel: &mut McpPanelState) {
        if panel.busy.is_some() {
            return;
        }
        let Some(row) = panel.selected_row() else {
            return;
        };
        if !row.in_session {
            panel.error = Some(format!(
                "Server '{}' is configured in mcp.json only (not attached to this session)",
                tars_governance::escape_untrusted_text(&row.id)
            ));
            return;
        }
        let (key, session) = match self.active_mcp_session(panel) {
            Ok(pair) => pair,
            Err(err) => {
                panel.error = Some(err);
                return;
            }
        };
        if !self.capacity() {
            return;
        }
        let next_enabled = !row.enabled;
        let server_id = row.id;
        panel.error = None;
        panel.notice = None;
        panel.busy = Some(format!(
            "{} '{}'…",
            if next_enabled {
                "Enabling"
            } else {
                "Disabling"
            },
            tars_governance::escape_untrusted_text(&server_id)
        ));
        let id_for_job = server_id.clone();
        let key_for_job = key.clone();
        self.spawn_job(Some(key), JobKind::ToggleMcp, async move {
            let result = session
                .set_mcp_enabled(&id_for_job, next_enabled)
                .await
                .map(|status| (status, session.mcp_status()));
            Message::McpToggled {
                key: key_for_job,
                server_id: id_for_job,
                enabled: next_enabled,
                result,
            }
        });
    }
}
