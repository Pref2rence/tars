use super::support::{
    Server, advance_past_approval_window, app, create_with_definition, ctrl, fixture_definition,
    key, until,
};
use super::wire;
use crate::{
    app::{PendingClarification, PromptKind, state::PendingApproval},
    render,
    terminal::NotificationProtocol,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, style::Modifier};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tars_core::{
    application::{ClosePolicy, SpawnAgentOutcome, SpawnAgentRequest},
    definition::ChildNarrowingRequest,
    events::{AgentInteraction, OnParentComplete, OperationExecutionMode},
    permission::{
        ApprovalDecision, ApprovalOrigin, ApprovalSubject, ClarificationDecision,
        ClarificationOption, ClarificationQuestion, PermissionMode, WriteAction,
    },
    session::WorkRef,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Notify,
};

fn screen(app: &crate::app::App) -> String {
    screen_size(app, 100, 30)
}

fn screen_size(app: &crate::app::App, width: u16, height: u16) -> String {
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

fn backtab() -> Event {
    Event::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT))
}

fn sample_questions() -> Vec<ClarificationQuestion> {
    vec![
        ClarificationQuestion {
            id: "db".into(),
            question: "Which database should we configure?".into(),
            multi_select: false,
            allow_custom: true,
            options: vec![
                ClarificationOption {
                    label: "SQLite".into(),
                    description: Some("Embedded local file".into()),
                },
                ClarificationOption {
                    label: "Postgres".into(),
                    description: Some("Server database".into()),
                },
            ],
        },
        ClarificationQuestion {
            id: "features".into(),
            question: "Select optional modules to enable:".into(),
            multi_select: true,
            allow_custom: true,
            options: vec![
                ClarificationOption {
                    label: "Auth".into(),
                    description: None,
                },
                ClarificationOption {
                    label: "Metrics".into(),
                    description: None,
                },
                ClarificationOption {
                    label: "Docs".into(),
                    description: None,
                },
            ],
        },
    ]
}

