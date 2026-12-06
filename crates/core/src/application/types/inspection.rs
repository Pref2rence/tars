use super::errors::ApplicationError;
use super::session::{ClosePolicy, ContextUsage, SaveStatus, SessionStatus, WorkCapacity};
use crate::definition::SessionDefinition;
use crate::session::ConversationId;
use crate::store::StoreError;
use std::sync::Arc;

/// Source of a [`WorkspaceDiffReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceDiffSource {
    /// Diff collected from the Git working tree (`git diff` plus untracked files).
    Git,
    /// Diff synthesized from TARS write-tool checkpoints vs current workspace files.
    Checkpoints,
    /// No workspace root is configured, or no tracked workspace changes were recorded.
    Empty,
}

/// Change kind for one entry in [`WorkspaceDiffReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceDiffStatus {
    /// Newly created or untracked file.
    Added,
    /// Modified existing file.
    Modified,
    /// Deleted file.
    Deleted,
    /// Renamed file.
    Renamed,
}

/// Single file entry in [`WorkspaceDiffReport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceDiffFile {
    /// Workspace-relative file path.
    pub path: String,
    /// File change status.
    pub status: WorkspaceDiffStatus,
    /// Number of added lines in `diff`.
    pub lines_added: usize,
    /// Number of removed lines in `diff`.
    pub lines_removed: usize,
    /// Unified diff text (possibly truncated when bounded).
    pub diff: String,
}

/// Aggregated workspace diff report produced by [`crate::application::ManagedSession::workspace_diff`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceDiffReport {
    /// Where the diff information came from.
    pub source: WorkspaceDiffSource,
    /// Changed files in deterministic path order.
    pub files: Vec<WorkspaceDiffFile>,
    /// Whether any file diffs or total output were truncated to fit bounds.
    pub truncated: bool,
    /// Optional informational note (for example, when `workspace_root` is unset or non-Git caveats).
    pub notice: Option<String>,
}

/// Summary of one turn checkpoint available for [`crate::application::ManagedSession::rewind`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewindPoint {
    /// Unique checkpoint identifier.
    pub checkpoint_id: String,
    /// Monotonic root turn sequence number within this session.
    pub turn_seq: u64,
    /// Sanitized single-line preview of the user prompt for this turn.
    pub prompt_preview: String,
    /// Sorted list of workspace-relative file paths modified during this turn.
    pub files_changed: Vec<String>,
    /// Whether rewinding the conversation Context to before this turn is currently valid.
    pub can_rewind_conversation: bool,
    /// Reason conversation rewind is unavailable when `can_rewind_conversation` is `false`.
    pub conversation_block_reason: Option<String>,
    /// Unix epoch timestamp in milliseconds when this checkpoint was recorded.
    pub created_at_ms: u64,
}

/// Scope of a [`crate::application::ManagedSession::rewind`] operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RewindMode {
    /// Rewind only the conversation Context to before the target turn, leaving workspace files untouched.
    ConversationOnly,
    /// Restore only workspace files to their state before the target turn, leaving conversation Context untouched.
    FilesOnly,
    /// Synchronously rewind both conversation Context and workspace files.
    Both,
}

/// Summary of changes applied by [`crate::application::ManagedSession::rewind`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewindOutcome {
    /// Target checkpoint identifier that was rewound.
    pub checkpoint_id: String,
    /// Rewind mode executed.
    pub mode: RewindMode,
    /// Workspace-relative file paths whose prior contents and permissions were restored.
    pub restored_files: Vec<String>,
    /// Workspace-relative file paths created in or after the target turn that were removed.
    pub removed_files: Vec<String>,
    /// Number of Context blocks removed from the end of the conversation.
    pub blocks_removed: usize,
}

