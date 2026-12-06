use super::super::{
    App, Panel,
    jobs::{self, Message, save_label},
    state::{self, Key, QueuedPrompt},
};
use super::{PendingRepairSubmit, RepairOptionKind, RepairPanel};
use causa::{kernel::BlockId, runtime::new_block_id};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use tars_app::application::{RepairMode, RepairPlan, SaveStatus};

impl App {
    fn apply_repair_action(&mut self, action: RepairOptionKind) {
        if !self.capacity() {
            return;
        }
        let Some(Panel::Repair(panel)) = self.panel.as_mut() else {
            return;
        };
        if panel.busy {
            return;
        }
        let Some(plan) = panel.plan.take() else {
            return;
        };
        let key = panel.key.clone();
        let pending_submit = panel.pending_submit.take();
        panel.guard.disarm();
        panel.busy = true;
        panel.pending_apply_action = Some(action.clone());
        panel.plan_summary_line = Some("Applying repair and waiting for persistence…".into());
        panel.lines =
            vec!["Applying the preview and waiting for saving. Your draft is retained.".into()];
        panel.scroll = 0;
        let request = panel.request;
        self.start_apply_repair_with_request(key, request, plan, action, pending_submit);
    }

    pub(super) fn start_apply_repair_job(
        &mut self,
        key: Key,
        plan: RepairPlan,
        action: RepairOptionKind,
        pending_submit: Option<PendingRepairSubmit>,
    ) {
        if !self.capacity() {
            return;
        }
        let request = new_block_id();
        self.start_apply_repair_with_request(key, request, plan, action, pending_submit);
    }

