use crate::app::layout::{
    ConversationSlices, FOOTER_STACK_BELOW, content_notice_lines_and_height, footer_base_rows,
    format_queued_prompt_preview, has_inline_confirm, header_height, highlight_line_matches,
    highlight_line_selection, inset, layout_heights, truncate_spans_display_width,
};
use crate::app::{App, Confirmation, Entry};
use crate::text::{format_queue_preview, format_workspace_label, tail_slice_display_width};
use crate::theme::{SPINNER_FRAMES, THINKING_GLYPH, Theme};
use crate::transcript::RowHit;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn truncate_display_width(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_owned();
    }
    let limit = max_width - 1;
    let mut cols = 0usize;
    let mut end = 0usize;
    for (offset, grapheme) in text.grapheme_indices(true) {
        let w = grapheme.width();
        if cols + w > limit {
            break;
        }
        cols += w;
        end = offset + grapheme.len();
    }
    format!("{}…", &text[..end])
}

pub(crate) fn format_attachment_bar(
    images: &[tars_app::media::PreparedImage],
    max_width: usize,
) -> String {
    let mut joined = String::new();
    for (idx, img) in images.iter().enumerate() {
        if idx > 0 {
            joined.push(' ');
        }
        let name = img.name.as_deref().unwrap_or("image");
        let escaped = tars_app::permission::escape_untrusted_text(name);
        let size = crate::input::image::format_human_size(img.size_bytes);
        joined.push_str(&format!("[{}: {escaped} ({size})]", idx + 1));
    }
    truncate_display_width(&joined, max_width)
}

fn is_empty_landing(entry: Option<&Entry>) -> bool {
    match entry {
        None => true,
        Some(e) => {
            e.viewed_agent_id.is_none()
                && e.transcript.is_conversation_empty()
                && e.history.is_empty()
                && e.user_shell_cards.is_empty()
                && e.last_turn_error.is_none()
                && !e.preview.is_active()
                && e.tools.calls.is_empty()
                && e.child_progress.is_empty()
        }
    }
}

fn shell_mode_attach(app: &App) -> bool {
    app.shell_mode
        && app
            .active_editor()
            .lines()
            .first()
            .is_some_and(|line| line.trim_start().starts_with('!'))
}

fn shell_mode_color(app: &App, theme: &Theme) -> ratatui::style::Color {
    if shell_mode_attach(app) {
        theme.shell_attach
    } else {
        theme.warn
    }
}

