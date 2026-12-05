use super::state::{App, Confirmation};
use crate::{input, render};
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use std::{io, time::Duration};
use tars_core::application::ClosePolicy;

impl App {
    pub async fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        let mut events = EventStream::new();
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Environment checks begin after terminal initialization; the main
        // screen is only drawn once the splash settles.
        self.begin_startup();
        loop {
            tokio::select! {
                event = events.next() => match event {
                    Some(Ok(event)) => {
                        self.event(event);
                        if let Some(pending) = self.pending_external_edit.take() {
                            let edit_result = match crate::input::editor::resolve_editor_command() {
                                Ok(cmd) => {
                                    drop(events);
                                    let res = match crate::terminal::run_with_suspended_terminal(
                                        terminal,
                                        || {
                                            crate::input::editor::edit_prompt_with_command(
                                                &cmd,
                                                &pending.initial,
                                            )
                                        },
                                    ) {
                                        Ok(res) => res,
                                        Err(io_err) => {
                                            Err(format!("Terminal suspend/resume failed: {io_err}"))
                                        }
                                    };
                                    events = EventStream::new();
                                    res
                                }
                                Err(err) => Err(err),
                            };
                            self.apply_external_edit_result(&pending.key, edit_result);
                            let size = terminal.size()?;
                            self.view_width = render::transcript_width(size.width);
                            self.view_height = size.height;
                            self.refresh_size_flags();
                            self.viewport_height =
                                render::conversation_height(size.height, size.width, self);
                            terminal.draw(|frame| render::draw(frame, self))?;
                            self.dirty = false;
                        }
                    }
                    Some(Err(error)) => return Err(error),
                    None => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "terminal input closed")),
                },
                result = self.jobs.join_next(), if !self.jobs.is_empty() => {
                    match result {
                        Some(Ok(message)) => self.complete(message),
                        // A cancelled or ended adapter must not close other
                        // sessions. Panics already arrive as JobPanicked.
                        // Quitting the splash aborts its checks, so a cancelled
                        // startup job is not a UI failure.
                        Some(Err(error)) if error.is_cancelled() => {}
                        Some(Err(error)) => {
                            self.notice = format!("UI task ended: {error}");
                            self.dirty = true;
                        }
                        None => {},
                    }
                },
                _ = tick.tick() => {
                    let size = terminal.size()?;
                    self.view_width = render::transcript_width(size.width);
                    self.view_height = size.height;
                    self.refresh_size_flags();
                    self.viewport_height = render::conversation_height(size.height, size.width, self);
                    self.poll();
                    if self.done { return Ok(()); }
                    if self.dirty {
                        terminal.draw(|frame| render::draw(frame, self))?;
                        self.dirty = false;
                    }
                },
            }
        }
    }
    pub(super) fn event(&mut self, event: Event) {
        if let Event::Mouse(mouse) = event {
            self.mouse_event(mouse);
            return;
        }
        self.dirty = true;
        if self.startup.is_some() {
            self.startup_event(event);
            return;
        }
        self.update_approval_guard();
        self.update_workspace_trust_guard();
        self.update_repair_guard();
        self.update_folder_trust_guard();
        self.update_ctrl_c_exit_grace();
        let is_guarded = self.is_approval_guarded();
        let is_workspace_trust_guarded = self.is_workspace_trust_guarded();
        if let Event::Resize(width, height) = event {
            self.text_selection = None;
            self.view_width = render::transcript_width(width);
            self.view_height = height;
            self.refresh_size_flags();
            self.viewport_height = render::conversation_height(height, width, self);
            let theme = self.theme();
            if let Some(entry) = self.entries.get_mut(self.selected) {
                entry.live_view_width = self.view_width;
                if entry.preview.is_active() {
                    entry.preview.layout_with_theme(self.view_width, &theme);
                }
            }
            let view_width = self.view_width;
            if let Some(super::Panel::Info {
                title,
                kind,
                lines,
                scroll,
                ..
            }) = &mut self.panel
            {
                let max_rows =
                    if title == super::KEYBOARD_SHORTCUTS_TITLE || title == "Keyboard shortcuts" {
                        crate::transcript::shortcuts_panel_row_count(lines, view_width, &theme)
                    } else {
                        crate::transcript::info_panel_row_count(kind, lines, view_width, &theme)
                    };
                *scroll = (*scroll).min(max_rows.saturating_sub(1));
            }
            if let Some(super::Panel::Repair(panel)) = &mut self.panel {
                panel.scroll = panel.scroll.min(
                    crate::transcript::detail_rows(&panel.lines, self.view_width)
                        .count()
                        .saturating_sub(1),
                );
            }
            self.update_approval_guard();
            self.update_workspace_trust_guard();
            return;
        }
        if let Event::Paste(text) = &event {
            if self.quitting || self.confirmation.is_some() {
                return;
            }
            self.ctrl_c_exit_armed = false;
            if let Some(panel) = &mut self.panel {
                match panel {
                    super::commands::Panel::Commands { query, selected }
                    | super::commands::Panel::Sessions {
                        query, selected, ..
                    }
                    | super::commands::Panel::Models { query, selected } => {
                        query.extend(text.chars().filter(|c| !c.is_control()));
                        *selected = 0;
                    }
                    super::commands::Panel::Provider(wizard) => {
                        wizard.paste_single_line(text);
                    }
                    super::commands::Panel::Mcp(mcp) => {
                        mcp.paste_single_line(text);
                    }
                    _ => {}
                }
                return;
            }
            if self.folder_trust.is_some() {
                return;
            }
            if let Some(entry) = self.entries.get_mut(self.selected) {
                if entry.workspace_rules_trust.is_some()
                    || entry.workspace_agents_trust.is_some()
                    || entry.workspace_mcp_trust.is_some()
                {
                    return;
                }
                if let Some(front_kind) = entry.front_prompt_kind() {
                    match front_kind {
                        super::state::PromptKind::Approval => {
                            if let Some(reason) = &mut entry.approval_reason
                                && !is_guarded
                            {
                                reason.extend(text.chars().filter(|c| !c.is_control()));
                            }
                            return;
                        }
                        super::state::PromptKind::Clarification => {
                            let too_small = self.too_small
                                || self.view_height < 19
                                || self.view_width.saturating_add(4) < 30;
                            if !is_guarded
                                && !too_small
                                && let Some(clar) = entry.clarification_queue.front_mut()
                                && clar.custom_editing
                            {
                                let remaining = super::state::MAX_CLARIFICATION_CUSTOM_CHARS
                                    .saturating_sub(clar.custom_draft.chars().count());
                                clar.custom_draft.extend(
                                    text.chars().filter(|c| !c.is_control()).take(remaining),
                                );
                            }
                            return;
                        }
                    }
                }
            }
            if let Some(find) = &mut self.find
                && find.editing
            {
                find.query.extend(text.chars().filter(|c| !c.is_control()));
                self.recompute_find_matches(true);
                return;
            }
            if let Some(search) = &mut self.history_search {
                search
                    .query
                    .extend(text.chars().filter(|c| !c.is_control()));
                search.selected = 0;
                return;
            }
            if self.entries.get(self.selected).is_some() {
                self.paste_into_composer(text);
            } else {
                self.scratch_paste_store
                    .paste(&mut self.scratch_editor, text, true);
            }
            self.sync_at_popup();
            return;
        }
        let Event::Key(key) = event else {
            return;
        };
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.kind == KeyEventKind::Repeat && key.modifiers.contains(KeyModifiers::CONTROL) {
            return;
        }
        if !input::control(key, 'c') {
            self.ctrl_c_exit_armed = false;
        }
        if let Some(confirmation) = self.confirmation.take() {
            if key.kind != KeyEventKind::Press {
                self.confirmation = Some(confirmation);
                return;
            }
            if input::control(key, 'c') {
                match confirmation {
                    Confirmation::Quit { .. } => self.quitting = true,
                    Confirmation::Close { .. }
                    | Confirmation::Discard
                    | Confirmation::DeleteSession { .. } => {}
                }
                self.update_approval_guard();
                self.update_workspace_trust_guard();
                return;
            }
            match key.code {
                KeyCode::Char('y') => match confirmation {
                    Confirmation::Quit { .. } => self.quitting = true,
                    Confirmation::Close { .. } => self.close(self.selected, ClosePolicy::Save),
                    Confirmation::Discard => self.close(self.selected, ClosePolicy::DiscardLocal),
                    Confirmation::DeleteSession { id, .. } => self.delete_session(id),
                },
                KeyCode::Char('n') | KeyCode::Esc => {}
                _ => self.confirmation = Some(confirmation),
            }
            self.update_approval_guard();
            self.update_workspace_trust_guard();
            return;
        }
        if self.quitting {
            return;
        }
        if input::control(key, 'q') {
            self.request_quit();
            return;
        }
        if input::control(key, 'c') {
            self.handle_ctrl_c();
            return;
        }
        if self.panel.is_some() {
            self.panel_key(key);
            self.update_approval_guard();
            self.update_workspace_trust_guard();
            return;
        }
        if self.folder_trust.is_some() {
            self.folder_trust_key(key);
            self.update_approval_guard();
            self.update_workspace_trust_guard();
            return;
        }
        let trust_kind = self.entries.get(self.selected).and_then(|entry| {
            if entry.workspace_rules_trust.is_some() {
                Some(TrustPromptKind::Rules)
            } else if entry.workspace_agents_trust.is_some() {
                Some(TrustPromptKind::Agents)
            } else if entry.workspace_mcp_trust.is_some() {
                Some(TrustPromptKind::Mcp)
            } else {
                None
            }
        });
        if let Some(kind) = trust_kind {
            self.workspace_trust_key(key, kind, is_workspace_trust_guarded);
            return;
        }
        let front_prompt = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.front_prompt_kind());
        if let Some(super::state::PromptKind::Clarification) = front_prompt {
            self.clarification_key(key, is_guarded);
            return;
        }
        if let Some(entry) = self.entries.get_mut(self.selected)
            && front_prompt == Some(super::state::PromptKind::Approval)
        {
            if key.kind != KeyEventKind::Press {
                return;
            }
            // The approval panel needs 30 x 19 to contain its body. Keep only
            // the escape hatches that do not decide the pending request.
            if self.too_small || self.view_height < 19 || self.view_width.saturating_add(4) < 30 {
                if key.code == KeyCode::Esc || input::control(key, 'c') {
                    clear_approvals(entry);
                    self.cancel();
                    self.update_approval_guard();
                }
                return;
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
                    scroll_approval(entry, key.code);
                }
                return;
            }

            if input::control(key, 'w') {
                self.request_close();
                return;
            }
            let is_backtab = key.code == KeyCode::BackTab
                || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT));
            if is_backtab {
                self.cycle_permission_mode();
                return;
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
                            req.respond(tars_core::permission::ApprovalDecision::Deny {
                                reason: reason_opt,
                            });
                            entry.approval_scroll = 0;
                        }
                        self.update_approval_guard();
                        return;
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
                return;
            }

            let (is_command, has_command_rules, can_save_workspace_rule) =
                match entry.approval_queue.front().map(|req| &req.subject) {
                    Some(tars_core::permission::ApprovalSubject::Command {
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
                        req.respond(tars_core::permission::ApprovalDecision::Allow);
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return;
                }
                KeyCode::Char('1') if is_command && no_ctrl_alt => {
                    if let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_core::permission::ApprovalDecision::Allow);
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return;
                }
                KeyCode::Char('s' | 'S' | '2') if has_command_rules && no_ctrl_alt => {
                    if let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_core::permission::ApprovalDecision::AllowForSession);
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return;
                }
                KeyCode::Char('w' | 'W' | '3') if can_save_workspace_rule && no_ctrl_alt => {
                    if let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_core::permission::ApprovalDecision::AllowInWorkspace);
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return;
                }
                KeyCode::Char('n') if no_ctrl_alt => {
                    if let Some(req) = entry.approval_queue.pop_front() {
                        req.respond(tars_core::permission::ApprovalDecision::Deny { reason: None });
                        entry.approval_scroll = 0;
                    }
                    self.update_approval_guard();
                    return;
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
                    return;
                }
                code => scroll_approval(entry, code),
            }
            return;
        }
        if input::control(key, 'f') {
            self.open_find(None);
            return;
        }
        if self.find.as_ref().is_some_and(|f| f.editing) {
            let no_ctrl_alt = !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            match key.code {
                KeyCode::Esc if key.kind == KeyEventKind::Press => {
                    self.close_find();
                    return;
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
                    return;
                }
                KeyCode::Backspace => {
                    if let Some(find) = &mut self.find {
                        find.query.pop();
                    }
                    self.recompute_find_matches(true);
                    return;
                }
                KeyCode::Up if key.modifiers.is_empty() => {
                    self.step_find_match(false);
                    return;
                }
                KeyCode::Down if key.modifiers.is_empty() => {
                    self.step_find_match(true);
                    return;
                }
                KeyCode::Tab if key.modifiers.is_empty() => {
                    return;
                }
                KeyCode::Char(c) if no_ctrl_alt && !c.is_control() => {
                    if let Some(find) = &mut self.find {
                        find.query.push(c);
                    }
                    self.recompute_find_matches(true);
                    return;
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
                    return;
                }
                KeyCode::Char('n') if key.kind == KeyEventKind::Press && no_ctrl_alt => {
                    self.step_find_match(true);
                    return;
                }
                KeyCode::Char('N') if key.kind == KeyEventKind::Press && no_ctrl_alt => {
                    self.step_find_match(false);
                    return;
                }
                KeyCode::Enter
                    if key.kind == KeyEventKind::Press
                        && !key.modifiers.intersects(
                            KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL,
                        ) =>
                {
                    self.step_find_match(true);
                    return;
                }
                KeyCode::Down if key.modifiers.is_empty() => {
                    self.step_find_match(true);
                    return;
                }
                KeyCode::Up if key.modifiers.is_empty() => {
                    self.step_find_match(false);
                    return;
                }
                KeyCode::Char('/') if key.kind == KeyEventKind::Press && no_ctrl_alt => {
                    if let Some(find) = &mut self.find {
                        find.editing = true;
                    }
                    return;
                }
                _ => {}
            }
        }
        if self.history_search.is_some() {
            self.history_search_key(key);
            return;
        }
        if key.kind == KeyEventKind::Press
            && key.code == KeyCode::Char('?')
            && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
            && !self.shell_mode
            && self.find.is_none()
            && self.history_search.is_none()
            && !self.has_active_text_draft()
            && self.at_popup.is_none()
        {
            self.show_shortcuts_cheatsheet();
            return;
        }
        if key.kind == KeyEventKind::Press
            && key.code == KeyCode::Char('!')
            && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
            && !self.shell_mode
            && self.find.is_none()
            && self.history_search.is_none()
            && !self.has_active_text_draft()
            && self.at_popup.is_none()
        {
            self.shell_mode = true;
            return;
        }
        if self.shell_mode
            && key.kind == KeyEventKind::Press
            && key.code == KeyCode::Backspace
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            && !self.has_active_text_draft()
        {
            self.shell_mode = false;
            return;
        }
        let is_backtab = key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT));
        if is_backtab {
            self.cycle_permission_mode();
            return;
        }
        if key.kind == KeyEventKind::Press && key.code == KeyCode::Tab && key.modifiers.is_empty() {
            if self.shell_mode {
                return;
            }
            if self
                .at_popup
                .as_ref()
                .is_some_and(|popup| !popup.candidates.is_empty())
            {
                self.accept_at_popup_candidate();
            } else {
                self.complete_input();
            }
            return;
        }
        if key.kind == KeyEventKind::Press
            && (key.code == KeyCode::F(1)
                || input::control(key, 'p')
                || (key.code == KeyCode::Char('/')
                    && key.modifiers.is_empty()
                    && !self.shell_mode
                    && !self.has_active_text_draft()))
        {
            self.show_commands();
            return;
        }
        if key.code == KeyCode::Enter {
            if key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
            {
                self.active_editor_mut().insert_newline();
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    entry.reset_history_cursor();
                }
                self.sync_at_popup();
            } else if key.kind == KeyEventKind::Press {
                if self.shell_mode {
                    self.submit_user_shell();
                } else if self
                    .at_popup
                    .as_ref()
                    .is_some_and(|popup| !popup.candidates.is_empty())
                {
                    self.accept_at_popup_candidate();
                } else {
                    self.submit();
                }
            }
            return;
        }
        if input::control(key, 'j') {
            self.active_editor_mut().insert_newline();
            if let Some(entry) = self.entries.get_mut(self.selected) {
                entry.reset_history_cursor();
            }
            self.sync_at_popup();
            return;
        }
        let is_ctrl_v = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT)
            && matches!(key.code, KeyCode::Char('v' | 'V'));
        let is_alt_v = key.modifiers.contains(KeyModifiers::ALT)
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('v' | 'V'));
        if is_ctrl_v || is_alt_v {
            if key.kind == KeyEventKind::Press {
                self.at_popup = None;
                self.paste_clipboard();
            }
            return;
        }
        if input::control(key, 's') {
            if self.shell_mode {
                self.submit_user_shell();
            } else {
                self.submit();
            }
        } else if input::control(key, 'b') {
            self.background_active_command();
        } else if input::control(key, 'c') {
            self.cancel();
        } else if input::control(key, 'r') {
            let needs_retry = self.entries.get(self.selected).is_some_and(|entry| {
                entry.session.as_ref().is_some_and(|s| {
                    matches!(
                        s.status().save,
                        tars_core::application::SaveStatus::SaveBlocked { .. }
                    )
                }) || (entry.prepared.is_some() && entry.session.is_none())
            });
            if needs_retry {
                self.retry();
            } else {
                self.toggle_history_search();
            }
        } else if input::control(key, 'e') {
            self.export();
        } else if input::control(key, 'g') {
            self.request_external_edit();
        } else if input::control(key, 'o') {
            self.show_tools();
        } else if input::control(key, 'd') {
            self.confirmation = Some(Confirmation::Discard);
        } else if input::control(key, 'w') {
            self.request_close();
        } else if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(
                key.code,
                KeyCode::Char(
                    'q' | 's' | 'b' | 'c' | 'r' | 'e' | 'g' | 'o' | 'd' | 'w' | 'f' | 'p'
                )
            )
        {
            // Repeated command keys never fall through into text editing.
        } else {
            match key.code {
                KeyCode::F(2) if key.kind == KeyEventKind::Press => {
                    self.create_new_session();
                }
                KeyCode::F(3) if key.kind == KeyEventKind::Press => self.open(),
                KeyCode::F(4) if key.kind == KeyEventKind::Press => {
                    if !self.entries.is_empty() {
                        if self.entries.len() > 1 {
                            self.cancel_selected_user_shell();
                        }
                        self.selected = (self.selected + 1) % self.entries.len();
                        self.clear_session_overlays();
                        self.refresh_size_flags();
                        self.refresh_custom_commands();
                        if let Some(ws) = self
                            .entries
                            .get(self.selected)
                            .and_then(|entry| entry.workspace_root.clone())
                        {
                            self.refresh_folder_trust_cache(ws);
                        }
                        self.seed_entry_from_history_cache(self.selected);
                        self.load_prompt_history();
                        self.update_approval_guard();
                        self.update_workspace_trust_guard();
                    }
                }
                KeyCode::F(5) if key.kind == KeyEventKind::Press => self.list(),
                KeyCode::F(6) if key.kind == KeyEventKind::Press => self.show_tools(),
                KeyCode::F(7) if key.kind == KeyEventKind::Press => self.show_repair(),
                KeyCode::Esc if key.kind == KeyEventKind::Press => {
                    if self.shell_mode {
                        if self
                            .entries
                            .get(self.selected)
                            .is_some_and(|e| e.user_shell_cancel.is_some())
                        {
                            self.cancel();
                        } else {
                            self.shell_mode = false;
                        }
                    } else if self.at_popup.take().is_none() {
                        self.text_selection = None;
                        self.cancel();
                    }
                }
                KeyCode::PageUp | KeyCode::PageDown => {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        let page = entry.viewport(self.viewport_height).page;
                        if key.code == KeyCode::PageUp {
                            scroll_up_lines(entry, self.viewport_height, page, false);
                        } else {
                            scroll_down_lines(entry, self.viewport_height, page);
                        }
                    }
                }
                KeyCode::Up
                    if key.modifiers == KeyModifiers::ALT
                        || key.modifiers == KeyModifiers::SHIFT =>
                {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        scroll_up_lines(entry, self.viewport_height, 3, true);
                    }
                }
                KeyCode::Down
                    if key.modifiers == KeyModifiers::ALT
                        || key.modifiers == KeyModifiers::SHIFT =>
                {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        scroll_down_lines(entry, self.viewport_height, 3);
                    }
                }
                KeyCode::Char('u' | 'U')
                    if key.modifiers.contains(KeyModifiers::ALT)
                        && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        let half = (entry.viewport(self.viewport_height).page / 2).max(1);
                        scroll_up_lines(entry, self.viewport_height, half, true);
                    }
                }
                KeyCode::Char('d' | 'D')
                    if key.modifiers.contains(KeyModifiers::ALT)
                        && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        let half = (entry.viewport(self.viewport_height).page / 2).max(1);
                        scroll_down_lines(entry, self.viewport_height, half);
                    }
                }
                KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        scroll_to_top(entry);
                    }
                }
                KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        scroll_to_bottom(entry);
                    }
                }
                KeyCode::Home if key.modifiers.is_empty() => {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        if entry.has_text_draft() {
                            entry.paste_store.edit(&mut entry.editor, key);
                            self.sync_at_popup();
                        } else {
                            scroll_to_top(entry);
                        }
                    } else if self.scratch_has_text_draft() {
                        self.scratch_paste_store.edit(&mut self.scratch_editor, key);
                        self.sync_at_popup();
                    }
                }
                KeyCode::End if key.modifiers.is_empty() => {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        if entry.has_text_draft() {
                            entry.paste_store.edit(&mut entry.editor, key);
                            self.sync_at_popup();
                        } else {
                            scroll_to_bottom(entry);
                        }
                    } else if self.scratch_has_text_draft() {
                        self.scratch_paste_store.edit(&mut self.scratch_editor, key);
                        self.sync_at_popup();
                    }
                }
                KeyCode::Up if key.modifiers.is_empty() => {
                    if let Some(popup) = &mut self.at_popup
                        && !popup.candidates.is_empty()
                    {
                        popup.selected = popup.selected.saturating_sub(1);
                        return;
                    }
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        if !entry.step_history_up() {
                            entry.paste_store.edit(&mut entry.editor, key);
                        }
                    } else {
                        self.scratch_paste_store.edit(&mut self.scratch_editor, key);
                    }
                    self.sync_at_popup();
                }
                KeyCode::Down if key.modifiers.is_empty() => {
                    if let Some(popup) = &mut self.at_popup
                        && !popup.candidates.is_empty()
                    {
                        popup.selected = (popup.selected + 1).min(popup.candidates.len() - 1);
                        return;
                    }
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        if !entry.step_history_down() {
                            entry.paste_store.edit(&mut entry.editor, key);
                        }
                    } else {
                        self.scratch_paste_store.edit(&mut self.scratch_editor, key);
                    }
                    self.sync_at_popup();
                }
                _ => {
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        entry.paste_store.edit(&mut entry.editor, key);
                        if !matches!(
                            key.code,
                            KeyCode::Left
                                | KeyCode::Right
                                | KeyCode::Up
                                | KeyCode::Down
                                | KeyCode::Home
                                | KeyCode::End
                        ) {
                            entry.reset_history_cursor();
                        }
                    } else {
                        self.scratch_paste_store.edit(&mut self.scratch_editor, key);
                    }
                    self.sync_at_popup();
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum TrustPromptKind {
    Rules,
    Agents,
    Mcp,
}

