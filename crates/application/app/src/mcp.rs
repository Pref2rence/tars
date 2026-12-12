//! MCP servers attached to one open session (re-exported from `tars-extensions`).

// The tests start a stdio fixture process and probe it with `kill`.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;

#[cfg(test)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos")),
    allow(unused_imports)
)]
pub(crate) use tars_extensions::mcp::source;
#[allow(unused_imports)]
pub(crate) use tars_extensions::mcp::{
    LoadedWorkspaceMcp, McpRuntime, McpServerScope, ScopedMcpRuntime, WorkspaceMcpSnapshot,
    load_workspace_mcp_snapshot, workspace_mcp_diff,
};
pub use tars_extensions::mcp::{
    McpReadyToolSummary, McpServerStatus, McpSkippedTool, McpStartError, McpTransport,
    WorkspaceMcpReport, WorkspaceMcpTrustPrompt, test_mcp_server_connection,
};
#[cfg(test)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos")),
    allow(unused_imports)
)]
pub(crate) use tars_extensions::mcp::{McpToolAdapter, McpToolInfo, classify_mcp_tool};
