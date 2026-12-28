//! Active session capacity, storage blocking concurrency, and multi-agent quota / Arc-cycle tests.

use crate::application::coordinator::{
    CoordinatorError, CoordinatorSettings, MessageAgentRequest, SpawnAgentRequest,
};
use crate::application::{
    ApplicationError, ClosePolicy, Entry, HostOptions, PreparedCreate, SaveStatus, SessionHost,
};
use crate::assembly::SessionDefinitionRuntimeExt;
use async_trait::async_trait;
use causa::kernel::{
    CallControl, Context, ModelGateway, ModelInvokeError, ModelInvokeErrorKind, ModelItem,
    ModelOutput, ModelRequest, ModelResponse, ModelStopReason,
};
use causa::runtime::{ToolExecutor, TurnRunner};
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tars_execution::events::{AgentInteraction, OnParentComplete, OperationStatus};
use tars_execution::session::TurnEngine;
use tars_kernel::definition::{ChildNarrowingRequest, CredentialRef, Provider, SessionDefinition};
use tokio::sync::Notify;

struct ProbeGateway(Arc<AtomicU64>);

#[async_trait]
impl ModelGateway for ProbeGateway {
    async fn invoke(
        &self,
        _: &ModelRequest,
        _: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(ModelOutput::new(
            ModelResponse {
                items: vec![ModelItem::text("measured completion")],
            },
            ModelStopReason::EndTurn,
        ))
    }
}

fn definition() -> SessionDefinition {
    SessionDefinition {
        provider: Provider::OpenAiResponses,
        model: "local-resource-probe".into(),
        endpoint: None,
        credential: CredentialRef::Environment("TARS_PROBE_KEY_REF".into()),
        work_timeout_secs: Some(60),
        retained_work_capacity: 8,
        max_model_rounds: Some(1),
        max_tool_calls: Some(0),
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
        workspace_root: None,
        tools: Vec::new(),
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
    }
}

