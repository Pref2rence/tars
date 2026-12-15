use super::super::repair::RepairError;
use std::sync::Arc;
use tars_execution::session::{SessionError, SubmitRequest};
use tars_store_sqlite::StoreError;

/// Structured managed admission, opening, editing and lifecycle failures.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ApplicationError {
    /// Current materials, repair provenance or a prepared plan need attention.
    #[error(transparent)]
    Repair(#[from] RepairError),
    /// Original low-level contract failure.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// Original concrete store failure.
    #[error("session store: {0}")]
    Store(#[source] Arc<StoreError>),
    /// Definition rejected before resource resolution.
    #[error(transparent)]
    Definition(#[from] tars_kernel::definition::DefinitionError),
    /// Runtime resource resolution failed; no model call was made.
    #[error("session assembly failed: {0}")]
    Assembly(#[source] crate::assembly::AssemblyError),
    /// No root was configured for persistent operations.
    #[error("persistent session store is not configured")]
    StoreUnavailable,
    /// The supplied target belongs to another host or instance.
    #[error("stale session instance")]
    StaleInstance,
    /// The requested instance is no longer in the active directory.
    #[error("session instance is gone")]
    InstanceGone,
    /// A new key or edit attempted to cross a save barrier.
    #[error("session materials are being saved")]
    Saving,
    /// A retained save must be confirmed or retried first.
    #[error("session save is blocked: {0}")]
    SaveBlocked(#[source] Arc<StoreError>),
    /// Explicit close prevents new keys or edits.
    #[error("session is closing")]
    Closing,
    /// Instance was closed.
    #[error("session is closed")]
    Closed,
    /// No new mutations after abnormal owner/worker termination.
    #[error("session is faulted: {0}")]
    Faulted(String),
    /// Another close policy is currently executing.
    #[error("a different close policy is in flight")]
    ClosePolicyConflict,
    /// Prepared creation does not match the original fixed operation.
    #[error("creation parameters conflict with the existing operation")]
    CreationConflict,
    /// Supplied material version is no longer current.
    #[error("stale material version")]
    StaleMaterial,
    /// A configured resource count bound was reached.
    #[error("active session capacity {capacity} reached")]
    Capacity {
        /// Maximum active slots.
        capacity: usize,
    },
    /// Host bounds must be positive and fit the runtime semaphore capacity.
    #[error("host limits must be positive and within runtime semaphore capacity")]
    InvalidOptions,
    /// Work cannot be forgotten before its associated save is handled.
    #[error("work still has an unsettled associated save")]
    SavePending,
    /// This session has no persistent history or is not assembled.
    #[error("context compaction is unavailable for this session")]
    CompactionUnavailable,
    /// Materials are being compacted; new admissions and edits wait.
    #[error("session materials are being compacted")]
    Compacting,
    /// A manual compaction could not be completed.
    #[error("context compaction failed: {0}")]
    Compaction(String),
    /// Requested persistent record does not exist.
    #[error("saved conversation not found")]
    NotFound,
    /// Another writer or process currently holds the session's OS lock.
    #[error("session is locked by another writer: {0}")]
    SessionLocked(String),
    /// The session is currently open or active in this host.
    #[error("session is active in this host; close it first: {0}")]
    SessionActive(String),
    /// A session title failed validation.
    #[error("invalid session title: {0}")]
    InvalidTitle(String),
    /// An open session cannot be forked in its current state.
    #[error("session cannot be forked right now: {0}")]
    ForkNotReady(String),
    /// Referenced child operation does not exist in this session.
    #[error("unknown operation: {0}")]
    UnknownOperation(String),
    /// Multiple agents share the same display name; caller must disambiguate using `agent_id`.
    #[error("multiple agents named '{name}' exist ({}); specify the UUID agent_id instead", candidates.join(", "))]
    AmbiguousAgent {
        /// Ambiguous display name passed as selector.
        name: String,
        /// Candidate UUID `agent_id` values sharing that name.
        candidates: Vec<String>,
    },
    /// Target agent is currently busy executing an operation and cannot yield idle materials.
    #[error("agent {agent_id} is busy with active operation {active_operation_id}")]
    AgentBusy {
        /// Canonical agent identifier.
        agent_id: String,
        /// Active operation identifier currently executing on the agent.
        active_operation_id: String,
    },
    /// Permission state is not available on this session instance.
    #[error("permission state is not available for this session instance")]
    PermissionUnavailable,
    /// User-level or workspace-level command permission rules file is invalid.
    #[error(transparent)]
    PermissionRules(#[from] tars_config::rules_file::RulesFileError),
    /// Media ingestion, quota, reference, or integrity validation failed.
    #[error(transparent)]
    Media(#[from] tars_context::media::MediaError),
    /// Material export or sidecar verification failed.
    #[error("material operation failed: {0}")]
    Material(#[source] Arc<crate::material::MaterialError>),
    /// Command runtime or platform sandbox is unavailable for user shell execution.
    #[error("command execution unavailable: {0}")]
    CommandUnavailable(String),
    /// Referenced background shell command does not exist in this session.
    #[error("unknown background command: {0}")]
    UnknownBackgroundCommand(String),
    /// Background shell capacity reached or command cannot be backgrounded.
    #[error("background command error: {0}")]
    BackgroundCommand(String),
    /// File rewind aborted because one or more files were modified externally after the last checkpoint.
    #[error("rewind conflict on externally modified files: {}", .0.join(", "))]
    RewindConflict(Vec<String>),
    /// Rewind cannot proceed safely in the requested mode or session state.
    #[error("rewind blocked: {0}")]
    RewindBlocked(String),
    /// Pinned workspace filesystem access failed.
    #[error("workspace access failed: {0}")]
    Workspace(#[source] Arc<tars_tools::workspace::WorkspaceError>),
    /// Runtime MCP management or workspace MCP loading/trust failed.
    #[error("MCP error: {0}")]
    Mcp(String),
}

impl From<StoreError> for ApplicationError {
    fn from(error: StoreError) -> Self {
        Self::Store(Arc::new(error))
    }
}
impl From<crate::material::MaterialError> for ApplicationError {
    fn from(error: crate::material::MaterialError) -> Self {
        Self::Material(Arc::new(error))
    }
}
impl From<tars_tools::workspace::WorkspaceError> for ApplicationError {
    fn from(error: tars_tools::workspace::WorkspaceError) -> Self {
        Self::Workspace(Arc::new(error))
    }
}

/// Managed refusal preserving the complete original request and block identities.
#[derive(Debug, thiserror::Error)]
#[error("managed work rejected: {reason}")]
pub struct ManagedSubmitRejection {
    /// Structured application or low-level reason.
    #[source]
    pub reason: ApplicationError,
    /// Original input, returned without rebuilding identities.
    pub request: SubmitRequest,
}
