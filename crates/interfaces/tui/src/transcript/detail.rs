use super::tool_diff::summary;
use super::{FormattedToolJson, ToolDetailMeta};
use crate::text::{display, display_single_line};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Structural builder for `/tools` detail items so line indices in [`ToolDetailMeta`]
/// match the formatted item text 1:1 without string-prefix heuristics.
pub(crate) struct ToolDetailBuilder {
    pub(super) text: String,
    line_count: usize,
    meta: ToolDetailMeta,
}

impl ToolDetailBuilder {
    pub(crate) fn new() -> Self {
        Self {
            text: String::new(),
            line_count: 0,
            meta: ToolDetailMeta::default(),
        }
    }

    fn push_block(&mut self, block: &str) -> Range<usize> {
        let start = self.line_count;
        let lines_in_block = block.split('\n').count();
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(block);
        self.line_count += lines_in_block;
        start..self.line_count
    }

    pub(crate) fn push_header(&mut self, header: &str) {
        let clean = display_single_line(header);
        let range = self.push_block(&clean);
        self.meta.header_line = Some(range.start);
    }

    pub(crate) fn push_note(&mut self, note: &str, is_warning: bool) {
        let clean = display_single_line(note);
        let range = self.push_block(&clean);
        self.meta.note_lines.push((range.start, is_warning));
    }

    pub(crate) fn push_blank(&mut self) {
        self.push_block("");
    }

    pub(crate) fn push_plain(&mut self, body: &str) {
        self.push_block(body);
    }

    pub(crate) fn push_formatted_json(&mut self, formatted: &FormattedToolJson) {
        let range = self.push_block(&formatted.text);
        if let Some(rel_hdr) = formatted.diff_header_line {
            self.meta.diff_header_lines.push(range.start + rel_hdr);
        }
        if let Some(rel_diff) = &formatted.diff_lines {
            self.meta
                .diff_ranges
                .push((range.start + rel_diff.start)..(range.start + rel_diff.end));
        }
    }

    pub(crate) fn finish(self) -> (String, ToolDetailMeta) {
        (self.text, self.meta)
    }
}

/// Return `true` when `value` (at top level or under `output.content`) contains
/// a non-empty string `"diff"` field.
pub(crate) fn has_non_empty_diff(value: &serde_json::Value) -> bool {
    extract_diff_target(value).is_some()
}

pub(super) fn extract_diff_target(value: &serde_json::Value) -> Option<(Option<&str>, &str)> {
    if let Some(obj) = value.as_object()
        && let Some(diff) = obj.get("diff").and_then(|v| v.as_str())
        && !diff.is_empty()
    {
        let path = obj
            .get("path")
            .and_then(|v| v.as_str())
            .filter(|p| !p.trim().is_empty());
        return Some((path, diff));
    }
    if let Some(content) = value
        .get("output")
        .and_then(|o| o.get("content"))
        .and_then(|c| c.as_object())
        && let Some(diff) = content.get("diff").and_then(|v| v.as_str())
        && !diff.is_empty()
    {
        let path = content
            .get("path")
            .and_then(|v| v.as_str())
            .filter(|p| !p.trim().is_empty());
        return Some((path, diff));
    }
    None
}

/// Format a tool result JSON value, expanding any embedded `"diff"` string field
/// into readable multi-line unified diff text while recording exact diff line
/// offsets and keeping metadata readable.
pub(crate) fn format_tool_output_json(value: &serde_json::Value) -> FormattedToolJson {
    let Some((path, diff)) = extract_diff_target(value) else {
        return FormattedToolJson {
            text: display(&serde_json::to_string_pretty(value).unwrap_or_default()),
            diff_header_line: None,
            diff_lines: None,
        };
    };
    let path_owned = path.map(str::to_owned);
    let stripped = diff
        .strip_suffix("\r\n")
        .or_else(|| diff.strip_suffix('\n'))
        .unwrap_or(diff);
    let normalized = if stripped.contains("\r\n") {
        stripped.replace("\r\n", "\n")
    } else {
        stripped.to_owned()
    };
    let mut cloned = value.clone();
    if let Some(obj) = cloned.as_object_mut()
        && obj.get("diff").and_then(|v| v.as_str()).is_some()
    {
        obj.remove("diff");
    } else if let Some(content) = cloned
        .get_mut("output")
        .and_then(|o| o.get_mut("content"))
        .and_then(|c| c.as_object_mut())
    {
        content.remove("diff");
    }
    let meta = display(&serde_json::to_string_pretty(&cloned).unwrap_or_default());
    let meta_line_count = meta.split('\n').count();
    let header = match path_owned {
        Some(path) => format!("Diff ({}):", display_single_line(&path)),
        None => "Diff:".to_owned(),
    };
    let diff_body = display(&normalized);
    let diff_line_count = diff_body.split('\n').count();
    let diff_header_line = meta_line_count;
    let diff_start = diff_header_line + 1;
    FormattedToolJson {
        text: format!("{meta}\n{header}\n{diff_body}"),
        diff_header_line: Some(diff_header_line),
        diff_lines: Some(diff_start..(diff_start + diff_line_count)),
    }
}

