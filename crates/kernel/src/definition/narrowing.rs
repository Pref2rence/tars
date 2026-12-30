//! Monotonic capability and permission narrowing (`child <= parent`) for child agents.

use super::{
    CodeExecutionSettings, CommandNetwork, CommandSettings, CredentialRef, DefinitionError,
    Provider, SessionDefinition, Temperature, WorkspaceTool, WorkspaceToolLimits, WriteToolLimits,
};
use crate::policy::PermissionMode;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// Optional model and generation parameter overrides for a child agent.
///
/// Applying a [`ChildModelOverride`] never widens any tool, workspace, resource-limit,
/// or permission-mode boundary on the resulting [`SessionDefinition`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChildModelOverride {
    /// Override wire protocol provider.
    pub provider: Option<Provider>,
    /// Override model identifier.
    pub model: Option<String>,
    /// Override endpoint (`Some(None)` clears the parent endpoint; `None` inherits parent).
    pub endpoint: Option<Option<String>>,
    /// Override credential environment reference.
    pub credential: Option<CredentialRef>,
    /// Override generated token cap (`Some(None)` clears parent cap; `None` inherits parent).
    pub max_output_tokens: Option<Option<u32>>,
    /// Override reasoning effort (`Some(None)` clears parent setting; `None` inherits parent).
    pub reasoning_effort: Option<Option<String>>,
    /// Override enabled reasoning efforts (`Some(None)` resets to all standard levels; `None` inherits parent).
    pub enabled_reasoning_efforts: Option<Option<Vec<String>>>,
    /// Override supported input modalities (`Some(None)` resets to unrestricted; `None` inherits parent).
    pub input_modalities: Option<Option<Vec<String>>>,
    /// Override sampling temperature (`Some(None)` clears parent setting; `None` inherits parent).
    pub temperature: Option<Option<Temperature>>,
    /// Override extra top-level JSON request fields.
    pub extra_body: Option<serde_json::Map<String, serde_json::Value>>,
    /// Override provider-native extra tools.
    pub extra_tools: Option<Vec<serde_json::Value>>,
    /// Override explicit web-search toggle (`Some(None)` clears parent toggle; `None` inherits parent).
    pub web_search: Option<Option<bool>>,
    /// Override context window (`Some(None)` clears parent setting; `None` inherits parent).
    pub context_window: Option<Option<u64>>,
    /// Override retry attempt count (`Some(None)` clears parent setting; `None` inherits parent).
    pub max_model_attempts: Option<Option<u32>>,
    /// Override protocol render options.
    pub render_options: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Requested child capability bounds validated monotonically against a parent definition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChildNarrowingRequest {
    /// Optional model/generation override; never alters tool or permission capabilities.
    pub model_override: Option<ChildModelOverride>,
    /// Optional workspace root (`None` inherits parent; `Some(None)` disables workspace & tools).
    pub workspace_root: Option<Option<PathBuf>>,
    /// Optional subset of `parent.tools` (`None` inherits parent).
    pub tools: Option<Vec<WorkspaceTool>>,
    /// Optional tightened workspace tool limits (`None` inherits parent).
    pub tool_limits: Option<WorkspaceToolLimits>,
    /// Optional tightened write tool limits (`None` inherits parent; `Some(None)` clears).
    pub write_limits: Option<Option<WriteToolLimits>>,
    /// Optional tightened command settings (`None` inherits parent; `Some(None)` clears).
    pub command: Option<Option<CommandSettings>>,
    /// Optional tightened code-execution settings (`None` inherits parent; `Some(None)` clears).
    pub code_execution: Option<Option<CodeExecutionSettings>>,
    /// Optional subset of `parent.mcp_servers` identifiers (`None` inherits parent).
    pub mcp_server_ids: Option<Vec<String>>,
    /// Child preferences may only tighten the inherited budget.
    pub tool_search: Option<super::ToolSearchOverrides>,
    /// Optional tightened model round ceiling (`<= parent.max_model_rounds`).
    pub max_model_rounds: Option<u32>,
    /// Optional tightened tool call ceiling (`<= parent.max_tool_calls`).
    pub max_tool_calls: Option<u32>,
    /// Optional tightened operation timeout (`<= parent.work_timeout_secs` when parent sets one).
    pub work_timeout_secs: Option<u64>,
    /// Optional tightened permission mode (`child <= parent`).
    pub permission_mode: Option<PermissionMode>,
}

