use std::collections::BTreeMap;
use std::path::PathBuf;
use tars_config::ConfiguredMcpServerEntry;
use tars_extensions::mcp::McpServerStatus;
use tars_extensions::mcp::McpTransport;
use tars_extensions::mcp::WorkspaceMcpReport;
use tars_kernel::definition::{McpApproval, McpServerConfig};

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
            defer: None,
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
    pub(crate) is_deferred: Option<bool>,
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
    pub(crate) deferred_ids: Vec<String>,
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
            let is_deferred = if status.enabled && status.ready {
                Some(self.deferred_ids.iter().any(|id| id == &status.id))
            } else {
                None
            };
            rows.push(McpRowView {
                id: status.id.clone(),
                transport: status.transport,
                status_badge,
                in_session: true,
                enabled: status.enabled,
                ready_tool_count: status.ready_tools.len(),
                skipped_tool_count: status.skipped_tools.len(),
                is_deferred,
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
                is_deferred: None,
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

    pub(crate) fn accepts_text_paste(&self) -> bool {
        self.add_form.as_ref().is_some_and(|form| {
            !form.saving
                && !matches!(
                    form.current_field(),
                    McpAddField::Transport | McpAddField::Approval
                )
        })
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
    let esc_id = tars_governance::escape_untrusted_text(&row.id);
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
            let cmd_esc = tars_governance::escape_untrusted_text(cmd);
            lines.push(McpDetailLine {
                kind: McpDetailLineKind::Normal,
                text: format!("Command: {cmd_esc}"),
            });
            if !cfg.args.is_empty() {
                let args: Vec<String> = cfg
                    .args
                    .iter()
                    .map(|a| tars_governance::escape_untrusted_text(a))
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
                        let k_esc = tars_governance::escape_untrusted_text(k);
                        if is_template_only(v) {
                            format!("{k_esc}={}", tars_governance::escape_untrusted_text(v))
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
                text: format!("URL: {}", tars_governance::escape_untrusted_text(url)),
            });
            if !cfg.headers.is_empty() {
                let entries: Vec<String> = cfg
                    .headers
                    .iter()
                    .map(|(k, v)| {
                        let k_esc = tars_governance::escape_untrusted_text(k);
                        if is_template_only(v) || v.contains("${") {
                            format!("{k_esc}: {}", tars_governance::escape_untrusted_text(v))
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
        let defer_note = match cfg.defer {
            Some(true) => " · defer=true",
            Some(false) => " · defer=false",
            None => "",
        };
        lines.push(McpDetailLine {
            kind: McpDetailLineKind::Muted,
            text: format!(
                "Default approval: {} · startup {}s · tool {}s{}{}",
                approval_label(cfg.approval),
                cfg.startup_timeout_sec,
                cfg.tool_timeout_sec,
                if cfg.required { " · required" } else { "" },
                defer_note,
            ),
        });
    }

    if let Some(deferred) = row.is_deferred {
        lines.push(McpDetailLine {
            kind: McpDetailLineKind::Muted,
            text: format!(
                "Tool loading: {}",
                if deferred {
                    "deferred (on demand via tool_search)"
                } else {
                    "eager (bound upfront)"
                }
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
                    tars_governance::escape_untrusted_text(reason)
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
                let name = tars_governance::escape_untrusted_text(&tool.name);
                let approval = approval_label(tool.approval);
                let desc = tars_governance::escape_untrusted_text(&tool.description);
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
                let name = tars_governance::escape_untrusted_text(&tool.name);
                let reason = tars_governance::escape_untrusted_text(&tool.reason);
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

pub(super) fn valid_server_id(id: &str) -> bool {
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

mod actions;
