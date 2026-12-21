use crate::{
    input::{self},
    transcript::{Rows, Transcript},
};
use ratatui_textarea::TextArea;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tars_app::application::{ManagedSession, MaterialVersion, PreparedCreate};
use tars_execution::session::WorkRef;
use tars_governance::{ApprovalReceiver, ClarificationDecision, ClarificationReceiver};

use super::prompts::{
    Key, MAX_INPUT_HISTORY, MAX_USER_SHELL_CARDS, PendingApproval, PendingClarification, PromptKind,
};
use super::shell_card::{
    ChildAgentLiveState, LiveEpisode, QueuedPrompt, ScrollAnchor, UserShellCard,
};
use super::trust_prompts::{
    WorkspaceAgentsTrustPrompt, WorkspaceConfigTrustPrompt, WorkspaceMcpTrustPrompt,
    WorkspaceRulesTrustPrompt,
};

pub(crate) struct Entry {
    pub(in super::super) key: Key,
    pub title: Option<String>,
    pub model: String,
    pub profile: Option<String>,
    pub updated_at_ms: u64,
    pub prompt_cache: bool,
    pub code_execution: Option<tars_kernel::definition::CodeExecutionSettings>,
    pub workspace_root: Option<std::path::PathBuf>,
    pub session: Option<ManagedSession>,
    pub(in super::super) prepared: Option<PreparedCreate>,
    pub busy: Option<&'static str>,
    pub(crate) busy_started_at: Option<Instant>,
    pub work: Option<WorkRef>,
    pub(crate) turn_in_flight: bool,
    pub(crate) turn_started_at: Option<Instant>,
    pub(crate) queued_prompts: VecDeque<QueuedPrompt>,
    pub(crate) queue_paused: bool,
    pub(crate) pending_images: Vec<tars_context::media::PreparedImage>,
    pub(crate) next_clipboard_image_seq: usize,
    pub execution: String,
    pub status: String,
    pub notice: String,
    /// UI-only error message from the most recent failed turn (never stored in Context).
    pub(crate) last_turn_error: Option<String>,
    pub(crate) last_turn_error_lines: Vec<ratatui::text::Line<'static>>,
    last_turn_error_width: u16,
    last_turn_error_theme: Option<crate::theme::Theme>,
    pub editor: TextArea<'static>,
    pub(crate) paste_store: input::PasteStore,
    pub(crate) input_history: Vec<String>,
    pub(crate) history_cursor: Option<usize>,
    pub(crate) history_saved_draft: String,
    pub(crate) history_saved_paste_store: input::PasteStore,
    pub transcript: Arc<Transcript>,
    pub preview: crate::preview::Preview,
    pub(crate) tools: super::super::tool_progress::ToolView,
    /// Expanded history before the current Context, lazily loaded.
    pub(crate) history: super::super::history::HistoryView,
    /// Wrapped rows of the loaded history display.
    pub(crate) history_rows: Option<Rows>,
    /// Scroll position to restore after earlier conversation is inserted above.
    pub(in super::super) history_anchor: Option<Option<usize>>,
    pub(in super::super) scroll_anchor: Option<ScrollAnchor>,
    #[cfg(test)]
    pub(in super::super) record_reads: usize,
    #[cfg(test)]
    pub(in super::super) artifact_reads: usize,
    pub(in super::super) progress: Option<super::super::progress::ProgressFeed>,
    pub rows: Option<Rows>,
    pub scroll: Option<usize>,
    /// Per-conversation disclosure and internal scroll state for persisted thinking blocks.
    pub(crate) thinking: crate::transcript::ThinkingState,
    /// Pending `(normalized_body, duration)` records captured from live streaming rounds.
    pub(crate) pending_thinking_durations: VecDeque<(String, std::time::Duration)>,
    /// Pending `(episode_tool_ids, duration)` worked records waiting for transcript commit.
    pub(crate) pending_worked_durations:
        VecDeque<(Vec<causa::kernel::BlockId>, std::time::Duration)>,
    /// Live working-episode state spanning unspoken tool rounds of the active turn.
    pub(crate) live_episode: LiveEpisode,
    /// Last known conversation width used for wrapping live episode lines outside `draw`.
    pub(crate) live_view_width: u16,
    pub(crate) has_unread_output: bool,
    pub(in super::super) material_version: Option<MaterialVersion>,
    pub(in super::super) requested_material_version: Option<MaterialVersion>,
    pub(in super::super) superseded_material_version: Option<MaterialVersion>,
    pub(in super::super) material_retry_after: Option<tokio::time::Instant>,
    pub(in super::super) repair_job: Option<causa::kernel::BlockId>,
    pub(in super::super) pending_repair_submit: Option<(
        causa::kernel::BlockId,
        super::super::repair::PendingRepairSubmit,
    )>,
    #[cfg(test)]
    pub(in super::super) material_reads: usize,
    pub(in super::super) refreshing: bool,
    pub(in super::super) wrapping: bool,
    pub(crate) approvals_rx: Option<ApprovalReceiver>,
    pub(crate) approval_queue: VecDeque<PendingApproval>,
    pub(crate) approval_reason: Option<String>,
    pub(crate) approval_scroll: usize,
    pub(crate) clarifications_rx: Option<ClarificationReceiver>,
    pub(crate) clarification_queue: VecDeque<PendingClarification>,
    pub(crate) workspace_rules_trust: Option<WorkspaceRulesTrustPrompt>,
    pub(crate) workspace_agents_trust: Option<WorkspaceAgentsTrustPrompt>,
    pub(crate) workspace_mcp_trust: Option<WorkspaceMcpTrustPrompt>,
    pub(crate) workspace_config_trust: Option<WorkspaceConfigTrustPrompt>,
    pub(crate) mcp_servers: Vec<tars_extensions::mcp::McpServerStatus>,
    pub(in super::super) session_events_rx:
        Option<tokio::sync::broadcast::Receiver<Arc<tars_execution::events::SessionEvent>>>,
    pub(crate) active_bg_count: usize,
    pub(crate) child_progress: Vec<ChildAgentLiveState>,
    pub(crate) known_agent_names: HashMap<String, String>,
    pub(crate) viewed_agent_id: Option<String>,
    pub(crate) viewed_agent_label: Option<String>,
    pub(in super::super) viewed_agent_dirty: bool,
    pub(crate) user_shell_running: Option<(String, Instant, bool)>,
    pub(crate) user_shell_cancel: Option<causa::kernel::CancellationToken>,
    pub(crate) user_shell_cards: Vec<UserShellCard>,
    user_shell_width: u16,
    user_shell_theme: Option<crate::theme::Theme>,
    pub(crate) pending_shell_context: Vec<String>,
    /// `App::provider_config_generation` active when this entry was created or opened.
    pub(crate) config_generation: u64,
}
impl Entry {
    pub(in super::super) fn new(id: String, model: String) -> Self {
        let updated_at_ms = tars_kernel::time::created_at_from_id(&id).unwrap_or(0);
        Self {
            key: Key { id, generation: 0 },
            title: None,
            model,
            profile: None,
            updated_at_ms,
            prompt_cache: true,
            code_execution: None,
            workspace_root: None,
            session: None,
            prepared: None,
            busy: None,
            busy_started_at: None,
            work: None,
            turn_in_flight: false,
            turn_started_at: None,
            queued_prompts: VecDeque::new(),
            queue_paused: false,
            pending_images: Vec::new(),
            next_clipboard_image_seq: 1,
            execution: "No work in this instance".into(),
            status: "Stored; F3 to open".into(),
            notice: String::new(),
            last_turn_error: None,
            last_turn_error_lines: Vec::new(),
            last_turn_error_width: 0,
            last_turn_error_theme: None,
            editor: input::editor(),
            paste_store: input::PasteStore::default(),
            input_history: Vec::new(),
            history_cursor: None,
            history_saved_draft: String::new(),
            history_saved_paste_store: input::PasteStore::default(),
            transcript: Arc::new(Transcript::default()),
            preview: crate::preview::Preview::default(),
            tools: super::super::tool_progress::ToolView::default(),
            history: super::super::history::HistoryView::new(),
            history_rows: None,
            history_anchor: None,
            scroll_anchor: None,
            #[cfg(test)]
            record_reads: 0,
            #[cfg(test)]
            artifact_reads: 0,
            progress: None,
            rows: None,
            scroll: None,
            thinking: crate::transcript::ThinkingState::default(),
            pending_thinking_durations: VecDeque::new(),
            pending_worked_durations: VecDeque::new(),
            live_episode: LiveEpisode::default(),
            live_view_width: 80,
            has_unread_output: false,
            material_version: None,
            requested_material_version: None,
            superseded_material_version: None,
            material_retry_after: None,
            repair_job: None,
            pending_repair_submit: None,
            #[cfg(test)]
            material_reads: 0,
            refreshing: false,
            wrapping: false,
            approvals_rx: None,
            approval_queue: VecDeque::new(),
            approval_reason: None,
            approval_scroll: 0,
            clarifications_rx: None,
            clarification_queue: VecDeque::new(),
            workspace_rules_trust: None,
            workspace_agents_trust: None,
            workspace_mcp_trust: None,
            workspace_config_trust: None,
            mcp_servers: Vec::new(),
            session_events_rx: None,
            active_bg_count: 0,
            child_progress: Vec::new(),
            known_agent_names: HashMap::new(),
            viewed_agent_id: None,
            viewed_agent_label: None,
            viewed_agent_dirty: false,
            user_shell_running: None,
            user_shell_cancel: None,
            user_shell_cards: Vec::new(),
            user_shell_width: 0,
            user_shell_theme: None,
            pending_shell_context: Vec::new(),
            config_generation: 0,
        }
    }
    pub(crate) fn record_pending_thinking_duration(
        &mut self,
        body: String,
        elapsed: std::time::Duration,
    ) {
        if body.trim().is_empty() {
            return;
        }
        if self.pending_thinking_durations.len() >= 64 {
            self.pending_thinking_durations.pop_front();
        }
        self.pending_thinking_durations.push_back((body, elapsed));
    }