fn build_header_lines(
    _app: &App,
    entry: Option<&Entry>,
    max_width: usize,
    rows: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let version = format!(" v{}", env!("CARGO_PKG_VERSION"));
    let mut spans = vec![
        Span::styled(
            "TARS",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(version.clone(), Style::default().fg(theme.muted)),
    ];
    let mut used = "TARS".width() + version.width();

    if let Some(e) = entry {
        let agent_part = e.viewed_agent_id.as_ref().map(|agent_id| {
            let label = e.viewed_agent_label.as_deref().unwrap_or(agent_id.as_str());
            format!(
                "agent: {} (read-only)",
                crate::text::display_single_line(label)
            )
        });
        let session_title = e.title().map(|t| crate::text::display_single_line(&t));
        let agent_reserve = agent_part.as_ref().map_or(0, |a| 3 + a.width());

        if let Some(title) = session_title
            && used + 3 < max_width
        {
            let avail_for_title = max_width.saturating_sub(used + 3 + agent_reserve);
            if avail_for_title >= 4 {
                let short_title = truncate_display_width(&title, avail_for_title);
                if !short_title.is_empty() && used + 3 + short_title.width() <= max_width {
                    spans.push(Span::styled(" · ", Style::default().fg(theme.muted)));
                    spans.push(Span::styled(
                        short_title.clone(),
                        Style::default().fg(theme.primary),
                    ));
                    used += 3 + short_title.width();
                }
            }
        }

        if let Some(agent_str) = agent_part
            && used + 3 < max_width
        {
            spans.push(Span::styled(" · ", Style::default().fg(theme.muted)));
            spans.push(Span::styled(
                agent_str,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    } else if used + 3 < max_width {
        spans.push(Span::styled(
            " · Local sessions · /new to begin",
            Style::default().fg(theme.muted),
        ));
    }

    let line1 = Line::from(truncate_spans_display_width(spans, max_width, theme));
    if rows > 1 {
        vec![line1, Line::default()]
    } else {
        vec![line1]
    }
}

fn elapsed_suffix(started_at: Option<std::time::Instant>, now: std::time::Instant) -> String {
    started_at
        .map(|t0| format!(" · {:.1}s", now.saturating_duration_since(t0).as_secs_f64()))
        .unwrap_or_default()
}

fn build_activity_line(app: &App, entry: &Entry, max_width: usize, theme: &Theme) -> Line<'static> {
    let now = app.clock.now();
    let spinner = SPINNER_FRAMES[(app.spinner_tick as usize) % SPINNER_FRAMES.len()];
    let active_tools: Vec<_> = entry.tools.active_calls().collect();

    let spans = if let Some(label) = entry.busy {
        let primary = format!("{spinner} {}…", crate::text::display_single_line(label));
        let elapsed = elapsed_suffix(entry.busy_started_at, now);
        let mut s = vec![Span::styled(primary, Style::default().fg(theme.accent))];
        if !elapsed.is_empty() {
            s.push(Span::styled(elapsed, Style::default().fg(theme.muted)));
        }
        s
    } else if let Some((cmd, started_at, silent)) = &entry.user_shell_running {
        let elapsed = elapsed_suffix(Some(*started_at), now);
        let suffix = format!("{elapsed} · Ctrl-B background · Esc interrupt");
        let (prefix, color) = if *silent {
            ("!", theme.warn)
        } else {
            ("!!", theme.shell_attach)
        };
        let fixed_cols =
            11usize + prefix.len() + unicode_width::UnicodeWidthStr::width(suffix.as_str());
        let escaped_cmd = truncate_display_width(
            &crate::text::display_single_line(cmd),
            max_width.saturating_sub(fixed_cols).max(8),
        );
        vec![
            Span::styled(
                format!("{spinner} Running {prefix} {escaped_cmd}"),
                Style::default().fg(color),
            ),
            Span::styled(suffix, Style::default().fg(theme.muted)),
        ]
    } else if !active_tools.is_empty() {
        let running_tools: Vec<_> = active_tools
            .iter()
            .copied()
            .filter(|call| call.phase == tars_app::session::ToolPhase::Running)
            .collect();
        let (verb, shown_tools) = if running_tools.is_empty() {
            ("Waiting", active_tools.as_slice())
        } else {
            ("Running", running_tools.as_slice())
        };
        let tool_desc = if shown_tools.len() == 1 {
            let call = shown_tools[0];
            let parsed_args =
                serde_json::from_str::<serde_json::Value>(&call.arguments_summary).ok();
            let (title, target) = crate::transcript::friendly_tool_title_and_target(
                &call.tool_name,
                parsed_args.as_ref(),
                Some(&call.arguments_summary),
                None,
            );
            match target {
                Some(target) if !target.is_empty() => format!("{verb} {title} ({target})"),
                _ => format!("{verb} {title}"),
            }
        } else if verb == "Waiting" {
            format!("Waiting on {} tools", shown_tools.len())
        } else {
            format!("Running {} tools", shown_tools.len())
        };
        let elapsed = elapsed_suffix(entry.turn_started_at, now);
        let has_running_command = running_tools
            .iter()
            .any(|call| call.tool_name == "run_command");
        let suffix = if has_running_command {
            format!("{elapsed}  ·  Esc to interrupt · Ctrl-B background")
        } else {
            format!("{elapsed}  ·  Esc to interrupt")
        };
        vec![
            Span::styled(
                format!("{spinner} {tool_desc}"),
                Style::default().fg(theme.accent),
            ),
            Span::styled(suffix, Style::default().fg(theme.muted)),
        ]
    } else if entry.preview.is_active()
        && !entry.preview.ready
        && !entry.preview.tool_calls.is_empty()
    {
        let tool_desc = if entry.preview.tool_calls.len() == 1 {
            let call = &entry.preview.tool_calls[0];
            let name = call.name.trim();
            if name.is_empty() {
                "Preparing tool".to_owned()
            } else {
                let parsed_args = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
                let (title, target) = crate::transcript::friendly_tool_title_and_target(
                    name,
                    parsed_args.as_ref(),
                    None,
                    None,
                );
                match target {
                    Some(target) if !target.is_empty() => format!("Preparing {title} ({target})"),
                    _ => format!("Preparing {title}"),
                }
            }
        } else {
            format!("Preparing {} tools", entry.preview.tool_calls.len())
        };
        let elapsed = elapsed_suffix(entry.turn_started_at, now);
        vec![
            Span::styled(
                format!("{spinner} {tool_desc}"),
                Style::default().fg(theme.accent),
            ),
            Span::styled(
                format!("{elapsed}  ·  Esc to interrupt"),
                Style::default().fg(theme.muted),
            ),
        ]
    } else if entry.preview.is_active()
        && !entry.preview.reasoning.is_empty()
        && entry.preview.text.is_empty()
        && !entry.preview.ready
    {
        let elapsed = elapsed_suffix(entry.turn_started_at, now);
        vec![
            Span::styled(
                format!("{THINKING_GLYPH} Thinking"),
                Style::default().fg(theme.accent),
            ),
            Span::styled(
                format!("{elapsed}  ·  Esc to interrupt"),
                Style::default().fg(theme.muted),
            ),
        ]
    } else if entry.is_turn_running()
        || entry.preview.is_active()
        || entry.execution == "Running (background wakeup)"
    {
        let elapsed = elapsed_suffix(entry.turn_started_at, now);
        vec![
            Span::styled(
                format!("{spinner} Generating"),
                Style::default().fg(theme.accent),
            ),
            Span::styled(
                format!("{elapsed}  ·  Esc to interrupt"),
                Style::default().fg(theme.muted),
            ),
        ]
    } else if entry.active_bg_count > 0 {
        let noun = if entry.active_bg_count == 1 {
            "task"
        } else {
            "tasks"
        };
        let mut spans = vec![Span::styled(
            format!(
                "{spinner} {} background {noun} running",
                entry.active_bg_count
            ),
            Style::default().fg(theme.accent),
        )];
        if entry.scroll.is_some()
            && let Some(first) = entry.child_progress.first()
        {
            let elapsed = now
                .saturating_duration_since(first.started_at)
                .as_secs_f64();
            let name = crate::text::display_single_line(&first.name);
            let status = crate::text::display_single_line(&first.status_label);
            spans.push(Span::styled(
                format!(" · [{name}] {status} ({elapsed:.1}s)"),
                Style::default().fg(theme.muted),
            ));
        }
        spans
    } else if let Some(first) = entry.child_progress.first() {
        let elapsed = now
            .saturating_duration_since(first.started_at)
            .as_secs_f64();
        let name = crate::text::display_single_line(&first.name);
        let status = crate::text::display_single_line(&first.status_label);
        let mut spans = vec![
            Span::styled(
                format!("[{name}] "),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{spinner} {status}"),
                Style::default().fg(theme.accent),
            ),
            Span::styled(
                format!(" ({elapsed:.1}s)"),
                Style::default().fg(theme.muted),
            ),
        ];
        if entry.child_progress.len() > 1 {
            spans.push(Span::styled(
                format!(" (+{} more)", entry.child_progress.len() - 1),
                Style::default().fg(theme.muted),
            ));
        }
        spans
    } else {
        vec![Span::styled(
            format!("{spinner} Active"),
            Style::default().fg(theme.accent),
        )]
    };

    Line::from(truncate_spans_display_width(spans, max_width, theme))
}

fn sticky_user_prompt_lines(
    preview: &str,
    status: crate::transcript::StickyPromptStatus,
    max_width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let width = max_width.max(1);
    let bg = Style::default().bg(theme.surface);
    let pad = Line::from(Span::styled(" ".repeat(width), bg));
    let gutter_style = Style::default().fg(theme.accent).bg(theme.surface);
    let text_style = Style::default().fg(theme.surface_fg).bg(theme.surface);
    let badge = match status {
        crate::transcript::StickyPromptStatus::None => None,
        crate::transcript::StickyPromptStatus::Done => {
            Some(("Done", Style::default().fg(theme.ok).bg(theme.surface)))
        }
        crate::transcript::StickyPromptStatus::Interrupted => Some((
            "interrupted",
            Style::default().fg(theme.warn).bg(theme.surface),
        )),
    };
    let content = if width < 6 {
        let fit = truncate_display_width(preview, width);
        let fill = " ".repeat(width.saturating_sub(fit.width()));
        Line::from(vec![Span::styled(fit, text_style), Span::styled(fill, bg)])
    } else if let Some((label, badge_style)) = badge
        && width >= label.len() + 8
    {
        // Reserve `" › "` (3), two-space gap + `" "` right outer padding (label.len() + 3).
        let body_budget = width.saturating_sub(3 + label.len() + 3);
        let fit = truncate_display_width(preview, body_budget);
        let gap = width.saturating_sub(3 + fit.width() + label.len() + 1);
        Line::from(vec![
            Span::styled(" › ", gutter_style),
            Span::styled(fit, text_style),
            Span::styled(" ".repeat(gap), bg),
            Span::styled(label, badge_style),
            Span::styled(" ", bg),
        ])
    } else {
        let body_budget = width.saturating_sub(4);
        let fit = truncate_display_width(preview, body_budget);
        let fill = width.saturating_sub(3 + fit.width());
        Line::from(vec![
            Span::styled(" › ", gutter_style),
            Span::styled(fit, text_style),
            Span::styled(" ".repeat(fill), bg),
        ])
    };
    vec![pad.clone(), content, pad]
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
                                tars_app::permission::escape_untrusted_text(label)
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
        let mut spans = vec![
            Span::styled(
                "Find: ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(shown_query.to_owned()),
        ];
        if find.editing {
            spans.push(Span::styled("▏", Style::default().fg(theme.accent)));
        }
        spans.push(Span::styled(
            format!("  {suffix}"),
            Style::default().fg(theme.muted),
        ));
        frame.render_widget(
            Paragraph::new(Line::from(truncate_spans_display_width(
                spans, width, &theme,
            ))),
            regions[4],
        );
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
        if let Some(query) = commands_query {
            let escaped = crate::text::display_single_line(query);
            let full = format!("/{escaped}");
            let max_text_width = usize::from(editor_area.width.saturating_sub(1));
            let shown = tail_slice_display_width(&full, max_text_width);
            let mut spans = vec![
                Span::raw(shown.to_owned()),
                Span::styled(" ", Style::default().add_modifier(Modifier::REVERSED)),
            ];
            if query.is_empty() {
                let used = shown.width() + 1;
                let rem = usize::from(editor_area.width).saturating_sub(used);
                if rem > 0 {
                    spans.push(Span::styled(
                        truncate_display_width(" type a command…", rem),
                        Style::default().fg(theme.muted),
                    ));
                }
            }
            frame.render_widget(Paragraph::new(Line::from(spans)), editor_area);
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
            let mut spans = Vec::with_capacity(2);
            if app.find.is_none() {
                spans.push(Span::styled("▏", Style::default().fg(theme.accent)));
            }
            spans.push(Span::styled(placeholder, Style::default().fg(theme.muted)));
            frame.render_widget(Paragraph::new(Line::from(spans)), editor_area);
        } else if app.find.is_some() {
            let mut unfocused = app.active_editor().clone();
            unfocused.set_cursor_style(Style::default());
            frame.render_widget(&unfocused, editor_area);
        } else {
            frame.render_widget(app.active_editor(), editor_area);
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

fn render_history_search_bar(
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
        .saturating_sub(prefix.width() + 1 + 2 + suffix.width().min(width / 2))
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
            Span::styled("▏", Style::default().fg(theme.accent)),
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

fn welcome(frame: &mut Frame<'_>, app: &App, area: Rect, entry: Option<&Entry>, theme: &Theme) {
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

    let avail_gap = usize::from(area.height).saturating_sub(content.len());
    let top_pad = if area.height >= 24 {
        (avail_gap * 2 / 5).max(1)
    } else if area.height >= 16 {
        avail_gap.checked_div(3).unwrap_or(0).clamp(1, 5)
    } else if area.height > 5 {
        1
    } else {
        0
    };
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
            let escaped_name = tars_app::permission::escape_untrusted_text(name);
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

fn permission_mode_style(mode: tars_app::permission::PermissionMode, theme: &Theme) -> Style {
    match mode {
        tars_app::permission::PermissionMode::FullAccess => Style::default()
            .fg(theme.full_access)
            .add_modifier(Modifier::BOLD),
        tars_app::permission::PermissionMode::WorkspaceAccess => Style::default().fg(theme.accent),
        tars_app::permission::PermissionMode::Ask => Style::default().fg(theme.primary),
        tars_app::permission::PermissionMode::ReadOnly => Style::default().fg(theme.muted),
    }
}

fn trim_trailing_orphaned_table_border(lines: &mut Vec<Line<'_>>) {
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
fn composer_badge(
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

fn render_margin_scrollbar(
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

fn footer(frame: &mut Frame<'_>, app: &App, area: Rect, show_queue: bool, theme: &Theme) {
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
        "/command · @ file/directory"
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

#[cfg(test)]
mod tests {
    use super::{context_label, context_label_color, inset};
    use crate::{app::layout::transcript_width, theme::Theme};
    use ratatui::layout::Rect;
    use tars_app::application::ContextUsage;

    #[test]
    fn content_column_fills_the_terminal_width() {
        assert_eq!(transcript_width(80), 76);
        assert_eq!(transcript_width(120), 116);
        assert_eq!(transcript_width(150), 146);

        let wide = inset(Rect::new(0, 0, 150, 40));
        assert_eq!((wide.x, wide.width), (2, 146));
        let narrow = inset(Rect::new(0, 0, 80, 24));
        assert_eq!((narrow.x, narrow.width), (2, 76));
        let offset = inset(Rect::new(10, 5, 150, 40));
        assert_eq!((offset.x, offset.y, offset.width), (12, 5, 146));
    }

    #[test]
    fn context_label_reports_percent_estimate_and_auto_off() {
        let usage = ContextUsage {
            estimate_tokens: 126_000,
            context_window: Some(200_000),
            auto_compact: true,
            compact_threshold: 70,
        };
        assert_eq!(context_label(Some(usage)).unwrap(), "ctx 63% / 200k");
        let unknown = ContextUsage {
            context_window: None,
            ..usage
        };
        assert_eq!(context_label(Some(unknown)).unwrap(), "ctx ~126k");
        let off = ContextUsage {
            auto_compact: false,
            ..usage
        };
        assert_eq!(
            context_label(Some(off)).unwrap(),
            "ctx 63% / 200k · auto off"
        );
        assert_eq!(context_label(None), None);
    }

    #[test]
    fn context_label_color_uses_warn_and_err_thresholds() {
        let dark = Theme::dark();
        let make = |estimate_tokens, context_window| ContextUsage {
            estimate_tokens,
            context_window,
            auto_compact: true,
            compact_threshold: 70,
        };
        assert_eq!(context_label_color(None, &dark), dark.muted);
        assert_eq!(
            context_label_color(Some(make(50_000, None)), &dark),
            dark.muted
        );
        assert_eq!(
            context_label_color(Some(make(79_000, Some(100_000))), &dark),
            dark.muted
        );
        assert_eq!(
            context_label_color(Some(make(80_000, Some(100_000))), &dark),
            dark.warn
        );
        assert_eq!(
            context_label_color(Some(make(94_000, Some(100_000))), &dark),
            dark.warn
        );
        assert_eq!(
            context_label_color(Some(make(95_000, Some(100_000))), &dark),
            dark.err
        );
        assert_eq!(
            context_label_color(Some(make(120_000, Some(100_000))), &dark),
            dark.err
        );
    }
}
