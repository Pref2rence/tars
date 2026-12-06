//! SQLite v3 session snapshots, workspace trust, and activity-lifetime write ownership.
//!
//! The host retains an `Arc<Writer>` in every blocking operation. Each session
//! uses a stable OS advisory lock file (`<store_root>/locks/<session_id>.lock`)
//! separate from the WAL database (`<store_root>/tars.db`); no public product
//! entry point exposes a writer. Local process interruption is covered, whereas
//! power-loss directory durability and network filesystems are outside scope.

mod checkpoints;
mod error;
pub(crate) mod history;
mod legacy;
mod model_preferences;
mod multi_agent;
mod prompt_history;
mod record;
pub(crate) mod schema;
mod sqlite;
mod trust;

pub(crate) use checkpoints::{NewCheckpointCommit, StoredCheckpoint, StoredCheckpointFile};
pub use error::{CommitStage, StoreError};
pub use legacy::LegacyImportSummary;
#[allow(unused_imports)]
pub(crate) use multi_agent::{
    AdmitOperationOutcome, AdmitOperationRequest, AgentMaterialUpdate, NewAgentRow,
    OperationTerminalUpdate, OutboxCommitRequest, OutboxCommitResult, ReadAgentPage,
    ReopenReconcileSummary, StoredAgentRow, StoredOperationRow,
};
pub use prompt_history::{MAX_PROMPT_HISTORY_BYTES, MAX_PROMPT_HISTORY_ENTRIES, PromptHistoryItem};
pub use record::{MAX_SESSION_TITLE_CHARS, validate_session_title};
pub(crate) use record::{PreparedCommit, RecordMetadata, SavedSessionRecord, WireSessionUsage};
pub(crate) use sqlite::{
    CommitResolution, MAX_RECORD_BYTES, PendingWriterKind, SessionStore, Writer,
};
pub use trust::TrustedWorkspaceFolder;
pub(crate) use trust::sha256_hex;

#[cfg(test)]
pub(crate) use sqlite::{FaultAction, FaultHook};
#[cfg(test)]
mod multi_agent_tests;
#[cfg(test)]
mod tests;
