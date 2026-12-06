use crate::app::layout::truncate_spans_display_width;
use crate::app::{App, AtPopupState, Panel, SlashCommandKind};
use crate::text::display_single_line;
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

pub(super) fn list_highlight_style(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.accent)
        .bg(theme.surface)
        .add_modifier(Modifier::BOLD)
}

pub(super) fn popup_overflow_title(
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
                let escaped_name = tars_app::permission::escape_untrusted_text(&item.name);
                let hint = item
                    .argument_hint
                    .as_deref()
                    .map(|h| format!(" {}", tars_app::permission::escape_untrusted_text(h)))
                    .unwrap_or_default();
                format!("/{escaped_name}{hint}")
            }
            SlashCommandKind::Skill { .. } => {
                let escaped_name = tars_app::permission::escape_untrusted_text(&item.name);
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
                        tars_app::commands::CommandScope::User => "[user]",
                        tars_app::commands::CommandScope::Workspace => "[workspace]",
                    };
                    let desc = item
                        .description
                        .as_deref()
                        .map(tars_app::permission::escape_untrusted_text)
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
                        .map(tars_app::permission::escape_untrusted_text)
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
            spans = truncate_spans_display_width(spans, max_item_width, theme);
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
            let escaped = display_single_line(&candidate.relative_path);
            let span = if candidate.is_dir {
                Span::styled(format!("{escaped}/"), Style::default().fg(theme.accent))
            } else {
                Span::raw(escaped)
            };
            let spans = truncate_spans_display_width(vec![span], max_item_width, theme);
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

pub(super) fn render_panel_header(
    frame: &mut Frame<'_>,
    title: Line<'static>,
    area: Rect,
    theme: &Theme,
) {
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
                        let escaped_name = tars_app::permission::escape_untrusted_text(&agent.name);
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
                                    tars_app::permission::escape_untrusted_text(preset)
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
                    let escaped_name = display_single_line(&choice.profile_name);
                    let escaped_model = display_single_line(&choice.model_id);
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
            Span::raw(display_single_line(query)),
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
            let model = display_single_line(entry.model());
            let time_str = tars_app::format_timestamp_utc(entry.updated_at_ms());
            let ws_label = entry.effective_workspace_root().map_or_else(
                || "(no workspace)".to_owned(),
                |ws| crate::text::format_workspace_label(&ws, 36),
            );
            let (first_line, detail_line) = match entry.title() {
                Some(title) => (
                    format!(
                        "{}  ·  {short_id}  ·  {time_str}",
                        tars_app::permission::escape_untrusted_text(&title)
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

mod cards;
mod mcp;
mod provider_wizard;
mod provider_wizard_steps;
mod repair_rewind;
mod trust;

pub(super) use cards::{approval, clarification, confirm, folder_trust};
use mcp::mcp_panel;
use provider_wizard::provider_wizard;
use repair_rewind::{repair_panel, rewind_panel};
pub(super) use trust::{workspace_agents_trust, workspace_mcp_trust, workspace_rules_trust};
