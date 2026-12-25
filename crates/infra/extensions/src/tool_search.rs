//! Source-agnostic deferred tool catalog, search engine, gating source, and `tool_search` tool.

mod catalog;
mod reminder;
mod search;
mod source;
mod state;
mod tool;

pub use catalog::{DeferredToolCatalog, DeferredToolEntry, serialized_tool_definition_bytes};
pub use reminder::{DEFERRED_TOOLS_REMINDER_KIND, DeferredToolIndexContributor};
pub use search::{
    DEFAULT_TOOL_SEARCH_LIMIT, MAX_QUERY_BYTES, MAX_REGEX_DFA_SIZE_BYTES, MAX_REGEX_SIZE_BYTES,
    MAX_TOOL_SEARCH_LIMIT, SearchError, SearchOutcome, SearchQuery, search_deferred_tools,
    tokenize_identifier,
};
pub use source::DeferredMcpSource;
pub use state::ActivatedToolsState;
pub use tool::{TOOL_SEARCH_TOOL_NAME, ToolSearchTool, tool_search_tool_definition};

#[cfg(test)]
mod tests;
