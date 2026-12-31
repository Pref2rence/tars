use super::super::entry::Entry;
use super::super::managed::ManagedSession;
use super::super::saving;
use super::super::types::{
    ApplicationError, Lifecycle, RewindMode, RewindOutcome, RewindPoint, SaveStatus,
    WorkspaceDiffReport, WorkspaceDiffSource,
};
use super::capture::{
    CollapsedFilePlan, collapse_checkpoint_files, sha256_hex, validate_conversation_rewind,
};
use super::git_diff::{MAX_UNTRACKED_FILE_BYTES, git_worktree_diff, synthesize_checkpoint_diff};
use super::history::Prefix;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use tars_execution::session::SessionError;
use tars_store_sqlite::StoredCheckpoint;
use tars_tools::workspace::{FileVersion, Workspace, WorkspaceError};

fn rewind_point(cp: StoredCheckpoint, conversation_block_reason: Option<String>) -> RewindPoint {
    let mut files_changed: Vec<_> = cp.files.into_iter().map(|file| file.rel_path).collect();
    files_changed.sort();
    RewindPoint {
        checkpoint_id: cp.checkpoint_id,
        turn_seq: cp.turn_seq,
        prompt_preview: cp.prompt_preview,
        files_changed,
        can_rewind_conversation: conversation_block_reason.is_none(),
        conversation_block_reason,
        created_at_ms: cp.created_at_ms,
    }
}

struct RewindingGuard<'a> {
    entry: &'a Entry,
}

impl Drop for RewindingGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.entry.lock();
        state.rewinding = false;
        self.entry.changed();
    }
}

impl ManagedSession {
    /// Collect a read-only workspace diff report (`/diff`).
    ///
    /// When `workspace_root` is unset, returns [`WorkspaceDiffSource::Empty`] with an explanatory
    /// notice. When `workspace_root` is inside a Git worktree, runs bounded `git diff` plus
    /// untracked file inspection; otherwise falls back to synthesizing unified diffs from the
    /// session's recorded file checkpoints against current disk contents.
    pub async fn workspace_diff(&self) -> Result<WorkspaceDiffReport, ApplicationError> {
        let (
            workspace_root,
            prefix,
            mut checkpoints,
            pending_checkpoints,
            transient_blobs,
            store,
            session_id,
            max_read_bytes,
        ) = {
            let state = self.entry.lock();
            match state.lifecycle {
                Lifecycle::Closed => return Err(ApplicationError::Closed),
                Lifecycle::Closing => return Err(ApplicationError::Closing),
                Lifecycle::Faulted => {
                    return Err(state
                        .fault
                        .clone()
                        .or_else(|| state.error.clone())
                        .unwrap_or_else(|| {
                            ApplicationError::Faulted("session is faulted".into())
                        }));
                }
                Lifecycle::Failed => {
                    return Err(state
                        .error
                        .clone()
                        .unwrap_or(ApplicationError::InstanceGone));
                }
                Lifecycle::Opening | Lifecycle::InitializationBlocked => {
                    return Err(ApplicationError::Saving);
                }
                Lifecycle::Open => {}
            }
            let definition = state
                .definition
                .as_ref()
                .ok_or(ApplicationError::InstanceGone)?;
            let max_edit = definition
                .write_limits
                .unwrap_or_default()
                .max_edit_file_bytes;
            let max_read = max_edit.max(MAX_UNTRACKED_FILE_BYTES);
            (
                definition.workspace_root.clone(),
                Prefix::snapshot(self, &state)?,
                state.checkpoints.clone(),
                state.pending_checkpoints.clone(),
                state.transient_checkpoint_blobs.clone(),
                self.entry.store.clone(),
                self.entry.target.conversation_id.as_str().to_owned(),
                max_read,
            )
        };

        let Some(root) = workspace_root else {
            return Ok(WorkspaceDiffReport {
                source: WorkspaceDiffSource::Empty,
                files: Vec::new(),
                truncated: false,
                notice: Some("No workspace_root is configured for this session.".to_owned()),
            });
        };

        if let Some(git_report) = git_worktree_diff(&root, &self.entry.io).await? {
            return Ok(git_report);
        }

        if let Some(prefix) = prefix {
            let mut history =
                saving::io_semaphore(&self.entry.io, move || prefix.load(None)).await?;
            history.append(&mut checkpoints);
            checkpoints = history;
        }
        let mut collapsed =
            collapse_checkpoint_files(&checkpoints, &pending_checkpoints, &transient_blobs);
        if collapsed.is_empty() {
            return Ok(WorkspaceDiffReport {
                source: WorkspaceDiffSource::Empty,
                files: Vec::new(),
                truncated: false,
                notice: Some(
                    "Not a Git repository and no write_file/edit_file checkpoints recorded in this session (run_command side effects are not tracked by checkpoints)."
                        .to_owned(),
                ),
            });
        }

        let missing_blob_ids: Vec<String> = collapsed
            .values()
            .filter(|plan| plan.existed && plan.pre_bytes.is_none())
            .filter_map(|plan| plan.pre_blob_id.clone())
            .collect();
        if !missing_blob_ids.is_empty()
            && let Some(store) = store.clone()
        {
            let sid = session_id.clone();
            let blobs = saving::io_semaphore(&self.entry.io, move || {
                store.read_checkpoint_blobs(&sid, &sid, &missing_blob_ids)
            })
            .await?;
            let blob_map: HashMap<String, Vec<u8>> = blobs.into_iter().collect();
            for plan in collapsed.values_mut() {
                if plan.existed
                    && plan.pre_bytes.is_none()
                    && let Some(blob_id) = &plan.pre_blob_id
                    && let Some(bytes) = blob_map.get(blob_id)
                {
                    plan.pre_bytes = Some(bytes.clone());
                }
            }
        }

        saving::io_semaphore(&self.entry.io, move || {
            synthesize_checkpoint_diff(&root, &collapsed, max_read_bytes)
        })
        .await
    }

