use super::theme::{SPINNER_FRAMES, Theme};
use crate::app::{
    App, AtPopupState, McpAddField, McpDetailLineKind, McpPanelState, Panel, RewindPanelState,
    RewindStep, SlashCommandKind,
    provider::{ModelFetchStatus, ProviderFieldKind, ProviderWizardState, ProviderWizardStep},
};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

fn list_highlight_style(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.accent)
        .bg(theme.surface)
        .add_modifier(Modifier::BOLD)
}

pub(super) fn approval_hint_text(
    subject: &tars_core::permission::ApprovalSubject,
    reason_open: bool,
    width: u16,
) -> &'static str {
    let compact = width < 48;
    if reason_open {
        return if compact {
            "Enter deny · Esc back"
        } else {
            "Enter deny with reason · Esc back to options"
        };
    }
    match subject {
        tars_core::permission::ApprovalSubject::Command {
            suggested_prefixes,
            can_save_workspace_rule,
            ..
        } if !suggested_prefixes.is_empty() && *can_save_workspace_rule => {
            if compact {
                "1/y 2/s 3/w · n · r · Esc"
            } else {
                "1/y/Enter allow once · 2/s allow for session · 3/w always in workspace · n deny · r deny with reason\nEsc cancel turn · Shift-Tab mode · ↑↓ PgUp PgDn scroll"
            }
        }
        tars_core::permission::ApprovalSubject::Command {
            suggested_prefixes, ..
        } if !suggested_prefixes.is_empty() => {
            if compact {
                "1/y 2/s · n · r · Esc"
            } else {
                "1/y/Enter allow once · 2/s allow for session · n deny · r deny with reason\nEsc cancel turn · Shift-Tab mode · ↑↓ PgUp PgDn scroll"
            }
        }
        _ => {
            if compact {
                "y/Enter · n · r · Esc"
            } else {
                "Enter / y allow · n deny · r deny with reason\nEsc cancel turn · Shift-Tab mode · ↑↓ PgUp PgDn scroll"
            }
        }
    }
}

pub(super) fn approval_hint_rows(
    subject: &tars_core::permission::ApprovalSubject,
    reason_open: bool,
    width: u16,
) -> u16 {
    wrapped_hint_rows(approval_hint_text(subject, reason_open, width), width)
}

fn popup_overflow_title(
    selected: usize,
    total: usize,
    visible: usize,
    width: u16,
) -> Option<Line<'static>> {
    if total <= visible || visible == 0 {
        return None;
    }
    let pos = selected.min(total - 1) + 1;
    let hidden = total - visible;
    let text = if width >= 46 {
        format!(" {pos}/{total} · +{hidden} more ")
    } else {
        format!(" {pos}/{total} ")
    };
    Some(Line::from(text).alignment(Alignment::Right))
}

pub(super) fn commands_popup(
    frame: &mut Frame<'_>,
    app: &App,
    query: &str,
    selected: usize,
    show_header: bool,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let matches = app.matching_slash_command_items(query);
    let list_area = if show_header && area.height >= 2 {
        let title = if area.width < 66 {
            " Commands "
        } else {
            " Commands · ↑↓ select · Tab complete · Enter run · Esc close "
        };
        let mut block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(theme.muted))
            .title(Span::styled(title, Style::default().fg(theme.muted)));
        let visible_rows = usize::from(area.height.saturating_sub(1));
        if let Some(overflow) =
            popup_overflow_title(selected, matches.len(), visible_rows, area.width)
        {
            block = block.title(overflow.style(Style::default().fg(theme.accent)));
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if matches.is_empty() {
        let active_notice = app
            .entries
            .get(app.selected)
            .map(|entry| entry.notice.as_str())
            .filter(|notice| !notice.is_empty())
            .unwrap_or(app.notice.as_str());
        let (text, style) = if active_notice.starts_with("Unknown command ") {
            (active_notice, Style::default().fg(theme.warn))
        } else {
            (
                "No matching commands · Esc closes",
                Style::default().fg(theme.muted),
            )
        };
        frame.render_widget(
            Paragraph::new(text).wrap(Wrap { trim: false }).style(style),
            list_area,
        );
        return;
    }
    let max_item_width = usize::from(list_area.width).saturating_sub(2);
    let format_cmd_prefix = |item: &crate::app::SlashCommandItem| -> String {
        match &item.kind {
            SlashCommandKind::Builtin(_) => format!("/{}", item.name),
            SlashCommandKind::Custom { .. } => {
                let escaped_name = tars_core::permission::escape_untrusted_text(&item.name);
                let hint = item
                    .argument_hint
                    .as_deref()
                    .map(|h| format!(" {}", tars_core::permission::escape_untrusted_text(h)))
                    .unwrap_or_default();
                format!("/{escaped_name}{hint}")
            }
            SlashCommandKind::Skill { .. } => {
                let escaped_name = tars_core::permission::escape_untrusted_text(&item.name);
                format!("/{escaped_name}")
            }
        }
    };
    let name_col_width = matches
        .iter()
        .map(|item| format_cmd_prefix(item).width())
        .max()
        .unwrap_or(14)
        .clamp(14, 24);
    let items: Vec<_> = matches
        .iter()
        .map(|item| {
            let prefix = format_cmd_prefix(item);
            let pad = name_col_width
                .saturating_sub(prefix.width())
                .saturating_add(2);
            let label = format!("{prefix}{}", " ".repeat(pad));
            let detail = match &item.kind {
                SlashCommandKind::Builtin(_) => item.description.clone().unwrap_or_default(),
                SlashCommandKind::Custom { scope, .. } => {
                    let scope_tag = match scope {
                        tars_core::commands::CommandScope::User => "[user]",
                        tars_core::commands::CommandScope::Workspace => "[workspace]",
                    };
                    let desc = item
                        .description
                        .as_deref()
                        .map(tars_core::permission::escape_untrusted_text)
                        .unwrap_or_default();
                    if desc.is_empty() {
                        scope_tag.to_owned()
                    } else {
                        format!("{scope_tag} {desc}")
                    }
                }
                SlashCommandKind::Skill { .. } => {
                    let desc = item
                        .description
                        .as_deref()
                        .map(tars_core::permission::escape_untrusted_text)
                        .unwrap_or_default();
                    if desc.is_empty() {
                        "[skill]".to_owned()
                    } else {
                        format!("[skill] {desc}")
                    }
                }
            };
            let mut spans = vec![
                Span::raw(label),
                Span::styled(detail, Style::default().fg(theme.muted)),
            ];
            spans = super::surface::truncate_spans_display_width(spans, max_item_width, theme);
            ListItem::new(Line::from(spans))
        })
        .collect();
    let mut state = ListState::default().with_selected(Some(selected.min(items.len() - 1)));
    frame.render_stateful_widget(
        List::new(items)
            .highlight_symbol("❯ ")
            .highlight_style(list_highlight_style(theme)),
        list_area,
        &mut state,
    );
}

pub(super) fn at_popup(
    frame: &mut Frame<'_>,
    popup: &AtPopupState,
    show_header: bool,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let list_area = if show_header && area.height >= 2 {
        let title = if area.width < 58 {
            " Files "
        } else {
            " Files · ↑↓ select · Tab/Enter insert · Esc close "
        };
        let mut block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(theme.muted))
            .title(Span::styled(title, Style::default().fg(theme.muted)));
        let visible_rows = usize::from(area.height.saturating_sub(1));
        if let Some(overflow) = popup_overflow_title(
            popup.selected,
            popup.candidates.len(),
            visible_rows,
            area.width,
        ) {
            block = block.title(overflow.style(Style::default().fg(theme.accent)));
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if popup.candidates.is_empty() {
        frame.render_widget(
            Paragraph::new("No matching workspace files")
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(theme.muted)),
            list_area,
        );
        return;
    }
    let max_item_width = usize::from(list_area.width).saturating_sub(2);
    let items: Vec<_> = popup
        .candidates
        .iter()
        .map(|candidate| {
            let escaped = crate::transcript::display_single_line(&candidate.relative_path);
            let span = if candidate.is_dir {
                Span::styled(format!("{escaped}/"), Style::default().fg(theme.accent))
            } else {
                Span::raw(escaped)
            };
            let spans =
                super::surface::truncate_spans_display_width(vec![span], max_item_width, theme);
            ListItem::new(Line::from(spans))
        })
        .collect();
    let mut state = ListState::default().with_selected(Some(popup.selected.min(items.len() - 1)));
    frame.render_stateful_widget(
        List::new(items)
            .highlight_symbol("❯ ")
            .highlight_style(list_highlight_style(theme)),
        list_area,
        &mut state,
    );
}

fn render_panel_header(frame: &mut Frame<'_>, title: Line<'static>, area: Rect, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let header_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: 1,
    };
    frame.render_widget(Paragraph::new(title), header_area);
    if area.height >= 2 {
        let rule_area = Rect {
            x: area.x,
            y: area.y.saturating_add(1),
            width: area.width,
            height: 1,
        };
        let rule = "─".repeat(usize::from(area.width));
        frame.render_widget(
            Paragraph::new(Line::styled(rule, Style::default().fg(theme.muted))),
            rule_area,
        );
    }
}

