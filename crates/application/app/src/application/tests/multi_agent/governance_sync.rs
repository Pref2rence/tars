use super::*;
use causa::kernel::ToolResultStatus;
use tars_kernel::definition::CommandSettings;

fn latest_tool_result(
    session: &ManagedSession,
    agent_id: &str,
) -> (ToolResultStatus, serde_json::Value) {
    let snap = session.read_agent_materials(agent_id).unwrap();
    let payload = snap
        .context
        .blocks()
        .iter()
        .rev()
        .find_map(|block| match block.content() {
            BlockContent::ToolResult(result) => Some(result),
            _ => None,
        })
        .expect("expected ToolResult block in child agent context");
    (payload.status.clone(), payload.output.content.clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pg01_reusable_subagent_observes_live_parent_mode_tightening_and_readonly_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let ws_root = dir.path().join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    let ws_root = ws_root.canonicalize().unwrap();

    let general_gw = ScriptedGateway::new(
        vec![
            // Turn 1 (parent in WorkspaceAccess): write succeeds directly.
            ScriptedStep::tool(
                "write_file",
                serde_json::json!({ "path": "turn1.txt", "content": "ok-1" }),
            ),
            ScriptedStep::text("turn 1 done"),
            // Turn 2 (parent downgraded to ReadOnly): write is rejected by live clamped mode.
            ScriptedStep::tool(
                "write_file",
                serde_json::json!({ "path": "turn2.txt", "content": "blocked" }),
            ),
            ScriptedStep::text("turn 2 rejected"),
        ],
        "done",
    );
    let readonly_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::text("readonly boot"),
            // Turn 2 (counterexample: parent widened to FullAccess, child ceiling stays ReadOnly).
            ScriptedStep::tool(
                "write_file",
                serde_json::json!({ "path": "escape.txt", "content": "nope" }),
            ),
            ScriptedStep::text("readonly still blocked"),
        ],
        "done",
    );

    let host = SessionHost::new(Some(store));
    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "general-writer" => Some(general_gw.clone()),
        "readonly-explorer" => Some(readonly_gw.clone()),
        _ => None,
    })));

    let mut def = definition();
    def.workspace_root = Some(ws_root.clone());
    def.tools = vec![WorkspaceTool::ReadFile, WorkspaceTool::WriteFile];
    def.permission_mode = Some(PermissionMode::WorkspaceAccess);
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);

    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    let mut spawn_general = spawn_req(&root_id, "general-writer", "write turn1");
    spawn_general.interaction = AgentInteraction::Reusable;
    let gen_rec = session.spawn_agent(spawn_general).await.unwrap();
    let gen_boot = session
        .wait_agent_operation(&gen_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(gen_boot.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(ws_root.join("turn1.txt")).unwrap(),
        "ok-1"
    );

    let mut spawn_ro = spawn_req(&root_id, "readonly-explorer", "boot");
    spawn_ro.interaction = AgentInteraction::Reusable;
    spawn_ro.narrowing.permission_mode = Some(PermissionMode::ReadOnly);
    let ro_rec = session.spawn_agent(spawn_ro).await.unwrap();
    let ro_boot = session
        .wait_agent_operation(&ro_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(ro_boot.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();

    // Parent tightens live permission mode to ReadOnly -> already-assembled general child obeys immediately.
    session
        .set_permission_mode(PermissionMode::ReadOnly)
        .unwrap();
    let gen_t2_rec = session
        .message_agent(msg_req(&root_id, &gen_boot.agent_id, "try turn2 write"))
        .await
        .unwrap();
    let gen_turn2 = session
        .wait_agent_operation(&gen_t2_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(gen_turn2.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    let (status2, content2) = latest_tool_result(&session, &gen_boot.agent_id);
    assert_eq!(status2, ToolResultStatus::Rejected);
    assert_eq!(
        content2["error"],
        "the current permission mode 'read-only' does not allow this write"
    );
    assert!(!ws_root.join("turn2.txt").exists());

    // Counterexample: widening parent to FullAccess never widens a child pinned to ReadOnly.
    session
        .set_permission_mode(PermissionMode::FullAccess)
        .unwrap();
    let ro_t2_rec = session
        .message_agent(msg_req(&root_id, &ro_boot.agent_id, "try escape write"))
        .await
        .unwrap();
    let ro_turn2 = session
        .wait_agent_operation(&ro_t2_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(ro_turn2.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    let (ro_status, ro_content) = latest_tool_result(&session, &ro_boot.agent_id);
    assert_eq!(ro_status, ToolResultStatus::Rejected);
    assert_eq!(
        ro_content["error"],
        "the current permission mode 'read-only' does not allow this write"
    );
    assert!(!ws_root.join("escape.txt").exists());

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pg02_assembled_subagent_redecides_in_flight_write_when_parent_downgrades_after_prepare() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let ws_root = dir.path().join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    let ws_root = ws_root.canonicalize().unwrap();

    let child_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::text("boot assembled"),
            ScriptedStep::tool(
                "write_file",
                serde_json::json!({ "path": "inflight.txt", "content": "must-not-land" }),
            ),
            ScriptedStep::text("handled rejection"),
        ],
        "done",
    );

    let host = SessionHost::new(Some(store));
    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| {
        (name == "inflight-writer").then_some(child_gw.clone())
    })));

    let mut def = definition();
    def.workspace_root = Some(ws_root.clone());
    def.tools = vec![WorkspaceTool::WriteFile];
    def.permission_mode = Some(PermissionMode::WorkspaceAccess);
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);

    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    let mut spawn = spawn_req(&root_id, "inflight-writer", "boot");
    spawn.interaction = AgentInteraction::Reusable;
    let boot_rec = session.spawn_agent(spawn).await.unwrap();
    let boot = session
        .wait_agent_operation(&boot_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();

    let session_for_hook = session.clone();
    session.set_test_agent_after_prepare_hook(
        &boot.agent_id,
        Arc::new(move || {
            session_for_hook
                .set_permission_mode(PermissionMode::ReadOnly)
                .unwrap();
        }),
    );

    let turn2_rec = session
        .message_agent(msg_req(&root_id, &boot.agent_id, "write mid-downgrade"))
        .await
        .unwrap();
    let turn2 = session
        .wait_agent_operation(&turn2_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(turn2.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    let (status, content) = latest_tool_result(&session, &boot.agent_id);
    assert_eq!(status, ToolResultStatus::Rejected);
    assert_eq!(
        content["error"],
        "the current permission mode 'read-only' does not allow this write"
    );
    assert!(!ws_root.join("inflight.txt").exists());

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pg03_pg04_session_and_workspace_command_rules_sync_across_root_and_assembled_subagents() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let ws_root = dir.path().join("ws");
    std::fs::create_dir_all(ws_root.join(".tars")).unwrap();
    std::fs::write(
        ws_root.join(".tars/permissions.toml"),
        "version = 1\n\n[[command]]\nprefix = [\"echo\", \"ws-allow\"]\ndecision = \"allow\"\n",
    )
    .unwrap();
    let ws_root = ws_root.canonicalize().unwrap();
    let user_rules = dir.path().join("user-permissions.toml");

    let child_a_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::text("child-a boot"),
            // 1) PG03: child-a runs `echo sess-shared one` -> approved with AllowForSession.
            ScriptedStep::tool(
                "run_command",
                serde_json::json!({ "command": "echo sess-shared one" }),
            ),
            ScriptedStep::text("child-a sessdone"),
            // 2) PG04: after root trusts workspace rules, `echo ws-allow hi` runs without prompt.
            ScriptedStep::tool(
                "run_command",
                serde_json::json!({ "command": "echo ws-allow hi" }),
            ),
            ScriptedStep::text("child-a ws-allow done"),
            // 3) PG04: child-a saves a new workspace rule via AllowInWorkspace.
            ScriptedStep::tool(
                "run_command",
                serde_json::json!({ "command": "echo added-by-a alpha" }),
            ),
            ScriptedStep::text("child-a append done"),
        ],
        "done",
    );
    let child_b_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::text("child-b boot"),
            // 1) PG03: child-b runs `echo sess-shared two` -> auto-allowed with zero prompt!
            ScriptedStep::tool(
                "run_command",
                serde_json::json!({ "command": "echo sess-shared two" }),
            ),
            ScriptedStep::text("child-b auto-allowed"),
            // 2) PG03: after root removes session rule, `echo sess-shared three` prompts again (denied).
            ScriptedStep::tool(
                "run_command",
                serde_json::json!({ "command": "echo sess-shared three" }),
            ),
            ScriptedStep::text("child-b after remove"),
            // 3) PG04: child-b appends a second workspace rule cleanly on top of child-a's raw text!
            ScriptedStep::tool(
                "run_command",
                serde_json::json!({ "command": "echo added-by-b beta" }),
            ),
            ScriptedStep::text("child-b append done"),
        ],
        "done",
    );

    let host = SessionHost::new(Some(store)).with_user_rules_path(Some(user_rules));
    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "child-a" => Some(child_a_gw.clone()),
        "child-b" => Some(child_b_gw.clone()),
        _ => None,
    })));

    let mut def = definition();
    def.workspace_root = Some(ws_root.clone());
    def.tools = vec![WorkspaceTool::RunCommand];
    def.command = Some(CommandSettings::default());
    def.permission_mode = Some(PermissionMode::Ask);
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);

    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    assert!(!session.workspace_rules_trusted());
    let root_id = entry_id(&session);
    let mut approvals_rx = session.connect_approvals();

    // Assemble both reusable children BEFORE any rule mutations or workspace trust acceptance.
    let mut spawn_a = spawn_req(&root_id, "child-a", "boot");
    spawn_a.interaction = AgentInteraction::Reusable;
    let boot_a_rec = session.spawn_agent(spawn_a).await.unwrap();
    let boot_a = session
        .wait_agent_operation(&boot_a_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();
    let mut spawn_b = spawn_req(&root_id, "child-b", "boot");
    spawn_b.interaction = AgentInteraction::Reusable;
    let boot_b_rec = session.spawn_agent(spawn_b).await.unwrap();
    let boot_b = session
        .wait_agent_operation(&boot_b_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();

    // PG03 Step 1: child-a prompts (can_save_workspace_rule == false while untrusted) -> AllowForSession.
    let approve_a1 = tokio::spawn(async move {
        let req = tokio::time::timeout(Duration::from_secs(10), approvals_rx.recv())
            .await
            .unwrap()
            .expect("approval prompt from child-a");
        if let ApprovalSubject::Command {
            can_save_workspace_rule,
            ..
        } = &req.subject
        {
            assert!(!*can_save_workspace_rule);
        } else {
            panic!("expected Command subject");
        }
        req.reply.send(ApprovalDecision::AllowForSession).unwrap();
        approvals_rx
    });
    let msg_a1 = session
        .message_agent(msg_req(&root_id, &boot_a.agent_id, "run sess-shared one"))
        .await
        .expect("child-a first round admission");
    approvals_rx = approve_a1.await.unwrap();
    let out_a1 = session
        .wait_agent_operation(&msg_a1.operation_id)
        .await
        .unwrap();
    assert_eq!(out_a1.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(session.command_rules_snapshot().session_rules().len(), 1);
    assert_eq!(
        latest_tool_result(&session, &boot_a.agent_id).0,
        ToolResultStatus::Succeeded
    );

    // PG03 Step 2: already-assembled sibling child-b runs matching prefix with ZERO prompt!
    let msg_b1 = session
        .message_agent(msg_req(&root_id, &boot_b.agent_id, "run sess-shared two"))
        .await
        .unwrap();
    let out_b1 = session
        .wait_agent_operation(&msg_b1.operation_id)
        .await
        .unwrap();
    assert_eq!(out_b1.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(
        latest_tool_result(&session, &boot_b.agent_id).0,
        ToolResultStatus::Succeeded
    );

    // PG03 Step 3: root removes session rule -> already-assembled child-b immediately prompts again!
    assert!(session.remove_session_rule(0).unwrap());
    assert!(session.command_rules_snapshot().session_rules().is_empty());
    let deny_b2 = tokio::spawn(async move {
        let req = tokio::time::timeout(Duration::from_secs(10), approvals_rx.recv())
            .await
            .unwrap()
            .expect("prompt after session rule removal");
        req.reply
            .send(ApprovalDecision::Deny {
                reason: Some("revoked".into()),
            })
            .unwrap();
        approvals_rx
    });
    let msg_b2 = session
        .message_agent(msg_req(&root_id, &boot_b.agent_id, "run sess-shared three"))
        .await
        .unwrap();
    approvals_rx = deny_b2.await.unwrap();
    let out_b2 = session
        .wait_agent_operation(&msg_b2.operation_id)
        .await
        .unwrap();
    assert_eq!(out_b2.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(
        latest_tool_result(&session, &boot_b.agent_id).0,
        ToolResultStatus::Rejected
    );

    // PG04 Step 1: root trusts `.tars/permissions.toml` -> already-assembled child-a immediately
    // activates `echo ws-allow` without prompting!
    assert_eq!(session.trust_workspace_rules().await.unwrap(), 1);
    assert!(session.workspace_rules_trusted());
    let msg_a_ws = session
        .message_agent(msg_req(&root_id, &boot_a.agent_id, "run ws-allow"))
        .await
        .unwrap();
    let out_a_ws = session
        .wait_agent_operation(&msg_a_ws.operation_id)
        .await
        .unwrap();
    assert_eq!(out_a_ws.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(
        latest_tool_result(&session, &boot_a.agent_id).0,
        ToolResultStatus::Succeeded
    );

    // PG04 Step 2: child-a then child-b both append workspace rules (`AllowInWorkspace`),
    // verifying `can_save_workspace_rule == true` and shared `trusted_raw_text` chaining!
    for (target_id, label) in [
        (&boot_a.agent_id, "append-a"),
        (&boot_b.agent_id, "append-b"),
    ] {
        let save_task = tokio::spawn(async move {
            let req = tokio::time::timeout(Duration::from_secs(10), approvals_rx.recv())
                .await
                .unwrap()
                .expect("workspace append approval prompt");
            if let ApprovalSubject::Command {
                can_save_workspace_rule,
                ..
            } = &req.subject
            {
                assert!(*can_save_workspace_rule);
            } else {
                panic!("expected Command subject");
            }
            req.reply.send(ApprovalDecision::AllowInWorkspace).unwrap();
            approvals_rx
        });
        let msg_rec = session
            .message_agent(msg_req(&root_id, target_id, label))
            .await
            .unwrap();
        approvals_rx = save_task.await.unwrap();
        let msg_out = session
            .wait_agent_operation(&msg_rec.operation_id)
            .await
            .unwrap();
        assert_eq!(msg_out.status, OperationStatus::Completed);
        session.wait_settled().await.unwrap();
        assert_eq!(
            latest_tool_result(&session, target_id).0,
            ToolResultStatus::Succeeded
        );
    }
    drop(approvals_rx);

    assert_eq!(session.command_rules_snapshot().workspace_rules().len(), 3);
    let persisted_toml = std::fs::read_to_string(ws_root.join(".tars/permissions.toml")).unwrap();
    assert!(persisted_toml.contains("added-by-a"));
    assert!(persisted_toml.contains("added-by-b"));

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}
