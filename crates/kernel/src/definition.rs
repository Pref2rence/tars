//! Persistable, credential-free execution choices and their pure validation.

mod code_execution;
mod command;
mod coordinator;
mod mcp;
mod model_profile;
mod narrowing;
mod prelude;
mod tool_search;
mod types;
mod web_search;
mod workspace;

pub use code_execution::CodeExecutionSettings;
pub use command::{CommandNetwork, CommandSettings};
pub use coordinator::{
    CoordinatorSettings, DEFAULT_AGENT_AUTO_WAKEUPS, DEFAULT_AGENT_CONCURRENCY,
    DEFAULT_AGENT_SIBLING_DEBOUNCE_MS, DEFAULT_DELEGATION_MAX_DEPTH,
    DEFAULT_PERSISTENT_RETAINED_WORK_CAPACITY, DEFAULT_SESSION_AGENT_CONCURRENCY,
    MAX_AGENT_AUTO_WAKEUPS, MAX_AGENT_CONCURRENCY, MAX_AGENT_SIBLING_DEBOUNCE_MS,
    MAX_AGENT_TIMEOUT_SECS, MAX_DELEGATION_DEPTH, MAX_SESSION_AGENT_CONCURRENCY,
    MIN_AGENT_AUTO_WAKEUPS, MIN_AGENT_CONCURRENCY, MIN_AGENT_SIBLING_DEBOUNCE_MS,
    MIN_AGENT_TIMEOUT_SECS, MIN_DELEGATION_DEPTH, MIN_SESSION_AGENT_CONCURRENCY,
};
pub use mcp::{
    McpApproval, McpServerConfig, McpToolSetting, expand_template, expand_template_recording,
    is_tchar, is_transport_header, redact_substitutions, valid_header_name,
    valid_header_value_template, valid_server_id, valid_url_template, validate_template,
};
pub use model_profile::{ModelLimits, ModelProfile};
pub use narrowing::{
    ChildModelOverride, ChildNarrowingRequest, NarrowingError, check_permission_mode_narrowing,
    narrow_child_definition, permission_mode_rank,
};
pub use prelude::{DynamicCustomSlot, PreludeDefinition, StaticCustomSlot, SystemPromptMode};
pub use tool_search::{
    DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_BYTES, DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_TOOLS,
    ToolSearchConfig, ToolSearchMode, ToolSearchOverrides,
};
pub use types::{
    CredentialRef, DEFAULT_OPERATION_TIMEOUT_SECS, DefinitionError, MAX_COMPACT_THRESHOLD,
    MIN_COMPACT_THRESHOLD, ModelSwitchOutcome, ModelSwitchTarget, Provider, RenderOptions,
    STANDARD_INPUT_MODALITIES, STANDARD_REASONING_EFFORTS, SavedSessionSummary, SessionDefinition,
    SessionModelOverride, Temperature, apply_reasoning_effort, apply_web_search_to_extra_tools,
    canonical_input_modalities, canonical_reasoning_efforts, canonicalize_known_effort,
    default_native_web_search_tool, is_all_standard_efforts, is_deepseek_official_endpoint,
    is_native_web_search_tool, limit_exceeds, min_limit, normalize_input_modalities,
    normalize_reasoning_efforts, supports_input_modality, valid_credential_name,
    valid_environment_name, valid_http_endpoint, validate_effort_for_model, validate_extra_tools,
    validate_input_modality, validate_reasoning_effort,
};
pub use web_search::{
    DEEPSEEK_SEARCH_API_ENDPOINT, DEFAULT_WEB_SEARCH_MAX_RESULTS, DEFAULT_WEB_SEARCH_SUMMARY_CHARS,
    DEFAULT_WEB_SEARCH_TIMEOUT_SECS, MAX_WEB_SEARCH_RESULTS, MAX_WEB_SEARCH_SUMMARY_CHARS,
    MAX_WEB_SEARCH_TIMEOUT_SECS, MIN_WEB_SEARCH_SUMMARY_CHARS, WebSearchConfig,
    WebSearchProviderKind, normalize_deepseek_search_endpoint,
};
pub use workspace::{BuiltinTool, WorkspaceTool, WorkspaceToolLimits, WriteToolLimits};

#[cfg(test)]
mod tests;
