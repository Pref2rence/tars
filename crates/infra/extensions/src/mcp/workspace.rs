//! Trust-gated workspace `<workspace_root>/.tars/mcp.json` loader.
//!
//! Workspace MCP configuration is loaded only when opening or creating a
//! session with a bound workspace root—never by `Config::load` or CWD discovery.
//! Untrusted or malformed files start zero processes and never expand `${VAR}`
//! templates before user trust confirmation.

use super::status::{MAX_MCP_SERVERS, bounded_reason};
use std::path::{Path, PathBuf};
use tars_config::mcp::{MAX_MCP_FILE_BYTES, parse_mcp_json, read_mcp_file_nofollow};
use tars_kernel::definition::McpServerConfig;

/// Pending user trust prompt for `<workspace_root>/.tars/mcp.json`.
///
/// Template variables (`${VAR}`) inside server configs and diffs are never
/// expanded before display; malformed files carry `malformed_reason` instead
/// of raw untrusted text so secret values are never echoed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceMcpTrustPrompt {
    /// Canonicalized workspace root containing `.tars/mcp.json`.
    pub workspace_root: PathBuf,
    /// Validated server definitions parsed from `.tars/mcp.json` (empty if malformed).
    pub servers: Vec<McpServerConfig>,
    /// Unified diff against the previously trusted `.tars/mcp.json`, when changed and valid.
    pub diff: Option<String>,
    /// Bounded error summary if `.tars/mcp.json` failed safety or schema validation.
    pub malformed_reason: Option<String>,
}

/// Trust and activation status of workspace `<workspace_root>/.tars/mcp.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceMcpReport {
    /// Path to `<canonical_workspace_root>/.tars/mcp.json`, when a workspace is configured.
    pub file_path: Option<PathBuf>,
    /// Whether this session has a Store that can persist workspace MCP trust.
    pub can_trust: bool,
    /// Whether `.tars/mcp.json` is currently trusted (also `true` when absent or empty).
    pub trusted: bool,
    /// Non-empty validation or I/O error if `.tars/mcp.json` was rejected.
    pub malformed_reason: Option<String>,
}

impl Default for WorkspaceMcpReport {
    fn default() -> Self {
        Self {
            file_path: None,
            can_trust: false,
            trusted: true,
            malformed_reason: None,
        }
    }
}

/// Open-time snapshot of `<workspace_root>/.tars/mcp.json` used for TOCTOU-safe trust acceptance.
#[derive(Clone, Debug)]
pub struct WorkspaceMcpSnapshot {
    /// Canonicalized workspace root containing `.tars/mcp.json`.
    pub workspace_root: PathBuf,
    /// Raw UTF-8 JSON bytes read from `.tars/mcp.json`.
    pub raw_text: String,
    /// Validated workspace MCP server definitions parsed from `raw_text`.
    pub servers: Vec<McpServerConfig>,
    /// Validation or I/O failure reason when malformed, if any.
    pub malformed_reason: Option<String>,
}

/// Result of safely inspecting `<workspace_root>/.tars/mcp.json` on disk.
pub enum LoadedWorkspaceMcp {
    /// `.tars/mcp.json` was read and validated without expanding templates.
    Valid {
        /// Canonicalized workspace root containing `.tars/mcp.json`.
        workspace_root: PathBuf,
        /// Full path to `.tars/mcp.json`.
        file_path: PathBuf,
        /// Raw UTF-8 JSON content.
        raw_text: String,
        /// Parsed and validated server definitions.
        servers: Vec<McpServerConfig>,
    },
    /// `.tars/mcp.json` or `.tars/` failed validation or symlink checks.
    Malformed {
        /// Workspace root containing the rejected configuration.
        workspace_root: PathBuf,
        /// Expected `.tars/mcp.json` path.
        file_path: PathBuf,
        /// Bounded error summary safe to display without secret leakage.
        reason: String,
    },
}

/// Compute a unified diff between `previous_trusted` and `current_text` for
/// `<workspace_root>/.tars/mcp.json`.
pub fn workspace_mcp_diff(previous_trusted: &str, current_text: &str) -> String {
    similar::TextDiff::from_lines(previous_trusted, current_text)
        .unified_diff()
        .context_radius(3)
        .header("a/.tars/mcp.json", "b/.tars/mcp.json")
        .to_string()
}

/// Inspect `<workspace_root>/.tars/mcp.json` safely without expanding templates
/// or starting any MCP server processes.
pub fn load_workspace_mcp_snapshot(workspace_root: &Path) -> Option<LoadedWorkspaceMcp> {
    let canonical_root = match std::fs::canonicalize(workspace_root) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            return Some(LoadedWorkspaceMcp::Malformed {
                workspace_root: workspace_root.to_path_buf(),
                file_path: workspace_root.join(".tars").join("mcp.json"),
                reason: bounded_reason(&format!(
                    "could not inspect workspace root: {}",
                    error.kind()
                )),
            });
        }
    };
    let dot_tars = canonical_root.join(".tars");
    let mcp_path = dot_tars.join("mcp.json");

    match std::fs::symlink_metadata(&dot_tars) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Some(LoadedWorkspaceMcp::Malformed {
                workspace_root: canonical_root,
                file_path: mcp_path,
                reason: "workspace .tars directory must not be a symlink".to_owned(),
            });
        }
        Ok(meta) if !meta.file_type().is_dir() => {
            return Some(LoadedWorkspaceMcp::Malformed {
                workspace_root: canonical_root,
                file_path: mcp_path,
                reason: "workspace .tars path must be a directory".to_owned(),
            });
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            return Some(LoadedWorkspaceMcp::Malformed {
                workspace_root: canonical_root,
                file_path: mcp_path,
                reason: bounded_reason(&format!("could not inspect .tars: {}", error.kind())),
            });
        }
    }

    let raw_text = match read_mcp_file_nofollow(&mcp_path, MAX_MCP_FILE_BYTES) {
        Ok(Some(text)) => text,
        Ok(None) => return None,
        Err(error) => {
            return Some(LoadedWorkspaceMcp::Malformed {
                workspace_root: canonical_root,
                file_path: mcp_path,
                reason: bounded_reason(&error.to_string()),
            });
        }
    };

    match parse_mcp_json(&raw_text) {
        Ok((servers_map, _warnings)) => {
            let servers: Vec<McpServerConfig> = servers_map.into_values().collect();
            if servers.len() > MAX_MCP_SERVERS {
                return Some(LoadedWorkspaceMcp::Malformed {
                    workspace_root: canonical_root,
                    file_path: mcp_path,
                    reason: format!(
                        ".tars/mcp.json defines {} servers, exceeding maximum of {MAX_MCP_SERVERS}",
                        servers.len()
                    ),
                });
            }
            Some(LoadedWorkspaceMcp::Valid {
                workspace_root: canonical_root,
                file_path: mcp_path,
                raw_text,
                servers,
            })
        }
        Err(error) => Some(LoadedWorkspaceMcp::Malformed {
            workspace_root: canonical_root,
            file_path: mcp_path,
            reason: bounded_reason(&error.to_string()),
        }),
    }
}
