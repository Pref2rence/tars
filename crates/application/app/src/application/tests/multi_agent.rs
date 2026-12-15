use super::support::*;
use crate::application::{
    CoordinatorError, CoordinatorSettings, MaterialVersion, MessageAgentRequest, RepairMode,
    RepairPlan, SpawnAgentRequest,
};
use causa::kernel::{
    BlockContent, BlockMeta, CallControl, ModelGateway, ModelInvokeError, ModelInvokeErrorKind,
    ModelItem, ModelOutput, ModelRequest, ModelResponse, ModelStopReason, ToolCallDraft,
    ToolCallPayload,
};
use causa::runtime::new_block_id;
use std::collections::VecDeque;
use tars_execution::events::{
    AgentInteraction, EventPriority, EventSourceKind, MAX_READ_AGENT_PAGE_BYTES, NewInboxEvent,
    OnParentComplete, OperationStatus, SessionEvent, TASK_NOTIFICATION_SOURCE, WakePolicy,
};
use tars_governance::{ApprovalDecision, ApprovalSubject};
use tars_kernel::definition::{ChildNarrowingRequest, WorkspaceTool};
use tars_kernel::policy::PermissionMode;
use tars_store_sqlite::{AdmitOperationRequest, NewAgentRow, OutboxCommitRequest};
use tokio::sync::Barrier;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod governance_sync;
mod history_reopen;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod mcp_lifecycle;
mod recovery;

struct ScriptedStep {
    entered: Option<Arc<Notify>>,
    release: Option<Arc<Notify>>,
    response_text: Option<String>,
    tool_calls: Vec<ToolCallDraft>,
    capture_blocks: Option<Arc<Mutex<Vec<ContextBlock>>>>,
    wait_for_cancel: bool,
}

impl ScriptedStep {
    fn text(text: impl Into<String>) -> Self {
        Self {
            entered: None,
            release: None,
            response_text: Some(text.into()),
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: false,
        }
    }

    fn tool(name: impl Into<String>, args: serde_json::Value) -> Self {
        Self {
            entered: None,
            release: None,
            response_text: None,
            tool_calls: vec![ToolCallDraft::new(name, args)],
            capture_blocks: None,
            wait_for_cancel: false,
        }
    }
}

struct ScriptedGateway {
    calls: Arc<AtomicUsize>,
    steps: Mutex<VecDeque<ScriptedStep>>,
    default_text: String,
    captured_requests: Arc<Mutex<Vec<Vec<ContextBlock>>>>,
}

impl ScriptedGateway {
    fn new(steps: Vec<ScriptedStep>, default_text: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            calls: Arc::new(AtomicUsize::new(0)),
            steps: Mutex::new(steps.into()),
            default_text: default_text.into(),
            captured_requests: Arc::new(Mutex::new(Vec::new())),
        })
    }

    fn simple(text: impl Into<String>) -> Arc<Self> {
        Self::new(Vec::new(), text)
    }
}

#[async_trait::async_trait]
impl ModelGateway for ScriptedGateway {
    async fn invoke(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let blocks = request.frame.blocks.clone();
        self.captured_requests.lock().unwrap().push(blocks.clone());
        let step = self.steps.lock().unwrap().pop_front();
        if let Some(step) = step {
            if let Some(capture) = &step.capture_blocks {
                *capture.lock().unwrap() = blocks;
            }
            if let Some(entered) = &step.entered {
                entered.notify_one();
            }
            if step.wait_for_cancel {
                control.cancellation_token().cancelled().await;
                return Err(ModelInvokeError::new(
                    ModelInvokeErrorKind::Cancelled,
                    "cancelled",
                ));
            }
            if let Some(release) = &step.release {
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
            if !step.tool_calls.is_empty() {
                return Ok(ModelOutput::new(
                    ModelResponse {
                        items: step
                            .tool_calls
                            .into_iter()
                            .map(ModelItem::tool_call)
                            .collect(),
                    },
                    ModelStopReason::ToolUse,
                ));
            }
            return Ok(ModelOutput::new(
                ModelResponse {
                    items: vec![ModelItem::text(
                        step.response_text
                            .unwrap_or_else(|| self.default_text.clone()),
                    )],
                },
                ModelStopReason::EndTurn,
            ));
        }
        Ok(ModelOutput::new(
            ModelResponse {
                items: vec![ModelItem::text(self.default_text.clone())],
            },
            ModelStopReason::EndTurn,
        ))
    }
}

struct BarrierGateway {
    barrier: Arc<Barrier>,
    entered: Arc<Notify>,
    release: Option<Arc<Notify>>,
    text: String,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl ModelGateway for BarrierGateway {
    async fn invoke(
        &self,
        _: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        tokio::select! {
            _ = self.barrier.wait() => {}
            _ = control.cancellation_token().cancelled() => {
                return Err(ModelInvokeError::new(
                    ModelInvokeErrorKind::Cancelled,
                    "cancelled",
                ));
            }
        }
        if let Some(release) = &self.release {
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
                items: vec![ModelItem::text(self.text.clone())],
            },
            ModelStopReason::EndTurn,
        ))
    }
}

fn spawn_req(caller_agent_id: &str, name: &str, prompt: &str) -> SpawnAgentRequest {
    SpawnAgentRequest {
        caller_agent_id: caller_agent_id.to_owned(),
        caller_operation_id: None,
        source_block_id: None,
        name: name.to_owned(),
        preset_name: Some("general".to_owned()),
        role_prompt: Some(format!("role for {name}")),
        prompt: prompt.to_owned(),
        narrowing: ChildNarrowingRequest::default(),
        interaction: AgentInteraction::SingleWork,
        on_parent_complete: OnParentComplete::Continue,
        timeout_secs: None,
        max_rounds: None,
        coalesce_key: None,
    }
}

