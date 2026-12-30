//! MCP servers attached to one open session.
//!
//! A frozen session definition names the MCP servers to connect when the
//! session opens. Each connection becomes a dynamic tool source for the
//! model; the servers' tools are filtered against the frozen allow/exclude
//! lists and bounded to the model-facing naming and result limits before the
//! model sees them. Closing the session closes those connections.
//!
//! MCP servers run as separate processes or remote endpoints with the user's
//! authority. TARS's workspace boundary does not constrain them.

mod client;
pub use client::{ClientMcp, ClientToolBudget};
mod permissions;
mod runtime;
mod scope;
#[cfg(any(test, feature = "test-support"))]
pub mod source;
#[cfg(not(any(test, feature = "test-support")))]
mod source;
mod status;
mod stderr;
mod transport;
mod workspace;

#[cfg(any(test, feature = "test-support"))]
pub use permissions::McpPermissionTable;
pub use permissions::{McpToolAdapter, McpToolInfo, classify_mcp_tool};
pub use runtime::{McpRuntime, McpStartError};
pub use scope::{McpServerScope, ScopedMcpRuntime, ScopedMcpSourceEntry};
pub use status::{
    MAX_MCP_SERVERS, McpReadyToolSummary, McpServerStatus, McpSkippedTool, McpTransport,
};
pub use transport::test_mcp_server_connection;
pub use workspace::{
    LoadedWorkspaceMcp, WorkspaceMcpReport, WorkspaceMcpSnapshot, WorkspaceMcpTrustPrompt,
    load_workspace_mcp_snapshot, workspace_mcp_diff,
};
