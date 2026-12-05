use super::theme::{SPINNER_FRAMES, THINKING_GLYPH, Theme};
use crate::app::{App, Confirmation, Entry};
use crate::transcript::RowHit;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
};
use std::path::{Path, PathBuf};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) fn transcript_width(width: u16) -> u16 {
    width.saturating_sub(4).max(1)
}

pub(crate) fn header_height(height: u16) -> u16 {
    if height <= 14 { 1 } else { 2 }
}

/// Below this content-column width there is not enough room for a key hint and
/// the session status on one line, so the footer falls back to two rows.
const FOOTER_STACK_BELOW: u16 = 56;

fn footer_base_rows(width: u16) -> u16 {
    if width < FOOTER_STACK_BELOW { 2 } else { 1 }
}

#[cfg(test)]
pub(crate) fn footer_base_height(app: &App) -> u16 {
    let _ = app;
    footer_base_rows(u16::MAX)
}

fn footer_base_height_for(width: u16) -> u16 {
    footer_base_rows(width)
}

fn has_inline_confirm(app: &App) -> bool {
    app.panel.is_none()
        && app.folder_trust.is_none()
        && app.confirmation.is_none()
        && app.entries.get(app.selected).is_some_and(|e| {
            e.workspace_rules_trust.is_some()
                || e.workspace_agents_trust.is_some()
                || e.workspace_mcp_trust.is_some()
                || e.has_pending_prompt()
        })
}