impl App {
    /// Mouse events never touch the prompt editor. The wheel scrolls the
    /// conversation (or one expanded thinking block's bounded body), a left
    /// click on a `◇ Thought` header toggles that block, and left-dragging
    /// inside conversation text highlights and copies the selection on release.
    fn mouse_event(&mut self, mouse: crossterm::event::MouseEvent) {
        if self.startup.is_some()
            || self.quitting
            || self.panel.is_some()
            || self.confirmation.is_some()
            || self.folder_trust.is_some()
        {
            return;
        }
        let hit = self.thinking_hit_at(mouse.column, mouse.row);
        match mouse.kind {
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                self.text_selection = None;
                self.dirty = true;
                if let Some(hit) = hit
                    && hit.header
                {
                    self.toggle_thinking_block(hit.block_id);
                } else if let Some(target_row) =
                    self.sticky_prompt_target_at(mouse.column, mouse.row)
                {
                    if let Some(entry) = self.entries.get_mut(self.selected)
                        && entry.front_prompt_kind().is_none()
                    {
                        let end = entry.viewport(self.viewport_height).end;
                        let clamped = target_row.min(end);
                        entry.scroll = Some(clamped);
                        entry.scroll_anchor = None;
                        if clamped == 0 {
                            entry.request_earlier_history();
                        }
                    }
                } else if let Some(point) = self.selection_point_at(mouse.column, mouse.row, false)
                {
                    self.text_selection = Some(super::state::TextSelection {
                        anchor: point,
                        active: point,
                        dragging: true,
                    });
                }
            }
            crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left) => {
                if let Some(mut sel) = self.text_selection
                    && sel.dragging
                {
                    let rect = self.transcript_hit_rect.get();
                    if rect.width > 0 && rect.height > 0 {
                        if mouse.row < rect.y {
                            if let Some(entry) = self.entries.get_mut(self.selected)
                                && entry.front_prompt_kind().is_none()
                            {
                                scroll_up_lines(entry, self.viewport_height, 1, false);
                                let line = entry.viewport(self.viewport_height).start;
                                sel.active = super::state::TextSelectionPoint { line, col: 0 };
                            }
                        } else if mouse.row >= rect.y.saturating_add(rect.height) {
                            if let Some(entry) = self.entries.get_mut(self.selected)
                                && entry.front_prompt_kind().is_none()
                            {
                                scroll_down_lines(entry, self.viewport_height, 1);
                                let vp = entry.viewport(self.viewport_height);
                                let total = entry.conversation_len();
                                let line = (vp.start + usize::from(rect.height))
                                    .saturating_sub(1)
                                    .min(total.saturating_sub(1));
                                sel.active = super::state::TextSelectionPoint {
                                    line,
                                    col: usize::from(rect.width),
                                };
                            }
                        } else if let Some(point) =
                            self.selection_point_at(mouse.column, mouse.row, true)
                        {
                            sel.active = point;
                        }
                        self.text_selection = Some(sel);
                        self.dirty = true;
                    }
                }
            }
            crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left) => {
                if let Some(mut sel) = self.text_selection.take()
                    && sel.dragging
                {
                    if let Some(point) = self.selection_point_at(mouse.column, mouse.row, true) {
                        sel.active = point;
                    }
                    sel.dragging = false;
                    if !sel.is_empty()
                        && let Some(entry) = self.entries.get(self.selected)
                    {
                        let selected = render::extract_selected_conversation_text(self, entry, sel);
                        if !selected.trim_matches('\n').is_empty() {
                            self.text_selection = Some(sel);
                            let chars = selected.chars().count();
                            match self.write_clipboard(selected.as_bytes()) {
                                Ok(()) => self
                                    .set_copy_notice(format!("Copied {chars} chars to clipboard")),
                                Err(error) => self.set_copy_notice(format!(
                                    "Failed to copy selection: {}",
                                    crate::transcript::display_single_line(&error.to_string())
                                )),
                            }
                        }
                    }
                    self.dirty = true;
                }
            }
            crossterm::event::MouseEventKind::ScrollUp => self.mouse_wheel(hit, -3),
            crossterm::event::MouseEventKind::ScrollDown => self.mouse_wheel(hit, 3),
            _ => {}
        }
    }

    fn selection_point_at(
        &self,
        column: u16,
        row: u16,
        clamp_edges: bool,
    ) -> Option<super::state::TextSelectionPoint> {
        let rect = self.transcript_hit_rect.get();
        let total = self
            .entries
            .get(self.selected)
            .map_or(0, super::state::Entry::conversation_len);
        if rect.width == 0 || rect.height == 0 || total == 0 {
            return None;
        }
        let indices = self.transcript_row_indices.borrow();
        if !clamp_edges {
            if column < rect.x
                || column >= rect.x.saturating_add(rect.width)
                || row < rect.y
                || row >= rect.y.saturating_add(rect.height)
            {
                return None;
            }
            let offset = usize::from(row - rect.y);
            let line = indices.get(offset).copied().flatten()?;
            return Some(super::state::TextSelectionPoint {
                line,
                col: usize::from(column - rect.x),
            });
        }
        let col = if column <= rect.x {
            0
        } else {
            usize::from(column - rect.x).min(usize::from(rect.width))
        };
        if row < rect.y {
            let line = indices
                .iter()
                .flatten()
                .copied()
                .next()
                .unwrap_or(self.transcript_viewport_start.get())
                .min(total - 1);
            return Some(super::state::TextSelectionPoint { line, col: 0 });
        }
        if row >= rect.y.saturating_add(rect.height) {
            let line = indices
                .iter()
                .rev()
                .flatten()
                .copied()
                .next()
                .unwrap_or(total - 1)
                .min(total - 1);
            return Some(super::state::TextSelectionPoint {
                line,
                col: usize::from(rect.width),
            });
        }
        let offset = usize::from(row - rect.y);
        if let Some(Some(line)) = indices.get(offset).copied() {
            return Some(super::state::TextSelectionPoint { line, col });
        }
        let last_rendered = indices
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, idx)| idx.map(|line| (i, line)));
        if let Some((last_offset, last_line)) = last_rendered
            && offset > last_offset
        {
            return Some(super::state::TextSelectionPoint {
                line: last_line,
                col: usize::from(rect.width),
            });
        }
        let first_line = indices
            .iter()
            .flatten()
            .copied()
            .next()
            .unwrap_or(self.transcript_viewport_start.get())
            .min(total - 1);
        Some(super::state::TextSelectionPoint {
            line: first_line,
            col: 0,
        })
    }

    fn sticky_prompt_target_at(&self, column: u16, row: u16) -> Option<usize> {
        let target = self.sticky_prompt_target.get()?;
        let rect = self.transcript_hit_rect.get();
        if rect.width == 0
            || rect.height == 0
            || column < rect.x
            || column >= rect.x.saturating_add(rect.width)
            || row < rect.y
            || row >= rect.y.saturating_add(rect.height)
        {
            return None;
        }
        let offset = usize::from(row - rect.y);
        (target.row_start..target.row_end)
            .contains(&offset)
            .then_some(target.block_start)
    }

    /// Resolve a terminal cell to the thinking row drawn there in the last frame.
    fn thinking_hit_at(&self, column: u16, row: u16) -> Option<crate::transcript::RowHit> {
        let rect = self.transcript_hit_rect.get();
        if rect.width == 0
            || rect.height == 0
            || column < rect.x
            || column >= rect.x.saturating_add(rect.width)
            || row < rect.y
            || row >= rect.y.saturating_add(rect.height)
        {
            return None;
        }
        let index = usize::from(row - rect.y);
        self.transcript_hits.borrow().get(index).copied().flatten()
    }

    fn mouse_wheel(&mut self, hit: Option<crate::transcript::RowHit>, lines: isize) {
        if let Some(hit) = hit {
            let Some(entry) = self.entries.get_mut(self.selected) else {
                return;
            };
            if entry.front_prompt_kind().is_some() {
                return;
            }
            if entry.thinking.is_open(hit.block_id) {
                let total = entry
                    .rows
                    .as_ref()
                    .and_then(|rows| rows.thinking_total(hit.block_id))
                    .or_else(|| {
                        entry
                            .history_rows
                            .as_ref()
                            .and_then(|rows| rows.thinking_total(hit.block_id))
                    })
                    .unwrap_or(0);
                entry.thinking.scroll_by(hit.block_id, lines, total);
                self.rebuild_thinking_rows();
                return;
            }
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.front_prompt_kind().is_some() {
            return;
        }
        if lines < 0 {
            scroll_up_lines(entry, self.viewport_height, 3, true);
        } else {
            scroll_down_lines(entry, self.viewport_height, 3);
        }
        self.dirty = true;
    }

    fn toggle_thinking_block(&mut self, block_id: causa::kernel::BlockId) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.front_prompt_kind().is_some() {
            return;
        }
        entry.thinking.toggle(block_id);
        self.rebuild_thinking_rows();
    }

    /// Rebuild the selected entry's cached rows after a thinking toggle or
    /// internal scroll, keeping the reading position anchored.
    fn rebuild_thinking_rows(&mut self) {
        self.text_selection = None;
        let width = self.view_width;
        if width == 0 {
            return;
        }
        let theme = self.theme();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        entry.capture_scroll_anchor();
        if entry.rows.is_some() && entry.transcript.text.len() <= 64 * 1024 {
            entry.rows = Some(crate::transcript::Rows::wrap_with_thinking(
                entry.transcript.clone(),
                width,
                &theme,
                &entry.thinking,
            ));
        }
        if entry.history_rows.is_some()
            && let Some(history) = entry.history.display()
            && history.text.len() <= 64 * 1024
        {
            entry.history_rows = Some(crate::transcript::Rows::wrap_with_thinking(
                history,
                width,
                &theme,
                &entry.thinking,
            ));
        }
        entry.restore_scroll_anchor();
        self.dirty = true;
    }

    fn history_search_key(&mut self, key: crossterm::event::KeyEvent) {
        if input::control(key, 'f') {
            self.open_find(None);
            return;
        }
        if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc {
            self.close_history_search(true);
            return;
        }
        if input::control(key, 's') {
            let has_ws = self.active_or_cli_workspace().is_some();
            if let Some(search) = &mut self.history_search {
                if has_ws {
                    search.current_workspace_only = !search.current_workspace_only;
                    search.selected = 0;
                } else {
                    search.current_workspace_only = false;
                    self.set_active_notice("No active workspace to filter by");
                }
            }
            return;
        }
        let matches: Vec<String> = match &self.history_search {
            Some(search) => self
                .matching_history_items(search)
                .into_iter()
                .map(|item| item.prompt_text.clone())
                .collect(),
            None => return,
        };
        if key.kind == KeyEventKind::Press
            && key.code == KeyCode::Enter
            && !key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL)
        {
            if let Some(search) = &self.history_search
                && !matches.is_empty()
            {
                let idx = search.selected.min(matches.len() - 1);
                let chosen = matches[idx].clone();
                self.close_history_search(false);
                input::set_editor_text(self.active_editor_mut(), &chosen, false);
                self.clear_active_paste_store();
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    entry.reset_history_cursor();
                }
                self.refresh_viewport_height();
                self.sync_at_popup();
            }
            return;
        }
        if input::control(key, 'r') || (key.code == KeyCode::Down && key.modifiers.is_empty()) {
            if let Some(search) = &mut self.history_search
                && !matches.is_empty()
            {
                let idx = search.selected.min(matches.len() - 1);
                search.selected = (idx + 1) % matches.len();
            }
            return;
        }
        if key.code == KeyCode::Up && key.modifiers.is_empty() {
            if let Some(search) = &mut self.history_search
                && !matches.is_empty()
            {
                let idx = search.selected.min(matches.len() - 1);
                search.selected = idx.checked_sub(1).unwrap_or(matches.len() - 1);
            }
            return;
        }
        if key.code == KeyCode::Backspace && key.modifiers.is_empty() {
            if let Some(search) = &mut self.history_search {
                search.query.pop();
                search.selected = 0;
            }
            return;
        }
        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if let KeyCode::Char(c) = key.code
            && no_ctrl_alt
            && !c.is_control()
            && let Some(search) = &mut self.history_search
        {
            search.query.push(c);
            search.selected = 0;
        }
    }

    fn handle_ctrl_c(&mut self) {
        if self.folder_trust.is_some() {
            self.quitting = true;
            return;
        }
        let now = self.clock.now();
        if let Some(entry) = self.entries.get_mut(self.selected)
            && let Some(front_kind) = entry.front_prompt_kind()
        {
            match front_kind {
                super::state::PromptKind::Approval => {
                    clear_approvals(entry);
                    self.cancel();
                }
                super::state::PromptKind::Clarification => {
                    cancel_front_clarification(entry);
                }
            }
            self.update_approval_guard();
            self.last_ctrl_c_cancel_at = Some(now);
            self.ctrl_c_exit_armed = false;
            return;
        }
        let trust_kind = self.entries.get(self.selected).and_then(|entry| {
            if entry.workspace_rules_trust.is_some() {
                Some(TrustPromptKind::Rules)
            } else if entry.workspace_agents_trust.is_some() {
                Some(TrustPromptKind::Agents)
            } else if entry.workspace_mcp_trust.is_some() {
                Some(TrustPromptKind::Mcp)
            } else {
                None
            }
        });
        if let Some(kind) = trust_kind {
            self.decline_workspace_trust(kind);
            return;
        }
        if self.entry_has_active_work() {
            self.cancel();
            self.last_ctrl_c_cancel_at = Some(now);
            self.ctrl_c_exit_armed = false;
            self.set_active_notice("Cancellation requested; press Ctrl-C again once idle to exit");
            return;
        }
        let in_grace = self.last_ctrl_c_cancel_at.is_some_and(|cancel_at| {
            now.saturating_duration_since(cancel_at) < super::state::CTRL_C_EXIT_GRACE_WINDOW
        });
        if in_grace && !self.ctrl_c_exit_armed {
            self.ctrl_c_exit_armed = true;
            self.set_active_notice("Press Ctrl-C again to exit");
            return;
        }
        if let Some(super::commands::Panel::Provider(wizard)) = self.panel.as_mut() {
            wizard.clear_secret();
        }
        self.panel = None;
        self.at_popup = None;
        self.last_ctrl_c_cancel_at = None;
        self.ctrl_c_exit_armed = false;
        self.request_quit();
    }

    fn folder_trust_key(&mut self, key: crossterm::event::KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if input::control(key, 'c') || input::control(key, 'q') {
            self.quitting = true;
            return;
        }
        if self.too_small {
            return;
        }
        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !no_ctrl_alt {
            return;
        }
        let is_guarded = self.is_folder_trust_guarded();
        match key.code {
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Char('j' | 'k') => {
                if let Some(wizard) = self.folder_trust.as_mut() {
                    wizard.toggle();
                }
            }
            KeyCode::Esc | KeyCode::Char('2' | 'n' | 'N') => {
                self.quitting = true;
            }
            KeyCode::Enter => {
                let selected = self.folder_trust.as_ref().map(|wizard| wizard.selected);
                match selected {
                    Some(1) => self.quitting = true,
                    Some(0) if !is_guarded => self.confirm_folder_trust(),
                    _ => {}
                }
            }
            KeyCode::Char('1' | 'y' | 'Y') if !is_guarded => {
                self.confirm_folder_trust();
            }
            _ => {}
        }
    }

    fn workspace_trust_key(
        &mut self,
        key: crossterm::event::KeyEvent,
        kind: TrustPromptKind,
        is_guarded: bool,
    ) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if self.too_small || self.view_height < 19 || self.view_width.saturating_add(4) < 30 {
            if key.code == KeyCode::Esc {
                self.decline_workspace_trust(kind);
            }
            return;
        }
        if is_guarded {
            if let Some(entry) = self.entries.get_mut(self.selected) {
                scroll_workspace_trust(entry, kind, key.code);
            }
            return;
        }
        if input::control(key, 'w') {
            self.request_close();
            return;
        }
        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Enter | KeyCode::Char('y' | 'Y') if no_ctrl_alt => match kind {
                TrustPromptKind::Rules => self.trust_workspace_rules(),
                TrustPromptKind::Agents => self.trust_workspace_agents(),
                TrustPromptKind::Mcp => self.trust_workspace_mcp(),
            },
            KeyCode::Char('n' | 'N') if no_ctrl_alt => self.decline_workspace_trust(kind),
            KeyCode::Esc => self.decline_workspace_trust(kind),
            code => {
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    scroll_workspace_trust(entry, kind, code);
                }
            }
        }
    }

    fn decline_workspace_trust(&mut self, kind: TrustPromptKind) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            match kind {
                TrustPromptKind::Rules => {
                    entry.workspace_rules_trust = None;
                    entry.notice =
                        "Declined workspace allow rules; only deny/ask and user rules are active"
                            .into();
                }
                TrustPromptKind::Agents => {
                    entry.workspace_agents_trust = None;
                    entry.notice =
                        "Declined workspace agent presets; only built-in/user/configured agents are active"
                            .into();
                }
                TrustPromptKind::Mcp => {
                    entry.workspace_mcp_trust = None;
                    entry.notice =
                        "Declined workspace .tars/mcp.json; workspace MCP servers were not started"
                            .into();
                }
            }
        }
        self.update_workspace_trust_guard();
    }

    fn clarification_key(&mut self, key: crossterm::event::KeyEvent, is_guarded: bool) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        let too_small =
            self.too_small || self.view_height < 19 || self.view_width.saturating_add(4) < 30;
        if too_small {
            if key.code == KeyCode::Esc {
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    cancel_front_clarification(entry);
                }
                self.update_approval_guard();
            }
            return;
        }
        if is_guarded {
            if key.code == KeyCode::Esc {
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    cancel_front_clarification(entry);
                }
                self.update_approval_guard();
            } else if let Some(entry) = self.entries.get_mut(self.selected)
                && let Some(clar) = entry.clarification_queue.front_mut()
            {
                match key.code {
                    KeyCode::PageUp => {
                        clar.follow_cursor = false;
                        clar.scroll = clar.scroll.saturating_sub(3);
                    }
                    KeyCode::PageDown => {
                        clar.follow_cursor = false;
                        clar.scroll = clar.scroll.saturating_add(3);
                    }
                    _ => {}
                }
            }
            return;
        }
        if input::control(key, 'w') {
            self.request_close();
            return;
        }

        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        let Some(clar) = entry.clarification_queue.front_mut() else {
            return;
        };
        let q_idx = clar.current_question;
        let Some(question) = clar.questions.get(q_idx) else {
            cancel_front_clarification(entry);
            self.update_approval_guard();
            return;
        };
        let options_len = question.options.len();
        let multi_select = question.multi_select;
        let allow_custom = question.allow_custom;
        let total_rows = options_len + usize::from(allow_custom);

        if clar.custom_editing {
            let no_ctrl_alt = !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            match key.code {
                KeyCode::Esc => {
                    clar.custom_editing = false;
                    clar.custom_draft = clar.custom_texts[q_idx].clone().unwrap_or_default();
                }
                KeyCode::Backspace => {
                    clar.custom_draft.pop();
                }
                KeyCode::Enter if no_ctrl_alt => {
                    let trimmed = clar.custom_draft.trim().to_owned();
                    if trimmed.is_empty() {
                        entry.notice = "Enter a non-empty response or press Esc to go back".into();
                    } else {
                        clar.custom_texts[q_idx] = Some(trimmed);
                        if !multi_select {
                            clar.single_selections[q_idx] = None;
                        }
                        clar.custom_editing = false;
                        advance_or_submit_clarification(entry);
                        self.update_approval_guard();
                    }
                }
                KeyCode::Char(c)
                    if no_ctrl_alt
                        && !c.is_control()
                        && clar.custom_draft.chars().count()
                            < super::state::MAX_CLARIFICATION_CUSTOM_CHARS =>
                {
                    clar.custom_draft.push(c);
                }
                _ => {}
            }
            return;
        }

        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let is_backtab = key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT));
        if is_backtab || (key.code == KeyCode::Left && no_ctrl_alt) {
            if clar.current_question > 0 {
                clar.step_to(clar.current_question - 1);
            }
            return;
        }

        match key.code {
            KeyCode::Esc => {
                cancel_front_clarification(entry);
                self.update_approval_guard();
            }
            KeyCode::PageUp => {
                clar.follow_cursor = false;
                clar.scroll = clar.scroll.saturating_sub(3);
            }
            KeyCode::PageDown => {
                clar.follow_cursor = false;
                clar.scroll = clar.scroll.saturating_add(3);
            }
            KeyCode::Up | KeyCode::Char('k') if no_ctrl_alt => {
                clar.cursor = clar.cursor.saturating_sub(1);
                clar.follow_cursor = true;
            }
            KeyCode::Down | KeyCode::Char('j') if no_ctrl_alt => {
                if total_rows > 0 {
                    clar.cursor = (clar.cursor + 1).min(total_rows - 1);
                }
                clar.follow_cursor = true;
            }
            KeyCode::Char(c @ '1'..='6') if no_ctrl_alt => {
                let idx = (c as u8 - b'1') as usize;
                if idx < options_len {
                    clar.cursor = idx;
                    clar.follow_cursor = true;
                    if multi_select {
                        clar.multi_selections[q_idx][idx] = !clar.multi_selections[q_idx][idx];
                    } else {
                        clar.single_selections[q_idx] = Some(idx);
                        clar.custom_texts[q_idx] = None;
                        advance_or_submit_clarification(entry);
                        self.update_approval_guard();
                    }
                }
            }
            KeyCode::Char(' ') if no_ctrl_alt && multi_select => {
                if clar.cursor < options_len {
                    clar.multi_selections[q_idx][clar.cursor] =
                        !clar.multi_selections[q_idx][clar.cursor];
                    clar.follow_cursor = true;
                } else if allow_custom && clar.cursor == options_len {
                    clar.custom_editing = true;
                    clar.custom_draft = clar.custom_texts[q_idx].clone().unwrap_or_default();
                    clar.follow_cursor = true;
                }
            }
            KeyCode::Enter if no_ctrl_alt => {
                if allow_custom && clar.cursor == options_len {
                    clar.custom_editing = true;
                    clar.custom_draft = clar.custom_texts[q_idx].clone().unwrap_or_default();
                    clar.follow_cursor = true;
                } else if multi_select {
                    let has_selection = clar.multi_selections[q_idx].iter().any(|&v| v)
                        || clar.custom_texts[q_idx]
                            .as_ref()
                            .is_some_and(|s| !s.trim().is_empty());
                    if has_selection {
                        advance_or_submit_clarification(entry);
                        self.update_approval_guard();
                    } else {
                        entry.notice = "Select at least one option or enter custom input".into();
                    }
                } else if clar.cursor < options_len {
                    clar.single_selections[q_idx] = Some(clar.cursor);
                    clar.custom_texts[q_idx] = None;
                    advance_or_submit_clarification(entry);
                    self.update_approval_guard();
                }
            }
            _ => {}
        }
    }
}

