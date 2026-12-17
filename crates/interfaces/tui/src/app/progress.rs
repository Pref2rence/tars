//! Loss-tolerant UI observation; authoritative completion uses the existing wait job.
use super::state::{App, Entry, Key};
use crate::preview::Preview;
use std::sync::Arc;
use std::time::Instant;
use tars_context::compact::{CompactionAbandon, CompactionProgress};
use tars_execution::session::{ProgressUpdate, WorkProgress};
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

pub(super) const MAX_ARCHIVED_LIVE_EPISODES: usize = 64;

pub(super) struct ThinkingRenderSpec<'a> {
    body: &'a str,
    elapsed: Option<std::time::Duration>,
    committed: Option<&'a crate::transcript::ThinkingSegment>,
    actively_streaming: bool,
    streaming_verb: &'static str,
    live_expanded: Option<&'a Preview>,
}

pub(super) fn push_episode_thinking_lines(
    spec: ThinkingRenderSpec<'_>,
    thinking_state: &crate::transcript::ThinkingState,
    max_width: usize,
    theme: &crate::theme::Theme,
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

    let glyph = crate::theme::THINKING_GLYPH;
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
            ProgressUpdate::ServerToolDelta {
                call_index,
                tool_name,
                status,
                detail,
                truncated,
                ..
            } => {
                self.live_episode.started_at.get_or_insert(now);
                self.preview.finish_reasoning(now);
                self.preview.append_server_tool_delta(
                    *call_index,
                    tool_name,
                    status,
                    detail.as_deref(),
                    *truncated,
                );
                if self.scroll.is_some() {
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
            ProgressUpdate::RoundCompleted(_) => {}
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

mod viewport;
