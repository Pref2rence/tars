use crate::app::App;
use crate::app::layout::{
    ConversationSlices, content_notice_lines_and_height, has_inline_confirm, header_height,
    highlight_line_matches, highlight_line_selection, inset, layout_heights,
    truncate_spans_display_width,
};
use crate::text::tail_slice_display_width;
use crate::transcript::RowHit;
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

mod chrome;
mod header;
#[cfg(test)]
mod tests;

use chrome::{
    composer_badge, footer, render_history_search_bar, render_margin_scrollbar,
    trim_trailing_orphaned_table_border, welcome,
};
use header::format_attachment_bar;
use header::{
    build_activity_line, build_header_lines, is_empty_landing, shell_mode_color,
    sticky_user_prompt_lines, truncate_display_width,
};

/// Places the terminal cursor on the first row of `area` at display column
/// `col`, clamped inside the area so a long query never pushes it off-screen.
fn set_bar_cursor(frame: &mut Frame<'_>, area: Rect, col: usize) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let col = col.min(usize::from(area.width - 1)) as u16;
    frame.set_cursor_position((area.x + col, area.y));
}

/// `ratatui-textarea` paints its caret as the only `REVERSED` cell in the
/// editor area. Locate it, drop the reverse video so the terminal's own cursor
/// is the only caret, and move the terminal cursor onto it. Terminals anchor
/// IME preedit text and candidate windows at the terminal cursor, so leaving it
/// wherever the last buffer diff ended up misplaced Chinese input.
fn place_composer_cursor(
    frame: &mut Frame<'_>,
    app: &App,
    editor: &ratatui_textarea::TextArea<'_>,
    area: Rect,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let screen = editor.screen_cursor();
    let row = u16::try_from(screen.row).unwrap_or(u16::MAX);
    if let Some(pos) = take_rendered_caret(frame.buffer_mut(), area) {
        let top = row.saturating_sub(pos.1.saturating_sub(area.y));
        app.composer_scroll_top.set(top);
        frame.set_cursor_position(pos);
        return;
    }
    // The caret at the right edge is clipped out of the buffer; fall back to
    // the editor's screen row plus our tracked scroll offset.
    let top = next_scroll_top(app.composer_scroll_top.get(), row, area.height);
    let row_on_screen = row.saturating_sub(top).min(area.height - 1);
    let col = u16::try_from(screen.col)
        .unwrap_or(u16::MAX)
        .min(area.width - 1);
    frame.set_cursor_position((area.x + col, area.y + row_on_screen));
}

fn take_rendered_caret(buf: &mut Buffer, area: Rect) -> Option<(u16, u16)> {
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let cell = &mut buf[(x, y)];
            if cell.modifier.contains(Modifier::REVERSED) {
                cell.modifier.remove(Modifier::REVERSED);
                return Some((x, y));
            }
        }
    }
    None
}

/// Same recurrence as `ratatui-textarea`'s private `next_scroll_top`.
fn next_scroll_top(prev_top: u16, cursor_row: u16, height: u16) -> u16 {
    if height == 0 || cursor_row < prev_top {
        cursor_row
    } else if prev_top.saturating_add(height) <= cursor_row {
        cursor_row + 1 - height
    } else {
        prev_top
    }
}

