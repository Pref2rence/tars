use super::super::{jobs::Message, state::App};
use super::helpers::{
    apply_completion_result, sanitize_prompt_history_text, scroll_match_into_view,
    seed_entry_input_history, workspaces_opt_match,
};
use crate::{input, transcript::Rows};
use std::path::PathBuf;

impl App {
    pub(in super::super) fn model_completion_candidates(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let profiles = self.options.config.model_profiles();
        for name in profiles.keys() {
            if seen.insert(name.clone()) {
                out.push(name.clone());
            }
        }
        for profile in profiles.values() {
            for model in profile.available_models() {
                let qualified = format!("{}:{model}", profile.name);
                if seen.insert(qualified.clone()) {
                    out.push(qualified);
                }
            }
        }
        for profile in profiles.values() {
            for model in profile.available_models() {
                if seen.insert(model.clone()) {
                    out.push(model);
                }
            }
        }
        out
    }

    pub(in super::super) fn active_at_completion_workspace(&self) -> Option<PathBuf> {
        if let Some(entry) = self.entries.get(self.selected) {
            entry.session.as_ref().and_then(|session| {
                session
                    .effective_definition()
                    .unwrap_or_else(|| session.definition())
                    .workspace_root
            })
        } else {
            self.options.workspace.clone()
        }
    }

