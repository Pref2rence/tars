//! SQLite v3 session snapshots, workspace trust, and activity-lifetime write ownership.
//!
//! Re-exports the SQLite persistence engine, schema migrations, and aggregate
//! repositories implemented in [`tars_store_sqlite`].

pub use tars_store_sqlite::diagnostics;
pub use tars_store_sqlite::history;
#[cfg(test)]
pub use tars_store_sqlite::schema;

#[allow(unused_imports)]
pub use tars_store_sqlite::{
    AdmitOperationOutcome, AdmitOperationRequest, AgentMaterialUpdate, CommitResolution,
    CommitStage, DecodedChildMap, LegacyImportSummary, MAX_PROMPT_HISTORY_BYTES,
    MAX_PROMPT_HISTORY_ENTRIES, MAX_RECORD_BYTES, MAX_SESSION_TITLE_CHARS, NewAgentRow,
    NewCheckpointCommit, OperationTerminalUpdate, OutboxCommitRequest, OutboxCommitResult,
    PendingWriterKind, PreparedCommit, PromptHistoryItem, ReadAgentPage, RecordMetadata,
    ReopenReconcileSummary, SavedSessionRecord, SelectorResolution, SessionStore,
    SqliteMediaBlobRepository, StoreError, StoredAgentRow, StoredCheckpoint, StoredCheckpointFile,
    StoredOperationRow, TrustedWorkspaceFolder, WireSessionUsage, Writer, read_legacy_v2_4,
    sha256_hex, validate_session_title,
};

#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use tars_store_sqlite::{FaultAction, FaultHook};
