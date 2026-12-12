use super::*;
use causa::kernel::{
    CancellationToken, RoundId, ToolCallContext, ToolCallPayload, ToolDefinition, ToolDescription,
    TurnId,
};

struct RecordingToolProgressPort;

impl ToolProgressPort for RecordingToolProgressPort {
    fn waiting(&self, _call: &causa::kernel::ToolCallContext) {}

    fn running(&self, _call: &causa::kernel::ToolCallContext) {}

    fn returned(&self, _call: &causa::kernel::ToolCallContext, _status: ToolResultStatus) {}

    fn record_permission_decision(
        &self,
        _call: &causa::kernel::ToolCallContext,
        _invocation: &InvocationId,
        _decision: PermissionDecision,
    ) {
    }

    fn spawn_blocking_erased(
        &self,
        operation: tars_kernel::ports::BoxedBlockingJob,
    ) -> tars_kernel::ports::BoxedBlockingJoin {
        let handle = tokio::task::spawn_blocking(operation);
        Box::pin(async move {
            handle
                .await
                .map_err(|_| tars_kernel::ports::BlockingTaskError)
        })
    }
}

struct MockWriteTool;

#[async_trait]
impl ManagedTool for MockWriteTool {
    fn classify(&self, _arguments: &serde_json::Value) -> ToolCallIntent {
        ToolCallIntent {
            class: ToolPermissionClass::BuiltinWrite,
            command_subject: None,
        }
    }

    fn approval_preview(
        &self,
        _call: &ToolCallContext,
        _prepared: &PreparedCall,
    ) -> Option<ApprovalPreview> {
        Some(ApprovalPreview::FileWrite {
            path: "notes.txt".into(),
            action: tars_kernel::policy::WriteAction::Created,
            diff: "+hello\n".into(),
        })
    }
}

#[tokio::test]
async fn with_origin_populates_approval_request_and_aborts_cleanly_on_cancellation() {
    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let work = WorkRef {
        conversation_id: "01900000-0000-7000-8000-000000000001".into(),
        turn_id: turn_id.clone(),
    };
    let origin = ApprovalOrigin::new(
        "01900000-0000-7000-8000-000000000002",
        "explore",
        "01900000-0000-7000-8000-000000000003",
    );

    let reporter: Arc<dyn ToolProgressPort> = Arc::new(RecordingToolProgressPort);
    let perm_hub = Arc::new(PermissionHub::new(PermissionMode::Ask));
    let mut rx = perm_hub.connect_approvals();
    let processor = ToolPolicyProcessor::new(work, reporter, perm_hub).with_origin(origin);

    let managed: Arc<dyn ManagedTool> = Arc::new(MockWriteTool);
    let bound_tools = [ToolDescription::new(ToolDefinition::new(
        "mock_write",
        "mock write",
        serde_json::json!({"type": "object"}),
    ))
    .with_meta(managed)];

    // Case 1: origin fields are populated on ApprovalRequest
    let call_id = BlockId::new(uuid::Uuid::now_v7());
    let call = ToolCallContext::new(
        call_id,
        ToolCallPayload::new("mock_write", serde_json::json!({})),
    );
    let mut batch = ToolBatch::new(vec![call]).unwrap();
    let declaration_order = [call_id];
    let control = CallControl::new(CancellationToken::new(), None);
    let ctx = ProcessorContext::new(&turn_id, RoundId(0), &declaration_order, &control)
        .with_tools(&bound_tools);

    let approve_task = tokio::spawn(async move {
        let req = rx.recv().await.expect("approval request received");
        assert_eq!(req.agent_id, "01900000-0000-7000-8000-000000000002");
        assert_eq!(req.agent_name, "explore");
        assert_eq!(req.operation_id, "01900000-0000-7000-8000-000000000003");
        req.reply.send(ApprovalDecision::Allow).unwrap();
        rx
    });

    processor.process(&mut batch, &ctx).await.unwrap();
    let mut rx = approve_task.await.unwrap();

    // Case 2: cancellation aborts pending approval wait cleanly
    let call_id2 = BlockId::new(uuid::Uuid::now_v7());
    let call2 = ToolCallContext::new(
        call_id2,
        ToolCallPayload::new("mock_write", serde_json::json!({})),
    );
    let mut batch2 = ToolBatch::new(vec![call2]).unwrap();
    let declaration_order2 = [call_id2];
    let token = CancellationToken::new();
    let control2 = CallControl::new(token.clone(), None);
    let ctx2 = ProcessorContext::new(&turn_id, RoundId(1), &declaration_order2, &control2)
        .with_tools(&bound_tools);

    let cancel_task = tokio::spawn(async move {
        let _held_req = rx.recv().await.expect("second approval request received");
        token.cancel();
        rx
    });

    processor.process(&mut batch2, &ctx2).await.unwrap();
    let _rx = cancel_task.await.unwrap();
    assert!(batch2.results().is_empty());
}