pub(super) fn draw(frame: &mut Frame<'_>, app: &App, panel: &Panel, area: Rect, theme: &Theme) {
    frame.render_widget(Clear, area);
    let (query, selected, current_workspace_only) = match panel {
        Panel::ModeSelect { selected } => {
            let regions = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .split(area);
            render_panel_header(
                frame,
                Line::styled(
                    "Permission Mode",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                regions[0],
                theme,
            );
            const MODES: [(&str, &str); 4] = [
                (
                    "read-only",
                    "Execute read-only tools; reject writes without confirmation",
                ),
                (
                    "ask",
                    "Ask for confirmation before write tools or prompted MCP tools (default)",
                ),
                (
                    "workspace-access",
                    "Execute workspace writes and sandboxed commands; ask for outside/MCP tools",
                ),
                ("full-access", "All tools execute without asking"),
            ];
            let current_mode = app
                .entries
                .get(app.selected)
                .and_then(|e| e.session.as_ref())
                .and_then(|s| s.permission_mode())
                .map(|(m, _)| m.as_str());

            let items: Vec<_> = MODES
                .iter()
                .map(|&(name, desc)| {
                    let is_current = current_mode == Some(name);
                    let title = if is_current {
                        format!("{name}  (current)")
                    } else {
                        name.to_string()
                    };
                    ListItem::new(vec![
                        Line::from(title),
                        Line::styled(format!("  {desc}"), Style::default().fg(theme.muted)),
                    ])
                })
                .collect();
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_style(list_highlight_style(theme))
                    .highlight_symbol("❯ "),
                regions[1],
                &mut state,
            );
            frame.render_widget(
                Paragraph::new("↑↓ select · Enter apply · Esc return")
                    .style(Style::default().fg(theme.muted)),
                regions[2],
            );
            return;
        }
        Panel::Agents { selected } => {
            let entry = app.entries.get(app.selected);
            let agents = entry
                .and_then(|e| e.session.as_ref())
                .map(|s| s.list_agents())
                .unwrap_or_default();
            let regions = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(2),
            ])
            .split(area);
            render_panel_header(
                frame,
                Line::styled(
                    format!("Session agents ({})", agents.len()),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                regions[0],
                theme,
            );
            if agents.is_empty() {
                frame.render_widget(
                    Paragraph::new("No active agents in this session.")
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(theme.muted)),
                    regions[1],
                );
            } else {
                let items: Vec<_> = agents
                    .iter()
                    .map(|agent| {
                        let is_entry = entry.is_some_and(|e| agent.agent_id == e.id());
                        let is_viewing = entry.is_some_and(|e| match &e.viewed_agent_id {
                            None => agent.agent_id == e.id(),
                            Some(id) => *id == agent.agent_id,
                        });
                        let escaped_name =
                            tars_core::permission::escape_untrusted_text(&agent.name);
                        let name_label = if is_entry && agent.name == "main" {
                            "main (entry)".to_owned()
                        } else if is_entry {
                            format!("{escaped_name} (entry)")
                        } else {
                            escaped_name
                        };
                        let preset_part = agent
                            .preset_name
                            .as_deref()
                            .map(|preset| {
                                format!(
                                    " · preset {}",
                                    tars_core::permission::escape_untrusted_text(preset)
                                )
                            })
                            .unwrap_or_default();
                        let viewing_part = if is_viewing { " · (viewing)" } else { "" };
                        let status_part = if agent.active_operation_id.is_some() {
                            "running"
                        } else {
                            "idle"
                        };
                        let pending_part = if agent.pending_inbox_count > 0 {
                            format!(" · pending {}", agent.pending_inbox_count)
                        } else {
                            String::new()
                        };
                        let short_id = agent.agent_id.get(..8).unwrap_or(&agent.agent_id);
                        let detail_style = if agent.active_operation_id.is_some() {
                            Style::default().fg(theme.accent)
                        } else if agent.pending_inbox_count > 0 {
                            Style::default().fg(theme.warn)
                        } else {
                            Style::default().fg(theme.muted)
                        };
                        ListItem::new(vec![
                            Line::from(format!("{name_label}{preset_part}{viewing_part}")),
                            Line::styled(
                                format!(
                                    "  {short_id} · {} · {status_part}{pending_part}",
                                    agent.interaction
                                ),
                                detail_style,
                            ),
                        ])
                    })
                    .collect();
                let mut state =
                    ListState::default().with_selected(Some((*selected).min(items.len() - 1)));
                frame.render_stateful_widget(
                    List::new(items)
                        .highlight_style(list_highlight_style(theme))
                        .highlight_symbol("❯ "),
                    regions[1],
                    &mut state,
                );
            }
            frame.render_widget(
                Paragraph::new("↑↓ select · Enter switch view · x cancel running · Esc return")
                    .style(Style::default().fg(theme.muted)),
                regions[2],
            );
            return;
        }
        Panel::Repair(panel) => {
            repair_panel(frame, app, panel, area, theme);
            return;
        }
        Panel::Rewind(panel) => {
            rewind_panel(frame, panel, area, theme);
            return;
        }
        Panel::Mcp(panel) => {
            mcp_panel(frame, panel, area, theme);
            return;
        }
        Panel::Commands { .. } => {
            unreachable!("Panel::Commands is rendered as a floating popup in surface::draw")
        }
        Panel::Sessions {
            query,
            selected,
            current_workspace_only,
        } => (query, *selected, *current_workspace_only),
        Panel::Models { query, selected } => {
            let rows = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            render_panel_header(
                frame,
                Line::from(vec![
                    Span::styled(
                        "Models  /",
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(query.clone()),
                ]),
                rows[0],
                theme,
            );
            let choices = app.matching_model_choices(query);
            let mut items: Vec<ListItem<'_>> = choices
                .iter()
                .map(|choice| {
                    let is_active = app.is_model_choice_active(choice);
                    let escaped_name = crate::transcript::display_single_line(&choice.profile_name);
                    let escaped_model = crate::transcript::display_single_line(&choice.model_id);
                    let title = if is_active {
                        format!("{escaped_name} · {escaped_model}  [active]")
                    } else {
                        format!("{escaped_name} · {escaped_model}")
                    };
                    let default_tag = if choice.is_default_in_profile {
                        " · default"
                    } else {
                        ""
                    };
                    ListItem::new(vec![
                        Line::from(title),
                        Line::styled(
                            format!("  {}{default_tag}", choice.provider.as_str()),
                            Style::default().fg(theme.muted),
                        ),
                    ])
                })
                .collect();
            items.push(ListItem::new(vec![
                Line::from("+ Add / configure model provider (/provider)"),
                Line::styled(
                    "  Configure a provider preset, API key, and models",
                    Style::default().fg(theme.muted),
                ),
            ]));
            let mut state =
                ListState::default().with_selected(Some((*selected).min(items.len() - 1)));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("❯ ")
                    .highlight_style(list_highlight_style(theme)),
                rows[1],
                &mut state,
            );
            frame.render_widget(
                Paragraph::new("↑↓ select · type to filter · Enter switch · Esc back")
                    .style(Style::default().fg(theme.muted)),
                rows[2],
            );
            return;
        }
        Panel::Provider(wizard) => {
            provider_wizard(frame, app, wizard, area, theme);
            return;
        }
        Panel::Info {
            title,
            kind,
            lines,
            scroll,
        } => {
            let regions = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).split(area);
            render_panel_header(
                frame,
                Line::styled(
                    title.clone(),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                regions[0],
                theme,
            );
            let rendered =
                if title == crate::app::KEYBOARD_SHORTCUTS_TITLE || title == "Keyboard shortcuts" {
                    crate::transcript::shortcuts_panel_lines(lines, regions[1].width, theme)
                } else {
                    crate::transcript::info_panel_lines(kind, lines, regions[1].width, theme)
                };
            let lines: Vec<_> = rendered
                .into_iter()
                .skip(*scroll)
                .take(usize::from(regions[1].height))
                .collect();
            frame.render_widget(Paragraph::new(lines), regions[1]);
            return;
        }
    };
    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(area);
    let has_ref_ws = app.active_or_cli_workspace().is_some();
    let filter_active = current_workspace_only && has_ref_ws;
    let badge = if filter_active {
        "  [this workspace]"
    } else {
        "  [all workspaces]"
    };
    render_panel_header(
        frame,
        Line::from(vec![
            Span::styled(
                "Sessions  /",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(crate::transcript::display_single_line(query)),
            Span::styled(
                badge,
                Style::default().fg(if filter_active {
                    theme.accent
                } else {
                    theme.muted
                }),
            ),
        ]),
        rows[0],
        theme,
    );
    let items: Vec<_> = app
        .matching_sessions_filtered(query, current_workspace_only)
        .iter()
        .map(|&index| {
            let entry = &app.entries[index];
            let waiting = if !entry.approval_queue.is_empty() {
                " · waiting for confirmation"
            } else if !entry.clarification_queue.is_empty() {
                " · waiting for clarification"
            } else {
                ""
            };
            let short_id = entry.id().get(..8).unwrap_or(entry.id());
            let model = crate::transcript::display_single_line(entry.model());
            let time_str = tars_core::format_timestamp_utc(entry.updated_at_ms());
            let ws_label = entry.effective_workspace_root().map_or_else(
                || "(no workspace)".to_owned(),
                |ws| super::surface::format_workspace_label(&ws, 36),
            );
            let (first_line, detail_line) = match entry.title() {
                Some(title) => (
                    format!(
                        "{}  ·  {short_id}  ·  {time_str}",
                        tars_core::permission::escape_untrusted_text(&title)
                    ),
                    format!("{model}  ·  {ws_label}{waiting}"),
                ),
                None => (
                    format!("{model}  ·  {short_id}  ·  {time_str}"),
                    format!("{ws_label}{waiting}"),
                ),
            };
            ListItem::new(vec![
                Line::from(first_line),
                Line::styled(
                    detail_line,
                    Style::default().fg(if waiting.is_empty() {
                        theme.muted
                    } else {
                        theme.warn
                    }),
                ),
            ])
        })
        .collect();
    if items.is_empty() {
        let empty_msg = if filter_active {
            "No sessions in this workspace. Press Tab to show all workspaces or /new to create one."
        } else {
            "No matching sessions. /new creates one."
        };
        frame.render_widget(
            Paragraph::new(empty_msg)
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(theme.muted)),
            rows[1],
        );
    } else {
        let mut state = ListState::default().with_selected(Some(selected.min(items.len() - 1)));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("❯ ")
                .highlight_style(list_highlight_style(theme)),
            rows[1],
            &mut state,
        );
    }
    frame.render_widget(
        Paragraph::new(
            "↑↓ select · Enter open · Tab toggle workspace filter · Ctrl-D/Del delete · Esc back",
        )
        .style(Style::default().fg(theme.muted)),
        rows[2],
    );
}

