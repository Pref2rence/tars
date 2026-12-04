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
impl Entry {
    pub(super) fn bind_progress(&mut self, receiver: broadcast::Receiver<Arc<WorkProgress>>) {
        self.preview = Preview::default();
        self.tools = super::tool_progress::ToolView::default();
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
    }
    fn apply_progress(&mut self, event: &WorkProgress, now: Instant, show_thinking: bool) {
        if self.work.as_ref() != Some(&event.work)
            || event.invocation_id.turn_id != event.work.turn_id
        {
            return;
        }
        if let ProgressUpdate::Tool(call) = &event.update {
            if call.invocation_id == event.invocation_id {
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
            if let Some((body, elapsed)) = self.preview.take_unrecorded_reasoning_duration(now) {
                self.record_pending_thinking_duration(body, elapsed);
            }
            self.preview
                .start(event.invocation_id.clone(), show_thinking);
        }
        match &event.update {
            ProgressUpdate::ModelStarted => {
                if let Some((body, elapsed)) = self.preview.take_unrecorded_reasoning_duration(now)
                {
                    self.record_pending_thinking_duration(body, elapsed);
                }
                self.preview
                    .start(event.invocation_id.clone(), show_thinking);
            }
            ProgressUpdate::Text { delta, truncated } => {
                if !delta.is_empty() {
                    self.preview.finish_reasoning(now);
                }
                self.preview.append(delta, *truncated);
                if !delta.is_empty() && self.scroll.is_some() {
                    self.has_unread_output = true;
                }
            }
            ProgressUpdate::Reasoning { delta, truncated } => {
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
                let candidate = crate::transcript::UserTurnAnchor {
                    block_start: anchor.block_start + history_len,
                    body_start: anchor.body_start + history_len,
                    boundary_end: anchor.boundary_end.map(|end| end + history_len),
                    preview: anchor.preview.clone(),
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
        let before_preview = self.committed_rows()
            + self.user_shell_line_count()
            + self.error_line_count()
            + self.tools.line_count();
        let base_end = total.saturating_sub(height);
        let headings = 1 + usize::from(self.preview.warning().is_some());
        let sticky_preview_at = |start| {
            self.viewed_agent_id.is_none() && self.preview.is_active() && start > before_preview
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
    /// Rows of the loaded history and the current Context, before the preview.
    pub fn committed_rows(&self) -> usize {
        self.history_rows
            .as_ref()
            .map_or(0, crate::transcript::Rows::len)
            + self.rows.as_ref().map_or(0, crate::transcript::Rows::len)
    }

    pub fn conversation_len(&self) -> usize {
        if self.viewed_agent_id.is_some() {
            self.committed_rows()
        } else {
            self.committed_rows()
                + self.user_shell_line_count()
                + self.error_line_count()
                + self.preview.line_count()
                + self.tools.line_count()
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
            entry.preview.layout_with_theme(self.view_width, &theme);
        }
    }
}
