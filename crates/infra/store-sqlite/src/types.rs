//! Shared data transfer objects for SQLite repositories (multi-agent, checkpoints, prompt history, trust).

use std::path::PathBuf;
use tars_context::media::ManagedMediaBlob;
use tars_execution::events::{
    AgentInteraction, NewInboxEvent, OnParentComplete, OperationExecutionMode, OperationStatus,
    Utf8PageSlice,
};

/// Maximum number of prompt history entries retained across all workspaces.
pub const MAX_PROMPT_HISTORY_ENTRIES: usize = 2_000;

/// Maximum UTF-8 byte length stored for a single prompt history entry.
pub const MAX_PROMPT_HISTORY_BYTES: usize = 16 * 1024;

/// Persisted `agents` table row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredAgentRow<C = String> {
    /// Owning session canonical UUID.
    pub session_id: String,
    /// Agent canonical UUID (equal to `session_id` for the entry agent).
    pub agent_id: String,
    /// Human-readable agent handle/name within the session.
    pub name: String,
    /// Agent preset identifier, when spawned from a catalog preset.
    pub preset_name: Option<String>,
    /// Lifecycle interaction contract for this agent.
    pub interaction: AgentInteraction,
    /// JSON-serialized [`tars_kernel::definition::SessionDefinition`] for this agent.
    pub definition_json: C,
    /// Monotonic optimistic-concurrency revision for the agent's persisted materials.
    pub material_revision: u64,
    /// JSON-serialized Causa `Context`.
    pub context_json: C,
    /// JSON-serialized [`Vec<tars_kernel::history::HistoryRecordEntry>`].
    pub history_index_json: String,
    /// Verified media to register on reopen without reading their bytes.
    pub(crate) deferred_media: Vec<(String, usize)>,
    /// Optional JSON-serialized usage snapshot (`WireSessionUsage`).
    pub usage_json: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: u64,
}

/// Pre-insert agent material row created atomically with a new operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAgentRow {
    /// New agent canonical UUID.
    pub agent_id: String,
    /// Human-readable agent name.
    pub name: String,
    /// Preset name, when instantiated from an agent preset.
    pub preset_name: Option<String>,
    /// Interaction policy (single-shot vs reusable).
    pub interaction: AgentInteraction,
    /// JSON-serialized [`tars_kernel::definition::SessionDefinition`].
    pub definition_json: String,
    /// JSON-serialized Causa `Context`.
    pub context_json: String,
    /// JSON-serialized history index entries.
    pub history_index_json: String,
    /// Optional JSON-serialized usage snapshot.
    pub usage_json: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: u64,
}

/// Persisted `operations` table row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredOperationRow {
    /// Operation canonical UUID.
    pub operation_id: String,
    /// Owning session canonical UUID.
    pub session_id: String,
    /// Target agent UUID executing the operation.
    pub target_agent_id: String,
    /// Parent operation UUID, when spawned from an active turn.
    pub parent_operation_id: Option<String>,
    /// Parent agent UUID, when spawned by a coordinator or parent agent.
    pub parent_agent_id: Option<String>,
    /// Originating tool-call block ID, used for idempotency deduplication.
    pub source_block_id: Option<String>,
    /// Normalized parameter fingerprint for idempotent replay detection.
    pub dedup_fingerprint: Option<String>,
    /// Synchronous vs background execution mode.
    pub execution_mode: OperationExecutionMode,
    /// Disposition requested when the parent finishes or cancels.
    pub on_parent_complete: OnParentComplete,
    /// Delegation nesting depth from the session entry agent (`0`).
    pub depth: u32,
    /// Current lifecycle status (`queued`, `running`, terminal variants).
    pub status: OperationStatus,
    /// JSON-serialized operation input payload.
    pub input_json: String,
    /// JSON-serialized structured terminal outcome, if finished.
    pub outcome_json: Option<String>,
    /// Archived final text result, if any.
    pub result_text: Option<String>,
    /// Exact UTF-8 byte length of `result_text`, when recorded.
    pub result_bytes: Option<usize>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// Completion timestamp in Unix epoch milliseconds, if terminal.
    pub finished_at_ms: Option<u64>,
}

