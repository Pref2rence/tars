use crate::app::{App, Confirmation, Entry};
use crate::text::{format_workspace_label, tail_slice_display_width};
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

use super::header::{
    is_empty_landing, shell_mode_attach, shell_mode_color, truncate_display_width,
};
use crate::app::layout::{
    FOOTER_STACK_BELOW, footer_base_rows, format_queued_prompt_preview, has_inline_confirm,
    truncate_spans_display_width,
};
use crate::text::format_queue_preview;

pub(super) fn render_history_search_bar(
    frame: &mut Frame<'_>,
    app: &App,
    search: &crate::app::HistorySearchState,
    area: Rect,
    theme: &Theme,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let width = usize::from(area.width);
    let has_ws = app.active_or_cli_workspace().is_some();
    let scope = if search.current_workspace_only && has_ws {
        "workspace"
    } else {
        "all"
    };
    let prefix = format!("History ({scope}): ");
    let prefix_w = prefix.width();
    let escaped_query = crate::text::display_single_line(&search.query);
    let matches = app.matching_history_items(search);
    let selected_idx = if matches.is_empty() {
        0
    } else {
        search.selected.min(matches.len() - 1)
    };
    let preview = matches
        .get(selected_idx)
        .map(|item| format_queue_preview(&item.prompt_text, width.saturating_sub(4).max(16)));
    let controls = "↑↓/Ctrl-R next · Ctrl-S scope · Enter select · Esc cancel";
    let count_label = if matches.is_empty() {
        "No matches".to_owned()
    } else {
        format!("{}/{}", selected_idx + 1, matches.len())
    };
    let suffix = if area.height >= 2 {
        format!("{count_label}  · {controls}")
    } else {
        let preview_part = preview.as_deref().unwrap_or("No matches");
        format!("{preview_part}  · {controls}")
    };
    let max_q_w = width
        .saturating_sub(prefix_w + 1 + 2 + suffix.width().min(width / 2))
        .max(4);
    let shown_query = tail_slice_display_width(&escaped_query, max_q_w);
    let line1 = Line::from(truncate_spans_display_width(
        vec![
            Span::styled(
                prefix,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(shown_query.to_owned()),
            Span::styled(format!("  {suffix}"), Style::default().fg(theme.muted)),
        ],
        width,
        theme,
    ));
    if area.height >= 2 {
        let line2 = match preview {
            Some(text) => Line::from(truncate_spans_display_width(
                vec![Span::styled(
                    format!("  {text}"),
                    Style::default().fg(theme.primary),
                )],
                width,
                theme,
            )),
            None => Line::from(truncate_spans_display_width(
                vec![Span::styled(
                    "  No matches",
                    Style::default().fg(theme.muted),
                )],
                width,
                theme,
            )),
        };
        frame.render_widget(Paragraph::new(vec![line1, line2]), area);
    } else {
        frame.render_widget(Paragraph::new(line1), area);
    }
    super::set_bar_cursor(frame, area, prefix_w + shown_query.width());
}

/// Footer estimate from `ManagedSession::context_usage`: a percentage of a
/// known window, or a token estimate when the window is unknown, plus an
/// `auto off` marker while automatic compaction is disabled.
pub(super) fn context_label(usage: Option<tars_app::application::ContextUsage>) -> Option<String> {
    let usage = usage?;
    let mut label = match usage.context_window {
        Some(window) if window > 0 => {
            let percent = (u128::from(usage.estimate_tokens) * 100 + u128::from(window) / 2)
                / u128::from(window);
            format!(
                "ctx {percent}% / {}",
                crate::app::history::window_label(window)
            )
        }
        _ => format!(
            "ctx {}",
            crate::app::history::estimate_label(usage.estimate_tokens)
        ),
    };
    if !usage.auto_compact {
        label.push_str(" · auto off");
    }
    Some(label)
}

pub(super) fn context_label_color(
    usage: Option<tars_app::application::ContextUsage>,
    theme: &Theme,
) -> ratatui::style::Color {
    let Some(usage) = usage else {
        return theme.muted;
    };
    let Some(window) = usage.context_window.filter(|&w| w > 0) else {
        return theme.muted;
    };
    let percent =
        (u128::from(usage.estimate_tokens) * 100 + u128::from(window) / 2) / u128::from(window);
    if percent >= 95 {
        theme.err
    } else if percent >= 80 {
        theme.warn
    } else {
        theme.muted
    }
}

pub(super) fn welcome(
    frame: &mut Frame<'_>,
    app: &App,
    area: Rect,
    entry: Option<&Entry>,
    theme: &Theme,
) {
    if app.panel.is_some() || app.at_popup.is_some() {
        return;
    }
    let open = entry.is_some_and(|e| e.session.is_some());
    let displayed_workspace = if let Some(entry) = entry {
        entry
            .session
            .as_ref()
            .and_then(|s| {
                s.effective_definition()
                    .unwrap_or_else(|| s.definition())
                    .workspace_root
            })
            .or_else(|| entry.workspace_root.clone())
    } else {
        app.startup_workspace_root()
    };
    let has_configured_model =
        app.options.preset.is_some() || !app.options.config.model_profiles().is_empty();

    let mut content = Vec::new();
    content.push(Line::styled(
        if open {
            "Start a conversation"
        } else {
            "Welcome to TARS"
        },
        Style::default()
            .fg(theme.primary)
            .add_modifier(Modifier::BOLD),
    ));
    if area.height > 6 {
        content.push(Line::default());
    }

    if let Some(ws) = displayed_workspace {
        let is_trusted = app.is_displayed_workspace_trusted(&ws);
        let reserve = if is_trusted { 21 } else { 11 };
        let max_ws_width = usize::from(area.width).saturating_sub(reserve).max(8);
        let ws_label = format_workspace_label(&ws, max_ws_width);
        let mut ws_spans = vec![
            Span::styled("Workspace: ", Style::default().fg(theme.muted)),
            Span::styled(ws_label, Style::default().fg(theme.primary)),
        ];
        if is_trusted {
            ws_spans.push(Span::styled(" ✓ Trusted", Style::default().fg(theme.ok)));
        }
        content.push(Line::from(ws_spans));
    } else {
        content.push(Line::styled(
            "Workspace: none",
            Style::default().fg(theme.muted),
        ));
    }

    let model_and_window = if let Some(session) = entry.and_then(|e| e.session.as_ref()) {
        let eff = session
            .effective_definition()
            .unwrap_or_else(|| session.definition());
        let model = entry.map(|e| e.model().to_owned()).unwrap_or(eff.model);
        let cw = session
            .context_usage()
            .and_then(|u| u.context_window)
            .or(eff.context_window);
        Some((model, cw))
    } else if let Some(preset) = &app.options.preset {
        Some((preset.model.clone(), preset.context_window))
    } else {
        entry.map(|e| (e.model().to_owned(), None))
    };

    if let Some((model, context_window)) = model_and_window {
        let escaped_model = crate::text::display_single_line(&model);
        let ctx_hint = match context_window {
            Some(window) if window > 0 => {
                format!("ctx window: {}", crate::app::history::window_label(window))
            }
            _ => "ctx window: unset — configure in /provider".to_owned(),
        };
        content.push(Line::from(vec![
            Span::styled("Model: ", Style::default().fg(theme.muted)),
            Span::styled(escaped_model, Style::default().fg(theme.primary)),
            Span::styled(format!(" · {ctx_hint}"), Style::default().fg(theme.muted)),
        ]));
    } else {
        content.push(Line::from(vec![
            Span::styled("Model: ", Style::default().fg(theme.muted)),
            Span::styled(
                "none — configure in /provider",
                Style::default().fg(theme.muted),
            ),
        ]));
    }

    if let Some(loaded) = entry.and_then(|e| e.transcript.loaded_prelude_summary()) {
        let max_w = usize::from(area.width).saturating_sub(14).max(8);
        let fitted = truncate_display_width(&loaded, max_w);
        content.push(Line::from(vec![
            Span::styled("Instructions: ", Style::default().fg(theme.muted)),
            Span::styled(fitted, Style::default().fg(theme.muted)),
        ]));
    }

    if open {
        content.push(Line::styled(
            "/model · /sessions · /provider · /help",
            Style::default().fg(theme.muted),
        ));
    } else if has_configured_model {
        content.push(Line::styled(
            "/new · /sessions · /model · /help",
            Style::default().fg(theme.muted),
        ));
    } else {
        content.push(Line::from("/provider to add a model, or /new (F2)"));
        content.push(Line::styled(
            "/sessions · /help",
            Style::default().fg(theme.muted),
        ));
    }

    if area.height >= 16
        && area.width >= 52
        && let Some(workspace) = app.active_or_cli_workspace()
        && let Some(recent) = app
            .entries
            .iter()
            .filter(|e| {
                e.session.is_none()
                    && e.title.is_some()
                    && e.workspace_root.as_ref() == Some(&workspace)
            })
            .max_by_key(|e| e.updated_at_ms())
        && let Some(title) = recent.title()
    {
        content.push(Line::default());
        content.push(Line::from(vec![
            Span::styled("Recent  ", Style::default().fg(theme.muted)),
            Span::raw(truncate_display_width(
                &crate::text::display_single_line(&title),
                usize::from(area.width) - 22,
            )),
            Span::styled("  /sessions", Style::default().fg(theme.accent)),
        ]));
    }
    // Keep the landing text near the composer, allowing space for wrapped lines.
    let width = usize::from(area.width.max(1));
    let height: usize = content
        .iter()
        .map(|line| line.width().max(1).div_ceil(width))
        .sum();
    let top_pad = usize::from(area.height).saturating_sub(height + 2);
    let mut lines = Vec::with_capacity(top_pad + content.len());
    lines.extend(std::iter::repeat_n(Line::default(), top_pad));
    lines.extend(content);

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn build_status_spans(e: &Entry, max_width: usize, theme: &Theme) -> Vec<Span<'static>> {
    let build = |compact: bool| -> Vec<Span<'static>> {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let push_segment = |spans: &mut Vec<Span<'static>>, span: Span<'static>| {
            if !spans.is_empty() {
                spans.push(Span::styled(" · ", Style::default().fg(theme.muted)));
            }
            spans.push(span);
        };

        if e.execution != "No work in this instance"
            && e.execution != "Completed"
            && !e.execution.is_empty()
        {
            let exec_style = if e.execution.starts_with("Running") {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.muted)
            };
            push_segment(&mut spans, Span::styled(e.execution.clone(), exec_style));
        }

        let save_badge = if e.status.contains("BLOCKED") {
            Some(("Save blocked".to_owned(), theme.warn))
        } else if e.status.contains("unsaved") {
            Some(("Unsaved".to_owned(), theme.muted))
        } else if e.status.contains("saving") {
            Some(("Saving".to_owned(), theme.muted))
        } else if e.status.contains("saved") {
            None
        } else if e.status.contains("temporary") {
            Some(("Temporary".to_owned(), theme.muted))
        } else if e.status.starts_with("Closed") || e.status.starts_with("Stored") {
            Some(("Closed".to_owned(), theme.muted))
        } else if !e.status.is_empty() {
            Some((e.status.clone(), theme.muted))
        } else {
            None
        };
        if let Some((status_text, status_color)) = save_badge {
            push_segment(
                &mut spans,
                Span::styled(status_text, Style::default().fg(status_color)),
            );
        }

        if let Some(b) = e.busy {
            push_segment(
                &mut spans,
                Span::styled(b, Style::default().fg(theme.muted)),
            );
        }
        let usage = e.session.as_ref().and_then(|s| s.context_usage());
        if let Some(mut label) = context_label(usage) {
            if compact && let Some((head, _)) = label.split_once(" / ") {
                let auto_off = label.contains(" · auto off");
                label = if auto_off {
                    format!("{head} · auto off")
                } else {
                    head.to_owned()
                };
            }
            let ctx_color = context_label_color(usage, theme);
            push_segment(
                &mut spans,
                Span::styled(label, Style::default().fg(ctx_color)),
            );
        }
        if e.active_bg_count > 0 {
            push_segment(
                &mut spans,
                Span::styled(
                    format!("bg {} running", e.active_bg_count),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            );
        }
        if let Some(agent_id) = &e.viewed_agent_id {
            let name = e.viewed_agent_label.as_deref().unwrap_or(agent_id.as_str());
            let escaped_name = tars_governance::escape_untrusted_text(name);
            let display_name = if compact {
                truncate_display_width(&escaped_name, 16)
            } else {
                escaped_name
            };
            push_segment(
                &mut spans,
                Span::styled(
                    format!("viewing agent: {display_name} (read-only)"),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            );
        }
        spans
    };

    let full = build(false);
    let full_width: usize = full.iter().map(|s| s.content.width()).sum();
    let chosen = if full_width > max_width && max_width >= 40 {
        build(true)
    } else {
        full
    };
    truncate_spans_display_width(chosen, max_width, theme)
}