fn is_obscured(app: &App) -> bool {
    app.panel
        .as_ref()
        .is_some_and(|p| !matches!(p, crate::app::Panel::Commands { .. }))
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
        let h = if inner_width >= 48 { 3u16 } else { 2u16 };
        let b = prompt.body_lines.len().max(1) as u16;
        (h, b, 0u16, 1u16)
    } else if let Some(prompt) = &entry.workspace_mcp_trust {
        let mut h = 2u16;
        if prompt.malformed_reason.is_some() || inner_width >= 48 {
            h += 1;
        }
        let b = prompt.body_lines.len().max(1) as u16;
        (h, b, 0u16, 1u16)
    } else if let Some(front_kind) = entry.front_prompt_kind() {
        match front_kind {
            crate::app::PromptKind::Approval => {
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
                    tars_core::permission::ApprovalSubject::FileWrite { diff, action, .. } => {
                        let escaped = tars_core::permission::escape_untrusted_text(diff);
                        super::panels::file_write_diff_lines(&escaped, *action)
                            .len()
                            .max(1) as u16
                    }
                    tars_core::permission::ApprovalSubject::Command { .. } => {
                        tars_core::permission::command_body(&req.subject)
                            .map_or(1, |lines| lines.len().max(1)) as u16
                    }
                    tars_core::permission::ApprovalSubject::McpCall { arguments, .. } => {
                        tars_core::permission::escape_untrusted_text(arguments)
                            .lines()
                            .count()
                            .max(1) as u16
                    }
                };
                let r = u16::from(entry.approval_reason.is_some());
                let hint = super::panels::approval_hint_rows(
                    &req.subject,
                    entry.approval_reason.is_some(),
                    inner_width.max(1) as u16,
                );
                (h, b, r, hint)
            }
            crate::app::PromptKind::Clarification => {
                let theme = app.theme();
                let Some((h, b, hint)) = super::panels::clarification_card_desired_rows(
                    entry,
                    inner_width as u16,
                    &theme,
                ) else {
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

struct LayoutHeights {
    header: u16,
    scroll_bar: u16,
    activity_bar: u16,
    find_bar: u16,
    history_bar: u16,
    attachment_bar: u16,
    input: u16,
    inline_card: u16,
    queue_bar: u16,
    footer_base: u16,
}

fn layout_heights(app: &App, width: u16, height: u16) -> LayoutHeights {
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
    let input = (rows + 2).min(max_input);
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

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

pub(super) fn tail_slice_display_width(text: &str, max_width: usize) -> &str {
    if text.width() <= max_width {
        return text;
    }
    let mut cols = 0usize;
    let mut start = text.len();
    for (offset, grapheme) in text.grapheme_indices(true).rev() {
        let w = grapheme.width();
        if cols + w > max_width {
            break;
        }
        cols += w;
        start = offset;
    }
    &text[start..]
}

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

/// Strip redundant `.` path segments, apply `$HOME` -> `~`, and sanitize control chars.
pub(crate) fn format_path_clean(path: &Path) -> String {
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        if !matches!(comp, std::path::Component::CurDir) {
            normalized.push(comp);
        }
    }
    let clean = if normalized.as_os_str().is_empty() {
        path
    } else {
        normalized.as_path()
    };
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let home_replaced = match home.as_deref() {
        Some(home) => {
            if clean == home {
                "~".to_owned()
            } else if let Ok(rel) = clean.strip_prefix(home) {
                let rel_str = rel.to_string_lossy();
                if rel_str.is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{rel_str}")
                }
            } else {
                clean.display().to_string()
            }
        }
        None => clean.display().to_string(),
    };
    crate::transcript::display_single_line(&home_replaced)
}

/// Format a workspace path with `$HOME` -> `~` substitution and tail-preserving ellipsis.
pub(crate) fn format_workspace_label(path: &Path, max_width: usize) -> String {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    format_workspace_label_with_home(path, home.as_deref(), max_width)
}

/// Format a workspace path using an explicit home directory (for deterministic tests).
pub(crate) fn format_workspace_label_with_home(
    path: &Path,
    home: Option<&Path>,
    max_width: usize,
) -> String {
    if max_width == 0 {
        return String::new();
    }
    let home_replaced = match home {
        Some(home) if !home.as_os_str().is_empty() => {
            if path == home {
                "~".to_owned()
            } else if let Ok(rel) = path.strip_prefix(home) {
                let rel_str = rel.to_string_lossy();
                if rel_str.is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{rel_str}")
                }
            } else {
                path.display().to_string()
            }
        }
        _ => path.display().to_string(),
    };
    let escaped = crate::transcript::display_single_line(&home_replaced);
    if escaped.width() <= max_width {
        return escaped;
    }

    let parts: Vec<&str> = escaped
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    let has_tilde = escaped == "~" || escaped.starts_with("~/") || escaped.starts_with("~\\");

    if has_tilde && parts.len() > 2 {
        let mut tail_parts: Vec<&str> = Vec::new();
        for &part in parts[1..].iter().rev() {
            let tail_width: usize = tail_parts.iter().map(|p| 1 + p.width()).sum();
            let candidate_len = "~/…".width() + tail_width + 1 + part.width();
            if candidate_len <= max_width {
                tail_parts.push(part);
            } else {
                break;
            }
        }
        if !tail_parts.is_empty() {
            tail_parts.reverse();
            return format!("~/…/{}", tail_parts.join("/"));
        }
    }

    if parts.len() >= 2 {
        let mut tail_parts: Vec<&str> = Vec::new();
        for &part in parts.iter().rev() {
            if has_tilde && part == "~" {
                break;
            }
            let tail_width: usize = tail_parts.iter().map(|p| 1 + p.width()).sum();
            let candidate_len = "…".width() + tail_width + 1 + part.width();
            if candidate_len <= max_width {
                tail_parts.push(part);
            } else {
                break;
            }
        }
        if !tail_parts.is_empty() {
            tail_parts.reverse();
            return format!("…/{}", tail_parts.join("/"));
        }
    }

    if max_width == 1 {
        return "…".to_owned();
    }
    let limit = max_width - 1;
    let mut cols = 0usize;
    let mut start = escaped.len();
    for (offset, grapheme) in escaped.grapheme_indices(true).rev() {
        let w = grapheme.width();
        if cols + w > limit {
            break;
        }
        cols += w;
        start = offset;
    }
    format!("…{}", &escaped[start..])
}

pub(crate) fn format_attachment_bar(
    images: &[tars_core::media::PreparedImage],
    max_width: usize,
) -> String {
    let mut joined = String::new();
    for (idx, img) in images.iter().enumerate() {
        if idx > 0 {
            joined.push(' ');
        }
        let name = img.name.as_deref().unwrap_or("image");
        let escaped = tars_core::permission::escape_untrusted_text(name);
        let size = crate::input::image::format_human_size(img.size_bytes);
        joined.push_str(&format!("[{}: {escaped} ({size})]", idx + 1));
    }
    truncate_display_width(&joined, max_width)
}

pub(crate) fn format_queue_preview(text: &str, max_chars: usize) -> String {
    let collapsed: String = text
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect();
    let escaped = tars_core::permission::escape_untrusted_text(collapsed.trim());
    truncate_chars(&escaped, max_chars)
}

pub(crate) fn format_queued_prompt_preview(
    prompt: &crate::app::QueuedPrompt,
    max_chars: usize,
) -> String {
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

fn content_notice_lines_and_height(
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

/// Highlight all case-insensitive occurrences of `needle_lower` in `line` using
/// a per-character folded offset map so multi-byte case expansions (e.g. `'İ'`,
/// `'ẞ'`, `'K'`) never slice mid-character.
pub(crate) fn highlight_line_matches(
    line: Line<'static>,
    needle_lower: &str,
    is_active: bool,
    theme: &Theme,
) -> Line<'static> {
    if needle_lower.is_empty() || line.spans.is_empty() {
        return line;
    }
    let mut folded = String::new();
    let mut char_map: Vec<(usize, usize, usize, usize, usize)> = Vec::new();
    for (span_idx, span) in line.spans.iter().enumerate() {
        for (byte_idx, ch) in span.content.char_indices() {
            let orig_start = byte_idx;
            let orig_end = byte_idx + ch.len_utf8();
            let f_start = folded.len();
            for lc in ch.to_lowercase() {
                folded.push(lc);
            }
            let f_end = folded.len();
            char_map.push((f_start, f_end, span_idx, orig_start, orig_end));
        }
    }
    let mut folded_hits: Vec<(usize, usize)> = Vec::new();
    let mut search_from = 0usize;
    while search_from <= folded.len() {
        let Some(rel) = folded[search_from..].find(needle_lower) else {
            break;
        };
        let hit_start = search_from + rel;
        let hit_end = hit_start + needle_lower.len();
        folded_hits.push((hit_start, hit_end));
        search_from = hit_end.max(search_from + 1);
    }
    if folded_hits.is_empty() {
        return line;
    }

    let mut per_span_flags: Vec<Vec<(usize, usize, bool)>> = vec![Vec::new(); line.spans.len()];
    let mut hit_idx = 0usize;
    for &(f_start, f_end, span_idx, orig_start, orig_end) in &char_map {
        while hit_idx < folded_hits.len() && folded_hits[hit_idx].1 <= f_start {
            hit_idx += 1;
        }
        let matched = hit_idx < folded_hits.len()
            && folded_hits[hit_idx].0 < f_end
            && folded_hits[hit_idx].1 > f_start;
        let span_runs = &mut per_span_flags[span_idx];
        if let Some(last) = span_runs.last_mut()
            && last.2 == matched
            && last.1 == orig_start
        {
            last.1 = orig_end;
        } else {
            span_runs.push((orig_start, orig_end, matched));
        }
    }

    let mut new_spans = Vec::with_capacity(line.spans.len());
    for (span_idx, span) in line.spans.into_iter().enumerate() {
        let runs = &per_span_flags[span_idx];
        if runs.is_empty() || runs.iter().all(|&(_, _, matched)| !matched) {
            new_spans.push(span);
            continue;
        }
        let highlight_style = theme.find_highlight_style(span.style, is_active);
        for &(start, end, matched) in runs {
            let slice = &span.content[start..end];
            let style = if matched { highlight_style } else { span.style };
            new_spans.push(Span::styled(slice.to_owned(), style));
        }
    }
    Line {
        style: line.style,
        alignment: line.alignment,
        spans: new_spans,
    }
}

fn trimmed_line_cell_width(line: &Line<'_>) -> usize {
    let mut plain = String::new();
    for span in &line.spans {
        plain.push_str(&span.content);
    }
    plain.trim_end_matches(' ').width()
}

fn selection_cell_range_for_row(
    row_idx: usize,
    selection: crate::app::TextSelection,
    trimmed_width: usize,
) -> Option<(usize, usize)> {
    if selection.is_empty() || trimmed_width == 0 {
        return None;
    }
    let (start, end) = selection.ordered();
    if row_idx < start.line || row_idx > end.line {
        return None;
    }
    let (from_col, to_col) = if start.line == end.line {
        (start.col, Some(end.col))
    } else if row_idx == start.line {
        (start.col, None)
    } else if row_idx == end.line {
        (0, Some(end.col))
    } else {
        (0, None)
    };
    let last_col = trimmed_width - 1;
    if from_col > last_col {
        return None;
    }
    let effective_to = to_col.unwrap_or(last_col).min(last_col);
    (from_col <= effective_to).then_some((from_col, effective_to))
}

/// Apply reverse-video selection highlight across display-cell coordinates of a rendered `Line`.
pub(crate) fn highlight_line_selection(
    line: Line<'static>,
    row_idx: usize,
    selection: crate::app::TextSelection,
) -> Line<'static> {
    let trimmed_width = trimmed_line_cell_width(&line);
    let Some((from_col, to_col)) = selection_cell_range_for_row(row_idx, selection, trimmed_width)
    else {
        return line;
    };
    let mut cell_x = 0usize;
    let mut prev_selected = false;
    let mut new_spans = Vec::with_capacity(line.spans.len());
    for span in line.spans {
        let mut runs: Vec<(usize, usize, bool)> = Vec::new();
        for (byte_idx, grapheme) in span.content.grapheme_indices(true) {
            let g_start = byte_idx;
            let g_end = byte_idx + grapheme.len();
            let g_w = grapheme.width();
            let selected = if g_w == 0 {
                prev_selected
            } else {
                cell_x <= to_col && cell_x + g_w > from_col
            };
            prev_selected = selected;
            cell_x += g_w;
            if let Some(last) = runs.last_mut()
                && last.2 == selected
                && last.1 == g_start
            {
                last.1 = g_end;
            } else {
                runs.push((g_start, g_end, selected));
            }
        }
        if runs.is_empty() || runs.iter().all(|&(_, _, selected)| !selected) {
            new_spans.push(span);
            continue;
        }
        let sel_style = span.style.add_modifier(Modifier::REVERSED);
        for (start, end, selected) in runs {
            let slice = &span.content[start..end];
            let style = if selected { sel_style } else { span.style };
            new_spans.push(Span::styled(slice.to_owned(), style));
        }
    }
    Line {
        style: line.style,
        alignment: line.alignment,
        spans: new_spans,
    }
}

fn slice_line_cells(line: &Line<'_>, from_col: usize, to_col: usize) -> String {
    let mut out = String::new();
    let mut cell_x = 0usize;
    let mut prev_selected = false;
    for span in &line.spans {
        for grapheme in span.content.grapheme_indices(true).map(|(_, g)| g) {
            let g_w = grapheme.width();
            let selected = if g_w == 0 {
                prev_selected
            } else {
                cell_x <= to_col && cell_x + g_w > from_col
            };
            prev_selected = selected;
            cell_x += g_w;
            if selected {
                out.push_str(grapheme);
            }
        }
    }
    out
}

struct ConversationSlices {
    history: usize,
    committed: usize,
    merge_committed_tail: bool,
    show_live_root: bool,
    user_shell_start: usize,
    error_start: usize,
    active_episode_start: usize,
    preview_start: usize,
    child_start: usize,
    active_episode: crate::app::ActiveEpisodeRendered,
    child_lines: Vec<Line<'static>>,
}

impl ConversationSlices {
    fn new(app: &App, entry: &Entry, width: usize, theme: &Theme) -> Self {
        let history = entry
            .history_rows
            .as_ref()
            .map_or(0, crate::transcript::Rows::len);
        let merge_committed_tail = entry.should_merge_committed_tail();
        let current = entry.rows.as_ref().map_or(0, |rows| {
            if merge_committed_tail {
                rows.tail_episode_row_start
            } else {
                rows.len()
            }
        });
        let committed = history + current;
        let show_live_root = entry.viewed_agent_id.is_none();
        let user_shell_count = if show_live_root {
            entry.user_shell_line_count()
        } else {
            0
        };
        let error_count = if show_live_root {
            entry.error_line_count()
        } else {
            0
        };
        let active_episode = if show_live_root {
            entry.active_episode_rendered(
                app.clock.now(),
                u16::try_from(width).unwrap_or(u16::MAX),
                theme,
            )
        } else {
            crate::app::ActiveEpisodeRendered {
                lines: Vec::new(),
                hits: Vec::new(),
                body_header_offset: None,
            }
        };
        let child_lines = if show_live_root {
            build_child_progress_lines(app, entry, width, theme)
        } else {
            Vec::new()
        };
        let user_shell_start = committed;
        let error_start = user_shell_start + user_shell_count;
        let active_episode_start = error_start + error_count;
        let preview_start = active_episode_start
            + active_episode
                .body_header_offset
                .unwrap_or(active_episode.lines.len());
        let child_start = active_episode_start + active_episode.lines.len();
        Self {
            history,
            committed,
            merge_committed_tail,
            show_live_root,
            user_shell_start,
            error_start,
            active_episode_start,
            preview_start,
            child_start,
            active_episode,
            child_lines,
        }
    }

    fn line_and_hit(
        &self,
        entry: &Entry,
        index: usize,
        _theme: &Theme,
    ) -> Option<(Line<'static>, Option<RowHit>)> {
        if index < self.history {
            let line = entry
                .history_rows
                .as_ref()
                .and_then(|rows| rows.line(index))?
                .clone();
            let hit = entry.history_rows.as_ref().and_then(|rows| rows.hit(index));
            Some((line, hit))
        } else if index < self.committed {
            let rel = index - self.history;
            let rows = entry.rows.as_ref()?;
            if self.merge_committed_tail && rel >= rows.tail_episode_row_start {
                return None;
            }
            let line = rows.line(rel)?.clone();
            let hit = rows.hit(rel);
            Some((line, hit))
        } else if self.show_live_root && index < self.error_start {
            let line =
                user_shell_card_line(&entry.user_shell_cards, index - self.user_shell_start)?
                    .clone();
            Some((line, None))
        } else if self.show_live_root && index < self.active_episode_start {
            let line = entry
                .last_turn_error_lines
                .get(index - self.error_start)?
                .clone();
            Some((line, None))
        } else if self.show_live_root && index < self.child_start {
            let offset = index - self.active_episode_start;
            let line = self.active_episode.lines.get(offset)?.clone();
            let hit = self.active_episode.hits.get(offset).copied().flatten();
            Some((line, hit))
        } else if self.show_live_root {
            let line = self.child_lines.get(index - self.child_start)?.clone();
            Some((line, None))
        } else {
            None
        }
    }
}

/// Extract plain selected text across logical conversation rows in display-cell order.
pub(crate) fn extract_selected_conversation_text(
    app: &App,
    entry: &Entry,
    selection: crate::app::TextSelection,
) -> String {
    if selection.is_empty() {
        return String::new();
    }
    let total = entry.conversation_len();
    if total == 0 {
        return String::new();
    }
    let (start, end) = selection.ordered();
    let max_idx = total - 1;
    if start.line > max_idx {
        return String::new();
    }
    let theme = app.theme();
    let width = usize::from(app.transcript_hit_rect.get().width).max(1);
    let slices = ConversationSlices::new(app, entry, width, &theme);
    let end_line = end.line.min(max_idx);
    let mut out_lines = Vec::with_capacity(end_line - start.line + 1);
    for idx in start.line..=end_line {
        let Some((line, _)) = slices.line_at_trimmed_source(entry, idx, &theme) else {
            out_lines.push(String::new());
            continue;
        };
        let trimmed_width = trimmed_line_cell_width(&line);
        if let Some((from_col, to_col)) =
            selection_cell_range_for_row(idx, selection, trimmed_width)
        {
            out_lines.push(slice_line_cells(&line, from_col, to_col));
        } else {
            out_lines.push(String::new());
        }
    }
    out_lines.join("\n")
}

impl ConversationSlices {
    fn line_at_trimmed_source(
        &self,
        entry: &Entry,
        index: usize,
        theme: &Theme,
    ) -> Option<(Line<'static>, Option<RowHit>)> {
        self.line_and_hit(entry, index, theme)
    }
}

/// The content column: [`transcript_width`] wide, with a 2-cell margin on each
/// side. Every surface that belongs to the conversation uses it, so the
/// transcript, composer, footer and cards share one left edge and fill the
/// terminal horizontally.
pub(super) fn inset(area: Rect) -> Rect {
    Rect::new(
        area.x.saturating_add(2),
        area.y,
        transcript_width(area.width),
        area.height,
    )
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
                crate::transcript::display_single_line(label)
            )
        });
        let session_title = e
            .title()
            .map(|t| crate::transcript::display_single_line(&t));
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
        let primary = format!(
            "{spinner} {}…",
            crate::transcript::display_single_line(label)
        );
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
            &crate::transcript::display_single_line(cmd),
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
            .filter(|call| call.phase == tars_core::session::ToolPhase::Running)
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
            let name = crate::transcript::display_single_line(&first.name);
            let status = crate::transcript::display_single_line(&first.status_label);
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
        let name = crate::transcript::display_single_line(&first.name);
        let status = crate::transcript::display_single_line(&first.status_label);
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