/// Request to atomically admit a new operation (and optionally spawn a new agent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmitOperationRequest {
    /// Unique commit UUID protecting against double admission.
    pub commit_id: String,
    /// New operation canonical UUID.
    pub operation_id: String,
    /// Target agent UUID (`new_agent.agent_id` if creating a new agent).
    pub target_agent_id: String,
    /// Parent operation UUID, if any.
    pub parent_operation_id: Option<String>,
    /// Parent agent UUID, if any.
    pub parent_agent_id: Option<String>,
    /// Originating block identifier used in deduplication key.
    pub source_block_id: Option<String>,
    /// Normalized request fingerprint used to detect conflicting replays.
    pub dedup_fingerprint: Option<String>,
    /// Sync vs background execution mode.
    pub execution_mode: OperationExecutionMode,
    /// Disposition upon parent completion.
    pub on_parent_complete: OnParentComplete,
    /// Delegation nesting depth.
    pub depth: u32,
    /// JSON-serialized operation input payload.
    pub input_json: String,
    /// Admission timestamp in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// Optional new agent row to insert atomically alongside this operation.
    pub new_agent: Option<NewAgentRow>,
}

/// Result of `Writer::admit_operation`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmitOperationOutcome {
    /// Operation (and optional new agent) was inserted and session revision bumped.
    Admitted {
        /// Newly admitted operation row.
        operation: StoredOperationRow,
        /// Incremented session-level revision number.
        session_revision: u64,
    },
    /// Matching `(session_id, parent_operation_id, source_block_id)` with equal fingerprint replayed.
    Replayed(StoredOperationRow),
    /// Matching `(session_id, parent_operation_id, source_block_id)` had a conflicting fingerprint.
    DedupConflict {
        /// Existing operation row found for the duplicate source key.
        existing: StoredOperationRow,
    },
}

/// Optimistic-concurrency update to one agent's persisted material columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentMaterialUpdate {
    /// Agent canonical UUID being updated.
    pub agent_id: String,
    /// Expected `material_revision` before this transaction commits.
    pub expected_material_revision: u64,
    /// Updated JSON-serialized Causa `Context`.
    pub context_json: String,
    /// Updated JSON-serialized history index entries.
    pub history_index_json: String,
    /// Updated optional JSON-serialized `WireSessionUsage`.
    pub usage_json: Option<String>,
    /// Managed media blobs referenced by `context_json` to persist/verify.
    pub media_blobs: Vec<ManagedMediaBlob>,
}

/// Terminal state and archived result update for an operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationTerminalUpdate {
    /// Operation canonical UUID.
    pub operation_id: String,
    /// Terminal lifecycle status.
    pub status: OperationStatus,
    /// Optional structured JSON terminal outcome.
    pub outcome_json: Option<String>,
    /// Optional final text output.
    pub result_text: Option<String>,
    /// Completion timestamp in Unix epoch milliseconds.
    pub finished_at_ms: u64,
}

/// Single `BEGIN IMMEDIATE` transactional outbox commit request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboxCommitRequest {
    /// Unique commit identifier for idempotency tracking.
    pub commit_id: String,
    /// Expected session revision prior to committing.
    pub expected_session_revision: u64,
    /// Session `updated_at_ms` timestamp to write.
    pub updated_at_ms: u64,
    /// Optional agent material update included in this transaction.
    pub agent_update: Option<AgentMaterialUpdate>,
    /// Optional operation terminal update included in this transaction.
    pub operation_update: Option<OperationTerminalUpdate>,
    /// Newly emitted inbox events inserted atomically.
    pub new_events: Vec<NewInboxEvent>,
    /// Existing inbox event IDs marked delivered in this transaction.
    pub delivered_event_ids: Vec<i64>,
    /// Existing inbox event IDs marked dropped in this transaction.
    pub dropped_event_ids: Vec<i64>,
}

