use super::cards::{
    approval_agent_prefix, approval_hint_rows, clarification_card_desired_rows,
    file_write_diff_lines,
};
use crate::app::{App, Entry, Panel, PromptKind, QueuedPrompt};
use crate::text::{format_queue_preview, truncate_chars};
use crate::theme::Theme;
use ratatui::{layout::Rect, style::Style, text::Line};
use unicode_width::UnicodeWidthStr;

pub(crate) fn transcript_width(width: u16) -> u16 {
    width.saturating_sub(4).max(1)
}

pub(crate) fn header_height(height: u16) -> u16 {
    if height <= 14 { 1 } else { 2 }
}

/// Below this content-column width there is not enough room for a key hint and
/// the session status on one line, so the footer falls back to two rows.
pub(crate) const FOOTER_STACK_BELOW: u16 = 56;

pub(crate) fn footer_base_rows(width: u16) -> u16 {
    if width < FOOTER_STACK_BELOW { 2 } else { 1 }
}

fn footer_base_height_for(width: u16) -> u16 {
    footer_base_rows(width)
}

pub(crate) fn has_inline_confirm(app: &App) -> bool {
    app.panel.is_none()
        && app.folder_trust.is_none()
        && app.confirmation.is_none()
        && app.entries.get(app.selected).is_some_and(|e| {
            e.workspace_rules_trust.is_some()
                || e.workspace_agents_trust.is_some()
                || e.workspace_mcp_trust.is_some()
                || e.workspace_config_trust.is_some()
                || e.has_pending_prompt()
        })
}

pub(crate) fn is_obscured(app: &App) -> bool {
    app.panel
        .as_ref()
        .is_some_and(|p| !matches!(p, Panel::Commands { .. }))
        || app.folder_trust.is_some()
        || app.confirmation.is_some()
        || has_inline_confirm(app)
}

pub(crate) fn activity_bar_height(app: &App) -> u16 {
    u16::from(
        !is_obscured(app)
            && app
                .entries
                .get(app.selected)
                .is_some_and(Entry::is_animating),
    )
}

pub(crate) fn scroll_bar_height(app: &App) -> u16 {
    u16::from(
        !is_obscured(app)
            && app
                .entries
                .get(app.selected)
                .is_some_and(|e| e.scroll.is_some()),
    )
}

fn find_bar_height(app: &App) -> u16 {
    u16::from(!is_obscured(app) && !has_inline_confirm(app) && app.find.is_some())
}

fn history_search_bar_height(app: &App) -> u16 {
    if !is_obscured(app) && !has_inline_confirm(app) && app.history_search.is_some() {
        2
    } else {
        0
    }
}

fn attachment_bar_height(app: &App) -> u16 {
    u16::from(
        !is_obscured(app)
            && !has_inline_confirm(app)
            && app
                .entries
                .get(app.selected)
                .is_some_and(|e| !e.pending_images.is_empty()),
    )
}

fn queue_bar_height(app: &App) -> u16 {
    u16::from(
        app.entries
            .get(app.selected)
            .is_some_and(|e| !e.queued_prompts.is_empty()),
    )
}

