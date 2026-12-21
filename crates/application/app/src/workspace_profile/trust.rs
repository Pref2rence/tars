//! Read-only `.tars/` trust summaries and TOCTOU-safe per-artifact trust confirmation.

use super::ArtifactTrustState;
use std::fs;
use std::path::{Path, PathBuf};
use tars_catalog::agents::{AgentDiagnosticKind, WorkspaceAgentTrustDetail, scan_workspace_agents};
use tars_config::mcp::{MAX_MCP_FILE_BYTES, read_mcp_file_nofollow};
use tars_config::rules_file::load_rules_file;
use tars_config::workspace_config::{load_workspace_config, workspace_config_diff};
use tars_store_sqlite::{SessionStore, sha256_hex};

/// Maximum number of profile entries returned in a bounded trust summary.
const MAX_SUMMARY_PROFILES: usize = 128;
/// Maximum byte length of a diff snippet included in a bounded trust summary.
const MAX_SUMMARY_DIFF_BYTES: usize = 4096;

/// Content-pinned `.tars/` artifact kinds accepted by explicit trust confirmation RPCs.
///
/// Deliberately excludes folder-level trust (`trusted_workspaces` / `commands/*.md`)
/// and discovery toggles (`skills/`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceArtifactKind {
    /// `<workspace_root>/.tars/workspace.toml`
    WorkspaceConfig,
    /// `<workspace_root>/.tars/agents/*.md`
    WorkspaceAgents,
    /// `<workspace_root>/.tars/permissions.toml`
    PermissionsToml,
    /// `<workspace_root>/.tars/mcp.json`
    WorkspaceMcp,
}

impl WorkspaceArtifactKind {
    /// Parse a wire artifact identifier into a content-pinned artifact kind.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "workspace_config" => Some(Self::WorkspaceConfig),
            "workspace_agents" => Some(Self::WorkspaceAgents),
            "permissions_toml" => Some(Self::PermissionsToml),
            "workspace_mcp" => Some(Self::WorkspaceMcp),
            _ => None,
        }
    }

    /// Stable snake_case identifier matching SQLite `workspace_trust.kind`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkspaceConfig => "workspace_config",
            Self::WorkspaceAgents => "workspace_agents",
            Self::PermissionsToml => "permissions_toml",
            Self::WorkspaceMcp => "workspace_mcp",
        }
    }
}

/// Fail-closed error returned by explicit workspace artifact trust confirmation.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceTrustError {
    /// Supplied digest is not a 64-character lowercase hexadecimal SHA-256 string.
    #[error("expected 64-character lowercase hex sha256")]
    InvalidDigest,
    /// Target artifact does not exist or is empty.
    #[error("{0} is absent or empty")]
    Absent(&'static str),
    /// Target `.tars/` path or artifact is a symlink.
    #[error("{0} must not be a symlink")]
    SymlinkRejected(&'static str),
    /// Target artifact failed strict parsing or safety validation.
    #[error("invalid {kind}: {reason}")]
    InvalidArtifact {
        /// Artifact identifier.
        kind: &'static str,
        /// Safe diagnostic summary without secrets.
        reason: String,
    },
    /// Live on-disk artifact digest differs from the caller's reviewed digest (TOCTOU).
    #[error("{kind} changed since review (hash mismatch)")]
    HashMismatch {
        /// Artifact identifier.
        kind: &'static str,
    },
    /// Persistent store write or read failure.
    #[error("failed to persist workspace trust: {0}")]
    Store(String),
}

/// Bounded read-only trust summary for a single file artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactDigestStatus {
    /// Trust classification (`absent`, `trusted`, `untrusted`, `modified`, `invalid`, or `unavailable (schema v9)`).
    pub status: ArtifactTrustState,
    /// Lowercase SHA-256 hex digest of the current on-disk snapshot, when readable.
    pub sha256: Option<String>,
}

/// Bounded read-only trust summary for `.tars/workspace.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceConfigSummary {
    /// Trust classification of `.tars/workspace.toml`.
    pub status: ArtifactTrustState,
    /// Lowercase SHA-256 hex digest of the current raw file text, when readable.
    pub sha256: Option<String>,
    /// Selected `default_profile` name, if declared.
    pub default_profile: Option<String>,
    /// Whether `default_profile` targets a `.tars/agents/*.md` preset (dual gate).
    pub requires_workspace_agents: bool,
    /// Whether the dual trust gate is currently satisfied.
    pub active: bool,
    /// Bounded diff snippet against the previously trusted snapshot when `modified`.
    pub diff: Option<String>,
}