/// Result of `Writer::commit_outbox`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboxCommitResult {
    /// Updated session-level revision number after commit.
    pub session_revision: u64,
    /// Updated agent `material_revision`, if `agent_update` was applied.
    pub agent_material_revision: Option<u64>,
    /// Whether `operation_update` modified an operation row.
    pub operation_updated: bool,
    /// Primary keys of newly inserted `inbox_events` rows.
    pub inserted_event_ids: Vec<i64>,
}

/// Read-only `read_agent` snapshot pairing operation metadata with a UTF-8 output page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadAgentPage {
    /// Operation row metadata.
    pub operation: StoredOperationRow,
    /// Requested UTF-8 slice of `result_text`.
    pub page: Utf8PageSlice,
}

/// Summary of rows reconciled during session reopen recovery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReopenReconcileSummary {
    /// Whether this session has any operation history to restore.
    pub has_operations: bool,
    /// Number of in-flight claimed events reset back to pending.
    pub reset_claimed_events: usize,
    /// Number of stale `wake_parent` flags downgraded.
    pub downgraded_wakeups: usize,
    /// Number of queued/running operations transitioned to interrupted on reopen.
    pub interrupted_operations: usize,
}

/// One persisted file snapshot attached to a [`StoredCheckpoint`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCheckpointFile {
    /// Workspace-relative normalized path (`/`-separated).
    pub rel_path: String,
    /// Whether the file existed prior to this checkpoint's earliest write.
    pub existed: bool,
    /// Prior Unix mode bits when `existed == true`.
    pub file_mode: Option<u32>,
    /// Pre-write SHA-256 hex digest when `existed == true`.
    pub pre_sha256: Option<String>,
    /// Post-write SHA-256 hex digest.
    pub post_sha256: Option<String>,
    /// Identifier of stored pre-write raw blob inside `checkpoint_blobs`.
    pub pre_blob_id: Option<String>,
    /// Written file size in bytes.
    pub size_bytes: u64,
}

/// One persisted turn-level checkpoint row with its deduplicated file snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCheckpoint {
    /// Unique checkpoint identifier.
    pub checkpoint_id: String,
    /// Owning session canonical UUID.
    pub session_id: String,
    /// Owning agent canonical UUID.
    pub agent_id: String,
    /// Monotonic per-agent turn sequence number.
    pub turn_seq: u64,
    /// Associated work/turn ID, if any.
    pub work_id: Option<String>,
    /// Short bounded preview of the user turn prompt.
    pub prompt_preview: String,
    /// Context anchor block ID preceding this turn's effects.
    pub anchor_block_id: String,
    /// Number of context blocks at checkpoint creation.
    pub context_block_count: usize,
    /// Number of compaction history records at checkpoint creation.
    pub history_record_count: usize,
    /// Identifier of the latest compaction history record, if any.
    pub last_history_record_id: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// Deduplicated workspace file snapshots captured during this turn.
    pub files: Vec<StoredCheckpointFile>,
}

/// Pending checkpoint row and pre-write blobs queued to commit atomically via `Writer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewCheckpointCommit {
    /// Checkpoint metadata and file descriptors to insert.
    pub checkpoint: StoredCheckpoint,
    /// Raw `(blob_id, bytes)` pre-write payloads to persist in `checkpoint_blobs`.
    pub blobs: Vec<(String, Vec<u8>)>,
}

/// A persisted user prompt history entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptHistoryItem {
    /// Monotonic SQLite row identifier (`prompt_history.id`).
    pub id: i64,
    /// Whether this entry belongs to the requested workspace context.
    pub matches_workspace: bool,
    /// Sanitized prompt text.
    pub prompt_text: String,
    /// Unix epoch timestamp in milliseconds when the entry was recorded.
    pub created_at_ms: u64,
}

/// Persisted record of a user-trusted workspace directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedWorkspaceFolder {
    /// Canonicalized path to the trusted workspace root directory.
    pub workspace_root: PathBuf,
    /// Unix epoch timestamp in milliseconds when the folder was trusted.
    pub trusted_at_ms: i64,
}
