use super::super::state::Entry;
use super::{
    ActiveEpisodeRendered, ConversationViewport, ThinkingRenderSpec, push_episode_thinking_lines,
};
use std::time::Instant;

impl Entry {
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
                &crate::theme::Theme::dark(),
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
        theme: &crate::theme::Theme,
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
            && !self.preview.has_active_server_tools()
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
                    &crate::theme::Theme::dark(),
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
