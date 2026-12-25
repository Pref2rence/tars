//! Safe `mcp.json` discovery, listing, and atomic add/remove helpers.
//!
//! All mutations serialize to canonical `mcp.json` schema, re-validate via
//! [`crate::mcp::parse_mcp_json`] (rejecting plaintext secrets and invalid IDs
//! or URLs before touching disk), and replace the target atomically.

use crate::error::ConfigError;
use crate::file::Config;
use crate::fs_atomic::{ReplaceMode, atomic_write_bytes};
use crate::mcp::{MAX_MCP_FILE_BYTES, parse_mcp_json, read_mcp_file_nofollow};
use crate::paths::user_tars_dir;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use tars_kernel::definition::{McpApproval, McpServerConfig, valid_server_id};

/// One configured MCP server together with whether the active profile selects it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfiguredMcpServerEntry {
    /// Validated MCP server configuration from `mcp.json`.
    pub config: McpServerConfig,
    /// Whether the active/selected profile's `mcp` list includes `config.id`.
    pub selected_by_profile: bool,
}

/// Resolve the effective `mcp.json` path (`TARS_MCP_CONFIG`, else loaded `mcp_source`,
/// else `<config_dir>/mcp.json`, else `<user_tars_dir>/mcp.json`).
pub fn resolve_mcp_config_path(config: &Config) -> Result<PathBuf, ConfigError> {
    resolve_mcp_config_path_with_env(config, std::env::var_os("TARS_MCP_CONFIG").as_deref())
}

/// Resolve the effective `mcp.json` path using an explicit `env_override` in
/// place of the `TARS_MCP_CONFIG` environment variable.
pub fn resolve_mcp_config_path_with_env(
    config: &Config,
    env_override: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, ConfigError> {
    if let Some(path) = env_override {
        let path = PathBuf::from(path);
        if path.as_os_str().is_empty() {
            return Err(ConfigError::EmptyPath);
        }
        return if path.is_absolute() {
            Ok(path)
        } else {
            Ok(std::env::current_dir()
                .map_err(|error| ConfigError::Io {
                    path: path.clone(),
                    kind: error.kind(),
                })?
                .join(path))
        };
    }
    if let Some(path) = config.mcp_source() {
        return Ok(path.to_path_buf());
    }
    if let Some(dir) = config.config_dir() {
        return Ok(dir.join("mcp.json"));
    }
    if let Some(dir) = user_tars_dir() {
        return Ok(dir.join("mcp.json"));
    }
    Err(ConfigError::EmptyPath)
}

/// List configured MCP servers from a loaded [`Config`] together with active-profile selection.
pub fn list_mcp_servers(
    config: &Config,
    profile: Option<&str>,
) -> Result<Vec<ConfiguredMcpServerEntry>, ConfigError> {
    let selected = config.selected_mcp_ids(profile)?;
    Ok(config
        .mcp_servers()
        .values()
        .cloned()
        .map(|server| ConfiguredMcpServerEntry {
            selected_by_profile: selected.iter().any(|id| id == &server.id),
            config: server,
        })
        .collect())
}

/// Read and list configured MCP servers directly from `path`, annotating `selected_ids`.
pub fn list_configured_mcp_servers(
    path: &Path,
    selected_ids: &[String],
) -> Result<Vec<ConfiguredMcpServerEntry>, ConfigError> {
    if path.as_os_str().is_empty() {
        return Err(ConfigError::EmptyPath);
    }
    let Some(text) = read_mcp_file_nofollow(path, MAX_MCP_FILE_BYTES)? else {
        return Ok(Vec::new());
    };
    let (servers, _) = parse_mcp_json(&text)?;
    Ok(servers
        .into_values()
        .map(|server| ConfiguredMcpServerEntry {
            selected_by_profile: selected_ids.iter().any(|id| id == &server.id),
            config: server,
        })
        .collect())
}

/// Add or update one MCP server in `path` atomically, failing closed if the server
/// contains plaintext secrets or violates `mcp.json` schema rules.
pub fn upsert_mcp_server(
    path: &Path,
    server: &McpServerConfig,
) -> Result<BTreeMap<String, McpServerConfig>, ConfigError> {
    if path.as_os_str().is_empty() {
        return Err(ConfigError::EmptyPath);
    }
    server.validate().map_err(ConfigError::Definition)?;
    reject_existing_symlink(path)?;

    let mut root_obj = match read_mcp_file_nofollow(path, MAX_MCP_FILE_BYTES)? {
        Some(text) => {
            let _ = parse_mcp_json(&text)?;
            let val: Value =
                serde_json::from_str(&text).map_err(|error| ConfigError::McpSyntax {
                    line: error.line(),
                    column: error.column(),
                })?;
            val.as_object().cloned().ok_or_else(|| {
                ConfigError::InvalidMcpFile("mcp.json root must be an object".into())
            })?
        }
        None => Map::new(),
    };

    let servers_entry = root_obj
        .entry("mcpServers".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if servers_entry.is_null() {
        *servers_entry = Value::Object(Map::new());
    }
    let servers_map = servers_entry
        .as_object_mut()
        .ok_or_else(|| ConfigError::InvalidMcpFile("'mcpServers' must be an object".to_owned()))?;
    servers_map.insert(server.id.clone(), mcp_server_to_json_value(server));

    let mut rendered = serde_json::to_string_pretty(&Value::Object(root_obj)).map_err(|error| {
        ConfigError::InvalidMcpFile(format!("failed to serialize mcp.json: {error}"))
    })?;
    rendered.push('\n');
    if rendered.len() > MAX_MCP_FILE_BYTES {
        return Err(ConfigError::TooLarge);
    }

    // Re-validate full document before touching disk so plaintext secrets and invalid URLs fail closed.
    let (parsed, _) = parse_mcp_json(&rendered)?;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| ConfigError::Io {
            path: parent.to_path_buf(),
            kind: error.kind(),
        })?;
    }
    reject_existing_symlink(path)?;
    atomic_write_bytes(
        path,
        Some(".mcp.json.pending-"),
        rendered.as_bytes(),
        ReplaceMode::Overwrite,
    )
    .map_err(|error| ConfigError::Io {
        path: path.to_path_buf(),
        kind: error.kind(),
    })?;

    Ok(parsed)
}

