use super::super::{
    jobs::{Message, close_label, save_label},
    state::{App, Entry},
};
use super::helpers::{drain_session_events, repair_action_hint};
use super::{export as export_detached, export_warning};
use crate::transcript::Rows;
use std::{path::PathBuf, sync::Arc};
use tars_app::application::{ClosePolicy, SaveStatus};

impl App {
    pub(crate) fn poll(&mut self) {
        self.poll_startup();
        self.poll_progress();
        let now = self.clock.now();
        for entry in &mut self.entries {
            entry.sync_busy_started_at(now);
            if let Some(rx) = &mut entry.approvals_rx {
                let was_empty = entry.approval_queue.is_empty();
                while let Ok(request) = rx.try_recv() {
                    entry
                        .approval_queue
                        .push_back(super::super::state::PendingApproval::from_request(request));
                    self.dirty = true;
                }
                if was_empty && !entry.approval_queue.is_empty() {
                    entry.approval_reason = None;
                    entry.approval_scroll = 0;
                }
            }
            if let Some(rx) = &mut entry.clarifications_rx {
                while let Ok(request) = rx.try_recv() {
                    entry.clarification_queue.push_back(
                        super::super::state::PendingClarification::from_request(request),
                    );
                    self.dirty = true;
                }
            }
            entry.tools.sync_human_wait(entry.has_pending_prompt(), now);
            if drain_session_events(entry, now) {
                self.dirty = true;
            }
            if let Some(status) = self.host.lookup(&entry.id().into()) {
                let label = format!("{:?} | {}", status.lifecycle, save_label(&status.save));
                if entry.status != label {
                    entry.status = label;
                    self.dirty = true;
                }
                if let Some(agent_id) = entry.viewed_agent_id.clone() {
                    if let Some(session) = entry.session.clone()
                        && entry.viewed_agent_dirty
                        && !entry.refreshing
                        && entry.busy != Some("closing")
                        && self.jobs.len() < super::super::state::MAX_JOBS
                    {
                        entry.viewed_agent_dirty = false;
                        entry.refreshing = true;
                        let key = entry.key.clone();
                        let read_id = agent_id.clone();
                        super::super::jobs::spawn_job(
                            &mut self.jobs,
                            Some(key.clone()),
                            super::super::jobs::JobKind::AgentMaterials,
                            async move {
                                let result = super::super::jobs::blocking(move || {
                                    match session.read_agent_materials(&read_id) {
                                        Ok(snap) => Ok(Arc::new(
                                            crate::transcript::Transcript::from_materials(
                                                &snap.context,
                                                &snap.history,
                                            ),
                                        )),
                                        Err(
                                            tars_app::application::CoordinatorError::AgentBusy {
                                                ..
                                            },
                                        ) => Err(super::super::jobs::AgentMaterialsError::Busy),
                                        Err(error) => {
                                            Err(super::super::jobs::AgentMaterialsError::Failed(
                                                error.to_string(),
                                            ))
                                        }
                                    }
                                })
                                .await
                                .unwrap_or_else(|e| {
                                    Err(super::super::jobs::AgentMaterialsError::Failed(
                                        e.to_string(),
                                    ))
                                });
                                Message::AgentMaterials(key, agent_id, result)
                            },
                        );
                    }
                } else {
                    let version = match &status.save {
                        SaveStatus::Saved {
                            material_version, ..
                        }
                        | SaveStatus::Saving {
                            material_version, ..
                        }
                        | SaveStatus::SaveBlocked {
                            material_version, ..
                        } => Some(material_version),
                        _ => None,
                    };
                    if let (Some(session), Some(version)) = (entry.session.clone(), version)
                        && entry.requested_material_version.as_ref() != Some(version)
                        && entry
                            .material_retry_after
                            .is_none_or(|retry| tokio::time::Instant::now() >= retry)
                        && !entry.refreshing
                        && entry.busy != Some("closing")
                        && entry.busy != Some("compacting")
                        && entry.busy != Some("rewinding")
                        && self.jobs.len() < super::super::state::MAX_JOBS
                    {
                        entry.refreshing = true;
                        entry.requested_material_version = Some(version.clone());
                        #[cfg(test)]
                        {
                            entry.material_reads += 1;
                        }
                        let key = entry.key.clone();
                        super::super::jobs::spawn_job(
                            &mut self.jobs,
                            Some(key.clone()),
                            super::super::jobs::JobKind::Materials,
                            async move {
                                let result = super::super::jobs::blocking(move || {
                                    super::super::jobs::MaterialView::read(&session)
                                })
                                .await
                                .unwrap_or_else(|e| Err(e.to_string()));
                                Message::Materials(key, result)
                            },
                        );
                    }
                }
            }
        }
        self.poll_history();
        let theme = self.theme();
        let mut wrap_job = None;
        if let Some(entry) = self.entries.get_mut(self.selected)
            && !entry.wrapping
            && self.jobs.len() < super::super::state::MAX_JOBS
        {
            let width = self.view_width;
            let history = entry.history.display();
            let current_stale = entry.rows.as_ref().is_none_or(|rows| {
                rows.width != width
                    || rows.theme != theme
                    || rows.thinking != entry.thinking
                    || !Arc::ptr_eq(&rows.transcript, &entry.transcript)
            });
            let history_stale = match (&entry.history_rows, &history) {
                (None, None) => false,
                (Some(rows), Some(display)) => {
                    rows.width != width
                        || rows.theme != theme
                        || rows.thinking != entry.thinking
                        || !Arc::ptr_eq(&rows.transcript, display)
                }
                _ => true,
            };
            if current_stale || history_stale {
                entry.wrapping = true;
                wrap_job = Some((
                    entry.key.clone(),
                    entry.transcript.clone(),
                    history,
                    entry.thinking.clone(),
                ));
            }
        }
        if let Some((key, transcript, history, thinking)) = wrap_job {
            let width = self.view_width;
            self.spawn_job(
                Some(key.clone()),
                super::super::jobs::JobKind::Wrapping,
                async move {
                    let current_thinking = thinking.clone();
                    let rows = super::super::jobs::blocking(move || {
                        Rows::wrap_with_thinking(transcript, width, &theme, &current_thinking)
                    })
                    .await
                    .expect("pure text layout");
                    let history_rows = match history {
                        Some(history) => Some(
                            super::super::jobs::blocking(move || {
                                Rows::wrap_with_thinking(history, width, &theme, &thinking)
                            })
                            .await
                            .expect("pure text layout"),
                        ),
                        None => None,
                    };
                    Message::Wrapped(key, rows, history_rows)
                },
            );
        }
        self.refresh_size_flags();
        self.update_approval_guard();
        self.update_workspace_trust_guard();
        self.update_repair_guard();
        self.update_folder_trust_guard();
        self.update_ctrl_c_exit_grace();
        self.try_dequeue_ready();
        let animating = self.startup.is_none()
            && self
                .entries
                .get(self.selected)
                .is_some_and(Entry::is_animating);
        if animating {
            self.tick_phase = (self.tick_phase + 1) % 2;
            if self.tick_phase == 0 {
                self.spinner_tick = self.spinner_tick.wrapping_add(1);
                self.dirty = true;
            }
        } else {
            self.tick_phase = 0;
        }
        if self.quitting {
            for index in 0..self.entries.len() {
                self.close(index, ClosePolicy::Save);
            }
            self.done = self
                .entries
                .iter()
                .all(|e| self.host.lookup(&e.id().into()).is_none())
                && self.jobs.is_empty();
        }
    }

