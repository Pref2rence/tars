//! Bounded transient tool state; complete content comes from material cache.
use crate::theme::{self, Theme};
use causa::kernel::ToolResultStatus;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tars_execution::session::{ToolPhase, ToolProgress, ToolProgressSnapshot};

const MAX_CALLS: usize = 128;

#[derive(Clone, Copy, Debug)]
struct ToolTiming {
    started_at: Instant,
    finished_at: Option<Instant>,
    paused_at: Option<Instant>,
    paused_duration: Duration,
}

fn is_terminal_phase(phase: ToolPhase) -> bool {
    matches!(
        phase,
        ToolPhase::Returned | ToolPhase::Committed | ToolPhase::NotStarted | ToolPhase::Unknown
    )
}

#[derive(Default)]
pub(crate) struct ToolView {
    pub calls: Vec<ToolProgress>,
    timings: Vec<ToolTiming>,
    pub lost: u64,
    pub truncated: bool,
    pub corrected: bool,
}

impl ToolView {
    pub fn apply(&mut self, call: &ToolProgress, now: Instant) {
        if let Some(idx) = self.calls.iter().position(|previous| {
            previous.invocation_id == call.invocation_id
                && previous.call_block_id == call.call_block_id
        }) {
            // A delayed advisory return must never undo observed commit.
            if self.calls[idx].phase == ToolPhase::Committed && call.phase != ToolPhase::Committed {
                return;
            }
            self.calls[idx] = call.clone();
            if call.phase != ToolPhase::Waiting
                && let Some(paused_at) = self.timings[idx].paused_at.take()
            {
                self.timings[idx].paused_duration += now.saturating_duration_since(paused_at);
            }
            if is_terminal_phase(call.phase) {
                self.timings[idx].finished_at.get_or_insert(now);
            } else {
                self.timings[idx].finished_at = None;
            }
        } else if self.calls.len() < MAX_CALLS {
            self.calls.push(call.clone());
            self.timings.push(ToolTiming {
                started_at: now,
                finished_at: is_terminal_phase(call.phase).then_some(now),
                paused_at: None,
                paused_duration: Duration::ZERO,
            });
        } else {
            self.truncated = true;
        }
    }

    pub fn reconcile(&mut self, snapshot: &ToolProgressSnapshot, now: Instant) {
        let mut previous_timings: HashMap<_, ToolTiming> = self
            .calls
            .drain(..)
            .zip(self.timings.drain(..))
            .map(|(call, timing)| ((call.invocation_id, call.call_block_id), timing))
            .collect();
        self.truncated = snapshot.truncated || snapshot.calls.len() > MAX_CALLS;
        for call in snapshot.calls.iter().take(MAX_CALLS) {
            let mut timing = previous_timings
                .remove(&(call.invocation_id.clone(), call.call_block_id))
                .unwrap_or(ToolTiming {
                    started_at: now,
                    finished_at: None,
                    paused_at: None,
                    paused_duration: Duration::ZERO,
                });
            if call.phase != ToolPhase::Waiting
                && let Some(paused_at) = timing.paused_at.take()
            {
                timing.paused_duration += now.saturating_duration_since(paused_at);
            }
            if is_terminal_phase(call.phase) {
                timing.finished_at.get_or_insert(now);
            } else {
                timing.finished_at = None;
            }
            self.calls.push(call.clone());
            self.timings.push(timing);
        }
        self.corrected = true;
    }

    /// Pause elapsed timers on queued/waiting tools while a human confirmation
    /// or clarification card is open so human reading time is never billed as
    /// tool execution duration.
    pub fn sync_human_wait(&mut self, waiting_for_human: bool, now: Instant) {
        for (call, timing) in self.calls.iter().zip(self.timings.iter_mut()) {
            if call.phase == ToolPhase::Waiting && waiting_for_human {
                timing.paused_at.get_or_insert(now);
            } else if let Some(paused_at) = timing.paused_at.take() {
                timing.paused_duration += now.saturating_duration_since(paused_at);
            }
        }
    }

