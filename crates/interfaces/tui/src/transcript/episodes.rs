use super::{
    ActivityPart, MAX_THINKING_ROWS, ThinkingKind, ThinkingSegment, ThinkingState, ToolActivity,
    ToolCardData, ToolCardTone, ToolRailLine, ToolRailTone, TranscriptSegment,
};
use crate::text::display_single_line;
use causa::kernel::BlockId;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) fn format_elapsed(elapsed: std::time::Duration) -> String {
    let total_secs = elapsed.as_secs();
    if total_secs < 60 {
        format!("{:.1}s", elapsed.as_secs_f64())
    } else if total_secs < 3600 {
        format!("{}m {}s", total_secs / 60, total_secs % 60)
    } else {
        format!("{}h {}m", total_secs / 3600, (total_secs % 3600) / 60)
    }
}

pub(crate) fn format_worked_divider_line(
    elapsed: std::time::Duration,
    theme: &crate::theme::Theme,
) -> Line<'static> {
    Line::styled(
        format!("─ Worked for {} ─", format_elapsed(elapsed)),
        Style::default().fg(theme.muted),
    )
}

pub(crate) fn estimate_thinking_tokens(body: &str) -> u64 {
    (body.len() as u64).div_ceil(3).max(1)
}

pub(crate) fn format_thinking_header_label(
    verb: &str,
    body: &str,
    elapsed: Option<std::time::Duration>,
) -> String {
    let tokens = estimate_thinking_tokens(body);
    let unit = if tokens == 1 { "token" } else { "tokens" };
    match elapsed {
        Some(duration) => format!(
            "{verb} for {:.1}s, ~{tokens} {unit}",
            duration.as_secs_f64()
        ),
        None => format!("{verb} (~{tokens} {unit})"),
    }
}

/// Wrap one persisted thinking block. Returns the header-row count (usually one,
/// but the header may wrap on very narrow terminals) and the visible body rows.
pub(super) fn wrap_thinking(
    item: &ThinkingSegment,
    max_width: usize,
    theme: &crate::theme::Theme,
    thinking: &ThinkingState,
    next_is_episode_child: bool,
    out: &mut Vec<Line<'static>>,
    totals: &mut std::collections::HashMap<BlockId, usize>,
) -> (usize, usize) {
    let glyph = crate::theme::THINKING_GLYPH;
    let open = thinking.is_open(item.block_id);
    let mut body_rows: Vec<Line<'static>> = Vec::new();
    if open && matches!(item.kind, ThinkingKind::Text) && !item.body.is_empty() {
        let muted = Style::default().fg(theme.muted);
        for raw in item.body.split('\n') {
            let line = Line::from(Span::styled(format!("  {raw}"), muted));
            body_rows.extend(crate::markdown::wrap_styled_line(
                line,
                max_width,
                &[Span::raw("  ")],
            ));
        }
    }
    let total = body_rows.len();
    totals.insert(item.block_id, total);
    let max_start = total.saturating_sub(MAX_THINKING_ROWS);
    let start = thinking.scroll(item.block_id).min(max_start);
    let end = (start + MAX_THINKING_ROWS).min(total);

    let mut header = match item.kind {
        ThinkingKind::Text => {
            let summary = format_thinking_header_label(
                "Thought",
                &item.body,
                thinking.duration(item.block_id),
            );
            format!("{glyph} {summary}")
        }
        ThinkingKind::Redacted => format!("{glyph} Thought (redacted)"),
        ThinkingKind::Encrypted => format!("{glyph} Thought (encrypted)"),
    };
    if total > MAX_THINKING_ROWS {
        header.push_str(&format!(" · {}-{}/{}", start + 1, end, total));
    }
    if matches!(item.kind, ThinkingKind::Text) && !item.body.is_empty() {
        header.push_str(if open { "  ▾" } else { "  ▸" });
    }
    let header_start = out.len();
    out.extend(crate::markdown::wrap_styled_line(
        Line::from(Span::styled(header, Style::default().fg(theme.muted))),
        max_width,
        &[],
    ));
    let header_rows = out.len() - header_start;
    out.extend(body_rows[start..end].iter().cloned());
    let visible = end - start;
    if !next_is_episode_child || visible > 0 {
        push_blank_separator(out);
    }
    (header_rows, visible)
}

