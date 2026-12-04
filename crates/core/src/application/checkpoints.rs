//! Turn checkpoint capture, workspace `/diff` aggregation, and safe `/rewind`.

use super::entry::{CheckpointFileRecord, CheckpointRecord, Entry, PendingTurnAnchor, State};
use super::managed::ManagedSession;
use super::saving;
use super::types::{
    ApplicationError, Lifecycle, RewindMode, RewindOutcome, RewindPoint, SaveStatus,
    WorkspaceDiffFile, WorkspaceDiffReport, WorkspaceDiffSource, WorkspaceDiffStatus,
};
use crate::compact::HistoryRecordEntry;
use crate::session::{SessionError, WorkRef};
use crate::store::{NewCheckpointCommit, StoredCheckpoint, StoredCheckpointFile};
use crate::tools::{StagedCheckpointFile, compute_diff};
use crate::workspace::{FileVersion, Workspace, WorkspaceError};
use causa::kernel::{BlockContent, BlockId, ContentPart, Context, ContextBlock};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;

const MAX_PROMPT_PREVIEW_CHARS: usize = 80;
const GIT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_DIFF_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_GIT_DIFF_BYTES: usize = 512 * 1024;
const MAX_GIT_LIST_BYTES: usize = 256 * 1024;
const MAX_DIFF_FILES: usize = 100;
const MAX_FILE_DIFF_BYTES: usize = 64 * 1024;
const MAX_UNTRACKED_FILE_BYTES: usize = 256 * 1024;

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub(crate) fn sanitize_prompt_preview(blocks: &[ContextBlock]) -> String {
    let mut first_text: Option<&str> = None;
    let mut has_media = false;
    for block in blocks {
        if let BlockContent::Message { parts, .. } = block.content() {
            for part in parts {
                match part {
                    ContentPart::Text(text)
                        if first_text.is_none() && !text.0.trim().is_empty() =>
                    {
                        first_text = Some(text.0.as_str());
                    }
                    ContentPart::Media(_) => has_media = true,
                    _ => {}
                }
            }
        }
    }
    let raw = match first_text {
        Some(text) => text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("[turn]"),
        None if has_media => "[image]",
        None => "[turn]",
    };
    let cleaned: String = raw.chars().filter(|ch| !ch.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "[turn]".to_owned();
    }
    if trimmed.chars().count() <= MAX_PROMPT_PREVIEW_CHARS {
        return trimmed.to_owned();
    }
    let mut truncated: String = trimmed.chars().take(MAX_PROMPT_PREVIEW_CHARS - 1).collect();
    truncated.push('…');
    truncated
}

pub(crate) fn load_checkpoints_from_stored(stored: Vec<StoredCheckpoint>) -> Vec<CheckpointRecord> {
    let mut records: Vec<CheckpointRecord> = stored
        .into_iter()
        .map(|cp| CheckpointRecord {
            checkpoint_id: cp.checkpoint_id,
            turn_seq: cp.turn_seq,
            work_id: cp.work_id,
            prompt_preview: cp.prompt_preview,
            anchor_block_id: cp.anchor_block_id,
            context_block_count: cp.context_block_count,
            history_record_count: cp.history_record_count,
            last_history_record_id: cp.last_history_record_id,
            created_at_ms: cp.created_at_ms,
            files: cp
                .files
                .into_iter()
                .map(|file| CheckpointFileRecord {
                    rel_path: file.rel_path,
                    existed: file.existed,
                    file_mode: file.file_mode,
                    pre_sha256: file.pre_sha256,
                    post_sha256: file.post_sha256,
                    pre_blob_id: file.pre_blob_id,
                    pre_bytes: None,
                    size_bytes: file.size_bytes,
                })
                .collect(),
        })
        .collect();
    records.sort_by(|a, b| {
        a.turn_seq
            .cmp(&b.turn_seq)
            .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
    });
    records
}

