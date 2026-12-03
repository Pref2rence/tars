use super::code_execution::CodeExecutionSettings;
use super::command::CommandSettings;
use super::mcp::McpServerConfig;
use super::workspace::{WorkspaceTool, WorkspaceToolLimits, WriteToolLimits};
use crate::prelude::PreludeDefinition;
use crate::session::SessionConfig;
use causa::kernel::ModelRef;
use causa::providers::{AnthropicRenderOptions, ChatRenderOptions, ResponsesRenderOptions};
use causa::runtime::{TurnLimits, TurnRunOptions};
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
    /// Sampling temperature in `0.0..=2.0` (`0.0..=1.0` for Anthropic), or none for
    /// the provider default. A record saved before this field existed reads as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<Temperature>,
    /// Further request fields, sent at the top level of every model request
    /// as written, such as an Anthropic `thinking` object. A record saved
    /// before this field existed reads as empty.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra_body: serde_json::Map<String, serde_json::Value>,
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
            self.temperature,
            self.context_window,
            self.max_model_attempts,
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
        out.temperature = cfg.temperature;
        out.extra_body = cfg.extra_body.clone();
        out.context_window = cfg.context_window;
        out.prompt_cache = cfg.prompt_cache;
        out.max_model_attempts = cfg.max_model_attempts;
        out.render_options = cfg.render_options.clone();
        out
    }

    /// Read the render options as the provider's protocol type. The protocol
    /// types reject unknown keys and values, so a key meant for another
    /// protocol fails here instead of being ignored.
    pub(crate) fn protocol_render_options(&self) -> Result<RenderOptions, DefinitionError> {
        protocol_render_options_for(self.provider, &self.render_options)
    }

    /// Construct per-work options with the saved model and explicit execution limits.
    pub fn run_options(&self) -> TurnRunOptions {
        let mut options = TurnRunOptions::new(ModelRef::new(self.model.clone()));
        if self.prompt_cache {
            options = options.with_cache(causa::kernel::CacheDirective::StablePrefix);
        }
        options.limits = TurnLimits::new(
            self.max_model_rounds.unwrap_or(u32::MAX),
            self.max_tool_calls.unwrap_or(u32::MAX),
        );
        options.generation.max_tokens = self.max_output_tokens;
        options.generation.temperature = self.temperature.map(Temperature::as_f32);
        options.generation.extra_body = self.extra_body.clone();
        apply_reasoning_effort(
            self.provider,
            self.reasoning_effort.clone(),
            &mut options.generation,
        );
        options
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
    /// Sampling temperature in `0.0..=2.0` (`0.0..=1.0` for Anthropic).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<Temperature>,
    /// Further request fields sent at the top level of every model request.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra_body: serde_json::Map<String, serde_json::Value>,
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

/// Target model/profile configuration accepted by [`crate::application::ManagedSession::switch_model`].
pub type ModelSwitchTarget = SessionModelOverride;

/// Outcome returned by [`crate::application::ManagedSession::switch_model`].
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
            temperature: def.temperature,
            extra_body: def.extra_body.clone(),
            context_window: def.context_window,
            prompt_cache: def.prompt_cache,
            max_model_attempts: def.max_model_attempts,
            render_options: def.render_options.clone(),
        }
    }

    /// Build and validate a [`SessionModelOverride`] from a named [`crate::agents::ModelProfile`].
    pub fn from_profile(
        profile: &crate::agents::ModelProfile,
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
        let cfg = Self {
            profile: Some(profile.name.clone()),
            provider: profile.provider,
            max_output_tokens: profile.effective_max_output_tokens(&model),
            context_window: profile.effective_context_window(&model),
            enabled_reasoning_efforts: profile
                .limits_for(&model)
                .and_then(|limits| limits.reasoning_efforts.clone()),
            model,
            endpoint: profile.endpoint.clone(),
            credential: profile.credential.clone(),
            reasoning_effort: default_reasoning_effort,
            temperature: profile.temperature,
            extra_body: profile.extra_body.clone(),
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
            self.temperature,
            self.context_window,
            self.max_model_attempts,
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
            && self.temperature == base.temperature
            && self.extra_body == base.extra_body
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

fn protocol_render_options_for(
    provider: Provider,
    render_options: &serde_json::Map<String, serde_json::Value>,
) -> Result<RenderOptions, DefinitionError> {
    fn read<T: serde::de::DeserializeOwned>(
        table: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<T, DefinitionError> {
        serde_json::from_value(serde_json::Value::Object(table.clone()))
            .map_err(|_| DefinitionError::InvalidRenderOptions)
    }
    Ok(match provider {
        Provider::OpenAiChat => RenderOptions::Chat(read(render_options)?),
        Provider::OpenAiResponses => RenderOptions::Responses(read(render_options)?),
        Provider::Anthropic => RenderOptions::Anthropic(read(render_options)?),
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_model_fields(
    provider: Provider,
    model: &str,
    endpoint: Option<&str>,
    credential: &CredentialRef,
    max_output_tokens: Option<u32>,
    reasoning_effort: Option<&str>,
    enabled_reasoning_efforts: Option<&[String]>,
    temperature: Option<Temperature>,
    context_window: Option<u64>,
    max_model_attempts: Option<u32>,
    render_options: &serde_json::Map<String, serde_json::Value>,
    reject_model_control: bool,
) -> Result<(), DefinitionError> {
    if model.trim().is_empty() || (reject_model_control && model.chars().any(char::is_control)) {
        return Err(DefinitionError::BlankModel);
    }
    match credential {
        CredentialRef::Environment(name) => {
            if !valid_environment_name(name) {
                return Err(DefinitionError::InvalidCredentialReference);
            }
        }
        CredentialRef::Store(name) => {
            if !valid_credential_name(name) {
                return Err(DefinitionError::InvalidCredentialReference);
            }
        }
    }
    if endpoint.is_some_and(|ep| !valid_http_endpoint(ep)) {
        return Err(DefinitionError::InvalidEndpoint);
    }
    if max_output_tokens == Some(0) {
        return Err(DefinitionError::InvalidMaxOutputTokens);
    }
    let normalized_allowed = enabled_reasoning_efforts
        .map(normalize_reasoning_efforts)
        .transpose()?;
    if let Some(effort) = reasoning_effort {
        validate_effort_for_model(effort, normalized_allowed.as_deref())?;
    }
    if let Some(temp) = temperature
        && provider == Provider::Anthropic
        && temp.as_f32() > 1.0
    {
        return Err(DefinitionError::InvalidTemperature);
    }
    if context_window == Some(0) {
        return Err(DefinitionError::InvalidContextWindow);
    }
    if max_model_attempts == Some(0) {
        return Err(DefinitionError::InvalidModelAttempts);
    }
    protocol_render_options_for(provider, render_options)?;
    Ok(())
}

/// Canonical ordered list of standard thinking/reasoning effort levels.
pub const STANDARD_REASONING_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Validate and normalize a list of enabled thinking/reasoning effort levels.
///
/// Each entry must match one of [`STANDARD_REASONING_EFFORTS`] (case-insensitively)
/// without control characters; duplicates are collapsed in canonical order.
/// An empty slice is valid and means no toggleable thinking effort is enabled
/// (only `"off"` / `"default"` remain available).
pub fn normalize_reasoning_efforts(raw: &[String]) -> Result<Vec<String>, DefinitionError> {
    let mut enabled = [false; STANDARD_REASONING_EFFORTS.len()];
    for item in raw {
        if item.chars().any(char::is_control) {
            return Err(DefinitionError::InvalidReasoningEffort);
        }
        let trimmed = item.trim();
        if trimmed.is_empty() {
            return Err(DefinitionError::InvalidReasoningEffort);
        }
        let Some(idx) = STANDARD_REASONING_EFFORTS
            .iter()
            .position(|std_level| std_level.eq_ignore_ascii_case(trimmed))
        else {
            return Err(DefinitionError::InvalidReasoningEffort);
        };
        enabled[idx] = true;
    }
    Ok(STANDARD_REASONING_EFFORTS
        .iter()
        .zip(enabled)
        .filter(|&(_, on)| on)
        .map(|(&level, _)| level.to_owned())
        .collect())
}

/// Whether `efforts` contains every level in [`STANDARD_REASONING_EFFORTS`].
pub fn is_all_standard_efforts(efforts: &[String]) -> bool {
    efforts.len() == STANDARD_REASONING_EFFORTS.len()
        && STANDARD_REASONING_EFFORTS
            .iter()
            .all(|std_level| efforts.iter().any(|e| e.eq_ignore_ascii_case(std_level)))
}

/// Resolve an optional model effort subset to the concrete list of enabled efforts.
///
/// `None` expands to all [`STANDARD_REASONING_EFFORTS`].
pub fn canonical_reasoning_efforts(efforts: Option<&[String]>) -> Vec<String> {
    match efforts {
        Some(list) => list.to_vec(),
        None => STANDARD_REASONING_EFFORTS
            .iter()
            .map(|level| (*level).to_owned())
            .collect(),
    }
}

/// Validate a requested `reasoning_effort` value against an optional enabled subset.
///
/// `"off"` and `"none"` are always accepted. When `enabled_efforts` is `None`,
/// any non-blank value without control characters is accepted. When `Some(allowed)`
/// is provided, any other effort must match one of `allowed` (case-insensitively)
/// and is returned in canonical form.
pub fn validate_effort_for_model(
    raw: &str,
    enabled_efforts: Option<&[String]>,
) -> Result<String, DefinitionError> {
    let trimmed = validate_reasoning_effort(raw)?;
    if trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") {
        return Ok(canonicalize_known_effort(&trimmed));
    }
    let Some(allowed) = enabled_efforts else {
        return Ok(canonicalize_known_effort(&trimmed));
    };
    if let Some(matched) = allowed
        .iter()
        .find(|entry| entry.eq_ignore_ascii_case(&trimmed))
    {
        return Ok(matched.clone());
    }
    Err(DefinitionError::UnsupportedReasoningEffort {
        effort: trimmed,
        allowed: allowed.to_vec(),
    })
}

/// Normalize known reasoning effort keywords (`low`..`max`, `off`, `none`) to
/// canonical lowercase while leaving provider-specific custom tokens untouched.
pub fn canonicalize_known_effort(raw: &str) -> String {
    let trimmed = raw.trim();
    for level in STANDARD_REASONING_EFFORTS
        .iter()
        .chain(["off", "none"].iter())
    {
        if trimmed.eq_ignore_ascii_case(level) {
            return (*level).to_owned();
        }
    }
    trimmed.to_owned()
}

/// Validate and normalize a `reasoning_effort` string.
///
/// Trims surrounding whitespace and rejects blank strings or strings containing
/// control characters (`char::is_control`).
pub fn validate_reasoning_effort(raw: &str) -> Result<String, DefinitionError> {
    if raw.chars().any(char::is_control) {
        return Err(DefinitionError::InvalidReasoningEffort);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DefinitionError::InvalidReasoningEffort);
    }
    Ok(trimmed.to_owned())
}

/// Apply an effective `reasoning_effort` value onto provider `GenerationOptions`.
///
/// For OpenAI protocols, sets `generation.reasoning_effort` directly. For
/// Anthropic, auto-maps `"off"`/`"none"` to `extra_body["thinking"] = {"type": "disabled"}`
/// (and `reasoning_effort = None`) and other values to `{"type": "adaptive"}`,
/// unless `extra_body` already contains `"thinking"` (which is preserved verbatim).
pub fn apply_reasoning_effort(
    provider: Provider,
    effort: Option<String>,
    generation: &mut causa::kernel::GenerationOptions,
) {
    match provider {
        Provider::OpenAiChat | Provider::OpenAiResponses => {
            generation.reasoning_effort = effort;
        }
        Provider::Anthropic => {
            if generation.extra_body.contains_key("thinking") {
                generation.reasoning_effort = effort;
            } else if let Some(value) = effort {
                if value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("none") {
                    generation.extra_body.insert(
                        "thinking".to_owned(),
                        serde_json::json!({ "type": "disabled" }),
                    );
                    generation.reasoning_effort = None;
                } else {
                    generation.extra_body.insert(
                        "thinking".to_owned(),
                        serde_json::json!({ "type": "adaptive" }),
                    );
                    generation.reasoning_effort = Some(value);
                }
            } else {
                generation.reasoning_effort = None;
            }
        }
    }
}

/// Render options read for one protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenderOptions {
    Chat(ChatRenderOptions),
    Responses(ResponsesRenderOptions),
    Anthropic(AnthropicRenderOptions),
}

// Shared syntax for an environment credential reference and an MCP environment name.
pub(crate) fn valid_environment_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && bytes.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// Validate a credential store or profile entry name (`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`).
///
/// Strictly disallows `.`, whitespace, control characters, and punctuation so
/// unquoted TOML table headers like `[credentials.<name>]` and `[profiles.<name>]`
/// never split into nested dotted tables.
pub fn valid_credential_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
}

// Endpoint syntax shared by the model endpoint and remote MCP servers.
pub(crate) fn valid_http_endpoint(endpoint: &str) -> bool {
    url::Url::parse(endpoint).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && !endpoint.chars().any(char::is_whitespace)
    })
}

