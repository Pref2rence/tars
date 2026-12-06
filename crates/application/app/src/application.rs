//! Shared instance ownership, supervised work, controlled materials and persistence.

mod execution;

pub use execution::{multimodal_input, text_input};

pub mod agent;
mod checkpoints;
mod closing;
mod coordinator;
mod entry;
mod host;
mod managed;
mod opening;
mod outcome;
pub(crate) mod repair;
mod saving;
mod supervisor;
mod types;

pub use crate::assembly::{AssemblyError, CredentialUnavailableReason};
pub use crate::definition::{ModelSwitchOutcome, ModelSwitchTarget, SessionModelOverride};
pub use crate::mcp::{McpStartError, WorkspaceMcpReport, WorkspaceMcpTrustPrompt};
pub use crate::store::{
    CommitStage, LegacyImportSummary, MAX_PROMPT_HISTORY_BYTES, MAX_PROMPT_HISTORY_ENTRIES,
    MAX_SESSION_TITLE_CHARS, PromptHistoryItem, StoreError, TrustedWorkspaceFolder,
    validate_session_title,
};
pub use crate::tools::{BackgroundShellInfo, BackgroundShellStatus};
pub use crate::usage::{
    CallCounts, CallUsage, LastCall, PurposeUsage, SessionUsage, UsageFigures, UsagePurpose,
    UsageTotals, WorkUsage, session_usage_lines,
};
#[cfg(test)]
pub(crate) use coordinator::EntryCollaborationBackend;
pub use coordinator::{
    CoordinatorConfig, CoordinatorError, DEFAULT_OPERATION_TIMEOUT_SECS, MessageAgentRequest,
    OperationOutcome, OperationReceipt, ReadAgentResult, SpawnAgentOutcome, SpawnAgentRequest,
};
#[cfg(test)]
pub(crate) use entry::Entry;
pub use host::SessionHost;
pub use managed::ManagedSession;
pub use outcome::WorkOutcome;
pub use repair::{
    AutoRepairEligibility, OriginalBatchPreview, OriginalResultPreview, RepairDiagnosis,
    RepairError, RepairInspection, RepairIssue, RepairIssueKind, RepairMode, RepairPlan,
    RepairSummary, RepairWarningKind, RepairWriteWarning, UnpairedDeclarationPreview,
};
pub use types::{
    ApplicationError, CloseOutcome, ClosePolicy, CommitDisposition, CompactionSettings,
    ContextUsage, HostOptions, Lifecycle, ManagedSubmitRejection, MaterialSnapshot,
    MaterialVersion, OpenReport, PreparedCreate, RewindMode, RewindOutcome, RewindPoint,
    SaveStatus, SavedAgentInspection, SavedAgentSummary, SavedOperationSummary,
    SavedSessionInspection, SavedSessionSummary, SessionCandidate, SessionListing,
    SessionSelectorError, SessionStatus, SessionTarget, UserShellResult, WorkspaceDiffFile,
    WorkspaceDiffReport, WorkspaceDiffSource, WorkspaceDiffStatus, WorkspaceRulesReport,
    resolve_session_selector_from_listings,
};

#[cfg(test)]
mod measurements;
#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod roundtrip_tests;
