use super::detail::extract_diff_target;
use super::tool_cards::{arg_str, friendly_tool_title_and_target, summarize_tool_result};
use super::{MAX_INLINE_DIFF_LINES, ToolCardData, ToolCardTone, ToolRailLine, ToolRailTone};
use crate::text::{display, display_single_line, truncate_chars};
use causa::kernel::BlockId;

pub(super) fn count_diff_changes(diff: &str) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in diff.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    (added, removed)
}

fn normalize_diff_lines(raw: &str) -> Vec<String> {
    let stripped = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw);
    if stripped.is_empty() {
        return Vec::new();
    }
    stripped
        .replace("\r\n", "\n")
        .split('\n')
        .map(str::to_owned)
        .collect()
}

fn synthesize_edit_diff_lines(old_text: &str, new_text: &str) -> Vec<String> {
    let old_lines = normalize_diff_lines(old_text);
    let new_lines = normalize_diff_lines(new_text);
    let min_len = old_lines.len().min(new_lines.len());
    let mut lead = 0usize;
    while lead < min_len && old_lines[lead] == new_lines[lead] {
        lead += 1;
    }
    let mut tail = 0usize;
    while tail < (min_len - lead)
        && old_lines[old_lines.len() - 1 - tail] == new_lines[new_lines.len() - 1 - tail]
    {
        tail += 1;
    }
    let old_end = old_lines.len() - tail;
    let new_end = new_lines.len() - tail;
    if lead == old_end && lead == new_end {
        return Vec::new();
    }
    let mut out = Vec::new();
    let ctx_before_start = lead.saturating_sub(2);
    for line in &old_lines[ctx_before_start..lead] {
        out.push(format!(" {line}"));
    }
    for line in &old_lines[lead..old_end] {
        out.push(format!("-{line}"));
    }
    for line in &new_lines[lead..new_end] {
        out.push(format!("+{line}"));
    }
    let ctx_after_end = (old_end + 2).min(old_lines.len());
    for line in &old_lines[old_end..ctx_after_end] {
        out.push(format!(" {line}"));
    }
    out
}

fn collect_inline_diff_lines(
    call: Option<&causa::kernel::ToolCallPayload>,
    result: &causa::kernel::ToolResultPayload,
) -> Vec<String> {
    if result.status != causa::kernel::ToolResultStatus::Succeeded {
        return Vec::new();
    }
    // Path 1: explicit `"diff"` field in result output payload.
    if let Some((_, diff)) = extract_diff_target(&result.output.content) {
        return normalize_diff_lines(diff);
    }
    let Some(call) = call else {
        return Vec::new();
    };
    // Path 2: synthesize compact line diff from `edit_file` `edits` arguments.
    if call.tool_name == "edit_file"
        && let Some(edits) = call.arguments.get("edits").and_then(|v| v.as_array())
    {
        let mut out = Vec::new();
        for edit in edits {
            let Some(old_text) = edit.get("old_text").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(new_text) = edit.get("new_text").and_then(|v| v.as_str()) else {
                continue;
            };
            out.extend(synthesize_edit_diff_lines(old_text, new_text));
        }
        return out;
    }
    // Path 3: synthesize `+` preview lines from newly created `write_file` content.
    if call.tool_name == "write_file"
        && result.output.content.get("action").and_then(|v| v.as_str()) == Some("created")
        && let Some(content) = call.arguments.get("content").and_then(|v| v.as_str())
    {
        return normalize_diff_lines(content)
            .into_iter()
            .map(|line| format!("+{line}"))
            .collect();
    }
    Vec::new()
}

fn push_diff_and_media_rails(
    rail_lines: &mut Vec<ToolRailLine>,
    diff_lines: Vec<String>,
    media: &[causa::kernel::MediaRef],
) {
    let total_diff = diff_lines.len();
    if total_diff > 0 {
        for line in diff_lines.into_iter().take(MAX_INLINE_DIFF_LINES) {
            rail_lines.push(ToolRailLine::Diff(line));
        }
        if total_diff > MAX_INLINE_DIFF_LINES {
            rail_lines.push(ToolRailLine::Note {
                text: format!(
                    "… +{} more lines (Ctrl+O to expand)",
                    total_diff - MAX_INLINE_DIFF_LINES
                ),
                tone: ToolRailTone::Muted,
            });
        }
    }
    for item in media {
        rail_lines.push(ToolRailLine::Note {
            text: format_media_badge(item),
            tone: ToolRailTone::Muted,
        });
    }
}