    fn start_apply_repair_with_request(
        &mut self,
        key: Key,
        request: BlockId,
        plan: RepairPlan,
        action: RepairOptionKind,
        pending_submit: Option<PendingRepairSubmit>,
    ) {
        let now = self.clock.now();
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) else {
            return;
        };
        let Some(session) = entry.session.clone() else {
            return;
        };
        let workspace_root = entry.workspace_root.clone();
        let host = self.host.clone();
        let enable_workspace = matches!(action, RepairOptionKind::AlwaysWorkspaceAndSend { .. });
        entry.set_busy("repairing materials", now);
        entry.repair_job = Some(request);
        if let Some(pending) = pending_submit {
            entry.pending_repair_submit = Some((request, pending));
        }
        self.spawn_job(
            Some(key.clone()),
            jobs::JobKind::Repair(request),
            async move {
                let applying = session.clone();
                let applied = jobs::blocking(move || {
                    applying
                        .apply_repair(&plan)
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
                let did_apply = applied.is_ok();
                let result = match applied {
                    Ok(_) => session
                        .wait_saved()
                        .await
                        .map_err(|error| error.to_string()),
                    Err(error) => Err(error),
                };
                if result.is_ok()
                    && enable_workspace
                    && let Some(ws) = workspace_root
                {
                    let _ = host.set_workspace_auto_repair(&ws, true).await;
                }
                Message::RepairApplied(key, request, did_apply, result)
            },
        );
    }

    pub(in super::super) fn repair_applied(
        &mut self,
        key: Key,
        request: BlockId,
        applied: bool,
        result: Result<SaveStatus, String>,
    ) {
        self.repair_job_finished(&key, request);
        let pending_submit = self.entry_mut(&key).and_then(|entry| {
            entry
                .pending_repair_submit
                .take()
                .filter(|(id, _)| *id == request)
                .map(|(_, submit)| submit)
        });

        let panel_action = self
            .repair_panel(&key, request)
            .and_then(|panel| panel.pending_apply_action.take());
        let had_panel = self.repair_panel(&key, request).is_some();
        let sends_pending = if had_panel {
            panel_action
                .as_ref()
                .is_some_and(RepairOptionKind::sends_pending)
        } else {
            pending_submit.is_some()
        };

        let message = match &result {
            Ok(save) => format!(
                "Repair applied; {}. Original work unchanged. Esc returns to your draft; send it explicitly to start new work.",
                save_label(save)
            ),
            Err(error) if applied => format!(
                "Materials repaired, saving needs attention: {error}. Ctrl-R retries the same save; Ctrl-E exports current Context."
            ),
            Err(error) => {
                format!("Repair rejected; materials unchanged: {error}. F7 prepares a fresh view.")
            }
        };

        let entry_idx = self.entries.iter().position(|e| e.key == key);
        let has_draft = entry_idx
            .and_then(|idx| self.entries.get(idx))
            .is_some_and(state::Entry::has_draft);

        if let Some(entry) = self.entry_mut(&key) {
            if entry.busy == Some("repairing materials") {
                entry.clear_busy();
            }
            entry.notice = message.clone();
        }

        if result.is_ok() {
            if sends_pending
                && let Some(idx) = entry_idx
                && let Some(pending) = pending_submit
            {
                if had_panel {
                    self.panel = None;
                }
                let images = self
                    .entries
                    .get_mut(idx)
                    .map(|e| std::mem::take(&mut e.pending_images))
                    .unwrap_or_default();
                let prompt = QueuedPrompt::new(pending.text, images);
                match self.submit_prompt_at(idx, prompt, pending.clear_editor_on_submit) {
                    Ok(()) => {
                        if let Some(entry) = self.entries.get_mut(idx) {
                            entry.queue_paused = false;
                        }
                        self.refresh_viewport_height();
                    }
                    Err((err, returned)) => {
                        if let Some(entry) = self.entries.get_mut(idx) {
                            entry.pending_images = returned.images;
                            if let Some(reason) = err {
                                entry.notice = format!("Repaired, but could not send: {reason}");
                            }
                        }
                    }
                }
                return;
            }
            if had_panel && has_draft {
                self.panel = None;
                if let Some(entry) = self.entry_mut(&key) {
                    entry.notice = message;
                }
                self.refresh_viewport_height();
                return;
            }
        }

        if let Some(panel) = self.repair_panel(&key, request) {
            panel.guard.disarm();
            panel.busy = false;
            panel.options.clear();
            panel.call_rows.clear();
            panel.summary_headline = message.clone();
            panel.plan_summary_line = None;
            panel.lines = vec![message];
            if result.is_err()
                && let Some(pending) = pending_submit
            {
                panel.pending_submit = Some(pending);
            }
        }
    }

    pub(in super::super) fn workspace_auto_repair_updated(
        &mut self,
        key: Key,
        request: BlockId,
        enabled: bool,
        result: Result<(), String>,
    ) {
        self.repair_job_finished(&key, request);
        match result {
            Ok(()) => {
                let status = if enabled {
                    "Workspace auto-repair enabled for this workspace"
                } else {
                    "Workspace auto-repair disabled; future side-effect interrupts will confirm"
                };
                if let Some(entry) = self.entry_mut(&key) {
                    entry.notice = status.into();
                }
                if let Some(panel) = self.repair_panel(&key, request) {
                    panel.busy = false;
                    panel.workspace_auto_repair = enabled;
                }
            }
            Err(err) => {
                if let Some(entry) = self.entry_mut(&key) {
                    entry.notice = format!("Failed to update workspace auto-repair setting: {err}");
                }
                if let Some(panel) = self.repair_panel(&key, request) {
                    panel.busy = false;
                }
            }
        }
    }

    fn toggle_workspace_auto_repair(&mut self, enable: bool) {
        let Some(Panel::Repair(panel)) = self.panel.as_mut() else {
            return;
        };
        if panel.busy {
            return;
        }
        let Some(workspace_root) = panel.workspace_root.clone() else {
            return;
        };
        let Some(entry) = self.entries.iter_mut().find(|e| e.key == panel.key) else {
            return;
        };
        if entry.repair_job.is_some() {
            return;
        }
        panel.busy = true;
        panel.request = new_block_id();
        entry.repair_job = Some(panel.request);
        let key = panel.key.clone();
        let request = panel.request;
        let host = self.host.clone();
        self.spawn_job(
            Some(key.clone()),
            jobs::JobKind::Repair(request),
            async move {
                let result = host
                    .set_workspace_auto_repair(&workspace_root, enable)
                    .await
                    .map_err(|e| e.to_string());
                Message::WorkspaceAutoRepairUpdated(key, request, enable, result)
            },
        );
    }

    fn select_repair_option(&mut self, index: usize) {
        let mode_needed = {
            let Some(Panel::Repair(panel)) = self.panel.as_mut() else {
                return;
            };
            if index >= panel.options.len() {
                return;
            }
            panel.selected_option = index;
            let wanted_adopt = panel.options[index].kind.adopt();
            match wanted_adopt {
                Some(adopt) => {
                    let current_adopt = panel
                        .plan
                        .as_ref()
                        .map(|p| matches!(p.mode(), RepairMode::AdoptOriginal(_)));
                    if current_adopt != Some(adopt) {
                        if adopt {
                            panel.work.clone().map(RepairMode::AdoptOriginal)
                        } else {
                            Some(RepairMode::RemoveUnpaired)
                        }
                    } else {
                        None
                    }
                }
                None => None,
            }
        };
        if let Some(mode) = mode_needed {
            self.prepare_repair(mode);
        }
    }

    pub(in super::super) fn repair_key(&mut self, key: KeyEvent) {
        if self.is_repair_guarded() {
            if key.code == KeyCode::Esc {
                self.panel = None;
                return;
            }
            if let Some(Panel::Repair(panel)) = &mut self.panel {
                scroll_repair(panel, key.code, self.view_width);
            }
            return;
        }

        if key.code == KeyCode::Esc {
            self.panel = None;
            return;
        }
        if key.code == KeyCode::F(4) && key.kind == KeyEventKind::Press {
            self.panel = None;
            if !self.entries.is_empty() {
                self.selected = (self.selected + 1) % self.entries.len();
            }
            return;
        }
        if key.kind == KeyEventKind::Press {
            if key.code == KeyCode::F(7) {
                self.show_repair();
                return;
            }
            if crate::input::control(key, 'r') {
                self.panel = None;
                self.retry();
                return;
            }
            if crate::input::control(key, 'e') {
                self.panel = None;
                self.export();
                return;
            }
            if key.code == KeyCode::Char('d')
                && let Some(Panel::Repair(panel)) = &mut self.panel
            {
                panel.show_details = !panel.show_details;
                panel.scroll = 0;
                return;
            }
            if key.code == KeyCode::Char('u')
                && let Some(Panel::Repair(panel)) = &self.panel
                && panel.workspace_auto_repair
                && panel.workspace_root.is_some()
            {
                self.toggle_workspace_auto_repair(false);
                return;
            }
            if key.code == KeyCode::Char('w')
                && let Some(Panel::Repair(panel)) = &self.panel
                && let Some(idx) = panel
                    .options
                    .iter()
                    .position(|o| matches!(o.kind, RepairOptionKind::AlwaysWorkspaceAndSend { .. }))
            {
                self.select_repair_option(idx);
                if let Some(Panel::Repair(panel)) = &self.panel
                    && panel.plan.is_some()
                {
                    let kind = panel.options[idx].kind.clone();
                    self.apply_repair_action(kind);
                }
                return;
            }
            if key.code == KeyCode::Enter {
                enum EnterPlan {
                    Apply(RepairOptionKind),
                    Prepare(RepairMode),
                    Close,
                    Noop,
                }
                let next = match &self.panel {
                    Some(Panel::Repair(panel)) => {
                        if let Some(opt) = panel.options.get(panel.selected_option) {
                            match &opt.kind {
                                RepairOptionKind::Cancel => EnterPlan::Close,
                                kind => {
                                    let want_adopt = kind.adopt().unwrap_or(false);
                                    let matches_plan = panel.plan.as_ref().is_some_and(|p| {
                                        matches!(p.mode(), RepairMode::AdoptOriginal(_))
                                            == want_adopt
                                    });
                                    if matches_plan {
                                        EnterPlan::Apply(kind.clone())
                                    } else if want_adopt {
                                        if let Some(work) = &panel.work {
                                            EnterPlan::Prepare(RepairMode::AdoptOriginal(
                                                work.clone(),
                                            ))
                                        } else {
                                            EnterPlan::Prepare(RepairMode::RemoveUnpaired)
                                        }
                                    } else {
                                        EnterPlan::Prepare(RepairMode::RemoveUnpaired)
                                    }
                                }
                            }
                        } else if panel.plan.is_some() {
                            EnterPlan::Apply(RepairOptionKind::RepairOnly {
                                adopt: panel.can_adopt,
                            })
                        } else {
                            EnterPlan::Noop
                        }
                    }
                    _ => EnterPlan::Noop,
                };
                match next {
                    EnterPlan::Close => self.panel = None,
                    EnterPlan::Prepare(mode) => self.prepare_repair(mode),
                    EnterPlan::Apply(kind) => self.apply_repair_action(kind),
                    EnterPlan::Noop => {}
                }
                return;
            }
            if key.code == KeyCode::Char('r') {
                if let Some(Panel::Repair(panel)) = &mut self.panel
                    && let Some(idx) = panel
                        .options
                        .iter()
                        .position(|o| o.kind.adopt() == Some(false))
                {
                    panel.selected_option = idx;
                }
                self.prepare_repair(RepairMode::RemoveUnpaired);
                return;
            }
            if key.code == KeyCode::Char('a') {
                let target_work = match &mut self.panel {
                    Some(Panel::Repair(panel)) if panel.can_adopt => {
                        if let Some(idx) = panel
                            .options
                            .iter()
                            .position(|o| o.kind.adopt() == Some(true))
                        {
                            panel.selected_option = idx;
                        }
                        panel.work.clone()
                    }
                    _ => None,
                };
                if let Some(work) = target_work {
                    self.prepare_repair(RepairMode::AdoptOriginal(work));
                }
                return;
            }
            if matches!(key.code, KeyCode::Up | KeyCode::Down)
                && let Some(Panel::Repair(panel)) = &self.panel
                && !panel.show_details
                && !panel.options.is_empty()
            {
                let len = panel.options.len();
                let next = match key.code {
                    KeyCode::Up => {
                        if panel.selected_option == 0 {
                            len - 1
                        } else {
                            panel.selected_option - 1
                        }
                    }
                    KeyCode::Down => (panel.selected_option + 1) % len,
                    _ => panel.selected_option,
                };
                self.select_repair_option(next);
                return;
            }
        }
        if let Some(Panel::Repair(panel)) = &mut self.panel {
            scroll_repair(panel, key.code, self.view_width);
        }
    }
}

fn scroll_repair(panel: &mut RepairPanel, code: KeyCode, view_width: u16) {
    let max = crate::transcript::detail_rows(&panel.lines, view_width)
        .count()
        .saturating_sub(1);
    match code {
        KeyCode::Down => panel.scroll = panel.scroll.saturating_add(1).min(max),
        KeyCode::PageDown => panel.scroll = panel.scroll.saturating_add(5).min(max),
        KeyCode::Up => panel.scroll = panel.scroll.saturating_sub(1),
        KeyCode::PageUp => panel.scroll = panel.scroll.saturating_sub(5),
        _ => {}
    }
}
