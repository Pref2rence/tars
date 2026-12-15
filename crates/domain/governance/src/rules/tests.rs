use super::*;
use tars_kernel::policy::{
    PermissionDecision, PermissionDecisionKind, PermissionMode, PermissionVerdict, RuleScope,
    RuleSource, ToolPermissionClass, decide,
};

fn rule(prefix: &[&str], decision: RuleDecision) -> CommandRule {
    CommandRule {
        prefix: prefix.iter().map(|s| (*s).to_owned()).collect(),
        decision,
        outside_sandbox: false,
    }
}

fn rule_outside(prefix: &[&str], decision: RuleDecision) -> CommandRule {
    CommandRule {
        prefix: prefix.iter().map(|s| (*s).to_owned()).collect(),
        decision,
        outside_sandbox: true,
    }
}

fn source(scope: RuleScope, prefix: &[&str]) -> RuleSource {
    RuleSource {
        scope,
        prefix: prefix.iter().map(|s| (*s).to_owned()).collect(),
    }
}

// --- RC01: conservative parser and prefix suggestions ---

#[test]
fn rc01_parses_supported_commands_and_connectors() {
    assert_eq!(
        parse_command("cargo test -p x"),
        Some(vec![vec![
            "cargo".into(),
            "test".into(),
            "-p".into(),
            "x".into(),
        ]])
    );
    assert_eq!(
        parse_command("git status && git diff"),
        Some(vec![
            vec!["git".into(), "status".into()],
            vec!["git".into(), "diff".into()],
        ])
    );
    assert_eq!(
        parse_command("cargo test 2>&1 | tail -n 20"),
        Some(vec![
            vec!["cargo".into(), "test".into()],
            vec!["tail".into(), "-n".into(), "20".into()],
        ])
    );
    assert_eq!(
        parse_command("echo 'a b'"),
        Some(vec![vec!["echo".into(), "a b".into()]])
    );
    assert_eq!(
        parse_command("  echo \"hello world\" ; pwd || true\n ls >/dev/null 2>/dev/null \n"),
        Some(vec![
            vec!["echo".into(), "hello world".into()],
            vec!["pwd".into()],
            vec!["true".into()],
            vec!["ls".into()],
        ])
    );
    assert_eq!(
        parse_command("--flag='a b' \"it's\" 'say \"hi\"' '$HOME'"),
        Some(vec![vec![
            "--flag=a b".into(),
            "it's".into(),
            "say \"hi\"".into(),
            "$HOME".into(),
        ]])
    );
    assert_eq!(
        parse_command("cargo test --foo=bar && git show HEAD~1"),
        Some(vec![
            vec!["cargo".into(), "test".into(), "--foo=bar".into()],
            vec!["git".into(), "show".into(), "HEAD~1".into()],
        ])
    );
    assert_eq!(
        parse_command("'X=1' cargo test"),
        Some(vec![vec!["X=1".into(), "cargo".into(), "test".into()]])
    );
    assert_eq!(
        parse_command("echo '' \"\""),
        Some(vec![vec!["echo".into(), "".into(), "".into()]])
    );
}

#[test]
fn rc01_rejects_unmatchable_constructs() {
    let rejected = [
        "",
        "   ",
        "\n\n",
        "echo $HOME",
        "echo \"$HOME\"",
        "echo `id`",
        "echo \"`id`\"",
        "echo \\n",
        "echo \"a\\nb\"",
        "ls > out",
        "ls >> out",
        "ls > /dev/null",
        "ls 1>/dev/null",
        "ls 2>&2",
        "ls 2>&1foo",
        "ls>/dev/null",
        "2>&1",
        ">/dev/null",
        "ls && 2>&1",
        "2>&1 | ls",
        "ls < in",
        "cat <<EOF\nhi\nEOF",
        "sleep 1 &",
        "(cd x && ls)",
        "{ ls; }",
        "ls *.rs",
        "ls ?.rs",
        "ls [a-z].rs",
        "cat ~/x",
        "cd ~",
        "X=1 cargo test",
        "FOO_2='bar' cargo test",
        "X= cargo test",
        "2>&1 X=1 cargo test",
        "ls # c",
        "# comment",
        "ls#c",
        "echo 'unclosed",
        "echo \"unclosed",
        "| ls",
        "ls |",
        "ls && && pwd",
        "ls ;",
        "; ls",
        "ls &&\npwd",
        "echo a\0b",
    ];
    for cmd in rejected {
        assert_eq!(
            parse_command(cmd),
            None,
            "command should not match: {cmd:?}"
        );
    }
}

