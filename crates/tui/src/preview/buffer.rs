use crate::render::theme::Theme;
use causa::kernel::InvocationId;
use ratatui::{
    style::{Modifier, Style},
    text::Line,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{MAX_PREVIEW_BYTES, MAX_REASONING_BYTES};
const MAX_REFLOW_TAIL: usize = 4096;
const MAX_STREAMING_TOOL_CALLS: usize = 32;
const MAX_TOOL_NAME_BYTES: usize = 128;
const MAX_TOOL_ARGS_BYTES: usize = 1024;
const MAX_REASONING_VISIBLE_ROWS: usize = 6;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StreamingToolCall {
    pub call_index: usize,
    pub name: String,
    pub arguments: String,
}

#[derive(Default)]
pub(crate) struct Preview {
    pub text: String,
    pub reasoning: String,
    pub tool_calls: Vec<StreamingToolCall>,
    pub invocation: Option<InvocationId>,
    pub ready: bool,
    pub truncated: bool,
    pub lost: u64,
    stable_body_lines: Vec<Line<'static>>,
    stable_body_bytes: usize,
    stable_ends_with_block_break: bool,
    tail_body_lines: Vec<Line<'static>>,
    body_lines: Vec<Line<'static>>,
    body_theme: Theme,
    reasoning_ranges: Vec<Range<usize>>,
    reasoning_header: String,
    tool_call_lines: Vec<String>,
    width: u16,
    laid_out_bytes: usize,
    reasoning_laid_out_bytes: usize,
    reasoning_collapsed_laid_out: bool,
    show_thinking: bool,
    tool_calls_dirty: bool,
    layout_ready: bool,
    reasoning_started_at: Option<std::time::Instant>,
    pub(crate) reasoning_elapsed: Option<std::time::Duration>,
    reasoning_duration_recorded: bool,
    #[cfg(test)]
    pub reflow_bytes: usize,
}

impl Preview {
    pub fn is_active(&self) -> bool {
        self.invocation.is_some()
    }

    pub fn start(&mut self, invocation: InvocationId, show_thinking: bool) {
        let lost = self.lost;
        let body_theme = self.body_theme;
        *self = Self {
            invocation: Some(invocation),
            lost,
            show_thinking,
            body_theme,
            ..Self::default()
        };
    }

    pub fn set_show_thinking(&mut self, show: bool) {
        if self.show_thinking != show {
            self.show_thinking = show;
            self.refresh_reasoning_header();
            if self.width > 0 {
                let width = self.width;
                let theme = self.body_theme;
                self.layout_with_theme(width, &theme);
            }
        }
    }

    pub fn mark_ready(&mut self) {
        self.ready = true;
        self.tool_call_lines.clear();
        self.refresh_reasoning_header();
    }

    pub(crate) fn note_reasoning_started(&mut self, now: std::time::Instant) {
        if !self.reasoning.is_empty() && self.reasoning_started_at.is_none() {
            self.reasoning_started_at = Some(now);
        }
    }

    pub(crate) fn finish_reasoning(&mut self, now: std::time::Instant) {
        if self.reasoning_elapsed.is_none()
            && let Some(started_at) = self.reasoning_started_at
        {
            self.reasoning_elapsed = Some(now.saturating_duration_since(started_at));
            self.refresh_reasoning_header();
        }
    }

    pub(crate) fn take_unrecorded_reasoning_duration(
        &mut self,
        now: std::time::Instant,
    ) -> Option<(String, std::time::Duration)> {
        if self.reasoning.is_empty() || self.reasoning_duration_recorded {
            return None;
        }
        self.finish_reasoning(now);
        let elapsed = self.reasoning_elapsed?;
        self.reasoning_duration_recorded = true;
        Some((self.reasoning.clone(), elapsed))
    }

    pub fn append(&mut self, delta: &str, truncated: bool) {
        append_escaped_multiline(
            &mut self.text,
            delta,
            MAX_PREVIEW_BYTES,
            truncated,
            &mut self.truncated,
        );
        self.refresh_reasoning_header();
    }

    pub fn append_reasoning(&mut self, delta: &str, truncated: bool) {
        append_escaped_multiline(
            &mut self.reasoning,
            delta,
            MAX_REASONING_BYTES,
            truncated,
            &mut self.truncated,
        );
        self.refresh_reasoning_header();
    }

    pub fn append_tool_call_delta(
        &mut self,
        call_index: usize,
        name_delta: Option<&str>,
        arguments_delta: Option<&str>,
        truncated: bool,
    ) {
        self.truncated |= truncated;
        let pos = match self
            .tool_calls
            .binary_search_by_key(&call_index, |c| c.call_index)
        {
            Ok(idx) => idx,
            Err(idx) => {
                if self.tool_calls.len() >= MAX_STREAMING_TOOL_CALLS {
                    self.truncated = true;
                    return;
                }
                self.tool_calls.insert(
                    idx,
                    StreamingToolCall {
                        call_index,
                        name: String::new(),
                        arguments: String::new(),
                    },
                );
                idx
            }
        };
        let call = &mut self.tool_calls[pos];
        if let Some(name) = name_delta {
            append_escaped_compact(
                &mut call.name,
                name,
                MAX_TOOL_NAME_BYTES,
                &mut self.truncated,
            );
        }
        if let Some(arguments) = arguments_delta {
            append_escaped_compact(
                &mut call.arguments,
                arguments,
                MAX_TOOL_ARGS_BYTES,
                &mut self.truncated,
            );
        }
        self.tool_calls_dirty = true;
    }

    pub(crate) fn is_reasoning_collapsed(&self) -> bool {
        !self.show_thinking
    }

    pub(crate) fn has_body_surface(&self) -> bool {
        !self.text.is_empty() || self.warning().is_some()
    }

    pub(crate) fn reasoning_live_elapsed(
        &self,
        now: std::time::Instant,
    ) -> Option<std::time::Duration> {
        self.reasoning_elapsed.or_else(|| {
            self.reasoning_started_at
                .map(|started_at| now.saturating_duration_since(started_at))
        })
    }

    fn refresh_reasoning_header(&mut self) {
        if self.reasoning.is_empty() {
            self.reasoning_header.clear();
            return;
        }
        let glyph = crate::render::theme::THINKING_GLYPH;
        self.reasoning_header = if !self.is_reasoning_collapsed() {
            format!("{glyph} Thinking…")
        } else if self.ready {
            let summary = crate::transcript::format_thinking_header_label(
                "Thought",
                &self.reasoning,
                self.reasoning_elapsed,
            );
            format!("{glyph} {summary}")
        } else {
            let summary = crate::transcript::format_thinking_header_label(
                "Thinking",
                &self.reasoning,
                self.reasoning_elapsed,
            );
            format!("{glyph} {summary}")
        };
    }

    #[cfg(test)]
    pub fn layout(&mut self, width: u16) {
        let theme = self.body_theme;
        self.layout_with_theme(width, &theme);
    }

    pub fn layout_with_theme(&mut self, width: u16, theme: &Theme) {
        let width = width.max(1);
        let collapsed = self.is_reasoning_collapsed();
        let theme_changed = self.body_theme != *theme;
        let text_dirty =
            self.width != width || theme_changed || self.laid_out_bytes != self.text.len();
        let reasoning_dirty = !self.reasoning.is_empty()
            && !collapsed
            && (self.width != width
                || self.reasoning_laid_out_bytes != self.reasoning.len()
                || self.reasoning_collapsed_laid_out);
        let tool_dirty =
            self.width != width || self.tool_calls_dirty || self.layout_ready != self.ready;

        if !text_dirty
            && !reasoning_dirty
            && !tool_dirty
            && self.reasoning_collapsed_laid_out == collapsed
        {
            return;
        }

        if text_dirty {
            if self.width != width || theme_changed || self.stable_body_bytes > self.text.len() {
                self.stable_body_lines.clear();
                self.stable_body_bytes = 0;
                self.stable_ends_with_block_break = false;
            }
            self.body_theme = *theme;

            // Freeze finished top-level blocks at safe `\n\n` boundaries so active
            // streaming only re-parses the tail block/paragraph.
            while let Some(split_rel) =
                find_safe_markdown_split(&self.text[self.stable_body_bytes..])
            {
                let split_abs = self.stable_body_bytes + split_rel;
                let chunk = &self.text[self.stable_body_bytes..split_abs];
                let rendered = crate::markdown::render_markdown(chunk, width, theme);
                if !rendered.is_empty() {
                    if !self.stable_body_lines.is_empty() && self.stable_ends_with_block_break {
                        self.stable_body_lines.push(Line::default());
                    }
                    self.stable_body_lines.extend(rendered);
                }
                self.stable_body_bytes = split_abs;
                self.stable_ends_with_block_break = true;
            }

            // Guard against unbounded O(N^2) re-parsing on a giant single block
            // without `\n\n` (e.g. dense byte streams or combining-mark runs).
            if self.text.len().saturating_sub(self.stable_body_bytes) > MAX_REFLOW_TAIL {
                let mut target = self.text.len() - MAX_REFLOW_TAIL;
                while target < self.text.len() && !self.text.is_char_boundary(target) {
                    target += 1;
                }
                if target > self.stable_body_bytes && target < self.text.len() {
                    let search_end = (target + 256).min(self.text.len().saturating_sub(1));
                    if let Some(rel) = self.text[target..search_end]
                        .find('\n')
                        .or_else(|| self.text[target..search_end].find(' '))
                    {
                        target += rel + 1;
                    }
                    let chunk = &self.text[self.stable_body_bytes..target];
                    let rendered = crate::markdown::render_markdown(chunk, width, theme);
                    if !rendered.is_empty() {
                        if !self.stable_body_lines.is_empty() && self.stable_ends_with_block_break {
                            self.stable_body_lines.push(Line::default());
                        }
                        self.stable_body_lines.extend(rendered);
                    }
                    self.stable_body_bytes = target;
                    self.stable_ends_with_block_break = false;
                }
            }

            let tail = &self.text[self.stable_body_bytes..];
            #[cfg(test)]
            {
                self.reflow_bytes += tail.len();
            }
            self.tail_body_lines = crate::markdown::render_markdown(tail, width, theme);

            self.body_lines.clear();
            let has_other_stream =
                !self.reasoning.is_empty() || (!self.ready && !self.tool_calls.is_empty());
            if !self.text.is_empty() || !has_other_stream {
                self.body_lines
                    .extend(self.stable_body_lines.iter().cloned());
                if !self.stable_body_lines.is_empty()
                    && !self.tail_body_lines.is_empty()
                    && self.stable_ends_with_block_break
                {
                    self.body_lines.push(Line::default());
                }
                self.body_lines.extend(self.tail_body_lines.iter().cloned());
                if self.body_lines.is_empty() && !has_other_stream {
                    self.body_lines.push(Line::default());
                }
            }
        }

        self.refresh_reasoning_header();
        if self.reasoning.is_empty() || collapsed {
            self.reasoning_ranges.clear();
        } else if reasoning_dirty {
            let prev_width = if self.reasoning_collapsed_laid_out {
                0
            } else {
                self.width
            };
            wrap_incremental(
                &self.reasoning,
                &mut self.reasoning_ranges,
                prev_width,
                self.reasoning_laid_out_bytes,
                width,
                None,
            );
        }

        if self.ready || self.tool_calls.is_empty() {
            self.tool_call_lines.clear();
        } else if tool_dirty {
            self.tool_call_lines = self
                .tool_calls
                .iter()
                .map(|call| format_tool_draft(call, usize::from(width)))
                .collect();
        }

        self.width = width;
        self.laid_out_bytes = self.text.len();
        self.reasoning_laid_out_bytes = self.reasoning.len();
        self.reasoning_collapsed_laid_out = collapsed;
        self.tool_calls_dirty = false;
        self.layout_ready = self.ready;
    }

    #[cfg(test)]
    pub fn index_bytes(&self) -> usize {
        self.body_lines.capacity() * std::mem::size_of::<Line<'static>>()
    }

    pub fn label(&self) -> &'static str {
        if self.ready {
            "● Temporary output · awaiting result"
        } else {
            "● Generating · temporary"
        }
    }

    pub fn compact_label(&self) -> &'static str {
        match (self.lost > 0, self.truncated) {
            (true, true) => "● Temp lost/cut: ",
            (true, false) => "● Temp lost: ",
            (false, true) => "● Temp cut: ",
            _ if self.ready => "● Temp ready: ",
            _ => "● Generating temp: ",
        }
    }

    pub fn warning(&self) -> Option<&'static str> {
        match (self.lost > 0, self.truncated) {
            (true, true) => Some("Preview incomplete: updates lost and text truncated"),
            (true, false) => Some("Preview incomplete: updates lost"),
            (false, true) => Some("Preview incomplete: text truncated"),
            _ => None,
        }
    }

    pub(crate) fn reasoning_tail_window(&self) -> (usize, usize) {
        if self.reasoning.is_empty() || self.is_reasoning_collapsed() {
            return (0, 0);
        }
        let trailing_blank = self.reasoning_ranges.len() > 1
            && self.reasoning_ranges.last().is_some_and(Range::is_empty);
        let available = self.reasoning_ranges.len() - usize::from(trailing_blank);
        if self.show_thinking {
            return (0, available);
        }
        let count = available.min(MAX_REASONING_VISIBLE_ROWS);
        let start = available.saturating_sub(count);
        (start, count)
    }

    fn visible_body_rows(&self) -> usize {
        let has_other_stream =
            !self.reasoning.is_empty() || (!self.ready && !self.tool_calls.is_empty());
        if self.text.is_empty() && has_other_stream {
            return 0;
        }
        self.body_lines.len()
    }

    #[cfg(test)]
    fn visible_tool_draft_rows(&self) -> usize {
        if self.ready {
            0
        } else {
            self.tool_call_lines.len()
        }
    }

    pub(crate) fn reasoning_expanded_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        if self.reasoning.is_empty() || self.is_reasoning_collapsed() {
            return Vec::new();
        }
        let (tail_start, tail_count) = self.reasoning_tail_window();
        (0..tail_count)
            .map(|i| {
                let text = self
                    .reasoning_ranges
                    .get(tail_start + i)
                    .map_or("", |range| &self.reasoning[range.clone()]);
                Line::styled(format!("  {text}"), Style::default().fg(theme.muted))
            })
            .collect()
    }

    pub(crate) fn tool_draft_lines(&self, indented: bool, theme: &Theme) -> Vec<Line<'static>> {
        if self.ready {
            return Vec::new();
        }
        let prefix = if indented { "  " } else { "" };
        self.tool_call_lines
            .iter()
            .map(|line| {
                Line::styled(
                    format!("{prefix}{line}"),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )
            })
            .collect()
    }

    pub(crate) fn body_section_line_count(&self) -> usize {
        if !self.is_active() {
            return 0;
        }
        if !self.has_body_surface() {
            return 0;
        }
        1 + usize::from(self.warning().is_some()) + self.visible_body_rows()
    }

    pub(crate) fn body_section_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        if !self.is_active() || !self.has_body_surface() {
            return Vec::new();
        }
        let mut lines = Vec::with_capacity(self.body_section_line_count());
        lines.push(Line::styled(self.label(), Style::default().fg(theme.muted)));
        if let Some(warning) = self.warning() {
            lines.push(Line::styled(warning, Style::default().fg(theme.warn)));
        }
        let body_rows = self.visible_body_rows();
        lines.extend(self.body_lines.iter().take(body_rows).cloned());
        lines
    }

    #[cfg(test)]
    pub fn line_count(&self) -> usize {
        if !self.is_active() {
            return 0;
        }
        let reasoning_rows = if self.reasoning.is_empty() {
            0
        } else {
            1 + self.reasoning_tail_window().1
        };
        let header_and_body = if self.has_body_surface() {
            1 + usize::from(self.warning().is_some()) + self.visible_body_rows()
        } else {
            0
        };
        reasoning_rows + header_and_body + self.visible_tool_draft_rows()
    }

    #[cfg(test)]
    pub fn styled_line(&self, index: usize, theme: &Theme) -> Line<'static> {
        if !self.is_active() {
            return Line::default();
        }
        let mut index = index;
        if !self.reasoning.is_empty() {
            if index == 0 {
                return Line::styled(
                    self.reasoning_header.clone(),
                    Style::default().fg(theme.muted),
                );
            }
            index -= 1;
            let (tail_start, tail_count) = self.reasoning_tail_window();
            if index < tail_count {
                let text = self
                    .reasoning_ranges
                    .get(tail_start + index)
                    .map_or("", |range| &self.reasoning[range.clone()]);
                return Line::styled(text.to_owned(), Style::default().fg(theme.muted));
            }
            index -= tail_count;
        }
        if self.has_body_surface() {
            if index == 0 {
                return Line::styled(self.label(), Style::default().fg(theme.muted));
            }
            index -= 1;
            if let Some(warning) = self.warning() {
                if index == 0 {
                    return Line::styled(warning, Style::default().fg(theme.warn));
                }
                index -= 1;
            }
            let body_rows = self.visible_body_rows();
            if index < body_rows {
                return self.body_lines.get(index).cloned().unwrap_or_default();
            }
            index -= body_rows;
        }
        if !self.ready
            && let Some(line) = self.tool_call_lines.get(index)
        {
            return Line::styled(
                line.clone(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            );
        }
        Line::default()
    }

    #[cfg(test)]
    pub fn plain_line_text(&self, index: usize) -> String {
        let line = self.styled_line(index, &self.body_theme);
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }
}

