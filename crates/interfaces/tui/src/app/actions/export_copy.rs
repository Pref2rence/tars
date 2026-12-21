use super::super::{jobs::Message, state::App};
use super::export as export_detached;
use super::helpers::{
    CopyTarget, collect_assistant_replies_from_blocks, collect_assistant_replies_from_transcript,
    extract_fenced_code_blocks, sanitize_export_filename_segment,
};
use std::{path::PathBuf, sync::Arc};
use tars_app::application::{ClosePolicy, SaveStatus};

impl App {
    pub(in super::super) fn close(&mut self, index: usize, policy: ClosePolicy) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        if entry.busy.is_some() {
            return;
        }
        let Some(status) = self.host.lookup(&entry.id().into()) else {
            return;
        };
        if let Some(tok) = entry.user_shell_cancel.take() {
            tok.cancel();
        }
        entry.user_shell_running = None;
        entry.set_busy("closing", now);
        entry.approval_queue.clear();
        entry.approval_reason = None;
        entry.approval_scroll = 0;
        entry.clear_clarifications(Some("session closed"));
        entry.workspace_rules_trust = None;
        entry.workspace_agents_trust = None;
        entry.workspace_mcp_trust = None;
        entry.workspace_config_trust = None;
        entry.mcp_servers.clear();
        let host = self.host.clone();
        let key = entry.key.clone();
        self.spawn_job(
            Some(key.clone()),
            super::super::jobs::JobKind::Close,
            async move { Message::Closed(key, host.close(&status.target, policy).await) },
        );
        if index == self.selected {
            self.clear_session_overlays();
        }
    }
    pub(in super::super) fn retry(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.busy.is_some() {
            return;
        }
        if let Some(session) = entry.session.clone() {
            if !matches!(session.status().save, SaveStatus::SaveBlocked { .. }) {
                return;
            }
            // A failed Save close must be rejoined via close, not wait_saved on a
            // lifecycle that will disappear after releasing the store lock.
            if session.status().lifecycle == tars_app::application::Lifecycle::Closing {
                self.close(self.selected, ClosePolicy::Save);
                return;
            }
            entry.set_busy("retrying save", now);
            let key = entry.key.clone();
            self.spawn_job(
                Some(key.clone()),
                super::super::jobs::JobKind::Retry,
                async move { Message::Retried(key, session.retry_save().await) },
            );
        } else if entry.prepared.is_some() {
            self.open();
        }
    }
    pub(in super::super) fn export(&mut self) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.busy.is_some() {
            return;
        }
        let Some(session) = entry.session.clone() else {
            entry.notice = "No opened material view; initial creation contains no input".into();
            return;
        };
        entry.set_busy("exporting", now);
        let key = entry.key.clone();
        let directory = self.options.recovery_dir.clone();
        self.spawn_job(
            Some(key.clone()),
            super::super::jobs::JobKind::Export,
            async move {
                let result =
                    super::super::jobs::blocking(move || export_detached(&session, &directory))
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                Message::Exported(key, result)
            },
        );
    }

    pub(in super::super) fn export_markdown(&mut self, raw_path: &str) {
        if !self.capacity() {
            return;
        }
        let clock_now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to export Markdown".into();
            return;
        };
        if entry.busy.is_some() {
            entry.notice =
                "Wait for the current session operation before exporting Markdown".into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open a session first to export Markdown".into();
            return;
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let viewing_child = entry.viewed_agent_id.is_some();
        let target_agent_id = entry
            .viewed_agent_id
            .clone()
            .unwrap_or_else(|| entry.id().to_owned());
        let agent_label = if viewing_child {
            Some(
                entry
                    .viewed_agent_label
                    .clone()
                    .or_else(|| session.agent_snapshot(&target_agent_id).map(|s| s.name))
                    .unwrap_or_else(|| target_agent_id.clone()),
            )
        } else {
            None
        };
        let trimmed = raw_path.trim();
        let output_path = if trimmed.is_empty() {
            let short_id: String = entry.id().chars().take(8).collect();
            let filename = match &agent_label {
                Some(label) => {
                    let slug = sanitize_export_filename_segment(label);
                    format!("tars-export-{short_id}-{slug}-{now_ms}.md")
                }
                None => format!("tars-export-{short_id}-{now_ms}.md"),
            };
            self.options.recovery_dir.join(filename)
        } else {
            let Some(parsed) = crate::input::image::parse_single_image_path(trimmed) else {
                entry.notice = "Usage: /export-md [path]".into();
                return;
            };
            if parsed.contains('\0') {
                entry.notice = "Invalid Markdown export path".into();
                return;
            }
            if parsed == "~" || parsed.starts_with("~/") || parsed.contains("://") {
                let Some(resolved) = crate::input::image::resolve_local_path(&parsed, None) else {
                    entry.notice = format!(
                        "Invalid Markdown export path: {}",
                        tars_governance::escape_untrusted_text(&parsed)
                    );
                    return;
                };
                resolved
            } else {
                PathBuf::from(parsed)
            }
        };
        let conversation_id: tars_execution::session::ConversationId = entry.id().into();
        let title = entry.title();
        let fallback_model = entry.model().to_owned();
        let host = self.host.clone();
        let key = entry.key.clone();
        entry.set_busy("exporting markdown", clock_now);
        entry.notice = "Exporting Markdown...".into();
        self.spawn_job(
            Some(key.clone()),
            super::super::jobs::JobKind::ExportMarkdown,
            async move {
                let result = match session
                    .expanded_agent_conversation(&target_agent_id, None)
                    .await
                {
                    Ok(expanded) => {
                        let unreadable_count = expanded.unreadable_records.len();
                        let model = if viewing_child {
                            host.inspect_agent(&conversation_id, &target_agent_id)
                                .await
                                .ok()
                                .map(|insp| insp.definition.model)
                                .unwrap_or(fallback_model)
                        } else {
                            fallback_model
                        };
                        let options = tars_app::export::MarkdownExportOptions {
                            title,
                            model: Some(model),
                            agent_label,
                            exported_at_ms: Some(now_ms),
                            include_prelude: false,
                        };
                        let markdown = tars_app::export::render_conversation_markdown(
                            &conversation_id,
                            &expanded,
                            &options,
                        );
                        let write_path = output_path.clone();
                        match super::super::jobs::blocking(move || {
                            tars_app::export::save_markdown_new(&write_path, &markdown)
                        })
                        .await
                        {
                            Ok(Ok(())) => Ok((output_path, unreadable_count)),
                            Ok(Err(error)) => Err(error.to_string()),
                            Err(join_err) => Err(join_err.to_string()),
                        }
                    }
                    Err(
                        tars_app::application::ApplicationError::AgentBusy { .. }
                        | tars_app::application::ApplicationError::Session(
                            tars_execution::session::SessionError::Busy { .. },
                        ),
                    ) => Err(
                        "Wait for the current turn to finish before exporting Markdown".to_owned(),
                    ),
                    Err(error) => Err(error.to_string()),
                };
                Message::MarkdownExported { key, result }
            },
        );
    }

    pub(in super::super) fn copy_command(&mut self, arg: &str) {
        let tokens: Vec<&str> = arg.split_whitespace().collect();
        let target = match tokens.as_slice() {
            [] => CopyTarget::LastReply,
            [sub] if sub.eq_ignore_ascii_case("id") => CopyTarget::SessionId,
            [sub] if sub.eq_ignore_ascii_case("code") => CopyTarget::CodeBlock(None),
            [sub, raw_idx] if sub.eq_ignore_ascii_case("code") => match raw_idx.parse::<usize>() {
                Ok(0) => {
                    self.set_copy_notice(
                        "Code block #0 is invalid (1-based index required)".into(),
                    );
                    return;
                }
                Ok(n) => CopyTarget::CodeBlock(Some(n)),
                Err(_) => {
                    self.set_copy_notice("Usage: /copy [code [N] | id]".into());
                    return;
                }
            },
            _ => {
                self.set_copy_notice("Usage: /copy [code [N] | id]".into());
                return;
            }
        };

        let Some(entry) = self.entries.get(self.selected) else {
            self.set_copy_notice(match target {
                CopyTarget::SessionId => "No active session to copy ID from".into(),
                _ => "No active session".into(),
            });
            return;
        };

        if matches!(target, CopyTarget::SessionId) {
            let full_id = entry.id().to_owned();
            let short = full_id.get(..8).unwrap_or(&full_id).to_owned();
            match self.write_clipboard(full_id.as_bytes()) {
                Ok(()) => {
                    self.set_copy_notice(format!(
                        "Copied session ID {short} to clipboard via OSC 52"
                    ));
                }
                Err(error) => {
                    self.set_copy_notice(format!(
                        "Failed to copy session ID: {}",
                        crate::transcript::display_single_line(&error.to_string())
                    ));
                }
            }
            return;
        }

        let mut child_loading = false;
        let mut replies = if let Some(session) = entry.session.as_ref() {
            let context = match entry.viewed_agent_id.as_deref() {
                Some(agent_id) => match session.try_read_resident_agent_materials(agent_id) {
                    Ok(Some(snap)) => Some(snap.context),
                    Ok(None) => {
                        child_loading = true;
                        None
                    }
                    Err(_) => None,
                },
                None => session.read_materials().ok().map(|snap| snap.context),
            };
            context
                .map(|ctx| collect_assistant_replies_from_blocks(ctx.blocks()))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if replies.is_empty() {
            replies = collect_assistant_replies_from_transcript(&entry.transcript);
        }
        if replies.is_empty() && child_loading {
            self.set_copy_notice(
                "Child agent materials are still loading; try /copy again in a moment".into(),
            );
            return;
        }

        match target {
            CopyTarget::SessionId => unreachable!("handled above"),
            CopyTarget::LastReply => {
                let Some(reply) = replies.last() else {
                    self.set_copy_notice("No assistant reply to copy".into());
                    return;
                };
                let chars = reply.chars().count();
                match self.write_clipboard(reply.as_bytes()) {
                    Ok(()) => {
                        self.set_copy_notice(format!(
                            "Copied last reply ({chars} chars) to clipboard via OSC 52"
                        ));
                    }
                    Err(error) => {
                        self.set_copy_notice(format!(
                            "Failed to copy last reply: {}",
                            crate::transcript::display_single_line(&error.to_string())
                        ));
                    }
                }
            }
            CopyTarget::CodeBlock(index_opt) => {
                let Some(blocks) = replies
                    .iter()
                    .rev()
                    .map(|reply| extract_fenced_code_blocks(reply))
                    .find(|blocks| !blocks.is_empty())
                else {
                    self.set_copy_notice("No fenced code block found in assistant replies".into());
                    return;
                };
                let available = blocks.len();
                let (one_based_idx, (lang, code)) = match index_opt {
                    None => (available, &blocks[available - 1]),
                    Some(n) if n <= available => (n, &blocks[n - 1]),
                    Some(n) => {
                        self.set_copy_notice(format!(
                            "Code block #{n} not found ({available} available)"
                        ));
                        return;
                    }
                };
                let lines = if code.is_empty() {
                    0
                } else {
                    code.split('\n').count()
                };
                let chars = code.chars().count();
                match self.write_clipboard(code.as_bytes()) {
                    Ok(()) => {
                        let lang_prefix = lang
                            .as_deref()
                            .map(|l| format!("{l}, "))
                            .unwrap_or_default();
                        self.set_copy_notice(format!(
                            "Copied code block #{one_based_idx} ({lang_prefix}{lines} lines, {chars} chars) to clipboard via OSC 52"
                        ));
                    }
                    Err(error) => {
                        self.set_copy_notice(format!(
                            "Failed to copy code block: {}",
                            crate::transcript::display_single_line(&error.to_string())
                        ));
                    }
                }
            }
        }
    }

    pub(in super::super) fn set_copy_notice(&mut self, message: String) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.notice = message;
        } else {
            self.notice = message;
        }
        self.dirty = true;
    }

    pub(in super::super) fn switch_viewed_agent(&mut self, target_agent_id: &str) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        let Some(session) = entry.session.clone() else {
            self.notice = "Open a session first to switch agents".into();
            return;
        };
        if target_agent_id == entry.id() {
            if entry.viewed_agent_id.is_none() {
                entry.notice = "Already viewing main (entry) agent".into();
                return;
            }
            entry.viewed_agent_id = None;
            entry.viewed_agent_label = None;
            entry.viewed_agent_dirty = false;
            entry.requested_material_version = None;
            entry.material_version = None;
            entry.material_retry_after = None;
            entry.refreshing = false;
            entry.transcript = Arc::new(crate::transcript::Transcript::default());
            entry.rows = None;
            entry.scroll = None;
            entry.has_unread_output = false;
            entry.scroll_anchor = None;
            entry.clear_history();
            entry.notice.clear();
            self.dirty = true;
            self.clear_session_overlays();
            return;
        }
        let Some(snap) = session.agent_snapshot(target_agent_id) else {
            entry.notice = format!(
                "Agent '{}' is no longer available",
                tars_governance::escape_untrusted_text(target_agent_id)
            );
            return;
        };
        entry.viewed_agent_id = Some(snap.agent_id);
        entry.viewed_agent_label = Some(snap.name.clone());
        entry.viewed_agent_dirty = true;
        entry.refreshing = false;
        entry.transcript = Arc::new(crate::transcript::Transcript::default());
        entry.rows = None;
        entry.scroll = None;
        entry.has_unread_output = false;
        entry.scroll_anchor = None;
        entry.clear_history();
        entry.notice = format!(
            "Viewing child agent {} (read-only); run /agents main to return",
            tars_governance::escape_untrusted_text(&snap.name)
        );
        self.dirty = true;
        self.clear_session_overlays();
    }

    pub(in super::super) fn switch_agent_by_selector(&mut self, selector: &str) {
        let Some(entry) = self.entries.get(self.selected) else {
            self.notice = "Open a session first to switch agents".into();
            return;
        };
        let Some(session) = entry.session.clone() else {
            self.notice = "Open a session first to switch agents".into();
            return;
        };
        let selector = selector.trim();
        if selector == "main" || selector == entry.id() {
            let root_id = entry.id().to_owned();
            self.switch_viewed_agent(&root_id);
            return;
        }
        let agents = session.list_agents();
        if let Some(exact_id) = agents.iter().find(|a| a.agent_id == selector) {
            let id = exact_id.agent_id.clone();
            self.switch_viewed_agent(&id);
            return;
        }
        let by_name: Vec<_> = agents.iter().filter(|a| a.name == selector).collect();
        match by_name.as_slice() {
            [] => {
                let needle = selector.to_ascii_lowercase();
                let by_prefix: Vec<_> = agents
                    .iter()
                    .filter(|a| a.agent_id.to_ascii_lowercase().starts_with(&needle))
                    .collect();
                match by_prefix.as_slice() {
                    [] => {
                        self.notice = format!(
                            "No agent matching '{}'",
                            tars_governance::escape_untrusted_text(selector)
                        );
                    }
                    [single] => {
                        let id = single.agent_id.clone();
                        self.switch_viewed_agent(&id);
                    }
                    _ => {
                        self.notice = format!(
                            "Multiple agents match prefix '{}'; use full agent_id or /agents panel",
                            tars_governance::escape_untrusted_text(selector)
                        );
                    }
                }
            }
            [single] => {
                let id = single.agent_id.clone();
                self.switch_viewed_agent(&id);
            }
            _ => {
                self.notice = format!(
                    "Multiple agents named '{}'; use agent_id or /agents panel",
                    tars_governance::escape_untrusted_text(selector)
                );
            }
        }
    }
}
