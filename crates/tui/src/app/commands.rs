use super::{App, Confirmation};
use crate::input;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use tars_core::application::ClosePolicy;

/// One flattened `(profile, model)` option shown in [`Panel::Models`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelChoice {
    pub(crate) profile_name: String,
    pub(crate) model_id: String,
    pub(crate) provider: tars_core::definition::Provider,
    pub(crate) is_default_in_profile: bool,
}

/// Presentation mode for [`Panel::Info`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InfoKind {
    Plain,
    Markdown,
    Tools(Vec<crate::transcript::ToolDetailMeta>),
}

pub(crate) enum Panel {
    Commands {
        query: String,
        selected: usize,
    },
    Sessions {
        query: String,
        selected: usize,
        current_workspace_only: bool,
    },
    Models {
        query: String,
        selected: usize,
    },
    Info {
        title: String,
        kind: InfoKind,
        lines: Vec<String>,
        scroll: usize,
    },
    Repair(Box<super::repair::RepairPanel>),
    Rewind(Box<super::rewind::RewindPanelState>),
    ModeSelect {
        selected: usize,
    },
    Agents {
        selected: usize,
    },
    Mcp(Box<super::mcp::McpPanelState>),
    Provider(Box<super::provider::ProviderWizardState>),
}

/// The `/status` line for the probed command sandbox, with its own vocabulary
/// and no UI reinterpretation.
pub(super) fn command_status_line(status: &tars_core::sandbox::SandboxStatus) -> String {
    format!("Commands: {status}")
}

pub(super) const DOCTOR_PANEL_TITLE: &str = "Doctor · environment & configuration check";
pub(crate) const TRUST_PANEL_TITLE: &str = "Workspace trust";
pub(crate) const KEYBOARD_SHORTCUTS_TITLE: &str = "Keyboard shortcuts · ? / Esc to close";

