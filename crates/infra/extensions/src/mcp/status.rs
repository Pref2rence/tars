//! Bounded, display-safe runtime state and limits for MCP servers.

use tars_kernel::definition::McpApproval;
use tars_kernel::policy::escape_untrusted_text;

/// Maximum number of MCP servers allowed in one session (definition + workspace combined).
pub const MAX_MCP_SERVERS: usize = 8;

/// Longest failure reason retained for display, in bytes.
pub(crate) const MAX_REASON_BYTES: usize = 512;
/// Longest ready tool description retained for display, in bytes.
pub(crate) const MAX_DESCRIPTION_BYTES: usize = 512;
/// Longest skipped or ready tool name retained for display, in bytes.
pub(crate) const MAX_NAME_BYTES: usize = 512;
/// Most ready tools retained per server.
pub(crate) const MAX_READY_TOOLS: usize = 128;
/// Most skipped tools retained per server.
pub(crate) const MAX_SKIPPED_TOOLS: usize = 128;

/// Transport used by one MCP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpTransport {
    /// Local child process communicating over standard input/output.
    Stdio,
    /// Remote HTTP(S) endpoint.
    Http,
}

impl McpTransport {
    /// Canonical lowercase transport label (`"stdio"` or `"http"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
        }
    }
}

impl std::fmt::Display for McpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Summary of one model-visible MCP tool offered by a connected server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpReadyToolSummary {
    /// Model-facing tool name (`mcp_<server>_<tool>`), bounded and escaped for display.
    pub name: String,
    /// Tool description advertised by the server, bounded, redacted, and escaped onto one line.
    pub description: String,
    /// Resolved approval policy for this tool (`Prompt`, `Writes`, or `Approve`).
    pub approval: McpApproval,
}

/// Runtime state of one MCP server attached to an open session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerStatus {
    /// Server id from the frozen session definition or trusted workspace MCP config.
    pub id: String,
    /// Transport used by this server (`stdio` or `http`).
    pub transport: McpTransport,
    /// Whether this server is currently enabled in the session.
    pub enabled: bool,
    /// Whether the connection is established and its filtered tool list is usable.
    pub ready: bool,
    /// Why the server is unusable, bounded to 512 bytes on a
    /// UTF-8 boundary with control characters escaped; `None` while ready.
    pub reason: Option<String>,
    /// Model-visible ready tools offered by this server, at most 128 entries.
    pub ready_tools: Vec<McpReadyToolSummary>,
    /// Tools excluded from the model-visible list, at most 128 entries.
    pub skipped_tools: Vec<McpSkippedTool>,
}

/// One MCP tool excluded from the model-visible tool list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpSkippedTool {
    /// Model-facing tool name, bounded and escaped for display.
    pub name: String,
    /// Why the tool was excluded, such as `not enabled`, `disabled`,
    /// `invalid name`, `too long` or `name collision`.
    pub reason: String,
}

/// Escape control characters and fold line breaks so a status stays on one line.
pub(crate) fn single_line(text: &str) -> String {
    escape_untrusted_text(text)
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

/// Truncate on a UTF-8 character boundary so the result is at most `limit` bytes.
pub(crate) fn truncate_utf8(mut text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

/// Bound a failure reason for display.
pub(crate) fn bounded_reason(text: &str) -> String {
    truncate_utf8(single_line(text), MAX_REASON_BYTES)
}

/// Bound a tool description for display.
pub(crate) fn bounded_description(text: &str) -> String {
    truncate_utf8(single_line(text), MAX_DESCRIPTION_BYTES)
}

/// Bound a tool name for display.
pub(crate) fn bounded_name(text: &str) -> String {
    truncate_utf8(single_line(text), MAX_NAME_BYTES)
}