#[derive(Default)]
struct CapturingToolProgressPort {
    decisions: std::sync::Mutex<Vec<PermissionDecision>>,
}

impl ToolProgressPort for CapturingToolProgressPort {
    fn waiting(&self, _call: &ToolCallContext) {}

    fn running(&self, _call: &ToolCallContext) {}

    fn returned(&self, _call: &ToolCallContext, _status: ToolResultStatus) {}

    fn record_permission_decision(
        &self,
        _call: &ToolCallContext,
        _invocation: &InvocationId,
        decision: PermissionDecision,
    ) {
        self.decisions.lock().unwrap().push(decision);
    }

    fn spawn_blocking_erased(
        &self,
        operation: tars_kernel::ports::BoxedBlockingJob,
    ) -> tars_kernel::ports::BoxedBlockingJoin {
        let handle = tokio::task::spawn_blocking(operation);
        Box::pin(async move {
            handle
                .await
                .map_err(|_| tars_kernel::ports::BlockingTaskError)
        })
    }
}

struct MockCommandTool;

#[async_trait]
impl ManagedTool for MockCommandTool {
    fn classify(&self, arguments: &serde_json::Value) -> ToolCallIntent {
        let command_subject = arguments
            .get("command")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        ToolCallIntent {
            class: ToolPermissionClass::BuiltinCommand,
            command_subject,
        }
    }

    fn approval_preview(
        &self,
        call: &ToolCallContext,
        _prepared: &PreparedCall,
    ) -> Option<ApprovalPreview> {
        let command = call
            .input
            .arguments
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        Some(ApprovalPreview::Command {
            command,
            workdir: ".".into(),
            timeout_secs: 10,
            target: CommandPreviewTarget::Sandboxed {
                network: tars_kernel::definition::CommandNetwork::None,
            },
        })
    }
}

struct RecordingWorkspaceAppender {
    observed_expected: std::sync::Mutex<Vec<Option<String>>>,
}

impl crate::ports::WorkspaceRulesAppender for RecordingWorkspaceAppender {
    fn append_workspace_rules(
        &self,
        _workspace_root: &std::path::Path,
        expected_trusted_text: Option<&str>,
        new_rules: &[crate::rules::CommandRule],
    ) -> Result<crate::ports::WorkspaceAppendOutcome, crate::ports::WorkspaceAppendError> {
        let mut history = self.observed_expected.lock().unwrap();
        history.push(expected_trusted_text.map(str::to_owned));
        let prev = expected_trusted_text.unwrap_or("version = 1\n");
        let new_raw_text = format!("{prev}# appended-{}\n", history.len());
        Ok(crate::ports::WorkspaceAppendOutcome {
            new_raw_text,
            added_rules: new_rules.to_vec(),
        })
    }
}