    pub(crate) fn record_pending_worked_duration(
        &mut self,
        tool_ids: Vec<causa::kernel::BlockId>,
        elapsed: std::time::Duration,
    ) {
        if tool_ids.is_empty() {
            return;
        }
        if self.pending_worked_durations.len() >= 32 {
            self.pending_worked_durations.pop_front();
        }
        self.pending_worked_durations.push_back((tool_ids, elapsed));
    }

    pub(crate) fn sync_pending_thinking_durations(&mut self) {
        let match_chunk = |pending: &mut VecDeque<(String, std::time::Duration)>,
                           target: &str|
         -> Option<std::time::Duration> {
            let pos = pending.iter().position(|(recorded, _)| {
                recorded == target
                    || (recorded.len() >= crate::preview::MAX_REASONING_BYTES.saturating_sub(256)
                        && target.starts_with(recorded.as_str()))
            })?;
            pending.remove(pos).map(|(_, elapsed)| elapsed)
        };

        if !self.pending_thinking_durations.is_empty() {
            for segment in &self.transcript.segments {
                let crate::transcript::TranscriptSegment::Thinking(thinking) = segment else {
                    continue;
                };
                if thinking.kind != crate::transcript::ThinkingKind::Text {
                    continue;
                }
                if let Some((_, chunks)) = self
                    .transcript
                    .merged_thinking_bodies
                    .iter()
                    .find(|(id, _)| *id == thinking.block_id)
                {
                    for (chunk_idx, chunk_body) in chunks.iter().enumerate() {
                        if let Some(elapsed) =
                            match_chunk(&mut self.pending_thinking_durations, chunk_body)
                        {
                            self.thinking
                                .add_chunk_duration(thinking.block_id, chunk_idx, elapsed);
                        }
                    }
                    continue;
                }
                if self.thinking.duration(thinking.block_id).is_some() {
                    continue;
                }
                if let Some(elapsed) =
                    match_chunk(&mut self.pending_thinking_durations, &thinking.body)
                {
                    self.thinking.record_duration(thinking.block_id, elapsed);
                }
            }
        }

        if !self.pending_worked_durations.is_empty() {
            for (anchor_block_id, episode_tool_ids) in &self.transcript.closed_episode_tools {
                if self.thinking.worked_duration(*anchor_block_id).is_some() {
                    continue;
                }
                if let Some(pos) =
                    self.pending_worked_durations
                        .iter()
                        .position(|(recorded_ids, _)| {
                            recorded_ids.iter().any(|id| episode_tool_ids.contains(id))
                        })
                    && let Some((_, elapsed)) = self.pending_worked_durations.remove(pos)
                {
                    self.thinking
                        .record_worked_duration(*anchor_block_id, elapsed);
                }
            }
        }
    }

