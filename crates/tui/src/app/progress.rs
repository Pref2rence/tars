//! Loss-tolerant UI observation; authoritative completion uses the existing wait job.
use super::state::{App, Entry, Key};
use crate::preview::Preview;
use std::sync::Arc;
use std::time::Instant;
use tars_core::compact::{CompactionAbandon, CompactionProgress};
use tars_core::session::{ProgressUpdate, WorkProgress};
use tokio::sync::broadcast::{self, error::TryRecvError};

const MAX_TICK_UPDATES: usize = 128;

pub(crate) struct ConversationViewport {
    pub start: usize,
    pub end: usize,
    pub sticky: bool,
    pub sticky_prompt: Option<crate::transcript::UserTurnAnchor>,
    pub reserved: usize,
    pub page: usize,
}

pub(super) struct ProgressFeed {
    key: Key,
    receiver: broadcast::Receiver<Arc<WorkProgress>>,
}
pub(crate) struct ActiveEpisodeRendered {
    pub lines: Vec<ratatui::text::Line<'static>>,
    pub hits: Vec<Option<crate::transcript::RowHit>>,
    pub body_header_offset: Option<usize>,
}

const MAX_ARCHIVED_LIVE_EPISODES: usize = 64;

struct ThinkingRenderSpec<'a> {
    body: &'a str,
    elapsed: Option<std::time::Duration>,
    committed: Option<&'a crate::transcript::ThinkingSegment>,
    actively_streaming: bool,
    streaming_verb: &'static str,
    live_expanded: Option<&'a Preview>,
}

fn push_episode_thinking_lines(
    spec: ThinkingRenderSpec<'_>,
    thinking_state: &crate::transcript::ThinkingState,
    max_width: usize,
    theme: &crate::render::theme::Theme,
    lines: &mut Vec<ratatui::text::Line<'static>>,
    hits: &mut Vec<Option<crate::transcript::RowHit>>,
) -> bool {
    use ratatui::{
        style::Style,
        text::{Line, Span},
    };
    let committed_non_text = spec
        .committed
        .filter(|t| t.kind != crate::transcript::ThinkingKind::Text && spec.body.trim().is_empty());
    let has_thinking = !spec.body.trim().is_empty() || committed_non_text.is_some();
    if !has_thinking {
        return false;
    }

    let glyph = crate::render::theme::THINKING_GLYPH;
    let committed_id = spec.committed.map(|t| t.block_id);
    let is_open = committed_id.is_some_and(|id| thinking_state.is_open(id));

    let mut expanded_rows: Vec<Line<'static>> = Vec::new();
    let mut total_expanded = 0usize;
    let mut scroll_start = 0usize;
    let mut scroll_end = 0usize;
    let live_expanded = spec.live_expanded.is_some();
    if let Some(preview) = spec.live_expanded {
        expanded_rows = preview.reasoning_expanded_lines(theme);
    } else if is_open && !spec.body.trim().is_empty() {
        let muted = Style::default().fg(theme.muted);
        let mut all_rows = Vec::new();
        for raw in spec.body.split('\n') {
            let line = Line::from(Span::styled(format!("  {raw}"), muted));
            all_rows.extend(crate::markdown::wrap_styled_line(
                line,
                max_width,
                &[Span::raw("  ")],
            ));
        }
        total_expanded = all_rows.len();
        if let Some(id) = committed_id {
            let max_start = total_expanded.saturating_sub(crate::transcript::MAX_THINKING_ROWS);
            scroll_start = thinking_state.scroll(id).min(max_start);
            scroll_end = (scroll_start + crate::transcript::MAX_THINKING_ROWS).min(total_expanded);
            expanded_rows = all_rows[scroll_start..scroll_end].to_vec();
        }
    }

    let mut header = if let Some(non_text) = committed_non_text {
        match non_text.kind {
            crate::transcript::ThinkingKind::Redacted => {
                format!("{glyph} Thought (redacted)")
            }
            crate::transcript::ThinkingKind::Encrypted => {
                format!("{glyph} Thought (encrypted)")
            }
            crate::transcript::ThinkingKind::Text => unreachable!(),
        }
    } else if live_expanded {
        format!("{glyph} Thinking…")
    } else if spec.actively_streaming {
        let tokens = crate::transcript::estimate_thinking_tokens(spec.body);
        let unit = if tokens == 1 { "token" } else { "tokens" };
        match spec.elapsed.filter(|d| d.as_millis() >= 100) {
            Some(dur) => format!(
                "{glyph} Thinking for {:.1}s, ~{tokens} {unit}",
                dur.as_secs_f64()
            ),
            None => format!("{glyph} Thinking… (~{tokens} {unit})"),
        }
    } else {
        let summary = crate::transcript::format_thinking_header_label(
            spec.streaming_verb,
            spec.body,
            spec.elapsed,
        );
        format!("{glyph} {summary}")
    };

    if total_expanded > crate::transcript::MAX_THINKING_ROWS {
        header.push_str(&format!(
            " · {}-{}/{}",
            scroll_start + 1,
            scroll_end,
            total_expanded
        ));
    }
    if committed_id.is_some() && !spec.body.trim().is_empty() && !live_expanded {
        header.push_str(if is_open { "  ▾" } else { "  ▸" });
    }

    let header_lines = crate::markdown::wrap_styled_line(
        Line::from(Span::styled(header, Style::default().fg(theme.muted))),
        max_width,
        &[],
    );
    for line in header_lines {
        lines.push(line);
        hits.push(committed_id.map(|block_id| crate::transcript::RowHit {
            block_id,
            header: true,
        }));
    }
    for line in expanded_rows {
        lines.push(line);
        hits.push(committed_id.filter(|_| !live_expanded).map(|block_id| {
            crate::transcript::RowHit {
                block_id,
                header: false,
            }
        }));
    }
    true
}