fn advance_or_submit_clarification(entry: &mut super::Entry) {
    let Some(clar) = entry.clarification_queue.front_mut() else {
        return;
    };
    let next_q = clar.current_question + 1;
    if next_q < clar.questions.len() {
        clar.step_to(next_q);
        return;
    }
    if let Some(clar) = entry.clarification_queue.pop_front() {
        let answers = clar.build_answers();
        clar.respond(tars_core::permission::ClarificationDecision::Answered { answers });
        entry.notice.clear();
    }
}

fn cancel_front_clarification(entry: &mut super::Entry) {
    if let Some(clar) = entry.clarification_queue.pop_front() {
        clar.respond(tars_core::permission::ClarificationDecision::Cancelled {
            reason: Some("cancelled by user".into()),
        });
        entry.notice = "Clarification cancelled".into();
    }
}

fn scroll_workspace_trust(entry: &mut super::Entry, kind: TrustPromptKind, code: KeyCode) {
    let (len, scroll) = match kind {
        TrustPromptKind::Rules => {
            let Some(prompt) = entry.workspace_rules_trust.as_mut() else {
                return;
            };
            (prompt.body_lines.len(), &mut prompt.scroll)
        }
        TrustPromptKind::Agents => {
            let Some(prompt) = entry.workspace_agents_trust.as_mut() else {
                return;
            };
            (prompt.body_lines.len(), &mut prompt.scroll)
        }
        TrustPromptKind::Mcp => {
            let Some(prompt) = entry.workspace_mcp_trust.as_mut() else {
                return;
            };
            (prompt.body_lines.len(), &mut prompt.scroll)
        }
    };
    let max = len.saturating_sub(1);
    *scroll = match code {
        KeyCode::Up => scroll.saturating_sub(1),
        KeyCode::Down => scroll.saturating_add(1).min(max),
        KeyCode::PageUp => scroll.saturating_sub(5),
        KeyCode::PageDown => scroll.saturating_add(5).min(max),
        _ => return,
    };
}