#[tokio::test]
async fn pg01_pg02_derived_child_hub_clamps_live_mode_and_redecides_after_prepare() {
    let root_hub = Arc::new(PermissionHub::new(PermissionMode::WorkspaceAccess));
    assert_eq!(root_hub.mode_ceiling(), None);
    assert_eq!(root_hub.get(), (PermissionMode::WorkspaceAccess, 0));

    let child_general = Arc::new(root_hub.derive_child(PermissionMode::WorkspaceAccess));
    let child_readonly = Arc::new(root_hub.derive_child(PermissionMode::ReadOnly));
    let grandchild = child_general.derive_child(PermissionMode::Ask);

    assert_eq!(
        child_general.mode_ceiling(),
        Some(PermissionMode::WorkspaceAccess)
    );
    assert_eq!(
        child_readonly.mode_ceiling(),
        Some(PermissionMode::ReadOnly)
    );
    assert_eq!(grandchild.mode_ceiling(), Some(PermissionMode::Ask));
    assert_eq!(grandchild.view().mode_ceiling(), Some(PermissionMode::Ask));

    // Derived child hubs cannot widen or mutate the shared root mode via `set`.
    assert_eq!(
        child_readonly.set(PermissionMode::FullAccess),
        (PermissionMode::ReadOnly, 0)
    );
    assert_eq!(root_hub.get(), (PermissionMode::WorkspaceAccess, 0));

    // Widening root to FullAccess keeps every derived child clamped to its own ceiling.
    assert_eq!(
        root_hub.set(PermissionMode::FullAccess),
        (PermissionMode::FullAccess, 1)
    );
    assert_eq!(child_general.get(), (PermissionMode::WorkspaceAccess, 1));
    assert_eq!(
        child_general.view().get(),
        (PermissionMode::WorkspaceAccess, 1)
    );
    assert_eq!(child_readonly.get(), (PermissionMode::ReadOnly, 1));
    assert_eq!(grandchild.get(), (PermissionMode::Ask, 1));

    // Reset root to WorkspaceAccess (revision = 2), then downgrade to ReadOnly inside
    // `after_prepare_hook` while `child_general` is mid-batch (PG02).
    assert_eq!(
        root_hub.set(PermissionMode::WorkspaceAccess),
        (PermissionMode::WorkspaceAccess, 2)
    );
    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let work = WorkRef {
        conversation_id: "01900000-0000-7000-8000-000000000010".into(),
        turn_id: turn_id.clone(),
    };
    let reporter = Arc::new(CapturingToolProgressPort::default());
    let root_for_hook = root_hub.clone();
    let processor = ToolPolicyProcessor::new(work, reporter.clone(), child_general.clone())
        .with_after_prepare_hook(Arc::new(move || {
            root_for_hook.set(PermissionMode::ReadOnly);
        }));

    let managed: Arc<dyn ManagedTool> = Arc::new(MockWriteTool);
    let bound_tools = [ToolDescription::new(ToolDefinition::new(
        "mock_write",
        "mock write",
        serde_json::json!({"type": "object"}),
    ))
    .with_meta(managed)];

    let call_id = BlockId::new(uuid::Uuid::now_v7());
    let call = ToolCallContext::new(
        call_id,
        ToolCallPayload::new("mock_write", serde_json::json!({})),
    );
    let mut batch = ToolBatch::new(vec![call]).unwrap();
    let declaration_order = [call_id];
    let control = CallControl::new(CancellationToken::new(), None);
    let ctx = ProcessorContext::new(&turn_id, RoundId(0), &declaration_order, &control)
        .with_tools(&bound_tools);

    processor.process(&mut batch, &ctx).await.unwrap();
    assert_eq!(batch.results().len(), 1);
    let (_, payload) = batch.results()[0].result().expect("settled rejection");
    assert_eq!(payload.status, ToolResultStatus::Rejected);
    assert_eq!(
        payload.output.content["error"],
        "the current permission mode 'read-only' does not allow this write"
    );
    let decisions = reporter.decisions.lock().unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].mode, PermissionMode::ReadOnly);
    assert_eq!(decisions[0].revision, 3);
    assert_eq!(decisions[0].kind, PermissionDecisionKind::ModeRefused);
}

