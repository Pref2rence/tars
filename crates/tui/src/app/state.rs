use super::Clock;
use super::jobs::Message;
use crate::{
    input::{self, FolderTrustWizard},
    options::Options,
    transcript::{Rows, Transcript},
};
use ratatui_textarea::TextArea;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tars_core::application::{ManagedSession, MaterialVersion, PreparedCreate, SessionHost};
use tars_core::permission::{
    ApprovalDecision, ApprovalOrigin, ApprovalReceiver, ApprovalRequest, ApprovalSubject,
    ClarificationAnswer, ClarificationDecision, ClarificationQuestion, ClarificationReceiver,
    ClarificationRequest, PermissionMode,
};
use tars_core::session::WorkRef;
use tokio::task::JoinSet;

// Limits UI-owned in-flight work/results; core separately limits active instances.
pub(super) const MAX_JOBS: usize = 64;
pub(super) const MAX_INPUT_HISTORY: usize = 100;
pub(crate) const MAX_QUEUED_PROMPTS: usize = 8;
pub(crate) const MAX_USER_SHELL_CARDS: usize = 128;
pub(crate) const USER_SHELL_PREVIEW_LINES: usize = 12;

/// How long keys are ignored after sensitive confirmation content appears or
/// changes without a key press, so keys typed for something else do not decide it.
pub(crate) const CONFIRM_GUARD_WINDOW: Duration = Duration::from_millis(500);

/// Grace window after a `Ctrl+C` cancellation during which an idle `Ctrl+C`
/// arms exit confirmation instead of quitting immediately.
pub(crate) const CTRL_C_EXIT_GRACE_WINDOW: Duration = Duration::from_millis(1500);

/// Minimum active turn duration before emitting a terminal desktop notification.
pub(crate) const NOTIFY_MIN_TURN_DURATION: Duration = Duration::from_secs(5);

/// Armable window that ignores keys until it expires.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GuardWindow {
    until: Option<Instant>,
}

impl GuardWindow {
    pub(crate) const fn new() -> Self {
        Self { until: None }
    }

    pub(crate) fn arm(&mut self, now: Instant, duration: Duration) {
        self.until = Some(now + duration);
    }

    pub(crate) fn disarm(&mut self) {
        self.until = None;
    }