pub(crate) fn wrap_tool_card(
    card: &ToolCardData,
    max_width: usize,
    theme: &crate::theme::Theme,
    out: &mut Vec<Line<'static>>,
) {
    let (glyph_color, summary_color) = match card.tone {
        ToolCardTone::Ok => (theme.ok, theme.muted),
        ToolCardTone::Err => (theme.err, theme.err),
        ToolCardTone::Warn => (theme.warn, theme.warn),
        ToolCardTone::Unpaired => (theme.warn, theme.muted),
    };
    let mut header_spans = Vec::new();
    if card.indented {
        header_spans.push(Span::raw("  "));
    }
    header_spans.push(Span::styled(
        format!("{} ", card.glyph),
        Style::default().fg(glyph_color),
    ));
    header_spans.push(Span::styled(
        card.title.clone(),
        Style::default().add_modifier(Modifier::BOLD),
    ));
    if let Some(target) = &card.target
        && !target.is_empty()
    {
        header_spans.push(Span::raw(format!("  {target}")));
    }
    if let Some(summary) = &card.summary
        && !summary.is_empty()
    {
        header_spans.push(Span::styled(
            format!(" · {summary}"),
            Style::default().fg(summary_color),
        ));
    }
    let continuation = if card.indented {
        vec![Span::raw("    ")]
    } else {
        Vec::new()
    };
    out.extend(crate::markdown::wrap_styled_line(
        Line::from(header_spans),
        max_width,
        &continuation,
    ));

    let rail_prefix = if card.indented {
        format!("  {}", crate::theme::RAIL_PREFIX)
    } else {
        crate::theme::RAIL_PREFIX.to_owned()
    };
    let rail_span = Span::styled(rail_prefix, Style::default().fg(theme.muted));
    for rail in &card.rail_lines {
        match rail {
            ToolRailLine::Note { text, tone } => {
                let text_color = match tone {
                    ToolRailTone::Muted => theme.muted,
                    ToolRailTone::Warn => theme.warn,
                    ToolRailTone::Err => theme.err,
                };
                let line = Line::from(vec![
                    rail_span.clone(),
                    Span::styled(text.clone(), Style::default().fg(text_color)),
                ]);
                out.extend(crate::markdown::wrap_styled_line(
                    line,
                    max_width,
                    std::slice::from_ref(&rail_span),
                ));
            }
            ToolRailLine::Diff(raw_line) => {
                let escaped = display_single_line(raw_line);
                let mut highlighted = crate::markdown::highlight_diff_line(&escaped, theme);
                for span in &mut highlighted.spans {
                    if span.style == Style::default() {
                        span.style = Style::default().fg(theme.muted);
                    }
                }
                let mut spans = Vec::with_capacity(1 + highlighted.spans.len());
                spans.push(rail_span.clone());
                spans.extend(highlighted.spans);
                out.extend(crate::markdown::wrap_styled_line(
                    Line::from(spans),
                    max_width,
                    std::slice::from_ref(&rail_span),
                ));
            }
        }
    }
}

pub(super) fn is_blank_line(line: &Line<'_>) -> bool {
    line.spans.is_empty() || line.spans.iter().all(|s| s.content.is_empty())
}

pub(super) fn push_blank_separator(lines: &mut Vec<Line<'static>>) {
    if !lines.is_empty() && !lines.last().is_some_and(is_blank_line) {
        lines.push(Line::default());
    }
}

pub(super) struct EpisodeOrganizeMeta {
    pub(super) merged_thinking_bodies: Vec<(BlockId, Vec<String>)>,
    pub(super) closed_episode_tools: Vec<(BlockId, Vec<BlockId>)>,
    pub(super) tail_episode_seg_start: Option<usize>,
    pub(super) tail_episode_raw_tools: Vec<ToolCardData>,
}

