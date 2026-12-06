use super::prompts::USER_SHELL_PREVIEW_LINES;
use std::time::Instant;

#[derive(Clone, Debug)]
pub(crate) struct ScrollAnchor {
    pub(crate) index: usize,
    pub(crate) rows: Vec<String>,
}

/// Live inline progress summary for one active child agent in the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChildAgentLiveState {
    pub(crate) agent_id: String,
    pub(crate) name: String,
    pub(crate) operation_id: String,
    pub(crate) status_label: String,
    pub(crate) started_at: Instant,
}

/// Lightweight conversation card for one completed or backgrounded `!` / `!!` user shell run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UserShellCard {
    pub(crate) command: String,
    pub(crate) silent: bool,
    pub(crate) sandboxed: bool,
    pub(crate) exit_code: Option<i32>,
    pub(crate) signal: Option<i32>,
    pub(crate) output: String,
    pub(crate) truncated: bool,
    pub(crate) cancelled: bool,
    pub(crate) timed_out: bool,
    pub(crate) background_command_id: Option<String>,
    pub(crate) wall_time_ms: u64,
    pub(crate) escaped_lines: Vec<String>,
    pub(crate) styled_lines: Vec<ratatui::text::Line<'static>>,
}

impl UserShellCard {
    pub(crate) fn from_result(
        result: &tars_app::application::UserShellResult,
        silent: bool,
        view_width: u16,
        theme: &crate::theme::Theme,
    ) -> Self {
        let escaped_lines = result
            .output
            .lines()
            .map(tars_app::permission::escape_untrusted_text)
            .collect();
        let mut card = Self {
            command: result.command.clone(),
            silent,
            sandboxed: result.sandboxed,
            exit_code: result.exit_code,
            signal: result.signal,
            output: result.output.clone(),
            truncated: result.truncated,
            cancelled: result.cancelled,
            timed_out: result.timed_out,
            background_command_id: result.background_command_id.clone(),
            wall_time_ms: result.wall_time_ms,
            escaped_lines,
            styled_lines: Vec::new(),
        };
        card.rebuild_lines(view_width, theme);
        card
    }

    pub(crate) fn from_error(
        command: String,
        silent: bool,
        error: String,
        view_width: u16,
        theme: &crate::theme::Theme,
    ) -> Self {
        let escaped_lines = error
            .lines()
            .map(tars_app::permission::escape_untrusted_text)
            .collect();
        let mut card = Self {
            command,
            silent,
            sandboxed: false,
            exit_code: None,
            signal: None,
            output: error,
            truncated: false,
            cancelled: false,
            timed_out: false,
            background_command_id: None,
            wall_time_ms: 0,
            escaped_lines,
            styled_lines: Vec::new(),
        };
        card.rebuild_lines(view_width, theme);
        card
    }

