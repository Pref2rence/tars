//! Configuration validation and loading error types.

use std::{io, path::PathBuf};
use tars_kernel::definition::DefinitionError;

/// Configuration errors omit TOML source snippets and credential values.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// File access failed, without echoing its contents.
    #[error("configuration file {path:?}: {kind:?}")]
    Io {
        /// Requested file.
        path: PathBuf,
        /// I/O category.
        kind: io::ErrorKind,
    },
    /// Invalid TOML, unknown field, or a value with the wrong type.
    #[error("invalid TOML or configuration field at line {line}, column {column}")]
    Syntax {
        /// One-based line.
        line: usize,
        /// One-based column.
        column: usize,
    },
    /// Invalid mcp.json syntax.
    #[error("invalid mcp.json syntax at line {line}, column {column}")]
    McpSyntax {
        /// One-based line.
        line: usize,
        /// One-based column.
        column: usize,
    },
    /// An invalid mcp.json shape or rule violation.
    #[error("{0}")]
    InvalidMcpFile(String),
    /// MCP servers cannot be configured in config.toml.
    #[error("MCP servers are configured in mcp.json")]
    McpConfiguredInToml,
    /// The file format is not supported.
    #[error("unsupported configuration version {0}; expected 1")]
    Version(u32),
    /// File exceeds the startup configuration bound.
    #[error("configuration exceeds 1 MiB")]
    TooLarge,
    /// A present path must not be empty.
    #[error("configuration directory must not be empty")]
    EmptyPath,
    /// Preset names must be nonblank.
    #[error("profile name must not be blank")]
    EmptyProfile,
    /// Profile name does not match the allowed identifier syntax.
    #[error(
        "profile name must be 1..=64 ASCII alphanumeric, '_' or '-' characters starting with alphanumeric"
    )]
    InvalidProfileName,
    /// Profile `models` entries must be non-empty, free of control characters, and unique.
    #[error("profile {0:?} has invalid or duplicate entries in models")]
    InvalidProfileModels(String),
    /// Both `credential` and `api_key_env` were set on the same profile.
    #[error("credential and api_key_env cannot both be set")]
    ConflictingCredential,
    /// Anthropic profiles require a positive `max_output_tokens` limit.
    #[error("Anthropic profiles require a positive max_output_tokens value")]
    AnthropicRequiresMaxOutputTokens,
    /// Configuration file path is a symbolic link.
    #[error("configuration file {0:?} must not be a symlink")]
    SymlinkNotAllowed(PathBuf),
    /// Existing `config.toml` uses an inline or dotted `[profiles]` layout that cannot be safely updated in place.
    #[error(
        "config.toml uses an inline or dotted [profiles] layout that cannot be safely updated in place"
    )]
    UnsupportedProfileLayout,
    /// The `[external_tools] rg` value is not a usable source.
    #[error("[external_tools] rg must be \"auto\", \"managed\", \"system\", or an absolute path")]
    InvalidExternalTool,
    /// The top-level `session_id_header` is not a valid HTTP header name.
    #[error("session_id_header must be empty or a valid ASCII HTTP header name")]
    InvalidSessionIdHeader,
    /// The selected preset does not exist.
    #[error("unknown configuration profile {0:?}")]
    UnknownProfile(String),
    /// No explicit protocol or selected preset supplied a protocol.
    #[error("provider is required via --provider or a configuration profile")]
    ProviderRequired,
    /// No explicit model or selected preset supplied a model.
    #[error("model is required via --model or a configuration profile")]
    ModelRequired,
    /// Configured deadlines use the same range as entry-point arguments.
    #[error("timeout must be 1..86400 seconds")]
    InvalidTimeout,
    /// A selected workspace cannot be fixed to a usable directory.
    #[error("workspace root is unavailable or is not a directory: {kind:?}")]
    Workspace {
        /// Original filesystem failure category.
        kind: io::ErrorKind,
    },
    /// Tool names must be known, unique capabilities.
    #[error("tools must be a comma-separated selection of {0} without duplicates")]
    InvalidTools(String),
    /// A configured MCP server is malformed or a selection repeats an id.
    /// The message contains only the id, never environment values.
    #[error("MCP server {0:?} has an invalid definition or is selected more than once")]
    InvalidMcpServer(String),
    /// A selected server id has no top-level definition.
    #[error("unknown MCP server {0:?}")]
    UnknownMcpServer(String),
    /// Both `system_prompt` and `system_prompt_file` were set at the same level.
    #[error("system_prompt and system_prompt_file cannot both be set")]
    ConflictingSystemPrompt,
    /// Both `dynamic_context` and `dynamic_context_file` were set at the same level.
    #[error("dynamic_context and dynamic_context_file cannot both be set")]
    ConflictingDynamicContext,
    /// An explicit `system_prompt_file` or `dynamic_context_file` is missing, non-UTF-8, or not a regular file.
    #[error("prelude file {path:?}: {reason}")]
    PreludeFile {
        /// Configured file path.
        path: PathBuf,
        /// Validation failure reason.
        reason: String,
    },
    /// An explicit skill directory is unavailable or is not a directory.
    #[error("skill directory {path:?} is unavailable or is not a directory: {kind:?}")]
    SkillDirectory {
        /// Configured directory path.
        path: PathBuf,
        /// Original filesystem error category.
        kind: io::ErrorKind,
    },
    /// An explicit agent directory is unavailable or is not a directory.
    #[error("agent directory {path:?} is unavailable or is not a directory: {kind:?}")]
    AgentDirectory {
        /// Configured directory path.
        path: PathBuf,
        /// Original filesystem error category.
        kind: io::ErrorKind,
    },
    /// A fixed-definition value is invalid.
    #[error(transparent)]
    Definition(DefinitionError),
}