fn build_child_progress_lines(
    app: &App,
    entry: &Entry,
    max_width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if entry.viewed_agent_id.is_some() || entry.child_progress.is_empty() {
        return Vec::new();
    }
    let now = app.clock.now();
    let spinner = SPINNER_FRAMES[(app.spinner_tick as usize) % SPINNER_FRAMES.len()];
    let mut name_totals: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for child in &entry.child_progress {
        *name_totals
            .entry(crate::transcript::display_single_line(&child.name))
            .or_insert(0) += 1;
    }
    let mut name_ordinals: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let shown: Vec<_> = entry.child_progress.iter().take(3).collect();
    let hidden = entry.child_progress.len().saturating_sub(3);
    let last_idx = shown.len().saturating_sub(1);
    shown
        .into_iter()
        .enumerate()
        .map(|(idx, child)| {
            let branch = if idx == last_idx {
                "  └─ "
            } else {
                "  ├─ "
            };
            let elapsed = now
                .saturating_duration_since(child.started_at)
                .as_secs_f64();
            let name = crate::transcript::display_single_line(&child.name);
            let total = name_totals.get(&name).copied().unwrap_or(1);
            let badge = if total > 1 {
                let ord = name_ordinals
                    .entry(name.clone())
                    .and_modify(|n| *n += 1)
                    .or_insert(1);
                format!("[{name} #{ord}] ")
            } else {
                format!("[{name}] ")
            };
            let status = crate::transcript::display_single_line(&child.status_label);
            let mut spans = vec![
                Span::styled(branch, Style::default().fg(theme.muted)),
                Span::styled(
                    badge,
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{spinner} "), Style::default().fg(theme.accent)),
                Span::styled(status, Style::default().fg(theme.primary)),
                Span::styled(
                    format!(" ({elapsed:.1}s)"),
                    Style::default().fg(theme.muted),
                ),
            ];
            if idx == last_idx && hidden > 0 {
                spans.push(Span::styled(
                    format!(" (+{hidden} more)"),
                    Style::default().fg(theme.muted),
                ));
            }
            Line::from(truncate_spans_display_width(spans, max_width, theme))
        })
        .collect()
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
                                tars_core::permission::escape_untrusted_text(label)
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
        let escaped_query = crate::transcript::display_single_line(&find.query);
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
            let escaped = crate::transcript::display_single_line(query);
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

fn user_shell_card_line(
    cards: &[crate::app::UserShellCard],
    mut offset: usize,
) -> Option<&Line<'static>> {
    for card in cards {
        let len = card.styled_lines.len();
        if offset < len {
            return card.styled_lines.get(offset);
        }
        offset -= len;
    }
    None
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
    let escaped_query = crate::transcript::display_single_line(&search.query);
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

pub(super) fn approval_agent_prefix(
    origin: &tars_core::permission::ApprovalOrigin,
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
            tars_core::permission::escape_untrusted_text(name)
        )
    } else {
        String::new()
    }
}

