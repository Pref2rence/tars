use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use causa::extension::McpToolAnnotations;
use causa::kernel::{
    BlockContent, BlockId, Context, ProcessorContext, ProcessorError, ToolBatch,
    ToolBatchProcessor, ToolResultStatus,
};
use causa::runtime::{TurnInterruption, TurnResult};
use serde_json::{Value, json};

use crate::application::tests::support::{saved_record, until};
use crate::application::tests::workspace_http::*;
use crate::application::{
    ApplicationError, ClosePolicy, ManagedSession, PreparedCreate, RepairMode, RepairWarningKind,
    SaveStatus, SessionHost, text_input,
};
use tars_execution::session::{
    SubmitRequest, ToolPhase, WorkObservation, WorkRef, WorkResult, WorkState,
};
use tars_governance::{
    ApprovalDecision, ApprovalSubject, CommandTarget, PermissionDecisionKind, PermissionMode,
    PermissionView,
};
use tars_kernel::definition::{
    CommandNetwork, CommandSettings, CredentialRef, SessionDefinition, WorkspaceTool,
};
use tars_store_sqlite::{CommitStage, FaultAction};

fn base_definition(endpoint: &str, root: &Path) -> SessionDefinition {
    SessionDefinition {
        model: "permission-fixture".into(),
        endpoint: Some(endpoint.into()),
        credential: CredentialRef::Environment("PATH".into()),
        work_timeout_secs: Some(10),
        max_model_rounds: Some(4),
        max_tool_calls: Some(5),
        workspace_root: Some(root.canonicalize().unwrap()),
        tools: vec![
            WorkspaceTool::ReadFile,
            WorkspaceTool::WriteFile,
            WorkspaceTool::EditFile,
            WorkspaceTool::ListDirectory,
            WorkspaceTool::SearchText,
        ],
        ..crate::application::tests::support::definition()
    }
}

async fn open_transient(host: &SessionHost, def: SessionDefinition) -> ManagedSession {
    host.create(PreparedCreate::transient(def, Context::default()))
        .await
        .unwrap()
}

