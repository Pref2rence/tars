use super::super::state::{App, Entry};
use super::{JobKind, Message};

impl App {
    pub(super) fn complete_mcp_or_panic(&mut self, message: super::Message) {
        match message {
            Message::McpReconnected {
                key,
                server_id,
                result,
            } => {
                let (notice_text, next_statuses, err_text) = match result {
                    Ok((status, all_statuses)) => {
                        let escaped = tars_governance::escape_untrusted_text(&server_id);
                        let msg = if status.ready {
                            format!(
                                "Reconnected MCP server '{escaped}' ({} tool(s))",
                                status.ready_tools.len()
                            )
                        } else {
                            let reason = status.reason.as_deref().unwrap_or("unknown reason");
                            format!(
                                "MCP server '{escaped}' failed: {}",
                                tars_governance::escape_untrusted_text(reason)
                            )
                        };
                        (Some(msg), Some(all_statuses), None)
                    }
                    Err(err) => {
                        let msg = format!(
                            "Failed to reconnect MCP server '{}': {err}",
                            tars_governance::escape_untrusted_text(&server_id)
                        );
                        (Some(msg.clone()), None, Some(msg))
                    }
                };
                if let Some(entry) = self.entry_mut(&key) {
                    if let Some(statuses) = &next_statuses {
                        entry.mcp_servers = statuses.clone();
                    }
                    if let Some(msg) = &notice_text {
                        entry.notice = msg.clone();
                    }
                }
                if let Some(super::super::commands::Panel::Mcp(panel)) = &mut self.panel
                    && panel.session_key.as_ref() == Some(&key)
                {
                    panel.busy = None;
                    if let Some(statuses) = next_statuses {
                        panel.session_statuses = statuses;
                        panel.clamp_selection();
                    }
                    if let Some(err) = err_text {
                        panel.error = Some(err);
                    } else {
                        panel.error = None;
                        panel.notice = notice_text;
                    }
                }
            }
            Message::McpToggled {
                key,
                server_id,
                enabled,
                result,
            } => {
                let (notice_text, next_statuses, err_text) = match result {
                    Ok((status, all_statuses)) => {
                        let escaped = tars_governance::escape_untrusted_text(&server_id);
                        let msg = if !enabled {
                            format!("Disabled MCP server '{escaped}' in session")
                        } else if status.ready {
                            format!(
                                "Enabled MCP server '{escaped}' ({} tool(s))",
                                status.ready_tools.len()
                            )
                        } else {
                            let reason = status.reason.as_deref().unwrap_or("unknown reason");
                            format!(
                                "Enabled MCP server '{escaped}', but connection failed: {}",
                                tars_governance::escape_untrusted_text(reason)
                            )
                        };
                        (Some(msg), Some(all_statuses), None)
                    }
                    Err(err) => {
                        let msg = format!(
                            "Failed to update MCP server '{}': {err}",
                            tars_governance::escape_untrusted_text(&server_id)
                        );
                        (Some(msg.clone()), None, Some(msg))
                    }
                };
                if let Some(entry) = self.entry_mut(&key) {
                    if let Some(statuses) = &next_statuses {
                        entry.mcp_servers = statuses.clone();
                    }
                    if let Some(msg) = &notice_text {
                        entry.notice = msg.clone();
                    }
                }
                if let Some(super::super::commands::Panel::Mcp(panel)) = &mut self.panel
                    && panel.session_key.as_ref() == Some(&key)
                {
                    panel.busy = None;
                    if let Some(statuses) = next_statuses {
                        panel.session_statuses = statuses;
                        panel.clamp_selection();
                    }
                    if let Some(err) = err_text {
                        panel.error = Some(err);
                    } else {
                        panel.error = None;
                        panel.notice = notice_text;
                    }
                }
            }
            Message::McpServerSaved { server_id, result } => match result {
                Ok(entries) => {
                    let escaped = tars_governance::escape_untrusted_text(&server_id);
                    let notice = format!(
                        "Saved MCP server '{escaped}' to mcp.json (applies to new sessions; saved sessions unchanged)"
                    );
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        entry.notice = notice.clone();
                    } else {
                        self.notice = notice.clone();
                    }
                    if let Some(super::super::commands::Panel::Mcp(panel)) = &mut self.panel {
                        panel.configured_entries = entries;
                        panel.config_path_error = None;
                        panel.add_form = None;
                        panel.error = None;
                        panel.notice = Some(notice);
                        if let Some(pos) = panel.rows().iter().position(|row| row.id == server_id) {
                            panel.selected = pos;
                        } else {
                            panel.clamp_selection();
                        }
                    }
                }
                Err(err) => {
                    if let Some(super::super::commands::Panel::Mcp(panel)) = &mut self.panel
                        && let Some(form) = &mut panel.add_form
                    {
                        form.saving = false;
                        form.error = Some(err);
                    } else {
                        self.notice = format!("Failed to save MCP server: {err}");
                    }
                }
            },
            Message::JobPanicked(key, kind, detail) => {
                let detail = tars_governance::escape_untrusted_text(&detail);
                let message = format!("Background task failed: {detail}");
                if kind == JobKind::List {
                    self.listing = false;
                    self.pending_resume_selector = None;
                    self.startup_action_pending = false;
                    self.notice = message;
                    return;
                }
                if matches!(kind, JobKind::Startup | JobKind::StartupInstall) {
                    self.startup_failed(&detail);
                    return;
                }
                if kind == JobKind::Doctor {
                    if let Some(super::super::commands::Panel::Info {
                        title,
                        lines: panel_lines,
                        scroll,
                        ..
                    }) = &mut self.panel
                        && title == super::super::commands::DOCTOR_PANEL_TITLE
                    {
                        *panel_lines = vec![message.clone()];
                        *scroll = 0;
                    }
                    self.notice = message;
                    return;
                }
                if kind == JobKind::LoadTrustStatus {
                    if let Some(super::super::commands::Panel::Info {
                        title,
                        lines: panel_lines,
                        scroll,
                        ..
                    }) = &mut self.panel
                        && title == super::super::commands::TRUST_PANEL_TITLE
                    {
                        *panel_lines = vec![message.clone()];
                        *scroll = 0;
                    }
                    self.notice = message;
                    return;
                }
                if kind == JobKind::CheckFolderTrust || kind == JobKind::CheckFolderTrustSilent {
                    if kind == JobKind::CheckFolderTrust {
                        self.notice = message;
                    }
                    return;
                }
                if kind == JobKind::TrustWorkspaceFolder {
                    if let Some(wizard) = self.folder_trust.as_mut() {
                        wizard.saving = false;
                        wizard.error = message.clone();
                    } else {
                        self.notice = message;
                    }
                    return;
                }
                if kind == JobKind::LoadCredentialNames {
                    self.credential_store_cache =
                        super::super::provider::CredentialStoreCache::Error;
                    return;
                }
                if matches!(
                    kind,
                    JobKind::LoadPromptHistory | JobKind::RecordPromptHistory
                ) {
                    return;
                }
                if kind == JobKind::FetchProviderModels {
                    if let Some(super::super::commands::Panel::Provider(wizard)) =
                        self.panel.as_mut()
                        && wizard.step == super::super::provider::ProviderWizardStep::SelectModels
                    {
                        wizard.model_fetch_status =
                            super::super::provider::ModelFetchStatus::Failed(message);
                    } else {
                        self.notice = message;
                    }
                    return;
                }
                if kind == JobKind::SaveProvider {
                    if let Some(super::super::commands::Panel::Provider(wizard)) =
                        self.panel.as_mut()
                    {
                        wizard.saving = false;
                        wizard.error = message.clone();
                    } else {
                        self.notice = message;
                    }
                    return;
                }
                if kind == JobKind::SaveWebSearch {
                    if let Some(super::super::commands::Panel::WebSearch(ws)) = self.panel.as_mut()
                    {
                        ws.saving = false;
                        ws.error = message.clone();
                    } else {
                        self.notice = message;
                    }
                    return;
                }
                if kind == JobKind::SaveMcpServer {
                    if let Some(super::super::commands::Panel::Mcp(panel)) = self.panel.as_mut()
                        && let Some(form) = &mut panel.add_form
                    {
                        form.saving = false;
                        form.error = Some(message);
                    } else {
                        self.notice = message;
                    }
                    return;
                }
                let Some(key) = key else {
                    self.notice = message;
                    return;
                };
                if kind == JobKind::Delete {
                    self.recently_deleted.remove(&key.id);
                }
                let mut panicked_repair = None;
                let mut panicked_close = false;
                if let Some(entry) = self.entry_mut(&key) {
                    let clear_busy = |entry: &mut Entry, label: &str| {
                        if entry.busy == Some(label) {
                            entry.clear_busy();
                        }
                    };
                    match kind {
                        JobKind::List => unreachable!("handled before the entry lookup"),
                        JobKind::Startup
                        | JobKind::StartupInstall
                        | JobKind::Doctor
                        | JobKind::CheckFolderTrust
                        | JobKind::CheckFolderTrustSilent
                        | JobKind::TrustWorkspaceFolder
                        | JobKind::LoadTrustStatus
                        | JobKind::LoadCredentialNames
                        | JobKind::FetchProviderModels
                        | JobKind::SaveProvider
                        | JobKind::SaveWebSearch
                        | JobKind::SaveMcpServer
                        | JobKind::LoadPromptHistory
                        | JobKind::RecordPromptHistory
                        | JobKind::ModelPreference => {
                            unreachable!("handled before the entry lookup")
                        }
                        JobKind::Materials | JobKind::AgentMaterials => {
                            entry.refreshing = false;
                            entry.requested_material_version = None;
                            entry.material_retry_after = Some(
                                tokio::time::Instant::now() + std::time::Duration::from_secs(1),
                            );
                            entry.notice = message.clone();
                        }
                        JobKind::HistoryRead => {
                            entry.history.cancel_read();
                            entry.notice = message.clone();
                        }
                        JobKind::ToolArtifacts
                        | JobKind::CancelAgentOperation
                        | JobKind::ReadClipboardImage => {
                            entry.notice = message.clone();
                        }
                        JobKind::Compact => {
                            clear_busy(entry, "compacting");
                            entry.requested_material_version = None;
                            entry.notice = message.clone();
                        }
                        JobKind::Wrapping => {
                            entry.wrapping = false;
                            entry.notice = message.clone();
                        }
                        JobKind::Repair(request) => {
                            clear_busy(entry, "repairing materials");
                            if entry.repair_job == Some(request) {
                                entry.repair_job = None;
                            }
                            if entry
                                .pending_repair_submit
                                .as_ref()
                                .is_some_and(|(id, _)| *id == request)
                            {
                                entry.pending_repair_submit = None;
                            }
                            panicked_repair = Some(request);
                            entry.notice = message.clone();
                        }
                        JobKind::Open => {
                            clear_busy(entry, "opening");
                            entry.notice = message.clone();
                        }
                        JobKind::TrustWorkspaceRules => {
                            clear_busy(entry, "trusting workspace rules");
                            entry.notice = message.clone();
                        }
                        JobKind::TrustWorkspaceAgents => {
                            clear_busy(entry, "trusting workspace agents");
                            entry.notice = message.clone();
                        }
                        JobKind::TrustWorkspaceMcp => {
                            clear_busy(entry, "trusting workspace MCP");
                            entry.notice = message.clone();
                        }
                        JobKind::TrustWorkspaceConfig => {
                            clear_busy(entry, "trusting workspace config");
                            entry.notice = message.clone();
                        }
                        JobKind::Close => {
                            clear_busy(entry, "closing");
                            panicked_close = true;
                            entry.notice = message.clone();
                        }
                        JobKind::Retry => {
                            clear_busy(entry, "retrying save");
                            entry.notice = message.clone();
                        }
                        JobKind::Export => {
                            clear_busy(entry, "exporting");
                            entry.notice = message.clone();
                        }
                        JobKind::ExportMarkdown => {
                            clear_busy(entry, "exporting markdown");
                            entry.notice = message.clone();
                        }
                        JobKind::Rename => {
                            entry.notice = message.clone();
                        }
                        JobKind::Fork => {
                            clear_busy(entry, "forking");
                            entry.notice = message.clone();
                        }
                        JobKind::Delete => {
                            clear_busy(entry, "deleting");
                            entry.notice = message.clone();
                        }
                        JobKind::Work => {
                            // The core work may still run; only the local
                            // observation adapter is gone.
                            entry.turn_in_flight = false;
                            if !entry.is_turn_running() {
                                entry.turn_started_at = None;
                            }
                            if !entry.queued_prompts.is_empty() {
                                entry.queue_paused = true;
                            }
                            entry.notice = message.clone();
                        }
                        JobKind::RunUserShell => {
                            entry.user_shell_running = None;
                            entry.user_shell_cancel = None;
                            entry.notice = message.clone();
                        }
                        JobKind::LoadRewindPoints(request) => {
                            if let Some(super::super::Panel::Rewind(panel)) = &mut self.panel
                                && panel.key == key
                                && panel.loading.is_some_and(|(pending, _)| pending == request)
                            {
                                panel.loading = None;
                                panel.error = Some(message);
                            }
                            return;
                        }
                        JobKind::LoadWorkspaceDiff => {
                            if entry.notice == "Loading workspace diff..." {
                                entry.notice.clear();
                            }
                            entry.notice = message.clone();
                        }
                        JobKind::RewindSession => {
                            clear_busy(entry, "rewinding");
                            entry.requested_material_version = None;
                            entry.notice = message.clone();
                        }
                        JobKind::ReconnectMcp | JobKind::ToggleMcp => {
                            entry.notice = message.clone();
                            if let Some(super::super::commands::Panel::Mcp(panel)) = &mut self.panel
                                && panel.session_key.as_ref() == Some(&key)
                            {
                                panel.busy = None;
                                panel.error = Some(message.clone());
                            }
                        }
                    }
                }
                self.refresh_viewport_height();
                if panicked_close && self.quitting {
                    self.quitting = false;
                    self.notice =
                        "Exit paused: a session close failed. Resolve it before quitting.".into();
                }
                if let Some(request) = panicked_repair
                    && let Some(super::super::Panel::Repair(panel)) = &mut self.panel
                    && panel.key == key
                    && panel.request == request
                {
                    panel.busy = false;
                    panel.lines = vec![message];
                } else if kind == JobKind::RewindSession
                    && let Some(super::super::Panel::Rewind(panel)) = &mut self.panel
                    && panel.key == key
                {
                    panel.busy = false;
                    panel.error = Some(message);
                }
            }
            _ => {}
        }
    }
}
