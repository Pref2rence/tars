use super::support::{
    Server, app, create, create_with_definition, ctrl, fixture_definition, key, until,
};
use crate::{
    app::{Entry, KEYBOARD_SHORTCUTS_TITLE, Panel},
    render,
};
use causa::kernel::{InvocationId, RoundId, TurnId};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use tars_core::{
    application::{PreparedCreate, SaveStatus, SpawnAgentOutcome, SpawnAgentRequest},
    definition::ChildNarrowingRequest,
    events::{
        AgentInteraction, OnParentComplete, OperationExecutionMode, OperationStatus, SessionBus,
        SessionEvent,
    },
    session::{ProgressUpdate, ToolPhase, ToolProgress, WorkProgress, WorkRef},
};

fn screen(app: &crate::app::App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            format!("{row}\n")
        })
        .collect()
}

fn type_str(app: &mut crate::app::App, s: &str) {
    for ch in s.chars() {
        app.event(key(KeyCode::Char(ch)));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tab_completion_covers_mode_auto_compact_rules_agents_resume_and_export_md() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(ws.join("docs")).unwrap();
    std::fs::write(ws.join("docs/summary.md"), "# Summary\n").unwrap();
    std::fs::write(ws.join("docs/raw.txt"), "raw\n").unwrap();

    let server = Server::new().await;
    let mut app = app(dir.path());
    let mut def = fixture_definition("openai-chat", &server.endpoint);
    def.workspace_root = Some(ws.clone());
    create_with_definition(&mut app, def).await;

    // Add a second closed entry with a distinct 8-char prefix for `/resume`.
    app.entries.push(Entry::new(
        "feedcafe-1111-7000-8000-000000000001".into(),
        "m".into(),
    ));

    // Spawn a live child agent so `/agents` completes `"researcher"` and its short ID.
    let session = app.entries[0].session.clone().unwrap();
    let SpawnAgentOutcome::Background(spawn) = session
        .spawn_agent(SpawnAgentRequest {
            caller_agent_id: app.entries[0].id().to_owned(),
            caller_operation_id: None,
            source_block_id: None,
            name: "researcher".into(),
            preset_name: None,
            role_prompt: None,
            prompt: "inspect docs".into(),
            narrowing: ChildNarrowingRequest::default(),
            interaction: AgentInteraction::Reusable,
            execution_mode: OperationExecutionMode::Background,
            on_parent_complete: OnParentComplete::Continue,
            timeout_secs: None,
            max_rounds: None,
            coalesce_key: None,
        })
        .await
        .unwrap()
    else {
        panic!("expected background spawn");
    };

    // 1. `/mode`
    app.event(Event::Paste("/mode fu".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/mode full-access"]);
    app.entries[0].editor = crate::input::editor();

    // 2. `/auto_compact`
    app.event(Event::Paste("/auto_compact st".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/auto_compact status"]);
    app.entries[0].editor = crate::input::editor();

    // 3. `/rules`
    app.event(Event::Paste("/rules cl".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/rules clear"]);
    app.entries[0].editor = crate::input::editor();

    // 4. `/agents` (by name and by short 8-char ID)
    app.event(Event::Paste("/agents res".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/agents researcher"]);
    app.entries[0].editor = crate::input::editor();

    // When UUIDv7 timestamps share an 8-char prefix within the same minute,
    // `agent_completion_candidates` falls back to unique full IDs so Tab still
    // disambiguates cleanly once the typed prefix diverges from `main`.
    let diverge_len = spawn
        .agent_id
        .chars()
        .zip(app.entries[0].id().chars())
        .position(|(a, b)| a != b)
        .map_or(spawn.agent_id.len(), |idx| idx + 1);
    let prefix = &spawn.agent_id[..diverge_len];
    app.event(Event::Paste(format!("/agents {prefix}")));
    app.event(key(KeyCode::Tab));
    assert_eq!(
        app.entries[0].editor.lines(),
        &[format!("/agents {}", spawn.agent_id)]
    );
    app.entries[0].editor = crate::input::editor();

    // 5. `/resume`
    app.event(Event::Paste("/resume feed".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/resume feedcafe"]);
    app.entries[0].editor = crate::input::editor();

    // 6. `/export-md` (dir then non-image files `.md` and `.txt`)
    app.event(Event::Paste("/export-md do".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/export-md docs/"]);
    app.event(Event::Paste("ra".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/export-md docs/raw.txt"]);
    app.entries[0].editor = crate::input::editor();

    // Release spawned child agent cleanly before teardown.
    server.release.add_permits(1);
    until(&mut app, |a| a.entries[0].active_bg_count == 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn question_mark_cheatsheet_toggle_and_non_interference() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;

    // 1. Empty draft `?` opens compact shortcut cheatsheet.
    app.event(key(KeyCode::Char('?')));
    assert!(matches!(
        &app.panel,
        Some(Panel::Info { title, .. }) if title == KEYBOARD_SHORTCUTS_TITLE
    ));
    let view = screen(&app, 100, 32);
    assert!(view.contains("Keyboard shortcuts"), "{view}");
    assert!(view.contains("Ctrl-R"), "{view}");

    // Second `?` closes it.
    app.event(key(KeyCode::Char('?')));
    assert!(app.panel.is_none());

    // Shift+? also toggles open, Space closes.
    app.event(Event::Key(KeyEvent::new(
        KeyCode::Char('?'),
        KeyModifiers::SHIFT,
    )));
    assert!(app.panel.is_some());
    app.event(key(KeyCode::Char(' ')));
    assert!(app.panel.is_none());

    // Enter and Esc also close.
    app.event(key(KeyCode::Char('?')));
    assert!(app.panel.is_some());
    app.event(key(KeyCode::Enter));
    assert!(app.panel.is_none());

    // 2. Non-empty draft: `?` inserts normally.
    type_str(&mut app, "why?");
    assert!(app.panel.is_none());
    assert_eq!(app.entries[0].editor.lines(), &["why?"]);
    app.entries[0].editor = crate::input::editor();

    // 3. `/find` editing AND non-editing modes: `?` must NOT open cheatsheet!
    app.event(ctrl('f'));
    assert!(app.find.as_ref().is_some_and(|f| f.editing));
    app.event(key(KeyCode::Char('?')));
    assert!(app.panel.is_none());
    assert_eq!(app.find.as_ref().unwrap().query, "?");
    // Force non-editing `/find` navigation mode and press `?`.
    app.find.as_mut().unwrap().editing = false;
    app.event(key(KeyCode::Char('?')));
    assert!(
        app.panel.is_none(),
        "non-editing /find must block `?` cheatsheet"
    );
    app.event(key(KeyCode::Esc));
    assert!(app.find.is_none());

    // 4. `history_search` open: `?` types into query instead of opening cheatsheet.
    app.event(ctrl('r'));
    assert!(app.history_search.is_some());
    app.event(key(KeyCode::Char('?')));
    assert!(app.panel.is_none());
    assert_eq!(app.history_search.as_ref().unwrap().query, "?");
    app.event(key(KeyCode::Esc));
    assert!(app.history_search.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_prompt_history_seeding_ctrl_r_search_and_retry_conflict_guard() {
    let dir = tempfile::tempdir().unwrap();
    let ws_a = dir.path().join("ws_a");
    let ws_b = dir.path().join("ws_b");
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();

    // Pre-populate SQLite prompt history across two workspaces.
    let pre_host = tars_core::application::SessionHost::new(Some(dir.path().join("store")));
    pre_host
        .record_prompt_history(Some(ws_a.clone()), "oldest in alpha".into())
        .await
        .unwrap();
    pre_host
        .record_prompt_history(Some(ws_b.clone()), "beta workspace task".into())
        .await
        .unwrap();
    pre_host
        .record_prompt_history(Some(ws_a.clone()), "newest in alpha".into())
        .await
        .unwrap();

    let server = Server::new().await;
    server.release.add_permits(2);
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(100);
    app.view_height = 30;
    let mut def = fixture_definition("openai-chat", &server.endpoint);
    def.workspace_root = Some(ws_a.clone());
    create_with_definition(&mut app, def).await;
    until(&mut app, |a| a.jobs.is_empty()).await;

    // 1. Entry.input_history is seeded oldest-to-newest for ws_a only (no ws_b leakage).
    assert_eq!(
        app.entries[0].input_history,
        vec!["oldest in alpha".to_owned(), "newest in alpha".to_owned(),]
    );

    // 2. Submitting a prompt updates in-memory history_cache right away & persists to SQLite.
    app.event(Event::Paste("fresh alpha prompt".into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(app.history_cache[0].prompt_text, "fresh alpha prompt");
    until(&mut app, |a| {
        a.entries[0].execution == "Completed"
            && a.entries[0]
                .session
                .as_ref()
                .is_some_and(|s| matches!(s.status().save, SaveStatus::Saved { .. }))
            && a.jobs.is_empty()
    })
    .await;

    // 3. Ctrl-R opens reverse search, preserves draft on Esc, toggles scope with Ctrl-S, selects with Enter.
    app.event(Event::Paste("keep my draft".into()));
    app.event(ctrl('r'));
    assert!(app.history_search.is_some());
    let s1 = screen(&app, 100, 30);
    assert!(s1.contains("History (workspace):"), "{s1}");
    assert!(s1.contains("fresh alpha prompt"), "{s1}");

    // Filter for "beta" in workspace scope -> "No matches", then Ctrl-S -> finds ws_b prompt!
    type_str(&mut app, "beta");
    let s_none = screen(&app, 100, 30);
    assert!(s_none.contains("No matches"), "{s_none}");

    app.event(ctrl('s'));
    let s_all = screen(&app, 100, 30);
    assert!(s_all.contains("History (all):"), "{s_all}");
    assert!(s_all.contains("beta workspace task"), "{s_all}");

    // Esc cancels and restores original draft.
    app.event(key(KeyCode::Esc));
    assert!(app.history_search.is_none());
    assert_eq!(app.entries[0].editor.lines(), &["keep my draft"]);

    // Open Ctrl-R again, paste "alpha", cycle with Ctrl-R / Down / Up, press Enter to load into editor.
    app.event(ctrl('r'));
    app.event(Event::Paste("alpha".into()));
    // Matches in ws_a (newest first): ["fresh alpha prompt", "newest in alpha", "oldest in alpha"]
    app.event(ctrl('r')); // -> index 1 ("newest in alpha")
    app.event(key(KeyCode::Down)); // -> index 2 ("oldest in alpha")
    app.event(key(KeyCode::Up)); // -> index 1 ("newest in alpha")
    app.event(key(KeyCode::Enter));
    assert!(app.history_search.is_none());
    assert_eq!(app.entries[0].editor.lines(), &["newest in alpha"]);
    app.entries[0].editor = crate::input::editor();

    // 4. Conflict Guard A: SaveBlocked makes Ctrl-R invoke retry() instead of history_search!
    let conn = rusqlite::Connection::open(dir.path().join("store/tars.db")).unwrap();
    let orig_policy: String = conn
        .query_row(
            "SELECT policy_json FROM sessions WHERE session_id = ?1",
            rusqlite::params![app.entries[0].id()],
            |row| row.get(0),
        )
        .unwrap();
    conn.execute(
        "UPDATE sessions SET policy_json = 'invalid-json' WHERE session_id = ?1",
        rusqlite::params![app.entries[0].id()],
    )
    .unwrap();
    app.event(Event::Paste("trigger save blocked".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        a.entries[0]
            .session
            .as_ref()
            .is_some_and(|s| matches!(s.status().save, SaveStatus::SaveBlocked { .. }))
    })
    .await;

    conn.execute(
        "UPDATE sessions SET policy_json = ?1 WHERE session_id = ?2",
        rusqlite::params![orig_policy, app.entries[0].id()],
    )
    .unwrap();
    drop(conn);

    app.event(ctrl('r'));
    assert!(
        app.history_search.is_none(),
        "Ctrl-R must call retry() instead of opening history search when SaveBlocked"
    );
    until(&mut app, |a| {
        a.entries[0]
            .session
            .as_ref()
            .is_some_and(|s| matches!(s.status().save, SaveStatus::Saved { .. }))
            && a.entries[0].busy.is_none()
    })
    .await;

    // 5. Conflict Guard B: prepared.is_some() && session.is_none() makes Ctrl-R call retry()/open().
    let prepared = PreparedCreate::prepare_persistent(
        fixture_definition("openai-chat", &server.endpoint),
        None,
    )
    .unwrap();
    let prep_id = prepared.conversation_id().as_str().to_owned();
    let mut prep_entry = Entry::new(prep_id, "fixture-model".into());
    prep_entry.prepared = Some(prepared);
    app.entries.push(prep_entry);
    app.selected = app.entries.len() - 1;
    app.event(ctrl('r'));
    assert!(
        app.history_search.is_none(),
        "Ctrl-R must call retry() for failed/pending initial open"
    );
    until(&mut app, |a| a.entries[a.selected].session.is_some()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_agent_live_progress_renders_and_cleans_up_on_terminal_and_lagged() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    create(&mut app, &server.endpoint).await;

    let session_id = app.entries[0].id().to_owned();
    let session = app.entries[0].session.clone().unwrap();

    // 1. Feed synthetic SessionBus events for child agents and verify live inline lines + escaping.
    let bus = SessionBus::new(32);
    app.entries[0].session_events_rx = Some(bus.subscribe());

    bus.publish(SessionEvent::AgentRegistered {
        session_id: session_id.clone(),
        agent_id: "child-1".into(),
        name: "explore".into(),
        preset_name: None,
        interaction: AgentInteraction::SingleWork,
    });
    bus.publish(SessionEvent::OperationStateChanged {
        session_id: session_id.clone(),
        operation_id: "op-1".into(),
        target_agent_id: "child-1".into(),
        parent_operation_id: None,
        status: OperationStatus::Running,
    });
    bus.publish(SessionEvent::AgentProgress {
        session_id: session_id.clone(),
        agent_id: "child-1".into(),
        operation_id: "op-1".into(),
        progress: WorkProgress {
            work: WorkRef {
                conversation_id: session_id.clone().into(),
                turn_id: TurnId::new("op-1"),
            },
            invocation_id: InvocationId {
                turn_id: TurnId::new("op-1"),
                round_id: RoundId(1),
            },
            update: ProgressUpdate::Tool(ToolProgress {
                invocation_id: InvocationId {
                    turn_id: TurnId::new("op-1"),
                    round_id: RoundId(1),
                },
                call_block_id: causa::runtime::new_block_id(),
                tool_name: "search_text".into(),
                arguments_summary: r#"{"query":"needle\u001b[31m"}"#.into(),
                phase: ToolPhase::Running,
                status: None,
                operation_not_started: false,
                permission_decision: None,
            }),
        },
    });
    app.poll();

    assert_eq!(app.entries[0].child_progress.len(), 1);
    assert!(app.entries[0].is_animating());
    assert_eq!(app.entries[0].conversation_len(), 1);

    let view = screen(&app, 100, 30);
    assert!(view.contains("[explore]"), "{view}");
    assert!(view.contains("Running Search"), "{view}");
    assert!(!view.contains('\x1b'), "raw escape leaked: {view}");

    // Add 3 more child agents (4 total) -> conversation_len caps inline rows at 3 with (+1 more).
    for i in 2..=4 {
        let aid = format!("child-{i}");
        bus.publish(SessionEvent::AgentRegistered {
            session_id: session_id.clone(),
            agent_id: aid.clone(),
            name: format!("worker-{i}"),
            preset_name: None,
            interaction: AgentInteraction::SingleWork,
        });
        bus.publish(SessionEvent::OperationStateChanged {
            session_id: session_id.clone(),
            operation_id: format!("op-{i}"),
            target_agent_id: aid,
            parent_operation_id: None,
            status: OperationStatus::Running,
        });
    }
    app.poll();
    assert_eq!(app.entries[0].child_progress.len(), 4);
    assert_eq!(app.entries[0].conversation_len(), 3);
    let view4 = screen(&app, 100, 30);
    assert!(view4.contains("(+1 more)"), "{view4}");

    // Terminal OperationStateChanged removes child-1..4 cleanly.
    for i in 1..=4 {
        bus.publish(SessionEvent::OperationStateChanged {
            session_id: session_id.clone(),
            operation_id: format!("op-{i}"),
            target_agent_id: format!("child-{i}"),
            parent_operation_id: None,
            status: OperationStatus::Completed,
        });
    }
    app.poll();
    assert!(app.entries[0].child_progress.is_empty());
    assert!(!app.entries[0].is_animating());
    assert_eq!(app.entries[0].conversation_len(), 0);

    // 2. Lagged recovery prunes dead synthetic child and retains live spawned child via list_agents().
    let SpawnAgentOutcome::Background(spawn) = session
        .spawn_agent(SpawnAgentRequest {
            caller_agent_id: session_id.clone(),
            caller_operation_id: None,
            source_block_id: None,
            name: "live-child".into(),
            preset_name: None,
            role_prompt: None,
            prompt: "keep running".into(),
            narrowing: ChildNarrowingRequest::default(),
            interaction: AgentInteraction::Reusable,
            execution_mode: OperationExecutionMode::Background,
            on_parent_complete: OnParentComplete::Continue,
            timeout_secs: None,
            max_rounds: None,
            coalesce_key: None,
        })
        .await
        .unwrap()
    else {
        panic!("expected background spawn");
    };

    let tiny_bus = SessionBus::new(2);
    let lagged_rx = tiny_bus.subscribe();
    for i in 0..8 {
        tiny_bus.publish(SessionEvent::SessionLifecycleChanged {
            session_id: session_id.clone(),
            lifecycle: format!("tick-{i}"),
        });
    }
    app.entries[0]
        .child_progress
        .push(crate::app::ChildAgentLiveState {
            agent_id: "stale-child".into(),
            name: "stale".into(),
            operation_id: "stale-op".into(),
            status_label: "Running".into(),
            started_at: app.clock.now(),
        });
    app.entries[0].session_events_rx = Some(lagged_rx);
    app.poll();

    assert_eq!(app.entries[0].child_progress.len(), 1);
    assert_eq!(app.entries[0].child_progress[0].agent_id, spawn.agent_id);
    assert_eq!(app.entries[0].child_progress[0].name, "live-child");

    app.entries[0].session_events_rx = Some(session.subscribe_events());
    server.release.add_permits(1);
    until(&mut app, |a| a.entries[0].active_bg_count == 0).await;
    assert!(app.entries[0].child_progress.is_empty());
}