/// Result of an explicit user shell command (`!`) executed via
/// [`crate::application::ManagedSession::run_user_shell`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserShellResult {
    /// Original shell command string.
    pub command: String,
    /// Process exit code, when available (`None` when backgrounded or signalled without code).
    pub exit_code: Option<i32>,
    /// Terminating Unix signal number, when signalled.
    pub signal: Option<i32>,
    /// Bounded captured stdout and stderr output.
    pub output: String,
    /// Whether the output was truncated due to byte bounds.
    pub truncated: bool,
    /// Number of omitted bytes when truncated.
    pub omitted_bytes: usize,
    /// Elapsed foreground execution time in milliseconds.
    pub wall_time_ms: u64,
    /// Whether the command executed inside the platform sandbox.
    pub sandboxed: bool,
    /// Whether execution was cancelled via the caller's cancellation token.
    pub cancelled: bool,
    /// Whether execution exceeded the requested timeout.
    pub timed_out: bool,
    /// Assigned background command identifier if moved to background via `Ctrl-B`.
    pub background_command_id: Option<String>,
}

/// A final record's summary, with per-record corruption and lock observations.
#[derive(Clone, Debug)]
pub struct SessionListing {
    /// Canonical identity from the final filename.
    pub conversation_id: ConversationId,
    /// Definition and revision, or the precise record validation error.
    pub record: Result<SavedSessionSummary, Arc<StoreError>>,
    /// Whether another writer currently holds this record's OS lock.
    pub active: Result<bool, Arc<StoreError>>,
    /// This host's opening or active state, when present.
    pub local: Option<SessionStatus>,
}
/// A validated saved definition and revision without materials or runtime resources.
#[derive(Clone, Debug)]
pub struct SavedSessionSummary {
    /// Frozen execution definition; no credentials are resolved by listing.
    pub definition: SessionDefinition,
    /// Active runtime model/profile override if switched from the frozen definition.
    pub model_override: Option<crate::definition::SessionModelOverride>,
    /// Current validated persistent revision.
    pub revision: u64,
    /// Number of Context blocks in the current record.
    pub block_count: usize,
    /// Session title derived from first user message, if any.
    pub title: Option<String>,
    /// Creation timestamp in milliseconds since Unix epoch, if derived from UUIDv7 ID.
    pub created_at_ms: Option<u64>,
    /// Last update timestamp in milliseconds since Unix epoch.
    pub updated_at_ms: u64,
}

impl SavedSessionSummary {
    /// Effective execution definition with any persisted [`crate::definition::SessionModelOverride`] applied.
    pub fn effective_definition(&self) -> SessionDefinition {
        self.definition
            .with_model_override(self.model_override.as_ref())
    }
}

/// Read-only inspection of one saved session record without resolving credentials or locking.
#[derive(Clone, Debug)]
pub struct SavedSessionInspection {
    /// Canonical conversation identity.
    pub conversation_id: ConversationId,
    /// Frozen execution definition.
    pub definition: SessionDefinition,
    /// Active runtime model/profile override if switched from the frozen definition.
    pub model_override: Option<crate::definition::SessionModelOverride>,
    /// Current validated persistent revision.
    pub revision: u64,
    /// Number of Context blocks in the current record.
    pub block_count: usize,
    /// Conservative request-size estimate and running compaction settings.
    pub context_usage: ContextUsage,
    /// Retained-work capacity (`used` is 0 for a saved record on disk).
    pub work_capacity: WorkCapacity,
    /// Number of rewrite records in the saved history index.
    pub history_records: usize,
    /// Cumulative model usage totals stored in the record.
    pub usage: crate::usage::SessionUsage,
    /// Session title derived from the first user message, if any.
    pub title: Option<String>,
    /// Creation timestamp in milliseconds since Unix epoch, if derived from UUIDv7 ID.
    pub created_at_ms: Option<u64>,
    /// Last update timestamp in milliseconds since Unix epoch.
    pub updated_at_ms: u64,
    /// Number of available skills discovered under the frozen skill directories (`0` when disabled).
    pub skills_count: usize,
    /// Whether `dynamic_custom` is a file path that currently exists as a regular file (`None` when not a file).
    pub dynamic_context_file_exists: Option<bool>,
    /// Lock-free summary of all persisted agents belonging to this session.
    pub agents: Vec<SavedAgentSummary>,
}