pub(crate) const COMMANDS: &[(&str, &str)] = &[
    (
        "new",
        "Start a fresh session keeping current model and settings",
    ),
    (
        "clear",
        "Start a fresh session keeping current model and settings",
    ),
    (
        "resume",
        "Resume a saved session by ID/prefix or open session picker",
    ),
    ("model", "Switch model or profile in the current session"),
    (
        "provider",
        "Add or update a model provider preset and API key",
    ),
    ("sessions", "Find and open a saved or active session"),
    ("find", "Search text in the current conversation (Ctrl-F)"),
    ("agents", "List session agents and switch transcript view"),
    (
        "mcp",
        "Inspect, reconnect, enable/disable, or configure MCP servers",
    ),
    ("queue", "Inspect, pop, or clear queued prompts"),
    ("image", "Attach, list, remove, or clear pending images"),
    ("rename", "Rename or clear the current session title"),
    ("fork", "Fork the current idle session into a new session"),
    (
        "edit",
        "Edit the current prompt draft in $VISUAL or $EDITOR",
    ),
    ("mode", "Show or change the permission mode"),
    (
        "effort",
        "Show or change reasoning effort: off | low | medium | high | xhigh | max | default",
    ),
    (
        "thinking",
        "Toggle expanded streaming reasoning preview: on | off",
    ),
    (
        "notify",
        "Configure terminal notifications: auto | osc9 | osc777 | bel | off",
    ),
    (
        "theme",
        "Show or switch color theme: auto | dark | light | high-contrast",
    ),
    (
        "rules",
        "Show active command rules or manage in-memory session rules",
    ),
    ("compact", "Replace the current context with a summary now"),
    (
        "auto_compact",
        "Show or change automatic compaction: on | off | PERCENT",
    ),
    ("summary", "Show the current context summary in full"),
    (
        "context",
        "Show token breakdown across prelude, tools, media and conversation",
    ),
    (
        "doctor",
        "Check configuration, credentials, storage, sandbox and tools",
    ),
    (
        "trust",
        "Show folder trust and workspace .tars trust status",
    ),
    (
        "init",
        "Analyze the workspace and create or update AGENTS.md",
    ),
    ("help", "Keyboard shortcuts and session behavior"),
    ("tools", "Expand recorded tool calls and complete results"),
    (
        "diff",
        "Show workspace changes from git or session checkpoints",
    ),
    (
        "rewind",
        "Rewind conversation and/or files to a turn checkpoint",
    ),
    (
        "repair",
        "Inspect incomplete tool exchanges before continuing",
    ),
    ("status", "Full session status, settings and error details"),
    ("open", "Open the current stored session"),
    ("cancel", "Interrupt the current work"),
    ("retry", "Retry the original blocked save"),
    ("export", "Export current materials for recovery"),
    (
        "export-md",
        "Export the current conversation to a Markdown file",
    ),
    (
        "copy",
        "Copy last assistant reply, fenced code block, or session ID",
    ),
    ("close", "Save and close the current session"),
    ("discard", "Confirm discarding local unsaved materials"),
    ("quit", "Save sessions and exit TARS"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SlashCommandKind {
    Builtin(usize),
    Custom {
        scope: tars_core::commands::CommandScope,
        body: String,
    },
    Skill {
        skill_name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SlashCommandItem {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) argument_hint: Option<String>,
    pub(crate) takes_args: bool,
    pub(crate) kind: SlashCommandKind,
}

#[allow(dead_code)]
pub(crate) fn matching_commands(query: &str) -> Vec<usize> {
    let clean = query.trim_start_matches('/').trim().to_lowercase();
    let word = clean.split_whitespace().next().unwrap_or("");
    let mut matches: Vec<usize> = COMMANDS
        .iter()
        .enumerate()
        .filter_map(|(i, (name, _))| {
            if name.contains(&clean) || (!word.is_empty() && *name == word) {
                Some(i)
            } else {
                None
            }
        })
        .collect();
    // One command name may contain another (`compact` / `auto_compact`); the
    // exact name must win so a typed argument cannot select the longer one.
    matches.sort_by_key(|&index| COMMANDS[index].0 != word);
    matches
}

impl App {
    pub(crate) fn matching_sessions(&self, query: &str) -> Vec<usize> {
        self.matching_sessions_filtered(query, false)
    }

    pub(crate) fn matching_sessions_filtered(
        &self,
        query: &str,
        current_workspace_only: bool,
    ) -> Vec<usize> {
        let query = query.to_lowercase();
        let ref_workspace = if current_workspace_only {
            self.active_or_cli_workspace()
        } else {
            None
        };
        let mut matches: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                let entry_ws = entry.effective_workspace_root();
                if let Some(ref target_ws) = ref_workspace
                    && !entry_ws
                        .as_deref()
                        .is_some_and(|ws| super::actions::workspaces_match(ws, target_ws))
                {
                    return None;
                }
                if query.is_empty() {
                    return Some(i);
                }
                let matches_id = entry.id().to_lowercase().contains(&query);
                let matches_title = entry
                    .title()
                    .map(|t| t.to_lowercase().contains(&query))
                    .unwrap_or(false);
                let matches_model = entry.model().to_lowercase().contains(&query);
                let matches_ws = entry_ws.is_some_and(|ws| {
                    ws.display().to_string().to_lowercase().contains(&query)
                        || crate::render::format_workspace_label(&ws, usize::MAX)
                            .to_lowercase()
                            .contains(&query)
                });
                (matches_id || matches_title || matches_model || matches_ws).then_some(i)
            })
            .collect();
        matches.sort_by(|&a, &b| {
            let entry_a = &self.entries[a];
            let entry_b = &self.entries[b];
            let a_open = entry_a.session.is_some();
            let b_open = entry_b.session.is_some();
            (!a_open, std::cmp::Reverse(entry_a.updated_at_ms()), a).cmp(&(
                !b_open,
                std::cmp::Reverse(entry_b.updated_at_ms()),
                b,
            ))
        });
        matches
    }
    pub(crate) fn matching_model_choices(&self, query: &str) -> Vec<ModelChoice> {
        let needle = query.trim().to_lowercase();
        let mut out = Vec::new();
        for profile in self.options.config.model_profiles().into_values() {
            for (idx, model_id) in profile.available_models().into_iter().enumerate() {
                let combined = format!("{}:{model_id}", profile.name).to_lowercase();
                let matches = needle.is_empty()
                    || profile.name.to_lowercase().contains(&needle)
                    || model_id.to_lowercase().contains(&needle)
                    || profile.provider.as_str().contains(&needle)
                    || combined.contains(&needle);
                if matches {
                    out.push(ModelChoice {
                        profile_name: profile.name.clone(),
                        model_id,
                        provider: profile.provider,
                        is_default_in_profile: idx == 0,
                    });
                }
            }
        }
        out
    }

    pub(crate) fn is_model_choice_active(&self, choice: &ModelChoice) -> bool {
        if let Some(entry) = self.entries.get(self.selected) {
            let eff_def = entry
                .session
                .as_ref()
                .map(|s| s.effective_definition().unwrap_or_else(|| s.definition()));
            let active_model = eff_def
                .as_ref()
                .map(|d| d.model.as_str())
                .unwrap_or_else(|| entry.model());
            let active_provider = eff_def.as_ref().map(|d| d.provider);
            let active_profile = entry
                .session
                .as_ref()
                .and_then(|s| s.active_profile())
                .or_else(|| entry.profile().map(str::to_owned));
            return match active_profile.as_deref() {
                Some(active_name) => {
                    active_name == choice.profile_name && active_model == choice.model_id.as_str()
                }
                None => {
                    active_model == choice.model_id.as_str()
                        && active_provider.is_none_or(|provider| provider == choice.provider)
                }
            };
        }
        let active_model = self.options.preset.as_ref().map(|p| p.model.as_str());
        let active_provider = self.options.preset.as_ref().map(|p| p.provider);
        let fallback_profile = self
            .options
            .profile
            .as_deref()
            .or_else(|| self.options.config.default_profile());
        match fallback_profile {
            Some(active_name) => {
                active_name == choice.profile_name && active_model == Some(choice.model_id.as_str())
            }
            None => {
                active_model == Some(choice.model_id.as_str())
                    && active_provider.is_none_or(|provider| provider == choice.provider)
            }
        }
    }

    pub(super) fn show_shortcuts_cheatsheet(&mut self) {
        self.at_popup = None;
        self.panel = Some(Panel::Info {
            title: KEYBOARD_SHORTCUTS_TITLE.into(),
            kind: InfoKind::Markdown,
            scroll: 0,
            lines: keyboard_shortcuts_lines(),
        });
    }

    pub(super) fn show_commands(&mut self) {
        self.refresh_custom_commands();
        self.at_popup = None;
        self.panel = Some(Panel::Commands {
            query: String::new(),
            selected: 0,
        });
    }

    pub(crate) fn refresh_custom_commands(&mut self) {
        let config_dir = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref())
            .and_then(|session| {
                session
                    .effective_definition()
                    .unwrap_or_else(|| session.definition())
                    .prelude
                    .config_dir
            })
            .or_else(|| {
                self.options
                    .config
                    .config_dir()
                    .map(std::path::Path::to_path_buf)
            });
        let workspace_root = self.active_or_cli_workspace();
        let workspace_trusted = workspace_root
            .as_deref()
            .is_some_and(|ws| self.is_workspace_trusted_cached(ws));
        self.custom_commands = tars_core::commands::CommandDiscovery::discover(
            config_dir.as_deref(),
            workspace_root.as_deref(),
            workspace_trusted,
        );
    }

    pub(super) fn is_workspace_trusted_cached(&self, ws: &std::path::Path) -> bool {
        self.trusted_workspace
            .as_ref()
            .is_some_and(|trusted| super::actions::workspaces_match(trusted, ws))
            || self
                .trusted_workspace_raw
                .as_ref()
                .is_some_and(|trusted| trusted == ws)
    }

    pub(crate) fn all_slash_command_items(&self) -> Vec<SlashCommandItem> {
        let mut items = Vec::with_capacity(COMMANDS.len() + self.custom_commands.commands.len());
        let mut seen = std::collections::HashSet::new();

        for (idx, &(name, desc)) in COMMANDS.iter().enumerate() {
            seen.insert(name.to_owned());
            items.push(SlashCommandItem {
                name: name.to_owned(),
                description: Some(desc.to_owned()),
                argument_hint: None,
                takes_args: input::slash_command_takes_args(name),
                kind: SlashCommandKind::Builtin(idx),
            });
        }

        for cmd in self.custom_commands.commands.values() {
            if !seen.insert(cmd.name.clone()) {
                // Built-in commands always win and cannot be shadowed or hijacked.
                continue;
            }
            let takes_args = cmd.argument_hint.is_some()
                || cmd.body.contains("$ARGUMENTS")
                || (1..=9).any(|n| cmd.body.contains(&format!("${n}")));
            items.push(SlashCommandItem {
                name: cmd.name.clone(),
                description: cmd.description.clone(),
                argument_hint: cmd.argument_hint.clone(),
                takes_args,
                kind: SlashCommandKind::Custom {
                    scope: cmd.scope,
                    body: cmd.body.clone(),
                },
            });
        }

        if let Some(session) = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref())
        {
            for skill in session.available_skills() {
                let name = format!("skill:{}", skill.name);
                if !seen.insert(name.clone()) {
                    continue;
                }
                items.push(SlashCommandItem {
                    name,
                    description: Some(skill.description),
                    argument_hint: None,
                    takes_args: false,
                    kind: SlashCommandKind::Skill {
                        skill_name: skill.name,
                    },
                });
            }
        }

        items
    }

    pub(crate) fn matching_slash_command_items(&self, query: &str) -> Vec<SlashCommandItem> {
        let clean = query.trim_start_matches('/').trim().to_lowercase();
        let word = clean.split_whitespace().next().unwrap_or("");
        let mut matches: Vec<SlashCommandItem> = self
            .all_slash_command_items()
            .into_iter()
            .filter(|item| item.name.contains(&clean) || (!word.is_empty() && item.name == word))
            .collect();
        matches.sort_by_key(|item| item.name != word);
        matches
    }
    pub(super) fn request_quit(&mut self) {
        let has_drafts = (self.entries.is_empty() && self.scratch_has_text_draft())
            || self.entries.iter().any(super::state::Entry::has_draft);
        let has_queue = self.entries.iter().any(|e| !e.queued_prompts.is_empty());
        if has_drafts || has_queue {
            self.confirmation = Some(Confirmation::Quit {
                has_drafts,
                has_queue,
            });
        } else {
            self.quitting = true;
        }
    }
    pub(super) fn request_close(&mut self) {
        if let Some(entry) = self.entries.get(self.selected)
            && (entry.has_draft() || !entry.queued_prompts.is_empty())
        {
            self.confirmation = Some(Confirmation::Close {
                has_draft: entry.has_draft(),
                has_queue: !entry.queued_prompts.is_empty(),
            });
        } else {
            self.close(self.selected, ClosePolicy::Save);
        }
    }
    pub(super) fn exact_command_index(clean: &str) -> Option<usize> {
        let word = clean.split_whitespace().next()?.to_lowercase();
        COMMANDS.iter().position(|(name, _)| *name == word)
    }
    pub(super) fn command(&mut self, index: usize, query: &str) {
        match COMMANDS[index].0 {
            "new" | "clear" => self.create_new_session(),
            "resume" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("resume").unwrap_or("").trim();
                self.resume_command(arg);
            }
            "provider" => self.open_provider_wizard(),
            "model" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("model").unwrap_or("").trim();
                self.model_command(arg);
            }
            "sessions" => {
                self.clear_session_overlays();
                self.pending_resume_selector = None;
                self.list();
                // The picker is ordered, so start on the current session's row.
                let selected = self
                    .matching_sessions("")
                    .iter()
                    .position(|&index| index == self.selected)
                    .unwrap_or(0);
                self.panel = Some(Panel::Sessions {
                    query: String::new(),
                    selected,
                    current_workspace_only: false,
                });
            }
            "find" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("find").unwrap_or("").trim();
                self.open_find((!arg.is_empty()).then_some(arg));
            }
            "agents" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("agents").unwrap_or("").trim();
                if arg.is_empty() {
                    if let Some(entry) = self.entries.get(self.selected)
                        && let Some(session) = &entry.session
                    {
                        let agents = session.list_agents();
                        let active_id = entry.viewed_agent_id.as_deref().unwrap_or(entry.id());
                        let selected = agents
                            .iter()
                            .position(|a| a.agent_id == active_id)
                            .unwrap_or(0);
                        self.panel = Some(Panel::Agents { selected });
                    } else {
                        self.notice = "Open a session first to list or switch agents".into();
                    }
                } else {
                    self.switch_agent_by_selector(arg);
                }
            }
            "queue" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("queue").unwrap_or("").trim();
                self.queue_command(arg);
            }
            "image" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("image").unwrap_or("").trim();
                self.image_command(arg);
            }
            "rename" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("rename").unwrap_or("").trim();
                self.rename_command(arg);
            }
            "fork" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("fork").unwrap_or("").trim();
                self.fork_command(arg);
            }
            "edit" => self.request_external_edit(),
            "mode" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = if let Some(rest) = clean.strip_prefix("mode") {
                    rest.trim()
                } else {
                    ""
                };
                if arg.is_empty() {
                    if let Some(entry) = self.entries.get(self.selected) {
                        if let Some(session) = &entry.session {
                            let current_mode = session
                                .permission_mode()
                                .map_or(tars_core::permission::PermissionMode::Ask, |(m, _)| m);
                            let selected_idx = match current_mode {
                                tars_core::permission::PermissionMode::ReadOnly => 0,
                                tars_core::permission::PermissionMode::Ask => 1,
                                tars_core::permission::PermissionMode::WorkspaceAccess => 2,
                                tars_core::permission::PermissionMode::FullAccess => 3,
                            };
                            self.panel = Some(Panel::ModeSelect {
                                selected: selected_idx,
                            });
                        } else {
                            self.notice =
                                "Open a session first to change its permission mode".into();
                        }
                    } else {
                        self.notice = "Open a session first to change its permission mode".into();
                    }
                } else {
                    match arg.parse::<tars_core::permission::PermissionMode>() {
                        Ok(mode) => {
                            self.apply_permission_mode(mode);
                        }
                        Err(err) => {
                            self.notice = err.to_string();
                        }
                    }
                }
            }
            "effort" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("effort").unwrap_or("").trim();
                self.effort_command(arg);
            }
            "thinking" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("thinking").unwrap_or("").trim();
                self.thinking_command(arg);
            }
            "notify" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("notify").unwrap_or("").trim();
                self.notify_command(arg);
            }
            "theme" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("theme").unwrap_or("").trim();
                self.theme_command(arg);
            }
            "rules" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("rules").unwrap_or("").trim();
                self.rules_command(arg);
            }
            "auto_compact" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("auto_compact").unwrap_or("").trim();
                self.auto_compact(arg);
            }
            "compact" => self.compact(),
            "summary" => self.show_summary(),
            "context" => self.show_context_breakdown(),
            "doctor" => self.run_doctor(),
            "trust" => self.show_trust_status(),
            "init" => self.run_init(),
            "help" => {
                self.panel = Some(Panel::Info {
                    title: "Keyboard shortcuts".into(),
                    kind: InfoKind::Markdown,
                    scroll: 0,
                    lines: keyboard_shortcuts_lines(),
                })
            }
            "tools" => self.show_tools(),
            "mcp" => self.open_mcp_panel(),
            "diff" => self.show_workspace_diff(),
            "rewind" => self.show_rewind(),
            "repair" => self.show_repair(),
            "status" => {
                let mut lines = vec![
                    format!(
                        "Config: {}",
                        self.options
                            .config_path
                            .as_ref()
                            .map(|p| crate::render::format_path_clean(p))
                            .unwrap_or_else(|| "none".into())
                    ),
                    format!(
                        "Store: {}",
                        crate::render::format_path_clean(&self.options.store)
                    ),
                    format!(
                        "Recovery exports: {}",
                        crate::render::format_path_clean(&self.options.recovery_dir)
                    ),
                ];
                if let Some(line) = self.search_status_line() {
                    lines.push(line);
                }
                if let Some(sandbox) = &self.sandbox {
                    lines.push(format!("Sandbox: {}", sandbox.detail));
                }
                if let Some(entry) = self.entries.get(self.selected) {
                    lines.extend([
                        format!("Session: {}", entry.id()),
                        format!("Model: {}", entry.model()),
                        format!(
                            "Prompt cache: {}",
                            if entry.prompt_cache() { "on" } else { "off" }
                        ),
                        format!(
                            "Code execution: {}",
                            match entry.code_execution() {
                                Some(ce) => format!(
                                    "on (timeout {}s, max_subcalls {}, max_concurrency {})",
                                    ce.timeout_secs, ce.max_subcalls, ce.max_concurrency
                                ),
                                None => "off".into(),
                            }
                        ),
                        format!("Last activity: {}", entry.execution),
                        format!("Session state: {}", format_status_label(&entry.status)),
                    ]);
                    if let Some(status) = entry
                        .session
                        .as_ref()
                        .and_then(|session| session.command_status())
                    {
                        lines.push(command_status_line(&status));
                    }
                    if let Some(capacity) = entry
                        .session
                        .as_ref()
                        .and_then(|session| session.work_capacity())
                    {
                        lines.push(format!(
                            "Retained works: {} / {}",
                            capacity.used, capacity.capacity
                        ));
                    }
                    if let Some(usage) = entry
                        .session
                        .as_ref()
                        .and_then(|session| session.session_usage())
                    {
                        lines.extend(tars_core::usage::session_usage_lines(&usage));
                    }
                    if let Some(session) = entry.session.as_ref() {
                        let effort_label = session
                            .reasoning_effort()
                            .map(|effort| tars_core::permission::escape_untrusted_text(&effort))
                            .unwrap_or_else(|| "Default".to_owned());
                        lines.push(format!("Reasoning effort: {effort_label}"));
                        let agents = session.list_agents();
                        let running_agents = agents
                            .iter()
                            .filter(|agent| agent.active_operation_id.is_some())
                            .count();
                        lines.push(format!(
                            "Agents: {} total ({} running)",
                            agents.len(),
                            running_agents
                        ));
                        lines.push(format!(
                            "Background tasks: {} running",
                            session.active_background_tasks()
                        ));
                        if let Some(viewed_id) = &entry.viewed_agent_id {
                            let label = entry
                                .viewed_agent_label
                                .as_deref()
                                .unwrap_or(viewed_id.as_str());
                            lines.push(format!(
                                "Viewing agent: {} ({})",
                                tars_core::permission::escape_untrusted_text(label),
                                tars_core::permission::escape_untrusted_text(viewed_id),
                            ));
                        }
                    }
                }
                self.panel = Some(Panel::Info {
                    title: "Session details".into(),
                    kind: InfoKind::Plain,
                    lines,
                    scroll: 0,
                });
            }
            "open" => self.open(),
            "cancel" => self.cancel(),
            "retry" => self.retry(),
            "export" => self.export(),
            "export-md" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("export-md").unwrap_or("").trim();
                self.export_markdown(arg);
            }
            "copy" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("copy").unwrap_or("").trim();
                self.copy_command(arg);
            }
            "close" => self.request_close(),
            "discard" => self.confirmation = Some(Confirmation::Discard),
            "quit" => self.request_quit(),
            _ => unreachable!("commands are a closed local set"),
        }
    }

    fn model_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            let choices = self.matching_model_choices("");
            if choices.is_empty() {
                if self.options.no_config {
                    self.notice =
                        "No model profiles configured (--no-config); omit --no-config or pass --config FILE"
                            .into();
                } else {
                    self.open_provider_wizard();
                }
            } else {
                let selected = choices
                    .iter()
                    .position(|choice| self.is_model_choice_active(choice))
                    .unwrap_or(0);
                self.panel = Some(Panel::Models {
                    query: String::new(),
                    selected,
                });
            }
            return;
        }

        let profiles = self.options.config.model_profiles();
        if profiles.contains_key(trimmed) {
            self.switch_profile_model(trimmed, None);
            return;
        }

        if let Some((lhs, rhs)) = trimmed.split_once(':')
            && let Some(profile) = profiles.get(lhs)
        {
            if rhs.is_empty() || rhs.chars().any(char::is_control) {
                self.notice = "Model identifier must not be blank".into();
                return;
            }
            let available = profile.available_models();
            if available.iter().any(|m| m == rhs) {
                self.switch_profile_model(lhs, Some(rhs));
            } else {
                let available_list = available
                    .iter()
                    .map(|m| crate::transcript::display_single_line(m))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.notice = format!(
                    "Model '{}' not configured on profile '{}' (available: {}; use /provider to add models)",
                    crate::transcript::display_single_line(rhs),
                    crate::transcript::display_single_line(lhs),
                    available_list,
                );
            }
            return;
        }

        let mut matches: Vec<(String, String)> = Vec::new();
        for profile in profiles.values() {
            for model in profile.available_models() {
                if model == trimmed {
                    matches.push((profile.name.clone(), model));
                }
            }
        }
        match matches.as_slice() {
            [(profile, model)] => self.switch_profile_model(profile, Some(model)),
            many if !many.is_empty() => {
                let candidates = many
                    .iter()
                    .map(|(profile, model)| {
                        format!(
                            "{}:{}",
                            crate::transcript::display_single_line(profile),
                            crate::transcript::display_single_line(model)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                self.notice = format!(
                    "Model '{}' matches multiple profiles ({candidates}); use /model <profile>:<model>",
                    crate::transcript::display_single_line(trimmed),
                );
                self.panel = Some(Panel::Models {
                    query: trimmed.to_owned(),
                    selected: 0,
                });
            }
            _ => {
                self.notice = format!(
                    "Model or profile '{}' not found; use /model or /provider",
                    crate::transcript::display_single_line(trimmed),
                );
            }
        }
    }

    fn queue_command(&mut self, arg: &str) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open or select a session first".into();
            return;
        };
        if arg.is_empty() || arg.eq_ignore_ascii_case("list") {
            let count = entry.queued_prompts.len();
            let mut lines = Vec::new();
            if count == 0 {
                lines.push("No queued prompts for this session.".into());
            } else {
                lines.push(if entry.queue_paused {
                    "Status: PAUSED (previous turn did not complete cleanly; /queue pop or /queue clear)"
                        .into()
                } else {
                    "Status: active (auto-sends FIFO after current turn completes cleanly)"
                        .into()
                });
                lines.push(String::new());
                for (idx, prompt) in entry.queued_prompts.iter().enumerate() {
                    let preview = crate::render::format_queued_prompt_preview(prompt, 160);
                    lines.push(format!("{}. {preview}", idx + 1));
                }
            }
            lines.push(String::new());
            lines.push("/queue list   Show queued prompts".into());
            lines.push("/queue pop    Move the next queued prompt into the editor".into());
            lines.push("/queue clear  Discard all queued prompts".into());
            self.panel = Some(Panel::Info {
                title: format!("Queued prompts ({count})"),
                kind: InfoKind::Plain,
                lines,
                scroll: 0,
            });
            return;
        }
        if arg.eq_ignore_ascii_case("pop") {
            if entry.has_draft() {
                entry.notice = "Editor has an unsubmitted draft; clear it before /queue pop".into();
                self.dirty = true;
                return;
            }
            if let Some(next) = entry.queued_prompts.pop_front() {
                if entry.pending_images.len() + next.images.len()
                    > tars_core::media::MAX_IMAGES_PER_MESSAGE
                {
                    entry.queued_prompts.push_front(next);
                    entry.notice = format!(
                        "Cannot pop queued prompt: exceeds max {} images per message",
                        tars_core::media::MAX_IMAGES_PER_MESSAGE
                    );
                    self.dirty = true;
                    return;
                }
                let restored_images = next.images.len();
                input::set_editor_text(&mut entry.editor, &next.text, false);
                entry.paste_store.clear();
                entry.pending_images.extend(next.images);
                entry.reset_history_cursor();
                if entry.queued_prompts.is_empty() {
                    entry.queue_paused = false;
                }
                let img_suffix = if restored_images > 0 {
                    format!(" with {restored_images} image(s)")
                } else {
                    String::new()
                };
                entry.notice = format!(
                    "Popped queued prompt{img_suffix} into editor ({} remaining)",
                    entry.queued_prompts.len()
                );
                self.refresh_viewport_height();
            } else {
                entry.notice = "Queue is empty".into();
            }
            self.dirty = true;
            return;
        }
        if arg.eq_ignore_ascii_case("clear") {
            let count = entry.queued_prompts.len();
            entry.queued_prompts.clear();
            entry.queue_paused = false;
            entry.notice = if count == 0 {
                "Queue is already empty".into()
            } else {
                format!("Cleared {count} queued prompt(s)")
            };
            self.dirty = true;
            return;
        }
        entry.notice = "Usage: /queue [list | pop | clear]".into();
        self.dirty = true;
    }

    pub(super) fn image_command(&mut self, arg: &str) -> bool {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open or select a session first".into();
            return false;
        };

        let trimmed = arg.trim();
        if trimmed.is_empty() {
            let count = entry.pending_images.len();
            let mut lines = Vec::new();
            if count == 0 {
                let msg = "No pending images attached (use /image <path> or paste an image path).";
                entry.notice = msg.into();
                lines.push(msg.into());
            } else {
                for (idx, img) in entry.pending_images.iter().enumerate() {
                    let name = img.name.as_deref().unwrap_or("image");
                    let escaped_name = tars_core::permission::escape_untrusted_text(name);
                    let size = crate::input::image::format_human_size(img.size_bytes);
                    lines.push(format!(
                        "{}. {escaped_name} ({}, {size})",
                        idx + 1,
                        img.media_type
                    ));
                }
            }
            lines.push(String::new());
            lines.push("/image <path>      Attach a local image".into());
            lines.push("/image remove <n>  Remove pending image #n".into());
            lines.push("/image clear       Clear all pending images".into());
            self.panel = Some(Panel::Info {
                title: format!("Pending images ({count})"),
                kind: InfoKind::Plain,
                lines,
                scroll: 0,
            });
            self.dirty = true;
            return true;
        }

        if entry.viewed_agent_id.is_some() {
            entry.notice =
                "Viewing child agent (read-only); run /agents main to manage images".into();
            self.dirty = true;
            return false;
        }
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation before managing images".into();
            self.dirty = true;
            return false;
        }

        if trimmed.eq_ignore_ascii_case("clear") {
            let count = entry.pending_images.len();
            entry.pending_images.clear();
            entry.notice = if count == 0 {
                "No pending images to clear".into()
            } else {
                format!("Cleared {count} pending image(s)")
            };
            self.refresh_viewport_height();
            self.dirty = true;
            return true;
        }

        let mut parts = trimmed.split_whitespace();
        if let Some(sub) = parts.next()
            && sub.eq_ignore_ascii_case("remove")
        {
            let index_arg = parts.next();
            let extra = parts.next();
            let one_based = index_arg.and_then(|raw| raw.parse::<usize>().ok());
            let removed = match (one_based, extra) {
                (Some(n), None) if n >= 1 => {
                    if n <= entry.pending_images.len() {
                        let img = entry.pending_images.remove(n - 1);
                        let label = img.name.as_deref().unwrap_or("image");
                        entry.notice = format!(
                            "Removed pending image #{n} ({}) ({} remaining)",
                            tars_core::permission::escape_untrusted_text(label),
                            entry.pending_images.len()
                        );
                        self.refresh_viewport_height();
                        true
                    } else {
                        entry.notice = format!(
                            "No pending image #{n} ({} attached)",
                            entry.pending_images.len()
                        );
                        false
                    }
                }
                _ => {
                    entry.notice = "Usage: /image remove <n> (1-based index)".into();
                    false
                }
            };
            self.dirty = true;
            return removed;
        }

        if entry.pending_images.len() >= tars_core::media::MAX_IMAGES_PER_MESSAGE {
            entry.notice = format!(
                "Cannot attach image: max {} images per message",
                tars_core::media::MAX_IMAGES_PER_MESSAGE
            );
            self.dirty = true;
            return false;
        }

        let workspace_root = entry.session.as_ref().and_then(|session| {
            session
                .effective_definition()
                .unwrap_or_else(|| session.definition())
                .workspace_root
        });
        let Some(parsed) = crate::input::image::parse_single_image_path(trimmed) else {
            entry.notice = "Usage: /image [<path> | remove <n> | clear]".into();
            self.dirty = true;
            return false;
        };
        let Some(resolved) =
            crate::input::image::resolve_local_path(&parsed, workspace_root.as_deref())
        else {
            entry.notice = format!(
                "Invalid image path: {}",
                tars_core::permission::escape_untrusted_text(&parsed)
            );
            self.dirty = true;
            return false;
        };

        match tars_core::media::prepare_image_from_path(&resolved) {
            Ok(prepared) => {
                let name = prepared.name.as_deref().unwrap_or("image");
                let escaped_name = tars_core::permission::escape_untrusted_text(name);
                let size = crate::input::image::format_human_size(prepared.size_bytes);
                let media_type = prepared.media_type;
                entry.pending_images.push(prepared);
                entry.notice = format!(
                    "Attached {escaped_name} ({media_type}, {size}) — {} pending",
                    entry.pending_images.len()
                );
                self.refresh_viewport_height();
                self.dirty = true;
                true
            }
            Err(error) => {
                entry.notice = format!(
                    "Failed to attach image: {}",
                    tars_core::permission::escape_untrusted_text(&error.to_string())
                );
                self.dirty = true;
                false
            }
        }
    }

    fn rules_command(&mut self, arg: &str) {
        let Some(session) = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.clone())
        else {
            self.notice = "Open a session first to inspect or manage command rules".into();
            return;
        };

        if arg.is_empty() || arg.eq_ignore_ascii_case("list") {
            let rules = session.command_rules_snapshot();
            let report = session.open_report();
            let ws_trusted = session.workspace_rules_trusted();

            let mut lines = Vec::new();
            let user_path_label = match &self.user_rules_path {
                Some(path) => {
                    tars_core::permission::escape_untrusted_text(&path.display().to_string())
                }
                None => "(disabled via --no-config)".into(),
            };
            lines.push(format!("User rules (read-only): {user_path_label}"));
            if rules.user_rules().is_empty() {
                lines.push("  (none)".into());
            } else {
                for rule in rules.user_rules() {
                    lines.push(format!("  - {}", format_rule_entry(rule)));
                }
            }

            lines.push(String::new());
            let ws_path_label = match &report.workspace_rules.file_path {
                Some(path) => {
                    tars_core::permission::escape_untrusted_text(&path.display().to_string())
                }
                None => "(no workspace)".into(),
            };
            let trust_label = if ws_trusted {
                "trusted"
            } else {
                "UNTRUSTED (allow rules ignored; deny/ask active)"
            };
            lines.push(format!("Workspace rules [{trust_label}]: {ws_path_label}"));
            if rules.workspace_rules().is_empty() {
                lines.push("  (none)".into());
            } else {
                for rule in rules.workspace_rules() {
                    lines.push(format!("  - {}", format_rule_entry(rule)));
                }
            }
            if !ws_trusted && !report.workspace_rules.allow_rules.is_empty() {
                lines.push(format!(
                    "  ({} untrusted allow rule(s) currently ignored)",
                    report.workspace_rules.allow_rules.len()
                ));
            }

            lines.push(String::new());
            lines.push("Session rules (in-memory only; cleared on close/reopen):".into());
            if rules.session_rules().is_empty() {
                lines.push("  (none)".into());
            } else {
                for (idx, rule) in rules.session_rules().iter().enumerate() {
                    lines.push(format!("  {}. {}", idx + 1, format_rule_entry(rule)));
                }
            }

            lines.push(String::new());
            lines.push(
                "Precedence: deny > ask > allow across all layers (workspace/session cannot override user deny/ask)."
                    .into(),
            );
            lines.push(
                "/rules remove <N> removes an in-memory session rule · /rules clear clears all session rules."
                    .into(),
            );
            lines.push(
                "User and workspace rules are managed by editing their TOML files directly (TARS never rewrites global rules)."
                    .into(),
            );

            self.panel = Some(Panel::Info {
                title: "Command permission rules".into(),
                kind: InfoKind::Plain,
                lines,
                scroll: 0,
            });
            return;
        }

        if arg.eq_ignore_ascii_case("clear") {
            match session.clear_session_rules() {
                Ok(0) => self.notice = "No in-memory session rules to clear".into(),
                Ok(count) => {
                    self.notice = format!("Cleared {count} in-memory session rule(s)");
                }
                Err(error) => {
                    self.notice = format!("Failed to clear session rules: {error}");
                }
            }
            self.dirty = true;
            return;
        }

        let mut parts = arg.split_whitespace();
        if let Some(sub) = parts.next()
            && sub.eq_ignore_ascii_case("remove")
        {
            let index_arg = parts.next();
            let extra = parts.next();
            let one_based = index_arg.and_then(|raw| raw.parse::<usize>().ok());
            match (one_based, extra) {
                (Some(n), None) if n >= 1 => match session.remove_session_rule(n - 1) {
                    Ok(true) => {
                        self.notice = format!("Removed in-memory session rule #{n}");
                    }
                    Ok(false) => {
                        self.notice = format!("No in-memory session rule #{n}");
                    }
                    Err(error) => {
                        self.notice = format!("Failed to remove session rule: {error}");
                    }
                },
                _ => {
                    self.notice = "Usage: /rules remove <N> (1-based session rule index)".into();
                }
            }
            self.dirty = true;
            return;
        }

        self.notice = "Usage: /rules [list | remove <N> | clear]".into();
        self.dirty = true;
    }

    fn effort_command(&mut self, arg: &str) {
        let Some(session) = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.clone())
        else {
            self.set_active_notice("Open a session first to inspect or change reasoning effort");
            return;
        };
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            let effective = session.reasoning_effort();
            let default_effort = session
                .effective_definition()
                .unwrap_or_else(|| session.definition())
                .reasoning_effort;
            let current_label = effective
                .as_deref()
                .map(tars_core::permission::escape_untrusted_text)
                .unwrap_or_else(|| "unset".to_owned());
            let source_note = if effective == default_effort {
                "default"
            } else {
                "override"
            };
            let mut choices = Vec::with_capacity(7);
            choices.push("off".to_owned());
            choices.extend(session.enabled_reasoning_efforts());
            choices.push("default".to_owned());
            let usage = choices.join(" | ");
            self.set_active_notice(format!(
                "Reasoning effort: {current_label} ({source_note}) · /effort {usage}"
            ));
            self.dirty = true;
            return;
        }
        let active_model = session
            .effective_definition()
            .unwrap_or_else(|| session.definition())
            .model;
        if trimmed.eq_ignore_ascii_case("default") {
            match session.set_reasoning_effort(None) {
                Ok(effective) => {
                    self.persist_model_reasoning_preference(active_model, effective);
                    self.clear_active_notice();
                }
                Err(error) => {
                    self.set_active_notice(format!("Failed to reset reasoning effort: {error}"));
                }
            }
            self.dirty = true;
            return;
        }
        match session.set_reasoning_effort(Some(trimmed.to_owned())) {
            Ok(effective) => {
                self.persist_model_reasoning_preference(active_model, effective);
                self.clear_active_notice();
            }
            Err(error) => {
                self.set_active_notice(format!("Failed to set reasoning effort: {error}"));
            }
        }
        self.dirty = true;
    }

    fn thinking_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        let next = if trimmed.is_empty() {
            !self.show_thinking
        } else if trimmed.eq_ignore_ascii_case("on") {
            true
        } else if trimmed.eq_ignore_ascii_case("off") {
            false
        } else {
            self.set_active_notice("Usage: /thinking [on | off]");
            self.dirty = true;
            return;
        };
        self.show_thinking = next;
        for entry in &mut self.entries {
            entry.preview.set_show_thinking(next);
        }
        let theme = self.theme();
        if let Some(entry) = self.entries.get_mut(self.selected)
            && self.view_width > 0
        {
            entry.live_view_width = self.view_width;
            entry.preview.layout_with_theme(self.view_width, &theme);
        }
        self.set_active_notice(if next {
            "Streaming thinking preview: expanded (on)"
        } else {
            "Streaming thinking preview: auto-collapse (off)"
        });
        self.dirty = true;
    }

    fn notify_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            let status = match self.notification_mode.resolve() {
                Some(protocol) => format!(
                    "{} ({})",
                    self.notification_mode.as_str(),
                    protocol.as_str()
                ),
                None => "off".to_owned(),
            };
            self.set_active_notice(format!(
                "Notifications: {status} · /notify auto | osc9 | osc777 | bel | off"
            ));
            self.dirty = true;
            return;
        }
        let Some(mode) = crate::terminal::NotificationMode::parse(trimmed) else {
            self.set_active_notice("Usage: /notify [auto | osc9 | osc777 | bel | off]");
            self.dirty = true;
            return;
        };
        self.notification_mode = mode;
        let msg = match mode.resolve() {
            Some(protocol) => {
                format!(
                    "Notifications set to {} ({})",
                    mode.as_str(),
                    protocol.as_str()
                )
            }
            None => "Notifications set to off".to_owned(),
        };
        self.set_active_notice(msg);
        self.dirty = true;
    }

    fn theme_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            let resolved = self.theme_mode.resolved_label(self.detected_terminal_dark);
            let label = if self.theme_mode == crate::render::theme::ThemeMode::Auto {
                format!("auto ({resolved})")
            } else {
                self.theme_mode.as_str().to_owned()
            };
            self.set_active_notice(format!(
                "Theme: {label} · /theme auto | dark | light | high-contrast"
            ));
            self.dirty = true;
            return;
        }
        let Some(mode) = crate::render::theme::ThemeMode::parse(trimmed) else {
            self.set_active_notice("Usage: /theme [auto | dark | light | high-contrast]");
            self.dirty = true;
            return;
        };
        self.theme_mode = mode;
        self.refresh_theme_caches();
        let resolved = mode.resolved_label(self.detected_terminal_dark);
        let msg = if mode == crate::render::theme::ThemeMode::Auto {
            format!("Theme set to auto ({resolved})")
        } else if mode == crate::render::theme::ThemeMode::Light && self.detected_terminal_dark {
            "Theme set to light (dark terminal detected; try /theme auto or /theme dark for contrast)"
                .to_owned()
        } else {
            format!("Theme set to {resolved}")
        };
        self.set_active_notice(msg);
        self.dirty = true;
    }

    pub(super) fn execute_slash_command_item(
        &mut self,
        item: &SlashCommandItem,
        raw_query: &str,
        clear_editor_on_submit: bool,
    ) {
        let clean = raw_query.trim_start_matches('/').trim();
        let raw_args = clean
            .split_once(char::is_whitespace)
            .map_or("", |(_, rest)| rest)
            .trim_start();
        match &item.kind {
            SlashCommandKind::Builtin(idx) => {
                self.command(*idx, clean);
            }
            SlashCommandKind::Custom { body, .. } => {
                let expanded = tars_core::commands::expand_command_template(body, raw_args);
                if expanded.trim().is_empty() {
                    if clear_editor_on_submit {
                        *self.active_editor_mut() = input::editor();
                        self.clear_active_paste_store();
                        if let Some(entry) = self.entries.get_mut(self.selected) {
                            entry.reset_history_cursor();
                        }
                    }
                    self.set_active_notice(format!(
                        "Custom command '/{}' expanded to an empty prompt.",
                        tars_core::permission::escape_untrusted_text(&item.name)
                    ));
                    return;
                }
                self.submit_expanded_prompt(expanded, clear_editor_on_submit);
            }
            SlashCommandKind::Skill { skill_name } => {
                let Some(prompt) = self.build_skill_command_prompt(skill_name, raw_args) else {
                    return;
                };
                self.submit_expanded_prompt(prompt, clear_editor_on_submit);
            }
        }
    }

    pub(super) fn build_skill_command_prompt(
        &mut self,
        skill_name: &str,
        raw_args: &str,
    ) -> Option<String> {
        let Some(session) = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref())
        else {
            self.set_active_notice("Open a session before running a skill command.");
            return None;
        };
        let skills = session.available_skills();
        if !skills.iter().any(|skill| skill.name == skill_name) {
            self.set_active_notice(format!(
                "Unknown skill '{}'.",
                tars_core::permission::escape_untrusted_text(skill_name)
            ));
            return None;
        }
        let args = raw_args.trim();
        Some(if args.is_empty() {
            format!(
                "Load and follow the `{skill_name}` skill using the `load_skill` tool (name: `{skill_name}`)."
            )
        } else {
            format!(
                "Load and follow the `{skill_name}` skill using the `load_skill` tool (name: `{skill_name}`).\n\nUser request:\n{args}"
            )
        })
    }
    /// `/auto_compact`: report the running settings, or change the switch or
    /// the trigger percentage. Only this session changes; shared TOML is never
    /// rewritten from here.
    fn auto_compact(&mut self, arg: &str) {
        let Some(session) = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.clone())
        else {
            self.notice = "Open a session first to change automatic compaction".into();
            return;
        };
        let Some(settings) = session.compaction_settings() else {
            self.notice =
                "This session does not keep compaction history; automatic compaction is unavailable"
                    .into();
            return;
        };
        let hint = if settings.context_window.is_none() {
            " · set `context_window` in the shared TOML profile or when creating the session"
        } else {
            ""
        };
        match arg {
            "" | "status" => {
                let usage = session.context_usage();
                self.panel = Some(Panel::Info {
                    title: "Automatic compaction".into(),
                    kind: InfoKind::Plain,
                    lines: auto_compact_lines(&settings, usage),
                    scroll: 0,
                });
            }
            "on" | "off" => {
                let enable = arg == "on";
                match session.set_auto_compact(enable) {
                    Ok(()) => {
                        self.notice = format!(
                            "Automatic compaction: {}{hint}",
                            if enable { "on" } else { "off" }
                        );
                    }
                    Err(error) => {
                        self.notice = format!("Failed to change automatic compaction: {error}");
                    }
                }
            }
            _ => match arg.parse::<u8>() {
                Ok(threshold) if (10..=95).contains(&threshold) => {
                    let result = session
                        .set_compact_threshold(threshold)
                        .and_then(|()| session.set_auto_compact(true));
                    match result {
                        Ok(()) => {
                            self.notice = format!("Automatic compaction: on at {threshold}%{hint}");
                        }
                        Err(error) => {
                            self.notice = format!("Failed to change automatic compaction: {error}");
                        }
                    }
                }
                _ => {
                    self.notice =
                        "Automatic compaction: use on, off, or a percentage between 10 and 95; settings unchanged"
                            .into();
                }
            },
        }
        self.dirty = true;
    }

    /// `/summary`: the current Context's summary block, full text.
    fn show_summary(&mut self) {
        let summary = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.transcript.summary.clone());
        let Some(summary) = summary else {
            self.notice = "No context summary in the current materials".into();
            return;
        };
        let lines = summary
            .lines()
            .map(|line| tars_core::permission::escape_untrusted_text(line).replace('\t', "    "))
            .collect();
        self.panel = Some(Panel::Info {
            title: "Context summary · full text".into(),
            kind: InfoKind::Markdown,
            lines,
            scroll: 0,
        });
    }

    fn show_context_breakdown(&mut self) {
        let Some(session) = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.clone())
        else {
            self.notice = "Open a session first to inspect context breakdown".into();
            return;
        };
        match session.context_breakdown() {
            Ok(breakdown) => {
                self.panel = Some(Panel::Info {
                    title: "Context breakdown".into(),
                    kind: InfoKind::Markdown,
                    lines: context_breakdown_lines(&breakdown),
                    scroll: 0,
                });
            }
            Err(tars_core::application::ApplicationError::Session(
                tars_core::session::SessionError::Busy { .. },
            )) => {
                self.notice = "Context breakdown is unavailable while a turn is running.".into();
            }
            Err(error) => {
                self.notice = format!("Failed to inspect context breakdown: {error}");
            }
        }
    }

    pub(super) fn show_tools(&mut self) {
        const TOOLS_PANEL_TITLE: &str = "Recorded tool materials · viewing never executes";
        let Some(entry) = self.entries.get(self.selected) else {
            self.panel = Some(Panel::Info {
                title: TOOLS_PANEL_TITLE.into(),
                kind: InfoKind::Tools(vec![crate::transcript::ToolDetailMeta::default()]),
                lines: vec![
                    "No committed tool materials. Returned pending results may not be committed."
                        .into(),
                ],
                scroll: 0,
            });
            return;
        };
        let has_spilled = entry.transcript.tool_artifacts.iter().any(Option::is_some);
        if !has_spilled {
            let mut lines = entry.transcript.tool_details.clone();
            let mut meta = entry.transcript.tool_detail_meta.clone();
            if lines.is_empty() {
                lines.push(
                    "No committed tool materials. Returned pending results may not be committed."
                        .into(),
                );
                meta.push(crate::transcript::ToolDetailMeta::default());
            }
            self.panel = Some(Panel::Info {
                title: TOOLS_PANEL_TITLE.into(),
                kind: InfoKind::Tools(meta),
                lines,
                scroll: 0,
            });
            return;
        }
        let Some(session) = entry.session.clone() else {
            let mut lines = Vec::with_capacity(entry.transcript.tool_details.len());
            let mut meta = Vec::with_capacity(entry.transcript.tool_details.len());
            for ((detail, detail_meta), artifact) in entry
                .transcript
                .tool_details
                .iter()
                .zip(entry.transcript.tool_detail_meta.iter())
                .zip(entry.transcript.tool_artifacts.iter())
            {
                match artifact {
                    Some(spilled) => {
                        let (text, item_meta) = build_spilled_tool_item(
                            spilled,
                            "Full artifact cannot be read (session is not open); showing model-facing preview:",
                            true,
                            None,
                        );
                        lines.push(text);
                        meta.push(item_meta);
                    }
                    None => {
                        lines.push(detail.clone());
                        meta.push(detail_meta.clone());
                    }
                }
            }
            self.panel = Some(Panel::Info {
                title: TOOLS_PANEL_TITLE.into(),
                kind: InfoKind::Tools(meta),
                lines,
                scroll: 0,
            });
            return;
        };

        let mut initial_lines = Vec::with_capacity(entry.transcript.tool_details.len());
        let mut initial_meta = Vec::with_capacity(entry.transcript.tool_details.len());
        for ((detail, detail_meta), artifact) in entry
            .transcript
            .tool_details
            .iter()
            .zip(entry.transcript.tool_detail_meta.iter())
            .zip(entry.transcript.tool_artifacts.iter())
        {
            match artifact {
                Some(spilled) => {
                    let artifact_id = crate::transcript::display_single_line(&spilled.artifact_id);
                    let (text, item_meta) = build_spilled_tool_item(
                        spilled,
                        &format!("Loading full output from {artifact_id}..."),
                        false,
                        None,
                    );
                    initial_lines.push(text);
                    initial_meta.push(item_meta);
                }
                None => {
                    initial_lines.push(detail.clone());
                    initial_meta.push(detail_meta.clone());
                }
            }
        }
        self.panel = Some(Panel::Info {
            title: TOOLS_PANEL_TITLE.into(),
            kind: InfoKind::Tools(initial_meta),
            lines: initial_lines,
            scroll: 0,
        });

        let key = entry.key.clone();
        let version = entry.material_version.clone();
        let transcript = entry.transcript.clone();
        self.spawn_job(Some(key.clone()), super::jobs::JobKind::ToolArtifacts, async move {
            let result = super::jobs::blocking(move || {
                let mut lines = Vec::with_capacity(transcript.tool_details.len());
                let mut meta = Vec::with_capacity(transcript.tool_details.len());
                let mut reads = 0usize;
                for ((detail, detail_meta), artifact) in transcript
                    .tool_details
                    .iter()
                    .zip(transcript.tool_detail_meta.iter())
                    .zip(transcript.tool_artifacts.iter())
                {
                    match artifact {
                        Some(spilled) => {
                            reads += 1;
                            let artifact_id =
                                crate::transcript::display_single_line(&spilled.artifact_id);
                            let model_note = if spilled.artifact_id.starts_with("artifact:") {
                                "Model sees spilled preview only"
                            } else {
                                "Model sees cleared preview only"
                            };
                            match session.read_artifact(&spilled.artifact_id) {
                                Ok(full_text) => {
                                    let (text, item_meta) = build_spilled_tool_item(
                                        spilled,
                                        &format!(
                                            "{model_note} · full output from {artifact_id} ({} bytes):",
                                            spilled.size_bytes
                                        ),
                                        false,
                                        Some(&full_text),
                                    );
                                    lines.push(text);
                                    meta.push(item_meta);
                                }
                                Err(error) => {
                                    let err = crate::transcript::display_single_line(&error.to_string());
                                    let (text, item_meta) = build_spilled_tool_item(
                                        spilled,
                                        &format!(
                                            "Full artifact cannot be read ({err}); showing model-facing preview:"
                                        ),
                                        true,
                                        None,
                                    );
                                    lines.push(text);
                                    meta.push(item_meta);
                                }
                            }
                        }
                        None => {
                            lines.push(detail.clone());
                            meta.push(detail_meta.clone());
                        }
                    }
                }
                (lines, meta, reads)
            })
            .await;
            let (lines, meta, reads) = match result {
                Ok(tuple) => tuple,
                Err(error) => {
                    let mut builder = crate::transcript::ToolDetailBuilder::new();
                    builder.push_note(
                        &format!(
                            "Failed to load tool artifacts: {}",
                            crate::transcript::display_single_line(&error.to_string())
                        ),
                        true,
                    );
                    let (text, item_meta) = builder.finish();
                    (vec![text], vec![item_meta], 0)
                }
            };
            super::jobs::Message::ToolArtifactsLoaded(key, version, lines, meta, reads)
        });
    }
    pub(super) fn panel_key(&mut self, key: KeyEvent) {
        if matches!(self.panel, Some(Panel::Repair(_))) {
            self.repair_key(key);
            return;
        }
        if matches!(self.panel, Some(Panel::Provider(_))) {
            self.provider_key(key);
            return;
        }
        if matches!(self.panel, Some(Panel::Rewind(_))) {
            self.rewind_key(key);
            return;
        }
        if matches!(self.panel, Some(Panel::Mcp(_))) {
            self.mcp_panel_key(key);
            return;
        }
        let Some(mut panel) = self.panel.take() else {
            return;
        };
        if key.code == KeyCode::Esc {
            if matches!(panel, Panel::Commands { .. }) {
                self.clear_unknown_command_notice();
            }
            return;
        }
        let (query, selected, current_workspace_only, commands) = match &mut panel {
            Panel::Repair(_) | Panel::Provider(_) | Panel::Rewind(_) | Panel::Mcp(_) => {
                unreachable!("repair, provider, rewind, and mcp keys handled separately")
            }
            Panel::ModeSelect { selected } => {
                const MODES: [tars_core::permission::PermissionMode; 4] = [
                    tars_core::permission::PermissionMode::ReadOnly,
                    tars_core::permission::PermissionMode::Ask,
                    tars_core::permission::PermissionMode::WorkspaceAccess,
                    tars_core::permission::PermissionMode::FullAccess,
                ];
                match key.code {
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(3),
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        let chosen = MODES[*selected];
                        self.panel = None;
                        self.apply_permission_mode(chosen);
                        return;
                    }
                    _ => {}
                }
                self.panel = Some(panel);
                return;
            }
            Panel::Agents { selected } => {
                let agents = self
                    .entries
                    .get(self.selected)
                    .and_then(|e| e.session.as_ref())
                    .map(|s| s.list_agents())
                    .unwrap_or_default();
                let max = agents.len().saturating_sub(1);
                *selected = (*selected).min(max);
                match key.code {
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(max),
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        if let Some(agent) = agents.get(*selected) {
                            let agent_id = agent.agent_id.clone();
                            self.panel = None;
                            self.switch_viewed_agent(&agent_id);
                            return;
                        }
                    }
                    KeyCode::Char('x' | 'X')
                        if key.kind == KeyEventKind::Press
                            && !key.modifiers.intersects(
                                crossterm::event::KeyModifiers::CONTROL
                                    | crossterm::event::KeyModifiers::ALT,
                            ) =>
                    {
                        if let Some(agent) = agents.get(*selected).cloned() {
                            let entry_id =
                                self.entries.get(self.selected).map(|e| e.id().to_owned());
                            if entry_id.as_deref() == Some(agent.agent_id.as_str()) {
                                self.panel = None;
                                self.cancel_or_report_idle(&agent.name);
                                return;
                            }
                            if let Some(op_id) = agent.active_operation_id.clone() {
                                if let Some(entry) = self.entries.get(self.selected)
                                    && let Some(session) = entry.session.clone()
                                {
                                    let key = entry.key.clone();
                                    let agent_name = agent.name.clone();
                                    if self.capacity() {
                                        self.spawn_job(
                                            Some(key.clone()),
                                            super::jobs::JobKind::CancelAgentOperation,
                                            async move {
                                                let result =
                                                    session.cancel_agent_operation(&op_id).await;
                                                super::jobs::Message::AgentOperationCancelled(
                                                    key, agent_name, result,
                                                )
                                            },
                                        );
                                    }
                                }
                            } else if let Some(entry) = self.entries.get_mut(self.selected) {
                                entry.notice = format!(
                                    "Agent {} has no running operation",
                                    tars_core::permission::escape_untrusted_text(&agent.name)
                                );
                            }
                        }
                    }
                    _ => {}
                }
                self.panel = Some(panel);
                return;
            }
            Panel::Commands { query, selected } => (query, selected, None, true),
            Panel::Sessions {
                query,
                selected,
                current_workspace_only,
            } => (query, selected, Some(current_workspace_only), false),
            Panel::Models { query, selected } => {
                let choices = self.matching_model_choices(query);
                let total = choices.len() + 1;
                *selected = (*selected).min(total.saturating_sub(1));
                match key.code {
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(total.saturating_sub(1)),
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        if let Some(choice) = choices.get(*selected) {
                            let profile = choice.profile_name.clone();
                            let model = choice.model_id.clone();
                            self.panel = None;
                            self.switch_profile_model(&profile, Some(&model));
                            return;
                        }
                        self.panel = None;
                        self.open_provider_wizard();
                        return;
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        *selected = 0;
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.intersects(
                            crossterm::event::KeyModifiers::CONTROL
                                | crossterm::event::KeyModifiers::ALT,
                        ) =>
                    {
                        query.push(c);
                        *selected = 0;
                    }
                    _ => {}
                }
                self.panel = Some(panel);
                return;
            }
            Panel::Info {
                title,
                kind,
                scroll,
                lines,
            } => {
                if title == KEYBOARD_SHORTCUTS_TITLE
                    && key.kind == KeyEventKind::Press
                    && !key.modifiers.intersects(
                        crossterm::event::KeyModifiers::CONTROL
                            | crossterm::event::KeyModifiers::ALT,
                    )
                    && matches!(key.code, KeyCode::Char('?' | ' ') | KeyCode::Enter)
                {
                    return;
                }
                let max = if title == KEYBOARD_SHORTCUTS_TITLE || title == "Keyboard shortcuts" {
                    crate::transcript::shortcuts_panel_row_count(
                        lines,
                        self.view_width,
                        &self.theme(),
                    )
                } else {
                    crate::transcript::info_panel_row_count(
                        kind,
                        lines,
                        self.view_width,
                        &self.theme(),
                    )
                }
                .saturating_sub(1);
                match key.code {
                    KeyCode::Down => *scroll = scroll.saturating_add(1).min(max),
                    KeyCode::PageDown => *scroll = scroll.saturating_add(5).min(max),
                    KeyCode::Up => *scroll = scroll.saturating_sub(1),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(5),
                    KeyCode::Enter => return,
                    _ => {}
                }
                self.panel = Some(panel);
                return;
            }
        };
        let filter_ws = current_workspace_only.as_deref().copied().unwrap_or(false);
        if commands {
            self.refresh_custom_commands();
        }
        let command_matches = if commands {
            self.matching_slash_command_items(query)
        } else {
            Vec::new()
        };
        let session_matches = if commands {
            Vec::new()
        } else {
            self.matching_sessions_filtered(query, filter_ws)
        };
        let match_count = if commands {
            command_matches.len()
        } else {
            session_matches.len()
        };
        *selected = (*selected).min(match_count.saturating_sub(1));
        match key.code {
            KeyCode::Tab
                if !commands && key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
            {
                if let Some(flag) = current_workspace_only {
                    if self.active_or_cli_workspace().is_some() {
                        *flag = !*flag;
                        *selected = 0;
                    } else {
                        *flag = false;
                        self.notice = "No active workspace to filter by".into();
                    }
                }
            }
            KeyCode::Tab
                if commands && key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
            {
                let workspace_root = self
                    .entries
                    .get(self.selected)
                    .and_then(|entry| entry.session.as_ref())
                    .and_then(|session| {
                        session
                            .effective_definition()
                            .unwrap_or_else(|| session.definition())
                            .workspace_root
                    });
                let clean = query.trim_start_matches('/');
                if !clean.chars().any(char::is_whitespace) {
                    let lower = clean.to_lowercase();
                    let all_items = self.all_slash_command_items();
                    let mut cmd_matches: Vec<&SlashCommandItem> = all_items
                        .iter()
                        .filter(|item| item.name.starts_with(&lower))
                        .collect();
                    if cmd_matches.is_empty() && !lower.is_empty() {
                        cmd_matches = all_items
                            .iter()
                            .filter(|item| item.name.contains(&lower))
                            .collect();
                    }
                    match cmd_matches.as_slice() {
                        [single] => {
                            *query = if single.takes_args {
                                format!("{} ", single.name)
                            } else {
                                single.name.clone()
                            };
                            *selected = 0;
                        }
                        many if many.len() > 1 => {
                            let names: Vec<&str> = many.iter().map(|c| c.name.as_str()).collect();
                            let lcp = longest_common_prefix(&names);
                            if lcp.len() > lower.len() {
                                *query = lcp;
                                *selected = 0;
                            }
                        }
                        _ => {}
                    }
                } else {
                    let profile_names = self.model_completion_candidates();
                    let agent_candidates = self.agent_completion_candidates();
                    let resume_ids = self.resume_completion_ids();
                    let effort_choices = self
                        .entries
                        .get(self.selected)
                        .and_then(|entry| entry.session.as_ref())
                        .map(|session| {
                            let mut choices = Vec::with_capacity(7);
                            choices.push("off".to_owned());
                            choices.extend(session.enabled_reasoning_efforts());
                            choices.push("default".to_owned());
                            choices
                        })
                        .unwrap_or_default();
                    let ctx = input::CompletionContext {
                        workspace_root: workspace_root.as_deref(),
                        profile_names: &profile_names,
                        slash_commands: &[],
                        agent_candidates: &agent_candidates,
                        resume_ids: &resume_ids,
                        effort_choices: &effort_choices,
                    };
                    if let Some((cmd, _, result)) = input::complete_slash_arg(clean, &ctx) {
                        apply_panel_subcommand_completion(
                            cmd,
                            result,
                            query,
                            selected,
                            self.entries.get_mut(self.selected),
                            &mut self.notice,
                        );
                    }
                }
            }
            KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Down => *selected = (*selected + 1).min(match_count.saturating_sub(1)),
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                if commands {
                    if let Some(item) = command_matches.get(*selected).cloned() {
                        let query_str = query.clone();
                        self.clear_unknown_command_notice();
                        self.panel = None;
                        self.execute_slash_command_item(&item, &query_str, false);
                        return;
                    }
                    let token = query
                        .trim_start_matches('/')
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    let msg = if token.is_empty() {
                        "No matching commands · type a command name or Esc to dismiss".to_owned()
                    } else {
                        format!(
                            "Unknown command '/{}' · edit query or Esc to dismiss",
                            tars_core::permission::escape_untrusted_text(token)
                        )
                    };
                    self.set_active_notice(msg);
                } else if let Some(&index) = session_matches.get(*selected) {
                    self.switch_or_open_entry(index);
                    return;
                }
            }
            KeyCode::Backspace => {
                if commands && query.is_empty() {
                    return;
                }
                query.pop();
                *selected = 0;
                if commands {
                    self.clear_unknown_command_notice();
                }
            }
            KeyCode::Delete
                if !commands
                    && key.kind == KeyEventKind::Press
                    && let Some(&index) = session_matches.get(*selected)
                    && self.request_delete_session_at(index) =>
            {
                return;
            }
            KeyCode::Char('d' | 'D')
                if !commands
                    && key.kind == KeyEventKind::Press
                    && key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL)
                    && !key.modifiers.contains(crossterm::event::KeyModifiers::ALT)
                    && let Some(&index) = session_matches.get(*selected)
                    && self.request_delete_session_at(index) =>
            {
                return;
            }
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::ALT,
                ) =>
            {
                query.push(c);
                *selected = 0;
                if commands {
                    self.clear_unknown_command_notice();
                }
            }
            _ => {}
        }
        self.panel = Some(panel);
    }

    fn clear_unknown_command_notice(&mut self) {
        let is_unknown = |notice: &str| {
            notice.starts_with("Unknown command '/") || notice.starts_with("No matching commands ·")
        };
        if let Some(entry) = self.entries.get_mut(self.selected)
            && is_unknown(&entry.notice)
        {
            entry.notice.clear();
        }
        if is_unknown(&self.notice) {
            self.notice.clear();
        }
    }

    fn request_delete_session_at(&mut self, index: usize) -> bool {
        let Some(entry) = self.entries.get(index) else {
            return false;
        };
        if entry.session.is_some()
            || entry.busy.is_some()
            || self.host.lookup(&entry.id().into()).is_some()
        {
            self.notice = "Close this session before deleting (/close)".into();
            return false;
        }
        let short = entry.id().get(..8).unwrap_or(entry.id());
        let label = match entry.title() {
            Some(title) => format!(
                "{} ({short})",
                tars_core::permission::escape_untrusted_text(&title)
            ),
            None => format!(
                "{} ({short})",
                tars_core::permission::escape_untrusted_text(entry.model())
            ),
        };
        let id = entry.id().to_owned();
        self.confirmation = Some(Confirmation::DeleteSession { id, label });
        true
    }
}