fn find_safe_markdown_split(text: &str) -> Option<usize> {
    let mut fence: Option<(u8, usize)> = None;
    let mut offset = 0usize;
    let mut prev_line_trimmed = "";
    let mut prev_was_blank = false;

    for raw_line in text.split_inclusive('\n') {
        let line_no_nl = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let trimmed = line_no_nl.trim();

        if let Some((fc, flen)) = fence {
            let trimmed_start = line_no_nl.trim_start();
            let count = trimmed_start.bytes().take_while(|&b| b == fc).count();
            if count >= flen && trimmed_start[count..].trim().is_empty() {
                fence = None;
            }
            prev_was_blank = false;
            prev_line_trimmed = trimmed;
            offset += raw_line.len();
            continue;
        }

        if prev_was_blank && !trimmed.is_empty() && raw_line.ends_with('\n') {
            let safe_next = !line_no_nl.starts_with([' ', '\t', '>', '|', '-', '*', '+'])
                && !line_no_nl
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_digit());
            let safe_prev = !prev_line_trimmed.starts_with(['>', '|', '-', '*', '+']);
            if safe_next && safe_prev {
                return Some(offset);
            }
        }

        if let Some((fc, flen)) = parse_fence_open(line_no_nl) {
            fence = Some((fc, flen));
        }

        prev_was_blank = trimmed.is_empty() && raw_line.ends_with('\n');
        if !prev_was_blank {
            prev_line_trimmed = trimmed;
        }
        offset += raw_line.len();
    }
    None
}

