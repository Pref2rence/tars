use causa::kernel::{BlockId, SealedPart};
use std::ops::Range;

/// Formatted tool JSON body together with structural line offsets for any
/// expanded unified diff section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FormattedToolJson {
    pub text: String,
    pub diff_header_line: Option<usize>,
    pub diff_lines: Option<Range<usize>>,
}

/// Structural per-item line metadata for [`InfoKind::Tools`](InfoKind::Tools)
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
    pub(super) fn header_plain(&self) -> String {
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

    pub(super) fn plain_lines(&self) -> Vec<String> {
        let mut lines = Vec::with_capacity(1 + self.rail_lines.len());
        lines.push(self.header_plain());
        for rail in &self.rail_lines {
            let body = match rail {
                ToolRailLine::Note { text, .. } => text.clone(),
                ToolRailLine::Diff(line) => display_single_line(line),
            };
            lines.push(format!("{}{body}", crate::theme::RAIL_PREFIX));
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
pub(super) struct ThinkingEpisodeData {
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

pub(super) fn push_thinking_text(body: &mut String, text: &str) {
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
    pub(super) fn from_cards(cards: &[ToolCardData], indented: bool) -> Self {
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

mod builder;
mod detail;
mod episodes;
mod materials;
mod rows;
#[cfg(test)]
mod tests;
mod tool_cards;
mod tool_diff;

pub(crate) use crate::text::{display, display_single_line};
#[cfg(test)]
pub(crate) use detail::tools_detail_lines;
pub(crate) use detail::{
    ToolDetailBuilder, detail_rows, format_tool_output_json, has_non_empty_diff,
};
pub(crate) use episodes::{
    estimate_thinking_tokens, format_thinking_header_label, format_worked_divider_line,
    wrap_activity_parts, wrap_tool_card,
};
pub(crate) use materials::is_prelude_notice_text;
pub(crate) use rows::{
    InfoKind, Rows, info_panel_lines, info_panel_row_count, shortcuts_panel_lines,
    shortcuts_panel_row_count,
};
pub(crate) use tool_cards::friendly_tool_title_and_target;
