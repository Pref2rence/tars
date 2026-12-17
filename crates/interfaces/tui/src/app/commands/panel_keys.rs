use super::super::{App, Confirmation};
use super::super::{jobs, state};
use super::{KEYBOARD_SHORTCUTS_TITLE, Panel, SlashCommandItem};
use crate::input;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};

impl App {
    pub(in super::super) fn panel_key(&mut self, key: KeyEvent) {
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
        if matches!(self.panel, Some(Panel::WebSearch(_))) {
            self.web_search_panel_key(key);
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
            Panel::Repair(_)
            | Panel::Provider(_)
            | Panel::Rewind(_)
            | Panel::Mcp(_)
            | Panel::WebSearch(_) => {
                unreachable!(
                    "repair, provider, rewind, mcp, and web_search keys handled separately"
                )
            }
            Panel::Choices { menu, selected } => {
                match key.code {
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(menu.labels().len() - 1),
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        self.choose(*menu, *selected);
                        return;
                    }
                    _ => {}
                }
                self.panel = Some(panel);
                return;
            }
            Panel::Effort {
                choices, selected, ..
            } => {
                match key.code {
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(choices.len() - 1),
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        self.effort_command(&choices[*selected]);
                        return;
                    }
                    _ => {}
                }
                self.panel = Some(panel);
                return;
            }
            Panel::ModeSelect { selected } => {
                const MODES: [tars_governance::PermissionMode; 4] = [
                    tars_governance::PermissionMode::ReadOnly,
                    tars_governance::PermissionMode::Ask,
                    tars_governance::PermissionMode::WorkspaceAccess,
                    tars_governance::PermissionMode::FullAccess,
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
                                            jobs::JobKind::CancelAgentOperation,
                                            async move {
                                                let result =
                                                    session.cancel_agent_operation(&op_id).await;
                                                jobs::Message::AgentOperationCancelled(
                                                    key, agent_name, result,
                                                )
                                            },
                                        );
                                    }
                                }
                            } else if let Some(entry) = self.entries.get_mut(self.selected) {
                                entry.notice = format!(
                                    "Agent {} has no running operation",
                                    tars_governance::escape_untrusted_text(&agent.name)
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
            Panel::Skills { query, selected } => {
                self.skill_key(query, selected, key);
                return;
            }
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
                        if matches!(self.panel, Some(Panel::Provider(_))) {
                            self.picker_parents.push(panel);
                        }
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
                        self.picker_parents.clear();
                        self.execute_slash_command_item(&item, &query_str, false);
                        // Browsing a suggestion has a parent; a fully typed command is direct.
                        if !query_str
                            .trim_start_matches('/')
                            .split_whitespace()
                            .next()
                            .is_some_and(|word| word.eq_ignore_ascii_case(&item.name))
                            && self.panel.is_some()
                        {
                            self.picker_parents.push(panel);
                        }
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
                            tars_governance::escape_untrusted_text(token)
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

    pub(in super::super) fn clear_unknown_command_notice(&mut self) {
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
                tars_governance::escape_untrusted_text(&title)
            ),
            None => format!(
                "{} ({short})",
                tars_governance::escape_untrusted_text(entry.model())
            ),
        };
        let id = entry.id().to_owned();
        self.confirmation = Some(Confirmation::DeleteSession { id, label });
        true
    }
}