    pub(crate) fn front_prompt_kind(&self) -> Option<PromptKind> {
        match (
            self.approval_queue.front(),
            self.clarification_queue.front(),
        ) {
            (Some(a), Some(c)) => {
                if a.seq <= c.seq {
                    Some(PromptKind::Approval)
                } else {
                    Some(PromptKind::Clarification)
                }
            }
            (Some(_), None) => Some(PromptKind::Approval),
            (None, Some(_)) => Some(PromptKind::Clarification),
            (None, None) => None,
        }
    }

    pub(crate) fn has_pending_prompt(&self) -> bool {
        !self.approval_queue.is_empty() || !self.clarification_queue.is_empty()
    }

    pub(crate) fn pending_prompt_count(&self) -> usize {
        self.approval_queue.len() + self.clarification_queue.len()
    }

    pub(crate) fn clear_clarifications(&mut self, reason: Option<&str>) {
        while let Some(req) = self.clarification_queue.pop_front() {
            req.respond(ClarificationDecision::Cancelled {
                reason: reason.map(str::to_owned),
            });
        }
    }

    pub(crate) fn clear_clarifications_for_work(&mut self, work: &WorkRef, reason: Option<&str>) {
        let mut retained = VecDeque::with_capacity(self.clarification_queue.len());
        while let Some(req) = self.clarification_queue.pop_front() {
            if &req.request_work == work {
                req.respond(ClarificationDecision::Cancelled {
                    reason: reason.map(str::to_owned),
                });
            } else {
                retained.push_back(req);
            }
        }
        self.clarification_queue = retained;
    }

