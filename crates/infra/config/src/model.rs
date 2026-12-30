//! Profile schemas, CLI/API overrides, and comma-separated selection parsers.

mod resolve;

pub(crate) use resolve::*;

use crate::error::ConfigError;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use tars_kernel::definition::{
    CodeExecutionSettings, CommandNetwork, CommandSettings, CredentialRef, DynamicCustomSlot,
    ModelLimits, ModelProfile, Provider, Temperature, ToolSearchConfig, ToolSearchMode,
    WorkspaceTool, WorkspaceToolLimits, WriteToolLimits, is_all_standard_efforts,
    normalize_input_modalities, normalize_reasoning_efforts, valid_server_id,
    validate_effort_for_model,
};
use tars_kernel::policy::PermissionMode;

/// Override for the static custom prompt (`--system` or `--system-file`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StaticCustomOverride {
    /// Inline system prompt text.
    Inline(String),
    /// File path resolved relative to the current working directory.
    File(PathBuf),
}

/// Override for the dynamic custom context (`--dynamic-context` or `--dynamic-context-file`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DynamicCustomOverride {
    /// Inline dynamic context text.
    Inline(String),
    /// File path resolved relative to the current working directory.
    File(PathBuf),
}

/// Entry-point overrides for prelude slots and skill discovery.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreludeOverrides {
    /// Explicit override for `tars:prelude:static-custom`.
    pub static_custom: Option<StaticCustomOverride>,
    /// Explicit override for `tars:prelude:dynamic-custom`.
    pub dynamic_custom: Option<DynamicCustomOverride>,
    /// Optional replacement list of skill directories (resolved relative to CWD).
    pub skill_dirs: Option<Vec<PathBuf>>,
    /// Additional skill directories appended after configured dirs and before workspace skills.
    pub extra_skill_dirs: Vec<PathBuf>,
    /// Override for whether `<workspace_root>/.tars/skills` is scanned.
    pub include_workspace_skills: Option<bool>,
    /// Override for whether skills discovery and `load_skill` are enabled.
    pub skills_enabled: Option<bool>,
    /// Optional replacement list of agent directories (resolved relative to CWD).
    pub agent_dirs: Option<Vec<PathBuf>>,
    /// Additional agent directories appended after configured dirs and before workspace agents.
    pub extra_agent_dirs: Vec<PathBuf>,
    /// Override for whether `<workspace_root>/.tars/agents` is scanned.
    pub include_workspace_agents: Option<bool>,
    /// Override for whether agent discovery, `<available_agents>`, and collaboration tools are enabled.
    pub agents_enabled: Option<bool>,
}