fn parse_fence_open(line: &str) -> Option<(u8, usize)> {
    let leading = line.bytes().take_while(|&b| b == b' ').count();
    if leading > 3 {
        return None;
    }
    let rest = &line.as_bytes()[leading..];
    let fc = *rest.first()?;
    if fc != b'`' && fc != b'~' {
        return None;
    }
    let count = rest.iter().take_while(|&&b| b == fc).count();
    if count < 3 {
        return None;
    }
    if fc == b'`' && rest[count..].contains(&b'`') {
        return None;
    }
    Some((fc, count))
}

fn append_escaped_multiline(
    buffer: &mut String,
    delta: &str,
    max_bytes: usize,
    incoming_truncated: bool,
    truncated: &mut bool,
) {
    *truncated |= incoming_truncated;
    let escaped = tars_core::permission::escape_untrusted_text(delta);
    for c in escaped.chars() {
        let content = if c == '\t' {
            "    "
        } else if c.is_control() && c != '\n' {
            continue;
        } else {
            let mut scratch = [0; 4];
            let encoded = c.encode_utf8(&mut scratch);
            if buffer.len() + encoded.len() > max_bytes {
                *truncated = true;
                break;
            }
            buffer.push(c);
            continue;
        };
        if buffer.len() + content.len() > max_bytes {
            *truncated = true;
            break;
        }
        buffer.push_str(content);
    }
}