#[tokio::test]
async fn ask_user_tui_single_multi_custom_navigation_and_end_to_end_reply() {
    let dir = tempfile::tempdir().unwrap();
    let ask_args = json!({
        "questions": [
            {
                "id": "db",
                "question": "Which database should we configure?",
                "multi_select": false,
                "allow_custom": true,
                "options": [
                    { "label": "SQLite", "description": "Embedded local file" },
                    { "label": "Postgres", "description": "Server database" }
                ]
            },
            {
                "id": "features",
                "question": "Select optional modules to enable:",
                "multi_select": true,
                "allow_custom": true,
                "options": [
                    { "label": "Auth" },
                    { "label": "Metrics" },
                    { "label": "Docs" }
                ]
            }
        ]
    });

    let responses = vec![
        wire::tool("openai-chat", "ask_user", ask_args, "call_ask_1"),
        wire::answer_with_text("openai-chat", "configured DuckDB with selected modules"),
    ];
    let fixture = wire::Fixture::with_responses("openai-chat", responses);

    let mut app = app(dir.path());
    let def = fixture_definition("openai-chat", &fixture.endpoint);
    create_with_definition(&mut app, def).await;

    app.entries[0].editor.insert_str("set up storage");
    app.event(key(KeyCode::Enter));

    until(&mut app, |a| {
        !a.entries[a.selected].clarification_queue.is_empty()
    })
    .await;

    // Transcript stays visible above the inline clarification card.
    let initial_view = screen(&app);
    assert!(initial_view.contains("set up storage"), "{initial_view}");
    assert!(initial_view.contains("Clarification"), "{initial_view}");
    assert!(initial_view.contains("[1/2]"), "{initial_view}");
    assert!(
        initial_view.contains("Which database should we configure?"),
        "{initial_view}"
    );
    assert!(initial_view.contains("SQLite"), "{initial_view}");
    assert!(initial_view.contains("Postgres"), "{initial_view}");
    assert!(initial_view.contains("Custom input…"), "{initial_view}");

    // Under 500ms guard: hint is dimmed and decision keys (1, Enter, Space) are ignored.
    assert!(app.is_approval_guarded());
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| render::draw(f, &app)).unwrap();
    let has_dim_hint = term
        .backend()
        .buffer()
        .content()
        .iter()
        .any(|c| c.modifier.contains(Modifier::DIM));
    assert!(has_dim_hint, "guarded clarification hint must be dimmed");

    app.event(key(KeyCode::Char('1')));
    app.event(key(KeyCode::Enter));
    assert_eq!(
        app.entries[0].clarification_queue[0].current_question, 0,
        "guard must ignore early 1/Enter"
    );

    // Advance past guard window and test custom editing + paste sanitization + Esc back.
    advance_past_approval_window(&mut app);
    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Down));
    assert_eq!(app.entries[0].clarification_queue[0].cursor, 2);
    app.event(key(KeyCode::Enter));
    assert!(app.entries[0].clarification_queue[0].custom_editing);

    let editing_view = screen(&app);
    assert!(editing_view.contains("> Custom:"), "{editing_view}");
    assert!(editing_view.contains("▏"), "{editing_view}");

    app.event(Event::Paste("Duck\x1b[31mDBx".into()));
    app.event(key(KeyCode::Backspace));
    assert_eq!(
        app.entries[0].clarification_queue[0].custom_draft,
        "Duck[31mDB"
    );

    // Esc leaves custom_editing back to options without cancelling the card.
    app.event(key(KeyCode::Esc));
    assert!(!app.entries[0].clarification_queue[0].custom_editing);
    assert_eq!(app.entries[0].clarification_queue.len(), 1);

    // Selecting '2' advances to question 2.
    app.event(key(KeyCode::Char('2')));
    assert_eq!(app.entries[0].clarification_queue[0].current_question, 1);

    // Step back with Left (and verify BackTab from Q2 also steps back after advancing again).
    app.event(key(KeyCode::Left));
    assert_eq!(app.entries[0].clarification_queue[0].current_question, 0);
    app.event(key(KeyCode::Char('1')));
    assert_eq!(app.entries[0].clarification_queue[0].current_question, 1);
    app.event(backtab());
    assert_eq!(app.entries[0].clarification_queue[0].current_question, 0);

    // Enter clean custom answer on Q1 (first verify blank Enter stays in edit mode).
    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Enter));
    app.event(key(KeyCode::Enter));
    assert!(app.entries[0].clarification_queue[0].custom_editing);
    assert!(
        app.entries[0].notice.contains("non-empty"),
        "{}",
        app.entries[0].notice
    );
    app.event(Event::Paste("DuckDB".into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(app.entries[0].clarification_queue[0].current_question, 1);

    // Question 2 (multi-select): Enter with no selection stays on Q2 with notice.
    app.event(key(KeyCode::Enter));
    assert_eq!(app.entries[0].clarification_queue[0].current_question, 1);
    assert!(
        app.entries[0].notice.contains("Select at least one"),
        "{}",
        app.entries[0].notice
    );

    // Toggle Auth via '1', move to Docs and toggle via Space, then add custom note and submit.
    app.event(key(KeyCode::Char('1')));
    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Char(' ')));
    let q2_view = screen(&app);
    assert!(q2_view.contains("[2/2]"), "{q2_view}");
    assert!(q2_view.contains("[✓]"), "{q2_view}");

    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Enter));
    assert!(app.entries[0].clarification_queue[0].custom_editing);
    for c in "Audit log".chars() {
        app.event(key(KeyCode::Char(c)));
    }
    app.event(key(KeyCode::Enter));

    until(&mut app, |a| a.entries[a.selected].execution == "Completed").await;
    assert!(app.entries[0].clarification_queue.is_empty());

    {
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let second_req = requests[1].to_string();
        assert!(second_req.contains("DuckDB"), "{second_req}");
        assert!(second_req.contains("Audit log"), "{second_req}");
        assert!(second_req.contains("Auth"), "{second_req}");
        assert!(second_req.contains("Docs"), "{second_req}");
    }

    let target = app.entries[0].session.as_ref().unwrap().target();
    app.host.close(&target, ClosePolicy::Save).await.unwrap();
}

