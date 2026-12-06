//! Shared startup configuration for application entry points.
//!
//! Re-exports the Ring 2 `tars-config` adapter while legacy `tars-core` facades migrate.

#[cfg(test)]
use tars_config::resolve_mcp_config_path_with_env;
pub use tars_config::{
    Config, ConfigError, ConfigSource, ConfiguredMcpServerEntry, CredentialsError,
    CredentialsFileStatus, CredentialsStore, DefinitionOverrides, DiscoveredModel,
    DynamicCustomOverride, MAX_CREDENTIALS_FILE_BYTES, ModelDiscoveryError, ModelLimits,
    ModelProfile, OnboardingError, OnboardingInput, PROVIDER_PRESETS, PreludeOverrides,
    ProfileUpsertInput, ProviderPreset, StaticCustomOverride, TuiTheme,
    credentials_path_for_config, default_config_path, default_credentials_path, default_store_dir,
    default_tools_for_current_platform, default_tools_for_sandbox, derive_models_url,
    fetch_available_models, find_provider_preset, list_configured_mcp_servers, list_mcp_servers,
    parse_mcp, parse_tools, remove_mcp_server, render_initial_config, resolve_mcp_config_path,
    upsert_mcp_server, upsert_profile_in_config, user_tars_dir, write_initial_config,
};
pub(crate) use tars_config::{
    MAX_MCP_FILE_BYTES, parse_mcp_json, process_home_dir, read_mcp_file_nofollow,
    resolve_user_tars_dir,
};

#[cfg(test)]
mod tests;