impl Entry {
    pub(super) fn bind_progress(&mut self, receiver: broadcast::Receiver<Arc<WorkProgress>>) {
        self.preview = Preview::default();
        self.tools = super::tool_progress::ToolView::default();
        self.live_episode.reset_turn();
        self.progress = Some(ProgressFeed {
            key: self.key.clone(),
            receiver,
        });
    }
    pub(super) fn clear_progress(&mut self) {
        let now = Instant::now();
        if let Some(mut feed) = self.progress.take()
            && feed.key == self.key
        {
            for _ in 0..MAX_TICK_UPDATES {
                match feed.receiver.try_recv() {
                    Ok(event) => self.apply_progress(&event, now, false),
                    Err(TryRecvError::Lagged(_)) => continue,
                    Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                }
            }
        }
        if let Some((body, elapsed)) = self.preview.take_unrecorded_reasoning_duration(now) {
            self.record_pending_thinking_duration(body, elapsed);
        }
        self.preview = Preview::default();
        self.live_episode.reset_turn();
    }

    fn archive_round_reasoning(&mut self, now: Instant) {
        if let Some((body, elapsed)) = self.preview.take_unrecorded_reasoning_duration(now) {
            self.record_pending_thinking_duration(body, elapsed);
        }
        if !self.preview.reasoning.trim().is_empty() {
            let dur = self.preview.reasoning_live_elapsed(now).unwrap_or_default();
            self.live_episode
                .round_reasonings
                .push((self.preview.reasoning.clone(), dur));
        }
    }

