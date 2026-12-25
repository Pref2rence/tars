use super::detail::{ToolDetailBuilder, extract_diff_target, format_tool_result_payload};
use super::tool_diff::{count_diff_changes, tool_result_summary};
use super::{SpilledToolDetail, ToolCardData, ToolCardTone, ToolDetailMeta, TranscriptSegment};
use crate::text::{display, display_single_line, truncate_chars};

pub(super) fn record_tool_call_detail(
    block_id: causa::kernel::BlockId,
    call: &causa::kernel::ToolCallPayload,
    tool_details: &mut Vec<String>,
    tool_detail_meta: &mut Vec<ToolDetailMeta>,
    tool_artifacts: &mut Vec<Option<SpilledToolDetail>>,
) {
    let tool_name = display_single_line(&call.tool_name);
    let mut builder = ToolDetailBuilder::new();
    builder.push_header(&format!("Declaration {} · {tool_name}", block_id.0));
    builder.push_plain(&display(
        &serde_json::to_string_pretty(&call.arguments).unwrap_or_default(),
    ));
    let (detail_text, detail_meta) = builder.finish();
    tool_details.push(detail_text);
    tool_detail_meta.push(detail_meta);
    tool_artifacts.push(None);
}

pub(super) fn record_tool_result_detail(
    result: &causa::kernel::ToolResultPayload,
    tool_details: &mut Vec<String>,
    tool_detail_meta: &mut Vec<ToolDetailMeta>,
    tool_artifacts: &mut Vec<Option<SpilledToolDetail>>,
) {
    let preview = format_tool_result_payload(result);
    if let Some(artifact) = &result.output.artifact {
        let artifact_id = display_single_line(&artifact.id);
        let mut builder = ToolDetailBuilder::new();
        builder.push_header(&format!(
            "Result for {} · {:?} · {artifact_id}",
            result.call_block_id.0, result.status
        ));
        builder.push_formatted_json(&preview);
        let (detail_text, detail_meta) = builder.finish();
        tool_details.push(detail_text);
        tool_detail_meta.push(detail_meta);
        tool_artifacts.push(Some(SpilledToolDetail {
            call_block_id: result.call_block_id,
            status: result.status.clone(),
            artifact_id: artifact.id.clone(),
            size_bytes: artifact.size_bytes,
            preview,
        }));
    } else {
        let mut builder = ToolDetailBuilder::new();
        builder.push_header(&format!(
            "Result for {} · {:?}",
            result.call_block_id.0, result.status
        ));
        builder.push_formatted_json(&preview);
        let (detail_text, detail_meta) = builder.finish();
        tool_details.push(detail_text);
        tool_detail_meta.push(detail_meta);
        tool_artifacts.push(None);
    }
}

pub(super) fn push_tool_card(
    text: &mut String,
    segments: &mut Vec<TranscriptSegment>,
    card: ToolCardData,
) {
    for line in card.plain_lines() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&line);
    }
    text.push_str("\n\n");
    segments.push(TranscriptSegment::ToolCard(card));
}

pub(super) fn arg_str(args: Option<&serde_json::Value>, key: &str) -> Option<String> {
    args.and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(display_single_line)
        .filter(|s| !s.trim().is_empty())
}

pub(super) fn arg_u64(args: Option<&serde_json::Value>, key: &str) -> Option<u64> {
    args.and_then(|v| v.get(key)).and_then(|v| v.as_u64())
}

fn generic_arg_target(
    args: Option<&serde_json::Value>,
    raw_args_fallback: Option<&str>,
) -> Option<String> {
    const PRIORITY_KEYS: &[&str] = &[
        "path", "query", "command", "name", "id", "agent", "url", "pattern", "text", "prompt",
    ];
    if let Some(obj) = args.and_then(|v| v.as_object()) {
        for key in PRIORITY_KEYS {
            if let Some(val) = obj.get(*key)
                && let Some(formatted) = format_scalar_arg(key, val, false)
            {
                return Some(formatted);
            }
        }
        for (key, val) in obj {
            if let Some(formatted) = format_scalar_arg(key, val, true) {
                return Some(formatted);
            }
        }
    }
    raw_args_fallback
        .map(str::trim)
        .filter(|raw| !raw.is_empty() && *raw != "{}")
        .map(|raw| truncate_chars(&display_single_line(raw), 64))
}

