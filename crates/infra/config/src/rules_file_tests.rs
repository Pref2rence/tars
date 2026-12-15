use crate::rules_file::{
    FORBIDDEN_SINGLE_WORD_ALLOW, MAX_RULES_COUNT, MAX_RULES_FILE_BYTES, RulesFileError,
    format_command_rule_block, load_rules_file, parse_rules_toml,
};
use std::path::Path;
use tars_governance::rules::{CommandRule, RuleDecision, suggest_command_prefixes};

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

// --- RC04: file loading, limits, strict validation, no echoed values ---

#[test]
fn rc04_missing_file_returns_none_and_valid_file_preserves_raw_text() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("permissions.toml");
    assert_eq!(load_rules_file(&missing).unwrap(), None);

    let path = dir.path().join("permissions.toml");
    let raw = "# comment\nversion = 1\n\n[[command]]\nprefix = [\"cargo\", \"test\"]\ndecision = \"allow\"\n\n[[command]]\nprefix = [\"git\", \"push\"]\ndecision = \"allow\"\noutside_sandbox = true\n\n[[command]]\nprefix = [\"rm\", \"-rf\"]\ndecision = \"deny\"\n";
    std::fs::write(&path, raw).unwrap();

    let loaded = load_rules_file(&path).unwrap().expect("loaded file");
    assert_eq!(loaded.raw_text, raw);
    assert_eq!(
        loaded.rules,
        vec![
            rule(&["cargo", "test"], RuleDecision::Allow),
            rule_outside(&["git", "push"], RuleDecision::Allow),
            rule(&["rm", "-rf"], RuleDecision::Deny),
        ]
    );
}

#[test]
fn rc04_validation_errors_report_path_and_location_without_echoing_values() {
    let secret = "SECRET_VALUE_MUST_NOT_APPEAR";
    let path = Path::new("/tmp/test-permissions.toml");

    // Syntax error with 1-based line and column
    let bad_toml =
        format!("version = 1\n[[command]]\nprefix = [\"{secret}\"]\ndecision = invalid_bare_token");
    let err = parse_rules_toml(&bad_toml, path).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("test-permissions.toml"));
    assert!(msg.contains("line 4, column 12"), "unexpected msg: {msg}");
    assert!(!msg.contains(secret));
    assert!(!msg.contains("invalid_bare_token"));

    // Unknown field
    let unknown_field = format!("version = 1\nunknown_key = \"{secret}\"\n");
    let err = parse_rules_toml(&unknown_field, path).unwrap_err();
    assert!(matches!(err, RulesFileError::Syntax { line: 2, .. }));
    assert!(!err.to_string().contains(secret));

    // Unknown field inside [[command]]
    let unknown_cmd_field = format!(
        "version = 1\n[[command]]\nprefix = [\"echo\"]\ndecision = \"allow\"\nextra = \"{secret}\"\n"
    );
    let err = parse_rules_toml(&unknown_cmd_field, path).unwrap_err();
    assert!(matches!(err, RulesFileError::Syntax { .. }));
    assert!(!err.to_string().contains(secret));

    // Duplicate key
    let dup_key = "version = 1\nversion = 1\n";
    let err = parse_rules_toml(dup_key, path).unwrap_err();
    assert!(matches!(err, RulesFileError::Syntax { .. }));

    // Unsupported version
    let bad_ver = "version = 2\n";
    let err = parse_rules_toml(bad_ver, path).unwrap_err();
    assert!(matches!(err, RulesFileError::UnsupportedVersion { .. }));
    assert!(err.to_string().contains("test-permissions.toml"));

    // Empty prefix
    let empty_prefix = "version = 1\n[[command]]\nprefix = []\ndecision = \"allow\"\n";
    let err = parse_rules_toml(empty_prefix, path).unwrap_err();
    assert!(matches!(err, RulesFileError::EmptyPrefix { index: 1, .. }));

    // Empty word and NUL word
    let empty_word = "version = 1\n[[command]]\nprefix = [\"echo\", \"\"]\ndecision = \"allow\"\n";
    let err = parse_rules_toml(empty_word, path).unwrap_err();
    assert!(matches!(
        err,
        RulesFileError::InvalidPrefixWord { index: 1, .. }
    ));

    let nul_word = "version = 1\n[[command]]\nprefix = [\"echo\\u0000x\"]\ndecision = \"allow\"\n";
    let err = parse_rules_toml(nul_word, path).unwrap_err();
    assert!(matches!(
        err,
        RulesFileError::InvalidPrefixWord { index: 1, .. }
    ));

    // outside_sandbox = true with deny or ask
    for dec in ["deny", "ask"] {
        let bad_outside = format!(
            "version = 1\n[[command]]\nprefix = [\"git\", \"push\"]\ndecision = \"{dec}\"\noutside_sandbox = true\n"
        );
        let err = parse_rules_toml(&bad_outside, path).unwrap_err();
        assert!(matches!(
            err,
            RulesFileError::OutsideSandboxRequiresAllow { index: 1, .. }
        ));
    }

    // Forbidden single-word allow across all 19 entries and path basenames
    assert_eq!(FORBIDDEN_SINGLE_WORD_ALLOW.len(), 19);
    for cmd in FORBIDDEN_SINGLE_WORD_ALLOW {
        for candidate in [*cmd, &format!("/usr/bin/{cmd}"), &cmd.to_uppercase()] {
            let toml_text = format!(
                "version = 1\n[[command]]\nprefix = [\"{candidate}\"]\ndecision = \"allow\"\n"
            );
            let err = parse_rules_toml(&toml_text, path).unwrap_err();
            let msg = err.to_string();
            assert!(
                matches!(
                    err,
                    RulesFileError::ForbiddenSingleWordAllow { index: 1, .. }
                ),
                "expected forbidden error for {candidate}: {msg}"
            );
            assert!(!msg.contains("/usr/bin"));
            if *cmd != "command" {
                assert!(!msg.contains(candidate));
            }
        }

        // Single-word deny and ask are allowed for these names
        for dec in ["deny", "ask"] {
            let toml_text =
                format!("version = 1\n[[command]]\nprefix = [\"{cmd}\"]\ndecision = \"{dec}\"\n");
            assert!(parse_rules_toml(&toml_text, path).is_ok());
        }
    }

    // Single-interpreter/wrapper allow with Windows/trailing-separator paths is also rejected
    for candidate in [
        r"C:\bin\env",
        r"bin\bash\",
        r"C:\Windows\System32\bash",
        "/usr/bin/env/",
        "/usr/bin/env/.",
        r".\bash\",
    ] {
        let toml_text =
            format!("version = 1\n[[command]]\nprefix = ['{candidate}']\ndecision = \"allow\"\n");
        let err = parse_rules_toml(&toml_text, path).unwrap_err();
        assert!(
            matches!(
                err,
                RulesFileError::ForbiddenSingleWordAllow { index: 1, .. }
            ),
            "expected forbidden error for {candidate}: {err}"
        );
        assert_eq!(suggest_command_prefixes(&format!("'{candidate}'")), None);
    }

    // Multi-word allow starting with a wrapper is allowed
    let multi_wrapper = "version = 1\n[[command]]\nprefix = [\"bash\", \"-c\", \"echo ok\"]\ndecision = \"allow\"\n";
    assert!(parse_rules_toml(multi_wrapper, path).is_ok());
}