/// Group unspoken assistant working sequences (`Thinking` + `ToolCard` runs before
/// spoken output or boundary) into coherent Working Episodes: merged thinking at top,
/// indented tools underneath with contiguous rail-free successes folded across
/// thinking boundaries, and an `EpisodeWorked` closure divider before spoken reply.
pub(super) fn organize_working_episodes(
    segments: &mut Vec<TranscriptSegment>,
) -> EpisodeOrganizeMeta {
    let mut out = Vec::with_capacity(segments.len());
    let mut merged_thinking_bodies = Vec::new();
    let mut closed_episode_tools = Vec::new();
    let mut tail_episode_seg_start = None;
    let mut tail_episode_raw_tools = Vec::new();

    let is_episode_member = |segment: &TranscriptSegment| {
        matches!(
            segment,
            TranscriptSegment::Thinking(_)
                | TranscriptSegment::ToolCard(_)
                | TranscriptSegment::AssistantHeader
        )
    };

    let mut index = 0;
    while index < segments.len() {
        if !is_episode_member(&segments[index]) {
            out.push(segments[index].clone());
            index += 1;
            continue;
        }
        let mut end = index + 1;
        while end < segments.len() && is_episode_member(&segments[end]) {
            end += 1;
        }

        let mut has_assistant_header = false;
        let mut thinkings: Vec<ThinkingSegment> = Vec::new();
        let mut raw_tools: Vec<ToolCardData> = Vec::new();
        for segment in &segments[index..end] {
            match segment {
                TranscriptSegment::AssistantHeader => has_assistant_header = true,
                TranscriptSegment::Thinking(item) => thinkings.push(item.clone()),
                TranscriptSegment::ToolCard(card) => raw_tools.push(card.clone()),
                _ => {}
            }
        }

        if thinkings.is_empty() && raw_tools.is_empty() {
            if has_assistant_header {
                out.push(TranscriptSegment::AssistantHeader);
            }
            index = end;
            continue;
        }

        let is_tail = end == segments.len();
        if raw_tools.is_empty() {
            if is_tail && !thinkings.is_empty() {
                tail_episode_seg_start = Some(out.len());
            }
            for segment in &segments[index..end] {
                out.push(segment.clone());
            }
            index = end;
            continue;
        }

        let closed_by_speech = matches!(
            segments.get(end),
            Some(TranscriptSegment::MarkdownBody(_) | TranscriptSegment::PlainBody(_))
        );
        if is_tail {
            tail_episode_seg_start = Some(out.len());
            tail_episode_raw_tools = raw_tools.clone();
        }
        if has_assistant_header {
            out.push(TranscriptSegment::AssistantHeader);
        }

        let merged_thinking = merge_episode_thinkings(&thinkings, &mut merged_thinking_bodies);
        let has_thinking = merged_thinking.is_some();
        if let Some(thinking) = merged_thinking {
            out.push(TranscriptSegment::Thinking(thinking));
        }

        let tool_ids: Vec<BlockId> = raw_tools
            .iter()
            .filter_map(|card| card.call_block_id)
            .collect();
        push_folded_tools(&raw_tools, has_thinking, &mut out);

        if closed_by_speech && let Some(&anchor_block_id) = tool_ids.first() {
            out.push(TranscriptSegment::EpisodeWorked { anchor_block_id });
            closed_episode_tools.push((anchor_block_id, tool_ids));
        }
        index = end;
    }

    *segments = out;
    EpisodeOrganizeMeta {
        merged_thinking_bodies,
        closed_episode_tools,
        tail_episode_seg_start,
        tail_episode_raw_tools,
    }
}