fn format_scalar_arg(
    key: &str,
    val: &serde_json::Value,
    include_key_for_string: bool,
) -> Option<String> {
    match val {
        serde_json::Value::String(s) if !s.trim().is_empty() => {
            let clean = display_single_line(s.trim());
            if include_key_for_string {
                Some(truncate_chars(&format!("{key}={clean}"), 64))
            } else {
                Some(truncate_chars(&clean, 64))
            }
        }
        serde_json::Value::Number(n) => Some(format!("{key}={n}")),
        serde_json::Value::Bool(b) => Some(format!("{key}={b}")),
        _ => None,
    }
}

fn format_agent_target(actor: Option<String>, prompt: Option<String>) -> Option<String> {
    match (actor, prompt) {
        (Some(actor), Some(prompt)) => Some(truncate_chars(&format!("{actor} · {prompt}"), 76)),
        (Some(actor), None) => Some(truncate_chars(&actor, 64)),
        (None, Some(prompt)) => Some(truncate_chars(&prompt, 76)),
        (None, None) => None,
    }
}

/// Map a tool name and arguments into a user-friendly title and concise target.
pub(crate) fn friendly_tool_title_and_target(
    tool_name: &str,
    args: Option<&serde_json::Value>,
    raw_args_fallback: Option<&str>,
    result_end_line: Option<u64>,
) -> (String, Option<String>) {
    let title = match tool_name {
        "read_file" => "Read",
        "edit_file" => "Edit",
        "write_file" => "Write",
        "list_directory" => "List",
        "find_files" => "Find",
        "search_text" => "Search",
        "run_command" => "Bash",
        "run_code" => "Code",
        "web_search" => "Web search",
        "tool_search" => "Tool search",
        "spawn_agent" => "Agent",
        "message_agent" => "Agent msg",
        "read_agent" => "Read agent",
        "cancel_agent" => "Cancel agent",
        other => {
            return (
                display_single_line(other),
                generic_arg_target(args, raw_args_fallback),
            );
        }
    };
    let target = match tool_name {
        "read_file" => arg_str(args, "path").map(|path| {
            let start = arg_u64(args, "start_line");
            let max_lines = arg_u64(args, "max_lines");
            match (start, max_lines, result_end_line) {
                (Some(s), _, Some(e)) => format!("{path}:{s}-{e}"),
                (Some(s), Some(m), None) => format!("{path}:{s}-{}", s + m.saturating_sub(1)),
                (Some(s), None, None) => format!("{path}:{s}-"),
                (None, Some(m), Some(e)) => format!("{path}:1-{}", e.min(m)),
                (None, Some(m), None) => format!("{path}:1-{m}"),
                (None, None, _) => path,
            }
        }),
        "edit_file" | "write_file" | "list_directory" => arg_str(args, "path"),
        "find_files" => {
            let pattern = arg_str(args, "pattern");
            let raw_path = arg_str(args, "path");
            let scoped_path = raw_path.as_deref().filter(|p| *p != ".");
            match (pattern, scoped_path) {
                (Some(pat), Some(p)) => Some(truncate_chars(&format!("{pat} in {p}"), 72)),
                (Some(pat), None) => Some(truncate_chars(&pat, 72)),
                (None, Some(_)) => raw_path,
                (None, None) => raw_path,
            }
        }
        "search_text" => {
            let query = arg_str(args, "query");
            let path = arg_str(args, "path").filter(|p| p != ".");
            match (query, path) {
                (Some(q), Some(p)) => Some(truncate_chars(&format!("{q} in {p}"), 72)),
                (Some(q), None) => Some(truncate_chars(&q, 72)),
                (None, Some(p)) => Some(p),
                (None, None) => None,
            }
        }
        "run_command" => arg_str(args, "command").map(|cmd| truncate_chars(&cmd, 72)),
        "run_code" => arg_str(args, "code").map(|code| truncate_chars(code.trim(), 56)),
        "tool_search" => arg_str(args, "query").map(|query| truncate_chars(&query, 72)),
        "web_search" => args
            .and_then(|v| v.get("queries"))
            .and_then(|q| q.as_array())
            .and_then(|arr| {
                arr.iter()
                    .filter_map(|item| item.as_str())
                    .find(|s| !s.trim().is_empty())
            })
            .map(|first| truncate_chars(&display_single_line(first), 72)),
        "spawn_agent" => format_agent_target(arg_str(args, "agent"), arg_str(args, "prompt")),
        "message_agent" => format_agent_target(arg_str(args, "agent_id"), arg_str(args, "prompt")),
        "read_agent" | "cancel_agent" => arg_str(args, "operation_id"),
        _ => None,
    };
    let target = target.or_else(|| {
        raw_args_fallback
            .map(str::trim)
            .filter(|raw| !raw.is_empty() && *raw != "{}")
            .map(|raw| truncate_chars(&display_single_line(raw), 64))
    });
    (title.to_owned(), target)
}

