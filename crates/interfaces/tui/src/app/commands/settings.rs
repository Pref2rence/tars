use super::super::App;
use super::super::jobs;
use super::{InfoKind, Panel, SlashCommandItem, SlashCommandKind};
use crate::input;

use super::panel_keys::{
    auto_compact_lines, build_spilled_tool_item, context_breakdown_lines, format_rule_entry,
};

impl App {
    pub(super) fn rules_command(&mut self, arg: &str) {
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
                Some(path) => tars_governance::escape_untrusted_text(&path.display().to_string()),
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
                Some(path) => tars_governance::escape_untrusted_text(&path.display().to_string()),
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

    pub(super) fn effort_command(&mut self, arg: &str) {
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
            let mut choices = vec!["off".to_owned()];
            choices.extend(session.enabled_reasoning_efforts());
            choices.push("default".to_owned());
            let current = effective.unwrap_or_else(|| "default".to_owned());
            let selected = choices
                .iter()
                .position(|v| v == &current)
                .unwrap_or(choices.len() - 1);
            self.panel = Some(Panel::Effort {
                choices,
                selected,
                current,
            });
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

    pub(super) fn thinking_command(&mut self, arg: &str) {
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

    pub(super) fn notify_command(&mut self, arg: &str) {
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

    pub(super) fn theme_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            let resolved = self.theme_mode.resolved_label(self.detected_terminal_dark);
            let label = if self.theme_mode == crate::theme::ThemeMode::Auto {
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
        let Some(mode) = crate::theme::ThemeMode::parse(trimmed) else {
            self.set_active_notice("Usage: /theme [auto | dark | light | high-contrast]");
            self.dirty = true;
            return;
        };
        self.theme_mode = mode;
        self.refresh_theme_caches();
        let resolved = mode.resolved_label(self.detected_terminal_dark);
        let msg = if mode == crate::theme::ThemeMode::Auto {
            format!("Theme set to auto ({resolved})")
        } else if mode == crate::theme::ThemeMode::Light && self.detected_terminal_dark {
            "Theme set to light (dark terminal detected; try /theme auto or /theme dark for contrast)"
                .to_owned()
        } else {
            format!("Theme set to {resolved}")
        };
        self.set_active_notice(msg);
        self.dirty = true;
    }

    pub(in super::super) fn execute_slash_command_item(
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
                let expanded = tars_catalog::commands::expand_command_template(body, raw_args);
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
                        tars_governance::escape_untrusted_text(&item.name)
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

    pub(in super::super) fn build_skill_command_prompt(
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
                tars_governance::escape_untrusted_text(skill_name)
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
    pub(super) fn auto_compact(&mut self, arg: &str) {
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
    pub(super) fn show_summary(&mut self) {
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
            .map(|line| tars_governance::escape_untrusted_text(line).replace('\t', "    "))
            .collect();
        self.panel = Some(Panel::Info {
            title: "Context summary · full text".into(),
            kind: InfoKind::Markdown,
            lines,
            scroll: 0,
        });
    }

    pub(super) fn show_context_breakdown(&mut self) {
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
                    lines: {
                        let mut lines = context_breakdown_lines(&breakdown);
                        lines.push("## Context management".into());
                        lines.push("- `/context summary` — read the current summary".into());
                        lines.push(
                            "- `/context auto [on | off | PERCENT]` — automatic compaction".into(),
                        );
                        if let Some(settings) = session.compaction_settings() {
                            lines.extend(auto_compact_lines(&settings, session.context_usage()));
                        }
                        lines
                    },
                    scroll: 0,
                });
            }
            Err(tars_app::application::ApplicationError::Session(
                tars_execution::session::SessionError::Busy { .. },
            )) => {
                self.notice = "Context breakdown is unavailable while a turn is running.".into();
            }
            Err(error) => {
                self.notice = format!("Failed to inspect context breakdown: {error}");
            }
        }
    }

    pub(in super::super) fn show_tools(&mut self) {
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
        self.spawn_job(Some(key.clone()), jobs::JobKind::ToolArtifacts, async move {
            let result = jobs::blocking(move || {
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
            jobs::Message::ToolArtifactsLoaded(key, version, lines, meta, reads)
        });
    }
}
