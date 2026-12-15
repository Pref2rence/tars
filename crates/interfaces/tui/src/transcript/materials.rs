use super::tool_diff::format_media_badge;
use super::{Transcript, TranscriptSegment};
use crate::text::{display, display_single_line};
use causa::kernel::{BlockContent, ContentPart, Context, ContextBlock};

pub(crate) fn is_prelude_notice_text(notice: &str) -> bool {
    let clean = notice.trim().trim_start_matches('●').trim();
    clean.starts_with("Loaded instructions")
        || clean.starts_with("Session instructions ready")
        || clean.starts_with("Instructions updated")
        || clean.starts_with("Host instructions")
        || clean.starts_with("Updated instructions")
        || clean.starts_with("Session prelude")
        || clean.starts_with("Prelude update")
}

pub(super) fn raw_block_text(block: &ContextBlock) -> String {
    let mut raw = String::new();
    if let BlockContent::Message { parts, .. } = block.content() {
        for part in parts {
            if let ContentPart::Text(value) = part {
                raw.push_str(&value.0);
            }
        }
    }
    raw
}

pub(super) fn prelude_section_label(section: &str) -> &str {
    match section {
        "base" => "host contract",
        "static-custom" => "custom host prompt",
        "user-instructions" => "user AGENTS.md",
        "workspace-instructions" => "AGENTS.md",
        "skills" => "skills",
        "agents" => "agents",
        "env" => "environment",
        "dynamic-custom" => "custom instructions",
        other => other,
    }
}

fn push_unique_label(items: &mut Vec<String>, label: impl Into<String>) {
    let label = label.into();
    if !label.is_empty() && !items.iter().any(|existing| existing == &label) {
        items.push(label);
    }
}

pub(super) fn collect_workspace_instruction_labels(raw: &str, items: &mut Vec<String>) {
    if raw.contains("removed=\"true\"") {
        return;
    }
    push_unique_label(items, "AGENTS.md");
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(inner) = trimmed
            .strip_prefix("<!--")
            .and_then(|s| s.strip_suffix("-->"))
        {
            let rel = inner.trim();
            if rel.ends_with("AGENTS.md") || rel.ends_with("CLAUDE.md") {
                push_unique_label(items, display_single_line(rel));
            }
        }
    }
}

pub(super) fn collect_prelude_loaded_items(blocks: &[&ContextBlock]) -> Vec<String> {
    let mut items = Vec::new();
    for &block in blocks {
        let Some(source) = block.meta().source.as_deref() else {
            continue;
        };
        let raw = raw_block_text(block);
        if raw.contains("removed=\"true\"") {
            continue;
        }
        match source {
            tars_context::prelude::PRELUDE_USER_INSTRUCTIONS_SOURCE => {
                push_unique_label(&mut items, "user AGENTS.md");
            }
            tars_context::prelude::PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE => {
                collect_workspace_instruction_labels(&raw, &mut items);
            }
            tars_context::prelude::PRELUDE_SKILLS_SOURCE => {
                push_unique_label(&mut items, "skills");
            }
            tars_context::prelude::PRELUDE_AGENTS_SOURCE => {
                push_unique_label(&mut items, "agents");
            }
            tars_context::prelude::PRELUDE_DYNAMIC_CUSTOM_SOURCE => {
                push_unique_label(&mut items, "custom instructions");
            }
            _ => {}
        }
    }
    items
}