fn append_escaped_compact(
    buffer: &mut String,
    delta: &str,
    max_bytes: usize,
    truncated: &mut bool,
) {
    let escaped = tars_core::permission::escape_untrusted_text(delta);
    for c in escaped.chars() {
        let mapped = if c.is_control() { ' ' } else { c };
        if mapped == ' ' && buffer.ends_with(' ') {
            continue;
        }
        let mut scratch = [0; 4];
        let encoded = mapped.encode_utf8(&mut scratch);
        if buffer.len() + encoded.len() > max_bytes {
            *truncated = true;
            break;
        }
        buffer.push(mapped);
    }
}

fn format_tool_draft(call: &StreamingToolCall, max_cells: usize) -> String {
    let name = call.name.trim();
    let display_name = if name.is_empty() { "tool" } else { name };
    let args = call.arguments.trim();
    let raw = if args.is_empty() {
        format!("⠋ Preparing {display_name}")
    } else {
        format!("⠋ Preparing {display_name}: {args}")
    };
    truncate_cells(&raw, max_cells)
}

fn truncate_cells(text: &str, max_cells: usize) -> String {
    if text.width() <= max_cells {
        return text.to_owned();
    }
    if max_cells == 0 {
        return String::new();
    }
    let budget = max_cells.saturating_sub(1);
    let mut end = 0;
    let mut cells = 0;
    for (offset, grapheme) in text.grapheme_indices(true) {
        let w = grapheme.width();
        if cells + w > budget {
            break;
        }
        cells += w;
        end = offset + grapheme.len();
    }
    let mut out = text[..end].to_owned();
    out.push('…');
    out
}