    pub(crate) fn rebuild_lines(&mut self, view_width: u16, theme: &crate::theme::Theme) {
        use crate::theme as ui_theme;
        use ratatui::{
            style::{Modifier, Style},
            text::{Line, Span},
        };

        let target_width = usize::from(view_width.max(24));
        let cmd = crate::transcript::display_single_line(&self.command);
        let (glyph, tone_color, status_text) = if let Some(bg_id) = &self.background_command_id {
            let escaped_id = tars_app::permission::escape_untrusted_text(bg_id);
            (
                ui_theme::TOOL_OK_GLYPH,
                theme.warn,
                format!("moved to background: {escaped_id}"),
            )
        } else if self.cancelled {
            (ui_theme::TOOL_ERR_GLYPH, theme.warn, "cancelled".to_owned())
        } else if self.timed_out {
            (ui_theme::TOOL_ERR_GLYPH, theme.warn, "timed out".to_owned())
        } else if let Some(sig) = self.signal {
            (ui_theme::TOOL_ERR_GLYPH, theme.err, format!("signal {sig}"))
        } else if let Some(code) = self.exit_code {
            let timing = if self.wall_time_ms >= 1000 {
                format!("{:.1}s", self.wall_time_ms as f64 / 1000.0)
            } else {
                format!("{}ms", self.wall_time_ms)
            };
            if code == 0 {
                (
                    ui_theme::TOOL_OK_GLYPH,
                    theme.ok,
                    format!("exit 0 · {timing}"),
                )
            } else {
                (
                    ui_theme::TOOL_ERR_GLYPH,
                    theme.err,
                    format!("exit {code} · {timing}"),
                )
            }
        } else {
            (ui_theme::TOOL_ERR_GLYPH, theme.err, "failed".to_owned())
        };

        let rail_span = Span::styled(ui_theme::RAIL_PREFIX, Style::default().fg(theme.muted));
        let rail_indent = [rail_span.clone()];
        let mut lines = Vec::new();

        let (prefix, prefix_color) = if self.silent {
            ("! ", theme.warn)
        } else {
            ("!! ", theme.shell_attach)
        };
        let header = Line::from(vec![
            Span::styled(format!("{glyph} "), Style::default().fg(tone_color)),
            Span::styled(
                prefix,
                Style::default()
                    .fg(prefix_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                cmd,
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" · {status_text}"), Style::default().fg(tone_color)),
        ]);
        lines.extend(crate::markdown::wrap_styled_line(
            header,
            target_width,
            &rail_indent,
        ));

        let context_note = if self.background_command_id.is_some() {
            "Local shell · moved to background"
        } else if self.exit_code.is_none()
            && self.signal.is_none()
            && !self.cancelled
            && !self.timed_out
        {
            "Local shell · not executed"
        } else if self.silent {
            "Local shell · output stays local (not sent)"
        } else {
            "Output will be included in your next message"
        };
        let meta_text = if self.sandboxed
            || self.background_command_id.is_some()
            || (self.exit_code.is_none() && self.signal.is_none())
        {
            context_note.to_owned()
        } else {
            format!("{context_note} · unsandboxed")
        };
        let note_color = if !self.silent
            && self.background_command_id.is_none()
            && (self.exit_code.is_some()
                || self.signal.is_some()
                || self.cancelled
                || self.timed_out)
        {
            theme.shell_attach
        } else {
            theme.muted
        };
        lines.extend(crate::markdown::wrap_styled_line(
            Line::from(vec![
                rail_span.clone(),
                Span::styled(meta_text, Style::default().fg(note_color)),
            ]),
            target_width,
            &rail_indent,
        ));

        let preview_color = if tone_color == theme.err {
            theme.err
        } else {
            theme.primary
        };
        let shown_count = self.escaped_lines.len().min(USER_SHELL_PREVIEW_LINES);
        for line_text in &self.escaped_lines[..shown_count] {
            let line = Line::from(vec![
                rail_span.clone(),
                Span::styled(line_text.clone(), Style::default().fg(preview_color)),
            ]);
            lines.extend(crate::markdown::wrap_styled_line(
                line,
                target_width,
                &rail_indent,
            ));
        }
        let extra_lines = self
            .escaped_lines
            .len()
            .saturating_sub(USER_SHELL_PREVIEW_LINES);
        if extra_lines > 0 || self.truncated {
            let note = if extra_lines > 0 {
                format!("… ({extra_lines} more line(s) omitted)")
            } else {
                "… (output truncated)".to_owned()
            };
            lines.extend(crate::markdown::wrap_styled_line(
                Line::from(vec![
                    rail_span,
                    Span::styled(note, Style::default().fg(theme.muted)),
                ]),
                target_width,
                &rail_indent,
            ));
        }
        lines.push(Line::default());
        self.styled_lines = lines;
    }
}

/// A prompt queued for automatic submission once the active turn completes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueuedPrompt {
    /// Text body of the prompt (may be empty for image-only prompts).
    pub text: String,
    /// Verified raster images attached to this prompt.
    pub images: Vec<tars_app::media::PreparedImage>,
}

impl QueuedPrompt {
    /// Create a queued prompt with text and/or attached images.
    pub(crate) fn new(
        text: impl Into<String>,
        images: Vec<tars_app::media::PreparedImage>,
    ) -> Self {
        Self {
            text: text.into(),
            images,
        }
    }
}

impl From<String> for QueuedPrompt {
    fn from(text: String) -> Self {
        Self {
            text,
            images: Vec::new(),
        }
    }
}

impl From<&str> for QueuedPrompt {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            images: Vec::new(),
        }
    }
}

/// Settled Working Episode + intermediate assistant commentary archived mid-turn
/// when new tool work starts after spoken text.
pub(crate) struct ArchivedLiveEpisode {
    pub(crate) include_committed_tail: bool,
    pub(crate) thinking_body: String,
    pub(crate) thinking_elapsed: Option<std::time::Duration>,
    pub(crate) owned_tool_ids: std::collections::HashSet<causa::kernel::BlockId>,
    pub(crate) worked_elapsed: Option<std::time::Duration>,
    pub(crate) commentary_text: String,
}

/// Per-turn unspoken Working Episode tracking across multiple tool rounds.
#[derive(Default)]
pub(crate) struct LiveEpisode {
    pub(crate) archived: Vec<ArchivedLiveEpisode>,
    pub(crate) started_at: Option<Instant>,
    pub(crate) round_reasonings: Vec<(String, std::time::Duration)>,
    pub(crate) tool_ids: Vec<causa::kernel::BlockId>,
    pub(crate) closed_worked_elapsed: Option<std::time::Duration>,
    pub(crate) closed_by_text_in_round: bool,
}

impl LiveEpisode {
    pub(crate) fn reset_turn(&mut self) {
        *self = Self::default();
    }
}
