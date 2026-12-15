use super::detail::{format_material_repair_notices, format_task_notifications_compact};
use super::episodes::organize_working_episodes;
use super::materials::{
    collect_prelude_loaded_items, collect_workspace_instruction_labels, prelude_section_label,
    raw_block_text,
};
use super::tool_cards::{push_tool_card, record_tool_call_detail, record_tool_result_detail};
use super::tool_diff::{build_tool_card, format_media_badge};
use super::{ThinkingSegment, Transcript, TranscriptSegment, extract_thinking};
use crate::text::display;
use causa::kernel::{BlockContent, ContentPart, ContextBlock};

impl Transcript {
    pub(super) fn build(
        blocks: &[ContextBlock],
        collapse_summary: bool,
        collapse_prelude: bool,
    ) -> Self {
        let mut text = String::new();
        let mut segments = Vec::new();
        let mut tool_details = Vec::new();
        let mut tool_detail_meta = Vec::new();
        let mut tool_artifacts = Vec::new();
        let mut summary_text: Option<String> = None;
        let mut result_by_call_id: std::collections::HashMap<causa::kernel::BlockId, Vec<usize>> =
            std::collections::HashMap::new();
        for (idx, candidate) in blocks.iter().enumerate() {
            if let BlockContent::ToolResult(res) = candidate.content() {
                result_by_call_id
                    .entry(res.call_block_id)
                    .or_default()
                    .push(idx);
            }
        }
        let committed_tool_calls: std::collections::HashSet<_> = blocks
            .iter()
            .filter_map(|block| match block.content() {
                BlockContent::ToolCall(_) => Some(block.id()),
                BlockContent::ToolResult(result) => Some(result.call_block_id),
                _ => None,
            })
            .collect();
        let mut consumed_results = vec![false; blocks.len()];
        let mut index = 0;
        while index < blocks.len() {
            let block = &blocks[index];
            // The offered tool set is configuration the runner records, not
            // conversation; it has no transcript entry.
            if matches!(block.content(), BlockContent::ToolChange(_)) {
                index += 1;
                continue;
            }
            if collapse_prelude
                && block
                    .meta()
                    .source
                    .as_deref()
                    .is_some_and(tars_context::prelude::is_prelude_prefix_source)
            {
                let mut prelude_blocks = Vec::new();
                while index < blocks.len() {
                    let candidate = &blocks[index];
                    if matches!(candidate.content(), BlockContent::ToolChange(_)) {
                        index += 1;
                        continue;
                    }
                    if candidate
                        .meta()
                        .source
                        .as_deref()
                        .is_some_and(tars_context::prelude::is_prelude_prefix_source)
                    {
                        prelude_blocks.push(candidate);
                        index += 1;
                    } else {
                        break;
                    }
                }
                let loaded = collect_prelude_loaded_items(&prelude_blocks);
                let notice = if loaded.is_empty() {
                    "● Session instructions ready".to_owned()
                } else {
                    format!("● Loaded instructions: {}", loaded.join(", "))
                };
                text.push_str(&notice);
                text.push_str("\n\n");
                segments.push(TranscriptSegment::MutedNotice(notice));
                continue;
            }
            if collapse_prelude
                && let Some(source) = block.meta().source.as_deref()
                && tars_context::prelude::is_prelude_update_source(source)
            {
                let section = source
                    .strip_prefix(tars_context::prelude::PRELUDE_UPDATE_PREFIX)
                    .unwrap_or(source);
                let raw = raw_block_text(block);
                let label =
                    if section == "workspace-instructions" && !raw.contains("removed=\"true\"") {
                        let mut files = Vec::new();
                        collect_workspace_instruction_labels(&raw, &mut files);
                        if files.is_empty() {
                            prelude_section_label(section).to_owned()
                        } else {
                            files.join(", ")
                        }
                    } else {
                        prelude_section_label(section).to_owned()
                    };
                let notice = if raw.contains("removed=\"true\"") {
                    format!("● Instructions updated ({label} removed)")
                } else {
                    format!("● Instructions updated: {label}")
                };
                text.push_str(&notice);
                text.push_str("\n\n");
                segments.push(TranscriptSegment::MutedNotice(display(&notice)));
                index += 1;
                continue;
            }
            if collapse_prelude
                && block.meta().source.as_deref() == Some(tars_catalog::skills::SKILL_SOURCE)
                && matches!(
                    block.content(),
                    BlockContent::Message {
                        role: causa::kernel::Role::User,
                        ..
                    }
                )
            {
                let notice = match tars_catalog::skills::skill_block_name(block) {
                    Some(name) => format!("● Skill loaded: {name}"),
                    None => "● Skill loaded".to_owned(),
                };
                text.push_str(&notice);
                text.push_str("\n\n");
                segments.push(TranscriptSegment::MutedNotice(display(&notice)));
                index += 1;
                continue;
            }
            if collapse_prelude
                && block.meta().source.as_deref()
                    == Some(tars_execution::events::TASK_NOTIFICATION_SOURCE)
                && let BlockContent::Message { parts, .. } = block.content()
            {
                let mut raw = String::new();
                for part in parts {
                    if let ContentPart::Text(value) = part {
                        raw.push_str(&value.0);
                    }
                }
                for notice in format_task_notifications_compact(&raw) {
                    text.push_str(&notice);
                    text.push_str("\n\n");
                    segments.push(TranscriptSegment::MutedNotice(display(&notice)));
                }
                index += 1;
                continue;
            }
            if collapse_prelude
                && block
                    .meta()
                    .source
                    .as_deref()
                    .is_some_and(tars_kernel::sources::is_system_reminder_source)
                && let BlockContent::Message { parts, .. } = block.content()
            {
                let mut raw = String::new();
                for part in parts {
                    if let ContentPart::Text(value) = part {
                        raw.push_str(&value.0);
                    }
                }
                let kinds = tars_context::reminder::extract_reminder_kinds(&raw);
                let notice = if kinds.is_empty() {
                    "● System reminder · folded".to_owned()
                } else {
                    format!("● System reminder ({}) · folded", kinds.join(", "))
                };
                text.push_str(&notice);
                text.push_str("\n\n");
                segments.push(TranscriptSegment::MutedNotice(display(&notice)));
                index += 1;
                continue;
            }
            if collapse_prelude
                && block.meta().source.as_deref() == Some("application:tars:material-repair")
                && let BlockContent::Message { parts, .. } = block.content()
            {
                let mut raw = String::new();
                for part in parts {
                    if let ContentPart::Text(value) = part {
                        raw.push_str(&value.0);
                    }
                }
                for notice in format_material_repair_notices(&raw) {
                    text.push_str(&notice);
                    text.push_str("\n\n");
                    segments.push(TranscriptSegment::MutedNotice(display(&notice)));
                }
                index += 1;
                continue;
            }
            let is_summary =
                block.meta().source.as_deref() == Some(tars_context::compact::SUMMARY_SOURCE);
            if is_summary && let BlockContent::Message { parts, .. } = block.content() {
                let mut body = String::new();
                for part in parts {
                    if let ContentPart::Text(value) = part {
                        body.push_str(&value.0);
                    }
                }
                if let Some(existing) = &mut summary_text {
                    existing.push_str("\n\n");
                    existing.push_str(&body);
                } else {
                    summary_text = Some(body);
                }
                if collapse_summary {
                    let notice = "● Context summary · collapsed · /summary shows the full text";
                    text.push_str(notice);
                    text.push_str("\n\n");
                    segments.push(TranscriptSegment::MutedNotice(notice.to_owned()));
                    index += 1;
                    continue;
                }
            }
            if let BlockContent::ToolCall(call) = block.content() {
                record_tool_call_detail(
                    block.id(),
                    call,
                    &mut tool_details,
                    &mut tool_detail_meta,
                    &mut tool_artifacts,
                );
                let paired_result = result_by_call_id
                    .get(&block.id())
                    .and_then(|indices| {
                        indices
                            .iter()
                            .copied()
                            .find(|&res_idx| res_idx > index && !consumed_results[res_idx])
                    })
                    .and_then(|res_idx| {
                        if let BlockContent::ToolResult(res) = blocks[res_idx].content() {
                            consumed_results[res_idx] = true;
                            Some(res)
                        } else {
                            None
                        }
                    });
                let card = build_tool_card(Some(block.id()), Some(call), paired_result);
                push_tool_card(&mut text, &mut segments, card);
                index += 1;
                continue;
            }
            if let BlockContent::ToolResult(result) = block.content() {
                record_tool_result_detail(
                    result,
                    &mut tool_details,
                    &mut tool_detail_meta,
                    &mut tool_artifacts,
                );
                if consumed_results[index] {
                    index += 1;
                    continue;
                }
                consumed_results[index] = true;
                let card = build_tool_card(Some(result.call_block_id), None, Some(result));
                push_tool_card(&mut text, &mut segments, card);
                index += 1;
                continue;
            }
            let text_before_block = text.len();
            let mut thinking_parts: Vec<Option<ThinkingSegment>> = Vec::new();
            match block.content() {
                BlockContent::Message { role, parts } => {
                    if *role == causa::kernel::Role::Assistant {
                        thinking_parts = parts
                            .iter()
                            .map(|part| match part {
                                ContentPart::Sealed(sealed) => extract_thinking(block.id(), sealed),
                                _ => None,
                            })
                            .collect();
                    }
                    let has_renderable_part =
                        parts
                            .iter()
                            .enumerate()
                            .any(|(part_index, part)| match part {
                                ContentPart::Text(value) => !value.0.trim().is_empty(),
                                ContentPart::Media(_) => true,
                                ContentPart::Sealed(_) => {
                                    thinking_parts.get(part_index).is_some_and(Option::is_some)
                                }
                            });
                    if !is_summary
                        && matches!(block.meta().source.as_deref(), None | Some("assistant"))
                        && !has_renderable_part
                    {
                        index += 1;
                        continue;
                    }
                }
                BlockContent::ToolChange(_) => {
                    index += 1;
                    continue;
                }
                BlockContent::ToolCall(_) | BlockContent::ToolResult(_) => {}
            }
            let is_user_turn = matches!(block.meta().source.as_deref(), Some("user"));
            let is_assistant_role = matches!(
                block.content(),
                BlockContent::Message {
                    role: causa::kernel::Role::Assistant,
                    ..
                }
            );
            match block.meta().source.as_deref() {
                Some("user") => {
                    // The plain-text projection keeps a speaker marker for copy/export;
                    // the rendered transcript draws the turn as a filled block instead.
                    text.push_str("❯ You\n");
                }
                Some(_) if is_summary => {
                    text.push_str("● Context summary\n");
                    segments.push(TranscriptSegment::RoleHeader("● Context summary".into()));
                }
                Some("assistant") if is_assistant_role => {
                    // Assistant bodies carry no marker row; the boundary is kept for
                    // copy/export and blank-line separation only.
                    segments.push(TranscriptSegment::AssistantHeader);
                }
                Some(source) if tars_context::prelude::is_prelude_prefix_source(source) => {
                    let section = source
                        .strip_prefix(tars_context::prelude::PRELUDE_SOURCE_PREFIX)
                        .unwrap_or(source);
                    let header =
                        format!("● Host instructions ({})", prelude_section_label(section));
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                Some(source) if tars_context::prelude::is_prelude_update_source(source) => {
                    let section = source
                        .strip_prefix(tars_context::prelude::PRELUDE_UPDATE_PREFIX)
                        .unwrap_or(source);
                    let header = format!(
                        "● Updated instructions ({})",
                        prelude_section_label(section)
                    );
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                Some(source) if source == tars_catalog::skills::SKILL_SOURCE => {
                    let header = if let Some(name) = tars_catalog::skills::skill_block_name(block) {
                        format!("● Skill ({name})")
                    } else {
                        "● Skill".to_owned()
                    };
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                Some(source) if source == tars_execution::events::TASK_NOTIFICATION_SOURCE => {
                    let header = format!("● Task notification · {source}");
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                Some(source) if tars_kernel::sources::is_system_reminder_source(source) => {
                    let header = format!("● System reminder · {source}");
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                Some(source) => {
                    let header = format!("● {source}");
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                None if is_assistant_role => {
                    segments.push(TranscriptSegment::AssistantHeader);
                }
                None => {
                    text.push_str("●\n");
                    segments.push(TranscriptSegment::RoleHeader("●".into()));
                }
            }
            match block.content() {
                BlockContent::Message { role, parts } => {
                    let is_markdown = *role == causa::kernel::Role::Assistant || is_summary;
                    if is_markdown {
                        let mut md_buf = String::new();
                        let mut last_was_media = false;
                        for (part_index, part) in parts.iter().enumerate() {
                            match part {
                                ContentPart::Text(value) => {
                                    if last_was_media
                                        && !value.0.starts_with('\n')
                                        && !text.ends_with('\n')
                                    {
                                        text.push('\n');
                                    }
                                    last_was_media = false;
                                    text.push_str(&value.0);
                                    md_buf.push_str(&value.0);
                                }
                                ContentPart::Media(media) => {
                                    let badge = format_media_badge(media);
                                    if !text.is_empty() && !text.ends_with('\n') {
                                        text.push('\n');
                                    }
                                    text.push_str(&badge);
                                    if !md_buf.is_empty() {
                                        segments.push(TranscriptSegment::MarkdownBody(display(
                                            &std::mem::take(&mut md_buf),
                                        )));
                                    }
                                    segments.push(TranscriptSegment::PlainBody(badge));
                                    last_was_media = true;
                                }
                                ContentPart::Sealed(_) => {
                                    if let Some(Some(thinking)) = thinking_parts.get(part_index) {
                                        if !md_buf.is_empty() {
                                            segments.push(TranscriptSegment::MarkdownBody(
                                                display(&std::mem::take(&mut md_buf)),
                                            ));
                                        }
                                        segments
                                            .push(TranscriptSegment::Thinking(thinking.clone()));
                                    }
                                }
                            }
                        }
                        if !md_buf.is_empty() {
                            segments.push(TranscriptSegment::MarkdownBody(display(&md_buf)));
                        }
                    } else {
                        let mut plain_buf = String::new();
                        let mut last_was_media = false;
                        for part in parts {
                            match part {
                                ContentPart::Text(value) => {
                                    if last_was_media && !value.0.starts_with('\n') {
                                        text.push('\n');
                                        plain_buf.push('\n');
                                    }
                                    last_was_media = false;
                                    text.push_str(&value.0);
                                    plain_buf.push_str(&value.0);
                                }
                                ContentPart::Media(media) => {
                                    let badge = format_media_badge(media);
                                    if !plain_buf.is_empty() && !plain_buf.ends_with('\n') {
                                        text.push('\n');
                                        plain_buf.push('\n');
                                    }
                                    text.push_str(&badge);
                                    plain_buf.push_str(&badge);
                                    last_was_media = true;
                                }
                                ContentPart::Sealed(_) => {}
                            }
                        }
                        if is_user_turn {
                            segments.push(TranscriptSegment::UserTurn(display(&plain_buf)));
                        } else if !plain_buf.is_empty() {
                            segments.push(TranscriptSegment::PlainBody(display(&plain_buf)));
                        }
                    }
                }
                BlockContent::ToolCall(_)
                | BlockContent::ToolResult(_)
                | BlockContent::ToolChange(_) => {}
            }
            if text.len() > text_before_block || thinking_parts.is_empty() {
                text.push_str("\n\n");
            }
            index += 1;
        }
        let episode_meta = organize_working_episodes(&mut segments);
        // Provider text is content, never a stream of terminal control commands.
        // The same escaping as confirmation panels keeps bidi controls and line
        // separators visible without changing ordinary text or newlines.
        let text = tars_governance::escape_untrusted_text(&text).replace('\t', "    ");
        Self {
            text,
            segments,
            tool_details,
            tool_detail_meta,
            tool_artifacts,
            summary: summary_text,
            history_range: 0..0,
            committed_tool_calls,
            merged_thinking_bodies: episode_meta.merged_thinking_bodies,
            closed_episode_tools: episode_meta.closed_episode_tools,
            tail_episode_seg_start: episode_meta.tail_episode_seg_start,
            tail_episode_raw_tools: episode_meta.tail_episode_raw_tools,
        }
    }
}