fn wrap_incremental(
    text: &str,
    ranges: &mut Vec<Range<usize>>,
    laid_out_width: u16,
    laid_out_bytes: usize,
    width: u16,
    reflow_counter: Option<&mut usize>,
) {
    let mut start = 0;
    if laid_out_width == width && !ranges.is_empty() {
        // Reflow two last rows, including the grapheme that may have been
        // continued by a combining mark / emoji sequence in the next delta.
        let keep = ranges.len().saturating_sub(2);
        start = ranges[keep].start;
        ranges.truncate(keep);
        // A zero-width combining sequence can otherwise make one row's
        // reflow cost grow with the entire prefix. Limit retained lookback
        // at a UTF-8 boundary; pathological clusters may span visual rows.
        let mut bounded = laid_out_bytes.saturating_sub(MAX_REFLOW_TAIL);
        while !text.is_char_boundary(bounded) {
            bounded += 1;
        }
        if bounded > start {
            ranges.push(start..bounded);
            start = bounded;
        }
    } else {
        ranges.clear();
    }
    if let Some(counter) = reflow_counter {
        *counter += text.len() - start;
    }
    let mut row_start = start;
    let mut columns = 0;
    for (offset, grapheme) in text[start..].grapheme_indices(true) {
        let offset = offset + start;
        if grapheme == "\n" {
            ranges.push(row_start..offset);
            row_start = offset + 1;
            columns = 0;
            continue;
        }
        let cells = grapheme.width();
        if columns > 0 && columns + cells > usize::from(width) {
            ranges.push(row_start..offset);
            row_start = offset;
            columns = 0;
        }
        columns += cells;
    }
    ranges.push(row_start..text.len());
}

#[cfg(test)]
mod escape_tests {
    use super::Preview;

    #[test]
    fn preview_escapes_controls_bidi_and_separators_but_keeps_unicode() {
        let mut preview = Preview::default();
        preview.append("中文 😀\nline\u{202e}\u{2066}\u{2028}\tend", false);
        assert!(preview.text.contains("中文 😀"));
        assert!(preview.text.contains('\n'));
        assert!(preview.text.contains("\\u{202e}"));
        assert!(preview.text.contains("\\u{2066}"));
        assert!(preview.text.contains("\\u{2028}"));
        assert!(!preview.text.contains('\u{202e}'));
        assert!(!preview.text.contains('\u{2066}'));
        assert!(!preview.text.contains('\u{2028}'));
        assert!(preview.text.contains("    end"));
    }
}
