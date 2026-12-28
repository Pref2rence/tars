use super::code_execution::CodeExecutionSettings;
use super::command::CommandSettings;
use super::mcp::McpServerConfig;
use super::model_profile::ModelProfile;
use super::prelude::PreludeDefinition;
use super::tool_search::ToolSearchConfig;
use super::workspace::{WorkspaceTool, WorkspaceToolLimits, WriteToolLimits};
use crate::ids::SessionConfig;
use causa::kernel::GenerationOptions;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Supported wire protocols; model identifiers are supplied explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    /// OpenAI Chat Completions wire format.
    #[serde(rename = "openai-chat")]
    OpenAiChat,
    /// OpenAI Responses wire format.
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    /// Anthropic Messages wire format.
    Anthropic,
}

impl Provider {
    /// Canonical kebab-case wire protocol name used in TOML and CLI arguments.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
            Self::Anthropic => "anthropic",
        }
    }
}

/// A resolvable credential reference, never a persisted plaintext credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialRef {
    /// Name of the environment variable resolved once when opening a session.
    Environment(String),
    /// Name of the credential entry resolved from TARS's `credentials.toml` store.
    Store(String),
}

/// Smallest accepted automatic-compaction trigger percentage.
pub const MIN_COMPACT_THRESHOLD: u8 = 10;
/// Largest accepted automatic-compaction trigger percentage.
pub const MAX_COMPACT_THRESHOLD: u8 = 95;
/// Default per-operation and work execution timeout in seconds (`600`).
pub const DEFAULT_OPERATION_TIMEOUT_SECS: u64 = 600;

/// Validated sampling temperature in `0.0..=2.0` (`-0.0` normalized to `+0.0`).
///
/// Stored with canonical bit representation so `Eq` and `Hash` are sound.
#[derive(Clone, Copy, Debug)]
pub struct Temperature(f32);

impl Temperature {
    /// Construct a validated [`Temperature`] in `0.0..=2.0`, normalizing `-0.0` to `+0.0`.
    pub fn new(value: f32) -> Result<Self, DefinitionError> {
        if !value.is_finite() || !(0.0..=2.0).contains(&value) {
            return Err(DefinitionError::InvalidTemperature);
        }
        let normalized = if value == 0.0 { 0.0 } else { value };
        Ok(Self(normalized))
    }

    /// Return the validated inner `f32` value.
    pub const fn as_f32(self) -> f32 {
        self.0
    }
}

impl PartialEq for Temperature {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for Temperature {}

impl std::hash::Hash for Temperature {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl Serialize for Temperature {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f32(self.0)
    }
}

impl<'de> Deserialize<'de> for Temperature {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = f64::deserialize(deserializer)?;
        if !value.is_finite() || !(0.0..=2.0).contains(&value) {
            return Err(serde::de::Error::custom(
                "temperature must be finite and within 0.0..=2.0",
            ));
        }
        Self::new(value as f32).map_err(serde::de::Error::custom)
    }
}

fn default_auto_compact() -> bool {
    true
}

fn default_prompt_cache() -> bool {
    true
}

fn default_compact_threshold() -> u8 {
    70
}