/// Footer estimate from `ManagedSession::context_usage`: a percentage of a
/// known window, or a token estimate when the window is unknown, plus an
/// `auto off` marker while automatic compaction is disabled.
pub(super) fn context_label(usage: Option<tars_core::application::ContextUsage>) -> Option<String> {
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
    usage: Option<tars_core::application::ContextUsage>,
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
        let escaped_model = crate::transcript::display_single_line(&model);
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
            let escaped_name = tars_core::permission::escape_untrusted_text(name);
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

fn collect_notice_strings(app: &App, entry: Option<&Entry>) -> Vec<String> {
    let other_waiting = app
        .entries
        .iter()
        .enumerate()
        .find(|(i, e)| *i != app.selected && e.has_pending_prompt())
        .map(|(_, e)| {
            let what = match e.front_prompt_kind() {
                Some(crate::app::PromptKind::Clarification) => "clarification",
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
                crate::app::PromptKind::Approval => e.approval_queue.front().map(|req| {
                    let prefix = approval_agent_prefix(&req.origin, e.id());
                    format!(
                        "{prefix}{} is waiting for confirmation · Esc to return",
                        tars_core::permission::escape_untrusted_text(&req.tool_name)
                    )
                }),
                crate::app::PromptKind::Clarification => e.clarification_queue.front().map(|req| {
                    let prefix = approval_agent_prefix(&req.origin, e.id());
                    format!("{prefix}ask_user is waiting for clarification · Esc to return")
                }),
            })
        } else {
            None
        };

    let waiting_hint = self_waiting.or(other_waiting);

    let raw_entry_notice = entry.map_or("", |e| e.notice.as_str());
    let hide_for_info_panel = matches!(app.panel, Some(crate::app::Panel::Info { .. }));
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

fn permission_mode_style(mode: tars_core::permission::PermissionMode, theme: &Theme) -> Style {
    match mode {
        tars_core::permission::PermissionMode::FullAccess => Style::default()
            .fg(theme.full_access)
            .add_modifier(Modifier::BOLD),
        tars_core::permission::PermissionMode::WorkspaceAccess => Style::default().fg(theme.accent),
        tars_core::permission::PermissionMode::Ask => Style::default().fg(theme.primary),
        tars_core::permission::PermissionMode::ReadOnly => Style::default().fg(theme.muted),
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
    let model = crate::transcript::display_single_line(raw_model);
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
                    Some(crate::transcript::display_single_line(&effort))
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
                    Some(crate::transcript::display_single_line(effort))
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
    use super::super::theme::Theme;
    use super::{context_label, context_label_color, inset, transcript_width};
    use ratatui::layout::Rect;
    use tars_core::application::ContextUsage;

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