async fn close_discard(host: &SessionHost, session: &ManagedSession) {
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

async fn close_save(host: &SessionHost, session: &ManagedSession) {
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

fn submit(session: &ManagedSession, key: &str) -> WorkRef {
    session
        .submit(SubmitRequest {
            request_key: key.into(),
            blocks: vec![text_input(key)],
        })
        .unwrap()
        .work
}

async fn finish(session: &ManagedSession, work: &WorkRef) -> WorkObservation {
    let observation = session.wait(work, Duration::from_secs(5)).await.unwrap();
    assert!(matches!(&observation.state, WorkState::Finished(_)));
    session.wait_saved().await.unwrap();
    observation
}

fn sc(name: &str, arguments: Value) -> ScriptedToolCall {
    ScriptedToolCall {
        name: name.into(),
        arguments,
    }
}

fn call_write(path: &str, content: &str) -> Reply {
    Reply::Call(
        "write_file".into(),
        json!({"path": path, "content": content}),
    )
}

fn call_edit(path: &str, old_text: &str, new_text: &str) -> Reply {
    Reply::Call(
        "edit_file".into(),
        json!({"path": path, "edits": [{"old_text": old_text, "new_text": new_text}]}),
    )
}

fn call_read(path: &str) -> Reply {
    Reply::Call("read_file".into(), json!({"path": path}))
}

fn tool_output(session: &ManagedSession, call_block_id: BlockId) -> Value {
    session
        .read_materials()
        .unwrap()
        .context
        .blocks()
        .iter()
        .find_map(|b| match b.content() {
            BlockContent::ToolResult(p) if p.call_block_id == call_block_id => {
                Some(p.output.content.clone())
            }
            _ => None,
        })
        .expect("tool result")
}

fn tool_result_error(session: &ManagedSession, call_block_id: BlockId) -> String {
    tool_output(session, call_block_id)["error"]
        .as_str()
        .unwrap()
        .to_string()
}

fn decision_kind(obs: &WorkObservation, idx: usize) -> PermissionDecisionKind {
    obs.tools.calls[idx]
        .permission_decision
        .as_ref()
        .unwrap()
        .kind
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn four_modes_read_find_and_write_batch() {
    let modes = [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::WorkspaceAccess,
        PermissionMode::FullAccess,
    ];
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/existing.rs"), "hello world\n").unwrap();

    let replies = modes
        .iter()
        .flat_map(|mode| {
            [
                Reply::Calls(vec![
                    sc("find_files", json!({"path": ".", "pattern": "*.rs"})),
                    sc("read_file", json!({"path": "src/existing.rs"})),
                    sc(
                        "write_file",
                        json!({"path": format!("created-{mode}.txt"), "content": "content"}),
                    ),
                ]),
                Reply::Answer,
            ]
        })
        .collect();
    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let mut def = base_definition(&fixture.endpoint, root.path());
    def.tools.push(WorkspaceTool::FindFiles);
    let session = open_transient(&host, def).await;

    for mode in modes {
        session.set_permission_mode(mode).unwrap();
        let approval_task = (mode == PermissionMode::Ask).then(|| {
            let mut rx = session.connect_approvals();
            tokio::spawn(async move {
                rx.recv()
                    .await
                    .unwrap()
                    .reply
                    .send(ApprovalDecision::Allow)
                    .unwrap();
            })
        });
        let obs = finish(&session, &submit(&session, &format!("batch-{mode}"))).await;
        if let Some(task) = approval_task {
            task.await.unwrap();
        }
        assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));
        assert_eq!(obs.tools.calls[1].status, Some(ToolResultStatus::Succeeded));
        let path = root.path().join(format!("created-{mode}.txt"));
        match mode {
            PermissionMode::ReadOnly => {
                assert_eq!(obs.tools.calls[2].status, Some(ToolResultStatus::Rejected));
                assert_eq!(decision_kind(&obs, 2), PermissionDecisionKind::ModeRefused);
                assert!(
                    tool_result_error(&session, obs.tools.calls[2].call_block_id)
                        .contains("read-only")
                );
                assert!(!path.exists());
            }
            PermissionMode::Ask => {
                assert_eq!(obs.tools.calls[2].status, Some(ToolResultStatus::Succeeded));
                assert_eq!(
                    decision_kind(&obs, 2),
                    PermissionDecisionKind::AskedAndAllowed
                );
                assert!(path.exists());
            }
            PermissionMode::WorkspaceAccess | PermissionMode::FullAccess => {
                assert_eq!(obs.tools.calls[2].status, Some(ToolResultStatus::Succeeded));
                assert_eq!(
                    decision_kind(&obs, 2),
                    PermissionDecisionKind::DirectExecution
                );
                assert!(path.exists());
            }
        }
    }
    close_discard(&host, &session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_access_wires_vcs_dot_tars_and_in_workspace_store_denials() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("data");
    std::fs::create_dir_all(root.path().join(".git")).unwrap();
    std::fs::write(root.path().join(".git/config"), "[core]\n").unwrap();
    std::fs::create_dir_all(root.path().join(".tars/skills/a")).unwrap();
    std::fs::write(root.path().join(".tars/skills/a/SKILL.md"), "body\n").unwrap();
    std::fs::create_dir_all(store.join("sessions")).unwrap();
    std::fs::write(store.join("sessions/existing.json"), "{\"v\":1}\n").unwrap();

    let replies = vec![
        call_read(".git/config"),
        Reply::Calls(vec![
            sc(
                "write_file",
                json!({"path": ".git/config", "content": "pwn"}),
            ),
            sc("write_file", json!({"path": ".tars/x", "content": "pwn"})),
            sc(
                "write_file",
                json!({"path": "data/sessions/forged.json", "content": "{}"}),
            ),
            sc(
                "write_file",
                json!({"path": ".gitignore", "content": "target/\n"}),
            ),
        ]),
        Reply::Answer,
    ];
    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(Some(store.clone()));
    let mut def = base_definition(&fixture.endpoint, root.path());
    def.max_tool_calls = Some(8);
    def.permission_mode = Some(PermissionMode::FullAccess);
    let session = host
        .create(PreparedCreate::persistent(def, Context::default()))
        .await
        .unwrap();

    let obs = finish(&session, &submit(&session, "protected paths")).await;
    assert_eq!(obs.tools.calls.len(), 5);
    assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));
    for idx in 1..=3 {
        assert_eq!(
            obs.tools.calls[idx].status,
            Some(ToolResultStatus::Rejected)
        );
    }
    assert_eq!(obs.tools.calls[4].status, Some(ToolResultStatus::Succeeded));
    assert_eq!(
        std::fs::read_to_string(root.path().join(".git/config")).unwrap(),
        "[core]\n"
    );
    assert!(!root.path().join(".tars/x").exists());
    assert!(!store.join("sessions/forged.json").exists());
    assert_eq!(
        std::fs::read_to_string(root.path().join(".gitignore")).unwrap(),
        "target/\n"
    );
    close_discard(&host, &session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm05_core_allow_deny_precheck_and_batch_ordering() {
    let root = tempfile::tempdir().unwrap();
    let replies = vec![
        Reply::Calls(vec![
            sc(
                "write_file",
                json!({"path": "../outside.txt", "content": "evil"}),
            ),
            sc("write_file", json!({"path": "file1.txt", "content": "one"})),
            sc(
                "write_file",
                json!({"path": "a/b/file2.txt", "content": "two"}),
            ),
        ]),
        Reply::Answer,
        Reply::Calls(vec![
            sc("write_file", json!({"path": "same.txt", "content": "v1"})),
            sc("write_file", json!({"path": "same.txt", "content": "v2"})),
        ]),
        Reply::Answer,
    ];

    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let session = open_transient(&host, base_definition(&fixture.endpoint, root.path())).await;

    let mut rx = session.connect_approvals();
    let approval_task1 = tokio::spawn(async move {
        let req1 = rx.recv().await.expect("req1 skips precheck failure");
        assert!(
            matches!(&req1.subject, ApprovalSubject::FileWrite { path, .. } if path == "file1.txt")
        );
        req1.reply.send(ApprovalDecision::Allow).unwrap();

        let req2 = rx.recv().await.expect("req2");
        assert!(
            matches!(&req2.subject, ApprovalSubject::FileWrite { path, .. } if path == "a/b/file2.txt")
        );
        req2.reply
            .send(ApprovalDecision::Deny {
                reason: Some("policy disallows file2".into()),
            })
            .unwrap();
        rx
    });

    let obs1 = finish(&session, &submit(&session, "precheck + allow + deny")).await;
    let mut rx = approval_task1.await.unwrap();
    assert_eq!(obs1.tools.calls[0].status, Some(ToolResultStatus::Rejected));
    assert_eq!(
        obs1.tools.calls[1].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(obs1.tools.calls[2].status, Some(ToolResultStatus::Rejected));
    assert_eq!(
        decision_kind(&obs1, 1),
        PermissionDecisionKind::AskedAndAllowed
    );
    assert_eq!(
        decision_kind(&obs1, 2),
        PermissionDecisionKind::AskedAndDenied
    );
    assert!(!root.path().join("a").exists());
    assert!(
        fixture.requests.lock().unwrap()[1]
            .to_string()
            .contains("user declined this write: policy disallows file2")
    );

    let approval_task2 = tokio::spawn(async move {
        rx.recv()
            .await
            .unwrap()
            .reply
            .send(ApprovalDecision::Allow)
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), rx.recv())
                .await
                .is_err()
        );
    });

    let obs2 = finish(&session, &submit(&session, "same file twice")).await;
    approval_task2.await.unwrap();
    assert_eq!(
        obs2.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(obs2.tools.calls[1].status, Some(ToolResultStatus::Rejected));
    assert!(obs2.tools.calls[1].permission_decision.is_none());
    assert!(
        tool_result_error(&session, obs2.tools.calls[1].call_block_id)
            .contains("same file can only be modified once")
    );
    close_discard(&host, &session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm04_file_modified_between_approval_and_allow() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("target.txt"), "original content\n").unwrap();

    let replies = vec![
        call_read("target.txt"),
        Reply::Answer,
        call_edit("target.txt", "original content", "my new content"),
        Reply::Answer,
    ];
    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let session = open_transient(&host, base_definition(&fixture.endpoint, root.path())).await;

    finish(&session, &submit(&session, "read target")).await;

    let mut rx = session.connect_approvals();
    let root_path = root.path().to_path_buf();
    let approval_task = tokio::spawn(async move {
        let req = rx.recv().await.expect("approval request");
        std::fs::write(root_path.join("target.txt"), "external third party edit\n").unwrap();
        req.reply.send(ApprovalDecision::Allow).unwrap();
    });

    let obs2 = finish(&session, &submit(&session, "edit target")).await;
    approval_task.await.unwrap();
    assert_eq!(obs2.tools.calls[0].status, Some(ToolResultStatus::Failed));
    assert_eq!(
        std::fs::read_to_string(root.path().join("target.txt")).unwrap(),
        "external third party edit\n"
    );
    assert!(
        tool_result_error(&session, obs2.tools.calls[0].call_block_id)
            .contains("file changed after confirmation")
    );
    close_discard(&host, &session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm07_approval_wait_survives_call_timeout_and_aborts_on_cancel_or_deadline() {
    // 1. Per-call timeout does not abort user approval wait.
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        "openai-chat",
        vec![call_write("timeout_test.txt", "success"), Reply::Answer],
        None,
    );
    let host = SessionHost::new(None);
    host.set_test_timeouts(Some(Duration::from_millis(30)), None);
    let mut def = base_definition(&fixture.endpoint, root.path());
    def.tool_limits.call_timeout_secs = 1;
    let session = open_transient(&host, def).await;
    let mut rx = session.connect_approvals();
    let approval_task = tokio::spawn(async move {
        let req = rx.recv().await.expect("approval request");
        tokio::time::sleep(Duration::from_millis(75)).await;
        req.reply.send(ApprovalDecision::Allow).unwrap();
    });
    let obs = finish(&session, &submit(&session, "delayed approval")).await;
    approval_task.await.unwrap();
    assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));
    assert_eq!(
        std::fs::read_to_string(root.path().join("timeout_test.txt")).unwrap(),
        "success"
    );
    close_discard(&host, &session).await;

    // 2. Work deadline aborts approval wait as NotStarted (explicit cancel covered by tl07_t5).
    let root2 = tempfile::tempdir().unwrap();
    let fixture2 = Fixture::new(
        "openai-chat",
        vec![call_write("never.txt", "never"), Reply::Answer],
        None,
    );
    let mut def2 = base_definition(&fixture2.endpoint, root2.path());
    def2.work_timeout_secs = Some(1);
    host.set_test_timeouts(None, Some(Duration::from_millis(50)));
    let session2 = open_transient(&host, def2).await;
    let mut rx2 = session2.connect_approvals();
    let approval_task2 = tokio::spawn(async move {
        let _req = rx2.recv().await.expect("approval request");
        std::future::pending::<()>().await;
    });
    let work = submit(&session2, "deadline wait");
    let obs2 = session2.wait(&work, Duration::from_secs(5)).await.unwrap();
    approval_task2.abort();
    assert!(matches!(
        obs2.state,
        WorkState::Finished(ref r)
            if matches!(**r, WorkResult::Run(TurnResult::Interrupted {
                cause: TurnInterruption::DeadlineExceeded { .. }
            }))
    ));
    let call = &obs2.tools.calls[0];
    assert!(call.phase == ToolPhase::NotStarted || call.operation_not_started);
    assert!(!root2.path().join("never.txt").exists());
    close_discard(&host, &session2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_confirmation_route_variants_reject_before_precheck() {
    for variant in ["unconnected", "dropped_rx", "dropped_reply"] {
        let root = tempfile::tempdir().unwrap();
        let reply_call = if variant == "unconnected" {
            // Unread edit proves NoConfirmationRoute fires before read-before-edit precheck.
            call_edit("never_read.txt", "a", "b")
        } else {
            call_write("blocked.txt", "content")
        };
        let fixture = Fixture::new("openai-chat", vec![reply_call, Reply::Answer], None);
        let host = SessionHost::new(None);
        let session = open_transient(&host, base_definition(&fixture.endpoint, root.path())).await;

        let drop_task = match variant {
            "dropped_rx" => {
                drop(session.connect_approvals());
                None
            }
            "dropped_reply" => {
                let mut rx = session.connect_approvals();
                Some(tokio::spawn(async move {
                    drop(rx.recv().await.expect("req").reply);
                }))
            }
            _ => None,
        };

        let obs = finish(&session, &submit(&session, variant)).await;
        if let Some(task) = drop_task {
            task.await.unwrap();
        }
        assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Rejected));
        assert_eq!(
            decision_kind(&obs, 0),
            PermissionDecisionKind::NoConfirmationRoute
        );
        let err = tool_result_error(&session, obs.tools.calls[0].call_block_id);
        assert!(err.contains("no confirmation route") && !err.contains("read before edit"));
        assert!(!root.path().join("blocked.txt").exists());
        assert_eq!(
            session.workspace_tools().unwrap().metrics().started,
            usize::from(variant == "dropped_reply")
        );
        close_discard(&host, &session).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_mode_switch_updates_mid_batch_and_emits_delta_reminder() {
    let root = tempfile::tempdir().unwrap();
    let replies = vec![
        Reply::Calls(vec![
            sc("write_file", json!({"path": "file1.txt", "content": "1"})),
            sc("write_file", json!({"path": "file2.txt", "content": "2"})),
        ]),
        Reply::Answer,
        Reply::Answer,
    ];
    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let session = open_transient(&host, base_definition(&fixture.endpoint, root.path())).await;

    let mut rx = session.connect_approvals();
    let session_clone = session.clone();
    let switch_task = tokio::spawn(async move {
        let req = rx.recv().await.expect("req for file1.txt");
        let (mode, rev) = session_clone
            .set_permission_mode(PermissionMode::WorkspaceAccess)
            .unwrap();
        assert_eq!((mode, rev), (PermissionMode::WorkspaceAccess, 1));
        req.reply.send(ApprovalDecision::Allow).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), rx.recv())
                .await
                .is_err()
        );
    });

    let obs1 = finish(&session, &submit(&session, "switch during batch")).await;
    switch_task.await.unwrap();
    assert_eq!(
        obs1.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs1.tools.calls[1].status,
        Some(ToolResultStatus::Succeeded)
    );
    let d0 = obs1.tools.calls[0].permission_decision.as_ref().unwrap();
    assert_eq!(
        (d0.mode, d0.revision, d0.kind),
        (
            PermissionMode::Ask,
            0,
            PermissionDecisionKind::AskedAndAllowed
        )
    );
    let d1 = obs1.tools.calls[1].permission_decision.as_ref().unwrap();
    assert_eq!(
        (d1.mode, d1.revision, d1.kind),
        (
            PermissionMode::WorkspaceAccess,
            1,
            PermissionDecisionKind::DirectExecution
        )
    );

    let materials_before = session.read_materials().unwrap().context;
    session
        .set_permission_mode(PermissionMode::ReadOnly)
        .unwrap();
    assert_eq!(
        materials_before.blocks(),
        session.read_materials().unwrap().context.blocks()
    );

    finish(&session, &submit(&session, "post-switch turn")).await;
    close_discard(&host, &session).await;
    let requests = fixture.requests.lock().unwrap();
    let req0 = requests[0].to_string();
    assert!(!req0.contains("PermissionMode") && !req0.contains("PermissionView"));
    let last_req = requests.last().unwrap().to_string();
    assert!(!last_req.contains("PermissionMode") && !last_req.contains("PermissionView"));
    assert!(
        last_req.contains("<system-reminder>")
            && last_req.contains("[permission-mode]")
            && last_req.contains("read-only")
    );
}