fn repair_panel(
    frame: &mut Frame<'_>,
    app: &App,
    panel: &crate::app::repair::RepairPanel,
    area: Rect,
    theme: &Theme,
) {
    use crate::app::repair::RepairRiskTone;

    let regions = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(3),
    ])
    .split(area);

    let header_title = if panel.pending_submit.is_some() {
        "Before sending your message · interrupted tool calls"
    } else {
        "Continue after interruption · material repair"
    };
    render_panel_header(
        frame,
        Line::styled(
            header_title,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        regions[0],
        theme,
    );

    if panel.show_details || panel.options.is_empty() {
        let lines: Vec<_> = crate::transcript::detail_rows(&panel.lines, regions[1].width)
            .skip(panel.scroll)
            .take(usize::from(regions[1].height))
            .map(|line| {
                Line::from(tars_core::permission::escape_untrusted_text(line).replace('\t', "    "))
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), regions[1]);
    } else {
        let mut summary_lines: Vec<Line<'static>> = Vec::new();
        if !panel.summary_headline.is_empty() {
            summary_lines.push(Line::styled(
                tars_core::permission::escape_untrusted_text(&panel.summary_headline),
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        if panel.workspace_auto_repair {
            summary_lines.push(Line::styled(
                "Workspace auto-repair: ON (press u to require confirmation again)",
                Style::default().fg(theme.accent),
            ));
        }
        if let Some(reason) = &panel.adoption_reason {
            summary_lines.push(Line::styled(
                tars_core::permission::escape_untrusted_text(reason),
                Style::default().fg(theme.warn),
            ));
        }
        if let Some(err) = &panel.save_error_note {
            summary_lines.push(Line::styled(
                tars_core::permission::escape_untrusted_text(err),
                Style::default().fg(theme.err),
            ));
        }

        const MAX_CALL_ROWS: usize = 6;
        for row in panel.call_rows.iter().take(MAX_CALL_ROWS) {
            let mut spans = vec![
                Span::styled("  • ", Style::default().fg(theme.muted)),
                Span::raw(tars_core::permission::escape_untrusted_text(&row.label)),
            ];
            if let Some((badge, tone)) = row.risk_badge {
                let badge_color = match tone {
                    RepairRiskTone::FileWrite | RepairRiskTone::Command => theme.warn,
                    RepairRiskTone::External => theme.err,
                };
                spans.push(Span::raw(" "));
                spans.push(Span::styled(badge, Style::default().fg(badge_color)));
            }
            summary_lines.push(Line::from(spans));
        }
        let omitted_calls = panel.total_unpaired.saturating_sub(MAX_CALL_ROWS);
        if omitted_calls > 0 {
            summary_lines.push(Line::styled(
                format!("  … +{omitted_calls} more interrupted call(s) (press d for details)"),
                Style::default().fg(theme.muted),
            ));
        }

        for note in panel.warning_notes.iter().take(4) {
            summary_lines.push(Line::styled(
                format!("  {}", tars_core::permission::escape_untrusted_text(note)),
                Style::default().fg(theme.warn),
            ));
        }
        if let Some(preview) = &panel.plan_summary_line {
            summary_lines.push(Line::styled(
                tars_core::permission::escape_untrusted_text(preview),
                Style::default().fg(theme.accent),
            ));
        }
        summary_lines.push(Line::default());

        let summary_height = (summary_lines.len() as u16).min(regions[1].height.saturating_sub(3));
        let body_regions =
            Layout::vertical([Constraint::Length(summary_height), Constraint::Min(1)])
                .split(regions[1]);
        frame.render_widget(
            Paragraph::new(summary_lines).wrap(Wrap { trim: false }),
            body_regions[0],
        );

        let max_item_width = usize::from(body_regions[1].width).saturating_sub(2);
        let items: Vec<ListItem<'_>> = panel
            .options
            .iter()
            .map(|opt| {
                let title = super::surface::truncate_spans_display_width(
                    vec![Span::raw(tars_core::permission::escape_untrusted_text(
                        &opt.label,
                    ))],
                    max_item_width,
                    theme,
                );
                let detail = super::surface::truncate_spans_display_width(
                    vec![Span::styled(
                        format!(
                            "  {}",
                            tars_core::permission::escape_untrusted_text(&opt.detail)
                        ),
                        Style::default().fg(theme.muted),
                    )],
                    max_item_width,
                    theme,
                );
                ListItem::new(vec![Line::from(title), Line::from(detail)])
            })
            .collect();
        let mut state = ListState::default().with_selected(Some(
            panel.selected_option.min(items.len().saturating_sub(1)),
        ));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("❯ ")
                .highlight_style(list_highlight_style(theme)),
            body_regions[1],
            &mut state,
        );
    }

    let hint = if panel.busy {
        "Waiting for local work / saving…\nEsc closes this view; no work is resumed."
    } else if panel.show_details {
        if panel.plan.is_some() {
            "Enter apply this preview · d hide details · ↑↓ PgUp PgDn scroll\nF7 refresh · Ctrl-R retry save · Esc keep materials · F4 next session"
        } else {
            "d hide details · ↑↓ PgUp PgDn scroll · F7 refresh\nCtrl-R retry save · Esc keep materials · F4 next session"
        }
    } else if panel.plan.is_some() {
        if app.is_repair_guarded() {
            "Enter apply this preview (guard active — wait 0.5s) · ↑↓ select · d details\nEsc keep materials · F7 refresh · Ctrl-R retry save · F4 next session"
        } else {
            "Enter apply this preview · ↑↓ select · d details · F7 refresh\nEsc keep materials · Ctrl-R retry save · Ctrl-E export · F4 next session"
        }
    } else if panel.options.is_empty() {
        "Esc return to draft · F7 refresh · Ctrl-R retry save · Ctrl-E export"
    } else {
        "↑↓ select · Enter prepare · d details · F7 refresh\nEsc keep materials · Ctrl-R retry save · Ctrl-E export"
    };
    let hint_style = if app.is_repair_guarded() {
        Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
    } else {
        Style::default()
            .fg(theme.muted)
            .remove_modifier(Modifier::DIM)
    };
    frame.render_widget(
        Paragraph::new(hint)
            .wrap(Wrap { trim: false })
            .style(hint_style),
        regions[2],
    );
}

fn rewind_panel(frame: &mut Frame<'_>, panel: &RewindPanelState, area: Rect, theme: &Theme) {
    match &panel.step {
        RewindStep::SelectPoint => {
            let regions = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new("Rewind to turn checkpoint").style(
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                regions[0],
            );
            let max_item_width = usize::from(regions[1].width).saturating_sub(2);
            let items: Vec<ListItem<'_>> = panel
                .points
                .iter()
                .map(|point| {
                    let short_id = point.checkpoint_id.get(..8).unwrap_or(&point.checkpoint_id);
                    let prompt = crate::transcript::display_single_line(&point.prompt_preview);
                    let mut line1_spans = vec![Span::raw(format!(
                        "turn #{} · {short_id} · {prompt}",
                        point.turn_seq
                    ))];
                    if !point.can_rewind_conversation {
                        let tag = if point
                            .conversation_block_reason
                            .as_deref()
                            .is_some_and(|r| r.contains("compaction"))
                        {
                            "  [files-only: crossed compaction]"
                        } else {
                            "  [files-only: conversation blocked]"
                        };
                        line1_spans.push(Span::styled(tag, Style::default().fg(theme.warn)));
                    }
                    line1_spans = super::surface::truncate_spans_display_width(
                        line1_spans,
                        max_item_width,
                        theme,
                    );
                    let files_detail = if point.files_changed.is_empty() {
                        "  no files modified in this turn".to_owned()
                    } else {
                        let preview_names: Vec<String> = point
                            .files_changed
                            .iter()
                            .take(4)
                            .map(|f| crate::transcript::display_single_line(f))
                            .collect();
                        let extra = point.files_changed.len().saturating_sub(4);
                        if extra > 0 {
                            format!(
                                "  {} file(s): {}, +{extra} more",
                                point.files_changed.len(),
                                preview_names.join(", ")
                            )
                        } else {
                            format!(
                                "  {} file(s): {}",
                                point.files_changed.len(),
                                preview_names.join(", ")
                            )
                        }
                    };
                    let line2_spans = super::surface::truncate_spans_display_width(
                        vec![Span::styled(files_detail, Style::default().fg(theme.muted))],
                        max_item_width,
                        theme,
                    );
                    ListItem::new(vec![Line::from(line1_spans), Line::from(line2_spans)])
                })
                .collect();
            let mut state = ListState::default().with_selected(Some(
                panel.selected_point.min(items.len().saturating_sub(1)),
            ));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("❯ ")
                    .highlight_style(list_highlight_style(theme)),
                regions[1],
                &mut state,
            );
            frame.render_widget(
                Paragraph::new("↑↓ / j k select · Enter choose mode · Esc close")
                    .style(Style::default().fg(theme.muted)),
                regions[2],
            );
        }
        RewindStep::SelectMode { selected_mode } => {
            let Some(point) = panel.points.get(panel.selected_point) else {
                return;
            };
            let short_id = point.checkpoint_id.get(..8).unwrap_or(&point.checkpoint_id);
            let mut summary_lines = vec![Line::from(vec![
                Span::styled("Prompt: ", Style::default().fg(theme.muted)),
                Span::raw(crate::transcript::display_single_line(
                    &point.prompt_preview,
                )),
            ])];
            let files_text = if point.files_changed.is_empty() {
                "none in this turn (later turns may still be restored)".to_owned()
            } else {
                point
                    .files_changed
                    .iter()
                    .map(|f| crate::transcript::display_single_line(f))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            summary_lines.push(Line::from(vec![
                Span::styled("Files: ", Style::default().fg(theme.muted)),
                Span::raw(files_text),
            ]));
            if !point.can_rewind_conversation {
                let reason = point
                    .conversation_block_reason
                    .as_deref()
                    .unwrap_or("Conversation rewind is unavailable across compaction.");
                summary_lines.push(Line::styled(
                    format!(
                        "Note: {}",
                        tars_core::permission::escape_untrusted_text(reason)
                    ),
                    Style::default().fg(theme.warn),
                ));
            }
            if let Some(err) = &panel.error {
                summary_lines.push(Line::styled(
                    tars_core::permission::escape_untrusted_text(err),
                    Style::default().fg(theme.err),
                ));
            }
            let summary_height =
                (summary_lines.len() as u16 + 1).min(area.height.saturating_sub(6));
            let regions = Layout::vertical([
                Constraint::Length(2),
                Constraint::Length(summary_height),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new(format!("Rewind · turn #{} ({short_id})", point.turn_seq)).style(
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                regions[0],
            );
            frame.render_widget(
                Paragraph::new(summary_lines).wrap(Wrap { trim: false }),
                regions[1],
            );
            let conv_enabled = point.can_rewind_conversation;
            let choices = [
                (
                    "Conversation + files (Both)",
                    "Roll back conversation Context and restore workspace files",
                    conv_enabled,
                ),
                (
                    "Conversation only",
                    "Roll back conversation Context; keep workspace files as-is",
                    conv_enabled,
                ),
                (
                    "Files only",
                    "Restore workspace files only; keep conversation Context",
                    true,
                ),
            ];
            let items: Vec<ListItem<'_>> = choices
                .iter()
                .map(|&(label, desc, enabled)| {
                    if enabled {
                        ListItem::new(vec![
                            Line::from(label),
                            Line::styled(format!("  {desc}"), Style::default().fg(theme.muted)),
                        ])
                    } else {
                        ListItem::new(vec![
                            Line::styled(
                                format!("{label}  [disabled]"),
                                Style::default().fg(theme.muted).add_modifier(Modifier::DIM),
                            ),
                            Line::styled(
                                format!("  {desc}"),
                                Style::default().fg(theme.muted).add_modifier(Modifier::DIM),
                            ),
                        ])
                    }
                })
                .collect();
            let mut state =
                ListState::default().with_selected(Some((*selected_mode).min(items.len() - 1)));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("❯ ")
                    .highlight_style(list_highlight_style(theme)),
                regions[2],
                &mut state,
            );
            let hint = if panel.busy {
                "Rewinding session… · Esc dismiss"
            } else {
                "↑↓ / j k select · Enter rewind · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(theme.muted)),
                regions[3],
            );
        }
        RewindStep::ConfirmForce { conflict_paths, .. } => {
            let regions = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new("Rewind conflict · manual edits detected")
                    .style(Style::default().fg(theme.warn).add_modifier(Modifier::BOLD)),
                regions[0],
            );
            let mut body = vec![
                Line::from(
                    "The following file(s) were modified externally after the last checkpoint:",
                ),
                Line::default(),
            ];
            for path in conflict_paths {
                body.push(Line::styled(
                    format!("  • {}", crate::transcript::display_single_line(path)),
                    Style::default().fg(theme.err),
                ));
            }
            body.push(Line::default());
            body.push(Line::styled(
                "Force overwrite manually modified files? (y/Enter overwrite · n/Esc cancel)",
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ));
            if panel.busy {
                body.push(Line::default());
                body.push(Line::styled(
                    "Force rewinding…",
                    Style::default().fg(theme.muted),
                ));
            }
            frame.render_widget(Paragraph::new(body).wrap(Wrap { trim: false }), regions[1]);
            let hint = if panel.busy {
                "Force rewinding… · Esc dismiss"
            } else {
                "y / Enter overwrite · n / Esc cancel"
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(theme.muted)),
                regions[2],
            );
        }
    }
}

pub(super) fn folder_trust(frame: &mut Frame<'_>, app: &App, area: Rect, theme: &Theme) {
    let wizard = app.folder_trust.as_ref().unwrap();
    let compact = area.height < 16 || area.width < 46;
    let short_path = super::surface::format_workspace_label(&wizard.workspace_root, usize::MAX);
    let full_path =
        tars_core::permission::escape_untrusted_text(&wizard.workspace_root.display().to_string());

    let mut lines = Vec::new();
    lines.push(Line::styled(
        "Do you trust the files in this folder?",
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));

    if compact {
        lines.push(Line::from(short_path));
    } else {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled("Folder: ", Style::default().fg(theme.muted)),
            Span::raw(full_path),
        ]));
        lines.push(Line::default());
        lines.push(Line::from("Trusting this folder allows TARS to:"));
        lines.push(Line::from(
            "  • Read and edit files in this workspace (subject to permission mode)",
        ));
        lines.push(Line::from(
            "  • Run commands in this workspace (subject to permission mode)",
        ));
        lines.push(Line::from(
            "  • Read workspace instructions and skills (AGENTS.md / skills)",
        ));
        lines.push(Line::default());
        lines.push(Line::styled(
            "Note: .tars/permissions.toml and .tars/agents/*.md remain independently verified by content hash and confirmation panels.",
            Style::default().fg(theme.muted),
        ));
        lines.push(Line::default());
    }

    let yes_label = if wizard.saving {
        "1. Yes, trust this folder (saving…)"
    } else {
        "1. Yes, trust this folder"
    };
    let options = [(0usize, yes_label), (1usize, "2. No, exit")];
    for (idx, label) in options {
        let active = wizard.selected == idx;
        let prefix = if active { "❯ " } else { "  " };
        let style = if active {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        lines.push(Line::styled(format!("{prefix}{label}"), style));
    }

    if !wizard.error.is_empty() {
        if !compact {
            lines.push(Line::default());
        }
        lines.push(Line::styled(
            tars_core::permission::escape_untrusted_text(&wizard.error),
            Style::default().fg(theme.warn),
        ));
    }

    let hint = if compact {
        "↑↓/jk · Enter · y/n/Ctrl-C"
    } else {
        "↑↓ / j k select · Enter confirm · y trust · n / Esc / Ctrl-C exit"
    };
    let hint_style = if app.is_folder_trust_guarded() {
        Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
    } else {
        Style::default()
            .fg(theme.muted)
            .remove_modifier(Modifier::DIM)
    };
    let hint_widget = Paragraph::new(hint)
        .wrap(Wrap { trim: false })
        .style(hint_style);
    use unicode_width::UnicodeWidthStr;
    let hint_lines = hint.width().div_ceil(usize::from(area.width.max(1)));
    let hint_height = u16::try_from(hint_lines)
        .unwrap_or(1)
        .clamp(1, area.height.saturating_sub(1).max(1));

    let rows = Layout::vertical([Constraint::Min(1), Constraint::Length(hint_height)]).split(area);
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rows[0]);
    frame.render_widget(hint_widget, rows[1]);
}

pub(super) fn confirm(
    frame: &mut Frame<'_>,
    confirmation: &crate::app::Confirmation,
    area: Rect,
    theme: &Theme,
) {
    use crate::app::Confirmation;
    let (title, text): (&str, String) = match confirmation {
        Confirmation::Quit {
            has_drafts,
            has_queue,
        } => {
            let body = match (*has_drafts, *has_queue) {
                (true, true) => {
                    "Unsubmitted drafts and queued messages will be lost. Sessions will be saved before exiting."
                }
                (false, true) => {
                    "Queued messages will be lost. Sessions will be saved before exiting."
                }
                _ => "Unsubmitted drafts will be lost. Sessions will be saved before exiting.",
            };
            ("Save and quit?", body.into())
        }
        Confirmation::Close {
            has_draft,
            has_queue,
        } => {
            let body = match (*has_draft, *has_queue) {
                (true, true) => {
                    "This draft and queued messages will be lost. The session will be saved before closing."
                }
                (false, true) => {
                    "Queued messages for this session will be lost. The session will be saved before closing."
                }
                _ => "This draft will be lost. The session will be saved before closing.",
            };
            ("Save and close?", body.into())
        }
        Confirmation::Discard => (
            "Discard local content?",
            "Unsaved materials and draft will be lost. Existing commits are NOT rolled back."
                .into(),
        ),
        Confirmation::DeleteSession { label, .. } => (
            "Delete session?",
            format!(
                "Session {label}: this permanently deletes the saved session, its history, and spilled artifacts."
            ),
        ),
    };
    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(2),
    ])
    .split(area);
    frame.render_widget(
        Paragraph::new(title).style(Style::default().fg(theme.warn).add_modifier(Modifier::BOLD)),
        rows[0],
    );
    frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), rows[1]);
    let hint = match confirmation {
        Confirmation::Quit { .. } => "y or Ctrl-C quit · n / Esc cancel",
        Confirmation::Close { .. } | Confirmation::Discard | Confirmation::DeleteSession { .. } => {
            "Confirm? y / n · Esc / Ctrl-C cancel"
        }
    };
    frame.render_widget(
        Paragraph::new(hint)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(theme.accent)),
        rows[2],
    );
}

fn inline_card_block(
    title: &str,
    outside_sandbox: bool,
    max_width: u16,
    theme: &Theme,
) -> Block<'static> {
    let color = if outside_sandbox {
        theme.err
    } else {
        theme.accent
    };
    let title_style = Style::default().fg(color).add_modifier(Modifier::BOLD);
    let max_title = usize::from(max_width.saturating_sub(4)).max(1);
    let fitted = super::surface::truncate_spans_display_width(
        vec![Span::styled(title.to_owned(), title_style)],
        max_title,
        theme,
    );
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(color))
        .title(Line::from(fitted))
}

fn wrapped_hint_rows(hint: &str, width: u16) -> u16 {
    use unicode_width::UnicodeWidthStr;
    let w = usize::from(width.max(1));
    hint.lines()
        .map(|line| line.width().div_ceil(w).max(1))
        .sum::<usize>()
        .max(1) as u16
}

pub(super) fn file_write_diff_lines(
    escaped_diff: &str,
    action: tars_core::permission::WriteAction,
) -> Vec<&str> {
    let lines: Vec<&str> = escaped_diff.lines().collect();
    if action == tars_core::permission::WriteAction::Created {
        let filtered: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| {
                !line.starts_with("--- ")
                    && !line.starts_with("+++ ")
                    && !line.starts_with("@@ -0,0 ")
            })
            .collect();
        if !filtered.is_empty() {
            return filtered;
        }
    }
    lines
}