fn permission_mode_style(mode: tars_governance::PermissionMode, theme: &Theme) -> Style {
    match mode {
        tars_governance::PermissionMode::FullAccess => Style::default()
            .fg(theme.full_access)
            .add_modifier(Modifier::BOLD),
        tars_governance::PermissionMode::WorkspaceAccess => Style::default().fg(theme.accent),
        tars_governance::PermissionMode::Ask => Style::default().fg(theme.primary),
        tars_governance::PermissionMode::ReadOnly => Style::default().fg(theme.muted),
    }
}

pub(super) fn trim_trailing_orphaned_table_border(lines: &mut Vec<Line<'_>>) {
    while let Some(last) = lines.last() {
        let text: String = last.spans.iter().map(|s| s.content.as_ref()).collect();
        let trimmed = text.trim();
        let is_orphaned_border = (trimmed.starts_with('┌') && trimmed.ends_with('┐'))
            || (trimmed.starts_with('├') && trimmed.ends_with('┤'));
        if is_orphaned_border {
            lines.pop();
        } else {
            break;
        }
    }
}

/// Permission mode, model, and reasoning effort shown as a legend on the composer's bottom border.
///
/// This is the only place the mode and reasoning effort appear during normal
/// work: the footer keeps its key hints and execution/context summary.
pub(super) fn composer_badge(
    app: &App,
    entry: Option<&Entry>,
    max_width: usize,
    theme: &Theme,
) -> Option<Line<'static>> {
    // Subtract 2 border corners (`╰`/`╯`) and 2 horizontal border dashes (`─`) so
    // the badge never overlaps or overwrites the rounded frame corners.
    let inner_max = max_width.saturating_sub(4);
    if inner_max < 7 {
        return None;
    }
    let raw_model = entry
        .map(|e| e.model.as_str())
        .or_else(|| app.options.preset.as_ref().map(|p| p.model.as_str()))?;
    let model = crate::text::display_single_line(raw_model);
    let mode = entry
        .and_then(|e| e.session.as_ref())
        .and_then(|s| s.permission_mode())
        .map(|(m, _)| m);
    let mode_label: Option<(&str, Style)> = if app.shell_mode {
        if shell_mode_attach(app) {
            Some((
                "shell · attach",
                Style::default()
                    .fg(theme.shell_attach)
                    .add_modifier(Modifier::BOLD),
            ))
        } else {
            Some((
                "shell",
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ))
        }
    } else {
        mode.map(|m| (m.as_str(), permission_mode_style(m, theme)))
    };
    let effort = if app.shell_mode {
        None
    } else if let Some(e) = entry {
        e.session.as_ref().and_then(|session| {
            session.reasoning_effort().and_then(|effort| {
                let is_off =
                    effort.eq_ignore_ascii_case("off") || effort.eq_ignore_ascii_case("none");
                let baseline = session
                    .effective_definition()
                    .unwrap_or_else(|| session.definition())
                    .reasoning_effort;
                let is_override = Some(effort.as_str()) != baseline.as_deref();
                if !is_off || is_override {
                    Some(crate::text::display_single_line(&effort))
                } else {
                    None
                }
            })
        })
    } else {
        app.options
            .preset
            .as_ref()
            .and_then(|p| p.reasoning_effort.as_deref())
            .and_then(|effort| {
                let is_off =
                    effort.eq_ignore_ascii_case("off") || effort.eq_ignore_ascii_case("none");
                if !is_off {
                    Some(crate::text::display_single_line(effort))
                } else {
                    None
                }
            })
    };
    let show_model = !is_empty_landing(entry);
    let prefix_width = mode_label.map_or(0, |(label, _)| {
        if show_model {
            label.width() + 3
        } else {
            label.width()
        }
    });
    let suffix = effort.map(|e| format!(" · {e}")).unwrap_or_default();
    let budget = inner_max.saturating_sub(2 + prefix_width + suffix.width());
    let muted = Style::default().fg(theme.muted);
    if !show_model {
        let mut spans = vec![Span::styled(" ", muted)];
        if let Some((label, style)) = mode_label {
            if label.width() + 2 > inner_max {
                return None;
            }
            spans.push(Span::styled(label.to_owned(), style));
        } else {
            return None;
        }
        if !suffix.is_empty() && prefix_width + suffix.width() + 2 <= inner_max {
            spans.push(Span::styled(suffix, muted));
        }
        spans.push(Span::styled(" ", muted));
        return Some(Line::from(spans).alignment(Alignment::Right));
    }
    if budget < 8 {
        let (label, style) = mode_label?;
        if label.width() + 2 > inner_max {
            return None;
        }
        return Some(
            Line::from(vec![
                Span::styled(" ", muted),
                Span::styled(label.to_owned(), style),
                Span::styled(" ", muted),
            ])
            .alignment(Alignment::Right),
        );
    }
    let mut spans = vec![Span::styled(" ", muted)];
    if let Some((label, style)) = mode_label {
        spans.push(Span::styled(label.to_owned(), style));
        spans.push(Span::styled(" · ", muted));
    }
    spans.push(Span::styled(truncate_display_width(&model, budget), muted));
    if !suffix.is_empty() {
        spans.push(Span::styled(suffix, muted));
    }
    spans.push(Span::styled(" ", muted));
    Some(Line::from(spans).alignment(Alignment::Right))
}

