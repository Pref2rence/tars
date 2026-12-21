//! Pure domain governance bounded context: permission policies, command rules, and approvals.
//!
//! `tars-governance` sits in Ring 1 above `tars-kernel` and defines hexagonal ports
//! for persistence and progress reporting so it carries zero database, TOML, or
//! terminal UI dependencies.
#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod approval;
pub mod orchestrator;
pub mod ports;
pub mod rules;
pub mod view;

pub use approval::{
    ApprovalDecision, ApprovalOrigin, ApprovalReceiver, ApprovalReply, ApprovalRequest,
    ApprovalSubject, ApprovalsHub, ClarificationAnswer, ClarificationDecision, ClarificationOption,
    ClarificationQuestion, ClarificationReceiver, ClarificationReply, ClarificationRequest,
    CommandTarget, command_body,
};
pub use orchestrator::{ToolPolicyProcessor, wait_for_control_stop};
pub use ports::{
    CommandRulesRepository, FolderTrustStore, GovernancePortError, TRUST_KIND_PERMISSIONS_TOML,
    TRUST_KIND_WORKSPACE_AGENTS, TRUST_KIND_WORKSPACE_CONFIG, TRUST_KIND_WORKSPACE_MCP,
    WorkspaceAppendError, WorkspaceAppendOutcome, WorkspaceArtifactTrustStore,
    WorkspaceRulesAppender,
};
pub use rules::{
    CommandRule, CommandRuleSet, EvaluatedPermission, FORBIDDEN_SINGLE_WORD_ALLOW, RuleDecision,
    RuleMatch, apply_command_rule, is_forbidden_single_word_allow, parse_command,
    suggest_command_prefixes, workspace_rules_diff,
};
pub use tars_kernel::policy::{
    ParsePermissionModeError, PermissionDecision, PermissionDecisionKind, PermissionMode,
    RuleScope, RuleSource, ToolPermissionClass, WriteAction, escape_untrusted_text,
};
pub use view::{PermissionHub, PermissionView, WorkspaceRulesBackend};