pub(super) fn approval(
    frame: &mut Frame<'_>,
    app: &App,
    entry: &crate::app::Entry,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let Some(req) = entry.approval_queue.front() else {
        return;
    };
    let is_outside_sandbox = matches!(
        &req.subject,
        tars_core::permission::ApprovalSubject::Command {
            target: tars_core::permission::CommandTarget::Outside { .. },
            ..
        }
    );
    let card_title = if is_outside_sandbox {
        " OUTSIDE SANDBOX · Approval "
    } else {
        " Approval "
    };
    let outer_block = inline_card_block(card_title, is_outside_sandbox, area.width, theme);
    let inner = outer_block.inner(area);
    frame.render_widget(outer_block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let title_line = match &req.subject {
        tars_core::permission::ApprovalSubject::FileWrite { path, action, .. } => {
            let verb = match (action, req.tool_name.as_str()) {
                (tars_core::permission::WriteAction::Created, _) => "Create file",
                (tars_core::permission::WriteAction::Updated, "edit_file") => "Edit file",
                (tars_core::permission::WriteAction::Updated, "write_file") => "Overwrite file",
                (tars_core::permission::WriteAction::Updated, _) => "Update file",
            };
            format!(
                "{verb} {} (mode: {})",
                tars_core::permission::escape_untrusted_text(path),
                req.mode,
            )
        }
        tars_core::permission::ApprovalSubject::Command {
            target: tars_core::permission::CommandTarget::Outside { .. },
            ..
        } => {
            format!("Run command outside the sandbox (mode: {})", req.mode)
        }
        tars_core::permission::ApprovalSubject::Command { .. } => {
            format!("Run command (mode: {})", req.mode)
        }
        tars_core::permission::ApprovalSubject::McpCall { server, tool, .. } => {
            format!(
                "Call MCP tool {}/{} (mode: {})",
                tars_core::permission::escape_untrusted_text(server),
                tars_core::permission::escape_untrusted_text(tool),
                req.mode,
            )
        }
    };

    let agent_prefix = super::surface::approval_agent_prefix(&req.origin, entry.id());
    let title_line = format!("{agent_prefix}{title_line}");

    let current_mode = entry
        .session
        .as_ref()
        .and_then(|s| s.permission_mode())
        .map(|(m, _)| m);

    let title_color = if is_outside_sandbox {
        theme.err
    } else {
        theme.accent
    };
    let mut header_lines = vec![Line::styled(
        title_line,
        Style::default()
            .fg(title_color)
            .add_modifier(Modifier::BOLD),
    )];
    if let Some(m) = current_mode.filter(|m| *m != req.mode) {
        header_lines.push(Line::styled(
            format!("Permission mode changed to {m}; this pending call still requires a response."),
            Style::default().fg(theme.warn),
        ));
    }
    if entry.approval_queue.len() > 1 && entry.clarification_queue.is_empty() {
        let msg = match &req.subject {
            tars_core::permission::ApprovalSubject::FileWrite { .. } => {
                format!(
                    "({} more pending write confirmation(s) in queue)",
                    entry.approval_queue.len() - 1
                )
            }
            tars_core::permission::ApprovalSubject::Command { .. }
            | tars_core::permission::ApprovalSubject::McpCall { .. } => {
                format!(
                    "({} more pending confirmation(s) in queue)",
                    entry.approval_queue.len() - 1
                )
            }
        };
        header_lines.push(Line::styled(msg, Style::default().fg(theme.muted)));
    } else if entry.pending_prompt_count() > 1 {
        header_lines.push(Line::styled(
            format!(
                "({} more pending prompt(s) in queue)",
                entry.pending_prompt_count() - 1
            ),
            Style::default().fg(theme.muted),
        ));
    }

    let compact = inner.width < 48;
    let hint = approval_hint_text(&req.subject, entry.approval_reason.is_some(), inner.width);

    let hint_height =
        wrapped_hint_rows(hint, inner.width).min(inner.height.saturating_sub(2).max(1));
    let reason_height = u16::from(entry.approval_reason.is_some())
        .min(inner.height.saturating_sub(hint_height + 1));
    let max_header = inner
        .height
        .saturating_sub(hint_height + reason_height + 1)
        .max(1);
    let header_len = (header_lines.len() as u16).min(max_header);

    let regions = Layout::vertical([
        Constraint::Length(header_len),
        Constraint::Min(1),
        Constraint::Length(reason_height),
        Constraint::Length(hint_height),
    ])
    .split(inner);

    frame.render_widget(Paragraph::new(header_lines), regions[0]);

    let body_height = usize::from(regions[1].height);
    match &req.subject {
        tars_core::permission::ApprovalSubject::FileWrite { diff, action, .. } => {
            let escaped_diff = tars_core::permission::escape_untrusted_text(diff);
            let diff_lines = file_write_diff_lines(&escaped_diff, *action);
            let scroll = entry
                .approval_scroll
                .min(diff_lines.len().saturating_sub(body_height));
            let visible_diff: Vec<Line> = diff_lines
                .iter()
                .skip(scroll)
                .take(body_height)
                .map(|&line| {
                    let style = if line.starts_with('+') && !line.starts_with("+++") {
                        Style::default().fg(theme.diff_add)
                    } else if line.starts_with('-') && !line.starts_with("---") {
                        Style::default().fg(theme.diff_del)
                    } else if line.starts_with("@@") {
                        Style::default().fg(theme.diff_hunk)
                    } else {
                        Style::default()
                    };
                    Line::styled(line, style)
                })
                .collect();
            frame.render_widget(Paragraph::new(visible_diff), regions[1]);
        }
        tars_core::permission::ApprovalSubject::Command { .. } => {
            let body =
                tars_core::permission::command_body(&req.subject).expect("command approval body");
            let scroll = entry
                .approval_scroll
                .min(body.len().saturating_sub(body_height));
            let visible: Vec<Line> = body
                .iter()
                .skip(scroll)
                .take(body_height)
                .map(|line| {
                    let style = if line.starts_with("NOT in the sandbox")
                        || (line.starts_with("Rule ") && line.contains("outside_sandbox = true"))
                    {
                        Style::default().fg(theme.err).add_modifier(Modifier::BOLD)
                    } else if line.starts_with("Rule prefix") {
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD)
                    } else if line.starts_with("Rule note:") {
                        Style::default().fg(theme.muted)
                    } else {
                        Style::default()
                    };
                    Line::styled(line.as_str(), style)
                })
                .collect();
            frame.render_widget(Paragraph::new(visible), regions[1]);
        }
        tars_core::permission::ApprovalSubject::McpCall { arguments, .. } => {
            let escaped_args = tars_core::permission::escape_untrusted_text(arguments);
            let arg_lines: Vec<&str> = escaped_args.lines().collect();
            let scroll = entry
                .approval_scroll
                .min(arg_lines.len().saturating_sub(body_height));
            let visible_args: Vec<Line> = arg_lines
                .iter()
                .skip(scroll)
                .take(body_height)
                .map(|&line| Line::from(line))
                .collect();
            frame.render_widget(Paragraph::new(visible_args), regions[1]);
        }
    }

    if reason_height > 0
        && let Some(reason) = &entry.approval_reason
    {
        let prefix = if compact {
            "Reason: "
        } else {
            "Reason for the model (optional, Enter to skip): "
        };
        let reason_line = format!("{prefix}{reason}");
        frame.render_widget(
            Paragraph::new(vec![Line::styled(
                reason_line,
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            )]),
            regions[2],
        );
    }

    let hint_style = if app.is_approval_guarded() {
        Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
    } else {
        Style::default()
            .fg(theme.muted)
            .remove_modifier(Modifier::DIM)
    };
    frame.render_widget(
        Paragraph::new(hint)
            .wrap(Wrap { trim: false })
            .style(hint_style),
        regions[3],
    );
}