pub(super) fn render_margin_scrollbar(
    frame: &mut Frame<'_>,
    outer: Rect,
    conv: Rect,
    total_rows: usize,
    start: usize,
    _sticky: bool,
    theme: &Theme,
) {
    let view_h = usize::from(conv.height);
    if view_h < 3 || total_rows <= view_h || outer.width < 48 {
        return;
    }
    let track_x = outer.right().saturating_sub(1);
    if track_x < conv.right() {
        return;
    }
    let thumb_h = (view_h * view_h / total_rows).clamp(1, view_h);
    let max_start = total_rows.saturating_sub(view_h).max(1);
    let clamped_start = start.min(max_start);
    let travel = view_h.saturating_sub(thumb_h);
    let thumb_top = if travel == 0 {
        0
    } else {
        (clamped_start * travel + max_start / 2) / max_start
    }
    .min(travel);
    let track_style = Style::default().fg(theme.muted).add_modifier(Modifier::DIM);
    let thumb_style = if clamped_start < max_start {
        Style::default().fg(theme.accent)
    } else {
        Style::default().fg(theme.muted)
    };
    let rows: Vec<Line<'static>> = (0..view_h)
        .map(|row| {
            if row >= thumb_top && row < thumb_top + thumb_h {
                Line::styled("┃", thumb_style)
            } else {
                Line::styled("│", track_style)
            }
        })
        .collect();
    frame.render_widget(
        Paragraph::new(rows),
        Rect::new(track_x, conv.y, 1, conv.height),
    );
}

