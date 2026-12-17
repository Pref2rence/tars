use super::super::{App, Confirmation};
use super::{COMMANDS, InfoKind, Panel, command_status_line};
use crate::input;

use super::panel_keys::{format_status_label, keyboard_shortcuts_lines};

fn args(query: &str) -> &str {
    query
        .trim()
        .split_once(char::is_whitespace)
        .map_or("", |(_, arg)| arg.trim())
}

impl App {
    pub(in super::super) fn command(&mut self, index: usize, query: &str) {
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
            "sessions" => self.resume_command(args(query)),
            "settings" => self.open_choices(super::ChoiceMenu::Settings),
            "find" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("find").unwrap_or("").trim();
                self.open_find((!arg.is_empty()).then_some(arg));
            }
            "skills" => self.skills_command(args(query)),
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
                                .map_or(tars_governance::PermissionMode::Ask, |(m, _)| m);
                            let selected_idx = match current_mode {
                                tars_governance::PermissionMode::ReadOnly => 0,
                                tars_governance::PermissionMode::Ask => 1,
                                tars_governance::PermissionMode::WorkspaceAccess => 2,
                                tars_governance::PermissionMode::FullAccess => 3,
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
                    match arg.parse::<tars_governance::PermissionMode>() {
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
            "web_search" => {
                let clean = query.trim_start_matches('/').trim();
                let arg = clean.strip_prefix("web_search").unwrap_or("").trim();
                self.web_search_command(arg);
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
            "context" => match args(query) {
                "" => self.show_context_breakdown(),
                "summary" => self.show_summary(),
                "auto" => self.auto_compact(""),
                v if v.starts_with("auto ") => self.auto_compact(v[5..].trim()),
                _ => {
                    self.set_active_notice("Usage: /context [summary | auto [on | off | PERCENT]]")
                }
            },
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
                            .map(|p| crate::text::format_path_clean(p))
                            .unwrap_or_else(|| "none".into())
                    ),
                    format!(
                        "Store: {}",
                        crate::text::format_path_clean(&self.options.store)
                    ),
                    format!(
                        "Recovery exports: {}",
                        crate::text::format_path_clean(&self.options.recovery_dir)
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
                        format!("Web search: {}", self.web_search_status_for_entry(entry)),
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
                        lines.extend(tars_execution::usage::session_usage_lines(&usage));
                    }
                    if let Some(session) = entry.session.as_ref() {
                        let effort_label = session
                            .reasoning_effort()
                            .map(|effort| tars_governance::escape_untrusted_text(&effort))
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
                                tars_governance::escape_untrusted_text(label),
                                tars_governance::escape_untrusted_text(viewed_id),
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
            "export" => match args(query) {
                "" => self.open_choices(super::ChoiceMenu::Export),
                "recovery" => self.export(),
                "md" => self.export_markdown(""),
                v if v.starts_with("md ") => self.export_markdown(v[3..].trim()),
                _ => self.set_active_notice("Usage: /export [md [path] | recovery]"),
            },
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
                    let preview = crate::app::layout::format_queued_prompt_preview(prompt, 160);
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
                    > tars_context::media::MAX_IMAGES_PER_MESSAGE
                {
                    entry.queued_prompts.push_front(next);
                    entry.notice = format!(
                        "Cannot pop queued prompt: exceeds max {} images per message",
                        tars_context::media::MAX_IMAGES_PER_MESSAGE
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

    pub(in super::super) fn image_command(&mut self, arg: &str) -> bool {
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
                    let escaped_name = tars_governance::escape_untrusted_text(name);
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
                            tars_governance::escape_untrusted_text(label),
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

        if entry.pending_images.len() >= tars_context::media::MAX_IMAGES_PER_MESSAGE {
            entry.notice = format!(
                "Cannot attach image: max {} images per message",
                tars_context::media::MAX_IMAGES_PER_MESSAGE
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
                tars_governance::escape_untrusted_text(&parsed)
            );
            self.dirty = true;
            return false;
        };

        match tars_context::media::prepare_image_from_path(&resolved) {
            Ok(prepared) => {
                let name = prepared.name.as_deref().unwrap_or("image");
                let escaped_name = tars_governance::escape_untrusted_text(name);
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
                    tars_governance::escape_untrusted_text(&error.to_string())
                );
                self.dirty = true;
                false
            }
        }
    }
}
