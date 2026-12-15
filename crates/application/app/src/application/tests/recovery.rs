use super::support::*;
use tars_execution::events::{AgentInteraction, OnParentComplete, OperationStatus, SessionEvent};
use tars_kernel::definition::ChildNarrowingRequest;

fn fail_at(stage_to_fail: CommitStage) -> FaultHook {
    Arc::new(move |stage| {
        if stage == stage_to_fail {
            FaultAction::Fail(std::io::Error::other("injected commit failure"))
        } else {
            FaultAction::Continue
        }
    })
}

fn child_request(id: &str) -> SpawnAgentRequest {
    SpawnAgentRequest {
        caller_agent_id: id.into(),
        caller_operation_id: None,
        source_block_id: Some(uuid::Uuid::now_v7().to_string()),
        name: "once".into(),
        preset_name: None,
        role_prompt: None,
        prompt: "one child run".into(),
        narrowing: ChildNarrowingRequest::default(),
        interaction: AgentInteraction::SingleWork,
        on_parent_complete: OnParentComplete::Continue,
        timeout_secs: None,
        max_rounds: None,
        coalesce_key: None,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn sc05_concurrent_sync_replay_releases_writer_and_cancel_leaves_original_running() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    normal_fixture(&host);
    let child_entered = Arc::new(Notify::new());
    let finish_child = Arc::new(Notify::new());
    let child_calls = Arc::new(AtomicUsize::new(0));
    let gateway = Arc::new(Gateway {
        calls: child_calls.clone(),
        entered: Some(child_entered.clone()),
        release: Some(finish_child.clone()),
        panic: false,
    });
    host.set_test_agent_gateway(Some(Arc::new(move |_, _| Some(gateway.clone()))));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let target = session.target();
    let id = target.conversation_id().as_str();
    let admission = child_request(id);
    let gate = Gate::new();
    session.set_writer_fault_hook(Some(gate.hook(CommitStage::Reply)));
    let original = tokio::spawn({
        let session = session.clone();
        let admission = admission.clone();
        async move { session.spawn_agent(admission).await }
    });
    gate.entered().await;

    let coord = session.entry.coordinator.get().unwrap();
    let replay_cancel = causa::kernel::CancellationToken::new();
    let replay = tokio::spawn({
        let coord = coord.clone();
        let admission = admission.clone();
        let replay_cancel = replay_cancel.clone();
        async move {
            coord
                .spawn_agent_with_cancel(admission, replay_cancel)
                .await
        }
    });
    // Both calls have passed their first dedup check while the original holds
    // the gate. On this runtime it registers the operation before the queued
    // replay resumes and reaches the second dedup check.
    let replay_queued = tokio::time::timeout(Duration::from_secs(5), async {
        while coord.pending_spawn_reservations_for_test(id) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    replay_queued.expect("replay did not reach the writer gate");

    // Cancelling the queued replay waiter while admission is gated leaves the original running
    // and never poisons the writer or duplicates the operation.
    replay_cancel.cancel();
    assert!(matches!(
        replay.await.unwrap(),
        Err(CoordinatorError::Cancelled)
    ));
    gate.release();
    let original_rec = original.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(5), child_entered.notified())
        .await
        .expect("cancelled replay blocked the original's writer");

    finish_child.notify_one();
    let original_out = session
        .wait_agent_operation(&original_rec.operation_id)
        .await
        .unwrap();
    let replayed = session.spawn_agent(admission).await.unwrap();
    assert!(replayed.replayed);
    assert_eq!(original_out.status, OperationStatus::Completed);
    assert_eq!(replayed.operation_id, original_out.operation_id);
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();
    assert_eq!(child_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        host.inner
            .store
            .as_ref()
            .unwrap()
            .list_operations(id)
            .unwrap()
            .len(),
        1
    );
    host.close(&target, ClosePolicy::Save).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc06_root_retries_prewrite_and_lost_reply_with_one_model_call_and_one_commit() {
    for (stage, disk_revision_while_blocked) in [(CommitStage::Write, 1), (CommitStage::Reply, 2)] {
        let dir = tempfile::tempdir().unwrap();
        let host = SessionHost::new(Some(dir.path().into()));
        let calls = normal_fixture(&host);
        let session = host
            .create(PreparedCreate::persistent(definition(), Context::new()))
            .await
            .unwrap();
        let target = session.target();
        let id = target.conversation_id().as_str();
        let store = host.inner.store.as_ref().unwrap();
        session.set_writer_fault_hook(Some(fail_at(stage)));
        let work = session.submit(request("one recovery turn")).unwrap();
        finished(&session, &work.work).await;
        assert!(matches!(
            session.wait_saved().await,
            Err(ApplicationError::SaveBlocked(_))
        ));
        let pending = session.pending_commit_id().unwrap();
        let disk = store.read_saved(id).unwrap().unwrap();
        assert_eq!(disk.revision, disk_revision_while_blocked);
        assert_eq!(disk.last_commit_id == pending, stage == CommitStage::Reply);

        session.set_writer_fault_hook(None);
        assert!(matches!(
            session.retry_save().await.unwrap(),
            SaveStatus::Saved { revision: 2, .. }
        ));
        let saved = store.read_saved(id).unwrap().unwrap();
        assert_eq!(saved.last_commit_id, pending);
        assert_eq!(
            saved.context.blocks(),
            session.read_materials().unwrap().context.blocks()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.metrics().writes, 2);
        host.close(&target, ClosePolicy::Save).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc06_panicking_blocking_writer_retains_unknown_commit_and_never_reports_saved() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    let calls = normal_fixture(&host);
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let target = session.target();
    let store = host.inner.store.as_ref().unwrap();
    session.set_writer_fault_hook(Some(Arc::new(|stage| {
        assert_ne!(
            stage,
            CommitStage::Reply,
            "injected blocking task panic after COMMIT"
        );
        FaultAction::Continue
    })));
    let work = session.submit(request("reply did not return")).unwrap();
    finished(&session, &work.work).await;
    let error = session.wait_saved().await.unwrap_err();
    let commit_id = session.pending_commit_id().unwrap();
    assert!(matches!(error,
        ApplicationError::SaveBlocked(error)
            if matches!(&*error, StoreError::CommitOutcomeUnknown { commit_id: found, .. }
                if *found == commit_id)));
    let disk = store
        .read_saved(target.conversation_id().as_str())
        .unwrap()
        .unwrap();
    assert_eq!(disk.last_commit_id, commit_id);
    assert_eq!(disk.revision, 2);

    assert!(matches!(
        session.retry_save().await,
        Err(ApplicationError::SaveBlocked(_))
    ));
    assert!(matches!(session.status().save,
        SaveStatus::SaveBlocked { commit_id: unchanged, .. } if unchanged == commit_id));
    assert!(matches!(
        host.close(&target, ClosePolicy::Save).await,
        Err(ApplicationError::SaveBlocked(_))
    ));
    let discarded = host
        .close(&target, ClosePolicy::DiscardLocal)
        .await
        .unwrap();
    assert!(matches!(
        discarded.pending_commit,
        Some(CommitDisposition::Unresolved { .. })
    ));
    assert!(discarded.discarded_unconfirmed);
    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    assert_eq!(
        reopened.read_materials().unwrap().context.blocks(),
        disk.context.blocks()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc05_conflicting_revision_keeps_original_commit_and_newer_disk_record() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    let calls = normal_fixture(&host);
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let target = session.target();
    let id = target.conversation_id().as_str();
    let store = host.inner.store.as_ref().unwrap();
    session.set_writer_fault_hook(Some(fail_at(CommitStage::Write)));
    let work = session.submit(request("blocked original")).unwrap();
    finished(&session, &work.work).await;
    session.wait_saved().await.unwrap_err();
    let blocked_id = session.pending_commit_id().unwrap();

    // Simulate another writer which bypassed the advisory lock.
    let conn = rusqlite::Connection::open(dir.path().join("tars.db")).unwrap();
    let newer_id = uuid::Uuid::now_v7().to_string();
    conn.execute(
        "UPDATE sessions SET revision = 2, last_commit_id = ?1, title = 'newer title'
                  WHERE session_id = ?2",
        [&newer_id, id],
    )
    .unwrap();
    let newer = store.read_saved(id).unwrap().unwrap();
    session.set_writer_fault_hook(None);
    assert!(matches!(session.retry_save().await,
        Err(ApplicationError::SaveBlocked(error))
        if matches!(&*error, StoreError::Conflict { expected: Some(1), actual: Some(2) })));
    assert_eq!(session.pending_commit_id().unwrap(), blocked_id);
    assert_eq!(store.read_saved(id).unwrap().unwrap(), newer);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    host.close(&target, ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc05_lost_admission_reply_confirms_same_child_and_source_replay_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    normal_fixture(&host);
    let child_calls = Arc::new(AtomicUsize::new(0));
    let child_gateway = Arc::new(Gateway {
        calls: child_calls.clone(),
        entered: None,
        release: None,
        panic: false,
    });
    host.set_test_agent_gateway(Some(Arc::new(move |_, _| Some(child_gateway.clone()))));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let target = session.target();
    let id = target.conversation_id().as_str();
    let store = host.inner.store.as_ref().unwrap();
    let lost_reply = AtomicUsize::new(0);
    session.set_writer_fault_hook(Some(Arc::new(move |stage| {
        if stage == CommitStage::Reply && lost_reply.fetch_add(1, Ordering::SeqCst) == 0 {
            FaultAction::Fail(std::io::Error::other("lost admission acknowledgement"))
        } else {
            FaultAction::Continue
        }
    })));
    let admission = child_request(id);
    let first_rec = session.spawn_agent(admission.clone()).await.unwrap();
    let result = session
        .wait_agent_operation(&first_rec.operation_id)
        .await
        .unwrap();
    let replay = session.spawn_agent(admission).await.unwrap();
    assert!(replay.replayed);
    assert_eq!(result.operation_id, replay.operation_id);
    assert_eq!(result.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(store.list_child_agents(id).unwrap().len(), 1);
    assert_eq!(store.list_operations(id).unwrap().len(), 1);
    assert_eq!(child_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        session.wait_saved().await.unwrap(),
        SaveStatus::Saved { revision: 4, .. }
    ));
    host.close(&target, ClosePolicy::Save).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc06_unconfirmed_admission_stays_blocked_then_settles_without_executing() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    normal_fixture(&host);
    let child_calls = Arc::new(AtomicUsize::new(0));
    let child_gateway = Arc::new(Gateway {
        calls: child_calls.clone(),
        entered: None,
        release: None,
        panic: false,
    });
    host.set_test_agent_gateway(Some(Arc::new(move |_, _| Some(child_gateway.clone()))));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let target = session.target();
    let id = target.conversation_id().as_str();
    let store = host.inner.store.as_ref().unwrap();
    let mut events = session.subscribe_events();
    let admission = child_request(id);
    session.set_writer_fault_hook(Some(fail_at(CommitStage::Confirm)));
    assert!(matches!(
        session.spawn_agent(admission.clone()).await,
        Err(CoordinatorError::Application(
            ApplicationError::SaveBlocked(_)
        ))
    ));
    let commit_id = store.read_saved(id).unwrap().unwrap().last_commit_id;
    let pending = store.list_operations(id).unwrap().pop().unwrap();
    assert_eq!(pending.status, OperationStatus::Creating);
    assert!(matches!(
        session.retry_save().await,
        Err(ApplicationError::SaveBlocked(_))
    ));
    assert!(matches!(session.status().save, SaveStatus::SaveBlocked {
        commit_id: blocked, error, ..
    } if blocked == commit_id && matches!(&*error, StoreError::CommitOutcomeUnknown { .. })));

    session.set_writer_fault_hook(None);
    assert!(matches!(
        session.retry_save().await.unwrap(),
        SaveStatus::Saved { revision: 2, .. }
    ));
    let settled = store.list_operations(id).unwrap().pop().unwrap();
    assert_eq!(settled.operation_id, pending.operation_id);
    assert_eq!(settled.status, OperationStatus::Interrupted);
    assert!(matches!(&*events.try_recv().unwrap(),
        SessionEvent::AgentRegistered { agent_id, .. } if *agent_id == pending.target_agent_id));
    assert!(matches!(&*events.try_recv().unwrap(),
        SessionEvent::OperationStateChanged { operation_id, status: OperationStatus::Interrupted, .. }
        if *operation_id == pending.operation_id));
    let replayed = session.spawn_agent(admission).await.unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.operation_id, pending.operation_id);
    assert_eq!(replayed.status, OperationStatus::Interrupted);
    assert_eq!(child_calls.load(Ordering::SeqCst), 0);
    assert_eq!(store.list_child_agents(id).unwrap().len(), 1);
    host.close(&target, ClosePolicy::Save).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc07_close_joins_settlement_registered_after_its_initial_coordinator_wait() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    normal_fixture(&host);
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let before_finish = Arc::new(Notify::new());
    let continue_close = Arc::new(Notify::new());
    *session.entry.after_coordinator_shutdown.lock().unwrap() =
        Some((before_finish.clone(), continue_close.clone()));
    let close = {
        let host = host.clone();
        let target = session.target();
        tokio::spawn(async move { host.close(&target, ClosePolicy::Save).await })
    };
    tokio::time::timeout(Duration::from_secs(5), before_finish.notified())
        .await
        .unwrap();

    let allow_settlement = Arc::new(Notify::new());
    let task = tokio::spawn({
        let release = allow_settlement.clone();
        let writer_gate = session.entry.writer_gate.clone();
        async move {
            release.notified().await;
            let _writer_guard = writer_gate.lock().await;
        }
    });
    let coord = session.entry.coordinator.get().unwrap();
    {
        let _writer_guard = session.entry.writer_gate.lock().await;
        coord.track_test_shutdown_task(task);
    }
    continue_close.notify_one();
    until(|| !coord.shutdown_has_tasks_to_join()).await;
    assert!(!close.is_finished());

    allow_settlement.notify_one();
    let outcome = tokio::time::timeout(Duration::from_secs(5), close)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        outcome.save,
        SaveStatus::Saved { revision: 1, .. }
    ));
}
