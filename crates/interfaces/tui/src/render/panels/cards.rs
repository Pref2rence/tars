use crate::app::App;
use crate::app::layout::{
    approval_hint_text, build_clarification_layout, file_write_diff_lines,
    truncate_spans_display_width,
};
use crate::text::wrapped_hint_rows;
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};

pub(in super::super) fn folder_trust(frame: &mut Frame<'_>, app: &App, area: Rect, theme: &Theme) {
    let wizard = app.folder_trust.as_ref().unwrap();
    let compact = area.height < 16 || area.width < 46;
    let short_path = crate::text::format_workspace_label(&wizard.workspace_root, usize::MAX);
    let full_path =
        tars_app::permission::escape_untrusted_text(&wizard.workspace_root.display().to_string());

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
            tars_app::permission::escape_untrusted_text(&wizard.error),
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

pub(in super::super) fn confirm(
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

pub(super) fn inline_card_block(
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
    let fitted = truncate_spans_display_width(
        vec![Span::styled(title.to_owned(), title_style)],
        max_title,
        theme,
    );
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(color))
        .title(Line::from(fitted))
}

pub(in super::super) fn approval(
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
        tars_app::permission::ApprovalSubject::Command {
            target: tars_app::permission::CommandTarget::Outside { .. },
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
        tars_app::permission::ApprovalSubject::FileWrite { path, action, .. } => {
            let verb = match (action, req.tool_name.as_str()) {
                (tars_app::permission::WriteAction::Created, _) => "Create file",
                (tars_app::permission::WriteAction::Updated, "edit_file") => "Edit file",
                (tars_app::permission::WriteAction::Updated, "write_file") => "Overwrite file",
                (tars_app::permission::WriteAction::Updated, _) => "Update file",
            };
            format!(
                "{verb} {} (mode: {})",
                tars_app::permission::escape_untrusted_text(path),
                req.mode,
            )
        }
        tars_app::permission::ApprovalSubject::Command {
            target: tars_app::permission::CommandTarget::Outside { .. },
            ..
        } => {
            format!("Run command outside the sandbox (mode: {})", req.mode)
        }
        tars_app::permission::ApprovalSubject::Command { .. } => {
            format!("Run command (mode: {})", req.mode)
        }
        tars_app::permission::ApprovalSubject::McpCall { server, tool, .. } => {
            format!(
                "Call MCP tool {}/{} (mode: {})",
                tars_app::permission::escape_untrusted_text(server),
                tars_app::permission::escape_untrusted_text(tool),
                req.mode,
            )
        }
    };

    let agent_prefix = crate::app::layout::approval_agent_prefix(&req.origin, entry.id());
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
            tars_app::permission::ApprovalSubject::FileWrite { .. } => {
                format!(
                    "({} more pending write confirmation(s) in queue)",
                    entry.approval_queue.len() - 1
                )
            }
            tars_app::permission::ApprovalSubject::Command { .. }
            | tars_app::permission::ApprovalSubject::McpCall { .. } => {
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
        tars_app::permission::ApprovalSubject::FileWrite { diff, action, .. } => {
            let escaped_diff = tars_app::permission::escape_untrusted_text(diff);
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
        tars_app::permission::ApprovalSubject::Command { .. } => {
            let body =
                tars_app::permission::command_body(&req.subject).expect("command approval body");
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
        tars_app::permission::ApprovalSubject::McpCall { arguments, .. } => {
            let escaped_args = tars_app::permission::escape_untrusted_text(arguments);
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

pub(in super::super) fn clarification(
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