fn wrap_text_to_width(text: &str, max_width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthChar;
    let max_w = max_width.max(1);
    let mut lines = Vec::new();
    for raw_line in text.lines() {
        if raw_line.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_w = 0usize;
        for word in raw_line.split_inclusive(' ') {
            let word_w: usize = word.chars().map(|c| c.width().unwrap_or(0)).sum();
            if current_w > 0 && current_w + word_w > max_w {
                lines.push(current.trim_end().to_owned());
                current.clear();
                current_w = 0;
            }
            if word_w <= max_w {
                current.push_str(word);
                current_w += word_w;
            } else {
                for ch in word.chars() {
                    let ch_w = ch.width().unwrap_or(0);
                    if current_w > 0 && current_w + ch_w > max_w {
                        lines.push(current.trim_end().to_owned());
                        current.clear();
                        current_w = 0;
                    }
                    current.push(ch);
                    current_w += ch_w;
                }
            }
        }
        if !current.is_empty() {
            lines.push(current.trim_end().to_owned());
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn clarification_hint(
    req: &crate::app::PendingClarification,
    question: &tars_core::permission::ClarificationQuestion,
    compact: bool,
) -> &'static str {
    if req.custom_editing {
        if compact {
            "Enter · Esc back"
        } else {
            "Type answer · Enter confirm · Esc back to options"
        }
    } else if question.multi_select {
        if compact {
            "↑↓ · Space · Enter · Esc"
        } else if req.current_question > 0 {
            "↑↓ move · Space/1-N toggle · Enter confirm · ←/Shift-Tab prev · Esc cancel"
        } else {
            "↑↓ move · Space/1-N toggle · Enter confirm · Esc cancel"
        }
    } else if compact {
        "↑↓ · 1-N/Enter · Esc"
    } else if req.current_question > 0 {
        "↑↓ move · 1-N / Enter select · ←/Shift-Tab prev · Esc cancel"
    } else {
        "↑↓ move · 1-N / Enter select · Esc cancel"
    }
}

struct ClarificationLayout<'a> {
    header_lines: Vec<Line<'a>>,
    body_lines: Vec<Line<'a>>,
    row_ranges: Vec<(usize, usize)>,
    hint: &'static str,
}

fn build_clarification_layout<'a>(
    entry: &crate::app::Entry,
    req: &crate::app::PendingClarification,
    inner_width: u16,
    theme: &Theme,
) -> ClarificationLayout<'a> {
    use unicode_width::UnicodeWidthStr;

    let width = usize::from(inner_width.max(1));
    let question = req
        .current()
        .expect("clarification request must have at least one question");
    let q_idx = req.current_question;

    let agent_prefix = super::surface::approval_agent_prefix(&req.origin, entry.id());
    let mut title_spans = Vec::new();
    if !agent_prefix.is_empty() {
        title_spans.push(Span::styled(
            agent_prefix,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }
    title_spans.push(Span::styled(
        "Clarification",
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    if req.questions.len() > 1 {
        title_spans.push(Span::styled(
            format!(" [{}/{}]", q_idx + 1, req.questions.len()),
            Style::default().fg(theme.muted),
        ));
    }
    let waiting = entry.pending_prompt_count().saturating_sub(1);
    if waiting > 0 {
        title_spans.push(Span::styled(
            format!(" (+{waiting} waiting)"),
            Style::default().fg(theme.warn),
        ));
    }
    let mut header_lines = vec![Line::from(super::surface::truncate_spans_display_width(
        title_spans,
        width,
        theme,
    ))];

    let escaped_question = tars_core::permission::escape_untrusted_text(&question.question);
    for q_line in wrap_text_to_width(&escaped_question, width) {
        header_lines.push(Line::styled(
            q_line,
            Style::default()
                .fg(theme.primary)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let mut body_lines = Vec::new();
    let mut row_ranges =
        Vec::with_capacity(question.options.len() + usize::from(question.allow_custom));

    for (idx, opt) in question.options.iter().enumerate() {
        let start_line = body_lines.len();
        let is_focused = !req.custom_editing && req.cursor == idx;
        let is_selected = if question.multi_select {
            req.multi_selections
                .get(q_idx)
                .and_then(|flags| flags.get(idx))
                .copied()
                .unwrap_or(false)
        } else {
            req.single_selections.get(q_idx).copied().flatten() == Some(idx)
        };
        let glyph = if question.multi_select {
            if is_selected { "[✓]" } else { "[ ]" }
        } else if is_selected {
            "(●)"
        } else {
            "( )"
        };
        let cursor_prefix = if is_focused { "> " } else { "  " };
        let num_prefix = format!("{}. ", idx + 1);
        let prefix_w = cursor_prefix.width() + glyph.width() + 1 + num_prefix.width();
        let text_w = width.saturating_sub(prefix_w).max(6);
        let indent = " ".repeat(prefix_w);

        let escaped_label = tars_core::permission::escape_untrusted_text(&opt.label);
        let label_style = if is_focused {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.primary)
        };
        let glyph_style = if is_selected {
            Style::default().fg(theme.ok).add_modifier(Modifier::BOLD)
        } else if is_focused {
            Style::default().fg(theme.accent)
        } else {
            Style::default().fg(theme.muted)
        };
        let cursor_style = if is_focused {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };

        let wrapped_label = wrap_text_to_width(&escaped_label, text_w);
        for (line_idx, chunk) in wrapped_label.into_iter().enumerate() {
            if line_idx == 0 {
                body_lines.push(Line::from(vec![
                    Span::styled(cursor_prefix, cursor_style),
                    Span::styled(glyph, glyph_style),
                    Span::raw(" "),
                    Span::styled(num_prefix.clone(), Style::default().fg(theme.muted)),
                    Span::styled(chunk, label_style),
                ]));
            } else {
                body_lines.push(Line::from(vec![
                    Span::raw(indent.clone()),
                    Span::styled(chunk, label_style),
                ]));
            }
        }
        if let Some(desc) = &opt.description {
            let escaped_desc = tars_core::permission::escape_untrusted_text(desc);
            for chunk in wrap_text_to_width(&escaped_desc, text_w) {
                body_lines.push(Line::from(vec![
                    Span::raw(indent.clone()),
                    Span::styled(chunk, Style::default().fg(theme.muted)),
                ]));
            }
        }
        row_ranges.push((start_line, body_lines.len()));
    }

    if question.allow_custom {
        let start_line = body_lines.len();
        let custom_idx = question.options.len();
        let is_focused = req.custom_editing || req.cursor == custom_idx;
        let saved_custom = req.custom_texts.get(q_idx).and_then(|c| c.as_deref());
        let is_selected = saved_custom.is_some();
        let glyph = if question.multi_select {
            if is_selected { "[✓]" } else { "[ ]" }
        } else if is_selected {
            "(●)"
        } else {
            "( )"
        };
        if req.custom_editing {
            let prefix = "> Custom: ";
            let max_draft_w = width.saturating_sub(prefix.width() + 1).max(4);
            let escaped_draft = crate::transcript::display_single_line(&req.custom_draft);
            let shown = super::surface::tail_slice_display_width(&escaped_draft, max_draft_w);
            body_lines.push(Line::from(vec![
                Span::styled(
                    prefix,
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(shown.to_owned(), Style::default().fg(theme.primary)),
                Span::styled(
                    "▏",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
        } else {
            let cursor_prefix = if is_focused { "> " } else { "  " };
            let prefix_w = cursor_prefix.width() + glyph.width() + 1;
            let text_w = width.saturating_sub(prefix_w).max(6);
            let label = match saved_custom {
                Some(saved) => format!("Custom: {}", crate::transcript::display_single_line(saved)),
                None => "Custom input…".to_owned(),
            };
            let glyph_style = if is_selected {
                Style::default().fg(theme.ok).add_modifier(Modifier::BOLD)
            } else if is_focused {
                Style::default().fg(theme.accent)
            } else {
                Style::default().fg(theme.muted)
            };
            let label_style = if is_focused {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else if is_selected {
                Style::default().fg(theme.primary)
            } else {
                Style::default().fg(theme.muted)
            };
            let cursor_style = if is_focused {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let indent = " ".repeat(prefix_w);
            for (line_idx, chunk) in wrap_text_to_width(&label, text_w).into_iter().enumerate() {
                if line_idx == 0 {
                    body_lines.push(Line::from(vec![
                        Span::styled(cursor_prefix, cursor_style),
                        Span::styled(glyph, glyph_style),
                        Span::raw(" "),
                        Span::styled(chunk, label_style),
                    ]));
                } else {
                    body_lines.push(Line::from(vec![
                        Span::raw(indent.clone()),
                        Span::styled(chunk, label_style),
                    ]));
                }
            }
        }
        row_ranges.push((start_line, body_lines.len()));
    }

    let compact = inner_width < 48;
    let hint = clarification_hint(req, question, compact);
    ClarificationLayout {
        header_lines,
        body_lines,
        row_ranges,
        hint,
    }
}

pub(super) fn clarification_card_desired_rows(
    entry: &crate::app::Entry,
    inner_width: u16,
    theme: &Theme,
) -> Option<(u16, u16, u16)> {
    let req = entry.clarification_queue.front()?;
    req.current()?;
    let layout = build_clarification_layout(entry, req, inner_width, theme);
    let header_rows = (layout.header_lines.len().max(1)) as u16;
    let body_rows = (layout.body_lines.len().max(1)) as u16;
    let hint_rows = wrapped_hint_rows(layout.hint, inner_width.max(1));
    Some((header_rows, body_rows, hint_rows))
}

pub(super) fn clarification(
    frame: &mut Frame<'_>,
    app: &App,
    entry: &crate::app::Entry,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let Some(req) = entry.clarification_queue.front() else {
        return;
    };
    if req.current().is_none() {
        return;
    }
    let outer_block = inline_card_block(" Clarification ", false, area.width, theme);
    let inner = outer_block.inner(area);
    frame.render_widget(outer_block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let layout = build_clarification_layout(entry, req, inner.width, theme);
    let hint_height =
        wrapped_hint_rows(layout.hint, inner.width).min(inner.height.saturating_sub(2).max(1));
    let max_header = inner.height.saturating_sub(hint_height + 1).max(1);
    let header_len = (layout.header_lines.len() as u16).min(max_header);

    let regions = Layout::vertical([
        Constraint::Length(header_len),
        Constraint::Min(1),
        Constraint::Length(hint_height),
    ])
    .split(inner);

    frame.render_widget(Paragraph::new(layout.header_lines), regions[0]);

    let body_height = usize::from(regions[1].height);
    let max_scroll = layout.body_lines.len().saturating_sub(body_height);
    let mut scroll = req.scroll.min(max_scroll);
    if req.follow_cursor
        && let Some(&(row_start, row_end)) = layout.row_ranges.get(req.cursor)
    {
        if row_end > scroll + body_height {
            scroll = row_end.saturating_sub(body_height);
        }
        if row_start < scroll {
            scroll = row_start;
        }
        scroll = scroll.min(max_scroll);
    }
    let visible: Vec<Line> = layout
        .body_lines
        .into_iter()
        .skip(scroll)
        .take(body_height)
        .collect();
    frame.render_widget(Paragraph::new(visible), regions[1]);

    let hint_style = if app.is_approval_guarded() {
        Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
    } else {
        Style::default()
            .fg(theme.muted)
            .remove_modifier(Modifier::DIM)
    };
    frame.render_widget(
        Paragraph::new(layout.hint)
            .wrap(Wrap { trim: false })
            .style(hint_style),
        regions[2],
    );
}

pub(super) fn workspace_rules_trust(
    frame: &mut Frame<'_>,
    app: &App,
    entry: &crate::app::Entry,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let Some(prompt) = entry.workspace_rules_trust.as_ref() else {
        return;
    };
    let compact = area.width.saturating_sub(2) < 48;
    let card_title = if prompt.has_outside_sandbox {
        " OUTSIDE SANDBOX · Workspace Rules "
    } else {
        " Workspace Rules "
    };
    let mut header_lines = vec![
        Line::styled(
            "Trust workspace command allow rules?",
            Style::default()
                .fg(if prompt.has_outside_sandbox {
                    theme.err
                } else {
                    theme.accent
                })
                .add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            format!(
                "File: {}",
                tars_core::permission::escape_untrusted_text(
                    &prompt.file_path.display().to_string()
                )
            ),
            Style::default().fg(theme.muted),
        ),
    ];
    if prompt.has_outside_sandbox {
        let warning = if compact {
            "WARNING: [OUTSIDE SANDBOX]"
        } else {
            "WARNING: [OUTSIDE SANDBOX] rules allow execution outside the sandbox without prompting."
        };
        header_lines.push(Line::styled(
            warning,
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        ));
    }
    if !compact {
        header_lines.push(Line::from(
            "Pending allow rules (currently ignored; deny/ask rules are already active):",
        ));
    }
    render_workspace_trust_prompt(
        frame,
        app,
        area,
        card_title,
        prompt.has_outside_sandbox,
        true,
        header_lines,
        &prompt.body_lines,
        prompt.scroll,
        theme,
    );
}

pub(super) fn workspace_agents_trust(
    frame: &mut Frame<'_>,
    app: &App,
    entry: &crate::app::Entry,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let Some(prompt) = entry.workspace_agents_trust.as_ref() else {
        return;
    };
    let compact = area.width.saturating_sub(2) < 48;
    let mut header_lines = vec![
        Line::styled(
            "Trust workspace agent presets?",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            format!(
                "Directory: {}",
                tars_core::permission::escape_untrusted_text(
                    &prompt.agents_dir.display().to_string()
                )
            ),
            Style::default().fg(theme.muted),
        ),
    ];
    if !compact {
        header_lines.push(Line::from(
            "Pending workspace presets from .tars/agents/*.md (currently excluded):",
        ));
    }
    render_workspace_trust_prompt(
        frame,
        app,
        area,
        " Workspace Agents ",
        false,
        true,
        header_lines,
        &prompt.body_lines,
        prompt.scroll,
        theme,
    );
}

pub(super) fn workspace_mcp_trust(
    frame: &mut Frame<'_>,
    app: &App,
    entry: &crate::app::Entry,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let Some(prompt) = entry.workspace_mcp_trust.as_ref() else {
        return;
    };
    let compact = area.width.saturating_sub(2) < 48;
    let is_malformed = prompt.malformed_reason.is_some();
    let card_title = if is_malformed {
        " INVALID · Workspace MCP "
    } else {
        " Workspace MCP "
    };
    let title_line = if is_malformed {
        "Invalid workspace .tars/mcp.json"
    } else {
        "Trust workspace MCP servers?"
    };
    let mut header_lines = vec![
        Line::styled(
            title_line,
            Style::default()
                .fg(if is_malformed {
                    theme.err
                } else {
                    theme.accent
                })
                .add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            format!(
                "File: {}",
                tars_core::permission::escape_untrusted_text(
                    &prompt.file_path.display().to_string()
                )
            ),
            Style::default().fg(theme.muted),
        ),
    ];
    if is_malformed {
        let warning = if compact {
            "WARNING: malformed .tars/mcp.json"
        } else {
            "WARNING: malformed or unsafe .tars/mcp.json; zero servers started and cannot be trusted."
        };
        header_lines.push(Line::styled(
            warning,
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        ));
    } else if !compact {
        header_lines.push(Line::from(
            "Pending MCP servers from .tars/mcp.json (unstarted until trusted; ${VAR} not expanded):",
        ));
    }
    render_workspace_trust_prompt(
        frame,
        app,
        area,
        card_title,
        is_malformed,
        !is_malformed,
        header_lines,
        &prompt.body_lines,
        prompt.scroll,
        theme,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_workspace_trust_prompt(
    frame: &mut Frame<'_>,
    app: &App,
    area: Rect,
    card_title: &str,
    outside_sandbox: bool,
    can_trust: bool,
    header_lines: Vec<Line<'_>>,
    body_lines: &[crate::app::WorkspaceTrustLine],
    scroll: usize,
    theme: &Theme,
) {
    use crate::app::WorkspaceTrustLineKind;

    let outer_block = inline_card_block(card_title, outside_sandbox, area.width, theme);
    let inner = outer_block.inner(area);
    frame.render_widget(outer_block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let compact = inner.width < 48;
    let hint = if !can_trust {
        if compact {
            "Esc · ↑↓"
        } else {
            "Invalid JSON · n / Esc / Ctrl-C close · ↑↓ PgUp PgDn scroll"
        }
    } else if compact {
        "y/Enter · n/Esc · ↑↓"
    } else {
        "Enter / y trust · n / Esc / Ctrl-C decline · ↑↓ PgUp PgDn scroll"
    };
    let hint_height =
        wrapped_hint_rows(hint, inner.width).min(inner.height.saturating_sub(2).max(1));
    let max_header = inner.height.saturating_sub(hint_height + 1).max(1);
    let header_len = (header_lines.len() as u16).min(max_header);

    let regions = Layout::vertical([
        Constraint::Length(header_len),
        Constraint::Min(1),
        Constraint::Length(hint_height),
    ])
    .split(inner);

    frame.render_widget(Paragraph::new(header_lines), regions[0]);

    let body_height = usize::from(regions[1].height);
    let scroll = scroll.min(body_lines.len().saturating_sub(body_height));
    let visible: Vec<Line> = body_lines
        .iter()
        .skip(scroll)
        .take(body_height)
        .map(|line| {
            let style = match line.kind {
                WorkspaceTrustLineKind::Plain => Style::default(),
                WorkspaceTrustLineKind::Rule => Style::default().fg(theme.accent),
                WorkspaceTrustLineKind::RuleOutsideSandbox => {
                    Style::default().fg(theme.err).add_modifier(Modifier::BOLD)
                }
                WorkspaceTrustLineKind::Heading => {
                    Style::default().fg(theme.warn).add_modifier(Modifier::BOLD)
                }
                WorkspaceTrustLineKind::DiffAdd => Style::default().fg(theme.diff_add),
                WorkspaceTrustLineKind::DiffRemove => Style::default().fg(theme.diff_del),
                WorkspaceTrustLineKind::DiffHunk => Style::default().fg(theme.diff_hunk),
            };
            Line::styled(line.text.as_str(), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(visible), regions[1]);

    let hint_style = if app.is_workspace_trust_guarded() {
        Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
    } else {
        Style::default()
            .fg(theme.muted)
            .remove_modifier(Modifier::DIM)
    };
    frame.render_widget(
        Paragraph::new(hint)
            .wrap(Wrap { trim: false })
            .style(hint_style),
        regions[2],
    );
}

fn provider_wizard(
    frame: &mut Frame<'_>,
    app: &App,
    wizard: &ProviderWizardState,
    area: Rect,
    theme: &Theme,
) {
    let compact = area.height < 16 || area.width < 46;
    match wizard.step {
        ProviderWizardStep::ConfiguredProviders => {
            let profiles = app.options.config.model_profiles();
            let active_profile = app
                .entries
                .get(app.selected)
                .and_then(|e| {
                    e.session
                        .as_ref()
                        .and_then(|s| s.active_profile())
                        .or_else(|| e.profile().map(str::to_owned))
                })
                .or_else(|| app.options.profile.clone())
                .or_else(|| app.options.config.default_profile().map(str::to_owned));
            let default_profile = app.options.config.default_profile();
            let intro_rows = if profiles.is_empty() { 1u16 } else { 0u16 };
            let rows = Layout::vertical([
                Constraint::Length(2),
                Constraint::Length(intro_rows),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new("Model providers").style(
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                rows[0],
            );
            if intro_rows > 0 {
                frame.render_widget(
                    Paragraph::new("No model providers configured yet.")
                        .style(Style::default().fg(theme.muted)),
                    rows[1],
                );
            }
            let mut items: Vec<ListItem<'_>> = profiles
                .iter()
                .map(|(name, profile)| {
                    let escaped_name = crate::transcript::display_single_line(name);
                    let mut badges = String::new();
                    if active_profile.as_deref() == Some(name.as_str()) {
                        badges.push_str("  [active]");
                    }
                    if default_profile == Some(name.as_str()) {
                        badges.push_str("  [default]");
                    }
                    let title = format!("{escaped_name}  ({}){badges}", profile.provider.as_str());
                    if compact {
                        ListItem::new(Line::from(title))
                    } else {
                        let avail = profile.available_models();
                        let primary = avail.first().map_or_else(
                            || crate::transcript::display_single_line(&profile.model),
                            |m| crate::transcript::display_single_line(m),
                        );
                        let models_label = if avail.len() > 1 {
                            format!("{primary} (+{})", avail.len() - 1)
                        } else {
                            primary
                        };
                        let cred_label = match &profile.credential {
                            tars_core::definition::CredentialRef::Store(cred_name) => {
                                match &app.credential_store_cache {
                                    crate::app::provider::CredentialStoreCache::Unknown => {
                                        "stored".to_owned()
                                    }
                                    crate::app::provider::CredentialStoreCache::Loaded(_)
                                        if app.credential_store_cache.contains(cred_name) =>
                                    {
                                        "stored".to_owned()
                                    }
                                    _ => format!(
                                        "missing cred '{}'",
                                        crate::transcript::display_single_line(cred_name)
                                    ),
                                }
                            }
                            tars_core::definition::CredentialRef::Environment(var) => {
                                format!("env:{}", crate::transcript::display_single_line(var))
                            }
                        };
                        let mut detail = format!("  {models_label} · {cred_label}");
                        if let Some(tokens) = profile.effective_max_output_tokens(&profile.model) {
                            detail.push_str(&format!(" · max_output_tokens {tokens}"));
                        }
                        if let Some(window) = profile.effective_context_window(&profile.model) {
                            detail.push_str(&format!(" · context_window {window}"));
                        }
                        if profile.endpoint.is_some() {
                            detail.push_str(" · custom endpoint");
                        }
                        ListItem::new(vec![
                            Line::from(title),
                            Line::styled(detail, Style::default().fg(theme.muted)),
                        ])
                    }
                })
                .collect();
            items.push(if compact {
                ListItem::new(Line::from("+ Add model provider"))
            } else {
                ListItem::new(vec![
                    Line::from("+ Add model provider"),
                    Line::styled(
                        "  Choose a built-in preset or configure a custom provider",
                        Style::default().fg(theme.muted),
                    ),
                ])
            });
            let mut state = ListState::default()
                .with_selected(Some(wizard.configured_cursor.min(items.len() - 1)));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("❯ ")
                    .highlight_style(list_highlight_style(theme)),
                rows[2],
                &mut state,
            );
            let hint = if compact {
                "↑↓/jk · Enter · Esc"
            } else {
                "↑↓ / j k select · Enter edit / add · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(theme.muted)),
                rows[3],
            );
        }
        ProviderWizardStep::SelectPreset => {
            let rows = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new("Add model provider (1/4 · select preset)").style(
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                rows[0],
            );
            let profiles = app.options.config.model_profiles();
            let mut items: Vec<ListItem<'_>> = tars_core::config::PROVIDER_PRESETS
                .iter()
                .map(|preset| {
                    let configured = profiles.contains_key(preset.id)
                        || app.credential_store_cache.contains(preset.id);
                    let badge = if configured { "  [configured]" } else { "" };
                    ListItem::new(Line::from(format!(
                        "{}  ({}){badge}",
                        preset.label,
                        preset.provider.as_str()
                    )))
                })
                .collect();
            items.push(if compact {
                ListItem::new(Line::from("Custom provider"))
            } else {
                ListItem::new(vec![
                    Line::from("Custom provider"),
                    Line::styled(
                        "  Configure protocol, endpoint URL, API key, and models",
                        Style::default().fg(theme.muted),
                    ),
                ])
            });
            let mut state = ListState::default()
                .with_selected(Some(wizard.selected_preset.min(items.len() - 1)));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("❯ ")
                    .highlight_style(list_highlight_style(theme)),
                rows[1],
                &mut state,
            );
            let hint = if compact {
                "↑↓/jk · Enter · Esc"
            } else {
                "↑↓ / j k select · Enter next · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(theme.muted)),
                rows[2],
            );
        }
        ProviderWizardStep::Configure => {
            let fields = wizard.fields();
            let active_idx = wizard.active_field.min(fields.len().saturating_sub(1));
            let ultra_compact = area.height < 10;
            let info_rows = if wizard.is_custom || compact || ultra_compact {
                0u16
            } else {
                1u16
            };
            let title_rows = if ultra_compact { 1u16 } else { 2u16 };
            let field_height = if ultra_compact { 2u16 } else { 3u16 };
            let hint_rows = if compact || ultra_compact { 1u16 } else { 2u16 };
            let error_reserve = if ultra_compact { 0u16 } else { 1u16 };
            let field_slots_avail = area
                .height
                .saturating_sub(title_rows + info_rows + error_reserve + hint_rows);
            let shown: Vec<usize> =
                if usize::from(field_slots_avail) < fields.len() * usize::from(field_height) {
                    vec![active_idx]
                } else {
                    (0..fields.len()).collect()
                };
            let mut sizes = vec![Constraint::Length(title_rows)];
            if info_rows > 0 {
                sizes.push(Constraint::Length(info_rows));
            }
            sizes.extend(std::iter::repeat_n(
                Constraint::Length(field_height),
                shown.len(),
            ));
            sizes.push(Constraint::Min(error_reserve));
            sizes.push(Constraint::Length(hint_rows));
            let rows = Layout::vertical(sizes).split(area);

            let title = if wizard.editing_existing {
                format!(
                    "Edit provider: {} (2/4)",
                    crate::transcript::display_single_line(&wizard.profile_name)
                )
            } else if wizard.is_custom {
                "Configure custom provider (2/4)".to_owned()
            } else {
                format!("Configure {} (2/4)", wizard.preset_label)
            };
            frame.render_widget(
                Paragraph::new(title).style(
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                rows[0],
            );

            let mut row_cursor = 1;
            if info_rows > 0 {
                let info_line = if wizard.editing_existing {
                    format!(
                        "Profile: {}  (leave API key blank to keep stored credential)",
                        crate::transcript::display_single_line(&wizard.profile_name)
                    )
                } else {
                    format!(
                        "Provider: {} ({})",
                        wizard.preset_label,
                        wizard.provider.as_str()
                    )
                };
                frame.render_widget(
                    Paragraph::new(Line::styled(info_line, Style::default().fg(theme.muted))),
                    rows[row_cursor],
                );
                row_cursor += 1;
            }

            let existing_cred = wizard.effective_existing_credential(&app.options.config);
            for &idx in &shown {
                let kind = fields[idx];
                let active = idx == active_idx;
                let (label, value_display) = match kind {
                    ProviderFieldKind::Protocol => (
                        "Protocol (←/→/Space)".to_owned(),
                        format!("◀ {} ▶", wizard.provider.as_str()),
                    ),
                    ProviderFieldKind::Endpoint => (
                        "Endpoint (full HTTP/HTTPS URL)".to_owned(),
                        wizard.endpoint.clone(),
                    ),
                    ProviderFieldKind::ProfileName => (
                        "Profile / credential name".to_owned(),
                        wizard.profile_name.clone(),
                    ),
                    ProviderFieldKind::ApiKey => {
                        let suffix = if wizard.ollama_default_hint {
                            " [local default · replace if your server requires auth]".to_owned()
                        } else if wizard.api_key.is_empty() {
                            match &existing_cred {
                                Some(tars_core::definition::CredentialRef::Store(name))
                                    if matches!(
                                        app.credential_store_cache,
                                        crate::app::provider::CredentialStoreCache::Unknown
                                    ) || app.credential_store_cache.contains(name) =>
                                {
                                    " [stored · leave blank to keep]".to_owned()
                                }
                                Some(tars_core::definition::CredentialRef::Store(name)) => {
                                    format!(
                                        " [missing stored credential '{}']",
                                        crate::transcript::display_single_line(name)
                                    )
                                }
                                Some(tars_core::definition::CredentialRef::Environment(var)) => {
                                    format!(
                                        " [env:{} · enter key to migrate]",
                                        crate::transcript::display_single_line(var)
                                    )
                                }
                                None if app
                                    .credential_store_cache
                                    .contains(wizard.profile_name.trim()) =>
                                {
                                    " [stored · leave blank to keep]".to_owned()
                                }
                                None => String::new(),
                            }
                        } else {
                            String::new()
                        };
                        (format!("API Key{suffix}"), wizard.masked_api_key())
                    }
                };
                let block = Block::default()
                    .borders(Borders::BOTTOM)
                    .title(label)
                    .border_style(Style::default().fg(if active {
                        theme.accent
                    } else {
                        theme.muted
                    }));
                let inner = block.inner(rows[row_cursor]);
                frame.render_widget(block, rows[row_cursor]);
                let display = if active && kind != ProviderFieldKind::Protocol {
                    format!("{value_display}▏")
                } else {
                    value_display
                };
                let style = if active && kind == ProviderFieldKind::Protocol {
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                frame.render_widget(Paragraph::new(display).style(style), inner);
                row_cursor += 1;
            }

            frame.render_widget(
                Paragraph::new(wizard.error.as_str())
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme.warn)),
                rows[row_cursor],
            );
            let hint = if wizard.saving {
                "Saving configuration and 0600 credentials..."
            } else if compact {
                "Tab field · Enter next · Ctrl-S save · Esc back"
            } else if wizard.is_custom || wizard.editing_existing {
                "Tab / ↑↓ field · ←/→/Space protocol · Enter next · Ctrl-S save · Esc back"
            } else {
                "Tab / ↑↓ field · Enter next · Ctrl-S save · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint)
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme.muted)),
                rows[row_cursor + 1],
            );
        }
        ProviderWizardStep::SelectModels => {
            let ultra_compact = area.height < 10;
            let header_rows = if ultra_compact { 2u16 } else { 3u16 };
            let error_rows = if wizard.error.is_empty()
                && !matches!(wizard.model_fetch_status, ModelFetchStatus::Failed(_))
            {
                0u16
            } else if ultra_compact {
                1u16
            } else {
                2u16
            };
            let hint_rows = if compact || ultra_compact { 1u16 } else { 2u16 };
            let rows = Layout::vertical([
                Constraint::Length(header_rows),
                Constraint::Min(1),
                Constraint::Length(error_rows),
                Constraint::Length(hint_rows),
            ])
            .split(area);

            let profile_label = crate::transcript::display_single_line(&wizard.profile_name);
            let spinner = SPINNER_FRAMES[(app.spinner_tick as usize) % SPINNER_FRAMES.len()];
            let status_span = match &wizard.model_fetch_status {
                ModelFetchStatus::Idle => Span::styled(
                    format!(" · {} selected", wizard.selected_models.len()),
                    Style::default().fg(theme.muted),
                ),
                ModelFetchStatus::Fetching => Span::styled(
                    format!(" · {spinner} Fetching models…"),
                    Style::default().fg(theme.accent),
                ),
                ModelFetchStatus::Loaded => Span::styled(
                    format!(
                        " · {} found · {} selected",
                        wizard.fetched_models.len(),
                        wizard.selected_models.len()
                    ),
                    Style::default().fg(theme.muted),
                ),
                ModelFetchStatus::Failed(_) => Span::styled(
                    " · /models unavailable (manual fallback)",
                    Style::default().fg(theme.warn),
                ),
            };
            let query_escaped = crate::transcript::display_single_line(&wizard.model_query);
            let mut header_lines = vec![Line::from(vec![
                Span::styled(
                    format!("Select models · {profile_label} (3/4)"),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                status_span,
            ])];
            header_lines.push(Line::from(vec![
                Span::styled("Filter: /", Style::default().fg(theme.muted)),
                Span::raw(format!("{query_escaped}▏")),
            ]));
            frame.render_widget(Paragraph::new(header_lines), rows[0]);

            let candidates = wizard.visible_model_candidates();
            if candidates.is_empty() {
                let empty_msg = match &wizard.model_fetch_status {
                    ModelFetchStatus::Fetching => {
                        format!("{spinner} Fetching models… (or type a model ID)")
                    }
                    _ => "No matching models. Type a model ID to use it, or Ctrl-R to retry."
                        .to_owned(),
                };
                frame.render_widget(
                    Paragraph::new(empty_msg)
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(theme.muted)),
                    rows[1],
                );
            } else {
                let max_item_width = usize::from(rows[1].width).saturating_sub(2);
                let items: Vec<ListItem<'_>> = candidates
                    .iter()
                    .map(|candidate| {
                        let escaped_id = crate::transcript::display_single_line(&candidate.id);
                        if candidate.is_custom_entry {
                            let spans = super::surface::truncate_spans_display_width(
                                vec![Span::styled(
                                    format!("+ Use custom model \"{escaped_id}\""),
                                    Style::default().fg(theme.accent),
                                )],
                                max_item_width,
                                theme,
                            );
                            return ListItem::new(Line::from(spans));
                        }
                        let checked = wizard.selected_models.iter().any(|m| m == &candidate.id);
                        let mark = if checked { "[x]" } else { "[ ]" };
                        let is_default = wizard
                            .selected_models
                            .first()
                            .is_some_and(|m| m == &candidate.id);
                        let default_badge = if is_default { " (default)" } else { "" };
                        let mut spans =
                            vec![Span::raw(format!("{mark} {escaped_id}{default_badge}"))];
                        if !compact {
                            let display = candidate
                                .display_name
                                .as_deref()
                                .map(crate::transcript::display_single_line)
                                .filter(|name| !name.is_empty() && name != &escaped_id);
                            let owner = candidate
                                .owned_by
                                .as_deref()
                                .map(crate::transcript::display_single_line)
                                .filter(|own| !own.is_empty());
                            let meta = match (display, owner) {
                                (Some(d), Some(o)) => Some(format!("  {d} · {o}")),
                                (Some(d), None) => Some(format!("  {d}")),
                                (None, Some(o)) => Some(format!("  {o}")),
                                (None, None) => None,
                            };
                            if let Some(meta) = meta {
                                spans.push(Span::styled(meta, Style::default().fg(theme.muted)));
                            }
                        }
                        ListItem::new(Line::from(super::surface::truncate_spans_display_width(
                            spans,
                            max_item_width,
                            theme,
                        )))
                    })
                    .collect();
                let mut state = ListState::default()
                    .with_selected(Some(wizard.model_cursor.min(items.len() - 1)));
                frame.render_stateful_widget(
                    List::new(items).highlight_symbol("❯ ").highlight_style(
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    rows[1],
                    &mut state,
                );
            }

            if error_rows > 0 {
                let err_text = if !wizard.error.is_empty() {
                    crate::transcript::display_single_line(&wizard.error)
                } else if let ModelFetchStatus::Failed(err) = &wizard.model_fetch_status {
                    format!(
                        "Model discovery failed: {} (type model ID or Ctrl-R to retry)",
                        crate::transcript::display_single_line(err)
                    )
                } else {
                    String::new()
                };
                frame.render_widget(
                    Paragraph::new(err_text)
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(theme.warn)),
                    rows[2],
                );
            }

            let hint = if wizard.saving {
                "Saving configuration and 0600 credentials..."
            } else if compact {
                "↑↓ · Space [x] · Enter next · Ctrl-R retry · Esc back"
            } else {
                "↑↓ select · Space toggle [x] · Type to filter/custom · Ctrl-R retry · Enter next · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint)
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme.muted)),
                rows[3],
            );
        }
        ProviderWizardStep::ConfigureModels => {
            let ultra_compact = area.height < 10;
            let header_rows = if ultra_compact { 1u16 } else { 2u16 };
            let status_message = if !wizard.error.is_empty() {
                Some((wizard.error.as_str(), theme.warn))
            } else if !wizard.notice.is_empty() {
                Some((wizard.notice.as_str(), theme.accent))
            } else {
                None
            };
            let status_rows = if status_message.is_some() { 1u16 } else { 0u16 };
            let hint_rows = if compact || ultra_compact { 1u16 } else { 2u16 };
            let rows = Layout::vertical([
                Constraint::Length(header_rows),
                Constraint::Min(1),
                Constraint::Length(status_rows),
                Constraint::Length(hint_rows),
            ])
            .split(area);

            let profile_label = crate::transcript::display_single_line(&wizard.profile_name);
            let mut header_lines = vec![Line::from(vec![
                Span::styled(
                    format!("Configure models · {profile_label} (4/4)"),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" · {} selected", wizard.pending_models.len()),
                    Style::default().fg(theme.muted),
                ),
            ])];
            if !ultra_compact {
                header_lines.push(Line::styled(
                    "Set max_output_tokens, context_window, thinking efforts, and default effort per model",
                    Style::default().fg(theme.muted),
                ));
            }
            frame.render_widget(Paragraph::new(header_lines), rows[0]);

            let body_area = rows[1];
            let max_item_width = usize::from(body_area.width);
            let model_count = wizard.pending_models.len();
            let slots_per_model = crate::app::provider::MODEL_CONFIG_SLOT_COUNT;
            let total_fields = model_count * slots_per_model;
            if total_fields > 0 {
                let cursor = wizard.model_config_cursor.min(total_fields - 1);
                let active_model_idx = cursor / slots_per_model;
                let active_slot = cursor % slots_per_model;
                let effort_cursor = wizard.effort_cursor.min(4);
                let is_anthropic = wizard.provider == tars_core::definition::Provider::Anthropic;

                let active_card_lines = if body_area.height >= 5 {
                    5usize
                } else if body_area.height >= 2 {
                    2usize
                } else {
                    1usize
                };

                // Accordion: only the active model expands when >= 2 models are selected;
                // sibling models collapse to 1-line summaries and center around the active card.
                let body_height = usize::from(body_area.height);
                let (start_idx, end_idx) = if model_count == 1 {
                    (0usize, 1usize)
                } else {
                    let sibling_slots = body_height.saturating_sub(active_card_lines);
                    let mut above = (sibling_slots / 2).min(active_model_idx);
                    let below = (sibling_slots.saturating_sub(above))
                        .min(model_count.saturating_sub(active_model_idx + 1));
                    let extra_above = sibling_slots
                        .saturating_sub(above + below)
                        .min(active_model_idx.saturating_sub(above));
                    above += extra_above;
                    (active_model_idx - above, active_model_idx + 1 + below)
                };

                let mut body_lines: Vec<Line<'_>> = Vec::new();
                for (m_idx, model_id) in wizard
                    .pending_models
                    .iter()
                    .enumerate()
                    .take(end_idx)
                    .skip(start_idx)
                {
                    let is_model_active = m_idx == active_model_idx;
                    let escaped_id = crate::transcript::display_single_line(model_id);
                    let default_tag = if m_idx == 0 { " (default)" } else { "" };
                    let draft = wizard.model_limit_drafts.get(model_id);
                    let max_val = draft.map_or("", |d| d.max_output_tokens.as_str());
                    let ctx_val = draft.map_or("", |d| d.context_window.as_str());
                    let efforts = draft.map_or([true; 5], |d| d.efforts);
                    let default_effort = draft.and_then(|d| d.default_reasoning_effort.as_deref());

                    if !is_model_active && model_count >= 2 {
                        let max_summary = if max_val.is_empty() { "unset" } else { max_val };
                        let ctx_summary = if ctx_val.is_empty() { "unset" } else { ctx_val };
                        let think_summary = draft.map_or_else(
                            || "all".to_owned(),
                            crate::app::provider::ModelLimitsDraft::summary_efforts,
                        );
                        let def_suffix = default_effort
                            .map(|d| format!(" · def {d}"))
                            .unwrap_or_default();
                        body_lines.push(Line::from(super::surface::truncate_spans_display_width(
                            vec![
                                Span::styled(
                                    format!("  ▸ {escaped_id}{default_tag}"),
                                    Style::default().fg(theme.muted),
                                ),
                                Span::styled(
                                    format!(
                                        " · max {max_summary} · ctx {ctx_summary} · think {think_summary}{def_suffix}"
                                    ),
                                    Style::default().fg(theme.muted),
                                ),
                            ],
                            max_item_width,
                            theme,
                        )));
                        continue;
                    }

                    if active_card_lines > 1 {
                        body_lines.push(Line::from(super::surface::truncate_spans_display_width(
                            vec![Span::styled(
                                format!("❯ {escaped_id}{default_tag}"),
                                Style::default()
                                    .fg(theme.accent)
                                    .add_modifier(Modifier::BOLD),
                            )],
                            max_item_width,
                            theme,
                        )));
                    }

                    let render_limit_line =
                        |label: &str, val: &str, focused: bool| -> Line<'static> {
                            let prefix = if compact { "  " } else { "│ " };
                            let label_style = if focused {
                                Style::default()
                                    .fg(theme.accent)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                Style::default().fg(theme.muted)
                            };
                            let mut spans = vec![
                                Span::styled(prefix.to_owned(), Style::default().fg(theme.accent)),
                                Span::styled(format!("{label}: "), label_style),
                            ];
                            if focused {
                                spans.push(Span::raw(format!("{val}▏")));
                            } else if val.is_empty() {
                                spans.push(Span::styled(
                                    "(unset)".to_owned(),
                                    Style::default().fg(theme.muted),
                                ));
                            } else {
                                spans.push(Span::raw(val.to_owned()));
                            }
                            Line::from(super::surface::truncate_spans_display_width(
                                spans,
                                max_item_width,
                                theme,
                            ))
                        };

                    let max_label = if compact {
                        if is_anthropic {
                            "Max out (req)"
                        } else {
                            "Max out"
                        }
                    } else if is_anthropic {
                        "Max output tokens (required)"
                    } else {
                        "Max output tokens (optional)"
                    };
                    let ctx_label = if compact {
                        "Context"
                    } else {
                        "Context window (optional)"
                    };

                    if active_card_lines == 5 {
                        body_lines.push(render_limit_line(max_label, max_val, active_slot == 0));
                        body_lines.push(render_limit_line(ctx_label, ctx_val, active_slot == 1));
                        body_lines.push(render_effort_chips_line(
                            efforts,
                            effort_cursor,
                            active_slot == 2,
                            max_item_width,
                            theme,
                        ));
                        body_lines.push(render_default_effort_line(
                            default_effort,
                            active_slot == 3,
                            max_item_width,
                            compact,
                            theme,
                        ));
                    } else {
                        match active_slot {
                            0 => body_lines.push(render_limit_line(max_label, max_val, true)),
                            1 => body_lines.push(render_limit_line(ctx_label, ctx_val, true)),
                            2 => body_lines.push(render_effort_chips_line(
                                efforts,
                                effort_cursor,
                                true,
                                max_item_width,
                                theme,
                            )),
                            _ => body_lines.push(render_default_effort_line(
                                default_effort,
                                true,
                                max_item_width,
                                compact,
                                theme,
                            )),
                        }
                    }
                }
                frame.render_widget(Paragraph::new(body_lines), body_area);
            }

            if let Some((msg, color)) = status_message {
                frame.render_widget(
                    Paragraph::new(crate::transcript::display_single_line(msg))
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(color)),
                    rows[2],
                );
            }

            let hint = if wizard.saving {
                "Saving configuration and 0600 credentials..."
            } else if active_slot_is_effort(wizard) {
                if compact {
                    "Space/1-5/←→ toggle · a/n all/none · Ctrl-A sync · Enter save"
                } else {
                    "Space/1-5/←→ toggle · a all · n none · Ctrl-A sync all · Enter save · Esc back"
                }
            } else if active_slot_is_default_effort(wizard) {
                if compact {
                    "←→/Space cycle · d auto · Ctrl-A sync · Enter save"
                } else {
                    "←→/Space cycle default · d auto · PgUp/PgDn model · Ctrl-A sync all · Enter save · Esc back"
                }
            } else if compact {
                "Tab/↑↓ field · PgUp/Dn model · Ctrl-A sync · Enter save · Esc"
            } else {
                "Tab/↑↓ field · PgUp/PgDn model · Ctrl-A sync all · Enter/Ctrl-S save · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint)
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme.muted)),
                rows[3],
            );
        }
    }
}

fn mcp_panel(frame: &mut Frame<'_>, panel: &McpPanelState, area: Rect, theme: &Theme) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    if let Some(form) = &panel.add_form {
        mcp_add_form(frame, panel, form, area, theme);
        return;
    }

    let rows = panel.rows();
    let compact = area.height < 16 || area.width < 54;
    let ws_banner = panel.workspace_report.as_ref().and_then(|report| {
        if let Some(reason) = &report.malformed_reason {
            Some((
                true,
                format!(
                    "Workspace .tars/mcp.json: malformed ({})",
                    tars_core::permission::escape_untrusted_text(reason)
                ),
            ))
        } else if !report.trusted {
            let count = panel.workspace_pending_servers.len();
            Some((
                false,
                format!(
                    "Workspace .tars/mcp.json: untrusted ({count} pending server(s); not started)"
                ),
            ))
        } else {
            None
        }
    });
    let status_banner = panel
        .error
        .as_deref()
        .map(|err| (true, err.to_owned()))
        .or_else(|| panel.busy.clone().map(|busy| (false, busy)))
        .or_else(|| panel.notice.clone().map(|note| (false, note)))
        .or_else(|| {
            panel
                .config_path_error
                .clone()
                .map(|err| (false, format!("mcp.json: {err}")))
        });

    let ws_rows = u16::from(ws_banner.is_some());
    let status_rows = u16::from(status_banner.is_some());
    let layout = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(ws_rows),
        Constraint::Min(1),
        Constraint::Length(status_rows),
        Constraint::Length(1),
    ])
    .split(area);

    let title_path = panel
        .config_path
        .as_ref()
        .map(|p| {
            format!(
                " · {}",
                crate::transcript::display_single_line(&p.display().to_string())
            )
        })
        .unwrap_or_default();
    let header = Line::from(super::surface::truncate_spans_display_width(
        vec![
            Span::styled(
                format!("MCP servers ({})", rows.len()),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(title_path, Style::default().fg(theme.muted)),
        ],
        usize::from(layout[0].width),
        theme,
    ));
    frame.render_widget(Paragraph::new(header), layout[0]);

    if let Some((is_err, text)) = ws_banner {
        let style = if is_err {
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.warn)
        };
        frame.render_widget(
            Paragraph::new(crate::transcript::display_single_line(&text)).style(style),
            layout[1],
        );
    }

    let body_area = layout[2];
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(
                "No MCP servers configured or active. Press 'a' to add one to mcp.json.",
            )
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(theme.muted)),
            body_area,
        );
    } else {
        let (list_area, detail_area) = if panel.expanded && body_area.height >= 7 {
            let list_height = ((rows.len() as u16) + 1).min(body_area.height / 2).max(3);
            let split = Layout::vertical([Constraint::Length(list_height), Constraint::Min(4)])
                .split(body_area);
            (split[0], Some(split[1]))
        } else {
            (body_area, None)
        };

        let max_item_width = usize::from(list_area.width).saturating_sub(2);
        let items: Vec<ListItem<'_>> = rows
            .iter()
            .map(|row| {
                let id_esc = tars_core::permission::escape_untrusted_text(&row.id);
                let badge_style = match row.status_badge {
                    "connected" => Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
                    "failed" => Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
                    "disabled" => Style::default().fg(theme.muted),
                    _ => Style::default().fg(theme.warn),
                };
                let mut spans = vec![
                    Span::raw(format!("{id_esc}  ")),
                    Span::styled(format!("[{}]", row.status_badge), badge_style),
                    Span::styled(
                        format!("  ({})", row.transport.as_str()),
                        Style::default().fg(theme.muted),
                    ),
                ];
                if row.in_session {
                    spans.push(Span::styled(
                        format!(
                            "  {} ready · {} skipped",
                            row.ready_tool_count, row.skipped_tool_count
                        ),
                        Style::default().fg(theme.muted),
                    ));
                }
                if !compact
                    && let Some(status) = &row.status
                    && let Some(reason) = &status.reason
                {
                    spans.push(Span::styled(
                        format!(
                            "  · {}",
                            tars_core::permission::escape_untrusted_text(reason)
                        ),
                        Style::default().fg(if row.enabled { theme.err } else { theme.muted }),
                    ));
                }
                ListItem::new(Line::from(super::surface::truncate_spans_display_width(
                    spans,
                    max_item_width,
                    theme,
                )))
            })
            .collect();
        let mut state =
            ListState::default().with_selected(Some(panel.selected.min(items.len() - 1)));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("❯ ")
                .highlight_style(list_highlight_style(theme)),
            list_area,
            &mut state,
        );

        if let Some(detail_rect) = detail_area {
            let block = Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(theme.muted))
                .title(Span::styled(" Details ", Style::default().fg(theme.accent)));
            let inner = block.inner(detail_rect);
            frame.render_widget(block, detail_rect);
            if inner.height > 0 && inner.width > 0 {
                let details = panel.detail_lines_for_selected();
                let visible_h = usize::from(inner.height);
                let max_scroll = details.len().saturating_sub(visible_h);
                let scroll = panel.detail_scroll.min(max_scroll);
                let lines: Vec<Line<'_>> = details
                    .into_iter()
                    .skip(scroll)
                    .take(visible_h)
                    .map(|line| {
                        let style = match line.kind {
                            McpDetailLineKind::Heading => Style::default()
                                .fg(theme.accent)
                                .add_modifier(Modifier::BOLD),
                            McpDetailLineKind::Normal => Style::default().fg(theme.primary),
                            McpDetailLineKind::Muted => Style::default().fg(theme.muted),
                            McpDetailLineKind::Ok => Style::default().fg(theme.ok),
                            McpDetailLineKind::Err => Style::default().fg(theme.err),
                            McpDetailLineKind::Warn => Style::default().fg(theme.warn),
                        };
                        Line::styled(line.text, style)
                    })
                    .collect();
                frame.render_widget(Paragraph::new(lines), inner);
            }
        }
    }

    if let Some((is_err, text)) = status_banner {
        let style = if is_err {
            Style::default().fg(theme.err)
        } else if panel.busy.is_some() {
            Style::default().fg(theme.accent)
        } else {
            Style::default().fg(theme.muted)
        };
        frame.render_widget(
            Paragraph::new(crate::transcript::display_single_line(&text)).style(style),
            layout[3],
        );
    }

    let hint = if compact {
        "↑↓ · Enter · r · Space · a · Esc"
    } else if panel.expanded {
        "↑↓/jk select · Enter collapse · PgUp/PgDn scroll · r reconnect · Space enable/disable · a add · Esc close"
    } else {
        "↑↓/jk select · Enter details · r reconnect · Space enable/disable · a add · Esc close"
    };
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().fg(theme.muted)),
        layout[4],
    );
}