/// Explicit entry-point choices layered over a selected model preset.
#[derive(Default)]
pub struct DefinitionOverrides {
    /// Explicit wire protocol.
    pub provider: Option<Provider>,
    /// Explicit model identifier.
    pub model: Option<String>,
    /// Explicit full endpoint URL.
    pub endpoint: Option<String>,
    /// Explicit credential store entry name, never its secret value.
    pub credential: Option<String>,
    /// Explicit credential environment variable name, never its value.
    pub api_key_env: Option<String>,
    /// Explicit work deadline in seconds, restricted to 1..=86400.
    pub timeout_secs: Option<u64>,
    /// Explicit retained work count.
    pub capacity: Option<usize>,
    /// Explicit model invocation limit.
    pub max_model_rounds: Option<u32>,
    /// Explicit tool declaration limit.
    pub max_tool_calls: Option<u32>,
    /// Explicit output token limit per model call.
    pub max_output_tokens: Option<u32>,
    /// Explicit model context window in tokens; None leaves it unknown.
    pub context_window: Option<u64>,
    /// Explicit initial automatic-compaction switch.
    pub auto_compact: Option<bool>,
    /// Explicit initial automatic-compaction trigger percentage.
    pub compact_threshold: Option<u8>,
    /// Explicit initial prompt-caching switch.
    pub prompt_cache: Option<bool>,
    /// Explicit reasoning effort, sent to the provider as written.
    pub reasoning_effort: Option<String>,
    /// Explicitly clear any profile default `reasoning_effort` (e.g. `--effort default`).
    pub clear_reasoning_effort: bool,
    /// Explicit sampling temperature in `0.0..=2.0` (`0.0..=1.0` for Anthropic).
    pub temperature: Option<f32>,
    /// Explicit extra request fields; replaces the preset's as a whole.
    pub extra_body: Option<serde_json::Map<String, serde_json::Value>>,
    /// Explicit provider-native extra tools; replaces the preset's as a whole.
    pub extra_tools: Option<Vec<serde_json::Value>>,
    /// Explicit web-search toggle (`Some(true)` / `Some(false)`).
    pub web_search: Option<bool>,
    /// Explicit total model calls per invocation on transient failure.
    pub max_model_attempts: Option<u32>,
    /// Explicit protocol render options; replaces the preset's as a whole.
    pub render_options: Option<serde_json::Map<String, serde_json::Value>>,
    /// Explicit root resolved relative to the current directory at resolution time.
    pub workspace_root: Option<PathBuf>,
    /// Explicit selected tools; Some(empty) disables preset tools.
    pub tools: Option<Vec<WorkspaceTool>>,
    /// Explicit effective tool limits, which may only lower supported bounds.
    pub tool_limits: Option<WorkspaceToolLimits>,
    /// Explicit effective write tool limits, which may only lower supported bounds.
    pub write_limits: Option<WriteToolLimits>,
    /// Explicit command-tool network; other command settings come from the preset.
    pub command_network: Option<CommandNetwork>,
    /// Explicit initial permission mode.
    pub permission_mode: Option<PermissionMode>,
    /// Explicit MCP server ids; Some(empty) disables preset servers.
    pub mcp: Option<Vec<String>>,
    /// Explicit prelude and skills overrides.
    pub prelude: PreludeOverrides,
    /// Explicit switch enabling or disabling read-only `run_code` (`--code-execution` / `--no-code-execution`).
    pub code_execution_enabled: Option<bool>,
    /// Explicit code-execution limits override.
    pub code_execution: Option<CodeExecutionSettings>,
    /// Explicit `tool_search` mode override (`--tool-search auto|always|off`).
    pub tool_search: Option<ToolSearchMode>,
    /// Trusted workspace then agent preferences, below explicit CLI mode.
    pub workspace_search: Option<tars_kernel::definition::ToolSearchOverrides>,
    /// Selected entry agent preferences.
    pub agent_search: Option<tars_kernel::definition::ToolSearchOverrides>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ResolvedPreludeDefaults {
    pub(crate) config_dir: Option<PathBuf>,
    pub(crate) static_custom: Option<String>,
    pub(crate) dynamic_custom: Option<DynamicCustomSlot>,
    pub(crate) skill_dirs: Option<Vec<PathBuf>>,
    pub(crate) include_workspace_skills: Option<bool>,
    pub(crate) agent_dirs: Option<Vec<PathBuf>>,
    pub(crate) include_workspace_agents: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    provider: Provider,
    model: String,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    model_limits: BTreeMap<String, ModelLimits>,
    endpoint: Option<String>,
    credential: Option<String>,
    api_key_env: Option<String>,
    timeout_secs: Option<u64>,
    capacity: Option<usize>,
    max_model_rounds: Option<u32>,
    max_tool_calls: Option<u32>,
    #[serde(alias = "max_tokens")]
    max_output_tokens: Option<u32>,
    context_window: Option<u64>,
    auto_compact: Option<bool>,
    compact_threshold: Option<u8>,
    prompt_cache: Option<bool>,
    reasoning_effort: Option<String>,
    temperature: Option<f32>,
    extra_body: Option<serde_json::Map<String, serde_json::Value>>,
    extra_tools: Option<Vec<serde_json::Value>>,
    web_search: Option<bool>,
    max_model_attempts: Option<u32>,
    render_options: Option<serde_json::Map<String, serde_json::Value>>,
    pub(crate) workspace_root: Option<PathBuf>,
    tools: Option<Vec<WorkspaceTool>>,
    tool_limits: Option<ProfileToolLimits>,
    write_limits: Option<ProfileWriteLimits>,
    command: Option<ProfileCommand>,
    permission_mode: Option<PermissionMode>,
    pub(crate) mcp: Option<Vec<String>>,
    code_execution: Option<ProfileCodeExecution>,
    tool_search: Option<ProfileToolSearch>,
    pub(crate) system_prompt: Option<String>,
    pub(crate) system_prompt_file: Option<PathBuf>,
    pub(crate) dynamic_context: Option<String>,
    pub(crate) dynamic_context_file: Option<PathBuf>,
    pub(crate) skill_dirs: Option<Vec<PathBuf>>,
    pub(crate) include_workspace_skills: Option<bool>,
    pub(crate) agent_dirs: Option<Vec<PathBuf>>,
    pub(crate) include_workspace_agents: Option<bool>,
    #[serde(skip)]
    pub(crate) resolved_system_prompt: Option<String>,
    #[serde(skip)]
    pub(crate) resolved_dynamic_custom: Option<DynamicCustomSlot>,
    #[serde(skip)]
    pub(crate) resolved_skill_dirs: Option<Vec<PathBuf>>,
    #[serde(skip)]
    pub(crate) resolved_agent_dirs: Option<Vec<PathBuf>>,
}

impl Profile {
    pub(crate) fn validate_models(&self, name: &str) -> Result<(), ConfigError> {
        let mut seen = std::collections::HashSet::with_capacity(self.models.len());
        for entry in &self.models {
            let trimmed = entry.trim();
            if trimmed.is_empty() || trimmed.chars().any(char::is_control) || !seen.insert(trimmed)
            {
                return Err(ConfigError::InvalidProfileModels(name.to_owned()));
            }
        }
        let mut seen_limits = std::collections::HashSet::with_capacity(self.model_limits.len());
        for (model_id, limits) in &self.model_limits {
            let trimmed = model_id.trim();
            if trimmed.is_empty()
                || trimmed.chars().any(char::is_control)
                || !seen_limits.insert(trimmed)
            {
                return Err(ConfigError::InvalidProfileModels(name.to_owned()));
            }
            if limits.max_output_tokens == Some(0) {
                return Err(ConfigError::Definition(
                    tars_kernel::definition::DefinitionError::InvalidMaxOutputTokens,
                ));
            }
            if limits.context_window == Some(0) {
                return Err(ConfigError::Definition(
                    tars_kernel::definition::DefinitionError::InvalidContextWindow,
                ));
            }
            let normalized_efforts = limits
                .reasoning_efforts
                .as_deref()
                .map(normalize_reasoning_efforts)
                .transpose()
                .map_err(ConfigError::Definition)?;
            if let Some(default_effort) = &limits.default_reasoning_effort {
                validate_effort_for_model(default_effort, normalized_efforts.as_deref())
                    .map_err(ConfigError::Definition)?;
            }
            if let Some(input_modalities) = &limits.input_modalities {
                normalize_input_modalities(input_modalities).map_err(ConfigError::Definition)?;
            }
        }
        Ok(())
    }

