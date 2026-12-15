use crate::{CommandRuntime, ToolResources, Workspace, WorkspaceTools};
use causa::kernel::{
    BlockId, CallControl, InvocationId, ProcessorContext, RoundId, ToolBatch, ToolBatchProcessor,
    ToolCallContext, ToolCallPayload, ToolDescription, ToolResultStatus, TurnId,
};
use serde_json::json;
use std::sync::Arc;
use tars_execution::session::ToolReporter;
use tars_governance::{
    ApprovalDecision, ApprovalSubject, CommandRule, CommandRuleSet, PermissionHub, RuleDecision,
    ToolPolicyProcessor,
};
use tars_kernel::definition::{
    CommandSettings, WorkspaceTool, WorkspaceToolLimits, WriteToolLimits,
};
use tars_kernel::ids::WorkRef;
use tars_kernel::policy::{
    PermissionDecisionKind, PermissionMode, RuleScope, RuleSource, ToolPermissionClass,
};
use tars_sandbox::{BackendId, BackendReport, Capability, Limitation, Sandbox};
use tokio_util::sync::CancellationToken;

#[test]
fn malformed_run_command_arguments_take_the_outside_class() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let shared = WorkspaceTools::new(workspace, Default::default(), ToolResources::new(4));
    let turn_id = TurnId::new("classify");
    let reporter = ToolReporter::new(
        WorkRef {
            conversation_id: "classify".into(),
            turn_id,
        },
        tokio::sync::broadcast::channel(8).0,
    );
    let (_, managed) = shared
        .bind_managed_for_test(&[WorkspaceTool::RunCommand], reporter)
        .pop()
        .unwrap();

    assert_eq!(
        managed.classify(&json!("not an object")).class,
        ToolPermissionClass::CommandOutsideSandbox
    );
    assert_eq!(
        managed.classify(&json!({"outside_sandbox": null})).class,
        ToolPermissionClass::CommandOutsideSandbox
    );
    assert_eq!(
        managed.classify(&json!({"command": "true"})).class,
        ToolPermissionClass::BuiltinCommand
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rc03_orchestrator_evaluates_modes_rules_and_routes_consistently() {
    let rules = CommandRuleSet::with_layers(
        vec![CommandRule {
            prefix: vec!["rm".into()],
            decision: RuleDecision::Deny,
            outside_sandbox: false,
        }],
        vec![
            CommandRule {
                prefix: vec!["cargo".into(), "test".into()],
                decision: RuleDecision::Allow,
                outside_sandbox: false,
            },
            CommandRule {
                prefix: vec!["git".into(), "push".into()],
                decision: RuleDecision::Allow,
                outside_sandbox: true,
            },
            CommandRule {
                prefix: vec!["curl".into()],
                decision: RuleDecision::Ask,
                outside_sandbox: false,
            },
        ],
        vec![CommandRule {
            prefix: vec!["pwd".into()],
            decision: RuleDecision::Allow,
            outside_sandbox: false,
        }],
    );

    let make_call = |outside: bool, command: &str| {
        let args = if outside {
            json!({
                "command": command,
                "outside_sandbox": true,
                "justification": "needed outside",
            })
        } else {
            json!({ "command": command })
        };
        ToolCallContext::new(
            BlockId::new(uuid::Uuid::now_v7()),
            ToolCallPayload::new("run_command", args),
        )
    };

    let root = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(&root.path().canonicalize().unwrap()).unwrap();
    let report = BackendReport::new(
        BackendId::RECORDING,
        Capability::Full,
        Capability::Full,
        Capability::Full,
        Capability::Full,
        Capability::Partial(Limitation::ProcessGroupEscape),
    );
    let sandbox = Sandbox::open_with(Box::new(
        tars_sandbox::test_support::RecordingBackend::available(report),
    ))
    .unwrap();
    let cmd_runtime = CommandRuntime::bind_with_sandbox(
        root.path(),
        CommandSettings::default(),
        Ok(sandbox),
        None,
    )
    .unwrap();
    let ws_tools = WorkspaceTools::with_command(
        workspace,
        WorkspaceToolLimits::default(),
        WriteToolLimits::default(),
        ToolResources::new(4),
        CommandSettings::default(),
        Some(cmd_runtime),
    );

    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::WorkspaceAccess,
        PermissionMode::FullAccess,
    ] {
        for (command, outside, expected_kind, expected_rule) in [
            (
                "rm -rf x",
                false,
                PermissionDecisionKind::RuleDenied,
                Some(RuleSource {
                    scope: RuleScope::User,
                    prefix: vec!["rm".into()],
                }),
            ),
            (
                "rm -rf x",
                true,
                PermissionDecisionKind::RuleDenied,
                Some(RuleSource {
                    scope: RuleScope::User,
                    prefix: vec!["rm".into()],
                }),
            ),
            (
                "cargo test -p x",
                false,
                match mode {
                    PermissionMode::ReadOnly => PermissionDecisionKind::ModeRefused,
                    PermissionMode::Ask => PermissionDecisionKind::RuleAllowed,
                    PermissionMode::WorkspaceAccess | PermissionMode::FullAccess => {
                        PermissionDecisionKind::DirectExecution
                    }
                },
                match mode {
                    PermissionMode::Ask => Some(RuleSource {
                        scope: RuleScope::Workspace,
                        prefix: vec!["cargo".into(), "test".into()],
                    }),
                    _ => None,
                },
            ),
            (
                "cargo test -p x",
                true,
                match mode {
                    PermissionMode::ReadOnly => PermissionDecisionKind::ModeRefused,
                    PermissionMode::Ask | PermissionMode::WorkspaceAccess => {
                        PermissionDecisionKind::NoConfirmationRoute
                    }
                    PermissionMode::FullAccess => PermissionDecisionKind::DirectExecution,
                },
                None,
            ),
            (
                "git push origin main",
                true,
                match mode {
                    PermissionMode::ReadOnly => PermissionDecisionKind::ModeRefused,
                    PermissionMode::Ask | PermissionMode::WorkspaceAccess => {
                        PermissionDecisionKind::RuleAllowed
                    }
                    PermissionMode::FullAccess => PermissionDecisionKind::DirectExecution,
                },
                match mode {
                    PermissionMode::Ask | PermissionMode::WorkspaceAccess => Some(RuleSource {
                        scope: RuleScope::Workspace,
                        prefix: vec!["git".into(), "push".into()],
                    }),
                    _ => None,
                },
            ),
            (
                "curl https://example.com",
                false,
                match mode {
                    PermissionMode::ReadOnly => PermissionDecisionKind::ModeRefused,
                    PermissionMode::Ask
                    | PermissionMode::WorkspaceAccess
                    | PermissionMode::FullAccess => PermissionDecisionKind::NoConfirmationRoute,
                },
                match mode {
                    PermissionMode::ReadOnly => None,
                    _ => Some(RuleSource {
                        scope: RuleScope::Workspace,
                        prefix: vec!["curl".into()],
                    }),
                },
            ),
        ] {
            let perm_hub = Arc::new(PermissionHub::with_rules_and_backend(
                mode,
                rules.clone(),
                None,
            ));
            let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
            let work = WorkRef {
                conversation_id: "test".into(),
                turn_id: turn_id.clone(),
            };
            let inv = InvocationId {
                turn_id: turn_id.clone(),
                round_id: RoundId(0),
            };
            let call = make_call(outside, command);
            let decl = [call.call_block_id];
            let control = CallControl::new(CancellationToken::new(), None);
            let reporter = ToolReporter::new(work.clone(), tokio::sync::broadcast::channel(16).0);
            let mut batch = ToolBatch::new(vec![call.clone()]).unwrap();
            reporter.batch_ready(&inv, &batch);
            let tool = ws_tools
                .bind_for_test(&[WorkspaceTool::RunCommand], reporter.clone())
                .pop()
                .unwrap();
            let bound_desc =
                [ToolDescription::new(tool.definition()).with_metadata(tool.metadata())];
            let ctx = ProcessorContext::new(&turn_id, RoundId(0), &decl, &control)
                .with_tools(&bound_desc);
            let processor = ToolPolicyProcessor::new(work, Arc::new(reporter.clone()), perm_hub);
            processor.process(&mut batch, &ctx).await.unwrap();

            let proc_decision = reporter.snapshot().calls[0]
                .permission_decision
                .clone()
                .unwrap();
            assert_eq!(
                proc_decision.kind, expected_kind,
                "mode={mode:?}, cmd={command:?}, outside={outside}"
            );
            assert_eq!(
                proc_decision.rule, expected_rule,
                "mode={mode:?}, cmd={command:?}, outside={outside}"
            );

            if matches!(
                expected_kind,
                PermissionDecisionKind::RuleDenied
                    | PermissionDecisionKind::ModeRefused
                    | PermissionDecisionKind::NoConfirmationRoute
            ) {
                let resolved_entry = &batch.results()[0];
                assert!(resolved_entry.call().attachments().is_empty());
                let (_, proc_res) = resolved_entry.result().unwrap();
                assert_eq!(proc_res.status, ToolResultStatus::Rejected);
                if expected_kind == PermissionDecisionKind::RuleDenied {
                    let err = proc_res.output.content["error"].as_str().unwrap();
                    assert!(err.contains("user permission rule"));
                    assert!(!err.contains("cargo"));
                    assert!(!err.contains("git"));
                }
            } else {
                assert!(batch.results().is_empty());
                let pending_call = batch.calls()[0].call();
                assert!(!pending_call.attachments().is_empty());
                let out = tool.execute(pending_call, &control, None).await;
                assert_ne!(
                    out.output.content["error"],
                    "outside-sandbox execution was not granted"
                );
            }
        }
    }

    // With confirmation route in FullAccess, `ask` rule asks and attaches RuleSource.
    for approved in [true, false] {
        let perm_hub = Arc::new(PermissionHub::with_rules_and_backend(
            PermissionMode::FullAccess,
            rules.clone(),
            None,
        ));
        let mut rx = perm_hub.connect_approvals();
        let responder = tokio::spawn(async move {
            let req = rx.recv().await.unwrap();
            assert!(matches!(req.subject, ApprovalSubject::Command { .. }));
            let _ = req.reply.send(if approved {
                ApprovalDecision::Allow
            } else {
                ApprovalDecision::Deny {
                    reason: Some("nope".into()),
                }
            });
        });

        let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
        let work = WorkRef {
            conversation_id: "test".into(),
            turn_id: turn_id.clone(),
        };
        let inv = InvocationId {
            turn_id: turn_id.clone(),
            round_id: RoundId(0),
        };
        let call = make_call(false, "curl https://example.com");
        let decl = [call.call_block_id];
        let control = CallControl::new(CancellationToken::new(), None);
        let reporter = ToolReporter::new(work.clone(), tokio::sync::broadcast::channel(16).0);
        let mut batch = ToolBatch::new(vec![call.clone()]).unwrap();
        reporter.batch_ready(&inv, &batch);
        let tool = ws_tools
            .bind_for_test(&[WorkspaceTool::RunCommand], reporter.clone())
            .pop()
            .unwrap();
        let bound_desc = [ToolDescription::new(tool.definition()).with_metadata(tool.metadata())];
        let ctx =
            ProcessorContext::new(&turn_id, RoundId(0), &decl, &control).with_tools(&bound_desc);
        ToolPolicyProcessor::new(work, Arc::new(reporter.clone()), perm_hub.clone())
            .process(&mut batch, &ctx)
            .await
            .unwrap();
        responder.await.unwrap();

        let decision = reporter.snapshot().calls[0]
            .permission_decision
            .clone()
            .unwrap();
        assert_eq!(
            decision.kind,
            if approved {
                PermissionDecisionKind::AskedAndAllowed
            } else {
                PermissionDecisionKind::AskedAndDenied
            }
        );
        assert_eq!(
            decision.rule,
            Some(RuleSource {
                scope: RuleScope::Workspace,
                prefix: vec!["curl".into()],
            })
        );
        if approved {
            let pending_call = batch.calls()[0].call();
            assert!(!pending_call.attachments().is_empty());
            let _ = tool.execute(pending_call, &control, None).await;
        } else {
            assert!(batch.results()[0].call().attachments().is_empty());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tl10_call_attachments_clear_on_cancel_and_reject_in_batch() {
    let root = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(&root.path().canonicalize().unwrap()).unwrap();
    let ws_tools = WorkspaceTools::with_write_limits(
        workspace,
        WorkspaceToolLimits::default(),
        WriteToolLimits::default(),
        ToolResources::new(4),
    );

    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let work = WorkRef {
        conversation_id: "tl10".into(),
        turn_id: turn_id.clone(),
    };
    let inv = InvocationId {
        turn_id: turn_id.clone(),
        round_id: RoundId(0),
    };
    let call1 = ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new("write_file", json!({"path": "one.txt", "content": "1"})),
    );
    let call2 = ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new("write_file", json!({"path": "two.txt", "content": "2"})),
    );
    let decl = [call1.call_block_id, call2.call_block_id];
    let reporter = ToolReporter::new(work.clone(), tokio::sync::broadcast::channel(16).0);
    let mut batch = ToolBatch::new(vec![call1.clone(), call2.clone()]).unwrap();
    reporter.batch_ready(&inv, &batch);

    let tool = ws_tools
        .bind_for_test(&[WorkspaceTool::WriteFile], reporter.clone())
        .pop()
        .unwrap();
    let bound_desc = [ToolDescription::new(tool.definition()).with_metadata(tool.metadata())];

    let perm_hub = Arc::new(PermissionHub::with_rules_and_backend(
        PermissionMode::Ask,
        CommandRuleSet::new(),
        None,
    ));
    let mut rx = perm_hub.connect_approvals();
    let cancel_token = CancellationToken::new();
    let cancel_for_task = cancel_token.clone();
    let approver = tokio::spawn(async move {
        let req1 = rx.recv().await.expect("first approval");
        req1.reply.send(ApprovalDecision::Allow).unwrap();
        let _req2 = rx.recv().await.expect("second approval");
        cancel_for_task.cancel();
    });

    let control = CallControl::new(cancel_token, None);
    let ctx = ProcessorContext::new(&turn_id, RoundId(0), &decl, &control).with_tools(&bound_desc);
    ToolPolicyProcessor::new(work, Arc::new(reporter), perm_hub)
        .process(&mut batch, &ctx)
        .await
        .unwrap();
    approver.await.unwrap();

    assert_eq!(batch.calls().len(), 2);
    for entry in batch.calls() {
        assert!(
            entry.call().attachments().is_empty(),
            "cancelled batch must leave zero pending call attachments"
        );
    }
}