pub(super) fn footer(
    frame: &mut Frame<'_>,
    app: &App,
    area: Rect,
    show_queue: bool,
    theme: &Theme,
) {
    let entry = app.entries.get(app.selected);
    let compact_width = area.width < 40;
    let message = if let Some(confirmation) = &app.confirmation {
        match confirmation {
            Confirmation::Quit {
                has_queue: true, ..
            } => "Unsubmitted drafts/queued messages will be lost. Save sessions and quit? y / n",
            Confirmation::Quit { .. } => {
                "Unsubmitted drafts will be lost. Save sessions and quit? y / n"
            }
            Confirmation::Close {
                has_queue: true, ..
            } => "Unsubmitted draft/queued messages will be lost. Save and close? y / n",
            Confirmation::Close { .. } => "Unsubmitted draft will be lost. Save and close? y / n",
            Confirmation::Discard => {
                "Discard local unsaved content? Existing commits are NOT rolled back. y / n"
            }
            Confirmation::DeleteSession { .. } => "Permanently delete the selected session? y / n",
        }
    } else if app.quitting {
        "Saving and closing sessions; waiting for actual completion..."
    } else if let Some(crate::app::Panel::Info { title, .. }) = &app.panel {
        if title == crate::app::KEYBOARD_SHORTCUTS_TITLE {
            "↑↓ / PageUp PageDown scroll · ? / Enter / Space / Esc back"
        } else {
            "↑↓ / PageUp PageDown scroll · Esc back"
        }
    } else if app.panel.is_some() || has_inline_confirm(app) || app.find.is_some() {
        // Interactive panels, inline approval/trust cards, and `/find` render their own
        // authoritative key hints; keep the bottom-left footer clean and non-redundant.
        ""
    } else if app.shell_mode {
        if shell_mode_attach(app) {
            if compact_width {
                "!! attach · Esc"
            } else {
                "!! attached to next turn · Esc back"
            }
        } else if compact_width {
            "! attach · Esc"
        } else {
            "! attach · Esc back"
        }
    } else {
        "/command · @ file/directory · $ skill"
    };
    let has_queue = show_queue && entry.is_some_and(|e| !e.queued_prompts.is_empty());
    let stacked = area.width < FOOTER_STACK_BELOW;
    let chrome_rows = footer_base_rows(area.width);
    let chrome_area = if has_queue {
        let sections =
            Layout::vertical([Constraint::Length(1), Constraint::Length(chrome_rows)]).split(area);
        if let Some(e) = entry {
            let count = e.queued_prompts.len();
            let (prefix, suffix) = if e.queue_paused {
                (
                    format!("Queued ({count}, paused): "),
                    " · /queue pop | /queue clear",
                )
            } else {
                (format!("Queued ({count}): "), " · /queue")
            };
            let avail = usize::from(sections[0].width)
                .saturating_sub(prefix.len() + suffix.len() + 1)
                .clamp(8, 48);
            let preview = e
                .queued_prompts
                .front()
                .map(|front| format_queued_prompt_preview(front, avail))
                .unwrap_or_default();
            let queue_line = format!("{prefix}{preview}{suffix}");
            frame.render_widget(
                Paragraph::new(queue_line).style(Style::default().fg(if e.queue_paused {
                    theme.warn
                } else {
                    theme.muted
                })),
                sections[0],
            );
        }
        sections[1]
    } else {
        area
    };

    let hint_style = Style::default().fg(if app.confirmation.is_some() {
        theme.warn
    } else if app.shell_mode {
        shell_mode_color(app, theme)
    } else {
        theme.muted
    });
    let status_spans = |width: u16| -> Vec<Span<'static>> {
        if let Some(e) = entry {
            build_status_spans(e, usize::from(width), theme)
        } else {
            vec![Span::styled(
                truncate_display_width(
                    &format!("{} saved sessions · Ctrl-P commands", app.entries.len()),
                    usize::from(width),
                ),
                Style::default().fg(theme.muted),
            )]
        }
    };

    if stacked {
        let rows =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(chrome_area);
        frame.render_widget(
            Paragraph::new(truncate_display_width(message, usize::from(rows[0].width)))
                .style(hint_style),
            rows[0],
        );
        frame.render_widget(
            Paragraph::new(Line::from(status_spans(rows[1].width))),
            rows[1],
        );
    } else {
        let status = status_spans(chrome_area.width);
        let status_width: usize = status.iter().map(|s| s.content.width()).sum();
        let hint_budget = usize::from(chrome_area.width).saturating_sub(status_width + 1);
        let hint = truncate_display_width(message, hint_budget);
        let columns = Layout::horizontal([
            Constraint::Length(u16::try_from(hint.width()).unwrap_or(u16::MAX)),
            Constraint::Min(0),
        ])
        .split(chrome_area);
        frame.render_widget(Paragraph::new(hint).style(hint_style), columns[0]);
        frame.render_widget(
            Paragraph::new(Line::from(status).alignment(Alignment::Right)),
            columns[1],
        );
    }
}