pub(super) fn build_tool_card(
    call_block_id: Option<BlockId>,
    call: Option<&causa::kernel::ToolCallPayload>,
    result: Option<&causa::kernel::ToolResultPayload>,
) -> ToolCardData {
    use crate::theme;

    match (call, result) {
        (Some(call), Some(result)) => {
            let result_end_line = result
                .output
                .content
                .get("end_line")
                .and_then(|v| v.as_u64());
            let (title, target) = friendly_tool_title_and_target(
                &call.tool_name,
                Some(&call.arguments),
                None,
                result_end_line,
            );
            let (tone, glyph, summary, error_rail) =
                summarize_tool_result(Some(&call.tool_name), result);
            let mut rail_lines = Vec::new();
            if let Some(err_note) = error_rail {
                rail_lines.push(ToolRailLine::Note {
                    text: err_note,
                    tone: ToolRailTone::Err,
                });
            }
            let diff_lines = collect_inline_diff_lines(Some(call), result);
            push_diff_and_media_rails(&mut rail_lines, diff_lines, &result.media);
            ToolCardData {
                call_block_id,
                tone,
                glyph,
                title,
                target,
                summary,
                rail_lines,
                indented: false,
            }
        }
        (Some(call), None) => {
            let (title, target) =
                friendly_tool_title_and_target(&call.tool_name, Some(&call.arguments), None, None);
            ToolCardData {
                call_block_id,
                tone: ToolCardTone::Unpaired,
                glyph: theme::TOOL_UNPAIRED_GLYPH,
                title,
                target,
                summary: None,
                rail_lines: vec![ToolRailLine::Note {
                    text: "Interrupted before completion".to_owned(),
                    tone: ToolRailTone::Warn,
                }],
                indented: false,
            }
        }
        (None, Some(result)) => {
            let target = arg_str(Some(&result.output.content), "path");
            let (tone, glyph, summary, error_rail) = summarize_tool_result(None, result);
            let mut rail_lines = Vec::new();
            if let Some(err_note) = error_rail {
                rail_lines.push(ToolRailLine::Note {
                    text: err_note,
                    tone: ToolRailTone::Err,
                });
            }
            let diff_lines = collect_inline_diff_lines(None, result);
            push_diff_and_media_rails(&mut rail_lines, diff_lines, &result.media);
            ToolCardData {
                call_block_id,
                tone,
                glyph,
                title: "Result".to_owned(),
                target,
                summary,
                rail_lines,
                indented: false,
            }
        }
        (None, None) => unreachable!("tool card requires at least a call or a result"),
    }
}

pub(super) fn tool_result_summary(content: &serde_json::Value) -> String {
    if let Some(stats) = content.get("stats").and_then(|s| s.as_object())
        && let (Some(subcalls), Some(max_in_flight), Some(duration_ms)) = (
            stats.get("subcalls").and_then(|v| v.as_u64()),
            stats.get("max_in_flight").and_then(|v| v.as_u64()),
            stats.get("duration_ms").and_then(|v| v.as_u64()),
        )
    {
        let body = if let Some(err) = content.get("error").and_then(|v| v.as_str()) {
            format!("error: {err}")
        } else if let Some(out) = content.get("output").and_then(|v| v.as_str()) {
            out.to_owned()
        } else {
            serde_json::to_string_pretty(content).unwrap_or_default()
        };
        return summary(&format!(
            "subcalls={subcalls} · max_in_flight={max_in_flight} · {duration_ms}ms · {body}"
        ));
    }
    let body = serde_json::to_string_pretty(content).unwrap_or_default();
    summary(&body)
}

fn short_media_reference(raw: &str) -> String {
    let clean = display_single_line(raw);
    if clean.starts_with("data:") {
        return "data:<redacted>".to_owned();
    }
    if let Some(hex) = raw.strip_prefix(tars_context::media::MEDIA_REF_PREFIX) {
        let clean_hex = display_single_line(hex);
        return format!("media:sha256:{}", truncate_chars(&clean_hex, 12));
    }
    truncate_chars(&clean, 48)
}

/// Render a sanitized, single-line media badge without raw bytes or terminal escapes.
pub(crate) fn format_media_badge(media: &causa::kernel::MediaRef) -> String {
    let media_type = truncate_chars(&display_single_line(&media.media_type), 48);
    let reference = short_media_reference(&media.reference);
    match media
        .name
        .as_deref()
        .map(|name| truncate_chars(&display_single_line(name), 64))
        .filter(|name| !name.trim().is_empty())
    {
        Some(name) => format!("[media {media_type} {name} ({reference})]"),
        None => format!("[media {media_type} ({reference})]"),
    }
}

pub(super) fn summary(value: &str) -> String {
    let clean = display(value).replace('\n', " ");
    let mut end = clean.len().min(160);
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}{}",
        &clean[..end],
        if end < clean.len() { "…" } else { "" }
    )
}