#[tokio::test]
async fn pg03_pg04_derived_child_hub_shares_session_and_workspace_rules_bidirectionally() {
    use crate::rules::{CommandRule, RuleDecision};
    use crate::view::WorkspaceRulesBackend;
    use tars_kernel::policy::{RuleScope, RuleSource};

    let appender = Arc::new(RecordingWorkspaceAppender {
        observed_expected: std::sync::Mutex::new(Vec::new()),
    });
    let backend = WorkspaceRulesBackend {
        workspace_root: std::path::PathBuf::from("/tmp/ws"),
        appender: appender.clone(),
        trusted: false,
        trusted_raw_text: None,
    };
    let root_hub = Arc::new(PermissionHub::with_rules_and_backend(
        PermissionMode::Ask,
        CommandRuleSet::new(),
        Some(backend),
    ));
    let child_hub = Arc::new(root_hub.derive_child(PermissionMode::Ask));
    assert!(!child_hub.can_save_workspace_rule());

    let mut approvals_rx = root_hub.connect_approvals();
    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let work = WorkRef {
        conversation_id: "01900000-0000-7000-8000-000000000020".into(),
        turn_id: turn_id.clone(),
    };
    let managed: Arc<dyn ManagedTool> = Arc::new(MockCommandTool);
    let bound_tools = [ToolDescription::new(ToolDefinition::new(
        "run_command",
        "mock command",
        serde_json::json!({"type": "object"}),
    ))
    .with_meta(managed)];
    let control = CallControl::new(CancellationToken::new(), None);

    // 1. Child approves `echo sess` with AllowForSession -> root immediately inherits it (PG03).
    let child_reporter = Arc::new(CapturingToolProgressPort::default());
    let child_proc =
        ToolPolicyProcessor::new(work.clone(), child_reporter.clone(), child_hub.clone());
    let call_id1 = BlockId::new(uuid::Uuid::now_v7());
    let mut batch1 = ToolBatch::new(vec![ToolCallContext::new(
        call_id1,
        ToolCallPayload::new(
            "run_command",
            serde_json::json!({"command": "echo sess one"}),
        ),
    )])
    .unwrap();
    let order1 = [call_id1];
    let ctx1 =
        ProcessorContext::new(&turn_id, RoundId(0), &order1, &control).with_tools(&bound_tools);
    let reply_task = tokio::spawn(async move {
        let req = approvals_rx.recv().await.unwrap();
        if let ApprovalSubject::Command {
            can_save_workspace_rule,
            ..
        } = &req.subject
        {
            assert!(!*can_save_workspace_rule);
        } else {
            panic!("expected command subject");
        }
        req.reply.send(ApprovalDecision::AllowForSession).unwrap();
        approvals_rx
    });
    child_proc.process(&mut batch1, &ctx1).await.unwrap();
    let mut approvals_rx = reply_task.await.unwrap();
    assert_eq!(root_hub.command_rules().session_rules().len(), 1);

    let root_reporter = Arc::new(CapturingToolProgressPort::default());
    let root_proc = ToolPolicyProcessor::new(work.clone(), root_reporter.clone(), root_hub.clone());
    let call_id2 = BlockId::new(uuid::Uuid::now_v7());
    let mut batch2 = ToolBatch::new(vec![ToolCallContext::new(
        call_id2,
        ToolCallPayload::new(
            "run_command",
            serde_json::json!({"command": "echo sess two"}),
        ),
    )])
    .unwrap();
    let order2 = [call_id2];
    let ctx2 =
        ProcessorContext::new(&turn_id, RoundId(1), &order2, &control).with_tools(&bound_tools);
    root_proc.process(&mut batch2, &ctx2).await.unwrap();
    assert!(
        batch2.results().is_empty(),
        "root should auto-allow via shared session rule"
    );
    assert_eq!(
        root_reporter.decisions.lock().unwrap()[0].rule,
        Some(RuleSource {
            scope: RuleScope::Session,
            prefix: vec!["echo".into(), "sess".into()],
        })
    );

    // Removing the session rule on root immediately revokes auto-allow on child.
    assert!(root_hub.remove_session_rule(0));
    let call_id3 = BlockId::new(uuid::Uuid::now_v7());
    let mut batch3 = ToolBatch::new(vec![ToolCallContext::new(
        call_id3,
        ToolCallPayload::new(
            "run_command",
            serde_json::json!({"command": "echo sess three"}),
        ),
    )])
    .unwrap();
    let order3 = [call_id3];
    let ctx3 =
        ProcessorContext::new(&turn_id, RoundId(2), &order3, &control).with_tools(&bound_tools);
    let deny_task = tokio::spawn(async move {
        let req = approvals_rx.recv().await.unwrap();
        req.reply
            .send(ApprovalDecision::Deny { reason: None })
            .unwrap();
        approvals_rx
    });
    child_proc.process(&mut batch3, &ctx3).await.unwrap();
    let mut approvals_rx = deny_task.await.unwrap();
    assert_eq!(batch3.results().len(), 1);

    // 2. Trusting workspace rules on root activates workspace rules and enables saving on child (PG04).
    root_hub.trust_workspace_rules(
        vec![CommandRule {
            prefix: vec!["echo".into(), "ws".into()],
            decision: RuleDecision::Allow,
            outside_sandbox: false,
        }],
        "version = 1\n".into(),
    );
    assert!(child_hub.can_save_workspace_rule());

    // Sequential AllowInWorkspace from child then root chains `trusted_raw_text` cleanly.
    for (round, proc_ref, cmd) in [
        (3, &child_proc, "git status"),
        (4, &root_proc, "cargo check"),
    ] {
        let cid = BlockId::new(uuid::Uuid::now_v7());
        let mut b = ToolBatch::new(vec![ToolCallContext::new(
            cid,
            ToolCallPayload::new("run_command", serde_json::json!({"command": cmd})),
        )])
        .unwrap();
        let ord = [cid];
        let c = ProcessorContext::new(&turn_id, RoundId(round), &ord, &control)
            .with_tools(&bound_tools);
        let save_task = tokio::spawn(async move {
            let req = approvals_rx.recv().await.unwrap();
            if let ApprovalSubject::Command {
                can_save_workspace_rule,
                ..
            } = &req.subject
            {
                assert!(*can_save_workspace_rule);
            }
            req.reply.send(ApprovalDecision::AllowInWorkspace).unwrap();
            approvals_rx
        });
        proc_ref.process(&mut b, &c).await.unwrap();
        approvals_rx = save_task.await.unwrap();
        assert!(b.results().is_empty());
    }
    let observed = appender.observed_expected.lock().unwrap().clone();
    assert_eq!(
        observed,
        vec![
            Some("version = 1\n".to_owned()),
            Some("version = 1\n# appended-1\n".to_owned()),
        ]
    );
    assert_eq!(root_hub.command_rules().workspace_rules().len(), 3);
    assert_eq!(child_hub.command_rules().workspace_rules().len(), 3);
}