pub(super) fn format_tool_result_payload(
    result: &causa::kernel::ToolResultPayload,
) -> FormattedToolJson {
    match serde_json::to_value(result) {
        Ok(value) => format_tool_output_json(&value),
        Err(_) => FormattedToolJson {
            text: display(&serde_json::to_string_pretty(result).unwrap_or_default()),
            diff_header_line: None,
            diff_lines: None,
        },
    }
}

pub(super) fn format_material_repair_notices(raw: &str) -> Vec<String> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return vec!["● Session repaired".to_owned()];
    };
    let removed = val
        .get("removed_declaration_ids")
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);
    let adopted = val
        .get("adopted_original_result_ids")
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);
    let cleaned_thinking = val
        .get("cleaned_orphan_thinking_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let has_caution = val
        .get("side_effect_caution")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());

    let mut parts = Vec::new();
    if adopted > 0 {
        parts.push(format!("adopted {adopted} result(s)"));
    }
    if removed > 0 {
        parts.push(format!("removed {removed} call(s)"));
    }
    if cleaned_thinking > 0 {
        parts.push(format!("cleaned {cleaned_thinking} orphan thinking"));
    }
    let summary = if parts.is_empty() {
        "● Session repaired".to_owned()
    } else {
        format!("● Session repaired · {}", parts.join(", "))
    };
    let mut out = vec![summary];
    if has_caution {
        out.push("⚠ Interrupted write, command, or external calls may have had effects; verify workspace state before continuing".to_owned());
    }
    out
}

pub(super) fn format_task_notifications_compact(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = raw;
    let mut found_envelope = false;
    while let Some(start) = rest.find("<task-notification") {
        let after_tag = &rest[start + "<task-notification".len()..];
        let Some(open_end) = after_tag.find('>') else {
            break;
        };
        let attrs = &after_tag[..open_end];
        let content_start = &after_tag[open_end + 1..];
        let (body, next_rest) = match content_start.find("</task-notification>") {
            Some(close_idx) => (
                &content_start[..close_idx],
                &content_start[close_idx + "</task-notification>".len()..],
            ),
            None => (content_start, ""),
        };
        found_envelope = true;
        out.push(format_compact_task_notification(attrs, body));
        rest = next_rest;
    }
    if !found_envelope {
        let mut entry = String::from("● Task notification");
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            entry.push_str("\n  ");
            entry.push_str(&summary(trimmed));
        }
        out.push(entry);
    }
    out
}

fn format_compact_task_notification(attrs: &str, body: &str) -> String {
    let mut out = String::new();
    let agent = xml_attr(attrs, "agent_name")
        .or_else(|| xml_attr(attrs, "agent"))
        .or_else(|| xml_tag(body, "agent_name"))
        .or_else(|| xml_tag(body, "agent"))
        .or_else(|| xml_attr(attrs, "agent_id"))
        .or_else(|| xml_attr(attrs, "source_id"))
        .or_else(|| xml_attr(attrs, "source"));
    let status = xml_attr(attrs, "status").or_else(|| xml_tag(body, "status"));
    let operation_id = xml_attr(attrs, "operation_id")
        .or_else(|| xml_attr(attrs, "operation-id"))
        .or_else(|| xml_tag(body, "operation-id"))
        .or_else(|| xml_tag(body, "operation_id"));

    let agent_label = agent
        .map(|v| display(&v).replace('\n', " "))
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "task".to_owned());
    let status_part = status
        .map(|v| display(&v).replace('\n', " "))
        .filter(|v| !v.trim().is_empty())
        .map(|v| format!(" ({v})"))
        .unwrap_or_default();
    let op_part = operation_id
        .map(|v| display(&v).replace('\n', " "))
        .filter(|v| !v.trim().is_empty())
        .map(|v| format!(" · op {}", truncate_chars(&v, 32)))
        .unwrap_or_default();

    out.push_str(&format!(
        "● Task notification · {agent_label}{status_part}{op_part}"
    ));

    let snippet = xml_tag(body, "summary")
        .or_else(|| xml_tag(body, "result"))
        .or_else(|| {
            let trimmed = body.trim();
            (!trimmed.is_empty()).then(|| unescape_xml_entities(trimmed))
        });
    if let Some(snippet) = snippet {
        let preview = summary(snippet.trim());
        if !preview.is_empty() {
            out.push_str("\n  ");
            out.push_str(&preview);
        }
    }
    out
}

