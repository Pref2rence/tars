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

mod drawer;
mod picker;
mod skills;
pub(super) use drawer::show;
use drawer::{Drawer, Size};
use picker::quick_choices;

fn command_category(kind: &SlashCommandKind, name: &str) -> &'static str {
    match kind {
        SlashCommandKind::Custom { .. } => "Custom",
        SlashCommandKind::Skill { .. } => "Skill",
        SlashCommandKind::Builtin(_) => match name {
            "new" | "clear" | "resume" | "sessions" | "rename" | "fork" | "repair" | "rewind"
            | "close" => "Session",
            "model" | "provider" | "effort" | "thinking" => "Model",
            "context" | "compact" | "auto_compact" | "summary" => "Context",
            "settings" | "theme" | "mode" | "rules" | "notify" | "trust" => "Settings",
            "find" | "queue" | "image" | "edit" | "copy" | "export-md" => "Chat",
            "skills" | "agents" | "mcp" | "web_search" | "tools" | "init" => "Tools",
            _ => "General",
        },
    }
}

fn commands_popup(
    frame: &mut Frame<'_>,
    app: &App,
    query: &str,
    selected: usize,
    drawer: &mut Drawer,
    theme: &Theme,
) {
    let matches = app.matching_slash_command_items(query);
    let area = drawer.place(frame, Size::Commands(matches.len()));
    let list_area = if area.height >= 2 {
        let count = if matches.len() >= usize::from(area.height) {
            format!(
                " {}/{} ",
                selected.min(matches.len() - 1) + 1,
                matches.len()
            )
        } else {
            String::new()
        };
        let hints = [
            " · ↑↓ select · Tab complete · Enter run · Esc close ",
            " · ↑↓ move · Tab fill · Enter run · Esc ",
            " · ↑↓ Tab Enter Esc ",
            "",
        ]
        .into_iter()
        .find(|h| 10 + h.width() + count.width() <= usize::from(area.width))
        .unwrap_or("");
        let mut block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(theme.muted))
            .title(Line::from(vec![
                Span::styled(
                    " Commands ",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(hints, Style::default().fg(theme.muted)),
            ]));
        if !count.is_empty() && usize::from(area.width) >= 10 + count.width() {
            block = block.title(
                Line::styled(count, Style::default().fg(theme.accent)).alignment(Alignment::Right),
            );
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
    let word = query
        .trim_start_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_lowercase();
    let categories = list_area.width >= 92 && word.is_empty();
    let max_item_width =
        usize::from(list_area.width).saturating_sub(if categories { 12 } else { 2 });
    let format_cmd_prefix = |item: &crate::app::SlashCommandItem| -> String {
        match &item.kind {
            SlashCommandKind::Builtin(_) => format!("/{}", item.name),
            SlashCommandKind::Custom { .. } => {
                let escaped_name = tars_governance::escape_untrusted_text(&item.name);
                let hint = item
                    .argument_hint
                    .as_deref()
                    .map(|h| format!(" {}", tars_governance::escape_untrusted_text(h)))
                    .unwrap_or_default();
                format!("/{escaped_name}{hint}")
            }
            SlashCommandKind::Skill { .. } => {
                let escaped_name = tars_governance::escape_untrusted_text(&item.name);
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
                        tars_catalog::commands::CommandScope::User => "[user]",
                        tars_catalog::commands::CommandScope::Workspace => "[workspace]",
                    };
                    let desc = item
                        .description
                        .as_deref()
                        .map(tars_governance::escape_untrusted_text)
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
                        .map(tars_governance::escape_untrusted_text)
                        .unwrap_or_default();
                    if desc.is_empty() {
                        "[skill]".to_owned()
                    } else {
                        format!("[skill] {desc}")
                    }
                }
            };
            let mut spans = Vec::new();
            if !word.is_empty()
                && let Some(start) = label.find(&word)
            {
                spans.push(Span::raw(label[..start].to_owned()));
                spans.push(Span::styled(
                    word.clone(),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::UNDERLINED),
                ));
                spans.push(Span::raw(label[start + word.len()..].to_owned()));
            } else {
                spans.push(Span::raw(label));
            }
            spans.push(Span::styled(detail, Style::default().fg(theme.muted)));
            spans = truncate_spans_display_width(spans, max_item_width, theme);
            if categories {
                let used = spans.iter().map(Span::width).sum::<usize>();
                let category = command_category(&item.kind, &item.name);
                spans.push(Span::styled(
                    format!(
                        "{category:>width$}",
                        width = max_item_width.saturating_sub(used) + 10
                    ),
                    Style::default().fg(theme.muted),
                ));
            }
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
        let title = if popup.skills {
            if area.width < 42 {
                " Skills "
            } else {
                " Skills · Tab/Enter insert · Esc close "
            }
        } else if popup.image_selected() {
            " Enter attach · Tab path "
        } else if area.width < 58 {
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
        ) && title.width() + overflow.width() <= usize::from(area.width)
        {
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
            let escaped = display_single_line(&candidate.name);
            let span = if candidate.is_dir {
                Span::styled(format!("{escaped}/"), Style::default().fg(theme.accent))
            } else {
                Span::raw(escaped)
            };
            let mut spans = vec![span];
            if let Some(desc) = &candidate.description {
                spans.insert(0, Span::styled("$", Style::default().fg(theme.accent)));
                spans.push(Span::styled(
                    format!("  {}", display_single_line(desc)),
                    Style::default().fg(theme.muted),
                ));
            }
            let spans = truncate_spans_display_width(spans, max_item_width, theme);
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

fn draw(frame: &mut Frame<'_>, app: &App, panel: &Panel, drawer: &mut Drawer, theme: &Theme) {
    let (query, selected, current_workspace_only) = match panel {
        Panel::Skills { query, selected } => {
            return skills::draw_skills(frame, drawer, app, query, *selected, theme);
        }
        Panel::Choices { menu, selected } => {
            let items = menu
                .labels()
                .iter()
                .enumerate()
                .map(|(i, label)| {
                    let value = menu.detail(app, i);
                    ListItem::new(Line::from(vec![
                        Span::raw(*label),
                        Span::styled(format!("  {value}"), Style::default().fg(theme.muted)),
                    ]))
                })
                .collect();
            quick_choices(frame, drawer, theme, menu.title(), items, *selected);
            return;
        }
        Panel::Effort {
            choices,
            selected,
            current,
        } => {
            let items = choices
                .iter()
                .map(|value| {
                    let suffix = if value == current { "  (current)" } else { "" };
                    ListItem::new(format!("{value}{suffix}"))
                })
                .collect();
            quick_choices(frame, drawer, theme, "Reasoning effort", items, *selected);
            return;
        }
        Panel::ModeSelect { selected } => {
            let area = drawer.place(frame, Size::List(8));
            let regions = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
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
                    if regions[1].height < 8 && area.width >= 72 {
                        return ListItem::new(Line::from(vec![
                            Span::raw(format!("{title:<28}")),
                            Span::styled(desc, Style::default().fg(theme.muted)),
                        ]));
                    }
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
                Paragraph::new(if area.width < 36 {
                    "↑↓ · Enter · Esc"
                } else {
                    "↑↓ select · Enter apply · Esc back"
                })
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
            let area = drawer.place(frame, Size::List(agents.len().max(1) * 2 + 1));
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
                        let escaped_name = tars_governance::escape_untrusted_text(&agent.name);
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
                                    tars_governance::escape_untrusted_text(preset)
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
            let area = drawer.place(frame, Size::Form);
            repair_panel(frame, app, panel, area, theme);
            return;
        }
        Panel::Rewind(panel) => {
            let area = drawer.place(frame, Size::Form);
            rewind_panel(frame, panel, area, theme);
            return;
        }
        Panel::Mcp(panel) => {
            let size = if panel.add_form.is_some() || panel.expanded {
                Size::Form
            } else {
                Size::List(panel.rows().len().max(1) + 2)
            };
            let area = drawer.place(frame, size);
            mcp_panel(frame, panel, area, theme);
            return;
        }
        Panel::Commands { query, selected } => {
            commands_popup(frame, app, query, *selected, drawer, theme);
            return;
        }
        Panel::Sessions {
            query,
            selected,
            current_workspace_only,
        } => (query, *selected, *current_workspace_only),
        Panel::Models { query, selected } => {
            let choices = app.matching_model_choices(query);
            let area = drawer.place(frame, Size::List((choices.len() + 1) * 2));
            let rows = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            render_panel_header(
                frame,
                Line::from(vec![Span::styled(
                    "Models",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )]),
                rows[0],
                theme,
            );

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
                Paragraph::new(if area.width < 42 {
                    "↑↓ · Enter · Esc"
                } else {
                    "↑↓ select · Enter switch · Esc back"
                })
                .style(Style::default().fg(theme.muted)),
                rows[2],
            );
            return;
        }
        Panel::Provider(wizard) => {
            provider_wizard(frame, app, wizard, drawer, theme);
            return;
        }
        Panel::WebSearch(ws) => {
            let size = if matches!(ws.step, crate::app::WebSearchStep::Configure) {
                Size::Form
            } else {
                Size::Document(14)
            };
            let area = drawer.place(frame, size);
            web_search_panel(frame, app, ws, area, theme);
            return;
        }
        Panel::Info {
            title,
            kind,
            lines,
            scroll,
        } => {
            let width = drawer.available().width;
            let rendered =
                if title == crate::app::KEYBOARD_SHORTCUTS_TITLE || title == "Keyboard shortcuts" {
                    crate::transcript::shortcuts_panel_lines(lines, width, theme)
                } else {
                    crate::transcript::info_panel_lines(kind, lines, width, theme)
                };
            let area = drawer.place(frame, Size::Document(rendered.len()));
            let regions = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).split(area);
            let mut heading = Line::styled(
                title.clone(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            );
            let visible = usize::from(regions[1].height);
            if rendered.len() > visible {
                let pos = format!(
                    "  {}–{} / {}",
                    scroll + 1,
                    (scroll + visible).min(rendered.len()),
                    rendered.len()
                );
                if heading.width() + pos.width() <= usize::from(width) {
                    heading.push_span(Span::styled(pos, Style::default().fg(theme.muted)));
                }
            }
            render_panel_header(frame, heading, regions[0], theme);
            let lines: Vec<_> = rendered
                .into_iter()
                .skip(*scroll)
                .take(usize::from(regions[1].height))
                .collect();
            frame.render_widget(Paragraph::new(lines), regions[1]);
            return;
        }
    };
    let indices = app.matching_sessions_filtered(query, current_workspace_only);
    let area = drawer.place(
        frame,
        Size::List(if indices.is_empty() {
            4
        } else {
            indices.len() * 2
        }),
    );
    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(area);
    let has_ref_ws = app.active_or_cli_workspace().is_some();
    let filter_active = current_workspace_only && has_ref_ws;
    let badge = if area.width < 30 {
        if filter_active { "  [here]" } else { "  [all]" }
    } else if filter_active {
        "  [this workspace]"
    } else {
        "  [all workspaces]"
    };
    render_panel_header(
        frame,
        Line::from(vec![
            Span::styled(
                "Sessions",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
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
    let items: Vec<_> = indices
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
            let time_str = tars_kernel::time::format_timestamp_utc(entry.updated_at_ms());
            let ws_label = entry.effective_workspace_root().map_or_else(
                || "(no workspace)".to_owned(),
                |ws| crate::text::format_workspace_label(&ws, 36),
            );
            let (first_line, detail_line) = match entry.title() {
                Some(title) => (
                    format!(
                        "{}  ·  {short_id}  ·  {time_str}",
                        tars_governance::escape_untrusted_text(&title)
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
    let empty = items.is_empty();
    if empty {
        let empty_msg = if !query.is_empty() {
            "No matching sessions. Edit your search or press Esc."
        } else if filter_active {
            "No sessions in this workspace. Press Tab to show all workspaces or /new to create one."
        } else {
            "No matching sessions. Esc to return, then /new to create one."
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
    let hint = match (empty, area.width) {
        (true, _) => "Tab filter · Esc back",
        (_, 0..=46) => "↑↓ · Enter · Tab · Esc",
        (_, 47..=81) => "↑↓ · Enter open · Tab filter · Del delete · Esc",
        _ => "↑↓ select · Enter open · Tab toggle workspace filter · Ctrl-D/Del delete · Esc back",
    };
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().fg(theme.muted)),
        rows[2],
    );
}

mod cards;
mod mcp;
mod provider_wizard;
mod provider_wizard_steps;
mod repair_rewind;
mod trust;
mod web_search;

pub(super) use cards::{approval, clarification, confirm, folder_trust};
use mcp::mcp_panel;
use provider_wizard::provider_wizard;
use repair_rewind::{repair_panel, rewind_panel};
pub(super) use trust::{
    workspace_agents_trust, workspace_config_trust, workspace_mcp_trust, workspace_rules_trust,
};
use web_search::web_search_panel;
