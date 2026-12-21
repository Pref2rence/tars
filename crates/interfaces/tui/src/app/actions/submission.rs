use super::super::{jobs::Message, state::App};
use super::helpers::retained_input_notice;
use crate::{input, transcript::Rows};
use causa::runtime::new_block_id;
use std::{sync::Arc, time::Duration};
use tars_execution::session::{SubmitRequest, WorkState};

impl App {
    pub(in super::super) fn list(&mut self) {
        if self.listing || !self.capacity() {
            return;
        }
        self.listing = true;
        let generation = self.list_generation;
        let host = self.host.clone();
        self.spawn_job(None, super::super::jobs::JobKind::List, async move {
            let (listed, prefs) = tokio::join!(host.list(), host.list_model_reasoning_efforts());
            Message::ListedWithPreferences(generation, listed, prefs.unwrap_or_default())
        });
    }
    pub(in super::super) fn open(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let theme = self.theme();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.session.is_some() || entry.busy.is_some() {
            return;
        }
        // Reopen changes the UI instance key. Old completions can never update it.
        entry.clear_progress();
        entry.set_turn_error(None, 0, &theme);
        entry.tools = super::super::tool_progress::ToolView::default();
        entry.key.generation += 1;
        entry.approvals_rx = None;
        entry.clarifications_rx = None;
        entry.session_events_rx = None;
        entry.active_bg_count = 0;
        entry.child_progress.clear();
        entry.known_agent_names.clear();
        entry.viewed_agent_id = None;
        entry.viewed_agent_label = None;
        entry.viewed_agent_dirty = false;
        if let Some(tok) = entry.user_shell_cancel.take() {
            tok.cancel();
        }
        entry.user_shell_running = None;
        entry.user_shell_cards.clear();
        entry.rebuild_user_shell_lines(0, &theme);
        entry.pending_shell_context.clear();
        entry.approval_queue.clear();
        entry.approval_reason = None;
        entry.approval_scroll = 0;
        entry.clear_clarifications(Some("session reopened"));
        entry.workspace_rules_trust = None;
        entry.workspace_agents_trust = None;
        entry.workspace_mcp_trust = None;
        entry.workspace_config_trust = None;
        entry.mcp_servers.clear();
        entry.material_version = None;
        entry.requested_material_version = None;
        entry.superseded_material_version = None;
        entry.material_retry_after = None;
        entry.repair_job = None;
        entry.pending_repair_submit = None;
        entry.clear_history();
        entry.refreshing = false;
        entry.wrapping = false;
        entry.turn_in_flight = false;
        entry.turn_started_at = None;
        entry.scroll = None;
        entry.has_unread_output = false;
        entry.queued_prompts.clear();
        entry.queue_paused = false;
        entry.execution = "No work in this instance".into();
        entry.set_busy("opening", now);
        let key = entry.key.clone();
        let prepared = entry.prepared.clone();
        let host = self.host.clone();
        self.spawn_job(
            Some(key.clone()),
            super::super::jobs::JobKind::Open,
            async move {
                let result = match prepared {
                    Some(prepared) => host.create(prepared).await,
                    None => host.open(key.id.clone().into()).await,
                };
                Message::Opened(key, result)
            },
        );
    }
    pub(in super::super) fn submit(&mut self) {
        self.at_popup = None;
        if !self.capacity() {
            return;
        }
        let raw_text = self.active_editor().lines().join("\n");
        let text = self.expand_active_draft(&raw_text);
        if !text.contains('\n') {
            let trimmed = text.trim();
            if self.entries.get(self.selected).is_some()
                && (trimmed == "/image"
                    || trimmed.starts_with("/image ")
                    || trimmed.starts_with("/image\t"))
            {
                let entry = &mut self.entries[self.selected];
                if entry.viewed_agent_id.is_some() {
                    entry.notice =
                        "Viewing child agent (read-only); run /agents main to attach images".into();
                    return;
                }
                if entry.busy.is_some() {
                    entry.notice = "Input retained; wait for the current session operation".into();
                    return;
                }
                let arg = trimmed.strip_prefix("/image").unwrap_or("").trim();
                if self.image_command(arg)
                    && let Some(entry) = self.entries.get_mut(self.selected)
                {
                    entry.editor = input::editor();
                    entry.paste_store.clear();
                    entry.reset_history_cursor();
                }
                return;
            }
            if let Some(rest) = trimmed.strip_prefix('/') {
                let clean = rest.trim();
                if let Some(cmd_idx) = Self::exact_command_index(clean) {
                    *self.active_editor_mut() = input::editor();
                    self.clear_active_paste_store();
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        entry.reset_history_cursor();
                    }
                    self.command(cmd_idx, clean);
                    return;
                }
                self.refresh_custom_commands();
                let (word, raw_args) = clean
                    .split_once(char::is_whitespace)
                    .map_or((clean, ""), |(w, r)| (w, r.trim_start()));
                if let Some(custom_cmd) = self.custom_commands.commands.get(word).cloned() {
                    let expanded =
                        tars_catalog::commands::expand_command_template(&custom_cmd.body, raw_args);
                    if expanded.trim().is_empty() {
                        *self.active_editor_mut() = input::editor();
                        self.clear_active_paste_store();
                        if let Some(entry) = self.entries.get_mut(self.selected) {
                            entry.reset_history_cursor();
                        }
                        self.set_active_notice(format!(
                            "Custom command '/{}' expanded to an empty prompt.",
                            tars_governance::escape_untrusted_text(&custom_cmd.name)
                        ));
                        return;
                    }
                    self.submit_expanded_prompt(expanded, true);
                    return;
                }
                if let Some(skill_name) = word.strip_prefix("skill:") {
                    if let Some(prompt) = self.build_skill_command_prompt(skill_name, raw_args) {
                        self.submit_expanded_prompt(prompt, true);
                    }
                    return;
                }
            }
        }
        self.submit_expanded_prompt(text, true);
    }

    pub(in super::super) fn submit_user_shell(&mut self) {
        if !self.capacity() {
            return;
        }
        let raw_text = self.active_editor().lines().join("\n");
        let text = self.expand_active_draft(&raw_text);
        let trimmed = text.trim();
        let (silent, cmd_slice) = match trimmed.strip_prefix('!') {
            Some(rest) => (false, rest.trim()),
            None => (true, trimmed),
        };
        if cmd_slice.is_empty() {
            self.set_active_notice("Enter a shell command after !, or Esc to cancel");
            return;
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to run a shell command".into();
            return;
        };
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open a session first to run a shell command".into();
            return;
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Read-only child agent view; run /agents main first".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation".into();
            return;
        }
        if entry.user_shell_running.is_some() {
            entry.notice =
                "A user shell command is already running; Ctrl-B to background or Esc to cancel"
                    .into();
            return;
        }
        let cmd = cmd_slice.to_owned();
        let now = self.clock.now();
        let cancel = causa::kernel::CancellationToken::new();
        entry.editor = input::editor();
        entry.paste_store.clear();
        entry.reset_history_cursor();
        entry.user_shell_running = Some((cmd.clone(), now, silent));
        entry.user_shell_cancel = Some(cancel.clone());
        entry.notice = if silent {
            "Running local user shell (silent)… Ctrl-B background · Esc cancel".into()
        } else {
            "Running user shell (attached to next turn)… Ctrl-B background · Esc cancel".into()
        };
        let key = entry.key.clone();
        self.shell_mode = false;
        self.spawn_job(
            Some(key.clone()),
            super::super::jobs::JobKind::RunUserShell,
            async move {
                let res = session.run_user_shell(cmd.clone(), None, cancel).await;
                Message::UserShellFinished(key, cmd, silent, res)
            },
        );
        self.refresh_viewport_height();
    }

    pub(in super::super) fn background_active_command(&mut self) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "No active foreground command to move to background".into();
            return;
        };
        let Some(session) = entry.session.clone() else {
            entry.notice = "No active foreground command to move to background".into();
            return;
        };
        match session.background_active_command() {
            Ok(Some(cmd_id)) => {
                entry.active_bg_count = session.active_background_tasks();
                let has_running_tool_cmd = entry.tools.calls.iter().any(|call| {
                    call.tool_name == "run_command"
                        && call.phase == tars_execution::session::ToolPhase::Running
                });
                if entry.user_shell_running.is_some() && !has_running_tool_cmd {
                    entry.user_shell_running = None;
                    entry.user_shell_cancel = None;
                }
                entry.notice = format!("Moved {cmd_id} to background");
                self.refresh_viewport_height();
            }
            Ok(None) => {
                entry.notice = "No active foreground command to move to background".into();
            }
            Err(err) => {
                entry.notice = format!(
                    "Background handoff failed: {}",
                    crate::transcript::display_single_line(&err.to_string())
                );
            }
        }
    }

    pub(in super::super) fn cancel_selected_user_shell(&mut self) {
        if let Some(entry) = self.entries.get_mut(self.selected)
            && let Some(tok) = entry.user_shell_cancel.take()
        {
            tok.cancel();
        }
    }

    pub(in super::super) fn submit_expanded_prompt(
        &mut self,
        text: String,
        clear_editor_on_submit: bool,
    ) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            if !text.trim().is_empty() {
                self.notice =
                    "No active session — type /new (or F2) to create one, or /sessions to resume"
                        .into();
            }
            return;
        };
        if entry.session.is_none() {
            if !text.trim().is_empty() {
                entry.notice =
                    "Session is not open — press /open (or F3) first, or /new to create one".into();
            }
            return;
        }
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to send input".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Input retained; wait for the current session operation".into();
            return;
        }
        let has_text = !text.trim().is_empty();
        let has_images = !entry.pending_images.is_empty();
        if !has_text && !has_images {
            return;
        }
        if entry.is_turn_running() {
            if entry.queued_prompts.len() >= super::super::state::MAX_QUEUED_PROMPTS {
                entry.notice = format!(
                    "Queue full (max {}); /queue to inspect or clear",
                    super::super::state::MAX_QUEUED_PROMPTS
                );
                return;
            }
            let images = std::mem::take(&mut entry.pending_images);
            let image_count = images.len();
            entry
                .queued_prompts
                .push_back(super::super::state::QueuedPrompt::new(text.clone(), images));
            if clear_editor_on_submit {
                entry.editor = input::editor();
                entry.paste_store.clear();
            }
            if !has_text {
                entry.reset_history_cursor();
            }
            let count = entry.queued_prompts.len();
            let image_suffix = if image_count > 0 && !has_text {
                format!(" with {image_count} image(s)")
            } else if image_count > 0 {
                format!(" (+{image_count} image(s))")
            } else {
                String::new()
            };
            entry.notice = if entry.queue_paused {
                format!("Queued message{image_suffix} ({count} waiting, paused); /queue to manage")
            } else {
                format!("Queued message{image_suffix} ({count} waiting); /queue to manage")
            };
            if has_text {
                self.record_input_history(self.selected, &text);
            }
            self.refresh_viewport_height();
            return;
        }
        let prompt_text = text.clone();
        let prompt =
            super::super::state::QueuedPrompt::new(text, std::mem::take(&mut entry.pending_images));
        match self.submit_prompt_at(self.selected, prompt, clear_editor_on_submit) {
            Ok(()) => {
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    entry.queue_paused = false;
                }
                self.refresh_viewport_height();
            }
            Err((err, returned)) => {
                let mut needs_repair_flow = false;
                if let Some(entry) = self.entries.get_mut(self.selected) {
                    entry.pending_images = returned.images;
                    if let Some(reason) = &err {
                        if !clear_editor_on_submit {
                            entry.notice = retained_input_notice(reason);
                        }
                        if matches!(
                            reason,
                            tars_app::application::ApplicationError::Repair(
                                tars_app::application::RepairError::Materials(_)
                            )
                        ) {
                            needs_repair_flow = true;
                        }
                    }
                }
                if needs_repair_flow {
                    self.begin_submit_repair(self.selected, prompt_text, clear_editor_on_submit);
                }
                self.refresh_viewport_height();
            }
        }
    }

    pub(in super::super) fn submit_text(&mut self, text: String, push_history: bool) {
        let _ = self.submit_text_at(self.selected, text, push_history);
    }

    pub(in super::super) fn submit_text_at(
        &mut self,
        index: usize,
        text: String,
        push_history: bool,
    ) -> Result<(), tars_app::application::ApplicationError> {
        match self.submit_prompt_at(
            index,
            super::super::state::QueuedPrompt::from(text),
            push_history,
        ) {
            Ok(()) => Ok(()),
            Err((Some(reason), _)) => Err(reason),
            Err((None, _)) => Ok(()),
        }
    }

    pub(in super::super) fn submit_prompt_at(
        &mut self,
        index: usize,
        prompt: super::super::state::QueuedPrompt,
        push_history: bool,
    ) -> Result<
        (),
        (
            Option<tars_app::application::ApplicationError>,
            super::super::state::QueuedPrompt,
        ),
    > {
        if !self.capacity() {
            return Err((None, prompt));
        }
        let theme = self.theme();
        let Some(entry) = self.entries.get_mut(index) else {
            return Err((None, prompt));
        };
        let Some(session) = entry.session.clone() else {
            return Err((None, prompt));
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to send input".into();
            return Err((None, prompt));
        }
        if entry.busy.is_some() {
            entry.notice = "Input retained; wait for the current session operation".into();
            return Err((None, prompt));
        }
        let has_text = !prompt.text.trim().is_empty();
        if !has_text && prompt.images.is_empty() {
            return Err((None, prompt));
        }
        let history_entry = prompt.text.clone();
        let shell_prefix = (!entry.pending_shell_context.is_empty())
            .then(|| entry.pending_shell_context.join("\n\n"));
        // Keep the original references in the queue, local echo and prompt history.
        let expanded = Self::expand_skill_mentions(&session, prompt.text.clone());
        let submitted_text = match &shell_prefix {
            Some(prefix) if has_text => format!("{prefix}\n\n{expanded}"),
            Some(prefix) => prefix.clone(),
            None => expanded,
        };
        let progress = session.subscribe_progress();
        let submit_result = if prompt.images.is_empty() {
            let request = SubmitRequest {
                request_key: new_block_id().0.to_string(),
                blocks: vec![tars_app::application::text_input(submitted_text)],
            };
            session.submit(request).map_err(|rejected| rejected.reason)
        } else {
            let text_opt = (has_text || shell_prefix.is_some()).then_some(submitted_text.as_str());
            session.submit_with_images(new_block_id().0.to_string(), text_opt, &prompt.images)
        };
        match submit_result {
            Err(reason) => {
                if push_history {
                    entry.notice = retained_input_notice(&reason);
                }
                Err((Some(reason), prompt))
            }
            Ok(receipt) => {
                entry.pending_shell_context.clear();
                entry.set_turn_error(None, 0, &theme);
                if push_history {
                    entry.editor = input::editor();
                    entry.paste_store.clear();
                    entry.pending_images.clear();
                    if !has_text {
                        entry.reset_history_cursor();
                    }
                }
                let media_refs: Vec<causa::kernel::MediaRef> = prompt
                    .images
                    .iter()
                    .map(tars_context::media::PreparedImage::media_ref)
                    .collect();
                let echo_text = has_text.then_some(prompt.text.as_str());
                if entry.refreshing {
                    entry.superseded_material_version = entry.requested_material_version.clone();
                }
                entry.transcript = Arc::new(
                    entry
                        .transcript
                        .with_appended_user_echo(echo_text, &media_refs),
                );
                if entry.transcript.text.len() <= 64 * 1024 && self.view_width > 0 {
                    entry.rows = Some(Rows::wrap_with_thinking(
                        entry.transcript.clone(),
                        self.view_width,
                        &theme,
                        &entry.thinking,
                    ));
                } else {
                    entry.rows = None;
                }
                entry.turn_in_flight = true;
                entry.turn_started_at = Some(self.clock.now());
                entry.work = Some(receipt.work.clone());
                entry.bind_progress(progress);
                entry.execution = "Running".into();
                entry.notice.clear();
                entry.scroll = None;
                entry.has_unread_output = false;
                let key = entry.key.clone();
                self.spawn_job(
                    Some(key.clone()),
                    super::super::jobs::JobKind::Work,
                    async move {
                        let result = loop {
                            match session.wait(&receipt.work, Duration::from_secs(30)).await {
                                Ok(observation) => {
                                    if let WorkState::Finished(result) = observation.state {
                                        break Ok((result, observation.tools));
                                    }
                                }
                                Err(error) => break Err(error.to_string()),
                            }
                        };
                        Message::Finished(key, receipt.work, result)
                    },
                );
                if push_history && has_text {
                    self.record_input_history(index, &history_entry);
                }
                if index == self.selected && self.find.is_some() {
                    self.recompute_find_matches(false);
                }
                Ok(())
            }
        }
    }
}