    fn collect_open_episode_thinking(
        &self,
        now: Instant,
        include_committed_tail: bool,
    ) -> (
        Option<&crate::transcript::ThinkingSegment>,
        String,
        Option<std::time::Duration>,
    ) {
        let tail = include_committed_tail
            .then(|| self.transcript.trailing_open_episode())
            .flatten();
        let committed_thinking = tail.and_then(|t| t.thinking);
        let committed_chunks_count = committed_thinking
            .map(|t| {
                self.transcript
                    .merged_thinking_bodies
                    .iter()
                    .find(|(id, _)| *id == t.block_id)
                    .map_or_else(
                        || usize::from(!t.body.trim().is_empty()),
                        |(_, chunks)| chunks.len(),
                    )
            })
            .unwrap_or(0);

        let mut combined_body = String::new();
        let mut combined_elapsed: Option<std::time::Duration> = None;
        let mut add_elapsed = |dur: std::time::Duration| {
            *combined_elapsed.get_or_insert(std::time::Duration::ZERO) += dur;
        };

        if let Some(ct) = committed_thinking {
            if !ct.body.trim().is_empty() {
                combined_body.push_str(&ct.body);
            }
            if let Some(dur) = self.thinking.duration(ct.block_id) {
                add_elapsed(dur);
            }
        }

        let live_tail_chunks = self
            .live_episode
            .round_reasonings
            .get(committed_chunks_count.min(self.live_episode.round_reasonings.len())..)
            .unwrap_or(&[]);
        for (body, dur) in live_tail_chunks {
            if !body.trim().is_empty() {
                if !combined_body.is_empty() {
                    combined_body.push_str("\n\n");
                }
                combined_body.push_str(body);
                add_elapsed(*dur);
            }
        }

        if self.preview.is_active()
            && !self.preview.reasoning.trim().is_empty()
            && (!self.preview.ready
                || committed_thinking.is_none_or(|ct| !ct.body.ends_with(&self.preview.reasoning)))
        {
            if !combined_body.is_empty() {
                combined_body.push_str("\n\n");
            }
            combined_body.push_str(&self.preview.reasoning);
            if let Some(dur) = self.preview.reasoning_live_elapsed(now) {
                add_elapsed(dur);
            }
        }

        (committed_thinking, combined_body, combined_elapsed)
    }

    fn seal_current_episode_into_archive(&mut self, now: Instant) {
        if let Some((body, elapsed)) = self.preview.take_unrecorded_reasoning_duration(now) {
            self.record_pending_thinking_duration(body, elapsed);
        }
        let include_committed_tail = self.should_merge_committed_tail()
            && !self
                .live_episode
                .archived
                .iter()
                .any(|ep| ep.include_committed_tail);
        let (_, thinking_body, thinking_elapsed) =
            self.collect_open_episode_thinking(now, include_committed_tail);
        let owned_tool_ids: std::collections::HashSet<causa::kernel::BlockId> =
            self.live_episode.tool_ids.iter().copied().collect();
        let worked_elapsed = self.live_episode.closed_worked_elapsed;
        let commentary_text = std::mem::take(&mut self.preview.text);
        if !commentary_text.trim().is_empty()
            || !thinking_body.trim().is_empty()
            || !owned_tool_ids.is_empty()
        {
            if self.live_episode.archived.len() >= MAX_ARCHIVED_LIVE_EPISODES {
                self.live_episode.archived.remove(0);
            }
            self.live_episode
                .archived
                .push(super::state::ArchivedLiveEpisode {
                    include_committed_tail,
                    thinking_body,
                    thinking_elapsed,
                    owned_tool_ids,
                    worked_elapsed,
                    commentary_text,
                });
        }
        self.live_episode.started_at = None;
        self.live_episode.round_reasonings.clear();
        self.live_episode.tool_ids.clear();
        self.live_episode.closed_worked_elapsed = None;
        self.live_episode.closed_by_text_in_round = false;
    }

