use super::super::{jobs::Message, state::App};
use crate::input;
use tars_app::application::SaveStatus;

impl App {
    pub(in super::super) fn rename_command(&mut self, arg: &str) {
        if !self.capacity() {
            return;
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to rename it".into();
            return;
        };
        if entry.session.is_none() {
            entry.notice = "Open a session first to rename it".into();
            return;
        }
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to rename".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation before renaming".into();
            return;
        }
        if arg.is_empty() {
            let current = entry
                .title()
                .map(|t| {
                    format!(
                        " (current: \"{}\")",
                        tars_governance::escape_untrusted_text(&t)
                    )
                })
                .unwrap_or_default();
            entry.notice = format!("Usage: /rename <title> | /rename --clear{current}");
            return;
        }
        let raw_title = if arg == "--clear" { None } else { Some(arg) };
        let validated = match tars_app::validate_session_title(raw_title) {
            Ok(title) => title,
            Err(err) => {
                entry.notice = format!("Invalid title: {err}");
                return;
            }
        };
        let key = entry.key.clone();
        let id: tars_execution::session::ConversationId = entry.id().into();
        let host = self.host.clone();
        self.spawn_job(
            Some(key.clone()),
            super::super::jobs::JobKind::Rename,
            async move {
                let result = host.rename(id, validated).await;
                Message::Renamed(key, result)
            },
        );
    }

    pub(in super::super) fn fork_command(&mut self, arg: &str) {
        if !self.capacity() {
            return;
        }
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a saved idle session first to fork it".into();
            return;
        };
        let Some(session) = entry.session.clone() else {
            entry.notice = "Open a saved idle session first to fork it".into();
            return;
        };
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to fork".into();
            return;
        }
        if entry.busy.is_some() || entry.is_turn_running() {
            entry.notice = "Wait for the current turn or operation to finish before forking".into();
            return;
        }
        let status = session.status();
        match &status.save {
            SaveStatus::NotTracked => {
                entry.notice = "Temporary sessions cannot be forked".into();
                return;
            }
            SaveStatus::SaveBlocked { .. } => {
                entry.notice =
                    "Cannot fork while session save is blocked; retry or export first".into();
                return;
            }
            SaveStatus::Dirty { .. } | SaveStatus::Saving { .. } => {
                entry.notice = "Session is still saving; try /fork again in a moment".into();
                return;
            }
            SaveStatus::Saved { .. } => {}
        }
        let raw_title = (!arg.is_empty()).then_some(arg);
        let validated = match tars_app::validate_session_title(raw_title) {
            Ok(title) => title,
            Err(err) => {
                entry.notice = format!("Invalid fork title: {err}");
                return;
            }
        };
        entry.set_busy("forking", now);
        entry.notice = "Forking session...".into();
        let key = entry.key.clone();
        let source_id: tars_execution::session::ConversationId = entry.id().into();
        let host = self.host.clone();
        self.spawn_job(
            Some(key.clone()),
            super::super::jobs::JobKind::Fork,
            async move {
                let result = host.fork(source_id, validated).await;
                let listing = if let Ok(ref new_id) = result {
                    host.list().await.ok().and_then(|list| {
                        list.into_iter()
                            .find(|item| item.conversation_id == *new_id)
                    })
                } else {
                    None
                };
                Message::Forked(key, result, listing.map(Box::new))
            },
        );
    }

    pub(in super::super) fn delete_session(&mut self, id: String) {
        if !self.capacity() {
            return;
        }
        if self
            .entries
            .iter()
            .any(|e| e.id() == id && (e.session.is_some() || e.busy.is_some()))
            || self.host.lookup(&id.as_str().into()).is_some()
        {
            self.notice = "Close this session before deleting (/close)".into();
            return;
        }
        let now = self.clock.now();
        self.list_generation = self.list_generation.saturating_add(1);
        self.recently_deleted.insert(id.clone());
        let key = if let Some(entry) = self.entries.iter_mut().find(|e| e.id() == id) {
            entry.set_busy("deleting", now);
            Some(entry.key.clone())
        } else {
            None
        };
        let host = self.host.clone();
        let conv_id: tars_execution::session::ConversationId = id.clone().into();
        self.spawn_job(key, super::super::jobs::JobKind::Delete, async move {
            let result = host.delete(conv_id).await;
            Message::Deleted(id, result)
        });
    }

    pub(in super::super) fn request_external_edit(&mut self) {
        if self.startup.is_some()
            || self.quitting
            || self.confirmation.is_some()
            || self.panel.is_some()
            || self.folder_trust.is_some()
        {
            return;
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            self.notice = "Open a session first to edit a prompt externally".into();
            return;
        };
        if entry.workspace_rules_trust.is_some()
            || entry.workspace_agents_trust.is_some()
            || entry.workspace_mcp_trust.is_some()
            || entry.workspace_config_trust.is_some()
            || entry.has_pending_prompt()
        {
            return;
        }
        if entry.session.is_none() {
            entry.notice = "Open a session first to edit a prompt externally".into();
            return;
        }
        if entry.viewed_agent_id.is_some() {
            entry.notice = "Viewing child agent (read-only); run /agents main to edit".into();
            return;
        }
        if entry.busy.is_some() {
            entry.notice = "Wait for the current session operation before editing".into();
            return;
        }
        let raw = entry.editor.lines().join("\n");
        let initial = entry.paste_store.expand(&raw);
        self.pending_external_edit = Some(super::super::state::PendingExternalEdit {
            key: entry.key.clone(),
            initial,
        });
    }

    pub(in super::super) fn paste_clipboard(
        &mut self,
        target: super::super::jobs::ClipboardPasteTarget,
    ) {
        if !self.capacity() {
            return;
        }
        let key = self.entries.get(self.selected).map(|e| e.key.clone());
        let text_reader = self.clipboard_text_reader.clone();
        let image_reader = (target == super::super::jobs::ClipboardPasteTarget::Composer)
            .then(|| self.clipboard_image_reader.clone());
        self.spawn_job(
            key.clone(),
            super::super::jobs::JobKind::ReadClipboardImage,
            async move {
                let result = super::super::jobs::blocking(move || match text_reader() {
                    Ok(Some(text)) if !text.is_empty() => {
                        Ok(super::super::jobs::ClipboardPayload::Text(
                            super::super::provider::SecretBox(text),
                        ))
                    }
                    Ok(_) => match image_reader {
                        Some(reader) => reader()
                            .map(super::super::jobs::ClipboardPayload::Image)
                            .map_err(super::super::jobs::ClipboardReadError::Image),
                        None => Ok(super::super::jobs::ClipboardPayload::Image(None)),
                    },
                    Err(err) => Err(super::super::jobs::ClipboardReadError::Text(err)),
                })
                .await
                .unwrap_or_else(|e| {
                    Err(super::super::jobs::ClipboardReadError::Text(format!(
                        "Clipboard read task failed: {e}"
                    )))
                });
                Message::ClipboardReady {
                    key,
                    target,
                    result,
                }
            },
        );
    }

    pub(crate) fn apply_external_edit_result(
        &mut self,
        key: &super::super::state::Key,
        result: Result<String, String>,
    ) {
        self.dirty = true;
        let Some(entry) = self.entry_mut(key) else {
            return;
        };
        match result {
            Ok(new_text) => {
                input::set_editor_text(&mut entry.editor, &new_text, false);
                entry.paste_store.clear();
                entry.reset_history_cursor();
                entry.notice = if new_text.trim().is_empty() {
                    "External edit cleared draft".into()
                } else {
                    "Updated draft from external editor".into()
                };
                self.sync_at_popup();
            }
            Err(error) => {
                entry.notice = error;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn run_pending_external_edit_with<F>(&mut self, runner: F) -> bool
    where
        F: FnOnce(&str) -> Result<String, String>,
    {
        let Some(pending) = self.pending_external_edit.take() else {
            return false;
        };
        let result = runner(&pending.initial);
        self.apply_external_edit_result(&pending.key, result);
        true
    }
}
