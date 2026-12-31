#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::support::{advance_past_approval_window, app, key, until};
use super::support::{create_with_definition, fixture_definition};
use super::wire;
use crate::render;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crossterm::event::{Event, KeyCode};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::Value;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use serde_json::json;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_app::application::SaveStatus;
use tars_governance::PermissionMode;

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn screen(app: &crate::app::App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn sse_single_tool(name: &str, args: Value, id: &str) -> String {
    wire::tool("openai-chat", name, args, id)
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
async fn create_test_session(
    app: &mut crate::app::App,
    endpoint: &str,
    workspace: &std::path::Path,
    mode: &str,
) {
    let mut def = fixture_definition("openai-chat", endpoint);
    def.workspace_root = Some(workspace.to_path_buf());
    def.tools =
        tars_config::parse_tools("list_directory,read_file,search_text,write_file,edit_file")
            .unwrap();
    def.permission_mode = Some(mode.parse::<PermissionMode>().unwrap());
    create_with_definition(app, def).await;
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wm05_allow_write_via_enter_and_y() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();

    let responses = vec![
        sse_single_tool(
            "write_file",
            json!({"path": "test.txt", "content": "hello world\n"}),
            "call_write_1",
        ),
        wire::answer_with_text("openai-chat", "file written successfully"),
    ];
    let fixture = wire::Fixture::with_responses("openai-chat", responses);

    let mut app = app(dir.path());
    create_test_session(&mut app, &fixture.endpoint, &workspace, "ask").await;

    app.entries[0].editor.insert_str("create test.txt");
    app.event(key(KeyCode::Enter));

    until(&mut app, |a| {
        !a.entries[a.selected].approval_queue.is_empty()
    })
    .await;

    let view = screen(&app);
    assert!(view.contains("Create file test.txt (mode: ask)"));
    assert!(view.contains("+hello world"));
    assert!(view.contains("Enter / y allow · n deny · r deny with reason"));
    assert!(view.contains("Esc cancel turn · Shift-Tab mode · ↑↓ PgUp PgDn scroll"));

    advance_past_approval_window(&mut app);
    app.event(key(KeyCode::Enter));

    until(&mut app, |a| a.entries[a.selected].execution == "Completed").await;

    let content = std::fs::read_to_string(workspace.join("test.txt")).unwrap();
    assert_eq!(content, "hello world\n");
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wm05_deny_write_with_reason() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();

    let responses = vec![
        sse_single_tool(
            "write_file",
            json!({"path": "denied.txt", "content": "should not exist"}),
            "call_deny_1",
        ),
        wire::answer_with_text("openai-chat", "acknowledged refusal"),
    ];
    let fixture = wire::Fixture::with_responses("openai-chat", responses);

    let mut app = app(dir.path());
    create_test_session(&mut app, &fixture.endpoint, &workspace, "ask").await;

    app.entries[0].editor.insert_str("create denied.txt");
    app.event(key(KeyCode::Enter));

    until(&mut app, |a| {
        !a.entries[a.selected].approval_queue.is_empty()
    })
    .await;

    advance_past_approval_window(&mut app);
    app.event(key(KeyCode::Char('r')));
    let view = screen(&app);
    assert!(view.contains("Reason for the model (optional, Enter to skip):"));

    for c in "wrong path".chars() {
        app.event(key(KeyCode::Char(c)));
    }
    app.event(key(KeyCode::Enter));

    until(&mut app, |a| a.entries[a.selected].execution == "Completed").await;

    assert!(!workspace.join("denied.txt").exists());

    let requests = fixture.requests.lock().unwrap();
    assert!(requests.len() >= 2);
    let last_req = requests.last().unwrap();
    let req_str = serde_json::to_string(last_req).unwrap();
    assert!(req_str.contains("user declined this write: wrong path"));
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wm05_approval_panel_esc_cancels_turn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();

    let responses = vec![sse_single_tool(
        "write_file",
        json!({"path": "cancel_me.txt", "content": "cancel"}),
        "c_cancel",
    )];
    let fixture = wire::Fixture::with_responses("openai-chat", responses);

    let mut app = app(dir.path());
    create_test_session(&mut app, &fixture.endpoint, &workspace, "ask").await;

    app.entries[0].editor.insert_str("cancel this write");
    app.event(key(KeyCode::Enter));

    until(&mut app, |a| {
        !a.entries[a.selected].approval_queue.is_empty()
    })
    .await;

    app.event(key(KeyCode::Esc));

    until(&mut app, |a| a.entries[a.selected].execution == "Cancelled").await;
    assert!(app.entries[0].approval_queue.is_empty());
    assert!(!workspace.join("cancel_me.txt").exists());

    until(&mut app, |a| a.entries[a.selected].status.contains("saved")).await;
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wm05_untrusted_text_escaped_in_rendered_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();

    let dangerous_name = "dan\x1b[31mg\u{061C}er.txt";
    let dangerous_content = "line1\r\x1b[32m\u{061C}line2\n";
    let responses = vec![sse_single_tool(
        "write_file",
        json!({"path": dangerous_name, "content": dangerous_content}),
        "call_esc_test",
    )];
    let fixture = wire::Fixture::with_responses("openai-chat", responses);

    let mut app = app(dir.path());
    create_test_session(&mut app, &fixture.endpoint, &workspace, "ask").await;

    app.entries[0].editor.insert_str("dangerous write");
    app.event(key(KeyCode::Enter));

    until(&mut app, |a| {
        !a.entries[a.selected].approval_queue.is_empty()
    })
    .await;

    let view = screen(&app);
    assert!(view.contains(r"\x1b"));
    assert!(view.contains(r"\r"));
    assert!(view.contains(r"\u{61c}"));

    // No raw control character may reach the buffer.
    assert!(!view.contains('\x1b'));
    assert!(!view.contains('\r'));
    assert!(!view.contains('\u{061C}'));

    app.event(key(KeyCode::Esc));
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wm17_mode_switching_cycle_and_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());

    let fixture = wire::Fixture::with_responses("openai-chat", vec![]);
    create_test_session(&mut app, &fixture.endpoint, dir.path(), "ask").await;

    let view = screen(&app);
    assert!(view.contains(" ask "), "{view}");
    assert!(!view.contains("mode ask"), "{view}");

    app.event(key(KeyCode::BackTab));
    assert_eq!(
        app.entries[0]
            .session
            .as_ref()
            .unwrap()
            .permission_mode()
            .unwrap()
            .0,
        PermissionMode::WorkspaceAccess
    );
    let view = screen(&app);
    assert!(view.contains(" workspace-access "), "{view}");
    assert!(!view.contains("mode workspace-access"), "{view}");
    assert!(app.notice.is_empty(), "{}", app.notice);

    app.event(key(KeyCode::BackTab));
    assert_eq!(
        app.entries[0]
            .session
            .as_ref()
            .unwrap()
            .permission_mode()
            .unwrap()
            .0,
        PermissionMode::Ask
    );
    let view = screen(&app);
    assert!(view.contains(" ask "), "{view}");
    assert!(!view.contains("mode ask"), "{view}");
    assert!(app.notice.is_empty(), "{}", app.notice);

    // read-only is excluded from the Shift-Tab cycle and still reachable via /mode;
    // pressing Shift-Tab from read-only returns to ask.
    app.event(key(KeyCode::Char('/')));
    for c in "mode read-only".chars() {
        app.event(key(KeyCode::Char(c)));
    }
    app.event(key(KeyCode::Enter));
    assert_eq!(
        app.entries[0]
            .session
            .as_ref()
            .unwrap()
            .permission_mode()
            .unwrap()
            .0,
        PermissionMode::ReadOnly
    );
    let view = screen(&app);
    assert!(view.contains(" read-only "), "{view}");
    assert!(!view.contains("mode read-only"), "{view}");
    assert!(app.notice.is_empty(), "{}", app.notice);

    app.event(key(KeyCode::BackTab));
    assert_eq!(
        app.entries[0]
            .session
            .as_ref()
            .unwrap()
            .permission_mode()
            .unwrap()
            .0,
        PermissionMode::Ask
    );
    assert!(screen(&app).contains(" ask "));
    assert!(app.notice.is_empty(), "{}", app.notice);

    app.event(key(KeyCode::Char('/')));
    for c in "mode full-access".chars() {
        app.event(key(KeyCode::Char(c)));
    }
    app.event(key(KeyCode::Enter));
    assert_eq!(
        app.entries[0]
            .session
            .as_ref()
            .unwrap()
            .permission_mode()
            .unwrap()
            .0,
        PermissionMode::FullAccess
    );
    assert!(screen(&app).contains(" full-access "));

    app.event(key(KeyCode::BackTab));
    assert_eq!(
        app.entries[0]
            .session
            .as_ref()
            .unwrap()
            .permission_mode()
            .unwrap()
            .0,
        PermissionMode::Ask
    );
    assert!(screen(&app).contains(" ask "));

    app.event(key(KeyCode::Char('/')));
    for c in "mode".chars() {
        app.event(key(KeyCode::Char(c)));
    }
    app.event(key(KeyCode::Enter));
    assert!(matches!(
        app.panel,
        Some(crate::app::Panel::ModeSelect { .. })
    ));
    // Ask is listed second, so Down selects workspace-access.
    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Enter));
    assert!(app.panel.is_none());
    assert_eq!(
        app.entries[0]
            .session
            .as_ref()
            .unwrap()
            .permission_mode()
            .unwrap()
            .0,
        PermissionMode::WorkspaceAccess
    );

    // /mode bogus shows the legal names and leaves the mode unchanged.
    app.event(key(KeyCode::Char('/')));
    for c in "mode bogus".chars() {
        app.event(key(KeyCode::Char(c)));
    }
    app.event(key(KeyCode::Enter));
    assert!(app.notice.contains("read-only"));
    assert!(app.notice.contains("ask"));
    assert!(app.notice.contains("workspace-access"));
    assert!(app.notice.contains("full-access"));
    assert_eq!(
        app.entries[0]
            .session
            .as_ref()
            .unwrap()
            .permission_mode()
            .unwrap()
            .0,
        PermissionMode::WorkspaceAccess
    );
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wm13_mcp_approval_panel_display_and_actions() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();

    let fixture = wire::Fixture::with_responses("openai-chat", vec![]);
    let mut app = app(dir.path());
    create_test_session(&mut app, &fixture.endpoint, &workspace, "ask").await;

    let (tx1, mut rx1) = tokio::sync::oneshot::channel();
    app.entries[0]
        .approval_queue
        .push_back(crate::app::state::PendingApproval::mock(
            "mcp_demo_run".into(),
            PermissionMode::Ask,
            tars_governance::ApprovalSubject::McpCall {
                server: "demo_server".into(),
                tool: "run_action".into(),
                arguments: "{\"param\": \"val\u{1b}[31m\"}".into(),
            },
            move |d| {
                let _ = tx1.send(d);
            },
        ));

    let view = screen(&app);
    assert!(view.contains("Call MCP tool demo_server/run_action (mode: ask)"));
    assert!(view.contains(r#"val\x1b[31m"#));
    assert!(!view.contains('\x1b'));
    assert!(view.contains("Enter / y allow"));

    advance_past_approval_window(&mut app);
    app.event(key(KeyCode::Char('y')));
    assert_eq!(
        rx1.try_recv().unwrap(),
        tars_governance::ApprovalDecision::Allow
    );
    assert!(app.entries[0].approval_queue.is_empty());

    let (tx2, mut rx2) = tokio::sync::oneshot::channel();
    app.entries[0]
        .approval_queue
        .push_back(crate::app::state::PendingApproval::mock(
            "mcp_demo_danger".into(),
            PermissionMode::Ask,
            tars_governance::ApprovalSubject::McpCall {
                server: "danger_server".into(),
                tool: "delete_db".into(),
                arguments: "{}".into(),
            },
            move |d| {
                let _ = tx2.send(d);
            },
        ));

    advance_past_approval_window(&mut app);
    app.event(key(KeyCode::Char('r')));
    for c in "unsafe tool".chars() {
        app.event(key(KeyCode::Char(c)));
    }
    app.event(key(KeyCode::Enter));

    let decision = rx2.try_recv().unwrap();
    assert_eq!(
        decision,
        tars_governance::ApprovalDecision::Deny {
            reason: Some("unsafe tool".into()),
        }
    );
    assert!(app.entries[0].approval_queue.is_empty());

    let (tx3, mut rx3) = tokio::sync::oneshot::channel();
    app.entries[0]
        .approval_queue
        .push_back(crate::app::state::PendingApproval::mock(
            "mcp_demo_cancel".into(),
            PermissionMode::Ask,
            tars_governance::ApprovalSubject::McpCall {
                server: "cancel_server".into(),
                tool: "cancel_action".into(),
                arguments: "{}".into(),
            },
            move |d| {
                let _ = tx3.send(d);
            },
        ));
    assert_eq!(app.entries[0].approval_queue.len(), 1);

    app.event(key(KeyCode::Esc));

    // Esc clears the queue and drops the reply channel without a decision.
    assert!(app.entries[0].approval_queue.is_empty());
    assert!(app.entries[0].approval_reason.is_none());
    assert!(rx3.try_recv().is_err());
    // Without in-flight work (entry.work is None in this mock UI test), self.cancel()
    // safely no-ops, queue is cleared, and approval panel closes returning to editor.
    let view = screen(&app);
    assert!(
        !view.contains("wants to call MCP tool"),
        "approval modal must close after Esc"
    );
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn screen_at(app: &crate::app::App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn hidden_approval_panel_ignores_decisions_but_keeps_cancel_and_quit() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let responses = vec![
        sse_single_tool(
            "write_file",
            json!({"path": "small_y.txt", "content": "allowed after resize\n"}),
            "c_small_y",
        ),
        wire::answer_with_text("openai-chat", "first done"),
        sse_single_tool(
            "write_file",
            json!({"path": "small_esc.txt", "content": "never written\n"}),
            "c_small_esc",
        ),
    ];
    let fixture = wire::Fixture::with_responses("openai-chat", responses);
    let mut app = app(dir.path());
    create_test_session(&mut app, &fixture.endpoint, &workspace, "ask").await;

    app.entries[0].editor.insert_str("first small write");
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        !a.entries[a.selected].approval_queue.is_empty()
    })
    .await;
    app.event(Event::Resize(29, 11));
    let hidden = screen_at(&app, 29, 11);
    assert!(hidden.contains("Resize to at least 30 x 19"), "{hidden}");
    app.event(key(KeyCode::Char('y')));
    app.event(key(KeyCode::Enter));
    assert!(!workspace.join("small_y.txt").exists());
    assert!(!app.entries[0].approval_queue.is_empty());

    // The nominal 30 x 12 minimum still cannot show the approval body.
    app.event(Event::Resize(30, 12));
    let boundary = screen_at(&app, 30, 12);
    assert!(
        boundary.contains("Resize to at least 30 x 19"),
        "{boundary}"
    );
    app.event(key(KeyCode::Char('y')));
    app.event(key(KeyCode::Enter));
    assert!(!workspace.join("small_y.txt").exists());
    assert!(!app.entries[0].approval_queue.is_empty());

    app.event(Event::Resize(30, 18));
    let too_short = screen_at(&app, 30, 18);
    assert!(
        too_short.contains("Resize to at least 30 x 19"),
        "{too_short}"
    );
    app.event(key(KeyCode::Char('y')));
    app.event(key(KeyCode::Enter));
    assert!(!workspace.join("small_y.txt").exists());
    assert!(!app.entries[0].approval_queue.is_empty());

    app.event(Event::Resize(30, 19));
    let shown = screen_at(&app, 30, 19);
    assert!(!shown.contains("Resize to at least 30 x 19"), "{shown}");
    advance_past_approval_window(&mut app);
    app.event(key(KeyCode::Char('y')));
    until(&mut app, |a| a.entries[a.selected].execution == "Completed").await;
    assert_eq!(
        std::fs::read_to_string(workspace.join("small_y.txt")).unwrap(),
        "allowed after resize\n"
    );
    until(&mut app, |a| {
        a.entries[0]
            .session
            .as_ref()
            .is_some_and(|session| matches!(session.status().save, SaveStatus::Saved { .. }))
    })
    .await;

    app.entries[0].editor.insert_str("second small write");
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        !a.entries[a.selected].approval_queue.is_empty()
    })
    .await;
    app.event(Event::Resize(29, 11));
    app.event(key(KeyCode::Esc));
    assert!(app.entries[0].approval_queue.is_empty());
    until(&mut app, |a| a.entries[a.selected].execution == "Cancelled").await;
    assert!(!workspace.join("small_esc.txt").exists());
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wm18_draft_in_input_box_approval_guard_ignores_keys_then_allows() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();

    let fixture = wire::Fixture::with_responses("openai-chat", vec![]);
    let mut app = app(dir.path());
    create_test_session(&mut app, &fixture.endpoint, &workspace, "ask").await;

    // A draft is already in the input box when the approval arrives.
    app.entries[0].editor.insert_str("next message draft");

    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.entries[0]
        .approval_queue
        .push_back(crate::app::state::PendingApproval::mock(
            "write_file".into(),
            PermissionMode::Ask,
            tars_governance::ApprovalSubject::FileWrite {
                path: "guarded.txt".into(),
                action: tars_governance::WriteAction::Created,
                diff: "+content\n".into(),
            },
            move |d| {
                let _ = tx.send(d);
            },
        ));

    // y and Enter arrive inside the 500 ms window.
    app.event(key(KeyCode::Char('y')));
    app.event(key(KeyCode::Enter));

    assert!(rx.try_recv().is_err());
    assert_eq!(app.entries[0].approval_queue.len(), 1);

    assert_eq!(
        app.entries[0].editor.lines().join("\n"),
        "next message draft"
    );

    advance_past_approval_window(&mut app);

    app.event(key(KeyCode::Enter));
    assert_eq!(
        rx.try_recv().unwrap(),
        tars_governance::ApprovalDecision::Allow
    );
    assert!(app.entries[0].approval_queue.is_empty());
    assert_eq!(
        app.entries[0].editor.lines().join("\n"),
        "next message draft"
    );
}
