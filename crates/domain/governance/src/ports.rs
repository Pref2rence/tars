//! Hexagonal port traits and value contracts for governance persistence adapters.

use crate::rules::CommandRule;
use std::path::Path;

/// Artifact trust key for `<workspace_root>/.tars/permissions.toml`.
pub const TRUST_KIND_PERMISSIONS_TOML: &str = "permissions_toml";
/// Artifact trust key for `<workspace_root>/.tars/agents/*.md`.
pub const TRUST_KIND_WORKSPACE_AGENTS: &str = "workspace_agents";
/// Artifact trust key for `<workspace_root>/.tars/mcp.json`.
pub const TRUST_KIND_WORKSPACE_MCP: &str = "workspace_mcp";
/// Artifact trust key for `<workspace_root>/.tars/workspace.toml`.
pub const TRUST_KIND_WORKSPACE_CONFIG: &str = "workspace_config";

/// Generic failure returned by governance persistence port adapters.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct GovernancePortError {
    /// Human-readable diagnostic summary without exposing secrets.
    pub message: String,
}

impl GovernancePortError {
    /// Construct a [`GovernancePortError`] from a diagnostic message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Failure when appending rules to `<workspace_root>/.tars/permissions.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceAppendError {
    /// The file on disk changed since the session trusted it (TOCTOU protection).
    ExternalModification,
    /// Rules validation or file/store I/O failed.
    Failed,
}

/// Outcome of safely appending rules to `<workspace_root>/.tars/permissions.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceAppendOutcome {
    /// Updated raw UTF-8 text written to `.tars/permissions.toml` (and trusted in storage).
    pub new_raw_text: String,
    /// Rules that were newly added (identical existing rules are skipped).
    pub added_rules: Vec<CommandRule>,
}

/// Domain port for atomically appending workspace command rules and updating trust state.
pub trait WorkspaceRulesAppender: Send + Sync {
    /// Safely append `new_rules` under `workspace_root`, verifying `expected_trusted_text`
    /// against external modification before persisting and refreshing trust.
    fn append_workspace_rules(
        &self,
        workspace_root: &Path,
        expected_trusted_text: Option<&str>,
        new_rules: &[CommandRule],
    ) -> Result<WorkspaceAppendOutcome, WorkspaceAppendError>;
}

/// Domain port for reading and recording folder-level workspace trust decisions.
pub trait FolderTrustStore: Send + Sync {
    /// Return whether `workspace_root` has an active folder trust grant.
    fn is_folder_trusted(&self, workspace_root: &Path) -> Result<bool, GovernancePortError>;

    /// Record or update the folder trust decision for `workspace_root`.
    fn set_folder_trusted(
        &self,
        workspace_root: &Path,
        trusted: bool,
    ) -> Result<(), GovernancePortError>;
}

/// Domain port for reading and recording trusted workspace artifact raw snapshots.
pub trait WorkspaceArtifactTrustStore: Send + Sync {
    /// Fetch the last trusted raw UTF-8 text for a named artifact under `workspace_root`.
    fn read_trusted_snapshot(
        &self,
        workspace_root: &Path,
        artifact_key: &str,
    ) -> Result<Option<String>, GovernancePortError>;

    /// Persist `raw_text` as the trusted baseline snapshot for `artifact_key` under `workspace_root`.
    fn write_trusted_snapshot(
        &self,
        workspace_root: &Path,
        artifact_key: &str,
        raw_text: &str,
    ) -> Result<(), GovernancePortError>;
}

/// Domain port for loading parsed user-level and workspace-level command permission rules.
pub trait CommandRulesRepository: Send + Sync {
    /// Load validated command rules and optional raw UTF-8 source text for `rules_path`.
    ///
    /// Returns `Ok(None)` when `rules_path` does not exist.
    fn load_rules_file(
        &self,
        rules_path: &Path,
    ) -> Result<Option<(Vec<CommandRule>, String)>, GovernancePortError>;
}