    /// List turn checkpoints in this open session newest-first without mutating state.
    pub async fn list_rewind_points(&self) -> Result<Vec<RewindPoint>, ApplicationError> {
        Ok(self.rewind_window(0, None).await?.0)
    }

    /// Newest-first window and whether older checkpoints remain.
    pub async fn rewind_page(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<RewindPoint>, bool), ApplicationError> {
        self.rewind_window(offset, Some(limit)).await
    }

    async fn rewind_window(
        &self,
        offset: usize,
        limit: Option<usize>,
    ) -> Result<(Vec<RewindPoint>, bool), ApplicationError> {
        let (end, prefix, live) = {
            let state = self.entry.lock();
            match state.lifecycle {
                Lifecycle::Closed => return Err(ApplicationError::Closed),
                Lifecycle::Closing => return Err(ApplicationError::Closing),
                Lifecycle::Faulted => {
                    return Err(state
                        .fault
                        .clone()
                        .or_else(|| state.error.clone())
                        .unwrap_or_else(|| {
                            ApplicationError::Faulted("session is faulted".into())
                        }));
                }
                Lifecycle::Failed => {
                    return Err(state
                        .error
                        .clone()
                        .unwrap_or(ApplicationError::InstanceGone));
                }
                Lifecycle::Opening | Lifecycle::InitializationBlocked => {
                    return Err(ApplicationError::Saving);
                }
                Lifecycle::Open => {}
            }

            (
                state.checkpoint_prefix_end,
                Prefix::snapshot(self, &state)?,
                state.checkpoints.len(),
            )
        };
        // The suffix includes saved and unsaved turns since open. Read only
        // the part of the page that precedes it from the persisted prefix.
        let hi = live.saturating_sub(offset);
        let lo = hi.saturating_sub(limit.unwrap_or(usize::MAX));
        let (mut checkpoints, more) = match prefix {
            None => (Vec::new(), lo > 0),
            Some(_) if limit.is_some_and(|size| size <= hi) => (Vec::new(), true),
            Some(prefix) => {
                saving::io_semaphore(&self.entry.io, move || match limit {
                    Some(size) => prefix.page(offset.saturating_sub(live), size - hi),
                    None => Ok((prefix.load(None)?, false)),
                })
                .await?
            }
        };
        let state = self.entry.lock();
        if state.lifecycle != Lifecycle::Open
            || state.checkpoint_prefix_end != end
            || state.checkpoints.len() != live
        {
            return Err(ApplicationError::StaleMaterial);
        }
        checkpoints.extend_from_slice(&state.checkpoints[lo..hi]);
        let newest_first = checkpoints.into_iter().rev();
        if self.entry.root_active_work().is_some() {
            return Ok((
                newest_first
                    .map(|cp| {
                        rewind_point(cp, Some("session is busy with an active turn".to_owned()))
                    })
                    .collect(),
                more,
            ));
        }

        self.entry
            .with_root_unit_mut(|unit| {
                if unit.engine.is_none() {
                    return Err(ApplicationError::InstanceGone);
                }
                let history = unit.history_entries();
                Ok((
                    unit.with_context(|context| {
                        newest_first
                            .map(|cp| {
                                let reason =
                                    validate_conversation_rewind(&cp, context, &history).err();
                                rewind_point(cp, reason)
                            })
                            .collect()
                    })?,
                    more,
                ))
            })
            .ok_or(ApplicationError::InstanceGone)?
    }