    pub fn id(&self) -> &str {
        &self.key.id
    }
    pub fn title(&self) -> Option<String> {
        self.session
            .as_ref()
            .and_then(|s| s.title())
            .or_else(|| self.title.clone())
    }
    pub fn model(&self) -> &str {
        &self.model
    }
    pub(crate) fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }
    pub fn updated_at_ms(&self) -> u64 {
        self.session
            .as_ref()
            .map(|s| s.updated_at_ms())
            .unwrap_or(self.updated_at_ms)
    }
    pub fn prompt_cache(&self) -> bool {
        self.session
            .as_ref()
            .map(|s| {
                s.effective_definition()
                    .unwrap_or_else(|| s.definition())
                    .prompt_cache
            })
            .unwrap_or(self.prompt_cache)
    }
    pub fn code_execution(&self) -> Option<tars_kernel::definition::CodeExecutionSettings> {
        self.session
            .as_ref()
            .and_then(|s| {
                s.effective_definition()
                    .unwrap_or_else(|| s.definition())
                    .code_execution
            })
            .or(self.code_execution)
    }
    pub(crate) fn effective_workspace_root(&self) -> Option<PathBuf> {
        self.session
            .as_ref()
            .and_then(|s| {
                s.effective_definition()
                    .unwrap_or_else(|| s.definition())
                    .workspace_root
            })
            .or_else(|| self.workspace_root.clone())
    }
    pub(crate) fn has_text_draft(&self) -> bool {
        self.editor.lines().iter().any(|line| !line.is_empty()) || !self.paste_store.is_empty()
    }
    pub fn has_draft(&self) -> bool {
        self.has_text_draft() || !self.pending_images.is_empty()
    }

    pub(crate) fn error_line_count(&self) -> usize {
        self.last_turn_error_lines.len()
    }

    pub(crate) fn set_turn_error(
        &mut self,
        error: Option<String>,
        view_width: u16,
        theme: &crate::theme::Theme,
    ) {
        self.last_turn_error = error;
        self.rebuild_turn_error_lines(view_width, theme);
    }

    pub(crate) fn refresh_turn_error_lines(
        &mut self,
        view_width: u16,
        theme: &crate::theme::Theme,
    ) {
        let target_width = view_width.max(24);
        if self.last_turn_error.is_some()
            && (self.last_turn_error_width != target_width
                || self.last_turn_error_theme != Some(*theme))
        {
            self.rebuild_turn_error_lines(target_width, theme);
        }
    }

    pub(crate) fn rebuild_turn_error_lines(
        &mut self,
        view_width: u16,
        theme: &crate::theme::Theme,
    ) {
        let Some(error) = &self.last_turn_error else {
            self.last_turn_error_lines.clear();
            self.last_turn_error_width = 0;
            self.last_turn_error_theme = None;
            return;
        };
        let target_width = view_width.max(24);
        let escaped = tars_governance::escape_untrusted_text(error);
        let indent = [ratatui::text::Span::raw("  ")];
        let mut lines = Vec::new();
        for raw_line in escaped.split('\n') {
            let text = if lines.is_empty() {
                format!("{} {raw_line}", crate::theme::TOOL_ERR_GLYPH)
            } else {
                format!("  {raw_line}")
            };
            let wrapped = crate::markdown::wrap_styled_line(
                ratatui::text::Line::from(vec![ratatui::text::Span::styled(
                    text,
                    ratatui::style::Style::default().fg(theme.err),
                )]),
                usize::from(target_width),
                &indent,
            );
            lines.extend(wrapped);
        }
        if !lines.is_empty() {
            lines.push(ratatui::text::Line::default());
        }
        self.last_turn_error_lines = lines;
        self.last_turn_error_width = target_width;
        self.last_turn_error_theme = Some(*theme);
    }

    pub(crate) fn set_busy(&mut self, label: &'static str, now: Instant) {
        if self.busy != Some(label) || self.busy_started_at.is_none() {
            self.busy_started_at = Some(now);
        }
        self.busy = Some(label);
    }

    pub(crate) fn clear_busy(&mut self) {
        self.busy = None;
        self.busy_started_at = None;
    }

    pub(crate) fn sync_busy_started_at(&mut self, now: Instant) {
        if self.busy.is_some() {
            self.busy_started_at.get_or_insert(now);
        } else {
            self.busy_started_at = None;
        }
    }

    pub(crate) fn is_turn_running(&self) -> bool {
        self.busy.is_none()
            && (self.turn_in_flight
                || self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.status().active_work.is_some()))
    }

    pub(crate) fn user_shell_line_count(&self) -> usize {
        if self.viewed_agent_id.is_some() {
            0
        } else {
            self.user_shell_cards
                .iter()
                .map(|card| card.styled_lines.len())
                .sum()
        }
    }

    pub(crate) fn push_user_shell_card(
        &mut self,
        card: UserShellCard,
        view_width: u16,
        theme: &crate::theme::Theme,
    ) {
        if self.user_shell_cards.len() >= MAX_USER_SHELL_CARDS {
            let drop_count = self.user_shell_cards.len() + 1 - MAX_USER_SHELL_CARDS;
            self.user_shell_cards.drain(..drop_count);
        }
        self.user_shell_cards.push(card);
        self.user_shell_width = view_width.max(24);
        self.user_shell_theme = Some(*theme);
    }

    pub(crate) fn refresh_user_shell_lines(
        &mut self,
        view_width: u16,
        theme: &crate::theme::Theme,
    ) {
        let target_width = view_width.max(24);
        if !self.user_shell_cards.is_empty()
            && (self.user_shell_width != target_width || self.user_shell_theme != Some(*theme))
        {
            self.rebuild_user_shell_lines(target_width, theme);
        }
    }

    pub(crate) fn rebuild_user_shell_lines(
        &mut self,
        view_width: u16,
        theme: &crate::theme::Theme,
    ) {
        if self.user_shell_cards.is_empty() {
            self.user_shell_width = 0;
            self.user_shell_theme = None;
            return;
        }
        let target_width = view_width.max(24);
        for card in &mut self.user_shell_cards {
            card.rebuild_lines(target_width, theme);
        }
        self.user_shell_width = target_width;
        self.user_shell_theme = Some(*theme);
    }

    pub(crate) fn child_progress_line_count(&self) -> usize {
        self.child_progress.len().min(3)
    }

    pub(crate) fn is_turn_or_shell_active(&self) -> bool {
        self.is_turn_running()
            || self.user_shell_running.is_some()
            || self.user_shell_cancel.is_some()
    }

    pub(crate) fn is_animating(&self) -> bool {
        self.is_turn_running()
            || self.user_shell_running.is_some()
            || self.preview.is_active()
            || self.busy.is_some()
            || self.active_bg_count > 0
            || !self.child_progress.is_empty()
            || self.tools.has_active_calls()
            || self.execution == "Running (background wakeup)"
    }

    pub(crate) fn reset_history_cursor(&mut self) {
        self.history_cursor = None;
        self.history_saved_draft.clear();
        self.history_saved_paste_store.clear();
    }

    pub(crate) fn push_input_history(&mut self, text: &str) {
        let trimmed = text.trim();
        if !trimmed.is_empty() && self.input_history.last().map(String::as_str) != Some(trimmed) {
            if self.input_history.len() >= MAX_INPUT_HISTORY {
                self.input_history.remove(0);
            }
            self.input_history.push(trimmed.to_owned());
        }
        self.reset_history_cursor();
    }

    pub(crate) fn step_history_up(&mut self) -> bool {
        if self.viewed_agent_id.is_some()
            || self.input_history.is_empty()
            || self.editor.cursor().0 != 0
        {
            return false;
        }
        let next = match self.history_cursor {
            None => {
                self.history_saved_draft = self.editor.lines().join("\n");
                self.history_saved_paste_store = std::mem::take(&mut self.paste_store);
                self.input_history.len() - 1
            }
            Some(idx) => {
                self.paste_store.clear();
                idx.saturating_sub(1)
            }
        };
        self.history_cursor = Some(next);
        input::set_editor_text(&mut self.editor, &self.input_history[next], true);
        true
    }

    pub(crate) fn step_history_down(&mut self) -> bool {
        let Some(idx) = self.history_cursor else {
            return false;
        };
        let last_line = self.editor.lines().len().saturating_sub(1);
        if self.viewed_agent_id.is_some() || self.editor.cursor().0 != last_line {
            return false;
        }
        if idx + 1 < self.input_history.len() {
            let next = idx + 1;
            self.history_cursor = Some(next);
            self.paste_store.clear();
            input::set_editor_text(&mut self.editor, &self.input_history[next], false);
        } else {
            self.history_cursor = None;
            let draft = std::mem::take(&mut self.history_saved_draft);
            self.paste_store = std::mem::take(&mut self.history_saved_paste_store);
            input::set_editor_text(&mut self.editor, &draft, false);
        }
        true
    }
}