/// Error returned when a child agent request attempts to escalate or violate definition bounds.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NarrowingError {
    /// Child increased the inherited deferred or pinned tool budget.
    #[error("child tool_search cannot increase the parent budget or weaken deferral")]
    ToolBudgetEscalation,
    /// Child requested a workspace root when parent had none, used `..`, or escaped parent root.
    #[error("child workspace_root cannot exceed or escape parent workspace_root")]
    WorkspaceEscalation,
    /// Child requested enabled workspace tools while disabling `workspace_root`.
    #[error("workspace_root cannot be disabled while workspace tools remain enabled")]
    WorkspaceRequiredForTools,
    /// Child tool list contained duplicates.
    #[error("child tool selection contains a duplicate")]
    DuplicateTool,
    /// Child requested a workspace tool not present in the parent definition.
    #[error("child cannot enable workspace tool '{}' absent from parent", .0.name())]
    ToolEscalation(WorkspaceTool),
    /// Child requested workspace tool limits exceeding the parent bounds.
    #[error("child tool_limits cannot exceed parent bounds")]
    ToolLimitsEscalation,
    /// Child requested write tool limits when parent had none or exceeding parent bounds.
    #[error("child write_limits cannot exceed parent bounds")]
    WriteLimitsEscalation,
    /// Child requested command settings without parent `run_command`/settings or with wider network/timeouts.
    #[error("child command settings cannot exceed parent bounds")]
    CommandSettingsEscalation,
    /// Child requested code-execution settings when parent had none or exceeding parent bounds.
    #[error("child code_execution settings cannot exceed parent bounds")]
    CodeExecutionEscalation,
    /// Child requested duplicate MCP server identifiers.
    #[error("child mcp_server_ids contains duplicate server '{0}'")]
    DuplicateMcpServer(String),
    /// Child requested an MCP server identifier not present in the parent definition.
    #[error("child cannot enable MCP server '{0}' absent from parent")]
    UnknownMcpServer(String),
    /// Child requested more model rounds than the parent permits.
    #[error("child max_model_rounds ({child}) cannot exceed parent ({parent})")]
    RoundLimitEscalation {
        /// Parent ceiling.
        parent: u32,
        /// Requested child ceiling.
        child: u32,
    },
    /// Child requested more tool calls than the parent permits.
    #[error("child max_tool_calls ({child}) cannot exceed parent ({parent})")]
    ToolCallLimitEscalation {
        /// Parent ceiling.
        parent: u32,
        /// Requested child ceiling.
        child: u32,
    },
    /// Child requested a longer work timeout than the parent permits.
    #[error("child work_timeout_secs ({child}) cannot exceed parent ({parent})")]
    TimeoutEscalation {
        /// Parent timeout in seconds.
        parent: u64,
        /// Requested child timeout in seconds.
        child: u64,
    },
    /// Child requested a permission mode less strict than the parent's active mode.
    #[error("child permission mode '{child}' cannot exceed parent '{parent}'")]
    PermissionModeEscalation {
        /// Parent's active permission mode.
        parent: PermissionMode,
        /// Requested child permission mode.
        child: PermissionMode,
    },
    /// Resulting child definition failed [`SessionDefinition::validate`].
    #[error("narrowed child definition is invalid: {0}")]
    InvalidChildDefinition(#[from] DefinitionError),
}

/// Monotonic strictness rank for [`PermissionMode`] (`ReadOnly < Ask < WorkspaceAccess < FullAccess`).
pub const fn permission_mode_rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::ReadOnly => 0,
        PermissionMode::Ask => 1,
        PermissionMode::WorkspaceAccess => 2,
        PermissionMode::FullAccess => 3,
    }
}