/// Frozen execution choices saved with a persistent session's materials.
/// Workspace permissions and bounds are fixed by record format 2.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionDefinition {
    /// Selected provider wire protocol.
    pub provider: Provider,
    /// Explicit provider model identifier.
    pub model: String,
    /// Full HTTP(S) endpoint, without credentials, query or fragment.
    pub endpoint: Option<String>,
    /// Credential reference; resolving it is assembly's responsibility.
    pub credential: CredentialRef,
    /// Admission-relative deadline in seconds, or no deadline; zero is valid.
    pub work_timeout_secs: Option<u64>,
    /// Maximum retained work records; zero rejects new work.
    pub retained_work_capacity: usize,
    /// Maximum logical model invocations, including the first; `None` leaves
    /// rounds unlimited, and `Some(0)` stops before invocation.
    #[serde(deserialize_with = "required_explicit_option")]
    pub max_model_rounds: Option<u32>,
    /// Maximum cumulative model tool declarations; `None` leaves tool calls
    /// unlimited, and `Some(0)` permits none.
    #[serde(deserialize_with = "required_explicit_option")]
    pub max_tool_calls: Option<u32>,
    /// Upper bound on generated tokens per model call, or none to leave it to
    /// the provider. A record saved before this field existed (or using the
    /// legacy `max_tokens` key) reads cleanly. The Anthropic protocol requires
    /// a value; without one the request is rejected before it is sent.
    #[serde(default, alias = "max_tokens")]
    pub max_output_tokens: Option<u32>,
    /// Requested reasoning effort, or none for the provider default. The
    /// text is sent to the provider as written; TARS keeps no list of accepted
    /// values unless `enabled_reasoning_efforts` restricts the model. A record
    /// saved before this field existed reads as none.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// Optional subset of standard thinking/reasoning efforts enabled for this
    /// model (`["low", "medium", "high", "xhigh", "max"]`). `None` means all
    /// standard efforts are enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_reasoning_efforts: Option<Vec<String>>,
    /// Optional subset of canonical input modalities enabled for this model
    /// (`["text", "image", "audio", "pdf"]`). `None` leaves input modalities
    /// unrestricted for backwards compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_modalities: Option<Vec<String>>,
    /// Sampling temperature in `0.0..=2.0` (`0.0..=1.0` for Anthropic), or none for
    /// the provider default. A record saved before this field existed reads as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<Temperature>,
    /// Further request fields, sent at the top level of every model request
    /// as written, such as an Anthropic `thinking` object. A record saved
    /// before this field existed reads as empty.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    /// Additional provider-native non-function tools (such as OpenAI `web_search`
    /// or Anthropic `web_search_20250305`), sent in `GenerationOptions::extra_tools`.
    /// A record saved before this field existed reads as empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_tools: Vec<serde_json::Value>,
    /// Explicit web-search toggle (`Some(true)` enables native or client search,
    /// `Some(false)` disables both, `None` leaves profile/provider defaults active).
    /// A record saved before this field existed reads as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search: Option<bool>,
    /// Model context window in tokens. `None` leaves the window unknown: auto
    /// compaction never triggers for this session, while manual compaction
    /// stays available. A value of zero is rejected. A record saved before
    /// this field existed reads as unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Whether automatic compaction is enabled for this session. The stored
    /// record carries the running value; this field is the initial one. A
    /// record saved before this field existed reads as enabled.
    #[serde(default = "default_auto_compact")]
    pub auto_compact: bool,
    /// Whether prompt caching is enabled for model requests in this session.
    /// Frozen at creation; defaults to on. A record saved before this field
    /// existed reads as enabled.
    #[serde(default = "default_prompt_cache")]
    pub prompt_cache: bool,
    /// Automatic-compaction trigger as an integer percentage of the context
    /// window, in [`MIN_COMPACT_THRESHOLD`]..=[`MAX_COMPACT_THRESHOLD`]. The
    /// stored record carries the running value; this field is the initial
    /// one. A record saved before this field existed reads as 70.
    #[serde(default = "default_compact_threshold")]
    pub compact_threshold: u8,
    /// Total model calls allowed per logical invocation, the first included,
    /// when the provider fails transiently or rate-limits. None or one makes
    /// a single call. A record saved before this field existed reads as none.
    #[serde(default)]
    pub max_model_attempts: Option<u32>,
    /// Render options for the provider's protocol, as written. Keys left out
    /// take the protocol's defaults; the accepted keys and values are those
    /// of the protocol's render options type. A record saved before this
    /// field existed reads as empty.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub render_options: serde_json::Map<String, serde_json::Value>,
    /// Absolute workspace root frozen at creation; never resolved against reopen cwd.
    #[serde(deserialize_with = "required_explicit_option")]
    pub workspace_root: Option<PathBuf>,
    /// Explicit read-only capabilities; an empty selection performs no workspace access.
    pub tools: Vec<WorkspaceTool>,
    /// Fixed effective bounds for selected workspace tools.
    pub tool_limits: WorkspaceToolLimits,
    /// Explicit bounds for workspace write and edit operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_limits: Option<WriteToolLimits>,
    /// Initial execution permission mode; None means Ask. Explicit Ask is
    /// normalized to None when creating a session so unchanged records stay unmodified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<crate::policy::PermissionMode>,
    /// Frozen command-tool settings; present only when `run_command` is selected.
    /// A record saved before this field existed reads as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandSettings>,
    /// Frozen snapshots of the MCP servers selected when the session was created.
    /// Empty when no server is enabled. A record saved before this field existed
    /// reads as empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServerConfig>,
    /// Frozen prelude and skill-discovery configuration for this session.
    #[serde(default)]
    pub prelude: PreludeDefinition,
    /// Frozen code-execution settings when `run_code` is enabled; None disables it.
    /// A record saved before this field existed reads as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_execution: Option<CodeExecutionSettings>,
    /// Frozen on-demand MCP tool search settings for this session.
    /// A record saved before this field existed reads as default (`mode = auto`).
    #[serde(default, skip_serializing_if = "ToolSearchConfig::is_default")]
    pub tool_search: ToolSearchConfig,
}

