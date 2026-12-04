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

    pub fn line_count(&self) -> usize {
        usize::from(self.lost > 0 || self.truncated) + self.calls.len()
    }

    pub fn styled_lines(
        &self,
        now: Instant,
        spinner_frame: usize,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::with_capacity(self.line_count());
        if self.lost > 0 || self.truncated {
            lines.push(Line::styled(
                format!(
                    "Tool observations incomplete · {} lost{}{}",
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
        let spinner = theme::SPINNER_FRAMES[spinner_frame % theme::SPINNER_FRAMES.len()];
        for (idx, call) in self.calls.iter().enumerate() {
            let timing = self.timings.get(idx).copied().unwrap_or(ToolTiming {
                started_at: now,
                finished_at: None,
                paused_at: None,
                paused_duration: Duration::ZERO,
            });
            let is_waiting_approval =
                call.phase == ToolPhase::Waiting && timing.paused_at.is_some();
            let effective_now = timing.paused_at.unwrap_or(now);
            let elapsed = timing
                .finished_at
                .unwrap_or(effective_now)
                .saturating_duration_since(timing.started_at)
                .saturating_sub(timing.paused_duration);
            let elapsed_str = format!("{:.1}s", elapsed.as_secs_f64());

            let parsed_args =
                serde_json::from_str::<serde_json::Value>(&call.arguments_summary).ok();
            let (title, target) = crate::transcript::friendly_tool_title_and_target(
                &call.tool_name,
                parsed_args.as_ref(),
                Some(&call.arguments_summary),
                None,
            );

            let (glyph, glyph_color, phase_label, is_active) = match call.phase {
                ToolPhase::Waiting | ToolPhase::Running => (spinner, theme.accent, None, true),
                ToolPhase::Returned | ToolPhase::Committed if call.operation_not_started => (
                    theme::TOOL_WARN_GLYPH,
                    theme.warn,
                    Some("not executed"),
                    false,
                ),
                ToolPhase::Returned | ToolPhase::Committed
                    if call.status == Some(ToolResultStatus::UnknownOutcome) =>
                {
                    (
                        theme::TOOL_WARN_GLYPH,
                        theme.warn,
                        Some("result unknown"),
                        false,
                    )
                }
                ToolPhase::Returned | ToolPhase::Committed => {
                    let (g, c) = terminal_status_glyph(&call.status, theme);
                    (g, c, friendly_status_label(&call.status), false)
                }
                ToolPhase::NotStarted => (
                    theme::TOOL_WARN_GLYPH,
                    theme.warn,
                    Some("not executed"),
                    false,
                ),
                ToolPhase::Unknown => (
                    theme::TOOL_WARN_GLYPH,
                    theme.warn,
                    Some("result unknown"),
                    false,
                ),
            };

            let provenance = call
                .permission_decision
                .as_ref()
                .and_then(|decision| decision.rule_summary())
                .map(|summary| format!(" · {}", crate::transcript::display_single_line(&summary)))
                .unwrap_or_default();

            let mut spans = vec![
                Span::styled(format!("{glyph} "), Style::default().fg(glyph_color)),
                Span::styled(title, Style::default().add_modifier(Modifier::BOLD)),
            ];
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
            // When paused for user approval, show explicit waiting status
            // instead of counting human confirmation time as tool duration.
            if is_waiting_approval {
                spans.push(Span::styled(
                    " · waiting for approval",
                    Style::default().fg(theme.muted),
                ));
            } else if (is_active || phase_label.is_some()) && elapsed.as_millis() >= 100 {
                spans.push(Span::styled(
                    format!(" · {elapsed_str}"),
                    Style::default().fg(theme.muted),
                ));
            }
            if !provenance.is_empty() {
                spans.push(Span::styled(provenance, Style::default().fg(theme.muted)));
            }
            lines.push(Line::from(spans));
        }
        lines
    }

    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        let now = self
            .timings
            .iter()
            .filter_map(|t| t.finished_at.or(Some(t.started_at)))
            .max()
            .unwrap_or_else(Instant::now);
        self.styled_lines(now, 0, &Theme::dark())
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