/// Verify that `child` is at least as strict as `parent_active`.
pub fn check_permission_mode_narrowing(
    parent_active: PermissionMode,
    child: PermissionMode,
) -> Result<(), NarrowingError> {
    if permission_mode_rank(child) > permission_mode_rank(parent_active) {
        return Err(NarrowingError::PermissionModeEscalation {
            parent: parent_active,
            child,
        });
    }
    Ok(())
}

fn write_limits_lte(child: WriteToolLimits, parent: WriteToolLimits) -> bool {
    child.max_edit_file_bytes <= parent.max_edit_file_bytes
        && child.max_write_bytes <= parent.max_write_bytes
        && child.max_edit_segments <= parent.max_edit_segments
}

fn command_settings_lte(child: CommandSettings, parent: CommandSettings) -> bool {
    !(parent.network == CommandNetwork::None && child.network == CommandNetwork::Open)
        && child.default_timeout_secs <= parent.default_timeout_secs
        && child.max_timeout_secs <= parent.max_timeout_secs
}

fn clean_lexical_absolute_path(path: &Path) -> Result<PathBuf, NarrowingError> {
    if !path.is_absolute() {
        return Err(NarrowingError::WorkspaceEscalation);
    }
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => return Err(NarrowingError::WorkspaceEscalation),
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                cleaned.push(component.as_os_str());
            }
        }
    }
    Ok(cleaned)
}

