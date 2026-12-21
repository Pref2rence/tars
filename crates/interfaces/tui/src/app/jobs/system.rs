use super::super::state::{App, Entry};
use super::{
    ClipboardPayload, ClipboardReadError, FolderTrustCheck, Message, close_label,
    format_pending_shell_context,
};
use crate::transcript::Transcript;
use std::sync::Arc;
use tars_app::application::ManagedSession;

impl App {
    pub(super) fn complete_system(&mut self, message: super::Message) {
        match message {
            Message::DoctorLoaded(lines) => {
                if let Some(super::super::commands::Panel::Info {
                    title,
                    lines: panel_lines,
                    scroll,
                    ..
                }) = &mut self.panel
                    && title == super::super::commands::DOCTOR_PANEL_TITLE
                {
                    *panel_lines = lines;
                    *scroll = 0;
                }
            }
            Message::FolderTrustChecked(workspace, check) => {
                if self.quitting
                    || self.confirmation.is_some()
                    || self.panel.is_some()
                    || self.folder_trust.is_some()
                {
                    return;
                }
                match check {
                    FolderTrustCheck::Trusted(canonical) => {
                        self.trusted_workspace = Some(canonical);
                        self.trusted_workspace_raw = Some(workspace);
                        self.refresh_custom_commands();
                        self.finish_startup_after_trust(None);
                    }
                    FolderTrustCheck::Untrusted(read_error) => {
                        let mut wizard =
                            crate::input::FolderTrustWizard::new(workspace, self.clock.now());
                        if let Some(err) = read_error {
                            wizard.error = tars_governance::escape_untrusted_text(&err);
                        }
                        self.folder_trust = Some(wizard);
                        self.refresh_size_flags();
                        self.update_approval_guard();
                        self.update_workspace_trust_guard();
                    }
                    FolderTrustCheck::InvalidWorkspace(reason) => {
                        self.finish_startup_after_trust(Some(reason));
                    }
                }
            }
            Message::FolderTrustCheckedSilent(workspace, Some(canon)) => {
                let relevant = self.active_or_cli_workspace().is_some_and(|active| {
                    super::super::actions::workspaces_match(&active, &canon) || active == workspace
                });
                if relevant || self.trusted_workspace.is_none() {
                    self.trusted_workspace = Some(canon);
                    self.trusted_workspace_raw = Some(workspace);
                    self.refresh_custom_commands();
                }
            }
            Message::FolderTrustSaved(workspace, result) => match result {
                Ok(canonical) => {
                    self.folder_trust = None;
                    self.trusted_workspace = Some(canonical);
                    self.trusted_workspace_raw = Some(workspace);
                    self.refresh_custom_commands();
                    self.refresh_size_flags();
                    self.update_approval_guard();
                    self.update_workspace_trust_guard();
                    if !self.quitting && self.confirmation.is_none() && self.panel.is_none() {
                        self.finish_startup_after_trust(None);
                    }
                }
                Err(error) => {
                    if let Some(wizard) = self.folder_trust.as_mut() {
                        wizard.saving = false;
                        wizard.error = tars_governance::escape_untrusted_text(&error);
                    } else {
                        self.notice = format!(
                            "Failed to trust workspace folder: {}",
                            tars_governance::escape_untrusted_text(&error)
                        );
                    }
                }
            },
            Message::TrustStatusLoaded(lines) => {
                if let Some(super::super::commands::Panel::Info {
                    title,
                    lines: panel_lines,
                    scroll,
                    ..
                }) = &mut self.panel
                    && title == super::super::commands::TRUST_PANEL_TITLE
                {
                    *panel_lines = lines;
                    *scroll = 0;
                }
            }
            Message::CredentialNamesLoaded(cache) => {
                self.credential_store_cache = cache;
            }
            Message::ProviderModelsFetched { generation, result } => {
                self.provider_models_fetched(generation, result);
            }
            Message::ProviderSaved(result) => {
                self.provider_saved(result);
            }
            Message::WebSearchSaved(result) => {
                self.web_search_saved(result);
            }
            Message::PromptHistoryLoaded {
                seq,
                workspace_root,
                result,
            } => {
                self.on_prompt_history_loaded(seq, workspace_root, result);
            }
            Message::PromptHistoryRecorded | Message::ModelPreferenceRecorded => {}
            Message::UserShellFinished(key, cmd, silent, result) => {
                let view_width = self.view_width;
                let theme = self.theme();
                let mut touched = false;
                if let Some(entry) = self.entry_mut(&key) {
                    touched = true;
                    let is_backgrounded_res = matches!(
                        &result,
                        Ok(res) if res.background_command_id.is_some()
                    );
                    if !is_backgrounded_res
                        || entry
                            .user_shell_running
                            .as_ref()
                            .is_some_and(|(running_cmd, _, _)| running_cmd == &cmd)
                    {
                        entry.user_shell_running = None;
                        entry.user_shell_cancel = None;
                    }
                    entry.active_bg_count = entry
                        .session
                        .as_ref()
                        .map_or(0, ManagedSession::active_background_tasks);
                    if entry.scroll.is_some() {
                        entry.has_unread_output = true;
                    }
                    match result {
                        Ok(shell_res) => {
                            let card = super::super::state::UserShellCard::from_result(
                                &shell_res, silent, view_width, &theme,
                            );
                            entry.push_user_shell_card(card, view_width, &theme);
                            if let Some(bg_id) = &shell_res.background_command_id {
                                entry.notice = format!("Moved {bg_id} to background");
                            } else {
                                if !silent {
                                    if entry.pending_shell_context.len() >= 8 {
                                        let drop_count = entry.pending_shell_context.len() + 1 - 8;
                                        entry.pending_shell_context.drain(..drop_count);
                                    }
                                    entry
                                        .pending_shell_context
                                        .push(format_pending_shell_context(&shell_res));
                                }
                                entry.notice = if shell_res.cancelled {
                                    "User shell command cancelled".into()
                                } else if shell_res.timed_out {
                                    "User shell command timed out".into()
                                } else if let Some(sig) = shell_res.signal {
                                    format!("Shell command terminated by signal {sig}")
                                } else if let Some(code) = shell_res.exit_code {
                                    if code == 0 {
                                        if silent {
                                            "Shell command exited 0 · output kept local".into()
                                        } else {
                                            "Shell command exited 0 · output included in next message"
                                                .into()
                                        }
                                    } else {
                                        format!("Shell command exited {code}")
                                    }
                                } else {
                                    "User shell command finished".into()
                                };
                            }
                        }
                        Err(err) => {
                            let raw_err = err.to_string();
                            let escaped = crate::transcript::display_single_line(&raw_err);
                            let card = super::super::state::UserShellCard::from_error(
                                cmd, silent, raw_err, view_width, &theme,
                            );
                            entry.push_user_shell_card(card, view_width, &theme);
                            entry.notice = format!("User shell failed: {escaped}");
                        }
                    }
                }
                if touched {
                    self.refresh_viewport_height();
                }
            }
            Message::ClipboardReady {
                key,
                target,
                result,
            } => {
                self.update_approval_guard();
                let is_guarded = self.is_approval_guarded();
                let current_target = self.active_clipboard_paste_target(is_guarded);
                let session_scoped = matches!(
                    target,
                    super::ClipboardPasteTarget::Composer
                        | super::ClipboardPasteTarget::ApprovalReason
                        | super::ClipboardPasteTarget::ClarificationCustom
                );
                let active_key = self.entries.get(self.selected).map(|e| &e.key);
                let target_still_active = current_target == Some(target)
                    && (!session_scoped || key.as_ref() == active_key);

                if target != super::ClipboardPasteTarget::Composer {
                    if !target_still_active {
                        return;
                    }
                    match result {
                        Ok(ClipboardPayload::Text(secret)) => {
                            self.paste_text_into_target(target, &secret.0);
                        }
                        Ok(ClipboardPayload::Image(_)) => {
                            self.set_clipboard_target_error(
                                target,
                                "Clipboard does not contain text.".into(),
                            );
                        }
                        Err(err) => {
                            let detail = match err {
                                ClipboardReadError::Text(d) | ClipboardReadError::Image(d) => d,
                            };
                            let sanitized = crate::transcript::display_single_line(&detail);
                            self.set_clipboard_target_error(
                                target,
                                format!("Clipboard text failed: {sanitized}"),
                            );
                        }
                    }
                    return;
                }

                let mut attached = false;
                match result {
                    Ok(ClipboardPayload::Text(secret)) => {
                        if target_still_active {
                            self.paste_text_into_target(
                                super::ClipboardPasteTarget::Composer,
                                &secret.0,
                            );
                        }
                    }
                    Ok(ClipboardPayload::Image(maybe_bytes)) => {
                        if !target_still_active {
                            return;
                        }
                        let Some(key) = key else {
                            self.notice = match maybe_bytes {
                                Some(_) => "Open a session first to attach clipboard images".into(),
                                None => "Clipboard does not contain text or an image.".into(),
                            };
                            return;
                        };
                        if let Some(entry) = self.entry_mut(&key) {
                            match maybe_bytes {
                                None => {
                                    entry.notice =
                                        "Clipboard does not contain text or an image.".into();
                                }
                                Some(bytes) => {
                                    if entry.session.is_none() {
                                        entry.notice =
                                            "Open a session first to attach clipboard images"
                                                .into();
                                        return;
                                    }
                                    if entry.viewed_agent_id.is_some() {
                                        entry.notice =
                                            "Viewing child agent (read-only); run /agents main to attach images"
                                                .into();
                                        return;
                                    }
                                    if entry.busy.is_some() {
                                        entry.notice =
                                            "Wait for the current session operation before attaching images"
                                                .into();
                                        return;
                                    }
                                    let max = tars_context::media::MAX_IMAGES_PER_MESSAGE;
                                    if entry.pending_images.len() >= max {
                                        entry.notice = format!(
                                            "Cannot attach image: max {max} images per message ({} pending)",
                                            entry.pending_images.len()
                                        );
                                        return;
                                    }
                                    let seq = entry.next_clipboard_image_seq;
                                    let name = format!("clipboard-{seq}.png");
                                    match tars_context::media::prepare_image_from_bytes(
                                        bytes,
                                        Some(&name),
                                    ) {
                                        Ok(prepared) => {
                                            entry.next_clipboard_image_seq = seq.saturating_add(1);
                                            let size = crate::input::image::format_human_size(
                                                prepared.size_bytes,
                                            );
                                            let media_type = prepared.media_type;
                                            entry.pending_images.push(prepared);
                                            entry.notice = format!(
                                                "Attached {name} ({media_type}, {size}) — {} pending",
                                                entry.pending_images.len()
                                            );
                                            attached = true;
                                        }
                                        Err(err) => {
                                            let sanitized = crate::transcript::display_single_line(
                                                &err.to_string(),
                                            );
                                            entry.notice =
                                                format!("Clipboard image rejected: {sanitized}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(err) => {
                        let msg = match err {
                            ClipboardReadError::Text(detail) => {
                                let sanitized = crate::transcript::display_single_line(&detail);
                                format!("Clipboard text failed: {sanitized}")
                            }
                            ClipboardReadError::Image(detail) => {
                                let sanitized = crate::transcript::display_single_line(&detail);
                                format!("Clipboard image failed: {sanitized}")
                            }
                        };
                        if let Some(key) = key
                            && let Some(entry) = self.entry_mut(&key)
                        {
                            entry.notice = msg;
                        } else {
                            self.notice = msg;
                        }
                    }
                }
                if attached {
                    self.refresh_viewport_height();
                }
            }
            Message::AgentOperationCancelled(key, agent_name, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    let escaped = tars_governance::escape_untrusted_text(&agent_name);
                    entry.notice = match result {
                        Ok(true) => format!("Cancelled running operation for agent {escaped}"),
                        Ok(false) => format!("Agent {escaped} has no running operation"),
                        Err(error) => format!("Failed to cancel agent {escaped}: {error}"),
                    };
                }
            }
            Message::Renamed(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    match result {
                        Ok(updated) => {
                            entry.title = updated.clone();
                            if let Some(session) = &entry.session {
                                entry.updated_at_ms = session.updated_at_ms();
                            }
                            entry.notice = match updated {
                                Some(title) => format!(
                                    "Renamed session to \"{}\"",
                                    tars_governance::escape_untrusted_text(&title)
                                ),
                                None => "Cleared session title".into(),
                            };
                        }
                        Err(error) => {
                            entry.notice = format!("Rename failed: {error}");
                        }
                    }
                }
            }
            Message::Forked(key, result, listing) => {
                let fallback = self.entry_mut(&key).map(|entry| {
                    if entry.busy == Some("forking") {
                        entry.clear_busy();
                    }
                    (
                        entry.model.clone(),
                        entry.profile.clone(),
                        entry.prompt_cache,
                        entry.code_execution,
                        entry.workspace_root.clone(),
                    )
                });
                match result {
                    Ok(new_id) => {
                        let new_id_str = new_id.as_str().to_owned();
                        let short = new_id_str.get(..8).unwrap_or(&new_id_str).to_owned();
                        if self.entries.iter().all(|e| e.id() != new_id_str) {
                            let (
                                model,
                                profile,
                                title,
                                updated_at_ms,
                                prompt_cache,
                                code_execution,
                                workspace_root,
                            ) = match listing.and_then(|item| item.record.ok()) {
                                Some(summary) => {
                                    let eff = summary.effective_definition();
                                    (
                                        eff.model,
                                        summary
                                            .model_override
                                            .as_ref()
                                            .and_then(|o| o.profile.clone()),
                                        summary.title,
                                        summary.updated_at_ms,
                                        eff.prompt_cache,
                                        eff.code_execution,
                                        eff.workspace_root,
                                    )
                                }
                                None => {
                                    let (m, p, pc, ce, ws) = fallback.unwrap_or_else(|| {
                                        ("unknown".into(), None, true, None, None)
                                    });
                                    (m, p, None, 0, pc, ce, ws)
                                }
                            };
                            let mut entry = Entry::new(new_id_str.clone(), model);
                            entry.profile = profile;
                            entry.title = title;
                            if updated_at_ms > 0 {
                                entry.updated_at_ms = updated_at_ms;
                            }
                            entry.prompt_cache = prompt_cache;
                            entry.code_execution = code_execution;
                            entry.workspace_root = workspace_root;
                            self.entries.push(entry);
                        }
                        if let Some(pos) = self.entries.iter().position(|e| e.id() == new_id_str) {
                            self.selected = pos;
                            self.clear_session_overlays();
                            self.refresh_size_flags();
                            self.open();
                            self.update_approval_guard();
                            self.update_workspace_trust_guard();
                        }
                        self.notice = format!("Forked session {short}");
                    }
                    Err(error) => {
                        if let Some(entry) = self.entry_mut(&key) {
                            entry.notice = format!("Fork failed: {error}");
                        } else {
                            self.notice = format!("Fork failed: {error}");
                        }
                    }
                }
            }
            Message::Deleted(id, result) => {
                if let Some(entry) = self.entries.iter_mut().find(|e| e.id() == id)
                    && entry.busy == Some("deleting")
                {
                    entry.clear_busy();
                }
                let short = id.get(..8).unwrap_or(&id).to_owned();
                match result {
                    Ok(()) => {
                        self.list_generation = self.list_generation.saturating_add(1);
                        self.recently_deleted.insert(id.clone());
                        if let Some(pos) = self.entries.iter().position(|e| e.id() == id) {
                            let deleted_selected = pos == self.selected;
                            self.entries.remove(pos);
                            if self.entries.is_empty() {
                                self.selected = 0;
                            } else if pos < self.selected {
                                self.selected -= 1;
                            } else if self.selected >= self.entries.len() {
                                self.selected = self.entries.len() - 1;
                            }
                            if deleted_selected || self.entries.is_empty() {
                                self.clear_session_overlays();
                            }
                            self.refresh_size_flags();
                            self.update_approval_guard();
                            self.update_workspace_trust_guard();
                        }
                        self.notice = format!("Deleted session {short}");
                    }
                    Err(error) => {
                        self.recently_deleted.remove(&id);
                        self.notice = format!("Delete failed: {error}");
                    }
                }
            }
            Message::Closed(key, result) => {
                let theme = self.theme();
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    entry.approvals_rx = None;
                    entry.approval_queue.clear();
                    entry.approval_reason = None;
                    entry.approval_scroll = 0;
                    entry.clarifications_rx = None;
                    entry.clear_clarifications(Some("session closed"));
                    match &result {
                        Ok(outcome) => {
                            let was_viewing_child = entry.viewed_agent_id.take().is_some();
                            if let Some(tok) = entry.user_shell_cancel.take() {
                                tok.cancel();
                            }
                            entry.user_shell_running = None;
                            entry.user_shell_cards.clear();
                            entry.rebuild_user_shell_lines(0, &theme);
                            entry.pending_shell_context.clear();
                            entry.session = None;
                            entry.session_events_rx = None;
                            entry.active_bg_count = 0;
                            entry.child_progress.clear();
                            entry.known_agent_names.clear();
                            entry.viewed_agent_label = None;
                            entry.viewed_agent_dirty = false;
                            if was_viewing_child {
                                entry.transcript = Arc::new(Transcript::default());
                                entry.rows = None;
                                entry.scroll = None;
                                entry.has_unread_output = false;
                            }
                            entry.workspace_rules_trust = None;
                            entry.workspace_agents_trust = None;
                            entry.workspace_mcp_trust = None;
                            entry.workspace_config_trust = None;
                            entry.mcp_servers.clear();
                            entry.prepared = None;
                            entry.work = None;
                            entry.turn_in_flight = false;
                            entry.turn_started_at = None;
                            entry.queued_prompts.clear();
                            entry.queue_paused = false;
                            entry.pending_images.clear();
                            entry.next_clipboard_image_seq = 1;
                            entry.execution = "No work in this instance".into();
                            entry.clear_progress();
                            entry.set_turn_error(None, 0, &theme);
                            entry.clear_history();
                            entry.tools = super::super::tool_progress::ToolView::default();
                            entry.editor = crate::input::editor();
                            entry.paste_store.clear();
                            entry.reset_history_cursor();
                            entry.status = "Closed; F3 to reopen".into();
                            entry.notice = close_label(outcome);
                        }
                        Err(error) => {
                            entry.notice = format!(
                                "Close failed: {error}; owner retained. Retry, export or explicitly discard."
                            )
                        }
                    }
                }
                match result {
                    Ok(outcome) => {
                        if self.notice.starts_with("Exit paused")
                            && !self
                                .entries
                                .iter()
                                .any(|entry| entry.notice.starts_with("Close failed"))
                        {
                            self.notice.clear();
                        }
                        self.exit_reports
                            .push(format!("{}: {}", key.id, close_label(&outcome)))
                    }
                    Err(_) => {
                        self.quitting = false;
                        self.notice = "Exit paused: a session could not be saved. Resolve it before quitting.".into();
                    }
                }
            }
            _ => {}
        }
    }
}