pub(crate) fn draw(frame: &mut Frame<'_>, app: &App) {
    let theme = app.theme();
    app.transcript_hit_rect.set(Rect::default());
    app.transcript_hits.replace(Vec::new());
    app.transcript_viewport_start.set(0);
    app.transcript_row_indices.replace(Vec::new());
    app.sticky_prompt_target.set(None);
    if let Some(startup) = &app.startup {
        super::splash::draw(frame, startup, &theme);
        return;
    }
    let area = frame.area();
    let pending = app.entries.get(app.selected).is_some_and(|entry| {
        entry.workspace_rules_trust.is_some()
            || entry.workspace_agents_trust.is_some()
            || entry.workspace_mcp_trust.is_some()
            || entry.has_pending_prompt()
    });
    let approval_visible =
        pending && app.panel.is_none() && app.folder_trust.is_none() && app.confirmation.is_none();
    let minimum_height = if approval_visible { 19 } else { 12 };
    if app.too_small || area.width < 30 || area.height < minimum_height {
        let message = if approval_visible {
            "Resize to at least 30 x 19 to answer the pending confirmation. Esc / Ctrl-C cancels this turn. Ctrl-Q quits."
        } else {
            "Resize to 30 x 12. Ctrl-C / Ctrl-Q quits."
        };
        frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: false }), area);
        return;
    }
    let body = inset(area);
    let inline_confirm = has_inline_confirm(app);
    let heights = layout_heights(app, body.width, area.height);
    let regions = Layout::vertical([
        Constraint::Length(heights.header),
        if inline_confirm {
            Constraint::Min(0)
        } else {
            Constraint::Min(1)
        },
        Constraint::Length(heights.scroll_bar),
        Constraint::Length(heights.activity_bar),
        Constraint::Length(heights.find_bar),
        Constraint::Length(heights.history_bar),
        Constraint::Length(heights.attachment_bar),
        Constraint::Length(heights.input + heights.inline_card),
        Constraint::Length(heights.footer_base + heights.queue_bar),
    ])
    .split(body);
    let entry = app.entries.get(app.selected);
    frame.render_widget(
        Paragraph::new(build_header_lines(
            app,
            entry,
            usize::from(regions[0].width),
            heights.header,
            &theme,
        )),
        regions[0],
    );
    let overlay_height = area.height.saturating_sub(header_height(area.height) + 1);
    if let Some(confirmation) = &app.confirmation {
        super::panels::confirm(
            frame,
            confirmation,
            Rect {
                y: regions[1].y,
                height: overlay_height,
                ..body
            },
            &theme,
        );
        return;
    }
    if app.folder_trust.is_some() {
        super::panels::folder_trust(
            frame,
            app,
            Rect {
                y: regions[1].y,
                height: overlay_height,
                ..body
            },
            &theme,
        );
        return;
    }
    let between_header_and_footer = regions[8].y.saturating_sub(regions[1].y);
    let mut active_viewport_stats: Option<(usize, usize)> = None;
    let show_content_notices =
        !inline_confirm && app.panel.is_none() && app.at_popup.is_none() && regions[1].height > 0;
    let (content_notice_lines, notice_height) = if show_content_notices {
        content_notice_lines_and_height(
            app,
            entry,
            regions[1].width,
            regions[1].height,
            area.height,
            &theme,
        )
    } else {
        (Vec::new(), 0)
    };
    let (conv_area, content_notice_area) = if notice_height > 0 {
        let split = Layout::vertical([Constraint::Min(0), Constraint::Length(notice_height)])
            .split(regions[1]);
        (split[0], Some(split[1]))
    } else {
        (regions[1], None)
    };
    if let Some(entry) = entry {
        let height = usize::from(conv_area.height);
        let viewport = entry.viewport(height);
        active_viewport_stats = Some((viewport.start, viewport.end));
        if conv_area.height > 0 {
            let start = viewport.start;
            let sticky = viewport.sticky;
            let mut lines = Vec::with_capacity(height);
            let mut hits: Vec<Option<RowHit>> = Vec::with_capacity(height);
            let mut row_indices: Vec<Option<usize>> = Vec::with_capacity(height);
            let slices = ConversationSlices::new(app, entry, usize::from(conv_area.width), &theme);
            let preview_start = slices.preview_start;
            let mut sticky_prompt_target = None;
            if let Some(anchor) = &viewport.sticky_prompt {
                let row_start = lines.len();
                lines.extend(sticky_user_prompt_lines(
                    &anchor.preview,
                    anchor.status,
                    usize::from(conv_area.width),
                    &theme,
                ));
                let row_end = lines.len();
                let count = row_end - row_start;
                hits.extend(std::iter::repeat_n(None, count));
                row_indices.extend(std::iter::repeat_n(None, count));
                sticky_prompt_target = Some(crate::app::StickyPromptTarget {
                    row_start,
                    row_end,
                    block_start: anchor.block_start,
                });
            }
            if sticky && height == 1 {
                // At minimum terminal height, retain both the temporary label and
                // the latest text instead of spending the sole row on a heading.
                let label = entry.preview.compact_label();
                let body_offset = slices
                    .active_episode
                    .body_header_offset
                    .unwrap_or(slices.active_episode.lines.len());
                let rel_offset = body_offset + start.saturating_sub(preview_start);
                let text: String = slices
                    .active_episode
                    .lines
                    .get(rel_offset)
                    .map(|line| {
                        line.spans
                            .iter()
                            .map(|s| s.content.as_ref())
                            .collect::<String>()
                    })
                    .unwrap_or_default();
                let space = usize::from(conv_area.width).saturating_sub(label.width());
                let mut tail = text.len();
                let mut cells = 0;
                for (offset, grapheme) in text.grapheme_indices(true).rev() {
                    cells += grapheme.width();
                    if cells > space {
                        break;
                    }
                    tail = offset;
                }
                lines.push(Line::from(vec![
                    Span::styled(
                        label,
                        Style::default().fg(if entry.preview.warning().is_some() {
                            theme.warn
                        } else {
                            theme.muted
                        }),
                    ),
                    Span::raw(text[tail..].to_owned()),
                ]));
                hits.push(None);
                row_indices.push(None);
            } else if sticky {
                let preview_reserved = viewport.reserved.saturating_sub(lines.len());
                let compact_warning = preview_reserved == 1 && entry.preview.warning().is_some();
                lines.push(Line::styled(
                    if compact_warning {
                        entry.preview.compact_label()
                    } else {
                        entry.preview.label()
                    },
                    Style::default().fg(if compact_warning {
                        theme.warn
                    } else {
                        theme.muted
                    }),
                ));
                hits.push(None);
                row_indices.push(None);
                if let Some(warning) = entry.preview.warning()
                    && lines.len() < viewport.reserved
                {
                    lines.push(Line::styled(warning, Style::default().fg(theme.warn)));
                    hits.push(None);
                    row_indices.push(None);
                }
            }
            let active_find = app.find.as_ref().filter(|f| !f.query.is_empty()).map(|f| {
                (
                    f.query.to_lowercase(),
                    f.matches.get(f.current).copied(),
                    &f.matches,
                )
            });
            for index in start..entry.conversation_len() {
                if lines.len() >= height {
                    break;
                }
                let Some((line, hit)) = slices.line_and_hit(entry, index, &theme) else {
                    continue;
                };
                let mut rendered = if (index < slices.committed)
                    && let Some((needle, active_idx, matches)) = &active_find
                    && matches.binary_search(&index).is_ok()
                {
                    highlight_line_matches(line, needle, *active_idx == Some(index), &theme)
                } else {
                    line
                };
                if let Some(sel) = app.text_selection {
                    rendered = highlight_line_selection(rendered, index, sel);
                }
                lines.push(rendered);
                hits.push(hit);
                row_indices.push(Some(index));
            }
            app.transcript_hit_rect.set(conv_area);
            if entry.viewed_agent_id.is_some() && entry.transcript.text.is_empty() {
                let label = entry
                    .viewed_agent_label
                    .as_deref()
                    .or(entry.viewed_agent_id.as_deref())
                    .unwrap_or("child");
                frame.render_widget(
                    Paragraph::new(vec![
                        Line::default(),
                        Line::styled(
                            format!(
                                "Child agent {} (read-only)",
                                tars_governance::escape_untrusted_text(label)
                            ),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Line::default(),
                        Line::from("Waiting for idle materials, or no conversation recorded yet."),
                        Line::styled(
                            "Run /agents main to return to the entry agent.",
                            Style::default().fg(theme.muted),
                        ),
                    ])
                    .wrap(Wrap { trim: false }),
                    conv_area,
                );
            } else if is_empty_landing(Some(entry)) {
                welcome(frame, app, conv_area, Some(entry), &theme);
            } else {
                app.transcript_hits.replace(hits);
                app.transcript_viewport_start.set(start);
                app.transcript_row_indices.replace(row_indices);
                app.sticky_prompt_target.set(sticky_prompt_target);
                trim_trailing_orphaned_table_border(&mut lines);
                frame.render_widget(Paragraph::new(lines), conv_area);
                render_margin_scrollbar(
                    frame,
                    area,
                    conv_area,
                    entry.conversation_len(),
                    viewport.start,
                    viewport.sticky,
                    &theme,
                );
            }
        }
    } else if conv_area.height > 0 {
        welcome(frame, app, conv_area, None, &theme);
    }
    if let Some(notice_area) = content_notice_area {
        let visible_count = usize::from(notice_area.height);
        let lines = if content_notice_lines.len() > visible_count {
            content_notice_lines[content_notice_lines.len() - visible_count..].to_vec()
        } else {
            content_notice_lines
        };
        frame.render_widget(Paragraph::new(lines), notice_area);
    }
    if heights.scroll_bar > 0
        && let Some(entry) = entry
        && let Some((start, end)) = active_viewport_stats
    {
        let bar_width = usize::from(regions[2].width);
        let line = if entry.has_unread_output {
            Line::styled(
                truncate_display_width("↓ New output · End/PgDn", bar_width),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            let below = end.saturating_sub(start).max(1);
            let unit = if below == 1 { "line" } else { "lines" };
            let label = if start == 0 {
                format!("↑ Top · {below} {unit} below · End to follow")
            } else {
                format!("↑ Scrolled · {below} {unit} below · End to follow")
            };
            Line::styled(
                truncate_display_width(&label, bar_width),
                Style::default().fg(theme.muted),
            )
        };
        frame.render_widget(Paragraph::new(line), regions[2]);
    }
    if heights.activity_bar > 0
        && let Some(entry) = entry
    {
        frame.render_widget(
            Paragraph::new(build_activity_line(
                app,
                entry,
                usize::from(regions[3].width),
                &theme,
            )),
            regions[3],
        );
    }
    if heights.find_bar > 0
        && let Some(find) = &app.find
    {
        let width = usize::from(regions[4].width);
        let escaped_query = crate::text::display_single_line(&find.query);
        let suffix = if find.query.is_empty() {
            "type to search · Esc close".to_owned()
        } else if find.matches.is_empty() {
            "No matches · Esc close".to_owned()
        } else {
            let pos = find.current + 1;
            let total = find.matches.len();
            if find.editing {
                format!("{pos}/{total} · Enter/n next · N prev · Esc close")
            } else {
                format!("{pos}/{total} · n next · N prev · / edit · Esc close")
            }
        };
        let prefix_w = "Find: ".width();
        let cursor_w = usize::from(find.editing);
        let sep_w = 2usize;
        let max_q_w = width
            .saturating_sub(prefix_w + cursor_w + sep_w + suffix.width().min(width / 2))
            .max(4);
        let shown_query = tail_slice_display_width(&escaped_query, max_q_w);
        let spans = vec![
            Span::styled(
                "Find: ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(shown_query.to_owned()),
            Span::styled(format!("  {suffix}"), Style::default().fg(theme.muted)),
        ];
        frame.render_widget(
            Paragraph::new(Line::from(truncate_spans_display_width(
                spans, width, &theme,
            ))),
            regions[4],
        );
        if find.editing {
            set_bar_cursor(frame, regions[4], prefix_w + shown_query.width());
        }
    }
    if heights.history_bar > 0
        && let Some(search) = &app.history_search
    {
        render_history_search_bar(frame, app, search, regions[5], &theme);
    }
    if heights.attachment_bar > 0
        && let Some(entry) = entry
    {
        const PREFIX: &str = "Images: ";
        let avail = usize::from(regions[6].width).saturating_sub(PREFIX.len());
        let bar = format_attachment_bar(&entry.pending_images, avail);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(PREFIX, Style::default().fg(theme.accent)),
                Span::styled(bar, Style::default().fg(theme.muted)),
            ])),
            regions[6],
        );
    }
    if inline_confirm && let Some(entry) = entry {
        if entry.workspace_rules_trust.is_some() {
            super::panels::workspace_rules_trust(frame, app, entry, regions[7], &theme);
        } else if entry.workspace_agents_trust.is_some() {
            super::panels::workspace_agents_trust(frame, app, entry, regions[7], &theme);
        } else if entry.workspace_mcp_trust.is_some() {
            super::panels::workspace_mcp_trust(frame, app, entry, regions[7], &theme);
        } else if let Some(front_kind) = entry.front_prompt_kind() {
            match front_kind {
                crate::app::PromptKind::Approval => {
                    super::panels::approval(frame, app, entry, regions[7], &theme);
                }
                crate::app::PromptKind::Clarification => {
                    super::panels::clarification(frame, app, entry, regions[7], &theme);
                }
            }
        }
    } else {
        let commands_query = match &app.panel {
            Some(crate::app::Panel::Commands { query, .. }) => Some(query.as_str()),
            _ => None,
        };
        let has_modal_panel = app
            .panel
            .as_ref()
            .is_some_and(|panel| !matches!(panel, crate::app::Panel::Commands { .. }));
        let border_color = if commands_query.is_some() {
            theme.accent
        } else if app.find.is_some() || has_modal_panel {
            theme.muted
        } else if app.shell_mode {
            shell_mode_color(app, &theme)
        } else {
            theme.accent
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color));
        let block = match composer_badge(app, entry, usize::from(regions[7].width), &theme) {
            Some(badge) => block.title_bottom(badge),
            None => block,
        };
        let inner = block.inner(regions[7]);
        frame.render_widget(block, regions[7]);
        let (prompt_glyph, prompt_style) = if app.shell_mode && commands_query.is_none() {
            (
                "!",
                Style::default()
                    .fg(shell_mode_color(app, &theme))
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            ("❯", Style::default().fg(theme.accent))
        };
        let prompt_area = Rect {
            x: inner.x.saturating_add(1).min(inner.right()),
            width: inner.width.saturating_sub(1),
            ..inner
        };
        frame.render_widget(
            Paragraph::new(prompt_glyph).style(prompt_style),
            prompt_area,
        );
        let editor_area = Rect {
            x: inner.x.saturating_add(3).min(inner.right()),
            width: inner.width.saturating_sub(4),
            ..inner
        };
        let composer_focused =
            app.panel.is_none() && app.find.is_none() && app.history_search.is_none();
        if let Some(query) = commands_query {
            let escaped = crate::text::display_single_line(query);
            let full = format!("/{escaped}");
            let max_text_width = usize::from(editor_area.width.saturating_sub(1));
            let shown = tail_slice_display_width(&full, max_text_width);
            let mut spans = vec![Span::raw(shown.to_owned())];
            if query.is_empty() {
                let used = shown.width();
                let rem = usize::from(editor_area.width).saturating_sub(used);
                if rem > 0 {
                    spans.push(Span::styled(
                        truncate_display_width(" type a command…", rem),
                        Style::default().fg(theme.muted),
                    ));
                }
            }
            frame.render_widget(Paragraph::new(Line::from(spans)), editor_area);
            set_bar_cursor(frame, editor_area, shown.width());
        } else if !app.has_active_text_draft() && app.panel.is_none() {
            let placeholder = if app.shell_mode {
                "Run local shell command… (! attach · Esc back)"
            } else if let Some(entry) = entry {
                if entry.viewed_agent_id.is_some() {
                    "Read-only child agent view · /agents to return to main"
                } else if entry.session.is_some() {
                    if entry.pending_images.is_empty() {
                        "Ask something…"
                    } else {
                        "Add a message or press Enter to send image(s)…"
                    }
                } else {
                    "/open to resume, or /new"
                }
            } else {
                "/new to start · /provider · /sessions"
            };
            let spans = vec![Span::styled(placeholder, Style::default().fg(theme.muted))];
            frame.render_widget(Paragraph::new(Line::from(spans)), editor_area);
            if composer_focused {
                set_bar_cursor(frame, editor_area, 0);
            }
        } else if app.find.is_some() {
            let mut unfocused = app.active_editor().clone();
            unfocused.set_cursor_style(Style::default());
            frame.render_widget(&unfocused, editor_area);
        } else {
            let editor = app.active_editor();
            frame.render_widget(editor, editor_area);
            if composer_focused {
                place_composer_cursor(frame, app, editor, editor_area);
            }
        }
    }
    footer(frame, app, regions[8], heights.queue_bar > 0, &theme);
    if let Some(crate::app::Panel::Commands { query, selected }) = &app.panel {
        let matches = app.matching_slash_command_items(query);
        let max_rows = usize::from(regions[1].height.saturating_sub(2)).clamp(1, 12);
        let desired_rows = if matches.is_empty() {
            if body.width < 33 { 2 } else { 1 }
        } else {
            matches.len().min(max_rows) as u16
        };
        let show_header = regions[1].height >= 2;
        let popup_height = (desired_rows + u16::from(show_header))
            .min(regions[1].height)
            .max(1);
        let show_header = show_header && popup_height >= 2;
        let popup_y = regions[1].y + regions[1].height.saturating_sub(popup_height);
        let popup_area = Rect {
            x: body.x,
            y: popup_y,
            width: body.width,
            height: popup_height,
        };
        super::panels::commands_popup(
            frame,
            app,
            query,
            *selected,
            show_header,
            popup_area,
            &theme,
        );
    } else if let Some(panel) = &app.panel {
        let (panel_notices, panel_notice_h) = content_notice_lines_and_height(
            app,
            entry,
            body.width,
            between_header_and_footer,
            area.height,
            &theme,
        );
        let panel_height = between_header_and_footer.saturating_sub(panel_notice_h);
        super::panels::draw(
            frame,
            app,
            panel,
            Rect {
                y: regions[1].y,
                height: panel_height,
                ..body
            },
            &theme,
        );
        if panel_notice_h > 0 {
            let notice_area = Rect {
                y: regions[1].y + panel_height,
                height: panel_notice_h,
                ..body
            };
            let visible_count = usize::from(notice_area.height);
            let lines = if panel_notices.len() > visible_count {
                panel_notices[panel_notices.len() - visible_count..].to_vec()
            } else {
                panel_notices
            };
            frame.render_widget(Paragraph::new(lines), notice_area);
        }
    } else if !inline_confirm
        && let Some(at_popup) = &app.at_popup
        && regions[1].height > 0
    {
        let max_rows = usize::from(regions[1].height.saturating_sub(2)).clamp(1, 12);
        let desired_rows = if at_popup.candidates.is_empty() {
            if body.width < 29 { 2 } else { 1 }
        } else {
            at_popup.candidates.len().min(max_rows) as u16
        };
        let show_header = regions[1].height >= 2;
        let popup_height = (desired_rows + u16::from(show_header))
            .min(regions[1].height)
            .max(1);
        let show_header = show_header && popup_height >= 2;
        let popup_y = regions[1].y + regions[1].height.saturating_sub(popup_height);
        let popup_area = Rect {
            x: body.x,
            y: popup_y,
            width: body.width,
            height: popup_height,
        };
        super::panels::at_popup(frame, at_popup, show_header, popup_area, &theme);
    }
}
