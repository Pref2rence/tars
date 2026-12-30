//! Tool permission classifications, mode verdict evaluation, and decision records.

use super::mode::PermissionMode;
use super::rules::RuleSource;

/// Action performed by a file write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteAction {
    /// A new file was created.
    Created,
    /// An existing file was updated.
    Updated,
}

impl WriteAction {
    /// Canonical action text.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
        }
    }
}

impl std::fmt::Display for WriteAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Categorization of a tool call for permission mode checking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolPermissionClass {
    /// Read-only built-in tool or an MCP tool under writes declaring read_only without destructive.
    KnownReadOnly,
    /// Built-in workspace write tools: `write_file`, `edit_file`.
    BuiltinWrite,
    /// Built-in sandboxed command tool.
    BuiltinCommand,
    /// Built-in command tool requested to run outside the sandbox.
    CommandOutsideSandbox,
    /// MCP tool requiring confirmation: prompt approval, or writes approval without read-only or with destructive.
    McpPrompt,
    /// MCP tool configured with approve approval.
    McpApprove,
}

const MODES: [PermissionMode; 4] = [
    PermissionMode::ReadOnly,
    PermissionMode::Ask,
    PermissionMode::WorkspaceAccess,
    PermissionMode::FullAccess,
];

fn mode_hint(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "Minimum permission mode: read-only.",
        PermissionMode::Ask => "Minimum permission mode: ask (blocked in read-only).",
        PermissionMode::WorkspaceAccess => "Minimum permission mode: workspace-access.",
        PermissionMode::FullAccess => "Minimum permission mode: full-access.",
    }
}

impl ToolPermissionClass {
    /// First mode that can allow the call. Approval may still be required.
    pub fn minimum_permission_mode(self) -> PermissionMode {
        MODES
            .into_iter()
            .find(|&mode| decide(mode, self) != PermissionVerdict::Reject)
            .expect("full-access permits every tool class")
    }
}

/// Exclude host-generated suffixes from descriptive text used for tool discovery.
pub fn without_permission_mode_hint(description: &str) -> &str {
    let text = description.trim_end();
    for mode in MODES {
        if let Some(body) = text.strip_suffix(mode_hint(mode)) {
            return body.trim_end();
        }
    }
    description
}

/// Append a static minimum permission-mode hint to a model-facing tool description.
///
/// The hint is derived purely from [`ToolPermissionClass`] and never depends on
/// the live runtime mode, keeping tool declarations byte-identical across mode
/// transitions so provider prompt caches remain warm.
pub fn append_permission_mode_hint(description: &str, category: ToolPermissionClass) -> String {
    let hint = mode_hint(category.minimum_permission_mode());
    let trimmed = without_permission_mode_hint(description).trim();
    if trimmed.is_empty() {
        return hint.to_owned();
    }
    format!("{trimmed} {hint}")
}

/// Verdict returned when evaluating a tool category under an active permission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionVerdict {
    /// Execute directly without asking.
    Execute,
    /// Ask for confirmation before execution.
    Ask,
    /// Reject the call without asking.
    Reject,
}

/// Evaluates a tool category against the active permission mode according to the policy table.
pub fn decide(mode: PermissionMode, category: ToolPermissionClass) -> PermissionVerdict {
    match mode {
        PermissionMode::ReadOnly => match category {
            ToolPermissionClass::KnownReadOnly => PermissionVerdict::Execute,
            ToolPermissionClass::BuiltinWrite
            | ToolPermissionClass::BuiltinCommand
            | ToolPermissionClass::CommandOutsideSandbox
            | ToolPermissionClass::McpPrompt
            | ToolPermissionClass::McpApprove => PermissionVerdict::Reject,
        },
        PermissionMode::Ask => match category {
            ToolPermissionClass::KnownReadOnly | ToolPermissionClass::McpApprove => {
                PermissionVerdict::Execute
            }
            ToolPermissionClass::BuiltinWrite
            | ToolPermissionClass::BuiltinCommand
            | ToolPermissionClass::CommandOutsideSandbox
            | ToolPermissionClass::McpPrompt => PermissionVerdict::Ask,
        },
        PermissionMode::WorkspaceAccess => match category {
            ToolPermissionClass::KnownReadOnly
            | ToolPermissionClass::BuiltinWrite
            | ToolPermissionClass::BuiltinCommand
            | ToolPermissionClass::McpApprove => PermissionVerdict::Execute,
            ToolPermissionClass::CommandOutsideSandbox | ToolPermissionClass::McpPrompt => {
                PermissionVerdict::Ask
            }
        },
        PermissionMode::FullAccess => PermissionVerdict::Execute,
    }
}

