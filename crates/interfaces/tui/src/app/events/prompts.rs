use super::super::state::{App, Entry};
use super::mouse::TrustPromptKind;
use crate::input;
use crate::text::CTRL_C_EXIT_GRACE_WINDOW;
use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};

impl App {
    pub(super) fn history_search_key(&mut self, key: crossterm::event::KeyEvent) {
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

    pub(super) fn handle_ctrl_c(&mut self) {
        if self.folder_trust.is_some() {
            self.quitting = true;
            return;
        }
        let now = self.clock.now();
        if let Some(entry) = self.entries.get_mut(self.selected)
            && let Some(front_kind) = entry.front_prompt_kind()
        {
            match front_kind {
                super::super::state::PromptKind::Approval => {
                    clear_approvals(entry);
                    self.cancel();
                }
                super::super::state::PromptKind::Clarification => {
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
            } else if entry.workspace_config_trust.is_some() {
                Some(TrustPromptKind::Config)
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
            now.saturating_duration_since(cancel_at) < CTRL_C_EXIT_GRACE_WINDOW
        });
        if in_grace && !self.ctrl_c_exit_armed {
            self.ctrl_c_exit_armed = true;
            self.set_active_notice("Press Ctrl-C again to exit");
            return;
        }
        if let Some(super::super::commands::Panel::Provider(wizard)) = self.panel.as_mut() {
            wizard.clear_secret();
        }
        if let Some(super::super::commands::Panel::WebSearch(ws)) = self.panel.as_mut() {
            ws.clear_secret();
        }
        self.panel = None;
        self.at_popup = None;
        self.last_ctrl_c_cancel_at = None;
        self.ctrl_c_exit_armed = false;
        self.request_quit();
    }

    pub(super) fn folder_trust_key(&mut self, key: crossterm::event::KeyEvent) {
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

    pub(super) fn workspace_trust_key(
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
                TrustPromptKind::Config => self.trust_workspace_config(),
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
                TrustPromptKind::Config => {
                    entry.workspace_config_trust = None;
                    entry.notice =
                        "Declined workspace .tars/workspace.toml; workspace selector defaults remain inactive"
                            .into();
                }
            }
        }
        self.update_workspace_trust_guard();
    }

    pub(super) fn clarification_key(&mut self, key: crossterm::event::KeyEvent, is_guarded: bool) {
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
                            < super::super::state::MAX_CLARIFICATION_CUSTOM_CHARS =>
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

fn advance_or_submit_clarification(entry: &mut Entry) {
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
        clar.respond(tars_governance::ClarificationDecision::Answered { answers });
        entry.notice.clear();
    }
}

fn cancel_front_clarification(entry: &mut Entry) {
    if let Some(clar) = entry.clarification_queue.pop_front() {
        clar.respond(tars_governance::ClarificationDecision::Cancelled {
            reason: Some("cancelled by user".into()),
        });
        entry.notice = "Clarification cancelled".into();
    }
}

fn scroll_workspace_trust(entry: &mut Entry, kind: TrustPromptKind, code: KeyCode) {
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
        TrustPromptKind::Config => {
            let Some(prompt) = entry.workspace_config_trust.as_mut() else {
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

pub(super) fn clear_approvals(entry: &mut Entry) {
    entry.approval_queue.clear();
    entry.approval_reason = None;
    entry.approval_scroll = 0;
}

pub(super) fn scroll_approval(entry: &mut Entry, code: KeyCode) {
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
    pub(in super::super) fn paste_into_composer(&mut self, text: &str) {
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
                match tars_context::media::prepare_image_from_path(&resolved) {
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
                let max = tars_context::media::MAX_IMAGES_PER_MESSAGE;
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
                    let escaped_name = tars_governance::escape_untrusted_text(name);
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

pub(super) fn scroll_up_lines(
    entry: &mut Entry,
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

pub(super) fn scroll_down_lines(entry: &mut Entry, viewport_height: usize, lines: usize) {
    let viewport = entry.viewport(viewport_height);
    let next = (viewport.start + lines).min(viewport.end);
    entry.scroll = (next < viewport.end).then_some(next);
    if entry.scroll.is_none() {
        entry.has_unread_output = false;
    }
    entry.scroll_anchor = None;
}

pub(super) fn scroll_to_top(entry: &mut Entry) {
    entry.scroll = Some(0);
    entry.scroll_anchor = None;
    entry.request_earlier_history();
}

pub(super) fn scroll_to_bottom(entry: &mut Entry) {
    entry.scroll = None;
    entry.scroll_anchor = None;
    entry.has_unread_output = false;
}

fn approval_max_scroll(entry: &Entry) -> usize {
    let Some(request) = entry.approval_queue.front() else {
        return 0;
    };
    let lines = match &request.subject {
        tars_governance::ApprovalSubject::FileWrite { diff, .. } => {
            tars_governance::escape_untrusted_text(diff).lines().count()
        }
        tars_governance::ApprovalSubject::Command { .. } => {
            tars_governance::command_body(&request.subject).map_or(0, |lines| lines.len())
        }
        tars_governance::ApprovalSubject::McpCall { arguments, .. } => {
            tars_governance::escape_untrusted_text(arguments)
                .lines()
                .count()
        }
    };
    lines.saturating_sub(1)
}