// Unlike sparse startup configuration, a record must explicitly retain unset
// execution choices (`workspace_root`, `max_model_rounds`, `max_tool_calls`) as
// `null` rather than silently defaulting when a required key is missing.
fn required_explicit_option<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer)
}

impl SessionDefinition {
    /// Validate without resolving credentials, contacting providers or editing data.
    /// Error messages omit endpoint and model contents to avoid accidental disclosure.
    pub fn validate(&self) -> Result<(), DefinitionError> {
        validate_model_fields(
            self.provider,
            &self.model,
            self.endpoint.as_deref(),
            &self.credential,
            self.max_output_tokens,
            self.reasoning_effort.as_deref(),
            self.enabled_reasoning_efforts.as_deref(),
            self.input_modalities.as_deref(),
            self.temperature,
            self.context_window,
            self.max_model_attempts,
            &self.extra_tools,
            &self.render_options,
            false,
        )?;
        if self.work_timeout_secs.is_some_and(|seconds| {
            Instant::now()
                .checked_add(Duration::from_secs(seconds))
                .is_none()
        }) {
            return Err(DefinitionError::UnrepresentableTimeout);
        }
        if self
            .workspace_root
            .as_ref()
            .is_some_and(|root| !root.is_absolute())
        {
            return Err(DefinitionError::InvalidWorkspaceRoot);
        }
        if !(MIN_COMPACT_THRESHOLD..=MAX_COMPACT_THRESHOLD).contains(&self.compact_threshold) {
            return Err(DefinitionError::InvalidCompactThreshold);
        }
        if !self.tools.is_empty() && self.workspace_root.is_none() {
            return Err(DefinitionError::WorkspaceRequired);
        }
        for (index, tool) in self.tools.iter().enumerate() {
            if self.tools[..index].contains(tool) {
                return Err(DefinitionError::DuplicateTool);
            }
        }
        self.tool_limits.validate()?;
        if let Some(write_limits) = &self.write_limits {
            write_limits.validate()?;
        }
        if self.command.is_some() && !self.tools.contains(&WorkspaceTool::RunCommand) {
            return Err(DefinitionError::CommandSettingsWithoutTool);
        }
        if let Some(command) = &self.command {
            command.validate()?;
        }
        if self.mcp_servers.len() > 8 {
            return Err(DefinitionError::InvalidMcpConfig);
        }
        for (index, server) in self.mcp_servers.iter().enumerate() {
            server.validate()?;
            if self.mcp_servers[..index]
                .iter()
                .any(|other| other.id == server.id)
            {
                return Err(DefinitionError::InvalidMcpConfig);
            }
        }
        self.prelude.validate()?;
        if let Some(code_execution) = &self.code_execution {
            code_execution.validate()?;
        }
        self.tool_search.validate()?;
        Ok(())
    }