fn clear_approvals(entry: &mut super::Entry) {
    entry.approval_queue.clear();
    entry.approval_reason = None;
    entry.approval_scroll = 0;
}

fn scroll_approval(entry: &mut super::Entry, code: KeyCode) {
    let max = approval_max_scroll(entry);
    entry.approval_scroll = match code {
        KeyCode::Up => entry.approval_scroll.saturating_sub(1),
        KeyCode::Down => entry.approval_scroll.saturating_add(1).min(max),
        KeyCode::PageUp => entry.approval_scroll.saturating_sub(5),
        KeyCode::PageDown => entry.approval_scroll.saturating_add(5).min(max),
        _ => return,
    };
}

impl App {
    pub(super) fn paste_into_composer(&mut self, text: &str) {
        let shell_mode = self.shell_mode;
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if !shell_mode
            && entry.viewed_agent_id.is_none()
            && let Some(tokens) = crate::input::image::parse_pasted_path_tokens(text)
        {
            let workspace_root = entry.session.as_ref().and_then(|session| {
                session
                    .effective_definition()
                    .unwrap_or_else(|| session.definition())
                    .workspace_root
            });
            let mut prepared = Vec::with_capacity(tokens.len());
            let mut all_images = true;
            for token in &tokens {
                let Some(resolved) =
                    crate::input::image::resolve_local_path(token, workspace_root.as_deref())
                else {
                    all_images = false;
                    break;
                };
                match tars_core::media::prepare_image_from_path(&resolved) {
                    Ok(image) => prepared.push(image),
                    Err(_) => {
                        all_images = false;
                        break;
                    }
                }
            }
            if all_images && !prepared.is_empty() {
                if entry.busy.is_some() {
                    entry.notice =
                        "Wait for the current session operation before attaching images".into();
                    return;
                }
                let max = tars_core::media::MAX_IMAGES_PER_MESSAGE;
                if entry.pending_images.len() + prepared.len() > max {
                    entry.notice = format!(
                        "Cannot attach {} image(s): exceeds max {max} per message ({} pending)",
                        prepared.len(),
                        entry.pending_images.len()
                    );
                    return;
                }
                let added = prepared.len();
                let summary = if added == 1 {
                    let img = &prepared[0];
                    let name = img.name.as_deref().unwrap_or("image");
                    let escaped_name = tars_core::permission::escape_untrusted_text(name);
                    let size = crate::input::image::format_human_size(img.size_bytes);
                    format!("{escaped_name} ({}, {size})", img.media_type)
                } else {
                    format!("{added} images")
                };
                entry.pending_images.extend(prepared);
                entry.notice = format!(
                    "Attached {summary} — {} pending",
                    entry.pending_images.len()
                );
                self.refresh_viewport_height();
                return;
            }
        }
        entry.paste_store.paste(&mut entry.editor, text, true);
        entry.reset_history_cursor();
    }
}

