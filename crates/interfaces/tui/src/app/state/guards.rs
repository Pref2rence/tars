use crate::text::CTRL_C_EXIT_GRACE_WINDOW;
use std::path::{Path, PathBuf};

use super::super::Panel;
use super::App;
use super::prompts::{PromptKind, VisibleApproval};
use super::trust_prompts::{VisibleWorkspaceTrust, VisibleWorkspaceTrustKind};
use crate::text::CONFIRM_GUARD_WINDOW;

impl App {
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
            || entry.workspace_config_trust.is_some()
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
    pub(in super::super) fn current_visible_workspace_trust(
        &self,
    ) -> Option<VisibleWorkspaceTrust> {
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
        } else if entry.workspace_config_trust.is_some() {
            Some(VisibleWorkspaceTrust {
                key: entry.key.clone(),
                kind: VisibleWorkspaceTrustKind::Config,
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
        if let Some(Panel::Repair(panel)) = self.panel.as_mut()
            && panel.guard.check_expired(self.clock.now())
        {
            self.dirty = true;
        }
    }
    pub(crate) fn is_repair_guarded(&self) -> bool {
        match &self.panel {
            Some(Panel::Repair(panel)) if panel.plan.is_some() => {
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
    pub(crate) fn advance_clock(&mut self, duration: std::time::Duration) {
        self.clock.advance(duration);
        self.update_approval_guard();
        self.update_workspace_trust_guard();
        self.update_repair_guard();
        self.update_folder_trust_guard();
        self.update_startup_guard();
        self.update_ctrl_c_exit_grace();
    }
}