fn msg_req(caller_agent_id: &str, target_agent_id: &str, prompt: &str) -> MessageAgentRequest {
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

fn entry_id(session: &ManagedSession) -> String {
    session.target().conversation_id().as_str().to_owned()
}

fn extract_block_text(block: &ContextBlock) -> String {
    match block.content() {
        BlockContent::Message { parts, .. } => parts
            .iter()
            .filter_map(|p| match p {
                causa::kernel::ContentPart::Text(t) => Some(t.0.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// 1. Concurrent multi-agent execution (AC11)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_agents_b_and_c_run_in_parallel_and_b_commits_while_c_runs() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let barrier = Arc::new(Barrier::new(2));
    let c_release = Arc::new(Notify::new());
    let b_entered = Arc::new(Notify::new());
    let c_entered = Arc::new(Notify::new());

    let main_gw = ScriptedGateway::simple("main ok");
    let b_gw = Arc::new(BarrierGateway {
        barrier: barrier.clone(),
        entered: b_entered.clone(),
        release: None,
        text: "B result".into(),
        calls: Arc::new(AtomicUsize::new(0)),
    });
    let c_gw = Arc::new(BarrierGateway {
        barrier: barrier.clone(),
        entered: c_entered.clone(),
        release: Some(c_release.clone()),
        text: "C result".into(),
        calls: Arc::new(AtomicUsize::new(0)),
    });

    let b_gw_clone = b_gw.clone();
    let c_gw_clone = c_gw.clone();
    host.set_test_gateway(Some(main_gw));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "agent-b" => Some(b_gw_clone.clone()),
        "agent-c" => Some(c_gw_clone.clone()),
        _ => None,
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    let b_rec = session
        .spawn_agent(spawn_req(&root_id, "agent-b", "work b"))
        .await
        .unwrap();
    let c_rec = session
        .spawn_agent(spawn_req(&root_id, "agent-c", "work c"))
        .await
        .unwrap();

    // Both B and C reach the shared Barrier simultaneously -> true parallel execution!
    tokio::time::timeout(Duration::from_secs(5), b_entered.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), c_entered.notified())
        .await
        .unwrap();

    // B passes the barrier and commits while C is still held on c_release.
    until(|| {
        session
            .agent_snapshot(&b_rec.agent_id)
            .is_some_and(|s| s.active_operation_id.is_none() && s.material_revision >= 1)
    })
    .await;

    let b_read = session
        .read_agent(&b_rec.operation_id, 0, 1024)
        .await
        .unwrap();
    assert_eq!(b_read.status, OperationStatus::Completed);
    assert_eq!(b_read.page.content, "B result");

    // C is still running!
    let c_snap = session.agent_snapshot(&c_rec.agent_id).unwrap();
    assert_eq!(
        c_snap.active_operation_id.as_deref(),
        Some(c_rec.operation_id.as_str())
    );
    assert_eq!(session.active_finite_background_tasks(), 1);

    // Release C and wait for all background tasks to settle.
    c_release.notify_one();
    session.wait_background_tasks_settled().await;

    let c_read = session
        .read_agent(&c_rec.operation_id, 0, 1024)
        .await
        .unwrap();
    assert_eq!(c_read.status, OperationStatus::Completed);
    assert_eq!(c_read.page.content, "C result");

    // Wait for any triggered idle wakeup on root to finish before closing.
    until(|| session.status().active_work.is_none()).await;
    session.wait_saved().await.unwrap();

    let agents = session.list_agents();
    assert_eq!(agents.len(), 3);

    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    // Reopen and verify both B and C archived outputs remain readable.
    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    assert_eq!(
        reopened
            .read_agent(&b_rec.operation_id, 0, 1024)
            .await
            .unwrap()
            .page
            .content,
        "B result"
    );
    assert_eq!(
        reopened
            .read_agent(&c_rec.operation_id, 0, 1024)
            .await
            .unwrap()
            .page
            .content,
        "C result"
    );
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 2. Sync vs Background unified path & parallel sync fan-out (AC02)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_and_background_share_path_with_parallel_sync_and_suppress_wake() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let barrier = Arc::new(Barrier::new(2));
    let s1_entered = Arc::new(Notify::new());
    let s2_entered = Arc::new(Notify::new());

    let main_gw = ScriptedGateway::simple("main ok");
    let s1_gw = Arc::new(BarrierGateway {
        barrier: barrier.clone(),
        entered: s1_entered,
        release: None,
        text: "sync-1 ok".into(),
        calls: Arc::new(AtomicUsize::new(0)),
    });
    let s2_gw = Arc::new(BarrierGateway {
        barrier,
        entered: s2_entered,
        release: None,
        text: "sync-2 ok".into(),
        calls: Arc::new(AtomicUsize::new(0)),
    });
    let bg_gw = ScriptedGateway::simple("bg ok");

    host.set_test_gateway(Some(main_gw.clone()));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "sync-1" => Some(s1_gw.clone()),
        "sync-2" => Some(s2_gw.clone()),
        "bg-1" => Some(bg_gw.clone()),
        _ => None,
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    let r1 = spawn_req(&root_id, "sync-1", "p1");
    let r2 = spawn_req(&root_id, "sync-2", "p2");

    let (out1, out2) = tokio::join!(session.spawn_agent(r1), session.spawn_agent(r2));
    let rec1 = out1.unwrap();
    let rec2 = out2.unwrap();
    let (c1, c2) = tokio::join!(
        session.wait_agent_operation(&rec1.operation_id),
        session.wait_agent_operation(&rec2.operation_id),
    );
    let c1 = c1.unwrap();
    let c2 = c2.unwrap();
    assert_eq!(c1.status, OperationStatus::Completed);
    assert_eq!(c1.result_text.as_deref(), Some("sync-1 ok"));
    assert_eq!(c2.status, OperationStatus::Completed);
    assert_eq!(c2.result_text.as_deref(), Some("sync-2 ok"));
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();
    let calls_after_fanout = main_gw.calls.load(Ordering::SeqCst);
    assert!(calls_after_fanout >= 1);

    // Subsequent background spawn returns immediately and wakes parent via agent_events.
    let bg_rec = session
        .spawn_agent(spawn_req(&root_id, "bg-1", "p3"))
        .await
        .unwrap();
    assert!(bg_rec.status.is_active());
    until(|| main_gw.calls.load(Ordering::SeqCst) > calls_after_fanout).await;
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 3. Deduplication & Reusable / SingleWork / Isolation gates (AC03 / AC06)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dedup_precedes_capacity_and_reusable_isolation_gates_enforced() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let hold_entered = Arc::new(Notify::new());
    let hold_release = Arc::new(Notify::new());

    let hold_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(hold_entered.clone()),
            release: Some(hold_release.clone()),
            response_text: Some("held done".into()),
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: false,
        }],
        "next done",
    );
    let simple_gw = ScriptedGateway::simple("worker ok");

    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "reusable-held" => Some(hold_gw.clone()),
        _ => Some(simple_gw.clone()),
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.set_coordinator_config(CoordinatorSettings {
        max_concurrent_per_agent: 1,
        max_concurrent_per_session: 1,
        max_depth: 1,
        ..CoordinatorSettings::default()
    });
    let root_id = entry_id(&session);

    // Spawn a Reusable child that stays busy.
    let mut r_held = spawn_req(&root_id, "reusable-held", "first");
    r_held.interaction = AgentInteraction::Reusable;
    r_held.source_block_id = Some("blk-held-1".into());
    let held_rec = session.spawn_agent(r_held.clone()).await.unwrap();
    hold_entered.notified().await;

    // Slot is full (1/1) AND agent is busy, yet same (parent_op=None, source_block_id) replays!
    let replay_rec = session.spawn_agent(r_held.clone()).await.unwrap();
    assert!(replay_rec.replayed);
    assert_eq!(replay_rec.operation_id, held_rec.operation_id);

    // Same source_block_id with altered parameters -> DedupConflict!
    let mut r_conflict = r_held.clone();
    r_conflict.prompt = "tampered".into();
    assert!(matches!(
        session.spawn_agent(r_conflict).await,
        Err(CoordinatorError::DedupConflict { existing_operation_id }) if existing_operation_id == held_rec.operation_id
    ));

    // Different source_block_id while slot is full -> AgentConcurrencyLimit!
    let mut r_other = spawn_req(&root_id, "other", "p");
    r_other.source_block_id = Some("blk-other".into());
    assert!(matches!(
        session.spawn_agent(r_other).await,
        Err(CoordinatorError::AgentConcurrencyLimit { limit: 1 })
    ));

    // Concurrent message_agent to busy reusable agent -> AgentConcurrencyLimit or AgentBusy.
    // Raise concurrency limit to 4 so we hit AgentBusy directly.
    session.set_coordinator_config(CoordinatorSettings {
        max_concurrent_per_agent: 4,
        max_concurrent_per_session: 4,
        max_depth: 1,
        ..CoordinatorSettings::default()
    });
    assert!(matches!(
        session
            .message_agent(msg_req(&root_id, &held_rec.agent_id, "while busy"))
            .await,
        Err(CoordinatorError::AgentBusy { .. })
    ));

    // Release held agent and let it settle.
    hold_release.notify_one();
    session.wait_background_tasks_settled().await;
    until(|| session.status().active_work.is_none()).await;

    // Sequential message_agent to Reusable agent succeeds!
    let mut m_seq = msg_req(&root_id, &held_rec.agent_id, "follow-up");
    m_seq.source_block_id = Some("blk-msg-1".into());
    let m_rec = session.message_agent(m_seq.clone()).await.unwrap();
    let m_out = session
        .wait_agent_operation(&m_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(m_out.status, OperationStatus::Completed);
    assert_eq!(m_out.result_text.as_deref(), Some("next done"));
    session.wait_settled().await.unwrap();

    // SingleWork agent rejects message_agent after its confirmed work, while replay still wins.
    let mut r_single = spawn_req(&root_id, "single-w", "only once");
    r_single.source_block_id = Some("blk-single".into());
    let s_rec = session.spawn_agent(r_single.clone()).await.unwrap();
    let s_out = session
        .wait_agent_operation(&s_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();
    assert!(matches!(
        session
            .message_agent(msg_req(&root_id, &s_out.agent_id, "second"))
            .await,
        Err(CoordinatorError::NotReusable(_))
    ));
    let s_replay = session.spawn_agent(r_single).await.unwrap();
    assert!(s_replay.replayed);
    assert_eq!(s_replay.operation_id, s_out.operation_id);

    // Self-call & depth exceeded & capability widening via message_agent.
    assert!(matches!(
        session
            .message_agent(msg_req(&root_id, &root_id, "self"))
            .await,
        Err(CoordinatorError::SelfDelegation)
    ));
    // Spawn a narrowed read-only child and have it try to message_agent the wider reusable child -> CapabilityMismatch!
    // First allow depth=2 so depth doesn't reject before capability check, and test depth=1 rejection first.
    let mut narrow_caller_req = spawn_req(&root_id, "narrow-caller", "go");
    narrow_caller_req.narrowing.permission_mode = Some(PermissionMode::ReadOnly);
    let narrow_rec = session.spawn_agent(narrow_caller_req).await.unwrap();
    let narrow_out = session
        .wait_agent_operation(&narrow_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();
    // With max_delegation_depth=1, depth 2 is rejected!
    let mut depth2_msg = msg_req(&narrow_out.agent_id, &held_rec.agent_id, "escalate");
    depth2_msg.caller_operation_id = Some(narrow_out.operation_id.clone());
    assert!(matches!(
        session.message_agent(depth2_msg.clone()).await,
        Err(CoordinatorError::DepthExceeded {
            depth: 2,
            max_depth: 1
        })
    ));

    // Raise depth to 2 -> capability widening is now rejected with CapabilityMismatch!
    session.set_coordinator_config(CoordinatorSettings {
        max_depth: 2,
        ..CoordinatorSettings::default()
    });
    assert!(matches!(
        session.message_agent(depth2_msg).await,
        Err(CoordinatorError::CapabilityMismatch(_))
    ));

    // Put reusable-held into NeedsRepair via edit_agent_materials with unpaired ToolCall -> message_agent rejects without mutating Context!
    let snap = session.read_agent_materials(&held_rec.agent_id).unwrap();
    let before_len = snap.context.blocks().len();
    let mut blocks = snap.context.blocks().to_vec();
    blocks.push(ContextBlock::new(
        new_block_id(),
        BlockContent::ToolCall(ToolCallPayload::new(
            "read_file",
            serde_json::json!({"path":"a.txt"}),
        )),
        BlockMeta::default(),
    ));
    session.edit_agent_materials(snap.version, blocks).unwrap();
    session.wait_saved().await.unwrap();

    assert!(matches!(
        session
            .message_agent(msg_req(&root_id, &held_rec.agent_id, "should fail"))
            .await,
        Err(CoordinatorError::AgentNeedsRepair(_))
    ));
    // Verify input was NOT appended to target Context.
    let after_snap = session.read_agent_materials(&held_rec.agent_id).unwrap();
    assert_eq!(after_snap.context.blocks().len(), before_len + 1);

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 4. Mid-turn injection & crash-safe `delivered` commit (AC05)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mid_turn_injection_and_transactional_delivered_commit() {
    let root = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let ws_root = std::fs::canonicalize(ws.path()).unwrap();
    std::fs::write(ws_root.join("hello.txt"), "hi").unwrap();
    let host = SessionHost::new(Some(root.path().into()));

    let round1_entered = Arc::new(Notify::new());
    let round1_release = Arc::new(Notify::new());
    let round2_captured = Arc::new(Mutex::new(Vec::<ContextBlock>::new()));

    let main_gw = ScriptedGateway::new(
        vec![
            ScriptedStep {
                entered: Some(round1_entered.clone()),
                release: Some(round1_release.clone()),
                response_text: None,
                tool_calls: vec![ToolCallDraft::new(
                    "list_directory",
                    serde_json::json!({ "path": "." }),
                )],
                capture_blocks: None,
                wait_for_cancel: false,
            },
            ScriptedStep {
                entered: None,
                release: None,
                response_text: Some("parent final".into()),
                tool_calls: Vec::new(),
                capture_blocks: Some(round2_captured.clone()),
                wait_for_cancel: false,
            },
        ],
        "fallback",
    );
    let child_gw = ScriptedGateway::simple("child finished mid-turn");

    host.set_test_gateway(Some(main_gw));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| {
        if name == "bg-child" {
            Some(child_gw.clone())
        } else {
            None
        }
    })));

    let mut def = definition();
    def.workspace_root = Some(ws_root);
    def.tools = vec![WorkspaceTool::ListDirectory];
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);

    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    // Start parent turn; pause in Round 1 ModelGateway::invoke.
    let receipt = session
        .submit(SubmitRequest {
            request_key: "parent-turn".into(),
            blocks: vec![super::super::text_input("start parent")],
        })
        .unwrap();
    round1_entered.notified().await;

    // While parent is in Round 1, spawn background child and wait for it to finish & commit outbox.
    let child_rec = session
        .spawn_agent(spawn_req(&root_id, "bg-child", "do bg"))
        .await
        .unwrap();
    session.wait_background_tasks_settled().await;

    // Event must be `pending` in SQLite before parent commits!
    let store = host.inner.store.as_ref().unwrap();
    assert_eq!(
        store
            .list_pending_inbox_events(&root_id, &root_id)
            .unwrap()
            .len(),
        1
    );

    // Gate parent's save at CommitStage::Write so we can prove event stays `pending` until commit!
    let save_gate = Gate::new();
    session.set_writer_fault_hook(Some(save_gate.hook(CommitStage::Write)));

    // Release Round 1 -> tool executes -> Round 2 CompactionPreparer injects `<task-notification>`.
    round1_release.notify_one();
    finished(&session, &receipt.work).await;
    save_gate.entered().await;

    // Verify Round 2 model saw `<task-notification>` with source == TASK_NOTIFICATION_SOURCE!
    let r2_blocks = round2_captured.lock().unwrap().clone();
    let notif_block = r2_blocks
        .iter()
        .find(|b| b.meta().source.as_deref() == Some(TASK_NOTIFICATION_SOURCE))
        .expect("mid-turn task-notification injected before round 2");
    assert!(extract_block_text(notif_block).contains("child finished mid-turn"));
    assert!(extract_block_text(notif_block).contains(&child_rec.operation_id));

    // STILL `pending` in SQLite while save is gated before COMMIT!
    assert_eq!(
        store
            .list_pending_inbox_events(&root_id, &root_id)
            .unwrap()
            .len(),
        1
    );

    // Release save -> COMMIT runs -> event atomically becomes `delivered`!
    save_gate.release();
    session.wait_saved().await.unwrap();
    assert!(
        store
            .list_pending_inbox_events(&root_id, &root_id)
            .unwrap()
            .is_empty()
    );

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 5. 7-Guard Idle Reactive Wakeup + 0ms/50ms Debounce + coalesce_key + max_auto_wakeups
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_wakeup_debounce_coalesce_and_max_auto_wakeups_limit() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let main_gw = ScriptedGateway::simple("parent woke");
    let sib2_entered = Arc::new(Notify::new());
    let sib2_release = Arc::new(Notify::new());

    let sib1_gw = ScriptedGateway::simple("sib1-done");
    let sib2_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(sib2_entered.clone()),
            release: Some(sib2_release.clone()),
            response_text: Some("sib2-done".into()),
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: false,
        }],
        "sib2-done",
    );
    let quick_gw = ScriptedGateway::simple("quick-done");

    host.set_test_gateway(Some(main_gw.clone()));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "sib1" => Some(sib1_gw.clone()),
        "sib2" => Some(sib2_gw.clone()),
        _ => Some(quick_gw.clone()),
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    // Large debounce (4000ms) proves single child (0 siblings) wakes IMMEDIATELY at 0ms!
    session.set_coordinator_config(CoordinatorSettings {
        max_auto_wakeups: 2,
        sibling_debounce_ms: 4_000,
        ..CoordinatorSettings::default()
    });
    let root_id = entry_id(&session);

    // A) Single child finishes with 0 active siblings -> 0ms immediate wakeup (no 4s wait).
    tokio::time::timeout(Duration::from_secs(2), async {
        session
            .spawn_agent(spawn_req(&root_id, "single", "p"))
            .await
            .unwrap();
        until(|| main_gw.calls.load(Ordering::SeqCst) == 1).await;
    })
    .await
    .expect("0ms immediate wakeup should not wait for sibling_debounce");
    until(|| session.status().active_work.is_none()).await;
    session.wait_saved().await.unwrap();

    // B) Two siblings sharing coalesce_key finish within debounce window -> 1 wakeup + older dropped!
    // Use a 2s window so heavy CI CPU contention cannot fire sib1's debounce
    // before sib2 commits; once sib2 finishes, 0 active siblings still wakes immediately.
    session.set_coordinator_config(CoordinatorSettings {
        max_auto_wakeups: 2,
        sibling_debounce_ms: 2_000,
        ..CoordinatorSettings::default()
    });
    let mut r_s1 = spawn_req(&root_id, "sib1", "p1");
    r_s1.coalesce_key = Some("shared-key".into());
    let mut r_s2 = spawn_req(&root_id, "sib2", "p2");
    r_s2.coalesce_key = Some("shared-key".into());

    // Spawn the gated sibling first and wait until it is running so `sib1` is
    // guaranteed to see an active sibling when it finishes and enter debounce.
    session.spawn_agent(r_s2).await.unwrap();
    sib2_entered.notified().await;
    session.spawn_agent(r_s1).await.unwrap();
    // Let sib1 finish first, wait until sib1 is done while sib2 is still active, then release sib2 shortly after.
    until(|| session.active_finite_background_tasks() == 1).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    sib2_release.notify_one();
    session.wait_background_tasks_settled().await;
    until(|| main_gw.calls.load(Ordering::SeqCst) == 2).await;
    until(|| session.status().active_work.is_none()).await;
    session.wait_saved().await.unwrap();

    // Both siblings coalesced into ONE wakeup (calls == 2, not 3), and only sib2 survived!
    let last_req = main_gw
        .captured_requests
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    let last_text: String = last_req
        .iter()
        .map(extract_block_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(last_text.contains("sib2-done"));
    assert!(!last_text.contains("sib1-done"));

    // C) Exceeding max_auto_wakeups (already at 2/2) downgrades 3rd wakeup and emits AutoWakeupLimitReached!
    let mut events_rx = session.subscribe_events();
    session
        .spawn_agent(spawn_req(&root_id, "over-budget", "p3"))
        .await
        .unwrap();
    session.wait_background_tasks_settled().await;

    let mut saw_limit_event = false;
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(ev) = events_rx.recv().await {
            if matches!(
                *ev,
                SessionEvent::AutoWakeupLimitReached {
                    max_auto_wakeups: 2,
                    ..
                }
            ) {
                saw_limit_event = true;
                break;
            }
        }
    })
    .await
    .expect("AutoWakeupLimitReached event");
    assert!(saw_limit_event);

    // Parent was NOT auto-woken (calls still 2), and event in SQLite was downgraded to deliver_on_next_turn!
    assert_eq!(main_gw.calls.load(Ordering::SeqCst), 2);
    let store = host.inner.store.as_ref().unwrap();
    let pending = store.list_pending_inbox_events(&root_id, &root_id).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].wake_policy, WakePolicy::DeliverOnNextTurn);

    // Explicit user submit resets auto_wakeups_in_cycle to 0 and delivers the downgraded notification!
    let user_work = session
        .submit(SubmitRequest {
            request_key: "reset-cycle".into(),
            blocks: vec![super::super::text_input("user resumes")],
        })
        .unwrap();
    finished(&session, &user_work.work).await;
    session.wait_saved().await.unwrap();
    assert_eq!(main_gw.calls.load(Ordering::SeqCst), 3);
    assert!(
        store
            .list_pending_inbox_events(&root_id, &root_id)
            .unwrap()
            .is_empty()
    );

    // Now a 4th child CAN auto-wake again because budget was reset!
    session
        .spawn_agent(spawn_req(&root_id, "after-reset", "p4"))
        .await
        .unwrap();
    until(|| main_gw.calls.load(Ordering::SeqCst) == 4).await;
    until(|| session.status().active_work.is_none()).await;
    session.wait_saved().await.unwrap();

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 6. Reopen Safety, Stale Op Reconciliation, Missing Credentials, UTF-8 Pagination
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reopen_reconciles_stale_ops_downgrades_wakeups_isolates_missing_creds_and_pages_utf8() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let main_gw = ScriptedGateway::simple("main ok");
    let multibyte_text = "你好世界🚀".repeat(5_000); // > 64 KiB multi-byte UTF-8
    let b_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::text(multibyte_text.clone()),
            ScriptedStep::text("B2 short"),
        ],
        "B2 short",
    );
    let c_gw = ScriptedGateway::simple("C ok");

    host.set_test_gateway(Some(main_gw.clone()));
    let b_gw_c = b_gw.clone();
    let c_gw_c = c_gw.clone();
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "agent-b" => Some(b_gw_c.clone()),
        "agent-c" => Some(c_gw_c.clone()),
        _ => None,
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    // Run B1 (long UTF-8) and B2 (modifies B's Context) on Reusable Agent B.
    let mut r_b1 = spawn_req(&root_id, "agent-b", "b1");
    r_b1.interaction = AgentInteraction::Reusable;
    r_b1.source_block_id = Some("reopen-b1".into());
    let b1_rec = session.spawn_agent(r_b1.clone()).await.unwrap();
    let b1_out = session
        .wait_agent_operation(&b1_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();
    let b2_rec = session
        .message_agent(msg_req(&root_id, &b1_out.agent_id, "b2"))
        .await
        .unwrap();
    let _b2_out = session
        .wait_agent_operation(&b2_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();

    // Spawn Agent C too so we verify C still runs on reopen when B has missing credentials.
    let mut r_c = spawn_req(&root_id, "agent-c", "c1");
    r_c.interaction = AgentInteraction::Reusable;
    let c1_rec = session.spawn_agent(r_c).await.unwrap();
    let c1_out = session
        .wait_agent_operation(&c1_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();

    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    // Inject stale `running` operation AND a `wake_if_idle` event into SQLite while closed!
    let store = host.inner.store.as_ref().unwrap();
    let stale_op_id = uuid::Uuid::now_v7().to_string();
    let stale_agent_id = uuid::Uuid::now_v7().to_string();
    {
        let writer = store.acquire_writer(&root_id).unwrap();
        let mut bad_cred_def = definition();
        bad_cred_def.credential =
            tars_kernel::definition::CredentialRef::Environment("TARS_MISSING_CRED_XYZ_999".into());
        let admit = writer
            .admit_operation(&AdmitOperationRequest {
                commit_id: uuid::Uuid::now_v7().to_string(),
                operation_id: stale_op_id.clone(),
                target_agent_id: stale_agent_id.clone(),
                parent_operation_id: None,
                parent_agent_id: Some(root_id.clone()),
                source_block_id: None,
                dedup_fingerprint: None,
                on_parent_complete: OnParentComplete::Continue,
                depth: 1,
                input_json: "{}".into(),
                created_at_ms: 1000,
                new_agent: Some(NewAgentRow {
                    agent_id: stale_agent_id.clone(),
                    name: "stale-worker".into(),
                    preset_name: None,
                    interaction: AgentInteraction::SingleWork,
                    definition_json: serde_json::to_string(&bad_cred_def).unwrap(),
                    context_json: serde_json::to_string(&Context::new()).unwrap(),
                    history_index_json: "[]".into(),
                    usage_json: None,
                    created_at_ms: 1000,
                    updated_at_ms: 1000,
                }),
            })
            .unwrap();
        let rev = match admit {
            tars_store_sqlite::AdmitOperationOutcome::Admitted {
                session_revision, ..
            } => session_revision,
            _ => unreachable!(),
        };
        writer
            .transition_operation_running(&stale_op_id, 1100)
            .unwrap();
        writer
            .commit_outbox(&OutboxCommitRequest {
                commit_id: uuid::Uuid::now_v7().to_string(),
                expected_session_revision: rev,
                updated_at_ms: 1200,
                agent_update: None,
                operation_update: None,
                new_events: vec![NewInboxEvent {
                    target_agent_id: root_id.clone(),
                    priority: EventPriority::Normal,
                    source_kind: EventSourceKind::AgentOperation,
                    source_id: stale_op_id.clone(),
                    coalesce_key: None,
                    wake_policy: WakePolicy::WakeIfIdle,
                    payload_json: "{\"summary\":\"stale\"}".into(),
                    created_at_ms: 1200,
                }],
                delivered_event_ids: Vec::new(),
                dropped_event_ids: Vec::new(),
            })
            .unwrap();
    }

    // Reopen on a host WITHOUT gateway override for `agent-b` (simulate missing credentials for B,
    // while `main` and `agent-c` keep their test gateways).
    let host2 = SessionHost::new(Some(root.path().into()));
    let main_gw2 = ScriptedGateway::simple("main reopened");
    let c_gw2 = ScriptedGateway::simple("C reopened");
    host2.set_test_agent_gateway(Some(Arc::new({
        let main_gw2 = main_gw2.clone();
        let c_gw2 = c_gw2.clone();
        move |name, _| match name {
            "main" => Some(main_gw2.clone()),
            "agent-c" => Some(c_gw2.clone()),
            _ => None, // agent-b falls back to definition_gateway -> CredentialUnavailable!
        }
    })));
    // Use `agent_gateway_override` for "main" and "agent-c", leaving `gateway_override` as `None`
    // so "agent-b" hits real `definition_gateway` -> `CredentialUnavailable`.
    host2.set_test_gateway(None);

    let reopened = host2.open(target.conversation_id().clone()).await.unwrap();

    // 1. Reopen MUST NOT auto-execute any model call!
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(main_gw2.calls.load(Ordering::SeqCst), 0);

    let coord = reopened.entry.coordinator.get().unwrap();
    assert!(!coord.has_operation_runtime(&stale_op_id));
    assert!(!coord.has_operation_runtime(&b1_out.operation_id));
    let listed = reopened.list_agents();
    assert_eq!(listed.len(), 4);
    let before = reopened.agent_snapshot(&c1_out.agent_id).unwrap();
    assert!(listed.contains(&before));
    assert_eq!(coord.initialized_agent_count(), 1);
    // Competing first reads construct a single child without invoking its gateway.
    std::thread::scope(|scope| {
        let read = || reopened.read_agent_materials(&c1_out.agent_id).unwrap();
        let first = scope.spawn(read);
        let second = read();
        let first = first.join().unwrap();
        assert_eq!(first.version, second.version);
        assert_eq!(first.context.blocks(), second.context.blocks());
    });
    assert_eq!(reopened.agent_snapshot(&c1_out.agent_id).unwrap(), before);
    assert_eq!(coord.initialized_agent_count(), 2);
    assert_eq!(c_gw2.calls.load(Ordering::SeqCst), 0);

    // 2. Stale `running` operation was reconciled to `interrupted`!
    let stale_read = reopened.read_agent(&stale_op_id, 0, 1024).await.unwrap();
    assert_eq!(stale_read.status, OperationStatus::Interrupted);

    // 3. Pending `wake_if_idle` event was downgraded to `deliver_on_next_turn`!
    let store2 = host2.inner.store.as_ref().unwrap();
    let pending_after = store2
        .list_pending_inbox_events(&root_id, &root_id)
        .unwrap();
    assert_eq!(pending_after.len(), 1);
    assert_eq!(pending_after[0].wake_policy, WakePolicy::DeliverOnNextTurn);

    // 4. B1's complete archived output is still readable in UTF-8 safe pages (<= 64 KiB) even after B2 and missing creds!
    let mut collected = String::new();
    let mut offset = 0usize;
    loop {
        let page = reopened
            .read_agent(&b1_out.operation_id, offset, usize::MAX)
            .await
            .unwrap();
        assert_eq!(page.status, OperationStatus::Completed);
        assert!(page.page.content.len() <= MAX_READ_AGENT_PAGE_BYTES);
        collected.push_str(&page.page.content);
        if !page.page.has_more {
            break;
        }
        assert!(page.page.next_offset_bytes > offset);
        offset = page.page.next_offset_bytes;
    }
    assert_eq!(collected, multibyte_text);
    let mut conflict = r_b1.clone();
    conflict.prompt = "different".into();
    assert!(matches!(
        reopened.spawn_agent(conflict).await,
        Err(CoordinatorError::DedupConflict { existing_operation_id }) if existing_operation_id == b1_out.operation_id
    ));
    let replay = reopened.spawn_agent(r_b1).await.unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.operation_id, b1_out.operation_id);
    let replay_out = reopened
        .wait_agent_operation(&replay.operation_id)
        .await
        .unwrap();
    assert_eq!(
        replay_out.result_text.as_deref(),
        Some(multibyte_text.as_str())
    );
    let restored = reopened.cancel_agent(&b1_out.operation_id).await.unwrap();
    assert_eq!(restored.status, OperationStatus::Completed);
    assert_eq!(restored.result_bytes, multibyte_text.len());
    assert_eq!(
        restored.result_text.as_deref(),
        Some(multibyte_text.as_str())
    );

    // 5. Missing credentials on Agent B fails B's execution without blocking Agent C or root!
    assert_eq!(coord.initialized_agent_count(), 2);
    let b_fail_rec = reopened
        .message_agent(msg_req(&root_id, &b1_out.agent_id, "should fail cred"))
        .await
        .unwrap();
    let b_fail = reopened
        .wait_agent_operation(&b_fail_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(b_fail.status, OperationStatus::Failed);
    assert!(
        !reopened
            .agent_snapshot(&b1_out.agent_id)
            .unwrap()
            .executable
    );

    let c_ok_rec = reopened
        .message_agent(msg_req(&root_id, &c1_out.agent_id, "c runs fine"))
        .await
        .unwrap();
    let c_ok = reopened
        .wait_agent_operation(&c_ok_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(c_ok.status, OperationStatus::Completed);
    assert_eq!(c_ok.result_text.as_deref(), Some("C reopened"));
    assert!(!coord.has_operation_runtime(&c_ok.operation_id));
    reopened.wait_settled().await.unwrap();

    host2
        .close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
    assert_eq!(coord.initialized_agent_count(), 3);
    assert_eq!(c_gw2.calls.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------------------
// 7. Cancellation Cascade, on_parent_complete, Close Cascade, Future Drop
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancellation_cascade_on_parent_complete_close_cascade_and_future_drop() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let c_entered = Arc::new(Notify::new());
    let cancel_child_entered = Arc::new(Notify::new());
    let continue_entered = Arc::new(Notify::new());
    let continue_release = Arc::new(Notify::new());
    let parent_entered = Arc::new(Notify::new());
    let parent_release = Arc::new(Notify::new());

    let main_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(parent_entered.clone()),
            release: Some(parent_release.clone()),
            response_text: Some("root turn done".into()),
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: false,
        }],
        "main ok",
    );
    let a_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: None,
            release: Some(Arc::new(Notify::new())),
            response_text: None,
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: true,
        }],
        "a",
    );
    let b_gw = ScriptedGateway::simple("B completed");
    let c_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(c_entered.clone()),
            release: None,
            response_text: None,
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: true,
        }],
        "c",
    );
    let cancel_child_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(cancel_child_entered.clone()),
            release: None,
            response_text: None,
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: true,
        }],
        "cancel-child",
    );
    let continue_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(continue_entered.clone()),
            release: Some(continue_release.clone()),
            response_text: Some("continue child done".into()),
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: false,
        }],
        "continue",
    );

    host.set_test_gateway(Some(main_gw.clone()));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "node-a" => Some(a_gw.clone()),
        "node-b" => Some(b_gw.clone()),
        "node-c" => Some(c_gw.clone()),
        "cancel-on-complete" => Some(cancel_child_gw.clone()),
        "continue-on-complete" => Some(continue_gw.clone()),
        _ => None,
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.set_coordinator_config(CoordinatorSettings {
        max_depth: 4,
        max_concurrent_per_agent: 8,
        max_concurrent_per_session: 8,
        ..CoordinatorSettings::default()
    });
    let root_id = entry_id(&session);

    // Part A: A -> B(completed) -> C(running). Cancelling A cascades through terminal B to cancel C!
    let a_rec = session
        .spawn_agent(spawn_req(&root_id, "node-a", "a"))
        .await
        .unwrap();
    let mut r_b = spawn_req(&a_rec.agent_id, "node-b", "b");
    r_b.caller_operation_id = Some(a_rec.operation_id.clone());
    let b_rec = session.spawn_agent(r_b).await.unwrap();
    let b_out = session
        .wait_agent_operation(&b_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(b_out.status, OperationStatus::Completed);

    let mut r_c = spawn_req(&b_out.agent_id, "node-c", "c");
    r_c.caller_operation_id = Some(b_out.operation_id.clone());
    let c_rec = session.spawn_agent(r_c).await.unwrap();
    c_entered.notified().await;

    let a_cancel_out = session.cancel_agent(&a_rec.operation_id).await.unwrap();
    assert_eq!(a_cancel_out.status, OperationStatus::Cancelled);

    // B's already-won Completed terminal state MUST be preserved; C MUST be Cancelled!
    assert_eq!(
        session
            .read_agent(&b_out.operation_id, 0, 1024)
            .await
            .unwrap()
            .status,
        OperationStatus::Completed
    );
    until(|| {
        session
            .agent_snapshot(&c_rec.agent_id)
            .is_some_and(|s| s.active_operation_id.is_none())
    })
    .await;
    assert_eq!(
        session
            .read_agent(&c_rec.operation_id, 0, 1024)
            .await
            .unwrap()
            .status,
        OperationStatus::Cancelled
    );

    // Part B: Root turn normal completion cancels `OnParentComplete::Cancel` child while letting `Continue` finish!
    let root_work = session
        .submit(SubmitRequest {
            request_key: "root-turn".into(),
            blocks: vec![super::super::text_input("run children")],
        })
        .unwrap();
    parent_entered.notified().await;

    let mut r_cancel_child = spawn_req(&root_id, "cancel-on-complete", "cc");
    r_cancel_child.on_parent_complete = OnParentComplete::Cancel;
    let cc_rec = session.spawn_agent(r_cancel_child).await.unwrap();
    cancel_child_entered.notified().await;

    let mut r_cont_child = spawn_req(&root_id, "continue-on-complete", "cont");
    r_cont_child.on_parent_complete = OnParentComplete::Continue;
    let cont_rec = session.spawn_agent(r_cont_child).await.unwrap();
    continue_entered.notified().await;

    parent_release.notify_one();
    finished(&session, &root_work.work).await;
    session.wait_saved().await.unwrap();

    // `OnParentComplete::Cancel` child was cancelled; `Continue` child is STILL running!
    until(|| {
        session
            .agent_snapshot(&cc_rec.agent_id)
            .is_some_and(|s| s.active_operation_id.is_none())
    })
    .await;
    assert_eq!(
        session
            .read_agent(&cc_rec.operation_id, 0, 1024)
            .await
            .unwrap()
            .status,
        OperationStatus::Cancelled
    );
    assert!(
        session
            .agent_snapshot(&cont_rec.agent_id)
            .unwrap()
            .active_operation_id
            .is_some()
    );

    // Part C: Dropping caller's `spawn_agent` future does NOT orphan supervised task!
    let r_drop = spawn_req(&root_id, "dropped-sync-child", "dropped-sync");
    {
        let mut fut = Box::pin(session.spawn_agent(r_drop));
        let _ = futures_util::poll!(&mut fut);
    }
    // Wait until the supervised admission completes and appears on the session before close.
    until(|| {
        session
            .list_agents()
            .iter()
            .any(|a| a.name == "dropped-sync-child")
    })
    .await;
    // Part D: SessionHost::close cancels ALL tasks including `Continue` & dropped-sync children,
    // settles them before releasing OS lock, and leaves zero non-terminal rows in SQLite.
    let target = session.target();
    let conv_id = target.conversation_id().as_str().to_owned();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    // Verify directly in SQLite that the dropped-sync operation was supervised to terminal settlement.
    let store = host.inner.store.as_ref().unwrap();
    let ops = store.list_operations(&conv_id).unwrap();
    let dropped_sync_agent = store
        .list_agents(&conv_id)
        .unwrap()
        .into_iter()
        .find(|a| a.name == "dropped-sync-child")
        .expect("dropped-sync child persisted");
    let dropped_sync_op = ops
        .iter()
        .find(|op| op.target_agent_id == dropped_sync_agent.agent_id)
        .expect("dropped-sync operation persisted");
    assert!(
        dropped_sync_op.status.is_terminal(),
        "dropped-sync op must settle terminally, got {:?}",
        dropped_sync_op.status
    );
    assert!(
        ops.iter().all(|op| op.status.is_terminal()),
        "no operation may remain creating/running after close"
    );

    // Reopen immediately proves OS lock was released cleanly after all child tasks settled.
    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    assert_eq!(
        reopened
            .read_agent(&cont_rec.operation_id, 0, 1024)
            .await
            .unwrap()
            .status,
        OperationStatus::Cancelled
    );
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 8. SaveBlocked Isolation (AC11)
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// 9. Cross-Agent Repair & Edit Isolation (AC09)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_agent_repair_and_edit_isolation() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(|_, _| {
        Some(ScriptedGateway::simple("child ok"))
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    let b_rec = session
        .spawn_agent({
            let mut r = spawn_req(&root_id, "agent-b", "b");
            r.interaction = AgentInteraction::Reusable;
            r
        })
        .await
        .unwrap();
    let b_out = session
        .wait_agent_operation(&b_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();

    let b_snap = session.read_agent_materials(&b_out.agent_id).unwrap();
    let a_snap = session.read_agent_materials(&root_id).unwrap();

    // Put B into a repairable state (unpaired ToolCall).
    let mut b_blocks = b_snap.context.blocks().to_vec();
    b_blocks.push(ContextBlock::new(
        new_block_id(),
        BlockContent::ToolCall(ToolCallPayload::new(
            "read_file",
            serde_json::json!({"path": "x.txt"}),
        )),
        BlockMeta::default(),
    ));
    let b_v1 = session
        .edit_agent_materials(b_snap.version.clone(), b_blocks)
        .unwrap();
    session.wait_saved().await.unwrap();

    // Stale generation edit rejected without mutating.
    assert!(matches!(
        session.edit_agent_materials(b_snap.version, vec![]),
        Err(CoordinatorError::Application(
            ApplicationError::StaleMaterial
        ))
    ));

    // Root and child units share the exact same per-Session MediaVault instance.
    let coord = session.coordinator().unwrap();
    assert!(Arc::ptr_eq(
        &session.media_vault(),
        &coord.agent_media_vault(&root_id).unwrap()
    ));
    assert!(Arc::ptr_eq(
        &session.media_vault(),
        &coord.agent_media_vault(&b_out.agent_id).unwrap()
    ));

    // Cross-instance version rejected.
    let mut wrong_target_version = MaterialVersion {
        target: a_snap.version.target.clone(),
        agent_id: b_out.agent_id.clone(),
        generation: b_v1.generation,
    };
    let inspection_b = session.inspect_agent_repair(&b_out.agent_id, None).unwrap();
    assert_eq!(inspection_b.diagnosis.unpaired_count, 1);
    assert_eq!(inspection_b.unpaired_calls.len(), 1);
    assert_eq!(inspection_b.unpaired_calls[0].tool_name, "read_file");
    assert_eq!(
        inspection_b.auto_repair,
        crate::application::AutoRepairEligibility::Safe {
            adopt_original: false
        }
    );

    let plan_b: RepairPlan = session
        .prepare_agent_repair(&b_out.agent_id, RepairMode::RemoveUnpaired)
        .unwrap();
    assert_eq!(plan_b.base().agent_id, b_out.agent_id);

    // Cross-agent MaterialVersion and RepairPlan passed to root entrypoints must fail closed.
    assert!(matches!(
        session.edit(b_v1.clone(), vec![]),
        Err(ApplicationError::StaleMaterial)
    ));
    assert!(matches!(
        session.apply_repair(&plan_b),
        Err(ApplicationError::StaleMaterial)
    ));

    // Mutate B first so plan_b becomes stale -> rejected!
    let mut b_blocks2 = session
        .read_agent_materials(&b_out.agent_id)
        .unwrap()
        .context
        .blocks()
        .to_vec();
    b_blocks2.push(super::super::text_input("extra"));
    session
        .edit_agent_materials(b_v1.clone(), b_blocks2)
        .unwrap();
    session.wait_saved().await.unwrap();
    assert!(matches!(
        session.apply_agent_repair(plan_b),
        Err(CoordinatorError::Application(
            ApplicationError::StaleMaterial
        ))
    ));

    // Prepare fresh plan for B and apply -> succeeds!
    let fresh_plan_b = session
        .prepare_agent_repair(&b_out.agent_id, RepairMode::RemoveUnpaired)
        .unwrap();
    let repaired_ver = session.apply_agent_repair(fresh_plan_b).unwrap();
    session.wait_saved().await.unwrap();
    assert_eq!(
        session
            .inspect_agent_repair(&b_out.agent_id, None)
            .unwrap()
            .diagnosis
            .unpaired_count,
        0
    );

    // Entry agent A remains untouched and ready.
    assert_eq!(
        session
            .inspect_agent_repair(&root_id, None)
            .unwrap()
            .diagnosis
            .unpaired_count,
        0
    );

    // Stale instance version against reopened session rejected.
    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();
    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    // Force idle child material load on reopened session and confirm MediaVault remains shared.
    let _ = reopened.read_agent_materials(&b_out.agent_id).unwrap();
    let reopened_coord = reopened.coordinator().unwrap();
    assert!(Arc::ptr_eq(
        &reopened.media_vault(),
        &reopened_coord.agent_media_vault(&root_id).unwrap()
    ));
    assert!(Arc::ptr_eq(
        &reopened.media_vault(),
        &reopened_coord.agent_media_vault(&b_out.agent_id).unwrap()
    ));
    wrong_target_version.generation = repaired_ver.generation;
    assert!(matches!(
        reopened.edit_agent_materials(wrong_target_version, vec![]),
        Err(CoordinatorError::Application(
            ApplicationError::StaleInstance
        ))
    ));
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 10. ApprovalsHub Multi-Agent Origin Tagging & Cancellation Abort (AC08)
// ---------------------------------------------------------------------------
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_approval_carries_agent_origin_and_aborts_cleanly_on_cancel() {
    let root = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let ws_root = std::fs::canonicalize(ws.path()).unwrap();
    let host = SessionHost::new(Some(root.path().into()));

    let child_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::tool(
                "write_file",
                serde_json::json!({ "path": "out.txt", "content": "hello" }),
            ),
            ScriptedStep::text("wrote file"),
        ],
        "done",
    );
    let cancel_child_gw = ScriptedGateway::new(
        vec![ScriptedStep::tool(
            "write_file",
            serde_json::json!({ "path": "never.txt", "content": "x" }),
        )],
        "done",
    );

    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "writer-approve" => Some(child_gw.clone()),
        "writer-cancel" => Some(cancel_child_gw.clone()),
        _ => None,
    })));

    let mut def = definition();
    def.workspace_root = Some(ws_root.clone());
    def.tools = vec![WorkspaceTool::WriteFile];
    def.permission_mode = Some(PermissionMode::Ask);
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);

    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);
    let mut approvals_rx = session.connect_approvals();

    // A) Child requests approval -> tagged with child's (agent_id, agent_name, operation_id), approve -> succeeds!
    let approve_rec = session
        .spawn_agent(spawn_req(&root_id, "writer-approve", "write it"))
        .await
        .unwrap();

    let req1 = tokio::time::timeout(Duration::from_secs(5), approvals_rx.recv())
        .await
        .unwrap()
        .expect("approval request");
    assert_eq!(req1.agent_id, approve_rec.agent_id);
    assert_eq!(req1.agent_name, "writer-approve");
    assert_eq!(req1.operation_id, approve_rec.operation_id);
    assert!(matches!(req1.subject, ApprovalSubject::FileWrite { .. }));
    req1.reply.send(ApprovalDecision::Allow).unwrap();

    session.wait_background_tasks_settled().await;
    assert_eq!(
        session
            .read_agent(&approve_rec.operation_id, 0, 1024)
            .await
            .unwrap()
            .status,
        OperationStatus::Completed
    );
    assert_eq!(
        std::fs::read_to_string(ws_root.join("out.txt")).unwrap(),
        "hello"
    );

    // B) Cancel child while approval is pending -> aborts approval & settles Cancelled without writing file!
    until(|| session.status().active_work.is_none()).await;
    let cancel_rec = session
        .spawn_agent(spawn_req(&root_id, "writer-cancel", "write never"))
        .await
        .unwrap();

    let req2 = tokio::time::timeout(Duration::from_secs(5), approvals_rx.recv())
        .await
        .unwrap()
        .expect("second approval request");
    assert_eq!(req2.agent_id, cancel_rec.agent_id);
    assert_eq!(req2.agent_name, "writer-cancel");
    assert_eq!(req2.operation_id, cancel_rec.operation_id);

    let cancel_out = session
        .cancel_agent(&cancel_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(cancel_out.status, OperationStatus::Cancelled);
    // Reply channel is now closed because ToolPolicyProcessor aborted cleanly on cancellation!
    assert!(req2.reply.send(ApprovalDecision::Allow).is_err());
    assert!(!ws_root.join("never.txt").exists());

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 11. SaveBlocked Dual-Order Recovery (Root-First AND Outbox-First)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn save_blocked_recovery_both_root_first_and_outbox_first() {
    // --- Order A: Root saving::save fails first at Write, then child settles (`PendingCommit`). ---
    {
        let root = tempfile::tempdir().unwrap();
        let host = SessionHost::new(Some(root.path().into()));
        let child_entered = Arc::new(Notify::new());
        let child_release = Arc::new(Notify::new());

        let child_gw = ScriptedGateway::new(
            vec![ScriptedStep {
                entered: Some(child_entered.clone()),
                release: Some(child_release.clone()),
                response_text: Some("order-a child ok".into()),
                tool_calls: Vec::new(),
                capture_blocks: None,
                wait_for_cancel: false,
            }],
            "fallback",
        );
        host.set_test_gateway(Some(ScriptedGateway::simple("order-a root ok")));
        host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
            "order-a-child" => Some(child_gw.clone()),
            _ => None,
        })));

        let session = host
            .create(PreparedCreate::persistent(definition(), Context::new()))
            .await
            .unwrap();
        let root_id = entry_id(&session);

        // Start child in background and pause inside model invocation after `admit_operation`.
        let child_rec = session
            .spawn_agent(spawn_req(&root_id, "order-a-child", "work-a"))
            .await
            .unwrap();
        child_entered.notified().await;

        // Fail the NEXT root Write commit once.
        let root_fail_once = Arc::new(AtomicUsize::new(0));
        let root_fail_c = root_fail_once.clone();
        session.set_writer_fault_hook(Some(Arc::new(move |stage| {
            if stage == CommitStage::Write && root_fail_c.fetch_add(1, Ordering::SeqCst) == 0 {
                FaultAction::Fail(std::io::Error::other("injected root write error"))
            } else {
                FaultAction::Continue
            }
        })));

        let w = session.submit(request("root-a-1")).unwrap();
        finished(&session, &w.work).await;
        until(|| matches!(session.status().save, SaveStatus::SaveBlocked { .. })).await;

        // Now release child while root retains `WriterState::pending` (`PendingWriterKind::RootCommit`).
        child_release.notify_one();
        until(|| {
            session
                .agent_snapshot(&child_rec.agent_id)
                .is_some_and(|s| s.active_operation_id.is_none())
        })
        .await;

        // Clear fault and call retry_save(): must resolve root commit FIRST, then deferred child outbox!
        session.set_writer_fault_hook(None);
        let save_status = session.retry_save().await.unwrap();
        assert!(matches!(save_status, SaveStatus::Saved { .. }));

        let target = session.target();
        host.close(&target, ClosePolicy::Save).await.unwrap();

        let reopened = host.open(target.conversation_id().clone()).await.unwrap();
        let child_read = reopened
            .read_agent(&child_rec.operation_id, 0, 1024)
            .await
            .unwrap();
        assert_eq!(child_read.status, OperationStatus::Completed);
        assert_eq!(child_read.page.content, "order-a child ok");
        assert!(
            reopened
                .read_agent_materials(&root_id)
                .unwrap()
                .context
                .blocks()
                .iter()
                .any(|b| format!("{:?}", b.content()).contains("order-a root ok"))
        );
        host.close(&reopened.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }

    // --- Order B: Child commit_outbox fails first at Write, then root turn finishes (`PendingCommit`). ---
    {
        let root = tempfile::tempdir().unwrap();
        let host = SessionHost::new(Some(root.path().into()));
        let root_entered = Arc::new(Notify::new());
        let root_release = Arc::new(Notify::new());
        let child_entered = Arc::new(Notify::new());
        let child_release = Arc::new(Notify::new());

        let main_gw = ScriptedGateway::new(
            vec![ScriptedStep {
                entered: Some(root_entered.clone()),
                release: Some(root_release.clone()),
                response_text: Some("order-b root ok".into()),
                tool_calls: Vec::new(),
                capture_blocks: None,
                wait_for_cancel: false,
            }],
            "fallback",
        );
        let child_gw = ScriptedGateway::new(
            vec![ScriptedStep {
                entered: Some(child_entered.clone()),
                release: Some(child_release.clone()),
                response_text: Some("order-b child ok".into()),
                tool_calls: Vec::new(),
                capture_blocks: None,
                wait_for_cancel: false,
            }],
            "fallback",
        );
        host.set_test_gateway(Some(main_gw));
        host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
            "order-b-child" => Some(child_gw.clone()),
            _ => None,
        })));

        let session = host
            .create(PreparedCreate::persistent(definition(), Context::new()))
            .await
            .unwrap();
        let root_id = entry_id(&session);

        // Submit root turn FIRST while session is healthy, and pause inside model invocation.
        let w = session.submit(request("root-b-1")).unwrap();
        root_entered.notified().await;

        let child_rec = session
            .spawn_agent(spawn_req(&root_id, "order-b-child", "work-b"))
            .await
            .unwrap();
        child_entered.notified().await;

        let outbox_fail_once = Arc::new(AtomicUsize::new(0));
        let outbox_fail_c = outbox_fail_once.clone();
        session.set_writer_fault_hook(Some(Arc::new(move |stage| {
            if stage == CommitStage::Write && outbox_fail_c.fetch_add(1, Ordering::SeqCst) == 0 {
                FaultAction::Fail(std::io::Error::other("injected outbox write error"))
            } else {
                FaultAction::Continue
            }
        })));

        // Child fails `commit_outbox` at Write -> `WriterState::pending_outbox` is active.
        child_release.notify_one();
        until(|| matches!(session.status().save, SaveStatus::SaveBlocked { .. })).await;

        // Now release in-flight root turn -> `saving::save` fails with `PendingCommit`
        // (`pending_attempted` must reset to `false` so retry refreshes revision after outbox!).
        root_release.notify_one();
        finished(&session, &w.work).await;
        until(|| {
            session.pending_commit_id().is_some()
                && matches!(session.status().save, SaveStatus::SaveBlocked { .. })
        })
        .await;

        // Clear fault and call retry_save(): must clear child outbox FIRST, then refresh & save root!
        session.set_writer_fault_hook(None);
        let save_status = session.retry_save().await.unwrap();
        assert!(matches!(save_status, SaveStatus::Saved { .. }));

        let target = session.target();
        host.close(&target, ClosePolicy::Save).await.unwrap();

        let reopened = host.open(target.conversation_id().clone()).await.unwrap();
        let child_read = reopened
            .read_agent(&child_rec.operation_id, 0, 1024)
            .await
            .unwrap();
        assert_eq!(child_read.status, OperationStatus::Completed);
        assert_eq!(child_read.page.content, "order-b child ok");
        assert!(
            reopened
                .read_agent_materials(&root_id)
                .unwrap()
                .context
                .blocks()
                .iter()
                .any(|b| format!("{:?}", b.content()).contains("order-b root ok"))
        );
        host.close(&reopened.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }
}