/// Bounded read-only trust summary for `.tars/agents/*.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceAgentsSummary {
    /// Trust classification of `.tars/agents/*.md`.
    pub status: ArtifactTrustState,
    /// Lowercase SHA-256 hex digest of the canonical manifest text, when non-empty.
    pub sha256: Option<String>,
    /// Bounded list of discovered workspace profile metadata (no instruction bodies).
    pub profiles: Vec<WorkspaceAgentTrustDetail>,
    /// Whether `profiles` was truncated to stay within bounds.
    pub truncated: bool,
}

/// Combined read-only summary of all `.tars/` trust states for a workspace.
///
/// Contains no secret values, no absolute paths, and no raw instruction bodies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceTrustSummary {
    /// `.tars/workspace.toml` trust state.
    pub workspace_config: WorkspaceConfigSummary,
    /// `.tars/agents/*.md` trust state.
    pub workspace_agents: WorkspaceAgentsSummary,
    /// `.tars/permissions.toml` trust state.
    pub permissions_toml: ArtifactDigestStatus,
    /// `.tars/mcp.json` trust state.
    pub workspace_mcp: ArtifactDigestStatus,
    /// Whether `workspace_root` is in `trusted_workspaces` (gates `.tars/commands/*.md`).
    pub commands_folder_trusted: bool,
    /// Number of `.tars/commands/*.md` entries present.
    pub commands_count: usize,
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn reject_symlink_dir(path: &Path, label: &'static str) -> Result<(), WorkspaceTrustError> {
    if is_symlink(path) {
        return Err(WorkspaceTrustError::SymlinkRejected(label));
    }
    Ok(())
}

fn reject_symlinked_agents_entries(agents_dir: &Path) -> Result<(), WorkspaceTrustError> {
    if !agents_dir.exists() && !is_symlink(agents_dir) {
        return Ok(());
    }
    reject_symlink_dir(agents_dir, ".tars/agents")?;
    let Ok(entries) = fs::read_dir(agents_dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_md = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.ends_with(".md"));
        if is_md && is_symlink(&path) {
            return Err(WorkspaceTrustError::SymlinkRejected(".tars/agents/*.md"));
        }
    }
    Ok(())
}

fn truncate_diff(diff: String) -> String {
    if diff.len() <= MAX_SUMMARY_DIFF_BYTES {
        return diff;
    }
    let end = diff.floor_char_boundary(MAX_SUMMARY_DIFF_BYTES);
    format!("{}…", &diff[..end])
}

