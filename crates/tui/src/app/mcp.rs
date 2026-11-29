use super::{
    App,
    commands::Panel,
    jobs::{JobKind, Message, blocking},
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::BTreeMap;
use std::path::PathBuf;
use tars_core::application::Lifecycle;
use tars_core::config::{
    ConfiguredMcpServerEntry, list_configured_mcp_servers, resolve_mcp_config_path,
    upsert_mcp_server,
};
use tars_core::definition::{McpApproval, McpServerConfig};
use tars_core::{McpServerStatus, McpTransport, WorkspaceMcpReport};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum McpAddField {
    Id,
    Transport,
    Command,
    Args,
    Env,
    Url,
    Headers,
    Approval,
}

impl McpAddField {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Id => "Server ID",
            Self::Transport => "Transport",
            Self::Command => "Command",
            Self::Args => "Args (space-separated)",
            Self::Env => "Env (KEY=${VAR}, comma-separated)",
            Self::Url => "URL",
            Self::Headers => "Headers (KEY=VAL, comma-separated)",
            Self::Approval => "Approval",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct McpAddForm {
    pub(crate) id: String,
    pub(crate) transport: McpTransport,
    pub(crate) command: String,
    pub(crate) args: String,
    pub(crate) env: String,
    pub(crate) url: String,
    pub(crate) headers: String,
    pub(crate) approval: McpApproval,
    pub(crate) active_field: usize,
    pub(crate) saving: bool,
    pub(crate) error: Option<String>,
}

impl Default for McpAddForm {
    fn default() -> Self {
        Self {
            id: String::new(),
            transport: McpTransport::Stdio,
            command: String::new(),
            args: String::new(),
            env: String::new(),
            url: String::new(),
            headers: String::new(),
            approval: McpApproval::Prompt,
            active_field: 0,
            saving: false,
            error: None,
        }
    }
}

impl McpAddForm {
    pub(crate) fn fields(&self) -> Vec<McpAddField> {
        match self.transport {
            McpTransport::Stdio => vec![
                McpAddField::Id,
                McpAddField::Transport,
                McpAddField::Command,
                McpAddField::Args,
                McpAddField::Env,
                McpAddField::Approval,
            ],
            McpTransport::Http => vec![
                McpAddField::Id,
                McpAddField::Transport,
                McpAddField::Url,
                McpAddField::Headers,
                McpAddField::Approval,
            ],
        }
    }

    pub(crate) fn current_field(&self) -> McpAddField {
        let fields = self.fields();
        fields[self.active_field.min(fields.len() - 1)]
    }

    pub(crate) fn field_value(&self, field: McpAddField) -> String {
        match field {
            McpAddField::Id => self.id.clone(),
            McpAddField::Transport => self.transport.as_str().to_owned(),
            McpAddField::Command => self.command.clone(),
            McpAddField::Args => self.args.clone(),
            McpAddField::Env => self.env.clone(),
            McpAddField::Url => self.url.clone(),
            McpAddField::Headers => self.headers.clone(),
            McpAddField::Approval => approval_label(self.approval).to_owned(),
        }
    }

    pub(crate) fn toggle_transport(&mut self) {
        self.transport = match self.transport {
            McpTransport::Stdio => McpTransport::Http,
            McpTransport::Http => McpTransport::Stdio,
        };
        let len = self.fields().len();
        self.active_field = self.active_field.min(len.saturating_sub(1));
    }

    pub(crate) fn cycle_approval(&mut self, forward: bool) {
        self.approval = match (self.approval, forward) {
            (McpApproval::Prompt, true) => McpApproval::Writes,
            (McpApproval::Writes, true) => McpApproval::Approve,
            (McpApproval::Approve, true) => McpApproval::Prompt,
            (McpApproval::Prompt, false) => McpApproval::Approve,
            (McpApproval::Writes, false) => McpApproval::Prompt,
            (McpApproval::Approve, false) => McpApproval::Writes,
        };
    }

    pub(crate) fn push_str(&mut self, text: &str) {
        let sanitized: String = text.chars().filter(|c| !c.is_control()).collect();
        if sanitized.is_empty() {
            return;
        }
        match self.current_field() {
            McpAddField::Id => self.id.push_str(&sanitized),
            McpAddField::Command => self.command.push_str(&sanitized),
            McpAddField::Args => self.args.push_str(&sanitized),
            McpAddField::Env => self.env.push_str(&sanitized),
            McpAddField::Url => self.url.push_str(&sanitized),
            McpAddField::Headers => self.headers.push_str(&sanitized),
            McpAddField::Transport | McpAddField::Approval => {}
        }
        self.error = None;
    }

    pub(crate) fn pop_char(&mut self) {
        match self.current_field() {
            McpAddField::Id => {
                self.id.pop();
            }
            McpAddField::Command => {
                self.command.pop();
            }
            McpAddField::Args => {
                self.args.pop();
            }
            McpAddField::Env => {
                self.env.pop();
            }
            McpAddField::Url => {
                self.url.pop();
            }
            McpAddField::Headers => {
                self.headers.pop();
            }
            McpAddField::Transport | McpAddField::Approval => {}
        }
        self.error = None;
    }

    pub(crate) fn build_config(&self) -> Result<McpServerConfig, String> {
        let id = self.id.trim().to_owned();
        if !valid_server_id(&id) {
            return Err(
                "Server ID must be 1..=16 lowercase ASCII letters, digits, or '-'".to_owned(),
            );
        }
        let (command, args, url, env, headers) = match self.transport {
            McpTransport::Stdio => {
                let cmd = self.command.trim().to_owned();
                if cmd.is_empty() {
                    return Err("Command is required for stdio transport".to_owned());
                }
                let args: Vec<String> = self.args.split_whitespace().map(str::to_owned).collect();
                let env = parse_kv_pairs(&self.env, "env")?;
                (Some(cmd), args, None, env, BTreeMap::new())
            }
            McpTransport::Http => {
                let url = self.url.trim().to_owned();
                if url.is_empty() {
                    return Err("URL is required for http transport".to_owned());
                }
                let headers = parse_kv_pairs(&self.headers, "headers")?;
                (None, Vec::new(), Some(url), BTreeMap::new(), headers)
            }
        };
        let config = McpServerConfig {
            id,
            command,
            args,
            url,
            env,
            headers,
            startup_timeout_sec: 10,
            tool_timeout_sec: 60,
            enabled_tools: None,
            disabled_tools: None,
            approval: self.approval,
            tools: BTreeMap::new(),
            required: false,
        };
        config.validate().map_err(|_| {
            "Invalid MCP server configuration (check ID, URL, or ${VAR} syntax)".to_owned()
        })?;
        Ok(config)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct McpRowView {
    pub(crate) id: String,
    pub(crate) transport: McpTransport,
    pub(crate) status_badge: &'static str,
    pub(crate) in_session: bool,
    pub(crate) enabled: bool,
    pub(crate) ready_tool_count: usize,
    pub(crate) skipped_tool_count: usize,
    pub(crate) selected_by_profile: Option<bool>,
    pub(crate) status: Option<McpServerStatus>,
    pub(crate) config: Option<McpServerConfig>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum McpDetailLineKind {
    Heading,
    Normal,
    Muted,
    Ok,
    Err,
    Warn,
}

#[derive(Clone, Debug)]
pub(crate) struct McpDetailLine {
    pub(crate) kind: McpDetailLineKind,
    pub(crate) text: String,
}

pub(crate) struct McpPanelState {
    pub(super) session_key: Option<super::state::Key>,
    pub(crate) config_path: Option<PathBuf>,
    pub(crate) config_path_error: Option<String>,
    pub(crate) selected_ids: Vec<String>,
    pub(crate) session_statuses: Vec<McpServerStatus>,
    pub(crate) session_definitions: Vec<McpServerConfig>,
    pub(crate) configured_entries: Vec<ConfiguredMcpServerEntry>,
    pub(crate) workspace_report: Option<WorkspaceMcpReport>,
    pub(crate) workspace_pending_servers: Vec<McpServerConfig>,
    pub(crate) selected: usize,
    pub(crate) expanded: bool,
    pub(crate) detail_scroll: usize,
    pub(crate) busy: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) notice: Option<String>,
    pub(crate) add_form: Option<McpAddForm>,
}

impl McpPanelState {
    pub(crate) fn rows(&self) -> Vec<McpRowView> {
        let mut rows = Vec::new();
        for status in &self.session_statuses {
            let configured = self
                .configured_entries
                .iter()
                .find(|entry| entry.config.id == status.id);
            let config = configured
                .map(|entry| entry.config.clone())
                .or_else(|| {
                    self.session_definitions
                        .iter()
                        .find(|cfg| cfg.id == status.id)
                        .cloned()
                })
                .or_else(|| {
                    self.workspace_pending_servers
                        .iter()
                        .find(|cfg| cfg.id == status.id)
                        .cloned()
                });
            let status_badge = if !status.enabled {
                "disabled"
            } else if status.ready {
                "connected"
            } else {
                "failed"
            };
            rows.push(McpRowView {
                id: status.id.clone(),
                transport: status.transport,
                status_badge,
                in_session: true,
                enabled: status.enabled,
                ready_tool_count: status.ready_tools.len(),
                skipped_tool_count: status.skipped_tools.len(),
                selected_by_profile: configured.map(|entry| entry.selected_by_profile),
                status: Some(status.clone()),
                config,
            });
        }
        for entry in &self.configured_entries {
            if rows.iter().any(|row| row.id == entry.config.id) {
                continue;
            }
            let transport = if entry.config.command.is_some() {
                McpTransport::Stdio
            } else {
                McpTransport::Http
            };
            rows.push(McpRowView {
                id: entry.config.id.clone(),
                transport,
                status_badge: "configured (not in session)",
                in_session: false,
                enabled: false,
                ready_tool_count: 0,
                skipped_tool_count: 0,
                selected_by_profile: Some(entry.selected_by_profile),
                status: None,
                config: Some(entry.config.clone()),
            });
        }
        rows
    }

    pub(crate) fn selected_row(&self) -> Option<McpRowView> {
        let rows = self.rows();
        if rows.is_empty() {
            None
        } else {
            rows.get(self.selected.min(rows.len() - 1)).cloned()
        }
    }

    pub(crate) fn clamp_selection(&mut self) {
        let count = self.rows().len();
        if count == 0 {
            self.selected = 0;
            self.expanded = false;
            self.detail_scroll = 0;
        } else {
            self.selected = self.selected.min(count - 1);
        }
    }

    pub(crate) fn detail_lines_for_selected(&self) -> Vec<McpDetailLine> {
        let Some(row) = self.selected_row() else {
            return Vec::new();
        };
        build_detail_lines(&row)
    }

    pub(crate) fn paste_single_line(&mut self, text: &str) {
        if let Some(form) = &mut self.add_form
            && !form.saving
        {
            form.push_str(text);
        }
    }
}

pub(crate) fn build_detail_lines(row: &McpRowView) -> Vec<McpDetailLine> {
    let mut lines = Vec::new();
    let esc_id = tars_core::permission::escape_untrusted_text(&row.id);
    lines.push(McpDetailLine {
        kind: McpDetailLineKind::Heading,
        text: format!(
            "{esc_id}  [{}]  ({})",
            row.status_badge,
            row.transport.as_str()
        ),
    });

    if let Some(selected) = row.selected_by_profile {
        lines.push(McpDetailLine {
            kind: McpDetailLineKind::Muted,
            text: format!("Profile selection: {}", if selected { "yes" } else { "no" }),
        });
    }

    if let Some(cfg) = &row.config {
        if let Some(cmd) = &cfg.command {
            let cmd_esc = tars_core::permission::escape_untrusted_text(cmd);
            lines.push(McpDetailLine {
                kind: McpDetailLineKind::Normal,
                text: format!("Command: {cmd_esc}"),
            });
            if !cfg.args.is_empty() {
                let args: Vec<String> = cfg
                    .args
                    .iter()
                    .map(|a| tars_core::permission::escape_untrusted_text(a))
                    .collect();
                lines.push(McpDetailLine {
                    kind: McpDetailLineKind::Muted,
                    text: format!("Args: {}", args.join(" ")),
                });
            }
            if !cfg.env.is_empty() {
                let entries: Vec<String> = cfg
                    .env
                    .iter()
                    .map(|(k, v)| {
                        let k_esc = tars_core::permission::escape_untrusted_text(k);
                        if is_template_only(v) {
                            format!(
                                "{k_esc}={}",
                                tars_core::permission::escape_untrusted_text(v)
                            )
                        } else {
                            format!("{k_esc}=<set>")
                        }
                    })
                    .collect();
                lines.push(McpDetailLine {
                    kind: McpDetailLineKind::Muted,
                    text: format!("Env: {}", entries.join(", ")),
                });
            }
        } else if let Some(url) = &cfg.url {
            lines.push(McpDetailLine {
                kind: McpDetailLineKind::Normal,
                text: format!("URL: {}", tars_core::permission::escape_untrusted_text(url)),
            });
            if !cfg.headers.is_empty() {
                let entries: Vec<String> = cfg
                    .headers
                    .iter()
                    .map(|(k, v)| {
                        let k_esc = tars_core::permission::escape_untrusted_text(k);
                        if is_template_only(v) || v.contains("${") {
                            format!(
                                "{k_esc}: {}",
                                tars_core::permission::escape_untrusted_text(v)
                            )
                        } else {
                            format!("{k_esc}: <set>")
                        }
                    })
                    .collect();
                lines.push(McpDetailLine {
                    kind: McpDetailLineKind::Muted,
                    text: format!("Headers: {}", entries.join(", ")),
                });
            }
        }
        lines.push(McpDetailLine {
            kind: McpDetailLineKind::Muted,
            text: format!(
                "Default approval: {} · startup {}s · tool {}s{}",
                approval_label(cfg.approval),
                cfg.startup_timeout_sec,
                cfg.tool_timeout_sec,
                if cfg.required { " · required" } else { "" }
            ),
        });
    }

    if let Some(status) = &row.status {
        if let Some(reason) = &status.reason {
            lines.push(McpDetailLine {
                kind: if status.enabled {
                    McpDetailLineKind::Err
                } else {
                    McpDetailLineKind::Warn
                },
                text: format!(
                    "Diagnostic: {}",
                    tars_core::permission::escape_untrusted_text(reason)
                ),
            });
        }
        lines.push(McpDetailLine {
            kind: McpDetailLineKind::Heading,
            text: format!("Ready tools ({}):", status.ready_tools.len()),
        });
        if status.ready_tools.is_empty() {
            lines.push(McpDetailLine {
                kind: McpDetailLineKind::Muted,
                text: "  (none)".to_owned(),
            });
        } else {
            for tool in &status.ready_tools {
                let name = tars_core::permission::escape_untrusted_text(&tool.name);
                let approval = approval_label(tool.approval);
                let desc = tars_core::permission::escape_untrusted_text(&tool.description);
                let text = if desc.is_empty() {
                    format!("  {name} [{approval}]")
                } else {
                    format!("  {name} [{approval}] — {desc}")
                };
                lines.push(McpDetailLine {
                    kind: McpDetailLineKind::Ok,
                    text,
                });
            }
        }
        if !status.skipped_tools.is_empty() {
            lines.push(McpDetailLine {
                kind: McpDetailLineKind::Heading,
                text: format!("Skipped tools ({}):", status.skipped_tools.len()),
            });
            for tool in &status.skipped_tools {
                let name = tars_core::permission::escape_untrusted_text(&tool.name);
                let reason = tars_core::permission::escape_untrusted_text(&tool.reason);
                lines.push(McpDetailLine {
                    kind: McpDetailLineKind::Warn,
                    text: format!("  {name} ({reason})"),
                });
            }
        }
    } else {
        lines.push(McpDetailLine {
            kind: McpDetailLineKind::Muted,
            text: "Configured in mcp.json only (not attached to this session).".to_owned(),
        });
    }

    lines
}

fn approval_label(approval: McpApproval) -> &'static str {
    match approval {
        McpApproval::Prompt => "prompt",
        McpApproval::Writes => "writes",
        McpApproval::Approve => "approve",
    }
}

fn valid_server_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 16
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_template_only(val: &str) -> bool {
    let trimmed = val.trim();
    trimmed.starts_with("${") && trimmed.ends_with('}')
}

fn parse_kv_pairs(raw: &str, label: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for segment in raw.split(',') {
        let trimmed = segment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            return Err(format!(
                "{label} entries must be KEY=VALUE (comma-separated)"
            ));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("{label} key must not be empty"));
        }
        map.insert(key.to_owned(), val.trim().to_owned());
    }
    Ok(map)
}

impl App {
    pub(crate) fn open_mcp_panel(&mut self) {
        let entry = self.entries.get(self.selected);
        let session = entry.and_then(|e| e.session.as_ref());
        let session_key = entry.map(|e| e.key.clone());
        let session_statuses = session
            .map(|s| s.mcp_status())
            .or_else(|| entry.map(|e| e.mcp_servers.clone()))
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

    pub(super) fn mcp_panel_key(&mut self, key: KeyEvent) {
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
    ) -> Result<(super::state::Key, tars_core::application::ManagedSession), String> {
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
                tars_core::permission::escape_untrusted_text(&row.id)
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
            tars_core::permission::escape_untrusted_text(&server_id)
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
                tars_core::permission::escape_untrusted_text(&row.id)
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
            tars_core::permission::escape_untrusted_text(&server_id)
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