pub(super) fn merge_episode_thinkings(
    thinkings: &[ThinkingSegment],
    merged_thinking_bodies: &mut Vec<(BlockId, Vec<String>)>,
) -> Option<ThinkingSegment> {
    if thinkings.is_empty() {
        return None;
    }
    let text_items: Vec<&ThinkingSegment> = thinkings
        .iter()
        .filter(|t| t.kind == ThinkingKind::Text && !t.body.trim().is_empty())
        .collect();
    if let Some(first) = text_items.first() {
        let mut combined_body = String::new();
        let mut chunk_bodies = Vec::with_capacity(text_items.len());
        for item in &text_items {
            if !combined_body.is_empty() {
                combined_body.push_str("\n\n");
            }
            combined_body.push_str(&item.body);
            chunk_bodies.push(item.body.clone());
        }
        if chunk_bodies.len() > 1 {
            merged_thinking_bodies.push((first.block_id, chunk_bodies));
        }
        return Some(ThinkingSegment {
            block_id: first.block_id,
            body: combined_body,
            kind: ThinkingKind::Text,
        });
    }
    Some(thinkings[0].clone())
}

/// Fold rail-free `Edit`/`Write` cards (succeeded and rejected) into one
/// deduplicated `EditSummary` and fold all other successful rail-free tool cards
/// into one `Activity` sentence per episode. Failures, warnings, unpaired calls,
/// and cards with inline diffs/media stay as cards so problems and diffs remain visible.
fn push_folded_tools(cards: &[ToolCardData], indented: bool, out: &mut Vec<TranscriptSegment>) {
    enum EditOutcome {
        Ok,
        Rejected,
    }
    let edit_outcomes: Vec<Option<EditOutcome>> = cards
        .iter()
        .map(|card| {
            let is_edit = matches!(card.title.as_str(), "Edit" | "Write");
            if is_edit && card.rail_lines.is_empty() {
                if card.tone == ToolCardTone::Ok {
                    Some(EditOutcome::Ok)
                } else if card.tone == ToolCardTone::Err
                    && card.summary.as_deref() == Some("rejected")
                {
                    Some(EditOutcome::Rejected)
                } else {
                    None
                }
            } else {
                None
            }
        })
        .collect();

    let mut edit_ok_files = std::collections::HashSet::new();
    let mut edit_ok_calls = 0usize;
    let mut edit_rejected = 0usize;
    let mut first_edit_idx: Option<usize> = None;
    for (idx, outcome) in edit_outcomes.iter().enumerate() {
        if let Some(outcome) = outcome {
            first_edit_idx.get_or_insert(idx);
            match outcome {
                EditOutcome::Ok => {
                    edit_ok_calls += 1;
                    let key = cards[idx]
                        .target
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("<edit:{idx}>"));
                    edit_ok_files.insert(key);
                }
                EditOutcome::Rejected => edit_rejected += 1,
            }
        }
    }
    let fold_edits = edit_ok_calls + edit_rejected >= 2;
    let edit_ok_file_count = edit_ok_files.len();

    let non_edit_foldable: Vec<bool> = cards
        .iter()
        .enumerate()
        .map(|(idx, card)| {
            edit_outcomes[idx].is_none()
                && card.tone == ToolCardTone::Ok
                && card.rail_lines.is_empty()
        })
        .collect();
    let foldable_cards: Vec<&ToolCardData> = cards
        .iter()
        .enumerate()
        .filter(|(idx, _)| non_edit_foldable[*idx])
        .map(|(_, card)| card)
        .collect();
    let first_activity_idx = non_edit_foldable.iter().position(|flag| *flag);
    let fold_activity = foldable_cards.len() >= 2;

    for (idx, card) in cards.iter().enumerate() {
        if fold_edits && edit_outcomes[idx].is_some() {
            if Some(idx) == first_edit_idx {
                out.push(TranscriptSegment::EditSummary {
                    ok_files: edit_ok_file_count,
                    rejected: edit_rejected,
                    indented,
                });
            }
            continue;
        }
        if fold_activity && non_edit_foldable[idx] {
            if Some(idx) == first_activity_idx {
                out.push(TranscriptSegment::Activity(ToolActivity {
                    parts: super::fold_activity_parts(
                        foldable_cards.iter().map(|c| c.title.as_str()),
                    ),
                    indented,
                }));
            }
            continue;
        }
        let mut owned = card.clone();
        owned.indented = indented;
        out.push(TranscriptSegment::ToolCard(owned));
    }
}