    fn apply_progress(&mut self, event: &WorkProgress, now: Instant, show_thinking: bool) {
        if self.work.as_ref() != Some(&event.work)
            || event.invocation_id.turn_id != event.work.turn_id
        {
            return;
        }
        if let ProgressUpdate::Tool(call) = &event.update {
            if call.invocation_id == event.invocation_id {
                if self
                    .transcript
                    .committed_tool_calls
                    .contains(&call.call_block_id)
                {
                    return;
                }
                if self.live_episode.closed_by_text_in_round {
                    self.seal_current_episode_into_archive(now);
                    if self.preview.is_active() {
                        self.preview.clear_for_next_episode();
                    }
                }
                self.live_episode.started_at.get_or_insert(now);
                if !self.live_episode.tool_ids.contains(&call.call_block_id) {
                    self.live_episode.tool_ids.push(call.call_block_id);
                }
                self.tools.apply(call, now);
                if self.scroll.is_some() {
                    self.has_unread_output = true;
                }
            }
            return;
        }
        if let ProgressUpdate::Compaction(progress) = &event.update {
            self.apply_compaction_progress(progress);
            return;
        }
        if let Some(current) = &self.preview.invocation
            && current.turn_id == event.invocation_id.turn_id
            && current.round_id.0 > event.invocation_id.round_id.0
        {
            return;
        }
        if self.preview.invocation.as_ref() != Some(&event.invocation_id) {
            if self.live_episode.closed_by_text_in_round || !self.preview.text.trim().is_empty() {
                self.seal_current_episode_into_archive(now);
            } else {
                self.archive_round_reasoning(now);
            }
            self.preview
                .start(event.invocation_id.clone(), show_thinking);
        }
        match &event.update {
            ProgressUpdate::ModelStarted => {
                // Only reached on a same-invocation stream retry; discard the aborted
                // attempt's partial output instead of archiving un-committed commentary.
                self.live_episode.closed_worked_elapsed = None;
                self.live_episode.closed_by_text_in_round = false;
                self.preview
                    .start(event.invocation_id.clone(), show_thinking);
            }
            ProgressUpdate::Text { delta, truncated } => {
                self.preview.append(delta, *truncated);
                if !delta.is_empty() && self.preview.has_body_surface() {
                    if let Some((body, elapsed)) =
                        self.preview.take_unrecorded_reasoning_duration(now)
                    {
                        self.record_pending_thinking_duration(body, elapsed);
                    }
                    self.preview.finish_reasoning(now);
                    if !self.live_episode.closed_by_text_in_round {
                        let mut episode_ids = self.live_episode.tool_ids.clone();
                        let tail_already_archived = self
                            .live_episode
                            .archived
                            .iter()
                            .any(|ep| ep.include_committed_tail);
                        if !tail_already_archived
                            && let Some(tail) = self.transcript.trailing_open_episode()
                        {
                            for card in tail.raw_tools {
                                if let Some(id) = card.call_block_id
                                    && !episode_ids.contains(&id)
                                {
                                    episode_ids.push(id);
                                }
                            }
                        }
                        if !episode_ids.is_empty()
                            && let Some(started) = self.live_episode.started_at
                        {
                            let elapsed = now.saturating_duration_since(started);
                            self.live_episode.closed_worked_elapsed = Some(elapsed);
                            self.record_pending_worked_duration(episode_ids, elapsed);
                        }
                        self.live_episode.closed_by_text_in_round = true;
                    }
                }
                if !delta.is_empty() && self.scroll.is_some() {
                    self.has_unread_output = true;
                }
            }
            ProgressUpdate::Reasoning { delta, truncated } => {
                self.live_episode.started_at.get_or_insert(now);
                self.preview.append_reasoning(delta, *truncated);
                self.preview.note_reasoning_started(now);
                if !delta.is_empty() && self.scroll.is_some() {
                    self.has_unread_output = true;
                }
            }
            ProgressUpdate::ToolCallDelta {
                call_index,
                name_delta,
                arguments_delta,
                truncated,
            } => {
                let has_delta = name_delta.as_deref().is_some_and(|s| !s.is_empty())
                    || arguments_delta.as_deref().is_some_and(|s| !s.is_empty());
                if has_delta {
                    if self.live_episode.closed_by_text_in_round {
                        self.seal_current_episode_into_archive(now);
                        self.preview.clear_for_next_episode();
                    }
                    self.live_episode.started_at.get_or_insert(now);
                    self.preview.finish_reasoning(now);
                }
                self.preview.append_tool_call_delta(
                    *call_index,
                    name_delta.as_deref(),
                    arguments_delta.as_deref(),
                    *truncated,
                );
                if has_delta && self.scroll.is_some() {
                    self.has_unread_output = true;
                }
            }
            ProgressUpdate::ModelOutputReady => {
                if let Some((body, elapsed)) = self.preview.take_unrecorded_reasoning_duration(now)
                {
                    self.record_pending_thinking_duration(body, elapsed);
                }
                self.preview.mark_ready();
            }
            ProgressUpdate::Tool(_) => unreachable!("handled independently of model preview"),
            ProgressUpdate::Compaction(_) => {
                unreachable!("handled independently of model preview")
            }
        }
    }