fn mcp_add_form(
    frame: &mut Frame<'_>,
    panel: &McpPanelState,
    form: &crate::app::mcp::McpAddForm,
    area: Rect,
    theme: &Theme,
) {
    let err_rows = u16::from(form.error.is_some());
    let layout = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(err_rows),
        Constraint::Length(1),
    ])
    .split(area);

    let target_label = panel
        .config_path
        .as_ref()
        .map(|p| crate::transcript::display_single_line(&p.display().to_string()))
        .unwrap_or_else(|| "disabled (--no-config)".to_owned());
    let header = Line::from(super::surface::truncate_spans_display_width(
        vec![
            Span::styled(
                "Add MCP server to mcp.json",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" · {target_label}"),
                Style::default().fg(theme.muted),
            ),
        ],
        usize::from(layout[0].width),
        theme,
    ));
    frame.render_widget(Paragraph::new(header), layout[0]);

    let fields = form.fields();
    let max_width = usize::from(layout[1].width);
    let mut field_lines = Vec::with_capacity(fields.len() + 1);
    for (idx, field) in fields.iter().enumerate() {
        let focused = idx == form.active_field;
        let marker = if focused { "❯ " } else { "  " };
        let label_style = if focused {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted)
        };
        let value = form.field_value(*field);
        let display_value = match field {
            McpAddField::Env | McpAddField::Headers => mask_kv_for_display(&value),
            _ => crate::transcript::display_single_line(&value),
        };
        let value_span = if matches!(field, McpAddField::Transport | McpAddField::Approval) {
            Span::styled(
                format!("[{display_value}] (Space/←→ toggle)"),
                Style::default().fg(if focused { theme.primary } else { theme.muted }),
            )
        } else if focused {
            Span::raw(format!("{display_value}▏"))
        } else if display_value.is_empty() {
            Span::styled("(empty)", Style::default().fg(theme.muted))
        } else {
            Span::raw(display_value)
        };
        field_lines.push(Line::from(super::surface::truncate_spans_display_width(
            vec![
                Span::styled(format!("{marker}{}: ", field.label()), label_style),
                value_span,
            ],
            max_width,
            theme,
        )));
    }
    field_lines.push(Line::styled(
        "  Note: secrets in env/headers must use ${VAR} templates; saving updates mcp.json only.",
        Style::default().fg(theme.muted),
    ));
    frame.render_widget(Paragraph::new(field_lines), layout[1]);

    if let Some(err) = &form.error {
        frame.render_widget(
            Paragraph::new(crate::transcript::display_single_line(err))
                .style(Style::default().fg(theme.err)),
            layout[2],
        );
    }

    let hint = if form.saving {
        "Validating and saving mcp.json..."
    } else {
        "Tab/↑↓ field · Space toggle · Enter save · Esc back"
    };
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().fg(theme.muted)),
        layout[3],
    );
}

