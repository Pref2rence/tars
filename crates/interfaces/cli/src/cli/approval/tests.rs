use super::*;
use std::io::Cursor;
use tars_governance::{ApprovalDecision, PermissionMode, WriteAction};

#[test]
fn mcp_call_escapes_untrusted_control_characters() {
    let subject = ApprovalSubject::McpCall {
        server: "s\x1b[31mrv".into(),
        tool: "to\x00ol".into(),
        arguments: "{\"text\":\"a\x1b[2Jb\"}".into(),
    };
    let mut reader = Cursor::new(b"y\n");
    let mut writer = Vec::new();
    let prompt_open = AtomicBool::new(false);
    let cancelled = AtomicBool::new(false);

    let _ = ask_approval(
        "mcp_bad\x07name",
        PermissionMode::Ask,
        &subject,
        &mut reader,
        &mut writer,
        &prompt_open,
        &cancelled,
    )
    .unwrap();
    let out_str = String::from_utf8(writer).unwrap();
    assert!(!out_str.contains('\x1b'));
    assert!(!out_str.contains('\x00'));
    assert!(!out_str.contains('\x07'));
}

#[test]
fn eof_is_denied_without_reason() {
    let subject = ApprovalSubject::FileWrite {
        path: "test.txt".into(),
        action: WriteAction::Created,
        diff: "+hello\n".into(),
    };
    let mut reader = Cursor::new(b"");
    let mut writer = Vec::new();
    let prompt_open = AtomicBool::new(false);
    let cancelled = AtomicBool::new(false);

    let decision = ask_approval(
        "write_file",
        PermissionMode::Ask,
        &subject,
        &mut reader,
        &mut writer,
        &prompt_open,
        &cancelled,
    )
    .unwrap();
    assert_eq!(decision, ApprovalDecision::Deny { reason: None });
}

#[test]
fn command_with_untrusted_workspace_offers_three_options_and_rejects_w() {
    let subject = ApprovalSubject::Command {
        command: "git push origin main".into(),
        workdir: ".".into(),
        timeout_secs: 60,
        target: CommandTarget::Outside {
            justification: "needs ssh".into(),
        },
        suggested_prefixes: vec![vec!["git".into(), "push".into()]],
        can_save_workspace_rule: false,
    };
    let mut reader = Cursor::new(b"w\n4\n2\n");
    let mut writer = Vec::new();
    let prompt_open = AtomicBool::new(false);
    let cancelled = AtomicBool::new(false);

    let decision = ask_approval(
        "run_command",
        PermissionMode::Ask,
        &subject,
        &mut reader,
        &mut writer,
        &prompt_open,
        &cancelled,
    )
    .unwrap();
    assert_eq!(decision, ApprovalDecision::AllowForSession);
    let out = String::from_utf8(writer).unwrap();
    assert!(
        out.contains("Rule prefix: git push (includes outside_sandbox = true)"),
        "{out}"
    );
    assert!(out.contains("[3/n] Deny"), "{out}");
    assert!(!out.contains("[3/w]"));
    assert!(!out.contains("Always allow in this workspace"));
    assert_eq!(
        out.matches("Allow this command outside the sandbox? [1/y, 2/s, 3/n]")
            .count(),
        3
    );
}