fn count_lines_display(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

fn pluralize(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

fn summarize_tool_search_result(content: &serde_json::Value) -> String {
    let activated_names: Vec<String> = content
        .get("activated")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    item.get("name")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.as_str())
                        .map(display_single_line)
                })
                .collect()
        })
        .unwrap_or_default();
    let already_count = content
        .get("already_active")
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);
    let not_found_count = content
        .get("not_found")
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);
    let remaining = content.get("remaining_deferred").and_then(|v| v.as_u64());

    let mut parts = Vec::new();
    if !activated_names.is_empty() {
        let preview = if activated_names.len() <= 2 {
            activated_names.join(", ")
        } else {
            format!(
                "{}, {}, +{}",
                activated_names[0],
                activated_names[1],
                activated_names.len() - 2
            )
        };
        parts.push(format!(
            "{} activated ({})",
            activated_names.len(),
            truncate_chars(&preview, 64)
        ));
    } else if already_count > 0 {
        parts.push(format!("{already_count} already active"));
    } else {
        parts.push("0 activated".to_owned());
    }
    if not_found_count > 0 {
        parts.push(format!("{not_found_count} not found"));
    }
    if let Some(rem) = remaining {
        parts.push(format!("{rem} deferred"));
    }
    parts.join(" · ")
}