#[tokio::test]
async fn clarification_and_approval_fifo_queue_size_gate_and_guard_rearm() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    let def = fixture_definition("openai-chat", &server.endpoint);
    create_with_definition(&mut app, def).await;

    let work = WorkRef {
        conversation_id: app.entries[0].id().into(),
        turn_id: causa::kernel::TurnId::new("t-fifo".to_owned()),
    };

    // 1. Push Approval 1 -> Clarification 2 -> Approval 3.
    let (ap1_tx, ap1_rx) = tokio::sync::oneshot::channel();
    let (cl2_tx, cl2_rx) = tokio::sync::oneshot::channel();
    let (ap3_tx, ap3_rx) = tokio::sync::oneshot::channel();

    app.entries[0]
        .approval_queue
        .push_back(PendingApproval::mock(
            "write_file".into(),
            PermissionMode::Ask,
            ApprovalSubject::FileWrite {
                path: "a.txt".into(),
                action: WriteAction::Created,
                diff: "+a\n".into(),
            },
            move |d| {
                let _ = ap1_tx.send(d);
            },
        ));
    let entry_id = app.entries[0].id().to_owned();
    app.entries[0]
        .clarification_queue
        .push_back(PendingClarification::mock_with_origin(
            sample_questions()[..1].to_vec(),
            ApprovalOrigin::new(entry_id.clone(), "main", "op-2"),
            work.clone(),
            move |d| {
                let _ = cl2_tx.send(d);
            },
        ));
    app.entries[0]
        .approval_queue
        .push_back(PendingApproval::mock(
            "write_file".into(),
            PermissionMode::Ask,
            ApprovalSubject::FileWrite {
                path: "b.txt".into(),
                action: WriteAction::Created,
                diff: "+b\n".into(),
            },
            move |d| {
                let _ = ap3_tx.send(d);
            },
        ));
    app.update_approval_guard();

    assert_eq!(
        app.entries[0].front_prompt_kind(),
        Some(PromptKind::Approval)
    );
    let view1 = screen(&app);
    assert!(
        view1.contains("write_file wants to create a.txt"),
        "{view1}"
    );
    assert!(view1.contains("2 more pending"), "{view1}");

    // Minimum size gate (< 30x19) blocks decision keys on clarification too.
    advance_past_approval_window(&mut app);
    app.event(key(KeyCode::Char('y')));
    assert_eq!(ap1_rx.await.unwrap(), ApprovalDecision::Allow);

    // Popping Approval 1 surfaces Clarification 2 and RE-ARMS the 500ms guard!
    assert_eq!(
        app.entries[0].front_prompt_kind(),
        Some(PromptKind::Clarification)
    );
    assert!(app.is_approval_guarded());
    app.event(key(KeyCode::Char('1')));
    assert_eq!(
        app.entries[0].clarification_queue.len(),
        1,
        "guard must block '1' right after approval pops"
    );

    // Test < 30x19 blocks decision keys & paste, while resize message renders.
    app.event(Event::Resize(29, 18));
    let small = screen_size(&app, 29, 18);
    assert!(small.contains("Resize to at least 30 x 19"), "{small}");
    advance_past_approval_window(&mut app);
    app.event(key(KeyCode::Char('1')));
    assert_eq!(app.entries[0].clarification_queue.len(), 1);

    app.event(Event::Resize(100, 30));
    assert!(app.is_approval_guarded());
    advance_past_approval_window(&mut app);

    let view2 = screen(&app);
    assert!(view2.contains("Clarification"), "{view2}");
    assert!(view2.contains("(+1 waiting)"), "{view2}");

    app.event(key(KeyCode::Char('2')));
    let cl2_decision = cl2_rx.await.unwrap();
    assert!(matches!(
        cl2_decision,
        ClarificationDecision::Answered { ref answers }
            if answers[0].selected_labels == vec!["Postgres".to_owned()]
    ));

    // Popping Clarification 2 surfaces Approval 3 and RE-ARMS the 500ms guard!
    assert_eq!(
        app.entries[0].front_prompt_kind(),
        Some(PromptKind::Approval)
    );
    assert!(app.is_approval_guarded());
    app.event(key(KeyCode::Char('y')));
    assert_eq!(
        app.entries[0].approval_queue.len(),
        1,
        "guard must block 'y' right after clarification pops"
    );
    advance_past_approval_window(&mut app);
    app.event(key(KeyCode::Char('y')));
    assert_eq!(ap3_rx.await.unwrap(), ApprovalDecision::Allow);
    assert_eq!(app.entries[0].front_prompt_kind(), None);

    // 2. Verify reverse order: Clarification pushed BEFORE Approval wins front slot.
    let (cl_first_tx, cl_first_rx) = tokio::sync::oneshot::channel();
    let (ap_second_tx, _ap_second_rx) = tokio::sync::oneshot::channel();
    app.entries[0]
        .clarification_queue
        .push_back(PendingClarification::mock_with_origin(
            sample_questions()[..1].to_vec(),
            ApprovalOrigin::new(entry_id, "main", "op-4"),
            work,
            move |d| {
                let _ = cl_first_tx.send(d);
            },
        ));
    app.entries[0]
        .approval_queue
        .push_back(PendingApproval::mock(
            "write_file".into(),
            PermissionMode::Ask,
            ApprovalSubject::FileWrite {
                path: "c.txt".into(),
                action: WriteAction::Created,
                diff: "+c\n".into(),
            },
            move |d| {
                let _ = ap_second_tx.send(d);
            },
        ));
    app.update_approval_guard();
    assert_eq!(
        app.entries[0].front_prompt_kind(),
        Some(PromptKind::Clarification)
    );
    app.event(key(KeyCode::Esc));
    assert!(matches!(
        cl_first_rx.await.unwrap(),
        ClarificationDecision::Cancelled { .. }
    ));
    assert_eq!(
        app.entries[0].front_prompt_kind(),
        Some(PromptKind::Approval)
    );
    app.entries[0].approval_queue.clear();

    let target = app.entries[0].session.as_ref().unwrap().target();
    app.host.close(&target, ClosePolicy::Save).await.unwrap();
}