    /// Drop calls already represented by committed materials (paired or unpaired).
    ///
    /// Material views arrive after each committed tool round and at turn end;
    /// removing those calls keeps the live strip from duplicating transcript
    /// cards, including the cancelled/unpaired case.
    pub fn retain_calls_not_in(
        &mut self,
        committed: &std::collections::HashSet<causa::kernel::BlockId>,
    ) {
        let mut index = 0;
        while index < self.calls.len() {
            if committed.contains(&self.calls[index].call_block_id) {
                self.calls.remove(index);
                self.timings.remove(index);
            } else {
                index += 1;
            }
        }
        if self.calls.is_empty() {
            self.lost = 0;
            self.truncated = false;
        }
    }

    pub fn has_active_calls(&self) -> bool {
        self.calls
            .iter()
            .any(|call| matches!(call.phase, ToolPhase::Waiting | ToolPhase::Running))
    }

    pub fn active_calls(&self) -> impl Iterator<Item = &ToolProgress> {
        self.calls
            .iter()
            .filter(|call| matches!(call.phase, ToolPhase::Waiting | ToolPhase::Running))
    }

    pub(crate) fn is_foldable_success(&self, idx: usize) -> bool {
        let Some(call) = self.calls.get(idx) else {
            return false;
        };
        matches!(call.phase, ToolPhase::Returned | ToolPhase::Committed)
            && !call.operation_not_started
            && call.status == Some(ToolResultStatus::Succeeded)
            && !matches!(call.tool_name.as_str(), "write_file" | "edit_file")
            && call
                .permission_decision
                .as_ref()
                .and_then(|decision| decision.rule_summary())
                .is_none()
    }

    pub(crate) fn friendly_title_at(&self, idx: usize) -> String {
        let call = &self.calls[idx];
        let parsed_args = serde_json::from_str::<serde_json::Value>(&call.arguments_summary).ok();
        let (title, _) = crate::transcript::friendly_tool_title_and_target(
            &call.tool_name,
            parsed_args.as_ref(),
            Some(&call.arguments_summary),
            None,
        );
        title
    }

