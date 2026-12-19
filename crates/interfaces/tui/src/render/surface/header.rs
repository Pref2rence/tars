use crate::app::{App, Entry};
use crate::theme::{SPINNER_FRAMES, THINKING_GLYPH, Theme};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::layout::truncate_spans_display_width;

pub(super) fn truncate_display_width(text: &str, max_width: usize) -> String {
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
    images: &[tars_context::media::PreparedImage],
    max_width: usize,
) -> String {
    let mut joined = String::new();
    for (idx, img) in images.iter().enumerate() {
        if idx > 0 {
            joined.push(' ');
        }
        let name = img.name.as_deref().unwrap_or("image");
        let escaped = tars_governance::escape_untrusted_text(name);
        let size = crate::input::image::format_human_size(img.size_bytes);
        joined.push_str(&format!("[{}: {escaped} ({size})]", idx + 1));
    }
    truncate_display_width(&joined, max_width)
}

pub(super) fn is_empty_landing(entry: Option<&Entry>) -> bool {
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

pub(super) fn shell_mode_attach(app: &App) -> bool {
    app.shell_mode
        && app
            .active_editor()
            .lines()
            .first()
            .is_some_and(|line| line.trim_start().starts_with('!'))
}

pub(super) fn shell_mode_color(app: &App, theme: &Theme) -> ratatui::style::Color {
    if shell_mode_attach(app) {
        theme.shell_attach
    } else {
        theme.warn
    }
}

pub(super) fn build_header_lines(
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
        .map(|t0| {
            format!(
                " · {}",
                crate::transcript::format_elapsed(now.saturating_duration_since(t0))
            )
        })
        .unwrap_or_default()
}

pub(super) fn build_activity_line(
    app: &App,
    entry: &Entry,
    max_width: usize,
    theme: &Theme,
) -> Line<'static> {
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
            .filter(|call| call.phase == tars_execution::session::ToolPhase::Running)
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
        && let Some(server_call) = entry.preview.active_server_tool()
    {
        let label = format_server_tool_status_label(server_call);
        let elapsed = elapsed_suffix(entry.turn_started_at, now);
        vec![
            Span::styled(
                format!("{spinner} {label}"),
                Style::default().fg(theme.accent),
            ),
            Span::styled(
                format!("{elapsed}  ·  Esc to interrupt"),
                Style::default().fg(theme.muted),
            ),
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

pub(super) fn sticky_user_prompt_lines(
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

fn format_server_tool_status_label(call: &crate::preview::StreamingServerTool) -> String {
    let base = if call.tool_name.contains("search") {
        "Searching web"
    } else if call.tool_name.trim().is_empty() {
        "Running server tool"
    } else {
        call.tool_name.trim()
    };
    let detail = call.detail.trim();
    if detail.is_empty() {
        base.to_owned()
    } else {
        format!("{base} ({detail})")
    }
}