fn xml_attr(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs;
    while let Some(pos) = rest.find(name) {
        let before_ok = pos == 0 || rest.as_bytes()[pos - 1].is_ascii_whitespace();
        let after = &rest[pos + name.len()..];
        let trimmed = after.trim_start();
        if before_ok && let Some(after_eq) = trimmed.strip_prefix('=') {
            let after_eq = after_eq.trim_start();
            if let Some(quote) = after_eq.chars().next().filter(|&c| c == '"' || c == '\'') {
                let value_start = &after_eq[quote.len_utf8()..];
                if let Some(end) = value_start.find(quote) {
                    return Some(unescape_xml_entities(&value_start[..end]));
                }
            }
        }
        rest = &rest[pos + name.len()..];
    }
    None
}

fn xml_tag(body: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = body.find(&open)?;
    let content = &body[start + open.len()..];
    let end = content.find(&close)?;
    Some(unescape_xml_entities(content[..end].trim()))
}

fn unescape_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(semi) = after.find(';')
            && semi <= 6
        {
            let entity = &after[1..semi];
            let decoded = match entity {
                "quot" => Some('"'),
                "apos" => Some('\''),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[amp + 1..];
    }
    out.push_str(rest);
    out
}

fn truncate_chars(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &value[..end])
}

// Detail panels use word-level wrapping (falling back to grapheme wrapping
// only when a single unbroken token exceeds `width`) for drawing and scrolling.
// Yield borrowed visible rows; don't join or duplicate full result history on draw.
pub(crate) fn detail_rows(lines: &[String], width: u16) -> impl Iterator<Item = &str> {
    let max_width = usize::from(width.max(1));
    lines
        .iter()
        .flat_map(|text| text.split('\n'))
        .flat_map(move |line| {
            let mut remaining = Some(line);
            std::iter::from_fn(move || {
                let line = remaining.take()?;
                if line.width() <= max_width {
                    return Some(line);
                }
                let mut columns = 0usize;
                let mut last_break_offset: Option<(usize, usize)> = None;
                let mut hard_cut: Option<usize> = None;
                for (offset, grapheme) in line.grapheme_indices(true) {
                    let cells = grapheme.width();
                    if columns > 0 && columns + cells > max_width {
                        hard_cut = Some(offset);
                        break;
                    }
                    columns += cells;
                    if grapheme.chars().all(char::is_whitespace) {
                        last_break_offset = Some((offset, offset + grapheme.len()));
                    }
                }
                if let Some((ws_start, ws_end)) = last_break_offset
                    && ws_start > 0
                    && hard_cut.is_some()
                {
                    let rest = &line[ws_end..];
                    remaining = (!rest.is_empty()).then_some(rest);
                    return Some(&line[..ws_start]);
                }
                if let Some(cut) = hard_cut {
                    remaining = Some(&line[cut..]);
                    return Some(&line[..cut]);
                }
                Some(line)
            })
        })
}

/// Render `/tools` detail entries using structural [`ToolDetailMeta`] line ranges
/// (zero string-prefix heuristics) and wrap to `width` display columns so drawing
/// and scroll bounds match 1:1.
pub(crate) fn tools_detail_lines(
    items: &[String],
    meta: &[ToolDetailMeta],
    width: u16,
    theme: &crate::theme::Theme,
) -> Vec<Line<'static>> {
    let max_width = usize::from(width.max(1));
    let mut out = Vec::new();
    for (item_idx, item) in items.iter().enumerate() {
        let item_meta = meta.get(item_idx);
        for (line_idx, raw_line) in item.split('\n').enumerate() {
            let line = display(raw_line);
            let styled_line = if item_meta.is_some_and(|m| m.header_line == Some(line_idx)) {
                Line::from(vec![Span::styled(
                    line,
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )])
            } else if item_meta.is_some_and(|m| m.diff_header_lines.contains(&line_idx)) {
                Line::from(vec![Span::styled(
                    line,
                    Style::default()
                        .fg(theme.diff_hunk)
                        .add_modifier(Modifier::BOLD),
                )])
            } else if let Some((_, is_warning)) = item_meta
                .and_then(|m| m.note_lines.iter().find(|(i, _)| *i == line_idx))
                .copied()
            {
                let color = if is_warning { theme.warn } else { theme.muted };
                Line::from(vec![Span::styled(line, Style::default().fg(color))])
            } else if item_meta.is_some_and(|m| m.diff_ranges.iter().any(|r| r.contains(&line_idx)))
            {
                crate::markdown::highlight_diff_line(&line, theme)
            } else {
                Line::raw(line)
            };
            out.extend(crate::markdown::wrap_styled_line(
                styled_line,
                max_width,
                &[],
            ));
        }
    }
    out
}
