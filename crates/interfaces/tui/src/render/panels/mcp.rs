use crate::app::layout::truncate_spans_display_width;
use crate::app::{McpAddField, McpDetailLineKind, McpPanelState};
use crate::text::display_single_line;
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
};

use super::list_highlight_style;

pub(super) fn mcp_panel(frame: &mut Frame<'_>, panel: &McpPanelState, area: Rect, theme: &Theme) {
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
                    tars_governance::escape_untrusted_text(reason)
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
        .map(|p| format!(" · {}", display_single_line(&p.display().to_string())))
        .unwrap_or_default();
    let header = Line::from(truncate_spans_display_width(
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
    super::render_panel_header(frame, header, layout[0], theme);

    if let Some((is_err, text)) = ws_banner {
        let style = if is_err {
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.warn)
        };
        frame.render_widget(
            Paragraph::new(display_single_line(&text)).style(style),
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
                let id_esc = tars_governance::escape_untrusted_text(&row.id);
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
                    let loading_tag = match row.is_deferred {
                        Some(true) => " · deferred",
                        Some(false) => " · eager",
                        None => "",
                    };
                    spans.push(Span::styled(
                        format!(
                            "  {} ready · {} skipped{loading_tag}",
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
                        format!("  · {}", tars_governance::escape_untrusted_text(reason)),
                        Style::default().fg(if row.enabled { theme.err } else { theme.muted }),
                    ));
                }
                ListItem::new(Line::from(truncate_spans_display_width(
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
            Paragraph::new(display_single_line(&text)).style(style),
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
        .map(|p| display_single_line(&p.display().to_string()))
        .unwrap_or_else(|| "disabled (--no-config)".to_owned());
    let header = Line::from(truncate_spans_display_width(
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
    super::render_panel_header(frame, header, layout[0], theme);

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
            _ => display_single_line(&value),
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
        field_lines.push(Line::from(truncate_spans_display_width(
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
    let top = (form.active_field + 1).saturating_sub(usize::from(layout[1].height));
    frame.render_widget(
        Paragraph::new(field_lines).scroll((top as u16, 0)),
        layout[1],
    );

    if let Some(err) = &form.error {
        frame.render_widget(
            Paragraph::new(display_single_line(err)).style(Style::default().fg(theme.err)),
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
    let escaped = display_single_line(raw);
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