    pub(in super::super) fn sync_at_popup(&mut self) {
        let blocked = self.quitting
            || self.startup.is_some()
            || self.panel.is_some()
            || self.confirmation.is_some()
            || self.folder_trust.is_some()
            || self.shell_mode
            || self.find.as_ref().is_some_and(|f| f.editing)
            || self.entries.get(self.selected).is_some_and(|entry| {
                entry.workspace_rules_trust.is_some()
                    || entry.workspace_agents_trust.is_some()
                    || entry.workspace_mcp_trust.is_some()
                    || entry.workspace_config_trust.is_some()
                    || entry.has_pending_prompt()
                    || entry.viewed_agent_id.is_some()
            });
        if blocked {
            self.at_popup = None;
            return;
        }

        let editor = self.active_editor();
        let cursor = editor.cursor();
        let Some(line) = editor.lines().get(cursor.0) else {
            self.at_popup = None;
            return;
        };
        let cursor_byte = input::char_col_to_byte(line, cursor.1);
        let before_cursor = &line[..cursor_byte];
        let token_start = before_cursor
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(idx, c)| idx + c.len_utf8());
        let token = &before_cursor[token_start..];
        use super::super::state::InlineCandidate;
        let skills = token.starts_with('$');
        let Some(prefix) = token.strip_prefix(['@', '$']) else {
            self.at_popup = None;
            return;
        };
        let prev_selected = self
            .at_popup
            .as_ref()
            .filter(|popup| popup.skills == skills && popup.query == prefix)
            .map_or(0, |popup| popup.selected);
        let ws_root = self.active_at_completion_workspace();
        let candidates: Vec<_> = if skills {
            let mut matches = self.matching_skills(prefix);
            let disabled = self.disabled_skills();
            matches.retain(|s| s.name.contains(prefix) && !disabled.contains(&s.name));
            matches.sort_by_key(|s| (s.name != prefix, !s.name.starts_with(prefix)));
            if matches.is_empty() {
                self.at_popup = None;
                return;
            }
            matches
                .into_iter()
                .map(|s| InlineCandidate {
                    name: s.name,
                    is_dir: false,
                    description: Some(s.description),
                })
                .collect()
        } else if let Some(root) = &ws_root {
            tars_tools::workspace::search_workspace_paths(root, prefix, 32)
                .into_iter()
                .map(|p| InlineCandidate {
                    name: p.relative_path,
                    is_dir: p.is_dir,
                    description: None,
                })
                .collect()
        } else {
            self.at_popup = None;
            return;
        };
        let selected = if candidates.is_empty() {
            0
        } else {
            prev_selected.min(candidates.len() - 1)
        };
        self.at_popup = Some(super::super::state::AtPopupState {
            skills,
            attachment_root: self
                .entries
                .get(self.selected)
                .and_then(|e| e.session.as_ref())
                .and(ws_root.filter(|_| !skills)),
            query: prefix.to_owned(),
            candidates,
            selected,
            line_idx: cursor.0,
            token_start,
            cursor_byte,
        });
    }

    pub(in super::super) fn accept_at_popup_candidate(&mut self, attach: bool) -> bool {
        let Some(popup) = self.at_popup.take() else {
            return false;
        };
        let Some(candidate) = popup
            .candidates
            .get(popup.selected.min(popup.candidates.len().saturating_sub(1)))
            .cloned()
        else {
            return false;
        };
        #[cfg(any(unix, windows))]
        if attach && popup.image_selected() {
            let result = self.attach_workspace_image(&popup, &candidate.name);
            if let Err(error) = result {
                self.set_active_notice(format!(
                    "Cannot attach image: {}",
                    tars_governance::escape_untrusted_text(&error)
                ));
                return false;
            }
            self.refresh_viewport_height();
            return true;
        }
        #[cfg(not(any(unix, windows)))]
        let _ = attach;
        let suffix = if candidate.is_dir { "/" } else { " " };
        let marker = if popup.skills { '$' } else { '@' };
        let replacement = format!("{marker}{}{suffix}", candidate.name);
        let replaced = input::replace_range_in_editor(
            self.active_editor_mut(),
            popup.line_idx,
            popup.token_start,
            popup.cursor_byte,
            &replacement,
        );
        if replaced {
            if let Some(entry) = self.entries.get_mut(self.selected) {
                entry.reset_history_cursor();
            }
            if candidate.is_dir {
                self.sync_at_popup();
            }
        }
        replaced
    }

    #[cfg(any(unix, windows))]
    fn attach_workspace_image(
        &mut self,
        popup: &super::super::AtPopupState,
        path: &str,
    ) -> Result<(), String> {
        use std::io::Read;
        use tars_context::media::{
            MAX_IMAGE_BYTES, MAX_IMAGES_PER_MESSAGE, prepare_image_from_bytes,
        };
        let root = self
            .active_at_completion_workspace()
            .filter(|r| Some(r) == popup.attachment_root.as_ref())
            .ok_or("Workspace changed")?;
        let entry = self
            .entries
            .get_mut(self.selected)
            .ok_or("No active session")?;
        if entry.busy.is_some() || entry.viewed_agent_id.is_some() {
            return Err("Session is busy or read-only".into());
        }
        if entry.pending_images.len() >= MAX_IMAGES_PER_MESSAGE {
            return Err(format!(
                "Maximum {MAX_IMAGES_PER_MESSAGE} images per message"
            ));
        }
        // Reopen the selected path through the no-follow workspace API, even if
        // the file has been replaced since completion candidates were collected.
        let file = tars_tools::workspace::Workspace::open(&root)
            .and_then(|ws| ws.file(path))
            .map_err(|_| "File unavailable in this workspace")?;
        let mut bytes = Vec::new();
        file.take(MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        let name = std::path::Path::new(path)
            .file_name()
            .and_then(|v| v.to_str());
        let image = prepare_image_from_bytes(bytes, name).map_err(|e| e.to_string())?;
        if !input::replace_range_in_editor(
            &mut entry.editor,
            popup.line_idx,
            popup.token_start,
            popup.cursor_byte,
            "",
        ) {
            return Err("Draft changed".into());
        }
        entry.pending_images.push(image);
        entry.reset_history_cursor();
        entry.notice = format!(
            "Attached {} · /image remove {}",
            tars_governance::escape_untrusted_text(path),
            entry.pending_images.len()
        );
        Ok(())
    }

    pub(in super::super) fn open_find(&mut self, query: Option<&str>) {
        self.at_popup = None;
        let closed_history = self.history_search.take().is_some();
        match query {
            None => {
                if let Some(find) = &mut self.find {
                    find.editing = true;
                } else {
                    self.find = Some(super::super::state::FindState {
                        query: String::new(),
                        editing: true,
                        matches: Vec::new(),
                        current: 0,
                    });
                    self.refresh_viewport_height();
                    return;
                }
            }
            Some(arg) => {
                let had_find = self.find.is_some();
                self.find = Some(super::super::state::FindState {
                    query: arg.to_owned(),
                    editing: false,
                    matches: Vec::new(),
                    current: 0,
                });
                if !had_find || closed_history {
                    self.refresh_viewport_height();
                }
                self.recompute_find_matches(true);
                if let Some(find) = &mut self.find
                    && find.matches.is_empty()
                {
                    find.editing = true;
                }
                return;
            }
        }
        if closed_history {
            self.refresh_viewport_height();
        }
    }

    pub(in super::super) fn load_prompt_history(&mut self) {
        if tokio::runtime::Handle::try_current().is_err() || !self.capacity() {
            return;
        }
        self.history_loading_seq = self.history_loading_seq.wrapping_add(1);
        let seq = self.history_loading_seq;
        let workspace_root = self.active_or_cli_workspace();
        let ws_for_job = workspace_root.clone();
        let host = self.host.clone();
        self.spawn_job(
            None,
            super::super::jobs::JobKind::LoadPromptHistory,
            async move {
                let result = host
                    .list_prompt_history(
                        ws_for_job,
                        false,
                        tars_app::application::MAX_PROMPT_HISTORY_ENTRIES,
                    )
                    .await;
                Message::PromptHistoryLoaded {
                    seq,
                    workspace_root,
                    result,
                }
            },
        );
    }

    pub(in super::super) fn on_prompt_history_loaded(
        &mut self,
        seq: u64,
        workspace_root: Option<PathBuf>,
        result: Result<
            Vec<tars_app::application::PromptHistoryItem>,
            tars_app::application::ApplicationError,
        >,
    ) {
        if seq != self.history_loading_seq {
            return;
        }
        let Ok(items) = result else {
            return;
        };
        let same_ws = workspaces_opt_match(
            self.history_cache_workspace.as_deref(),
            workspace_root.as_deref(),
        );
        let mut merged = Vec::with_capacity(items.len() + 4);
        if same_ws {
            for pending in &self.history_cache {
                if pending.id == 0
                    && !items.iter().any(|it| {
                        it.prompt_text == pending.prompt_text
                            && it.matches_workspace == pending.matches_workspace
                    })
                {
                    merged.push(pending.clone());
                }
            }
        }
        merged.extend(items);
        merged.truncate(tars_app::application::MAX_PROMPT_HISTORY_ENTRIES);
        self.history_cache = merged;
        self.history_cache_workspace = workspace_root.clone();

        for idx in 0..self.entries.len() {
            if self.entries[idx].history_cursor.is_none()
                && workspaces_opt_match(
                    self.entries[idx].effective_workspace_root().as_deref(),
                    workspace_root.as_deref(),
                )
            {
                seed_entry_input_history(&mut self.entries[idx], &self.history_cache);
            }
        }
    }

    pub(in super::super) fn seed_entry_from_history_cache(&mut self, index: usize) {
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        if entry.history_cursor.is_some() || self.history_cache.is_empty() {
            return;
        }
        if workspaces_opt_match(
            entry.effective_workspace_root().as_deref(),
            self.history_cache_workspace.as_deref(),
        ) {
            seed_entry_input_history(entry, &self.history_cache);
        }
    }

    pub(in super::super) fn record_input_history(&mut self, index: usize, text: &str) {
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        entry.push_input_history(text);
        let workspace_root = entry.effective_workspace_root();
        if let Some(cleaned) = sanitize_prompt_history_text(text) {
            if self.history_cache.is_empty() && self.history_cache_workspace.is_none() {
                self.history_cache_workspace = workspace_root.clone();
            }
            let matches_ws = workspaces_opt_match(
                self.history_cache_workspace.as_deref(),
                workspace_root.as_deref(),
            );
            self.history_cache.retain(|item| {
                !(item.prompt_text == cleaned && item.matches_workspace == matches_ws)
            });
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            self.history_cache.insert(
                0,
                tars_app::application::PromptHistoryItem {
                    id: 0,
                    matches_workspace: matches_ws,
                    prompt_text: cleaned,
                    created_at_ms: now_ms,
                },
            );
            self.history_cache
                .truncate(tars_app::application::MAX_PROMPT_HISTORY_ENTRIES);
        }
        if tokio::runtime::Handle::try_current().is_ok() && self.capacity() {
            let host = self.host.clone();
            let prompt_text = text.to_owned();
            self.spawn_job(
                None,
                super::super::jobs::JobKind::RecordPromptHistory,
                async move {
                    let _ = host
                        .record_prompt_history(workspace_root, prompt_text)
                        .await;
                    Message::PromptHistoryRecorded
                },
            );
        }
    }

    pub(in super::super) fn toggle_history_search(&mut self) {
        if self.history_search.is_some() {
            self.close_history_search(true);
            return;
        }
        self.at_popup = None;
        let had_find = self.find.take().is_some();
        let saved_draft = self.active_editor().lines().join("\n");
        let cursor = self.active_editor().cursor();
        let saved_cursor = (cursor.0, cursor.1);
        let current_ws = self.active_or_cli_workspace();
        let current_workspace_only = current_ws.is_some();
        self.history_search = Some(super::super::state::HistorySearchState {
            query: String::new(),
            selected: 0,
            current_workspace_only,
            saved_draft,
            saved_cursor,
        });
        if !had_find {
            self.refresh_viewport_height();
        }
        if self.history_loading_seq == 0
            || !workspaces_opt_match(
                self.history_cache_workspace.as_deref(),
                current_ws.as_deref(),
            )
        {
            self.load_prompt_history();
        }
    }

    pub(in super::super) fn close_history_search(&mut self, restore_draft: bool) {
        let Some(search) = self.history_search.take() else {
            return;
        };
        if restore_draft {
            let current_text = self.active_editor().lines().join("\n");
            let cursor = self.active_editor().cursor();
            let current_cursor = (cursor.0, cursor.1);
            if current_text != search.saved_draft || current_cursor != search.saved_cursor {
                input::set_editor_text_and_cursor(
                    self.active_editor_mut(),
                    &search.saved_draft,
                    search.saved_cursor,
                );
            }
        }
        self.refresh_viewport_height();
        self.sync_at_popup();
    }

    pub(crate) fn matching_history_items(
        &self,
        search: &super::super::state::HistorySearchState,
    ) -> Vec<&tars_app::application::PromptHistoryItem> {
        let has_ws = self.active_or_cli_workspace().is_some();
        let ws_only = search.current_workspace_only && has_ws;
        let needle = search.query.to_lowercase();
        self.history_cache
            .iter()
            .filter(|item| {
                (!ws_only || item.matches_workspace)
                    && (needle.is_empty() || item.prompt_text.to_lowercase().contains(&needle))
            })
            .collect()
    }

    pub(in super::super) fn close_find(&mut self) {
        if self.find.take().is_some() {
            self.refresh_viewport_height();
        }
    }

    pub(in super::super) fn recompute_find_matches(&mut self, reset_and_scroll: bool) {
        let Some(find) = &mut self.find else {
            return;
        };
        let mut matches = Vec::new();
        if !find.query.is_empty()
            && let Some(entry) = self.entries.get(self.selected)
        {
            let needle = find.query.to_lowercase();
            let history_len = entry.history_rows.as_ref().map_or(0, Rows::len);
            let current_len = entry.rows.as_ref().map_or(0, Rows::len);
            for index in 0..(history_len + current_len) {
                let row_text = if index < history_len {
                    entry
                        .history_rows
                        .as_ref()
                        .and_then(|rows| rows.row_text(index))
                } else {
                    entry
                        .rows
                        .as_ref()
                        .and_then(|rows| rows.row_text(index - history_len))
                };
                if row_text.is_some_and(|text| text.to_lowercase().contains(&needle)) {
                    matches.push(index);
                }
            }
        }
        find.matches = matches;
        if find.matches.is_empty() {
            find.current = 0;
            return;
        }
        if reset_and_scroll {
            find.current = 0;
            let match_row = find.matches[0];
            let viewport_height = self.viewport_height;
            if let Some(entry) = self.entries.get_mut(self.selected) {
                scroll_match_into_view(entry, viewport_height, match_row);
            }
        } else {
            find.current = find.current.min(find.matches.len() - 1);
        }
    }

    pub(in super::super) fn step_find_match(&mut self, forward: bool) {
        let Some(find) = &mut self.find else {
            return;
        };
        if find.matches.is_empty() {
            return;
        }
        let len = find.matches.len();
        find.current = if forward {
            (find.current + 1) % len
        } else {
            find.current.checked_sub(1).unwrap_or(len - 1)
        };
        let match_row = find.matches[find.current];
        let viewport_height = self.viewport_height;
        if let Some(entry) = self.entries.get_mut(self.selected) {
            scroll_match_into_view(entry, viewport_height, match_row);
        }
    }

    pub(in super::super) fn agent_completion_candidates(&self) -> Vec<String> {
        let Some(session) = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref())
        else {
            return Vec::new();
        };
        let agents = session.list_agents();
        let mut short_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for agent in &agents {
            let short = agent.agent_id.get(..8).unwrap_or(&agent.agent_id);
            *short_counts.entry(short).or_default() += 1;
        }
        let mut out = vec!["main".to_owned()];
        let mut seen = std::collections::HashSet::from(["main".to_owned()]);
        for agent in &agents {
            if !agent.name.is_empty()
                && !agent.name.chars().any(char::is_whitespace)
                && seen.insert(agent.name.clone())
            {
                out.push(agent.name.clone());
            }
            let short = agent.agent_id.get(..8).unwrap_or(&agent.agent_id);
            let id_candidate = if short_counts.get(short).copied().unwrap_or(0) > 1 {
                agent.agent_id.clone()
            } else {
                short.to_owned()
            };
            if seen.insert(id_candidate.clone()) {
                out.push(id_candidate);
            }
        }
        out
    }

    pub(in super::super) fn resume_completion_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| entry.id().to_owned())
            .collect()
    }

    pub(in super::super) fn complete_input(&mut self) {
        self.refresh_custom_commands();
        let candidates = self.model_completion_candidates();
        let agent_candidates = self.agent_completion_candidates();
        let resume_ids = self.resume_completion_ids();
        let slash_items = self.all_slash_command_items();
        let slash_candidates: Vec<input::SlashCommandCandidate<'_>> = slash_items
            .iter()
            .map(|item| input::SlashCommandCandidate {
                name: item.name.as_str(),
                takes_args: item.takes_args,
            })
            .collect();
        if let Some(entry) = self.entries.get(self.selected)
            && entry.viewed_agent_id.is_some()
        {
            return;
        }
        let workspace_root = self.entries.get(self.selected).map_or_else(
            || self.options.workspace.clone(),
            |entry| {
                entry.session.as_ref().and_then(|session| {
                    session
                        .effective_definition()
                        .unwrap_or_else(|| session.definition())
                        .workspace_root
                })
            },
        );
        let effort_choices = self
            .entries
            .get(self.selected)
            .and_then(|entry| entry.session.as_ref())
            .map(|session| {
                let mut choices = Vec::with_capacity(7);
                choices.push("off".to_owned());
                choices.extend(session.enabled_reasoning_efforts());
                choices.push("default".to_owned());
                choices
            })
            .unwrap_or_default();
        let ctx = input::CompletionContext {
            workspace_root: workspace_root.as_deref(),
            profile_names: &candidates,
            slash_commands: &slash_candidates,
            agent_candidates: &agent_candidates,
            resume_ids: &resume_ids,
            effort_choices: &effort_choices,
        };
        if let Some(entry) = self.entries.get_mut(self.selected) {
            let result = input::complete_editor(&mut entry.editor, &ctx);
            if matches!(result, input::CompleteResult::Modified { .. }) {
                entry.reset_history_cursor();
            }
            apply_completion_result(&mut entry.notice, result);
            return;
        }
        let result = input::complete_editor(&mut self.scratch_editor, &ctx);
        apply_completion_result(&mut self.notice, result);
    }
}