    #[cfg(test)]
    pub fn styled_lines(&self, now: Instant, theme: &Theme) -> Vec<Line<'static>> {
        self.styled_episode_lines_for(&[], |_| true, true, false, usize::MAX, now, theme)
    }

    /// Render settled `committed_tail` cards followed by settled/terminal `self.calls`
    /// scoped to one archived or trailing Working Episode, folding contiguous successful
    /// rail-free calls.
    ///
    /// Active (`Waiting` / `Running`) calls stay out of the Episode transcript area and
    /// are surfaced in the bottom activity bar / approval card instead, avoiding both
    /// duplicate live command rows and pop-in/pop-out height churn.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn styled_episode_lines_for(
        &self,
        committed_tail: &[crate::transcript::ToolCardData],
        include_call_id: impl Fn(causa::kernel::BlockId) -> bool,
        show_warnings: bool,
        indented: bool,
        max_width: usize,
        now: Instant,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        enum EditOutcome {
            Ok,
            Rejected,
        }
        enum Item<'a> {
            Committed {
                card: &'a crate::transcript::ToolCardData,
                foldable: bool,
                edit_outcome: Option<EditOutcome>,
            },
            Live {
                idx: usize,
                title: String,
                foldable: bool,
                edit_outcome: Option<EditOutcome>,
            },
        }
        impl Item<'_> {
            fn edit_outcome(&self) -> Option<&EditOutcome> {
                match self {
                    Self::Committed { edit_outcome, .. } | Self::Live { edit_outcome, .. } => {
                        edit_outcome.as_ref()
                    }
                }
            }

            fn foldable_title(&self) -> Option<&str> {
                match self {
                    Self::Committed {
                        card,
                        foldable: true,
                        ..
                    } => Some(card.title.as_str()),
                    Self::Live {
                        title,
                        foldable: true,
                        ..
                    } => Some(title.as_str()),
                    _ => None,
                }
            }
        }

        let mut lines = Vec::new();
        if show_warnings && (self.lost > 0 || self.truncated) {
            let prefix = if indented { "  " } else { "" };
            lines.push(Line::styled(
                format!(
                    "{prefix}Tool observations incomplete · {} lost{}{}",
                    self.lost,
                    if self.truncated {
                        " · bounded view"
                    } else {
                        ""
                    },
                    if self.corrected {
                        " · corrected from final facts"
                    } else {
                        ""
                    }
                ),
                Style::default().fg(theme.warn),
            ));
        }

        let mut items: Vec<Item<'_>> = Vec::with_capacity(committed_tail.len() + self.calls.len());
        for card in committed_tail {
            let is_edit = matches!(card.title.as_str(), "Edit" | "Write");
            let edit_outcome = if is_edit && card.rail_lines.is_empty() {
                if card.tone == crate::transcript::ToolCardTone::Ok {
                    Some(EditOutcome::Ok)
                } else if card.tone == crate::transcript::ToolCardTone::Err
                    && card.summary.as_deref() == Some("rejected")
                {
                    Some(EditOutcome::Rejected)
                } else {
                    None
                }
            } else {
                None
            };
            let foldable =
                card.tone == crate::transcript::ToolCardTone::Ok && card.rail_lines.is_empty();
            items.push(Item::Committed {
                card,
                foldable,
                edit_outcome,
            });
        }
        for idx in 0..self.calls.len() {
            let call = &self.calls[idx];
            if matches!(call.phase, ToolPhase::Waiting | ToolPhase::Running) {
                continue;
            }
            let live_id = call.call_block_id;
            if !include_call_id(live_id)
                || committed_tail
                    .iter()
                    .any(|card| card.call_block_id == Some(live_id))
            {
                continue;
            }
            let title = self.friendly_title_at(idx);
            let is_edit = matches!(title.as_str(), "Edit" | "Write");
            let no_rule = call
                .permission_decision
                .as_ref()
                .and_then(|decision| decision.rule_summary())
                .is_none();
            let edit_outcome = if is_edit
                && matches!(call.phase, ToolPhase::Returned | ToolPhase::Committed)
                && !call.operation_not_started
                && no_rule
            {
                match call.status {
                    Some(ToolResultStatus::Succeeded) => Some(EditOutcome::Ok),
                    Some(ToolResultStatus::Rejected) => Some(EditOutcome::Rejected),
                    _ => None,
                }
            } else {
                None
            };
            items.push(Item::Live {
                idx,
                title,
                foldable: self.is_foldable_success(idx),
                edit_outcome,
            });
        }

        let mut edit_ok_files = std::collections::HashSet::new();
        let mut edit_ok_calls = 0usize;
        let mut edit_rejected = 0usize;
        let mut first_edit_idx: Option<usize> = None;
        for (pos, item) in items.iter().enumerate() {
            if let Some(outcome) = item.edit_outcome() {
                first_edit_idx.get_or_insert(pos);
                match outcome {
                    EditOutcome::Ok => {
                        edit_ok_calls += 1;
                        let target = match item {
                            Item::Committed { card, .. } => card.target.clone(),
                            Item::Live { idx, .. } => {
                                let call = &self.calls[*idx];
                                let parsed_args = serde_json::from_str::<serde_json::Value>(
                                    &call.arguments_summary,
                                )
                                .ok();
                                crate::transcript::friendly_tool_title_and_target(
                                    &call.tool_name,
                                    parsed_args.as_ref(),
                                    Some(&call.arguments_summary),
                                    None,
                                )
                                .1
                            }
                        };
                        let key = target
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("<edit:{pos}>"));
                        edit_ok_files.insert(key);
                    }
                    EditOutcome::Rejected => edit_rejected += 1,
                }
            }
        }
        let fold_edits = edit_ok_calls + edit_rejected >= 2;
        let edit_ok_file_count = edit_ok_files.len();
        let edit_summary_width = if max_width == usize::MAX {
            usize::MAX / 2
        } else {
            max_width.max(1)
        };

        let non_edit_titles: Vec<&str> = items
            .iter()
            .filter(|item| item.edit_outcome().is_none())
            .filter_map(Item::foldable_title)
            .collect();
        let first_activity_idx = items
            .iter()
            .position(|item| item.edit_outcome().is_none() && item.foldable_title().is_some());
        let fold_activity = non_edit_titles.len() >= 2;

        let wrap_width = max_width.max(1);
        let mut cursor = 0;
        while cursor < items.len() {
            if fold_edits && items[cursor].edit_outcome().is_some() {
                if Some(cursor) == first_edit_idx {
                    crate::transcript::wrap_edit_summary_line(
                        edit_ok_file_count,
                        edit_rejected,
                        indented,
                        edit_summary_width,
                        theme,
                        &mut lines,
                    );
                }
                cursor += 1;
                continue;
            }
            if fold_activity
                && items[cursor].edit_outcome().is_none()
                && items[cursor].foldable_title().is_some()
            {
                if Some(cursor) == first_activity_idx {
                    let parts =
                        crate::transcript::fold_activity_parts(non_edit_titles.iter().copied());
                    crate::transcript::wrap_activity_parts(
                        &parts,
                        indented,
                        if max_width == usize::MAX {
                            usize::MAX / 2
                        } else {
                            wrap_width
                        },
                        theme,
                        &mut lines,
                    );
                }
                cursor += 1;
                continue;
            }
            match &items[cursor] {
                Item::Committed { card, .. } => {
                    let mut owned = (*card).clone();
                    owned.indented = indented;
                    if max_width == usize::MAX {
                        crate::transcript::wrap_tool_card(
                            &owned,
                            usize::MAX / 2,
                            theme,
                            &mut lines,
                        );
                    } else {
                        crate::transcript::wrap_tool_card(&owned, wrap_width, theme, &mut lines);
                    }
                }
                Item::Live { idx, .. } => {
                    lines.push(self.format_live_call_line(*idx, indented, now, theme));
                }
            }
            cursor += 1;
        }
        lines
    }

    fn format_live_call_line(
        &self,
        idx: usize,
        indented: bool,
        now: Instant,
        theme: &Theme,
    ) -> Line<'static> {
        let call = &self.calls[idx];
        let timing = self.timings.get(idx).copied().unwrap_or(ToolTiming {
            started_at: now,
            finished_at: None,
            paused_at: None,
            paused_duration: Duration::ZERO,
        });
        let effective_now = timing.paused_at.unwrap_or(now);
        let elapsed = timing
            .finished_at
            .unwrap_or(effective_now)
            .saturating_duration_since(timing.started_at)
            .saturating_sub(timing.paused_duration);
        let elapsed_str = format!("{:.1}s", elapsed.as_secs_f64());

        let parsed_args = serde_json::from_str::<serde_json::Value>(&call.arguments_summary).ok();
        let (title, target) = crate::transcript::friendly_tool_title_and_target(
            &call.tool_name,
            parsed_args.as_ref(),
            Some(&call.arguments_summary),
            None,
        );

        let (glyph, glyph_color, phase_label) = match call.phase {
            ToolPhase::Returned | ToolPhase::Committed if call.operation_not_started => {
                (theme::TOOL_WARN_GLYPH, theme.warn, Some("not executed"))
            }
            ToolPhase::Returned | ToolPhase::Committed
                if call.status == Some(ToolResultStatus::UnknownOutcome) =>
            {
                (theme::TOOL_WARN_GLYPH, theme.warn, Some("result unknown"))
            }
            ToolPhase::Returned | ToolPhase::Committed => {
                let (g, c) = terminal_status_glyph(&call.status, theme);
                (g, c, friendly_status_label(&call.status))
            }
            ToolPhase::NotStarted => (theme::TOOL_WARN_GLYPH, theme.warn, Some("not executed")),
            ToolPhase::Unknown => (theme::TOOL_WARN_GLYPH, theme.warn, Some("result unknown")),
            ToolPhase::Waiting | ToolPhase::Running => {
                unreachable!("active tool calls are filtered out of episode content lines")
            }
        };

        let provenance = call
            .permission_decision
            .as_ref()
            .and_then(|decision| decision.rule_summary())
            .map(|summary| format!(" · {}", crate::transcript::display_single_line(&summary)))
            .unwrap_or_default();

        let mut spans = Vec::new();
        if indented {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(
            format!("{glyph} "),
            Style::default().fg(glyph_color),
        ));
        spans.push(Span::styled(
            title,
            Style::default().add_modifier(Modifier::BOLD),
        ));
        if let Some(target) = target
            && !target.is_empty()
        {
            spans.push(Span::styled(
                format!("  {target}"),
                Style::default().fg(theme.muted),
            ));
        }
        let meta_color = if glyph_color == theme.err {
            theme.err
        } else if glyph_color == theme.warn {
            theme.warn
        } else {
            theme.muted
        };
        if let Some(label) = phase_label {
            spans.push(Span::styled(
                format!(" · {label}"),
                Style::default().fg(meta_color),
            ));
        }
        // Success speaks for itself: no phase label and no `0.0s`.
        if phase_label.is_some() && elapsed.as_millis() >= 100 {
            spans.push(Span::styled(
                format!(" · {elapsed_str}"),
                Style::default().fg(theme.muted),
            ));
        }
        if !provenance.is_empty() {
            spans.push(Span::styled(provenance, Style::default().fg(theme.muted)));
        }
        Line::from(spans)
    }

    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        let now = self
            .timings
            .iter()
            .filter_map(|t| t.finished_at.or(Some(t.started_at)))
            .max()
            .unwrap_or_else(Instant::now);
        self.styled_lines(now, &Theme::dark())
            .into_iter()
            .map(|line| {
                line.spans
                    .into_iter()
                    .map(|s| s.content.into_owned())
                    .collect::<String>()
            })
            .collect()
    }
}