/// Remove one MCP server by `server_id` from `path` atomically.
///
/// Returns `Ok(true)` if the server existed and was removed, or `Ok(false)` if
/// `path` does not exist or did not contain `server_id`.
pub fn remove_mcp_server(path: &Path, server_id: &str) -> Result<bool, ConfigError> {
    if path.as_os_str().is_empty() {
        return Err(ConfigError::EmptyPath);
    }
    if !valid_server_id(server_id) {
        return Err(ConfigError::InvalidMcpFile(format!(
            "invalid MCP server id '{server_id}'"
        )));
    }
    reject_existing_symlink(path)?;
    let Some(text) = read_mcp_file_nofollow(path, MAX_MCP_FILE_BYTES)? else {
        return Ok(false);
    };
    let _ = parse_mcp_json(&text)?;
    let val: Value = serde_json::from_str(&text).map_err(|error| ConfigError::McpSyntax {
        line: error.line(),
        column: error.column(),
    })?;
    let mut root_obj = val
        .as_object()
        .cloned()
        .ok_or_else(|| ConfigError::InvalidMcpFile("mcp.json root must be an object".into()))?;
    let Some(servers_entry) = root_obj.get_mut("mcpServers") else {
        return Ok(false);
    };
    if servers_entry.is_null() {
        return Ok(false);
    }
    let servers_map = servers_entry
        .as_object_mut()
        .ok_or_else(|| ConfigError::InvalidMcpFile("'mcpServers' must be an object".to_owned()))?;
    if servers_map.remove(server_id).is_none() {
        return Ok(false);
    }

    let mut rendered = serde_json::to_string_pretty(&Value::Object(root_obj)).map_err(|error| {
        ConfigError::InvalidMcpFile(format!("failed to serialize mcp.json: {error}"))
    })?;
    rendered.push('\n');
    if rendered.len() > MAX_MCP_FILE_BYTES {
        return Err(ConfigError::TooLarge);
    }
    let _ = parse_mcp_json(&rendered)?;

    reject_existing_symlink(path)?;
    atomic_write_bytes(
        path,
        Some(".mcp.json.pending-"),
        rendered.as_bytes(),
        ReplaceMode::Overwrite,
    )
    .map_err(|error| ConfigError::Io {
        path: path.to_path_buf(),
        kind: error.kind(),
    })?;
    Ok(true)
}