pub(super) fn wrap_activity(
    activity: &ToolActivity,
    max_width: usize,
    theme: &crate::theme::Theme,
    out: &mut Vec<Line<'static>>,
) {
    wrap_activity_parts(&activity.parts, activity.indented, max_width, theme, out);
}

pub(crate) fn wrap_activity_parts(
    parts: &[ActivityPart],
    indented: bool,
    max_width: usize,
    theme: &crate::theme::Theme,
    out: &mut Vec<Line<'static>>,
) {
    if parts.is_empty() {
        return;
    }
    let mut spans = Vec::new();
    if indented {
        spans.push(Span::raw("  "));
    }
    spans.push(Span::styled("◆ ", Style::default().fg(theme.accent)));
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(", ", Style::default().fg(theme.muted)));
        } else {
            // One shared verb leads the sentence: `Explored 2 files, 1 search`.
            spans.push(Span::styled(part.verb, Style::default().fg(theme.primary)));
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            part.count.to_string(),
            Style::default().fg(theme.primary),
        ));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(part.noun, Style::default().fg(theme.muted)));
    }
    let continuation = if indented {
        [Span::styled("    ", Style::default())]
    } else {
        [Span::styled("  ", Style::default())]
    };
    out.extend(crate::markdown::wrap_styled_line(
        Line::from(spans),
        max_width.max(1),
        &continuation,
    ));
}

pub(crate) fn wrap_edit_summary_line(
    ok_count: usize,
    rejected_count: usize,
    indented: bool,
    max_width: usize,
    theme: &crate::theme::Theme,
    out: &mut Vec<Line<'static>>,
) {
    let total = ok_count + rejected_count;
    if total == 0 {
        return;
    }
    let mut spans = Vec::new();
    if indented {
        spans.push(Span::raw("  "));
    }
    if ok_count > 0 {
        let noun = if ok_count == 1 { "file" } else { "files" };
        spans.push(Span::styled("◆ ", Style::default().fg(theme.accent)));
        spans.push(Span::styled("Edited", Style::default().fg(theme.primary)));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            ok_count.to_string(),
            Style::default().fg(theme.primary),
        ));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(noun, Style::default().fg(theme.muted)));
        if rejected_count > 0 {
            spans.push(Span::styled(", ", Style::default().fg(theme.muted)));
            spans.push(Span::styled(
                format!("{rejected_count} rejected"),
                Style::default().fg(theme.err),
            ));
        }
    } else {
        let noun = if rejected_count == 1 { "file" } else { "files" };
        spans.push(Span::styled(
            format!("{} ", crate::theme::TOOL_ERR_GLYPH),
            Style::default().fg(theme.err),
        ));
        spans.push(Span::styled(
            "Edit",
            Style::default().add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            rejected_count.to_string(),
            Style::default().fg(theme.primary),
        ));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(noun, Style::default().fg(theme.muted)));
        spans.push(Span::styled(" · rejected", Style::default().fg(theme.err)));
    }
    let continuation = if indented {
        [Span::styled("    ", Style::default())]
    } else {
        [Span::styled("  ", Style::default())]
    };
    out.extend(crate::markdown::wrap_styled_line(
        Line::from(spans),
        max_width.max(1),
        &continuation,
    ));
}

