//! Bounded transient tool state; complete content comes from material cache.
use crate::render::theme::{self, Theme};
use causa::kernel::ToolResultStatus;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tars_core::session::{ToolPhase, ToolProgress, ToolProgressSnapshot};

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
            self.corrected = false;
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

    #[cfg(test)]
    pub(crate) fn call_elapsed(
        &self,
        call_block_id: causa::kernel::BlockId,
        now: Instant,
    ) -> Option<Duration> {
        let idx = self
            .calls
            .iter()
            .position(|call| call.call_block_id == call_block_id)?;
        let timing = self.timings.get(idx)?;
        let effective_now = timing.paused_at.unwrap_or(now);
        Some(
            timing
                .finished_at
                .unwrap_or(effective_now)
                .saturating_duration_since(timing.started_at)
                .saturating_sub(timing.paused_duration),
        )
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
        enum Item<'a> {
            Committed {
                card: &'a crate::transcript::ToolCardData,
                foldable: bool,
            },
            Live {
                idx: usize,
                title: String,
                foldable: bool,
            },
        }
        impl Item<'_> {
            fn foldable_title(&self) -> Option<&str> {
                match self {
                    Self::Committed {
                        card,
                        foldable: true,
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
            let foldable =
                card.tone == crate::transcript::ToolCardTone::Ok && card.rail_lines.is_empty();
            items.push(Item::Committed { card, foldable });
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
            items.push(Item::Live {
                idx,
                title: self.friendly_title_at(idx),
                foldable: self.is_foldable_success(idx),
            });
        }

        let wrap_width = max_width.max(1);
        let mut cursor = 0;
        while cursor < items.len() {
            if items[cursor].foldable_title().is_some() {
                let mut end = cursor + 1;
                while end < items.len() && items[end].foldable_title().is_some() {
                    end += 1;
                }
                if end - cursor >= 2 {
                    let parts = crate::transcript::fold_activity_parts(
                        items[cursor..end].iter().filter_map(Item::foldable_title),
                    );
                    if max_width == usize::MAX {
                        let mut dummy = Vec::new();
                        crate::transcript::wrap_activity_parts(
                            &parts,
                            indented,
                            usize::MAX / 2,
                            theme,
                            &mut dummy,
                        );
                        lines.extend(dummy);
                    } else {
                        crate::transcript::wrap_activity_parts(
                            &parts, indented, wrap_width, theme, &mut lines,
                        );
                    }
                    cursor = end;
                    continue;
                }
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