struct VerifyingProcessor {
    seen_mode: Mutex<Option<PermissionMode>>,
    seen_revision: Mutex<Option<u64>>,
    seen_metadata: Mutex<Vec<(String, bool, bool, bool)>>,
}

#[async_trait]
impl ToolBatchProcessor for VerifyingProcessor {
    async fn process(
        &self,
        batch: &mut ToolBatch,
        ctx: &ProcessorContext<'_>,
    ) -> Result<(), ProcessorError> {
        if let Some(view) = ctx.data::<PermissionView>() {
            *self.seen_mode.lock().unwrap() = Some(view.mode());
            *self.seen_revision.lock().unwrap() = Some(view.revision());
        }
        let records = batch
            .calls()
            .iter()
            .map(|entry| {
                let name = entry.call().input.tool_name.clone();
                let has_managed = ctx
                    .tool_metadata::<Arc<dyn tars_tools::ManagedTool>>(&name)
                    .is_some();
                let has_mcp = ctx.tool_metadata::<McpToolAnnotations>(&name).is_some();
                (
                    name,
                    has_managed,
                    has_mcp,
                    !entry.call().attachments().is_empty(),
                )
            })
            .collect();
        *self.seen_metadata.lock().unwrap() = records;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn processor_chain_order_and_hints_wm17() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("f.txt"), "hello\n").unwrap();

    let replies = vec![
        call_read("f.txt"),
        Reply::Answer,
        Reply::Calls(vec![
            sc("read_file", json!({"path": "f.txt"})),
            sc("list_directory", json!({"path": "."})),
            sc("search_text", json!({"path": ".", "query": "hello"})),
            sc("write_file", json!({"path": "w.txt", "content": "1"})),
            sc(
                "edit_file",
                json!({"path": "f.txt", "edits": [{"old_text": "hello\n", "new_text": "bye\n"}]}),
            ),
        ]),
        Reply::Answer,
    ];
    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let session = open_transient(&host, base_definition(&fixture.endpoint, root.path())).await;