    /// Read the next history record when the screen is not full or the user
    /// scrolled to the top of the loaded conversation.
    fn poll_history(&mut self) {
        if self.jobs.len() >= super::super::state::MAX_JOBS {
            return;
        }
        let theme = self.theme();
        let viewport_height = self.viewport_height;
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.session.is_none()
            || entry.viewed_agent_id.is_some()
            || entry.rows.is_none()
            || entry.wrapping
        {
            return;
        }
        if entry.history.loading() {
            return;
        }
        // Wait until the rows on screen match the cached history display, so a
        // fill-screen decision never runs ahead of a pending re-wrap.
        let display = entry.history.display();
        let history_ready = match (&display, &entry.history_rows) {
            (None, None) => true,
            (Some(display), Some(rows)) => {
                Arc::ptr_eq(&rows.transcript, display)
                    && rows.width == self.view_width
                    && rows.theme == theme
            }
            _ => false,
        };
        if !history_ready {
            return;
        }
        let fill_screen = entry.scroll.is_none() && entry.conversation_len() < viewport_height;
        let anchor_wanted = entry.history.wants_earlier() && entry.history.has_loaded();
        let Some(read) = entry.history.next_read(fill_screen) else {
            return;
        };
        if anchor_wanted {
            entry.history_anchor = Some(entry.scroll);
        }
        let Some(session) = entry.session.clone() else {
            entry.history.cancel_read();
            return;
        };
        let key = entry.key.clone();
        #[cfg(test)]
        {
            entry.record_reads += 1;
        }
        let record = read.record;
        super::super::jobs::spawn_job(
            &mut self.jobs,
            Some(key.clone()),
            super::super::jobs::JobKind::HistoryRead,
            async move {
                let id = record.clone();
                let result = super::super::jobs::blocking(move || {
                    session
                        .read_history_record(&id)
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
                Message::HistoryLoaded(key, record, result)
            },
        );
    }

    /// Replace the current materials with a model-written summary, as a job.
    pub(in super::super) fn compact(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to compact its context".into();
            return;
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to compact".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation".into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open a session first to compact its context".into();
            return;
        };
        if session.status().active_work.is_some() {
            entry.notice =
                "Cannot compact the context while a work is running; cancel it first".into();
            return;
        }
        entry.set_busy("compacting", now);
        entry.notice = "Compacting the context; the replaced conversation stays on screen".into();
        let key = entry.key.clone();
        self.spawn_job(
            Some(key.clone()),
            super::super::jobs::JobKind::Compact,
            async move {
                let result = match session.compact().await {
                    Ok(outcome) => {
                        let reader = session.clone();
                        super::super::jobs::blocking(move || {
                            Ok(super::super::jobs::CompactedReload {
                                outcome,
                                view: super::super::jobs::MaterialView::read(&reader)?,
                            })
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                    }
                    Err(error) => {
                        let hint = repair_action_hint(&error);
                        Err(format!("{error}{hint}"))
                    }
                };
                Message::Compacted(key, result)
            },
        );
    }

    pub async fn emergency_close(&mut self) -> Vec<String> {
        for entry in &mut self.entries {
            if let Some(tok) = entry.user_shell_cancel.take() {
                tok.cancel();
            }
            entry.user_shell_running = None;
        }
        self.jobs.abort_all();
        while self.jobs.join_next().await.is_some() {}
        let mut reports = Vec::new();
        for entry in &self.entries {
            let Some(status) = self.host.lookup(&entry.id().into()) else {
                continue;
            };
            match self.host.close(&status.target, ClosePolicy::Save).await {
                Ok(outcome) => reports.push(close_label(&outcome)),
                Err(error) => {
                    reports.push(format!("{}: save failed: {error}", entry.id()));
                    if let Some(session) = entry.session.clone() {
                        let dir: PathBuf = self.options.recovery_dir.clone();
                        reports.push(
                            match super::super::jobs::blocking(move || {
                                export_detached(&session, &dir)
                            })
                            .await
                            {
                                Ok(Ok((path, importable))) => format!(
                                    "Recovery materials: {path}{}",
                                    export_warning(importable)
                                ),
                                other => format!("Recovery export failed: {other:?}"),
                            },
                        );
                    }
                    match self
                        .host
                        .close(&status.target, ClosePolicy::DiscardLocal)
                        .await
                    {
                        Ok(outcome) => reports.push(close_label(&outcome)),
                        Err(error) => reports.push(format!("Resource cleanup failed: {error}")),
                    }
                }
            }
        }
        reports
    }
    pub(in super::super) fn apply_permission_mode(
        &mut self,
        mode: tars_app::permission::PermissionMode,
    ) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to change its permission mode".into();
            return;
        };
        let Some(session) = &entry.session else {
            self.notice = "Open a session first to change its permission mode".into();
            return;
        };
        match session.set_permission_mode(mode) {
            Ok((_new_mode, _)) => {
                self.notice.clear();
                self.dirty = true;
            }
            Err(error) => {
                self.notice = format!("Failed to set permission mode: {error}");
                self.dirty = true;
            }
        }
    }

    pub(in super::super) fn cycle_permission_mode(&mut self) {
        let Some(entry) = self.entries.get(self.selected) else {
            self.notice = "Open a session first to change its permission mode".into();
            return;
        };
        let Some(session) = &entry.session else {
            self.notice = "Open a session first to change its permission mode".into();
            return;
        };
        let current_mode = session
            .permission_mode()
            .map_or(tars_app::permission::PermissionMode::Ask, |(m, _)| m);
        let next_mode = match current_mode {
            tars_app::permission::PermissionMode::Ask => {
                tars_app::permission::PermissionMode::WorkspaceAccess
            }
            tars_app::permission::PermissionMode::WorkspaceAccess
            | tars_app::permission::PermissionMode::ReadOnly
            | tars_app::permission::PermissionMode::FullAccess => {
                tars_app::permission::PermissionMode::Ask
            }
        };
        self.apply_permission_mode(next_mode);
    }

    pub(in super::super) fn try_dequeue_ready(&mut self) {
        if self.quitting
            || self.confirmation.is_some()
            || self.panel.is_some()
            || self.folder_trust.is_some()
            || self.jobs.len() >= super::super::state::MAX_JOBS
        {
            return;
        }
        for index in 0..self.entries.len() {
            let (session, eligible) = {
                let entry = &self.entries[index];
                let ok = !entry.queued_prompts.is_empty()
                    && !entry.queue_paused
                    && !entry.turn_in_flight
                    && entry.busy.is_none()
                    && entry.viewed_agent_id.is_none()
                    && !entry.has_pending_prompt()
                    && entry.workspace_rules_trust.is_none()
                    && entry.workspace_agents_trust.is_none()
                    && entry.workspace_mcp_trust.is_none()
                    && entry.repair_job.is_none();
                (entry.session.clone(), ok)
            };
            if !eligible {
                continue;
            }
            let Some(session) = session else {
                continue;
            };
            let status = session.status();
            if matches!(status.save, SaveStatus::SaveBlocked { .. }) {
                let entry = &mut self.entries[index];
                entry.queue_paused = true;
                let count = entry.queued_prompts.len();
                entry.notice = format!(
                    "Save blocked; {count} queued message(s) paused — /queue pop to edit or /queue clear"
                );
                self.dirty = true;
                continue;
            }
            if status.lifecycle != tars_app::application::Lifecycle::Open {
                if matches!(
                    status.lifecycle,
                    tars_app::application::Lifecycle::Closing
                        | tars_app::application::Lifecycle::Closed
                        | tars_app::application::Lifecycle::Faulted
                        | tars_app::application::Lifecycle::Failed
                ) {
                    self.entries[index].queue_paused = true;
                    self.dirty = true;
                }
                continue;
            }
            if status.active_work.is_some()
                || matches!(
                    status.save,
                    SaveStatus::Saving { .. } | SaveStatus::Dirty { .. }
                )
            {
                continue;
            }
            if session
                .inspect_repair(None)
                .is_ok_and(|insp| insp.diagnosis.unpaired_count > 0)
            {
                let entry = &mut self.entries[index];
                entry.queue_paused = true;
                let count = entry.queued_prompts.len();
                entry.notice = format!(
                    "Materials need repair; {count} queued message(s) paused — /repair or /queue pop"
                );
                self.dirty = true;
                continue;
            }
            let Some(next) = self.entries[index].queued_prompts.pop_front() else {
                continue;
            };
            match self.submit_prompt_at(index, next, false) {
                Ok(()) => {
                    self.dirty = true;
                }
                Err((None, returned)) => {
                    self.entries[index].queued_prompts.push_front(returned);
                }
                Err((Some(error), returned)) => {
                    self.entries[index].queued_prompts.push_front(returned);
                    if !matches!(
                        error,
                        tars_app::application::ApplicationError::Saving
                            | tars_app::application::ApplicationError::Session(
                                tars_app::session::SessionError::Busy { .. }
                            )
                    ) {
                        let entry = &mut self.entries[index];
                        entry.queue_paused = true;
                        let count = entry.queued_prompts.len();
                        let hint = repair_action_hint(&error);
                        entry.notice = format!(
                            "Auto-submit paused ({error}{hint}); {count} queued message(s) waiting — /queue pop or /queue clear"
                        );
                    }
                    self.dirty = true;
                }
            }
        }
    }
}
