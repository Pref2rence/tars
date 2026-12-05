use super::support::{Server, app, create, ctrl, key, until};
use crate::{
    app::{App, Entry},
    render,
};
use causa::kernel::{BlockContent, BlockMeta, Context, ContextBlock, Role};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Color};
use std::sync::Arc;

fn alt(letter: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::ALT))
}

fn render_buf(app: &App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| render::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width)
        .map(|x| buf.cell((x, y)).map_or(" ", |c| c.symbol()))
        .collect()
}

fn all_text(buf: &Buffer) -> String {
    (0..buf.area.height)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uxb01_light_theme_surface_fg_and_dark_terminal_warning() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    app.set_detected_terminal_dark(true);
    create(&mut app, &server.endpoint).await;

    let ctx = Context::from_blocks(vec![ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, "Hello dark terminal"),
        BlockMeta::from_source("user"),
    )])
    .unwrap();
    let transcript = Arc::new(crate::transcript::Transcript::from_materials(&ctx, &[]));
    app.entries[0].transcript = transcript.clone();
    app.entries[0].rows = Some(crate::transcript::Rows::wrap(
        transcript,
        app.view_width,
        &app.theme(),
    ));

    app.event(Event::Paste("/theme light".into()));
    app.event(key(KeyCode::Enter));

    let light = crate::render::theme::Theme::light();
    assert_ne!(light.surface_fg, Color::Reset);
    assert!(
        app.entries[0].notice.contains("dark terminal"),
        "{}",
        app.entries[0].notice
    );

    let buf = render_buf(&app, 80, 24);
    let mut found_user_cell = false;
    for y in 0..buf.area.height {
        let line = row_text(&buf, y);
        if let Some(byte_idx) = line.find("Hello dark terminal") {
            let x = unicode_width::UnicodeWidthStr::width(&line[..byte_idx]) as u16;
            let cell = buf.cell((x, y)).unwrap();
            assert_eq!(cell.bg, light.surface);
            assert_eq!(cell.fg, light.surface_fg);
            found_user_cell = true;
            break;
        }
    }
    assert!(found_user_cell, "{}", all_text(&buf));

    // The dark-terminal contrast warning renders in theme.warn inside the content area above the composer.
    let (notice_y, notice_line) = (0..buf.area.height)
        .find_map(|y| {
            let line = row_text(&buf, y);
            line.contains("dark terminal detected").then_some((y, line))
        })
        .unwrap_or_else(|| {
            panic!(
                "expected warning in content notice area: {}",
                all_text(&buf)
            )
        });
    let byte_idx = notice_line.find("dark terminal").unwrap();
    let x = unicode_width::UnicodeWidthStr::width(&notice_line[..byte_idx]) as u16;
    assert_eq!(buf.cell((x, notice_y)).unwrap().fg, light.warn);

    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uxb02_ctrl_v_alt_v_text_first_clipboard_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;

    // 1. Plain text in clipboard pastes via Ctrl-V without calling image error.
    app.clipboard_text_reader = Arc::new(|| Ok(Some("hello from clipboard".into())));
    app.clipboard_image_reader = Arc::new(|| Ok(None));
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(app.entries[0].editor.lines(), &["hello from clipboard"]);
    assert!(app.entries[0].pending_images.is_empty());
    assert!(!app.entries[0].notice.contains("does not contain"));

    // 2. Multi-line text via Alt-V triggers paste chip folding cleanly.
    app.entries[0].editor = crate::input::editor();
    app.entries[0].paste_store = crate::input::PasteStore::default();
    app.clipboard_text_reader = Arc::new(|| Ok(Some("a\nb\nc\nd\ne\nf".into())));
    app.event(alt('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert!(!app.entries[0].paste_store.is_empty());
    let raw = app.entries[0].editor.lines().join("\n");
    assert_eq!(app.entries[0].paste_store.expand(&raw), "a\nb\nc\nd\ne\nf");

    // 3. Even while a turn is running, Ctrl-V still pastes text into draft.
    app.entries[0].editor = crate::input::editor();
    app.entries[0].busy = Some("running");
    app.clipboard_text_reader = Arc::new(|| Ok(Some("queued draft".into())));
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(app.entries[0].editor.lines(), &["queued draft"]);
    app.entries[0].busy = None;

    // 4. Empty text falls back to raster image attachment.
    let minimal_png = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    app.clipboard_text_reader = Arc::new(|| Ok(None));
    app.clipboard_image_reader = Arc::new(move || Ok(Some(minimal_png.clone())));
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(app.entries[0].pending_images.len(), 1);

    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uxb03_composer_badge_preserves_corners_and_shell_mode_at_30x12() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;
    app.entries[0].model = "deepseek/deepseek-v4.1-flash".into();
    app.entries[0].notice = "Opened; only materials are restored, not old work records".into();

    let buf30 = render_buf(&app, 30, 12);
    let bottom_y = (0..buf30.area.height)
        .find(|&y| buf30.cell((2, y)).unwrap().symbol() == "╰")
        .expect("composer bottom corner at x=2");
    assert_eq!(buf30.cell((2, bottom_y)).unwrap().symbol(), "╰");
    assert_eq!(buf30.cell((3, bottom_y)).unwrap().symbol(), "─");
    assert_eq!(buf30.cell((27, bottom_y)).unwrap().symbol(), "╯");

    // Non-critical informational notice is suppressed at height <= 14 to keep body readable.
    let screen30 = all_text(&buf30);
    assert!(!screen30.contains("Opened; only materials"), "{screen30}");

    // Even with long permission mode `workspace-access`, corners remain intact at 30x12.
    app.entries[0]
        .session
        .as_ref()
        .unwrap()
        .set_permission_mode(tars_core::permission::PermissionMode::WorkspaceAccess)
        .unwrap();
    let buf30_accept = render_buf(&app, 30, 12);
    let bottom_y2 = (0..buf30_accept.area.height)
        .find(|&y| buf30_accept.cell((2, y)).unwrap().symbol() == "╰")
        .expect("composer bottom corner");
    assert_eq!(buf30_accept.cell((2, bottom_y2)).unwrap().symbol(), "╰");
    assert_eq!(buf30_accept.cell((3, bottom_y2)).unwrap().symbol(), "─");
    assert_eq!(buf30_accept.cell((27, bottom_y2)).unwrap().symbol(), "╯");

    // Shell mode badge shows `shell` instead of `ask` / `workspace-access` (empty landing omits redundant model ID; active conversation includes it).
    app.shell_mode = true;
    let buf80 = render_buf(&app, 80, 24);
    let screen80 = all_text(&buf80);
    assert!(screen80.contains(" shell ╯"), "{screen80}");
    assert!(!screen80.contains("workspace-access"), "{screen80}");

    app.entries[0].transcript = std::sync::Arc::new(
        app.entries[0]
            .transcript
            .with_appended_user_echo(Some("hi"), &[]),
    );
    let buf80_active = render_buf(&app, 80, 24);
    let screen80_active = all_text(&buf80_active);
    assert!(
        screen80_active.contains("shell · deepseek/"),
        "{screen80_active}"
    );
    assert!(
        !screen80_active.contains("workspace-access ·"),
        "{screen80_active}"
    );

    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uxb04_panels_do_not_duplicate_or_conflict_footer_hints() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.entries.push(Entry::new("s1".into(), "model-a".into()));

    // Commands palette keeps its own header hint and omits generic footer hint.
    app.event(key(KeyCode::Char('/')));
    let cmd_screen = all_text(&render_buf(&app, 100, 24));
    assert!(cmd_screen.contains("Enter run"), "{cmd_screen}");
    assert!(!cmd_screen.contains("Enter choose"), "{cmd_screen}");
    app.event(key(KeyCode::Esc));

    // Sessions picker keeps its own hint (`Enter open`) without `Enter choose`.
    app.event(Event::Paste("/sessions".into()));
    app.event(key(KeyCode::Enter));
    let sess_screen = all_text(&render_buf(&app, 100, 24));
    assert!(sess_screen.contains("Enter open"), "{sess_screen}");
    assert!(!sess_screen.contains("Enter choose"), "{sess_screen}");
    app.event(key(KeyCode::Esc));

    // Info panel (`?` shortcuts) retains its scroll/back footer hint.
    app.event(key(KeyCode::Char('?')));
    let help_screen = all_text(&render_buf(&app, 100, 24));
    assert!(
        help_screen.contains("PageUp PageDown scroll"),
        "{help_screen}"
    );

    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

#[test]
fn uxb05_uxb06_streaming_markdown_word_wrap_and_tool_position_match_settled() {
    use causa::kernel::{
        InvocationId, RoundId, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
        TurnId,
    };
    use tars_core::session::{ToolPhase, ToolProgress};

    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(80);
    let mut entry = Entry::new("stream-parity".into(), "model".into());

    let call_id = causa::runtime::new_block_id();
    let inv = InvocationId {
        turn_id: TurnId::new("t1"),
        round_id: RoundId(0),
    };
    entry.tools.apply(
        &ToolProgress {
            invocation_id: inv.clone(),
            call_block_id: call_id,
            tool_name: "read_file".into(),
            arguments_summary: "{\"path\":\"README.md\"}".into(),
            phase: ToolPhase::Committed,
            status: Some(ToolResultStatus::Succeeded),
            operation_not_started: false,
            permission_decision: None,
        },
        app.clock.now(),
    );

    let reply = "## Sample Overview\n\n| Path | Lines |\n| --- | --- |\n| `README.md` | 22 |\n\n```bash\ncargo test\n```\n\nThe README describes how verified content wraps cleanly at word boundaries.";
    entry.preview.start(
        InvocationId {
            turn_id: TurnId::new("t1"),
            round_id: RoundId(1),
        },
        false,
    );
    entry.preview.append(reply, false);
    entry
        .preview
        .layout_with_theme(app.view_width, &app.theme());
    app.entries.push(entry);

    let stream_buf = render_buf(&app, 80, 32);
    let stream_screen = all_text(&stream_buf);
    // Streaming renders styled markdown (no raw `## ` or raw backticks or `✓`) and
    // keeps the tool line ABOVE the streaming markdown body.
    assert!(
        !stream_screen.contains("## Sample Overview"),
        "{stream_screen}"
    );
    assert!(stream_screen.contains("Sample Overview"), "{stream_screen}");
    assert!(stream_screen.contains("┌"), "{stream_screen}");
    assert!(stream_screen.contains("╭─ bash"), "{stream_screen}");
    assert!(!stream_screen.contains("✓ Read"), "{stream_screen}");
    assert!(stream_screen.contains("▸ Read"), "{stream_screen}");
    assert!(!stream_screen.contains("verifie\n"), "{stream_screen}");
    let tool_pos = stream_screen.find("▸ Read").unwrap();
    let heading_pos = stream_screen.find("Sample Overview").unwrap();
    assert!(tool_pos < heading_pos, "{stream_screen}");

    // Now settle into committed Transcript + Rows at the exact same width.
    let ctx = Context::from_blocks(vec![
        ContextBlock::new(
            call_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({ "path": "README.md" }),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({ "text": "hello" })),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::text(causa::runtime::new_block_id(), Role::Assistant, reply),
    ])
    .unwrap();
    let transcript = Arc::new(crate::transcript::Transcript::from_materials(&ctx, &[]));
    app.entries[0].preview = crate::preview::Preview::default();
    app.entries[0].tools.calls.clear();
    app.entries[0].transcript = transcript.clone();
    app.entries[0].rows = Some(crate::transcript::Rows::wrap(
        transcript,
        app.view_width,
        &app.theme(),
    ));

    let settled_screen = all_text(&render_buf(&app, 80, 32));
    assert!(settled_screen.contains("▸ Read"), "{settled_screen}");
    let settled_tool_pos = settled_screen.find("▸ Read").unwrap();
    let settled_heading_pos = settled_screen.find("Sample Overview").unwrap();
    assert!(settled_tool_pos < settled_heading_pos, "{settled_screen}");

    // Every line from `Sample Overview` through the paragraph matches identically between streaming and settled.
    let stream_body: Vec<&str> = stream_screen
        .lines()
        .skip_while(|l| !l.contains("Sample Overview"))
        .take_while(|l| !l.trim().is_empty() || !l.contains("Generating"))
        .take_while(|l| !l.contains("Generating") && !l.contains("╭────"))
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect();
    let settled_body: Vec<&str> = settled_screen
        .lines()
        .skip_while(|l| !l.contains("Sample Overview"))
        .take_while(|l| !l.contains("╭────"))
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(stream_body, settled_body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uxb07_uxb08_notice_lifecycle_status_isolation_and_approval_wait_timer() {
    use super::support::advance_past_approval_window;
    use causa::kernel::{InvocationId, RoundId, TurnId};
    use std::time::Duration;
    use tars_core::permission::{ApprovalSubject, PermissionMode};
    use tars_core::session::{ToolPhase, ToolProgress};

    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;

    // 1. Calling cancel() while idle (after a finished turn left entry.work set)
    // must NOT leave "Cancellation requested" stuck in notice.
    app.entries[0].work = Some(tars_core::session::WorkRef {
        conversation_id: app.entries[0].id().to_owned().into(),
        turn_id: TurnId::new("done-turn"),
    });
    app.entries[0].turn_in_flight = false;
    app.entries[0].notice = "Opened; only materials are restored, not old work records".into();
    app.event(key(KeyCode::Esc));
    assert!(
        !app.entries[0].notice.contains("Cancellation requested"),
        "{}",
        app.entries[0].notice
    );

    // "Opened; only materials are restored..." is suppressed in the footer chrome.
    let main_screen = all_text(&render_buf(&app, 100, 24));
    assert!(
        !main_screen.contains("only materials are restored"),
        "{main_screen}"
    );

    // 2. /status body does not embed entry.notice / app.notice, and Info panel
    // suppresses duplicate footer notice on the same screen.
    app.notice = "Global notice test".into();
    app.entries[0].notice = "Entry notice test".into();
    app.event(Event::Paste("/status".into()));
    app.event(key(KeyCode::Enter));
    let status_screen = all_text(&render_buf(&app, 100, 30));
    assert!(
        !status_screen.contains("Global notice test"),
        "{status_screen}"
    );
    assert!(
        !status_screen.contains("Entry notice test"),
        "{status_screen}"
    );
    app.event(key(KeyCode::Esc));
    app.notice.clear();
    app.entries[0].notice.clear();

    // 3. Approval waiting time is excluded from tool execution elapsed time.
    let call_id = causa::runtime::new_block_id();
    let inv = InvocationId {
        turn_id: TurnId::new("t-wait"),
        round_id: RoundId(0),
    };
    let t0 = app.clock.now();
    app.entries[0].tools.apply(
        &ToolProgress {
            invocation_id: inv.clone(),
            call_block_id: call_id,
            tool_name: "write_file".into(),
            arguments_summary: "{\"path\":\"notes/todo.md\"}".into(),
            phase: ToolPhase::Waiting,
            status: None,
            operation_not_started: false,
            permission_decision: None,
        },
        t0,
    );
    let (tx, _rx) = tokio::sync::oneshot::channel();
    app.entries[0]
        .approval_queue
        .push_back(crate::app::state::PendingApproval::mock(
            "write_file".into(),
            PermissionMode::Ask,
            ApprovalSubject::FileWrite {
                path: "notes/todo.md".into(),
                action: tars_core::permission::WriteAction::Created,
                diff: "+alpha\n".into(),
            },
            move |d| {
                let _ = tx.send(d);
            },
        ));
    advance_past_approval_window(&mut app);
    // Human spends 70 seconds reviewing the approval card.
    app.advance_clock(Duration::from_secs(70));
    assert!(
        app.entries[0]
            .tools
            .styled_lines(app.clock.now(), &app.theme())
            .is_empty(),
        "waiting call should not render duplicate row while approval card is shown"
    );
    assert_eq!(
        app.entries[0].tools.call_elapsed(call_id, app.clock.now()),
        Some(Duration::ZERO),
        "approval wait must stay paused while human reviews"
    );

    // Approve, run for 0.3s, and settle -> elapsed reflects ~0.3s, NOT 70.3s.
    app.event(key(KeyCode::Char('y')));
    app.entries[0].tools.apply(
        &ToolProgress {
            invocation_id: inv.clone(),
            call_block_id: call_id,
            tool_name: "write_file".into(),
            arguments_summary: "{\"path\":\"notes/todo.md\"}".into(),
            phase: ToolPhase::Running,
            status: None,
            operation_not_started: false,
            permission_decision: None,
        },
        app.clock.now(),
    );
    app.advance_clock(Duration::from_millis(300));
    app.entries[0].tools.apply(
        &ToolProgress {
            invocation_id: inv,
            call_block_id: call_id,
            tool_name: "write_file".into(),
            arguments_summary: "{\"path\":\"notes/todo.md\"}".into(),
            phase: ToolPhase::Returned,
            status: Some(causa::kernel::ToolResultStatus::Failed),
            operation_not_started: false,
            permission_decision: None,
        },
        app.clock.now(),
    );
    let settled_lines = app.entries[0]
        .tools
        .styled_lines(app.clock.now(), &app.theme());
    let settled_text: String = settled_lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(settled_text.contains("0.3s"), "{settled_text}");
    assert!(!settled_text.contains("70."), "{settled_text}");

    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

#[test]
fn uxb09_uxb10_uxb11_popup_overflow_table_headers_clipping_and_plain_word_wrap() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.entries.push(Entry::new("ux-p3".into(), "model".into()));

    // 1. Command palette shows overflow indicator when matches exceed visible height.
    app.event(key(KeyCode::Char('/')));
    let palette_screen = all_text(&render_buf(&app, 100, 24));
    assert!(palette_screen.contains("more"), "{palette_screen}");
    app.event(key(KeyCode::Esc));

    // 2. 80-column three-column table keeps `Lines` header intact on a single row
    // and never leaves orphaned `├...┤` / `┌...┐` border lines at viewport bottom.
    let md = "\
| Path | Purpose | Lines |
| --- | --- | --- |
| `src/main.rs` | Short Rust file used to exercise read-tool output | 12 |
| `notes/long.md` | Long paragraph plus list for line-wrapping checks | 40 |
";
    let rendered = crate::markdown::render_markdown(md, 76, &app.theme());
    let rendered_text: Vec<String> = rendered
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    assert!(
        rendered_text.iter().any(|l| l.contains("│ Lines")),
        "expected intact `Lines` header at 80 cols: {rendered_text:?}"
    );

    // Simulate scrolling so the bottom of the 20-row viewport would cut right at `├...┤`.
    let ctx = Context::from_blocks(vec![ContextBlock::text(
        causa::runtime::new_block_id(),
        Role::Assistant,
        format!("{}\n\n{md}", "Preamble line\n\n".repeat(6)),
    )])
    .unwrap();
    let tr = Arc::new(crate::transcript::Transcript::from_materials(&ctx, &[]));
    app.entries[0].transcript = tr.clone();
    app.entries[0].rows = Some(crate::transcript::Rows::wrap(
        tr,
        render::transcript_width(80),
        &app.theme(),
    ));
    for scroll_pos in 0..app.entries[0].rows.as_ref().unwrap().len() {
        app.entries[0].scroll = Some(scroll_pos);
        let buf = render_buf(&app, 80, 20);
        // Conversation ends right above scroll_bar + composer + footer; check no
        // line immediately above scroll indicator (`↑ ... below`) or composer is an orphaned `┌` / `├`.
        let lines: Vec<String> = (0..buf.area.height).map(|y| row_text(&buf, y)).collect();
        let conv_end = lines
            .iter()
            .position(|l| l.contains("below · End to follow") || l.contains("╭────"))
            .unwrap();
        if conv_end > 1 {
            let last_conv = lines[conv_end - 1].trim();
            assert!(
                !((last_conv.starts_with('├') && last_conv.ends_with('┤'))
                    || (last_conv.starts_with('┌') && last_conv.ends_with('┐'))),
                "orphaned border at scroll={scroll_pos}: {last_conv}"
            );
        }
    }

    // 3. Plain-text Info panel wraps at word boundaries, never splitting words or numbers.
    let info_lines = vec![
        "Sandbox: seatbelt: descendant lifecycle partial (a descendant that starts a new session or process group can leave the process group)".to_owned(),
        "Total: input 9899 · output 305 · prompt 9899 · total 10204".to_owned(),
    ];
    let wrapped = crate::transcript::info_panel_lines(
        &crate::app::InfoKind::Plain,
        &info_lines,
        52,
        &app.theme(),
    );
    let wrapped_text: Vec<String> = wrapped
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    assert!(
        !wrapped_text.iter().any(|l| l.ends_with("leave t")),
        "{wrapped_text:?}"
    );
    assert!(
        wrapped_text.iter().any(|l| l.contains("10204")),
        "number 10204 must stay intact: {wrapped_text:?}"
    );
}