fn build_spilled_tool_item(
    spilled: &crate::transcript::SpilledToolDetail,
    status_note: &str,
    note_is_warning: bool,
    full_text: Option<&str>,
) -> (String, crate::transcript::ToolDetailMeta) {
    let artifact_id = crate::transcript::display_single_line(&spilled.artifact_id);
    let mut builder = crate::transcript::ToolDetailBuilder::new();
    builder.push_header(&format!(
        "Result for {} · {:?} · {artifact_id}",
        spilled.call_block_id.0, spilled.status
    ));
    builder.push_note(status_note, note_is_warning);
    if let Some(full_text) = full_text {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(full_text)
            && crate::transcript::has_non_empty_diff(&value)
        {
            let formatted = crate::transcript::format_tool_output_json(&value);
            builder.push_formatted_json(&formatted);
        } else {
            builder.push_plain(&crate::transcript::display(full_text));
        }
        builder.push_blank();
        builder.push_note("Model-facing preview:", false);
    }
    builder.push_formatted_json(&spilled.preview);
    builder.finish()
}

fn format_rule_entry(rule: &tars_core::permission::CommandRule) -> String {
    let decision = match rule.decision {
        tars_core::permission::RuleDecision::Allow => "allow",
        tars_core::permission::RuleDecision::Ask => "ask",
        tars_core::permission::RuleDecision::Deny => "deny",
    };
    let prefix = tars_core::permission::escape_untrusted_text(&rule.prefix.join(" "));
    if rule.outside_sandbox {
        format!("{decision}: {prefix} [outside_sandbox]")
    } else {
        format!("{decision}: {prefix}")
    }
}