    fn apply_compaction_progress(&mut self, progress: &CompactionProgress) {
        match progress {
            CompactionProgress::Started { trigger, .. } => {
                self.notice = format!("Compacting context ({})…", trigger.name());
            }
            CompactionProgress::Finished {
                trigger,
                estimate_before,
                estimate_after,
                ..
            } => {
                self.notice = format!(
                    "Compacted ({}): {} -> {} tokens",
                    trigger.name(),
                    super::history::estimate_label(*estimate_before),
                    super::history::estimate_label(*estimate_after),
                );
            }
            CompactionProgress::MicroCompacted {
                estimate_before,
                estimate_after,
                cleared_results,
                ..
            } => {
                let unit = if *cleared_results == 1 {
                    "result"
                } else {
                    "results"
                };
                self.notice = format!(
                    "Micro-compacted {cleared_results} tool {unit}: {} → {} tokens",
                    super::history::estimate_label(*estimate_before),
                    super::history::estimate_label(*estimate_after),
                );
            }
            CompactionProgress::Abandoned {
                reason: CompactionAbandon::PrefixTooLarge,
                ..
            } => {
                self.notice = "Fixed prefix too large; compaction skipped".into();
            }
            CompactionProgress::Abandoned { trigger, reason } => {
                self.notice = format!(
                    "Compaction abandoned ({}, {})",
                    trigger.name(),
                    reason.name(),
                );
            }
            CompactionProgress::Trimmed {
                before_tokens,
                after_tokens,
            } => {
                self.notice = format!(
                    "Request frame temporarily trimmed: {} -> {} tokens",
                    super::history::estimate_label(*before_tokens),
                    super::history::estimate_label(*after_tokens),
                );
            }
        }
    }
    pub(crate) fn sticky_user_turn_at(
        &self,
        start: usize,
    ) -> Option<crate::transcript::UserTurnAnchor> {
        let history_len = self
            .history_rows
            .as_ref()
            .map_or(0, crate::transcript::Rows::len);
        let mut matched: Option<crate::transcript::UserTurnAnchor> = None;
        if let Some(history_rows) = &self.history_rows {
            let idx = history_rows
                .user_turns
                .partition_point(|anchor| anchor.block_start <= start);
            if idx > 0
                && let Some(anchor) = history_rows.user_turns.get(idx - 1)
                && anchor.body_start < start
                && anchor.boundary_end.is_none_or(|end| start < end)
            {
                matched = Some(anchor.clone());
            }
        }
        if let Some(rows) = &self.rows
            && let Some(local_start) = start.checked_sub(history_len)
        {
            let idx = rows
                .user_turns
                .partition_point(|anchor| anchor.block_start <= local_start);
            if idx > 0
                && let Some(anchor) = rows.user_turns.get(idx - 1)
            {
                let is_latest_turn = idx == rows.user_turns.len();
                let mut status = anchor.status;
                if is_latest_turn {
                    let latest_turn_running = self.is_turn_running()
                        || self.preview.is_active()
                        || self.execution == "Running (background wakeup)";
                    if latest_turn_running {
                        status = crate::transcript::StickyPromptStatus::None;
                    } else if status == crate::transcript::StickyPromptStatus::None {
                        let exec = self.execution.as_str();
                        let interrupted_exec = exec == "Cancelled"
                            || exec == "Timed out"
                            || exec.contains("cancelled")
                            || exec.contains("timed out")
                            || exec.contains("interrupted")
                            || exec.contains("Stopped")
                            || exec.contains("limit reached")
                            || self.last_turn_error.is_some();
                        if interrupted_exec {
                            status = crate::transcript::StickyPromptStatus::Interrupted;
                        }
                    }
                }
                let candidate = crate::transcript::UserTurnAnchor {
                    block_start: anchor.block_start + history_len,
                    body_start: anchor.body_start + history_len,
                    boundary_end: anchor.boundary_end.map(|end| end + history_len),
                    preview: anchor.preview.clone(),
                    status,
                };
                if candidate.body_start < start
                    && candidate.boundary_end.is_none_or(|end| start < end)
                {
                    matched = Some(candidate);
                } else {
                    // This newer user turn already starts at the top of the viewport
                    // or crossed a compaction divider, so clear any older banner.
                    matched = None;
                }
            }
        }
        matched
    }