impl SavedSessionInspection {
    /// Effective execution definition with any persisted [`crate::definition::SessionModelOverride`] applied.
    pub fn effective_definition(&self) -> SessionDefinition {
        self.definition
            .with_model_override(self.model_override.as_ref())
    }
}

/// Summary of one persisted agent row within a saved session.
#[derive(Clone, Debug)]
pub struct SavedAgentSummary {
    /// Canonical UUID agent identifier (`entry_agent_id` equals the session ID).
    pub agent_id: String,
    /// Display name of the agent (`"main"` for the root entry agent).
    pub name: String,
    /// Optional preset name from which the agent was created.
    pub preset_name: Option<String>,
    /// Agent interaction policy (`reusable` or `one_shot`).
    pub interaction: crate::events::AgentInteraction,
    /// Whether this agent is the root entry agent of the session.
    pub is_entry: bool,
    /// Monotonic material revision of this agent's stored Context.
    pub material_revision: u64,
    /// Number of Context blocks currently stored for this agent.
    pub block_count: usize,
    /// Number of rewrite records in this agent's stored history index.
    pub history_records: usize,
    /// Number of persisted operations targeting this agent.
    pub operation_count: usize,
    /// Number of pending inbox events targeting this agent.
    pub pending_events: usize,
    /// Creation timestamp in milliseconds since Unix epoch.
    pub created_at_ms: u64,
    /// Last update timestamp in milliseconds since Unix epoch.
    pub updated_at_ms: u64,
}

/// Read-only summary of one persisted operation targeting an agent.
#[derive(Clone, Debug)]
pub struct SavedOperationSummary {
    /// Canonical UUID operation identifier.
    pub operation_id: String,
    /// Parent operation identifier, if spawned by a child operation.
    pub parent_operation_id: Option<String>,
    /// Parent agent identifier that admitted this operation.
    pub parent_agent_id: Option<String>,
    /// Execution mode (`sync` or `background`).
    pub execution_mode: crate::events::OperationExecutionMode,
    /// Parent-completion lifecycle policy (`cancel` or `continue`).
    pub on_parent_complete: crate::events::OnParentComplete,
    /// Delegation depth relative to the root entry agent.
    pub depth: u32,
    /// Persisted operation status.
    pub status: crate::events::OperationStatus,
    /// Byte length of the archived result text, if any.
    pub result_bytes: Option<usize>,
    /// Creation timestamp in milliseconds since Unix epoch.
    pub created_at_ms: u64,
    /// Completion timestamp in milliseconds since Unix epoch, if terminal.
    pub finished_at_ms: Option<u64>,
}

/// Detailed lock-free read-only inspection of one persisted agent in a saved session.
#[derive(Clone, Debug)]
pub struct SavedAgentInspection {
    /// Canonical conversation/session identity.
    pub conversation_id: ConversationId,
    /// Canonical UUID agent identifier.
    pub agent_id: String,
    /// Display name of the agent.
    pub name: String,
    /// Optional preset name from which the agent was created.
    pub preset_name: Option<String>,
    /// Agent interaction policy (`reusable` or `one_shot`).
    pub interaction: crate::events::AgentInteraction,
    /// Whether this agent is the root entry agent of the session.
    pub is_entry: bool,
    /// Frozen execution definition of this agent.
    pub definition: SessionDefinition,
    /// Monotonic material revision of this agent's stored Context.
    pub material_revision: u64,
    /// Number of Context blocks currently stored for this agent.
    pub block_count: usize,
    /// Conservative request-size estimate and compaction settings for this agent.
    pub context_usage: ContextUsage,
    /// Number of rewrite records in this agent's stored history index.
    pub history_records: usize,
    /// Cumulative model usage totals stored for this agent.
    pub usage: crate::usage::SessionUsage,
    /// Persisted operations targeting this agent, ordered by creation time.
    pub operations: Vec<SavedOperationSummary>,
    /// Number of pending inbox events targeting this agent.
    pub pending_events: usize,
    /// Creation timestamp in milliseconds since Unix epoch.
    pub created_at_ms: u64,
    /// Last update timestamp in milliseconds since Unix epoch.
    pub updated_at_ms: u64,
}