/// Render one user turn as a full-width filled block.
///
/// Every row is padded with the `surface` background out to `width`, so the
/// paragraph renderer paints a continuous block without a separate background
/// pass. The first physical line carries an accent `›` gutter; wrapped
/// continuations keep the same two-column gutter.
pub(super) fn wrap_user_turn(
    body: &str,
    width: usize,
    theme: &crate::theme::Theme,
    out: &mut Vec<Line<'static>>,
) {
    let width = width.max(1);
    let bg = Style::default().bg(theme.surface);
    if width < 6 {
        // The TUI guards at 30x12, so this only protects direct Rows::wrap callers.
        for raw in body.split('\n') {
            wrap_grapheme_line(raw, width, bg, out);
        }
        return;
    }

    let text_style = Style::default().fg(theme.surface_fg).bg(theme.surface);
    let gutter_style = Style::default().fg(theme.accent).bg(theme.surface);
    let pad = Line::from(Span::styled(" ".repeat(width), bg));
    let content_width = width - 2; // one column of outer padding on each side
    let continuation_prefix = [Span::styled("  ", bg)];

    out.push(pad.clone());
    for (line_index, raw) in body.split('\n').enumerate() {
        let gutter = if line_index == 0 {
            Span::styled("› ", gutter_style)
        } else {
            Span::styled("  ", bg)
        };
        let mut spans = vec![gutter];
        if !raw.is_empty() {
            spans.push(Span::styled(raw.to_owned(), text_style));
        }
        for line in crate::markdown::wrap_styled_line(
            Line::from(spans),
            content_width,
            &continuation_prefix,
        ) {
            let used = line.width();
            let fill = width.saturating_sub(used + 1);
            let mut spans = Vec::with_capacity(line.spans.len() + 2);
            spans.push(Span::styled(" ", bg));
            spans.extend(line.spans);
            spans.push(Span::styled(" ".repeat(fill), bg));
            out.push(Line::from(spans));
        }
    }
    out.push(pad);
}

pub(super) fn wrap_plain_body(body: &str, max_width: usize, out: &mut Vec<Line<'static>>) {
    for raw_line in body.split('\n') {
        if raw_line.is_empty() {
            out.push(Line::default());
        } else {
            out.extend(crate::markdown::wrap_styled_line(
                Line::raw(raw_line.to_owned()),
                max_width,
                &[],
            ));
        }
    }
}

fn wrap_grapheme_line(line: &str, max_width: usize, style: Style, out: &mut Vec<Line<'static>>) {
    if line.is_empty() {
        out.push(Line::default());
        return;
    }
    let mut start = 0;
    let mut columns = 0;
    for (offset, grapheme) in line.grapheme_indices(true) {
        let cells = grapheme.width();
        if columns > 0 && columns + cells > max_width {
            out.push(Line::styled(line[start..offset].to_owned(), style));
            start = offset;
            columns = 0;
        }
        columns += cells;
    }
    out.push(Line::styled(line[start..].to_owned(), style));
}

pub(super) fn wrap_legacy_text(
    text: &str,
    width: u16,
    theme: &crate::theme::Theme,
) -> Vec<Line<'static>> {
    let max_width = usize::from(width.max(1));
    let mut out = Vec::new();
    let mut start = 0;
    let mut columns = 0;
    for (offset, grapheme) in text.grapheme_indices(true) {
        if grapheme == "\n" {
            let slice = &text[start..offset];
            if slice.is_empty() {
                out.push(Line::default());
            } else {
                out.push(Line::styled(
                    slice.to_owned(),
                    legacy_conversation_style(slice, theme),
                ));
            }
            start = offset + 1;
            columns = 0;
            continue;
        }
        let cells = grapheme.width();
        if columns > 0 && columns + cells > max_width {
            let slice = &text[start..offset];
            out.push(Line::styled(
                slice.to_owned(),
                legacy_conversation_style(slice, theme),
            ));
            start = offset;
            columns = 0;
        }
        columns += cells;
    }
    let tail = &text[start..];
    if tail.is_empty() {
        out.push(Line::default());
    } else {
        out.push(Line::styled(
            tail.to_owned(),
            legacy_conversation_style(tail, theme),
        ));
    }
    out
}

fn legacy_conversation_style(text: &str, theme: &crate::theme::Theme) -> Style {
    if text.starts_with("❯ ") {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else if text.starts_with("── ")
        || text.starts_with("↑ ")
        || text.starts_with("loading earlier conversation")
        || text.starts_with("this history record cannot be read")
        || text.starts_with("start of conversation")
        || text.starts_with("● Context summary")
        || text.starts_with("● Task notification")
    {
        Style::default().fg(theme.muted)
    } else {
        Style::default()
    }
}
