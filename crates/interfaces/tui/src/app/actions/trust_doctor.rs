use super::super::{jobs::Message, state::App};
use super::helpers::init_prompt;
use std::path::PathBuf;
use tars_app::application::ManagedSession;

impl App {
    pub(in super::super) fn check_folder_trust(&mut self, workspace: PathBuf) {
        if !self.capacity() {
            return;
        }
        let host = self.host.clone();
        let ws = workspace.clone();
        self.spawn_job(
            None,
            super::super::jobs::JobKind::CheckFolderTrust,
            async move {
                let meta_check = super::super::jobs::blocking({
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
                        Ok(true) => super::super::jobs::FolderTrustCheck::Trusted(canonical),
                        Ok(false) => super::super::jobs::FolderTrustCheck::Untrusted(None),
                        Err(err) => {
                            super::super::jobs::FolderTrustCheck::Untrusted(Some(err.to_string()))
                        }
                    },
                    Ok(Err(reason)) => {
                        super::super::jobs::FolderTrustCheck::InvalidWorkspace(reason)
                    }
                    Err(err) => {
                        super::super::jobs::FolderTrustCheck::InvalidWorkspace(err.to_string())
                    }
                };
                Message::FolderTrustChecked(workspace, check)
            },
        );
    }

    /// Refresh the in-memory trusted workspace cache in the background without
    /// ever displaying [`FolderTrustWizard`] or writing `trusted_workspaces`.
    pub(in super::super) fn refresh_folder_trust_cache(&mut self, workspace: PathBuf) {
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
            super::super::jobs::JobKind::CheckFolderTrustSilent,
            async move {
                let canonical = super::super::jobs::blocking({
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

    pub(in super::super) fn finish_startup_after_trust(
        &mut self,
        invalid_workspace: Option<String>,
    ) {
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

    pub(in super::super) fn confirm_folder_trust(&mut self) {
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
            super::super::jobs::JobKind::TrustWorkspaceFolder,
            async move {
                let result = match host.trust_workspace_folder(&workspace).await {
                    Ok(()) => {
                        let ws_for_canon = workspace.clone();
                        let canonical = super::super::jobs::blocking(move || {
                            std::fs::canonicalize(&ws_for_canon)
                        })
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

    pub(in super::super) fn show_trust_status(&mut self) {
        let active_session = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref());
        let (workspace_root, rules_line, agents_line, mcp_line, config_line) =
            if let Some(session) = active_session {
                let def = session
                    .effective_definition()
                    .unwrap_or_else(|| session.definition());
                let report = session.open_report();
                let rules_line = report.workspace_rules.file_path.as_ref().map(|path| {
                    let escaped =
                        tars_governance::escape_untrusted_text(&path.display().to_string());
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
                        tars_governance::escape_untrusted_text(&dir.display().to_string());
                    let status = if report.workspace_agents.trusted {
                        "Trusted (or not present)".to_owned()
                    } else {
                        let names: Vec<String> = report
                            .workspace_agents
                            .untrusted_agents
                            .iter()
                            .map(|n| tars_governance::escape_untrusted_text(n))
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
                        tars_governance::escape_untrusted_text(&path.display().to_string());
                    let status = if let Some(reason) = &report.workspace_mcp.malformed_reason {
                        format!(
                            "Not trusted (malformed: {})",
                            tars_governance::escape_untrusted_text(reason)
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
                let config_line = report.workspace_config.file_path.as_ref().map(|path| {
                    let escaped =
                        tars_governance::escape_untrusted_text(&path.display().to_string());
                    let status = if let Some(reason) = &report.workspace_config.error_reason {
                        format!(
                            "Invalid ({})",
                            tars_governance::escape_untrusted_text(reason)
                        )
                    } else if report.workspace_config.schema_v9_unavailable {
                        "Unavailable (SQLite schema v9)".to_owned()
                    } else if session.workspace_config_trusted() {
                        if report.workspace_config.requires_workspace_agents_trust
                            && !report.workspace_agents.trusted
                        {
                            "Trusted (waiting for .tars/agents/ trust)".to_owned()
                        } else {
                            "Trusted (or not present)".to_owned()
                        }
                    } else {
                        "Not trusted".to_owned()
                    };
                    format!(".tars/workspace.toml ({escaped}): {status}")
                });
                (
                    def.workspace_root,
                    rules_line,
                    agents_line,
                    mcp_line,
                    config_line,
                )
            } else {
                let ws = self
                    .active_or_cli_workspace()
                    .or_else(|| self.startup_workspace_root())
                    .or_else(|| std::env::current_dir().ok());
                (ws, None, None, None, None)
            };

        let Some(workspace) = workspace_root else {
            self.panel = Some(super::super::commands::Panel::Info {
                title: super::super::commands::TRUST_PANEL_TITLE.into(),
                kind: super::super::commands::InfoKind::Plain,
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
        self.panel = Some(super::super::commands::Panel::Info {
            title: super::super::commands::TRUST_PANEL_TITLE.into(),
            kind: super::super::commands::InfoKind::Plain,
            lines: vec!["Loading workspace trust status...".into()],
            scroll: 0,
        });
        let host = self.host.clone();
        self.spawn_job(
            None,
            super::super::jobs::JobKind::LoadTrustStatus,
            async move {
                let folder_status = match host.is_workspace_folder_trusted(&workspace).await {
                    Ok(true) => "Trusted".to_owned(),
                    Ok(false) => "Not trusted".to_owned(),
                    Err(err) => format!(
                        "Error checking folder trust: {}",
                        tars_governance::escape_untrusted_text(&err.to_string())
                    ),
                };
                let escaped_ws =
                    tars_governance::escape_untrusted_text(&workspace.display().to_string());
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
                if let Some(cfg) = config_line {
                    lines.push(cfg);
                }
                lines.push(String::new());
                lines.push("Run 'tars trust revoke' to revoke folder trust".into());
                Message::TrustStatusLoaded(lines)
            },
        );
    }

    pub(in super::super) fn run_doctor(&mut self) {
        if !self.capacity() {
            return;
        }
        self.panel = Some(super::super::commands::Panel::Info {
            title: super::super::commands::DOCTOR_PANEL_TITLE.into(),
            kind: super::super::commands::InfoKind::Plain,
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

        self.spawn_job(None, super::super::jobs::JobKind::Doctor, async move {
            let result = super::super::jobs::blocking(move || {
                let input = tars_app::doctor::DoctorInput {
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
                tars_app::doctor::run_diagnostics(&input).format_lines()
            })
            .await;
            let lines = match result {
                Ok(lines) => lines,
                Err(error) => vec![format!("Failed to run diagnostics: {error}")],
            };
            Message::DoctorLoaded(lines)
        });
    }

    pub(in super::super) fn run_init(&mut self) {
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
                tars_kernel::definition::WorkspaceTool::WriteFile
                    | tars_kernel::definition::WorkspaceTool::EditFile
            )
        });
        self.submit_text(init_prompt(writable), false);
    }
    pub(in super::super) fn trust_workspace_rules(&mut self) {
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
            super::super::jobs::JobKind::TrustWorkspaceRules,
            async move {
                let result = session.trust_workspace_rules().await;
                Message::WorkspaceRulesTrusted(key, result)
            },
        );
        self.update_workspace_trust_guard();
    }
    pub(in super::super) fn trust_workspace_agents(&mut self) {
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
            super::super::jobs::JobKind::TrustWorkspaceAgents,
            async move {
                let result = session.trust_workspace_agents().await;
                Message::WorkspaceAgentsTrusted(key, result)
            },
        );
        self.update_workspace_trust_guard();
    }
    pub(in super::super) fn trust_workspace_mcp(&mut self) {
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
            super::super::jobs::JobKind::TrustWorkspaceMcp,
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
    pub(in super::super) fn trust_workspace_config(&mut self) {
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
        entry.workspace_config_trust = None;
        entry.set_busy("trusting workspace config", now);
        let key = entry.key.clone();
        self.spawn_job(
            Some(key.clone()),
            super::super::jobs::JobKind::TrustWorkspaceConfig,
            async move {
                let result = session.trust_workspace_config().await;
                Message::WorkspaceConfigTrusted(key, result)
            },
        );
        self.update_workspace_trust_guard();
    }
    pub(in super::super) fn set_active_notice(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.notice = msg;
        } else {
            self.notice = msg;
        }
    }

    pub(in super::super) fn clear_active_notice(&mut self) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.notice.clear();
        } else {
            self.notice.clear();
        }
    }

    pub(in super::super) fn cancel(&mut self) {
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

    pub(in super::super) fn cancel_or_report_idle(&mut self, agent_name: &str) {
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
                tars_governance::escape_untrusted_text(agent_name)
            );
        }
    }
}