/// Confirmation of a pending commit when explicitly abandoning local materials.
#[derive(Clone, Debug)]
pub enum CommitDisposition {
    /// The exact retained commit is the currently confirmed complete record.
    Applied {
        /// Its confirmed persistent revision.
        revision: u64,
    },
    /// Same writer confirmed its exact old baseline; this pending commit was not applied.
    NotApplied,
    /// The pending snapshot never started any storage attempt.
    NotSubmitted,
    /// Confirmation failed; closing does not claim absence or rollback.
    Unresolved {
        /// Precise confirmation failure retained after releasing the local instance.
        error: ApplicationError,
    },
}

/// Local shutdown outcome distinct from the original work and persistence results.
#[derive(Clone, Debug)]
pub struct CloseOutcome {
    /// Explicit policy used to finish this instance.
    pub policy: ClosePolicy,
    /// Last actual persistence state, updated if close confirmed an existing commit.
    pub save: SaveStatus,
    /// Pending operation confirmation performed during DiscardLocal, when applicable.
    pub pending_commit: Option<CommitDisposition>,
    /// Local materials were abandoned without confirming their snapshot as current.
    pub discarded_unconfirmed: bool,
}

/// Summary of a stored session returned when a short-ID prefix is ambiguous.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionCandidate {
    /// Full conversation identifier.
    pub conversation_id: ConversationId,
    /// Short display prefix (first 8 characters or full ID if shorter).
    pub short_id: String,
    /// Optional user-assigned or derived session title.
    pub title: Option<String>,
    /// Model identifier saved in the session definition.
    pub model: String,
    /// Last update timestamp in Unix epoch milliseconds.
    pub updated_at_ms: u64,
}