fn inline_confirm_card_height(app: &App, height: u16, avail: u16, width: u16) -> u16 {
    if !has_inline_confirm(app) || avail == 0 {
        return 0;
    }
    let Some(entry) = app.entries.get(app.selected) else {
        return 0;
    };
    let body_width = width.saturating_sub(4).max(1);
    let inner_width = usize::from(body_width.saturating_sub(2).max(1));
    let (header_rows, body_rows, reason_rows, hint_rows) = if let Some(prompt) =
        &entry.workspace_rules_trust
    {
        let mut h = 2u16;
        if prompt.has_outside_sandbox {
            h += 1;
        }
        if inner_width >= 48 {
            h += 1;
        }
        let b = prompt.body_lines.len().max(1) as u16;
        (h, b, 0u16, 1u16)
    } else if let Some(prompt) = &entry.workspace_agents_trust {
        let mut h = 2u16;
        if prompt.has_replace_all || inner_width >= 48 {
            h += 1;
        }
        let b = prompt.body_lines.len().max(1) as u16;
        (h, b, 0u16, 1u16)
    } else if let Some(prompt) = &entry.workspace_mcp_trust {
        let mut h = 2u16;
        if prompt.malformed_reason.is_some() || inner_width >= 48 {
            h += 1;
        }
        let b = prompt.body_lines.len().max(1) as u16;
        (h, b, 0u16, 1u16)
    } else if let Some(prompt) = &entry.workspace_config_trust {
        let mut h = 2u16;
        if prompt.error_reason.is_some() || inner_width >= 48 {
            h += 1;
        }
        let b = prompt.body_lines.len().max(1) as u16;
        (h, b, 0u16, 1u16)
    } else if let Some(front_kind) = entry.front_prompt_kind() {
        match front_kind {
            PromptKind::Approval => {
                let Some(req) = entry.approval_queue.front() else {
                    return 0;
                };
                let mut h = 1u16;
                let current_mode = entry
                    .session
                    .as_ref()
                    .and_then(|s| s.permission_mode())
                    .map(|(m, _)| m);
                if current_mode.is_some_and(|m| m != req.mode) {
                    h += 1;
                }
                if entry.pending_prompt_count() > 1 {
                    h += 1;
                }
                let b = match &req.subject {
                    tars_governance::ApprovalSubject::FileWrite { diff, action, .. } => {
                        let escaped = tars_governance::escape_untrusted_text(diff);
                        file_write_diff_lines(&escaped, *action).len().max(1) as u16
                    }
                    tars_governance::ApprovalSubject::Command { .. } => {
                        tars_governance::command_body(&req.subject)
                            .map_or(1, |lines| lines.len().max(1)) as u16
                    }
                    tars_governance::ApprovalSubject::McpCall { arguments, .. } => {
                        tars_governance::escape_untrusted_text(arguments)
                            .lines()
                            .count()
                            .max(1) as u16
                    }
                };
                let r = u16::from(entry.approval_reason.is_some());
                let hint = approval_hint_rows(
                    &req.subject,
                    entry.approval_reason.is_some(),
                    inner_width.max(1) as u16,
                );
                (h, b, r, hint)
            }
            PromptKind::Clarification => {
                let theme = app.theme();
                let Some((h, b, hint)) =
                    clarification_card_desired_rows(entry, inner_width as u16, &theme)
                else {
                    return 0;
                };
                (h, b, 0u16, hint)
            }
        }
    } else {
        return 0;
    };

    // Outer border uses 2 rows (top + bottom); no inner body border.
    let desired = 2u16
        .saturating_add(header_rows)
        .saturating_add(body_rows)
        .saturating_add(reason_rows)
        .saturating_add(hint_rows);

    if height >= 22 && avail >= 12 {
        let max_cap = ((u32::from(avail) * 55 / 100) as u16).max(9).min(avail);
        let min_with_body = 2u16
            .saturating_add(header_rows)
            .saturating_add(body_rows.min(5))
            .saturating_add(reason_rows)
            .saturating_add(hint_rows);
        desired.max(min_with_body).min(max_cap)
    } else {
        desired.min(avail)
    }
}

pub(crate) struct LayoutHeights {
    pub(crate) header: u16,
    pub(crate) scroll_bar: u16,
    pub(crate) activity_bar: u16,
    pub(crate) find_bar: u16,
    pub(crate) history_bar: u16,
    pub(crate) attachment_bar: u16,
    pub(crate) input: u16,
    pub(crate) inline_card: u16,
    pub(crate) queue_bar: u16,
    pub(crate) footer_base: u16,
}

pub(crate) fn layout_heights(app: &App, width: u16, height: u16) -> LayoutHeights {
    let header = header_height(height);
    let footer_base = footer_base_height_for(width);
    if has_inline_confirm(app) {
        let queue_bar = queue_bar_height(app).min(height.saturating_sub(header + footer_base));
        let avail = height.saturating_sub(header + footer_base + queue_bar);
        let inline_card = inline_confirm_card_height(app, height, avail, width);
        return LayoutHeights {
            header,
            scroll_bar: 0,
            activity_bar: 0,
            find_bar: 0,
            history_bar: 0,
            attachment_bar: 0,
            input: 0,
            inline_card,
            queue_bar,
            footer_base,
        };
    }

    // Reserve at least 1 row for conversation and 3 rows for the input box.
    let slack = height.saturating_sub(header + footer_base + 1 + 3);
    let attachment_bar = attachment_bar_height(app).min(slack);
    let rem = slack - attachment_bar;
    let queue_bar = queue_bar_height(app).min(rem);
    let rem = rem - queue_bar;
    let find_bar = find_bar_height(app).min(rem);
    let rem = rem - find_bar;
    let history_bar = history_search_bar_height(app).min(rem);
    let rem = rem - history_bar;
    let activity_bar = activity_bar_height(app).min(rem);
    let rem = rem - activity_bar;
    let scroll_bar = scroll_bar_height(app).min(rem);
    let extra_bars =
        attachment_bar + queue_bar + find_bar + history_bar + activity_bar + scroll_bar;

    // `width` is already the inset content column; the editor area loses the
    // rounded border (2) and the prompt gutter (4) inside it.
    let cells = usize::from(width.saturating_sub(6).max(1));
    let rows = app
        .active_editor()
        .lines()
        .iter()
        .map(|line| line.width().div_ceil(cells).max(1))
        .sum::<usize>()
        .clamp(1, 6) as u16;
    let max_input = height
        .saturating_sub(header + footer_base + 1 + extra_bars)
        .max(3);
    let input = if app.panel.is_some() {
        3
    } else {
        (rows + 2).min(max_input)
    };
    LayoutHeights {
        header,
        scroll_bar,
        activity_bar,
        find_bar,
        history_bar,
        attachment_bar,
        input,
        inline_card: 0,
        queue_bar,
        footer_base,
    }
}

