//! Permission mode definitions and parsing.

use serde::{Deserialize, Serialize};

/// The execution permission mode controlling which tool calls require approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    /// Read-only mode: only read tools execute; write tools are refused.
    ReadOnly,
    /// Ask mode: write tools require approval before execution.
    #[default]
    Ask,
    /// Workspace access mode: workspace writes and sandboxed commands execute without asking.
    #[serde(alias = "accept-edits")]
    WorkspaceAccess,
    /// Full access mode: all tools execute without asking.
    FullAccess,
}

impl PermissionMode {
    /// Returns the canonical kebab-case string slice for this mode.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Ask => "ask",
            Self::WorkspaceAccess => "workspace-access",
            Self::FullAccess => "full-access",
        }
    }
}

impl std::fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Error returned when parsing an unrecognized permission mode string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "unknown permission mode: '{0}' (expected 'read-only', 'ask', 'workspace-access', or 'full-access')"
)]
pub struct ParsePermissionModeError(pub String);

impl std::str::FromStr for PermissionMode {
    type Err = ParsePermissionModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "read-only" => Ok(Self::ReadOnly),
            "ask" => Ok(Self::Ask),
            "workspace-access" | "accept-edits" => Ok(Self::WorkspaceAccess),
            "full-access" => Ok(Self::FullAccess),
            other => Err(ParsePermissionModeError(other.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PermissionMode;

    #[test]
    fn workspace_access_is_canonical_and_accept_edits_alias_is_accepted() {
        assert_eq!(PermissionMode::WorkspaceAccess.as_str(), "workspace-access");
        assert_eq!(
            "workspace-access".parse::<PermissionMode>(),
            Ok(PermissionMode::WorkspaceAccess)
        );
        assert_eq!(
            "accept-edits".parse::<PermissionMode>(),
            Ok(PermissionMode::WorkspaceAccess)
        );
        assert_eq!(
            serde_json::to_string(&PermissionMode::WorkspaceAccess).unwrap(),
            "\"workspace-access\""
        );
        assert_eq!(
            serde_json::from_str::<PermissionMode>("\"accept-edits\"").unwrap(),
            PermissionMode::WorkspaceAccess
        );
    }
}
