use super::{App, Confirmation};
use crate::input;
use tars_app::application::ClosePolicy;

/// One flattened `(profile, model)` option shown in [`Panel::Models`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelChoice {
    pub(crate) profile_name: String,
    pub(crate) model_id: String,
    pub(crate) provider: tars_kernel::definition::Provider,
    pub(crate) is_default_in_profile: bool,
}

pub(crate) use crate::transcript::InfoKind;

mod preferences;
mod skills;
pub(crate) use preferences::ChoiceMenu;

pub(crate) enum Panel {
    Choices {
        menu: ChoiceMenu,
        selected: usize,
    },
    Commands {
        query: String,
        selected: usize,
    },
    Sessions {
        query: String,
        selected: usize,
        current_workspace_only: bool,
    },
    Skills {
        query: String,
        selected: usize,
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
    Effort {
        choices: Vec<String>,
        selected: usize,
        current: String,
    },
    ModeSelect {
        selected: usize,
    },
    Agents {
        selected: usize,
    },
    Mcp(Box<super::mcp::McpPanelState>),
    Provider(Box<super::provider::ProviderWizardState>),
    WebSearch(Box<super::web_search::WebSearchPanelState>),
}

impl Panel {
    pub(crate) fn picker_input(&self) -> Option<(&'static str, &str, &'static str)> {
        match self {
            Self::Choices { menu, .. } => Some((menu.command(), "", "")),
            Self::Skills { query, .. } => Some(("skills", query, "Search skills…")),
            Self::Models { query, .. } => Some(("model", query, "Search models…")),
            Self::Sessions { query, .. } => Some(("sessions", query, "Search sessions…")),
            Self::Provider(_) => Some(("provider", "", "")),
            Self::Agents { .. } => Some(("agents", "", "")),
            Self::Mcp(_) => Some(("mcp", "", "")),
            Self::WebSearch(_) => Some(("web_search", "", "")),
            Self::Rewind(_) => Some(("rewind", "", "")),
            Self::Repair(_) => Some(("repair", "", "")),
            Self::ModeSelect { .. } => Some(("mode", "", "")),
            Self::Effort { .. } => Some(("effort", "", "")),
            _ => None,
        }
    }
}

/// The `/status` line for the probed command sandbox, with its own vocabulary
/// and no UI reinterpretation.
pub(super) fn command_status_line(status: &tars_sandbox::SandboxStatus) -> String {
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
    ("model", "Switch model or configure providers"),
    (
        "provider",
        "Add or update a model provider preset and API key",
    ),
    ("sessions", "Browse sessions or resume by ID or prefix"),
    ("find", "Search text in the current conversation (Ctrl-F)"),
    (
        "skills",
        "Manage skills · add/remove <directory> · insert $reference",
    ),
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
        "web_search",
        "Configure search backend or toggle on | off | default",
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
    ("context", "Token usage, summary and automatic compaction"),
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
    ("settings", "Theme, notifications and thinking preview"),
    ("export", "Export Markdown or recovery materials"),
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
        scope: tars_catalog::commands::CommandScope,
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
                        || crate::text::format_workspace_label(&ws, usize::MAX)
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
            lines: panel_keys::keyboard_shortcuts_lines(),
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
        self.custom_commands = tars_catalog::commands::CommandDiscovery::discover(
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

    fn default_command_visible(&self, name: &str) -> bool {
        let entry = self.entries.get(self.selected);
        match name {
            "clear" | "resume" | "open" | "provider" | "summary" | "auto_compact" | "export-md"
            | "theme" | "notify" | "thinking" | "edit" | "help" | "image" | "queue" => false,
            "cancel" => entry.is_some_and(|e| e.is_turn_running()),
            "retry" | "discard" => entry.and_then(|e| e.session.as_ref()).is_some_and(|s| {
                matches!(
                    s.status().save,
                    tars_app::application::SaveStatus::SaveBlocked { .. }
                )
            }),
            "repair" => {
                entry.is_some_and(|e| e.pending_repair_submit.is_some() || e.repair_job.is_some())
            }
            _ => true,
        }
    }

    pub(crate) fn matching_slash_command_items(&self, query: &str) -> Vec<SlashCommandItem> {
        let clean = query.trim_start_matches('/').trim().to_lowercase();
        let word = clean.split_whitespace().next().unwrap_or("");
        let mut matches: Vec<SlashCommandItem> = self
            .all_slash_command_items()
            .into_iter()
            .filter(|item| {
                if matches!(item.kind, SlashCommandKind::Skill { .. }) {
                    return word.starts_with("skill:");
                }
                !clean.is_empty()
                    || !matches!(item.kind, SlashCommandKind::Builtin(_))
                    || self.default_command_visible(&item.name)
            })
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
}

mod dispatch;
mod panel_keys;
mod settings;