#[test]
fn rc01_suggest_command_prefixes_covers_normal_flags_wrappers_and_dedup() {
    assert_eq!(
        suggest_command_prefixes("cargo test -p x && cargo test -p y && ls -la"),
        Some(vec![vec!["cargo".into(), "test".into()], vec!["ls".into()],])
    );
    assert_eq!(
        suggest_command_prefixes("echo ''"),
        Some(vec![vec!["echo".into()]])
    );
    assert_eq!(
        suggest_command_prefixes("bash -c 'echo hi'"),
        Some(vec![vec!["bash".into(), "-c".into(), "echo hi".into()]])
    );
    assert_eq!(
        suggest_command_prefixes("/bin/bash -c 'echo hi'"),
        Some(vec![vec![
            "/bin/bash".into(),
            "-c".into(),
            "echo hi".into(),
        ]])
    );
    assert_eq!(suggest_command_prefixes("bash"), None);
    assert_eq!(suggest_command_prefixes("/usr/bin/env"), None);
    assert_eq!(suggest_command_prefixes("cargo test && sudo"), None);
    assert_eq!(suggest_command_prefixes("echo $HOME"), None);
    assert_eq!(suggest_command_prefixes("'' foo"), None);
    assert_eq!(suggest_command_prefixes("bash ''"), None);
}

// --- RC02: matching and three-layer merging ---

#[test]
fn rc02_prefix_matching_boundaries() {
    let rules = CommandRuleSet::with_layers(
        vec![],
        vec![rule(&["cargo", "test"], RuleDecision::Allow)],
        vec![],
    );

    assert_eq!(
        rules.evaluate("cargo test -p x", false),
        Some(RuleMatch {
            decision: RuleDecision::Allow,
            source: source(RuleScope::Workspace, &["cargo", "test"]),
        })
    );
    assert_eq!(rules.evaluate("cargo testx", false), None);
    assert_eq!(rules.evaluate("/usr/bin/cargo test", false), None);
    assert_eq!(rules.evaluate("cargo test && cargo fmt", false), None);
}

#[test]
fn rc02_multi_segment_and_precedence_rules() {
    let rules = CommandRuleSet::with_layers(
        vec![],
        vec![
            rule(&["cargo", "test"], RuleDecision::Allow),
            rule(&["rm", "-rf"], RuleDecision::Deny),
            rule(&["cargo"], RuleDecision::Ask),
        ],
        vec![],
    );

    assert_eq!(
        rules.evaluate("cargo test; rm -rf x", false),
        Some(RuleMatch {
            decision: RuleDecision::Deny,
            source: source(RuleScope::Workspace, &["rm", "-rf"]),
        })
    );

    assert_eq!(
        rules.evaluate("cargo test", false),
        Some(RuleMatch {
            decision: RuleDecision::Ask,
            source: source(RuleScope::Workspace, &["cargo"]),
        })
    );
}