    pub(crate) fn is_guarded(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// Disarm once expired and report it, so the caller can redraw the hint.
    pub(crate) fn check_expired(&mut self, now: Instant) -> bool {
        if self.until.is_some_and(|until| now >= until) {
            self.until = None;
            true
        } else {
            false
        }
    }
}

static NEXT_APPROVAL_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_PROMPT_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_approval_id() -> u64 {
    NEXT_APPROVAL_ID.fetch_add(1, Ordering::Relaxed)
}

fn next_prompt_seq() -> u64 {
    NEXT_PROMPT_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub(crate) const MAX_CLARIFICATION_CUSTOM_CHARS: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptKind {
    Approval,
    Clarification,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Key {
    pub id: String,
    pub generation: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct VisibleApproval {
    pub session_id: String,
    pub kind: PromptKind,
    pub request_id: u64,
}

/// Approval request held by the TUI until the reviewer answers.
pub(crate) struct PendingApproval {
    pub(crate) id: u64,
    pub(crate) seq: u64,
    pub(crate) origin: ApprovalOrigin,
    pub(crate) tool_name: String,
    pub(crate) mode: PermissionMode,
    pub(crate) subject: ApprovalSubject,
    reply: Box<dyn FnOnce(ApprovalDecision) + Send>,
    pub(super) notified: bool,
}

impl PendingApproval {
    pub(crate) fn from_request(request: ApprovalRequest) -> Self {
        Self {
            id: next_approval_id(),
            seq: next_prompt_seq(),
            origin: ApprovalOrigin::new(request.agent_id, request.agent_name, request.operation_id),
            tool_name: request.tool_name,
            mode: request.mode,
            subject: request.subject,
            reply: Box::new(move |decision| {
                let _ = request.reply.send(decision);
            }),
            notified: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn mock<F>(
        tool_name: String,
        mode: PermissionMode,
        subject: ApprovalSubject,
        on_reply: F,
    ) -> Self
    where
        F: FnOnce(ApprovalDecision) + Send + 'static,
    {
        Self::mock_with_origin(
            tool_name,
            mode,
            subject,
            ApprovalOrigin::new("", "main", ""),
            on_reply,
        )
    }

    #[cfg(test)]
    pub(crate) fn mock_with_origin<F>(
        tool_name: String,
        mode: PermissionMode,
        subject: ApprovalSubject,
        origin: ApprovalOrigin,
        on_reply: F,
    ) -> Self
    where
        F: FnOnce(ApprovalDecision) + Send + 'static,
    {
        Self {
            id: next_approval_id(),
            seq: next_prompt_seq(),
            origin,
            tool_name,
            mode,
            subject,
            reply: Box::new(on_reply),
            notified: false,
        }
    }

    pub(crate) fn respond(self, decision: ApprovalDecision) {
        (self.reply)(decision);
    }
}

/// Interactive `ask_user` clarification prompt held by the TUI until answered or cancelled.
pub(crate) struct PendingClarification {
    pub(crate) id: u64,
    pub(crate) seq: u64,
    pub(crate) origin: ApprovalOrigin,
    pub(crate) request_work: WorkRef,
    pub(crate) questions: Vec<ClarificationQuestion>,
    pub(crate) current_question: usize,
    pub(crate) cursor: usize,
    pub(crate) single_selections: Vec<Option<usize>>,
    pub(crate) multi_selections: Vec<Vec<bool>>,
    pub(crate) custom_texts: Vec<Option<String>>,
    pub(crate) custom_editing: bool,
    pub(crate) custom_draft: String,
    pub(crate) scroll: usize,
    pub(crate) follow_cursor: bool,
    reply: Box<dyn FnOnce(ClarificationDecision) + Send>,
    pub(super) notified: bool,
}

impl PendingClarification {
    pub(crate) fn from_request(request: ClarificationRequest) -> Self {
        let count = request.questions.len();
        let multi_selections = request
            .questions
            .iter()
            .map(|q| vec![false; q.options.len()])
            .collect();
        Self {
            id: next_approval_id(),
            seq: next_prompt_seq(),
            origin: ApprovalOrigin::new(request.agent_id, request.agent_name, request.operation_id),
            request_work: request.work,
            questions: request.questions,
            current_question: 0,
            cursor: 0,
            single_selections: vec![None; count],
            multi_selections,
            custom_texts: vec![None; count],
            custom_editing: false,
            custom_draft: String::new(),
            scroll: 0,
            follow_cursor: true,
            reply: Box::new(move |decision| {
                let _ = request.reply.send(decision);
            }),
            notified: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn mock_with_origin<F>(
        questions: Vec<ClarificationQuestion>,
        origin: ApprovalOrigin,
        request_work: WorkRef,
        on_reply: F,
    ) -> Self
    where
        F: FnOnce(ClarificationDecision) + Send + 'static,
    {
        let count = questions.len();
        let multi_selections = questions
            .iter()
            .map(|q| vec![false; q.options.len()])
            .collect();
        Self {
            id: next_approval_id(),
            seq: next_prompt_seq(),
            origin,
            request_work,
            questions,
            current_question: 0,
            cursor: 0,
            single_selections: vec![None; count],
            multi_selections,
            custom_texts: vec![None; count],
            custom_editing: false,
            custom_draft: String::new(),
            scroll: 0,
            follow_cursor: true,
            reply: Box::new(on_reply),
            notified: false,
        }
    }

    pub(crate) fn current(&self) -> Option<&ClarificationQuestion> {
        self.questions.get(self.current_question)
    }

    pub(crate) fn step_to(&mut self, next_idx: usize) {
        if next_idx >= self.questions.len() {
            return;
        }
        self.current_question = next_idx;
        self.custom_editing = false;
        self.custom_draft = self.custom_texts[next_idx].clone().unwrap_or_default();
        self.scroll = 0;
        self.follow_cursor = true;
        let q = &self.questions[next_idx];
        self.cursor = if !q.multi_select {
            if let Some(idx) = self.single_selections[next_idx] {
                idx.min(q.options.len().saturating_sub(1))
            } else if self.custom_texts[next_idx].is_some() && q.allow_custom {
                q.options.len()
            } else {
                0
            }
        } else if let Some(first_checked) = self.multi_selections[next_idx]
            .iter()
            .position(|checked| *checked)
        {
            first_checked
        } else if self.custom_texts[next_idx].is_some() && q.allow_custom {
            q.options.len()
        } else {
            0
        };
    }

    pub(crate) fn build_answers(&self) -> Vec<ClarificationAnswer> {
        self.questions
            .iter()
            .enumerate()
            .map(|(q_idx, question)| {
                let custom_text = self.custom_texts.get(q_idx).and_then(|c| c.clone());
                let (selected_indices, selected_labels) = if question.multi_select {
                    let flags = self.multi_selections.get(q_idx);
                    let mut indices = Vec::new();
                    let mut labels = Vec::new();
                    for (opt_idx, opt) in question.options.iter().enumerate() {
                        if flags.is_some_and(|f| f.get(opt_idx).copied().unwrap_or(false)) {
                            indices.push(opt_idx);
                            labels.push(opt.label.clone());
                        }
                    }
                    (indices, labels)
                } else if custom_text.is_some() {
                    (Vec::new(), Vec::new())
                } else if let Some(opt_idx) = self
                    .single_selections
                    .get(q_idx)
                    .copied()
                    .flatten()
                    .filter(|&idx| idx < question.options.len())
                {
                    (vec![opt_idx], vec![question.options[opt_idx].label.clone()])
                } else {
                    (Vec::new(), Vec::new())
                };
                ClarificationAnswer {
                    question_id: question.id.clone(),
                    question_index: q_idx,
                    selected_indices,
                    selected_labels,
                    custom_text,
                }
            })
            .collect()
    }

    pub(crate) fn respond(self, decision: ClarificationDecision) {
        (self.reply)(decision);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceTrustLineKind {
    Plain,
    Rule,
    RuleOutsideSandbox,
    Heading,
    DiffAdd,
    DiffRemove,
    DiffHunk,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceTrustLine {
    pub(crate) kind: WorkspaceTrustLineKind,
    pub(crate) text: String,
}

/// Untrusted workspace `.tars/permissions.toml` allow-rules prompt shown on open.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceRulesTrustPrompt {
    pub(crate) file_path: std::path::PathBuf,
    pub(crate) has_outside_sandbox: bool,
    pub(crate) body_lines: Vec<WorkspaceTrustLine>,
    pub(crate) scroll: usize,
}

impl WorkspaceRulesTrustPrompt {
    pub(crate) fn from_report(
        report: &tars_core::application::WorkspaceRulesReport,
    ) -> Option<Self> {
        if report.allow_rules.is_empty() || !report.can_trust {
            return None;
        }
        let file_path = report
            .file_path
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from(".tars/permissions.toml"));
        let mut has_outside_sandbox = false;
        let mut body_lines = Vec::new();
        for rule in &report.allow_rules {
            let prefix = tars_core::permission::escape_untrusted_text(&rule.prefix.join(" "));
            if rule.outside_sandbox {
                has_outside_sandbox = true;
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::RuleOutsideSandbox,
                    text: format!("  allow: {prefix}  [OUTSIDE SANDBOX]"),
                });
            } else {
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::Rule,
                    text: format!("  allow: {prefix}"),
                });
            }
        }
        if let Some(diff) = &report.diff {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: String::new(),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Heading,
                text: "Changes since last trusted version:".into(),
            });
            for line in diff.lines() {
                let escaped = tars_core::permission::escape_untrusted_text(line);
                let kind = if escaped.starts_with('+') && !escaped.starts_with("+++") {
                    WorkspaceTrustLineKind::DiffAdd
                } else if escaped.starts_with('-') && !escaped.starts_with("---") {
                    WorkspaceTrustLineKind::DiffRemove
                } else if escaped.starts_with("@@") {
                    WorkspaceTrustLineKind::DiffHunk
                } else {
                    WorkspaceTrustLineKind::Plain
                };
                body_lines.push(WorkspaceTrustLine {
                    kind,
                    text: escaped,
                });
            }
        }
        Some(Self {
            file_path,
            has_outside_sandbox,
            body_lines,
            scroll: 0,
        })
    }
}

/// Untrusted workspace `.tars/agents/*.md` preset trust prompt shown on open.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceAgentsTrustPrompt {
    pub(crate) agents_dir: std::path::PathBuf,
    pub(crate) body_lines: Vec<WorkspaceTrustLine>,
    pub(crate) scroll: usize,
}

impl WorkspaceAgentsTrustPrompt {
    pub(crate) fn from_report(report: &tars_core::agents::WorkspaceAgentsReport) -> Option<Self> {
        if report.trusted || report.untrusted_agents.is_empty() || !report.can_trust {
            return None;
        }
        let agents_dir = report
            .agents_dir
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from(".tars/agents"));
        let mut body_lines = Vec::with_capacity(report.untrusted_agents.len());
        for name in &report.untrusted_agents {
            let escaped = tars_core::permission::escape_untrusted_text(name);
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Rule,
                text: format!("  agent: {escaped}"),
            });
        }
        if !report.diagnostics.is_empty() {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: String::new(),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Heading,
                text: "Diagnostics while scanning .tars/agents/:".into(),
            });
            for diag in &report.diagnostics {
                let path =
                    tars_core::permission::escape_untrusted_text(&diag.path.display().to_string());
                let msg = tars_core::permission::escape_untrusted_text(&diag.message);
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::Plain,
                    text: format!("  {path}: {msg}"),
                });
            }
        }
        Some(Self {
            agents_dir,
            body_lines,
            scroll: 0,
        })
    }
}