/// A definition rejected before credential resolution or provider execution.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DefinitionError {
    /// A saved workspace path cannot depend on the process working directory.
    #[error("workspace root must be an absolute nonempty path")]
    InvalidWorkspaceRoot,
    /// Enabled tools require one explicit workspace resource.
    #[error("workspace root is required when tools are enabled")]
    WorkspaceRequired,
    /// A capability may appear only once in the fixed catalog.
    #[error("workspace tool selection contains a duplicate")]
    DuplicateTool,
    /// Effective bounds cannot exceed the supported hard limits or be zero.
    #[error("workspace tool limits must be positive and no greater than the supported bounds")]
    InvalidToolLimits,
    /// No explicit nonblank model identifier was provided.
    #[error("model identifier must not be blank")]
    BlankModel,
    /// The reference is not a valid environment variable or credential store entry name.
    #[error(
        "credential reference must name a valid environment variable or credential store entry"
    )]
    InvalidCredentialReference,
    /// Endpoint syntax or embedded credential-bearing components are forbidden.
    #[error("endpoint must be an absolute HTTP(S) URL without credentials, query or fragment")]
    InvalidEndpoint,
    /// A zero output limit can never produce a response.
    #[error("max_output_tokens must be positive when set")]
    InvalidMaxOutputTokens,
    /// Temperature is outside the provider-accepted finite range.
    #[error("temperature must be finite and within 0.0..=2.0 (or 0.0..=1.0 for Anthropic)")]
    InvalidTemperature,
    /// A zero context window can never hold a request.
    #[error("context_window must be positive when set")]
    InvalidContextWindow,
    /// The compaction trigger percentage is outside the supported range.
    #[error("compact_threshold must be between 10 and 95")]
    InvalidCompactThreshold,
    /// At least the first model call must be allowed.
    #[error("max_model_attempts must be positive when set")]
    InvalidModelAttempts,
    /// A render option is unknown to the provider's protocol or has an
    /// invalid value. The message omits the table's contents.
    #[error("render_options has a key or value the provider's protocol does not accept")]
    InvalidRenderOptions,
    /// The deadline cannot be represented on this platform.
    #[error("work timeout cannot be represented")]
    UnrepresentableTimeout,
    /// An MCP server snapshot is malformed, duplicated or exceeds the supported
    /// count. The message is static and omits environment values.
    #[error("MCP server configuration is invalid")]
    InvalidMcpConfig,
    /// Command settings are zero, inverted or above the hard timeout ceiling.
    #[error("command settings require 1 <= default timeout <= maximum timeout <= 600 seconds")]
    InvalidCommandSettings,
    /// Command settings may not be present without selecting `run_command`.
    #[error("command settings require the run_command tool")]
    CommandSettingsWithoutTool,
    /// A prelude path or skill directory is empty or not absolute.
    #[error("prelude paths and skill directories must be nonempty absolute paths")]
    InvalidPreludeConfig,
    /// Code execution settings have a bound outside supported limits.
    #[error("code execution settings exceed supported bounds")]
    InvalidCodeExecutionSettings,
    /// Reasoning effort is blank or contains control characters.
    #[error("reasoning_effort must not be blank or contain control characters")]
    InvalidReasoningEffort,
    /// Requested reasoning effort is not enabled for the selected model.
    #[error("{}", format_unsupported_effort(effort, allowed))]
    UnsupportedReasoningEffort {
        /// Requested effort value after trimming.
        effort: String,
        /// Enabled efforts configured for the target model.
        allowed: Vec<String>,
    },
    /// Profile name is blank or contains control characters.
    #[error("profile name must not be blank or contain control characters")]
    InvalidProfile,
}

fn format_unsupported_effort(effort: &str, allowed: &[String]) -> String {
    if allowed.is_empty() {
        format!(
            "reasoning effort '{effort}' is not enabled for this model (only 'off' or 'default' allowed)"
        )
    } else {
        format!(
            "reasoning effort '{effort}' is not enabled for this model (enabled: {})",
            allowed.join(", ")
        )
    }
}

/// Compare two optional ceilings where `None` represents unlimited (`None > Some(n)`).
pub(crate) fn limit_exceeds(child: Option<u32>, parent: Option<u32>) -> bool {
    match (child, parent) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(c), Some(p)) => c > p,
    }
}

/// Tighten an optional ceiling against another optional ceiling (`None` = unlimited).
pub(crate) fn min_limit(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}
