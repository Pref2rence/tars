//! Permission modes, approval channels, and execution pipeline orchestrator.

pub mod rules;

pub use crate::policy::{
    ParsePermissionModeError, PermissionDecision, PermissionDecisionKind, PermissionMode,
    RuleScope, RuleSource, ToolPermissionClass, WriteAction, escape_untrusted_text,
};
pub use rules::{
    CommandRule, CommandRuleSet, RuleDecision, RuleMatch, parse_command, suggest_command_prefixes,
};
pub(crate) use tars_governance::approval::ApprovalsHub;
pub use tars_governance::approval::{
    ApprovalDecision, ApprovalOrigin, ApprovalReceiver, ApprovalReply, ApprovalRequest,
    ApprovalSubject, ClarificationAnswer, ClarificationDecision, ClarificationOption,
    ClarificationQuestion, ClarificationReceiver, ClarificationReply, ClarificationRequest,
    CommandTarget, command_body,
};
pub(crate) use tars_governance::orchestrator::{ToolPolicyProcessor, wait_for_control_stop};
pub use tars_governance::view::PermissionView;
pub(crate) use tars_governance::view::{PermissionHub, WorkspaceRulesBackend};

#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
use crate::policy::{PermissionVerdict, decide};

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;

#[cfg(test)]
mod trust_tests;