pub(super) fn summarize_tool_result(
    tool_name: Option<&str>,
    result: &causa::kernel::ToolResultPayload,
) -> (ToolCardTone, &'static str, Option<String>, Option<String>) {
    use crate::theme;
    use causa::kernel::ToolResultStatus;

    let artifact_label = result.output.artifact.as_ref().map(|artifact| {
        if artifact.id.starts_with("artifact:") {
            "spilled preview"
        } else {
            "cleared preview"
        }
    });
    let is_truncated = result
        .output
        .content
        .get("truncated")
        .and_then(|v| v.as_bool())
        == Some(true);

    let (tone, glyph, base_summary, error_rail) = match result.status {
        ToolResultStatus::Succeeded => {
            let base = if let Some(s) = result.output.content.as_str() {
                truncate_chars(&display_single_line(s), 120)
            } else {
                match tool_name {
                    Some("read_file") => {
                        if let Some(text) =
                            result.output.content.get("text").and_then(|v| v.as_str())
                        {
                            pluralize(count_lines_display(text), "line", "lines")
                        } else if let (Some(s), Some(e)) = (
                            result
                                .output
                                .content
                                .get("start_line")
                                .and_then(|v| v.as_u64()),
                            result
                                .output
                                .content
                                .get("end_line")
                                .and_then(|v| v.as_u64()),
                        ) {
                            let n = usize::try_from(e.saturating_sub(s) + 1).unwrap_or(0);
                            pluralize(n, "line", "lines")
                        } else {
                            "ok".to_owned()
                        }
                    }
                    Some("edit_file") => {
                        if let (Some(a), Some(r)) = (
                            result
                                .output
                                .content
                                .get("lines_added")
                                .and_then(|v| v.as_u64()),
                            result
                                .output
                                .content
                                .get("lines_removed")
                                .and_then(|v| v.as_u64()),
                        ) {
                            format!("+{a} -{r}")
                        } else if let Some((_, diff)) = extract_diff_target(&result.output.content)
                        {
                            let (a, r) = count_diff_changes(diff);
                            format!("+{a} -{r}")
                        } else {
                            "updated".to_owned()
                        }
                    }
                    Some("write_file") => {
                        let action = result
                            .output
                            .content
                            .get("action")
                            .and_then(|v| v.as_str())
                            .map(display_single_line)
                            .filter(|s| !s.trim().is_empty());
                        let added = result
                            .output
                            .content
                            .get("lines_added")
                            .and_then(|v| v.as_u64());
                        let removed = result
                            .output
                            .content
                            .get("lines_removed")
                            .and_then(|v| v.as_u64());
                        match (action.as_deref(), added, removed) {
                            (Some("created"), Some(a), _) => format!("created · +{a}"),
                            (Some(act), Some(a), Some(r)) => format!("{act} · +{a} -{r}"),
                            (None, Some(a), Some(r)) => format!("+{a} -{r}"),
                            (Some(act), _, _) => act.to_owned(),
                            _ => "ok".to_owned(),
                        }
                    }
                    Some("list_directory") => result
                        .output
                        .content
                        .get("entries")
                        .and_then(|v| v.as_array())
                        .map(|entries| pluralize(entries.len(), "entry", "entries"))
                        .unwrap_or_else(|| "ok".to_owned()),
                    Some("find_files") => result
                        .output
                        .content
                        .get("files")
                        .and_then(|v| v.as_array())
                        .map(|files| pluralize(files.len(), "file", "files"))
                        .unwrap_or_else(|| "ok".to_owned()),
                    Some("search_text") => result
                        .output
                        .content
                        .get("matches")
                        .and_then(|v| v.as_array())
                        .map(|matches| pluralize(matches.len(), "match", "matches"))
                        .unwrap_or_else(|| "ok".to_owned()),
                    Some("tool_search") => summarize_tool_search_result(&result.output.content),
                    Some("run_command") => {
                        let exit_code = result
                            .output
                            .content
                            .get("exit_code")
                            .and_then(|v| v.as_i64());
                        let output_lines = result
                            .output
                            .content
                            .get("output")
                            .and_then(|v| v.as_str())
                            .map(count_lines_display)
                            .filter(|n| *n > 0);
                        match (exit_code, output_lines) {
                            (Some(code), Some(n)) => {
                                format!("exit {code} · {}", pluralize(n, "line", "lines"))
                            }
                            (Some(code), None) => format!("exit {code}"),
                            (None, Some(n)) => pluralize(n, "line", "lines"),
                            (None, None) => "ok".to_owned(),
                        }
                    }
                    _ => {
                        if result.output.content.get("stats").is_some() {
                            tool_result_summary(&result.output.content)
                        } else if result.output.content.as_object().is_some_and(|o| {
                            o.len() == 1 && o.get("ok") == Some(&serde_json::json!(true))
                        }) {
                            "ok".to_owned()
                        } else {
                            tool_result_summary(&result.output.content)
                        }
                    }
                }
            };
            (ToolCardTone::Ok, theme::TOOL_OK_GLYPH, base, None)
        }
        ToolResultStatus::UnknownOutcome => (
            ToolCardTone::Warn,
            theme::TOOL_WARN_GLYPH,
            "Execution result unknown".to_owned(),
            None,
        ),
        ToolResultStatus::Failed
        | ToolResultStatus::Rejected
        | ToolResultStatus::Cancelled
        | ToolResultStatus::TimedOut => {
            let verb = match result.status {
                ToolResultStatus::Rejected => "denied",
                ToolResultStatus::Cancelled => "cancelled",
                ToolResultStatus::TimedOut => "timed out",
                ToolResultStatus::Failed => "failed",
                ToolResultStatus::Succeeded | ToolResultStatus::UnknownOutcome => unreachable!(),
            };
            let exit_code = result
                .output
                .content
                .get("exit_code")
                .and_then(|v| v.as_i64());
            let base = if let Some(code) = exit_code {
                format!("exit {code} · {verb}")
            } else {
                verb.to_owned()
            };
            let err_msg = result
                .output
                .content
                .get("error")
                .and_then(|v| v.as_str())
                .map(display_single_line)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    result
                        .output
                        .content
                        .get("output")
                        .and_then(|v| v.as_str())
                        .map(display_single_line)
                        .filter(|s| !s.trim().is_empty())
                })
                .or_else(|| {
                    result
                        .output
                        .content
                        .as_str()
                        .map(display_single_line)
                        .filter(|s| !s.trim().is_empty())
                });
            let label = if result.status == ToolResultStatus::Rejected {
                "Denied"
            } else {
                "Error"
            };
            let rail = err_msg.map(|msg| format!("{label}: {}", truncate_chars(&msg, 160)));
            (ToolCardTone::Err, theme::TOOL_ERR_GLYPH, base, rail)
        }
    };

    let full_summary = match (base_summary.is_empty(), artifact_label, is_truncated) {
        (true, Some(kind), _) => Some(format!("{kind} (Ctrl+O)")),
        (false, Some(kind), _) if base_summary == "ok" => Some(format!("{kind} (Ctrl+O)")),
        (false, Some(kind), _) => Some(format!("{base_summary} · {kind} (Ctrl+O)")),
        (true, None, true) => Some("truncated (Ctrl+O)".to_owned()),
        (false, None, true) => Some(format!("{base_summary} · truncated (Ctrl+O)")),
        (true, None, false) => None,
        (false, None, false) => Some(base_summary),
    };

    (tone, glyph, full_summary, error_rail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use causa::kernel::{ToolOutput, ToolResultPayload, ToolResultStatus};
    use serde_json::json;

    #[test]
    fn tool_search_title_target_and_result_summary_render_concisely() {
        let (title, target) = friendly_tool_title_and_target(
            "tool_search",
            Some(&json!({ "query": "select:mcp_github_list_issues" })),
            None,
            None,
        );
        assert_eq!(title, "Tool search");
        assert_eq!(target.as_deref(), Some("select:mcp_github_list_issues"));

        let payload = ToolResultPayload::new(
            causa::runtime::new_block_id(),
            ToolResultStatus::Succeeded,
            ToolOutput::new(json!({
                "activated": [
                    { "name": "mcp_github_list_issues", "server": "github", "description": "List" },
                    { "name": "mcp_db_query", "server": "db", "description": "Query" },
                    { "name": "mcp_slack_post", "server": "slack", "description": "Post" }
                ],
                "already_active": [],
                "not_found": ["missing"],
                "remaining_deferred": 9
            })),
        );
        let (_, _, summary, rail) = summarize_tool_result(Some("tool_search"), &payload);
        assert!(rail.is_none());
        let summary = summary.expect("summary");
        assert!(summary.contains("3 activated"), "{summary}");
        assert!(summary.contains("mcp_github_list_issues"), "{summary}");
        assert!(summary.contains("+1"), "{summary}");
        assert!(summary.contains("1 not found"), "{summary}");
        assert!(summary.contains("9 deferred"), "{summary}");
    }
}
