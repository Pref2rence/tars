use super::*;
use crate::events::InboxEvent;

#[derive(Clone, Copy, Debug)]
enum SaveOrder {
    Normal,
    RootFirst,
    ChildFirst,
}

fn held_step(text: &str) -> (ScriptedStep, Arc<Notify>, Arc<Notify>) {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let step = ScriptedStep {
        entered: Some(entered.clone()),
        release: Some(release.clone()),
        ..ScriptedStep::text(text)
    };
    (step, entered, release)
}

async fn entered(notify: &Notify) {
    tokio::time::timeout(Duration::from_secs(5), notify.notified())
        .await
        .expect("model did not reach its pause point");
}

fn pending_events(host: &SessionHost, root: &str) -> Vec<InboxEvent> {
    host.inner
        .store
        .as_ref()
        .unwrap()
        .list_pending_inbox_events(root, root)
        .unwrap()
}

fn fail_writes(count: usize) -> FaultHook {
    let writes = AtomicUsize::new(0);
    Arc::new(move |stage| {
        if stage == CommitStage::Write && writes.fetch_add(1, Ordering::SeqCst) < count {
            FaultAction::Fail(std::io::Error::other("injected recovery write failure"))
        } else {
            FaultAction::Continue
        }
    })
}

async fn assert_save_blocked(session: &ManagedSession) {
    until(|| matches!(session.status().save, SaveStatus::SaveBlocked { .. })).await;
}

fn notification_blocks(gateway: &ScriptedGateway) -> Vec<(BlockId, String)> {
    gateway
        .captured_requests
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .iter()
        .filter(|block| block.meta().source.as_deref() == Some(TASK_NOTIFICATION_SOURCE))
        .map(|block| (block.id(), extract_block_text(block)))
        .collect()
}