    /// Effective command settings when `run_command` is selected; defaults fill
    /// a missing optional value.
    pub fn effective_command_settings(&self) -> Option<CommandSettings> {
        self.tools
            .contains(&WorkspaceTool::RunCommand)
            .then(|| self.command.unwrap_or_default())
    }

    /// Effective initial mode; None means Ask.
    pub fn initial_permission_mode(&self) -> crate::policy::PermissionMode {
        self.permission_mode
            .unwrap_or(crate::policy::PermissionMode::Ask)
    }

    /// Construct the low-level session's explicit record and lifetime bounds.
    pub fn session_config(&self) -> SessionConfig {
        SessionConfig {
            retained_work_capacity: self.retained_work_capacity,
            work_timeout: self.work_timeout_secs.map(Duration::from_secs),
        }
    }

    /// Return a copy of this definition with `override_cfg`'s model, protocol,
    /// gateway, and generation fields overlaid, leaving workspace, tools,
    /// permissions, MCP servers, prelude, and execution bounds untouched.
    pub fn with_model_override(
        &self,
        override_cfg: Option<&SessionModelOverride>,
    ) -> SessionDefinition {
        let Some(cfg) = override_cfg else {
            return self.clone();
        };
        let mut out = self.clone();
        out.provider = cfg.provider;
        out.model = cfg.model.clone();
        out.endpoint = cfg.endpoint.clone();
        out.credential = cfg.credential.clone();
        out.max_output_tokens = cfg.max_output_tokens;
        out.reasoning_effort = cfg.reasoning_effort.clone();
        out.enabled_reasoning_efforts = cfg.enabled_reasoning_efforts.clone();
        out.input_modalities = cfg.input_modalities.clone();
        out.temperature = cfg.temperature;
        out.extra_body = cfg.extra_body.clone();
        out.extra_tools = cfg.extra_tools.clone();
        out.web_search = cfg.web_search;
        out.context_window = cfg.context_window;
        out.prompt_cache = cfg.prompt_cache;
        out.max_model_attempts = cfg.max_model_attempts;
        out.render_options = cfg.render_options.clone();
        out
    }

    /// Read the render options as the provider's protocol type. The protocol
    /// types reject unknown keys and values, so a key meant for another
    /// protocol fails here instead of being ignored.
    pub fn protocol_render_options(&self) -> Result<RenderOptions, DefinitionError> {
        protocol_render_options_for(self.provider, &self.render_options)
    }

    /// Whether this definition carries a provider-native web search tool in `extra_tools`.
    pub fn has_native_web_search(&self) -> bool {
        self.extra_tools.iter().any(is_native_web_search_tool)
    }

    /// Construct protocol-ready generation options without requiring `causa::runtime`.
    pub fn generation_options(&self) -> GenerationOptions {
        let mut generation = GenerationOptions::default();
        generation.max_tokens = self.max_output_tokens;
        generation.temperature = self.temperature.map(Temperature::as_f32);
        generation.extra_body = self.extra_body.clone();
        generation.extra_tools = self.extra_tools.clone();
        apply_reasoning_effort(
            self.provider,
            self.reasoning_effort.clone(),
            &mut generation,
        );
        generation
    }
}

/// Runtime model, protocol, gateway, and generation overrides for a persistent or live session.
///
/// Stored separately from the immutable [`SessionDefinition`] so switching models or
/// profiles mid-session preserves original workspace, tool, and permission guarantees
/// while never persisting plaintext credentials (only [`CredentialRef`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionModelOverride {
    /// Optional profile name active when this override was selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Selected provider wire protocol.
    pub provider: Provider,
    /// Explicit provider model identifier.
    pub model: String,
    /// Full HTTP(S) endpoint, without credentials, query or fragment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Credential reference; resolving it is assembly's responsibility.
    pub credential: CredentialRef,
    /// Upper bound on generated tokens per model call, or none to leave it to the provider.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "max_tokens")]
    pub max_output_tokens: Option<u32>,
    /// Requested reasoning effort, or none for the provider default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Optional subset of standard thinking/reasoning efforts enabled for this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_reasoning_efforts: Option<Vec<String>>,
    /// Optional subset of canonical input modalities enabled for this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_modalities: Option<Vec<String>>,
    /// Sampling temperature in `0.0..=2.0` (`0.0..=1.0` for Anthropic).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<Temperature>,
    /// Further request fields sent at the top level of every model request.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    /// Additional provider-native non-function tools sent in `GenerationOptions::extra_tools`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_tools: Vec<serde_json::Value>,
    /// Explicit web-search toggle (`None` uses default behavior).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search: Option<bool>,
    /// Model context window in tokens, or `None` when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Whether prompt caching is enabled for model requests.
    #[serde(default = "default_prompt_cache")]
    pub prompt_cache: bool,
    /// Total model calls allowed per logical invocation on transient failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_model_attempts: Option<u32>,
    /// Render options for the provider's protocol, as written.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub render_options: serde_json::Map<String, serde_json::Value>,
}