    pub fn viewport(&self, height: usize) -> ConversationViewport {
        let total = self.conversation_len();
        let active_offset = self
            .active_episode_rendered(
                Instant::now(),
                self.live_view_width,
                &crate::render::theme::Theme::dark(),
            )
            .body_header_offset;
        let before_preview = active_offset.map(|offset| {
            self.committed_prefix_rows()
                + self.user_shell_line_count()
                + self.error_line_count()
                + offset
        });
        let base_end = total.saturating_sub(height);
        let headings = 1 + usize::from(self.preview.warning().is_some());
        let sticky_preview_at = |start| {
            self.viewed_agent_id.is_none()
                && self.preview.is_active()
                && self.preview.has_body_surface()
                && before_preview.is_some_and(|bp| start > bp)
        };
        const STICKY_PROMPT_ROWS: usize = 3;
        let sticky_prompt_for = |start| {
            if height < 6 {
                return None;
            }
            if sticky_preview_at(start) && height < 8 {
                return None;
            }
            self.sticky_user_turn_at(start)
        };
        // A one-row viewport combines label and tail text in the same row.
        // Short viewports reserve at most height-1 rows to retain body text.
        let reserve = |start| {
            let prompt_rows = if sticky_prompt_for(start).is_some() {
                STICKY_PROMPT_ROWS
            } else {
                0
            };
            let preview_rows = if sticky_preview_at(start) {
                headings.min(height.saturating_sub(1 + prompt_rows))
            } else {
                0
            };
            prompt_rows + preview_rows
        };
        let end = total.saturating_sub(height.saturating_sub(reserve(base_end)));
        let start = self.scroll.unwrap_or(end).min(end);
        let sticky_prompt = sticky_prompt_for(start);
        let sticky = sticky_preview_at(start);
        let reserved = reserve(start);
        ConversationViewport {
            start,
            end,
            sticky,
            sticky_prompt,
            reserved,
            page: height.saturating_sub(reserved).saturating_sub(1).max(1),
        }
    }
    /// Rows of the loaded history and the current Context, before any live merge.
    pub fn committed_rows(&self) -> usize {
        self.history_rows
            .as_ref()
            .map_or(0, crate::transcript::Rows::len)
            + self.rows.as_ref().map_or(0, crate::transcript::Rows::len)
    }

    pub(crate) fn should_merge_committed_tail(&self) -> bool {
        self.viewed_agent_id.is_none()
            && self.user_shell_cards.is_empty()
            && self.last_turn_error_lines.is_empty()
            && self.transcript.trailing_open_episode().is_some()
            && (self.is_turn_running() || self.preview.is_active() || !self.tools.calls.is_empty())
    }

    pub(crate) fn committed_prefix_rows(&self) -> usize {
        let history_len = self
            .history_rows
            .as_ref()
            .map_or(0, crate::transcript::Rows::len);
        let current_len = self.rows.as_ref().map_or(0, |rows| {
            if self.should_merge_committed_tail() {
                rows.tail_episode_row_start
            } else {
                rows.len()
            }
        });
        history_len + current_len
    }

