//! Command permission rules: conservative command parser, matching, and rule evaluation.

mod eval;
mod parse;

pub use eval::{
    CommandRule, CommandRuleSet, EvaluatedPermission, RuleDecision, RuleMatch, apply_command_rule,
};
pub use parse::{
    FORBIDDEN_SINGLE_WORD_ALLOW, is_forbidden_single_word_allow, parse_command,
    suggest_command_prefixes,
};