pub(crate) fn finalize_turn_checkpoint(
    entry: &Entry,
    state: &mut State,
    work: &WorkRef,
    mut staged_files: Vec<StagedCheckpointFile>,
) {
    let Some(anchor) = state.pending_turn_anchor.take() else {
        return;
    };
    if anchor.work != *work {
        return;
    }
    staged_files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let checkpoint_id = uuid::Uuid::now_v7().to_string();
    let created_at_ms = crate::time::current_time_ms();
    let session_id = entry.target.conversation_id.as_str().to_owned();
    let persistent = state.persistent;

    let mut memory_files = Vec::with_capacity(staged_files.len());
    let mut stored_files = Vec::with_capacity(staged_files.len());
    let mut blobs = Vec::new();

    for file in staged_files {
        let size_bytes = u64::try_from(file.size_bytes).unwrap_or(u64::MAX);
        if persistent {
            let pre_blob_id = if file.existed {
                let blob_id = uuid::Uuid::now_v7().to_string();
                if let Some(bytes) = file.original_bytes {
                    blobs.push((blob_id.clone(), bytes));
                }
                Some(blob_id)
            } else {
                None
            };
            stored_files.push(StoredCheckpointFile {
                rel_path: file.rel_path.clone(),
                existed: file.existed,
                file_mode: file.file_mode,
                pre_sha256: file.pre_sha256.clone(),
                post_sha256: Some(file.post_sha256.clone()),
                pre_blob_id: pre_blob_id.clone(),
                size_bytes,
            });
            memory_files.push(CheckpointFileRecord {
                rel_path: file.rel_path,
                existed: file.existed,
                file_mode: file.file_mode,
                pre_sha256: file.pre_sha256,
                post_sha256: Some(file.post_sha256),
                pre_blob_id,
                pre_bytes: None,
                size_bytes,
            });
        } else {
            memory_files.push(CheckpointFileRecord {
                rel_path: file.rel_path,
                existed: file.existed,
                file_mode: file.file_mode,
                pre_sha256: file.pre_sha256,
                post_sha256: Some(file.post_sha256),
                pre_blob_id: None,
                pre_bytes: file.original_bytes,
                size_bytes,
            });
        }
    }

    let record = CheckpointRecord {
        checkpoint_id: checkpoint_id.clone(),
        turn_seq: anchor.turn_seq,
        work_id: Some(work.turn_id.0.clone()),
        prompt_preview: anchor.prompt_preview.clone(),
        anchor_block_id: anchor.anchor_block_id.clone(),
        context_block_count: anchor.context_block_count,
        history_record_count: anchor.history_record_count,
        last_history_record_id: anchor.last_history_record_id.clone(),
        created_at_ms,
        files: memory_files,
    };
    state.checkpoints.push(record);

    if persistent {
        state.pending_checkpoints.push(NewCheckpointCommit {
            checkpoint: StoredCheckpoint {
                checkpoint_id,
                session_id: session_id.clone(),
                agent_id: session_id,
                turn_seq: anchor.turn_seq,
                work_id: Some(work.turn_id.0.clone()),
                prompt_preview: anchor.prompt_preview,
                anchor_block_id: anchor.anchor_block_id,
                context_block_count: anchor.context_block_count,
                history_record_count: anchor.history_record_count,
                last_history_record_id: anchor.last_history_record_id,
                created_at_ms,
                files: stored_files,
            },
            blobs,
        });
    }
}

pub(crate) fn build_pending_anchor(
    work: WorkRef,
    turn_seq: u64,
    request_blocks: &[ContextBlock],
    prelude_updates: &[ContextBlock],
    pre_block_count: usize,
    history: &[HistoryRecordEntry],
) -> PendingTurnAnchor {
    let anchor_block_id = prelude_updates
        .first()
        .or_else(|| request_blocks.first())
        .map(|block| block.id().0.to_string())
        .unwrap_or_default();
    PendingTurnAnchor {
        work,
        turn_seq,
        prompt_preview: sanitize_prompt_preview(request_blocks),
        anchor_block_id,
        context_block_count: pre_block_count,
        history_record_count: history.len(),
        last_history_record_id: history.last().map(|entry| entry.record_id.clone()),
    }
}

