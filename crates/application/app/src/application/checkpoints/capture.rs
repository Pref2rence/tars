use super::super::entry::{
    CheckpointFileRecord, CheckpointRecord, Entry, PendingTurnAnchor, State,
};
use causa::kernel::{BlockContent, BlockId, ContentPart, Context, ContextBlock};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use tars_context::compact::HistoryRecordEntry;
use tars_execution::session::WorkRef;
use tars_store_sqlite::{NewCheckpointCommit, StoredCheckpoint, StoredCheckpointFile};
use tars_tools::StagedCheckpointFile;

const MAX_PROMPT_PREVIEW_CHARS: usize = 80;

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
    let created_at_ms = tars_kernel::time::current_time_ms();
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

pub(super) fn validate_conversation_rewind(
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
pub(super) struct CollapsedFilePlan {
    pub(super) existed: bool,
    pub(super) file_mode: Option<u32>,
    pub(super) pre_sha256: Option<String>,
    pub(super) pre_blob_id: Option<String>,
    pub(super) pre_bytes: Option<Vec<u8>>,
    pub(super) latest_post_sha256: Option<String>,
}

pub(super) fn collapse_checkpoint_files(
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