#[test]
fn rc02_cross_layer_merging_matrix() {
    let user_deny = CommandRuleSet::with_layers(
        vec![rule(&["rm"], RuleDecision::Deny)],
        vec![rule(&["rm", "-rf"], RuleDecision::Allow)],
        vec![rule(&["rm", "-rf"], RuleDecision::Allow)],
    );
    assert_eq!(
        user_deny.evaluate("rm -rf x", false),
        Some(RuleMatch {
            decision: RuleDecision::Deny,
            source: source(RuleScope::User, &["rm"]),
        })
    );

    let user_ask = CommandRuleSet::with_layers(
        vec![rule(&["git", "push"], RuleDecision::Ask)],
        vec![rule(&["git", "push"], RuleDecision::Allow)],
        vec![rule(&["git", "push"], RuleDecision::Allow)],
    );
    assert_eq!(
        user_ask.evaluate("git push origin main", false),
        Some(RuleMatch {
            decision: RuleDecision::Ask,
            source: source(RuleScope::User, &["git", "push"]),
        })
    );

    let ws_tightens_deny = CommandRuleSet::with_layers(
        vec![rule(&["cargo", "test"], RuleDecision::Allow)],
        vec![rule(&["cargo", "test"], RuleDecision::Deny)],
        vec![],
    );
    assert_eq!(
        ws_tightens_deny.evaluate("cargo test", false),
        Some(RuleMatch {
            decision: RuleDecision::Deny,
            source: source(RuleScope::Workspace, &["cargo", "test"]),
        })
    );

    let ws_tightens_ask = CommandRuleSet::with_layers(
        vec![rule(&["cargo", "test"], RuleDecision::Allow)],
        vec![rule(&["cargo", "test"], RuleDecision::Ask)],
        vec![],
    );
    assert_eq!(
        ws_tightens_ask.evaluate("cargo test", false),
        Some(RuleMatch {
            decision: RuleDecision::Ask,
            source: source(RuleScope::Workspace, &["cargo", "test"]),
        })
    );

    let combined = CommandRuleSet::with_layers(
        vec![rule(&["cargo", "test"], RuleDecision::Allow)],
        vec![rule(&["git", "status"], RuleDecision::Allow)],
        vec![rule(&["pwd"], RuleDecision::Allow)],
    );
    assert_eq!(
        combined.evaluate("cargo test && git status && pwd", false),
        Some(RuleMatch {
            decision: RuleDecision::Allow,
            source: source(RuleScope::User, &["cargo", "test"]),
        })
    );

    let priority = CommandRuleSet::with_layers(
        vec![rule(&["a"], RuleDecision::Deny)],
        vec![rule(&["b"], RuleDecision::Deny)],
        vec![rule(&["c"], RuleDecision::Deny)],
    );
    assert_eq!(
        priority.evaluate("c && b && a", false).unwrap().source,
        source(RuleScope::User, &["a"])
    );
    assert_eq!(
        priority.evaluate("c && b", false).unwrap().source,
        source(RuleScope::Workspace, &["b"])
    );
}

#[test]
fn rc02_outside_sandbox_allow_requires_every_segment_to_opt_in() {
    let rules = CommandRuleSet::with_layers(
        vec![rule_outside(&["cargo", "test"], RuleDecision::Allow)],
        vec![rule(&["git", "status"], RuleDecision::Allow)],
        vec![rule(&["rm", "-rf"], RuleDecision::Deny)],
    );

    assert_eq!(
        rules.evaluate("cargo test && git status", false),
        Some(RuleMatch {
            decision: RuleDecision::Allow,
            source: source(RuleScope::User, &["cargo", "test"]),
        })
    );
    assert_eq!(
        rules.evaluate("cargo test", true),
        Some(RuleMatch {
            decision: RuleDecision::Allow,
            source: source(RuleScope::User, &["cargo", "test"]),
        })
    );
    assert_eq!(rules.evaluate("cargo test && git status", true), None);
    assert_eq!(
        rules.evaluate("rm -rf /tmp/x", true),
        Some(RuleMatch {
            decision: RuleDecision::Deny,
            source: source(RuleScope::Session, &["rm", "-rf"]),
        })
    );
}

// --- RC03: composition table across all 4 modes x 3 rule decisions x sandbox ---