fn has_unpaired_tool_call(prefix: &[ContextBlock]) -> bool {
    let mut calls: HashSet<BlockId> = HashSet::new();
    for block in prefix {
        match block.content() {
            BlockContent::ToolCall(_) => {
                calls.insert(block.id());
            }
            BlockContent::ToolResult(result) => {
                calls.remove(&result.call_block_id);
            }
            BlockContent::Message { .. } | BlockContent::ToolChange(_) => {}
        }
    }
    !calls.is_empty()
}

fn validate_conversation_rewind(
    cp: &CheckpointRecord,
    context: &Context,
    history: &[HistoryRecordEntry],
) -> Result<usize, String> {
    if history.len() != cp.history_record_count
        || history.last().map(|entry| entry.record_id.as_str())
            != cp.last_history_record_id.as_deref()
    {
        return Err("conversation crossed a compaction boundary; use FilesOnly rewind".to_owned());
    }
    let blocks = context.blocks();
    let cut_index = cp.context_block_count;
    if cut_index >= blocks.len() || blocks[cut_index].id().0.to_string() != cp.anchor_block_id {
        return Err(
            "conversation anchor no longer matches Context boundary; use FilesOnly rewind"
                .to_owned(),
        );
    }
    if has_unpaired_tool_call(&blocks[..cut_index]) {
        return Err(
            "conversation prefix has an unpaired tool call before target turn; use FilesOnly rewind"
                .to_owned(),
        );
    }
    Ok(cut_index)
}

#[derive(Clone)]
struct CollapsedFilePlan {
    existed: bool,
    file_mode: Option<u32>,
    pre_sha256: Option<String>,
    pre_blob_id: Option<String>,
    pre_bytes: Option<Vec<u8>>,
    latest_post_sha256: Option<String>,
}