    session
        .set_permission_mode(PermissionMode::ReadOnly)
        .unwrap();
    session
        .set_permission_mode(PermissionMode::WorkspaceAccess)
        .unwrap();

    let verifier = Arc::new(VerifyingProcessor {
        seen_mode: Mutex::new(None),
        seen_revision: Mutex::new(None),
        seen_metadata: Mutex::new(Vec::new()),
    });
    session.add_test_before_processor(verifier.clone());

    finish(&session, &submit(&session, "read first")).await;
    let obs = finish(&session, &submit(&session, "verify chain")).await;
    assert_eq!(obs.tools.calls.len(), 5);
    assert_eq!(
        *verifier.seen_mode.lock().unwrap(),
        Some(PermissionMode::WorkspaceAccess)
    );
    assert_eq!(*verifier.seen_revision.lock().unwrap(), Some(2));
    for call in &obs.tools.calls {
        let d = call.permission_decision.as_ref().unwrap();
        assert_eq!((d.mode, d.revision), (PermissionMode::WorkspaceAccess, 2));
    }

    let metadata = verifier.seen_metadata.lock().unwrap().clone();
    for (idx, (name, attachments)) in [
        ("read_file", false),
        ("list_directory", false),
        ("search_text", false),
        ("write_file", true),
        ("edit_file", true),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(metadata[idx], (name.into(), true, false, attachments));
    }
    close_discard(&host, &session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_without_permissions_behavior() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(None);
    host.set_test_assemble(Some(Arc::new(|definition, id, context| {
        Ok(tars_execution::session::TurnEngine::new(
            id,
            context,
            move |_work, _control| async { panic!("not called") },
            definition.session_config(),
        ))
    })));
    let session = open_transient(&host, base_definition("http://127.0.0.1:0", dir.path())).await;

    assert_eq!(session.permission_mode(), None);
    assert!(matches!(
        session.set_permission_mode(PermissionMode::ReadOnly),
        Err(ApplicationError::PermissionUnavailable)
    ));
    assert!(session.connect_approvals().recv().await.is_none());
    close_discard(&host, &session).await;
}

#[tokio::test]
async fn permission_mode_and_command_settings_persistence_normalization_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("store");
    let host = SessionHost::new(Some(storage.clone()));

    // 1. Legacy v2.4 import preserves source file bytes and defaults permission_mode to Ask.
    let legacy_path = dir.path().join("legacy.json");
    let legacy_id = uuid::Uuid::now_v7().to_string();
    let commit = uuid::Uuid::now_v7().to_string();
    let raw_json = format!(
        r#"{{"format":"tars-session-v2.4","conversation_id":"{legacy_id}","revision":1,"last_commit_id":"{commit}","updated_at_ms":1000,"definition":{{"provider":"openai-chat","model":"legacy-model","endpoint":null,"credential":{{"environment":"PATH"}},"work_timeout_secs":null,"retained_work_capacity":16,"max_model_rounds":8,"max_tool_calls":0,"workspace_root":null,"tools":[],"tool_limits":{{"max_concurrent_operations":4,"call_timeout_secs":10,"max_output_bytes":65536,"max_directory_entries":200,"max_file_scan_bytes":2097152,"max_search_files":1000,"max_search_depth":32,"max_search_scan_bytes":8388608,"max_search_matches":200}}}},"context":{{"blocks":[]}}}}"#
    );
    std::fs::write(&legacy_path, raw_json.as_bytes()).unwrap();
    host.import_legacy_record(&legacy_path).await.unwrap();
    let legacy_s = host.open(legacy_id.into()).await.unwrap();
    assert_eq!(legacy_s.permission_mode(), Some((PermissionMode::Ask, 0)));
    close_save(&host, &legacy_s).await;
    assert_eq!(std::fs::read(&legacy_path).unwrap(), raw_json.as_bytes());

    // 2. Explicit `Ask` normalizes to `None` and omits `permission_mode`; runtime overrides only write deltas.
    let mut def_ask = base_definition("https://example.test", dir.path());
    def_ask.permission_mode = Some(PermissionMode::Ask);
    let p_ask = PreparedCreate::persistent(def_ask, Context::default());
    let id_ask = p_ask.conversation_id().clone();
    let s_ask = host.create(p_ask).await.unwrap();
    assert_eq!(s_ask.definition().permission_mode, None);
    s_ask.wait_saved().await.unwrap();
    let j_ask = saved_record(&storage, id_ask.as_str());
    assert!(
        j_ask.get("permission_mode").is_none()
            && j_ask["definition"].get("permission_mode").is_none()
    );
    s_ask
        .set_permission_mode(PermissionMode::FullAccess)
        .unwrap();
    close_save(&host, &s_ask).await;
    let r_ask = host.open(id_ask).await.unwrap();
    assert_eq!(r_ask.permission_mode(), Some((PermissionMode::Ask, 0)));
    close_save(&host, &r_ask).await;

