use super::detail::{detail_rows, tools_detail_lines};
use super::episodes::{
    format_worked_divider_line, is_blank_line, push_blank_separator, wrap_activity,
    wrap_legacy_text, wrap_plain_body, wrap_thinking, wrap_tool_card, wrap_user_turn,
};
use super::{
    RowHit, StickyPromptStatus, ThinkingKind, ThinkingState, ToolCardTone, ToolDetailMeta,
    Transcript, TranscriptSegment, UserTurnAnchor,
};
use crate::text::display_single_line;
use causa::kernel::BlockId;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::sync::Arc;

/// Presentation mode for an info panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InfoKind {
    Plain,
    Markdown,
    Tools(Vec<ToolDetailMeta>),
}

/// Render an [`InfoKind`] panel body at `width` so
/// drawing and scroll-bound calculations stay 1:1.
pub(crate) fn info_panel_lines(
    kind: &InfoKind,
    lines: &[String],
    width: u16,
    theme: &crate::theme::Theme,
) -> Vec<Line<'static>> {
    match kind {
        InfoKind::Plain => detail_rows(lines, width)
            .map(|row| Line::from(row.to_owned()))
            .collect(),
        InfoKind::Markdown => crate::markdown::render_markdown(&lines.join("\n"), width, theme),
        InfoKind::Tools(meta) => tools_detail_lines(lines, meta, width, theme),
    }
}

/// Exact row count for an [`InfoKind`] panel at `width`.
pub(crate) fn info_panel_row_count(
    kind: &InfoKind,
    lines: &[String],
    width: u16,
    theme: &crate::theme::Theme,
) -> usize {
    match kind {
        InfoKind::Plain => detail_rows(lines, width).count(),
        InfoKind::Markdown | InfoKind::Tools(_) => {
            info_panel_lines(kind, lines, width, theme).len()
        }
    }
}

/// Render keyboard shortcut sections as clean two-column aligned rows (fixed
/// key column + hanging-indented action description) so wide terminals remain
/// easy to scan without multi-line bullet wrapping.
pub(crate) fn shortcuts_panel_lines(
    lines: &[String],
    width: u16,
    theme: &crate::theme::Theme,
) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthStr;

    let max_width = usize::from(width.max(1));
    let key_entries: Vec<(String, String)> = lines
        .iter()
        .filter_map(|line| {
            let item = line.strip_prefix("- ")?;
            let (keys, desc) = item.split_once(" — ")?;
            Some((keys.replace('`', ""), desc.replace('`', "")))
        })
        .collect();
    let max_key_w = key_entries
        .iter()
        .map(|(k, _)| k.width())
        .max()
        .unwrap_or(18);
    let two_col = max_width >= 52;
    let key_col_w = if two_col {
        max_key_w.min((max_width / 3).max(16)).min(34)
    } else {
        0
    };
    let mut out = Vec::new();
    let key_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let section_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let sep_style = Style::default().fg(theme.muted);
    let body_style = Style::default().fg(theme.primary);

    for raw in lines {
        if raw.is_empty() {
            if !out.is_empty() {
                out.push(Line::default());
            }
            continue;
        }
        if let Some(heading) = raw.strip_prefix("## ") {
            out.push(Line::styled(heading.to_owned(), section_style));
            continue;
        }
        if let Some(item) = raw.strip_prefix("- ")
            && let Some((keys_raw, desc_raw)) = item.split_once(" — ")
        {
            let keys = keys_raw.replace('`', "");
            let desc = desc_raw.replace('`', "");
            if two_col && keys.width() <= key_col_w {
                let pad = " ".repeat(key_col_w.saturating_sub(keys.width()) + 2);
                let cont_indent = " ".repeat(key_col_w + 2);
                let cont_prefix = [Span::raw(cont_indent)];
                let line = Line::from(vec![
                    Span::styled(keys, key_style),
                    Span::styled(pad, sep_style),
                    Span::styled(desc, body_style),
                ]);
                out.extend(crate::markdown::wrap_styled_line(
                    line,
                    max_width,
                    &cont_prefix,
                ));
            } else {
                let line = Line::from(vec![
                    Span::styled(keys, key_style),
                    Span::styled(" — ", sep_style),
                    Span::styled(desc, body_style),
                ]);
                let cont_prefix = [Span::raw("  ".to_owned())];
                out.extend(crate::markdown::wrap_styled_line(
                    line,
                    max_width,
                    &cont_prefix,
                ));
            }
            continue;
        }
        let clean = raw.replace('`', "");
        out.extend(crate::markdown::wrap_styled_line(
            Line::styled(clean, body_style),
            max_width,
            &[],
        ));
    }
    while out.last().is_some_and(is_blank_line) {
        out.pop();
    }
    out
}