fn friendly_status_label(status: &Option<ToolResultStatus>) -> Option<&'static str> {
    match status {
        Some(ToolResultStatus::Succeeded) | None => None,
        Some(ToolResultStatus::Failed) => Some("failed"),
        Some(ToolResultStatus::Rejected) => Some("rejected"),
        Some(ToolResultStatus::Cancelled) => Some("cancelled"),
        Some(ToolResultStatus::TimedOut) => Some("timed out"),
        Some(ToolResultStatus::UnknownOutcome) => Some("result unknown"),
    }
}

fn terminal_status_glyph(
    status: &Option<ToolResultStatus>,
    theme: &Theme,
) -> (&'static str, ratatui::style::Color) {
    match status {
        Some(
            ToolResultStatus::Failed
            | ToolResultStatus::Rejected
            | ToolResultStatus::Cancelled
            | ToolResultStatus::TimedOut,
        ) => (theme::TOOL_ERR_GLYPH, theme.err),
        Some(ToolResultStatus::UnknownOutcome) => (theme::TOOL_WARN_GLYPH, theme.warn),
        _ => (theme::TOOL_DONE_GLYPH, theme.ok),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(
        name: &str,
        args: &str,
        status: ToolResultStatus,
        phase: ToolPhase,
    ) -> ToolProgress {
        ToolProgress {
            invocation_id: causa::kernel::InvocationId {
                turn_id: causa::kernel::TurnId::new("t1"),
                round_id: causa::kernel::RoundId(1),
            },
            call_block_id: causa::runtime::new_block_id(),
            tool_name: name.to_owned(),
            arguments_summary: args.to_owned(),
            phase,
            status: Some(status),
            permission_decision: None,
            operation_not_started: false,
        }
    }

    #[test]
    fn folds_interleaved_edit_and_write_calls_with_rejected_count() {
        let mut view = ToolView::default();
        let now = Instant::now();
        let calls = [
            progress(
                "edit_file",
                r#"{"path":"src/input.rs"}"#,
                ToolResultStatus::Rejected,
                ToolPhase::Returned,
            ),
            progress(
                "edit_file",
                r#"{"path":"src/state.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
            progress(
                "read_file",
                r#"{"path":"src/a.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
            progress(
                "read_file",
                r#"{"path":"src/b.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
            progress(
                "edit_file",
                r#"{"path":"src/input.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
            progress(
                "read_file",
                r#"{"path":"src/c.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
            progress(
                "run_command",
                r#"{"command":"cargo test"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
            progress(
                "edit_file",
                r#"{"path":"src/surface.rs"}"#,
                ToolResultStatus::Rejected,
                ToolPhase::Returned,
            ),
            progress(
                "edit_file",
                r#"{"path":"src/state.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
            progress(
                "write_file",
                r#"{"path":"src/new.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
        ];
        for call in &calls {
            view.apply(call, now);
        }

        let lines = view.lines();
        assert_eq!(
            lines,
            vec![
                "◆ Edited 3 files, 2 rejected",
                "◆ Explored 3 files, 1 command",
            ],
            "{lines:?}"
        );
    }

    #[test]
    fn elapsed_duration_formats_minutes_and_hours() {
        use crate::transcript::format_elapsed;
        assert_eq!(format_elapsed(Duration::from_millis(57_400)), "57.4s");
        assert_eq!(format_elapsed(Duration::from_secs(76)), "1m 16s");
        assert_eq!(format_elapsed(Duration::from_secs(175)), "2m 55s");
        assert_eq!(format_elapsed(Duration::from_secs(3720)), "1h 2m");
    }

    #[test]
    fn keeps_single_edit_visible_and_folds_all_rejected_edits() {
        let mut single = ToolView::default();
        let now = Instant::now();
        single.apply(
            &progress(
                "edit_file",
                r#"{"path":"src/only.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
            now,
        );
        let single_lines = single.lines();
        assert_eq!(single_lines.len(), 1, "{single_lines:?}");
        assert!(single_lines[0].contains("src/only.rs"), "{single_lines:?}");

        let mut rejected = ToolView::default();
        for _ in 0..2 {
            rejected.apply(
                &progress(
                    "edit_file",
                    r#"{"path":"src/deny.rs"}"#,
                    ToolResultStatus::Rejected,
                    ToolPhase::Returned,
                ),
                now,
            );
        }
        assert_eq!(rejected.lines(), vec!["✗ Edit  2 files · rejected"]);
    }

    #[test]
    fn does_not_fold_failed_edit_into_summary() {
        let mut view = ToolView::default();
        let now = Instant::now();
        for call in [
            progress(
                "edit_file",
                r#"{"path":"src/a.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
            progress(
                "edit_file",
                r#"{"path":"src/broken.rs"}"#,
                ToolResultStatus::Failed,
                ToolPhase::Returned,
            ),
            progress(
                "edit_file",
                r#"{"path":"src/b.rs"}"#,
                ToolResultStatus::Succeeded,
                ToolPhase::Returned,
            ),
        ] {
            view.apply(&call, now);
        }
        let lines = view.lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0], "◆ Edited 2 files");
        assert!(lines[1].contains("src/broken.rs"), "{lines:?}");
        assert!(lines[1].contains("failed"), "{lines:?}");
    }
}