    // 3. Definition `WorkspaceAccess` + runtime switch to `ReadOnly` + close-save & CommandSettings roundtrip.
    let mut def_wa = base_definition("https://example.test", dir.path());
    def_wa.permission_mode = Some(PermissionMode::WorkspaceAccess);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        def_wa.tools.push(WorkspaceTool::RunCommand);
        def_wa.command = Some(CommandSettings {
            network: CommandNetwork::Open,
            default_timeout_secs: 30,
            max_timeout_secs: 60,
        });
    }
    let expected_cmd = def_wa.command;
    let p_wa = PreparedCreate::persistent(def_wa, Context::default());
    let id_wa = p_wa.conversation_id().clone();
    let s_wa = host.create(p_wa).await.unwrap();
    s_wa.set_permission_mode(PermissionMode::ReadOnly).unwrap();
    let close_out = host.close(&s_wa.target(), ClosePolicy::Save).await.unwrap();
    assert!(matches!(close_out.save, SaveStatus::Saved { .. }));
    let r_wa = host.open(id_wa).await.unwrap();
    assert_eq!(r_wa.permission_mode(), Some((PermissionMode::ReadOnly, 0)));
    assert_eq!(r_wa.definition().command, expected_cmd);
    close_save(&host, &r_wa).await;

    // 4. Explicit definition `FullAccess` survives reopen; transient session switch stays `NotTracked`.
    let mut def_fa = base_definition("https://example.test", dir.path());
    def_fa.permission_mode = Some(PermissionMode::FullAccess);
    let p_fa = PreparedCreate::persistent(def_fa.clone(), Context::default());
    let id_fa = p_fa.conversation_id().clone();
    let s_fa = host.create(p_fa).await.unwrap();
    close_save(&host, &s_fa).await;
    let r_fa = host.open(id_fa).await.unwrap();
    assert_eq!(
        r_fa.permission_mode(),
        Some((PermissionMode::FullAccess, 0))
    );
    close_save(&host, &r_fa).await;

    let s_tr = open_transient(&host, def_fa).await;
    s_tr.set_permission_mode(PermissionMode::WorkspaceAccess)
        .unwrap();
    assert!(matches!(
        s_tr.wait_saved().await.unwrap(),
        SaveStatus::NotTracked
    ));
    close_discard(&host, &s_tr).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permission_mode_switch_queues_ordered_save_across_active_work_and_blocked_commit() {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("store");
    let fixture = Fixture::new(
        "openai-chat",
        vec![
            call_write("work_file.txt", "initial content"),
            Reply::Answer,
        ],
        None,
    );
    let host = SessionHost::new(Some(storage.clone()));
    let p = PreparedCreate::persistent(
        base_definition(&fixture.endpoint, dir.path()),
        Context::default(),
    );
    let id = p.conversation_id().clone();
    let s = host.create(p).await.unwrap();
    let SaveStatus::Saved { revision: rev0, .. } = s.wait_saved().await.unwrap() else {
        panic!("expected saved");
    };

    // 1. Idle switch increments revision without mutating context blocks.
    s.set_permission_mode(PermissionMode::ReadOnly).unwrap();
    let SaveStatus::Saved { revision: rev1, .. } = s.wait_saved().await.unwrap() else {
        panic!("expected saved");
    };
    assert_eq!(rev1, rev0 + 1);
    s.set_permission_mode(PermissionMode::Ask).unwrap();
    s.wait_saved().await.unwrap();

    // 2. Switch during active work saves latest mode after work completes.
    let mut rx = s.connect_approvals();
    let work = submit(&s, "active work");
    let req = rx.recv().await.expect("approval request");
    s.set_permission_mode(PermissionMode::WorkspaceAccess)
        .unwrap();
    req.reply.send(ApprovalDecision::Allow).unwrap();
    let obs = finish(&s, &work).await;
    assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));
    assert_eq!(
        saved_record(&storage, id.as_str())["permission_mode"],
        "workspace-access"
    );

    // 3. Switch while a failed commit is pending preserves pending commit and flushes new mode on retry.
    s.set_permission_mode(PermissionMode::Ask).unwrap();
    s.wait_saved().await.unwrap();
    s.set_writer_fault_hook(Some(Arc::new(|stage| {
        if stage == CommitStage::Write {
            FaultAction::Fail(std::io::Error::other("injected storage error"))
        } else {
            FaultAction::Continue
        }
    })));
    let _ = s.edit(
        s.read_materials().unwrap().version,
        vec![text_input("mutated")],
    );
    until(|| matches!(s.status().save, SaveStatus::SaveBlocked { .. })).await;

    let pending_id = s.pending_commit_id().unwrap();
    assert_eq!(s.pending_commit_permission_mode(), Some(None));
    s.set_permission_mode(PermissionMode::WorkspaceAccess)
        .unwrap();
    assert_eq!(s.pending_commit_id().unwrap(), pending_id);
    assert_eq!(s.pending_commit_permission_mode(), Some(None));

    s.set_writer_fault_hook(None);
    assert!(matches!(
        s.retry_save().await.unwrap(),
        SaveStatus::Saved { .. }
    ));
    assert_eq!(
        saved_record(&storage, id.as_str())["permission_mode"],
        "workspace-access"
    );
    close_save(&host, &s).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm03_reopen_requires_read_before_edit() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::write(ws_dir.join("test.txt"), "alpha beta\n").unwrap();

    let replies = vec![
        call_read("test.txt"),
        Reply::Answer,
        call_edit("test.txt", "alpha", "gamma"),
        Reply::Answer,
        call_read("test.txt"),
        Reply::Answer,
        call_edit("test.txt", "alpha", "gamma"),
        Reply::Answer,
    ];
    let fixture = Fixture::new("openai-chat", replies, None);
    let mut def = base_definition(&fixture.endpoint, &ws_dir);
    def.permission_mode = Some(PermissionMode::WorkspaceAccess);

    let host = SessionHost::new(Some(dir.path().join("store")));
    let prepared = PreparedCreate::persistent(def, Context::default());
    let id = prepared.conversation_id().clone();
    let session = host.create(prepared).await.unwrap();

    finish(&session, &submit(&session, "round 1 read")).await;
    close_save(&host, &session).await;

    let reopened = host.open(id).await.unwrap();
    let obs2 = finish(&reopened, &submit(&reopened, "round 2 edit")).await;
    assert_eq!(obs2.tools.calls[0].status, Some(ToolResultStatus::Rejected));
    assert!(
        tool_result_error(&reopened, obs2.tools.calls[0].call_block_id)
            .contains("must be read with read_file before editing")
    );

    finish(&reopened, &submit(&reopened, "round 3 re-read")).await;
    let obs4 = finish(&reopened, &submit(&reopened, "round 4 edit")).await;
    assert_eq!(
        obs4.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        std::fs::read_to_string(ws_dir.join("test.txt")).unwrap(),
        "gamma beta\n"
    );
    close_save(&host, &reopened).await;
}

