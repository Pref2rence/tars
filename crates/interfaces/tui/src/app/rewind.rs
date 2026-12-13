use super::{
    App, InfoKind, Panel,
    jobs::{JobKind, MaterialView, Message},
    state::Key,
};
use causa::{kernel::BlockId, runtime::new_block_id};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tars_app::application::{
    ApplicationError, RewindMode, RewindOutcome, RewindPoint, WorkspaceDiffReport,
    WorkspaceDiffSource, WorkspaceDiffStatus,
};

pub(crate) const PAGE_SIZE: usize = 20;

pub(crate) enum RewindStep {
    SelectPoint,
    SelectMode {
        selected_mode: usize,
    },
    ConfirmForce {
        mode: RewindMode,
        conflict_paths: Vec<String>,
    },
}

pub(crate) struct RewindPanelState {
    pub(super) key: Key,
    pub(crate) page: usize,
    pub(crate) more: bool,
    pub(crate) loading: Option<(BlockId, usize)>,
    pub(crate) points: Vec<RewindPoint>,
    pub(crate) selected_point: usize,
    pub(crate) step: RewindStep,
    pub(crate) busy: bool,
    pub(crate) error: Option<String>,
}

pub(super) struct RewindReload {
    pub(super) outcome: RewindOutcome,
    pub(super) view: Result<MaterialView, String>,
}

impl App {
    pub(super) fn show_workspace_diff(&mut self) {
        if self.quitting || !self.capacity() {
            return;
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to inspect workspace diff".into();
            return;
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice =
                "Viewing child agent (read-only); run /agents main to inspect workspace diff"
                    .into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open this session before inspecting workspace diff".into();
            return;
        };
        if entry.busy.is_some() {
            entry.notice =
                "Wait for the current session operation before inspecting workspace diff".into();
            return;
        }
        let key = entry.key.clone();
        entry.notice = "Loading workspace diff...".into();
        self.spawn_job(Some(key.clone()), JobKind::LoadWorkspaceDiff, async move {
            let result = session.workspace_diff().await;
            Message::WorkspaceDiffLoaded(key, result)
        });
    }

    pub(super) fn workspace_diff_loaded(
        &mut self,
        key: Key,
        result: Result<WorkspaceDiffReport, ApplicationError>,
    ) {
        let is_selected = self
            .entries
            .get(self.selected)
            .is_some_and(|entry| entry.key == key);
        if let Some(entry) = self.entry_mut(&key)
            && entry.notice == "Loading workspace diff..."
        {
            entry.notice.clear();
        }
        match result {
            Err(err) => {
                let msg = format!(
                    "Workspace diff failed: {}",
                    tars_app::permission::escape_untrusted_text(&err.to_string())
                );
                if let Some(entry) = self.entry_mut(&key) {
                    entry.notice = msg;
                } else if is_selected {
                    self.notice = msg;
                }
            }
            Ok(report) => {
                if !is_selected
                    || self.quitting
                    || self.confirmation.is_some()
                    || self.folder_trust.is_some()
                {
                    return;
                }
                if self
                    .entries
                    .get(self.selected)
                    .is_some_and(|entry| entry.viewed_agent_id.is_some())
                {
                    return;
                }
                let subtitle = if report.files.is_empty() {
                    "no changes"
                } else {
                    match report.source {
                        WorkspaceDiffSource::Git => "git",
                        WorkspaceDiffSource::Checkpoints => "session checkpoints",
                        WorkspaceDiffSource::Empty => "no changes",
                    }
                };
                let title = format!("Workspace diff · {subtitle}");
                let lines = if report.files.is_empty() {
                    if let Some(entry) = self.entry_mut(&key) {
                        entry.notice = "No workspace or checkpoint changes in this session".into();
                    }
                    let mut lines =
                        vec!["No workspace or checkpoint changes in this session.".to_owned()];
                    if let Some(notice) = &report.notice {
                        lines.push(String::new());
                        lines.push(tars_app::permission::escape_untrusted_text(notice));
                    }
                    lines
                } else {
                    format_workspace_diff_markdown(&report)
                };
                self.panel = Some(Panel::Info {
                    title,
                    kind: InfoKind::Markdown,
                    lines,
                    scroll: 0,
                });
            }
        }
    }

