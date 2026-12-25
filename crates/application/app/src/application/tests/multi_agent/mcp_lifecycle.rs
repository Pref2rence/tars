use super::*;
use causa::kernel::{ModelUsage, ToolResultStatus, current_tools};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tars_kernel::definition::{CodeExecutionSettings, McpApproval, McpServerConfig};

fn fixture_program() -> PathBuf {
    let exe = std::env::current_exe().expect("test binary path");
    let profile = exe
        .parent()
        .and_then(Path::parent)
        .expect("test binary under target/<profile>/deps");
    let program = profile.join("examples").join("mcp_stdio_fixture");
    assert!(
        program.is_file(),
        "MCP fixture not found at {}; run tests through `cargo test`",
        program.display()
    );
    program
}

fn wrapped_stdio_server(
    id: &str,
    role: &str,
    approval: McpApproval,
    spawn_log: &Path,
) -> McpServerConfig {
    McpServerConfig {
        id: id.into(),
        command: Some("/bin/sh".into()),
        args: vec![
            "-c".into(),
            "echo $$ >> \"$1\"; exec \"$2\"".into(),
            "--".into(),
            spawn_log.display().to_string(),
            fixture_program().display().to_string(),
        ],
        url: None,
        env: BTreeMap::from([("TARS_MCP_FIXTURE_ROLE".to_owned(), role.to_owned())]),
        headers: BTreeMap::new(),
        startup_timeout_sec: 10,
        tool_timeout_sec: 10,
        enabled_tools: None,
        disabled_tools: None,
        approval,
        tools: BTreeMap::new(),
        required: false,
        defer: None,
    }
}