pub(super) fn build_spilled_tool_item(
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

pub(super) fn format_rule_entry(rule: &tars_governance::CommandRule) -> String {
    let decision = match rule.decision {
        tars_governance::RuleDecision::Allow => "allow",
        tars_governance::RuleDecision::Ask => "ask",
        tars_governance::RuleDecision::Deny => "deny",
    };
    let prefix = tars_governance::escape_untrusted_text(&rule.prefix.join(" "));
    if rule.outside_sandbox {
        format!("{decision}: {prefix} [outside_sandbox]")
    } else {
        format!("{decision}: {prefix}")
    }
}

/// Lines for the `/auto_compact` report: running switch, threshold, frozen
/// window and the current estimate, plus how to make automatic compaction
/// possible when the session has no window.
pub(super) fn format_status_label(raw: &str) -> String {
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

pub(super) fn context_breakdown_lines(
    breakdown: &tars_context::compact::ContextBreakdown,
) -> Vec<String> {
    const BAR_WIDTH: u64 = 24;
    let estimate = breakdown.estimate_tokens;
    let byte_total = breakdown.total_estimated_tokens;
    let mut lines = Vec::new();
    match breakdown.context_window.filter(|&w| w > 0) {
        Some(window) => {
            let clamped = estimate.min(window);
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
            let percent =
                (u128::from(estimate) * 100 + u128::from(window) / 2) / u128::from(window);
            let remaining = window.saturating_sub(estimate);
            lines.push(format!(
                "Window: [{bar}] {percent}% ({estimate} / {window} tokens, {remaining} remaining)  "
            ));
        }
        None => {
            lines.push("Context window: unknown (auto-compaction inactive)  ".to_owned());
        }
    }
    let source = if breakdown.upstream_prompt_tokens.is_some() {
        "upstream prompt + material added since"
    } else {
        "byte estimate; no upstream usage recorded"
    };
    lines.push(format!("Estimate: {estimate} tokens ({source})  "));
    let upstream = breakdown
        .upstream_prompt_tokens
        .map_or_else(|| "unknown".to_owned(), |tokens| format!("{tokens} tokens"));
    lines.push(format!(
        "Auto-compact: {} · threshold {}% · upstream prompt: {upstream}",
        if breakdown.auto_compact { "on" } else { "off" },
        breakdown.compact_threshold
    ));
    lines.push(String::new());
    lines.push(format!(
        "Byte breakdown (1 token ≈ 3 bytes; shares of {byte_total} tokens):"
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
        let share = if byte_total > 0 {
            (u128::from(tokens) * 100 + u128::from(byte_total) / 2) / u128::from(byte_total)
        } else {
            0
        };
        lines.push(format!("| {name} | {tokens} | {share}% |"));
    }
    lines.push(format!(
        "| Total (byte estimate) | {byte_total} | {}% |",
        if byte_total > 0 { 100 } else { 0 }
    ));
    lines
}

pub(super) fn auto_compact_lines(
    settings: &tars_app::application::CompactionSettings,
    usage: Option<tars_app::application::ContextUsage>,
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

pub(super) fn keyboard_shortcuts_lines() -> Vec<String> {
    [
        "## Session & Models",
        "- `?` (empty draft) · `/help` — open keyboard shortcuts (`Esc` / `?` / `Enter` / `Space` closes)",
        "- `/new` / `F2`, `/clear` — start a fresh session keeping current model and settings",
        "- `/sessions [selector]` — open session picker (`Tab` workspace filter, `Ctrl-D`/`Del` delete)",
        "- `/model` · `/provider` — switch session model or open the 4-step provider wizard",
        "- `/rename <title>` · `/fork` — rename or fork the current idle session",
        "- `F3` · `F4` · `F5` · `/` · `Ctrl-P` — open sessions, next session, refresh, or open commands",
        "- `/settings` — theme, notifications and thinking preview",
        "",
        "## Editing & Input",
        "- `Enter` / `Ctrl-S` — send (or queue while running)",
        "- `Ctrl-J` / `Alt-Enter` — insert newline · `Ctrl-G` / `/edit` external editor",
        "- `Ctrl-V` / `Alt-V` — paste text or image from clipboard (terminal paste also works)",
        "- `↑` / `↓` · `Ctrl-R` — prompt history & reverse history search (`Ctrl-S` scope, `Esc` cancel)",
        "- `Ctrl-Z` / `Ctrl-Y` — undo or redo draft edits",
        "- `Tab` · `@` — complete `/command`, arguments, or `@workspace/path` files",
        "- `/skills` · `$name` — browse by source or insert a skill into the draft",
        "- `@image` — Enter attaches the selected image, Tab inserts its path",
        "- `/image` · `/queue` — manage pending image attachments and queued prompts",
        "",
        "## Navigation & Search",
        "- `Ctrl-F` / `/find [query]` — search conversation (`Enter`/`n` next, `N` prev, `/` edit, `Esc` close)",
        "- `PgUp`/`PgDn` · `Alt-U/D` · `Alt/Shift-↑↓` — scroll conversation (mouse wheel also scrolls)",
        "- `◇ Thought` header — click to fold/unfold (wheel scrolls expanded body)",
        "- `Ctrl-Home` / `Ctrl-End` — jump to top / bottom (`Home`/`End` when empty)",
        "- `/export md [path]` — export conversation to Markdown",
        "- `Mouse drag` · `/copy [code [N] | id]` — drag-select output or copy reply, code block, or session ID",
        "",
        "## Tools, Permissions & Agents",
        "- `1`/`y`/`Enter` · `2`/`s` · `3`/`w` · `n` · `r` — approval: allow, session, workspace, deny, deny with reason",
        "- `/mode [name]` · `Shift-Tab` · `/rules` — inspect or change permission mode and command rules",
        "- `Ctrl-O` / `F6` / `/tools` — expand recorded tool calls and complete results",
        "- `!` (empty draft) · `Ctrl-B` — workspace shell (`!` local silent, `!!` attach next turn, `Ctrl-B` background)",
        "- `/agents [name|id|main]` — list session agents (`x` cancels running, `Enter` switches view)",
        "- `/compact` · `/context [auto | summary]` — manage compaction and inspect token breakdown",
        "- `/diff` · `/rewind` — inspect workspace changes or rewind to a turn checkpoint",
        "- `/trust` · `/doctor` · `/init` · `F7` / `/repair` · `/status` — trust, diagnostics, status, and repair",
        "",
        "## Exit & Recovery",
        "- `Esc` · `Ctrl-C` — interrupt work, or save and exit when idle (1.5s grace after cancel)",
        "- `Ctrl-Q` / `/quit` · `Ctrl-W` / `/close` — save and quit or close session · `Ctrl-D` / `/discard` discard unsaved",
        "- `Ctrl-R` (save-blocked) / `/retry` · `Ctrl-E` / `/export recovery` — retry blocked save or export recovery materials",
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
    entry: Option<&mut state::Entry>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use tars_context::compact::ContextBreakdown;

    fn sample(estimate_tokens: u64, upstream_prompt_tokens: Option<u64>) -> ContextBreakdown {
        ContextBreakdown {
            system_prelude_tokens: 100,
            instructions_tokens: 50,
            skills_agents_tokens: 25,
            env_tokens: 25,
            briefs_tokens: 0,
            conversation_tokens: 200,
            tool_tokens: 50,
            media_tokens: 0,
            total_estimated_tokens: 450,
            estimate_tokens,
            upstream_prompt_tokens,
            context_window: Some(1_000),
            auto_compact: true,
            compact_threshold: 70,
        }
    }

    #[test]
    fn context_window_bar_uses_anchored_estimate_not_byte_total() {
        let joined = context_breakdown_lines(&sample(200, Some(180))).join("\n");
        assert!(
            joined.contains("20% (200 / 1000 tokens, 800 remaining)"),
            "{joined}"
        );
        assert!(
            joined.contains("Estimate: 200 tokens (upstream prompt + material added since)"),
            "{joined}"
        );
        assert!(joined.contains("upstream prompt: 180 tokens"), "{joined}");
        assert!(
            joined.contains("| Total (byte estimate) | 450 | 100% |"),
            "{joined}"
        );
    }

    #[test]
    fn context_window_bar_falls_back_to_byte_estimate_without_usage() {
        let joined = context_breakdown_lines(&sample(450, None)).join("\n");
        assert!(
            joined.contains("45% (450 / 1000 tokens, 550 remaining)"),
            "{joined}"
        );
        assert!(
            joined.contains("Estimate: 450 tokens (byte estimate; no upstream usage recorded)"),
            "{joined}"
        );
        assert!(joined.contains("upstream prompt: unknown"), "{joined}");
    }

    #[test]
    fn context_window_unknown_still_reports_estimate() {
        let mut breakdown = sample(450, None);
        breakdown.context_window = None;
        let joined = context_breakdown_lines(&breakdown).join("\n");
        assert!(
            joined.contains("Context window: unknown (auto-compaction inactive)"),
            "{joined}"
        );
        assert!(
            joined.contains("Estimate: 450 tokens (byte estimate; no upstream usage recorded)"),
            "{joined}"
        );
    }
}
