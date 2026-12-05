use causa::kernel::{BlockContent, BlockId, ContentPart, Context, ContextBlock, SealedPart};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::ops::Range;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Formatted tool JSON body together with structural line offsets for any
/// expanded unified diff section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FormattedToolJson {
    pub text: String,
    pub diff_header_line: Option<usize>,
    pub diff_lines: Option<Range<usize>>,
}

/// Structural per-item line metadata for [`InfoKind::Tools`](crate::app::InfoKind::Tools)
/// so untrusted tool output can never spoof or break diff/header styling.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ToolDetailMeta {
    pub header_line: Option<usize>,
    pub diff_header_lines: Vec<usize>,
    pub diff_ranges: Vec<Range<usize>>,
    /// `(line_index, is_warning)` for status/boundary notes (`Yellow` when `true`, `MUTED` when `false`).
    pub note_lines: Vec<(usize, bool)>,
}

/// Metadata for a committed tool result whose full output spilled to `.artifacts/`.
#[derive(Clone, Debug)]
pub(crate) struct SpilledToolDetail {
    pub call_block_id: causa::kernel::BlockId,
    pub status: causa::kernel::ToolResultStatus,
    pub artifact_id: String,
    pub size_bytes: usize,
    pub preview: FormattedToolJson,
}

/// Maximum number of inline diff lines shown directly inside a main-transcript tool card.
pub(crate) const MAX_INLINE_DIFF_LINES: usize = 12;

/// Semantic tone for a committed transcript tool card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolCardTone {
    Ok,
    Err,
    Warn,
    Unpaired,
}

/// Visual tone for an indented left-rail line inside a tool card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolRailTone {
    Muted,
    Warn,
    Err,
}

/// Indented left-rail line rendered beneath a tool card header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolRailLine {
    Note { text: String, tone: ToolRailTone },
    Diff(String),
}

/// Structured tool card rendered in the main conversation transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolCardData {
    pub call_block_id: Option<BlockId>,
    pub tone: ToolCardTone,
    pub glyph: &'static str,
    pub title: String,
    pub target: Option<String>,
    pub summary: Option<String>,
    pub rail_lines: Vec<ToolRailLine>,
    pub indented: bool,
}

impl ToolCardData {
    fn header_plain(&self) -> String {
        let mut header = format!("{} {}", self.glyph, self.title);
        if let Some(target) = &self.target
            && !target.is_empty()
        {
            header.push_str("  ");
            header.push_str(target);
        }
        if let Some(summary) = &self.summary
            && !summary.is_empty()
        {
            header.push_str(" · ");
            header.push_str(summary);
        }
        header
    }

    fn plain_lines(&self) -> Vec<String> {
        let mut lines = Vec::with_capacity(1 + self.rail_lines.len());
        lines.push(self.header_plain());
        for rail in &self.rail_lines {
            let body = match rail {
                ToolRailLine::Note { text, .. } => text.clone(),
                ToolRailLine::Diff(line) => display_single_line(line),
            };
            lines.push(format!("{}{body}", crate::render::theme::RAIL_PREFIX));
        }
        lines
    }
}

/// Logical transcript segment controlling whether Markdown parsing applies.
///
/// Only assistant-authored message bodies (including expanded context summary
/// briefs) use [`TranscriptSegment::MarkdownBody`]; user input, system prompts,
/// tool summaries, expanded raw XML blocks, and folded/status notices remain
/// unparsed plain text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TranscriptSegment {
    /// One accepted user turn, rendered as a filled block rather than a header row.
    UserTurn(String),
    /// Assistant boundary kept for copy/export semantics; renders no marker row.
    AssistantHeader,
    /// Folded sentence for a batch of successful tool calls.
    Activity(ToolActivity),
    RoleHeader(String),
    MutedNotice(String),
    MarkdownBody(String),
    PlainBody(String),
    ToolCard(ToolCardData),
    /// One persisted model-thinking item, folded to a single clickable header by default.
    Thinking(ThinkingSegment),
    /// Approach-A closure line rendered between a closed tool episode and spoken reply.
    EpisodeWorked {
        anchor_block_id: BlockId,
    },
}

/// Which kind of sealed thinking item produced a [`ThinkingSegment`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThinkingKind {
    /// Visible reasoning text was recovered from the sealed item.
    Text,
    /// Anthropic `redacted_thinking`: only the encrypted payload exists.
    Redacted,
    /// OpenAI Responses reasoning encrypted without a visible summary.
    Encrypted,
}

/// One persisted thinking item recovered from a sealed wire item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThinkingSegment {
    pub(crate) block_id: BlockId,
    pub(crate) body: String,
    pub(crate) kind: ThinkingKind,
}

/// Maximum body rows rendered for one expanded thinking block before it scrolls
/// inside the block instead of growing the conversation.
pub(crate) const MAX_THINKING_ROWS: usize = 12;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ThinkingEpisodeData {
    recorded_chunks: std::collections::HashSet<(BlockId, usize)>,
    worked_durations: std::collections::HashMap<BlockId, std::time::Duration>,
}

/// Per-conversation UI state for persisted thinking blocks: which ones are open,
/// how far their bounded body has been scrolled, and optional live-captured durations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ThinkingState {
    open: std::collections::HashSet<BlockId>,
    scroll: std::collections::HashMap<BlockId, usize>,
    durations: std::collections::HashMap<BlockId, std::time::Duration>,
    episode_data: Option<Box<ThinkingEpisodeData>>,
}

impl ThinkingState {
    pub(crate) fn is_open(&self, block_id: BlockId) -> bool {
        self.open.contains(&block_id)
    }

    pub(crate) fn scroll(&self, block_id: BlockId) -> usize {
        self.scroll.get(&block_id).copied().unwrap_or(0)
    }

    pub(crate) fn duration(&self, block_id: BlockId) -> Option<std::time::Duration> {
        self.durations.get(&block_id).copied()
    }

    pub(crate) fn record_duration(&mut self, block_id: BlockId, elapsed: std::time::Duration) {
        self.durations.entry(block_id).or_insert(elapsed);
    }

    /// Accumulate one live-timed chunk into an episode thinking header once per chunk index.
    pub(crate) fn add_chunk_duration(
        &mut self,
        episode_block_id: BlockId,
        chunk_index: usize,
        elapsed: std::time::Duration,
    ) {
        let data = self.episode_data.get_or_insert_with(Box::default);
        if data.recorded_chunks.insert((episode_block_id, chunk_index)) {
            let entry = self
                .durations
                .entry(episode_block_id)
                .or_insert(std::time::Duration::ZERO);
            *entry += elapsed;
        }
    }

    pub(crate) fn worked_duration(&self, anchor_block_id: BlockId) -> Option<std::time::Duration> {
        self.episode_data
            .as_ref()
            .and_then(|data| data.worked_durations.get(&anchor_block_id).copied())
    }

    pub(crate) fn record_worked_duration(
        &mut self,
        anchor_block_id: BlockId,
        elapsed: std::time::Duration,
    ) {
        self.episode_data
            .get_or_insert_with(Box::default)
            .worked_durations
            .entry(anchor_block_id)
            .or_insert(elapsed);
    }

    /// Flip one block's disclosure state.
    pub(crate) fn toggle(&mut self, block_id: BlockId) {
        if !self.open.remove(&block_id) {
            self.open.insert(block_id);
        }
    }

    /// Scroll one expanded block's bounded body by `delta` rows, clamped so the
    /// last window stays full.
    pub(crate) fn scroll_by(&mut self, block_id: BlockId, delta: isize, total_rows: usize) {
        let current = self.scroll(block_id);
        let max_start = total_rows.saturating_sub(MAX_THINKING_ROWS);
        let next = if delta < 0 {
            current.saturating_sub(delta.unsigned_abs())
        } else {
            current.saturating_add(delta as usize).min(max_start)
        };
        if next == 0 {
            self.scroll.remove(&block_id);
        } else {
            self.scroll.insert(block_id, next);
        }
    }
}

/// One screen row belonging to a persisted thinking block, used for mouse clicks
/// and wheel routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowHit {
    pub(crate) block_id: BlockId,
    pub(crate) header: bool,
}

/// Completion / interruption status shown on the right side of a pinned user prompt bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StickyPromptStatus {
    None,
    Done,
    Interrupted,
}

/// Anchor for one committed [`TranscriptSegment::UserTurn`] block inside [`Rows`],
/// used to pin the active prompt at the top of the conversation viewport when scrolled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UserTurnAnchor {
    pub(crate) block_start: usize,
    pub(crate) body_start: usize,
    /// Stop pinning before any compaction boundary divider emitted later in the transcript.
    pub(crate) boundary_end: Option<usize>,
    pub(crate) preview: String,
    pub(crate) status: StickyPromptStatus,
}

/// Recover a displayable thinking item from a sealed wire part.
///
/// Only known protocol shapes are interpreted; unknown formats and unknown item
/// types stay invisible rather than printing raw JSON into the conversation.
pub(crate) fn extract_thinking(block_id: BlockId, sealed: &SealedPart) -> Option<ThinkingSegment> {
    let item = &sealed.item;
    match sealed.format.as_str() {
        "anthropic_messages" => match item.get("type").and_then(serde_json::Value::as_str) {
            Some("thinking") => {
                let body = display(
                    item.get("thinking")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default(),
                );
                (!body.trim().is_empty()).then_some(ThinkingSegment {
                    block_id,
                    body,
                    kind: ThinkingKind::Text,
                })
            }
            Some("redacted_thinking") => Some(ThinkingSegment {
                block_id,
                body: String::new(),
                kind: ThinkingKind::Redacted,
            }),
            _ => None,
        },
        "openai_chat_completions" => {
            let body = display(
                item.get("reasoning_content")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
            );
            (!body.trim().is_empty()).then_some(ThinkingSegment {
                block_id,
                body,
                kind: ThinkingKind::Text,
            })
        }
        "openai_responses" => {
            if item.get("type").and_then(serde_json::Value::as_str) != Some("reasoning") {
                return None;
            }
            let mut body = String::new();
            if let Some(summary) = item.get("summary").and_then(serde_json::Value::as_array) {
                for part in summary {
                    if part.get("type").and_then(serde_json::Value::as_str) == Some("summary_text")
                        && let Some(text) = part.get("text").and_then(serde_json::Value::as_str)
                    {
                        push_thinking_text(&mut body, text);
                    }
                }
            }
            if body.trim().is_empty()
                && let Some(content) = item.get("content").and_then(serde_json::Value::as_array)
            {
                for part in content {
                    if part.get("type").and_then(serde_json::Value::as_str)
                        == Some("reasoning_text")
                        && let Some(text) = part.get("text").and_then(serde_json::Value::as_str)
                    {
                        push_thinking_text(&mut body, text);
                    }
                }
            }
            let body = display(&body);
            if !body.trim().is_empty() {
                Some(ThinkingSegment {
                    block_id,
                    body,
                    kind: ThinkingKind::Text,
                })
            } else if item
                .get("encrypted_content")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|value| !value.is_empty())
            {
                Some(ThinkingSegment {
                    block_id,
                    body: String::new(),
                    kind: ThinkingKind::Encrypted,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn push_thinking_text(body: &mut String, text: &str) {
    if !body.is_empty() {
        body.push_str("\n\n");
    }
    body.push_str(text);
}

/// One category count in a folded activity sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActivityPart {
    pub(crate) verb: &'static str,
    pub(crate) count: usize,
    pub(crate) noun: &'static str,
}

/// Folded summary of one contiguous batch of successful tool cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolActivity {
    pub(crate) parts: Vec<ActivityPart>,
    pub(crate) indented: bool,
}

/// Group friendly tool titles (`Read`, `Find`, `Bash`, etc.) into folded activity parts.
pub(crate) fn fold_activity_parts<'a>(
    titles: impl IntoIterator<Item = &'a str>,
) -> Vec<ActivityPart> {
    let mut counts = [0usize; 7];
    for title in titles {
        let category = match title {
            "Read" => 0,
            "Find" | "Search" | "List" => 1,
            "Edit" | "Write" => 2,
            "Bash" => 3,
            "Code" => 4,
            "ask_user" => 5,
            _ => 6,
        };
        counts[category] += 1;
    }
    const SPECS: [(&str, &str, &str); 7] = [
        ("Explored", "file", "files"),
        ("Searched", "search", "searches"),
        ("Edited", "file", "files"),
        ("Ran", "command", "commands"),
        ("Ran", "code snippet", "code snippets"),
        ("Asked", "question", "questions"),
        ("Used", "tool", "tools"),
    ];
    counts
        .iter()
        .enumerate()
        .filter(|(_, count)| **count > 0)
        .map(|(index, count)| ActivityPart {
            verb: SPECS[index].0,
            count: *count,
            noun: if *count == 1 {
                SPECS[index].1
            } else {
                SPECS[index].2
            },
        })
        .collect()
}

impl ToolActivity {
    fn from_cards(cards: &[ToolCardData], indented: bool) -> Self {
        Self {
            parts: fold_activity_parts(cards.iter().map(|card| card.title.as_str())),
            indented,
        }
    }
}

/// Borrowed view of an unspoken trailing working episode in [`Transcript`].
#[derive(Clone, Copy)]
pub(crate) struct OpenEpisodeTail<'a> {
    pub(crate) thinking: Option<&'a ThinkingSegment>,
    pub(crate) raw_tools: &'a [ToolCardData],
}

#[derive(Default)]
pub(crate) struct Transcript {
    pub text: String,
    pub segments: Vec<TranscriptSegment>,
    pub tool_details: Vec<String>,
    pub tool_detail_meta: Vec<ToolDetailMeta>,
    pub tool_artifacts: Vec<Option<SpilledToolDetail>>,
    /// Full text of the current Context's summary blocks (the brief chain), when it has any.
    ///
    /// The current material collapses those blocks to folded rows; the panel opened
    /// by `/summary` reads this raw copy (the whole chain, oldest first) instead of the rendered rows.
    pub summary: Option<String>,
    /// Range of blocks in the Context that form the history run.
    pub history_range: Range<usize>,
    /// Tool call block IDs already represented in this transcript, paired or not.
    ///
    /// The live tool strip uses this set to drop calls that material cards now
    /// show, so a completed turn never renders the same call twice.
    pub committed_tool_calls: std::collections::HashSet<causa::kernel::BlockId>,
    /// Source thinking chunk bodies for merged multi-round episodes, keyed by anchor BlockId.
    pub(crate) merged_thinking_bodies: Vec<(BlockId, Vec<String>)>,
    /// Tool call IDs belonging to each closed working episode, keyed by anchor BlockId.
    pub(crate) closed_episode_tools: Vec<(BlockId, Vec<BlockId>)>,
    /// Segment index where an unspoken trailing episode begins, if any.
    pub(crate) tail_episode_seg_start: Option<usize>,
    /// Raw uncollapsed tool cards inside that trailing unspoken episode.
    pub(crate) tail_episode_raw_tools: Vec<ToolCardData>,
}

impl Transcript {
    /// Returns the trailing unspoken working episode when committed materials already
    /// hold thinking/tools that have not yet been closed by assistant text.
    pub(crate) fn trailing_open_episode(&self) -> Option<OpenEpisodeTail<'_>> {
        let seg_start = self.tail_episode_seg_start?;
        let thinking = self.segments[seg_start..]
            .iter()
            .find_map(|segment| match segment {
                TranscriptSegment::Thinking(thinking) => Some(thinking),
                _ => None,
            });
        Some(OpenEpisodeTail {
            thinking,
            raw_tools: &self.tail_episode_raw_tools,
        })
    }
}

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

