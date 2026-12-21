//! SQLite WAL persistence engine, schema migrations, and aggregate repositories for TARS.

#![deny(unsafe_code)]
#![deny(missing_docs)]

mod agent_repo;
mod archive_refs;
mod archived_media;
mod checkpoints;
mod codec;
mod connection;
pub mod diagnostics;
mod error;
pub mod history;
mod idle_agents;
pub mod legacy;
mod media;
mod model_preferences;
mod multi_agent_codec;
mod operation_history;
mod outbox_repo;
mod prompt_history;
mod record;
pub mod schema;
mod session_repo;
mod trust;
mod types;
mod writer_repo;

#[cfg(test)]
mod multi_agent_tests;
#[cfg(test)]
mod tests;

pub use crate::codec::MAX_RECORD_BYTES;
pub use crate::connection::{
    CommitResolution, ListedSessionSummary, PendingWriterKind, SavedSessionSummary,
    SelectorResolution, SessionStore, Writer,
};
#[cfg(any(test, feature = "test-support"))]
pub use crate::connection::{FaultAction, FaultHook, StoreMetrics};
pub use crate::error::{CommitStage, StoreError};
pub use crate::legacy::{LegacyImportSummary, read_legacy_v2_4};
pub use crate::media::SqliteMediaBlobRepository;
pub use crate::record::{
    MAX_SESSION_TITLE_CHARS, PreparedCommit, RecordMetadata, StoredSessionSnapshot,
    WirePromptAnchor, WireSessionUsage, validate_session_title,
};
pub use crate::trust::{
    TRUST_KIND_PERMISSIONS_TOML, TRUST_KIND_WORKSPACE_AGENTS, TRUST_KIND_WORKSPACE_CONFIG,
    TRUST_KIND_WORKSPACE_MCP, sha256_hex,
};
pub use crate::types::{
    AdmitOperationOutcome, AdmitOperationRequest, AgentMaterialUpdate, MAX_PROMPT_HISTORY_BYTES,
    MAX_PROMPT_HISTORY_ENTRIES, NewAgentRow, NewCheckpointCommit, OperationTerminalUpdate,
    OutboxCommitRequest, OutboxCommitResult, PromptHistoryItem, ReadAgentPage,
    ReopenReconcileSummary, StoredAgentRow, StoredCheckpoint, StoredCheckpointFile,
    StoredOperationRow, TrustedWorkspaceFolder,
};
pub use crate::writer_repo::DecodedChildMap;