/// Lines for the `/auto_compact` report: running switch, threshold, frozen
/// window and the current estimate, plus how to make automatic compaction
/// possible when the session has no window.
fn format_status_label(raw: &str) -> String {
    let format_save_part = |part: &str| -> String {
        let trimmed = part.trim();
        if let Some(rev) = trimmed.strip_prefix("saved r") {
            format!("Saved (rev {rev})")
        } else if trimmed == "unsaved" {
            "Unsaved".to_owned()
        } else if trimmed == "saving" {
            "Saving…".to_owned()
        } else if trimmed == "temporary" {
            "Temporary".to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    if let Some((left, right)) = raw.split_once('|') {
        format!("{} · {}", left.trim(), format_save_part(right))
    } else {
        format_save_part(raw)
    }
}

fn context_breakdown_lines(breakdown: &tars_core::compact::ContextBreakdown) -> Vec<String> {
    const BAR_WIDTH: u64 = 24;
    let total = breakdown.total_estimated_tokens;
    let mut lines = Vec::new();
    match breakdown.context_window.filter(|&w| w > 0) {
        Some(window) => {
            let clamped = total.min(window);
            let filled = usize::try_from(
                (u128::from(clamped) * u128::from(BAR_WIDTH) + u128::from(window) / 2)
                    / u128::from(window),
            )
            .unwrap_or(BAR_WIDTH as usize)
            .min(BAR_WIDTH as usize);
            let bar = format!(
                "{}{}",
                "█".repeat(filled),
                "░".repeat((BAR_WIDTH as usize) - filled)
            );
            let percent = (u128::from(total) * 100 + u128::from(window) / 2) / u128::from(window);
            let remaining = window.saturating_sub(total);
            lines.push(format!(
                "Window: [{bar}] {percent}% ({total} / {window} tokens, {remaining} remaining)  "
            ));
        }
        None => {
            lines.push("Context window: unknown (auto-compaction inactive)  ".to_owned());
            lines.push(format!("Total estimated: {total} tokens  "));
        }
    }
    let upstream = breakdown
        .upstream_prompt_tokens
        .map_or_else(|| "unknown".to_owned(), |tokens| format!("{tokens} tokens"));
    lines.push(format!(
        "Auto-compact: {} · threshold {}% · upstream prompt: {upstream}",
        if breakdown.auto_compact { "on" } else { "off" },
        breakdown.compact_threshold
    ));
    lines.push(String::new());
    lines.push("| Category | Tokens | Share |".to_owned());
    lines.push("| --- | ---: | ---: |".to_owned());
    let rows = [
        ("System prelude", breakdown.system_prelude_tokens),
        ("Instructions", breakdown.instructions_tokens),
        ("Skills & agents", breakdown.skills_agents_tokens),
        ("Environment", breakdown.env_tokens),
        ("Briefs", breakdown.briefs_tokens),
        ("Conversation", breakdown.conversation_tokens),
        ("Tools", breakdown.tool_tokens),
        ("Media", breakdown.media_tokens),
    ];
    for (name, tokens) in rows {
        let share = if total > 0 {
            (u128::from(tokens) * 100 + u128::from(total) / 2) / u128::from(total)
        } else {
            0
        };
        lines.push(format!("| {name} | {tokens} | {share}% |"));
    }
    lines.push(format!(
        "| Total (estimated) | {total} | {}% |",
        if total > 0 { 100 } else { 0 }
    ));
    lines
}

fn auto_compact_lines(
    settings: &tars_core::application::CompactionSettings,
    usage: Option<tars_core::application::ContextUsage>,
) -> Vec<String> {
    let mut lines = vec![
        format!(
            "Switch: {}",
            if settings.auto_compact { "on" } else { "off" }
        ),
        format!(
            "Threshold: {}% of the context window",
            settings.compact_threshold
        ),
        match settings.context_window {
            Some(window) => format!(
                "Context window: {window} tokens ({})",
                crate::app::history::window_label(window)
            ),
            None => "Context window: unknown".into(),
        },
        match usage {
            Some(usage) => format!(
                "Current estimate: {} tokens ({})",
                usage.estimate_tokens,
                crate::app::history::estimate_label(usage.estimate_tokens)
            ),
            None => "Current estimate: unavailable".into(),
        },
    ];
    if settings.context_window.is_none() {
        lines.push(String::new());
        lines.push("Automatic compaction does not run without a context window.".into());
        lines.push(
            "Set `context_window` in the shared TOML profile or when creating the session.".into(),
        );
    }
    lines.push(String::new());
    lines.push("/auto_compact on | off | PERCENT (10-95)".into());
    lines
}

fn keyboard_shortcuts_lines() -> Vec<String> {
    [
        "## Session & Models",
        "- `?` (empty draft) · `/help` — open keyboard shortcuts (`Esc` / `?` / `Enter` / `Space` closes)",
        "- `/new` / `F2`, `/clear` — start a fresh session keeping current model and settings",
        "- `/resume [selector]` · `/sessions` — open session picker (`Tab` workspace filter, `Ctrl-D`/`Del` delete)",
        "- `/model` · `/provider` — switch session model or open the 3-step provider wizard",
        "- `/rename <title>` · `/fork` — rename or fork the current idle session",
        "- `F3` · `F4` · `F5` · `/` · `Ctrl-P` — open sessions, next session, refresh, or open commands",
        "- `/theme [auto|dark|light|high-contrast]` — switch TUI color theme in memory",
        "",
        "## Editing & Input",
        "- `Enter` / `Ctrl-S` — send (or queue while running)",
        "- `Ctrl-J` / `Alt-Enter` — insert newline · `Ctrl-G` / `/edit` external editor",
        "- `Ctrl-V` / `Alt-V` — paste text or image from clipboard (terminal paste also works)",
        "- `↑` / `↓` · `Ctrl-R` — prompt history & reverse history search (`Ctrl-S` scope, `Esc` cancel)",
        "- `Ctrl-Z` / `Ctrl-Y` — undo or redo draft edits",
        "- `Tab` · `@` — complete `/command`, arguments, or `@workspace/path` files",
        "- `/image` · `/queue` — manage pending image attachments and queued prompts",
        "",
        "## Navigation & Search",
        "- `Ctrl-F` / `/find [query]` — search conversation (`Enter`/`n` next, `N` prev, `/` edit, `Esc` close)",
        "- `PgUp`/`PgDn` · `Alt-U/D` · `Alt/Shift-↑↓` — scroll conversation (mouse wheel also scrolls)",
        "- `◇ Thought` header — click to fold/unfold (wheel scrolls expanded body)",
        "- `Ctrl-Home` / `Ctrl-End` — jump to top / bottom (`Home`/`End` when empty)",
        "- `/export-md [path]` — export conversation to Markdown",
        "- `Mouse drag` · `/copy [code [N] | id]` — drag-select output or copy reply, code block, or session ID",
        "",
        "## Tools, Permissions & Agents",
        "- `1`/`y`/`Enter` · `2`/`s` · `3`/`w` · `n` · `r` — approval: allow, session, workspace, deny, deny with reason",
        "- `/mode [name]` · `Shift-Tab` · `/rules` — inspect or change permission mode and command rules",
        "- `Ctrl-O` / `F6` / `/tools` — expand recorded tool calls and complete results",
        "- `!` (empty draft) · `Ctrl-B` — workspace shell (`!` local silent, `!!` attach next turn, `Ctrl-B` background)",
        "- `/agents [name|id|main]` — list session agents (`x` cancels running, `Enter` switches view)",
        "- `/compact` · `/auto_compact` · `/summary` · `/context` — manage compaction and inspect token breakdown",
        "- `/diff` · `/rewind` — inspect workspace changes or rewind to a turn checkpoint",
        "- `/trust` · `/doctor` · `/init` · `F7` / `/repair` · `/status` — trust, diagnostics, status, and repair",
        "",
        "## Exit & Recovery",
        "- `Esc` · `Ctrl-C` — interrupt work, or save and exit when idle (1.5s grace after cancel)",
        "- `Ctrl-Q` / `/quit` · `Ctrl-W` / `/close` — save and quit or close session · `Ctrl-D` / `/discard` discard unsaved",
        "- `Ctrl-R` (save-blocked) / `/retry` · `Ctrl-E` / `/export` — retry blocked save or export recovery materials",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn apply_panel_subcommand_completion(
    cmd: &str,
    result: input::ModelArgCompletion,
    query: &mut String,
    selected: &mut usize,
    entry: Option<&mut super::state::Entry>,
    app_notice: &mut String,
) {
    let set_notice = |msg: String| {
        if let Some(entry) = entry {
            entry.notice = msg;
        } else {
            *app_notice = msg;
        }
    };
    match result {
        input::ModelArgCompletion::Modified {
            replacement,
            notice,
        } => {
            *query = format!("{cmd} {replacement}");
            *selected = 0;
            if let Some(msg) = notice {
                set_notice(msg);
            }
        }
        input::ModelArgCompletion::Notice(msg) => set_notice(msg),
        input::ModelArgCompletion::None => {}
    }
}

fn longest_common_prefix(items: &[&str]) -> String {
    let Some((first, rest)) = items.split_first() else {
        return String::new();
    };
    let mut prefix_end = first.len();
    for other in rest {
        let mut matched = 0;
        for (a, b) in first.chars().zip(other.chars()) {
            if a != b {
                break;
            }
            matched += a.len_utf8();
        }
        prefix_end = prefix_end.min(matched);
    }
    first[..prefix_end].to_owned()
}