// ---------------------------------------------------------------------------
// 12. Concurrent `message_agent` to Same Idle `Reusable` Agent
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// 13. `message_agent` Enforces `max_rounds` & Rejects `timeout_secs > target`
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn message_agent_enforces_max_rounds_and_rejects_timeout_widening() {
    let root = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let ws_root = std::fs::canonicalize(ws.path()).unwrap();
    std::fs::write(ws_root.join("note.txt"), "hello").unwrap();

    let host = SessionHost::new(Some(root.path().into()));
    let child_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::text("boot ok"),
            // Message turn tries 2 rounds (tool + text), but `max_rounds = Some(1)` stops after round 1!
            ScriptedStep::tool("read_file", serde_json::json!({ "path": "note.txt" })),
            ScriptedStep::text("should never reach round 2"),
        ],
        "fallback",
    );
    let child_calls = child_gw.calls.clone();

    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "bounded-child" => Some(child_gw.clone()),
        _ => None,
    })));

    let mut def = definition();
    def.workspace_root = Some(ws_root);
    def.tools = vec![WorkspaceTool::ReadFile];
    def.permission_mode = Some(PermissionMode::ReadOnly);
    def.work_timeout_secs = None;
    def.max_model_rounds = Some(6);
    def.max_tool_calls = Some(6);

    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    let mut spawn = spawn_req(&root_id, "bounded-child", "boot");
    spawn.interaction = AgentInteraction::Reusable;
    spawn.narrowing = ChildNarrowingRequest {
        work_timeout_secs: Some(5),
        max_model_rounds: Some(4),
        ..Default::default()
    };
    let boot_rec = session.spawn_agent(spawn).await.unwrap();
    let boot_out = session
        .wait_agent_operation(&boot_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(boot_out.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(child_calls.load(Ordering::SeqCst), 1);

    // 1) timeout_secs (10) > target.work_timeout_secs (5) must fail even though root has None!
    let widen_req = MessageAgentRequest {
        caller_agent_id: root_id.clone(),
        caller_operation_id: None,
        source_block_id: None,
        target_agent_id: boot_out.agent_id.clone(),
        prompt: "too long".into(),
        on_parent_complete: OnParentComplete::Continue,
        timeout_secs: Some(10),
        max_rounds: None,
        coalesce_key: None,
    };
    assert!(matches!(
        session.message_agent(widen_req).await,
        Err(CoordinatorError::CapabilityMismatch(_))
    ));

    // 2) max_rounds = Some(1) limits the child turn to 1 model round (interrupted before round 2!).
    let bounded_req = MessageAgentRequest {
        caller_agent_id: root_id,
        caller_operation_id: None,
        source_block_id: None,
        target_agent_id: boot_out.agent_id,
        prompt: "read then stop".into(),
        on_parent_complete: OnParentComplete::Continue,
        timeout_secs: Some(5),
        max_rounds: Some(1),
        coalesce_key: None,
    };
    let msg_rec = session.message_agent(bounded_req).await.unwrap();
    let msg_out = session
        .wait_agent_operation(&msg_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(msg_out.status, OperationStatus::Failed);
    session.wait_settled().await.unwrap();
    // Boot took 1 call, bounded message took ONLY 1 call (never reached round 2).
    assert_eq!(child_calls.load(Ordering::SeqCst), 2);

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 14. Transient Session Without `context_window` Receives Mid-Turn Injection
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// 15. `InboxDrainHandle::restore_drained` Preserves Events on Failed Submit
// ---------------------------------------------------------------------------
#[test]
fn inbox_drain_restore_on_failed_submit_preserves_events() {
    use tars_execution::events::InboxDrainHandle;

    let handle = InboxDrainHandle::with_initial(
        vec![
            tars_execution::events::InboxEvent {
                event_id: 1,
                session_id: "01900000-0000-7000-8000-000000000001".into(),
                target_agent_id: "01900000-0000-7000-8000-000000000002".into(),
                priority: EventPriority::Normal,
                source_kind: EventSourceKind::AgentOperation,
                source_id: "op-1".into(),
                coalesce_key: Some("k".into()),
                wake_policy: WakePolicy::WakeIfIdle,
                payload_json: "{\"msg\":\"old\"}".into(),
                state: tars_execution::events::EventDeliveryState::Pending,
                claimed_op_id: None,
                created_at_ms: 100,
                delivered_at_ms: None,
            },
            tars_execution::events::InboxEvent {
                event_id: 2,
                session_id: "01900000-0000-7000-8000-000000000001".into(),
                target_agent_id: "01900000-0000-7000-8000-000000000002".into(),
                priority: EventPriority::Normal,
                source_kind: EventSourceKind::AgentOperation,
                source_id: "op-2".into(),
                coalesce_key: Some("k".into()),
                wake_policy: WakePolicy::WakeIfIdle,
                payload_json: "{\"msg\":\"new\"}".into(),
                state: tars_execution::events::EventDeliveryState::Pending,
                claimed_op_id: None,
                created_at_ms: 200,
                delivered_at_ms: None,
            },
        ],
        4096,
    );

    let drained = handle.drain_notification_detailed().unwrap();
    assert_eq!(handle.pending_count(), 0);
    assert_eq!(drained.consumed.delivered_ids, vec![2]);
    assert_eq!(drained.consumed.dropped_ids, vec![1]);

    // Simulated submit failure restores both events and clears consumed state.
    handle.restore_drained(&drained);
    assert_eq!(handle.pending_count(), 2);
    assert!(handle.consumed_snapshot().delivered_ids.is_empty());
    assert!(handle.consumed_snapshot().dropped_ids.is_empty());

    // Subsequent drain delivers them cleanly.
    let re_drained = handle.drain_notification_detailed().unwrap();
    assert_eq!(re_drained.consumed.delivered_ids, vec![2]);
    assert_eq!(re_drained.consumed.dropped_ids, vec![1]);
    assert_eq!(handle.pending_count(), 0);
}

// ---------------------------------------------------------------------------
// 16. `wait_settled`, `cancel_all_active`, Root Wakeup Events, and Lock-Free Reads
// ---------------------------------------------------------------------------
#[tokio::test]
async fn managed_session_cancel_agent_operation_cancels_active_suppresses_wake_and_is_idempotent() {
    let store_dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store_dir.path().into()));
    let child_entered = Arc::new(Notify::new());
    let root_calls = Arc::new(AtomicUsize::new(0));
    let root_calls_gw = root_calls.clone();

    let root_gw: Arc<dyn ModelGateway> = ScriptedGateway::new(vec![], "root-unused");
    let root_gw_count = Arc::new(CountingGateway {
        inner: root_gw,
        calls: root_calls_gw,
    });
    let child_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(child_entered.clone()),
            release: None,
            response_text: None,
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: true,
        }],
        "done",
    );

    host.set_test_gateway(Some(root_gw_count));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| {
        (name == "worker").then_some(child_gw.clone())
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    // Unknown operation returns ApplicationError::UnknownOperation.
    let unknown = session.cancel_agent_operation("missing-op").await;
    assert!(
        matches!(unknown, Err(ApplicationError::UnknownOperation(ref id)) if id == "missing-op"),
        "expected UnknownOperation, got {unknown:?}"
    );

    let rec = session
        .spawn_agent(spawn_req(&root_id, "worker", "work"))
        .await
        .unwrap();
    child_entered.notified().await;

    // First cancel_agent_operation returns Ok(true) and suppresses wakeup.
    let first = session
        .cancel_agent_operation(&rec.operation_id)
        .await
        .unwrap();
    assert!(first);

    // Second cancel_agent_operation on the now-terminal operation returns Ok(false).
    let second = session
        .cancel_agent_operation(&rec.operation_id)
        .await
        .unwrap();
    assert!(!second);

    // Settle and verify no zombie root wakeup ran.
    session.wait_settled().await.unwrap();
    assert_eq!(root_calls.load(Ordering::SeqCst), 0);

    // Closed session returns ApplicationError::Closed.
    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();
    let closed_err = session.cancel_agent_operation(&rec.operation_id).await;
    assert!(
        matches!(closed_err, Err(ApplicationError::Closed)),
        "expected Closed, got {closed_err:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_spawn_agent_batch_enforces_atomic_concurrency_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let host = SessionHost::new(Some(store));

    let entered_1 = Arc::new(Notify::new());
    let entered_2 = Arc::new(Notify::new());
    let release_1 = Arc::new(Notify::new());
    let release_2 = Arc::new(Notify::new());
    let held_gw = ScriptedGateway::new(
        vec![
            ScriptedStep {
                entered: Some(entered_1.clone()),
                release: Some(release_1.clone()),
                response_text: Some("child 1 done".into()),
                tool_calls: Vec::new(),
                capture_blocks: None,
                wait_for_cancel: false,
            },
            ScriptedStep {
                entered: Some(entered_2.clone()),
                release: Some(release_2.clone()),
                response_text: Some("child 2 done".into()),
                tool_calls: Vec::new(),
                capture_blocks: None,
                wait_for_cancel: false,
            },
        ],
        "fallback",
    );
    host.set_test_gateway(Some(ScriptedGateway::simple("unused")));
    host.set_test_agent_gateway(Some(Arc::new(move |_, _| Some(held_gw.clone()))));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.set_coordinator_config(CoordinatorSettings {
        max_concurrent_per_agent: 2,
        max_concurrent_per_session: 4,
        max_depth: 1,
        ..CoordinatorSettings::default()
    });
    let root_id = entry_id(&session);

    let make_req = |idx: usize| {
        let mut req = spawn_req(&root_id, &format!("worker-{idx}"), &format!("task {idx}"));
        req.source_block_id = Some(format!("blk-conc-{idx}"));
        req
    };
    let (r0, r1, r2, r3) = tokio::join!(
        session.spawn_agent(make_req(0)),
        session.spawn_agent(make_req(1)),
        session.spawn_agent(make_req(2)),
        session.spawn_agent(make_req(3)),
    );
    let results = [r0, r1, r2, r3];
    let succeeded = results.iter().filter(|res| res.is_ok()).count();
    let rejected = results
        .iter()
        .filter(|res| {
            matches!(
                res,
                Err(CoordinatorError::AgentConcurrencyLimit { limit: 2 })
            )
        })
        .count();
    assert_eq!(succeeded, 2, "expected exact 2 admissions under limit=2");
    assert_eq!(rejected, 2, "expected 2 atomic concurrency rejections");

    entered_1.notified().await;
    entered_2.notified().await;
    release_1.notify_one();
    release_2.notify_one();
    session.wait_settled().await.unwrap();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

struct CountingGateway {
    inner: Arc<dyn ModelGateway>,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl ModelGateway for CountingGateway {
    async fn invoke(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.invoke(request, control).await
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_agent_shares_skill_registry_gating_and_instruction_dirs() {
    use causa::kernel::current_tools;
    use tars_catalog::skills::LOAD_SKILL_TOOL_NAME;

    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let ws = temp.path().join("ws");
    let skills_dir = temp.path().join("skills");
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::create_dir_all(ws.join("sub2")).unwrap();
    std::fs::create_dir_all(skills_dir.join("alpha")).unwrap();
    std::fs::write(ws.join("sub/AGENTS.md"), "SUB_RULES\n").unwrap();
    std::fs::write(ws.join("sub/file.txt"), "hello sub\n").unwrap();
    std::fs::write(ws.join("sub2/AGENTS.md"), "SUB2_RULES\n").unwrap();
    std::fs::write(ws.join("sub2/file.txt"), "hello sub2\n").unwrap();
    std::fs::write(
        skills_dir.join("alpha/SKILL.md"),
        "---\nname: alpha\ndescription: Alpha skill\n---\nALPHA_CHILD_BODY\n",
    )
    .unwrap();
    let ws_canon = ws.canonicalize().unwrap();
    let skills_canon = skills_dir.canonicalize().unwrap();

    // Case A (`skills_enabled = true`): child inherits session `skill_registry` for `load_skill`
    // and deduplicates `discovered_instruction_dirs` with the entry agent.
    {
        let host = SessionHost::new(Some(store_dir.join("a")));
        let root_gw = ScriptedGateway::new(
            vec![
                ScriptedStep::tool("read_file", serde_json::json!({ "path": "sub/file.txt" })),
                ScriptedStep::text("root read sub"),
            ],
            "root fallback",
        );
        let child_captured = Arc::new(Mutex::new(Vec::<ContextBlock>::new()));
        let child_gw = ScriptedGateway::new(
            vec![
                ScriptedStep::tool("load_skill", serde_json::json!({ "name": "alpha" })),
                ScriptedStep::tool("read_file", serde_json::json!({ "path": "sub/file.txt" })),
                ScriptedStep::tool("read_file", serde_json::json!({ "path": "sub2/file.txt" })),
                ScriptedStep {
                    entered: None,
                    release: None,
                    response_text: Some("child done".into()),
                    tool_calls: Vec::new(),
                    capture_blocks: Some(child_captured.clone()),
                    wait_for_cancel: false,
                },
            ],
            "child fallback",
        );
        host.set_test_gateway(Some(root_gw));
        host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
            "worker" => Some(child_gw.clone()),
            _ => None,
        })));

        let mut def = definition();
        def.workspace_root = Some(ws_canon.clone());
        def.tools = vec![WorkspaceTool::ReadFile];
        def.permission_mode = Some(PermissionMode::FullAccess);
        def.max_model_rounds = Some(6);
        def.max_tool_calls = Some(6);
        def.prelude.skills_enabled = true;
        def.prelude.include_workspace_skills = false;
        def.prelude.skill_dirs = vec![skills_canon.clone()];

        let session = host
            .create(PreparedCreate::prepare_persistent(def, None).unwrap())
            .await
            .unwrap();
        let root_id = entry_id(&session);

        // Root discovers `sub/AGENTS.md` first.
        let r = session.submit(request("read sub/file.txt")).unwrap();
        finished(&session, &r.work).await;
        session.wait_saved().await.unwrap();

        let child = session
            .spawn_agent(spawn_req(&root_id, "worker", "inspect alpha skill"))
            .await
            .unwrap();
        until(|| {
            session
                .agent_snapshot(&child.agent_id)
                .is_some_and(|s| s.active_operation_id.is_none())
        })
        .await;

        let captured = child_captured.lock().unwrap().clone();
        assert!(
            current_tools(&captured)
                .iter()
                .any(|t| t.name == LOAD_SKILL_TOOL_NAME),
            "child must expose load_skill when skills_enabled=true"
        );
        let serialized = format!("{captured:?}");
        assert!(
            serialized.contains("ALPHA_CHILD_BODY"),
            "child load_skill must load session skill body: {serialized}"
        );
        assert!(
            !serialized.contains("SUB_RULES"),
            "child must not re-inject sub/AGENTS.md already discovered by root: {serialized}"
        );
        assert!(
            serialized.contains("SUB2_RULES"),
            "child must inject newly touched sub2/AGENTS.md: {serialized}"
        );
        assert!(
            session
                .entry
                .discovered_instruction_dirs
                .lock()
                .unwrap()
                .contains(std::path::Path::new("sub2")),
            "child discovery must record sub2 in shared entry discovered_instruction_dirs"
        );

        host.close(&session.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }

    // Case B (`skills_enabled = false`): child must NOT inherit `skill_registry` or `load_skill`.
    {
        let host = SessionHost::new(Some(store_dir.join("b")));
        let child_captured = Arc::new(Mutex::new(Vec::<ContextBlock>::new()));
        let child_gw = ScriptedGateway::new(
            vec![ScriptedStep {
                entered: None,
                release: None,
                response_text: Some("no skills".into()),
                tool_calls: Vec::new(),
                capture_blocks: Some(child_captured.clone()),
                wait_for_cancel: false,
            }],
            "child fallback",
        );
        host.set_test_gateway(Some(ScriptedGateway::simple("root ok")));
        host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
            "disabled-worker" => Some(child_gw.clone()),
            _ => None,
        })));

        let mut def = definition();
        def.workspace_root = Some(ws_canon);
        def.prelude.skills_enabled = false;
        def.prelude.include_workspace_skills = false;
        def.prelude.skill_dirs = vec![skills_canon];

        let session = host
            .create(PreparedCreate::prepare_persistent(def, None).unwrap())
            .await
            .unwrap();
        let root_id = entry_id(&session);

        let child = session
            .spawn_agent(spawn_req(&root_id, "disabled-worker", "check tools"))
            .await
            .unwrap();
        until(|| {
            session
                .agent_snapshot(&child.agent_id)
                .is_some_and(|s| s.active_operation_id.is_none())
        })
        .await;

        let captured = child_captured.lock().unwrap().clone();
        assert!(
            !current_tools(&captured)
                .iter()
                .any(|t| t.name == LOAD_SKILL_TOOL_NAME),
            "child must not expose load_skill when skills_enabled=false"
        );

        host.close(&session.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn root_agent_snapshot_reads_single_source_entry_unit() {
    use causa::kernel::ModelUsage;

    struct UsageGateGateway {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }
    #[async_trait::async_trait]
    impl ModelGateway for UsageGateGateway {
        async fn invoke(
            &self,
            _: &ModelRequest,
            control: &CallControl,
        ) -> Result<ModelOutput, ModelInvokeError> {
            self.entered.notify_one();
            tokio::select! {
                _ = self.release.notified() => {}
                _ = control.cancellation_token().cancelled() => {
                    return Err(ModelInvokeError::new(
                        ModelInvokeErrorKind::Cancelled,
                        "cancelled",
                    ));
                }
            }
            let mut out = ModelOutput::new(
                ModelResponse {
                    items: vec![ModelItem::text("usage ok")],
                },
                ModelStopReason::EndTurn,
            );
            out.usage = Some(ModelUsage::new(42, 18));
            Ok(out)
        }
    }

    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    host.set_test_gateway(Some(Arc::new(UsageGateGateway {
        entered: entered.clone(),
        release: release.clone(),
    })));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    let initial = session.agent_snapshot(&root_id).expect("root snapshot");
    assert_eq!(initial.material_revision, 1);
    assert_eq!(initial.generation, 0);
    assert_eq!(initial.active_operation_id, None);
    assert_eq!(initial.usage.conversation.calls.total(), 0);
    assert_eq!(session.list_agents(), vec![initial]);

    let receipt = session.submit(request("track root")).unwrap();
    entered.notified().await;

    let during = session.agent_snapshot(&root_id).expect("root snapshot");
    assert_eq!(
        during.active_operation_id.as_deref(),
        Some(receipt.work.turn_id.0.as_str())
    );
    assert_eq!(session.list_agents(), vec![during]);

    release.notify_one();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();

    let after = session.agent_snapshot(&root_id).expect("root snapshot");
    assert_eq!(after.active_operation_id, None);
    assert_eq!(after.material_revision, 2);
    assert_eq!(after.generation, 1);
    assert_eq!(after.usage.conversation.calls.succeeded, 1);
    assert_eq!(after.usage.conversation.tokens.input_tokens, 42);
    assert_eq!(after.usage.conversation.tokens.output_tokens, 18);
    assert_eq!(session.list_agents(), vec![after]);

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dp01_legacy_sqlite_sync_rows_reopen_read_dedup_replay_and_reject_corrupt_mode() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    let root_gw = ScriptedGateway::simple("root ok");
    let child_gw = ScriptedGateway::simple("legacy sync result");
    host.set_test_gateway(Some(root_gw));
    let child_calls = child_gw.calls.clone();
    host.set_test_agent_gateway(Some(Arc::new(move |_, _| Some(child_gw.clone()))));

    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);
    let mut req = spawn_req(&root_id, "legacy-sync-worker", "run legacy task");
    req.source_block_id = Some("blk-legacy-sync".into());
    let rec = session.spawn_agent(req.clone()).await.unwrap();
    let out = session
        .wait_agent_operation(&rec.operation_id)
        .await
        .unwrap();
    assert_eq!(out.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();
    let target = session.target();
    let conv_id = target.conversation_id().clone();
    host.close(&target, ClosePolicy::Save).await.unwrap();
    assert_eq!(child_calls.load(Ordering::SeqCst), 1);

    // Mutate persisted SQLite v9 row to historical `execution_mode = 'sync'` and add an in-flight
    // `'sync'` row to verify reopen reconciliation, `read_agent`, and source-block dedup replay.
    let stale_sync_op_id = uuid::Uuid::now_v7().to_string();
    {
        let conn = rusqlite::Connection::open(dir.path().join("tars.db")).unwrap();
        conn.execute(
            "UPDATE operations SET execution_mode = 'sync' WHERE session_id = ?1 AND operation_id = ?2",
            rusqlite::params![conv_id.as_str(), &rec.operation_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO operations (
                operation_id, session_id, target_agent_id, parent_operation_id, parent_agent_id,
                source_block_id, dedup_fingerprint, execution_mode, on_parent_complete,
                depth, status, input_json, created_at_ms
             ) VALUES (?1, ?2, ?3, NULL, ?2, NULL, NULL, 'sync', 'continue', 1, 'running', '{}', 5000)",
            rusqlite::params![&stale_sync_op_id, conv_id.as_str(), &rec.agent_id],
        )
        .unwrap();
    }

    let reopened = host.open(conv_id.clone()).await.unwrap();
    let page = reopened
        .read_agent(&rec.operation_id, 0, 1024)
        .await
        .unwrap();
    assert_eq!(page.status, OperationStatus::Completed);
    assert_eq!(page.page.content, "legacy sync result");

    let stale_page = reopened
        .read_agent(&stale_sync_op_id, 0, 1024)
        .await
        .unwrap();
    assert_eq!(stale_page.status, OperationStatus::Interrupted);

    let replayed = reopened.spawn_agent(req).await.unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.operation_id, rec.operation_id);
    assert_eq!(child_calls.load(Ordering::SeqCst), 1);
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // Counterexample: corrupting `execution_mode` to an unknown string fails closed on inspection/read.
    {
        let conn = rusqlite::Connection::open(dir.path().join("tars.db")).unwrap();
        conn.execute_batch("PRAGMA ignore_check_constraints = ON;")
            .unwrap();
        conn.execute(
            "UPDATE operations SET execution_mode = 'bogus' WHERE session_id = ?1 AND operation_id = ?2",
            rusqlite::params![conv_id.as_str(), &rec.operation_id],
        )
        .unwrap();
    }
    let err = host
        .inspect_agent(&conv_id, &rec.agent_id)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("unknown operation execution mode: 'bogus'"),
        "expected fail-closed InvalidDatabase error, got: {err}"
    );
}