/// Read-only inspection of all `.tars/` artifact trust states for `workspace_root`.
///
/// Never creates `<store_dir>/tars.db`, never migrates older schemas, and returns no
/// secrets, absolute paths, or raw instruction bodies.
pub fn inspect_workspace_trust_summary(
    store_dir: Option<&Path>,
    workspace_root: &Path,
) -> WorkspaceTrustSummary {
    let store = store_dir.map(|dir| SessionStore::new(dir.to_path_buf()));
    let schema_v9 = store
        .as_ref()
        .and_then(|s| s.read_schema_version().ok().flatten())
        .is_some_and(|v| v < 10);

    // 1. .tars/agents/*.md
    let snap = scan_workspace_agents(workspace_root);
    let has_blocking_agent_diag = snap.diagnostics.iter().any(|d| {
        matches!(
            d.kind,
            AgentDiagnosticKind::SymlinkEscape
                | AgentDiagnosticKind::TooLarge
                | AgentDiagnosticKind::DirectoryUnavailable
        )
    });
    let agents_sha =
        (!snap.manifest_text.is_empty()).then(|| sha256_hex(snap.manifest_text.as_bytes()));
    let agents_status = if snap.manifest_text.is_empty() {
        if has_blocking_agent_diag || is_symlink(&workspace_root.join(".tars").join("agents")) {
            ArtifactTrustState::Invalid
        } else {
            ArtifactTrustState::Absent
        }
    } else if has_blocking_agent_diag {
        ArtifactTrustState::Invalid
    } else if let Some(ref s) = store {
        match s.read_workspace_agents_trust(&snap.workspace_root) {
            Ok(Some(prev)) if prev == snap.manifest_text => ArtifactTrustState::Trusted,
            Ok(Some(_)) => ArtifactTrustState::Modified,
            Ok(None) | Err(_) => ArtifactTrustState::Untrusted,
        }
    } else {
        ArtifactTrustState::Untrusted
    };
    let mut profile_details: Vec<WorkspaceAgentTrustDetail> = snap
        .presets
        .iter()
        .map(|p| WorkspaceAgentTrustDetail {
            name: p.name.clone(),
            system_prompt_mode: p.system_prompt_mode,
            tools: p.tools.clone(),
            mcp: p.mcp.clone(),
            model_profile: p.model.as_ref().and_then(|m| m.profile.clone()),
        })
        .collect();
    profile_details.sort_by(|a, b| a.name.cmp(&b.name));
    let profiles_truncated = profile_details.len() > MAX_SUMMARY_PROFILES;
    profile_details.truncate(MAX_SUMMARY_PROFILES);

    // 2. .tars/workspace.toml
    let ws_cfg_summary = match load_workspace_config(workspace_root) {
        Ok(None) => WorkspaceConfigSummary {
            status: ArtifactTrustState::Absent,
            sha256: None,
            default_profile: None,
            requires_workspace_agents: false,
            active: false,
            diff: None,
        },
        Err(_) => WorkspaceConfigSummary {
            status: ArtifactTrustState::Invalid,
            sha256: None,
            default_profile: None,
            requires_workspace_agents: false,
            active: false,
            diff: None,
        },
        Ok(Some(loaded)) => {
            let current_sha = sha256_hex(loaded.raw_text.as_bytes());
            let default_profile = loaded.config.default_profile.clone();
            let requires_ws_agents = default_profile
                .as_deref()
                .is_some_and(|name| snap.presets.iter().any(|p| p.name == name));
            let (status, diff) = if schema_v9 {
                (ArtifactTrustState::UnavailableSchemaV9, None)
            } else if let Some(ref s) = store {
                match s.read_workspace_config_trust(&loaded.workspace_root) {
                    Ok(Some(prev)) if sha256_hex(prev.as_bytes()) == current_sha => {
                        (ArtifactTrustState::Trusted, None)
                    }
                    Ok(Some(prev)) => (
                        ArtifactTrustState::Modified,
                        Some(truncate_diff(workspace_config_diff(
                            &prev,
                            &loaded.raw_text,
                        ))),
                    ),
                    Ok(None) | Err(_) => (ArtifactTrustState::Untrusted, None),
                }
            } else {
                (ArtifactTrustState::Untrusted, None)
            };
            let active = status == ArtifactTrustState::Trusted
                && (!requires_ws_agents || agents_status == ArtifactTrustState::Trusted);
            WorkspaceConfigSummary {
                status,
                sha256: Some(current_sha),
                default_profile,
                requires_workspace_agents: requires_ws_agents,
                active,
                diff,
            }
        }
    };

    // 3. .tars/permissions.toml
    let dot_tars = workspace_root.join(".tars");
    let rules_path = dot_tars.join("permissions.toml");
    let permissions_toml = if is_symlink(&dot_tars) || is_symlink(&rules_path) {
        ArtifactDigestStatus {
            status: ArtifactTrustState::Invalid,
            sha256: None,
        }
    } else {
        match load_rules_file(&rules_path) {
            Ok(None) => ArtifactDigestStatus {
                status: ArtifactTrustState::Absent,
                sha256: None,
            },
            Err(_) => ArtifactDigestStatus {
                status: ArtifactTrustState::Invalid,
                sha256: None,
            },
            Ok(Some(loaded)) => {
                let current_sha = sha256_hex(loaded.raw_text.as_bytes());
                let canon = fs::canonicalize(workspace_root)
                    .unwrap_or_else(|_| workspace_root.to_path_buf());
                let status = if let Some(ref s) = store {
                    match s.read_workspace_rules_trust(&canon) {
                        Ok(Some(prev)) if prev.as_bytes() == loaded.raw_text.as_bytes() => {
                            ArtifactTrustState::Trusted
                        }
                        Ok(Some(_)) => ArtifactTrustState::Modified,
                        Ok(None) | Err(_) => ArtifactTrustState::Untrusted,
                    }
                } else {
                    ArtifactTrustState::Untrusted
                };
                ArtifactDigestStatus {
                    status,
                    sha256: Some(current_sha),
                }
            }
        }
    };

    // 4. .tars/mcp.json
    let mcp_path = dot_tars.join("mcp.json");
    let workspace_mcp = match read_mcp_file_nofollow(&mcp_path, MAX_MCP_FILE_BYTES) {
        Ok(None) => ArtifactDigestStatus {
            status: ArtifactTrustState::Absent,
            sha256: None,
        },
        Err(_) => ArtifactDigestStatus {
            status: ArtifactTrustState::Invalid,
            sha256: None,
        },
        Ok(Some(raw_text)) => {
            let current_sha = sha256_hex(raw_text.as_bytes());
            let canon =
                fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
            let status = if let Some(ref s) = store {
                match s.read_workspace_mcp_trust(&canon) {
                    Ok(Some(prev)) if sha256_hex(prev.as_bytes()) == current_sha => {
                        ArtifactTrustState::Trusted
                    }
                    Ok(Some(_)) => ArtifactTrustState::Modified,
                    Ok(None) | Err(_) => ArtifactTrustState::Untrusted,
                }
            } else {
                ArtifactTrustState::Untrusted
            };
            ArtifactDigestStatus {
                status,
                sha256: Some(current_sha),
            }
        }
    };

    // 5. .tars/commands/*.md (folder-trusted)
    let commands_dir = dot_tars.join("commands");
    let commands_count = if commands_dir.is_dir() && !is_symlink(&commands_dir) {
        fs::read_dir(&commands_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| !n.starts_with('.') && n.ends_with(".md"))
            })
            .count()
    } else {
        0
    };
    let commands_folder_trusted = if commands_count > 0 {
        store
            .as_ref()
            .and_then(|s| s.is_workspace_folder_trusted(workspace_root).ok())
            .unwrap_or(false)
    } else {
        false
    };

    WorkspaceTrustSummary {
        workspace_config: ws_cfg_summary,
        workspace_agents: WorkspaceAgentsSummary {
            status: agents_status,
            sha256: agents_sha,
            profiles: profile_details,
            truncated: profiles_truncated,
        },
        permissions_toml,
        workspace_mcp,
        commands_folder_trusted,
        commands_count,
    }
}