fn scroll_up_lines(
    entry: &mut super::Entry,
    viewport_height: usize,
    lines: usize,
    load_on_hit_top: bool,
) {
    let viewport = entry.viewport(viewport_height);
    let at_top = viewport.start == 0;
    let next = viewport.start.saturating_sub(lines);
    entry.scroll = Some(next);
    entry.scroll_anchor = None;
    if if load_on_hit_top { next == 0 } else { at_top } {
        entry.request_earlier_history();
    }
}

fn scroll_down_lines(entry: &mut super::Entry, viewport_height: usize, lines: usize) {
    let viewport = entry.viewport(viewport_height);
    let next = (viewport.start + lines).min(viewport.end);
    entry.scroll = (next < viewport.end).then_some(next);
    if entry.scroll.is_none() {
        entry.has_unread_output = false;
    }
    entry.scroll_anchor = None;
}

fn scroll_to_top(entry: &mut super::Entry) {
    entry.scroll = Some(0);
    entry.scroll_anchor = None;
    entry.request_earlier_history();
}

fn scroll_to_bottom(entry: &mut super::Entry) {
    entry.scroll = None;
    entry.scroll_anchor = None;
    entry.has_unread_output = false;
}

fn approval_max_scroll(entry: &super::Entry) -> usize {
    let Some(request) = entry.approval_queue.front() else {
        return 0;
    };
    let lines = match &request.subject {
        tars_core::permission::ApprovalSubject::FileWrite { diff, .. } => {
            tars_core::permission::escape_untrusted_text(diff)
                .lines()
                .count()
        }
        tars_core::permission::ApprovalSubject::Command { .. } => {
            tars_core::permission::command_body(&request.subject).map_or(0, |lines| lines.len())
        }
        tars_core::permission::ApprovalSubject::McpCall { arguments, .. } => {
            tars_core::permission::escape_untrusted_text(arguments)
                .lines()
                .count()
        }
    };
    lines.saturating_sub(1)
}