/// Target model/profile configuration accepted by `ManagedSession::switch_model`.
pub type ModelSwitchTarget = SessionModelOverride;

/// Outcome returned by `ManagedSession::switch_model`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSwitchOutcome {
    /// Whether the active model, protocol, generation, or profile configuration changed.
    pub changed: bool,
    /// Model identifier active prior to the switch.
    pub previous_model: String,
    /// Wire protocol active prior to the switch.
    pub previous_provider: Provider,
    /// Model identifier active after the switch.
    pub current_model: String,
    /// Wire protocol active after the switch.
    pub current_provider: Provider,
    /// Number of blocks in `Context` whose `ContentPart::Sealed` parts were stripped or dropped.
    pub stripped_sealed_blocks: usize,
}

impl SessionModelOverride {
    /// Extract a [`SessionModelOverride`] from a [`SessionDefinition`] and optional active profile name.
    pub fn from_definition(profile: Option<String>, def: &SessionDefinition) -> Self {
        Self {
            profile,
            provider: def.provider,
            model: def.model.clone(),
            endpoint: def.endpoint.clone(),
            credential: def.credential.clone(),
            max_output_tokens: def.max_output_tokens,
            reasoning_effort: def.reasoning_effort.clone(),
            enabled_reasoning_efforts: def.enabled_reasoning_efforts.clone(),
            input_modalities: def.input_modalities.clone(),
            temperature: def.temperature,
            extra_body: def.extra_body.clone(),
            extra_tools: def.extra_tools.clone(),
            web_search: def.web_search,
            context_window: def.context_window,
            prompt_cache: def.prompt_cache,
            max_model_attempts: def.max_model_attempts,
            render_options: def.render_options.clone(),
        }
    }

