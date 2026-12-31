//! Sandboxed workspace tools, handle-relative filesystem access, and external tool resolution.
//!
//! This Ring 2 infrastructure crate owns TARS's handle-relative workspace I/O (`workspace`),
//! external binary checks/installation (`external_tools`), bounded file/diff operations
//! (`operations`, `find`, `diff`), sandboxed search and command runtimes (`search`, `command`),
//! background shell tracking (`background_shell`), interactive `ask_user` prompt handling,
//! and the [`WorkspaceTools`] execution coordinator (`execute`).

#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod ask_user;
pub mod background_shell;
pub mod command;
pub mod control;
pub mod diff;
mod download_support;
pub mod execute;
pub mod external_tools;
pub mod find;
pub mod lifecycle;
pub mod operations;
pub mod parameters;
pub mod protected;
pub mod release_download;
pub mod resources;
pub mod search;
pub mod web_search;
pub mod workspace;

pub use ask_user::AskUserTool;
pub use background_shell::{
    BackgroundShellCompletion, BackgroundShellHooks, BackgroundShellInfo, BackgroundShellRegistry,
    BackgroundShellStatus, read_command_output_tool_definition, stop_command_tool_definition,
};
pub use command::{CommandHandoffContext, CommandRuntime};
pub use diff::{DiffSummary, compute_diff};
#[cfg(any(test, feature = "test-support"))]
pub use execute::TestGate;
pub use execute::{StagedCheckpointFile, WorkspaceTools, workspace_tool_definition};
pub use external_tools::ExternalTools;
pub use lifecycle::{
    ApprovalPreview, BatchPrepareState, CommandPreviewTarget, ExecutionGrant, ManagedTool,
    PrepareRejection, PreparedCall, ReadOnlyManagedTool, ToolCallIntent, managed_tool_metadata,
};
#[cfg(any(test, feature = "test-support"))]
pub use resources::ToolMetrics;
pub use resources::ToolResources;
pub use search::SearchRuntime;
pub use web_search::{
    DeepSeekSearchBackend, WebSearchBackend, WebSearchError, WebSearchSource, WebSearchTool,
    web_search_tool_definition,
};
pub use workspace::{AtomicWriteError, FileIdentity, FileVersion, Workspace, WorkspaceError};
#[cfg(any(unix, windows))]
pub use workspace::{EntryKind, FileStat, WorkspaceDir, WorkspaceDirEntry};
#[cfg(unix)]
pub use workspace::{file_identity_from_stat, map_errno};

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod command_acceptance_tests;
#[cfg(test)]
mod command_runtime_tests;
#[cfg(test)]
mod command_tool_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod find_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod policy_orchestrator_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod search_acceptance_tests;
#[cfg(test)]
mod search_tool_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod suite_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod write_tests;
