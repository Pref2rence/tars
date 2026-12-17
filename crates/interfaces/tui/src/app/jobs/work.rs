use super::super::state::App;
use super::{AgentMaterialsError, Message, outcome_notice, save_label};
use crate::{text::NOTIFY_MIN_TURN_DURATION, transcript::Rows};
use std::sync::Arc;
use tars_app::application::{ManagedSession, SaveStatus, WorkOutcome};

impl App {
    pub(super) fn complete_work(&mut self, message: super::Message) {
        match message {
            Message::Finished(key, work, result) => {
                let mut should_try_dequeue = false;
                let mut notify_body: Option<&'static str> = None;
                let now = self.clock.now();
                let view_width = self.view_width;
                let theme = self.theme();
                if let Some(entry) = self.entry_mut(&key)
                    && entry.work.as_ref() == Some(&work)
                {
                    let turn_elapsed = entry
                        .turn_started_at
                        .take()
                        .map(|started| now.saturating_duration_since(started));
                    entry.turn_in_flight = false;
                    if let Ok((_, tools)) = &result {
                        entry.tools.reconcile(tools, now);
                    }
                    // Drop any call the current transcript already shows; calls
                    // whose material has not landed yet stay visible (with rule
                    // provenance) until the next material view retires them.
                    entry
                        .tools
                        .retain_calls_not_in(&entry.transcript.committed_tool_calls);
                    entry.clear_progress();
                    entry.approval_queue.clear();
                    entry.approval_reason = None;
                    entry.approval_scroll = 0;
                    entry.clear_clarifications_for_work(&work, Some("work completed"));
                    if entry.scroll.is_some() {
                        entry.has_unread_output = true;
                    }
                    let outcome = result.as_ref().map(|(result, _)| WorkOutcome::of(result));
                    let completed = matches!(&outcome, Ok(o) if o.kind == "completed");
                    let outcome_kind = outcome.as_ref().ok().map(|o| o.kind);
                    if turn_elapsed.is_some_and(|elapsed| elapsed >= NOTIFY_MIN_TURN_DURATION) {
                        notify_body = match outcome_kind {
                            Some("completed") => Some("Turn completed"),
                            Some("cancelled") => None,
                            Some("timed_out") => Some("Turn timed out"),
                            _ => Some("Turn failed"),
                        };
                    }
                    entry.execution = outcome
                        .as_ref()
                        .map(|outcome| outcome.summary.clone())
                        .unwrap_or_else(|_| "Observation failed".to_owned());
                    let outcome_msg = outcome.as_ref().ok().and_then(outcome_notice);
                    let citations_count = match &result {
                        Ok((work_res, _)) => match work_res.as_ref() {
                            tars_execution::session::WorkResult::Run(
                                causa::runtime::TurnResult::Completed { final_output },
                            ) => final_output.citations.len(),
                            _ => 0,
                        },
                        _ => 0,
                    };
                    if let Err(error) = result {
                        entry.set_turn_error(Some(error.clone()), view_width, &theme);
                        entry.notice = error;
                    } else if let Some(notice) = outcome_msg {
                        if !completed && outcome_kind != Some("cancelled") {
                            entry.set_turn_error(Some(notice.clone()), view_width, &theme);
                        } else {
                            entry.set_turn_error(None, view_width, &theme);
                        }
                        entry.notice = notice;
                    } else {
                        entry.set_turn_error(None, view_width, &theme);
                        if entry.notice.starts_with("Cancellation requested") {
                            entry.notice.clear();
                        }
                        if citations_count > 0 && entry.notice.is_empty() {
                            entry.notice = format!(
                                "Cited {citations_count} web {}",
                                if citations_count == 1 {
                                    "source"
                                } else {
                                    "sources"
                                }
                            );
                        }
                    }
                    if !entry.queued_prompts.is_empty() {
                        let status = entry.session.as_ref().map(ManagedSession::status);
                        let save_blocked = status
                            .as_ref()
                            .is_some_and(|s| matches!(s.save, SaveStatus::SaveBlocked { .. }));
                        let needs_repair = entry.session.as_ref().is_some_and(|s| {
                            s.inspect_repair(None)
                                .is_ok_and(|insp| insp.diagnosis.unpaired_count > 0)
                        });
                        if !completed || save_blocked || needs_repair {
                            entry.queue_paused = true;
                            let count = entry.queued_prompts.len();
                            let reason = match outcome_kind {
                                None => "observation failed",
                                Some(kind) if !completed => kind,
                                _ if save_blocked => "save blocked",
                                _ => "needs repair",
                            };
                            let suffix = format!(
                                "{count} queued message(s) paused — /queue pop to edit or /queue clear"
                            );
                            if entry.notice.is_empty() {
                                entry.notice = format!("Turn ended ({reason}); {suffix}");
                            } else {
                                entry.notice = format!("{}; {suffix}", entry.notice);
                            }
                        } else if !entry.queue_paused {
                            should_try_dequeue = true;
                        }
                    }
                }
                if let Some(body) = notify_body {
                    self.emit_notification("TARS", body);
                }
                if should_try_dequeue {
                    self.try_dequeue_ready();
                }
            }
            Message::Materials(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    // Discard stale root reads when the user has switched to a child agent view.
                    if entry.viewed_agent_id.is_some() {
                        entry.requested_material_version = None;
                        return;
                    }
                    entry.refreshing = false;
                    // A late material read for an instance that already closed
                    // must not rebuild a conversation view with no session.
                    if entry.session.is_none() {
                        return;
                    }
                    match result {
                        Ok(view) => {
                            if entry.superseded_material_version.as_ref() == Some(&view.version) {
                                entry.superseded_material_version = None;
                                return;
                            }
                            entry.superseded_material_version = None;
                            // A read started before `/compact` or `/rewind` would show the old
                            // materials; the compaction/rewind result reloads them.
                            if entry.busy == Some("compacting") || entry.busy == Some("rewinding") {
                                entry.requested_material_version = None;
                                return;
                            }
                            // The requested version is already on screen (installed by a
                            // reload such as compaction), so another version came from an
                            // earlier read. A newer one dropped here is read again once the
                            // save status moves past the requested version.
                            if entry.requested_material_version.is_some()
                                && entry.material_version == entry.requested_material_version
                                && Some(&view.version) != entry.requested_material_version.as_ref()
                            {
                                return;
                            }
                            // A rewrite made live supplies its rewrite records in
                            // memory, so history is expanded without file reads.
                            let rebuilt = entry.history.refresh(
                                view.history,
                                view.prefix,
                                &view.live_tail_ids,
                                &view.records,
                            );
                            if rebuilt {
                                entry.capture_scroll_anchor();
                                entry.history_anchor = None;
                            }
                            let has_new_output = entry.material_version.is_some()
                                && (entry.material_version.as_ref() != Some(&view.version)
                                    || view.transcript.text.len() > entry.transcript.text.len());
                            if entry.scroll.is_some() && has_new_output {
                                entry.has_unread_output = true;
                            }
                            entry.material_version = Some(view.version);
                            entry.material_retry_after = None;
                            entry.transcript = view.transcript;
                            entry.sync_pending_thinking_durations();
                            entry.rows = None;
                            entry
                                .tools
                                .retain_calls_not_in(&entry.transcript.committed_tool_calls);
                            if entry.notice.starts_with("Material view unavailable") {
                                entry.notice.clear();
                            }
                        }
                        Err(error) => {
                            // A failed read is retried after a delay, not once per frame.
                            entry.requested_material_version = None;
                            entry.material_retry_after = Some(
                                tokio::time::Instant::now() + std::time::Duration::from_secs(1),
                            );
                            entry.notice = format!("Material view unavailable: {error}");
                        }
                    }
                }
            }
            Message::AgentMaterials(key, agent_id, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.session.is_none()
                        || entry.viewed_agent_id.as_deref() != Some(agent_id.as_str())
                    {
                        return;
                    }
                    entry.refreshing = false;
                    if let Some(session) = &entry.session {
                        entry.viewed_agent_label =
                            session.agent_snapshot(&agent_id).map(|snap| snap.name);
                    }
                    match result {
                        Ok(transcript) => {
                            if entry.scroll.is_some()
                                && transcript.text.len() > entry.transcript.text.len()
                            {
                                entry.has_unread_output = true;
                            }
                            entry.transcript = transcript;
                            entry.sync_pending_thinking_durations();
                            entry.rows = None;
                            entry
                                .tools
                                .retain_calls_not_in(&entry.transcript.committed_tool_calls);
                            if entry.notice.starts_with("Agent materials unavailable")
                                || (entry.notice.starts_with("Child agent ")
                                    && entry
                                        .notice
                                        .contains("is running; materials will load when idle"))
                            {
                                entry.notice.clear();
                            }
                        }
                        Err(AgentMaterialsError::Busy) => {
                            let label = entry
                                .viewed_agent_label
                                .as_deref()
                                .unwrap_or(agent_id.as_str());
                            entry.notice = format!(
                                "Child agent {} is running; materials will load when idle",
                                tars_governance::escape_untrusted_text(label)
                            );
                        }
                        Err(AgentMaterialsError::Failed(error)) => {
                            entry.notice = format!(
                                "Agent materials unavailable: {}",
                                tars_governance::escape_untrusted_text(&error)
                            );
                        }
                    }
                }
            }
            Message::HistoryLoaded(key, record, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    match result {
                        Ok(document) => entry.history.insert_loaded(document),
                        Err(error) => entry.history.mark_unreadable(&record, error),
                    }
                }
            }
            Message::ToolArtifactsLoaded(key, version, lines, meta, reads) => {
                #[cfg(not(test))]
                let _ = reads;
                if let Some(entry) = self.entry_mut(&key) {
                    #[cfg(test)]
                    {
                        entry.artifact_reads = entry.artifact_reads.saturating_add(reads);
                    }
                    if entry.material_version == version
                        && self
                            .entries
                            .get(self.selected)
                            .is_some_and(|selected| selected.key == key)
                    {
                        let theme = self.theme();
                        let view_width = self.view_width;
                        if let Some(super::super::commands::Panel::Info {
                            title,
                            kind,
                            lines: panel_lines,
                            scroll,
                        }) = &mut self.panel
                            && title == "Recorded tool materials · viewing never executes"
                        {
                            *panel_lines = lines;
                            *kind = super::super::commands::InfoKind::Tools(meta);
                            let max = crate::transcript::info_panel_row_count(
                                kind,
                                panel_lines,
                                view_width,
                                &theme,
                            )
                            .saturating_sub(1);
                            *scroll = (*scroll).min(max);
                        }
                    }
                }
            }
            Message::Compacted(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    match result {
                        Ok(reload) => {
                            let outcome = reload.outcome;
                            let view = reload.view;
                            let notice = format!(
                                "Compacted ({}, {} → {} tokens); the replaced conversation remains above",
                                outcome.trigger.name(),
                                super::super::history::estimate_label(outcome.estimate_before),
                                super::super::history::estimate_label(outcome.estimate_after),
                            );
                            if entry.viewed_agent_id.is_none() {
                                let rebuilt = entry.history.refresh(
                                    view.history,
                                    view.prefix,
                                    &view.live_tail_ids,
                                    &view.records,
                                );
                                if rebuilt {
                                    entry.capture_scroll_anchor();
                                    entry.history_anchor = None;
                                }
                                entry.material_version = Some(view.version.clone());
                                entry.requested_material_version = Some(view.version);
                                entry.material_retry_after = None;
                                entry.transcript = view.transcript;
                                entry.sync_pending_thinking_durations();
                                entry.rows = None;
                            } else {
                                entry.requested_material_version = None;
                            }
                            entry.notice = notice;
                        }
                        Err(error) => entry.notice = format!("Compaction failed: {error}"),
                    }
                }
            }
            Message::Wrapped(key, rows, history_rows) => {
                let width = self.view_width;
                let theme = self.theme();
                if let Some(entry) = self.entry_mut(&key) {
                    entry.wrapping = false;
                    let accepted = Arc::ptr_eq(&rows.transcript, &entry.transcript)
                        && rows.width == width
                        && rows.theme == theme
                        && rows.thinking == entry.thinking;
                    if accepted {
                        entry.rows = Some(rows);
                    }
                    let previous = entry.history_rows.as_ref().map_or(0, Rows::len);
                    match history_rows {
                        Some(history_rows) => {
                            let current = entry.history.display();
                            if current.as_ref().is_some_and(|display| {
                                Arc::ptr_eq(&history_rows.transcript, display)
                            }) && history_rows.width == width
                                && history_rows.theme == theme
                                && history_rows.thinking == entry.thinking
                            {
                                let added = history_rows.len().saturating_sub(previous);
                                entry.history_rows = Some(history_rows);
                                if added > 0
                                    && let Some(anchor) = entry.history_anchor.take()
                                    && entry.scroll == anchor
                                    && let Some(scroll) = anchor
                                {
                                    // Keep the rows being read in place; the
                                    // regenerated header may scroll away.
                                    entry.scroll = Some(scroll.saturating_add(added));
                                }
                            }
                        }
                        None => entry.history_rows = None,
                    }
                    if accepted {
                        entry.restore_scroll_anchor();
                    }
                    if self.find.is_some()
                        && self
                            .entries
                            .get(self.selected)
                            .is_some_and(|e| e.key == key)
                    {
                        self.recompute_find_matches(false);
                    }
                }
            }
            Message::Retried(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    entry.notice = match result {
                        Ok(status) => save_label(&status),
                        Err(error) => error.to_string(),
                    };
                }
            }
            Message::Exported(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    entry.notice = match result {
                        Ok((path, importable)) => format!(
                            "Exported actual materials: {path}{}",
                            super::super::actions::export_warning(importable)
                        ),
                        Err(error) => format!("Export failed: {error}"),
                    };
                }
            }
            Message::MarkdownExported { key, result } => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("exporting markdown") {
                        entry.clear_busy();
                    }
                    entry.notice = match result {
                        Ok((path, 0)) => format!(
                            "Exported Markdown: {}",
                            tars_governance::escape_untrusted_text(&path.display().to_string())
                        ),
                        Ok((path, unreadable)) => format!(
                            "Exported Markdown: {} ({unreadable} unreadable history record(s))",
                            tars_governance::escape_untrusted_text(&path.display().to_string())
                        ),
                        Err(error) => {
                            let escaped = tars_governance::escape_untrusted_text(&error);
                            if error
                                == "Wait for the current turn to finish before exporting Markdown"
                            {
                                escaped
                            } else {
                                format!("Markdown export failed: {escaped}")
                            }
                        }
                    };
                }
            }
            _ => {}
        }
    }
}