/// Derive a child [`SessionDefinition`] from `parent` and `req`, rejecting any capability,
/// workspace, resource-limit, or permission escalation.
pub fn narrow_child_definition(
    parent: &SessionDefinition,
    req: &ChildNarrowingRequest,
) -> Result<SessionDefinition, NarrowingError> {
    let mut child = parent.clone();

    if let Some(model_override) = &req.model_override {
        let provider_changed = model_override
            .provider
            .is_some_and(|provider| provider != parent.provider);
        if let Some(provider) = model_override.provider {
            child.provider = provider;
        }
        if let Some(model) = &model_override.model {
            child.model = model.clone();
        }
        if let Some(endpoint) = &model_override.endpoint {
            child.endpoint = endpoint.clone();
        }
        if let Some(credential) = &model_override.credential {
            child.credential = credential.clone();
        }
        if let Some(max_output_tokens) = model_override.max_output_tokens {
            child.max_output_tokens = max_output_tokens;
        }
        if let Some(reasoning_effort) = &model_override.reasoning_effort {
            child.reasoning_effort = reasoning_effort.clone();
        }
        if let Some(enabled_efforts) = &model_override.enabled_reasoning_efforts {
            child.enabled_reasoning_efforts = enabled_efforts.clone();
        }
        if let Some(input_modalities) = &model_override.input_modalities {
            child.input_modalities = input_modalities.clone();
        }
        if let Some(temperature) = model_override.temperature {
            child.temperature = temperature;
        }
        if let Some(extra_body) = &model_override.extra_body {
            child.extra_body = extra_body.clone();
        }
        if let Some(extra_tools) = &model_override.extra_tools {
            child.extra_tools = extra_tools.clone();
        }
        if let Some(web_search) = model_override.web_search {
            child.web_search = web_search;
        }
        if let Some(context_window) = model_override.context_window {
            child.context_window = context_window;
        }
        if let Some(max_model_attempts) = model_override.max_model_attempts {
            child.max_model_attempts = max_model_attempts;
        }
        if let Some(render_options) = &model_override.render_options {
            child.render_options = render_options.clone();
        } else if provider_changed {
            child.render_options.clear();
        }
    }

    let workspace_explicitly_disabled = matches!(req.workspace_root, Some(None));
    match &req.workspace_root {
        None => {}
        Some(None) => {
            child.workspace_root = None;
        }
        Some(Some(requested_root)) => {
            let Some(parent_root) = &parent.workspace_root else {
                return Err(NarrowingError::WorkspaceEscalation);
            };
            let norm_parent = clean_lexical_absolute_path(parent_root)?;
            let norm_child = clean_lexical_absolute_path(requested_root)?;
            if !norm_child.starts_with(&norm_parent) {
                return Err(NarrowingError::WorkspaceEscalation);
            }
            child.workspace_root = Some(norm_child);
        }
    }

    match &req.tools {
        None => {
            if workspace_explicitly_disabled {
                child.tools.clear();
                child.write_limits = None;
                child.command = None;
            }
        }
        Some(requested_tools) => {
            if !requested_tools.is_empty() && child.workspace_root.is_none() {
                return Err(NarrowingError::WorkspaceRequiredForTools);
            }
            let mut seen = HashSet::with_capacity(requested_tools.len());
            for &tool in requested_tools {
                if !seen.insert(tool) {
                    return Err(NarrowingError::DuplicateTool);
                }
                if !parent.tools.contains(&tool) {
                    return Err(NarrowingError::ToolEscalation(tool));
                }
            }
            child.tools = requested_tools.clone();
            if workspace_explicitly_disabled {
                child.write_limits = None;
                child.command = None;
            }
        }
    }

    if let Some(limits) = &req.tool_limits {
        limits.validate()?;
        let p = &parent.tool_limits;
        if limits.max_concurrent_operations > p.max_concurrent_operations
            || limits.call_timeout_secs > p.call_timeout_secs
            || limits.max_output_bytes > p.max_output_bytes
            || limits.max_directory_entries > p.max_directory_entries
            || limits.max_file_scan_bytes > p.max_file_scan_bytes
            || limits.max_search_files > p.max_search_files
            || limits.max_search_depth > p.max_search_depth
            || limits.max_search_scan_bytes > p.max_search_scan_bytes
            || limits.max_search_matches > p.max_search_matches
        {
            return Err(NarrowingError::ToolLimitsEscalation);
        }
        child.tool_limits = limits.clone();
    }

    let parent_has_write = parent
        .tools
        .iter()
        .any(|t| matches!(t, WorkspaceTool::WriteFile | WorkspaceTool::EditFile));
    let child_has_write = child
        .tools
        .iter()
        .any(|t| matches!(t, WorkspaceTool::WriteFile | WorkspaceTool::EditFile));
    let parent_effective_write = parent
        .write_limits
        .or_else(|| parent_has_write.then(WriteToolLimits::default));

    if child_has_write {
        match req.write_limits {
            None => {}
            Some(None) => {
                let Some(pwl) = parent_effective_write else {
                    return Err(NarrowingError::WriteLimitsEscalation);
                };
                if !write_limits_lte(WriteToolLimits::default(), pwl) {
                    return Err(NarrowingError::WriteLimitsEscalation);
                }
                child.write_limits = None;
            }
            Some(Some(wl)) => {
                let Some(pwl) = parent_effective_write else {
                    return Err(NarrowingError::WriteLimitsEscalation);
                };
                wl.validate()?;
                if !write_limits_lte(wl, pwl) {
                    return Err(NarrowingError::WriteLimitsEscalation);
                }
                child.write_limits = Some(wl);
            }
        }
    } else {
        match req.write_limits {
            None | Some(None) => {
                child.write_limits = None;
            }
            Some(Some(wl)) => {
                if child.workspace_root.is_none() {
                    return Err(NarrowingError::WriteLimitsEscalation);
                }
                let Some(pwl) = parent_effective_write else {
                    return Err(NarrowingError::WriteLimitsEscalation);
                };
                wl.validate()?;
                if !write_limits_lte(wl, pwl) {
                    return Err(NarrowingError::WriteLimitsEscalation);
                }
                child.write_limits = Some(wl);
            }
        }
    }

    if child.tools.contains(&WorkspaceTool::RunCommand) {
        let parent_effective_cmd = parent
            .effective_command_settings()
            .ok_or(NarrowingError::CommandSettingsEscalation)?;
        match req.command {
            None => {}
            Some(None) => {
                if !command_settings_lte(CommandSettings::default(), parent_effective_cmd) {
                    return Err(NarrowingError::CommandSettingsEscalation);
                }
                child.command = None;
            }
            Some(Some(cmd)) => {
                cmd.validate()?;
                if !command_settings_lte(cmd, parent_effective_cmd) {
                    return Err(NarrowingError::CommandSettingsEscalation);
                }
                child.command = Some(cmd);
            }
        }
    } else {
        match req.command {
            None | Some(None) => {
                child.command = None;
            }
            Some(Some(_)) => {
                return Err(NarrowingError::CommandSettingsEscalation);
            }
        }
    }

    match req.code_execution {
        None => {}
        Some(None) => {
            child.code_execution = None;
        }
        Some(Some(ce)) => {
            ce.validate()?;
            if let Some(pce) = parent.code_execution {
                if ce.timeout_secs > pce.timeout_secs
                    || ce.memory_limit_bytes > pce.memory_limit_bytes
                    || ce.stack_limit_bytes > pce.stack_limit_bytes
                    || ce.max_subcalls > pce.max_subcalls
                    || ce.max_concurrency > pce.max_concurrency
                    || ce.max_output_bytes > pce.max_output_bytes
                {
                    return Err(NarrowingError::CodeExecutionEscalation);
                }
            } else {
                // Read-only composition (`run_code` over existing read-only tools)
                // does not widen filesystem or execution privileges for strictly
                // read-only children using default resource bounds.
                let is_strictly_readonly = req.permission_mode == Some(PermissionMode::ReadOnly)
                    && child.command.is_none()
                    && child.write_limits.is_none()
                    && child.tools.iter().all(|t| t.is_readonly());
                if !is_strictly_readonly || ce != CodeExecutionSettings::default() {
                    return Err(NarrowingError::CodeExecutionEscalation);
                }
            }
            child.code_execution = Some(ce);
        }
    }

    if let Some(policy) = &req.tool_search {
        policy.apply(&mut child.tool_search);
        let base = &parent.tool_search;
        let next = &child.tool_search;
        if next.max_dynamic_tools > base.max_dynamic_tools
            || next.pinned_tools.len() > base.pinned_tools.len()
            || (next.mode != base.mode
                && next.mode != super::ToolSearchMode::Always
                && base.mode != super::ToolSearchMode::Off)
        {
            return Err(NarrowingError::ToolBudgetEscalation);
        }
    }
    if let Some(mcp_ids) = &req.mcp_server_ids {
        let mut seen = HashSet::with_capacity(mcp_ids.len());
        let mut selected = Vec::with_capacity(mcp_ids.len());
        for id in mcp_ids {
            if !seen.insert(id.as_str()) {
                return Err(NarrowingError::DuplicateMcpServer(id.clone()));
            }
            let Some(config) = parent.mcp_servers.iter().find(|s| &s.id == id) else {
                return Err(NarrowingError::UnknownMcpServer(id.clone()));
            };
            selected.push(config.clone());
        }
        child.mcp_servers = selected;
    }

    if let Some(rounds) = req.max_model_rounds {
        if let Some(parent_rounds) = parent.max_model_rounds
            && rounds > parent_rounds
        {
            return Err(NarrowingError::RoundLimitEscalation {
                parent: parent_rounds,
                child: rounds,
            });
        }
        child.max_model_rounds = Some(rounds);
    }

    if let Some(tool_calls) = req.max_tool_calls {
        if let Some(parent_calls) = parent.max_tool_calls
            && tool_calls > parent_calls
        {
            return Err(NarrowingError::ToolCallLimitEscalation {
                parent: parent_calls,
                child: tool_calls,
            });
        }
        child.max_tool_calls = Some(tool_calls);
    }

    if let Some(timeout) = req.work_timeout_secs {
        if let Some(parent_timeout) = parent.work_timeout_secs
            && timeout > parent_timeout
        {
            return Err(NarrowingError::TimeoutEscalation {
                parent: parent_timeout,
                child: timeout,
            });
        }
        child.work_timeout_secs = Some(timeout);
    }

    if let Some(mode) = req.permission_mode {
        check_permission_mode_narrowing(parent.initial_permission_mode(), mode)?;
        child.permission_mode = (mode != PermissionMode::Ask).then_some(mode);
    }

    child.validate()?;
    Ok(child)
}

#[cfg(test)]
mod tests;
