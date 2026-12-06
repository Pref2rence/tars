use crate::app::{Entry, PendingClarification};
use crate::text::{
    display_single_line, tail_slice_display_width, wrap_text_to_width, wrapped_hint_rows,
};
use crate::theme::Theme;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) fn approval_agent_prefix(
    origin: &tars_app::permission::ApprovalOrigin,
    entry_id: &str,
) -> String {
    let is_child_id = !origin.agent_id.is_empty() && origin.agent_id != entry_id;
    let is_child_name = !origin.agent_name.is_empty() && origin.agent_name != "main";
    if is_child_id || is_child_name {
        let name = if origin.agent_name.is_empty() {
            origin.agent_id.as_str()
        } else {
            origin.agent_name.as_str()
        };
        format!(
            "[agent: {}] ",
            tars_app::permission::escape_untrusted_text(name)
        )
    } else {
        String::new()
    }
}

pub(crate) fn truncate_spans_display_width(
    spans: Vec<Span<'static>>,
    max_width: usize,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let total: usize = spans.iter().map(|s| s.content.width()).sum();
    if total <= max_width {
        return spans;
    }
    if max_width == 0 {
        return Vec::new();
    }
    if max_width == 1 {
        let style = spans
            .last()
            .map_or_else(|| Style::default().fg(theme.muted), |s| s.style);
        return vec![Span::styled("…", style)];
    }
    let limit = max_width - 1;
    let mut cols = 0usize;
    let mut out = Vec::new();
    let mut last_style = Style::default().fg(theme.muted);
    for span in spans {
        last_style = span.style;
        let w = span.content.width();
        if cols + w <= limit {
            cols += w;
            out.push(span);
        } else {
            let remaining = limit.saturating_sub(cols);
            let mut end = 0usize;
            for (offset, grapheme) in span.content.grapheme_indices(true) {
                let gw = grapheme.width();
                if cols + gw > limit {
                    break;
                }
                cols += gw;
                end = offset + grapheme.len();
            }
            if end > 0 && remaining > 0 {
                out.push(Span::styled(span.content[..end].to_owned(), span.style));
            }
            out.push(Span::styled("…", span.style));
            return out;
        }
    }
    out.push(Span::styled("…", last_style));
    out
}

pub(crate) fn approval_hint_text(
    subject: &tars_app::permission::ApprovalSubject,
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
        tars_app::permission::ApprovalSubject::Command {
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
        tars_app::permission::ApprovalSubject::Command {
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

pub(crate) fn approval_hint_rows(
    subject: &tars_app::permission::ApprovalSubject,
    reason_open: bool,
    width: u16,
) -> u16 {
    wrapped_hint_rows(approval_hint_text(subject, reason_open, width), width)
}

pub(crate) fn file_write_diff_lines(
    escaped_diff: &str,
    action: tars_app::permission::WriteAction,
) -> Vec<&str> {
    let lines: Vec<&str> = escaped_diff.lines().collect();
    if action == tars_app::permission::WriteAction::Created {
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

fn clarification_hint(
    req: &PendingClarification,
    question: &tars_app::permission::ClarificationQuestion,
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

pub(crate) struct ClarificationLayout<'a> {
    pub(crate) header_lines: Vec<Line<'a>>,
    pub(crate) body_lines: Vec<Line<'a>>,
    pub(crate) row_ranges: Vec<(usize, usize)>,
    pub(crate) hint: &'static str,
}

pub(crate) fn build_clarification_layout<'a>(
    entry: &Entry,
    req: &PendingClarification,
    inner_width: u16,
    theme: &Theme,
) -> ClarificationLayout<'a> {
    use unicode_width::UnicodeWidthStr;

    let width = usize::from(inner_width.max(1));
    let question = req
        .current()
        .expect("clarification request must have at least one question");
    let q_idx = req.current_question;

    let agent_prefix = approval_agent_prefix(&req.origin, entry.id());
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
    let mut header_lines = vec![Line::from(truncate_spans_display_width(
        title_spans,
        width,
        theme,
    ))];

    let escaped_question = tars_app::permission::escape_untrusted_text(&question.question);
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

        let escaped_label = tars_app::permission::escape_untrusted_text(&opt.label);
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
            let escaped_desc = tars_app::permission::escape_untrusted_text(desc);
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
            let escaped_draft = display_single_line(&req.custom_draft);
            let shown = tail_slice_display_width(&escaped_draft, max_draft_w);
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
                Some(saved) => format!("Custom: {}", display_single_line(saved)),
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

pub(crate) fn clarification_card_desired_rows(
    entry: &Entry,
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