    pub(crate) fn active_episode_rendered(
        &self,
        now: Instant,
        width: u16,
        theme: &crate::render::theme::Theme,
    ) -> ActiveEpisodeRendered {
        use ratatui::text::Line;
        if self.viewed_agent_id.is_some() {
            return ActiveEpisodeRendered {
                lines: Vec::new(),
                hits: Vec::new(),
                body_header_offset: None,
            };
        }
        let max_width = usize::from(width.max(1));
        let md_width = width.max(1);
        let merge_tail = self.should_merge_committed_tail();
        let tail = merge_tail
            .then(|| self.transcript.trailing_open_episode())
            .flatten();
        let tail_taken_by_archive = self
            .live_episode
            .archived
            .iter()
            .any(|ep| ep.include_committed_tail);

        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut hits: Vec<Option<crate::transcript::RowHit>> = Vec::new();
        let mut needs_separator = false;
        let push_sep_if_needed =
            |needs_sep: &mut bool, lines: &mut Vec<Line<'static>>, hits: &mut Vec<Option<_>>| {
                if *needs_sep {
                    lines.push(Line::default());
                    hits.push(None);
                    *needs_sep = false;
                }
            };

        for ep in &self.live_episode.archived {
            let mut ep_lines: Vec<Line<'static>> = Vec::new();
            let mut ep_hits: Vec<Option<crate::transcript::RowHit>> = Vec::new();
            let committed_thinking = ep
                .include_committed_tail
                .then(|| tail.and_then(|t| t.thinking))
                .flatten();
            let has_thinking = push_episode_thinking_lines(
                ThinkingRenderSpec {
                    body: &ep.thinking_body,
                    elapsed: ep.thinking_elapsed,
                    committed: committed_thinking,
                    actively_streaming: false,
                    streaming_verb: "Thought",
                    live_expanded: None,
                },
                &self.thinking,
                max_width,
                theme,
                &mut ep_lines,
                &mut ep_hits,
            );
            let committed_tail_tools = if ep.include_committed_tail {
                tail.map_or(&[][..], |t| t.raw_tools)
            } else {
                &[][..]
            };
            let tool_lines = self.tools.styled_episode_lines_for(
                committed_tail_tools,
                |id| ep.owned_tool_ids.contains(&id),
                false,
                has_thinking,
                max_width,
                now,
                theme,
            );
            let has_tools = !tool_lines.is_empty();
            for line in tool_lines {
                ep_lines.push(line);
                ep_hits.push(None);
            }
            if has_tools && let Some(elapsed) = ep.worked_elapsed {
                ep_lines.push(crate::transcript::format_worked_divider_line(
                    elapsed, theme,
                ));
                ep_hits.push(None);
            }
            if !ep.commentary_text.trim().is_empty() {
                if has_thinking || has_tools {
                    ep_lines.push(Line::default());
                    ep_hits.push(None);
                }
                let md_lines = crate::markdown::render_markdown(
                    &crate::transcript::display(&ep.commentary_text),
                    md_width,
                    theme,
                );
                for line in md_lines {
                    ep_lines.push(line);
                    ep_hits.push(None);
                }
            }
            if !ep_lines.is_empty() {
                push_sep_if_needed(&mut needs_separator, &mut lines, &mut hits);
                lines.extend(ep_lines);
                hits.extend(ep_hits);
                needs_separator = true;
            }
        }

        let include_open_tail = !tail_taken_by_archive;
        let (committed_thinking, combined_body, combined_elapsed) =
            self.collect_open_episode_thinking(now, include_open_tail);
        let actively_streaming_reasoning = self.preview.is_active()
            && !self.preview.reasoning.is_empty()
            && !self.preview.ready
            && !self.preview.has_body_surface()
            && self.preview.tool_calls.is_empty()
            && !self.tools.has_active_calls();
        let streaming_verb =
            if self.preview.is_active() && !self.preview.ready && self.preview.has_body_surface() {
                "Thinking"
            } else {
                "Thought"
            };
        let live_expanded = (!self.preview.is_reasoning_collapsed()
            && !self.preview.reasoning.is_empty()
            && self.preview.is_active())
        .then_some(&self.preview);