pub(crate) fn format_queued_prompt_preview(prompt: &QueuedPrompt, max_chars: usize) -> String {
    let badge = match prompt.images.len() {
        0 => String::new(),
        1 => "[1 image]".to_owned(),
        n => format!("[{n} images]"),
    };
    if prompt.text.trim().is_empty() {
        return if badge.is_empty() {
            String::new()
        } else {
            truncate_chars(&badge, max_chars)
        };
    }
    if badge.is_empty() {
        return format_queue_preview(&prompt.text, max_chars);
    }
    let badge_prefix = format!("{badge} ");
    let badge_chars = badge_prefix.chars().count();
    if max_chars <= badge_chars {
        return truncate_chars(&badge, max_chars);
    }
    let text_preview = format_queue_preview(&prompt.text, max_chars - badge_chars);
    format!("{badge_prefix}{text_preview}")
}

pub(crate) fn content_notice_lines_and_height(
    app: &App,
    entry: Option<&Entry>,
    avail_width: u16,
    avail_height: u16,
    terminal_height: u16,
    theme: &Theme,
) -> (Vec<Line<'static>>, u16) {
    if avail_height <= 1 || avail_width == 0 {
        return (Vec::new(), 0);
    }
    let notice_strings = collect_content_notices(app, entry, terminal_height);
    let notice_lines = content_notice_visual_lines(&notice_strings, avail_width, theme);
    if notice_lines.is_empty() {
        return (Vec::new(), 0);
    }
    let max_notice = (avail_height / 2)
        .max(1)
        .min(avail_height.saturating_sub(1));
    let notice_height = u16::try_from(notice_lines.len())
        .unwrap_or(u16::MAX)
        .min(max_notice);
    (notice_lines, notice_height)
}

pub(crate) fn conversation_height(height: u16, width: u16, app: &App) -> usize {
    let body_width = inset(Rect::new(0, 0, width, height)).width;
    let h = layout_heights(app, body_width, height);
    let non_conv = h.header
        + h.scroll_bar
        + h.activity_bar
        + h.find_bar
        + h.history_bar
        + h.attachment_bar
        + h.input
        + h.inline_card
        + h.queue_bar
        + h.footer_base;
    if has_inline_confirm(app) {
        usize::from(height.saturating_sub(non_conv))
    } else {
        let region_height = height.saturating_sub(non_conv).max(1);
        let notice_height = if app.panel.is_none() && app.at_popup.is_none() {
            let entry = app.entries.get(app.selected);
            let theme = app.theme();
            content_notice_lines_and_height(app, entry, body_width, region_height, height, &theme).1
        } else {
            0
        };
        usize::from(region_height.saturating_sub(notice_height).max(1))
    }
}

/// The content column: [`transcript_width`] wide, with a 2-cell margin on each
/// side. Every surface that belongs to the conversation uses it, so the
/// transcript, composer, footer and cards share one left edge and fill the
/// terminal horizontally.
pub(crate) fn inset(area: Rect) -> Rect {
    Rect::new(
        area.x.saturating_add(2),
        area.y,
        transcript_width(area.width),
        area.height,
    )
}