    /// Safely rewind workspace files and/or conversation Context to before `checkpoint_id`.
    ///
    /// Rejects busy, closing, closed, saving, or `SaveBlocked` states. Checks conversation
    /// invariants before touching any file in [`RewindMode::Both`], detects manual external edits
    /// when `force == false` (`ApplicationError::RewindConflict`), restores/unlinks via pinned
    /// [`Workspace`] handles, clears `WorkspaceTools::observations`, and prunes downstream
    /// checkpoints on conversation rewind.
    pub async fn rewind(
        &self,
        checkpoint_id: &str,
        mode: RewindMode,
        force: bool,
    ) -> Result<RewindOutcome, ApplicationError> {
        // Reserve the mutation before releasing the state lock for SQLite.
        let (base_version, prefix) = {
            let mut state = self.entry.lock();
            self.entry.new_mutation(&state)?;
            let prefix = if state
                .checkpoints
                .iter()
                .any(|cp| cp.checkpoint_id == checkpoint_id)
            {
                None
            } else {
                Prefix::snapshot(self, &state)?
            };
            state.rewinding = true;
            self.entry.changed();
            (self.entry.version(&state), prefix)
        };
        let _guard = RewindingGuard { entry: &self.entry };
        let history = if let Some(prefix) = prefix {
            let id = checkpoint_id.to_owned();
            saving::io_semaphore(&self.entry.io, move || prefix.load(Some(&id))).await?
        } else {
            Vec::new()
        };
        let (
            target_cp,
            range_cps,
            pending_checkpoints,
            transient_blobs,
            truncated_blocks,
            blocks_removed,
            workspace_root,
            workspace_tools,
            store,
            writer,
            persistent,
            session_id,
            max_read_bytes,
        ) = {
            let state = self.entry.lock();
            if state.lifecycle != Lifecycle::Open
                || state.closing.is_some()
                || self.entry.version(&state) != base_version
            {
                return Err(ApplicationError::StaleMaterial);
            }
            let range_cps: Vec<_> = history
                .into_iter()
                .chain(state.checkpoints.iter().cloned())
                .skip_while(|cp| cp.checkpoint_id != checkpoint_id)
                .collect();
            let Some(target_cp) = range_cps.first().cloned() else {
                return Err(ApplicationError::RewindBlocked(format!(
                    "checkpoint '{checkpoint_id}' not found"
                )));
            };
            let pending_checkpoints = state.pending_checkpoints.clone();
            let transient_blobs = state.transient_checkpoint_blobs.clone();
            let definition = state
                .definition
                .as_ref()
                .ok_or(ApplicationError::InstanceGone)?
                .clone();
            let max_edit = definition
                .write_limits
                .unwrap_or_default()
                .max_edit_file_bytes;
            let (workspace_tools, truncated_blocks, blocks_removed) = self
                .entry
                .with_root_unit_mut(|unit| {
                    if unit.engine.is_none() {
                        return Err(ApplicationError::InstanceGone);
                    }
                    let history = unit.history_entries();
                    let workspace_tools = unit.resources.as_ref().and_then(|r| r.workspace_tools());
                    let (truncated_blocks, blocks_removed) =
                        if matches!(mode, RewindMode::ConversationOnly | RewindMode::Both) {
                            let (cut_index, blocks_removed, prefix) =
                                unit.with_context(|context| {
                                    let cut_index =
                                        validate_conversation_rewind(&target_cp, context, &history)
                                            .map_err(ApplicationError::RewindBlocked)?;
                                    let blocks_removed =
                                        context.blocks().len().saturating_sub(cut_index);
                                    let prefix = context.blocks()[..cut_index].to_vec();
                                    Ok::<_, ApplicationError>((cut_index, blocks_removed, prefix))
                                })??;
                            let _ = cut_index;
                            (Some(prefix), blocks_removed)
                        } else {
                            (None, 0)
                        };
                    Ok::<_, ApplicationError>((workspace_tools, truncated_blocks, blocks_removed))
                })
                .ok_or(ApplicationError::InstanceGone)??;
            (
                target_cp,
                range_cps,
                pending_checkpoints,
                transient_blobs,
                truncated_blocks,
                blocks_removed,
                definition.workspace_root,
                workspace_tools,
                self.entry.store.clone(),
                state.writer.clone(),
                state.persistent,
                self.entry.target.conversation_id.as_str().to_owned(),
                max_edit.max(MAX_UNTRACKED_FILE_BYTES),
            )
        };
        let (restored_files, removed_files) =
            if matches!(mode, RewindMode::FilesOnly | RewindMode::Both) {
                let mut collapsed =
                    collapse_checkpoint_files(&range_cps, &pending_checkpoints, &transient_blobs);
                if collapsed.is_empty() {
                    if let Some(wt) = &workspace_tools {
                        wt.clear_observations();
                    }
                    (Vec::new(), Vec::new())
                } else {
                    let Some(root) = workspace_root else {
                        return Err(ApplicationError::RewindBlocked(
                            "session has no workspace_root for file rewind".to_owned(),
                        ));
                    };
                    let missing_blob_ids: Vec<String> = collapsed
                        .values()
                        .filter(|plan| plan.existed && plan.pre_bytes.is_none())
                        .filter_map(|plan| plan.pre_blob_id.clone())
                        .collect();
                    if !missing_blob_ids.is_empty() {
                        let Some(store) = store.clone() else {
                            return Err(ApplicationError::RewindBlocked(
                                "checkpoint pre-write blobs are unavailable without a session store"
                                    .to_owned(),
                            ));
                        };
                        let sid = session_id.clone();
                        let blobs = saving::io_semaphore(&self.entry.io, move || {
                            store.read_checkpoint_blobs(&sid, &sid, &missing_blob_ids)
                        })
                        .await?;
                        let blob_map: HashMap<String, Vec<u8>> = blobs.into_iter().collect();
                        for (rel_path, plan) in &mut collapsed {
                            if plan.existed && plan.pre_bytes.is_none() {
                                let Some(blob_id) = &plan.pre_blob_id else {
                                    return Err(ApplicationError::RewindBlocked(format!(
                                        "missing checkpoint blob reference for '{rel_path}'"
                                    )));
                                };
                                let Some(bytes) = blob_map.get(blob_id) else {
                                    return Err(ApplicationError::RewindBlocked(format!(
                                        "missing checkpoint blob '{blob_id}' for '{rel_path}'"
                                    )));
                                };
                                plan.pre_bytes = Some(bytes.clone());
                            }
                        }
                    }
                    for (rel_path, plan) in &collapsed {
                        if plan.existed {
                            let bytes = plan.pre_bytes.as_deref().ok_or_else(|| {
                                ApplicationError::RewindBlocked(format!(
                                    "missing checkpoint pre-image for '{rel_path}'"
                                ))
                            })?;
                            if plan.pre_sha256.as_deref() != Some(sha256_hex(bytes).as_str()) {
                                return Err(ApplicationError::RewindBlocked(format!(
                                    "invalid checkpoint pre-image for '{rel_path}'"
                                )));
                            }
                        }
                    }

                    // Re-verify session remained untouched before applying disk mutations.
                    {
                        let state = self.entry.lock();
                        if state.lifecycle != Lifecycle::Open || state.closing.is_some() {
                            return Err(if state.lifecycle == Lifecycle::Closed {
                                ApplicationError::Closed
                            } else {
                                ApplicationError::Closing
                            });
                        }
                        if self.entry.version(&state) != base_version {
                            return Err(ApplicationError::StaleMaterial);
                        }
                    }

                    let wt_for_io = workspace_tools.clone();
                    let (restored, removed) = saving::io_semaphore(&self.entry.io, move || {
                        apply_file_rewind(
                            &root,
                            wt_for_io.as_deref(),
                            &collapsed,
                            force,
                            max_read_bytes,
                        )
                    })
                    .await?;
                    if let Some(wt) = &workspace_tools {
                        wt.clear_observations();
                    }
                    (restored, removed)
                }
            } else {
                (Vec::new(), Vec::new())
            };

        if let Some(prefix_blocks) = truncated_blocks {
            {
                let mut state = self.entry.lock();
                if state.lifecycle != Lifecycle::Open || state.closing.is_some() {
                    return Err(if state.lifecycle == Lifecycle::Closed {
                        ApplicationError::Closed
                    } else {
                        ApplicationError::Closing
                    });
                }
                if self.entry.version(&state) != base_version {
                    return Err(ApplicationError::StaleMaterial);
                }
                if let Some(fault) = &state.fault {
                    return Err(fault.clone());
                }
                if matches!(state.save, SaveStatus::SaveBlocked { .. }) {
                    return Err(ApplicationError::SaveBlocked(match &state.save {
                        SaveStatus::SaveBlocked { error, .. } => error.clone(),
                        _ => unreachable!(),
                    }));
                }
                let mut candidate = self
                    .entry
                    .with_root_unit_mut(|unit| {
                        if unit.engine.is_none() {
                            return Err(ApplicationError::InstanceGone);
                        }
                        if let Some(resources) = &unit.resources {
                            resources.reset_prompt_usage();
                        }
                        let context = unit.with_context(|context| {
                            self.entry.cloned_snapshot();
                            context.clone()
                        })?;
                        Ok::<_, ApplicationError>(context)
                    })
                    .ok_or(ApplicationError::InstanceGone)??;
                let len = candidate.blocks().len();
                candidate
                    .edit()
                    .replace(0..len, prefix_blocks)
                    .commit()
                    .map_err(|failure| SessionError::ContextEdit(failure.reason))?;
                self.commit_materials(&mut state, candidate)?;
            }

            let mut prefix_end = self.entry.lock().checkpoint_prefix_end;
            if persistent {
                self.wait_saved().await?;
                let _writer_guard = self.entry.writer_gate.lock().await;
                if let Some(writer) = writer {
                    let sid = session_id.clone();
                    let prune_from = target_cp.turn_seq;
                    let latest = saving::io_semaphore(&self.entry.io, move || {
                        writer.prune_checkpoints_from_turn(&sid, prune_from)
                    })
                    .await?;
                    prefix_end = prefix_end.min(latest);
                }
            }
            let mut state = self.entry.lock();
            state.checkpoint_prefix_end = prefix_end;
            state
                .checkpoints
                .retain(|cp| cp.turn_seq < target_cp.turn_seq);
            if !state.transient_checkpoint_blobs.is_empty() {
                let live_blobs: HashSet<String> = state
                    .checkpoints
                    .iter()
                    .flat_map(|cp| cp.files.iter())
                    .filter_map(|file| file.pre_blob_id.clone())
                    .collect();
                state
                    .transient_checkpoint_blobs
                    .retain(|blob_id, _| live_blobs.contains(blob_id));
            }
        }

        Ok(RewindOutcome {
            checkpoint_id: target_cp.checkpoint_id,
            mode,
            restored_files,
            removed_files,
            blocks_removed,
        })
    }
}