/// Validate a single `.tars/` artifact on disk and persist its trust row only if its
/// current canonical SHA-256 digest matches `expected_sha256`.
///
/// Rejects symlinks, malformed files, stale hashes (TOCTOU), and never grants folder
/// trust or touches unrelated `.tars/` artifacts or global `config.toml`.
pub fn confirm_workspace_artifact_trust(
    store_dir: &Path,
    workspace_root: &Path,
    kind: WorkspaceArtifactKind,
    expected_sha256: &str,
) -> Result<String, WorkspaceTrustError> {
    if !is_valid_sha256_hex(expected_sha256) {
        return Err(WorkspaceTrustError::InvalidDigest);
    }
    let dot_tars = workspace_root.join(".tars");
    reject_symlink_dir(&dot_tars, ".tars")?;
    let store = SessionStore::new(store_dir.to_path_buf());
    let (canon_ws, payload) = load_artifact_for_trust(workspace_root, kind)?;
    let actual_sha = sha256_hex(payload.as_bytes());
    if actual_sha != expected_sha256 {
        return Err(WorkspaceTrustError::HashMismatch {
            kind: kind.as_str(),
        });
    }
    write_single_trust(&store, &canon_ws, kind, &payload)?;
    Ok(actual_sha)
}

/// Validate and persist explicit startup trust flags (`--trust-workspace-config` and/or
/// `--trust-workspace-agents`) for `workspace_root` before building a new session definition.
///
/// Absent files are harmless no-ops. Present malformed or symlinked files fail closed.
pub fn pre_trust_workspace_artifacts(
    store_dir: &Path,
    workspace_root: &Path,
    trust_config: bool,
    trust_agents: bool,
) -> Result<(), WorkspaceTrustError> {
    if !trust_config && !trust_agents {
        return Ok(());
    }
    let dot_tars = workspace_root.join(".tars");
    if dot_tars.exists() || is_symlink(&dot_tars) {
        reject_symlink_dir(&dot_tars, ".tars")?;
    } else {
        return Ok(());
    }
    let store = SessionStore::new(store_dir.to_path_buf());
    if trust_config {
        match load_artifact_for_trust(workspace_root, WorkspaceArtifactKind::WorkspaceConfig) {
            Ok((canon_ws, payload)) => {
                write_single_trust(
                    &store,
                    &canon_ws,
                    WorkspaceArtifactKind::WorkspaceConfig,
                    &payload,
                )?;
            }
            Err(WorkspaceTrustError::Absent(_)) => {}
            Err(err) => return Err(err),
        }
    }
    if trust_agents {
        match load_artifact_for_trust(workspace_root, WorkspaceArtifactKind::WorkspaceAgents) {
            Ok((canon_ws, payload)) => {
                write_single_trust(
                    &store,
                    &canon_ws,
                    WorkspaceArtifactKind::WorkspaceAgents,
                    &payload,
                )?;
            }
            Err(WorkspaceTrustError::Absent(_)) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn load_artifact_for_trust(
    workspace_root: &Path,
    kind: WorkspaceArtifactKind,
) -> Result<(PathBuf, String), WorkspaceTrustError> {
    let dot_tars = workspace_root.join(".tars");
    match kind {
        WorkspaceArtifactKind::WorkspaceConfig => {
            reject_symlink_dir(&dot_tars.join("workspace.toml"), ".tars/workspace.toml")?;
            let loaded = load_workspace_config(workspace_root)
                .map_err(|err| WorkspaceTrustError::InvalidArtifact {
                    kind: kind.as_str(),
                    reason: err.to_string(),
                })?
                .ok_or(WorkspaceTrustError::Absent(kind.as_str()))?;
            Ok((loaded.workspace_root, loaded.raw_text))
        }
        WorkspaceArtifactKind::WorkspaceAgents => {
            reject_symlinked_agents_entries(&dot_tars.join("agents"))?;
            let snap = scan_workspace_agents(workspace_root);
            if let Some(diag) = snap.diagnostics.iter().find(|d| {
                matches!(
                    d.kind,
                    AgentDiagnosticKind::SymlinkEscape
                        | AgentDiagnosticKind::TooLarge
                        | AgentDiagnosticKind::DirectoryUnavailable
                        | AgentDiagnosticKind::IoError
                        | AgentDiagnosticKind::InvalidUtf8
                        | AgentDiagnosticKind::InvalidFrontmatter
                        | AgentDiagnosticKind::InvalidName
                        | AgentDiagnosticKind::InvalidDescription
                        | AgentDiagnosticKind::InvalidTools
                        | AgentDiagnosticKind::InvalidMcp
                        | AgentDiagnosticKind::InvalidSystemPromptMode
                        | AgentDiagnosticKind::InvalidModel
                )
            }) {
                return Err(WorkspaceTrustError::InvalidArtifact {
                    kind: kind.as_str(),
                    reason: diag.message.clone(),
                });
            }
            if snap.manifest_text.is_empty() {
                return Err(WorkspaceTrustError::Absent(kind.as_str()));
            }
            Ok((snap.workspace_root, snap.manifest_text))
        }
        WorkspaceArtifactKind::PermissionsToml => {
            let rules_path = dot_tars.join("permissions.toml");
            reject_symlink_dir(&rules_path, ".tars/permissions.toml")?;
            let loaded = load_rules_file(&rules_path)
                .map_err(|err| WorkspaceTrustError::InvalidArtifact {
                    kind: kind.as_str(),
                    reason: err.to_string(),
                })?
                .ok_or(WorkspaceTrustError::Absent(kind.as_str()))?;
            let canon =
                fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
            Ok((canon, loaded.raw_text))
        }
        WorkspaceArtifactKind::WorkspaceMcp => {
            reject_symlink_dir(&dot_tars.join("mcp.json"), ".tars/mcp.json")?;
            let loaded = tars_extensions::mcp::load_workspace_mcp_snapshot(workspace_root)
                .ok_or(WorkspaceTrustError::Absent(kind.as_str()))?;
            match loaded {
                tars_extensions::mcp::LoadedWorkspaceMcp::Malformed { reason, .. } => {
                    Err(WorkspaceTrustError::InvalidArtifact {
                        kind: kind.as_str(),
                        reason,
                    })
                }
                tars_extensions::mcp::LoadedWorkspaceMcp::Valid {
                    workspace_root,
                    raw_text,
                    servers,
                    ..
                } => {
                    if servers.is_empty() {
                        return Err(WorkspaceTrustError::Absent(kind.as_str()));
                    }
                    Ok((workspace_root, raw_text))
                }
            }
        }
    }
}

fn write_single_trust(
    store: &SessionStore,
    canon_ws: &Path,
    kind: WorkspaceArtifactKind,
    payload: &str,
) -> Result<(), WorkspaceTrustError> {
    let res = match kind {
        WorkspaceArtifactKind::WorkspaceConfig => {
            store.write_workspace_config_trust(canon_ws, payload)
        }
        WorkspaceArtifactKind::WorkspaceAgents => {
            store.write_workspace_agents_trust(canon_ws, payload)
        }
        WorkspaceArtifactKind::PermissionsToml => {
            store.write_workspace_rules_trust(canon_ws, payload)
        }
        WorkspaceArtifactKind::WorkspaceMcp => store.write_workspace_mcp_trust(canon_ws, payload),
    };
    res.map_err(|err| WorkspaceTrustError::Store(err.to_string()))
}
