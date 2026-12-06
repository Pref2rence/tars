use super::layout::{conversation_height, transcript_width};
use super::state::{App, Confirmation};
use crate::input;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use tars_app::application::ClosePolicy;

impl App {
    pub(crate) fn event(&mut self, event: Event) {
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
            self.view_width = transcript_width(width);
            self.view_height = height;
            self.refresh_size_flags();
            self.viewport_height = conversation_height(height, width, self);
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
        if self.handle_approval_key(key, front_prompt, is_guarded) {
            return;
        }
        if self.handle_find_key(key) {
            return;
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
                        tars_app::application::SaveStatus::SaveBlocked { .. }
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

mod mouse;
mod overlays;
mod prompts;

use mouse::TrustPromptKind;
use prompts::{scroll_down_lines, scroll_to_bottom, scroll_to_top, scroll_up_lines};
