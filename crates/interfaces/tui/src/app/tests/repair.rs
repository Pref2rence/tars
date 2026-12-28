use super::support::{advance_past_repair_window, app, ctrl, key, until};
use crate::{
    app::{Panel, state::Entry},
    render,
};
use causa::kernel::{BlockContent, BlockMeta, Context, ContextBlock, ToolCallPayload};
use crossterm::event::{Event, KeyCode};
use ratatui::{Terminal, backend::TestBackend};
use tars_app::application::{ClosePolicy, PreparedCreate, SaveStatus};
use tars_kernel::definition::{CredentialRef, Provider, SessionDefinition};
#[path = "../../../../../application/app/tests/common/workspace_http.rs"]
#[allow(dead_code)] // This shared fixture also supports tool replies used by core/CLI tests.
mod wire;

fn screen(app: &crate::app::App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(110, 32)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}
async fn incomplete(app: &mut crate::app::App, provider: Provider, endpoint: &str) {
    let definition = SessionDefinition {
        provider,
        model: "fixture".into(),
        endpoint: Some(endpoint.into()),
        credential: CredentialRef::Environment("PATH".into()),
        work_timeout_secs: Some(30),
        retained_work_capacity: 16,
        max_model_rounds: Some(4),
        max_tool_calls: Some(4),
        max_output_tokens: (provider == Provider::Anthropic).then_some(1024),
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: None,
        tools: vec![],
        tool_limits: Default::default(),
        write_limits: None,
        permission_mode: None,
        command: None,
        mcp_servers: Vec::new(),
        context_window: None,
        auto_compact: true,
        compact_threshold: 70,
        prompt_cache: true,
        prelude: Default::default(),
        code_execution: None,
        tool_search: Default::default(),
    };
    let context = Context::from_blocks(vec![
        tars_app::application::text_input("old input"),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path":"old"}),
            )),
            BlockMeta::default().with_provider_call_id("old-unanswered"),
        ),
    ])
    .unwrap();
    let session = app
        .host
        .create(PreparedCreate::persistent(definition, context))
        .await
        .unwrap();
    let mut entry = Entry::new(
        session.target().conversation_id().as_str().into(),
        "fixture".into(),
    );
    entry.session = Some(session);
    entry.execution = "Original execution label".into();
    app.entries.push(entry);
    until(app, |app| {
        app.entries[0].material_version.is_some() && app.entries[0].rows.is_some()
    })
    .await;
}
async fn inspect(app: &mut crate::app::App) {
    app.event(key(KeyCode::F(7)));
    until(
        app,
        |app| matches!(&app.panel, Some(Panel::Repair(panel)) if !panel.busy),
    )
    .await;
}
async fn plan(app: &mut crate::app::App) {
    app.event(key(KeyCode::Char('r')));
    until(app, |app| matches!(&app.panel, Some(Panel::Repair(panel)) if !panel.busy && panel.plan.is_some())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repair_ui_preview_discard_resize_switch_apply_save_and_explicit_send() {
    let (protocol, provider) = ("openai-chat", Provider::OpenAiChat);
    {
        let dir = tempfile::tempdir().unwrap();
        let fixture = wire::Fixture::new(protocol, vec![wire::Reply::Answer], None);
        fixture.release();
        let mut app = app(dir.path());
        incomplete(&mut app, provider, &fixture.endpoint).await;
        let session = app.entries[0].session.as_ref().unwrap().clone();
        let before = session.read_materials().unwrap();
        app.event(Event::Paste("保留 draft 👩‍💻".into()));
        app.event(key(KeyCode::Enter));
        assert!(app.entries[0].notice.contains("F7"));
        assert!(app.entries[0].work.is_none());
        assert_eq!(app.entries[0].editor.lines(), &["保留 draft 👩‍💻"]);
        app.event(key(KeyCode::F(7)));
        let jobs = app.jobs.len();
        for _ in 0..20 {
            app.event(key(KeyCode::F(7)));
        }
        assert_eq!(
            app.jobs.len(),
            jobs,
            "one inspection per instance even when refresh repeats"
        );
        until(
            &mut app,
            |app| matches!(&app.panel, Some(Panel::Repair(panel)) if !panel.busy),
        )
        .await;
        assert!(screen(&app).contains("1 unpaired declarations"));
        plan(&mut app).await;
        let explanation = match &app.panel {
            Some(Panel::Repair(panel)) => panel.plan.as_ref().unwrap().summary().explanation_id,
            _ => unreachable!(),
        };
        for size in [(42, 15), (140, 50), (80, 24), (110, 32)] {
            app.event(Event::Resize(size.0, size.1));
            app.event(key(KeyCode::PageDown));
            app.event(key(KeyCode::PageUp));
            for _ in 0..10 {
                app.poll();
                let _ = screen(&app);
            }
            assert!(
                matches!(&app.panel, Some(Panel::Repair(panel)) if panel.plan.as_ref().unwrap().summary().explanation_id == explanation)
            );
        }
        assert_eq!(session.read_materials().unwrap().version, before.version);
        app.entries
            .push(Entry::new("other-view".into(), "other".into()));
        advance_past_repair_window(&mut app);
        app.event(key(KeyCode::F(4)));
        assert!(app.panel.is_none());
        assert_eq!(app.selected, 1);
        app.event(key(KeyCode::F(4)));
        assert_eq!(app.selected, 0);
        assert_eq!(app.entries[0].editor.lines(), &["保留 draft 👩‍💻"]);
        assert_eq!(
            session.read_materials().unwrap().context.blocks(),
            before.context.blocks()
        );
        inspect(&mut app).await;
        plan(&mut app).await;
        advance_past_repair_window(&mut app);
        app.event(key(KeyCode::Enter));
        until(&mut app, |app| {
            app.entries[0].notice.starts_with("Repair applied;")
        })
        .await;
        assert_eq!(app.entries[0].execution, "Original execution label");
        assert_eq!(app.entries[0].editor.lines(), &["保留 draft 👩‍💻"]);
        assert!(matches!(
            session.status().save,
            SaveStatus::Saved { revision: 2, .. }
        ));
        assert_eq!(
            fixture.accepted.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        app.event(key(KeyCode::Esc));
        app.event(key(KeyCode::Enter));
        until(&mut app, |app| {
            app.entries[0].execution == "Completed" && app.entries[0].status.contains("saved r3")
        })
        .await;
        fixture.wait_for_requests(1).await;
        assert!(
            fixture.requests.lock().unwrap()[0]
                .to_string()
                .contains("保留 draft")
        );
        assert!(
            !fixture.requests.lock().unwrap()[0]
                .to_string()
                .contains("old-unanswered")
        );
        assert!(!app.entries[0].has_draft());
        app.host
            .close(&session.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repair_ui_save_failure_keeps_applied_materials_and_draft_then_retries_same_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    incomplete(&mut app, Provider::Anthropic, "http://127.0.0.1:1/unused").await;
    let session = app.entries[0].session.as_ref().unwrap().clone();
    app.event(Event::Paste("keep after repair".into()));
    inspect(&mut app).await;
    plan(&mut app).await;
    let conn = rusqlite::Connection::open(dir.path().join("store/tars.db")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER test_block_save BEFORE UPDATE ON sessions
         BEGIN SELECT RAISE(ABORT, 'injected save failure'); END;",
    )
    .unwrap();
    advance_past_repair_window(&mut app);
    app.event(key(KeyCode::Enter));
    until(&mut app, |app| {
        app.entries[0]
            .notice
            .starts_with("Materials repaired, saving needs attention")
    })
    .await;
    let commit = match session.status().save {
        SaveStatus::SaveBlocked { commit_id, .. } => commit_id,
        _ => panic!("blocked"),
    };
    assert_eq!(app.entries[0].editor.lines(), &["keep after repair"]);
    assert!(session.inspect_repair(None).unwrap().diagnosis.is_ready());
    conn.execute_batch("DROP TRIGGER test_block_save;").unwrap();
    app.event(ctrl('r'));
    until(&mut app, |app| {
        app.entries[0].busy.is_none() && app.entries[0].status.contains("saved r2")
    })
    .await;
    let saved_commit: String = conn
        .query_row(
            "SELECT last_commit_id FROM sessions WHERE session_id = ?1",
            rusqlite::params![session.target().conversation_id().as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(saved_commit, commit);
    assert_eq!(app.entries[0].execution, "Original execution label");
    assert_eq!(app.entries[0].editor.lines(), &["keep after repair"]);
    app.host
        .close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[test]
fn repair_panel_renders_untrusted_paths_escaped() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.entries
        .push(Entry::new("repair-entry".into(), "model".into()));
    app.panel = Some(Panel::Repair(Box::new(
        crate::app::repair::RepairPanel::for_test(vec![
            "path dir/\u{202e}name\u{2066}\u{2028}.txt".into(),
        ]),
    )));
    let view = screen(&app);
    assert!(view.contains("\\u{202e}"), "{view}");
    assert!(view.contains("\\u{2066}"), "{view}");
    assert!(view.contains("\\u{2028}"), "{view}");
    assert!(!view.contains('\u{202e}'));
    assert!(!view.contains('\u{2066}'));
    assert!(!view.contains('\u{2028}'));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn er02_er03_readonly_auto_repairs_and_side_effect_submit_prompts_and_persists_workspace() {
    use tars_kernel::definition::WorkspaceTool;

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("note.txt"), "hello\n").unwrap();
    let canon_ws = std::fs::canonicalize(&workspace).unwrap();

    // 1. Read-only unpaired `read_file` auto-repairs on submit without popping `Panel::Repair`.
    let ro_fixture = wire::Fixture::new("openai-chat", vec![wire::Reply::Answer], None);
    ro_fixture.release();
    let mut ro_app = app(dir.path());
    incomplete(&mut ro_app, Provider::OpenAiChat, &ro_fixture.endpoint).await;
    ro_app.event(Event::Paste("auto readonly send".into()));
    ro_app.event(key(KeyCode::Enter));
    until(&mut ro_app, |a| {
        a.entries[0].execution == "Completed"
            && a.entries[0].repair_job.is_none()
            && a.entries[0].transcript.text.contains("Session repaired")
    })
    .await;
    assert!(ro_app.panel.is_none());
    ro_fixture.wait_for_requests(1).await;
    let ro_target = ro_app.entries[0].session.as_ref().unwrap().target();
    ro_app
        .host
        .close(&ro_target, ClosePolicy::Save)
        .await
        .unwrap();

    // 2. Side-effecting `write_file` opens guided confirm on Enter, supports `d` details,
    //    and persists "Always auto-repair in this workspace" in SQLite (`w`).
    let ws_fixture = wire::Fixture::new(
        "openai-chat",
        vec![wire::Reply::Answer, wire::Reply::Answer],
        None,
    );
    ws_fixture.release();
    let mut app = app(dir.path());
    let definition = SessionDefinition {
        provider: Provider::OpenAiChat,
        model: "fixture".into(),
        endpoint: Some(ws_fixture.endpoint.clone()),
        credential: CredentialRef::Environment("PATH".into()),
        work_timeout_secs: Some(30),
        retained_work_capacity: 16,
        max_model_rounds: Some(4),
        max_tool_calls: Some(4),
        max_output_tokens: None,
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: Some(canon_ws.clone()),
        tools: vec![WorkspaceTool::ReadFile, WorkspaceTool::WriteFile],
        tool_limits: Default::default(),
        write_limits: None,
        permission_mode: None,
        command: None,
        mcp_servers: Vec::new(),
        context_window: None,
        auto_compact: true,
        compact_threshold: 70,
        prompt_cache: true,
        prelude: Default::default(),
        code_execution: None,
        tool_search: Default::default(),
    };
    let ctx1 = Context::from_blocks(vec![
        tars_app::application::text_input("prior"),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolCall(ToolCallPayload::new(
                "write_file",
                serde_json::json!({"path": "note.txt", "content": "v1\n"}),
            )),
            BlockMeta::default().with_provider_call_id("wr-call-1"),
        ),
    ])
    .unwrap();
    let session = app
        .host
        .create(PreparedCreate::persistent(definition, ctx1))
        .await
        .unwrap();
    let mut entry = Entry::new(
        session.target().conversation_id().as_str().into(),
        "fixture".into(),
    );
    entry.workspace_root = Some(canon_ws.clone());
    entry.session = Some(session.clone());
    app.entries.push(entry);
    until(&mut app, |a| {
        a.entries[0].material_version.is_some() && a.entries[0].rows.is_some()
    })
    .await;

    app.event(Event::Paste("confirm and remember".into()));
    app.event(key(KeyCode::Enter));
    until(
        &mut app,
        |a| matches!(&a.panel, Some(Panel::Repair(p)) if !p.busy && p.plan.is_some()),
    )
    .await;

    let guided_screen = screen(&app);
    assert!(
        guided_screen.contains("Before sending your message"),
        "{guided_screen}"
    );
    assert!(
        guided_screen.contains("Always auto-repair in this workspace"),
        "{guided_screen}"
    );

    // Enter stays guarded within CONFIRM_GUARD_WINDOW; after the window, Up/Down move options.
    app.event(key(KeyCode::Enter));
    assert!(app.panel.is_some());

    advance_past_repair_window(&mut app);
    app.event(key(KeyCode::Down));
    assert!(matches!(&app.panel, Some(Panel::Repair(p)) if p.selected_option == 1));
    app.event(key(KeyCode::Up));
    assert!(matches!(&app.panel, Some(Panel::Repair(p)) if p.selected_option == 0));
    app.event(key(KeyCode::Char('d')));
    assert!(
        screen(&app).contains("Remove declaration"),
        "d shows details"
    );
    app.event(key(KeyCode::Char('d')));
    assert!(screen(&app).contains("Always auto-repair in this workspace"));

    // Press `w` to choose "Always auto-repair in this workspace & send your message".
    app.event(key(KeyCode::Char('w')));
    until(&mut app, |a| {
        a.entries[0].execution == "Completed" && a.panel.is_none()
    })
    .await;
    assert!(
        app.host
            .is_workspace_auto_repair_enabled(&canon_ws)
            .await
            .unwrap()
    );
    ws_fixture.wait_for_requests(1).await;
    session.wait_saved().await.unwrap();

    // 3. Inject another unpaired write_file in the same workspace: Enter auto-repairs & sends cleanly.
    let snap = session.read_materials().unwrap();
    let mut next_blocks = snap.context.into_blocks();
    next_blocks.push(ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolCall(ToolCallPayload::new(
            "write_file",
            serde_json::json!({"path": "note.txt", "content": "v2\n"}),
        )),
        BlockMeta::default().with_provider_call_id("wr-call-2"),
    ));
    session.edit(snap.version, next_blocks).unwrap();
    session.wait_saved().await.unwrap();

    app.event(Event::Paste("second auto workspace send".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        a.entries[0].repair_job.is_none() && ws_fixture.requests.lock().unwrap().len() == 2
    })
    .await;
    assert!(app.panel.is_none());
    until(&mut app, |a| a.entries[0].execution == "Completed").await;
    session.wait_saved().await.unwrap();

    // 4. Open F7 with workspace auto-repair enabled -> press `u` to revoke preference.
    let snap2 = session.read_materials().unwrap();
    let mut next_blocks2 = snap2.context.into_blocks();
    next_blocks2.push(ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolCall(ToolCallPayload::new(
            "write_file",
            serde_json::json!({"path": "note.txt", "content": "v3\n"}),
        )),
        BlockMeta::default().with_provider_call_id("wr-call-3"),
    ));
    session.edit(snap2.version, next_blocks2).unwrap();
    session.wait_saved().await.unwrap();

    inspect(&mut app).await;
    until(
        &mut app,
        |a| matches!(&a.panel, Some(Panel::Repair(p)) if !p.busy && p.plan.is_some()),
    )
    .await;
    assert!(screen(&app).contains("Workspace auto-repair: ON"));
    advance_past_repair_window(&mut app);
    app.event(key(KeyCode::Char('u')));
    until(
        &mut app,
        |a| matches!(&a.panel, Some(Panel::Repair(p)) if !p.busy && !p.workspace_auto_repair),
    )
    .await;
    assert!(
        !app.host
            .is_workspace_auto_repair_enabled(&canon_ws)
            .await
            .unwrap()
    );

    app.host
        .close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}