/// Exact row count for [`shortcuts_panel_lines`] at `width`.
pub(crate) fn shortcuts_panel_row_count(
    lines: &[String],
    width: u16,
    theme: &crate::theme::Theme,
) -> usize {
    shortcuts_panel_lines(lines, width, theme).len()
}

pub(crate) struct Rows {
    pub transcript: Arc<Transcript>,
    pub width: u16,
    pub theme: crate::theme::Theme,
    pub lines: Vec<Line<'static>>,
    /// One entry per rendered line: the thinking block it belongs to, if any.
    pub(crate) hits: Vec<Option<RowHit>>,
    /// Wrapped body row count for each expanded thinking block.
    pub(crate) thinking_totals: std::collections::HashMap<BlockId, usize>,
    /// Row anchors for committed user prompts inside `lines`.
    pub(crate) user_turns: Vec<UserTurnAnchor>,
    /// Row index where a trailing unspoken working episode starts (or `lines.len()`).
    pub(crate) tail_episode_row_start: usize,
    /// Snapshot of the disclosure/scroll state this wrap was built from.
    pub(crate) thinking: ThinkingState,
}
impl Rows {
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn line(&self, index: usize) -> Option<&Line<'static>> {
        self.lines.get(index)
    }

    /// The thinking block owning a rendered row, if any.
    pub(crate) fn hit(&self, index: usize) -> Option<RowHit> {
        self.hits.get(index).copied().flatten()
    }

    /// Wrapped body row count for one expanded thinking block.
    pub(crate) fn thinking_total(&self, block_id: BlockId) -> Option<usize> {
        self.thinking_totals.get(&block_id).copied()
    }

    pub fn row_text(&self, index: usize) -> Option<String> {
        let line = self.lines.get(index)?;
        let mut out = String::new();
        for span in &line.spans {
            out.push_str(&span.content);
        }
        Some(out)
    }

    // Run on the blocking pool on new materials/width/theme, never for every frame.
    #[cfg(test)]
    pub fn wrap(transcript: Arc<Transcript>, width: u16, theme: &crate::theme::Theme) -> Self {
        Self::wrap_with_thinking(transcript, width, theme, &ThinkingState::default())
    }

    /// Wrap with the conversation's thinking disclosure state: collapsed blocks
    /// occupy one header row, expanded blocks show at most [`MAX_THINKING_ROWS`]
    /// body rows and scroll inside that bounded window.
    pub fn wrap_with_thinking(
        transcript: Arc<Transcript>,
        width: u16,
        theme: &crate::theme::Theme,
        thinking: &ThinkingState,
    ) -> Self {
        let wrapped = if transcript.segments.is_empty() {
            let lines = if transcript.text.is_empty() {
                Vec::new()
            } else {
                wrap_legacy_text(&transcript.text, width, theme)
            };
            let len = lines.len();
            let hits = vec![None; len];
            WrappedSegments {
                lines,
                hits,
                thinking_totals: std::collections::HashMap::new(),
                user_turns: Vec::new(),
                tail_episode_row_start: len,
            }
        } else {
            wrap_segments(
                &transcript.segments,
                transcript.tail_episode_seg_start,
                width,
                theme,
                thinking,
            )
        };
        Self {
            transcript,
            width,
            theme: *theme,
            lines: wrapped.lines,
            hits: wrapped.hits,
            thinking_totals: wrapped.thinking_totals,
            user_turns: wrapped.user_turns,
            tail_episode_row_start: wrapped.tail_episode_row_start,
            thinking: thinking.clone(),
        }
    }
}

