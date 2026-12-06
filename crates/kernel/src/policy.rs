//! Shared permission policy vocabulary, mode decisions, and untrusted-text escaping.

mod decision;
mod escape;
mod mode;
mod rules;

pub use decision::{
    PermissionDecision, PermissionDecisionKind, PermissionVerdict, ToolPermissionClass,
    WriteAction, decide,
};
pub use escape::{escape_untrusted_text, truncate_utf8_boundary};
pub use mode::{ParsePermissionModeError, PermissionMode};
pub use rules::{MAX_RULES_FILE_BYTES, RuleScope, RuleSource};
