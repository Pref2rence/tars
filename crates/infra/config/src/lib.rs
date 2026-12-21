//! Shared startup configuration, credentials, onboarding, provider presets,
//! atomic non-workspace persistence, and command rules TOML adapters for TARS.
//!
//! `tars-config` sits in Ring 2 as the sole owner of the `toml` parser/serializer
//! across the workspace. TOML supplies new-session defaults and never acts as
//! mutable global session state.
#![deny(unsafe_code)]
#![deny(missing_docs)]

mod credentials;
mod error;
mod file;
pub mod fs_atomic;
pub mod mcp;
pub mod mcp_manage;
mod model;
mod model_discovery;
mod onboarding;
pub mod paths;
mod providers;
pub mod rules_file;
pub mod tool_source;
pub mod workspace_config;

pub use credentials::{
    CredentialsError, CredentialsFileStatus, CredentialsStore, MAX_CREDENTIALS_FILE_BYTES,
    credentials_path_for_config, default_credentials_path,
};
pub use error::ConfigError;
pub use file::{Config, ConfigSource, TuiTheme};
pub use mcp::{MAX_MCP_FILE_BYTES, parse_mcp_json, read_mcp_file_nofollow};
pub use mcp_manage::{
    ConfiguredMcpServerEntry, list_configured_mcp_servers, list_mcp_servers, remove_mcp_server,
    resolve_mcp_config_path, resolve_mcp_config_path_with_env, upsert_mcp_server,
};
pub use model::{
    DefinitionOverrides, DynamicCustomOverride, PreludeOverrides, StaticCustomOverride, parse_mcp,
    parse_tools,
};
pub use model_discovery::{
    DiscoveredModel, ModelDiscoveryError, derive_models_url, fetch_available_models,
};
pub use onboarding::{
    OnboardingError, OnboardingInput, default_config_path, default_store_dir,
    default_tools_for_current_platform, default_tools_for_sandbox, render_initial_config,
    write_initial_config,
};
pub use paths::{process_home_dir, resolve_user_tars_dir, user_tars_dir};
pub use providers::{
    PROVIDER_PRESETS, ProfileUpsertInput, ProviderPreset, find_provider_preset,
    upsert_profile_in_config, upsert_web_search_in_config,
};
pub use tars_kernel::definition::{
    ModelLimits, ModelProfile, WebSearchConfig, WebSearchProviderKind,
};
pub use tool_source::{ToolSource, ToolSourceError};

#[cfg(test)]
mod rules_file_tests;
#[cfg(test)]
mod tests;
