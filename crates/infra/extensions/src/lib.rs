//! External extensions (MCP server runtime + trust-gated `.tars/mcp.json`) and
//! QuickJS-NG sandboxed read-only `run_code` orchestration for TARS.

#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod code_execution;
pub mod mcp;

pub use code_execution::{
    BuiltinBindings, MAX_CODE_BYTES, ReadOnlySubcallProvider, RunCodeTool, SandboxToolDescriptor,
    SandboxToolSummary, SubcallError, SubcallHost, SubcallStats, run_code_tool_definition,
};
pub use mcp::{
    LoadedWorkspaceMcp, MAX_MCP_SERVERS, McpReadyToolSummary, McpRuntime, McpServerScope,
    McpServerStatus, McpSkippedTool, McpStartError, McpToolAdapter, McpToolInfo, McpTransport,
    ScopedMcpRuntime, WorkspaceMcpReport, WorkspaceMcpSnapshot, WorkspaceMcpTrustPrompt,
    classify_mcp_tool, load_workspace_mcp_snapshot, test_mcp_server_connection, workspace_mcp_diff,
};

#[cfg(test)]
mod code_execution_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod mcp_tests;