fn mask_kv_for_display(raw: &str) -> String {
    const SECRET_WORDS: &[&str] = &[
        "token",
        "key",
        "apikey",
        "secret",
        "password",
        "passwd",
        "credential",
        "credentials",
        "authorization",
    ];
    let escaped = crate::transcript::display_single_line(raw);
    escaped
        .split(',')
        .map(|segment| {
            let Some((key, val)) = segment.split_once('=') else {
                return segment.to_owned();
            };
            let is_secret_key = key.split(['_', '-']).any(|part| {
                let lower = part.trim().to_ascii_lowercase();
                SECRET_WORDS.iter().any(|w| *w == lower)
            });
            let trimmed_val = val.trim();
            let looks_like_template = trimmed_val.contains("${");
            if is_secret_key && !trimmed_val.is_empty() && !looks_like_template {
                format!("{key}={}", "•".repeat(val.chars().count()))
            } else {
                segment.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn active_slot_is_effort(wizard: &ProviderWizardState) -> bool {
    !wizard.pending_models.is_empty()
        && wizard.model_config_cursor % crate::app::provider::MODEL_CONFIG_SLOT_COUNT == 2
}

fn active_slot_is_default_effort(wizard: &ProviderWizardState) -> bool {
    !wizard.pending_models.is_empty()
        && wizard.model_config_cursor % crate::app::provider::MODEL_CONFIG_SLOT_COUNT == 3
}

fn render_default_effort_line(
    default_effort: Option<&str>,
    focused: bool,
    max_width: usize,
    compact: bool,
    theme: &Theme,
) -> Line<'static> {
    let prefix = if compact { "  " } else { "│ " };
    let label = if compact {
        "Default: "
    } else {
        "Default effort: "
    };
    let label_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };
    let val_text = default_effort.unwrap_or("auto");
    let val_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else if default_effort.is_some() {
        Style::default().fg(theme.primary)
    } else {
        Style::default().fg(theme.muted)
    };
    let mut spans = vec![
        Span::styled(prefix.to_owned(), Style::default().fg(theme.accent)),
        Span::styled(label.to_owned(), label_style),
        Span::styled(format!("< {val_text} >"), val_style),
    ];
    if !compact && default_effort.is_none() {
        spans.push(Span::styled(
            " (profile or last used)".to_owned(),
            Style::default().fg(theme.muted),
        ));
    }
    Line::from(super::surface::truncate_spans_display_width(
        spans, max_width, theme,
    ))
}

fn render_effort_chips_line(
    efforts: [bool; 5],
    effort_cursor: usize,
    focused: bool,
    max_width: usize,
    theme: &Theme,
) -> Line<'static> {
    const FULL_LABELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
    const COMPACT_LABELS: [&str; 5] = ["L", "M", "H", "XH", "Max"];

    let full_chips: Vec<String> = (0..5)
        .map(|i| {
            let mark = if efforts[i] { '✓' } else { ' ' };
            format!("[{mark}] {}", FULL_LABELS[i])
        })
        .collect();
    let full_prefix = "│ Thinking: ";
    let full_chips_width: usize = full_chips.iter().map(|s| s.chars().count()).sum::<usize>() + 4;
    let use_full = full_prefix.chars().count() + full_chips_width <= max_width;

    let (prefix_str, chips): (&str, Vec<String>) = if use_full {
        (full_prefix, full_chips)
    } else {
        let compact_prefix = if max_width < 40 {
            "Think: "
        } else {
            "│ Think: "
        };
        let compact_chips = (0..5)
            .map(|i| {
                let mark = if efforts[i] { '✓' } else { ' ' };
                format!("[{mark}]{}", COMPACT_LABELS[i])
            })
            .collect();
        (compact_prefix, compact_chips)
    };

    let prefix_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };

    let prefix_width = prefix_str.chars().count();
    let available = max_width.saturating_sub(prefix_width);
    let mut start = 0usize;
    let mut end = 4usize;

    let total_all: usize = chips.iter().map(|s| s.chars().count()).sum::<usize>() + 4;
    if total_all > available {
        let cursor = effort_cursor.min(4);
        start = cursor;
        end = cursor;
        let mut used = chips[cursor].chars().count();
        loop {
            let mut grew = false;
            if end < 4 {
                let add = 1 + chips[end + 1].chars().count();
                let left_arrow = if start > 0 { 2 } else { 0 };
                let right_arrow = if end + 1 < 4 { 2 } else { 0 };
                if used + add + left_arrow + right_arrow <= available {
                    end += 1;
                    used += add;
                    grew = true;
                }
            }
            if start > 0 {
                let add = 1 + chips[start - 1].chars().count();
                let left_arrow = if start - 1 > 0 { 2 } else { 0 };
                let right_arrow = if end < 4 { 2 } else { 0 };
                if used + add + left_arrow + right_arrow <= available {
                    start -= 1;
                    used += add;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
    }

    let mut spans = Vec::new();
    if use_full || max_width >= 40 {
        let body_label = prefix_str.strip_prefix("│ ").unwrap_or(prefix_str);
        spans.push(Span::styled(
            "│ ".to_owned(),
            Style::default().fg(theme.accent),
        ));
        spans.push(Span::styled(body_label.to_owned(), prefix_style));
    } else {
        spans.push(Span::styled(prefix_str.to_owned(), prefix_style));
    }

    if start > 0 {
        spans.push(Span::styled(
            "‹ ".to_owned(),
            Style::default().fg(theme.muted),
        ));
    }
    for (pos, idx) in (start..=end).enumerate() {
        if pos > 0 {
            spans.push(Span::raw(" ".to_owned()));
        }
        let is_cur = focused && idx == effort_cursor.min(4);
        let style = if is_cur {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else if efforts[idx] {
            Style::default().fg(theme.primary)
        } else {
            Style::default().fg(theme.muted)
        };
        spans.push(Span::styled(chips[idx].clone(), style));
    }
    if end < 4 {
        spans.push(Span::styled(
            " ›".to_owned(),
            Style::default().fg(theme.muted),
        ));
    }

    Line::from(super::surface::truncate_spans_display_width(
        spans, max_width, theme,
    ))
}