#[cfg(any(unix, windows))]
fn apply_file_rewind(
    workspace_root: &Path,
    workspace_tools: Option<&tars_tools::WorkspaceTools>,
    collapsed: &BTreeMap<String, CollapsedFilePlan>,
    force: bool,
    max_read_bytes: usize,
) -> Result<(Vec<String>, Vec<String>), ApplicationError> {
    let opened;
    let ws: &Workspace = match workspace_tools {
        Some(wt) => wt.workspace(),
        None => {
            opened = Workspace::open(workspace_root)?;
            &opened
        }
    };

    let mut expected_versions: HashMap<&str, Option<FileVersion>> =
        HashMap::with_capacity(collapsed.len());
    let mut conflicts = Vec::new();

    for (rel_path, plan) in collapsed {
        let current = ws.read_file_bytes_and_mode(rel_path, max_read_bytes)?;
        match current {
            Some((bytes, _mode, version)) => {
                if !force {
                    let cur_sha = sha256_hex(&bytes);
                    if plan.latest_post_sha256.as_deref() != Some(cur_sha.as_str()) {
                        conflicts.push(rel_path.clone());
                    }
                }
                expected_versions.insert(rel_path.as_str(), Some(version));
            }
            None => {
                if !force && plan.latest_post_sha256.is_some() {
                    conflicts.push(rel_path.clone());
                }
                expected_versions.insert(rel_path.as_str(), None);
            }
        }
    }

    if !conflicts.is_empty() {
        return Err(ApplicationError::RewindConflict(conflicts));
    }

    let mut restored_files = Vec::new();
    let mut removed_files = Vec::new();

    for (rel_path, plan) in collapsed {
        if plan.existed {
            let pre_bytes = plan.pre_bytes.as_deref().ok_or_else(|| {
                ApplicationError::RewindBlocked(format!(
                    "missing checkpoint pre-image for '{rel_path}'"
                ))
            })?;
            let components = Workspace::components(rel_path)?;
            let Some((file_name, parent_components)) = components.split_last() else {
                return Err(WorkspaceError::InvalidPath.into());
            };
            let parent_dir = ws.ensure_parent_directory(parent_components)?;
            let expected = if force {
                None
            } else {
                expected_versions.get(rel_path.as_str()).copied().flatten()
            };
            let mode = Some(plan.file_mode.unwrap_or(0o644));
            ws.atomic_write(&parent_dir, file_name, pre_bytes, mode, expected, || {
                Ok::<(), ()>(())
            })
            .map_err(|err| match err {
                tars_tools::workspace::AtomicWriteError::TargetChanged
                | tars_tools::workspace::AtomicWriteError::AlreadyExists => {
                    ApplicationError::RewindConflict(vec![rel_path.clone()])
                }
                tars_tools::workspace::AtomicWriteError::Workspace(ws_err) => {
                    ApplicationError::Workspace(Arc::new(ws_err))
                }
                tars_tools::workspace::AtomicWriteError::CancelledOrTimedOut(()) => {
                    ApplicationError::RewindBlocked("file rewind cancelled".to_owned())
                }
            })?;
            restored_files.push(rel_path.clone());
        } else {
            match ws.unlink_relative_file(rel_path) {
                Ok(()) => removed_files.push(rel_path.clone()),
                Err(WorkspaceError::Io(err))
                    if err.kind() == std::io::ErrorKind::NotFound && force => {}
                Err(WorkspaceError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                    return Err(ApplicationError::RewindConflict(vec![rel_path.clone()]));
                }
                Err(err) => return Err(err.into()),
            }
        }
    }

    Ok((restored_files, removed_files))
}

#[cfg(not(any(unix, windows)))]
fn apply_file_rewind(
    _workspace_root: &Path,
    _workspace_tools: Option<&tars_tools::WorkspaceTools>,
    _collapsed: &BTreeMap<String, CollapsedFilePlan>,
    _force: bool,
    _max_read_bytes: usize,
) -> Result<(Vec<String>, Vec<String>), ApplicationError> {
    Err(ApplicationError::RewindBlocked(
        "file rewind requires handle-relative workspace access".to_owned(),
    ))
}
