//! External extensions (MCP server runtime + trust-gated `.tars/mcp.json`) and
//! QuickJS-NG sandboxed read-only `run_code` orchestration for TARS.

#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod code_execution;
pub mod mcp;
pub mod tool_search;

pub use code_execution::{
    BuiltinBindings, MAX_CODE_BYTES, ReadOnlySubcallProvider, RunCodeTool, SandboxToolDescriptor,
    SandboxToolSummary, SubcallError, SubcallHost, SubcallStats, run_code_tool_definition,
};
pub use mcp::{
    LoadedWorkspaceMcp, MAX_MCP_SERVERS, McpReadyToolSummary, McpRuntime, McpServerScope,
    McpServerStatus, McpSkippedTool, McpStartError, McpToolAdapter, McpToolInfo, McpTransport,
    ScopedMcpRuntime, ScopedMcpSourceEntry, WorkspaceMcpReport, WorkspaceMcpSnapshot,
    WorkspaceMcpTrustPrompt, classify_mcp_tool, load_workspace_mcp_snapshot,
    test_mcp_server_connection, workspace_mcp_diff,
};
pub use tool_search::{
    ActivatedToolsState, DEFAULT_TOOL_SEARCH_LIMIT, DEFERRED_TOOLS_REMINDER_KIND,
    DeferredMcpSource, DeferredToolCatalog, DeferredToolEntry, DeferredToolIndexContributor,
    MAX_QUERY_BYTES, MAX_REGEX_DFA_SIZE_BYTES, MAX_REGEX_SIZE_BYTES, MAX_TOOL_SEARCH_LIMIT,
    SearchError, SearchOutcome, SearchQuery, TOOL_SEARCH_TOOL_NAME, ToolSearchTool,
    search_deferred_tools, serialized_tool_definition_bytes, tokenize_identifier,
    tool_search_tool_definition,
};

#[cfg(test)]
mod code_execution_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod mcp_tests;