/// Structured failures when resolving a session selector (`id`, prefix, or `latest`).
#[derive(Clone, Debug, thiserror::Error)]
pub enum SessionSelectorError {
    /// Selector was empty or contained only whitespace.
    #[error("session selector must not be empty")]
    EmptySelector,
    /// No stored session matched the selector (or store is empty for `latest`).
    #[error("session not found: {}", escape_single_line(.selector))]
    NotFound {
        /// Original trimmed selector string.
        selector: String,
    },
    /// Prefix matched multiple stored sessions; up to 5 candidates are included.
    #[error("{}", format_ambiguous_selector(.selector, *.total_matches, .candidates))]
    Ambiguous {
        /// Original trimmed selector string.
        selector: String,
        /// Total number of matching sessions before truncating `candidates`.
        total_matches: usize,
        /// Up to 5 top-ranked candidate summaries (newest `updated_at_ms` first).
        candidates: Vec<SessionCandidate>,
    },
    /// Persistent session store is not configured on this host.
    #[error("session store is unavailable")]
    StoreUnavailable,
    /// Underlying store read error while listing sessions.
    #[error("session store: {0}")]
    Store(#[from] Arc<StoreError>),
}

fn escape_single_line(value: &str) -> String {
    crate::policy::escape_untrusted_text(value).replace('\n', "\\n")
}

fn format_ambiguous_selector(
    selector: &str,
    total_matches: usize,
    candidates: &[SessionCandidate],
) -> String {
    use std::fmt::Write;
    let escaped_selector = escape_single_line(selector);
    let mut out =
        format!("session selector '{escaped_selector}' is ambiguous ({total_matches} matches):");
    for candidate in candidates {
        let model = escape_single_line(&candidate.model);
        let short_id = escape_single_line(&candidate.short_id);
        let _ = write!(out, "\n  {short_id} ({model})");
        if let Some(title) = candidate.title.as_deref() {
            let escaped_title = escape_single_line(title);
            let _ = write!(out, " \"{escaped_title}\"");
        }
    }
    if total_matches > candidates.len() {
        let remaining = total_matches - candidates.len();
        let _ = write!(
            out,
            "\n  ... and {remaining} more (total {total_matches} matches)"
        );
    }
    out
}

/// Resolve a session selector (`<full-id>`, `<prefix>`, or `"latest"`) from listed records.
///
/// Resolution priority:
/// 1. Empty or whitespace-only selector -> [`SessionSelectorError::EmptySelector`].
/// 2. Exact `conversation_id` match (including literal `"latest"` or a prefix of another ID).
/// 3. Exact lowercase `"latest"` -> valid session with greatest `updated_at_ms`,
///    tie-broken deterministically by descending `conversation_id`.
/// 4. ASCII case-insensitive prefix match -> unique match returns `Ok`, 0 matches returns
///    [`SessionSelectorError::NotFound`], and >= 2 matches returns
///    [`SessionSelectorError::Ambiguous`] with up to 5 candidates ordered by descending
///    `updated_at_ms`, then ascending `conversation_id`.
pub fn resolve_session_selector_from_listings(
    selector: &str,
    listings: &[SessionListing],
) -> Result<ConversationId, SessionSelectorError> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return Err(SessionSelectorError::EmptySelector);
    }

    if let Some(exact) = listings
        .iter()
        .find(|item| item.conversation_id.as_str() == trimmed)
    {
        return Ok(exact.conversation_id.clone());
    }

    if trimmed == "latest" {
        let latest = listings
            .iter()
            .filter_map(|item| item.record.as_ref().ok().map(|rec| (item, rec)))
            .max_by(|(a_item, a_rec), (b_item, b_rec)| {
                a_rec.updated_at_ms.cmp(&b_rec.updated_at_ms).then_with(|| {
                    a_item
                        .conversation_id
                        .as_str()
                        .cmp(b_item.conversation_id.as_str())
                })
            });
        return latest
            .map(|(item, _)| item.conversation_id.clone())
            .ok_or_else(|| SessionSelectorError::NotFound {
                selector: trimmed.to_owned(),
            });
    }

    let needle = trimmed.to_ascii_lowercase();
    let mut matches: Vec<&SessionListing> = listings
        .iter()
        .filter(|item| {
            item.conversation_id
                .as_str()
                .to_ascii_lowercase()
                .starts_with(&needle)
        })
        .collect();

    match matches.len() {
        0 => Err(SessionSelectorError::NotFound {
            selector: trimmed.to_owned(),
        }),
        1 => Ok(matches[0].conversation_id.clone()),
        total_matches => {
            matches.sort_by(|a, b| {
                let a_key = a
                    .record
                    .as_ref()
                    .map_or((false, 0), |rec| (true, rec.updated_at_ms));
                let b_key = b
                    .record
                    .as_ref()
                    .map_or((false, 0), |rec| (true, rec.updated_at_ms));
                b_key
                    .cmp(&a_key)
                    .then_with(|| a.conversation_id.as_str().cmp(b.conversation_id.as_str()))
            });
            let candidates = matches
                .into_iter()
                .take(5)
                .map(|item| {
                    let short_id = item.conversation_id.as_str().chars().take(8).collect();
                    match &item.record {
                        Ok(rec) => SessionCandidate {
                            conversation_id: item.conversation_id.clone(),
                            short_id,
                            title: rec.title.clone(),
                            model: rec.effective_definition().model,
                            updated_at_ms: rec.updated_at_ms,
                        },
                        Err(_) => SessionCandidate {
                            conversation_id: item.conversation_id.clone(),
                            short_id,
                            title: None,
                            model: "(corrupt)".to_owned(),
                            updated_at_ms: 0,
                        },
                    }
                })
                .collect();
            Err(SessionSelectorError::Ambiguous {
                selector: trimmed.to_owned(),
                total_matches,
                candidates,
            })
        }
    }
}
