use super::cards::truncate_spans_display_width;
use crate::app::{ActiveEpisodeRendered, App, Entry, TextSelection, UserShellCard};
use crate::text::display_single_line;
use crate::theme::{SPINNER_FRAMES, Theme};
use crate::transcript::RowHit;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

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
    selection: TextSelection,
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
    selection: TextSelection,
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

pub(crate) struct ConversationSlices {
    pub(crate) history: usize,
    pub(crate) committed: usize,
    pub(crate) merge_committed_tail: bool,
    pub(crate) show_live_root: bool,
    pub(crate) user_shell_start: usize,
    pub(crate) error_start: usize,
    pub(crate) active_episode_start: usize,
    pub(crate) preview_start: usize,
    pub(crate) child_start: usize,
    pub(crate) active_episode: ActiveEpisodeRendered,
    pub(crate) child_lines: Vec<Line<'static>>,
}

impl ConversationSlices {
    pub(crate) fn new(app: &App, entry: &Entry, width: usize, theme: &Theme) -> Self {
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
            ActiveEpisodeRendered {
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

    pub(crate) fn line_and_hit(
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
    selection: TextSelection,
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
            .entry(display_single_line(&child.name))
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
            let name = display_single_line(&child.name);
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
            let status = display_single_line(&child.status_label);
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

fn user_shell_card_line(cards: &[UserShellCard], mut offset: usize) -> Option<&Line<'static>> {
    for card in cards {
        let len = card.styled_lines.len();
        if offset < len {
            return card.styled_lines.get(offset);
        }
        offset -= len;
    }
    None
}
