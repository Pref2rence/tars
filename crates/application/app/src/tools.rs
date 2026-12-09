//! Workspace filesystem tools with bounded operations and work-owned cleanup
//! (re-exported from `tars-tools`, plus `code_execution` QuickJS sandbox).

pub(crate) mod code_execution;

pub(crate) use tars_tools::{
    ask_user, background_shell, command, diff, execute, lifecycle, parameters, resources, search,
};
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) use tars_tools::{find, operations};

pub(crate) use ask_user::AskUserTool;
pub(crate) use background_shell::{
    BackgroundShellCompletion, BackgroundShellHooks, BackgroundShellRegistry,
    read_command_output_tool_definition, stop_command_tool_definition,
};
pub use background_shell::{BackgroundShellInfo, BackgroundShellStatus};
pub(crate) use command::{CommandHandoffContext, CommandRuntime};
pub(crate) use search::SearchRuntime;

pub use diff::{DiffSummary, compute_diff};
pub(crate) use execute::StagedCheckpointFile;
#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(crate) use execute::TestGate;
pub use execute::WorkspaceTools;
pub(crate) use execute::workspace_tool_definition;
pub(crate) use lifecycle::ExecutionGrant;
#[cfg(test)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos")),
    allow(unused_imports)
)]
pub(crate) use lifecycle::{
    BatchPrepareState, ManagedTool, ReadOnlyManagedTool, ToolCallIntent, managed_tool_metadata,
};
#[cfg(test)]
#[allow(unused_imports)]
pub use resources::ToolMetrics;
pub use resources::ToolResources;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod command_acceptance_tests;
#[cfg(test)]
mod command_runtime_tests;
#[cfg(test)]
mod command_tool_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod find_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod search_acceptance_tests;
#[cfg(test)]
mod search_tool_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod write_tests;