#[test]
fn rc04_enforces_256kib_and_1000_rule_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("permissions.toml");

    // 256 KiB exact limit passes (e.g., comment padding), 256 KiB + 1 fails
    let header = "version = 1\n";
    let pad_ok = "#".repeat(MAX_RULES_FILE_BYTES - header.len());
    std::fs::write(&path, format!("{header}{pad_ok}")).unwrap();
    assert!(load_rules_file(&path).unwrap().is_some());

    let pad_too_big = "#".repeat(MAX_RULES_FILE_BYTES - header.len() + 1);
    std::fs::write(&path, format!("{header}{pad_too_big}")).unwrap();
    let err = load_rules_file(&path).unwrap_err();
    assert!(matches!(err, RulesFileError::TooLarge { .. }));

    // 1000 rules pass, 1001 rules fail
    let one_rule = "[[command]]\nprefix = [\"echo\"]\ndecision = \"allow\"\n";
    let ok_1000 = format!("version = 1\n{}", one_rule.repeat(MAX_RULES_COUNT));
    assert_eq!(
        parse_rules_toml(&ok_1000, &path).unwrap().len(),
        MAX_RULES_COUNT
    );

    let bad_1001 = format!("version = 1\n{}", one_rule.repeat(MAX_RULES_COUNT + 1));
    let err = parse_rules_toml(&bad_1001, &path).unwrap_err();
    assert!(matches!(err, RulesFileError::TooManyRules { .. }));
}

#[test]
fn format_command_rule_block_roundtrips_through_parser() {
    let rules = vec![
        CommandRule {
            prefix: vec!["cargo".into(), "test".into()],
            decision: RuleDecision::Allow,
            outside_sandbox: false,
        },
        CommandRule {
            prefix: vec!["git".into(), "push".into()],
            decision: RuleDecision::Allow,
            outside_sandbox: true,
        },
        CommandRule {
            prefix: vec!["echo".into(), "a \"quoted\" \\ line\nnext".into()],
            decision: RuleDecision::Ask,
            outside_sandbox: false,
        },
    ];

    let mut text = String::from("version = 1\n\n");
    for r in &rules {
        text.push_str(&format_command_rule_block(r));
        text.push('\n');
    }

    let parsed = parse_rules_toml(&text, Path::new("permissions.toml")).unwrap();
    assert_eq!(parsed, rules);
}