    pub(super) fn show_rewind(&mut self) {
        if self.quitting || !self.capacity() {
            return;
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to rewind to a checkpoint".into();
            return;
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to rewind".into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open this session before rewinding".into();
            return;
        };
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation before rewinding".into();
            return;
        }
        if entry.is_turn_or_shell_active() || session.status().active_work.is_some() {
            entry.notice =
                "Cannot rewind while a turn or shell command is running; cancel it first".into();
            return;
        }
        let mut panel = RewindPanelState {
            key: entry.key.clone(),
            page: 0,
            more: false,
            loading: None,
            points: Vec::new(),
            selected_point: 0,
            step: RewindStep::SelectPoint,
            busy: false,
            error: None,
        };
        self.clear_session_overlays();
        self.load_rewind_page(&mut panel, 0);
        self.panel = Some(Panel::Rewind(Box::new(panel)));
    }

    fn load_rewind_page(&mut self, panel: &mut RewindPanelState, page: usize) {
        if self.quitting || !self.capacity() {
            panel.error = Some("Cannot load checkpoints right now".into());
            return;
        }
        let Some(session) = self
            .entries
            .get(self.selected)
            .filter(|e| {
                e.key == panel.key
                    && e.busy.is_none()
                    && !e.is_turn_or_shell_active()
                    && e.viewed_agent_id.is_none()
            })
            .and_then(|e| e.session.clone())
        else {
            panel.error = Some("Session unavailable".into());
            return;
        };
        let request = new_block_id();
        panel.loading = Some((request, page));
        panel.error = None;
        let key = panel.key.clone();
        self.spawn_job(
            Some(key.clone()),
            JobKind::LoadRewindPoints(request),
            async move {
                Message::RewindPointsLoaded(
                    key,
                    request,
                    session.rewind_page(page * PAGE_SIZE, PAGE_SIZE).await,
                )
            },
        );
    }

    pub(super) fn rewind_points_loaded(
        &mut self,
        key: Key,
        request: BlockId,
        result: Result<(Vec<RewindPoint>, bool), ApplicationError>,
    ) {
        let Some(Panel::Rewind(panel)) = &mut self.panel else {
            return;
        };
        let Some((pending, page)) = panel.loading else {
            return;
        };
        if pending != request || panel.key != key {
            return;
        }
        panel.loading = None;
        let Some(entry) = self.entries.get_mut(self.selected).filter(|e| {
            e.key == key
                && e.viewed_agent_id.is_none()
                && e.busy.is_none()
                && !e.is_turn_or_shell_active()
                && e.session
                    .as_ref()
                    .is_some_and(|s| s.status().active_work.is_none())
        }) else {
            self.panel = None;
            return;
        };
        if self.quitting || self.confirmation.is_some() || self.folder_trust.is_some() {
            self.panel = None;
            return;
        }
        match result {
            Ok((points, more)) if !points.is_empty() => {
                panel.points = points;
                panel.selected_point = 0;
                panel.page = page;
                panel.more = more;
            }
            Ok(_) => {
                entry.notice = "No turn checkpoints recorded in this session yet".into();
                self.panel = None;
            }
            Err(err) => {
                let message = format!(
                    "Cannot list checkpoints: {}",
                    tars_app::permission::escape_untrusted_text(&err.to_string())
                );
                if panel.points.is_empty() {
                    entry.notice = message;
                    self.panel = None;
                } else {
                    panel.error = Some(message);
                }
            }
        }
    }

    pub(super) fn rewind_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        let Some(Panel::Rewind(mut panel)) = self.panel.take() else {
            return;
        };
        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if panel.busy || panel.loading.is_some() {
            if key.code == KeyCode::Esc {
                return;
            }
            self.panel = Some(Panel::Rewind(panel));
            return;
        }

        match panel.step {
            RewindStep::SelectPoint => match key.code {
                KeyCode::Esc => return,
                KeyCode::PageDown if no_ctrl_alt && panel.more => {
                    let page = panel.page + 1;
                    self.load_rewind_page(&mut panel, page);
                }
                KeyCode::PageUp if no_ctrl_alt && panel.page > 0 => {
                    let page = panel.page - 1;
                    self.load_rewind_page(&mut panel, page);
                }
                KeyCode::Up | KeyCode::Char('k') if no_ctrl_alt => {
                    panel.selected_point = panel.selected_point.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') if no_ctrl_alt => {
                    panel.selected_point =
                        (panel.selected_point + 1).min(panel.points.len().saturating_sub(1));
                }
                KeyCode::Enter if no_ctrl_alt => {
                    if let Some(point) = panel.points.get(panel.selected_point) {
                        let selected_mode = if point.can_rewind_conversation { 0 } else { 2 };
                        panel.step = RewindStep::SelectMode { selected_mode };
                        panel.error = None;
                    }
                }
                _ => {}
            },
            RewindStep::SelectMode {
                ref mut selected_mode,
            } => match key.code {
                KeyCode::Esc | KeyCode::Backspace | KeyCode::Left if no_ctrl_alt => {
                    panel.step = RewindStep::SelectPoint;
                    panel.error = None;
                }
                KeyCode::Up | KeyCode::Char('k') if no_ctrl_alt => {
                    *selected_mode = selected_mode.saturating_sub(1);
                    panel.error = None;
                }
                KeyCode::Down | KeyCode::Char('j') if no_ctrl_alt => {
                    *selected_mode = (*selected_mode + 1).min(2);
                    panel.error = None;
                }
                KeyCode::Enter if no_ctrl_alt => {
                    let mode = match *selected_mode {
                        0 => RewindMode::Both,
                        1 => RewindMode::ConversationOnly,
                        _ => RewindMode::FilesOnly,
                    };
                    if let Some(point) = panel.points.get(panel.selected_point).cloned() {
                        if !point.can_rewind_conversation
                            && matches!(mode, RewindMode::Both | RewindMode::ConversationOnly)
                        {
                            let reason = point.conversation_block_reason.as_deref().unwrap_or(
                                "Conversation rewind is unavailable for this checkpoint; use Files only.",
                            );
                            let escaped = tars_app::permission::escape_untrusted_text(reason);
                            panel.error = Some(escaped.clone());
                            if let Some(entry) = self.entry_mut(&panel.key) {
                                entry.notice = escaped;
                            }
                        } else {
                            self.start_rewind_job(&mut panel, point.checkpoint_id, mode, false);
                        }
                    }
                }
                _ => {}
            },
            RewindStep::ConfirmForce { mode, .. } => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter if no_ctrl_alt => {
                    if let Some(point) = panel.points.get(panel.selected_point).cloned() {
                        self.start_rewind_job(&mut panel, point.checkpoint_id, mode, true);
                    }
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc if no_ctrl_alt => {
                    if let Some(entry) = self.entry_mut(&panel.key) {
                        entry.notice =
                            "Rewind cancelled; manually modified files were left untouched".into();
                    }
                    return;
                }
                _ => {}
            },
        }
        self.panel = Some(Panel::Rewind(panel));
    }

    fn start_rewind_job(
        &mut self,
        panel: &mut RewindPanelState,
        checkpoint_id: String,
        mode: RewindMode,
        force: bool,
    ) {
        if self.quitting || !self.capacity() {
            panel.error = Some("Cannot start rewind right now".into());
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == panel.key) else {
            panel.error = Some("Session is no longer available".into());
            return;
        };
        if entry.busy.is_some() {
            panel.error = Some("Wait for the current session operation before rewinding".into());
            return;
        }
        if entry.is_turn_or_shell_active() {
            panel.error = Some("Cannot rewind while a turn or shell command is running".into());
            return;
        }
        let Some(session) = entry.session.clone() else {
            panel.error = Some("Session is not open".into());
            return;
        };
        if session.status().active_work.is_some() {
            panel.error = Some("Cannot rewind while work is active".into());
            return;
        }
        panel.busy = true;
        panel.error = None;
        entry.set_busy("rewinding", now);
        entry.notice = "Rewinding session...".into();
        let key = panel.key.clone();
        self.spawn_job(Some(key.clone()), JobKind::RewindSession, async move {
            let result = match session.rewind(&checkpoint_id, mode, force).await {
                Ok(outcome) => {
                    let reader = session.clone();
                    let view = super::jobs::blocking(move || MaterialView::read(&reader))
                        .await
                        .unwrap_or_else(|err| Err(err.to_string()));
                    Ok(RewindReload { outcome, view })
                }
                Err(err) => Err(err),
            };
            Message::Rewound(key, mode, result)
        });
    }

    pub(super) fn rewound(
        &mut self,
        key: Key,
        mode: RewindMode,
        result: Result<RewindReload, ApplicationError>,
    ) {
        let view_width = self.view_width;
        let theme = self.theme();
        match result {
            Ok(reload) => {
                if matches!(&self.panel, Some(Panel::Rewind(panel)) if panel.key == key) {
                    self.panel = None;
                }
                self.folder_trust = None;
                self.clear_session_overlays();
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("rewinding") {
                        entry.clear_busy();
                    }
                    while let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_app::permission::ApprovalDecision::Deny {
                            reason: Some("session rewound".into()),
                        });
                    }
                    entry.approval_reason = None;
                    entry.approval_scroll = 0;
                    entry.clear_clarifications(Some("session rewound"));
                    entry.set_turn_error(None, view_width, &theme);
                    let outcome = &reload.outcome;
                    if outcome.blocks_removed > 0 {
                        entry.work = None;
                        entry.tools = super::tool_progress::ToolView::default();
                        entry.preview = crate::preview::Preview::default();
                        entry.clear_progress();
                        entry.execution = "No work in this instance".into();
                    }
                    if entry.viewed_agent_id.is_none() {
                        match reload.view {
                            Ok(view) => {
                                entry.clear_history();
                                entry.history.refresh(
                                    view.history,
                                    view.prefix,
                                    &view.live_tail_ids,
                                    &view.records,
                                );
                                entry.material_version = Some(view.version.clone());
                                entry.requested_material_version = Some(view.version);
                                entry.material_retry_after = None;
                                entry.transcript = view.transcript;
                                entry.rows = None;
                                entry.history_rows = None;
                                entry.scroll = None;
                                entry.has_unread_output = false;
                                entry.scroll_anchor = None;
                                entry.history_anchor = None;
                            }
                            Err(_) => {
                                entry.requested_material_version = None;
                            }
                        }
                    } else {
                        entry.requested_material_version = None;
                    }
                    entry.notice = format_rewind_outcome_notice(outcome);
                }
                self.refresh_viewport_height();
                self.update_approval_guard();
                self.update_workspace_trust_guard();
            }
            Err(err) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("rewinding") {
                        entry.clear_busy();
                    }
                    entry.notice = match &err {
                        ApplicationError::RewindConflict(paths) => format!(
                            "Rewind conflict on manually modified file(s): {}",
                            tars_app::permission::escape_untrusted_text(&paths.join(", "))
                        ),
                        ApplicationError::RewindBlocked(reason) => format!(
                            "Rewind blocked: {}",
                            tars_app::permission::escape_untrusted_text(reason)
                        ),
                        other => format!(
                            "Rewind failed: {}",
                            tars_app::permission::escape_untrusted_text(&other.to_string())
                        ),
                    };
                }
                if let Some(Panel::Rewind(panel)) = self.panel.as_mut()
                    && panel.key == key
                {
                    panel.busy = false;
                    match err {
                        ApplicationError::RewindConflict(paths) => {
                            panel.error = None;
                            panel.step = RewindStep::ConfirmForce {
                                mode,
                                conflict_paths: paths,
                            };
                        }
                        ApplicationError::RewindBlocked(reason) => {
                            panel.error =
                                Some(tars_app::permission::escape_untrusted_text(&reason));
                        }
                        other => {
                            panel.error = Some(tars_app::permission::escape_untrusted_text(
                                &other.to_string(),
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn format_workspace_diff_markdown(report: &WorkspaceDiffReport) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(notice) = &report.notice {
        lines.push(tars_app::permission::escape_untrusted_text(notice));
        lines.push(String::new());
    }
    if report.truncated {
        lines.push("_Diff output was truncated to stay within display bounds._".to_owned());
        lines.push(String::new());
    }
    for file in &report.files {
        let status = match file.status {
            WorkspaceDiffStatus::Added => "added",
            WorkspaceDiffStatus::Modified => "modified",
            WorkspaceDiffStatus::Deleted => "deleted",
            WorkspaceDiffStatus::Renamed => "renamed",
        };
        let safe_path = crate::transcript::display_single_line(&file.path);
        lines.push(format!(
            "### {safe_path} ({status}, +{} / -{})",
            file.lines_added, file.lines_removed
        ));
        let sanitized_diff = tars_app::permission::escape_untrusted_text(&file.diff);
        let fence = tars_app::export::safe_backtick_fence(&sanitized_diff);
        lines.push(format!("{fence}diff"));
        let diff_body = sanitized_diff.strip_suffix('\n').unwrap_or(&sanitized_diff);
        if !diff_body.is_empty() {
            lines.extend(diff_body.split('\n').map(str::to_owned));
        }
        lines.push(fence);
        lines.push(String::new());
    }
    lines
}

fn format_rewind_outcome_notice(outcome: &RewindOutcome) -> String {
    let mode_label = match outcome.mode {
        RewindMode::Both => "conversation + files",
        RewindMode::ConversationOnly => "conversation only",
        RewindMode::FilesOnly => "files only",
    };
    let mut parts = Vec::new();
    if !outcome.restored_files.is_empty() {
        parts.push(format!("restored {} file(s)", outcome.restored_files.len()));
    }
    if !outcome.removed_files.is_empty() {
        parts.push(format!("removed {} file(s)", outcome.removed_files.len()));
    }
    if outcome.blocks_removed > 0 {
        parts.push(format!("removed {} block(s)", outcome.blocks_removed));
    }
    if parts.is_empty() {
        parts.push("no changes".to_owned());
    }
    format!("Rewound ({mode_label}): {}", parts.join(", "))
}