fn assert_model_events(
    notifications: &[(BlockId, String)],
    events: &[InboxEvent],
    scenario: impl std::fmt::Debug,
) {
    let text = notifications
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        text.matches("<task-notification ").count(),
        events.len(),
        "{scenario:?}: actual model notification text was {text:?}",
    );
    for event in events {
        let id_attribute = match event.source_kind {
            EventSourceKind::AgentOperation => "operation_id",
            EventSourceKind::BackgroundCommand => "command_id",
            other => panic!("unexpected notification source {other}"),
        };
        let header = format!(
            "<task-notification source=\"{}\" id=\"{}\" {id_attribute}=\"{}\"",
            event.source_kind, event.event_id, event.source_id,
        );
        assert_eq!(
            text.matches(&header).count(),
            1,
            "{scenario:?}: missing or repeated {header:?} in model notification text {text:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc02_normal_child_delivery_matches_retry_paths() {
    child_delivery(SaveOrder::Normal).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc01_root_first_retry_delivers_to_parent_in_the_open_instance() {
    child_delivery(SaveOrder::RootFirst).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc02_child_first_retry_delivers_to_parent_in_the_open_instance() {
    child_delivery(SaveOrder::ChildFirst).await;
}

async fn child_delivery(order: SaveOrder) {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    let (root_step, root_entered, root_release) = held_step("initial parent result");
    let (child_step, child_entered, child_release) = held_step("completed child result");
    let (delivery_step, delivery_entered, delivery_release) = held_step("parent saw child result");
    let main = ScriptedGateway::new(vec![root_step, delivery_step], "parent follow-up");
    let child = ScriptedGateway::new(vec![child_step], "unexpected extra child run");
    host.set_test_gateway(Some(main.clone()));
    host.set_test_agent_gateway(Some(Arc::new({
        let child = child.clone();
        move |_, _| Some(child.clone())
    })));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.set_coordinator_config(CoordinatorConfig {
        max_auto_wakeups: 0,
        ..CoordinatorConfig::default()
    });
    let root = entry_id(&session);
    let initial = session.submit(request("initial parent work")).unwrap();
    entered(&root_entered).await;
    let SpawnAgentOutcome::Background(operation) = session
        .spawn_agent(spawn_req(&root, "child", "child work"))
        .await
        .unwrap()
    else {
        panic!("expected background operation");
    };
    entered(&child_entered).await;

    let store = host.inner.store.as_ref().unwrap();
    let admitted_revision = store.read_saved(&root).unwrap().unwrap().revision;
    match order {
        SaveOrder::Normal => {
            root_release.notify_one();
            finished(&session, &initial.work).await;
            session.wait_saved().await.unwrap();
            child_release.notify_one();
        }
        SaveOrder::RootFirst => {
            session.set_writer_fault_hook(Some(fail_writes(1)));
            root_release.notify_one();
            finished(&session, &initial.work).await;
            assert_save_blocked(&session).await;
            assert!(session.pending_commit_id().is_some());
            child_release.notify_one();
        }
        SaveOrder::ChildFirst => {
            session.set_writer_fault_hook(Some(fail_writes(1)));
            child_release.notify_one();
            assert_save_blocked(&session).await;
            assert!(session.pending_commit_id().is_none());
            root_release.notify_one();
            finished(&session, &initial.work).await;
            until(|| session.pending_commit_id().is_some()).await;
        }
    }
    until(|| session.active_finite_background_tasks() == 0).await;

    if !matches!(order, SaveOrder::Normal) {
        assert!(pending_events(&host, &root).is_empty());
        assert_save_blocked(&session).await;
        session.set_writer_fault_hook(None);
        assert!(matches!(
            session.retry_save().await.unwrap(),
            SaveStatus::Saved { .. }
        ));
    }

    // SC07: one root snapshot and one child outbox, regardless of commit order.
    let saved = store.read_saved(&root).unwrap().unwrap();
    assert_eq!(saved.revision, admitted_revision + 2);
    assert!(
        matches!(session.status().save, SaveStatus::Saved { revision, .. } if revision == saved.revision)
    );
    assert_eq!(
        saved.context.blocks(),
        session.read_materials().unwrap().context.blocks()
    );
    let operations = store.list_operations(&root).unwrap();
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].operation_id, operation.operation_id);
    assert_eq!(operations[0].status, OperationStatus::Completed);
    assert_eq!(
        operations[0].result_text.as_deref(),
        Some("completed child result")
    );
    let expected = pending_events(&host, &root);
    assert_eq!(expected.len(), 1, "{order:?}");
    assert_eq!(expected[0].source_id, operation.operation_id);
    assert_eq!(expected[0].source_kind, EventSourceKind::AgentOperation);
    assert!(notification_blocks(&main).is_empty());

    let delivery = session.submit(request("deliver child result")).unwrap();
    entered(&delivery_entered).await;
    let notifications = notification_blocks(&main);
    let event_ids = pending_events(&host, &root)
        .into_iter()
        .map(|event| event.event_id)
        .collect::<Vec<_>>();
    delivery_release.notify_one();
    assert_model_events(&notifications, &expected, order);
    assert_eq!(event_ids, [expected[0].event_id]);
    finished(&session, &delivery.work).await;
    session.wait_saved().await.unwrap();
    assert!(pending_events(&host, &root).is_empty());

    let continued = session.submit(request("continue again")).unwrap();
    finished(&session, &continued.work).await;
    session.wait_saved().await.unwrap();
    assert_no_new_notifications(&main, &notifications);

    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();
    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    let recontinued = reopened.submit(request("continue after reopen")).unwrap();
    finished(&reopened, &recontinued.work).await;
    reopened.wait_saved().await.unwrap();
    assert_no_new_notifications(&main, &notifications);
    assert!(pending_events(&host, &root).is_empty());
    assert_eq!(main.calls.load(Ordering::SeqCst), 4);
    assert_eq!(child.calls.load(Ordering::SeqCst), 1);
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

fn assert_no_new_notifications(gateway: &ScriptedGateway, delivered: &[(BlockId, String)]) {
    let next = notification_blocks(gateway);
    for notification in &next {
        assert!(
            delivered.contains(notification),
            "unexpected new notification block in model request: {notification:?}"
        );
    }
    for previous in delivered {
        assert!(next.iter().filter(|block| *block == previous).count() <= 1);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc03_repeated_shell_and_child_outbox_retries_deliver_each_event_once() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let host = SessionHost::new(Some(dir.path().join("store")));
    let (child_step, child_entered, child_release) = held_step("child finished once");
    let (delivery_step, delivery_entered, delivery_release) = held_step("saw both events");
    let child = ScriptedGateway::new(vec![child_step], "unexpected extra child run");
    let gateway = ScriptedGateway::new(
        vec![
            ScriptedStep::tool(
                "run_command",
                serde_json::json!({
                    "command": "echo ran >> executions; while [ ! -f release ]; do sleep 0.02; done; echo shell-result",
                    "background": true,
                }),
            ),
            ScriptedStep::text("shell started"),
            delivery_step,
        ],
        "parent follow-up",
    );
    host.set_test_gateway(Some(gateway.clone()));
    host.set_test_agent_gateway(Some(Arc::new({
        let child = child.clone();
        move |_, _| Some(child.clone())
    })));
    let def = SessionDefinition {
        workspace_root: Some(workspace.clone()),
        tools: vec![WorkspaceTool::RunCommand],
        permission_mode: Some(PermissionMode::WorkspaceAccess),
        max_model_rounds: Some(3),
        max_tool_calls: Some(1),
        ..definition()
    };
    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    session.set_coordinator_config(CoordinatorConfig {
        max_auto_wakeups: 0,
        ..CoordinatorConfig::default()
    });
    let root = entry_id(&session);
    let shell_work = session.submit(request("start background shell")).unwrap();
    finished(&session, &shell_work.work).await;
    session.wait_saved().await.unwrap();
    let shell = session.list_background_shells().unwrap();
    assert_eq!(shell.len(), 1);
    let command_id = &shell[0].id;

    let SpawnAgentOutcome::Background(operation) = session
        .spawn_agent(spawn_req(&root, "child", "child work"))
        .await
        .unwrap()
    else {
        panic!("expected background operation");
    };
    entered(&child_entered).await;

    // The command's outbox blocks the writer, then the child queues behind it.
    session.set_writer_fault_hook(Some(fail_writes(2)));
    std::fs::write(workspace.join("release"), "").unwrap();
    assert_save_blocked(&session).await;
    child_release.notify_one();
    until(|| session.active_finite_background_tasks() == 0).await;
    assert!(matches!(
        session.retry_save().await,
        Err(ApplicationError::SaveBlocked(_))
    ));
    assert!(pending_events(&host, &root).is_empty());

    // Let the command commit, but fail the child's first actual write and two retries.
    let writes = AtomicUsize::new(0);
    session.set_writer_fault_hook(Some(Arc::new(move |stage| {
        if stage == CommitStage::Write && (1..=3).contains(&writes.fetch_add(1, Ordering::SeqCst)) {
            FaultAction::Fail(std::io::Error::other("injected child outbox write failure"))
        } else {
            FaultAction::Continue
        }
    })));
    for _ in 0..3 {
        assert!(matches!(
            session.retry_save().await,
            Err(ApplicationError::SaveBlocked(_))
        ));
        let durable = pending_events(&host, &root);
        assert_eq!(durable.len(), 1);
        assert_eq!(&durable[0].source_id, command_id);
        assert_eq!(durable[0].source_kind, EventSourceKind::BackgroundCommand);
    }

    session.set_writer_fault_hook(None);
    for _ in 0..2 {
        assert!(matches!(
            session.retry_save().await.unwrap(),
            SaveStatus::Saved { .. }
        ));
    }
    let expected = pending_events(&host, &root);
    assert_eq!(expected.len(), 2);
    assert_ne!(expected[0].event_id, expected[1].event_id);
    assert_eq!(
        session.agent_snapshot(&root).unwrap().pending_inbox_count,
        2
    );
    assert!(expected.iter().any(|event| {
        event.source_kind == EventSourceKind::AgentOperation
            && event.source_id == operation.operation_id
    }));
    assert_eq!(gateway.calls.load(Ordering::SeqCst), 2);

    let delivery = session
        .submit(request("deliver both notifications"))
        .unwrap();
    entered(&delivery_entered).await;
    let notifications = notification_blocks(&gateway);
    delivery_release.notify_one();
    assert_model_events(&notifications, &expected, "shell and child retries");
    finished(&session, &delivery.work).await;
    session.wait_saved().await.unwrap();
    assert!(pending_events(&host, &root).is_empty());
    assert_eq!(
        session.agent_snapshot(&root).unwrap().pending_inbox_count,
        0
    );

    let continued = session.submit(request("continue after both")).unwrap();
    finished(&session, &continued.work).await;
    session.wait_saved().await.unwrap();
    assert_no_new_notifications(&gateway, &notifications);
    assert_eq!(gateway.calls.load(Ordering::SeqCst), 4);
    assert_eq!(child.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read_to_string(workspace.join("executions")).unwrap(),
        "ran\n"
    );
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc04_cancel_during_write_suppresses_retry_but_allowed_event_uses_wake_budget() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    let (child_step, child_entered, child_release) = held_step("completed as cancellation raced");
    let (auto_step, auto_entered, auto_release) = held_step("parent woke for allowed result");
    let child = ScriptedGateway::new(vec![child_step], "subsequent child completed");
    let main = ScriptedGateway::new(vec![auto_step], "unexpected extra parent wake");
    host.set_test_gateway(Some(main.clone()));
    host.set_test_agent_gateway(Some(Arc::new({
        let child = child.clone();
        move |_, _| Some(child.clone())
    })));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.set_coordinator_config(CoordinatorConfig {
        max_auto_wakeups: 1,
        ..CoordinatorConfig::default()
    });
    let root = entry_id(&session);
    let SpawnAgentOutcome::Background(cancelled) = session
        .spawn_agent(spawn_req(&root, "cancel-during-write", "child work"))
        .await
        .unwrap()
    else {
        panic!("expected background operation");
    };
    entered(&child_entered).await;

    let gate = Gate::new();
    let pause = gate.hook(CommitStage::Write);
    let fail = fail_writes(1);
    session.set_writer_fault_hook(Some(Arc::new(move |stage| {
        let _ = pause(stage);
        fail(stage)
    })));
    child_release.notify_one();
    gate.entered().await;
    session.cancel_all_active();
    gate.release();
    assert_save_blocked(&session).await;
    until(|| session.active_finite_background_tasks() == 0).await;

    session.set_writer_fault_hook(None);
    assert!(matches!(
        session.retry_save().await.unwrap(),
        SaveStatus::Saved { .. }
    ));
    tokio::time::timeout(Duration::from_secs(5), session.wait_settled())
        .await
        .expect("suppressed notification must leave the session settled")
        .unwrap();
    assert_eq!(main.calls.load(Ordering::SeqCst), 0);
    until(|| {
        pending_events(&host, &root).iter().any(|event| {
            event.source_id == cancelled.operation_id
                && event.wake_policy == WakePolicy::SuppressWake
        })
    })
    .await;
    let suppressed = pending_events(&host, &root);
    assert_eq!(suppressed.len(), 1);
    assert_eq!(suppressed[0].source_id, cancelled.operation_id);
    assert_eq!(suppressed[0].wake_policy, WakePolicy::SuppressWake);

    // An independent result can use the wake budget after a failed outbox write.
    let (allowed_step, allowed_entered, allowed_release) = held_step("allow this wake");
    child.steps.lock().unwrap().push_back(allowed_step);
    let SpawnAgentOutcome::Background(allowed) = session
        .spawn_agent(spawn_req(&root, "allowed", "child work"))
        .await
        .unwrap()
    else {
        panic!("expected background operation");
    };
    entered(&allowed_entered).await;
    session.set_writer_fault_hook(Some(fail_writes(1)));
    allowed_release.notify_one();
    assert_save_blocked(&session).await;
    until(|| session.active_finite_background_tasks() == 0).await;
    session.set_writer_fault_hook(None);
    session.retry_save().await.unwrap();

    entered(&auto_entered).await;
    let expected = pending_events(&host, &root);
    let captured = notification_blocks(&main);
    auto_release.notify_one();
    assert_eq!(expected.len(), 2);
    assert!(expected.iter().any(|event| {
        event.source_id == allowed.operation_id && event.wake_policy == WakePolicy::WakeIfIdle
    }));
    assert_model_events(&captured, &expected, "allowed wake after cancellation");
    session.wait_settled().await.unwrap();
    assert!(pending_events(&host, &root).is_empty());

    let mut events = session.subscribe_events();
    session
        .spawn_agent(spawn_req(&root, "over-budget", "another child"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                &*events.recv().await.unwrap(),
                SessionEvent::AutoWakeupLimitReached {
                    max_auto_wakeups: 1,
                    ..
                }
            ) {
                break;
            }
        }
    })
    .await
    .expect("second eligible notification must hit the wake budget");
    assert_eq!(main.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        pending_events(&host, &root)[0].wake_policy,
        WakePolicy::DeliverOnNextTurn
    );
    assert_eq!(child.calls.load(Ordering::SeqCst), 3);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc04_close_during_outbox_write_keeps_event_for_explicit_work_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    let main = ScriptedGateway::simple("parent continued");
    let (child_step, child_entered, child_release) = held_step("child finished during close");
    let child = ScriptedGateway::new(vec![child_step], "unexpected reopened child work");
    host.set_test_gateway(Some(main.clone()));
    host.set_test_agent_gateway(Some(Arc::new({
        let child = child.clone();
        move |_, _| Some(child.clone())
    })));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let root = entry_id(&session);
    let SpawnAgentOutcome::Background(operation) = session
        .spawn_agent(spawn_req(&root, "closing-child", "child work"))
        .await
        .unwrap()
    else {
        panic!("expected background operation");
    };
    entered(&child_entered).await;
    let gate = Gate::new();
    session.set_writer_fault_hook(Some(gate.hook(CommitStage::Write)));
    child_release.notify_one();
    gate.entered().await;

    let target = session.target();
    let close = tokio::spawn({
        let host = host.clone();
        let target = target.clone();
        async move { host.close(&target, ClosePolicy::Save).await }
    });
    let closing = tokio::time::timeout(Duration::from_secs(5), async {
        while session.status().lifecycle != Lifecycle::Closing {
            tokio::task::yield_now().await;
        }
    })
    .await;
    gate.release();
    closing.expect("close did not start while the outbox write was paused");
    tokio::time::timeout(Duration::from_secs(5), close)
        .await
        .expect("close did not finish")
        .unwrap()
        .unwrap();

    let expected = pending_events(&host, &root);
    assert_eq!(expected.len(), 1);
    assert_eq!(expected[0].source_id, operation.operation_id);
    assert_eq!(expected[0].wake_policy, WakePolicy::SuppressWake);
    assert_eq!(main.calls.load(Ordering::SeqCst), 0);

    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    reopened.wait_settled().await.unwrap();
    assert_eq!(main.calls.load(Ordering::SeqCst), 0);
    assert_eq!(child.calls.load(Ordering::SeqCst), 1);
    assert_eq!(pending_events(&host, &root).len(), 1);

    let explicit = reopened
        .submit(request("explicit turn after reopen"))
        .unwrap();
    finished(&reopened, &explicit.work).await;
    reopened.wait_saved().await.unwrap();
    assert_model_events(&notification_blocks(&main), &expected, "close during write");
    assert!(pending_events(&host, &root).is_empty());
    assert_eq!(main.calls.load(Ordering::SeqCst), 1);

    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}