#[test]
fn rc03_apply_command_rule_truth_table() {
    let src = source(RuleScope::Workspace, &["cargo", "test"]);

    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::WorkspaceAccess,
        PermissionMode::FullAccess,
    ] {
        for class in [
            ToolPermissionClass::BuiltinCommand,
            ToolPermissionClass::CommandOutsideSandbox,
        ] {
            let base = decide(mode, class);

            let denied = apply_command_rule(
                base,
                Some(RuleMatch {
                    decision: RuleDecision::Deny,
                    source: src.clone(),
                }),
            );
            assert_eq!(denied.verdict, PermissionVerdict::Reject);
            assert_eq!(denied.fixed_kind, Some(PermissionDecisionKind::RuleDenied));
            assert_eq!(denied.rule.as_ref(), Some(&src));

            let asked = apply_command_rule(
                base,
                Some(RuleMatch {
                    decision: RuleDecision::Ask,
                    source: src.clone(),
                }),
            );
            if mode == PermissionMode::ReadOnly {
                assert_eq!(asked.verdict, PermissionVerdict::Reject);
                assert_eq!(asked.fixed_kind, Some(PermissionDecisionKind::ModeRefused));
                assert_eq!(asked.rule, None);
            } else {
                assert_eq!(asked.verdict, PermissionVerdict::Ask);
                assert_eq!(asked.fixed_kind, None);
                assert_eq!(asked.rule.as_ref(), Some(&src));
            }

            let allowed = apply_command_rule(
                base,
                Some(RuleMatch {
                    decision: RuleDecision::Allow,
                    source: src.clone(),
                }),
            );
            match base {
                PermissionVerdict::Reject => {
                    assert_eq!(allowed.verdict, PermissionVerdict::Reject);
                    assert_eq!(
                        allowed.fixed_kind,
                        Some(PermissionDecisionKind::ModeRefused)
                    );
                    assert_eq!(allowed.rule, None);
                }
                PermissionVerdict::Ask => {
                    assert_eq!(allowed.verdict, PermissionVerdict::Execute);
                    assert_eq!(
                        allowed.fixed_kind,
                        Some(PermissionDecisionKind::RuleAllowed)
                    );
                    assert_eq!(allowed.rule.as_ref(), Some(&src));
                }
                PermissionVerdict::Execute => {
                    assert_eq!(allowed.verdict, PermissionVerdict::Execute);
                    assert_eq!(
                        allowed.fixed_kind,
                        Some(PermissionDecisionKind::DirectExecution)
                    );
                    assert_eq!(allowed.rule, None);
                }
            }

            let none = apply_command_rule(base, None);
            assert_eq!(none.verdict, base);
            assert_eq!(none.rule, None);
        }
    }
}

#[test]
fn rc08_rule_source_display_and_permission_decision_rule_summary() {
    let user_src = source(RuleScope::User, &["rm", "-rf"]);
    let ws_src = source(RuleScope::Workspace, &["cargo", "test"]);
    let session_src = source(RuleScope::Session, &["git", "push"]);

    assert_eq!(user_src.to_string(), "user rule `rm -rf`");
    assert_eq!(ws_src.to_string(), "workspace rule `cargo test`");
    assert_eq!(session_src.to_string(), "session rule `git push`");

    let allowed = PermissionDecision {
        mode: PermissionMode::Ask,
        revision: 0,
        kind: PermissionDecisionKind::RuleAllowed,
        rule: Some(ws_src.clone()),
    };
    assert_eq!(
        allowed.rule_summary().as_deref(),
        Some("allowed by workspace rule `cargo test`")
    );

    let denied = PermissionDecision {
        mode: PermissionMode::FullAccess,
        revision: 0,
        kind: PermissionDecisionKind::RuleDenied,
        rule: Some(user_src),
    };
    assert_eq!(
        denied.rule_summary().as_deref(),
        Some("denied by user rule `rm -rf`")
    );

    let asked_allow = PermissionDecision {
        mode: PermissionMode::FullAccess,
        revision: 0,
        kind: PermissionDecisionKind::AskedAndAllowed,
        rule: Some(session_src.clone()),
    };
    assert_eq!(
        asked_allow.rule_summary().as_deref(),
        Some("asked by session rule `git push` (allowed)")
    );

    let asked_deny = PermissionDecision {
        mode: PermissionMode::FullAccess,
        revision: 0,
        kind: PermissionDecisionKind::AskedAndDenied,
        rule: Some(session_src),
    };
    assert_eq!(
        asked_deny.rule_summary().as_deref(),
        Some("asked by session rule `git push` (denied)")
    );

    let direct = PermissionDecision {
        mode: PermissionMode::Ask,
        revision: 0,
        kind: PermissionDecisionKind::DirectExecution,
        rule: None,
    };
    assert_eq!(direct.rule_summary(), None);
}
