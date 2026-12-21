use super::super::state::{App, Entry};
use super::{Message, command_sandbox_notice, opened_notice};

impl App {
    pub(super) fn complete_lifecycle(&mut self, message: super::Message) {
        match message {
            Message::Listed(generation, result) => {
                self.listing = false;
                let pending_resume = self.pending_resume_selector.take();
                let is_startup = std::mem::replace(&mut self.startup_action_pending, false);
                match result {
                    Err(error) => self.notice = error.to_string(),
                    Ok(mut listed) => {
                        listed.retain(|item| {
                            !self
                                .recently_deleted
                                .contains(item.conversation_id.as_str())
                        });
                        if generation == self.list_generation {
                            self.recently_deleted.clear();
                        }
                        for item in &listed {
                            let id = item.conversation_id.as_str().to_owned();
                            if let Some(existing) = self.entries.iter_mut().find(|e| e.id() == id) {
                                if let Ok(summary) = &item.record {
                                    let eff = summary.effective_definition();
                                    if existing.workspace_root.is_none() {
                                        existing.workspace_root = eff.workspace_root.clone();
                                    }
                                    if existing.session.is_none() {
                                        existing.model = eff.model;
                                        existing.profile = summary
                                            .model_override
                                            .as_ref()
                                            .and_then(|o| o.profile.clone());
                                        existing.prompt_cache = eff.prompt_cache;
                                        existing.code_execution = eff.code_execution;
                                        existing.title = summary.title.clone();
                                        if summary.updated_at_ms > 0 {
                                            existing.updated_at_ms = summary.updated_at_ms;
                                        }
                                    }
                                }
                                continue;
                            }
                            let (
                                model,
                                profile,
                                title,
                                updated_at_ms,
                                prompt_cache,
                                code_execution,
                                workspace_root,
                            ) = match &item.record {
                                Ok(summary) => {
                                    let eff = summary.effective_definition();
                                    (
                                        eff.model,
                                        summary
                                            .model_override
                                            .as_ref()
                                            .and_then(|o| o.profile.clone()),
                                        summary.title.clone(),
                                        summary.updated_at_ms,
                                        eff.prompt_cache,
                                        eff.code_execution,
                                        eff.workspace_root,
                                    )
                                }
                                Err(_) => {
                                    ("invalid record".into(), None, None, 0, true, None, None)
                                }
                            };
                            let mut entry = Entry::new(id, model);
                            entry.profile = profile;
                            entry.title = title;
                            if updated_at_ms > 0 {
                                entry.updated_at_ms = updated_at_ms;
                            }
                            entry.prompt_cache = prompt_cache;
                            entry.code_execution = code_execution;
                            entry.workspace_root = workspace_root;
                            entry.notice = match (&item.record, &item.active) {
                                (Err(error), _) => format!("Invalid record: {error}"),
                                (_, Err(error)) => format!("Lock status unavailable: {error}"),
                                (_, Ok(true)) => "Active in another process".into(),
                                _ => String::new(),
                            };
                            self.entries.push(entry);
                        }

                        let can_route_list = !self.quitting
                            && self.confirmation.is_none()
                            && self.folder_trust.is_none();

                        if !can_route_list {
                            // Never open sessions or install panels behind an active modal or shutdown.
                        } else if let Some(selector) = pending_resume {
                            match tars_app::application::resolve_session_selector_from_listings(
                                &selector, &listed,
                            ) {
                                Ok(id) => {
                                    if let Some(pos) =
                                        self.entries.iter().position(|e| e.id() == id.as_str())
                                    {
                                        self.switch_or_open_entry(pos);
                                    }
                                }
                                Err(err) => {
                                    self.notice =
                                        crate::transcript::display_single_line(&err.to_string());
                                    self.panel = Some(super::super::commands::Panel::Sessions {
                                        query: selector,
                                        selected: 0,
                                        current_workspace_only: false,
                                    });
                                }
                            }
                        } else if is_startup {
                            match self.options.startup_action.clone() {
                                crate::options::StartupAction::ContinueLatest => {
                                    match tars_app::application::resolve_session_selector_from_listings(
                                        "latest", &listed,
                                    ) {
                                        Ok(id) => {
                                            if let Some(pos) = self
                                                .entries
                                                .iter()
                                                .position(|e| e.id() == id.as_str())
                                            {
                                                self.switch_or_open_entry(pos);
                                            }
                                        }
                                        Err(
                                            tars_app::application::SessionSelectorError::NotFound {
                                                ..
                                            },
                                        ) => {
                                            self.notice =
                                                "No saved sessions to continue; use /new to start"
                                                    .into();
                                        }
                                        Err(err) => {
                                            self.notice =
                                                crate::transcript::display_single_line(
                                                    &err.to_string(),
                                                );
                                        }
                                    }
                                }
                                crate::options::StartupAction::Resume(selector) => {
                                    match tars_app::application::resolve_session_selector_from_listings(
                                        &selector, &listed,
                                    ) {
                                        Ok(id) => {
                                            if let Some(pos) = self
                                                .entries
                                                .iter()
                                                .position(|e| e.id() == id.as_str())
                                            {
                                                self.switch_or_open_entry(pos);
                                            }
                                        }
                                        Err(err) => {
                                            self.notice =
                                                crate::transcript::display_single_line(
                                                    &err.to_string(),
                                                );
                                            self.panel = Some(super::super::commands::Panel::Sessions {
                                                query: selector.trim().to_owned(),
                                                selected: 0,
                                                current_workspace_only: false,
                                            });
                                        }
                                    }
                                }
                                crate::options::StartupAction::OpenSessionPicker => {
                                    let selected = self
                                        .matching_sessions("")
                                        .iter()
                                        .position(|&index| index == self.selected)
                                        .unwrap_or(0);
                                    self.panel = Some(super::super::commands::Panel::Sessions {
                                        query: String::new(),
                                        selected,
                                        current_workspace_only: false,
                                    });
                                }
                                crate::options::StartupAction::Default => {
                                    if !self
                                        .entries
                                        .iter()
                                        .any(|e| e.session.is_some() || e.busy.is_some())
                                    {
                                        if self.options.check_folder_trust
                                            && self.panel.is_none()
                                            && self.folder_trust.is_none()
                                            && self.confirmation.is_none()
                                            && !self.quitting
                                            && let Some(workspace) = self.startup_workspace_root()
                                        {
                                            self.check_folder_trust(workspace);
                                        } else {
                                            self.finish_startup_after_trust(None);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Message::ListedWithPreferences(_, _, _) => {
                unreachable!("ListedWithPreferences unwrapped before dispatch")
            }
            Message::Opened(key, result) => {
                let now = self.clock.now();
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    match result {
                        Ok(session) => {
                            entry.turn_in_flight = false;
                            entry.turn_started_at =
                                session.status().active_work.as_ref().map(|_| now);
                            entry.approvals_rx = Some(session.connect_approvals());
                            entry.clarifications_rx = Some(session.connect_clarifications());
                            entry.session_events_rx = Some(session.subscribe_events());
                            entry.active_bg_count = session.active_background_tasks();
                            entry.viewed_agent_id = None;
                            entry.viewed_agent_label = None;
                            entry.viewed_agent_dirty = false;
                            entry.approval_queue.clear();
                            entry.approval_reason = None;
                            entry.approval_scroll = 0;
                            entry.clear_clarifications(Some("session reopened"));
                            let def = session
                                .effective_definition()
                                .unwrap_or_else(|| session.definition());
                            let prior_profile = entry.profile.take();
                            let active_profile = session.active_profile();
                            entry.model = def.model.clone();
                            entry.title = session.title();
                            entry.updated_at_ms = session.updated_at_ms();
                            entry.prompt_cache = def.prompt_cache;
                            entry.code_execution = def.code_execution;
                            entry.workspace_root = def.workspace_root.clone();
                            let report = session.open_report();
                            entry.workspace_rules_trust =
                                super::super::state::WorkspaceRulesTrustPrompt::from_report(
                                    &report.workspace_rules,
                                );
                            entry.workspace_agents_trust =
                                super::super::state::WorkspaceAgentsTrustPrompt::from_report(
                                    &report.workspace_agents,
                                );
                            entry.workspace_mcp_trust =
                                super::super::state::WorkspaceMcpTrustPrompt::from_open(
                                    &report.workspace_mcp,
                                    session.pending_workspace_mcp_trust().as_ref(),
                                );
                            entry.workspace_config_trust =
                                super::super::state::WorkspaceConfigTrustPrompt::from_report(
                                    &report.workspace_config,
                                );
                            let mcp_status = session.mcp_status();
                            entry.mcp_servers = mcp_status.clone();
                            let mcp_clean = mcp_status
                                .iter()
                                .all(|server| server.ready && server.skipped_tools.is_empty());
                            let is_new_create = entry.prepared.is_some();
                            let command_notice = session
                                .command_status()
                                .and_then(|status| command_sandbox_notice(status.is_available()));
                            entry.notice = if is_new_create
                                && !report.permission_downgraded
                                && command_notice.is_none()
                                && mcp_clean
                            {
                                "Ready · new session".into()
                            } else {
                                opened_notice(
                                    &mcp_status,
                                    report.permission_downgraded,
                                    command_notice,
                                )
                            };
                            entry.session = Some(session);
                            entry.prepared = None;
                            let opened_ws = entry.workspace_root.clone();
                            let resolved_profile = active_profile
                                .or_else(|| {
                                    prior_profile
                                        .filter(|name| self.profile_matches_definition(name, &def))
                                })
                                .or_else(|| self.unambiguous_profile_for_definition(&def));
                            if let Some(entry) = self.entry_mut(&key) {
                                entry.profile = resolved_profile;
                            }
                            self.refresh_size_flags();
                            self.refresh_custom_commands();
                            if let Some(ws) = opened_ws {
                                self.refresh_folder_trust_cache(ws);
                            }
                            self.load_prompt_history();
                            self.update_workspace_trust_guard();
                        }
                        Err(error) => {
                            entry.notice =
                                format!("Open failed: {error}; F3 retries the same operation")
                        }
                    }
                }
            }
            Message::WorkspaceRulesTrusted(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("trusting workspace rules") {
                        entry.clear_busy();
                    }
                    entry.notice = match result {
                        Ok(count) => {
                            format!("Trusted workspace rules; {count} allow rule(s) active")
                        }
                        Err(error) => format!("Failed to trust workspace rules: {error}"),
                    };
                }
            }
            Message::WorkspaceAgentsTrusted(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("trusting workspace agents") {
                        entry.clear_busy();
                    }
                    entry.notice = match result {
                        Ok(count) => {
                            format!("Trusted workspace agents; {count} preset(s) active")
                        }
                        Err(error) => format!("Failed to trust workspace agents: {error}"),
                    };
                }
            }
            Message::WorkspaceMcpTrusted(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("trusting workspace MCP") {
                        entry.clear_busy();
                    }
                    match result {
                        Ok((merged, all_statuses)) => {
                            entry.mcp_servers = all_statuses;
                            let ready = merged.iter().filter(|s| s.ready).count();
                            let failed = merged.len().saturating_sub(ready);
                            entry.notice = if merged.is_empty() {
                                "Trusted workspace .tars/mcp.json".into()
                            } else if failed == 0 {
                                format!("Trusted workspace MCP; {ready} server(s) ready")
                            } else {
                                format!(
                                    "Trusted workspace MCP; {ready} server(s) ready, {failed} unavailable"
                                )
                            };
                        }
                        Err(error) => {
                            entry.notice = format!("Failed to trust workspace MCP: {error}");
                        }
                    }
                }
            }
            Message::WorkspaceConfigTrusted(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("trusting workspace config") {
                        entry.clear_busy();
                    }
                    entry.notice = match result {
                        Ok(true) => {
                            "Trusted workspace .tars/workspace.toml (applies to new sessions)"
                                .into()
                        }
                        Ok(false) => "Workspace .tars/workspace.toml already trusted".into(),
                        Err(error) => {
                            format!("Failed to trust workspace config: {error}")
                        }
                    };
                }
            }
            _ => {}
        }
    }
}