struct WrappedSegments {
    lines: Vec<Line<'static>>,
    hits: Vec<Option<RowHit>>,
    thinking_totals: std::collections::HashMap<BlockId, usize>,
    user_turns: Vec<UserTurnAnchor>,
    tail_episode_row_start: usize,
}

fn wrap_segments(
    segments: &[TranscriptSegment],
    tail_episode_seg_start: Option<usize>,
    width: u16,
    theme: &crate::theme::Theme,
    thinking: &ThinkingState,
) -> WrappedSegments {
    let max_width = usize::from(width.max(1));
    let muted_style = Style::default().fg(theme.muted);
    let mut out = Vec::new();
    let mut hits: Vec<Option<RowHit>> = Vec::new();
    let mut thinking_totals = std::collections::HashMap::new();
    let mut user_turns: Vec<UserTurnAnchor> = Vec::new();
    let mut tail_episode_row_start = None;
    let mut current_turn_reply = false;
    let mut current_turn_interrupted = false;

    let finalize_turn_status = |turns: &mut [UserTurnAnchor], reply: bool, interrupted: bool| {
        if let Some(last) = turns.last_mut() {
            last.status = if reply {
                StickyPromptStatus::Done
            } else if interrupted {
                StickyPromptStatus::Interrupted
            } else {
                StickyPromptStatus::None
            };
        }
    };

    for (idx, segment) in segments.iter().enumerate() {
        if tail_episode_seg_start == Some(idx) {
            tail_episode_row_start = Some(out.len());
        }
        if let TranscriptSegment::Thinking(item) = segment {
            if !user_turns.is_empty() {
                current_turn_reply = false;
            }
            let start = out.len();
            let next_is_episode_child = matches!(
                segments.get(idx + 1),
                Some(TranscriptSegment::Activity(a)) if a.indented
            ) || matches!(
                segments.get(idx + 1),
                Some(TranscriptSegment::EditSummary { indented: true, .. })
            ) || matches!(
                segments.get(idx + 1),
                Some(TranscriptSegment::ToolCard(c)) if c.indented
            );
            let (header_rows, body_rows) = wrap_thinking(
                item,
                max_width,
                theme,
                thinking,
                next_is_episode_child,
                &mut out,
                &mut thinking_totals,
            );
            if header_rows > 0 && matches!(item.kind, ThinkingKind::Text) && !item.body.is_empty() {
                hits.resize(start + header_rows + body_rows, None);
                for hit in &mut hits[start..start + header_rows] {
                    *hit = Some(RowHit {
                        block_id: item.block_id,
                        header: true,
                    });
                }
                for hit in &mut hits[start + header_rows..start + header_rows + body_rows] {
                    *hit = Some(RowHit {
                        block_id: item.block_id,
                        header: false,
                    });
                }
            }
            continue;
        }
        let next_is_body = matches!(
            segments.get(idx + 1),
            Some(TranscriptSegment::PlainBody(_) | TranscriptSegment::MarkdownBody(_))
        );
        let next_is_episode_tail = matches!(
            segments.get(idx + 1),
            Some(
                TranscriptSegment::ToolCard(_)
                    | TranscriptSegment::Activity(_)
                    | TranscriptSegment::EditSummary { .. }
                    | TranscriptSegment::EpisodeWorked { .. }
            )
        );
        match segment {
            TranscriptSegment::UserTurn(body) => {
                finalize_turn_status(
                    &mut user_turns,
                    current_turn_reply,
                    current_turn_interrupted,
                );
                current_turn_reply = false;
                current_turn_interrupted = false;
                let block_start = out.len();
                wrap_user_turn(body, max_width, theme, &mut out);
                let body_start = if max_width >= 6 {
                    block_start + 1
                } else {
                    block_start
                };
                let preview = display_single_line(body);
                if out.len() > body_start && !preview.trim().is_empty() {
                    user_turns.push(UserTurnAnchor {
                        block_start,
                        body_start,
                        boundary_end: None,
                        preview,
                        status: StickyPromptStatus::None,
                    });
                }
                push_blank_separator(&mut out);
            }
            TranscriptSegment::AssistantHeader => {}
            TranscriptSegment::Activity(activity) => {
                if !user_turns.is_empty() {
                    current_turn_reply = false;
                }
                wrap_activity(activity, max_width, theme, &mut out);
                if !next_is_episode_tail {
                    push_blank_separator(&mut out);
                }
            }
            TranscriptSegment::EditSummary {
                ok_files,
                rejected,
                indented,
            } => {
                if !user_turns.is_empty() {
                    current_turn_reply = false;
                }
                super::wrap_edit_summary_line(
                    *ok_files, *rejected, *indented, max_width, theme, &mut out,
                );
                if !next_is_episode_tail {
                    push_blank_separator(&mut out);
                }
            }
            TranscriptSegment::RoleHeader(header) => {
                for line in header.split('\n') {
                    out.extend(crate::markdown::wrap_styled_line(
                        Line::from(vec![Span::styled(line.to_owned(), muted_style)]),
                        max_width,
                        &[],
                    ));
                }
                if !next_is_body {
                    push_blank_separator(&mut out);
                }
            }
            TranscriptSegment::MutedNotice(notice) => {
                if notice.starts_with("── Compacted (")
                    && let Some(last) = user_turns.last_mut()
                    && last.boundary_end.is_none()
                {
                    last.boundary_end = Some(out.len());
                }
                if notice.contains("⚠ Interrupted")
                    || (notice.contains("● Session repaired") && notice.contains("removed "))
                {
                    current_turn_interrupted = true;
                    current_turn_reply = false;
                }
                for line in notice.split('\n') {
                    let style = if line.starts_with("⚠ ") {
                        Style::default().fg(theme.warn)
                    } else {
                        muted_style
                    };
                    out.extend(crate::markdown::wrap_styled_line(
                        Line::from(vec![Span::styled(line.to_owned(), style)]),
                        max_width,
                        &[],
                    ));
                }
                push_blank_separator(&mut out);
            }
            TranscriptSegment::PlainBody(body) => {
                wrap_plain_body(body, max_width, &mut out);
                if !next_is_body {
                    push_blank_separator(&mut out);
                }
            }
            TranscriptSegment::MarkdownBody(body) => {
                if let Some(last) = user_turns.last()
                    && last.boundary_end.is_none()
                {
                    current_turn_reply = true;
                }
                out.extend(crate::markdown::render_markdown(body, width, theme));
                if !next_is_body {
                    push_blank_separator(&mut out);
                }
            }
            TranscriptSegment::ToolCard(card) => {
                if !user_turns.is_empty() {
                    current_turn_reply = false;
                    if card.tone == ToolCardTone::Unpaired {
                        current_turn_interrupted = true;
                    }
                }
                wrap_tool_card(card, max_width, theme, &mut out);
                if !next_is_episode_tail || !card.rail_lines.is_empty() {
                    push_blank_separator(&mut out);
                }
            }
            TranscriptSegment::EpisodeWorked { anchor_block_id } => {
                if !user_turns.is_empty() {
                    current_turn_reply = false;
                }
                if let Some(elapsed) = thinking.worked_duration(*anchor_block_id) {
                    out.push(format_worked_divider_line(elapsed, theme));
                }
                push_blank_separator(&mut out);
            }
            TranscriptSegment::Thinking(_) => unreachable!("thinking handled before the match"),
        }
        hits.resize(out.len(), None);
    }
    finalize_turn_status(
        &mut user_turns,
        current_turn_reply,
        current_turn_interrupted,
    );
    let tail_episode_row_start = tail_episode_row_start.unwrap_or(out.len());
    WrappedSegments {
        lines: out,
        hits,
        thinking_totals,
        user_turns,
        tail_episode_row_start,
    }
}