fn command_definition(endpoint: &str, root: &Path) -> SessionDefinition {
    let mut definition = base_definition(endpoint, root);
    definition.tools.push(WorkspaceTool::RunCommand);
    definition.command = Some(CommandSettings::default());
    definition
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn call_command(arguments: Value) -> ScriptedToolCall {
    sc("run_command", arguments)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn call_command_outside(command: &str, justification: &str) -> ScriptedToolCall {
    call_command(json!({
        "command": command,
        "outside_sandbox": true,
        "justification": justification
    }))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn command_result(session: &ManagedSession, observation: &WorkObservation, index: usize) -> Value {
    tool_output(session, observation.tools.calls[index].call_block_id)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_modes_subjects_and_precheck_rejection() {
    let root = tempfile::tempdir().unwrap();
    let outside = root
        .path()
        .parent()
        .unwrap()
        .join(format!("tars-cmd-out-{}", uuid::Uuid::now_v7()));
    let replies = vec![
        Reply::Calls(vec![call_command(json!({"command": "printf no > ro.txt"}))]),
        Reply::Answer,
        Reply::Calls(vec![
            call_command(json!({"command": "printf no > bad.txt", "workdir": "../"})),
            call_command(json!({"command": "printf allow > allowed.txt"})),
            call_command(json!({"command": "printf deny > denied.txt"})),
        ]),
        Reply::Answer,
        Reply::Calls(vec![call_command(json!({"command": "printf wa > wa.txt"}))]),
        Reply::Answer,
        Reply::Calls(vec![call_command(json!({
            "command": format!("printf in > inside.txt; printf out > '{}'", outside.display())
        }))]),
        Reply::Answer,
    ];

    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let session = open_transient(&host, command_definition(&fixture.endpoint, root.path())).await;

    session
        .set_permission_mode(PermissionMode::ReadOnly)
        .unwrap();
    let obs_ro = finish(&session, &submit(&session, "ro")).await;
    assert_eq!(
        obs_ro.tools.calls[0].status,
        Some(ToolResultStatus::Rejected)
    );
    assert_eq!(
        decision_kind(&obs_ro, 0),
        PermissionDecisionKind::ModeRefused
    );

    session.set_permission_mode(PermissionMode::Ask).unwrap();
    let mut rx = session.connect_approvals();
    let approver = tokio::spawn(async move {
        let allow_req = rx.recv().await.expect("allow request");
        assert!(matches!(
            &allow_req.subject,
            ApprovalSubject::Command { command, workdir, timeout_secs: 120, target, .. }
                if command == "printf allow > allowed.txt"
                    && workdir == "."
                    && *target == CommandTarget::Sandboxed { network: CommandNetwork::None }
        ));
        allow_req.reply.send(ApprovalDecision::Allow).unwrap();
        rx.recv()
            .await
            .unwrap()
            .reply
            .send(ApprovalDecision::Deny {
                reason: Some("user policy".into()),
            })
            .unwrap();
    });
    let obs_ask = finish(&session, &submit(&session, "ask")).await;
    approver.await.unwrap();
    assert_eq!(
        obs_ask.tools.calls[0].status,
        Some(ToolResultStatus::Rejected)
    );
    assert_eq!(
        obs_ask.tools.calls[1].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs_ask.tools.calls[2].status,
        Some(ToolResultStatus::Rejected)
    );
    assert!(root.path().join("allowed.txt").exists() && !root.path().join("denied.txt").exists());

    session
        .set_permission_mode(PermissionMode::WorkspaceAccess)
        .unwrap();
    let obs_wa = finish(&session, &submit(&session, "wa")).await;
    assert_eq!(
        obs_wa.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert!(root.path().join("wa.txt").exists());

    session
        .set_permission_mode(PermissionMode::FullAccess)
        .unwrap();
    let obs_fa = finish(&session, &submit(&session, "fa")).await;
    assert_eq!(command_result(&session, &obs_fa, 0)["exit_code"], 1);
    assert!(root.path().join("inside.txt").exists() && !outside.exists());
    close_discard(&host, &session).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_outside_sandbox_modes_isolation_and_malformed_gating() {
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().parent().unwrap();
    let out_blocked = parent.join(format!("tars-out-no-{}", uuid::Uuid::now_v7()));
    let out_allowed = parent.join(format!("tars-out-ok-{}", uuid::Uuid::now_v7()));
    let out_fa = parent.join(format!("tars-out-fa-{}", uuid::Uuid::now_v7()));

    let replies = vec![
        Reply::Calls(vec![call_command_outside(
            &format!("printf x > '{}'", out_blocked.display()),
            "outside in readonly",
        )]),
        Reply::Answer,
        Reply::Calls(vec![
            call_command_outside(
                &format!("printf x > '{}'", out_blocked.display()),
                "outside without route",
            ),
            call_command(json!({
                "command": "printf x > bad.txt",
                "outside_sandbox": "yes",
                "justification": "malformed flag"
            })),
            call_command(json!({"command": "printf inside > inside.txt"})),
        ]),
        Reply::Answer,
        Reply::Calls(vec![
            call_command_outside(
                &format!("printf allow > '{}'", out_allowed.display()),
                "outside with route",
            ),
            call_command_outside(
                &format!("printf deny > '{}'", out_blocked.display()),
                "outside denied",
            ),
        ]),
        Reply::Answer,
        Reply::Calls(vec![
            call_command(json!({"command": "printf x > missing.txt", "outside_sandbox": true})),
            call_command_outside(
                &format!("{{ printf 'outside\\n'; env; }} > '{}'", out_fa.display()),
                "unconfined env check",
            ),
        ]),
        Reply::Answer,
    ];

    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let session = open_transient(&host, command_definition(&fixture.endpoint, root.path())).await;

    session
        .set_permission_mode(PermissionMode::ReadOnly)
        .unwrap();
    let obs1 = finish(&session, &submit(&session, "ro outside")).await;
    assert_eq!(decision_kind(&obs1, 0), PermissionDecisionKind::ModeRefused);

    session
        .set_permission_mode(PermissionMode::WorkspaceAccess)
        .unwrap();
    let obs2 = finish(&session, &submit(&session, "wa no route")).await;
    assert_eq!(
        decision_kind(&obs2, 0),
        PermissionDecisionKind::NoConfirmationRoute
    );
    assert_eq!(
        decision_kind(&obs2, 1),
        PermissionDecisionKind::NoConfirmationRoute
    );
    assert_eq!(
        obs2.tools.calls[2].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert!(root.path().join("inside.txt").exists() && !out_blocked.exists());

    let mut rx = session.connect_approvals();
    let approver = tokio::spawn(async move {
        let r1 = rx.recv().await.unwrap();
        assert!(matches!(
            &r1.subject,
            ApprovalSubject::Command {
                target: CommandTarget::Outside { justification },
                ..
            } if justification == "outside with route"
        ));
        r1.reply.send(ApprovalDecision::Allow).unwrap();
        rx.recv()
            .await
            .unwrap()
            .reply
            .send(ApprovalDecision::Deny {
                reason: Some("no".into()),
            })
            .unwrap();
    });
    let obs3 = finish(&session, &submit(&session, "wa route")).await;
    approver.await.unwrap();
    assert_eq!(
        obs3.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(obs3.tools.calls[1].status, Some(ToolResultStatus::Rejected));
    assert!(out_allowed.exists() && !out_blocked.exists());
    std::fs::remove_file(&out_allowed).unwrap();

    session
        .set_permission_mode(PermissionMode::FullAccess)
        .unwrap();
    let obs4 = finish(&session, &submit(&session, "fa outside")).await;
    assert_eq!(obs4.tools.calls[0].status, Some(ToolResultStatus::Rejected));
    assert!(
        tool_result_error(&session, obs4.tools.calls[0].call_block_id).contains("justification")
    );
    assert_eq!(
        obs4.tools.calls[1].status,
        Some(ToolResultStatus::Succeeded)
    );
    let written = std::fs::read_to_string(&out_fa).unwrap();
    assert!(written.starts_with("outside\n") && written.contains("TMPDIR="));
    assert!(!written.contains("CARGO_") && !written.contains("SSH_AUTH_SOCK"));
    std::fs::remove_file(&out_fa).unwrap();
    close_discard(&host, &session).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_timeout_and_queued_rejection_repair_semantics() {
    let root = tempfile::tempdir().unwrap();
    let replies = vec![
        Reply::Calls(vec![call_command(json!({
            "command": "sleep 5; printf done > timeout.txt",
            "timeout_secs": 1
        }))]),
        Reply::Answer,
        Reply::Calls(vec![
            call_command(json!({
                "command": "printf started > started.txt; sleep 30; printf done > first.txt"
            })),
            call_command(json!({"command": "printf queued > queued.txt", "timeout_secs": 1})),
        ]),
        Reply::Answer,
    ];
    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let mut definition = command_definition(&fixture.endpoint, root.path());
    definition.work_timeout_secs = Some(30);
    let session = open_transient(&host, definition).await;
    session
        .set_permission_mode(PermissionMode::FullAccess)
        .unwrap();

    let timeout_obs = finish(&session, &submit(&session, "timeout")).await;
    assert_eq!(
        timeout_obs.tools.calls[0].status,
        Some(ToolResultStatus::TimedOut)
    );
    assert_eq!(
        command_result(&session, &timeout_obs, 0)["may_have_partially_executed"],
        true
    );

    let work = submit(&session, "queued command");
    until(|| root.path().join("started.txt").exists()).await;
    until(|| {
        session
            .observe(&work)
            .unwrap()
            .tools
            .calls
            .get(1)
            .and_then(|c| c.status.clone())
            == Some(ToolResultStatus::Rejected)
    })
    .await;
    session.cancel(&work).unwrap();
    let observation = finish(&session, &work).await;
    assert_eq!(
        observation.tools.calls[0].status,
        Some(ToolResultStatus::UnknownOutcome)
    );
    assert_eq!(
        observation.tools.calls[1].status,
        Some(ToolResultStatus::Rejected)
    );

    let plan = session
        .plan_repair(RepairMode::AdoptOriginal(work))
        .unwrap();
    let summary = plan.summary();
    assert_eq!(summary.command_warnings_count, 1);
    assert_eq!(
        summary.write_warnings[0].call_block_id,
        observation.tools.calls[0].call_block_id
    );
    assert_eq!(summary.write_warnings[0].kind, RepairWarningKind::Command);
    close_discard(&host, &session).await;
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_tool_creation_fails_on_unsupported_platform() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new("openai-chat", vec![Reply::Answer], None);
    let host = SessionHost::new(None);
    let error = host
        .create(PreparedCreate::transient(
            command_definition(&fixture.endpoint, root.path()),
            Context::default(),
        ))
        .await
        .err()
        .expect("run_command must fail closed on unsupported platforms");
    let reason = error.to_string();
    assert!(
        reason.contains("requires a platform sandbox backend")
            && reason.contains(std::env::consts::OS)
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_cancel_repair_warns_adopts_and_never_reruns() {
    for outside in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let storage = tempfile::tempdir().unwrap();
        let marker = root
            .path()
            .parent()
            .unwrap()
            .join(format!("tars-outside-repair-{}", uuid::Uuid::now_v7()));
        let marker_write = if outside {
            format!("printf outside > '{}';", marker.display())
        } else {
            String::new()
        };
        let command = format!(
            "printf x >> runs.txt; {marker_write} printf started > started.txt; sleep 30; printf done > done.txt"
        );
        let call = if outside {
            call_command_outside(&command, "needs to run outside the workspace")
        } else {
            call_command(json!({ "command": command }))
        };
        let fixture = Fixture::new(
            "openai-chat",
            vec![Reply::Calls(vec![call]), Reply::Answer],
            None,
        );
        let host = SessionHost::new(Some(storage.path().join("store")));
        let mut definition = command_definition(&fixture.endpoint, root.path());
        definition.work_timeout_secs = Some(30);
        let session = host
            .create(PreparedCreate::persistent(definition, Context::default()))
            .await
            .unwrap();
        session
            .set_permission_mode(PermissionMode::FullAccess)
            .unwrap();
        session.wait_saved().await.unwrap();

        let work = submit(&session, "long command");
        until(|| root.path().join("started.txt").exists()).await;
        session.cancel(&work).unwrap();
        let observation = finish(&session, &work).await;
        let original_id = observation.tools.calls[0].call_block_id;

        let plan = session
            .plan_repair(RepairMode::AdoptOriginal(work))
            .unwrap();
        assert_eq!(plan.summary().command_warnings_count, 1);
        assert_eq!(plan.summary().write_warnings[0].call_block_id, original_id);
        assert!(
            plan.summary().write_warnings[0]
                .advice()
                .contains("may have executed")
        );
        session.apply_repair(&plan).unwrap();
        session.wait_saved().await.unwrap();

        let next_obs = finish(&session, &submit(&session, "continue")).await;
        assert!(next_obs.tools.calls.is_empty());
        assert_eq!(
            std::fs::read_to_string(root.path().join("runs.txt")).unwrap(),
            "x"
        );
        let second_req = fixture.requests.lock().unwrap()[1].to_string();
        assert!(
            second_req.contains("material_repair")
                && second_req.contains("no acceptable result was observed")
        );
        assert!(!root.path().join("done.txt").exists());
        assert_eq!(marker.exists(), outside);
        if outside {
            std::fs::remove_file(&marker).unwrap();
        }
        close_save(&host, &session).await;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rc03_tl08_command_rules_grants_session_allow_and_denied_skip_prepare() {
    use tars_governance::rules::{CommandRule, CommandRuleSet, RuleDecision};
    use tars_governance::{RuleScope, RuleSource};

    let root = tempfile::tempdir().unwrap();
    let parent = root.path().parent().unwrap();
    let outside_allowed = parent.join(format!("tars-rule-out-ok-{}", uuid::Uuid::now_v7()));
    let outside_blocked = parent.join(format!("tars-rule-out-no-{}", uuid::Uuid::now_v7()));

    let rule = |prefix: &[&str], decision, outside_sandbox| CommandRule {
        prefix: prefix.iter().map(|s| (*s).into()).collect(),
        decision,
        outside_sandbox,
    };
    let rules = CommandRuleSet::with_layers(
        vec![rule(&["mkdir", "denied_dir"], RuleDecision::Deny, false)],
        vec![
            rule(&["mkdir", "asked_dir"], RuleDecision::Ask, false),
            rule(&["mkdir"], RuleDecision::Allow, false),
            rule(&["touch"], RuleDecision::Allow, true),
        ],
        vec![],
    );

    let replies = vec![
        Reply::Calls(vec![call_command(json!({"command": "mkdir denied_dir"}))]),
        Reply::Answer,
        Reply::Calls(vec![call_command(json!({"command": "mkdir readonly_dir"}))]),
        Reply::Answer,
        Reply::Calls(vec![call_command(json!({"command": "mkdir asked_dir"}))]),
        Reply::Answer,
        Reply::Calls(vec![call_command(json!({"command": "mkdir allowed_dir"}))]),
        Reply::Answer,
        Reply::Calls(vec![
            call_command_outside(
                &format!("mkdir '{}'", outside_blocked.display()),
                "rule lacks outside_sandbox",
            ),
            call_command_outside(
                &format!("touch '{}'", outside_allowed.display()),
                "rule grants outside_sandbox",
            ),
        ]),
        Reply::Answer,
        Reply::Calls(vec![
            call_command(json!({"command": "echo first a"})),
            call_command(json!({"command": "echo first b"})),
        ]),
        Reply::Answer,
    ];

    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let session = open_transient(&host, command_definition(&fixture.endpoint, root.path())).await;
    session.set_command_rules(rules);

    session
        .set_permission_mode(PermissionMode::FullAccess)
        .unwrap();
    let obs1 = finish(&session, &submit(&session, "turn 1")).await;
    let d1 = obs1.tools.calls[0].permission_decision.as_ref().unwrap();
    assert_eq!(d1.kind, PermissionDecisionKind::RuleDenied);
    assert_eq!(
        d1.rule,
        Some(RuleSource {
            scope: RuleScope::User,
            prefix: vec!["mkdir".into(), "denied_dir".into()],
        })
    );
    let ws_tools = session.workspace_tools().unwrap();
    assert_eq!(
        (
            ws_tools.command_decode_count(),
            ws_tools.command().unwrap().check_count()
        ),
        (0, 0)
    );

    session
        .set_permission_mode(PermissionMode::ReadOnly)
        .unwrap();
    let obs2 = finish(&session, &submit(&session, "turn 2")).await;
    assert_eq!(decision_kind(&obs2, 0), PermissionDecisionKind::ModeRefused);

    session
        .set_permission_mode(PermissionMode::FullAccess)
        .unwrap();
    let obs3 = finish(&session, &submit(&session, "turn 3")).await;
    assert_eq!(
        decision_kind(&obs3, 0),
        PermissionDecisionKind::NoConfirmationRoute
    );

    session.set_permission_mode(PermissionMode::Ask).unwrap();
    let obs4 = finish(&session, &submit(&session, "turn 4")).await;
    assert_eq!(decision_kind(&obs4, 0), PermissionDecisionKind::RuleAllowed);
    assert!(root.path().join("allowed_dir").is_dir());

    session
        .set_permission_mode(PermissionMode::WorkspaceAccess)
        .unwrap();
    let obs5 = finish(&session, &submit(&session, "turn 5")).await;
    assert_eq!(
        decision_kind(&obs5, 0),
        PermissionDecisionKind::NoConfirmationRoute
    );
    assert_eq!(decision_kind(&obs5, 1), PermissionDecisionKind::RuleAllowed);
    assert!(!outside_blocked.exists() && outside_allowed.exists());
    let _ = std::fs::remove_file(&outside_allowed);

    session.set_permission_mode(PermissionMode::Ask).unwrap();
    let decode_before = ws_tools.command_decode_count();
    let check_before = ws_tools.command().unwrap().check_count();
    let mut rx = session.connect_approvals();
    let approver = tokio::spawn(async move {
        rx.recv()
            .await
            .unwrap()
            .reply
            .send(ApprovalDecision::AllowForSession)
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), rx.recv())
                .await
                .is_err()
        );
    });
    let obs6 = finish(&session, &submit(&session, "turn 6 session rule")).await;
    approver.await.unwrap();
    assert_eq!(
        decision_kind(&obs6, 0),
        PermissionDecisionKind::AskedAndAllowed
    );
    assert_eq!(decision_kind(&obs6, 1), PermissionDecisionKind::RuleAllowed);
    assert_eq!(
        (
            ws_tools.command_decode_count() - decode_before,
            ws_tools.command().unwrap().check_count() - check_before
        ),
        (2, 2)
    );
    close_discard(&host, &session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tl04_t7_unselected_builtin_tools_match_unknown_tools_with_unavailable_decision() {
    let root = tempfile::tempdir().unwrap();
    let single_batch = || {
        Reply::Calls(vec![
            sc(
                "write_file",
                json!({"path": "unselected.txt", "content": "nope"}),
            ),
            sc("run_command", json!({"command": "echo nope"})),
            sc("nonexistent_tool", json!({"x": 1})),
        ])
    };
    let replies = (0..4)
        .flat_map(|_| [single_batch(), Reply::Answer])
        .collect();
    let fixture = Fixture::new("openai-chat", replies, None);
    let host = SessionHost::new(None);
    let mut def = base_definition(&fixture.endpoint, root.path());
    def.tools = vec![WorkspaceTool::ReadFile];
    let session = open_transient(&host, def).await;
    let mut rx = session.connect_approvals();

    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::WorkspaceAccess,
        PermissionMode::FullAccess,
    ] {
        session.set_permission_mode(mode).unwrap();
        let obs = finish(&session, &submit(&session, &format!("unselected-{mode}"))).await;
        for (idx, expected_name) in ["write_file", "run_command", "nonexistent_tool"]
            .iter()
            .enumerate()
        {
            let call = &obs.tools.calls[idx];
            assert_eq!(call.status, Some(ToolResultStatus::Rejected));
            let d = call.permission_decision.as_ref().unwrap();
            assert_eq!(
                (d.mode, d.kind),
                (mode, PermissionDecisionKind::Unavailable)
            );
            assert_eq!(
                tool_result_error(&session, call.call_block_id),
                format!("tool '{expected_name}' is not available")
            );
        }
        assert!(rx.try_recv().is_err());
    }
    assert!(!root.path().join("unselected.txt").exists());
    close_discard(&host, &session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tl07_t5_staging_clears_across_rejections_cancels_and_execution() {
    let host = SessionHost::new(None);
    for case in ["mode_refused", "user_declined", "mode_switched", "allowed"] {
        let root = tempfile::tempdir().unwrap();
        let call = if case == "mode_refused" {
            call_edit("t5.txt", "a", "b")
        } else {
            call_write("t5.txt", "data")
        };
        let fixture = Fixture::new("openai-chat", vec![call, Reply::Answer], None);
        let mut def = base_definition(&fixture.endpoint, root.path());
        if case == "mode_refused" {
            def.permission_mode = Some(PermissionMode::ReadOnly);
        }
        let session = open_transient(&host, def).await;
        let mut _rx_keep = None;
        let rx_guard = match case {
            "user_declined" | "allowed" => {
                let mut rx = session.connect_approvals();
                let decision = if case == "allowed" {
                    ApprovalDecision::Allow
                } else {
                    ApprovalDecision::Deny {
                        reason: Some("no".into()),
                    }
                };
                Some(tokio::spawn(async move {
                    rx.recv().await.unwrap().reply.send(decision).unwrap();
                }))
            }
            "mode_switched" => {
                _rx_keep = Some(session.connect_approvals());
                let s = session.clone();
                session.set_test_after_prepare_hook(Arc::new(move || {
                    s.set_permission_mode(PermissionMode::ReadOnly).unwrap();
                }));
                None
            }
            _ => None,
        };

        let obs = finish(&session, &submit(&session, case)).await;
        if let Some(handle) = rx_guard {
            handle.await.unwrap();
        }
        let started = session.workspace_tools().unwrap().metrics().started;
        if case == "allowed" {
            assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));
            assert!(root.path().join("t5.txt").exists());
        } else {
            let expected = if case == "user_declined" {
                PermissionDecisionKind::AskedAndDenied
            } else {
                PermissionDecisionKind::ModeRefused
            };
            assert_eq!(
                (obs.tools.calls[0].status.clone(), decision_kind(&obs, 0)),
                (Some(ToolResultStatus::Rejected), expected)
            );
            assert!(!root.path().join("t5.txt").exists());
            assert_eq!(started, usize::from(case != "mode_refused"));
        }
        close_discard(&host, &session).await;
    }

    for cancel_on_first in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let replies = vec![
            Reply::Calls(vec![
                sc("write_file", json!({"path": "first.txt", "content": "1"})),
                sc("write_file", json!({"path": "second.txt", "content": "2"})),
            ]),
            Reply::Answer,
        ];
        let fixture = Fixture::new("openai-chat", replies, None);
        let session = open_transient(&host, base_definition(&fixture.endpoint, root.path())).await;

        let mut rx = session.connect_approvals();
        let target_entered = Arc::new(tokio::sync::Notify::new());
        let notify = target_entered.clone();
        let approval_task = tokio::spawn(async move {
            let req1 = rx.recv().await.expect("first approval");
            if !cancel_on_first {
                req1.reply.send(ApprovalDecision::Allow).unwrap();
                let _req2 = rx.recv().await.expect("second approval");
            }
            notify.notify_one();
            std::future::pending::<()>().await;
        });

        let work = submit(&session, "cancel during batch");
        target_entered.notified().await;
        session.cancel(&work).unwrap();
        let _ = session.wait(&work, Duration::from_secs(5)).await.unwrap();
        approval_task.abort();
        session.wait_saved().await.unwrap();

        assert!(
            !root.path().join("first.txt").exists() && !root.path().join("second.txt").exists()
        );
        assert_eq!(
            session.workspace_tools().unwrap().metrics().started,
            if cancel_on_first { 1 } else { 2 }
        );
        close_discard(&host, &session).await;
    }
}