/// Untrusted or malformed workspace `.tars/mcp.json` trust prompt shown on open.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceMcpTrustPrompt {
    pub(crate) file_path: std::path::PathBuf,
    pub(crate) malformed_reason: Option<String>,
    pub(crate) body_lines: Vec<WorkspaceTrustLine>,
    pub(crate) scroll: usize,
}

impl WorkspaceMcpTrustPrompt {
    pub(crate) fn from_open(
        report: &tars_core::WorkspaceMcpReport,
        prompt: Option<&tars_core::WorkspaceMcpTrustPrompt>,
    ) -> Option<Self> {
        let prompt = prompt?;
        if report.trusted {
            return None;
        }
        if !report.can_trust && prompt.malformed_reason.is_none() {
            return None;
        }
        let file_path = report
            .file_path
            .clone()
            .unwrap_or_else(|| prompt.workspace_root.join(".tars").join("mcp.json"));
        let mut body_lines = Vec::new();
        if let Some(reason) = &prompt.malformed_reason {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::RuleOutsideSandbox,
                text: format!(
                    "  error: {}",
                    tars_core::permission::escape_untrusted_text(reason)
                ),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: "  Zero workspace MCP servers were started. Fix .tars/mcp.json and reopen, or press n / Esc.".into(),
            });
        }
        for server in &prompt.servers {
            let id = tars_core::permission::escape_untrusted_text(&server.id);
            let (transport, target) = if let Some(cmd) = &server.command {
                let cmd_esc = tars_core::permission::escape_untrusted_text(cmd);
                let target = if server.args.is_empty() {
                    cmd_esc
                } else {
                    let args: Vec<String> = server
                        .args
                        .iter()
                        .map(|a| tars_core::permission::escape_untrusted_text(a))
                        .collect();
                    format!("{cmd_esc} {}", args.join(" "))
                };
                ("stdio", target)
            } else if let Some(url) = &server.url {
                ("http", tars_core::permission::escape_untrusted_text(url))
            } else {
                ("unknown", String::new())
            };
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Rule,
                text: format!("  server: {id} ({transport}) -> {target}"),
            });
            let approval = match server.approval {
                tars_core::definition::McpApproval::Prompt => "prompt",
                tars_core::definition::McpApproval::Writes => "writes",
                tars_core::definition::McpApproval::Approve => "approve",
            };
            let mut details = vec![format!("approval={approval}")];
            if !server.env.is_empty() {
                let keys: Vec<String> = server
                    .env
                    .keys()
                    .map(|k| tars_core::permission::escape_untrusted_text(k))
                    .collect();
                details.push(format!("env=[{}]", keys.join(", ")));
            }
            if !server.headers.is_empty() {
                let keys: Vec<String> = server
                    .headers
                    .keys()
                    .map(|k| tars_core::permission::escape_untrusted_text(k))
                    .collect();
                details.push(format!("headers=[{}]", keys.join(", ")));
            }
            if server.required {
                details.push("required".into());
            }
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: format!("    {}", details.join(" · ")),
            });
        }
        if let Some(diff) = &prompt.diff {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: String::new(),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Heading,
                text: "Changes since last trusted version:".into(),
            });
            for line in diff.lines() {
                let escaped = tars_core::permission::escape_untrusted_text(line);
                let kind = if escaped.starts_with('+') && !escaped.starts_with("+++") {
                    WorkspaceTrustLineKind::DiffAdd
                } else if escaped.starts_with('-') && !escaped.starts_with("---") {
                    WorkspaceTrustLineKind::DiffRemove
                } else if escaped.starts_with("@@") {
                    WorkspaceTrustLineKind::DiffHunk
                } else {
                    WorkspaceTrustLineKind::Plain
                };
                body_lines.push(WorkspaceTrustLine {
                    kind,
                    text: escaped,
                });
            }
        }
        Some(Self {
            file_path,
            malformed_reason: prompt.malformed_reason.clone(),
            body_lines,
            scroll: 0,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum VisibleWorkspaceTrustKind {
    Rules,
    Agents,
    Mcp,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct VisibleWorkspaceTrust {
    pub(super) key: Key,
    pub(super) kind: VisibleWorkspaceTrustKind,
}

#[derive(Clone, Debug)]
pub(super) struct ScrollAnchor {
    pub(super) index: usize,
    pub(super) rows: Vec<String>,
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
        result: &tars_core::application::UserShellResult,
        silent: bool,
        view_width: u16,
        theme: &crate::render::theme::Theme,
    ) -> Self {
        let escaped_lines = result
            .output
            .lines()
            .map(tars_core::permission::escape_untrusted_text)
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
        theme: &crate::render::theme::Theme,
    ) -> Self {
        let escaped_lines = error
            .lines()
            .map(tars_core::permission::escape_untrusted_text)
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

    pub(crate) fn rebuild_lines(&mut self, view_width: u16, theme: &crate::render::theme::Theme) {
        use crate::render::theme as ui_theme;
        use ratatui::{
            style::{Modifier, Style},
            text::{Line, Span},
        };

        let target_width = usize::from(view_width.max(24));
        let cmd = crate::transcript::display_single_line(&self.command);
        let (glyph, tone_color, status_text) = if let Some(bg_id) = &self.background_command_id {
            let escaped_id = tars_core::permission::escape_untrusted_text(bg_id);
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
    pub images: Vec<tars_core::media::PreparedImage>,
}

impl QueuedPrompt {
    /// Create a queued prompt with text and/or attached images.
    pub(crate) fn new(
        text: impl Into<String>,
        images: Vec<tars_core::media::PreparedImage>,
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

pub(crate) struct Entry {
    pub(super) key: Key,
    pub title: Option<String>,
    pub model: String,
    pub profile: Option<String>,
    pub updated_at_ms: u64,
    pub prompt_cache: bool,
    pub code_execution: Option<tars_core::definition::CodeExecutionSettings>,
    pub workspace_root: Option<std::path::PathBuf>,
    pub session: Option<ManagedSession>,
    pub(super) prepared: Option<PreparedCreate>,
    pub busy: Option<&'static str>,
    pub(crate) busy_started_at: Option<Instant>,
    pub work: Option<WorkRef>,
    pub(crate) turn_in_flight: bool,
    pub(crate) turn_started_at: Option<Instant>,
    pub(crate) queued_prompts: VecDeque<QueuedPrompt>,
    pub(crate) queue_paused: bool,
    pub(crate) pending_images: Vec<tars_core::media::PreparedImage>,
    pub(crate) next_clipboard_image_seq: usize,
    pub execution: String,
    pub status: String,
    pub notice: String,
    /// UI-only error message from the most recent failed turn (never stored in Context).
    pub(crate) last_turn_error: Option<String>,
    pub(crate) last_turn_error_lines: Vec<ratatui::text::Line<'static>>,
    last_turn_error_width: u16,
    last_turn_error_theme: Option<crate::render::theme::Theme>,
    pub editor: TextArea<'static>,
    pub(crate) paste_store: input::PasteStore,
    pub(crate) input_history: Vec<String>,
    pub(crate) history_cursor: Option<usize>,
    pub(crate) history_saved_draft: String,
    pub(crate) history_saved_paste_store: input::PasteStore,
    pub transcript: Arc<Transcript>,
    pub preview: crate::preview::Preview,
    pub(crate) tools: super::tool_progress::ToolView,
    /// Expanded history before the current Context, lazily loaded.
    pub(crate) history: super::history::HistoryView,
    /// Wrapped rows of the loaded history display.
    pub(crate) history_rows: Option<Rows>,
    /// Scroll position to restore after earlier conversation is inserted above.
    pub(super) history_anchor: Option<Option<usize>>,
    pub(super) scroll_anchor: Option<ScrollAnchor>,
    #[cfg(test)]
    pub(super) record_reads: usize,
    #[cfg(test)]
    pub(super) artifact_reads: usize,
    pub(super) progress: Option<super::progress::ProgressFeed>,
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
    pub(super) material_version: Option<MaterialVersion>,
    pub(super) requested_material_version: Option<MaterialVersion>,
    pub(super) superseded_material_version: Option<MaterialVersion>,
    pub(super) material_retry_after: Option<tokio::time::Instant>,
    pub(super) repair_job: Option<causa::kernel::BlockId>,
    pub(super) pending_repair_submit:
        Option<(causa::kernel::BlockId, super::repair::PendingRepairSubmit)>,
    #[cfg(test)]
    pub(super) material_reads: usize,
    pub(super) refreshing: bool,
    pub(super) wrapping: bool,
    pub(crate) approvals_rx: Option<ApprovalReceiver>,
    pub(crate) approval_queue: VecDeque<PendingApproval>,
    pub(crate) approval_reason: Option<String>,
    pub(crate) approval_scroll: usize,
    pub(crate) clarifications_rx: Option<ClarificationReceiver>,
    pub(crate) clarification_queue: VecDeque<PendingClarification>,
    pub(crate) workspace_rules_trust: Option<WorkspaceRulesTrustPrompt>,
    pub(crate) workspace_agents_trust: Option<WorkspaceAgentsTrustPrompt>,
    pub(crate) workspace_mcp_trust: Option<WorkspaceMcpTrustPrompt>,
    pub(crate) mcp_servers: Vec<tars_core::McpServerStatus>,
    pub(super) session_events_rx:
        Option<tokio::sync::broadcast::Receiver<Arc<tars_core::events::SessionEvent>>>,
    pub(crate) active_bg_count: usize,
    pub(crate) child_progress: Vec<ChildAgentLiveState>,
    pub(crate) known_agent_names: HashMap<String, String>,
    pub(crate) viewed_agent_id: Option<String>,
    pub(crate) viewed_agent_label: Option<String>,
    pub(super) viewed_agent_dirty: bool,
    pub(crate) user_shell_running: Option<(String, Instant, bool)>,
    pub(crate) user_shell_cancel: Option<causa::kernel::CancellationToken>,
    pub(crate) user_shell_cards: Vec<UserShellCard>,
    user_shell_width: u16,
    user_shell_theme: Option<crate::render::theme::Theme>,
    pub(crate) pending_shell_context: Vec<String>,
    /// `App::provider_config_generation` active when this entry was created or opened.
    pub(crate) config_generation: u64,
}
impl Entry {
    pub(super) fn new(id: String, model: String) -> Self {
        let updated_at_ms = tars_core::created_at_from_id(&id).unwrap_or(0);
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
            tools: super::tool_progress::ToolView::default(),
            history: super::history::HistoryView::new(),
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
    pub fn code_execution(&self) -> Option<tars_core::definition::CodeExecutionSettings> {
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
        theme: &crate::render::theme::Theme,
    ) {
        self.last_turn_error = error;
        self.rebuild_turn_error_lines(view_width, theme);
    }

    pub(crate) fn refresh_turn_error_lines(
        &mut self,
        view_width: u16,
        theme: &crate::render::theme::Theme,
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
        theme: &crate::render::theme::Theme,
    ) {
        let Some(error) = &self.last_turn_error else {
            self.last_turn_error_lines.clear();
            self.last_turn_error_width = 0;
            self.last_turn_error_theme = None;
            return;
        };
        let target_width = view_width.max(24);
        let escaped = tars_core::permission::escape_untrusted_text(error);
        let indent = [ratatui::text::Span::raw("  ")];
        let mut lines = Vec::new();
        for raw_line in escaped.split('\n') {
            let text = if lines.is_empty() {
                format!("{} {raw_line}", crate::render::theme::TOOL_ERR_GLYPH)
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
        theme: &crate::render::theme::Theme,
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
        theme: &crate::render::theme::Theme,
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
        theme: &crate::render::theme::Theme,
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
pub(crate) enum Confirmation {
    Quit { has_drafts: bool, has_queue: bool },
    Close { has_draft: bool, has_queue: bool },
    Discard,
    DeleteSession { id: String, label: String },
}

/// Floating `@` workspace path completion popup state anchored above the composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AtPopupState {
    pub(crate) query: String,
    pub(crate) candidates: Vec<tars_core::workspace::WorkspacePathCandidate>,
    pub(crate) selected: usize,
    pub(crate) line_idx: usize,
    pub(crate) token_start: usize,
    pub(crate) cursor_byte: usize,
}

/// In-conversation search bar state over wrapped transcript lines (`history_rows` + `rows`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FindState {
    pub(crate) query: String,
    pub(crate) editing: bool,
    pub(crate) matches: Vec<usize>,
    pub(crate) current: usize,
}

/// Incremental reverse prompt history search (`Ctrl-R`) bar state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HistorySearchState {
    pub(crate) query: String,
    pub(crate) selected: usize,
    pub(crate) current_workspace_only: bool,
    pub(crate) saved_draft: String,
    pub(crate) saved_cursor: (usize, usize),
}

pub(super) struct PendingExternalEdit {
    pub(super) key: Key,
    pub(super) initial: String,
}
/// Injectable clipboard writer callback for capturing OSC 52 payloads in tests.
pub(crate) type ClipboardSink = Box<dyn FnMut(&[u8]) -> std::io::Result<()> + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextSelectionPoint {
    pub(crate) line: usize,
    pub(crate) col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextSelection {
    pub(crate) anchor: TextSelectionPoint,
    pub(crate) active: TextSelectionPoint,
    pub(crate) dragging: bool,
}

impl TextSelection {
    pub(crate) fn ordered(self) -> (TextSelectionPoint, TextSelectionPoint) {
        if (self.anchor.line, self.anchor.col) <= (self.active.line, self.active.col) {
            (self.anchor, self.active)
        } else {
            (self.active, self.anchor)
        }
    }

    pub(crate) fn is_empty(self) -> bool {
        self.anchor == self.active
    }
}
/// Injectable terminal notification sink used by tests to capture notifications without a TTY.
pub(crate) type NotificationSink =
    Box<dyn FnMut(crate::terminal::NotificationProtocol, &str, &str) -> std::io::Result<()> + Send>;

pub(crate) struct App {
    pub host: SessionHost,
    pub options: Options,
    pub entries: Vec<Entry>,
    pub selected: usize,
    pub folder_trust: Option<FolderTrustWizard>,
    pub(crate) trusted_workspace: Option<PathBuf>,
    pub(crate) trusted_workspace_raw: Option<PathBuf>,
    pub(crate) initial_cwd: Option<PathBuf>,
    pub confirmation: Option<Confirmation>,
    pub panel: Option<super::commands::Panel>,
    pub viewport_height: usize,
    pub notice: String,
    pub quitting: bool,
    pub exit_reports: Vec<String>,
    pub(super) jobs: JoinSet<Message>,
    pub(super) listing: bool,
    pub(super) view_width: u16,
    pub(super) view_height: u16,
    /// Screen rectangle of the last drawn conversation area, for mouse hit testing.
    pub(crate) transcript_hit_rect: std::cell::Cell<ratatui::layout::Rect>,
    /// One thinking hit per conversation row last drawn, parallel to the screen rows.
    pub(crate) transcript_hits: std::cell::RefCell<Vec<Option<crate::transcript::RowHit>>>,
    /// Conversation row index rendered at `transcript_hit_rect.y`.
    pub(crate) transcript_viewport_start: std::cell::Cell<usize>,
    /// Logical conversation row index for each visible screen row in `transcript_hit_rect` (`None` for non-transcript rows).
    pub(crate) transcript_row_indices: std::cell::RefCell<Vec<Option<usize>>>,
    /// Screen row range + target scroll row for a sticky pinned user prompt card.
    pub(crate) sticky_prompt_target: std::cell::Cell<Option<StickyPromptTarget>>,
    /// Active or recently finalized conversation drag selection.
    pub(crate) text_selection: Option<TextSelection>,
    pub(crate) too_small: bool,
    pub(super) dirty: bool,
    pub(super) done: bool,
    pub(super) progress_cursor: usize,
    pub(crate) clock: Clock,
    pub(crate) last_visible_approval: Option<VisibleApproval>,
    pub(crate) approval_guard: GuardWindow,
    pub(super) last_visible_workspace_trust: Option<VisibleWorkspaceTrust>,
    pub(crate) workspace_trust_guard: GuardWindow,
    /// The startup environment check; `None` once the main screen is reached.
    pub(crate) startup: Option<super::startup::Startup>,
    /// The checks and the installation the startup splash draws from.
    pub(crate) startup_backend: Arc<dyn super::startup::StartupBackend>,
    /// Shortened by tests so the timeout path needs no real wait.
    #[cfg(test)]
    pub(crate) test_startup_timeout: Duration,
    /// The probed sandbox, kept for `/status`.
    pub(crate) sandbox: Option<super::startup::SandboxCheck>,
    /// Raw 5-dimension sandbox status reused by `/doctor` without re-probing.
    pub(crate) sandbox_status: Option<tars_core::sandbox::SandboxStatus>,
    /// The resolved external tools bound to every session host this TUI opens.
    pub(crate) external_tools: Option<tars_core::external_tools::ExternalTools>,
    /// Why search cannot work, when the startup check found a reason.
    pub(crate) search_reason: Option<String>,
    /// User-level permissions file path (`~/.tars/permissions.toml`), or `None` when `--no-config`.
    pub(crate) user_rules_path: Option<std::path::PathBuf>,
    /// Isolated credentials file path (`~/.tars/credentials.toml`), or `None` when `--no-config`.
    pub(crate) credentials_path: Option<std::path::PathBuf>,
    /// Cached read-only credential entry names for `/new` status badge and `/provider`.
    pub(crate) credential_store_cache: super::provider::CredentialStoreCache,
    /// Whether startup workspace validation failed (blocks auto-opening sessions after `/provider`).
    pub(crate) invalid_startup_workspace: bool,
    /// Deferred external `$EDITOR` request executed by `App::run` outside `EventStream`.
    pub(super) pending_external_edit: Option<PendingExternalEdit>,
    /// Whether the startup action (`Default`, `-c`, `-r`) still awaits initial `list()`.
    pub(crate) startup_action_pending: bool,
    /// Deferred `/resume <selector>` target resolved once `list()` completes.
    pub(crate) pending_resume_selector: Option<String>,
    /// Spinner animation frame counter incremented every 100 ms while active.
    pub(crate) spinner_tick: u64,
    /// Sub-tick toggle (50 ms interval) so `spinner_tick` advances every 2nd tick.
    pub(crate) tick_phase: u8,
    /// Monotonic generation bumped on session deletes to guard stale `list()` results.
    pub(crate) list_generation: u64,
    /// Deleted session IDs kept until a `list()` spawned after the delete settles.
    pub(crate) recently_deleted: HashSet<String>,
    /// Optional injectable clipboard sink used by tests to capture OSC 52 writes without a TTY.
    pub(crate) clipboard_sink: Option<ClipboardSink>,
    /// Injectable system clipboard binary image reader (default spawns platform tool).
    pub(crate) clipboard_image_reader: input::image::ClipboardImageReader,
    /// Injectable system clipboard UTF-8 text reader (default spawns platform tool).
    pub(crate) clipboard_text_reader: input::image::ClipboardTextReader,
    /// Scratch composer used when no session entry exists yet.
    pub(crate) scratch_editor: TextArea<'static>,
    /// Collapsed large-paste chips for [`App::scratch_editor`].
    pub(crate) scratch_paste_store: input::PasteStore,
    /// Timestamp when `Ctrl+C` last cancelled active work or cleared pending approvals.
    pub(crate) last_ctrl_c_cancel_at: Option<Instant>,
    /// Whether an idle `Ctrl+C` inside the post-cancel grace window has armed exit.
    pub(crate) ctrl_c_exit_armed: bool,
    /// Floating `@` workspace file completion popup state.
    pub(crate) at_popup: Option<AtPopupState>,
    /// In-conversation search bar state (`/find` / `Ctrl+F`).
    pub(crate) find: Option<FindState>,
    /// Cached cross-session persistent prompt history (newest-first).
    pub(crate) history_cache: Vec<tars_core::application::PromptHistoryItem>,
    /// Workspace root used when loading `history_cache`.
    pub(crate) history_cache_workspace: Option<PathBuf>,
    /// Monotonic sequence guarding out-of-order `PromptHistoryLoaded` replies.
    pub(crate) history_loading_seq: u64,
    /// Incremental reverse prompt history search (`Ctrl-R`) bar state.
    pub(crate) history_search: Option<HistorySearchState>,
    /// Whether the composer is currently in `!` / `!!` user shell mode.
    pub(crate) shell_mode: bool,
    /// Whether streaming reasoning preview stays expanded during body text and >6 rows.
    pub(crate) show_thinking: bool,
    /// Terminal desktop notification mode (`/notify`).
    pub(crate) notification_mode: crate::terminal::NotificationMode,
    /// Optional injectable notification sink used by tests.
    pub(crate) notification_sink: Option<NotificationSink>,
    /// Tracks trust cards that already emitted an activation notification.
    pub(super) notified_workspace_trust: HashSet<(String, u64, VisibleWorkspaceTrustKind)>,
    /// Cached custom Markdown slash commands discovered from user and trusted workspace dirs.
    pub(crate) custom_commands: tars_core::commands::CommandDiscovery,
    /// Remembered interactive `reasoning_effort` preferences keyed by model identifier.
    pub(crate) model_reasoning_preferences: std::collections::BTreeMap<String, String>,
    /// Monotonic counter incremented whenever `/provider` saves config/credential changes.
    pub(crate) provider_config_generation: u64,
    /// Configured or runtime-selected TUI theme mode (`auto`, `dark`, `light`, `high-contrast`).
    pub(crate) theme_mode: crate::render::theme::ThemeMode,
    /// Terminal background polarity detected at startup (`true` = dark, `false` = light).
    pub(crate) detected_terminal_dark: bool,
}
/// Screen row range (`row_start..row_end`) and scroll target for a sticky pinned user prompt card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StickyPromptTarget {
    pub(crate) row_start: usize,
    pub(crate) row_end: usize,
    pub(crate) block_start: usize,
}

impl App {
    pub fn new(options: Options) -> Self {
        let user_rules_path = options
            .config
            .config_dir()
            .map(|dir| dir.join("permissions.toml"));
        let credentials_path = options.credentials_path.clone();
        let theme_mode = crate::render::theme::ThemeMode::from_config(options.config.tui_theme());
        let host = SessionHost::new(Some(options.store.clone()))
            .with_user_rules_path(user_rules_path.clone())
            .with_credentials_path(credentials_path.clone())
            .with_model_profiles(options.config.model_profiles())
            .with_ask_user_enabled(true);
        let startup_backend: Arc<dyn super::startup::StartupBackend> =
            Arc::new(super::startup::ProcessBackend::new(options.config.clone()));
        let notice = if let Some(warning) = options.config.warnings().first() {
            warning.chars().take(120).collect()
        } else {
            options
                .config_path
                .as_ref()
                .map(|path| format!("Config: {} · F2 new / F3 open", path.display()))
                .unwrap_or_else(|| "F2 creates a session. F3 opens the selection.".into())
        };
        let mut app = Self {
            host,
            options,
            entries: Vec::new(),
            selected: 0,
            folder_trust: None,
            trusted_workspace: None,
            trusted_workspace_raw: None,
            initial_cwd: std::env::current_dir().ok(),
            confirmation: None,
            panel: None,
            viewport_height: 12,
            notice,
            quitting: false,
            exit_reports: Vec::new(),
            jobs: JoinSet::new(),
            listing: false,
            view_width: 80,
            view_height: 24,
            transcript_hit_rect: std::cell::Cell::new(ratatui::layout::Rect::default()),
            transcript_hits: std::cell::RefCell::new(Vec::new()),
            transcript_viewport_start: std::cell::Cell::new(0),
            transcript_row_indices: std::cell::RefCell::new(Vec::new()),
            sticky_prompt_target: std::cell::Cell::new(None),
            text_selection: None,
            too_small: false,
            dirty: true,
            done: false,
            progress_cursor: 0,
            clock: Clock::real(),
            last_visible_approval: None,
            approval_guard: GuardWindow::new(),
            last_visible_workspace_trust: None,
            workspace_trust_guard: GuardWindow::new(),
            startup: None,
            startup_backend,
            #[cfg(test)]
            test_startup_timeout: super::startup::STARTUP_TIMEOUT,
            sandbox: None,
            sandbox_status: None,
            external_tools: None,
            search_reason: None,
            user_rules_path,
            credentials_path: credentials_path.clone(),
            credential_store_cache: if credentials_path.is_none() {
                super::provider::CredentialStoreCache::Unavailable
            } else {
                super::provider::CredentialStoreCache::Unknown
            },
            invalid_startup_workspace: false,
            pending_external_edit: None,
            startup_action_pending: true,
            pending_resume_selector: None,
            spinner_tick: 0,
            tick_phase: 0,
            list_generation: 0,
            recently_deleted: HashSet::new(),
            clipboard_sink: None,
            clipboard_image_reader: input::image::default_clipboard_image_reader(),
            clipboard_text_reader: input::image::default_clipboard_text_reader(),
            scratch_editor: input::editor(),
            scratch_paste_store: input::PasteStore::default(),
            last_ctrl_c_cancel_at: None,
            ctrl_c_exit_armed: false,
            at_popup: None,
            find: None,
            history_cache: Vec::new(),
            history_cache_workspace: None,
            history_loading_seq: 0,
            history_search: None,
            shell_mode: false,
            show_thinking: false,
            notification_mode: crate::terminal::NotificationMode::from_env(),
            notification_sink: None,
            notified_workspace_trust: HashSet::new(),
            custom_commands: tars_core::commands::CommandDiscovery::default(),
            model_reasoning_preferences: std::collections::BTreeMap::new(),
            provider_config_generation: 0,
            theme_mode,
            detected_terminal_dark: true,
        };
        app.refresh_custom_commands();
        app
    }

    /// Resolve the active [`Theme`](crate::render::theme::Theme) from `theme_mode` and
    /// `detected_terminal_dark`.
    pub(crate) fn theme(&self) -> crate::render::theme::Theme {
        crate::render::theme::Theme::for_mode(self.theme_mode, self.detected_terminal_dark)
    }

    /// Update the detected terminal background polarity and invalidate cached styled rows.
    pub(crate) fn set_detected_terminal_dark(&mut self, detected_dark: bool) {
        self.detected_terminal_dark = detected_dark;
        if detected_dark
            && self.theme_mode == crate::render::theme::ThemeMode::Light
            && self.notice.is_empty()
        {
            self.notice =
                "Light theme active on dark terminal; run /theme auto or /theme dark for contrast"
                    .into();
        }
        self.refresh_theme_caches();
    }

    /// Invalidate or immediately re-wrap cached styled transcript rows and turn-error lines
    /// so runtime `/theme` switches recolor existing messages without waiting for new turns.
    pub(crate) fn refresh_theme_caches(&mut self) {
        let theme = self.theme();
        let width = self.view_width;
        for entry in &mut self.entries {
            if entry.rows.is_some() {
                if entry.transcript.text.len() <= 64 * 1024 && width > 0 {
                    entry.rows = Some(Rows::wrap_with_thinking(
                        entry.transcript.clone(),
                        width,
                        &theme,
                        &entry.thinking,
                    ));
                } else {
                    entry.rows = None;
                }
            }
            if entry.history_rows.is_some() {
                if let Some(history) = entry.history.display() {
                    if history.text.len() <= 64 * 1024 && width > 0 {
                        entry.history_rows = Some(Rows::wrap_with_thinking(
                            history,
                            width,
                            &theme,
                            &entry.thinking,
                        ));
                    } else {
                        entry.history_rows = None;
                    }
                } else {
                    entry.history_rows = None;
                }
            }
            if entry.preview.is_active() && width > 0 {
                entry.live_view_width = width;
                entry.preview.layout_with_theme(width, &theme);
            }
            if entry.last_turn_error.is_some() {
                entry.rebuild_turn_error_lines(width, &theme);
            }
            if !entry.user_shell_cards.is_empty() {
                entry.rebuild_user_shell_lines(width, &theme);
            }
        }
        self.dirty = true;
    }

    /// Clear transient session-scoped UI overlays (`at_popup`, `find`, `history_search`, and `shell_mode`)
    /// on view/session switch.
    pub(crate) fn clear_session_overlays(&mut self) {
        self.at_popup = None;
        self.shell_mode = false;
        self.text_selection = None;
        let had_find = self.find.take().is_some();
        let had_history_search = self.history_search.take().is_some();
        if had_find || had_history_search {
            self.refresh_viewport_height();
        }
    }

    pub(crate) fn active_editor(&self) -> &TextArea<'static> {
        self.entries
            .get(self.selected)
            .map_or(&self.scratch_editor, |entry| &entry.editor)
    }

    pub(crate) fn active_editor_mut(&mut self) -> &mut TextArea<'static> {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            &mut entry.editor
        } else {
            &mut self.scratch_editor
        }
    }

    pub(crate) fn scratch_has_text_draft(&self) -> bool {
        self.scratch_editor
            .lines()
            .iter()
            .any(|line| !line.is_empty())
            || !self.scratch_paste_store.is_empty()
    }

    pub(crate) fn has_active_text_draft(&self) -> bool {
        self.entries
            .get(self.selected)
            .map_or_else(|| self.scratch_has_text_draft(), Entry::has_text_draft)
    }

    pub(crate) fn expand_active_draft(&self, text: &str) -> String {
        if let Some(entry) = self.entries.get(self.selected) {
            entry.paste_store.expand(text)
        } else {
            self.scratch_paste_store.expand(text)
        }
    }

    pub(crate) fn clear_active_paste_store(&mut self) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.paste_store.clear();
        } else {
            self.scratch_paste_store.clear();
        }
    }

    pub(crate) fn emit_notification(&mut self, title: &str, body: &str) {
        let Some(protocol) = self.notification_mode.resolve() else {
            return;
        };
        if let Some(sink) = self.notification_sink.as_mut() {
            let _ = sink(protocol, title, body);
        } else {
            let _ = crate::terminal::write_terminal_notification(protocol, title, body);
        }
    }

    pub(crate) fn write_clipboard(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.len() > crate::terminal::MAX_OSC52_RAW_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "clipboard payload exceeds 1 MiB limit",
            ));
        }
        if let Some(sink) = self.clipboard_sink.as_mut() {
            sink(bytes)
        } else {
            let osc_res = crate::terminal::write_osc52_clipboard(bytes);
            let is_ssh = std::env::var_os("SSH_CONNECTION").is_some_and(|v| !v.is_empty())
                || std::env::var_os("SSH_TTY").is_some_and(|v| !v.is_empty());
            if !is_ssh && crate::input::image::write_system_clipboard_text(bytes).is_ok() {
                return Ok(());
            }
            osc_res
        }
    }
    pub(super) fn entry_mut(&mut self, key: &Key) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|entry| entry.key == *key)
    }
    /// A pending confirmation needs room for its title, body and hint; below
    /// that size its decisions are not offered at all.
    pub(super) fn refresh_size_flags(&mut self) {
        let width = self.view_width.saturating_add(4);
        let theme = self.theme();
        for entry in &mut self.entries {
            entry.refresh_turn_error_lines(self.view_width, &theme);
            entry.refresh_user_shell_lines(self.view_width, &theme);
        }
        let pending = self.entries.get(self.selected).is_some_and(|entry| {
            entry.workspace_rules_trust.is_some()
                || entry.workspace_agents_trust.is_some()
                || entry.workspace_mcp_trust.is_some()
                || entry.has_pending_prompt()
        });
        let approval_visible = pending
            && self.panel.is_none()
            && self.folder_trust.is_none()
            && self.confirmation.is_none();
        let minimum_height = if approval_visible { 19 } else { 12 };
        self.too_small = width < 30 || self.view_height < minimum_height;
    }
    pub(super) fn refresh_viewport_height(&mut self) {
        if self.view_height > 0 {
            self.viewport_height = crate::render::conversation_height(
                self.view_height,
                self.view_width.saturating_add(4),
                self,
            );
        }
    }
    pub(super) fn capacity(&mut self) -> bool {
        if self.jobs.len() >= MAX_JOBS {
            self.notice = "Background operation capacity reached; retry after completion".into();
            false
        } else {
            true
        }
    }
    /// The approval actually on screen, or `None` when it is obscured.
    pub(crate) fn current_visible_approval(&self) -> Option<VisibleApproval> {
        if self.panel.is_some()
            || self.folder_trust.is_some()
            || self.confirmation.is_some()
            || self.quitting
        {
            return None;
        }
        if self.too_small || self.view_height < 19 || self.view_width.saturating_add(4) < 30 {
            return None;
        }
        let entry = self.entries.get(self.selected)?;
        if entry.workspace_rules_trust.is_some()
            || entry.workspace_agents_trust.is_some()
            || entry.workspace_mcp_trust.is_some()
        {
            return None;
        }
        match entry.front_prompt_kind()? {
            PromptKind::Approval => {
                let front = entry.approval_queue.front()?;
                Some(VisibleApproval {
                    session_id: entry.id().to_string(),
                    kind: PromptKind::Approval,
                    request_id: front.id,
                })
            }
            PromptKind::Clarification => {
                let front = entry.clarification_queue.front()?;
                Some(VisibleApproval {
                    session_id: entry.id().to_string(),
                    kind: PromptKind::Clarification,
                    request_id: front.id,
                })
            }
        }
    }
    /// Re-arm the 500 ms window whenever the visible approval or clarification
    /// changes, and mark the UI dirty when it starts or expires so the hint is redrawn.
    pub(crate) fn update_approval_guard(&mut self) {
        let now = self.clock.now();
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.tools.sync_human_wait(entry.has_pending_prompt(), now);
        }
        let current = self.current_visible_approval();
        if current != self.last_visible_approval {
            self.last_visible_approval = current;
            if let Some(visible) = &self.last_visible_approval {
                self.approval_guard
                    .arm(self.clock.now(), CONFIRM_GUARD_WINDOW);
                self.dirty = true;
                match visible.kind {
                    PromptKind::Approval => {
                        let should_notify = self
                            .entries
                            .get_mut(self.selected)
                            .and_then(|entry| entry.approval_queue.front_mut())
                            .is_some_and(|front| !std::mem::replace(&mut front.notified, true));
                        if should_notify {
                            self.emit_notification("TARS", "Approval needed");
                        }
                    }
                    PromptKind::Clarification => {
                        let should_notify = self
                            .entries
                            .get_mut(self.selected)
                            .and_then(|entry| entry.clarification_queue.front_mut())
                            .is_some_and(|front| !std::mem::replace(&mut front.notified, true));
                        if should_notify {
                            self.emit_notification("TARS", "Clarification needed");
                        }
                    }
                }
            } else {
                self.approval_guard.disarm();
            }
        } else if self.approval_guard.check_expired(self.clock.now()) {
            self.dirty = true;
        }
    }
    pub(crate) fn is_approval_guarded(&self) -> bool {
        let current = self.current_visible_approval();
        if current.is_none() {
            return false;
        }
        if current != self.last_visible_approval {
            return true;
        }
        self.approval_guard.is_guarded(self.clock.now())
    }
    /// The workspace rules or agents trust prompt actually on screen, or `None` when obscured.
    pub(super) fn current_visible_workspace_trust(&self) -> Option<VisibleWorkspaceTrust> {
        if self.panel.is_some()
            || self.folder_trust.is_some()
            || self.confirmation.is_some()
            || self.quitting
        {
            return None;
        }
        if self.too_small || self.view_height < 19 || self.view_width.saturating_add(4) < 30 {
            return None;
        }
        let entry = self.entries.get(self.selected)?;
        if entry.workspace_rules_trust.is_some() {
            Some(VisibleWorkspaceTrust {
                key: entry.key.clone(),
                kind: VisibleWorkspaceTrustKind::Rules,
            })
        } else if entry.workspace_agents_trust.is_some() {
            Some(VisibleWorkspaceTrust {
                key: entry.key.clone(),
                kind: VisibleWorkspaceTrustKind::Agents,
            })
        } else if entry.workspace_mcp_trust.is_some() {
            Some(VisibleWorkspaceTrust {
                key: entry.key.clone(),
                kind: VisibleWorkspaceTrustKind::Mcp,
            })
        } else {
            None
        }
    }
    /// Re-arm the 500 ms window whenever the visible workspace rules trust prompt changes.
    pub(crate) fn update_workspace_trust_guard(&mut self) {
        let current = self.current_visible_workspace_trust();
        if current != self.last_visible_workspace_trust {
            self.last_visible_workspace_trust = current;
            if let Some(visible) = self.last_visible_workspace_trust.clone() {
                self.workspace_trust_guard
                    .arm(self.clock.now(), CONFIRM_GUARD_WINDOW);
                self.dirty = true;
                if self.notified_workspace_trust.insert((
                    visible.key.id,
                    visible.key.generation,
                    visible.kind,
                )) {
                    self.emit_notification("TARS", "Approval needed");
                }
            } else {
                self.workspace_trust_guard.disarm();
            }
        } else if self.workspace_trust_guard.check_expired(self.clock.now()) {
            self.dirty = true;
        }
    }
    pub(crate) fn is_workspace_trust_guarded(&self) -> bool {
        let current = self.current_visible_workspace_trust();
        if current.is_none() {
            return false;
        }
        if current != self.last_visible_workspace_trust {
            return true;
        }
        self.workspace_trust_guard.is_guarded(self.clock.now())
    }
    /// Mark the UI dirty when the repair guard expires so the hint is redrawn.
    pub(crate) fn update_repair_guard(&mut self) {
        if let Some(super::Panel::Repair(panel)) = self.panel.as_mut()
            && panel.guard.check_expired(self.clock.now())
        {
            self.dirty = true;
        }
    }
    pub(crate) fn is_repair_guarded(&self) -> bool {
        match &self.panel {
            Some(super::Panel::Repair(panel)) if panel.plan.is_some() => {
                panel.guard.is_guarded(self.clock.now())
            }
            _ => false,
        }
    }
    /// Mark the UI dirty when the folder-trust guard expires so the hint is redrawn.
    pub(crate) fn update_folder_trust_guard(&mut self) {
        if let Some(wizard) = self.folder_trust.as_mut()
            && wizard.guard.check_expired(self.clock.now())
        {
            self.dirty = true;
        }
    }
    /// Return whether the folder-trust confirmation guard is currently active.
    pub(crate) fn is_folder_trust_guarded(&self) -> bool {
        self.folder_trust
            .as_ref()
            .is_some_and(|wizard| wizard.is_guarded(self.clock.now()))
    }
    /// Resolve the startup target workspace following CLI -> preset -> cwd precedence.
    pub(crate) fn startup_workspace_root(&self) -> Option<PathBuf> {
        self.options
            .workspace
            .clone()
            .or_else(|| {
                self.options
                    .preset
                    .as_ref()
                    .and_then(|p| p.workspace_root.clone())
            })
            .or_else(|| self.initial_cwd.clone())
    }
    /// Return whether a displayed workspace path matches the session-checked trusted workspace.
    pub(crate) fn is_displayed_workspace_trusted(&self, ws: &Path) -> bool {
        self.trusted_workspace.as_ref().is_some_and(|t| t == ws)
            || self.trusted_workspace_raw.as_ref().is_some_and(|t| t == ws)
    }
    /// Return whether the currently selected entry has active work that `Ctrl+C` should cancel.
    ///
    /// Explicitly excludes `entry.work.is_some()` because finished turns retain
    /// `entry.work` for `/repair`.
    pub(crate) fn entry_has_active_work(&self) -> bool {
        self.entries.get(self.selected).is_some_and(|entry| {
            entry.busy == Some("submitting")
                || entry.is_turn_or_shell_active()
                || entry.session.as_ref().is_some_and(|session| {
                    session.has_active_execution() || session.active_finite_background_tasks() > 0
                })
        })
    }
    /// Clear the post-cancel `Ctrl+C` exit grace state once the window expires.
    pub(crate) fn update_ctrl_c_exit_grace(&mut self) {
        if let Some(cancel_at) = self.last_ctrl_c_cancel_at
            && self.clock.now().saturating_duration_since(cancel_at) >= CTRL_C_EXIT_GRACE_WINDOW
        {
            self.last_ctrl_c_cancel_at = None;
            self.ctrl_c_exit_armed = false;
        }
    }
    #[cfg(test)]
    pub(crate) fn advance_clock(&mut self, duration: Duration) {
        self.clock.advance(duration);
        self.update_approval_guard();
        self.update_workspace_trust_guard();
        self.update_repair_guard();
        self.update_folder_trust_guard();
        self.update_startup_guard();
        self.update_ctrl_c_exit_grace();
    }
}