fn collect_notice_strings(app: &App, entry: Option<&Entry>) -> Vec<String> {
    let other_waiting = app
        .entries
        .iter()
        .enumerate()
        .find(|(i, e)| *i != app.selected && e.has_pending_prompt())
        .map(|(_, e)| {
            let what = match e.front_prompt_kind() {
                Some(PromptKind::Clarification) => "clarification",
                _ => "confirmation",
            };
            format!(
                "Session {} is waiting for {what}",
                e.id().get(..8).unwrap_or(e.id())
            )
        });

    let self_waiting =
        if (app.panel.is_some() || app.folder_trust.is_some() || app.confirmation.is_some())
            && entry.is_some_and(Entry::has_pending_prompt)
        {
            entry.and_then(|e| match e.front_prompt_kind()? {
                PromptKind::Approval => e.approval_queue.front().map(|req| {
                    let prefix = approval_agent_prefix(&req.origin, e.id());
                    format!(
                        "{prefix}{} is waiting for confirmation · Esc to return",
                        tars_governance::escape_untrusted_text(&req.tool_name)
                    )
                }),
                PromptKind::Clarification => e.clarification_queue.front().map(|req| {
                    let prefix = approval_agent_prefix(&req.origin, e.id());
                    format!("{prefix}ask_user is waiting for clarification · Esc to return")
                }),
            })
        } else {
            None
        };

    let waiting_hint = self_waiting.or(other_waiting);

    let raw_entry_notice = entry.map_or("", |e| e.notice.as_str());
    let hide_for_info_panel = matches!(app.panel, Some(Panel::Info { .. }));
    let inline_turn_error_duplicate = entry.is_some_and(|e| {
        !raw_entry_notice.is_empty() && e.last_turn_error.as_deref() == Some(raw_entry_notice)
    });
    let entry_notice = if hide_for_info_panel
        || raw_entry_notice == "Ready · new session"
        || raw_entry_notice == "Opened; only materials are restored, not old work records"
    {
        ""
    } else if inline_turn_error_duplicate {
        if entry.is_some_and(|e| e.scroll.is_some()) {
            "Last turn failed — press End to view error"
        } else {
            ""
        }
    } else {
        raw_entry_notice
    };
    let mut notice = if app.notice.starts_with("Exit paused") {
        format!("Exit paused · resolve the save failure to quit.\n{entry_notice}")
    } else if !hide_for_info_panel
        && !app.notice.starts_with("Config:")
        && !app.notice.starts_with("F2 ")
        && !app.notice.is_empty()
    {
        format!("{}\n{entry_notice}", app.notice)
    } else {
        entry_notice.to_owned()
    };
    if let Some(hint) = waiting_hint {
        if notice.is_empty() {
            notice = hint;
        } else {
            notice = format!("{hint}\n{notice}");
        }
    }
    // Search availability is a startup fact, so it stays in the status area
    // even after later notices replace the transient message above it.
    if let Some(search) = app.search_unavailable_notice() {
        notice = if notice.is_empty() {
            search
        } else {
            format!("{search}\n{notice}")
        };
    }
    notice
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

const MAX_CONTENT_NOTICE_ROWS: usize = 4;

fn content_notice_visual_lines(
    notices: &[String],
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if notices.is_empty() || width == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for notice in notices {
        let color = if is_error_notice(notice) {
            theme.err
        } else if is_warning_notice(notice) {
            theme.warn
        } else {
            theme.muted
        };
        let style = Style::default().fg(color);
        for wrapped in crate::transcript::detail_rows(std::slice::from_ref(notice), width) {
            if out.len() >= MAX_CONTENT_NOTICE_ROWS {
                return out;
            }
            out.push(Line::styled(wrapped.to_owned(), style));
        }
    }
    out
}

fn collect_content_notices(app: &App, entry: Option<&Entry>, height: u16) -> Vec<String> {
    let notices = collect_notice_strings(app, entry);
    if height <= 14 {
        notices
            .into_iter()
            .filter(|line| is_error_notice(line) || is_warning_notice(line))
            .take(1)
            .collect()
    } else {
        notices.into_iter().take(2).collect()
    }
}

fn is_error_notice(line: &str) -> bool {
    line.contains("failed")
        || line.contains("Failed")
        || line.contains("Model error:")
        || line.contains("rejected")
        || line.contains("Rejected")
        || line.contains("timed out")
        || line.contains("Timed out")
        || line.contains("UNRESOLVED")
        || line.starts_with("Error:")
}

fn is_warning_notice(line: &str) -> bool {
    !is_error_notice(line)
        && (line.starts_with("search unavailable:")
            || line.contains("paused")
            || line.contains("retained")
            || line.contains("waiting for confirmation")
            || line.contains("waiting for clarification")
            || line.contains("Unknown command")
            || line.contains("dark terminal"))
}
