use super::support::{Server, app, create, key};
use crate::{
    app::{App, Panel, UserShellCard},
    render,
};
use causa::kernel::{BlockContent, BlockMeta, Context, ContextBlock, Role, ToolCallPayload};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Modifier};
use std::sync::Arc;
use tars_core::permission::{ApprovalDecision, ApprovalSubject, PermissionMode, WriteAction};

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
async fn uxp01_code_rails_inline_code_panel_divider_and_context_boxed_table() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;

    // 1. Inline code uses transparent inline_code ink (never dark bg box or link underline);
    //    unlabeled code blocks get consistent rounded top/bottom rails.
    let md = "Compare `inline_chip` vs [`linked_code`](https://example.com) and [link_text](https://example.com).\n\n```\nplain code line\n```";
    let theme = app.theme();
    assert_ne!(theme.surface_fg, ratatui::style::Color::Reset);
    let rendered = crate::markdown::render_markdown(md, 80, &theme);
    let plain: Vec<String> = rendered
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    assert!(plain.iter().any(|l| l == "╭───"), "{plain:?}");
    assert!(plain.iter().any(|l| l == "│ plain code line"), "{plain:?}");
    assert!(plain.iter().any(|l| l == "╰──"), "{plain:?}");

    let code_span = rendered
        .iter()
        .flat_map(|l| l.spans.iter())
        .find(|s| s.content.as_ref() == "inline_chip")
        .expect("inline_chip span");
    let linked_code_span = rendered
        .iter()
        .flat_map(|l| l.spans.iter())
        .find(|s| s.content.as_ref() == "linked_code")
        .expect("linked_code span");
    let link_span = rendered
        .iter()
        .flat_map(|l| l.spans.iter())
        .find(|s| s.content.as_ref() == "link_text")
        .expect("link_text span");
    assert_eq!(code_span.style.fg, Some(theme.inline_code));
    assert_eq!(code_span.style.bg, None);
    assert_eq!(linked_code_span.style.fg, Some(theme.inline_code));
    assert!(
        !linked_code_span
            .style
            .add_modifier
            .contains(Modifier::UNDERLINED)
    );
    assert_eq!(link_span.style.fg, Some(theme.accent));
    assert!(link_span.style.add_modifier.contains(Modifier::UNDERLINED));

    // 2. `/context` uses unified `┌─┬─┐` boxed table with readable labels + panel header divider.
    app.event(Event::Paste("/context".into()));
    app.event(key(KeyCode::Enter));
    let ctx_buf = render_buf(&app, 100, 30);
    let ctx_screen = all_text(&ctx_buf);
    assert!(ctx_screen.contains("Context breakdown"), "{ctx_screen}");
    assert!(ctx_screen.contains("────────"), "{ctx_screen}");
    assert!(ctx_screen.contains("┌"), "{ctx_screen}");
    assert!(ctx_screen.contains("System prelude"), "{ctx_screen}");
    assert!(ctx_screen.contains("Total (estimated)"), "{ctx_screen}");
    assert!(!ctx_screen.contains("system_prelude"), "{ctx_screen}");
    assert!(!ctx_screen.contains("total_estimated"), "{ctx_screen}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uxp02_uxp03_bar_cursor_accent_border_and_empty_landing_model_dedup() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;
    app.entries[0].model = "deepseek/deepseek-v4.1-flash".into();

    let buf = render_buf(&app, 120, 40);
    let theme = app.theme();
    let screen = all_text(&buf);

    // Hero is vertically balanced on tall terminal (`top_pad > 5`).
    let hero_y = (0..buf.area.height)
        .find(|&y| row_text(&buf, y).contains("Start a conversation"))
        .expect("welcome hero row");
    assert!(
        hero_y >= 8,
        "expected vertically balanced hero (got y={hero_y})"
    );

    // Model ID appears in Hero (`Model: deepseek/...`), NOT duplicated in header or empty composer badge.
    let header_row = row_text(&buf, 0);
    assert!(
        !header_row.contains("deepseek/deepseek-v4.1-flash"),
        "{header_row}"
    );
    let model_occurrences = screen.matches("deepseek/deepseek-v4.1-flash").count();
    assert_eq!(model_occurrences, 1, "{screen}");

    // Composer border uses `theme.accent` and empty placeholder has standalone `▏` cursor.
    let prompt_y = (0..buf.area.height)
        .find(|&y| row_text(&buf, y).contains("❯ ▏Ask something…"))
        .expect("composer prompt row with standalone cursor");
    let top_border_y = prompt_y - 1;
    assert_eq!(buf[(2, top_border_y)].symbol(), "╭");
    assert_eq!(buf[(2, top_border_y)].fg, theme.accent);
    let prompt_row = row_text(&buf, prompt_y);
    let a_pos = prompt_row.find("Ask").expect("Ask");
    let byte_to_col =
        |byte_idx: usize| unicode_width::UnicodeWidthStr::width(&prompt_row[..byte_idx]) as u16;
    let bar_x = byte_to_col(prompt_row.find('▏').unwrap());
    let a_x = byte_to_col(a_pos);
    assert_eq!(buf[(bar_x, prompt_y)].fg, theme.accent);
    assert!(!buf[(a_x, prompt_y)].modifier.contains(Modifier::REVERSED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uxp04_uxp05_prelude_files_clean_approval_header_status_and_sessions_dedup() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    app.options.recovery_dir = dir.path().join(".");
    let deep_ws = dir.path().join("org/team/project-alpha/ws");
    std::fs::create_dir_all(&deep_ws).unwrap();
    app.options.store = dir.path().join("store");

    // 1. Prelude lists loaded instruction files cleanly without `blocks · folded`.
    let ctx = Context::from_blocks(vec![
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "<user_instructions>user rule</user_instructions>"),
            BlockMeta::from_source(tars_core::prelude::PRELUDE_USER_INSTRUCTIONS_SOURCE),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<workspace_instructions>\nroot\n<!-- sub/CLAUDE.md -->\nsub\n</workspace_instructions>",
            ),
            BlockMeta::from_source(tars_core::prelude::PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolCall(ToolCallPayload::new(
                "write_file",
                serde_json::json!({"path": "draft.rs", "content": "fn x() {}"}),
            )),
            Default::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "hello"),
            BlockMeta::from_source("user"),
        ),
    ])
    .unwrap();
    let tr = Arc::new(crate::transcript::Transcript::from_materials(&ctx, &[]));
    assert!(
        tr.text
            .contains("● Loaded instructions: user AGENTS.md, AGENTS.md, sub/CLAUDE.md"),
        "{}",
        tr.text
    );
    assert!(!tr.text.contains("Session prelude"), "{}", tr.text);
    assert!(
        tr.text.contains("Interrupted before completion"),
        "{}",
        tr.text
    );
    assert!(!tr.text.contains("unpaired"), "{}", tr.text);

    // 2. Shell card uses clear phrasing.
    let mut shell_card =
        UserShellCard::from_error("echo hi".into(), false, "ok".into(), 80, &app.theme());
    shell_card.exit_code = Some(0);
    shell_card.rebuild_lines(80, &app.theme());
    let shell_text: String = shell_card
        .styled_lines
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
        .collect();
    assert!(shell_text.contains("Local shell") || shell_text.contains("Output will be included"));
    assert!(!shell_text.contains("attached to next turn"));

    // 3. Create-file approval strips `write_file wants to` + `---`/`+++`/`@@ -0,0` diff boilerplate.
    create(&mut app, &server.endpoint).await;
    app.entries[0].workspace_root = Some(deep_ws);
    app.entries[0].title = Some("Readable Title Without Brackets".into());
    app.entries[0].execution = "Completed".into();
    app.entries[0].status = "Open | saved r2".into();
    app.entries[0].transcript = tr;
    app.entries[0].rows = Some(crate::transcript::Rows::wrap(
        app.entries[0].transcript.clone(),
        render::transcript_width(120),
        &app.theme(),
    ));

    // Check Header concise path (`…/project-alpha/ws`) & un-parenthesized title + `/status` & footer cleanup.
    let main_buf = render_buf(&app, 120, 30);
    let header_row = row_text(&main_buf, 0);
    assert!(header_row.contains("…/project-alpha/ws"), "{header_row}");
    assert!(
        header_row.contains("· Readable Title Without Brackets"),
        "{header_row}"
    );
    assert!(!header_row.contains("(Readable Title"), "{header_row}");
    let main_screen = all_text(&main_buf);
    assert!(!main_screen.contains("Completed"), "{main_screen}");

    app.event(Event::Paste("/status".into()));
    app.event(key(KeyCode::Enter));
    let status_screen = all_text(&render_buf(&app, 100, 30));
    assert!(
        status_screen.contains("Session state: Open · Saved (rev 2)"),
        "{status_screen}"
    );
    assert!(
        status_screen.contains("Reasoning effort: Default"),
        "{status_screen}"
    );
    assert!(
        !status_screen
            .lines()
            .any(|l| l.contains("Recovery exports:") && l.trim().ends_with("/.")),
        "{status_screen}"
    );
    app.event(key(KeyCode::Esc));

    // 4. `/sessions` does not repeat model name across line 1 & line 2 when untitled.
    app.entries[0].title = None;
    app.entries[0].model = "unique-model-id-xyz".into();
    app.event(Event::Paste("/sessions".into()));
    app.event(key(KeyCode::Enter));
    let sess_body: String = all_text(&render_buf(&app, 100, 24))
        .lines()
        .skip(2)
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        sess_body.matches("unique-model-id-xyz").count(),
        1,
        "{sess_body}"
    );
    app.event(key(KeyCode::Esc));

    // 5. Approval create-file omits `---`/`+++`/`@@ -0,0`.
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.entries[0]
        .approval_queue
        .push_back(crate::app::state::PendingApproval::mock(
            "write_file".into(),
            PermissionMode::Ask,
            ApprovalSubject::FileWrite {
                path: "new_note.md".into(),
                action: WriteAction::Created,
                diff: "--- a/new_note.md\n+++ b/new_note.md\n@@ -0,0 +1,2 @@\n+hello\n+world\n"
                    .into(),
            },
            move |d| {
                let _ = tx.send(d);
            },
        ));
    app.update_approval_guard();
    let approval_screen = all_text(&render_buf(&app, 100, 26));
    assert!(
        approval_screen.contains("Create file new_note.md (mode: ask)"),
        "{approval_screen}"
    );
    assert!(approval_screen.contains("+hello"), "{approval_screen}");
    assert!(!approval_screen.contains("write_file"), "{approval_screen}");
    assert!(!approval_screen.contains("@@ -0,0"), "{approval_screen}");

    // 6. UXP-06: `n` denies immediately in 1 keystroke without entering reason prompt.
    app.advance_clock(crate::app::CONFIRM_GUARD_WINDOW + std::time::Duration::from_millis(10));
    app.event(key(KeyCode::Char('n')));
    assert!(app.entries[0].approval_reason.is_none());
    assert_eq!(
        rx.try_recv().unwrap(),
        ApprovalDecision::Deny { reason: None }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uxp07_find_focus_scroll_label_scrollbar_and_list_highlight_bg() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;

    let body = (1..=60)
        .map(|i| format!("Line {i}: searchable token alpha"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let ctx = Context::from_blocks(vec![
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "scroll"),
            BlockMeta::from_source("user"),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::Assistant, body),
            BlockMeta::from_source("assistant"),
        ),
    ])
    .unwrap();
    let tr = Arc::new(crate::transcript::Transcript::from_materials(&ctx, &[]));
    app.entries[0].transcript = tr.clone();
    app.entries[0].rows = Some(crate::transcript::Rows::wrap(
        tr,
        render::transcript_width(100),
        &app.theme(),
    ));

    // Scrolled near bottom (2 lines below): never displays `0%`, draws non-overlapping margin scrollbar.
    let total = app.entries[0].conversation_len();
    app.entries[0].scroll = Some(total.saturating_sub(26));
    let scrolled_buf = render_buf(&app, 100, 30);
    let scrolled_screen = all_text(&scrolled_buf);
    assert!(!scrolled_screen.contains("0%"), "{scrolled_screen}");
    assert!(
        scrolled_screen.contains("below · End to follow"),
        "{scrolled_screen}"
    );
    let has_margin_scrollbar = (2..24).any(|y| matches!(scrolled_buf[(99, y)].symbol(), "│" | "┃"));
    assert!(
        has_margin_scrollbar,
        "expected right-margin scrollbar at x=99"
    );

    // `/find`: hides composer `▏` cursor, dims border to `theme.muted`, omits conflicting `Enter send`.
    app.event(Event::Key(KeyEvent::new(
        KeyCode::Char('f'),
        KeyModifiers::CONTROL,
    )));
    let find_buf = render_buf(&app, 100, 30);
    let find_screen = all_text(&find_buf);
    assert!(find_screen.contains("Find:"), "{find_screen}");
    assert!(!find_screen.contains("❯ ▏"), "{find_screen}");
    assert!(!find_screen.contains("Enter send"), "{find_screen}");
    let prompt_y = (0..find_buf.area.height)
        .find(|&y| row_text(&find_buf, y).contains("❯ Ask something…"))
        .expect("composer prompt row during /find");
    assert_eq!(find_buf[(2, prompt_y - 1)].fg, app.theme().muted);
    app.event(key(KeyCode::Esc));

    // `/` commands popup uses `theme.surface` full-row highlight background.
    app.event(key(KeyCode::Char('/')));
    let cmd_buf = render_buf(&app, 100, 24);
    let theme = app.theme();
    let highlighted_y = (0..cmd_buf.area.height)
        .find(|&y| row_text(&cmd_buf, y).contains("❯ /"))
        .expect("selected command row");
    assert_eq!(cmd_buf[(12, highlighted_y)].bg, theme.surface);
    app.event(key(KeyCode::Esc));

    // `?` shortcuts renders two aligned columns (keys column + description column).
    app.event(key(KeyCode::Char('?')));
    let help_screen = all_text(&render_buf(&app, 100, 30));
    assert!(help_screen.contains("Session & Models"), "{help_screen}");
    assert!(
        !help_screen.contains("- `?`"),
        "raw markdown bullet leaked: {help_screen}"
    );
    assert!(matches!(&app.panel, Some(Panel::Info { .. })));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mouse_drag_selection_highlights_cjk_safely_and_copies_to_clipboard() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use std::sync::Mutex;

    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;
    let copied: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let copied_sink = copied.clone();
    app.clipboard_sink = Some(Box::new(move |bytes: &[u8]| {
        copied_sink
            .lock()
            .unwrap()
            .push(String::from_utf8(bytes.to_vec()).unwrap());
        Ok(())
    }));

    let ctx = Context::from_blocks(vec![
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "hello world"),
            BlockMeta::from_source("user"),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::Assistant, "Alpha 中文 tested line"),
            BlockMeta::from_source("assistant"),
        ),
    ])
    .unwrap();
    let tr = Arc::new(crate::transcript::Transcript::from_materials(&ctx, &[]));
    app.entries[0].transcript = tr.clone();
    app.entries[0].rows = Some(crate::transcript::Rows::wrap(
        tr,
        render::transcript_width(100),
        &app.theme(),
    ));
    let buf = render_buf(&app, 100, 24);

    let mouse_ev = |kind, column, row| {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };

    let assistant_y = (0..buf.area.height)
        .find(|&y| row_text(&buf, y).contains("Alpha"))
        .expect("assistant row") as u16;
    let user_y = (0..buf.area.height)
        .find(|&y| row_text(&buf, y).contains("› hello world"))
        .expect("user row") as u16;

    // 1. Single click without moving does not copy or retain highlight.
    app.event(mouse_ev(
        MouseEventKind::Down(MouseButton::Left),
        5,
        assistant_y,
    ));
    app.event(mouse_ev(
        MouseEventKind::Up(MouseButton::Left),
        5,
        assistant_y,
    ));
    assert!(app.text_selection.is_none());
    assert!(copied.lock().unwrap().is_empty());

    // 2. Reverse drag across "Alpha 中" (cols 2..=9, hitting second column of wide '中').
    let text_x = row_text(&buf, assistant_y).find("Alpha").unwrap() as u16;
    app.event(mouse_ev(
        MouseEventKind::Down(MouseButton::Left),
        text_x + 7, // second cell of '中' (cols +6..=+7)
        assistant_y,
    ));
    app.event(mouse_ev(
        MouseEventKind::Drag(MouseButton::Left),
        text_x,
        assistant_y,
    ));
    let mid_buf = render_buf(&app, 100, 24);
    assert!(
        mid_buf[(text_x, assistant_y)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    app.event(mouse_ev(
        MouseEventKind::Up(MouseButton::Left),
        text_x,
        assistant_y,
    ));
    assert_eq!(copied.lock().unwrap().as_slice(), &["Alpha 中"]);
    assert!(
        app.entries[0]
            .notice
            .contains("Copied 7 chars to clipboard")
    );

    // 3. Multi-line drag starting at user block trims right-edge padding spaces cleanly.
    let user_row_chars: Vec<char> = row_text(&buf, user_y).chars().collect();
    let user_text_x = user_row_chars
        .windows(5)
        .position(|w| w == ['h', 'e', 'l', 'l', 'o'])
        .expect("hello cell x") as u16;
    app.event(mouse_ev(
        MouseEventKind::Down(MouseButton::Left),
        user_text_x,
        user_y,
    ));
    app.event(mouse_ev(
        MouseEventKind::Drag(MouseButton::Left),
        text_x + 4,
        assistant_y,
    ));
    app.event(mouse_ev(
        MouseEventKind::Up(MouseButton::Left),
        text_x + 4,
        assistant_y,
    ));
    let last_copied = copied.lock().unwrap().last().unwrap().clone();
    assert!(last_copied.starts_with("hello world\n"), "{last_copied:?}");
    assert!(last_copied.ends_with("\nAlpha"), "{last_copied:?}");
    assert!(!last_copied.contains("     "), "{last_copied:?}");

    // 4. Esc while idle clears finalized selection highlight.
    assert!(app.text_selection.is_some());
    app.event(key(KeyCode::Esc));
    assert!(app.text_selection.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thinking_duration_carries_from_live_preview_to_committed_transcript() {
    use causa::kernel::{ContentPart, SealedPart, TextPayload};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;

    // 1. Simulate recorded reasoning duration handed off from live Preview to committed Context.
    let thought_text = "Checking repository layout and modular boundaries carefully.";
    app.entries[0]
        .record_pending_thinking_duration(thought_text.into(), Duration::from_millis(2450));

    let ctx = Context::from_blocks(vec![
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "inspect"),
            BlockMeta::from_source("user"),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![
                    ContentPart::Sealed(SealedPart::new(
                        "anthropic_messages",
                        serde_json::json!({
                            "type": "thinking",
                            "thinking": thought_text,
                            "signature": "sig"
                        }),
                    )),
                    ContentPart::Text(TextPayload("Done.".into())),
                ],
            },
            BlockMeta::from_source("assistant"),
        ),
    ])
    .unwrap();
    app.entries[0].transcript = Arc::new(crate::transcript::Transcript::from_materials(&ctx, &[]));
    app.entries[0].sync_pending_thinking_durations();
    app.entries[0].rows = Some(crate::transcript::Rows::wrap_with_thinking(
        app.entries[0].transcript.clone(),
        render::transcript_width(100),
        &app.theme(),
        &app.entries[0].thinking,
    ));

    let screen_with_timer = all_text(&render_buf(&app, 100, 24));
    assert!(
        screen_with_timer.contains("◇ Thought for 2.5s, ~") && screen_with_timer.contains("tokens"),
        "{screen_with_timer}"
    );

    // 2. Fresh historical block with no live timing falls back honestly to `◇ Thought (~Y tokens)`.
    let cold_tr = Arc::new(crate::transcript::Transcript::from_materials(&ctx, &[]));
    app.entries[0].thinking = crate::transcript::ThinkingState::default();
    app.entries[0].transcript = cold_tr.clone();
    app.entries[0].rows = Some(crate::transcript::Rows::wrap_with_thinking(
        cold_tr,
        render::transcript_width(100),
        &app.theme(),
        &app.entries[0].thinking,
    ));
    let cold_screen = all_text(&render_buf(&app, 100, 24));
    assert!(
        cold_screen.contains("◇ Thought (~") && cold_screen.contains("tokens)"),
        "{cold_screen}"
    );
    assert!(!cold_screen.contains("Thought for "), "{cold_screen}");
}
