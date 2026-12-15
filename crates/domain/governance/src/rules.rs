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

/// Compute a unified diff between `previous_trusted` and `current_text` for
/// `<workspace_root>/.tars/permissions.toml`.
pub fn workspace_rules_diff(previous_trusted: &str, current_text: &str) -> String {
    similar::TextDiff::from_lines(previous_trusted, current_text)
        .unified_diff()
        .context_radius(3)
        .header("a/.tars/permissions.toml", "b/.tars/permissions.toml")
        .to_string()
}

#[cfg(test)]
mod tests;