fn reject_existing_symlink(path: &Path) -> Result<(), ConfigError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(ConfigError::SymlinkNotAllowed(path.to_path_buf()))
        }
        Ok(meta) if !meta.file_type().is_file() => Err(ConfigError::InvalidMcpFile(format!(
            "MCP config {:?} must be a regular file",
            path
        ))),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ConfigError::Io {
            path: path.to_path_buf(),
            kind: error.kind(),
        }),
    }
}

fn approval_str(approval: McpApproval) -> &'static str {
    match approval {
        McpApproval::Prompt => "prompt",
        McpApproval::Writes => "writes",
        McpApproval::Approve => "approve",
    }
}

fn mcp_server_to_json_value(server: &McpServerConfig) -> Value {
    let mut obj = Map::new();
    if let Some(command) = &server.command {
        obj.insert("type".to_owned(), Value::String("stdio".to_owned()));
        obj.insert("command".to_owned(), Value::String(command.clone()));
        if !server.args.is_empty() {
            obj.insert(
                "args".to_owned(),
                Value::Array(server.args.iter().cloned().map(Value::String).collect()),
            );
        }
        if !server.env.is_empty() {
            let env_map: Map<String, Value> = server
                .env
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            obj.insert("env".to_owned(), Value::Object(env_map));
        }
    } else if let Some(url) = &server.url {
        obj.insert("type".to_owned(), Value::String("http".to_owned()));
        obj.insert("url".to_owned(), Value::String(url.clone()));
        if !server.headers.is_empty() {
            let headers_map: Map<String, Value> = server
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            obj.insert("headers".to_owned(), Value::Object(headers_map));
        }
    }
    if server.startup_timeout_sec != 10 {
        obj.insert(
            "startupTimeoutSec".to_owned(),
            Value::Number(server.startup_timeout_sec.into()),
        );
    }
    if server.tool_timeout_sec != 60 {
        obj.insert(
            "toolTimeoutSec".to_owned(),
            Value::Number(server.tool_timeout_sec.into()),
        );
    }
    if let Some(enabled) = &server.enabled_tools {
        obj.insert(
            "enabledTools".to_owned(),
            Value::Array(enabled.iter().cloned().map(Value::String).collect()),
        );
    }
    if let Some(disabled) = &server.disabled_tools {
        obj.insert(
            "disabledTools".to_owned(),
            Value::Array(disabled.iter().cloned().map(Value::String).collect()),
        );
    }
    if server.approval != McpApproval::Prompt {
        obj.insert(
            "approval".to_owned(),
            Value::String(approval_str(server.approval).to_owned()),
        );
    }
    if !server.tools.is_empty() {
        let tools_map: Map<String, Value> = server
            .tools
            .iter()
            .map(|(name, setting)| {
                let mut entry = Map::new();
                entry.insert(
                    "approval".to_owned(),
                    Value::String(approval_str(setting.approval).to_owned()),
                );
                (name.clone(), Value::Object(entry))
            })
            .collect();
        obj.insert("tools".to_owned(), Value::Object(tools_map));
    }
    if server.required {
        obj.insert("required".to_owned(), Value::Bool(true));
    }
    if let Some(defer) = server.defer {
        obj.insert("defer".to_owned(), Value::Bool(defer));
    }
    Value::Object(obj)
}
