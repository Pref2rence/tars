//! Command approval rules: conservative shell parsing, TOML loading, and evaluation.

mod file;

#[cfg(test)]
mod tests;

pub use crate::policy::{RuleScope, RuleSource};
pub(crate) use file::StoreWorkspaceRulesAppender;
pub use file::{
    FORBIDDEN_SINGLE_WORD_ALLOW, LoadedRulesFile, MAX_RULES_COUNT, MAX_RULES_FILE_BYTES,
    RulesFileError, format_command_rule_block, load_rules_file, parse_rules_toml,
    workspace_rules_diff,
};
#[cfg(test)]
pub(crate) use tars_governance::rules::apply_command_rule;
pub use tars_governance::rules::{
    CommandRule, CommandRuleSet, RuleDecision, RuleMatch, parse_command, suggest_command_prefixes,
};