fn collapse_checkpoint_files(
    checkpoints: &[CheckpointRecord],
    pending_checkpoints: &[NewCheckpointCommit],
) -> BTreeMap<String, CollapsedFilePlan> {
    let mut pending_blobs: HashMap<&str, &[u8]> = HashMap::new();
    for pending in pending_checkpoints {
        for (blob_id, bytes) in &pending.blobs {
            pending_blobs.insert(blob_id.as_str(), bytes.as_slice());
        }
    }

    let mut collapsed: BTreeMap<String, CollapsedFilePlan> = BTreeMap::new();
    for cp in checkpoints {
        for file in &cp.files {
            if let Some(existing) = collapsed.get_mut(&file.rel_path) {
                existing.latest_post_sha256 = file.post_sha256.clone();
            } else {
                let pre_bytes = file.pre_bytes.clone().or_else(|| {
                    file.pre_blob_id
                        .as_deref()
                        .and_then(|id| pending_blobs.get(id).map(|b| (*b).to_vec()))
                });
                collapsed.insert(
                    file.rel_path.clone(),
                    CollapsedFilePlan {
                        existed: file.existed,
                        file_mode: file.file_mode,
                        pre_sha256: file.pre_sha256.clone(),
                        pre_blob_id: file.pre_blob_id.clone(),
                        pre_bytes,
                        latest_post_sha256: file.post_sha256.clone(),
                    },
                );
            }
        }
    }
    collapsed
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
        let (workspace_root, checkpoints, pending_checkpoints, store, session_id, max_read_bytes) = {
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
                state.checkpoints.clone(),
                state.pending_checkpoints.clone(),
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

        let mut collapsed = collapse_checkpoint_files(&checkpoints, &pending_checkpoints);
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
    pub fn list_rewind_points(&self) -> Result<Vec<RewindPoint>, ApplicationError> {
        let mut state = self.entry.lock();
        match state.lifecycle {
            Lifecycle::Closed => return Err(ApplicationError::Closed),
            Lifecycle::Closing => return Err(ApplicationError::Closing),
            Lifecycle::Faulted => {
                return Err(state
                    .fault
                    .clone()
                    .or_else(|| state.error.clone())
                    .unwrap_or_else(|| ApplicationError::Faulted("session is faulted".into())));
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

        let checkpoints = state.checkpoints.clone();
        if state.active.is_some() {
            return Ok(checkpoints
                .iter()
                .rev()
                .map(|cp| {
                    let mut files_changed: Vec<String> =
                        cp.files.iter().map(|f| f.rel_path.clone()).collect();
                    files_changed.sort();
                    RewindPoint {
                        checkpoint_id: cp.checkpoint_id.clone(),
                        turn_seq: cp.turn_seq,
                        prompt_preview: cp.prompt_preview.clone(),
                        files_changed,
                        can_rewind_conversation: false,
                        conversation_block_reason: Some(
                            "session is busy with an active turn".to_owned(),
                        ),
                        created_at_ms: cp.created_at_ms,
                    }
                })
                .collect());
        }

        let owner = state.owner.as_mut().ok_or(ApplicationError::InstanceGone)?;
        let history = owner.history_entries();
        let points = owner.with_context(|context| {
            checkpoints
                .iter()
                .rev()
                .map(|cp| {
                    let mut files_changed: Vec<String> =
                        cp.files.iter().map(|f| f.rel_path.clone()).collect();
                    files_changed.sort();
                    let (can_rewind_conversation, conversation_block_reason) =
                        match validate_conversation_rewind(cp, context, &history) {
                            Ok(_) => (true, None),
                            Err(reason) => (false, Some(reason)),
                        };
                    RewindPoint {
                        checkpoint_id: cp.checkpoint_id.clone(),
                        turn_seq: cp.turn_seq,
                        prompt_preview: cp.prompt_preview.clone(),
                        files_changed,
                        can_rewind_conversation,
                        conversation_block_reason,
                        created_at_ms: cp.created_at_ms,
                    }
                })
                .collect::<Vec<_>>()
        })?;
        Ok(points)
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
        let (
            base_version,
            target_cp,
            range_cps,
            pending_checkpoints,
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
            let mut state = self.entry.lock();
            self.entry.new_mutation(&state)?;
            let Some(target_idx) = state
                .checkpoints
                .iter()
                .position(|cp| cp.checkpoint_id == checkpoint_id)
            else {
                return Err(ApplicationError::RewindBlocked(format!(
                    "checkpoint '{checkpoint_id}' not found"
                )));
            };
            let base_version = self.entry.version(&state);
            let target_cp = state.checkpoints[target_idx].clone();
            let range_cps = state.checkpoints[target_idx..].to_vec();
            let pending_checkpoints = state.pending_checkpoints.clone();
            let definition = state
                .definition
                .as_ref()
                .ok_or(ApplicationError::InstanceGone)?
                .clone();
            let max_edit = definition
                .write_limits
                .unwrap_or_default()
                .max_edit_file_bytes;
            let owner = state.owner.as_mut().ok_or(ApplicationError::InstanceGone)?;
            let history = owner.history_entries();
            let workspace_tools = owner.workspace_tools();
            let (truncated_blocks, blocks_removed) =
                if matches!(mode, RewindMode::ConversationOnly | RewindMode::Both) {
                    let (cut_index, blocks_removed, prefix) = owner.with_context(|context| {
                        let cut_index = validate_conversation_rewind(&target_cp, context, &history)
                            .map_err(ApplicationError::RewindBlocked)?;
                        let blocks_removed = context.blocks().len().saturating_sub(cut_index);
                        let prefix = context.blocks()[..cut_index].to_vec();
                        Ok::<_, ApplicationError>((cut_index, blocks_removed, prefix))
                    })??;
                    let _ = cut_index;
                    (Some(prefix), blocks_removed)
                } else {
                    (None, 0)
                };
            state.rewinding = true;
            self.entry.changed();
            (
                base_version,
                target_cp,
                range_cps,
                pending_checkpoints,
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
        let _guard = RewindingGuard { entry: &self.entry };

        let (restored_files, removed_files) =
            if matches!(mode, RewindMode::FilesOnly | RewindMode::Both) {
                let mut collapsed = collapse_checkpoint_files(&range_cps, &pending_checkpoints);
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
                        if plan.existed && plan.pre_bytes.is_none() {
                            return Err(ApplicationError::RewindBlocked(format!(
                                "missing checkpoint pre-image for '{rel_path}'"
                            )));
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
                let mut candidate = state
                    .owner
                    .as_mut()
                    .ok_or(ApplicationError::InstanceGone)?
                    .with_context(|context| {
                        self.entry.cloned_snapshot();
                        context.clone()
                    })?;
                let len = candidate.blocks().len();
                candidate
                    .edit()
                    .replace(0..len, prefix_blocks)
                    .commit()
                    .map_err(|failure| SessionError::ContextEdit(failure.reason))?;
                if let Some(owner) = state.owner.as_ref() {
                    owner.reset_prompt_usage();
                }
                self.commit_materials(&mut state, candidate)?;
            }

            if persistent {
                self.wait_saved().await?;
                let _writer_guard = self.entry.writer_gate.lock().await;
                if let Some(writer) = writer {
                    let sid = session_id.clone();
                    let prune_from = target_cp.turn_seq;
                    saving::io_semaphore(&self.entry.io, move || {
                        writer.prune_checkpoints_from_turn(&sid, prune_from)
                    })
                    .await?;
                }
            }
            let mut state = self.entry.lock();
            state
                .checkpoints
                .retain(|cp| cp.turn_seq < target_cp.turn_seq);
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

#[cfg(unix)]
fn apply_file_rewind(
    workspace_root: &Path,
    workspace_tools: Option<&crate::tools::WorkspaceTools>,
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
                crate::workspace::AtomicWriteError::TargetChanged
                | crate::workspace::AtomicWriteError::AlreadyExists => {
                    ApplicationError::RewindConflict(vec![rel_path.clone()])
                }
                crate::workspace::AtomicWriteError::Workspace(ws_err) => {
                    ApplicationError::Workspace(Arc::new(ws_err))
                }
                crate::workspace::AtomicWriteError::CancelledOrTimedOut(()) => {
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

#[cfg(not(unix))]
fn apply_file_rewind(
    _workspace_root: &Path,
    _workspace_tools: Option<&crate::tools::WorkspaceTools>,
    _collapsed: &BTreeMap<String, CollapsedFilePlan>,
    _force: bool,
    _max_read_bytes: usize,
) -> Result<(Vec<String>, Vec<String>), ApplicationError> {
    Err(ApplicationError::RewindBlocked(
        "file rewind requires Unix handle-relative workspace access".to_owned(),
    ))
}

fn synthesize_checkpoint_diff(
    workspace_root: &Path,
    collapsed: &BTreeMap<String, CollapsedFilePlan>,
    max_read_bytes: usize,
) -> Result<WorkspaceDiffReport, ApplicationError> {
    #[cfg(unix)]
    let ws = Workspace::open(workspace_root)?;
    let mut files = Vec::new();
    let mut truncated = false;
    let mut total_diff_bytes = 0usize;

    for (rel_path, plan) in collapsed {
        if files.len() >= MAX_DIFF_FILES {
            truncated = true;
            break;
        }
        #[cfg(unix)]
        let current_bytes = ws
            .read_file_bytes_and_mode(rel_path, max_read_bytes)?
            .map(|(bytes, _, _)| bytes);
        #[cfg(not(unix))]
        let current_bytes = read_non_unix_bounded(workspace_root, rel_path, max_read_bytes)?;

        let (status, summary) = match (plan.existed, current_bytes) {
            (false, None) => continue,
            (false, Some(cur)) => (
                WorkspaceDiffStatus::Added,
                render_bytes_diff(rel_path, &[], &cur),
            ),
            (true, None) => {
                let pre = plan.pre_bytes.as_deref().unwrap_or(&[]);
                (
                    WorkspaceDiffStatus::Deleted,
                    render_bytes_diff(rel_path, pre, &[]),
                )
            }
            (true, Some(cur)) => {
                let cur_sha = sha256_hex(&cur);
                if plan.pre_sha256.as_deref() == Some(cur_sha.as_str()) {
                    continue;
                }
                let pre = plan.pre_bytes.as_deref().unwrap_or(&[]);
                (
                    WorkspaceDiffStatus::Modified,
                    render_bytes_diff(rel_path, pre, &cur),
                )
            }
        };

        let (diff, file_trunc) = bound_diff_text(summary.diff, MAX_FILE_DIFF_BYTES);
        if file_trunc {
            truncated = true;
        }
        total_diff_bytes = total_diff_bytes.saturating_add(diff.len());
        files.push(WorkspaceDiffFile {
            path: rel_path.clone(),
            status,
            lines_added: summary.lines_added,
            lines_removed: summary.lines_removed,
            diff,
        });
        if total_diff_bytes >= MAX_GIT_DIFF_BYTES {
            truncated = true;
            break;
        }
    }

    Ok(WorkspaceDiffReport {
        source: WorkspaceDiffSource::Checkpoints,
        files,
        truncated,
        notice: Some(
            "Not a Git repository; showing changes tracked by TARS write_file/edit_file checkpoints (run_command side effects are not included)."
                .to_owned(),
        ),
    })
}

#[cfg(not(unix))]
fn read_non_unix_bounded(
    workspace_root: &Path,
    rel_path: &str,
    max_read_bytes: usize,
) -> Result<Option<Vec<u8>>, ApplicationError> {
    use std::io::Read;
    let components = Workspace::components(rel_path)?;
    let mut path = workspace_root.to_path_buf();
    for component in components {
        path.push(component);
    }
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(WorkspaceError::Io(err).into()),
    };
    let mut bytes = Vec::new();
    file.take(max_read_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(WorkspaceError::Io)?;
    if bytes.len() > max_read_bytes {
        bytes.truncate(max_read_bytes);
    }
    Ok(Some(bytes))
}

fn render_bytes_diff(rel_path: &str, old: &[u8], new: &[u8]) -> crate::tools::DiffSummary {
    let old_text = (!old.contains(&0))
        .then(|| std::str::from_utf8(old).ok())
        .flatten();
    let new_text = (!new.contains(&0))
        .then(|| std::str::from_utf8(new).ok())
        .flatten();
    match (old_text, new_text) {
        (Some(old_str), Some(new_str)) => compute_diff(rel_path, old_str, new_str),
        _ => crate::tools::DiffSummary {
            diff: format!(
                "Binary files a/{rel_path} ({} bytes) and b/{rel_path} ({} bytes) differ\n",
                old.len(),
                new.len()
            ),
            lines_added: 0,
            lines_removed: 0,
        },
    }
}

fn bound_diff_text(mut diff: String, limit: usize) -> (String, bool) {
    if diff.len() <= limit {
        return (diff, false);
    }
    let mut end = limit;
    while end > 0 && !diff.is_char_boundary(end) {
        end -= 1;
    }
    diff.truncate(end);
    diff.push_str("\n... [diff truncated]\n");
    (diff, true)
}

async fn run_bounded_git(
    root: &Path,
    args: &[&str],
    max_bytes: usize,
    timeout: Duration,
) -> Option<(bool, Vec<u8>, bool)> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;

    let work = async {
        let mut buf = Vec::with_capacity(max_bytes.min(16 * 1024));
        let mut chunk = [0_u8; 8192];
        let mut truncated = false;
        loop {
            let n = stdout.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            let remaining = max_bytes.saturating_sub(buf.len());
            if remaining == 0 {
                truncated = true;
                break;
            }
            let take = n.min(remaining);
            buf.extend_from_slice(&chunk[..take]);
            if take < n {
                truncated = true;
                break;
            }
        }
        if truncated {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Some((true, buf, true));
        }
        let status = child.wait().await.ok()?;
        Some((status.success(), buf, false))
    };

    tokio::time::timeout(timeout, work).await.ok().flatten()
}

async fn git_worktree_diff(
    root: &Path,
    io: &Arc<tokio::sync::Semaphore>,
) -> Result<Option<WorkspaceDiffReport>, ApplicationError> {
    let Some((ok, probe_out, _)) = run_bounded_git(
        root,
        &["rev-parse", "--is-inside-work-tree"],
        256,
        GIT_PROBE_TIMEOUT,
    )
    .await
    else {
        return Ok(None);
    };
    if !ok || String::from_utf8_lossy(&probe_out).trim() != "true" {
        return Ok(None);
    }

    let has_head = run_bounded_git(
        root,
        &["rev-parse", "--verify", "HEAD"],
        256,
        GIT_PROBE_TIMEOUT,
    )
    .await
    .is_some_and(|(success, _, _)| success);

    let diff_args: &[&str] = if has_head {
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            "HEAD",
            "--",
        ]
    } else {
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            "--cached",
            "--",
        ]
    };

    let (diff_ok, diff_bytes, mut truncated) =
        run_bounded_git(root, diff_args, MAX_GIT_DIFF_BYTES, GIT_DIFF_TIMEOUT)
            .await
            .unwrap_or((false, Vec::new(), false));

    let mut files = if diff_ok || truncated {
        let (parsed, parse_trunc) = parse_git_unified_diff(&diff_bytes);
        if parse_trunc {
            truncated = true;
        }
        parsed
    } else {
        Vec::new()
    };

    let mut seen_paths: HashSet<String> = files.iter().map(|f| f.path.clone()).collect();

    if files.len() < MAX_DIFF_FILES
        && let Some((ls_ok, ls_bytes, ls_trunc)) = run_bounded_git(
            root,
            &[
                "-c",
                "core.quotePath=false",
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
            ],
            MAX_GIT_LIST_BYTES,
            GIT_PROBE_TIMEOUT,
        )
        .await
        && ls_ok
    {
        if ls_trunc {
            truncated = true;
        }
        let mut untracked_paths = Vec::new();
        for raw in ls_bytes.split(|&b| b == 0) {
            if raw.is_empty() {
                continue;
            }
            if let Ok(path) = std::str::from_utf8(raw)
                && !seen_paths.contains(path)
            {
                seen_paths.insert(path.to_owned());
                untracked_paths.push(path.to_owned());
                if files.len() + untracked_paths.len() >= MAX_DIFF_FILES {
                    truncated = true;
                    break;
                }
            }
        }
        if !untracked_paths.is_empty() {
            let root_owned = root.to_path_buf();
            let untracked_files = saving::io_semaphore(io, move || {
                build_untracked_diff_files(&root_owned, untracked_paths)
            })
            .await?;
            for (file, file_trunc) in untracked_files {
                if file_trunc {
                    truncated = true;
                }
                files.push(file);
            }
        }
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    if files.len() > MAX_DIFF_FILES {
        files.truncate(MAX_DIFF_FILES);
        truncated = true;
    }

    Ok(Some(WorkspaceDiffReport {
        source: WorkspaceDiffSource::Git,
        files,
        truncated,
        notice: None,
    }))
}

fn build_untracked_diff_files(
    root: &Path,
    paths: Vec<String>,
) -> Result<Vec<(WorkspaceDiffFile, bool)>, ApplicationError> {
    #[cfg(unix)]
    let ws = Workspace::open(root)?;
    let mut out = Vec::with_capacity(paths.len());
    for rel_path in paths {
        #[cfg(unix)]
        let read_res = ws.read_file_bytes_and_mode(&rel_path, MAX_UNTRACKED_FILE_BYTES);
        #[cfg(not(unix))]
        let read_res =
            read_non_unix_bounded(root, &rel_path, MAX_UNTRACKED_FILE_BYTES).map(|opt| {
                opt.map(|bytes| {
                    (
                        bytes,
                        0o644,
                        FileVersion {
                            dev: 0,
                            ino: 0,
                            size: 0,
                            mtime_secs: 0,
                            mtime_nanos: 0,
                            hash: 0,
                        },
                    )
                })
            });

        match read_res {
            Ok(Some((bytes, _, _))) => {
                let summary = render_bytes_diff(&rel_path, &[], &bytes);
                let (diff, file_trunc) = bound_diff_text(summary.diff, MAX_FILE_DIFF_BYTES);
                out.push((
                    WorkspaceDiffFile {
                        path: rel_path,
                        status: WorkspaceDiffStatus::Added,
                        lines_added: summary.lines_added,
                        lines_removed: summary.lines_removed,
                        diff,
                    },
                    file_trunc,
                ));
            }
            Ok(None) => {}
            Err(_) => {
                out.push((
                    WorkspaceDiffFile {
                        path: rel_path,
                        status: WorkspaceDiffStatus::Added,
                        lines_added: 0,
                        lines_removed: 0,
                        diff: "(untracked file exceeds preview bound or is unreadable)\n"
                            .to_owned(),
                    },
                    true,
                ));
            }
        }
    }
    Ok(out)
}

fn parse_git_unified_diff(bytes: &[u8]) -> (Vec<WorkspaceDiffFile>, bool) {
    let text = String::from_utf8_lossy(bytes);
    let mut chunks: Vec<&str> = Vec::new();
    let mut start: Option<usize> = None;
    let mut offset = 0usize;

    for line in text.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            if let Some(prev) = start {
                chunks.push(&text[prev..offset]);
            }
            start = Some(offset);
        }
        offset += line.len();
    }
    if let Some(prev) = start {
        chunks.push(&text[prev..]);
    }

    let mut files = Vec::new();
    let mut truncated = false;
    for chunk in chunks {
        if files.len() >= MAX_DIFF_FILES {
            truncated = true;
            break;
        }
        if let Some((file, file_trunc)) = parse_git_diff_chunk(chunk) {
            if file_trunc {
                truncated = true;
            }
            files.push(file);
        }
    }
    (files, truncated)
}

fn parse_git_diff_chunk(chunk: &str) -> Option<(WorkspaceDiffFile, bool)> {
    let mut status = WorkspaceDiffStatus::Modified;
    let mut path_from_header: Option<String> = None;
    let mut path_old: Option<String> = None;
    let mut path_new: Option<String> = None;
    let mut rename_to: Option<String> = None;
    let mut in_hunk = false;
    let mut lines_added = 0usize;
    let mut lines_removed = 0usize;

    for line in chunk.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some((_, b_part)) = rest.split_once(" b/") {
                path_from_header = Some(b_part.to_owned());
            }
            continue;
        }
        if line.starts_with("@@ ") {
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            if line.starts_with("new file mode ") {
                status = WorkspaceDiffStatus::Added;
            } else if line.starts_with("deleted file mode ") {
                status = WorkspaceDiffStatus::Deleted;
            } else if line.starts_with("rename from ") {
                status = WorkspaceDiffStatus::Renamed;
            } else if let Some(target) = line.strip_prefix("rename to ") {
                status = WorkspaceDiffStatus::Renamed;
                rename_to = Some(target.to_owned());
            } else if let Some(old) = line.strip_prefix("--- a/") {
                path_old = Some(old.to_owned());
            } else if let Some(new) = line.strip_prefix("+++ b/") {
                path_new = Some(new.to_owned());
            }
            continue;
        }
        if line.starts_with('+') && !line.starts_with("+++ ") {
            lines_added += 1;
        } else if line.starts_with('-') && !line.starts_with("--- ") {
            lines_removed += 1;
        }
    }

    let path = rename_to.or(path_new).or(path_old).or(path_from_header)?;
    let (diff, file_trunc) = bound_diff_text(chunk.to_owned(), MAX_FILE_DIFF_BYTES);
    Some((
        WorkspaceDiffFile {
            path,
            status,
            lines_added,
            lines_removed,
            diff,
        },
        file_trunc,
    ))
}