fn spawn_count(spawn_log: &Path) -> usize {
    std::fs::read_to_string(spawn_log)
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

fn latest_tool_result(session: &ManagedSession, agent_id: &str) -> (ToolResultStatus, Value) {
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

struct UsageOrErrorGateway {
    fail: bool,
    response_text: String,
    usage: Option<ModelUsage>,
}

#[async_trait::async_trait]
impl ModelGateway for UsageOrErrorGateway {
    async fn invoke(
        &self,
        _request: &ModelRequest,
        _control: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        if self.fail {
            return Err(ModelInvokeError::new(
                ModelInvokeErrorKind::InvalidRequest,
                "injected invalid request",
            ));
        }
        let mut out = ModelOutput::new(
            ModelResponse {
                items: vec![ModelItem::text(self.response_text.clone())],
            },
            ModelStopReason::EndTurn,
        );
        out.usage = self.usage.clone();
        Ok(out)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ml01_four_concurrent_subagents_share_single_mcp_stdio_subprocess() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let ws_root = dir.path().join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    let ws_root = ws_root.canonicalize().unwrap();
    let spawn_log = dir.path().join("shared_spawns.log");

    let mut entered_list = Vec::new();
    let mut release_list = Vec::new();
    let mut worker_gateways = BTreeMap::new();
    for idx in 0..4 {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let name = format!("worker-{idx}");
        let gw = ScriptedGateway::new(
            vec![
                ScriptedStep {
                    entered: Some(entered.clone()),
                    release: Some(release.clone()),
                    response_text: None,
                    tool_calls: vec![ToolCallDraft::new(
                        "mcp_shared_echo",
                        json!({ "worker": idx }),
                    )],
                    capture_blocks: None,
                    wait_for_cancel: false,
                },
                ScriptedStep::text(format!("done-{idx}")),
            ],
            "done",
        );
        entered_list.push(entered);
        release_list.push(release);
        worker_gateways.insert(name, gw);
    }

    let host = SessionHost::new(Some(store));
    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| {
        worker_gateways
            .get(name)
            .map(|gw| gw.clone() as Arc<dyn ModelGateway>)
    })));

    let mut def = definition();
    def.workspace_root = Some(ws_root);
    def.permission_mode = Some(PermissionMode::FullAccess);
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);
    def.mcp_servers = vec![wrapped_stdio_server(
        "shared",
        "serve",
        McpApproval::Prompt,
        &spawn_log,
    )];

    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    assert_eq!(spawn_count(&spawn_log), 1);
    let root_id = entry_id(&session);

    let mut receipts = Vec::new();
    for idx in 0..4 {
        let name = format!("worker-{idx}");
        let mut req = spawn_req(&root_id, &name, &format!("run {idx}"));
        req.interaction = AgentInteraction::SingleWork;
        let rec = session.spawn_agent(req).await.unwrap();
        receipts.push((idx, rec));
    }

    // Wait until all 4 child agents are simultaneously assembled and inside Round 1.
    for entered in &entered_list {
        tokio::time::timeout(Duration::from_secs(10), entered.notified())
            .await
            .expect("worker entered round 1");
    }
    assert_eq!(
        spawn_count(&spawn_log),
        1,
        "spawning 4 concurrent subagents must not fork extra MCP stdio subprocesses"
    );

    // Release all 4 subagents simultaneously to call `mcp_shared_echo`.
    for release in &release_list {
        release.notify_one();
    }

    let coord = session.entry.coordinator.get().unwrap();
    for (idx, rec) in &receipts {
        until(|| {
            session
                .agent_snapshot(&rec.agent_id)
                .is_some_and(|s| s.active_operation_id.is_none() && s.material_revision >= 1)
        })
        .await;
        let read = session
            .read_agent(&rec.operation_id, 0, 1024)
            .await
            .unwrap();
        assert_eq!(read.status, OperationStatus::Completed);
        assert_eq!(read.page.content, format!("done-{idx}"));

        let (tool_status, tool_output) = latest_tool_result(&session, &rec.agent_id);
        assert_eq!(tool_status, ToolResultStatus::Succeeded);
        assert_eq!(
            tool_output,
            json!(format!(r#"echo-result:{{"worker":{idx}}}"#))
        );
        assert_eq!(
            coord.agent_has_live_runtime_for_test(&rec.agent_id),
            Some((false, false))
        );
    }

    assert_eq!(spawn_count(&spawn_log), 1);
    session.wait_saved().await.unwrap();
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ml02_child_mcp_allow_list_isolates_direct_calls_and_run_code_subcalls() {
    let dir = tempfile::tempdir().unwrap();
    let ws_root = dir.path().join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    let ws_root = ws_root.canonicalize().unwrap();
    let spawn_a = dir.path().join("spawn_a.log");
    let spawn_b = dir.path().join("spawn_b.log");
    let calls_b = dir.path().join("calls_b.log");

    let run_code_js = r#"
const listed = await tools.list();
const names = listed.map((t) => t.name);
const descA = await tools.describe("mcp_srva_lookup");
const resA = await tools.call("mcp_srva_lookup", { q: "allowed" });
let descBErr = false;
try { await tools.describe("mcp_srvb_lookup"); } catch (e) { descBErr = true; }
let callBErr = false;
try { await tools.call("mcp_srvb_lookup", { q: "denied" }); } catch (e) { callBErr = true; }
return { names, descAName: descA.name, resA, descBErr, callBErr };
"#;

    let narrowed_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::tool("mcp_srvb_lookup", json!({ "q": "forged" })),
            ScriptedStep::text("turn 1 forged call rejected"),
            ScriptedStep::tool("run_code", json!({ "code": run_code_js })),
            ScriptedStep::text("turn 2 run_code isolated"),
        ],
        "done",
    );
    let zero_mcp_gw = ScriptedGateway::new(vec![ScriptedStep::text("zero mcp")], "done");

    let narrowed_gw_capture = narrowed_gw.clone();
    let zero_mcp_gw_capture = zero_mcp_gw.clone();
    let host = SessionHost::new(None);
    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "only-srv-a" => Some(narrowed_gw_capture.clone()),
        "no-mcp" => Some(zero_mcp_gw_capture.clone()),
        _ => None,
    })));

    let srv_a = wrapped_stdio_server("srva", "ptc", McpApproval::Writes, &spawn_a);
    let mut srv_b = wrapped_stdio_server("srvb", "ptc", McpApproval::Writes, &spawn_b);
    srv_b.env.insert(
        "TARS_MCP_FIXTURE_CALL_LOG".into(),
        calls_b.display().to_string(),
    );

    let mut def = definition();
    def.workspace_root = Some(ws_root);
    def.permission_mode = Some(PermissionMode::Ask);
    def.code_execution = Some(CodeExecutionSettings::default());
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);
    def.mcp_servers = vec![srv_a, srv_b];

    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    let mut req_a = spawn_req(&root_id, "only-srv-a", "attempt forged srv_b");
    req_a.interaction = AgentInteraction::Reusable;
    req_a.narrowing.mcp_server_ids = Some(vec!["srva".to_owned()]);
    let turn1_rec = session.spawn_agent(req_a).await.unwrap();
    let turn1 = session
        .wait_agent_operation(&turn1_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(turn1.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();

    // 1. Model tool definitions contain srv_a + run_code, and zero srv_b tools.
    let turn1_tools: Vec<String> = {
        let reqs = narrowed_gw.captured_requests.lock().unwrap();
        current_tools(&reqs[0])
            .into_iter()
            .map(|t| t.name)
            .collect()
    };
    assert!(turn1_tools.contains(&"mcp_srva_lookup".to_owned()));
    assert!(turn1_tools.contains(&"run_code".to_owned()));
    assert!(
        !turn1_tools.iter().any(|n| n.starts_with("mcp_srvb_")),
        "excluded server tools leaked into child definitions: {turn1_tools:?}"
    );

    // 2. Forged direct call to `mcp_srvb_lookup` is rejected as Unavailable.
    let (status1, out1) = latest_tool_result(&session, &turn1.agent_id);
    assert_eq!(status1, ToolResultStatus::Rejected);
    assert_eq!(
        out1,
        json!({ "error": "tool 'mcp_srvb_lookup' is not available" })
    );

    // 3. `run_code` inside the narrowed child only discovers and invokes `srv_a`.
    let turn2_rec = session
        .message_agent(msg_req(&root_id, &turn1.agent_id, "run ptc check"))
        .await
        .unwrap();
    let turn2 = session
        .wait_agent_operation(&turn2_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(turn2.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    let (status2, out2) = latest_tool_result(&session, &turn1.agent_id);
    assert_eq!(status2, ToolResultStatus::Succeeded);
    let js_res: Value = serde_json::from_str(out2["output"].as_str().unwrap()).unwrap();
    assert_eq!(
        js_res["names"],
        json!(["mcp_srva_lookup", "mcp_srva_vanish"])
    );
    assert_eq!(js_res["descAName"], "mcp_srva_lookup");
    assert_eq!(js_res["resA"], r#"lookup-result:{"q":"allowed"}"#);
    assert_eq!(js_res["descBErr"], true);
    assert_eq!(js_res["callBErr"], true);
    assert!(
        !calls_b.exists(),
        "excluded srv_b must never receive any tool calls"
    );

    // 4. Explicit empty allow-list (`Some(vec![])`) exposes zero MCP tools and no `run_code`.
    let mut req_none = spawn_req(&root_id, "no-mcp", "check empty mcp");
    req_none.narrowing.mcp_server_ids = Some(Vec::new());
    req_none.narrowing.permission_mode = Some(PermissionMode::ReadOnly);
    let none_rec = session.spawn_agent(req_none).await.unwrap();
    let none_out = session
        .wait_agent_operation(&none_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(none_out.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    let zero_tools: Vec<String> = {
        let reqs = zero_mcp_gw.captured_requests.lock().unwrap();
        current_tools(&reqs[0])
            .into_iter()
            .map(|t| t.name)
            .collect()
    };
    assert!(
        zero_tools.is_empty(),
        "expected zero tools, got {zero_tools:?}"
    );

    assert_eq!(spawn_count(&spawn_a), 1);
    assert_eq!(spawn_count(&spawn_b), 1);
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ml03_live_set_mcp_enabled_reconnect_and_child_teardown_preserve_shared_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let ws_root = dir.path().join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    let ws_root = ws_root.canonicalize().unwrap();
    let spawn_log = dir.path().join("srv_a_spawns.log");

    let ephemeral_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::tool("mcp_srva_echo", json!({ "turn": "ephemeral" })),
            ScriptedStep::text("ephemeral done"),
        ],
        "done",
    );
    let reusable_gw = ScriptedGateway::new(
        vec![
            // Turn 1: initial enabled call.
            ScriptedStep::tool("mcp_srva_echo", json!({ "turn": "initial" })),
            ScriptedStep::text("turn 1 ok"),
            // Turn 2: after root `set_mcp_enabled("srva", false)`.
            ScriptedStep::tool("mcp_srva_echo", json!({ "turn": "while-disabled" })),
            ScriptedStep::text("turn 2 unavailable"),
            // Turn 3: after root re-enable + `reconnect_mcp("srva")`.
            ScriptedStep::tool("mcp_srva_echo", json!({ "turn": "after-reconnect" })),
            ScriptedStep::text("turn 3 restored"),
        ],
        "done",
    );

    let ephemeral_capture = ephemeral_gw.clone();
    let reusable_capture = reusable_gw.clone();
    let host = SessionHost::new(None);
    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "ephemeral-mcp" => Some(ephemeral_capture.clone()),
        "reusable-mcp" => Some(reusable_capture.clone()),
        _ => None,
    })));

    let mut def = definition();
    def.workspace_root = Some(ws_root);
    def.permission_mode = Some(PermissionMode::FullAccess);
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);
    def.mcp_servers = vec![wrapped_stdio_server(
        "srva",
        "serve",
        McpApproval::Prompt,
        &spawn_log,
    )];

    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);
    let coord = session.entry.coordinator.get().unwrap();

    // 1. SingleWork child runs and drops its runtime handles without closing root MCP.
    let mut eph_req = spawn_req(&root_id, "ephemeral-mcp", "use srv_a once");
    eph_req.interaction = AgentInteraction::SingleWork;
    let eph_rec = session.spawn_agent(eph_req).await.unwrap();
    let eph_out = session
        .wait_agent_operation(&eph_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(eph_out.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(
        coord.agent_has_live_runtime_for_test(&eph_out.agent_id),
        Some((false, false))
    );
    assert!(session.mcp_status()[0].ready);

    // 2. Assembled Reusable child calls `srv_a` on Turn 1 without spawning a new process.
    let mut reuse_req = spawn_req(&root_id, "reusable-mcp", "turn 1");
    reuse_req.interaction = AgentInteraction::Reusable;
    let reuse_t1_rec = session.spawn_agent(reuse_req).await.unwrap();
    let reuse_t1 = session
        .wait_agent_operation(&reuse_t1_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(reuse_t1.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(spawn_count(&spawn_log), 1);
    assert_eq!(
        latest_tool_result(&session, &reuse_t1.agent_id),
        (
            ToolResultStatus::Succeeded,
            json!(r#"echo-result:{"turn":"initial"}"#)
        )
    );

    // 3. Root disables `srv_a` -> already-assembled Reusable child immediately loses `srv_a`.
    let disabled = session.set_mcp_enabled("srva", false).await.unwrap();
    assert!(!disabled.enabled);
    let reuse_t2_rec = session
        .message_agent(msg_req(&root_id, &reuse_t1.agent_id, "turn 2"))
        .await
        .unwrap();
    let reuse_t2 = session
        .wait_agent_operation(&reuse_t2_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(reuse_t2.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    let t2_tools: Vec<String> = {
        let reqs = reusable_gw.captured_requests.lock().unwrap();
        // Requests 0 & 1 were Turn 1; Request 2 is the start of Turn 2.
        current_tools(&reqs[2])
            .into_iter()
            .map(|t| t.name)
            .collect()
    };
    assert!(!t2_tools.iter().any(|n| n.starts_with("mcp_srva_")));
    assert_eq!(
        latest_tool_result(&session, &reuse_t1.agent_id),
        (
            ToolResultStatus::Rejected,
            json!({ "error": "tool 'mcp_srva_echo' is not available" })
        )
    );

    // 4. Root re-enables and reconnects `srv_a` -> same Reusable child immediately regains it.
    let enabled = session.set_mcp_enabled("srva", true).await.unwrap();
    assert!(enabled.ready);
    assert_eq!(spawn_count(&spawn_log), 2);
    let reconnected = session.reconnect_mcp("srva").await.unwrap();
    assert!(reconnected.ready);
    assert_eq!(spawn_count(&spawn_log), 3);

    let reuse_t3_rec = session
        .message_agent(msg_req(&root_id, &reuse_t1.agent_id, "turn 3"))
        .await
        .unwrap();
    let reuse_t3 = session
        .wait_agent_operation(&reuse_t3_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(reuse_t3.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    let t3_tools: Vec<String> = {
        let reqs = reusable_gw.captured_requests.lock().unwrap();
        current_tools(&reqs[4])
            .into_iter()
            .map(|t| t.name)
            .collect()
    };
    assert!(t3_tools.contains(&"mcp_srva_echo".to_owned()));
    assert_eq!(
        latest_tool_result(&session, &reuse_t1.agent_id),
        (
            ToolResultStatus::Succeeded,
            json!(r#"echo-result:{"turn":"after-reconnect"}"#)
        )
    );

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ml04_single_work_teardown_clears_handles_and_preserves_history_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");

    let completed_gw: Arc<dyn ModelGateway> = Arc::new(UsageOrErrorGateway {
        fail: false,
        response_text: "single-work summary".into(),
        usage: Some(ModelUsage::new(120, 30)),
    });
    let failed_gw: Arc<dyn ModelGateway> = Arc::new(UsageOrErrorGateway {
        fail: true,
        response_text: String::new(),
        usage: None,
    });
    let cancel_entered = Arc::new(Notify::new());
    let cancelled_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(cancel_entered.clone()),
            release: None,
            response_text: None,
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: true,
        }],
        "never",
    );
    let deadline_gw = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: None,
            release: None,
            response_text: None,
            tool_calls: Vec::new(),
            capture_blocks: None,
            wait_for_cancel: true,
        }],
        "never",
    );
    let reusable_gw: Arc<dyn ModelGateway> = ScriptedGateway::simple("reusable alive");

    let host = SessionHost::new(Some(store));
    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "sw-completed" => Some(completed_gw.clone()),
        "sw-failed" => Some(failed_gw.clone()),
        "sw-cancelled" => Some(cancelled_gw.clone()),
        "sw-deadline" => Some(deadline_gw.clone()),
        "reusable-ctrl" => Some(reusable_gw.clone()),
        _ => None,
    })));

    let mut def = definition();
    def.max_model_rounds = Some(2);
    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let root_id = entry_id(&session);
    let coord = session.entry.coordinator.get().unwrap().clone();

    // 1. Completed SingleWork child.
    let mut req_ok = spawn_req(&root_id, "sw-completed", "summarize");
    req_ok.interaction = AgentInteraction::SingleWork;
    let ok_rec = session.spawn_agent(req_ok).await.unwrap();
    let ok_out = session
        .wait_agent_operation(&ok_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(ok_out.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(
        coord.agent_has_live_runtime_for_test(&ok_out.agent_id),
        Some((false, false))
    );

    // 2. Failed SingleWork child.
    let mut req_fail = spawn_req(&root_id, "sw-failed", "fail fast");
    req_fail.interaction = AgentInteraction::SingleWork;
    let fail_rec = session.spawn_agent(req_fail).await.unwrap();
    let fail_out = session
        .wait_agent_operation(&fail_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(fail_out.status, OperationStatus::Failed);
    assert_eq!(
        coord.agent_has_live_runtime_for_test(&fail_out.agent_id),
        Some((false, false))
    );

    // 3. Cancelled SingleWork child.
    let mut req_cancel = spawn_req(&root_id, "sw-cancelled", "wait then cancel");
    req_cancel.interaction = AgentInteraction::SingleWork;
    let cancel_rec = session.spawn_agent(req_cancel).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), cancel_entered.notified())
        .await
        .unwrap();
    let cancel_out = session
        .cancel_agent(&cancel_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(cancel_out.status, OperationStatus::Cancelled);
    assert_eq!(
        coord.agent_has_live_runtime_for_test(&cancel_rec.agent_id),
        Some((false, false))
    );

    // 4. Deadline SingleWork child.
    let mut req_dl = spawn_req(&root_id, "sw-deadline", "exceed deadline");
    req_dl.interaction = AgentInteraction::SingleWork;
    req_dl.timeout_secs = Some(1);
    let dl_rec = session.spawn_agent(req_dl).await.unwrap();
    let dl_out = session
        .wait_agent_operation(&dl_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(dl_out.status, OperationStatus::Deadline);
    assert_eq!(
        coord.agent_has_live_runtime_for_test(&dl_out.agent_id),
        Some((false, false))
    );

    // 5. Control: Reusable child retains its live runtime handles for low-latency follow-ups.
    let mut req_reuse = spawn_req(&root_id, "reusable-ctrl", "stay warm");
    req_reuse.interaction = AgentInteraction::Reusable;
    let reuse_rec = session.spawn_agent(req_reuse).await.unwrap();
    let reuse_out = session
        .wait_agent_operation(&reuse_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(reuse_out.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(
        coord.agent_has_live_runtime_for_test(&reuse_out.agent_id),
        Some((true, true))
    );

    // Observable history, usage, and snapshots before close.
    let pre_read = session
        .read_agent(&ok_out.operation_id, 0, 4096)
        .await
        .unwrap();
    assert_eq!(pre_read.status, OperationStatus::Completed);
    assert_eq!(pre_read.page.content, "single-work summary");

    let pre_snap = session.agent_snapshot(&ok_out.agent_id).unwrap();
    assert!(pre_snap.executable);
    assert_eq!(pre_snap.usage.conversation.calls.succeeded, 1);
    assert_eq!(pre_snap.usage.conversation.tokens.input_tokens, 120);
    assert_eq!(pre_snap.usage.conversation.tokens.output_tokens, 30);

    let pre_materials = session.read_agent_materials(&ok_out.agent_id).unwrap();
    // System role prompt, user prompt, tool-definition snapshot, assistant summary.
    assert_eq!(pre_materials.context.blocks().len(), 4);
    let pre_agent_ids: Vec<String> = session
        .list_agents()
        .into_iter()
        .map(|a| a.agent_id)
        .collect();

    // Save, close, and reopen -> snapshots, read_agent, materials, and usage stay identical.
    session.wait_saved().await.unwrap();
    let target = session.target();
    let conv_id = target.conversation_id().clone();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    let reopened = host.open(conv_id).await.unwrap();
    let post_agent_ids: Vec<String> = reopened
        .list_agents()
        .into_iter()
        .map(|a| a.agent_id)
        .collect();
    assert_eq!(post_agent_ids, pre_agent_ids);

    let post_read = reopened
        .read_agent(&ok_out.operation_id, 0, 4096)
        .await
        .unwrap();
    assert_eq!(post_read.status, pre_read.status);
    assert_eq!(post_read.page.content, pre_read.page.content);

    let post_snap = reopened.agent_snapshot(&ok_out.agent_id).unwrap();
    assert_eq!(post_snap.usage, pre_snap.usage);
    assert_eq!(post_snap.material_revision, pre_snap.material_revision);

    let post_materials = reopened.read_agent_materials(&ok_out.agent_id).unwrap();
    assert_eq!(
        post_materials.context.blocks().len(),
        pre_materials.context.blocks().len()
    );

    host.close(&reopened.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ml03b_dynamic_trust_workspace_mcp_propagates_to_inheriting_child_and_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let ws_root = dir.path().join("ws");
    std::fs::create_dir_all(ws_root.join(".tars")).unwrap();
    let ws_root = ws_root.canonicalize().unwrap();
    let spawn_log = dir.path().join("ws_spawns.log");

    let mcp_json = json!({
        "mcpServers": {
            "ws": {
                "type": "stdio",
                "command": "/bin/sh",
                "args": [
                    "-c",
                    "echo $$ >> \"$1\"; exec \"$2\"",
                    "--",
                    spawn_log.display().to_string(),
                    fixture_program().display().to_string()
                ],
                "env": {
                    "TARS_MCP_FIXTURE_ROLE": "serve"
                }
            }
        }
    });
    std::fs::write(
        ws_root.join(".tars/mcp.json"),
        serde_json::to_string(&mcp_json).unwrap(),
    )
    .unwrap();

    let inheriting_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::text("before trust"),
            ScriptedStep::tool("mcp_ws_echo", json!({ "from": "live-trusted" })),
            ScriptedStep::text("after trust ok"),
            ScriptedStep::tool("mcp_ws_echo", json!({ "from": "after-reopen" })),
            ScriptedStep::text("after reopen ok"),
        ],
        "done",
    );
    let isolated_gw = ScriptedGateway::new(
        vec![
            ScriptedStep::text("isolated boot"),
            ScriptedStep::tool("mcp_ws_echo", json!({ "from": "isolated" })),
            ScriptedStep::text("isolated blocked"),
            ScriptedStep::tool("mcp_ws_echo", json!({ "from": "isolated-reopen" })),
            ScriptedStep::text("isolated reopen blocked"),
        ],
        "done",
    );

    let inh_cap = inheriting_gw.clone();
    let iso_cap = isolated_gw.clone();
    let host = SessionHost::new(Some(store));
    host.set_test_gateway(Some(ScriptedGateway::simple("main ok")));
    host.set_test_agent_gateway(Some(Arc::new(move |name, _| match name {
        "inheriting-child" => Some(inh_cap.clone()),
        "isolated-child" => Some(iso_cap.clone()),
        _ => None,
    })));

    let mut def = definition();
    def.workspace_root = Some(ws_root);
    def.permission_mode = Some(PermissionMode::FullAccess);
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);
    def.mcp_servers = Vec::new();

    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    assert_eq!(spawn_count(&spawn_log), 0);
    let root_id = entry_id(&session);

    let mut req_inh = spawn_req(&root_id, "inheriting-child", "boot");
    req_inh.interaction = AgentInteraction::Reusable;
    let inh_rec = session.spawn_agent(req_inh).await.unwrap();
    let inh_boot = session
        .wait_agent_operation(&inh_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();

    let mut req_iso = spawn_req(&root_id, "isolated-child", "boot");
    req_iso.interaction = AgentInteraction::Reusable;
    req_iso.narrowing.mcp_server_ids = Some(Vec::new());
    let iso_rec = session.spawn_agent(req_iso).await.unwrap();
    let iso_boot = session
        .wait_agent_operation(&iso_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();

    // Dynamically trust `.tars/mcp.json` while `def.mcp_servers` was empty at open!
    let statuses = session.trust_workspace_mcp(true).await.unwrap();
    assert_eq!(statuses.len(), 1);
    assert!(statuses[0].ready);
    assert_eq!(spawn_count(&spawn_log), 1);

    // Inheriting Reusable child immediately gains `mcp_ws_echo` without re-spawning a process.
    let inh_t2_rec = session
        .message_agent(msg_req(&root_id, &inh_boot.agent_id, "use ws"))
        .await
        .unwrap();
    let inh_t2 = session
        .wait_agent_operation(&inh_t2_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(inh_t2.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(spawn_count(&spawn_log), 1);
    assert_eq!(
        latest_tool_result(&session, &inh_boot.agent_id),
        (
            ToolResultStatus::Succeeded,
            json!(r#"echo-result:{"from":"live-trusted"}"#)
        )
    );

    // Narrowed `mcp_server_ids = Some(vec![])` child remains isolated from workspace MCP.
    let iso_t2_rec = session
        .message_agent(msg_req(&root_id, &iso_boot.agent_id, "try ws"))
        .await
        .unwrap();
    let iso_t2 = session
        .wait_agent_operation(&iso_t2_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(iso_t2.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(
        latest_tool_result(&session, &iso_boot.agent_id),
        (
            ToolResultStatus::Rejected,
            json!({ "error": "tool 'mcp_ws_echo' is not available" })
        )
    );

    // Close and reopen -> both inheritance and explicit empty-list isolation survive SQLite reload.
    session.wait_saved().await.unwrap();
    let target = session.target();
    let conv_id = target.conversation_id().clone();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    let reopened = host.open(conv_id).await.unwrap();
    let reopened_root = entry_id(&reopened);
    assert_eq!(spawn_count(&spawn_log), 2);

    let inh_r_rec = reopened
        .message_agent(msg_req(&reopened_root, &inh_boot.agent_id, "use ws reopen"))
        .await
        .unwrap();
    let inh_r_out = reopened
        .wait_agent_operation(&inh_r_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(inh_r_out.status, OperationStatus::Completed);
    reopened.wait_settled().await.unwrap();
    assert_eq!(spawn_count(&spawn_log), 2);
    assert_eq!(
        latest_tool_result(&reopened, &inh_boot.agent_id),
        (
            ToolResultStatus::Succeeded,
            json!(r#"echo-result:{"from":"after-reopen"}"#)
        )
    );

    let iso_r_rec = reopened
        .message_agent(msg_req(&reopened_root, &iso_boot.agent_id, "try ws reopen"))
        .await
        .unwrap();
    let iso_r_out = reopened
        .wait_agent_operation(&iso_r_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(iso_r_out.status, OperationStatus::Completed);
    reopened.wait_settled().await.unwrap();
    assert_eq!(
        latest_tool_result(&reopened, &iso_boot.agent_id),
        (
            ToolResultStatus::Rejected,
            json!({ "error": "tool 'mcp_ws_echo' is not available" })
        )
    );

    host.close(&reopened.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}