    /// Build and validate a [`SessionModelOverride`] from a named [`ModelProfile`].
    pub fn from_profile(
        profile: &ModelProfile,
        model_override: Option<&str>,
        prompt_cache: bool,
    ) -> Result<Self, DefinitionError> {
        let model = match model_override {
            Some(raw) => {
                if raw.trim().is_empty() || raw.chars().any(char::is_control) {
                    return Err(DefinitionError::BlankModel);
                }
                raw.trim().to_owned()
            }
            None => profile.model.clone(),
        };
        let default_reasoning_effort = profile.effective_default_reasoning_effort(&model);
        let mut extra_tools = profile.extra_tools.clone();
        apply_web_search_to_extra_tools(
            profile.provider,
            profile.endpoint.as_deref(),
            profile.web_search,
            &mut extra_tools,
        );
        let cfg = Self {
            profile: Some(profile.name.clone()),
            provider: profile.provider,
            max_output_tokens: profile.effective_max_output_tokens(&model),
            context_window: profile.effective_context_window(&model),
            enabled_reasoning_efforts: profile
                .limits_for(&model)
                .and_then(|limits| limits.reasoning_efforts.clone()),
            input_modalities: profile.effective_input_modalities(&model),
            model,
            endpoint: profile.endpoint.clone(),
            credential: profile.credential.clone(),
            reasoning_effort: default_reasoning_effort,
            temperature: profile.temperature,
            extra_body: profile.extra_body.clone(),
            extra_tools,
            web_search: profile.web_search,
            prompt_cache,
            max_model_attempts: profile.max_model_attempts,
            render_options: profile.render_options.clone(),
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate all model, protocol, credential reference, and generation fields.
    pub fn validate(&self) -> Result<(), DefinitionError> {
        if let Some(profile) = &self.profile
            && (profile.trim().is_empty() || profile.chars().any(char::is_control))
        {
            return Err(DefinitionError::InvalidProfile);
        }
        validate_model_fields(
            self.provider,
            &self.model,
            self.endpoint.as_deref(),
            &self.credential,
            self.max_output_tokens,
            self.reasoning_effort.as_deref(),
            self.enabled_reasoning_efforts.as_deref(),
            self.input_modalities.as_deref(),
            self.temperature,
            self.context_window,
            self.max_model_attempts,
            &self.extra_tools,
            &self.render_options,
            true,
        )
    }

    /// Whether all model, gateway, and generation fields match `base` (ignoring `profile`).
    pub fn same_model_fields_as(&self, base: &SessionDefinition) -> bool {
        self.provider == base.provider
            && self.model == base.model
            && self.endpoint == base.endpoint
            && self.credential == base.credential
            && self.max_output_tokens == base.max_output_tokens
            && self.reasoning_effort == base.reasoning_effort
            && self.enabled_reasoning_efforts == base.enabled_reasoning_efforts
            && self.input_modalities == base.input_modalities
            && self.temperature == base.temperature
            && self.extra_body == base.extra_body
            && self.extra_tools == base.extra_tools
            && self.web_search == base.web_search
            && self.context_window == base.context_window
            && self.prompt_cache == base.prompt_cache
            && self.max_model_attempts == base.max_model_attempts
            && self.render_options == base.render_options
    }

    /// Whether this override is completely redundant with `base` (`profile` unset and all model fields equal).
    pub fn matches_definition(&self, base: &SessionDefinition) -> bool {
        self.profile.is_none() && self.same_model_fields_as(base)
    }

    /// Normalize against `base`, returning `None` when [`Self::matches_definition`] is true.
    pub fn normalized_against(&self, base: &SessionDefinition) -> Option<Self> {
        (!self.matches_definition(base)).then(|| self.clone())
    }
}

/// A validated saved session definition and revision without materials or runtime resources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedSessionSummary {
    /// Frozen execution definition; no credentials are resolved by listing.
    pub definition: SessionDefinition,
    /// Active runtime model/profile override if switched from the frozen definition.
    pub model_override: Option<SessionModelOverride>,
    /// Current validated persistent revision.
    pub revision: u64,
    /// Number of Context blocks in the current record.
    pub block_count: usize,
    /// Session title derived from first user message or explicit rename, if any.
    pub title: Option<String>,
    /// Creation timestamp in milliseconds since Unix epoch, if derived from UUIDv7 ID.
    pub created_at_ms: Option<u64>,
    /// Last update timestamp in milliseconds since Unix epoch.
    pub updated_at_ms: u64,
}

impl SavedSessionSummary {
    /// Effective execution definition with any persisted [`SessionModelOverride`] applied.
    pub fn effective_definition(&self) -> SessionDefinition {
        self.definition
            .with_model_override(self.model_override.as_ref())
    }
}

mod validation;

pub use validation::{
    DefinitionError, RenderOptions, STANDARD_INPUT_MODALITIES, STANDARD_REASONING_EFFORTS,
    apply_reasoning_effort, apply_web_search_to_extra_tools, canonical_input_modalities,
    canonical_reasoning_efforts, canonicalize_known_effort, default_native_web_search_tool,
    is_all_standard_efforts, is_deepseek_official_endpoint, is_native_web_search_tool,
    limit_exceeds, min_limit, normalize_input_modalities, normalize_reasoning_efforts,
    supports_input_modality, valid_credential_name, valid_environment_name, valid_http_endpoint,
    validate_effort_for_model, validate_extra_tools, validate_input_modality,
    validate_reasoning_effort,
};
use validation::{protocol_render_options_for, validate_model_fields};
