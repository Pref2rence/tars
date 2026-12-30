use super::{CredentialRef, Provider, Temperature};
use causa::protocol::translation::render_options::{
    AnthropicRenderOptions, ChatRenderOptions, ResponsesRenderOptions,
};

pub(super) fn protocol_render_options_for(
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
pub(super) fn validate_model_fields(
    provider: Provider,
    model: &str,
    endpoint: Option<&str>,
    credential: &CredentialRef,
    max_output_tokens: Option<u32>,
    reasoning_effort: Option<&str>,
    enabled_reasoning_efforts: Option<&[String]>,
    input_modalities: Option<&[String]>,
    temperature: Option<Temperature>,
    context_window: Option<u64>,
    max_model_attempts: Option<u32>,
    extra_tools: &[serde_json::Value],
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
    if let Some(modalities) = input_modalities {
        normalize_input_modalities(modalities)?;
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
    validate_extra_tools(extra_tools)?;
    protocol_render_options_for(provider, render_options)?;
    Ok(())
}

/// Canonical ordered list of standard thinking/reasoning effort levels.
pub const STANDARD_REASONING_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Canonical ordered list of supported model input modalities.
pub const STANDARD_INPUT_MODALITIES: [&str; 4] = ["text", "image", "audio", "pdf"];

/// Validate and normalize a list of supported model input modalities.
///
/// Each entry must match one of [`STANDARD_INPUT_MODALITIES`] (case-insensitively)
/// without control characters; duplicates are collapsed in canonical order.
pub fn normalize_input_modalities(raw: &[String]) -> Result<Vec<String>, DefinitionError> {
    let mut enabled = [false; STANDARD_INPUT_MODALITIES.len()];
    for item in raw {
        if item.chars().any(char::is_control) {
            return Err(DefinitionError::InvalidInputModality {
                value: "<control-char>".to_owned(),
            });
        }
        let trimmed = item.trim();
        if trimmed.is_empty() {
            return Err(DefinitionError::InvalidInputModality {
                value: String::new(),
            });
        }
        let Some(idx) = STANDARD_INPUT_MODALITIES
            .iter()
            .position(|std_mod| std_mod.eq_ignore_ascii_case(trimmed))
        else {
            return Err(DefinitionError::InvalidInputModality {
                value: trimmed.to_owned(),
            });
        };
        enabled[idx] = true;
    }
    Ok(STANDARD_INPUT_MODALITIES
        .iter()
        .zip(enabled)
        .filter(|&(_, on)| on)
        .map(|(&modality, _)| modality.to_owned())
        .collect())
}

/// Resolve an optional configured modality subset to a concrete canonical list.
///
/// `None` expands to all [`STANDARD_INPUT_MODALITIES`].
pub fn canonical_input_modalities(modalities: Option<&[String]>) -> Vec<String> {
    match modalities {
        Some(list) => list.to_vec(),
        None => STANDARD_INPUT_MODALITIES
            .iter()
            .map(|modality| (*modality).to_owned())
            .collect(),
    }
}

/// Whether `modality` is permitted under `configured` (`None` means unrestricted).
pub fn supports_input_modality(configured: Option<&[String]>, modality: &str) -> bool {
    let target = modality.trim();
    match configured {
        None => true,
        Some(allowed) => allowed
            .iter()
            .any(|entry| entry.eq_ignore_ascii_case(target)),
    }
}

/// Validate that `modality` is permitted by `configured` (`None` means unrestricted).
pub fn validate_input_modality(
    configured: Option<&[String]>,
    modality: &str,
) -> Result<(), DefinitionError> {
    if supports_input_modality(configured, modality) {
        return Ok(());
    }
    Err(DefinitionError::UnsupportedInputModality {
        modality: modality.trim().to_ascii_lowercase(),
        allowed: configured.map_or_else(Vec::new, <[String]>::to_vec),
    })
}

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
pub enum RenderOptions {
    /// OpenAI Chat Completions render options.
    Chat(ChatRenderOptions),
    /// OpenAI Responses render options.
    Responses(ResponsesRenderOptions),
    /// Anthropic Messages render options.
    Anthropic(AnthropicRenderOptions),
}

// Shared syntax for an environment credential reference and an MCP environment name.
/// Check whether `name` is a valid environment variable identifier.
pub fn valid_environment_name(name: &str) -> bool {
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
/// Check whether `endpoint` is a valid credential-free HTTP(S) URL.
pub fn valid_http_endpoint(endpoint: &str) -> bool {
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
    /// Multi-agent coordinator settings under `[agents]` exceed supported bounds or conflict.
    #[error(
        "agent coordinator settings exceed supported bounds or have per-agent concurrency above session concurrency"
    )]
    InvalidAgentSettings,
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
    /// Input modality identifier is blank, contains control characters, or is unknown.
    #[error("invalid input_modalities entry '{value}' (supported: text, image, audio, pdf)")]
    InvalidInputModality {
        /// Rejected modality entry (redacted if it contained control characters).
        value: String,
    },
    /// Supplied input modality is disabled by the active model's configured `input_modalities`.
    #[error("{}", format_unsupported_modality(modality, allowed))]
    UnsupportedInputModality {
        /// Rejected canonical modality identifier.
        modality: String,
        /// Enabled modalities configured for the target model.
        allowed: Vec<String>,
    },
    /// Profile name is blank or contains control characters.
    #[error("profile name must not be blank or contain control characters")]
    InvalidProfile,
    /// An `extra_tools` entry is not a JSON object with a non-blank string `type` field.
    #[error("extra_tools entries must be JSON objects with a non-blank string 'type' field")]
    InvalidExtraTools,
    /// Client `[web_search]` settings exceed supported bounds.
    #[error("web_search settings exceed supported bounds")]
    InvalidWebSearchSettings,
    /// `tool_search` auto threshold settings are invalid (must be positive).
    #[error(
        "tool_search requires positive thresholds, max_dynamic_tools in 1..=64 and at most 16 unique qualified MCP pins"
    )]
    InvalidToolSearchSettings,
}