impl Transcript {
    /// The current Context, splitting off its fixed prefix and the history run.
    pub fn from_materials(
        context: &Context,
        index: &[tars_context::compact::HistoryRecordEntry],
    ) -> Self {
        let blocks = context.blocks();
        let fixed_end = tars_context::compact::fixed_prefix_end(blocks);
        let fixed_prefix = &blocks[..fixed_end];

        let inserted = index
            .iter()
            .filter(|entry| entry.kind != tars_context::compact::RewriteKind::MicroCompact)
            .flat_map(|entry| entry.inserted_block_ids.iter().copied())
            .collect::<std::collections::HashSet<_>>();

        let history_run_len = if index.is_empty() {
            0
        } else {
            let candidates = &blocks[fixed_end..];
            let mut len = 0;
            while len < candidates.len() {
                let block = &candidates[len];
                if inserted.contains(&block.id()) {
                    len += 1;
                } else if matches!(block.content(), BlockContent::ToolChange(_)) {
                    // A ToolChange that no index entry inserted is part of the run
                    // only if a brief comes after it in the run; otherwise the run ends before it.
                    let has_following_brief = {
                        let mut found = false;
                        for future in &candidates[len + 1..] {
                            if future.meta().source.as_deref()
                                == Some(tars_context::compact::SUMMARY_SOURCE)
                            {
                                found = true;
                                break;
                            }
                            if !inserted.contains(&future.id())
                                && !matches!(future.content(), BlockContent::ToolChange(_))
                            {
                                break;
                            }
                        }
                        found
                    };
                    if has_following_brief {
                        len += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            len
        };

        let history_run = &blocks[fixed_end..fixed_end + history_run_len];
        let current_part = &blocks[fixed_end + history_run_len..];

        // 1. Fixed prefix (leading system text blocks and initial dynamic prelude blocks)
        let mut head = Self::build(fixed_prefix, true, true);

        // 2. The brief chain in history_run: one folded row per brief, and collect their bodies into summary
        for block in history_run {
            if block.meta().source.as_deref() == Some(tars_context::compact::SUMMARY_SOURCE) {
                if let BlockContent::Message { parts, .. } = block.content() {
                    let mut body = String::new();
                    for part in parts {
                        if let ContentPart::Text(value) = part {
                            body.push_str(&value.0);
                        }
                    }
                    if let Some(existing) = &mut head.summary {
                        existing.push_str("\n\n");
                        existing.push_str(&body);
                    } else {
                        head.summary = Some(body);
                    }
                }
                let notice = "● Context summary · collapsed · /summary shows the full text";
                head.text.push_str(notice);
                head.text.push_str("\n\n");
                head.segments
                    .push(TranscriptSegment::MutedNotice(notice.to_owned()));
            }
            // Put-back U, stripped replies, and ToolChange in history_run are NOT rendered in current material:
            // the history expansion shows their originals.
        }

        // 3. Current part (blocks after history_run)
        let prefix_seg_count = head.segments.len();
        let tail = Self::build(current_part, true, true);
        head.text.push_str(&tail.text);
        head.segments.extend(tail.segments);
        head.committed_tool_calls.extend(tail.committed_tool_calls);
        head.tool_details.extend(tail.tool_details);
        head.tool_detail_meta.extend(tail.tool_detail_meta);
        head.tool_artifacts.extend(tail.tool_artifacts);
        head.merged_thinking_bodies
            .extend(tail.merged_thinking_bodies);
        head.closed_episode_tools.extend(tail.closed_episode_tools);
        head.tail_episode_seg_start = tail
            .tail_episode_seg_start
            .map(|offset| prefix_seg_count + offset);
        head.tail_episode_raw_tools = tail.tail_episode_raw_tools;
        if let Some(tail_summary) = tail.summary {
            if let Some(existing) = &mut head.summary {
                existing.push_str("\n\n");
                existing.push_str(&tail_summary);
            } else {
                head.summary = Some(tail_summary);
            }
        }
        head.history_range = fixed_end..fixed_end + history_run_len;
        head
    }

    /// Archived conversation from history records keeps any summary and prelude expanded:
    /// it is not the material the model continues from.
    pub fn from_history_blocks(blocks: &[ContextBlock]) -> Self {
        Self::build(blocks, false, false)
    }

    /// Loaded instruction/prelude labels extracted for empty-state welcome display.
    pub(crate) fn loaded_prelude_summary(&self) -> Option<String> {
        for segment in &self.segments {
            if let TranscriptSegment::MutedNotice(notice) = segment
                && let Some(rest) = notice.strip_prefix("● Loaded instructions: ")
                && !rest.trim().is_empty()
            {
                return Some(rest.trim().to_owned());
            }
        }
        None
    }

    /// True when no conversation turn has been recorded yet (the transcript is
    /// empty or contains only folded session-prelude notices).
    pub(crate) fn is_conversation_empty(&self) -> bool {
        if self.text.is_empty()
            && !self
                .segments
                .iter()
                .any(|segment| matches!(segment, TranscriptSegment::Thinking(_)))
        {
            return true;
        }
        !self.segments.is_empty()
            && self.segments.iter().all(|segment| {
                matches!(
                    segment,
                    TranscriptSegment::MutedNotice(notice) if is_prelude_notice_text(notice)
                )
            })
    }

    /// Append an accepted user submission to the live transcript while the turn runs.
    ///
    /// Replaced by the authoritative `Transcript::from_materials` snapshot once the
    /// turn's material read lands.
    pub(crate) fn with_appended_user_echo(
        &self,
        text: Option<&str>,
        media: &[causa::kernel::MediaRef],
    ) -> Self {
        let mut next_text = self.text.clone();
        if !next_text.is_empty() && !next_text.ends_with("\n\n") {
            if !next_text.ends_with('\n') {
                next_text.push('\n');
            }
            next_text.push('\n');
        }
        let mut next_segments = self.segments.clone();
        next_text.push_str("❯ You\n");
        let mut body = String::new();
        if let Some(t) = text.filter(|v| !v.trim().is_empty()) {
            next_text.push_str(t);
            body.push_str(t);
        }
        for item in media {
            let badge = format_media_badge(item);
            if !body.is_empty() && !body.ends_with('\n') {
                next_text.push('\n');
                body.push('\n');
            }
            next_text.push_str(&badge);
            body.push_str(&badge);
        }
        next_text.push_str("\n\n");
        next_segments.push(TranscriptSegment::UserTurn(display(&body)));
        Self {
            text: tars_governance::escape_untrusted_text(&next_text).replace('\t', "    "),
            segments: next_segments,
            tool_details: self.tool_details.clone(),
            tool_detail_meta: self.tool_detail_meta.clone(),
            tool_artifacts: self.tool_artifacts.clone(),
            summary: self.summary.clone(),
            history_range: self.history_range.clone(),
            committed_tool_calls: self.committed_tool_calls.clone(),
            merged_thinking_bodies: self.merged_thinking_bodies.clone(),
            closed_episode_tools: self.closed_episode_tools.clone(),
            tail_episode_seg_start: None,
            tail_episode_raw_tools: Vec::new(),
        }
    }
}