/// The specific permission decision recorded for a tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionDecision {
    /// Mode active when the decision was made.
    pub mode: PermissionMode,
    /// Revision of the permission state when the decision was made.
    pub revision: u64,
    /// Kind of permission decision rendered.
    pub kind: PermissionDecisionKind,
    /// Command rule provenance when a rule governed or modified the decision.
    pub rule: Option<RuleSource>,
}

impl PermissionDecision {
    /// Human-readable provenance summary when a command rule governed or
    /// prompted this decision, suitable for tool progress and transcript lines.
    pub fn rule_summary(&self) -> Option<String> {
        let source = self.rule.as_ref()?;
        match self.kind {
            PermissionDecisionKind::RuleAllowed => Some(format!("allowed by {source}")),
            PermissionDecisionKind::RuleDenied => Some(format!("denied by {source}")),
            PermissionDecisionKind::AskedAndAllowed => Some(format!("asked by {source} (allowed)")),
            PermissionDecisionKind::AskedAndDenied => Some(format!("asked by {source} (denied)")),
            PermissionDecisionKind::NoConfirmationRoute => {
                Some(format!("asked by {source} (no confirmation route)"))
            }
            _ => None,
        }
    }
}

/// Kind of permission decision rendered for a tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionDecisionKind {
    /// Direct execution without asking.
    DirectExecution,
    /// Execution allowed without asking by a command rule.
    RuleAllowed,
    /// Execution approved after asking.
    AskedAndAllowed,
    /// Call rejected after asking.
    AskedAndDenied,
    /// Call rejected directly by permission mode policy.
    ModeRefused,
    /// Call rejected directly by a command rule.
    RuleDenied,
    /// Write call rejected because no prepared write record was found.
    Unprepared,
    /// Outside-sandbox call rejected because its parameters could not be
    /// decoded for permission handling.
    UnpreparedOutsideSandbox,
    /// Call rejected because no confirmation route was available.
    NoConfirmationRoute,
    /// Call rejected because the tool is unknown or unavailable.
    Unavailable,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_permission_mode_matches_decide_table_for_every_class() {
        let all_classes = [
            ToolPermissionClass::KnownReadOnly,
            ToolPermissionClass::BuiltinWrite,
            ToolPermissionClass::BuiltinCommand,
            ToolPermissionClass::CommandOutsideSandbox,
            ToolPermissionClass::McpPrompt,
            ToolPermissionClass::McpApprove,
        ];
        for class in all_classes {
            let expected = if class == ToolPermissionClass::KnownReadOnly {
                PermissionMode::ReadOnly
            } else {
                PermissionMode::Ask
            };
            assert_eq!(class.minimum_permission_mode(), expected);
            assert_ne!(decide(expected, class), PermissionVerdict::Reject);
        }
    }

    #[test]
    fn append_permission_mode_hint_is_clean_and_idempotent() {
        assert_eq!(
            append_permission_mode_hint("", ToolPermissionClass::BuiltinWrite),
            "Minimum permission mode: ask (blocked in read-only)."
        );
        let conflicting = "Update files. Minimum permission mode: read-only.";
        assert_eq!(
            append_permission_mode_hint(conflicting, ToolPermissionClass::BuiltinWrite),
            "Update files. Minimum permission mode: ask (blocked in read-only)."
        );
        let once = append_permission_mode_hint("Read a file.", ToolPermissionClass::KnownReadOnly);
        assert_eq!(once, "Read a file. Minimum permission mode: read-only.");
        assert_eq!(
            append_permission_mode_hint(&once, ToolPermissionClass::KnownReadOnly),
            once
        );
    }
}