    pub(crate) fn limits_for(&self, model: &str) -> Option<&ModelLimits> {
        let target = model.trim();
        self.model_limits.get(target).or_else(|| {
            self.model_limits
                .iter()
                .find(|(key, _)| key.trim() == target)
                .map(|(_, value)| value)
        })
    }

    pub(crate) fn to_model_profile(&self, name: &str) -> ModelProfile {
        let credential = if let Some(store_name) = &self.credential {
            CredentialRef::Store(store_name.clone())
        } else if let Some(env_var) = &self.api_key_env {
            CredentialRef::Environment(env_var.clone())
        } else {
            CredentialRef::Store(name.to_owned())
        };
        let model_limits = self
            .model_limits
            .iter()
            .map(|(k, v)| {
                let mut normalized = v.clone();
                if let Some(raw_efforts) = &v.reasoning_efforts
                    && let Ok(canon) = normalize_reasoning_efforts(raw_efforts)
                {
                    normalized.reasoning_efforts =
                        (!is_all_standard_efforts(&canon)).then_some(canon);
                }
                if let Some(raw_default) = &v.default_reasoning_effort
                    && let Ok(canon_default) = validate_effort_for_model(
                        raw_default,
                        normalized.reasoning_efforts.as_deref(),
                    )
                {
                    normalized.default_reasoning_effort = Some(canon_default);
                }
                if let Some(raw_modalities) = &v.input_modalities
                    && let Ok(canon_modalities) = normalize_input_modalities(raw_modalities)
                {
                    normalized.input_modalities = Some(canon_modalities);
                }
                (k.trim().to_owned(), normalized)
            })
            .collect();
        ModelProfile {
            name: name.to_owned(),
            provider: self.provider,
            model: self.model.clone(),
            models: self.models.iter().map(|m| m.trim().to_owned()).collect(),
            model_limits,
            endpoint: self.endpoint.clone(),
            credential,
            max_output_tokens: self.max_output_tokens,
            reasoning_effort: self.reasoning_effort.clone(),
            temperature: self.temperature.and_then(|t| Temperature::new(t).ok()),
            extra_body: self.extra_body.clone().unwrap_or_default(),
            extra_tools: self.extra_tools.clone().unwrap_or_default(),
            web_search: self.web_search,
            context_window: self.context_window,
            max_model_attempts: self.max_model_attempts,
            render_options: self.render_options.clone().unwrap_or_default(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileCommand {
    network: Option<CommandNetwork>,
    default_timeout_secs: Option<u64>,
    max_timeout_secs: Option<u64>,
}

impl ProfileCommand {
    fn effective(&self) -> CommandSettings {
        let defaults = CommandSettings::default();
        CommandSettings {
            network: self.network.unwrap_or(defaults.network),
            default_timeout_secs: self
                .default_timeout_secs
                .unwrap_or(defaults.default_timeout_secs),
            max_timeout_secs: self.max_timeout_secs.unwrap_or(defaults.max_timeout_secs),
        }
    }
}

// Sparse startup defaults are deliberately separate from the complete persisted limits.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileToolLimits {
    max_concurrent_operations: Option<usize>,
    call_timeout_secs: Option<u64>,
    max_output_bytes: Option<usize>,
    max_directory_entries: Option<usize>,
    max_file_scan_bytes: Option<usize>,
    max_search_files: Option<usize>,
    max_search_depth: Option<usize>,
    max_search_scan_bytes: Option<usize>,
    max_search_matches: Option<usize>,
}

impl ProfileToolLimits {
    fn effective(&self) -> WorkspaceToolLimits {
        let defaults = WorkspaceToolLimits::default();
        WorkspaceToolLimits {
            max_concurrent_operations: self
                .max_concurrent_operations
                .unwrap_or(defaults.max_concurrent_operations),
            call_timeout_secs: self.call_timeout_secs.unwrap_or(defaults.call_timeout_secs),
            max_output_bytes: self.max_output_bytes.unwrap_or(defaults.max_output_bytes),
            max_directory_entries: self
                .max_directory_entries
                .unwrap_or(defaults.max_directory_entries),
            max_file_scan_bytes: self
                .max_file_scan_bytes
                .unwrap_or(defaults.max_file_scan_bytes),
            max_search_files: self.max_search_files.unwrap_or(defaults.max_search_files),
            max_search_depth: self.max_search_depth.unwrap_or(defaults.max_search_depth),
            max_search_scan_bytes: self
                .max_search_scan_bytes
                .unwrap_or(defaults.max_search_scan_bytes),
            max_search_matches: self
                .max_search_matches
                .unwrap_or(defaults.max_search_matches),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileWriteLimits {
    max_edit_file_bytes: Option<usize>,
    max_write_bytes: Option<usize>,
    max_edit_segments: Option<usize>,
}

impl ProfileWriteLimits {
    fn effective(&self) -> WriteToolLimits {
        let defaults = WriteToolLimits::default();
        WriteToolLimits {
            max_edit_file_bytes: self
                .max_edit_file_bytes
                .unwrap_or(defaults.max_edit_file_bytes),
            max_write_bytes: self.max_write_bytes.unwrap_or(defaults.max_write_bytes),
            max_edit_segments: self.max_edit_segments.unwrap_or(defaults.max_edit_segments),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileCodeExecution {
    pub(crate) enabled: Option<bool>,
    pub(crate) timeout_secs: Option<u64>,
    pub(crate) memory_limit_bytes: Option<usize>,
    pub(crate) stack_limit_bytes: Option<usize>,
    pub(crate) max_subcalls: Option<usize>,
    pub(crate) max_concurrency: Option<usize>,
    pub(crate) max_output_bytes: Option<usize>,
}

impl ProfileCodeExecution {
    pub(crate) fn effective_over(&self, base: CodeExecutionSettings) -> CodeExecutionSettings {
        CodeExecutionSettings {
            timeout_secs: self.timeout_secs.unwrap_or(base.timeout_secs),
            memory_limit_bytes: self.memory_limit_bytes.unwrap_or(base.memory_limit_bytes),
            stack_limit_bytes: self.stack_limit_bytes.unwrap_or(base.stack_limit_bytes),
            max_subcalls: self.max_subcalls.unwrap_or(base.max_subcalls),
            max_concurrency: self.max_concurrency.unwrap_or(base.max_concurrency),
            max_output_bytes: self.max_output_bytes.unwrap_or(base.max_output_bytes),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileToolSearch {
    pub(crate) mode: Option<ToolSearchMode>,
    pub(crate) auto_threshold_bytes: Option<usize>,
    pub(crate) auto_threshold_tools: Option<usize>,
    max_dynamic_tools: Option<u8>,
    pinned_tools: Option<Vec<String>>,
}

impl ProfileToolSearch {
    pub(crate) fn effective_over(&self, base: ToolSearchConfig) -> ToolSearchConfig {
        ToolSearchConfig {
            mode: self.mode.unwrap_or(base.mode),
            max_dynamic_tools: self.max_dynamic_tools.unwrap_or(base.max_dynamic_tools),
            pinned_tools: self.pinned_tools.clone().unwrap_or(base.pinned_tools),
            auto_threshold_bytes: self
                .auto_threshold_bytes
                .unwrap_or(base.auto_threshold_bytes),
            auto_threshold_tools: self
                .auto_threshold_tools
                .unwrap_or(base.auto_threshold_tools),
        }
    }
}

/// Parse the shared comma-separated MCP server selection; an empty string
/// disables all servers. Malformed and repeated ids are rejected here;
/// resolving the selection also rejects ids without a configured server.
pub fn parse_mcp(value: &str) -> Result<Vec<String>, ConfigError> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut ids: Vec<String> = Vec::new();
    for id in value.split(',').map(str::trim) {
        if !valid_server_id(id) || ids.iter().any(|selected| selected == id) {
            return Err(ConfigError::InvalidMcpServer(id.to_owned()));
        }
        ids.push(id.to_owned());
    }
    Ok(ids)
}

/// Parse the shared comma-separated tool selection; an empty string disables all tools.
/// Unknown and duplicate names are rejected rather than granting extra capabilities.
pub fn parse_tools(value: &str) -> Result<Vec<WorkspaceTool>, ConfigError> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut tools = Vec::new();
    for name in value.split(',').map(str::trim) {
        let Some(tool) = WorkspaceTool::from_name(name) else {
            return Err(invalid_tools());
        };
        if tools.contains(&tool) {
            return Err(invalid_tools());
        }
        tools.push(tool);
    }
    Ok(tools)
}

// The message follows the single declaration list so a new built-in tool is
// named without editing this error.
fn invalid_tools() -> ConfigError {
    ConfigError::InvalidTools(
        WorkspaceTool::ALL
            .iter()
            .map(|tool| tool.name())
            .collect::<Vec<_>>()
            .join(", "),
    )
}