#[tokio::test]
async fn child_agent_clarification_prefix_notification_and_scoped_esc_ctrl_c_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new().await;
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(120);
    app.view_height = 32;

    let captured: Arc<Mutex<Vec<(NotificationProtocol, String, String)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let sink_log = captured.clone();
    app.notification_sink = Some(Box::new(move |proto, title, body| {
        sink_log
            .lock()
            .unwrap()
            .push((proto, title.to_owned(), body.to_owned()));
        Ok(())
    }));
    app.event(Event::Paste("/notify osc777".into()));
    app.event(key(KeyCode::Enter));

    let def = fixture_definition("openai-chat", &server.endpoint);
    create_with_definition(&mut app, def).await;

    // Open `/status` panel so we verify `self_waiting` notice & ANSI escaping while obscured.
    app.event(key(KeyCode::F(1)));
    for ch in "status".chars() {
        app.event(key(KeyCode::Char(ch)));
    }
    app.event(key(KeyCode::Enter));
    assert!(app.panel.is_some());

    let (tx, rx) = tokio::sync::oneshot::channel();
    let replied = Arc::new(AtomicBool::new(false));
    let replied_flag = replied.clone();
    let child_work = WorkRef {
        conversation_id: "child-asker-1".into(),
        turn_id: causa::kernel::TurnId::new("t-child-ask".to_owned()),
    };
    app.entries[0]
        .clarification_queue
        .push_back(PendingClarification::mock_with_origin(
            sample_questions()[..1].to_vec(),
            ApprovalOrigin::new("child-asker-1", "evil\u{202e}\x1b[31mscout", "op-child"),
            child_work,
            move |decision| {
                replied_flag.store(true, Ordering::SeqCst);
                let _ = tx.send(decision);
            },
        ));
    app.poll();

    let status_view = screen(&app);
    assert!(
        status_view.contains(
            "[agent: evil\\u{202e}\\x1b[31mscout] ask_user is waiting for clarification · Esc to return"
        ),
        "{status_view}"
    );
    assert!(!status_view.contains('\x1b'));
    assert!(!status_view.contains('\u{202e}'));

    // Close `/status` to reveal the clarification card -> fires "Clarification needed" notification once.
    app.event(key(KeyCode::Esc));
    app.poll();
    {
        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 1, "{log:?}");
        assert_eq!(log[0].2, "Clarification needed");
    }
    let card_view = screen(&app);
    assert!(
        card_view.contains("[agent: evil\\u{202e}\\x1b[31mscout] Clarification"),
        "{card_view}"
    );
    assert!(!card_view.contains('\x1b'));
    assert!(!card_view.contains('\u{202e}'));

    // Esc cancels the mocked child clarification without setting quitting or touching main.
    app.event(key(KeyCode::Esc));
    assert!(replied.load(Ordering::SeqCst));
    assert!(matches!(
        rx.await.unwrap(),
        ClarificationDecision::Cancelled { .. }
    ));

    // Now test REAL multi-agent scenario:
    // Main is idle (`work.is_none()`), child A calls `ask_user` while child B is actively running.
    // Pressing Esc (and Ctrl-C in second round) cancels ONLY child A's clarification and leaves child B running!
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}/fixture");
    let release_child_b = Arc::new(Notify::new());
    let release_child_b_task = release_child_b.clone();
    let child_a_saw_cancelled = Arc::new(AtomicBool::new(false));
    let child_a_saw_cancelled_task = child_a_saw_cancelled.clone();

    let server_task = tokio::spawn(async move {
        let mut req_idx = 0usize;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            req_idx += 1;
            let release = release_child_b_task.clone();
            let saw_cancel = child_a_saw_cancelled_task.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&buf[..pos]);
                        let content_len = header
                            .lines()
                            .find_map(|line| {
                                let (name, val) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| val.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        while buf.len() < pos + 4 + content_len {
                            let m = socket.read(&mut chunk).await.unwrap_or(0);
                            if m == 0 {
                                break;
                            }
                            buf.extend_from_slice(&chunk[..m]);
                        }
                        break;
                    }
                }
                let req_str = String::from_utf8_lossy(&buf);
                let body = if req_str.contains("ASKER_PROMPT_TAG") && !req_str.contains("cancelled")
                {
                    wire::tool(
                        "openai-chat",
                        "ask_user",
                        json!({
                            "questions": [{
                                "question": "Pick option for child A?",
                                "options": [{"label": "Alpha"}, {"label": "Beta"}]
                            }]
                        }),
                        &format!("call_child_ask_{req_idx}"),
                    )
                } else if req_str.contains("ASKER_PROMPT_TAG") && req_str.contains("cancelled") {
                    saw_cancel.store(true, Ordering::SeqCst);
                    wire::answer_with_text("openai-chat", "child A handled cancellation")
                } else if req_str.contains("WORKER_PROMPT_TAG") {
                    release.notified().await;
                    wire::answer_with_text("openai-chat", "child B completed untouched")
                } else {
                    wire::answer_with_text("openai-chat", "main wakeup done")
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    let dir2 = tempfile::tempdir().unwrap();
    let mut app2 = app_with_custom_endpoint(dir2.path(), &endpoint).await;
    let root_id = app2.entries[0].id().to_owned();
    let session = app2.entries[0].session.clone().unwrap();

    // Main is idle (`work.is_none()`).
    assert!(app2.entries[0].work.is_none());

    // Spawn child B (long-running worker) and child A (asker).
    let SpawnAgentOutcome::Background(_) = session
        .spawn_agent(SpawnAgentRequest {
            caller_agent_id: root_id.clone(),
            caller_operation_id: None,
            source_block_id: None,
            name: "worker-b".into(),
            preset_name: None,
            role_prompt: None,
            prompt: "WORKER_PROMPT_TAG".into(),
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
        panic!("expected background child B");
    };
    let SpawnAgentOutcome::Background(_) = session
        .spawn_agent(SpawnAgentRequest {
            caller_agent_id: root_id,
            caller_operation_id: None,
            source_block_id: None,
            name: "asker-a".into(),
            preset_name: None,
            role_prompt: None,
            prompt: "ASKER_PROMPT_TAG".into(),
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
        panic!("expected background child A");
    };

    until(&mut app2, |a| !a.entries[0].clarification_queue.is_empty()).await;
    let multi_view = screen(&app2);
    assert!(
        multi_view.contains("[agent: asker-a] Clarification"),
        "{multi_view}"
    );
    assert_eq!(session.active_finite_background_tasks(), 2);

    // Press Ctrl-C on child A's clarification card: MUST cancel ONLY child A's clarification,
    // NEVER cancel child B, and NOT arm/trigger quit.
    app2.event(ctrl('c'));
    assert!(app2.entries[0].clarification_queue.is_empty());
    assert!(!app2.quitting);

    // Wait for child A to observe the cancelled tool result and finish, while child B stays active!
    until(&mut app2, |_| child_a_saw_cancelled.load(Ordering::SeqCst)).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        session.active_finite_background_tasks() >= 1,
        "child B must still be running after cancelling child A's clarification"
    );

    // Release child B and verify everything settles cleanly.
    release_child_b.notify_waiters();
    session.wait_settled().await.unwrap();
    let target2 = session.target();
    app2.host.close(&target2, ClosePolicy::Save).await.unwrap();

    let target1 = app.entries[0].session.as_ref().unwrap().target();
    app.host.close(&target1, ClosePolicy::Save).await.unwrap();
    drop(server_task);
}

async fn app_with_custom_endpoint(dir: &std::path::Path, endpoint: &str) -> crate::app::App {
    let mut app_inst = app(dir);
    let mut def = fixture_definition("openai-chat", endpoint);
    def.tools = Vec::new();
    create_with_definition(&mut app_inst, def).await;
    app_inst
}