        let mut open_lines: Vec<Line<'static>> = Vec::new();
        let mut open_hits: Vec<Option<crate::transcript::RowHit>> = Vec::new();
        let has_thinking = push_episode_thinking_lines(
            ThinkingRenderSpec {
                body: &combined_body,
                elapsed: combined_elapsed,
                committed: committed_thinking,
                actively_streaming: actively_streaming_reasoning,
                streaming_verb,
                live_expanded,
            },
            &self.thinking,
            max_width,
            theme,
            &mut open_lines,
            &mut open_hits,
        );

        let committed_tail_tools = if include_open_tail {
            tail.map_or(&[][..], |t| t.raw_tools)
        } else {
            &[][..]
        };
        let tool_lines = self.tools.styled_episode_lines_for(
            committed_tail_tools,
            |id| {
                !self
                    .live_episode
                    .archived
                    .iter()
                    .any(|ep| ep.owned_tool_ids.contains(&id))
            },
            true,
            has_thinking,
            max_width,
            now,
            theme,
        );
        let has_tools = !tool_lines.is_empty();
        for line in tool_lines {
            open_lines.push(line);
            open_hits.push(None);
        }

        let show_worked = has_tools && self.preview.is_active() && self.preview.has_body_surface();
        if show_worked && let Some(elapsed) = self.live_episode.closed_worked_elapsed {
            open_lines.push(crate::transcript::format_worked_divider_line(
                elapsed, theme,
            ));
            open_hits.push(None);
        }

        let body_lines = if self.preview.is_active() {
            self.preview.body_section_lines(theme)
        } else {
            Vec::new()
        };
        if !body_lines.is_empty() && (has_thinking || has_tools) {
            open_lines.push(Line::default());
            open_hits.push(None);
        }

        if !open_lines.is_empty() || !body_lines.is_empty() {
            push_sep_if_needed(&mut needs_separator, &mut lines, &mut hits);
        }
        lines.extend(open_lines);
        hits.extend(open_hits);
        let body_header_offset = (!body_lines.is_empty()).then_some(lines.len());
        for line in body_lines {
            lines.push(line);
            hits.push(None);
        }

        ActiveEpisodeRendered {
            lines,
            hits,
            body_header_offset,
        }
    }

    pub fn conversation_len(&self) -> usize {
        if self.viewed_agent_id.is_some() {
            self.committed_rows()
        } else {
            let live_count = self
                .active_episode_rendered(
                    Instant::now(),
                    self.live_view_width,
                    &crate::render::theme::Theme::dark(),
                )
                .lines
                .len();
            self.committed_prefix_rows()
                + self.user_shell_line_count()
                + self.error_line_count()
                + live_count
                + self.child_progress_line_count()
        }
    }
}
impl App {
    pub(super) fn poll_progress(&mut self) {
        let count = self.entries.len();
        if count == 0 {
            return;
        }
        let now = self.clock.now();
        let show_thinking = self.show_thinking;
        let mut remaining = MAX_TICK_UPDATES;
        for distance in 0..count {
            let index = (self.progress_cursor + distance) % count;
            let entry = &mut self.entries[index];
            while remaining > 0 {
                let Some(feed) = &mut entry.progress else {
                    break;
                };
                if feed.key != entry.key {
                    entry.clear_progress();
                    self.dirty = true;
                    break;
                }
                match feed.receiver.try_recv() {
                    Ok(event) => {
                        remaining -= 1;
                        entry.apply_progress(&event, now, show_thinking);
                        self.dirty = true;
                    }
                    Err(TryRecvError::Lagged(lost)) => {
                        remaining -= 1;
                        entry.preview.lost = entry.preview.lost.saturating_add(lost);
                        entry.tools.lost = entry.tools.lost.saturating_add(lost);
                        self.dirty = true;
                    }
                    Err(TryRecvError::Closed) => {
                        entry.clear_progress();
                        self.dirty = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
            if remaining == 0 {
                self.progress_cursor = (index + 1) % count;
                break;
            }
        }
        let theme = self.theme();
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.live_view_width = self.view_width;
            entry.preview.layout_with_theme(self.view_width, &theme);
        }
    }
}