fn raw_block_text(block: &ContextBlock) -> String {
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

fn prelude_section_label(section: &str) -> &str {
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

fn collect_workspace_instruction_labels(raw: &str, items: &mut Vec<String>) {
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

fn collect_prelude_loaded_items(blocks: &[&ContextBlock]) -> Vec<String> {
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
            tars_core::prelude::PRELUDE_USER_INSTRUCTIONS_SOURCE => {
                push_unique_label(&mut items, "user AGENTS.md");
            }
            tars_core::prelude::PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE => {
                collect_workspace_instruction_labels(&raw, &mut items);
            }
            tars_core::prelude::PRELUDE_SKILLS_SOURCE => {
                push_unique_label(&mut items, "skills");
            }
            tars_core::prelude::PRELUDE_AGENTS_SOURCE => {
                push_unique_label(&mut items, "agents");
            }
            tars_core::prelude::PRELUDE_DYNAMIC_CUSTOM_SOURCE => {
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
        index: &[tars_core::compact::HistoryRecordEntry],
    ) -> Self {
        let blocks = context.blocks();
        let fixed_end = tars_core::compact::fixed_prefix_end(blocks);
        let fixed_prefix = &blocks[..fixed_end];

        let inserted = index
            .iter()
            .filter(|entry| entry.kind != tars_core::compact::RewriteKind::MicroCompact)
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
                                == Some(tars_core::compact::SUMMARY_SOURCE)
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
            if block.meta().source.as_deref() == Some(tars_core::compact::SUMMARY_SOURCE) {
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
            text: tars_core::permission::escape_untrusted_text(&next_text).replace('\t', "    "),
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

    fn build(blocks: &[ContextBlock], collapse_summary: bool, collapse_prelude: bool) -> Self {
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
                    .is_some_and(tars_core::prelude::is_prelude_prefix_source)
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
                        .is_some_and(tars_core::prelude::is_prelude_prefix_source)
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
                && tars_core::prelude::is_prelude_update_source(source)
            {
                let section = source
                    .strip_prefix(tars_core::prelude::PRELUDE_UPDATE_PREFIX)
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
                && block.meta().source.as_deref() == Some(tars_core::skills::SKILL_SOURCE)
                && matches!(
                    block.content(),
                    BlockContent::Message {
                        role: causa::kernel::Role::User,
                        ..
                    }
                )
            {
                let notice = match tars_core::skills::skill_block_name(block) {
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
                    == Some(tars_core::events::TASK_NOTIFICATION_SOURCE)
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
                    .is_some_and(tars_core::is_system_reminder_source)
                && let BlockContent::Message { parts, .. } = block.content()
            {
                let mut raw = String::new();
                for part in parts {
                    if let ContentPart::Text(value) = part {
                        raw.push_str(&value.0);
                    }
                }
                let kinds = tars_core::reminder::extract_reminder_kinds(&raw);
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
                block.meta().source.as_deref() == Some(tars_core::compact::SUMMARY_SOURCE);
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
                Some(source) if tars_core::prelude::is_prelude_prefix_source(source) => {
                    let section = source
                        .strip_prefix(tars_core::prelude::PRELUDE_SOURCE_PREFIX)
                        .unwrap_or(source);
                    let header =
                        format!("● Host instructions ({})", prelude_section_label(section));
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                Some(source) if tars_core::prelude::is_prelude_update_source(source) => {
                    let section = source
                        .strip_prefix(tars_core::prelude::PRELUDE_UPDATE_PREFIX)
                        .unwrap_or(source);
                    let header = format!(
                        "● Updated instructions ({})",
                        prelude_section_label(section)
                    );
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                Some(source) if source == tars_core::skills::SKILL_SOURCE => {
                    let header = if let Some(name) = tars_core::skills::skill_block_name(block) {
                        format!("● Skill ({name})")
                    } else {
                        "● Skill".to_owned()
                    };
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                Some(source) if source == tars_core::events::TASK_NOTIFICATION_SOURCE => {
                    let header = format!("● Task notification · {source}");
                    text.push_str(&header);
                    text.push('\n');
                    segments.push(TranscriptSegment::RoleHeader(display(&header)));
                }
                Some(source) if tars_core::is_system_reminder_source(source) => {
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
        let text = tars_core::permission::escape_untrusted_text(&text).replace('\t', "    ");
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

fn record_tool_call_detail(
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

fn record_tool_result_detail(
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

fn push_tool_card(text: &mut String, segments: &mut Vec<TranscriptSegment>, card: ToolCardData) {
    for line in card.plain_lines() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&line);
    }
    text.push_str("\n\n");
    segments.push(TranscriptSegment::ToolCard(card));
}

fn arg_str(args: Option<&serde_json::Value>, key: &str) -> Option<String> {
    args.and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(display_single_line)
        .filter(|s| !s.trim().is_empty())
}

fn arg_u64(args: Option<&serde_json::Value>, key: &str) -> Option<u64> {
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

fn summarize_tool_result(
    tool_name: Option<&str>,
    result: &causa::kernel::ToolResultPayload,
) -> (ToolCardTone, &'static str, Option<String>, Option<String>) {
    use crate::render::theme;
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

fn count_diff_changes(diff: &str) -> (usize, usize) {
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

fn build_tool_card(
    call_block_id: Option<BlockId>,
    call: Option<&causa::kernel::ToolCallPayload>,
    result: Option<&causa::kernel::ToolResultPayload>,
) -> ToolCardData {
    use crate::render::theme;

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

fn tool_result_summary(content: &serde_json::Value) -> String {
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

pub(crate) fn display(value: &str) -> String {
    tars_core::permission::escape_untrusted_text(value).replace('\t', "    ")
}

/// Escape untrusted text and collapse line breaks into spaces for single-line headers/labels.
pub(crate) fn display_single_line(value: &str) -> String {
    display(value).replace('\n', " ")
}

fn short_media_reference(raw: &str) -> String {
    let clean = display_single_line(raw);
    if clean.starts_with("data:") {
        return "data:<redacted>".to_owned();
    }
    if let Some(hex) = raw.strip_prefix(tars_core::media::MEDIA_REF_PREFIX) {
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

fn summary(value: &str) -> String {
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

/// Structural builder for `/tools` detail items so line indices in [`ToolDetailMeta`]
/// match the formatted item text 1:1 without string-prefix heuristics.
pub(crate) struct ToolDetailBuilder {
    text: String,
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

fn extract_diff_target(value: &serde_json::Value) -> Option<(Option<&str>, &str)> {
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

fn format_tool_result_payload(result: &causa::kernel::ToolResultPayload) -> FormattedToolJson {
    match serde_json::to_value(result) {
        Ok(value) => format_tool_output_json(&value),
        Err(_) => FormattedToolJson {
            text: display(&serde_json::to_string_pretty(result).unwrap_or_default()),
            diff_header_line: None,
            diff_lines: None,
        },
    }
}

fn format_material_repair_notices(raw: &str) -> Vec<String> {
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

fn format_task_notifications_compact(raw: &str) -> Vec<String> {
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
    theme: &crate::render::theme::Theme,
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

/// Render an [`InfoKind`](crate::app::InfoKind) panel body at `width` so
/// drawing and scroll-bound calculations stay 1:1.
pub(crate) fn info_panel_lines(
    kind: &crate::app::InfoKind,
    lines: &[String],
    width: u16,
    theme: &crate::render::theme::Theme,
) -> Vec<Line<'static>> {
    match kind {
        crate::app::InfoKind::Plain => detail_rows(lines, width)
            .map(|row| Line::from(row.to_owned()))
            .collect(),
        crate::app::InfoKind::Markdown => {
            crate::markdown::render_markdown(&lines.join("\n"), width, theme)
        }
        crate::app::InfoKind::Tools(meta) => tools_detail_lines(lines, meta, width, theme),
    }
}

/// Exact row count for an [`InfoKind`](crate::app::InfoKind) panel at `width`.
pub(crate) fn info_panel_row_count(
    kind: &crate::app::InfoKind,
    lines: &[String],
    width: u16,
    theme: &crate::render::theme::Theme,
) -> usize {
    match kind {
        crate::app::InfoKind::Plain => detail_rows(lines, width).count(),
        crate::app::InfoKind::Markdown | crate::app::InfoKind::Tools(_) => {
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
    theme: &crate::render::theme::Theme,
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
    theme: &crate::render::theme::Theme,
) -> usize {
    shortcuts_panel_lines(lines, width, theme).len()
}

pub(crate) struct Rows {
    pub transcript: Arc<Transcript>,
    pub width: u16,
    pub theme: crate::render::theme::Theme,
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
    pub fn wrap(
        transcript: Arc<Transcript>,
        width: u16,
        theme: &crate::render::theme::Theme,
    ) -> Self {
        Self::wrap_with_thinking(transcript, width, theme, &ThinkingState::default())
    }

    /// Wrap with the conversation's thinking disclosure state: collapsed blocks
    /// occupy one header row, expanded blocks show at most [`MAX_THINKING_ROWS`]
    /// body rows and scroll inside that bounded window.
    pub fn wrap_with_thinking(
        transcript: Arc<Transcript>,
        width: u16,
        theme: &crate::render::theme::Theme,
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
    theme: &crate::render::theme::Theme,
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

pub(crate) fn format_worked_divider_line(
    elapsed: std::time::Duration,
    theme: &crate::render::theme::Theme,
) -> Line<'static> {
    Line::styled(
        format!("─ Worked for {:.1}s ─", elapsed.as_secs_f64()),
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
fn wrap_thinking(
    item: &ThinkingSegment,
    max_width: usize,
    theme: &crate::render::theme::Theme,
    thinking: &ThinkingState,
    next_is_episode_child: bool,
    out: &mut Vec<Line<'static>>,
    totals: &mut std::collections::HashMap<BlockId, usize>,
) -> (usize, usize) {
    let glyph = crate::render::theme::THINKING_GLYPH;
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
    theme: &crate::render::theme::Theme,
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
        format!("  {}", crate::render::theme::RAIL_PREFIX)
    } else {
        crate::render::theme::RAIL_PREFIX.to_owned()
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

fn is_blank_line(line: &Line<'_>) -> bool {
    line.spans.is_empty() || line.spans.iter().all(|s| s.content.is_empty())
}

fn push_blank_separator(lines: &mut Vec<Line<'static>>) {
    if !lines.is_empty() && !lines.last().is_some_and(is_blank_line) {
        lines.push(Line::default());
    }
}

struct EpisodeOrganizeMeta {
    merged_thinking_bodies: Vec<(BlockId, Vec<String>)>,
    closed_episode_tools: Vec<(BlockId, Vec<BlockId>)>,
    tail_episode_seg_start: Option<usize>,
    tail_episode_raw_tools: Vec<ToolCardData>,
}

/// Group unspoken assistant working sequences (`Thinking` + `ToolCard` runs before
/// spoken output or boundary) into coherent Working Episodes: merged thinking at top,
/// indented tools underneath with contiguous rail-free successes folded across
/// thinking boundaries, and an `EpisodeWorked` closure divider before spoken reply.
fn organize_working_episodes(segments: &mut Vec<TranscriptSegment>) -> EpisodeOrganizeMeta {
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

fn merge_episode_thinkings(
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

/// Fold each contiguous batch of successful, rail-free tool cards into one
/// activity sentence. Failures, warnings, unpaired calls, and cards with inline
/// diffs/media stay as cards so problems and diffs remain visible.
fn push_folded_tools(cards: &[ToolCardData], indented: bool, out: &mut Vec<TranscriptSegment>) {
    let mut index = 0;
    while index < cards.len() {
        if cards[index].tone == ToolCardTone::Ok && cards[index].rail_lines.is_empty() {
            let mut end = index + 1;
            while end < cards.len()
                && cards[end].tone == ToolCardTone::Ok
                && cards[end].rail_lines.is_empty()
            {
                end += 1;
            }
            if end - index >= 2 {
                out.push(TranscriptSegment::Activity(ToolActivity::from_cards(
                    &cards[index..end],
                    indented,
                )));
                index = end;
                continue;
            }
        }
        let mut card = cards[index].clone();
        card.indented = indented;
        out.push(TranscriptSegment::ToolCard(card));
        index += 1;
    }
}

fn wrap_activity(
    activity: &ToolActivity,
    max_width: usize,
    theme: &crate::render::theme::Theme,
    out: &mut Vec<Line<'static>>,
) {
    wrap_activity_parts(&activity.parts, activity.indented, max_width, theme, out);
}

pub(crate) fn wrap_activity_parts(
    parts: &[ActivityPart],
    indented: bool,
    max_width: usize,
    theme: &crate::render::theme::Theme,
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

/// Render one user turn as a full-width filled block.
///
/// Every row is padded with the `surface` background out to `width`, so the
/// paragraph renderer paints a continuous block without a separate background
/// pass. The first physical line carries an accent `›` gutter; wrapped
/// continuations keep the same two-column gutter.
fn wrap_user_turn(
    body: &str,
    width: usize,
    theme: &crate::render::theme::Theme,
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

fn wrap_plain_body(body: &str, max_width: usize, out: &mut Vec<Line<'static>>) {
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

fn wrap_legacy_text(
    text: &str,
    width: u16,
    theme: &crate::render::theme::Theme,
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

fn legacy_conversation_style(text: &str, theme: &crate::render::theme::Theme) -> Style {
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

#[cfg(test)]
mod tests {
    use super::{
        MAX_THINKING_ROWS, RowHit, Rows, ThinkingKind, ThinkingSegment, ThinkingState, Transcript,
        TranscriptSegment,
    };
    use causa::kernel::{BlockContent, ContentPart, Context, ContextBlock, Role};
    use std::sync::Arc;

    #[test]
    fn untrusted_text_escapes_controls_bidi_and_separators_but_keeps_unicode() {
        let raw = "中文 😀\nline\u{202e}\u{2066}\u{2028}\ttabbed";
        let context = Context::from_blocks(vec![ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::Assistant, raw),
            Default::default(),
        )])
        .unwrap();
        let transcript = Transcript::from_materials(&context, &[]);
        assert!(transcript.text.contains("中文 😀"));
        assert!(transcript.text.contains('\n'));
        assert!(transcript.text.contains("\\u{202e}"));
        assert!(transcript.text.contains("\\u{2066}"));
        assert!(transcript.text.contains("\\u{2028}"));
        assert!(!transcript.text.contains('\u{202e}'));
        assert!(!transcript.text.contains('\u{2066}'));
        assert!(!transcript.text.contains('\u{2028}'));
        assert!(transcript.text.contains("    tabbed"));
    }

    #[test]
    fn tool_change_without_following_brief_is_not_part_of_history_run() {
        use causa::kernel::{BlockMeta, ContentPart, TextPayload, ToolChange, ToolDefinition};
        use tars_core::compact::{HistoryRecordEntry, HistoryTrigger, RewriteKind};

        let brief = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![ContentPart::Text(TextPayload::new("brief text"))],
            },
            BlockMeta::from_source(tars_core::compact::SUMMARY_SOURCE),
        );

        let uninserted_tool_change = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolChange(ToolChange::between(
                &[],
                &[ToolDefinition::new(
                    "custom_tool",
                    "description",
                    serde_json::json!({}),
                )],
            )),
            Default::default(),
        );

        let stripped_reply = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![ContentPart::Text(TextPayload::new("stripped reply text"))],
            },
            Default::default(),
        );

        let user_block = ContextBlock::text(
            causa::runtime::new_block_id(),
            Role::User,
            "tail user message",
        );

        let entry = HistoryRecordEntry {
            record_id: "0190a000-0000-7000-8000-000000000001".into(),
            created_at_ms: 1,
            trigger: HistoryTrigger::Auto,
            kind: RewriteKind::Summarize,
            removed_block_count: 2,
            inserted_block_ids: vec![brief.id(), stripped_reply.id()],
        };

        // Case 1: [brief, uninserted_tool_change, stripped_reply, user_block]
        // The uninserted ToolChange has NO brief following it in the run.
        // Rule: the run must end before it! So history_range is 0..1 (brief only).
        let context1 = Context::from_blocks(vec![
            brief.clone(),
            uninserted_tool_change.clone(),
            stripped_reply.clone(),
            user_block.clone(),
        ])
        .unwrap();
        let transcript1 = Transcript::from_materials(&context1, std::slice::from_ref(&entry));
        assert_eq!(transcript1.history_range, 0..1);
        assert!(transcript1.text.contains("stripped reply text"));
        assert!(transcript1.text.contains("tail user message"));

        // Case 2: [uninserted_tool_change, brief, stripped_reply, user_block]
        // The uninserted ToolChange DOES have a brief following it in the run.
        // Rule: it is part of the run! So history_range is 0..3.
        let context2 = Context::from_blocks(vec![
            uninserted_tool_change,
            brief,
            stripped_reply,
            user_block,
        ])
        .unwrap();
        let transcript2 = Transcript::from_materials(&context2, &[entry]);
        assert_eq!(transcript2.history_range, 0..3);
        assert!(!transcript2.text.contains("stripped reply text"));
        assert!(transcript2.text.contains("tail user message"));
    }

    #[test]
    fn from_materials_folds_prelude_prefix_updates_and_preserved_skills() {
        use causa::kernel::{BlockMeta, ToolChange, ToolDefinition};
        use tars_core::prelude::{
            PRELUDE_BASE_SOURCE, PRELUDE_ENV_SOURCE, PRELUDE_STATIC_CUSTOM_SOURCE,
            PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE,
        };

        let base = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::System, "BASE_CONTRACT_HIDDEN"),
            BlockMeta::from_source(PRELUDE_BASE_SOURCE),
        );
        let static_custom = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::System, "STATIC_CUSTOM_HIDDEN"),
            BlockMeta::from_source(PRELUDE_STATIC_CUSTOM_SOURCE),
        );
        let ws_inst = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<workspace_instructions>\nAGENTS_SECRET_LINE\n</workspace_instructions>",
            ),
            BlockMeta::from_source(PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE),
        );
        let tool_change = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolChange(ToolChange::between(
                &[],
                &[ToolDefinition::new(
                    "read_file",
                    "read",
                    serde_json::json!({}),
                )],
            )),
            Default::default(),
        );
        let env = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "<env>\nENV_BODY_HIDDEN\n</env>"),
            BlockMeta::from_source(PRELUDE_ENV_SOURCE),
        );
        let user_msg = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "hello model"),
            BlockMeta::from_source("user"),
        );
        let env_update = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<env updated=\"true\">\nENV_UPDATED_HIDDEN\n</env>",
            ),
            BlockMeta::from_source("tars:prelude:update:env"),
        );
        let preserved_skill = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<skill_content name=\"my-skill\" sha256=\"deadbeef\">\nSKILL_BODY_HIDDEN\n</skill_content>",
            ),
            BlockMeta::from_source(tars_core::skills::SKILL_SOURCE),
        );
        let assistant_msg = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::Assistant, "visible assistant reply"),
            BlockMeta::from_source("assistant"),
        );

        let context = Context::from_blocks(vec![
            base,
            static_custom,
            ws_inst,
            tool_change,
            env,
            user_msg,
            env_update,
            preserved_skill,
            assistant_msg,
        ])
        .unwrap();

        let transcript = Transcript::from_materials(&context, &[]);
        assert!(
            transcript.text.contains("● Loaded instructions: AGENTS.md"),
            "{}",
            transcript.text
        );
        assert!(
            transcript
                .text
                .contains("● Instructions updated: environment"),
            "{}",
            transcript.text
        );
        assert!(
            transcript.text.contains("● Skill loaded: my-skill"),
            "{}",
            transcript.text
        );
        assert!(transcript.text.contains("❯ You\nhello model"));
        assert!(transcript.text.contains("visible assistant reply"));

        for hidden in [
            "BASE_CONTRACT_HIDDEN",
            "STATIC_CUSTOM_HIDDEN",
            "AGENTS_SECRET_LINE",
            "ENV_BODY_HIDDEN",
            "ENV_UPDATED_HIDDEN",
            "SKILL_BODY_HIDDEN",
        ] {
            assert!(
                !transcript.text.contains(hidden),
                "unexpectedly leaked {hidden}: {}",
                transcript.text
            );
        }
    }

    #[test]
    fn from_materials_keeps_non_prelude_system_blocks_verbatim() {
        use causa::kernel::BlockMeta;

        let plain_sys = ContextBlock::text(
            causa::runtime::new_block_id(),
            Role::System,
            "CUSTOM_SYSTEM_PROMPT",
        );
        let labeled_sys = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::System, "LABELED_SYSTEM_PROMPT"),
            BlockMeta::from_source("system"),
        );
        let user = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "user prompt"),
            BlockMeta::from_source("user"),
        );

        let context = Context::from_blocks(vec![plain_sys, labeled_sys, user]).unwrap();
        let transcript = Transcript::from_materials(&context, &[]);
        assert!(transcript.text.contains("CUSTOM_SYSTEM_PROMPT"));
        assert!(transcript.text.contains("LABELED_SYSTEM_PROMPT"));
        assert!(!transcript.text.contains("Session prelude"));
    }

    #[test]
    fn from_history_blocks_keeps_prelude_updates_and_skills_expanded() {
        use causa::kernel::BlockMeta;
        use tars_core::prelude::PRELUDE_BASE_SOURCE;

        let base = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::System, "HISTORY_BASE_BODY"),
            BlockMeta::from_source(PRELUDE_BASE_SOURCE),
        );
        let update = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<workspace_instructions updated=\"true\">\nHISTORY_UPDATE_BODY\n</workspace_instructions>",
            ),
            BlockMeta::from_source("tars:prelude:update:workspace-instructions"),
        );
        let skill = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<skill_content name=\"hist-skill\" sha256=\"abc\">\nHISTORY_SKILL_BODY\n</skill_content>",
            ),
            BlockMeta::from_source(tars_core::skills::SKILL_SOURCE),
        );

        let transcript = Transcript::from_history_blocks(&[base, update, skill]);
        assert!(
            transcript
                .text
                .contains("● Host instructions (host contract)"),
            "{}",
            transcript.text
        );
        assert!(transcript.text.contains("HISTORY_BASE_BODY"));
        assert!(
            transcript
                .text
                .contains("● Updated instructions (AGENTS.md)"),
            "{}",
            transcript.text
        );
        assert!(transcript.text.contains("HISTORY_UPDATE_BODY"));
        assert!(
            transcript.text.contains("● Skill (hist-skill)"),
            "{}",
            transcript.text
        );
        assert!(transcript.text.contains("HISTORY_SKILL_BODY"));
        assert!(!transcript.text.contains("· folded"));
    }

    #[test]
    fn from_materials_compacts_task_notification_and_escapes_controls() {
        use causa::kernel::BlockMeta;

        let long_body = "x".repeat(300);
        let xml = format!(
            "<task-notification source=\"agent_operation\" id=\"7\" operation_id=\"op-12345\" agent_id=\"agent-2\" agent_name=\"bad\u{202e}\x1b[31magent\" status=\"completed\" priority=\"normal\">\n<summary>Finished\u{202e}\x1b[0m scan: {long_body}</summary>\n</task-notification>"
        );
        let block = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, &xml),
            BlockMeta::from_source(tars_core::events::TASK_NOTIFICATION_SOURCE),
        );
        let context = Context::from_blocks(vec![block]).unwrap();
        let compact = Transcript::from_materials(&context, &[]);

        assert!(
            compact.text.contains(
                "● Task notification · bad\\u{202e}\\x1b[31magent (completed) · op op-12345"
            ),
            "{}",
            compact.text
        );
        assert!(
            compact.text.contains("Finished\\u{202e}\\x1b[0m scan:"),
            "{}",
            compact.text
        );
        assert!(compact.text.contains('…'), "{}", compact.text);
        assert!(
            !compact.text.contains("<task-notification"),
            "raw XML envelope must be compacted: {}",
            compact.text
        );
        assert!(!compact.text.contains('\x1b'));
        assert!(!compact.text.contains('\u{202e}'));
    }

    #[test]
    fn from_history_blocks_keeps_task_notification_expanded() {
        use causa::kernel::BlockMeta;

        let xml = "<task-notification source=\"agent_operation\" id=\"9\" operation_id=\"op-9\" agent_id=\"a1\" agent_name=\"explore\" status=\"completed\" priority=\"normal\">\nfull archived body\n</task-notification>";
        let block = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, xml),
            BlockMeta::from_source(tars_core::events::TASK_NOTIFICATION_SOURCE),
        );
        let expanded = Transcript::from_history_blocks(&[block]);
        assert!(
            expanded
                .text
                .contains("● Task notification · tars:task-notification"),
            "{}",
            expanded.text
        );
        assert!(
            expanded.text.contains("full archived body"),
            "{}",
            expanded.text
        );
        assert!(
            expanded.text.contains("<task-notification"),
            "{}",
            expanded.text
        );
    }

    #[test]
    fn from_materials_compacts_malformed_task_notification_and_multiline_attrs() {
        use causa::kernel::BlockMeta;

        let malformed = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "plain fallback\nbody\x1b[31m"),
            BlockMeta::from_source(tars_core::events::TASK_NOTIFICATION_SOURCE),
        );
        let multiline_attr = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<task-notification agent_name=\"alpha\nbeta\" status=\"done\nnow\" operation_id=\"op\n1\">\n<summary>ok</summary>\n</task-notification>",
            ),
            BlockMeta::from_source(tars_core::events::TASK_NOTIFICATION_SOURCE),
        );
        let context = Context::from_blocks(vec![malformed, multiline_attr]).unwrap();
        let transcript = Transcript::from_materials(&context, &[]);

        assert!(
            transcript
                .text
                .contains("● Task notification\n  plain fallback body\\x1b[31m"),
            "{}",
            transcript.text
        );
        assert!(
            transcript
                .text
                .contains("● Task notification · alpha beta (done now) · op op 1\n  ok"),
            "{}",
            transcript.text
        );
    }

    #[test]
    fn from_materials_truncates_multibyte_utf8_task_notification_safely() {
        use causa::kernel::BlockMeta;

        let utf8_op = "操作-".repeat(12);
        let utf8_body = "中文测试内容🎉".repeat(30);
        let xml = format!(
            "<task-notification agent_name=\"测试代理\" status=\"completed\" operation_id=\"{utf8_op}\">\n{utf8_body}\n</task-notification>"
        );
        let block = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, &xml),
            BlockMeta::from_source(tars_core::events::TASK_NOTIFICATION_SOURCE),
        );
        let context = Context::from_blocks(vec![block]).unwrap();
        let transcript = Transcript::from_materials(&context, &[]);

        assert!(
            transcript
                .text
                .contains("● Task notification · 测试代理 (completed) · op "),
            "{}",
            transcript.text
        );
        assert!(transcript.text.contains('…'), "{}", transcript.text);
    }

    #[test]
    fn user_turn_block_fills_the_content_width_at_80_100_120_columns() {
        use super::Rows;
        use crate::render::theme::Theme;
        use causa::kernel::BlockMeta;
        use ratatui::{Terminal, backend::TestBackend, widgets::Paragraph};
        use std::sync::Arc;

        let user = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "hello TARS\nsecond line"),
            BlockMeta::from_source("user"),
        );
        let context = Context::from_blocks(vec![user]).unwrap();
        let transcript = Arc::new(Transcript::from_materials(&context, &[]));
        let theme = Theme::dark();

        for width in [80u16, 100, 120] {
            let rows = Rows::wrap(transcript.clone(), width, &theme);
            assert!(
                !rows
                    .lines
                    .iter()
                    .any(|l| l.spans.iter().any(|s| s.content == "❯ You")),
                "{width}-column block must not render a user header"
            );
            for line in &rows.lines {
                assert!(
                    line.width() <= usize::from(width),
                    "{width}-column row overflowed: {line:?}"
                );
            }

            let height = u16::try_from(rows.lines.len()).unwrap();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    frame.render_widget(Paragraph::new(rows.lines.clone()), frame.area());
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            for row in [0usize, 1] {
                for x in 0..usize::from(width) {
                    assert_eq!(
                        buffer.content()[row * usize::from(width) + x].bg,
                        theme.surface,
                        "{width}-column row {row} cell {x} is not filled"
                    );
                }
            }
        }
    }

    #[test]
    fn md05_segmented_isolation_parses_only_assistant_and_expanded_summary_bodies() {
        use super::{Rows, TranscriptSegment};
        use crate::render::theme::Theme;
        use causa::kernel::{
            BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
        };
        use ratatui::style::{Color, Modifier};
        use std::sync::Arc;
        let dark = Theme::dark();

        let md_payload =
            "# Heading\n\n**bold**\n\n```rust\nlet x = 1;\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |";
        let sys = ContextBlock::text(
            causa::runtime::new_block_id(),
            Role::System,
            "# System Heading\n**sys_bold**",
        );
        let user = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, md_payload),
            BlockMeta::from_source("user"),
        );
        let call_id = causa::runtime::new_block_id();
        let tool_call = ContextBlock::new(
            call_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "write_file",
                serde_json::json!({"path": "a.rs"}),
            )),
            Default::default(),
        );
        let tool_res = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "note": "# NotHeading **not_bold**"
                })),
            )),
            Default::default(),
        );
        let assistant = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::Assistant, md_payload),
            BlockMeta::from_source("assistant"),
        );

        let context =
            Context::from_blocks(vec![sys, user, tool_call, tool_res, assistant]).unwrap();
        let transcript = Arc::new(Transcript::from_materials(&context, &[]));

        // Only the assistant block produced MarkdownBody; everything else is PlainBody/headers.
        let md_count = transcript
            .segments
            .iter()
            .filter(|s| matches!(s, TranscriptSegment::MarkdownBody(_)))
            .count();
        assert_eq!(md_count, 1, "{:?}", transcript.segments);
        assert!(
            transcript
                .segments
                .contains(&TranscriptSegment::UserTurn(md_payload.to_owned()))
        );
        assert!(
            !transcript
                .segments
                .iter()
                .any(|s| matches!(s, TranscriptSegment::PlainBody(body) if body == md_payload))
        );

        let rows = Rows::wrap(transcript, 80, &crate::render::theme::Theme::dark());
        let all_row_text: Vec<String> =
            (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
        // User/System/Tool lines must retain literal `#`, `**`, and ```` ```rust ```` with default style.
        let sys_line_idx = all_row_text
            .iter()
            .position(|l| l == "# System Heading")
            .expect("system heading kept verbatim");
        assert!(
            rows.line(sys_line_idx)
                .unwrap()
                .spans
                .iter()
                .all(|s| s.style == ratatui::style::Style::default())
        );

        let user_heading_idx = all_row_text
            .iter()
            .position(|l| l.trim_end() == " › # Heading")
            .expect("user # Heading kept verbatim inside the turn block");
        let user_heading = rows.line(user_heading_idx).unwrap();
        assert!(
            user_heading
                .spans
                .iter()
                .all(|s| !s.style.add_modifier.contains(Modifier::BOLD)),
            "user # Heading must not be parsed as Markdown"
        );
        assert!(
            user_heading
                .spans
                .iter()
                .any(|s| s.style.bg == Some(dark.surface))
        );
        let user_bold_idx = all_row_text
            .iter()
            .position(|l| l.trim_end() == "   **bold**")
            .expect("user **bold** kept verbatim");
        assert!(
            rows.line(user_bold_idx)
                .unwrap()
                .spans
                .iter()
                .all(|s| !s.style.add_modifier.contains(Modifier::BOLD))
        );
        assert!(all_row_text.iter().any(|l| l.trim_end() == "   ```rust"));
        assert!(all_row_text.iter().any(|l| l.trim_end() == "   | A | B |"));

        // The user turn is a filled surface block with an accent gutter; neither the
        // user turn nor the assistant body renders a standalone marker row.
        let user_gutter = rows
            .lines
            .iter()
            .find(|l| l.spans.iter().any(|s| s.content == "› "))
            .unwrap();
        assert!(
            user_gutter
                .spans
                .iter()
                .any(|s| s.style.fg == Some(dark.accent))
        );
        assert!(
            user_gutter
                .spans
                .iter()
                .any(|s| s.style.bg == Some(dark.surface))
        );
        assert!(
            !rows
                .lines
                .iter()
                .any(|l| l.spans.iter().any(|s| s.content == "❯ You"))
        );
        assert!(
            !rows
                .lines
                .iter()
                .any(|l| l.spans.iter().any(|s| s.content == "● assistant"))
        );

        // Assistant Markdown heading/bold/code/table are rendered with rich styles.
        let asst_heading = rows
            .lines
            .iter()
            .find(|l| {
                l.spans.iter().any(|s| {
                    s.content.contains("Heading")
                        && s.style.fg == Some(dark.accent)
                        && s.style
                            .add_modifier
                            .contains(Modifier::BOLD | Modifier::UNDERLINED)
                })
            })
            .expect("assistant heading styled");
        assert!(!asst_heading.spans.iter().any(|s| s.content.contains('#')));

        assert!(rows.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "bold" && s.style.add_modifier.contains(Modifier::BOLD))
        }));
        assert!(rows.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "let" && s.style.fg == Some(Color::Magenta))
        }));
        assert!(all_row_text.iter().any(|l| l.contains('┌')));
    }

    #[test]
    fn md05_assistant_mixed_text_and_media_preserves_media_reference_cleanly() {
        use super::{Rows, TranscriptSegment};
        use causa::kernel::{BlockMeta, ContentPart, MediaRef, TextPayload};
        use ratatui::style::Modifier;
        use std::sync::Arc;

        let assistant = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![
                    ContentPart::Text(TextPayload::new("# Chart\n\nSee image:")),
                    ContentPart::Media(MediaRef::new("image/png", "img-1")),
                    ContentPart::Text(TextPayload::new("And **summary**.")),
                ],
            },
            BlockMeta::from_source("assistant"),
        );
        let context = Context::from_blocks(vec![assistant]).unwrap();
        let transcript = Arc::new(Transcript::from_materials(&context, &[]));
        assert!(transcript.text.contains("[media image/png (img-1)]"));
        assert_eq!(
            transcript.segments,
            vec![
                TranscriptSegment::AssistantHeader,
                TranscriptSegment::MarkdownBody("# Chart\n\nSee image:".into()),
                TranscriptSegment::PlainBody("[media image/png (img-1)]".into()),
                TranscriptSegment::MarkdownBody("And **summary**.".into()),
            ]
        );
        let rows = Rows::wrap(transcript, 80, &crate::render::theme::Theme::dark());
        let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
        assert!(row_texts.iter().any(|l| l == "Chart"));
        assert!(row_texts.iter().any(|l| l == "See image:"));
        assert!(row_texts.iter().any(|l| l == "[media image/png (img-1)]"));
        assert!(rows.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "summary" && s.style.add_modifier.contains(Modifier::BOLD))
        }));
    }

    #[test]
    fn md05_expanded_history_prelude_skill_task_notification_and_summary_isolation() {
        use super::{Rows, TranscriptSegment};
        use causa::kernel::BlockMeta;
        use ratatui::style::Modifier;
        use std::sync::Arc;

        let prelude = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::System, "# RawPrelude\n**not_bold_prelude**"),
            BlockMeta::from_source(tars_core::prelude::PRELUDE_BASE_SOURCE),
        );
        let skill = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<skill_content name=\"s1\" sha256=\"abc\"># RawSkill\n**not_bold_skill**</skill_content>",
            ),
            BlockMeta::from_source(tars_core::skills::SKILL_SOURCE),
        );
        let task_notif = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<task-notification agent_name=\"a1\" status=\"completed\"># RawTask\n**not_bold_task**</task-notification>",
            ),
            BlockMeta::from_source(tars_core::events::TASK_NOTIFICATION_SOURCE),
        );
        // Real compaction summary blocks use Role::User + SUMMARY_SOURCE, yet are
        // assistant-written Markdown briefs and must render as Markdown when expanded.
        let summary_block = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "## Expanded Brief\n\n- **Goal**: ship"),
            BlockMeta::from_source(tars_core::compact::SUMMARY_SOURCE),
        );

        let transcript = Arc::new(Transcript::from_history_blocks(&[
            prelude,
            skill,
            task_notif,
            summary_block,
        ]));
        let md_segments: Vec<&str> = transcript
            .segments
            .iter()
            .filter_map(|s| match s {
                TranscriptSegment::MarkdownBody(b) => Some(b.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(md_segments, vec!["## Expanded Brief\n\n- **Goal**: ship"]);

        let rows = Rows::wrap(transcript, 80, &crate::render::theme::Theme::dark());
        let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
        assert!(row_texts.iter().any(|l| l == "# RawPrelude"));
        assert!(row_texts.iter().any(|l| l == "**not_bold_prelude**"));
        assert!(row_texts.iter().any(|l| l.contains("# RawSkill")));
        assert!(row_texts.iter().any(|l| l.contains("# RawTask")));
        assert!(row_texts.iter().any(|l| l == "Expanded Brief"));
        assert!(rows.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "Goal" && s.style.add_modifier.contains(Modifier::BOLD))
        }));
    }

    #[test]
    fn md08_tool_result_diff_expansion_and_styling() {
        use super::tools_detail_lines;
        use crate::render::theme::Theme;
        use causa::kernel::{
            BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
        };
        use ratatui::style::{Color, Modifier};
        let dark = Theme::dark();

        let call_id = causa::runtime::new_block_id();
        let call = ContextBlock::new(
            call_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "edit_file",
                serde_json::json!({ "path": "src/lib.rs" }),
            )),
            BlockMeta::default(),
        );
        let res = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "path": "src/lib.rs",
                    "action": "updated",
                    "diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old_line\n+new_line\n context\n",
                })),
            )),
            BlockMeta::default(),
        );
        let ctx = Context::from_blocks(vec![call, res]).unwrap();
        let transcript = Transcript::from_materials(&ctx, &[]);
        assert_eq!(transcript.tool_details.len(), 2);
        let detail = &transcript.tool_details[1];
        assert!(detail.contains("Diff (src/lib.rs):"), "{detail}");
        assert!(detail.contains("+new_line"), "{detail}");
        assert!(!detail.contains("\\n+new_line"), "{detail}");

        let styled = tools_detail_lines(
            &transcript.tool_details,
            &transcript.tool_detail_meta,
            80,
            &dark,
        );
        assert!(styled.iter().any(|l| {
            l.spans.iter().any(|s| {
                s.content.starts_with("Declaration ")
                    && s.style.fg == Some(dark.accent)
                    && s.style.add_modifier.contains(Modifier::BOLD)
            })
        }));
        assert!(styled.iter().any(|l| {
            l.spans.iter().any(|s| {
                s.content.starts_with("Result for ")
                    && s.style.fg == Some(dark.accent)
                    && s.style.add_modifier.contains(Modifier::BOLD)
            })
        }));
        assert!(styled.iter().any(|l| {
            l.spans.iter().any(|s| {
                s.content == "Diff (src/lib.rs):"
                    && s.style.fg == Some(Color::Cyan)
                    && s.style.add_modifier.contains(Modifier::BOLD)
            })
        }));
        assert!(styled.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "--- a/src/lib.rs" && s.style.fg == Some(dark.muted))
        }));
        assert!(styled.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "@@ -1,2 +1,2 @@" && s.style.fg == Some(Color::Cyan))
        }));
        assert!(styled.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "-old_line" && s.style.fg == Some(Color::Red))
        }));
        assert!(styled.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "+new_line" && s.style.fg == Some(Color::Green))
        }));
    }

    #[test]
    fn mm08_transcript_and_history_view_render_media_badges_and_sanitize_controls() {
        use super::Rows;
        use crate::app::history::HistoryView;
        use causa::kernel::{
            BlockMeta, ContentPart, MediaRef, TextPayload, ToolCallPayload, ToolOutput,
            ToolResultPayload, ToolResultStatus,
        };
        use std::collections::HashSet;
        use std::sync::Arc;
        use tars_core::compact::{
            HistoryRecord, HistoryRecordEntry, HistoryTrigger, RangeReplacement, RewriteKind,
        };

        let valid_sha = "a".repeat(64);
        let valid_ref = format!("{}{valid_sha}", tars_core::media::MEDIA_REF_PREFIX);

        let user_text_and_img = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![
                    ContentPart::Text(TextPayload::new("inspect this")),
                    ContentPart::Media(
                        MediaRef::new("image/png", &valid_ref).with_name("shot.png"),
                    ),
                ],
            },
            BlockMeta::from_source("user"),
        );
        let user_image_only = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![ContentPart::Media(
                    MediaRef::new(
                        "image/jpeg\x1b[31m\nspoof",
                        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==",
                    )
                    .with_name("bad\u{202e}\x1b[2J\r\nname.jpg"),
                )],
            },
            BlockMeta::from_source("user"),
        );

        let call_id = causa::runtime::new_block_id();
        let tool_call = ContextBlock::new(
            call_id,
            BlockContent::ToolCall(ToolCallPayload::new("mcp_shot", serde_json::json!({}))),
            BlockMeta::default(),
        );
        let tool_res = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(
                ToolResultPayload::new(
                    call_id,
                    ToolResultStatus::Succeeded,
                    ToolOutput::new(serde_json::json!({ "ok": true })),
                )
                .with_media(vec![
                    MediaRef::new(
                        "image/webp",
                        "artifact:01933b4c-7f12-7000-8000-000000000001",
                    )
                    .with_name("mcp\x1b[33m\nsnap.webp"),
                ]),
            ),
            BlockMeta::default(),
        );

        let context = Context::from_blocks(vec![
            user_text_and_img.clone(),
            user_image_only.clone(),
            tool_call.clone(),
            tool_res.clone(),
        ])
        .unwrap();
        let transcript = Arc::new(Transcript::from_materials(&context, &[]));
        assert!(
            transcript
                .text
                .contains("inspect this\n[media image/png shot.png (media:sha256:aaaaaaaaaaaa…)]"),
            "{}",
            transcript.text
        );
        assert!(
            transcript
                .text
                .contains("[media image/jpeg\\x1b[31m spoof bad\\u{202e}\\x1b[2J\\r name.jpg (data:<redacted>)]"),
            "{}",
            transcript.text
        );
        assert!(
            transcript.text.contains(
                "[media image/webp mcp\\x1b[33m snap.webp (artifact:01933b4c-7f12-7000-8000-000000000001)]"
            ),
            "{}",
            transcript.text
        );
        assert!(!transcript.text.contains('\x1b'));
        assert!(!transcript.text.contains('\r'));
        assert!(!transcript.text.contains('\u{202e}'));
        assert!(!transcript.text.contains("iVBORw0KGgo"));

        let rows = Rows::wrap(transcript, 100, &crate::render::theme::Theme::dark());
        let joined: String = (0..rows.len())
            .map(|i| rows.row_text(i).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("[media image/png shot.png (media:sha256:aaaaaaaaaaaa…)]"));
        assert!(joined.contains("data:<redacted>"));
        assert!(joined.contains("artifact:01933b4c-7f12-7000-8000-000000000001"));

        // Verify HistoryView expansion renders the exact same sanitized badges for archived media.
        let brief = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "summary brief"),
            BlockMeta::from_source(tars_core::compact::SUMMARY_SOURCE),
        );
        let rec_id = "0190a000-0000-7000-8000-000000000099".to_owned();
        let record = HistoryRecord {
            format: "tars-history-v1.2".into(),
            conversation_id: "conv".into(),
            record_id: rec_id.clone(),
            created_at_ms: 1,
            trigger: HistoryTrigger::Manual,
            kind: RewriteKind::Summarize,
            estimate_before: 1000,
            estimate_after: 100,
            replacements: vec![RangeReplacement {
                range: 0..4,
                originals: vec![user_text_and_img, user_image_only, tool_call, tool_res],
                inserted_ids: vec![brief.id()],
            }],
        };
        let index = vec![HistoryRecordEntry {
            record_id: rec_id,
            created_at_ms: 1,
            trigger: HistoryTrigger::Manual,
            kind: RewriteKind::Summarize,
            removed_block_count: 4,
            inserted_block_ids: vec![brief.id()],
        }];
        let mut history_view = HistoryView::new();
        history_view.refresh(index, vec![brief], &HashSet::new(), &[Arc::new(record)]);
        let archived = history_view.display().unwrap();
        assert!(
            archived
                .text
                .contains("[media image/png shot.png (media:sha256:aaaaaaaaaaaa…)]"),
            "{}",
            archived.text
        );
        assert!(
            archived.text.contains(
                "[media image/webp mcp\\x1b[33m snap.webp (artifact:01933b4c-7f12-7000-8000-000000000001)]"
            ),
            "{}",
            archived.text
        );
        assert!(!archived.text.contains('\x1b'));
        assert!(!archived.text.contains("iVBORw0KGgo"));
    }

    #[test]
    fn cc04_batched_tool_pairing_orders_cards_without_uuids_and_preserves_full_tools_panel() {
        use super::{Rows, TranscriptSegment};
        use crate::render::theme;
        use causa::kernel::{
            BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
        };
        use ratatui::style::Modifier;
        use std::sync::Arc;

        let call_a_id = causa::runtime::new_block_id();
        let call_b_id = causa::runtime::new_block_id();
        let unpaired_id = causa::runtime::new_block_id();
        let orphan_call_id = causa::runtime::new_block_id();

        let call_a = ContextBlock::new(
            call_a_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path": "src/lib.rs", "start_line": 10, "max_lines": 20}),
            )),
            BlockMeta::default(),
        );
        let call_b = ContextBlock::new(
            call_b_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "run_command",
                serde_json::json!({"command": "cargo test --bad"}),
            )),
            BlockMeta::default(),
        );
        let res_a = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_a_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "path": "src/lib.rs",
                    "start_line": 10,
                    "end_line": 29,
                    "text": "line 10\nline 11\n",
                })),
            )),
            BlockMeta::default(),
        );
        let res_b = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_b_id,
                ToolResultStatus::Failed,
                ToolOutput::new(serde_json::json!({
                    "exit_code": 2,
                    "error": "unknown flag --bad",
                })),
            )),
            BlockMeta::default(),
        );
        let unpaired_call = ContextBlock::new(
            unpaired_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "write_file",
                serde_json::json!({"path": "unpaired.rs", "content": "fn main() {}"}),
            )),
            BlockMeta::default(),
        );
        let orphan_res = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                orphan_call_id,
                ToolResultStatus::UnknownOutcome,
                ToolOutput::new(serde_json::json!({"path": "orphan.txt"})),
            )),
            BlockMeta::default(),
        );

        let context = Context::from_blocks(vec![
            orphan_res,
            call_a,
            call_b,
            res_a,
            res_b,
            unpaired_call,
        ])
        .unwrap();
        let transcript = Arc::new(Transcript::from_materials(&context, &[]));

        // Main transcript must contain zero raw UUIDs.
        for id in [orphan_call_id, call_a_id, call_b_id, unpaired_id] {
            assert!(
                !transcript.text.contains(&id.0.to_string()),
                "UUID {} leaked into transcript.text: {}",
                id.0,
                transcript.text
            );
        }

        // `/tools` details keep all 6 blocks in exact order with full UUIDs.
        assert_eq!(transcript.tool_details.len(), 6);
        assert!(transcript.tool_details[0].contains(&orphan_call_id.0.to_string()));
        assert!(transcript.tool_details[1].contains(&call_a_id.0.to_string()));
        assert!(transcript.tool_details[2].contains(&call_b_id.0.to_string()));
        assert!(transcript.tool_details[3].contains(&call_a_id.0.to_string()));
        assert!(transcript.tool_details[4].contains(&call_b_id.0.to_string()));
        assert!(transcript.tool_details[5].contains(&unpaired_id.0.to_string()));

        // Batched pairing emits exactly 4 ToolCard segments in call order (plus leading orphan).
        let cards: Vec<_> = transcript
            .segments
            .iter()
            .filter_map(|s| match s {
                TranscriptSegment::ToolCard(card) => Some(card),
                _ => None,
            })
            .collect();
        assert_eq!(cards.len(), 4);
        assert_eq!(cards[0].title, "Result");
        assert_eq!(cards[1].title, "Read");
        assert_eq!(cards[2].title, "Bash");
        assert_eq!(cards[3].title, "Write");

        let dark = theme::Theme::dark();
        let rows = Rows::wrap(transcript.clone(), 100, &dark);
        let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
        assert!(
            row_texts
                .iter()
                .any(|l| l == "▸ Read  src/lib.rs:10-29 · 2 lines"),
            "{row_texts:?}"
        );
        assert!(
            row_texts
                .iter()
                .any(|l| l == "✗ Bash  cargo test --bad · exit 2 · failed"),
            "{row_texts:?}"
        );
        assert!(
            row_texts
                .iter()
                .any(|l| l == "  │ Error: unknown flag --bad"),
            "{row_texts:?}"
        );
        assert!(
            row_texts.iter().any(|l| l == "○ Write  unpaired.rs"),
            "{row_texts:?}"
        );
        assert!(
            row_texts
                .iter()
                .any(|l| l == "  │ Interrupted before completion"),
            "{row_texts:?}"
        );
        assert!(
            row_texts
                .iter()
                .any(|l| l == "? Result  orphan.txt · Execution result unknown"),
            "{row_texts:?}"
        );

        // Verify glyph & rail styling in Rows.
        assert!(rows.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "▸ " && s.style.fg == Some(dark.ok))
                && l.spans
                    .iter()
                    .any(|s| s.content == "Read" && s.style.add_modifier.contains(Modifier::BOLD))
        }));
        assert!(rows.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "✗ " && s.style.fg == Some(dark.err))
        }));
        assert!(rows.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == "○ " && s.style.fg == Some(dark.warn))
        }));
        assert!(rows.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content == theme::RAIL_PREFIX && s.style.fg == Some(dark.muted))
        }));
    }

    #[test]
    fn successful_tool_batch_folds_into_one_activity_sentence() {
        use super::{Rows, ToolCardTone, TranscriptSegment};
        use crate::render::theme;
        use causa::kernel::{
            BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
        };
        use std::sync::Arc;

        let read_a = causa::runtime::new_block_id();
        let read_b = causa::runtime::new_block_id();
        let find = causa::runtime::new_block_id();
        let failed = causa::runtime::new_block_id();
        let blocks = vec![
            ContextBlock::new(
                read_a,
                BlockContent::ToolCall(ToolCallPayload::new(
                    "read_file",
                    serde_json::json!({"path": "src/a.rs"}),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                read_b,
                BlockContent::ToolCall(ToolCallPayload::new(
                    "read_file",
                    serde_json::json!({"path": "src/b.rs"}),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                find,
                BlockContent::ToolCall(ToolCallPayload::new(
                    "find_files",
                    serde_json::json!({"pattern": "*.rs"}),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                failed,
                BlockContent::ToolCall(ToolCallPayload::new(
                    "run_command",
                    serde_json::json!({"command": "false"}),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    read_a,
                    ToolResultStatus::Succeeded,
                    ToolOutput::new(serde_json::json!({"path": "src/a.rs", "text": "a\n"})),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    read_b,
                    ToolResultStatus::Succeeded,
                    ToolOutput::new(serde_json::json!({"path": "src/b.rs", "text": "b\n"})),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    find,
                    ToolResultStatus::Succeeded,
                    ToolOutput::new(serde_json::json!({"files": ["src/a.rs", "src/b.rs"]})),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    failed,
                    ToolResultStatus::Failed,
                    ToolOutput::new(serde_json::json!({"exit_code": 1})),
                )),
                BlockMeta::default(),
            ),
        ];
        let context = Context::from_blocks(blocks).unwrap();
        let transcript = Arc::new(Transcript::from_materials(&context, &[]));

        let activity = transcript
            .segments
            .iter()
            .find_map(|segment| match segment {
                TranscriptSegment::Activity(activity) => Some(activity),
                _ => None,
            })
            .expect("successful batch folds into one activity");
        assert_eq!(activity.parts.len(), 2, "{activity:?}");
        assert_eq!(activity.parts[0].verb, "Explored");
        assert_eq!(activity.parts[0].count, 2);
        assert_eq!(activity.parts[0].noun, "files");
        assert_eq!(activity.parts[1].verb, "Searched");
        assert_eq!(activity.parts[1].count, 1);
        assert_eq!(activity.parts[1].noun, "search");

        // A failed call in the same batch stays a card; only successes fold.
        assert!(transcript.segments.iter().any(
            |segment| matches!(segment, TranscriptSegment::ToolCard(card) if card.tone == ToolCardTone::Err)
        ));
        // The plain-text projection keeps per-call detail for copy/export.
        assert!(transcript.text.contains("▸ Read  src/a.rs"));
        assert!(transcript.text.contains("▸ Find  *.rs"));

        let dark = theme::Theme::dark();
        let rows = Rows::wrap(transcript, 80, &dark);
        let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
        assert!(
            row_texts
                .iter()
                .any(|line| line == "◆ Explored 2 files, 1 search"),
            "{row_texts:?}"
        );
        let line = rows
            .lines
            .iter()
            .find(|line| line.spans.iter().any(|span| span.content == "Explored"))
            .unwrap();
        assert!(
            line.spans
                .iter()
                .any(|span| span.content == "◆ " && span.style.fg == Some(dark.accent))
        );
        assert!(
            line.spans
                .iter()
                .any(|span| span.content == "Explored" && span.style.fg == Some(dark.primary))
        );
        assert!(
            line.spans
                .iter()
                .any(|span| span.content.contains("files") && span.style.fg == Some(dark.muted))
        );
    }

    #[test]
    fn cc05_inline_diff_paths_truncation_sanitization_and_zero_disk_reads() {
        use super::{MAX_INLINE_DIFF_LINES, Rows};
        use crate::render::theme;
        use causa::kernel::{
            BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
        };
        use std::sync::Arc;

        // Path 1: explicit `"diff"` with ANSI/BiDi/tab controls in path & diff lines.
        let c1 = causa::runtime::new_block_id();
        let call_1 = ContextBlock::new(
            c1,
            BlockContent::ToolCall(ToolCallPayload::new(
                "edit_file",
                serde_json::json!({"path": "src/evil\x1b[31m\u{202e}.rs"}),
            )),
            BlockMeta::default(),
        );
        let res_1 = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                c1,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "path": "src/evil\x1b[31m\u{202e}.rs",
                    "lines_added": 1,
                    "lines_removed": 1,
                    "diff": "@@ -1,3 +1,3 @@\n context\tline\n-old\x1b[31m\n+new\u{202e}\n",
                })),
            )),
            BlockMeta::default(),
        );

        // Path 2: `edit_file` without `"diff"` field -> synthesized from `edits`.
        let c2 = causa::runtime::new_block_id();
        let call_2 = ContextBlock::new(
            c2,
            BlockContent::ToolCall(ToolCallPayload::new(
                "edit_file",
                serde_json::json!({
                    "path": "/nonexistent/synth.rs",
                    "edits": [{
                        "old_text": "ctx1\nctx2\nctx3\nold_val\nctx4",
                        "new_text": "ctx1\nctx2\nctx3\nnew_val\nctx4",
                    }]
                }),
            )),
            BlockMeta::default(),
        );
        let res_2 = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                c2,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "path": "/nonexistent/synth.rs",
                    "action": "updated",
                    "lines_added": 1,
                    "lines_removed": 1,
                })),
            )),
            BlockMeta::default(),
        );

        // Path 3: `write_file` `created` with > MAX_INLINE_DIFF_LINES (16 lines -> 12 + notice).
        let c3 = causa::runtime::new_block_id();
        let created_body = (1..=16)
            .map(|i| format!("line_{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let call_3 = ContextBlock::new(
            c3,
            BlockContent::ToolCall(ToolCallPayload::new(
                "write_file",
                serde_json::json!({"path": "/nonexistent/new_file.rs", "content": created_body}),
            )),
            BlockMeta::default(),
        );
        let res_3 = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                c3,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "path": "/nonexistent/new_file.rs",
                    "action": "created",
                    "lines_added": 16,
                    "lines_removed": 0,
                })),
            )),
            BlockMeta::default(),
        );

        // Counterexample: `write_file` `updated` without `"diff"` never touches disk and emits no fake diff.
        let c4 = causa::runtime::new_block_id();
        let call_4 = ContextBlock::new(
            c4,
            BlockContent::ToolCall(ToolCallPayload::new(
                "write_file",
                serde_json::json!({"path": "/nonexistent/never_read.rs", "content": "overwritten"}),
            )),
            BlockMeta::default(),
        );
        let res_4 = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                c4,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "path": "/nonexistent/never_read.rs",
                    "action": "updated",
                    "lines_added": 2,
                    "lines_removed": 1,
                })),
            )),
            BlockMeta::default(),
        );

        let context = Context::from_blocks(vec![
            call_1, res_1, call_2, res_2, call_3, res_3, call_4, res_4,
        ])
        .unwrap();
        let transcript = Arc::new(Transcript::from_materials(&context, &[]));
        assert!(!transcript.text.contains('\x1b'));
        assert!(!transcript.text.contains('\u{202e}'));
        assert!(!transcript.text.contains('\t'));

        let dark = theme::Theme::dark();
        let rows = Rows::wrap(transcript, 120, &dark);
        let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();

        // Path 1 escaping + highlighting order: prefix is MUTED, @@ is ACCENT, context is MUTED, - is ERR, + is OK.
        assert!(
            row_texts.iter().any(|l| l == "  │  context    line"),
            "{row_texts:?}"
        );
        assert!(
            row_texts.iter().any(|l| l == "  │ -old\\x1b[31m"),
            "{row_texts:?}"
        );
        assert!(
            row_texts.iter().any(|l| l == "  │ +new\\u{202e}"),
            "{row_texts:?}"
        );
        let hunk_row = rows
            .lines
            .iter()
            .find(|l| l.spans.iter().any(|s| s.content == "@@ -1,3 +1,3 @@"))
            .expect("hunk row");
        assert_eq!(hunk_row.spans[0].content, theme::RAIL_PREFIX);
        assert_eq!(hunk_row.spans[0].style.fg, Some(dark.muted));
        assert_eq!(hunk_row.spans[1].style.fg, Some(dark.accent));

        let (ctx_row, _) = rows
            .lines
            .iter()
            .zip(&row_texts)
            .find(|(_, text)| *text == "  │  context    line")
            .expect("context row");
        assert_eq!(ctx_row.spans[0].style.fg, Some(dark.muted));
        assert!(
            ctx_row.spans[1..]
                .iter()
                .all(|s| s.style.fg == Some(dark.muted))
        );

        let minus_row = rows
            .lines
            .iter()
            .find(|l| l.spans.iter().any(|s| s.content == "-old\\x1b[31m"))
            .expect("minus row");
        assert_eq!(minus_row.spans[1].style.fg, Some(dark.err));

        let plus_row = rows
            .lines
            .iter()
            .find(|l| l.spans.iter().any(|s| s.content == "+new\\u{202e}"))
            .expect("plus row");
        assert_eq!(plus_row.spans[1].style.fg, Some(dark.ok));

        // Path 2 synthesized diff keeps max 2 leading context lines (`ctx2`, `ctx3`, not `ctx1`).
        assert!(
            !row_texts.iter().any(|l| l.contains("ctx1")),
            "{row_texts:?}"
        );
        assert!(
            row_texts.iter().any(|l| l == "  │ -old_val"),
            "{row_texts:?}"
        );
        assert!(
            row_texts.iter().any(|l| l == "  │ +new_val"),
            "{row_texts:?}"
        );

        // Path 3 caps at MAX_INLINE_DIFF_LINES (12) and appends overflow notice.
        assert_eq!(MAX_INLINE_DIFF_LINES, 12);
        assert!(
            row_texts.iter().any(|l| l == "  │ +line_12"),
            "{row_texts:?}"
        );
        assert!(
            !row_texts.iter().any(|l| l == "  │ +line_13"),
            "{row_texts:?}"
        );
        assert!(
            row_texts
                .iter()
                .any(|l| l == "  │ … +4 more lines (Ctrl+O to expand)"),
            "{row_texts:?}"
        );

        // Path 4 updated write_file without diff renders summary header only.
        assert!(
            row_texts
                .iter()
                .any(|l| l == "▸ Write  /nonexistent/never_read.rs · updated · +2 -1"),
            "{row_texts:?}"
        );
        assert!(!row_texts.iter().any(|l| l.contains("+overwritten")));
    }

    #[test]
    fn cc04_spilled_and_cleared_preview_markers_preserved() {
        use causa::kernel::{
            ArtifactKind, ArtifactRef, BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload,
            ToolResultStatus,
        };

        let c_spilled = causa::runtime::new_block_id();
        let c_cleared = causa::runtime::new_block_id();
        let mut spilled_out =
            ToolOutput::new(serde_json::json!({"exit_code": 0, "output": "head"}));
        spilled_out.artifact = Some(ArtifactRef::new(
            "artifact:abc",
            9000,
            ArtifactKind::FullOutput,
            true,
        ));
        let mut cleared_out = ToolOutput::new(serde_json::Value::String(
            "[cleared tool_result: read_file]".into(),
        ));
        cleared_out.artifact = Some(ArtifactRef::new(
            "rec-1/block-1",
            5000,
            ArtifactKind::FullOutput,
            true,
        ));
        let blocks = vec![
            ContextBlock::new(
                c_spilled,
                BlockContent::ToolCall(ToolCallPayload::new(
                    "run_command",
                    serde_json::json!({"command": "cat big.log"}),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    c_spilled,
                    ToolResultStatus::Succeeded,
                    spilled_out,
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                c_cleared,
                BlockContent::ToolCall(ToolCallPayload::new(
                    "read_file",
                    serde_json::json!({"path": "old.rs"}),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    c_cleared,
                    ToolResultStatus::Succeeded,
                    cleared_out,
                )),
                BlockMeta::default(),
            ),
        ];
        let ctx = Context::from_blocks(blocks).unwrap();
        let tr = Transcript::from_materials(&ctx, &[]);
        assert!(tr.text.contains("spilled preview (Ctrl+O)"), "{}", tr.text);
        assert!(tr.text.contains("cleared preview (Ctrl+O)"), "{}", tr.text);
        assert!(
            tr.text.contains("[cleared tool_result: read_file]"),
            "{}",
            tr.text
        );
        assert!(tr.tool_artifacts[1].is_some());
        assert!(tr.tool_artifacts[3].is_some());
    }

    #[test]
    fn cc04_write_file_untrusted_action_sanitizes_all_rendered_spans() {
        use super::Rows;
        use causa::kernel::{
            BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
        };
        use std::sync::Arc;

        let call_id = causa::runtime::new_block_id();
        let blocks = vec![
            ContextBlock::new(
                call_id,
                BlockContent::ToolCall(ToolCallPayload::new(
                    "write_file",
                    serde_json::json!({"path": "out\x1b[31m\u{202e}.txt"}),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    call_id,
                    ToolResultStatus::Succeeded,
                    ToolOutput::new(serde_json::json!({
                        "path": "out\x1b[31m\u{202e}.txt",
                        "action": "created\x1b[31m\u{202e}\n\t",
                        "lines_added": 2,
                        "lines_removed": 0,
                    })),
                )),
                BlockMeta::default(),
            ),
        ];
        let ctx = Context::from_blocks(blocks).unwrap();
        let tr = Arc::new(Transcript::from_materials(&ctx, &[]));
        let rows = Rows::wrap(tr.clone(), 120, &crate::render::theme::Theme::dark());

        let forbidden = [
            '\x1b', '\r', '\0', '\x07', '\x08', '\x0c', '\x7f', '\t', '\n', '\u{061c}', '\u{200e}',
            '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}',
            '\u{2067}', '\u{2068}', '\u{2069}', '\u{2028}', '\u{2029}',
        ];
        assert!(!rows.lines.is_empty());
        for (row_idx, line) in rows.lines.iter().enumerate() {
            let row_text = rows.row_text(row_idx).unwrap();
            let joined: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            assert_eq!(row_text, joined);
            for span in &line.spans {
                for &ch in &forbidden {
                    assert!(
                        !span.content.contains(ch),
                        "row {row_idx} span {:?} leaked forbidden char {ch:?}",
                        span.content
                    );
                }
            }
        }
        assert!(tr.text.contains("created\\x1b[31m\\u{202e}"), "{}", tr.text);
    }

    #[test]
    fn cc04_out_of_order_result_before_call_never_emits_duplicate_result_card() {
        use super::{Rows, TranscriptSegment};
        use causa::kernel::{
            BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
        };
        use std::sync::Arc;

        let call_id = causa::runtime::new_block_id();
        let result_first = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "path": "src/out_of_order.rs",
                    "text": "line1\nline2\n",
                })),
            )),
            BlockMeta::default(),
        );
        let call_second = ContextBlock::new(
            call_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path": "src/out_of_order.rs"}),
            )),
            BlockMeta::default(),
        );

        let ctx = Context::from_blocks(vec![result_first, call_second]).unwrap();
        let tr = Arc::new(Transcript::from_materials(&ctx, &[]));
        assert_eq!(tr.tool_details.len(), 2);

        let cards: Vec<_> = tr
            .segments
            .iter()
            .filter_map(|s| match s {
                TranscriptSegment::ToolCard(card) => Some(card),
                _ => None,
            })
            .collect();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].title, "Result");
        assert_eq!(cards[1].title, "Read");
        assert_eq!(cards[1].summary, None);

        let rows = Rows::wrap(tr.clone(), 100, &crate::render::theme::Theme::dark());
        let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
        assert_eq!(
            row_texts
                .iter()
                .filter(|l| l.contains("src/out_of_order.rs"))
                .count(),
            2
        );
        assert!(
            row_texts
                .iter()
                .any(|l| l.starts_with("▸ Result  src/out_of_order.rs · ")),
            "{row_texts:?}"
        );
        assert!(
            row_texts.iter().any(|l| l == "○ Read  src/out_of_order.rs"),
            "{row_texts:?}"
        );
        assert!(
            row_texts
                .iter()
                .any(|l| l == "  │ Interrupted before completion"),
            "{row_texts:?}"
        );
    }

    #[test]
    fn cc05_narrow_width_tool_card_wrap_with_cjk_and_emoji_preserves_row_text() {
        use super::Rows;
        use causa::kernel::{
            BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
        };
        use std::sync::Arc;

        let call_id = causa::runtime::new_block_id();
        let blocks = vec![
            ContextBlock::new(
                call_id,
                BlockContent::ToolCall(ToolCallPayload::new(
                    "edit_file",
                    serde_json::json!({
                        "path": "文档/测试🚀.rs",
                        "edits": [{
                            "old_text": "旧代码😀",
                            "new_text": "新代码👩‍💻",
                        }],
                    }),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    call_id,
                    ToolResultStatus::Succeeded,
                    ToolOutput::new(serde_json::json!({
                        "path": "文档/测试🚀.rs",
                        "action": "updated",
                        "lines_added": 1,
                        "lines_removed": 1,
                    })),
                )),
                BlockMeta::default(),
            ),
        ];
        let ctx = Context::from_blocks(blocks).unwrap();
        let tr = Arc::new(Transcript::from_materials(&ctx, &[]));

        for width in 1u16..=4 {
            let rows = Rows::wrap(tr.clone(), width, &crate::render::theme::Theme::dark());
            assert!(!rows.is_empty());
            let mut combined = String::new();
            for i in 0..rows.len() {
                let row_text = rows.row_text(i).unwrap();
                let line = rows.line(i).unwrap();
                let from_spans: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                assert_eq!(row_text, from_spans);
                if width >= 2 {
                    assert!(
                        line.width() <= usize::from(width),
                        "width {width} exceeded by row {i}: {row_text:?} (width={})",
                        line.width()
                    );
                }
                combined.push_str(&row_text);
            }
            assert!(combined.contains("文档"), "width {width}: {combined}");
            assert!(combined.contains("🚀"), "width {width}: {combined}");
            assert!(combined.contains("旧代码"), "width {width}: {combined}");
            assert!(combined.contains("新代码"), "width {width}: {combined}");
        }
    }

    #[test]
    fn bf05_sealed_only_assistant_blocks_omit_orphan_bullet_and_keep_mixed_blocks() {
        use super::{Rows, TranscriptSegment};
        use causa::kernel::{BlockMeta, ContentPart, SealedPart, TextPayload};
        use std::sync::Arc;

        let sealed_none = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![ContentPart::Sealed(SealedPart::new(
                    "openai_responses",
                    serde_json::json!({"encrypted_content": "opaque-1"}),
                ))],
            },
            BlockMeta::default(),
        );
        let sealed_asst = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![ContentPart::Sealed(SealedPart::new(
                    "anthropic_messages",
                    serde_json::json!({"thinking": "opaque-2"}),
                ))],
            },
            BlockMeta::from_source("assistant"),
        );
        let mixed = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![
                    ContentPart::Sealed(SealedPart::new(
                        "openai_responses",
                        serde_json::json!({"encrypted_content": "opaque-3"}),
                    )),
                    ContentPart::Text(TextPayload::new("Visible answer")),
                ],
            },
            BlockMeta::default(),
        );
        let ctx = Context::from_blocks(vec![sealed_none, sealed_asst, mixed]).unwrap();
        let tr = Arc::new(Transcript::from_materials(&ctx, &[]));
        assert_eq!(
            tr.segments,
            vec![
                TranscriptSegment::AssistantHeader,
                TranscriptSegment::MarkdownBody("Visible answer".into()),
            ]
        );
        let rows = Rows::wrap(tr, 80, &crate::render::theme::Theme::dark());
        let non_empty: Vec<String> = (0..rows.len())
            .map(|i| rows.row_text(i).unwrap())
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(non_empty, vec!["Visible answer"]);
    }

    #[test]
    fn sr09_system_reminder_renders_folded_muted_notice_and_expanded_header_never_user_bubble() {
        use super::TranscriptSegment;
        use causa::kernel::{BlockMeta, Role};

        let single_kind = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<system-reminder>\n[permission-mode]\nMode switched to workspace-access\x1b[31m.\n</system-reminder>",
            ),
            BlockMeta::from_source(tars_core::SYSTEM_REMINDER_SOURCE),
        );
        let multi_kind = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<system-reminder>\n[permission-mode]\nRevoked.\n\n[budget-limit]\nFinal round.\n</system-reminder>",
            ),
            BlockMeta::from_source(tars_core::SYSTEM_REMINDER_SOURCE),
        );
        let kindless_scoped = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<system-reminder>\nplain reminder without header\n</system-reminder>",
            ),
            BlockMeta::from_source("tars:system-reminder:lsp"),
        );
        let real_user = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "Hello TARS"),
            BlockMeta::from_source("user"),
        );
        let ctx = Context::from_blocks(vec![single_kind, multi_kind, kindless_scoped, real_user])
            .unwrap();

        // 1. Default collapsed view (`collapse_prelude = true`).
        let folded = Transcript::from_materials(&ctx, &[]);
        assert_eq!(
            folded.segments,
            vec![
                TranscriptSegment::MutedNotice(
                    "● System reminder (permission-mode) · folded".into()
                ),
                TranscriptSegment::MutedNotice(
                    "● System reminder (permission-mode, budget-limit) · folded".into()
                ),
                TranscriptSegment::MutedNotice("● System reminder · folded".into()),
                TranscriptSegment::UserTurn("Hello TARS".into()),
            ]
        );
        assert!(!folded.text.contains("Mode switched"));
        assert!(!folded.text.contains("plain reminder without header"));
        assert_eq!(
            folded
                .segments
                .iter()
                .filter(|seg| matches!(seg, TranscriptSegment::UserTurn(_)))
                .count(),
            1
        );

        // 2. Expanded view (`collapse_prelude = false`): RoleHeader + escaped PlainBody, never a user turn block.
        let expanded = Transcript::build(ctx.blocks(), true, false);
        assert_eq!(
            expanded
                .segments
                .iter()
                .filter(|seg| matches!(seg, TranscriptSegment::UserTurn(_)))
                .count(),
            1,
            "system reminders must never render as a user turn block"
        );
        assert!(expanded.segments.contains(&TranscriptSegment::RoleHeader(
            "● System reminder · tars:system-reminder".into()
        )));
        assert!(expanded.segments.contains(&TranscriptSegment::RoleHeader(
            "● System reminder · tars:system-reminder:lsp".into()
        )));
        assert!(expanded.segments.iter().any(|seg| matches!(
            seg,
            TranscriptSegment::PlainBody(body)
                if body.contains("Mode switched to workspace-access\\x1b[31m.") && !body.contains('\x1b')
        )));
        assert!(!expanded.segments.iter().any(|seg| matches!(
            seg,
            TranscriptSegment::MarkdownBody(body) if body.contains("Mode switched")
        )));
    }

    #[test]
    fn pt01_extracts_thinking_from_sealed_protocol_shapes_and_skips_residue() {
        use causa::kernel::{BlockMeta, Role, SealedPart, TextPayload};
        use serde_json::json;

        fn assistant(parts: Vec<ContentPart>) -> ContextBlock {
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::Message {
                    role: Role::Assistant,
                    parts,
                },
                BlockMeta::from_source("assistant"),
            )
        }

        let ctx = Context::from_blocks(vec![
            assistant(vec![
                ContentPart::Sealed(SealedPart::new(
                    "anthropic_messages",
                    json!({"type": "thinking", "thinking": "anthropic step", "signature": "sig"}),
                )),
                ContentPart::Sealed(SealedPart::new(
                    "anthropic_messages",
                    json!({"type": "redacted_thinking", "data": "ciphertext"}),
                )),
                ContentPart::Text(TextPayload::new("Answer A")),
            ]),
            assistant(vec![ContentPart::Sealed(SealedPart::new(
                "openai_chat_completions",
                json!({"reasoning_content": "chat step", "content": null}),
            ))]),
            assistant(vec![ContentPart::Sealed(SealedPart::new(
                "openai_chat_completions",
                json!({"content": null}),
            ))]),
            assistant(vec![ContentPart::Sealed(SealedPart::new(
                "openai_responses",
                json!({
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "responses step"}],
                    "encrypted_content": "opaque",
                }),
            ))]),
            assistant(vec![ContentPart::Sealed(SealedPart::new(
                "openai_responses",
                json!({"type": "reasoning", "encrypted_content": "opaque"}),
            ))]),
            assistant(vec![ContentPart::Sealed(SealedPart::new(
                "some_other_format",
                json!({"thinking": "must stay invisible"}),
            ))]),
        ])
        .unwrap();

        let transcript = Transcript::from_materials(&ctx, &[]);
        let thinking: Vec<&ThinkingSegment> = transcript
            .segments
            .iter()
            .filter_map(|segment| match segment {
                TranscriptSegment::Thinking(item) => Some(item),
                _ => None,
            })
            .collect();
        assert_eq!(thinking.len(), 5, "{:?}", transcript.segments);
        assert_eq!(thinking[0].kind, ThinkingKind::Text);
        assert_eq!(thinking[0].body, "anthropic step");
        assert_eq!(thinking[1].kind, ThinkingKind::Redacted);
        assert!(thinking[1].body.is_empty());
        assert_eq!(thinking[2].kind, ThinkingKind::Text);
        assert_eq!(thinking[2].body, "chat step");
        assert_eq!(thinking[3].kind, ThinkingKind::Text);
        assert_eq!(thinking[3].body, "responses step");
        assert_eq!(thinking[4].kind, ThinkingKind::Encrypted);
        assert!(thinking[4].body.is_empty());
        assert!(transcript.text.contains("Answer A"));
        for hidden in [
            "anthropic step",
            "chat step",
            "responses step",
            "must stay invisible",
        ] {
            assert!(!transcript.text.contains(hidden), "{hidden}");
        }
        // The Chat `{"content": null}` residue and the unknown format produce no
        // placeholder row or empty bullet.
        assert_eq!(
            transcript
                .segments
                .iter()
                .filter(|segment| matches!(segment, TranscriptSegment::RoleHeader(_)))
                .count(),
            0,
            "{:?}",
            transcript.segments
        );
    }

    #[test]
    fn pt02_interleaved_rounds_keep_each_thinking_before_its_tool_round() {
        use causa::kernel::{
            BlockMeta, Role, SealedPart, TextPayload, ToolCallPayload, ToolOutput,
            ToolResultPayload, ToolResultStatus,
        };
        use serde_json::json;

        fn thinking(text: &str) -> ContentPart {
            ContentPart::Sealed(SealedPart::new(
                "anthropic_messages",
                json!({"type": "thinking", "thinking": text}),
            ))
        }

        let user = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![ContentPart::Text(TextPayload::new("do it"))],
            },
            BlockMeta::from_source("user"),
        );
        let call_id = causa::runtime::new_block_id();
        let first = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![thinking("round one")],
            },
            BlockMeta::from_source("assistant"),
        );
        let call = ContextBlock::new(
            call_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                json!({"path": "notes.txt"}),
            )),
            BlockMeta::default(),
        );
        let result = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(json!({"content": "ok"})),
            )),
            BlockMeta::default(),
        );
        let second = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![
                    thinking("round two"),
                    ContentPart::Text(TextPayload::new("final answer")),
                ],
            },
            BlockMeta::from_source("assistant"),
        );

        let transcript = Transcript::from_materials(
            &Context::from_blocks(vec![user, first, call, result, second]).unwrap(),
            &[],
        );
        let position = |needle: &str| {
            transcript
                .segments
                .iter()
                .position(|segment| match segment {
                    TranscriptSegment::Thinking(item) => item.body.contains(needle),
                    TranscriptSegment::ToolCard(card) => card.title.contains(needle),
                    TranscriptSegment::MarkdownBody(body) => body.contains(needle),
                    _ => false,
                })
                .unwrap_or_else(|| panic!("missing {needle} in {:?}", transcript.segments))
        };
        let ep1_thinking = position("round one");
        let ep1_thinking_two = position("round two");
        let tool_card = position("Read");
        let final_text = position("final answer");
        // Both unspoken thinking chunks merge at the top of the Episode above indented Read.
        assert_eq!(ep1_thinking, ep1_thinking_two);
        assert!(ep1_thinking < tool_card && tool_card < final_text);
        assert!(matches!(
            &transcript.segments[tool_card],
            TranscriptSegment::ToolCard(card) if card.indented
        ));

        // Speaking mid-turn closes Episode 1 and opens a fresh Episode 2 afterward.
        let spoken = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![
                    thinking("before speech"),
                    ContentPart::Text(TextPayload::new("mid update")),
                ],
            },
            BlockMeta::from_source("assistant"),
        );
        let call_two_id = causa::runtime::new_block_id();
        let after_speech_thought = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![thinking("episode two")],
            },
            BlockMeta::from_source("assistant"),
        );
        let call_two = ContextBlock::new(
            call_two_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path": "other.txt"}),
            )),
            BlockMeta::default(),
        );
        let res_two = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_two_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({"content": "ok"})),
            )),
            BlockMeta::default(),
        );
        let split_ctx = Context::from_blocks(vec![
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::Message {
                    role: Role::User,
                    parts: vec![ContentPart::Text(TextPayload::new("go"))],
                },
                BlockMeta::from_source("user"),
            ),
            spoken,
            after_speech_thought,
            call_two,
            res_two,
        ])
        .unwrap();
        let split_tr = Transcript::from_materials(&split_ctx, &[]);
        let before_pos = split_tr
            .segments
            .iter()
            .position(
                |s| matches!(s, TranscriptSegment::Thinking(t) if t.body.contains("before speech")),
            )
            .unwrap();
        let mid_pos = split_tr
            .segments
            .iter()
            .position(
                |s| matches!(s, TranscriptSegment::MarkdownBody(b) if b.contains("mid update")),
            )
            .unwrap();
        let ep2_pos = split_tr
            .segments
            .iter()
            .position(
                |s| matches!(s, TranscriptSegment::Thinking(t) if t.body.contains("episode two")),
            )
            .unwrap();
        let tool2_pos = split_tr
            .segments
            .iter()
            .position(|s| matches!(s, TranscriptSegment::ToolCard(c) if c.indented))
            .unwrap();
        assert!(before_pos < mid_pos && mid_pos < ep2_pos && ep2_pos < tool2_pos);
    }

    #[test]
    fn pt03_folded_header_expands_into_a_bounded_scrollable_block() {
        let block_id = causa::runtime::new_block_id();
        let body = (0..30)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let transcript = Arc::new(Transcript {
            segments: vec![
                TranscriptSegment::Thinking(ThinkingSegment {
                    block_id,
                    body,
                    kind: ThinkingKind::Text,
                }),
                TranscriptSegment::MarkdownBody("answer".into()),
            ],
            ..Default::default()
        });
        let theme = crate::render::theme::Theme::dark();
        let mut state = ThinkingState::default();

        let rows = Rows::wrap_with_thinking(transcript.clone(), 80, &theme, &state);
        let collapsed: Vec<String> = (0..rows.len())
            .map(|index| rows.row_text(index).unwrap_or_default())
            .collect();
        assert!(collapsed[0].starts_with("◇ Thought (~"));
        assert!(collapsed[0].contains("token"));
        assert!(collapsed[0].ends_with("▸"), "{}", collapsed[0]);
        assert!(!collapsed.iter().any(|row| row.contains("line 0")));
        assert_eq!(
            rows.hit(0),
            Some(RowHit {
                block_id,
                header: true
            })
        );
        assert_eq!(rows.hit(rows.len() - 1), None, "separator stays untagged");

        state.toggle(block_id);
        let rows = Rows::wrap_with_thinking(transcript.clone(), 80, &theme, &state);
        let expanded: Vec<String> = (0..rows.len())
            .map(|index| rows.row_text(index).unwrap_or_default())
            .collect();
        assert!(expanded[0].contains("1-12/30"), "{}", expanded[0]);
        assert!(expanded[0].ends_with("▾"), "{}", expanded[0]);
        assert_eq!(rows.thinking_total(block_id), Some(30));
        let visible: Vec<&String> = expanded
            .iter()
            .filter(|row| row.trim_start().starts_with("line "))
            .collect();
        assert_eq!(visible.len(), MAX_THINKING_ROWS);
        assert!(visible[0].contains("line 0"));
        assert!(rows.hit(0).unwrap().header);
        assert!(!rows.hit(1).unwrap().header);

        state.scroll_by(block_id, 6, 30);
        let rows = Rows::wrap_with_thinking(transcript.clone(), 80, &theme, &state);
        let scrolled = rows.row_text(0).unwrap_or_default();
        assert!(scrolled.contains("7-18/30"), "{scrolled}");
        assert!(rows.row_text(1).unwrap_or_default().contains("line 6"));
    }

    #[test]
    fn er04_material_repair_renders_quiet_muted_summary_collapsed_and_raw_when_expanded() {
        let payload = serde_json::json!({
            "application": "tars",
            "action": "material_repair",
            "removed_declaration_ids": ["01a2-1", "01a2-2"],
            "adopted_original_result_ids": [],
            "cleaned_orphan_thinking_count": 1,
            "side_effect_caution": "Verify workspace before retrying."
        });
        let repair_block = ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(causa::kernel::Role::System, payload.to_string()),
            causa::kernel::BlockMeta::from_source("application:tars:material-repair"),
        );
        let ctx = Context::from_blocks(vec![
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::text(causa::kernel::Role::User, "hi"),
                causa::kernel::BlockMeta::from_source("user"),
            ),
            repair_block,
        ])
        .unwrap();

        let folded = Transcript::from_materials(&ctx, &[]);
        assert_eq!(
            folded.segments,
            vec![
                TranscriptSegment::UserTurn("hi".into()),
                TranscriptSegment::MutedNotice(
                    "● Session repaired · removed 2 call(s), cleaned 1 orphan thinking".into()
                ),
                TranscriptSegment::MutedNotice(
                    "⚠ Interrupted write, command, or external calls may have had effects; verify workspace state before continuing".into()
                ),
            ]
        );
        assert!(!folded.text.contains("removed_declaration_ids"));

        let expanded = Transcript::from_history_blocks(ctx.blocks());
        assert!(expanded.text.contains("removed_declaration_ids"));
    }

    #[test]
    fn ep04_worked_divider_requires_live_timing_and_tools() {
        use causa::kernel::{
            BlockMeta, Role, SealedPart, TextPayload, ToolCallPayload, ToolOutput,
            ToolResultPayload, ToolResultStatus,
        };
        use serde_json::json;

        let theme = crate::render::theme::Theme::dark();
        let thinking = ContentPart::Sealed(SealedPart::new(
            "anthropic_messages",
            json!({"type": "thinking", "thinking": "check"}),
        ));

        // 1. Thinking -> Answer with zero tools never emits EpisodeWorked.
        let no_tools_ctx = Context::from_blocks(vec![ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![thinking.clone(), ContentPart::Text(TextPayload::new("hi"))],
            },
            BlockMeta::from_source("assistant"),
        )])
        .unwrap();
        let no_tools_tr = Arc::new(Transcript::from_materials(&no_tools_ctx, &[]));
        assert!(
            !no_tools_tr
                .segments
                .iter()
                .any(|s| matches!(s, TranscriptSegment::EpisodeWorked { .. }))
        );

        // 2. Episode with tools emits EpisodeWorked, stays silent when cold (no live timing),
        //    and renders `─ Worked for X.Xs ─` once live worked duration is attached.
        let c1 = causa::runtime::new_block_id();
        let c2 = causa::runtime::new_block_id();
        let tools_ctx = Context::from_blocks(vec![
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::Message {
                    role: Role::Assistant,
                    parts: vec![thinking],
                },
                BlockMeta::from_source("assistant"),
            ),
            ContextBlock::new(
                c1,
                BlockContent::ToolCall(ToolCallPayload::new("read_file", json!({"path": "a.rs"}))),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    c1,
                    ToolResultStatus::Succeeded,
                    ToolOutput::new(json!({"content": "1"})),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                c2,
                BlockContent::ToolCall(ToolCallPayload::new("read_file", json!({"path": "b.rs"}))),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::ToolResult(ToolResultPayload::new(
                    c2,
                    ToolResultStatus::Succeeded,
                    ToolOutput::new(json!({"content": "2"})),
                )),
                BlockMeta::default(),
            ),
            ContextBlock::new(
                causa::runtime::new_block_id(),
                BlockContent::Message {
                    role: Role::Assistant,
                    parts: vec![ContentPart::Text(TextPayload::new("done"))],
                },
                BlockMeta::from_source("assistant"),
            ),
        ])
        .unwrap();
        let tools_tr = Arc::new(Transcript::from_materials(&tools_ctx, &[]));
        let cold_rows = Rows::wrap(tools_tr.clone(), 80, &theme);
        let cold_text: Vec<String> = (0..cold_rows.len())
            .map(|i| cold_rows.row_text(i).unwrap())
            .collect();
        assert!(
            cold_text.iter().any(|l| l == "  ◆ Explored 2 files"),
            "{cold_text:?}"
        );
        assert!(
            !cold_text.iter().any(|l| l.contains("Worked for ")),
            "{cold_text:?}"
        );

        let mut state = ThinkingState::default();
        state.record_worked_duration(c1, std::time::Duration::from_millis(3700));
        let timed_rows = Rows::wrap_with_thinking(tools_tr, 80, &theme, &state);
        let timed_text: Vec<String> = (0..timed_rows.len())
            .map(|i| timed_rows.row_text(i).unwrap())
            .collect();
        assert!(
            timed_text.iter().any(|l| l == "─ Worked for 3.7s ─"),
            "{timed_text:?}"
        );
    }
}
