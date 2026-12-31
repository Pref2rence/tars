use super::support::{Server, app, create_with_definition, ctrl, fixture_definition, key, until};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::wire;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::app::CTRL_C_EXIT_GRACE_WINDOW;
use crate::{
    app::{App, KEYBOARD_SHORTCUTS_TITLE, Panel},
    render,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use causa::kernel::{InvocationId, RoundId};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use std::time::Duration;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_execution::session::{ToolPhase, ToolProgress, WorkRef};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_governance::PermissionMode;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_kernel::definition::WorkspaceTool;

fn render_buf(app: &App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn buf_text(buf: &Buffer) -> String {
    buf.content().iter().map(|c| c.symbol()).collect()
}

fn screen(app: &App) -> String {
    buf_text(&render_buf(app, 100, 30))
}

fn type_str(app: &mut App, text: &str) {
    for ch in text.chars() {
        app.event(key(KeyCode::Char(ch)));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wait_for_pid_file(path: &std::path::Path) -> i32 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(pid) = raw.trim().parse::<i32>()
        {
            return pid;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pid file {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[cfg(not(target_os = "linux"))]
fn is_process_alive(pid: i32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .is_ok_and(|out| out.status.success())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn assert_child_alive(pid: i32, heartbeat: &std::path::Path) {
    #[cfg(not(target_os = "linux"))]
    assert!(is_process_alive(pid), "expected pid {pid} to be alive");
    #[cfg(target_os = "linux")]
    let _ = pid;

    let initial = std::fs::metadata(heartbeat).map(|m| m.len()).unwrap_or(0);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let now_len = std::fs::metadata(heartbeat).map(|m| m.len()).unwrap_or(0);
        if now_len > initial {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for heartbeat {} to grow beyond {initial}",
            heartbeat.display()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wait_until_dead(pid: i32, heartbeat: &std::path::Path) {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = heartbeat;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while is_process_alive(pid) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for pid {pid} to exit"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = pid;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut last = std::fs::metadata(heartbeat).map(|m| m.len()).unwrap_or(0);
        let mut quiet_ticks = 0usize;
        while quiet_ticks < 9 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "background child continued writing heartbeat after cleanup (len={last})"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
            let now = std::fs::metadata(heartbeat).map(|m| m.len()).unwrap_or(0);
            if now == last {
                quiet_ticks += 1;
            } else {
                last = now;
                quiet_ticks = 0;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_mode_entry_exit_styling_and_guards() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    let def = fixture_definition("openai-chat", &server.endpoint);
    create_with_definition(&mut app, def).await;

    // 1. Empty draft `!` enters shell mode with `!` prompt, `theme.warn` border, and placeholder.
    app.event(Event::Key(KeyEvent::new(
        KeyCode::Char('!'),
        KeyModifiers::SHIFT,
    )));
    assert!(app.shell_mode);
    assert!(!app.has_active_text_draft());

    let buf = render_buf(&app, 100, 30);
    let text = buf_text(&buf);
    assert!(
        text.contains("Run local shell command… (! attach · Esc back)"),
        "{text}"
    );
    let theme = app.theme();
    let has_warn_bang = buf
        .content()
        .iter()
        .any(|c| c.symbol() == "!" && c.fg == theme.warn);
    assert!(has_warn_bang, "shell mode must render ! in theme.warn");
    let has_warn_border = buf
        .content()
        .iter()
        .any(|c| c.symbol() == "─" && c.fg == theme.warn);
    assert!(
        has_warn_border,
        "shell mode must render composer border in theme.warn"
    );

    // Typing a second `!` switches to deeper `theme.shell_attach`, `shell · attach` badge,
    // and attach footer hint across themes.
    assert_ne!(theme.shell_attach, theme.warn);
    assert_ne!(
        crate::theme::Theme::light().shell_attach,
        crate::theme::Theme::light().warn
    );
    app.event(key(KeyCode::Char('!')));
    let attach_buf = render_buf(&app, 100, 30);
    let attach_text = buf_text(&attach_buf);
    assert!(
        attach_text.contains("shell · attach"),
        "expected shell · attach badge: {attach_text}"
    );
    assert!(
        attach_text.contains("!! attached to next turn · Esc back"),
        "expected !! footer hint: {attach_text}"
    );
    assert!(
        attach_buf
            .content()
            .iter()
            .any(|c| c.symbol() == "─" && c.fg == theme.shell_attach),
        "!! shell mode must darken composer border to theme.shell_attach"
    );
    app.event(key(KeyCode::Backspace));

    // 2. Empty Backspace exits shell mode cleanly.
    app.event(key(KeyCode::Backspace));
    assert!(!app.shell_mode);
    let normal_screen = screen(&app);
    assert!(normal_screen.contains("Ask something…"), "{normal_screen}");

    // 3. Re-enter shell mode, type `/` or `?` without opening slash/cheatsheet overlays,
    //    empty Enter warns instead of submitting, non-empty Backspace stays in shell mode,
    //    and Esc exits shell mode cleanly.
    app.event(key(KeyCode::Char('!')));
    assert!(app.shell_mode);
    app.event(key(KeyCode::Enter));
    assert!(app.shell_mode);
    assert_eq!(
        app.entries[0].notice,
        "Enter a shell command after !, or Esc to cancel"
    );
    app.event(key(KeyCode::Char('!')));
    app.event(key(KeyCode::Enter));
    assert!(app.shell_mode);
    assert_eq!(
        app.entries[0].notice,
        "Enter a shell command after !, or Esc to cancel"
    );
    app.event(key(KeyCode::Backspace)); // deletes the second '!'
    assert!(app.shell_mode);
    app.event(key(KeyCode::Char('/')));
    assert!(app.panel.is_none(), "`/` inside shell mode must type `/`");
    app.event(key(KeyCode::Char('?')));
    assert!(app.panel.is_none(), "`?` inside shell mode must type `?`");
    assert_eq!(app.entries[0].editor.lines(), &["/?"]);
    app.event(key(KeyCode::Backspace));
    assert!(app.shell_mode);
    app.event(key(KeyCode::Esc));
    assert!(!app.shell_mode);
    app.entries[0].editor = crate::input::editor();

    // 4. Non-empty draft `!` inserts literal `!` instead of entering shell mode.
    type_str(&mut app, "hello!");
    assert!(!app.shell_mode);
    assert_eq!(app.entries[0].editor.lines(), &["hello!"]);
    app.entries[0].editor = crate::input::editor();

    // 5. While `/find` is active, `!` must NOT enter shell mode.
    app.event(ctrl('f'));
    assert!(app.find.is_some());
    app.event(key(KeyCode::Char('!')));
    assert!(!app.shell_mode);
    app.event(key(KeyCode::Esc));
    assert!(app.find.is_none());

    // 6. Read-only child agent view rejects shell submission cleanly.
    app.entries[0].viewed_agent_id = Some("child-1".into());
    app.event(key(KeyCode::Char('!')));
    type_str(&mut app, "echo child");
    app.event(key(KeyCode::Enter));
    assert_eq!(
        app.entries[0].notice,
        "Read-only child agent view; run /agents main first"
    );
    assert!(app.entries[0].user_shell_running.is_none());
    app.entries[0].viewed_agent_id = None;
    app.entries[0].editor = crate::input::editor();
    app.shell_mode = false;

    // 7. `?` cheatsheet mentions `!` shell mode and `Ctrl-B` background handoff.
    app.event(key(KeyCode::Char('?')));
    assert!(matches!(
        &app.panel,
        Some(Panel::Info { title, .. }) if title == KEYBOARD_SHORTCUTS_TITLE
    ));
    for _ in 0..4 {
        app.event(key(KeyCode::PageDown));
    }
    let help_bottom = screen(&app);
    assert!(help_bottom.contains("! (empty draft)"), "{help_bottom}");
    assert!(help_bottom.contains("Ctrl-B"), "{help_bottom}");
    app.event(key(KeyCode::Esc));

    // 8. Light theme shell mode uses `Theme::light().warn` (never `Color::Yellow`).
    app.theme_mode = crate::theme::ThemeMode::Light;
    app.event(key(KeyCode::Char('!')));
    let light_buf = render_buf(&app, 100, 30);
    assert!(
        !light_buf
            .content()
            .iter()
            .any(|c| c.fg == ratatui::style::Color::Yellow),
        "light theme shell mode must never emit Color::Yellow"
    );
    app.event(key(KeyCode::Esc));

    assert!(
        server.requests.lock().unwrap().is_empty(),
        "shell mode interactions must send zero LLM requests"
    );

    app.event(ctrl('q'));
    until(&mut app, |a| a.done).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_shell_fails_closed_when_workspace_root_missing() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    let mut def = fixture_definition("openai-chat", &server.endpoint);
    def.workspace_root = None;
    create_with_definition(&mut app, def).await;

    app.event(key(KeyCode::Char('!')));
    type_str(&mut app, "echo never");
    app.event(key(KeyCode::Enter));
    assert!(!app.shell_mode);

    until(&mut app, |a| {
        a.entries[0].user_shell_running.is_none() && a.entries[0].user_shell_cards.len() == 1
    })
    .await;

    assert!(
        app.entries[0].notice.contains("User shell failed:")
            && app.entries[0].notice.contains("workspace_root"),
        "notice: {}",
        app.entries[0].notice
    );
    assert!(app.entries[0].pending_shell_context.is_empty());
    assert!(server.requests.lock().unwrap().is_empty());

    let view = screen(&app);
    assert!(view.contains("✗ ! echo never"), "{view}");
    assert!(view.contains("Local shell · not executed"), "{view}");

    app.event(ctrl('q'));
    until(&mut app, |a| a.done).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_shell_bang_and_double_bang_execute_sandboxed_with_zero_llm_turns_and_next_turn_context()
 {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    let mut def = fixture_definition("openai-chat", &server.endpoint);
    def.workspace_root = Some(workspace.clone());
    // Intentionally omit WorkspaceTool::RunCommand from definition.tools.
    def.tools = Vec::new();
    create_with_definition(&mut app, def).await;

    // 1. `!` executes in workspace sandbox locally/silently without queuing `pending_shell_context`.
    app.event(key(KeyCode::Char('!')));
    type_str(&mut app, "seq 1 20");
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        a.entries[0].user_shell_running.is_none() && a.entries[0].user_shell_cards.len() == 1
    })
    .await;
    assert!(
        server.requests.lock().unwrap().is_empty(),
        "! must not trigger an LLM turn"
    );
    assert!(
        app.entries[0].pending_shell_context.is_empty(),
        "! must stay local and NOT attach to pending_shell_context"
    );
    assert!(app.entries[0].user_shell_cards[0].silent);
    assert_eq!(app.entries[0].user_shell_cards[0].escaped_lines.len(), 20);

    let view = screen(&app);
    assert!(view.contains("▸ ! seq 1 20"), "{view}");
    assert!(
        view.contains("Local shell · output stays local (not sent)"),
        "{view}"
    );
    assert!(view.contains("8 more line(s) omitted"), "{view}");

    // 2. `!!` attaches output to `pending_shell_context` with deeper `theme.shell_attach` styling,
    //    and respects scrolled-up `has_unread_output`.
    app.entries[0].scroll = Some(0);
    app.entries[0].has_unread_output = false;
    app.event(key(KeyCode::Char('!')));
    type_str(&mut app, "!echo hello-double-bang");
    app.event(ctrl('s'));
    until(&mut app, |a| {
        a.entries[0].user_shell_running.is_none() && a.entries[0].user_shell_cards.len() == 2
    })
    .await;
    assert!(
        server.requests.lock().unwrap().is_empty(),
        "!! must not trigger an LLM turn"
    );
    assert!(app.entries[0].has_unread_output);
    assert_eq!(app.entries[0].pending_shell_context.len(), 1);
    assert!(app.entries[0].pending_shell_context[0].contains("hello-double-bang"));
    assert!(!app.entries[0].user_shell_cards[1].silent);
    app.entries[0].scroll = None;
    app.entries[0].has_unread_output = false;
    let attach_buf = render_buf(&app, 100, 30);
    let view2 = buf_text(&attach_buf);
    assert!(view2.contains("▸ !! echo hello-double-bang"), "{view2}");
    assert!(
        view2.contains("Output will be included in your next message"),
        "{view2}"
    );
    assert!(view2.contains("hello-double-bang"), "{view2}");
    let dark = crate::theme::Theme::dark();
    assert!(
        attach_buf
            .content()
            .iter()
            .any(|c| c.symbol() == "O" && c.fg == dark.shell_attach),
        "!! attach note must render in deeper theme.shell_attach"
    );

    // 3. Subsequent normal turn prepends pending_shell_context (`!!`, not `!`) and clears it.
    type_str(&mut app, "explain that output");
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        server.requests.lock().unwrap().len() == 1 && a.entries[0].turn_in_flight
    })
    .await;
    assert!(app.entries[0].pending_shell_context.is_empty());
    let req_json = serde_json::to_string(&server.requests.lock().unwrap()[0]).unwrap();
    assert!(req_json.contains("hello-double-bang"), "{req_json}");
    assert!(req_json.contains("explain that output"), "{req_json}");
    assert!(!req_json.contains("seq 1 20"), "{req_json}");

    server.release.add_permits(1);
    until(&mut app, |a| !a.entries[0].is_turn_running()).await;

    app.event(ctrl('q'));
    until(&mut app, |a| a.done).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_shell_esc_and_ctrl_c_cancel_process_group_with_grace_window() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    let mut def = fixture_definition("openai-chat", &server.endpoint);
    def.workspace_root = Some(workspace.clone());
    create_with_definition(&mut app, def).await;

    // 1. Esc cancels running `!` command cleanly.
    let pid1_path = workspace.join("esc.pid");
    let hb1_path = workspace.join("esc.hb");
    app.event(key(KeyCode::Char('!')));
    type_str(
        &mut app,
        &format!(
            "echo $$ > '{}'; while :; do printf x >> '{}'; sleep 0.01; done",
            pid1_path.display(),
            hb1_path.display()
        ),
    );
    app.event(key(KeyCode::Enter));
    let pid1 = wait_for_pid_file(&pid1_path).await;
    assert!(app.entries[0].user_shell_running.is_some());
    assert!(app.entries[0].is_turn_or_shell_active());
    let running_screen = screen(&app);
    assert!(running_screen.contains("Running !"), "{running_screen}");
    assert!(
        running_screen.contains("Ctrl-B background · Esc interrupt"),
        "{running_screen}"
    );

    app.event(key(KeyCode::Esc));
    until(&mut app, |a| {
        a.entries[0].user_shell_running.is_none() && a.entries[0].user_shell_cards.len() == 1
    })
    .await;
    assert!(app.entries[0].user_shell_cards[0].cancelled);
    wait_until_dead(pid1, &hb1_path).await;

    // 2. Ctrl-C cancels running `!` command and preserves Ctrl-C grace window.
    let pid2_path = workspace.join("ctrlc.pid");
    let hb2_path = workspace.join("ctrlc.hb");
    app.event(key(KeyCode::Char('!')));
    type_str(
        &mut app,
        &format!(
            "echo $$ > '{}'; while :; do printf x >> '{}'; sleep 0.01; done",
            pid2_path.display(),
            hb2_path.display()
        ),
    );
    app.event(key(KeyCode::Enter));
    let pid2 = wait_for_pid_file(&pid2_path).await;
    assert!(app.entry_has_active_work());

    app.event(ctrl('c'));
    assert!(!app.quitting);
    assert!(app.last_ctrl_c_cancel_at.is_some());
    until(&mut app, |a| {
        a.entries[0].user_shell_running.is_none() && a.entries[0].user_shell_cards.len() == 2
    })
    .await;
    assert!(app.entries[0].user_shell_cards[1].cancelled);
    wait_until_dead(pid2, &hb2_path).await;

    // Within grace window while idle: second Ctrl-C arms exit, third quits.
    app.advance_clock(CTRL_C_EXIT_GRACE_WINDOW / 2);
    app.event(ctrl('c'));
    assert!(app.ctrl_c_exit_armed);
    assert!(!app.quitting);
    app.event(ctrl('c'));
    assert!(app.quitting);
    until(&mut app, |a| a.done).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctrl_b_backgrounds_user_shell_and_run_command_with_bg_count_and_close_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();

    let tool_pid_path = workspace.join("tool-bg.pid");
    let tool_hb_path = workspace.join("tool-bg.hb");
    let tool_cmd = format!(
        "echo $$ > '{}'; while :; do printf x >> '{}'; sleep 0.01; done",
        tool_pid_path.display(),
        tool_hb_path.display()
    );
    let rounds = vec![
        vec![wire::tool(
            "openai-chat",
            "run_command",
            serde_json::json!({ "command": tool_cmd }),
            "call_bg_1",
        )],
        vec![wire::tool(
            "openai-chat",
            "run_command",
            serde_json::json!({ "command": "echo fg-tool-free" }),
            "call_fg_2",
        )],
        vec![wire::answer_with_text("openai-chat", "turn finished")],
    ];
    let server = Server::with_streaming_rounds(rounds).await;
    let mut app = app(dir.path());
    let mut def = fixture_definition("openai-chat", &server.endpoint);
    def.workspace_root = Some(workspace.clone());
    def.permission_mode = Some(PermissionMode::FullAccess);
    def.tools = vec![WorkspaceTool::RunCommand];
    create_with_definition(&mut app, def).await;

    // 0. Activity bar shows `Ctrl-B background` alongside `Esc to interrupt` when `run_command` is Running.
    let work = WorkRef {
        conversation_id: app.entries[0].id().into(),
        turn_id: causa::kernel::TurnId::new("w-preview"),
    };
    app.entries[0].tools.apply(
        &ToolProgress {
            invocation_id: InvocationId {
                turn_id: work.turn_id.clone(),
                round_id: RoundId(0),
            },
            call_block_id: causa::runtime::new_block_id(),
            tool_name: "run_command".into(),
            arguments_summary: "{\"command\":\"sleep 5\"}".into(),
            phase: ToolPhase::Running,
            status: None,
            operation_not_started: false,
            permission_decision: None,
        },
        app.clock.now(),
    );
    let preview_screen = screen(&app);
    assert!(
        preview_screen.contains("Esc to interrupt · Ctrl-B background"),
        "{preview_screen}"
    );
    app.entries[0].tools = Default::default();

    // 1. Ctrl-B with nothing running sets clear notice.
    app.event(ctrl('b'));
    assert_eq!(
        app.entries[0].notice,
        "No active foreground command to move to background"
    );

    // 2. Active `!` user shell moved to background via Ctrl-B frees foreground and updates `bg 1 running`.
    let user_pid_path = workspace.join("user-bg.pid");
    let user_hb_path = workspace.join("user-bg.hb");
    app.event(key(KeyCode::Char('!')));
    type_str(
        &mut app,
        &format!(
            "echo $$ > '{}'; while :; do printf x >> '{}'; sleep 0.01; done",
            user_pid_path.display(),
            user_hb_path.display()
        ),
    );
    app.event(key(KeyCode::Enter));
    let user_pid = wait_for_pid_file(&user_pid_path).await;
    assert_child_alive(user_pid, &user_hb_path).await;

    app.event(ctrl('b'));
    assert!(app.entries[0].user_shell_running.is_none());
    assert!(app.entries[0].notice.starts_with("Moved "));
    assert_eq!(app.entries[0].active_bg_count, 1);
    let bg1_screen = screen(&app);
    assert!(bg1_screen.contains("bg 1 running"), "{bg1_screen}");
    until(&mut app, |a| a.entries[0].user_shell_cards.len() == 1).await;
    assert!(
        app.entries[0].user_shell_cards[0]
            .background_command_id
            .is_some()
    );
    let card_screen = screen(&app);
    let normalized = card_screen
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(normalized.contains("moved to background:"), "{card_screen}");

    // Foreground `!` is immediately free while background shell keeps running.
    app.event(key(KeyCode::Char('!')));
    type_str(&mut app, "echo fg-shell-free");
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        a.entries[0].user_shell_running.is_none() && a.entries[0].user_shell_cards.len() == 2
    })
    .await;
    assert!(
        app.entries[0].user_shell_cards[1]
            .output
            .contains("fg-shell-free")
    );

    // 3. Active foreground `run_command` tool moved to background via Ctrl-B -> `bg 2 running`
    //    and second `run_command` in the same turn runs without gate starvation.
    type_str(&mut app, "run a long command");
    app.event(key(KeyCode::Enter));
    let tool_pid = wait_for_pid_file(&tool_pid_path).await;
    assert_child_alive(tool_pid, &tool_hb_path).await;

    app.event(ctrl('b'));
    assert!(app.entries[0].notice.starts_with("Moved "));
    assert_eq!(app.entries[0].active_bg_count, 2);
    let bg2_screen = screen(&app);
    assert!(bg2_screen.contains("bg 2 running"), "{bg2_screen}");

    until(&mut app, |a| {
        !a.entries[0].is_turn_running() && a.entries[0].execution == "Completed"
    })
    .await;
    assert_eq!(server.requests.lock().unwrap().len(), 3);
    assert_child_alive(user_pid, &user_hb_path).await;
    assert_child_alive(tool_pid, &tool_hb_path).await;

    // 4. Closing session via `Ctrl-Q` terminates all backgrounded process groups cleanly.
    app.event(ctrl('q'));
    until(&mut app, |a| a.done).await;
    wait_until_dead(user_pid, &user_hb_path).await;
    wait_until_dead(tool_pid, &tool_hb_path).await;
}

// Keep unused-import lint happy on non-unix targets when gated helpers are excluded.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[allow(dead_code)]
fn _non_unix_placeholder() {
    let _ = Duration::from_millis(0);
}