/// Validate provider-native `extra_tools` declarations.
///
/// Each entry must be a JSON object with a non-blank string `"type"` field.
pub fn validate_extra_tools(extra_tools: &[serde_json::Value]) -> Result<(), DefinitionError> {
    for entry in extra_tools {
        let Some(obj) = entry.as_object() else {
            return Err(DefinitionError::InvalidExtraTools);
        };
        let Some(kind) = obj.get("type").and_then(serde_json::Value::as_str) else {
            return Err(DefinitionError::InvalidExtraTools);
        };
        if kind.trim().is_empty() || kind.chars().any(char::is_control) {
            return Err(DefinitionError::InvalidExtraTools);
        }
    }
    Ok(())
}

/// Return `true` when `endpoint` targets DeepSeek's official `https://api.deepseek.com` host.
pub fn is_deepseek_official_endpoint(endpoint: Option<&str>) -> bool {
    endpoint
        .and_then(|raw| url::Url::parse(raw.trim()).ok())
        .is_some_and(|parsed| {
            parsed.scheme().eq_ignore_ascii_case("https")
                && parsed
                    .host_str()
                    .is_some_and(|host| host.eq_ignore_ascii_case("api.deepseek.com"))
        })
}

/// Return `true` if a raw `extra_tools` JSON object declares a provider-native web search tool.
pub fn is_native_web_search_tool(tool: &serde_json::Value) -> bool {
    let Some(kind) = tool.get("type").and_then(serde_json::Value::as_str) else {
        return false;
    };
    kind.starts_with("web_search")
        || matches!(kind, "deepseek_web_search" | "openrouter:web_search")
}

/// Return the default protocol-native web search tool declaration when the provider/endpoint
/// natively supports mixing server search with client tools.
pub fn default_native_web_search_tool(
    provider: Provider,
    endpoint: Option<&str>,
) -> Option<serde_json::Value> {
    if is_deepseek_official_endpoint(endpoint) {
        return None;
    }
    match provider {
        Provider::OpenAiResponses => Some(serde_json::json!({ "type": "web_search" })),
        Provider::Anthropic => {
            Some(serde_json::json!({ "type": "web_search_20250305", "name": "web_search" }))
        }
        Provider::OpenAiChat => None,
    }
}

/// Apply an optional `web_search` boolean toggle onto `extra_tools` without inventing
/// unsupported non-function tools for Chat or non-mixable DeepSeek endpoints.
pub fn apply_web_search_to_extra_tools(
    provider: Provider,
    endpoint: Option<&str>,
    web_search: Option<bool>,
    extra_tools: &mut Vec<serde_json::Value>,
) {
    match web_search {
        Some(false) => extra_tools.retain(|tool| !is_native_web_search_tool(tool)),
        Some(true) => {
            if !extra_tools.iter().any(is_native_web_search_tool)
                && let Some(tool) = default_native_web_search_tool(provider, endpoint)
            {
                extra_tools.push(tool);
            }
        }
        None => {}
    }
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

fn format_unsupported_modality(modality: &str, allowed: &[String]) -> String {
    if allowed.is_empty() {
        format!("input modality '{modality}' is not enabled for this model (enabled: none)")
    } else {
        format!(
            "input modality '{modality}' is not enabled for this model (enabled: {})",
            allowed.join(", ")
        )
    }
}

/// Compare two optional ceilings where `None` represents unlimited (`None > Some(n)`).
pub fn limit_exceeds(child: Option<u32>, parent: Option<u32>) -> bool {
    match (child, parent) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(c), Some(p)) => c > p,
    }
}

/// Tighten an optional ceiling against another optional ceiling (`None` = unlimited).
pub fn min_limit(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}