fn fixture(host: &SessionHost, calls: Arc<AtomicU64>, assemblies: Arc<AtomicU64>) {
    *host.inner.assemble.lock().unwrap() = Some(Arc::new(move |definition, id, context| {
        assemblies.fetch_add(1, Ordering::Relaxed);
        let runner = Arc::new(TurnRunner::new(
            Arc::new(ProbeGateway(calls.clone())),
            Arc::new(ToolExecutor::new(vec![], Default::default()).unwrap()),
        ));
        let options = definition.run_options();
        Ok(TurnEngine::new(
            id,
            context,
            move |_, _| {
                let runner = runner.clone();
                let options = options.clone();
                async move { Ok((runner, options)) }
            },
            definition.session_config(),
        ))
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn active_capacity_refuses_before_assembly_or_store_side_effects() {
    let directory = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(directory.path().into()));
    let calls = Arc::new(AtomicU64::new(0));
    let assemblies = Arc::new(AtomicU64::new(0));
    fixture(&host, calls.clone(), assemblies.clone());
    let mut views = Vec::new();
    for _ in 0..HostOptions::default().max_active_sessions {
        views.push(
            host.create(PreparedCreate::persistent(definition(), Context::default()))
                .await
                .unwrap(),
        );
    }
    let before = host.inner.store.as_ref().unwrap().metrics();
    let candidate = PreparedCreate::persistent(definition(), Context::default());
    let id = candidate.conversation_id().clone();
    assert!(matches!(
        host.create(candidate).await,
        Err(ApplicationError::Capacity { capacity: 32 })
    ));
    assert!(host.lookup(&id).is_none());
    assert!(
        !directory
            .path()
            .join("locks")
            .join(format!("{}.lock", id.as_str()))
            .exists()
    );
    assert!(
        tars_store_sqlite::SessionStore::new(directory.path().into())
            .read_saved(id.as_str())
            .unwrap()
            .is_none()
    );
    assert_eq!(assemblies.load(Ordering::Relaxed), 32);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let after = host.inner.store.as_ref().unwrap().metrics();
    assert_eq!(after.writes, before.writes);
    assert_eq!(after.serialization_count, before.serialization_count);
    assert_eq!(after.bytes_written, before.bytes_written);
    for view in views {
        host.close(&view.target(), ClosePolicy::Save).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storage_capacity_bounds_actual_blocking_operations_to_four() {
    let host = SessionHost::new(None);
    let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let running = Arc::new(AtomicU64::new(0));
    let maximum = Arc::new(AtomicU64::new(0));
    let (started, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut jobs = Vec::new();
    for _ in 0..8 {
        let inner = host.inner.clone();
        let gate = gate.clone();
        let running = running.clone();
        let maximum = maximum.clone();
        let started = started.clone();
        jobs.push(tokio::spawn(async move {
            crate::application::saving::io(&inner, move || {
                let active = running.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(active, Ordering::SeqCst);
                started.send(()).unwrap();
                let (lock, changed) = &*gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = changed.wait(released).unwrap();
                }
                running.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            })
            .await
            .unwrap();
        }));
    }
    for _ in 0..4 {
        tokio::time::timeout(Duration::from_secs(5), receiver.recv())
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(running.load(Ordering::SeqCst), 4);
    assert_eq!(host.inner.io.available_permits(), 0);
    assert!(matches!(
        receiver.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    {
        let (lock, changed) = &*gate;
        *lock.lock().unwrap() = true;
        changed.notify_all();
    }
    for job in jobs {
        job.await.unwrap();
    }
    assert_eq!(maximum.load(Ordering::SeqCst), 4);
    assert_eq!(running.load(Ordering::SeqCst), 0);
    assert_eq!(host.inner.io.available_permits(), 4);
}

struct ControlledChildGateway {
    calls: Arc<AtomicU64>,
    hold: std::sync::Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    cancel_entered: Option<Arc<Notify>>,
    wait_for_cancel: bool,
    response: String,
}

impl ControlledChildGateway {
    fn instant(calls: Arc<AtomicU64>, response: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            calls,
            hold: std::sync::Mutex::new(None),
            cancel_entered: None,
            wait_for_cancel: false,
            response: response.into(),
        })
    }

    fn held(
        calls: Arc<AtomicU64>,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        response: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            calls,
            hold: std::sync::Mutex::new(Some((entered, release))),
            cancel_entered: None,
            wait_for_cancel: false,
            response: response.into(),
        })
    }

    fn cancellable(calls: Arc<AtomicU64>, entered: Arc<Notify>) -> Arc<Self> {
        Arc::new(Self {
            calls,
            hold: std::sync::Mutex::new(None),
            cancel_entered: Some(entered),
            wait_for_cancel: true,
            response: String::new(),
        })
    }
}

#[async_trait]
impl ModelGateway for ControlledChildGateway {
    async fn invoke(
        &self,
        _: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if let Some(entered) = &self.cancel_entered {
            entered.notify_one();
        }
        if self.wait_for_cancel {
            control.cancellation_token().cancelled().await;
            return Err(ModelInvokeError::new(
                ModelInvokeErrorKind::Cancelled,
                "cancelled",
            ));
        }
        let hold = self.hold.lock().unwrap().take();
        if let Some((entered, release)) = hold {
            entered.notify_one();
            tokio::select! {
                _ = release.notified() => {}
                _ = control.cancellation_token().cancelled() => {
                    return Err(ModelInvokeError::new(
                        ModelInvokeErrorKind::Cancelled,
                        "cancelled",
                    ));
                }
            }
        }
        Ok(ModelOutput::new(
            ModelResponse {
                items: vec![ModelItem::text(self.response.clone())],
            },
            ModelStopReason::EndTurn,
        ))
    }
}

fn spawn_request(
    caller_agent_id: &str,
    name: &str,
    prompt: &str,
    interaction: AgentInteraction,
) -> SpawnAgentRequest {
    SpawnAgentRequest {
        caller_agent_id: caller_agent_id.to_owned(),
        caller_operation_id: None,
        source_block_id: None,
        name: name.to_owned(),
        preset_name: Some("general".to_owned()),
        role_prompt: Some(format!("role for {name}")),
        prompt: prompt.to_owned(),
        narrowing: ChildNarrowingRequest::default(),
        interaction,
        on_parent_complete: OnParentComplete::Continue,
        timeout_secs: None,
        max_rounds: None,
        coalesce_key: None,
    }
}

fn message_request(
    caller_agent_id: &str,
    target_agent_id: &str,
    prompt: &str,
) -> MessageAgentRequest {
    MessageAgentRequest {
        caller_agent_id: caller_agent_id.to_owned(),
        caller_operation_id: None,
        source_block_id: None,
        target_agent_id: target_agent_id.to_owned(),
        prompt: prompt.to_owned(),
        on_parent_complete: OnParentComplete::Continue,
        timeout_secs: None,
        max_rounds: None,
        coalesce_key: None,
    }
}

async fn wait_weak_released(
    entry_weak: &Weak<Entry>,
    coord_weak: &Weak<crate::application::coordinator::SessionCoordinator>,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while (entry_weak.strong_count() > 0 || coord_weak.strong_count() > 0)
        && Instant::now() < deadline
    {
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_agent_quotas_release_and_no_arc_cycles_after_close() {
    let directory = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(directory.path().into()));
    let calls = Arc::new(AtomicU64::new(0));

    let a_entered = Arc::new(Notify::new());
    let a_release = Arc::new(Notify::new());
    let b_entered = Arc::new(Notify::new());
    let b2_entered = Arc::new(Notify::new());
    let b2_release = Arc::new(Notify::new());
    let d1_entered = Arc::new(Notify::new());
    let d1_release = Arc::new(Notify::new());
    let d2_entered = Arc::new(Notify::new());
    let d2_release = Arc::new(Notify::new());

    let gw_main = Arc::new(ProbeGateway(calls.clone()));
    let gw_a = ControlledChildGateway::held(
        calls.clone(),
        a_entered.clone(),
        a_release.clone(),
        "a-done",
    );
    let gw_b = ControlledChildGateway::cancellable(calls.clone(), b_entered.clone());
    let gw_b2 = ControlledChildGateway::held(
        calls.clone(),
        b2_entered.clone(),
        b2_release.clone(),
        "b2-done",
    );
    let gw_d1 = ControlledChildGateway::held(
        calls.clone(),
        d1_entered.clone(),
        d1_release.clone(),
        "d1-done",
    );
    let gw_d2 = ControlledChildGateway::held(
        calls.clone(),
        d2_entered.clone(),
        d2_release.clone(),
        "d2-done",
    );
    let gw_fast = ControlledChildGateway::instant(calls.clone(), "fast-done");

    host.set_test_gateway(Some(gw_main));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "child-a" => Some(gw_a.clone()),
        "child-b" => Some(gw_b.clone()),
        "child-b2" => Some(gw_b2.clone()),
        "grandchild-1" => Some(gw_d1.clone()),
        "grandchild-2" => Some(gw_d2.clone()),
        _ => Some(gw_fast.clone()),
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::default()))
        .await
        .unwrap();
    // Keep tight per-agent quota (2 per agent, 4 per session) while enabling depth=2
    // so we can exhaust both the per-agent limit and the session-wide limit deterministically.
    session.set_coordinator_config(CoordinatorSettings {
        max_concurrent_per_agent: 2,
        max_depth: 2,
        ..CoordinatorSettings::default()
    });
    let root_id = session.target().conversation_id().as_str().to_owned();

    // Sync child execution + Reusable follow-up.
    let mut sync_req = spawn_request(
        &root_id,
        "child-sync",
        "sync initial",
        AgentInteraction::Reusable,
    );
    sync_req.source_block_id = Some("blk-sync-1".into());
    let sync_rec = session.spawn_agent(sync_req).await.unwrap();
    let sync_out = session
        .wait_agent_operation(&sync_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(sync_out.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();

    let mut reuse_req = message_request(&root_id, &sync_out.agent_id, "follow-up reuse");
    reuse_req.source_block_id = Some("blk-reuse-1".into());
    let reuse_rec = session.message_agent(reuse_req).await.unwrap();
    let reuse_out = session
        .wait_agent_operation(&reuse_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(reuse_out.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();

    // Fill per-agent limit (2) from root with two background ops.
    let mut req_a = spawn_request(&root_id, "child-a", "hold a", AgentInteraction::Reusable);
    req_a.source_block_id = Some("blk-a".into());
    let rec_a = session.spawn_agent(req_a).await.unwrap();
    a_entered.notified().await;

    let mut req_b = spawn_request(
        &root_id,
        "child-b",
        "cancel me",
        AgentInteraction::SingleWork,
    );
    req_b.source_block_id = Some("blk-b".into());
    let rec_b = session.spawn_agent(req_b).await.unwrap();
    b_entered.notified().await;

    let mut req_rejected = spawn_request(
        &root_id,
        "child-rejected",
        "over agent limit",
        AgentInteraction::SingleWork,
    );
    req_rejected.source_block_id = Some("blk-agent-limit".into());
    assert!(matches!(
        session.spawn_agent(req_rejected).await,
        Err(CoordinatorError::AgentConcurrencyLimit { limit: 2 })
    ));

    // Cancel child-b -> per-agent quota returns immediately and root can admit child-b2.
    let cancelled = session.cancel_agent(&rec_b.operation_id).await.unwrap();
    assert_eq!(cancelled.status, OperationStatus::Cancelled);

    let mut req_b2 = spawn_request(&root_id, "child-b2", "hold b2", AgentInteraction::Reusable);
    req_b2.source_block_id = Some("blk-b2".into());
    let rec_b2 = session.spawn_agent(req_b2).await.unwrap();
    b2_entered.notified().await;

    // Fill remaining 2 session slots via child-a (depth 1 -> depth 2), reaching 4/4 session limit.
    let mut req_d1 = spawn_request(
        &rec_a.agent_id,
        "grandchild-1",
        "d1",
        AgentInteraction::SingleWork,
    );
    req_d1.caller_operation_id = Some(rec_a.operation_id.clone());
    req_d1.source_block_id = Some("blk-d1".into());
    let rec_d1 = session.spawn_agent(req_d1).await.unwrap();
    d1_entered.notified().await;

    let mut req_d2 = spawn_request(
        &rec_a.agent_id,
        "grandchild-2",
        "d2",
        AgentInteraction::SingleWork,
    );
    req_d2.caller_operation_id = Some(rec_a.operation_id.clone());
    req_d2.source_block_id = Some("blk-d2".into());
    let _rec_d2 = session.spawn_agent(req_d2).await.unwrap();
    d2_entered.notified().await;

    // child-b2 has 0 active delegated ops of its own, so hitting 4 total session ops triggers SessionConcurrencyLimit.
    let mut req_sess_limit = spawn_request(
        &rec_b2.agent_id,
        "grandchild-3",
        "over session limit",
        AgentInteraction::SingleWork,
    );
    req_sess_limit.caller_operation_id = Some(rec_b2.operation_id.clone());
    req_sess_limit.source_block_id = Some("blk-sess-limit".into());
    assert!(matches!(
        session.spawn_agent(req_sess_limit).await,
        Err(CoordinatorError::SessionConcurrencyLimit { limit: 4 })
    ));

    // Complete grandchild-1 -> session quota is immediately released and child-b2 can delegate.
    d1_release.notify_one();
    super::support::until(|| {
        session
            .agent_snapshot(&rec_d1.agent_id)
            .is_some_and(|snap| snap.active_operation_id.is_none())
    })
    .await;

    let mut req_d3 = spawn_request(
        &rec_b2.agent_id,
        "grandchild-3",
        "after quota release",
        AgentInteraction::SingleWork,
    );
    req_d3.caller_operation_id = Some(rec_b2.operation_id.clone());
    req_d3.source_block_id = Some("blk-d3".into());
    let rec_d3 = session.spawn_agent(req_d3).await.unwrap();
    let out_d3 = session
        .wait_agent_operation(&rec_d3.operation_id)
        .await
        .unwrap();
    assert_eq!(out_d3.status, OperationStatus::Completed);

    // Release remaining held operations and let background + root wakeup settle.
    d2_release.notify_one();
    a_release.notify_one();
    b2_release.notify_one();
    session.wait_background_tasks_settled().await;
    super::support::until(|| !session.has_active_execution()).await;
    session.wait_saved().await.unwrap();

    // Verify SQLite WAL & lock-free read-only queries while the session is open.
    let db_path = directory.path().join("tars.db");
    assert!(db_path.exists());
    let target = session.target();
    let conv_id = target.conversation_id().clone();
    let inspected_open = host.inspect(&conv_id).await.unwrap();
    assert_eq!(inspected_open.agents.len(), 8);
    let agent_inspected_open = host
        .inspect_agent(&conv_id, &sync_out.agent_id)
        .await
        .unwrap();
    assert_eq!(agent_inspected_open.operations.len(), 2);
    let _history_open = host
        .read_saved_history(&conv_id, Some(&sync_out.agent_id), None)
        .await
        .unwrap();

    // Capture Weak handles to Entry and SessionCoordinator before releasing ManagedSession and closing.
    let entry_weak = Arc::downgrade(&session.entry);
    let coord_weak = Arc::downgrade(
        session
            .entry
            .coordinator
            .get()
            .expect("coordinator attached"),
    );
    assert!(entry_weak.strong_count() >= 1);
    assert!(coord_weak.strong_count() >= 1);

    drop(session);
    let close_outcome = host.close(&target, ClosePolicy::Save).await.unwrap();
    assert!(matches!(close_outcome.save, SaveStatus::Saved { .. }));

    wait_weak_released(&entry_weak, &coord_weak).await;
    assert_eq!(
        entry_weak.strong_count(),
        0,
        "Entry must not have Arc cycles after close"
    );
    assert_eq!(
        coord_weak.strong_count(),
        0,
        "SessionCoordinator must not have Arc cycles after close"
    );

    // Post-close lock-free WAL read-only queries remain healthy.
    let inspected_closed = host.inspect(&conv_id).await.unwrap();
    assert_eq!(inspected_closed.agents.len(), 8);
    let listed = host.list().await.unwrap();
    assert_eq!(listed.len(), 1);
}
