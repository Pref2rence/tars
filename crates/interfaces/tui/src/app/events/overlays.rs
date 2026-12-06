use super::super::state::{App, PromptKind};
use super::prompts::clear_approvals;
use crate::input;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

impl App {
    pub(super) fn handle_approval_key(
        &mut self,
        key: KeyEvent,
        front_prompt: Option<PromptKind>,
        is_guarded: bool,
    ) -> bool {
        if let Some(entry) = self.entries.get_mut(self.selected)
            && front_prompt == Some(PromptKind::Approval)
        {
            if key.kind != KeyEventKind::Press {
                return true;
            }
            // The approval panel needs 30 x 19 to contain its body. Keep only
            // the escape hatches that do not decide the pending request.
            if self.too_small || self.view_height < 19 || self.view_width.saturating_add(4) < 30 {
                if key.code == KeyCode::Esc || input::control(key, 'c') {
                    clear_approvals(entry);
                    self.cancel();
                    self.update_approval_guard();
                }
                return true;
            }

            // Accidental-key guard: right after the request on screen appears or
            // changes without a key press, keys typed for something else must not
            // decide it. Only cancel and scroll act for 500 ms; the rest is dropped.
            if is_guarded {
                if key.code == KeyCode::Esc || input::control(key, 'c') {
                    clear_approvals(entry);
                    self.cancel();
                    self.update_approval_guard();
                } else {
                    super::prompts::scroll_approval(entry, key.code);
                }
                return true;
            }

            if input::control(key, 'w') {
                self.request_close();
                return true;
            }
            let is_backtab = key.code == KeyCode::BackTab
                || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT));
            if is_backtab {
                self.cycle_permission_mode();
                return true;
            }
            if entry.approval_reason.is_some() {
                match key.code {
                    KeyCode::Enter => {
                        let reason = entry.approval_reason.take().unwrap();
                        let trimmed = reason.trim();
                        let reason_opt = if trimmed.is_empty() {
                            None
                        } else {
                            Some(trimmed.to_string())
                        };
                        if let Some(req) = entry.approval_queue.pop_front() {
                            req.respond(tars_app::permission::ApprovalDecision::Deny {
                                reason: reason_opt,
                            });
                            entry.approval_scroll = 0;
                        }
                        self.update_approval_guard();
                        return true;
                    }
                    KeyCode::Esc => {
                        entry.approval_reason = None;
                    }
                    KeyCode::Backspace => {
                        if let Some(r) = &mut entry.approval_reason {
                            r.pop();
                        }
                    }
                    KeyCode::Char(c)
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                            && !c.is_control() =>
                    {
                        if let Some(r) = &mut entry.approval_reason {
                            r.push(c);
                        }
                    }
                    _ => {}
                }
                return true;
            }

            let (is_command, has_command_rules, can_save_workspace_rule) =
                match entry.approval_queue.front().map(|req| &req.subject) {
                    Some(tars_app::permission::ApprovalSubject::Command {
                        suggested_prefixes,
                        can_save_workspace_rule,
                        ..
                    }) => (
                        true,
                        !suggested_prefixes.is_empty(),
                        !suggested_prefixes.is_empty() && *can_save_workspace_rule,
                    ),
                    _ => (false, false, false),
                };

            let no_ctrl_alt = !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            match key.code {
                KeyCode::Enter | KeyCode::Char('y' | 'Y') if no_ctrl_alt => {
                    if let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_app::permission::ApprovalDecision::Allow);
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return true;
                }
                KeyCode::Char('1') if is_command && no_ctrl_alt => {
                    if let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_app::permission::ApprovalDecision::Allow);
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return true;
                }
                KeyCode::Char('s' | 'S' | '2') if has_command_rules && no_ctrl_alt => {
                    if let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_app::permission::ApprovalDecision::AllowForSession);
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return true;
                }
                KeyCode::Char('w' | 'W' | '3') if can_save_workspace_rule && no_ctrl_alt => {
                    if let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_app::permission::ApprovalDecision::AllowInWorkspace);
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return true;
                }
                KeyCode::Char('n') if no_ctrl_alt => {
                    if let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_app::permission::ApprovalDecision::Deny { reason: None });
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return true;
                }
                KeyCode::Char('N' | 'r' | 'R') if no_ctrl_alt => {
                    entry.approval_reason = Some(String::new());
                }
                KeyCode::Esc | KeyCode::Char('c')
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        || key.code == KeyCode::Esc =>
                {
                    clear_approvals(entry);
                    self.cancel();
                    self.update_approval_guard();
                    return true;
                }
                code => super::prompts::scroll_approval(entry, code),
            }
            return true;
        }
        false
    }

    pub(super) fn handle_find_key(&mut self, key: KeyEvent) -> bool {
        if input::control(key, 'f') {
            self.open_find(None);
            return true;
        }
        if self.find.as_ref().is_some_and(|f| f.editing) {
            let no_ctrl_alt = !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            match key.code {
                KeyCode::Esc if key.kind == KeyEventKind::Press => {
                    self.close_find();
                    return true;
                }
                KeyCode::Enter
                    if key.kind == KeyEventKind::Press
                        && !key.modifiers.intersects(
                            KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL,
                        ) =>
                {
                    if let Some(find) = &mut self.find
                        && !find.matches.is_empty()
                    {
                        find.editing = false;
                    }
                    return true;
                }
                KeyCode::Backspace => {
                    if let Some(find) = &mut self.find {
                        find.query.pop();
                    }
                    self.recompute_find_matches(true);
                    return true;
                }
                KeyCode::Up if key.modifiers.is_empty() => {
                    self.step_find_match(false);
                    return true;
                }
                KeyCode::Down if key.modifiers.is_empty() => {
                    self.step_find_match(true);
                    return true;
                }
                KeyCode::Tab if key.modifiers.is_empty() => {
                    return true;
                }
                KeyCode::Char(c) if no_ctrl_alt && !c.is_control() => {
                    if let Some(find) = &mut self.find {
                        find.query.push(c);
                    }
                    self.recompute_find_matches(true);
                    return true;
                }
                _ => {}
            }
        }
        if self.find.as_ref().is_some_and(|f| !f.editing) {
            let no_ctrl_alt = !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            match key.code {
                KeyCode::Esc if key.kind == KeyEventKind::Press => {
                    self.close_find();
                    return true;
                }
                KeyCode::Char('n') if key.kind == KeyEventKind::Press && no_ctrl_alt => {
                    self.step_find_match(true);
                    return true;
                }
                KeyCode::Char('N') if key.kind == KeyEventKind::Press && no_ctrl_alt => {
                    self.step_find_match(false);
                    return true;
                }
                KeyCode::Enter
                    if key.kind == KeyEventKind::Press
                        && !key.modifiers.intersects(
                            KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL,
                        ) =>
                {
                    self.step_find_match(true);
                    return true;
                }
                KeyCode::Down if key.modifiers.is_empty() => {
                    self.step_find_match(true);
                    return true;
                }
                KeyCode::Up if key.modifiers.is_empty() => {
                    self.step_find_match(false);
                    return true;
                }
                KeyCode::Char('/') if key.kind == KeyEventKind::Press && no_ctrl_alt => {
                    if let Some(find) = &mut self.find {
                        find.editing = true;
                    }
                    return true;
                }
                _ => {}
            }
        }
        false
    }
}
