//! MCP runtime tests against the local stdio fixture and a scripted model.

use crate::application::tests::workspace_http::{Fixture, Reply, ScriptedToolCall};
use crate::application::{
    ApplicationError, ClosePolicy, ManagedSession, PreparedCreate, RepairError, RepairMode,
    RepairWarningKind, SessionHost, text_input,
};
use causa::kernel::{BlockContent, Context, ToolResultPayload, ToolResultStatus};
use causa::runtime::{TurnInterruption, TurnResult};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tars_execution::session::{SubmitRequest, WorkObservation, WorkResult, WorkState};
use tars_extensions::mcp::McpRuntime;
use tars_extensions::mcp::source::MAX_RESULT_BYTES;
use tars_governance::{ApprovalDecision, ApprovalSubject, PermissionDecisionKind, PermissionMode};
use tars_kernel::definition::{
    CredentialRef, McpApproval, McpServerConfig, McpToolSetting, Provider, SessionDefinition,
    WorkspaceTool, WorkspaceToolLimits,
};

const ROLE: &str = "TARS_MCP_FIXTURE_ROLE";
const PID_FILE: &str = "TARS_MCP_FIXTURE_PID_FILE";
const EXIT_MARKER: &str = "TARS_MCP_FIXTURE_EXIT_MARKER";
const FIXTURE_FAILURE: &str = "fixture: missing configuration";

/// The fixture example next to this test binary; `cargo test` builds examples.
fn fixture_program() -> PathBuf {
    let exe = std::env::current_exe().expect("test binary path");
    let profile = exe
        .parent()
        .and_then(Path::parent)
        .expect("test binary under target/<profile>/deps");
    let program = profile.join("examples").join("mcp_stdio_fixture");
    assert!(
        program.is_file(),
        "MCP fixture not found at {}; run the tests through `cargo test`, which builds examples",
        program.display()
    );
    program
}

fn server(id: &str, role: &str) -> McpServerConfig {
    McpServerConfig {
        id: id.into(),
        command: Some(fixture_program().display().to_string()),
        args: Vec::new(),
        url: None,
        env: BTreeMap::from([(ROLE.to_owned(), role.to_owned())]),
        headers: BTreeMap::new(),
        startup_timeout_sec: 10,
        tool_timeout_sec: 10,
        enabled_tools: None,
        disabled_tools: None,
        approval: McpApproval::Prompt,
        tools: BTreeMap::new(),
        required: false,
    }
}

fn definition(endpoint: &str, root: &Path, servers: Vec<McpServerConfig>) -> SessionDefinition {
    SessionDefinition {
        provider: Provider::OpenAiChat,
        model: "mcp-fixture".into(),
        endpoint: Some(endpoint.into()),
        credential: CredentialRef::Environment("PATH".into()),
        work_timeout_secs: Some(20),
        retained_work_capacity: 8,
        max_model_rounds: Some(4),
        max_tool_calls: Some(5),
        max_output_tokens: None,
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        temperature: None,
        extra_body: Default::default(),
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: Some(root.canonicalize().expect("canonical workspace root")),
        tools: Vec::new(),
        tool_limits: WorkspaceToolLimits::default(),
        write_limits: None,
        permission_mode: Some(PermissionMode::FullAccess),
        command: None,
        mcp_servers: servers,
        context_window: None,
        auto_compact: true,
        compact_threshold: 70,
        prompt_cache: true,
        prelude: Default::default(),
        code_execution: None,
    }
}

async fn open(definition: SessionDefinition) -> (SessionHost, ManagedSession) {
    let host = SessionHost::new(None);
    let session = host
        .create(PreparedCreate::transient(definition, Context::default()))
        .await
        .expect("session opens");
    (host, session)
}

async fn run(session: &ManagedSession, key: &str) -> WorkObservation {
    let work = session
        .submit(SubmitRequest {
            request_key: key.into(),
            blocks: vec![text_input(key)],
        })
        .expect("submit")
        .work;
    let observation = session
        .wait(&work, Duration::from_secs(15))
        .await
        .expect("work finishes");
    assert!(matches!(&observation.state, WorkState::Finished(_)));
    session.wait_saved().await.expect("work saved");
    observation
}

fn request_tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn tool_result(session: &ManagedSession, observation: &WorkObservation) -> ToolResultPayload {
    let call_block_id = observation.tools.calls[0].call_block_id;
    session
        .read_materials()
        .expect("materials")
        .context
        .blocks()
        .iter()
        .find_map(|block| match block.content() {
            BlockContent::ToolResult(payload) if payload.call_block_id == call_block_id => {
                Some(payload.clone())
            }
            _ => None,
        })
        .expect("tool result in context")
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run kill -0")
        .success()
}

/// Close returns once the child has exited; allow only the moment the
/// operating system needs to reap it.
async fn assert_exited_after_close(pid: &str) {
    let deadline = Instant::now() + Duration::from_millis(200);
    while alive(pid) {
        assert!(Instant::now() < deadline, "the server outlived close");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_lists_and_calls_an_mcp_tool_and_sees_its_result() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_echo".into(), json!({"note": "marker-7"})),
            Reply::Answer,
        ],
        None,
    );
    let (host, session) = open(definition(
        &fixture.endpoint,
        root.path(),
        vec![server("fx", "serve")],
    ))
    .await;
    let observation = run(&session, "call echo").await;
    assert_eq!(
        observation.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );

    let requests = fixture.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let offered = request_tool_names(&requests[0]);
    for name in [
        "mcp_fx_echo",
        "mcp_fx_env",
        "mcp_fx_cwd",
        "mcp_fx_big",
        "mcp_fx_hang",
    ] {
        assert!(
            offered.contains(&name.to_owned()),
            "{name} not offered: {offered:?}"
        );
    }
    assert!(
        offered
            .iter()
            .all(|name| !name.contains('.') && name.len() <= 64),
        "an uncallable name reached the model: {offered:?}"
    );
    // The result text exists only in the tool's answer, not in the call.
    assert!(
        requests[1].to_string().contains("echo-result:"),
        "the second request lacks the tool result: {}",
        requests[1]
    );
    assert!(requests[1].to_string().contains("marker-7"));

    let status = session.mcp_status();
    assert_eq!(status.len(), 1);
    assert!(status[0].ready, "{status:?}");
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_server_is_absent_while_the_others_keep_working() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_ok_echo".into(), json!({"note": "still-here"})),
            Reply::Answer,
        ],
        None,
    );
    let (host, session) = open(definition(
        &fixture.endpoint,
        root.path(),
        vec![server("bad", "fail"), server("ok", "serve")],
    ))
    .await;
    let status = session.mcp_status();
    assert_eq!(status.len(), 2);
    assert_eq!(status[0].id, "bad");
    assert!(!status[0].ready);
    let reason = status[0].reason.as_deref().unwrap_or_default();
    assert!(reason.contains(FIXTURE_FAILURE), "reason: {reason}");
    assert!(status[1].ready, "{status:?}");

    let observation = run(&session, "call the working server").await;
    assert_eq!(
        observation.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    let requests = fixture.requests.lock().unwrap().clone();
    let offered = request_tool_names(&requests[0]);
    assert!(offered.contains(&"mcp_ok_echo".to_owned()));
    assert!(offered.iter().all(|name| !name.starts_with("mcp_bad_")));
    assert!(requests[1].to_string().contains("echo-result:"));
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_required_server_failure_prevents_opening_before_any_model_request() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new("openai-chat", vec![Reply::Answer], None);
    let marker = root.path().join("ok-exited");
    let mut ok = server("ok", "serve");
    ok.env
        .insert(EXIT_MARKER.into(), marker.display().to_string());
    let mut required = server("bad", "fail");
    required.required = true;
    let host = SessionHost::new(None);
    let Err(error) = host
        .create(PreparedCreate::transient(
            definition(&fixture.endpoint, root.path(), vec![ok, required]),
            Context::default(),
        ))
        .await
    else {
        panic!("a required server must start");
    };
    let message = error.to_string();
    assert!(message.contains("'bad'"), "{message}");
    assert!(message.contains(FIXTURE_FAILURE), "{message}");
    // The server that did start was shut down before the error returned.
    assert!(
        marker.exists(),
        "the started server outlived the failed open"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        fixture.accepted.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_session_shuts_the_server_down() {
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("exited");
    let fixture = Fixture::new("openai-chat", vec![Reply::Answer], None);
    let mut config = server("fx", "serve");
    config
        .env
        .insert(EXIT_MARKER.into(), marker.display().to_string());
    let (host, session) = open(definition(&fixture.endpoint, root.path(), vec![config])).await;
    run(&session, "plain answer").await;
    assert!(!marker.exists());
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
    // The server writes the marker when the client ends the session and
    // exits right after; close returns only once the child has exited.
    assert!(
        marker.exists(),
        "close returned before the server shut down"
    );
    assert!(session.mcp_status().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_deadline_ends_the_call_with_an_unknown_outcome() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        "openai-chat",
        vec![Reply::Call("mcp_fx_hang".into(), json!({})), Reply::Answer],
        None,
    );
    let pid_file = root.path().join("hang.pid");
    let mut config = server("fx", "serve");
    config.tool_timeout_sec = 1;
    config
        .env
        .insert(PID_FILE.into(), pid_file.display().to_string());
    let (host, session) = open(definition(&fixture.endpoint, root.path(), vec![config])).await;
    let started = Instant::now();
    let observation = run(&session, "call hang").await;
    // The fixture answers after ten seconds; the one-second deadline wins.
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        observation.tools.calls[0].status,
        Some(ToolResultStatus::UnknownOutcome)
    );
    assert_eq!(
        tool_result(&session, &observation).status,
        ToolResultStatus::UnknownOutcome
    );
    // The server is still working on the call; close waits until it is gone.
    let pid = std::fs::read_to_string(&pid_file).expect("server wrote its pid");
    assert!(alive(&pid));
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
    assert_exited_after_close(&pid).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm13_prompt_denied_with_reason_and_turn_continues() {
    let root = tempfile::tempdir().unwrap();
    let log_file = root.path().join("call_log.txt");
    let mut fx = server("fx", "serve");
    fx.approval = McpApproval::Prompt;
    fx.env.insert(
        "TARS_MCP_FIXTURE_CALL_LOG".into(),
        log_file.display().to_string(),
    );

    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_echo".into(), json!({"text": "hello"})),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(&fixture.endpoint, root.path(), vec![fx]);
    def.permission_mode = Some(PermissionMode::Ask);
    let (host, session) = open(def).await;

    let mut rx = session.connect_approvals();
    let approval_task = tokio::spawn(async move {
        let req = rx.recv().await.expect("mcp approval request");
        let ApprovalSubject::McpCall {
            server,
            tool,
            arguments,
        } = &req.subject
        else {
            panic!("expected McpCall");
        };
        assert_eq!(server, "fx");
        assert_eq!(tool, "echo");
        assert!(arguments.contains("hello"));
        req.reply
            .send(ApprovalDecision::Deny {
                reason: Some("security policy prevents call".into()),
            })
            .unwrap();
    });

    let observation = run(&session, "call prompt echo").await;
    approval_task.await.unwrap();

    let call = &observation.tools.calls[0];
    assert_eq!(call.status, Some(ToolResultStatus::Rejected));
    assert_eq!(
        call.permission_decision.as_ref().unwrap().kind,
        PermissionDecisionKind::AskedAndDenied
    );

    assert_eq!(std::fs::read_to_string(&log_file).unwrap_or_default(), "");

    let requests = fixture.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let req2_str = requests[1].to_string();
    assert!(
        req2_str.contains("user declined this tool call: security policy prevents call"),
        "expected declined text in model prompt: {req2_str}"
    );

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm13_tool_level_approve_in_ask_and_read_only() {
    let root = tempfile::tempdir().unwrap();
    let log_file = root.path().join("call_log.txt");
    let mut fx = server("fx", "serve");
    fx.approval = McpApproval::Prompt;
    fx.tools.insert(
        "echo".into(),
        McpToolSetting {
            approval: McpApproval::Approve,
        },
    );
    fx.env.insert(
        "TARS_MCP_FIXTURE_CALL_LOG".into(),
        log_file.display().to_string(),
    );

    let fixture1 = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_echo".into(), json!({"msg": "approved"})),
            Reply::Answer,
        ],
        None,
    );
    let mut def1 = definition(&fixture1.endpoint, root.path(), vec![fx.clone()]);
    def1.permission_mode = Some(PermissionMode::Ask);
    let (host1, session1) = open(def1).await;
    let mut rx = session1.connect_approvals();

    let obs1 = run(&session1, "call approved echo in ask").await;
    assert!(rx.try_recv().is_err());
    assert_eq!(
        obs1.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs1.tools.calls[0]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::DirectExecution
    );
    assert_eq!(
        std::fs::read_to_string(&log_file)
            .unwrap_or_default()
            .trim(),
        "echo"
    );
    host1
        .close(&session1.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    std::fs::remove_file(&log_file).unwrap();
    let fixture2 = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_echo".into(), json!({"msg": "approved"})),
            Reply::Answer,
        ],
        None,
    );
    let mut def2 = definition(&fixture2.endpoint, root.path(), vec![fx]);
    def2.permission_mode = Some(PermissionMode::ReadOnly);
    let (host2, session2) = open(def2).await;
    let obs2 = run(&session2, "call approved echo in ro").await;
    assert_eq!(obs2.tools.calls[0].status, Some(ToolResultStatus::Rejected));
    assert_eq!(
        obs2.tools.calls[0]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::ModeRefused
    );
    let result = tool_result(&session2, &obs2);
    assert_eq!(
        result.output.content,
        json!({ "error": "the current permission mode 'read-only' does not allow this MCP tool call" })
    );
    assert_eq!(std::fs::read_to_string(&log_file).unwrap_or_default(), "");
    host2
        .close(&session2.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm13_writes_annotated_lookup_mutate_wipe() {
    let root = tempfile::tempdir().unwrap();
    let mut fx = server("fx", "serve");
    fx.approval = McpApproval::Writes;

    let fixture_ro = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_lookup".into(), json!({})),
            Reply::Call("mcp_fx_mutate".into(), json!({})),
            Reply::Call("mcp_fx_wipe".into(), json!({})),
            Reply::Answer,
        ],
        None,
    );
    let mut def_ro = definition(&fixture_ro.endpoint, root.path(), vec![fx.clone()]);
    def_ro.permission_mode = Some(PermissionMode::ReadOnly);
    let (host_ro, session_ro) = open(def_ro).await;
    let obs_ro = run(&session_ro, "test writes in ro").await;
    assert_eq!(obs_ro.tools.calls.len(), 3);
    assert_eq!(
        obs_ro.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs_ro.tools.calls[1].status,
        Some(ToolResultStatus::Rejected)
    );
    assert_eq!(
        obs_ro.tools.calls[2].status,
        Some(ToolResultStatus::Rejected)
    );
    host_ro
        .close(&session_ro.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    let fixture_ask = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_lookup".into(), json!({})),
            Reply::Call("mcp_fx_mutate".into(), json!({})),
            Reply::Call("mcp_fx_wipe".into(), json!({})),
            Reply::Answer,
        ],
        None,
    );
    let mut def_ask = definition(&fixture_ask.endpoint, root.path(), vec![fx.clone()]);
    def_ask.permission_mode = Some(PermissionMode::Ask);
    let (host_ask, session_ask) = open(def_ask).await;
    let mut rx = session_ask.connect_approvals();
    let approval_task = tokio::spawn(async move {
        let req1 = rx.recv().await.expect("req mutate");
        let ApprovalSubject::McpCall { tool, .. } = &req1.subject else {
            panic!()
        };
        assert_eq!(tool, "mutate");
        req1.reply.send(ApprovalDecision::Allow).unwrap();

        let req2 = rx.recv().await.expect("req wipe");
        let ApprovalSubject::McpCall { tool, .. } = &req2.subject else {
            panic!()
        };
        assert_eq!(tool, "wipe");
        req2.reply.send(ApprovalDecision::Allow).unwrap();
    });
    let obs_ask = run(&session_ask, "test writes in ask").await;
    approval_task.await.unwrap();
    assert_eq!(obs_ask.tools.calls.len(), 3);
    assert_eq!(
        obs_ask.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs_ask.tools.calls[0]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::DirectExecution
    );
    assert_eq!(
        obs_ask.tools.calls[1].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs_ask.tools.calls[1]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::AskedAndAllowed
    );
    assert_eq!(
        obs_ask.tools.calls[2].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs_ask.tools.calls[2]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::AskedAndAllowed
    );
    host_ask
        .close(&session_ask.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    let fixture_ae = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_lookup".into(), json!({})),
            Reply::Call("mcp_fx_mutate".into(), json!({})),
            Reply::Call("mcp_fx_wipe".into(), json!({})),
            Reply::Answer,
        ],
        None,
    );
    let mut def_ae = definition(&fixture_ae.endpoint, root.path(), vec![fx.clone()]);
    def_ae.permission_mode = Some(PermissionMode::WorkspaceAccess);
    let (host_ae, session_ae) = open(def_ae).await;
    let mut rx = session_ae.connect_approvals();
    let approval_task_ae = tokio::spawn(async move {
        let req1 = rx.recv().await.expect("req mutate");
        let ApprovalSubject::McpCall { tool, .. } = &req1.subject else {
            panic!()
        };
        assert_eq!(tool, "mutate");
        req1.reply.send(ApprovalDecision::Allow).unwrap();

        let req2 = rx.recv().await.expect("req wipe");
        let ApprovalSubject::McpCall { tool, .. } = &req2.subject else {
            panic!()
        };
        assert_eq!(tool, "wipe");
        req2.reply.send(ApprovalDecision::Allow).unwrap();
    });
    let obs_ae = run(&session_ae, "test writes in workspace-access").await;
    approval_task_ae.await.unwrap();
    assert_eq!(obs_ae.tools.calls.len(), 3);
    assert_eq!(
        obs_ae.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs_ae.tools.calls[1].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs_ae.tools.calls[2].status,
        Some(ToolResultStatus::Succeeded)
    );
    host_ae
        .close(&session_ae.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    let fixture_fa = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_lookup".into(), json!({})),
            Reply::Call("mcp_fx_mutate".into(), json!({})),
            Reply::Call("mcp_fx_wipe".into(), json!({})),
            Reply::Answer,
        ],
        None,
    );
    let mut def_fa = definition(&fixture_fa.endpoint, root.path(), vec![fx]);
    def_fa.permission_mode = Some(PermissionMode::FullAccess);
    let (host_fa, session_fa) = open(def_fa).await;
    let obs_fa = run(&session_fa, "test writes in full-access").await;
    assert_eq!(obs_fa.tools.calls.len(), 3);
    assert_eq!(
        obs_fa.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs_fa.tools.calls[1].status,
        Some(ToolResultStatus::Succeeded)
    );
    assert_eq!(
        obs_fa.tools.calls[2].status,
        Some(ToolResultStatus::Succeeded)
    );
    host_fa
        .close(&session_fa.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm13_auto_approve_in_mcp_json_still_asks_when_default_prompt() {
    let root = tempfile::tempdir().unwrap();
    let toml_path = root.path().join("config.toml");
    let json_path = root.path().join("mcp.json");
    std::fs::write(
        &toml_path,
        "version = 1
",
    )
    .unwrap();
    let config_json = serde_json::json!({
        "mcpServers": {
            "fx": {
                "command": fixture_program().display().to_string(),
                "env": { ROLE: "serve" },
                "autoApprove": ["mutate"]
            }
        }
    });
    std::fs::write(&json_path, serde_json::to_string(&config_json).unwrap()).unwrap();
    let config = tars_config::Config::load(tars_config::ConfigSource::File(toml_path)).unwrap();
    let servers: Vec<_> = config.mcp_servers().values().cloned().collect();
    assert_eq!(servers[0].approval, McpApproval::Prompt);
    assert!(!servers[0].tools.contains_key("mutate"));

    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_mutate".into(), json!({})),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(&fixture.endpoint, root.path(), servers);
    def.permission_mode = Some(PermissionMode::Ask);
    let (host, session) = open(def).await;
    let mut rx = session.connect_approvals();
    let approval_task = tokio::spawn(async move {
        let req = rx.recv().await.expect("mutate asks");
        let ApprovalSubject::McpCall { tool, .. } = &req.subject else {
            panic!()
        };
        assert_eq!(tool, "mutate");
        req.reply.send(ApprovalDecision::Allow).unwrap();
    });
    let obs = run(&session, "call mutate").await;
    approval_task.await.unwrap();
    assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));
    assert_eq!(
        obs.tools.calls[0]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::AskedAndAllowed
    );
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm13_legacy_saved_auto_approval_treated_as_approve() {
    let root = tempfile::tempdir().unwrap();
    let raw_config = serde_json::json!({
        "id": "fx",
        "command": fixture_program().display().to_string(),
        "env": { ROLE: "serve" },
        "startup_timeout_sec": 10,
        "tool_timeout_sec": 10,
        "required": false,
        "approval": "auto"
    });
    let server: McpServerConfig =
        serde_json::from_value(raw_config).expect("deserialize legacy auto");
    assert_eq!(server.approval, McpApproval::Approve);

    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_echo".into(), json!({"test": "legacy-auto"})),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(&fixture.endpoint, root.path(), vec![server]);
    def.permission_mode = Some(PermissionMode::Ask);
    let (host, session) = open(def).await;
    let mut rx = session.connect_approvals();
    let obs = run(&session, "call legacy auto").await;
    assert!(rx.try_recv().is_err(), "must not ask approval for approve");
    assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));
    assert_eq!(
        obs.tools.calls[0]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::DirectExecution
    );
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm13_list_changed_unlock_adds_late_tool() {
    let root = tempfile::tempdir().unwrap();
    let log_file = root.path().join("call_log.txt");
    let mut fx = server("fx", "serve");
    fx.approval = McpApproval::Prompt;
    fx.env.insert(
        "TARS_MCP_FIXTURE_CALL_LOG".into(),
        log_file.display().to_string(),
    );

    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_unlock".into(), json!({})),
            Reply::Answer,
            Reply::Call("mcp_fx_late".into(), json!({})),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(&fixture.endpoint, root.path(), vec![fx]);
    def.permission_mode = Some(PermissionMode::Ask);
    let (host, session) = open(def).await;
    let mut rx = session.connect_approvals();

    let approval_task1 = tokio::spawn(async move {
        let req = rx.recv().await.expect("unlock request");
        req.reply.send(ApprovalDecision::Allow).unwrap();
        rx
    });
    let obs1 = run(&session, "unlock late tool").await;
    let mut rx = approval_task1.await.unwrap();
    assert_eq!(
        obs1.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );

    let approval_task2 = tokio::spawn(async move {
        let req = rx.recv().await.expect("late tool request");
        let ApprovalSubject::McpCall { tool, .. } = &req.subject else {
            panic!()
        };
        assert_eq!(tool, "late");
        req.reply.send(ApprovalDecision::Allow).unwrap();
    });
    let obs2 = run(&session, "call late tool").await;
    approval_task2.await.unwrap();
    assert_eq!(
        obs2.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );

    // The notification arrives before the result, so requests[1] is not
    // asserted: the second round's first request is already re-listed.
    {
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 4, "must have recorded exactly 4 requests");
        let round1_tools = requests[0]["tools"].as_array().expect("tools in round 1");
        assert!(
            !round1_tools
                .iter()
                .any(|t| t["function"]["name"] == "mcp_fx_late"),
            "mcp_fx_late must not be in round 1 tool definitions"
        );
        let round2_tools = requests[2]["tools"].as_array().expect("tools in round 2");
        assert!(
            round2_tools
                .iter()
                .any(|t| t["function"]["name"] == "mcp_fx_late"),
            "mcp_fx_late must be in round 2 tool definitions"
        );
    }

    let call_log = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        call_log.contains("late"),
        "fixture log must contain late tool call"
    );

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    let _ = std::fs::remove_file(&log_file);

    let fixture_dis = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_unlock".into(), json!({})),
            Reply::Answer,
            Reply::Call("mcp_fx_late".into(), json!({})),
            Reply::Answer,
        ],
        None,
    );
    let mut fx_dis = server("fx", "serve");
    fx_dis.approval = McpApproval::Prompt;
    fx_dis.disabled_tools = Some(vec!["late".into()]);
    fx_dis.env.insert(
        "TARS_MCP_FIXTURE_CALL_LOG".into(),
        log_file.display().to_string(),
    );
    let mut def_dis = definition(&fixture_dis.endpoint, root.path(), vec![fx_dis]);
    def_dis.permission_mode = Some(PermissionMode::Ask);
    let (host_dis, session_dis) = open(def_dis).await;
    let mut rx_dis = session_dis.connect_approvals();

    let approval_dis1 = tokio::spawn(async move {
        let req = rx_dis.recv().await.expect("unlock request");
        req.reply.send(ApprovalDecision::Allow).unwrap();
        rx_dis
    });
    let obs_dis1 = run(&session_dis, "unlock in disabled mode").await;
    let mut rx_dis = approval_dis1.await.unwrap();
    assert_eq!(
        obs_dis1.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );

    let obs_dis2 = run(&session_dis, "call disabled late").await;
    assert_eq!(
        obs_dis2.tools.calls[0].status,
        Some(ToolResultStatus::Rejected)
    );
    let res = tool_result(&session_dis, &obs_dis2);
    assert_eq!(
        res.output.content,
        json!({ "error": "tool 'mcp_fx_late' is not available" })
    );
    assert_eq!(
        obs_dis2.tools.calls[0]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::Unavailable
    );

    {
        let requests_dis = fixture_dis.requests.lock().unwrap();
        assert_eq!(
            requests_dis.len(),
            4,
            "disabled fixture must record exactly 4 requests"
        );
        let dis_round2_tools = requests_dis[2]["tools"]
            .as_array()
            .expect("tools in round 2");
        assert!(
            !dis_round2_tools
                .iter()
                .any(|t| t["function"]["name"] == "mcp_fx_late"),
            "disabled late tool must not appear in tool definitions"
        );
    }

    assert!(
        rx_dis.try_recv().is_err(),
        "no approval request should be sent for disabled tool"
    );

    let call_log = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(call_log.contains("unlock"));
    assert!(
        !call_log.contains("late"),
        "fixture log must not contain late"
    );

    host_dis
        .close(&session_dis.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm13_unavailable_or_unregistered_tools_are_rejected() {
    for mode in [PermissionMode::Ask, PermissionMode::FullAccess] {
        let root = tempfile::tempdir().unwrap();
        let log_file = root.path().join("call_log.txt");
        let mut fx = server("fx", "serve");
        fx.approval = McpApproval::Prompt;
        fx.disabled_tools = Some(vec!["echo".into()]);
        fx.env.insert(
            "TARS_MCP_FIXTURE_CALL_LOG".into(),
            log_file.display().to_string(),
        );

        let tool_names = [
            "mcp_fx_nonexistent",
            "mcp_fx_echo",
            "unregistered_standalone_tool",
        ];

        let mut replies = Vec::new();
        for name in &tool_names {
            replies.push(Reply::Call((*name).into(), json!({ "arg": "value" })));
            replies.push(Reply::Answer);
        }

        let fixture = Fixture::new("openai-chat", replies, None);
        let mut def = definition(&fixture.endpoint, root.path(), vec![fx]);
        def.permission_mode = Some(mode);
        let (host, session) = open(def).await;
        let mut rx = session.connect_approvals();

        for name in &tool_names {
            let obs = run(&session, &format!("calling {name} in {mode:?}")).await;
            assert_eq!(
                obs.tools.calls[0].status,
                Some(ToolResultStatus::Rejected),
                "tool {name} in mode {mode:?} must be Rejected"
            );
            assert_eq!(
                obs.tools.calls[0]
                    .permission_decision
                    .as_ref()
                    .unwrap()
                    .kind,
                PermissionDecisionKind::Unavailable,
                "tool {name} in mode {mode:?} must record Unavailable decision"
            );
            let res = tool_result(&session, &obs);
            assert_eq!(
                res.output.content,
                json!({ "error": format!("tool '{name}' is not available") }),
                "tool {name} in mode {mode:?} error message mismatch"
            );
            assert!(
                rx.try_recv().is_err(),
                "no approval request should be sent for {name} in mode {mode:?}"
            );
            let log = std::fs::read_to_string(&log_file).unwrap_or_default();
            assert!(
                !log.contains(name) && !log.contains("echo") && !log.contains("nonexistent"),
                "fixture log must not contain {name}"
            );
        }

        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm13_mcp_call_cancelled_during_approval_wait() {
    let root = tempfile::tempdir().unwrap();
    let log_file = root.path().join("call_log.txt");

    let mut fx = server("fx", "serve");
    fx.approval = McpApproval::Prompt;
    fx.env.insert(
        "TARS_MCP_FIXTURE_CALL_LOG".into(),
        log_file.display().to_string(),
    );

    let replies = vec![
        Reply::Call("mcp_fx_echo".into(), json!({ "message": "cancel_me" })),
        Reply::Answer,
    ];
    let fixture = Fixture::new("openai-chat", replies, None);
    let mut def = definition(&fixture.endpoint, root.path(), vec![fx]);
    def.permission_mode = Some(PermissionMode::Ask);
    let (host, session) = open(def).await;

    let mut rx = session.connect_approvals();
    let entered = Arc::new(tokio::sync::Notify::new());
    let entered_clone = entered.clone();

    let approval_task = tokio::spawn(async move {
        let req = rx.recv().await.expect("approval request");
        assert!(matches!(
            req.subject,
            ApprovalSubject::McpCall { ref tool, .. } if tool == "echo"
        ));
        entered_clone.notify_one();
        tokio::time::sleep(Duration::from_secs(5)).await;
    });

    let work = session
        .submit(SubmitRequest {
            request_key: "mcp_cancel".into(),
            blocks: vec![text_input("echo and cancel")],
        })
        .expect("submit")
        .work;

    entered.notified().await;
    session.cancel(&work).unwrap();

    let obs = session
        .wait(&work, Duration::from_secs(5))
        .await
        .expect("work finishes");
    approval_task.abort();

    use causa::runtime::{TurnInterruption, TurnResult};
    use tars_execution::session::ToolPhase;
    use tars_execution::session::WorkResult;
    assert!(matches!(
        obs.state,
        WorkState::Finished(ref r) if matches!(**r, WorkResult::Run(TurnResult::Interrupted {
            cause: TurnInterruption::Cancelled { .. }
        }))
    ));
    assert_eq!(obs.tools.calls.len(), 1);
    let call = &obs.tools.calls[0];
    assert!(
        call.phase == ToolPhase::NotStarted || call.operation_not_started,
        "cancelled wait must record tool as not started"
    );
    let call_log = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        !call_log.contains("echo"),
        "fixture log must not contain cancelled tool call"
    );
    assert!(call.permission_decision.is_none());

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm17_four_modes_six_categories_session_integration() {
    struct TestCase {
        tool_name: &'static str,
        payload: Value,
        is_mcp: bool,
        log_name: Option<&'static str>,
    }

    let cases = [
        TestCase {
            tool_name: "read_file",
            payload: json!({ "path": "file.txt" }),
            is_mcp: false,
            log_name: None,
        },
        TestCase {
            tool_name: "write_file",
            payload: json!({ "path": "file.txt", "content": "updated" }),
            is_mcp: false,
            log_name: None,
        },
        TestCase {
            tool_name: "mcp_p_echo",
            payload: json!({ "msg": "test" }),
            is_mcp: true,
            log_name: Some("echo"),
        },
        TestCase {
            tool_name: "mcp_w_lookup",
            payload: json!({}),
            is_mcp: true,
            log_name: Some("lookup"),
        },
        TestCase {
            tool_name: "mcp_w_mutate",
            payload: json!({}),
            is_mcp: true,
            log_name: Some("mutate"),
        },
        TestCase {
            tool_name: "mcp_a_echo",
            payload: json!({ "msg": "test" }),
            is_mcp: true,
            log_name: Some("echo"),
        },
    ];

    struct Expected {
        asked: bool,
        status: ToolResultStatus,
        decision_kind: PermissionDecisionKind,
        fixture_executed: bool,
    }

    let expectations: [[Expected; 6]; 4] = [
        // ReadOnly
        [
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: false,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Rejected,
                decision_kind: PermissionDecisionKind::ModeRefused,
                fixture_executed: false,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Rejected,
                decision_kind: PermissionDecisionKind::ModeRefused,
                fixture_executed: false,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: true,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Rejected,
                decision_kind: PermissionDecisionKind::ModeRefused,
                fixture_executed: false,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Rejected,
                decision_kind: PermissionDecisionKind::ModeRefused,
                fixture_executed: false,
            },
        ],
        // WorkspaceAccess
        [
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: false,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: false,
            },
            Expected {
                asked: true,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::AskedAndAllowed,
                fixture_executed: true,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: true,
            },
            Expected {
                asked: true,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::AskedAndAllowed,
                fixture_executed: true,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: true,
            },
        ],
        // Ask
        [
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: false,
            },
            Expected {
                asked: true,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::AskedAndAllowed,
                fixture_executed: false,
            },
            Expected {
                asked: true,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::AskedAndAllowed,
                fixture_executed: true,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: true,
            },
            Expected {
                asked: true,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::AskedAndAllowed,
                fixture_executed: true,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: true,
            },
        ],
        // FullAccess
        [
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: false,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: false,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: true,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: true,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: true,
            },
            Expected {
                asked: false,
                status: ToolResultStatus::Succeeded,
                decision_kind: PermissionDecisionKind::DirectExecution,
                fixture_executed: true,
            },
        ],
    ];

    let modes = [
        PermissionMode::ReadOnly,
        PermissionMode::WorkspaceAccess,
        PermissionMode::Ask,
        PermissionMode::FullAccess,
    ];

    for (mode_idx, &mode) in modes.iter().enumerate() {
        let root = tempfile::tempdir().unwrap();
        let log_file = root.path().join("call_log.txt");
        std::fs::write(root.path().join("file.txt"), "initial text").unwrap();

        let mut srv_p = server("p", "serve");
        srv_p.approval = McpApproval::Prompt;
        srv_p.env.insert(
            "TARS_MCP_FIXTURE_CALL_LOG".into(),
            log_file.display().to_string(),
        );

        let mut srv_w = server("w", "serve");
        srv_w.approval = McpApproval::Writes;
        srv_w.env.insert(
            "TARS_MCP_FIXTURE_CALL_LOG".into(),
            log_file.display().to_string(),
        );

        let mut srv_a = server("a", "serve");
        srv_a.approval = McpApproval::Approve;
        srv_a.env.insert(
            "TARS_MCP_FIXTURE_CALL_LOG".into(),
            log_file.display().to_string(),
        );

        let mut replies = Vec::new();
        for case in &cases {
            replies.push(Reply::Call(case.tool_name.into(), case.payload.clone()));
            replies.push(Reply::Answer);
        }

        let fixture = Fixture::new("openai-chat", replies, None);
        let mut def = definition(&fixture.endpoint, root.path(), vec![srv_p, srv_w, srv_a]);
        def.tools = vec![WorkspaceTool::ReadFile, WorkspaceTool::WriteFile];
        def.permission_mode = Some(mode);
        let (host, session) = open(def).await;
        let mut rx = session.connect_approvals();

        let (asked_tx, mut asked_rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                let _ = asked_tx.send(req.tool_name.clone());
                let _ = req.reply.send(ApprovalDecision::Allow);
            }
        });

        for (case_idx, case) in cases.iter().enumerate() {
            let _ = std::fs::write(&log_file, "");
            let exp = &expectations[mode_idx][case_idx];

            let obs = run(&session, &format!("turn {case_idx} for {mode:?}")).await;

            if exp.asked {
                let asked_name = asked_rx.try_recv().unwrap_or_else(|_| {
                    panic!(
                        "mode {:?}, case {}: expected approval request for {}",
                        mode, case_idx, case.tool_name
                    )
                });
                assert_eq!(asked_name, case.tool_name);
                assert!(
                    asked_rx.try_recv().is_err(),
                    "mode {:?}, case {}: only 1 approval expected",
                    mode,
                    case_idx
                );
            } else {
                assert!(
                    asked_rx.try_recv().is_err(),
                    "mode {:?}, case {}: expected NO approval request for {}",
                    mode,
                    case_idx,
                    case.tool_name
                );
            }

            assert_eq!(
                obs.tools.calls[0].status,
                Some(exp.status.clone()),
                "mode {:?}, case {} ({}) status mismatch",
                mode,
                case_idx,
                case.tool_name
            );

            let decision = obs.tools.calls[0]
                .permission_decision
                .as_ref()
                .expect("every call in this table records a decision");
            assert_eq!(
                decision.kind, exp.decision_kind,
                "mode {:?}, case {} ({}) decision kind mismatch",
                mode, case_idx, case.tool_name
            );
            // The mode is fixed at open, so every decision sees it at revision 0.
            assert_eq!(decision.mode, mode, "mode {mode:?}, case {case_idx}");
            assert_eq!(decision.revision, 0, "mode {mode:?}, case {case_idx}");

            if case.is_mcp {
                let log = std::fs::read_to_string(&log_file).unwrap_or_default();
                let expected_name = case.log_name.unwrap();
                if exp.fixture_executed {
                    assert!(
                        log.contains(expected_name),
                        "mode {:?}, case {} ({}) should have been logged in fixture, got: {}",
                        mode,
                        case_idx,
                        case.tool_name,
                        log
                    );
                } else {
                    assert!(
                        !log.contains(expected_name),
                        "mode {:?}, case {} ({}) should NOT have been logged in fixture, got: {}",
                        mode,
                        case_idx,
                        case.tool_name,
                        log
                    );
                }
            }
        }

        approver.abort();
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm17_accept_edits_does_not_affect_mcp_prompt_but_full_access_does() {
    let root = tempfile::tempdir().unwrap();
    let mut fx = server("fx", "serve");
    fx.approval = McpApproval::Prompt;

    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_echo".into(), json!({"t": 1})),
            Reply::Call("mcp_fx_echo".into(), json!({"t": 2})),
            Reply::Call("mcp_fx_echo".into(), json!({"t": 3})),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(&fixture.endpoint, root.path(), vec![fx]);
    def.permission_mode = Some(PermissionMode::Ask);
    let (host, session) = open(def).await;

    let mut rx = session.connect_approvals();
    let session_clone = session.clone();

    let approval_task = tokio::spawn(async move {
        let req1 = rx.recv().await.expect("req1");
        let ApprovalSubject::McpCall { tool, .. } = &req1.subject else {
            panic!()
        };
        assert_eq!(tool, "echo");
        // McpPrompt still asks under WorkspaceAccess.
        session_clone
            .set_permission_mode(PermissionMode::WorkspaceAccess)
            .unwrap();
        req1.reply.send(ApprovalDecision::Allow).unwrap();

        let req2 = rx
            .recv()
            .await
            .expect("req2 must still ask under workspace-access");
        let ApprovalSubject::McpCall { tool, .. } = &req2.subject else {
            panic!()
        };
        assert_eq!(tool, "echo");
        // FullAccess executes directly, so no third request arrives.
        session_clone
            .set_permission_mode(PermissionMode::FullAccess)
            .unwrap();
        req2.reply.send(ApprovalDecision::Allow).unwrap();

        let next = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
        assert!(next.is_err(), "call 3 must not ask under FullAccess");
    });

    let obs = run(&session, "mcp mode switches mid-batch").await;
    approval_task.await.unwrap();

    assert_eq!(obs.tools.calls.len(), 3);
    assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));
    assert_eq!(
        obs.tools.calls[0]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::AskedAndAllowed
    );
    assert_eq!(obs.tools.calls[1].status, Some(ToolResultStatus::Succeeded));
    assert_eq!(
        obs.tools.calls[1]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::AskedAndAllowed
    );
    assert_eq!(obs.tools.calls[2].status, Some(ToolResultStatus::Succeeded));
    assert_eq!(
        obs.tools.calls[2]
            .permission_decision
            .as_ref()
            .unwrap()
            .kind,
        PermissionDecisionKind::DirectExecution
    );

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_that_does_not_connect_servers_starts_no_process() {
    let root = tempfile::tempdir().unwrap();
    let pid_file = root.path().join("never.pid");
    let mut required = server("needed", "fail");
    required.required = true;
    required
        .env
        .insert(PID_FILE.into(), pid_file.display().to_string());
    let options = crate::application::HostOptions {
        connect_mcp_servers: false,
        ..Default::default()
    };
    let host = SessionHost::with_options(None, options).unwrap();
    let session = host
        .create(PreparedCreate::transient(
            definition(
                "http://127.0.0.1:9/v1/chat/completions",
                root.path(),
                vec![required],
            ),
            Context::default(),
        ))
        .await
        .expect("opens without connecting");
    assert!(session.mcp_status().is_empty());
    assert!(!pid_file.exists(), "a server process was started");
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_server_error_is_cut_within_the_result_limit() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_fx_big_error".into(), json!({"bytes": 300_000})),
            Reply::Answer,
        ],
        None,
    );
    let (host, session) = open(definition(
        &fixture.endpoint,
        root.path(),
        vec![server("fx", "serve")],
    ))
    .await;
    let observation = run(&session, "call big_error").await;
    assert_eq!(
        observation.tools.calls[0].status,
        Some(ToolResultStatus::Failed)
    );
    let result = tool_result(&session, &observation);
    let serialized = serde_json::to_vec(&result).unwrap().len();
    assert!(serialized <= MAX_RESULT_BYTES, "{serialized} bytes");
    let error = result.output.content["error"].as_str().expect("error text");
    assert!(
        error.contains("ERR-HEAD") && error.ends_with("ERR-TAIL"),
        "{}",
        &error[..80]
    );
    assert!(error.contains("bytes omitted from the middle"));
    let requests = fixture.requests.lock().unwrap().clone();
    assert!(requests[1].to_string().len() < MAX_RESULT_BYTES + 8 * 1024);
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_stops_listing_does_not_hold_up_the_turn() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_ok_echo".into(), json!({"note": "unblocked"})),
            Reply::Answer,
        ],
        None,
    );
    let mut stuck = server("stuck", "serve");
    stuck.startup_timeout_sec = 3;
    stuck
        .env
        .insert("TARS_MCP_FIXTURE_RELIST".into(), "hang".into());
    let (host, session) = open(definition(
        &fixture.endpoint,
        root.path(),
        vec![stuck, server("ok", "serve")],
    ))
    .await;
    assert!(session.mcp_status()[0].ready, "the first listing answers");
    let started = Instant::now();
    let observation = run(&session, "call the other server").await;
    assert!(
        started.elapsed() < Duration::from_secs(9),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        observation.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    let requests = fixture.requests.lock().unwrap().clone();
    let offered = request_tool_names(&requests[0]);
    assert!(offered.contains(&"mcp_ok_echo".to_owned()));
    assert!(offered.iter().all(|name| !name.starts_with("mcp_stuck_")));
    let status = session.mcp_status();
    assert!(!status[0].ready);
    let reason = status[0].reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("listing tools timed out"),
        "reason: {reason}"
    );
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_env_variable_fails_startup_and_required_server_prevents_session_open() {
    let root = tempfile::tempdir().unwrap();
    let mut config = server("fx", "serve");
    config.env.insert(
        "MISSING_VAR".into(),
        "${TARS_MCP_TEST_VAR_THAT_IS_NOT_SET}".into(),
    );
    config.required = true;

    let store_dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store_dir.path().to_path_buf()));
    let def = definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![config],
    );
    let Err(err) = host
        .create(PreparedCreate::transient(def, Context::default()))
        .await
    else {
        panic!("must fail");
    };
    let msg = err.to_string();
    assert!(msg.contains("TARS_MCP_TEST_VAR_THAT_IS_NOT_SET"));
    assert!(msg.contains("not set"));
}

// Connection errors quote URLs percent-encoded, which redaction by the raw
// value would miss, so such values are refused before connecting.
/// Persistent session over the stdio fixture whose single batch calls the
/// hanging tool; cancels once that call reaches the server, leaving the batch
/// interrupted with the external call unresolved and its declaration unpaired.
async fn cancel_after_hang_reaches_the_server(
    root: &Path,
    tools: Vec<WorkspaceTool>,
    replies: Vec<Reply>,
) -> (
    SessionHost,
    ManagedSession,
    tars_execution::session::WorkRef,
    Fixture,
) {
    let log_file = root.join("call_log.txt");
    let mut fx = server("fx", "serve");
    fx.env.insert(
        "TARS_MCP_FIXTURE_CALL_LOG".into(),
        log_file.display().to_string(),
    );

    let fixture = Fixture::new("openai-chat", replies, None);
    let mut def = definition(&fixture.endpoint, root, vec![fx]);
    let has_builtin = !tools.is_empty();
    def.tools = tools;
    let host = SessionHost::new(Some(root.join("store")));
    let session = host
        .create(PreparedCreate::persistent(def, Context::default()))
        .await
        .expect("session opens");

    let mut progress = session.subscribe_progress();
    let work = session
        .submit(SubmitRequest {
            request_key: "interrupted mcp call".into(),
            blocks: vec![text_input("call the server")],
        })
        .expect("submit")
        .work;
    // Built-in tools of the same batch must be recorded as completed before
    // the cancellation, so wait for their return event first.
    if has_builtin {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match progress.recv().await {
                    Ok(event) => {
                        if let tars_execution::session::ProgressUpdate::Tool(tool) = &event.update
                            && tool.tool_name == "read_file"
                            && tool.phase == tars_execution::session::ToolPhase::Returned
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        panic!("progress channel closed before read_file returned")
                    }
                }
            }
        })
        .await
        .expect("read_file returned timeout");
    }
    wait_until("the hang call reaches the server", || {
        std::fs::read_to_string(&log_file).is_ok_and(|log| log.contains("hang"))
    })
    .await;
    if has_builtin {
        // `ToolPhase::Returned` is broadcast right before `Tool::execute` returns
        // to Causa's `BoundTools::dispatch` loop. On a multi-thread runtime, give
        // the dispatch task a brief beat to record the resolved `read_file`
        // result in `ToolBatch` before cancelling the work.
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    session.cancel(&work).expect("cancel");
    let observation = session
        .wait(&work, Duration::from_secs(10))
        .await
        .expect("work finishes");
    assert!(matches!(
        observation.state,
        WorkState::Finished(ref result)
            if matches!(**result, WorkResult::Run(TurnResult::Interrupted {
                cause: TurnInterruption::Cancelled { .. }
            }))
    ));
    session.wait_saved().await.expect("interrupted work saved");
    (host, session, work, fixture)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm09_mcp_call_cancelled_mid_execution_rejects_adoption_and_warns_external_side_effects() {
    let root = tempfile::tempdir().unwrap();
    let (host, session, work, fixture) = cancel_after_hang_reaches_the_server(
        root.path(),
        Vec::new(),
        vec![Reply::Call("mcp_fx_hang".into(), json!({})), Reply::Answer],
    )
    .await;

    // The preview keeps the batch observable but marks adoption unavailable,
    // and the unknown outcome carries an external-side-effect warning.
    let inspection = session.inspect_repair(Some(&work)).unwrap();
    let original = inspection.original.as_ref().unwrap();
    let adoption_error = original.adoption_error.as_ref().expect("adoption refused");
    assert!(matches!(adoption_error, RepairError::NonBuiltinCalls));
    assert!(
        adoption_error
            .to_string()
            .contains("external side effects may already have happened"),
        "{adoption_error}"
    );
    assert_eq!(original.completed_count, 1);
    assert_eq!(original.pending_count, 0);
    assert_eq!(original.write_warnings_count, 1);
    assert_eq!(original.external_warnings_count, 1);
    let preview = &original.results[0];
    assert_eq!(preview.status, ToolResultStatus::UnknownOutcome);
    let warning = preview.write_warning.as_ref().expect("external warning");
    assert_eq!(warning.kind, RepairWarningKind::External);
    assert_eq!(warning.tool_name, "mcp_fx_hang");
    assert_eq!(warning.path, "");

    assert!(matches!(
        session.plan_repair(RepairMode::AdoptOriginal(work.clone())),
        Err(ApplicationError::Repair(RepairError::NonBuiltinCalls))
    ));
    let plan = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    let summary = plan.summary();
    assert_eq!(summary.removed_count, 1);
    assert_eq!(summary.write_warnings_count, 1);
    assert_eq!(summary.external_warnings_count, 1);
    assert_eq!(summary.write_warnings[0].kind, RepairWarningKind::External);
    assert_eq!(summary.write_warnings[0].tool_name, "mcp_fx_hang");

    session.apply_repair(&plan).unwrap();
    session.wait_saved().await.unwrap();

    let next = session
        .submit(SubmitRequest {
            request_key: "after repair".into(),
            blocks: vec![text_input("continue")],
        })
        .expect("submit")
        .work;
    let observation = session
        .wait(&next, Duration::from_secs(10))
        .await
        .expect("work finishes");
    assert!(matches!(observation.state, WorkState::Finished(_)));
    session.wait_saved().await.unwrap();
    let requests = fixture.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let messages = requests[1]["messages"].as_array().expect("messages");
    assert!(
        messages
            .iter()
            .all(|m| m.get("tool_calls").is_none() && m.get("tool_call_id").is_none()),
        "the removed declaration must not reach the model: {messages:?}"
    );

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wm09_builtin_read_and_mcp_call_cancelled_cannot_be_partially_adopted() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("notes.txt"), "readable content\n").unwrap();
    let (host, session, work, fixture) = cancel_after_hang_reaches_the_server(
        root.path(),
        vec![WorkspaceTool::ReadFile],
        vec![
            Reply::Calls(vec![
                ScriptedToolCall {
                    name: "read_file".into(),
                    arguments: json!({"path": "notes.txt"}),
                },
                ScriptedToolCall {
                    name: "mcp_fx_hang".into(),
                    arguments: json!({}),
                },
            ]),
            Reply::Answer,
        ],
    )
    .await;

    let inspection = session.inspect_repair(Some(&work)).unwrap();
    let original = inspection.original.as_ref().unwrap();
    assert!(matches!(
        original.adoption_error,
        Some(RepairError::NonBuiltinCalls)
    ));
    assert_eq!(original.completed_count, 2);
    assert_eq!(original.write_warnings_count, 1);
    assert_eq!(original.external_warnings_count, 1);
    let read = original
        .results
        .iter()
        .find(|result| result.write_warning.is_none())
        .expect("read preview");
    assert_eq!(read.status, ToolResultStatus::Succeeded);
    let hang = original
        .results
        .iter()
        .find(|result| result.write_warning.is_some())
        .expect("external preview");
    assert_eq!(hang.status, ToolResultStatus::UnknownOutcome);
    let warning = hang.write_warning.as_ref().unwrap();
    assert_eq!(warning.kind, RepairWarningKind::External);
    assert_eq!(warning.tool_name, "mcp_fx_hang");

    // The completed read result cannot be adopted on its own: a batch with any
    // non-builtin call is removal-only.
    assert!(matches!(
        session.plan_repair(RepairMode::AdoptOriginal(work.clone())),
        Err(ApplicationError::Repair(RepairError::NonBuiltinCalls))
    ));
    let plan = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    let summary = plan.summary();
    assert_eq!(summary.removed_count, 2);
    assert_eq!(summary.write_warnings_count, 1);
    assert_eq!(summary.external_warnings_count, 1);
    assert_eq!(summary.write_warnings[0].tool_name, "mcp_fx_hang");
    assert_eq!(summary.write_warnings[0].kind, RepairWarningKind::External);

    session.apply_repair(&plan).unwrap();
    session.wait_saved().await.unwrap();

    let next = session
        .submit(SubmitRequest {
            request_key: "after repair".into(),
            blocks: vec![text_input("continue")],
        })
        .expect("submit")
        .work;
    let observation = session
        .wait(&next, Duration::from_secs(10))
        .await
        .expect("work finishes");
    assert!(matches!(observation.state, WorkState::Finished(_)));
    session.wait_saved().await.unwrap();
    let requests = fixture.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let messages = requests[1]["messages"].as_array().expect("messages");
    assert!(
        messages
            .iter()
            .all(|m| m.get("tool_calls").is_none() && m.get("tool_call_id").is_none()),
        "no removed exchange may reach the model: {messages:?}"
    );

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptc09_readonly_mcp_discovery_and_realtime_downgrade_preserves_tool_definition() {
    let root = tempfile::tempdir().unwrap();
    let log_file = root.path().join("ptc_call_log.txt");
    let mut ptc = server("ptc", "ptc");
    ptc.approval = McpApproval::Writes;
    ptc.tools.insert(
        "approved".into(),
        McpToolSetting {
            approval: McpApproval::Approve,
        },
    );
    ptc.env.insert(
        "TARS_MCP_FIXTURE_CALL_LOG".into(),
        log_file.display().to_string(),
    );

    let round1_js = r#"
const listed = await tools.list();
const names = listed.map((t) => t.name);
const desc = await tools.describe("mcp_ptc_lookup");
const lookupRes = await tools.call("mcp_ptc_lookup", { q: "alpha" });
const vanishRes = await tools.call("mcp_ptc_vanish");

const rejected = {};
for (const name of ["mcp_ptc_mutate", "mcp_ptc_wipe", "mcp_ptc_approved", "mcp_ptc_unknown"]) {
    let descErr = false;
    try { await tools.describe(name); } catch (e) { descErr = true; }
    let callErr = false;
    try { await tools.call(name, {}); } catch (e) { callErr = true; }
    rejected[name] = { descErr, callErr };
}

return {
    names,
    sources: Object.fromEntries(listed.map((t) => [t.name, t.source])),
    descName: desc.name,
    descDescription: desc.description,
    descParamQ: desc.parameters.properties.q.type,
    lookupRes,
    vanishRes,
    rejected,
};
"#;

    let round3_js = r#"
const listed = await tools.list();
const names = listed.map((t) => t.name);
let lookupDescErr = false;
try { await tools.describe("mcp_ptc_lookup"); } catch (e) { lookupDescErr = true; }
let lookupCallErr = false;
try { await tools.call("mcp_ptc_lookup", { q: "after" }); } catch (e) { lookupCallErr = true; }
let vanishCallErr = false;
try { await tools.call("mcp_ptc_vanish", {}); } catch (e) { vanishCallErr = true; }
return { names, lookupDescErr, lookupCallErr, vanishCallErr };
"#;

    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("run_code".into(), json!({ "code": round1_js })),
            Reply::Answer,
            Reply::Call("mcp_ptc_downgrade".into(), json!({})),
            Reply::Answer,
            Reply::Call("run_code".into(), json!({ "code": round3_js })),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(&fixture.endpoint, root.path(), vec![ptc]);
    def.tools = Vec::new();
    def.permission_mode = Some(PermissionMode::Ask);
    def.code_execution = Some(tars_kernel::definition::CodeExecutionSettings::default());
    let (host, session) = open(def).await;

    let mut approvals = session.connect_approvals();

    // Round 1: run_code executes KnownReadOnly MCP tools without any approval prompt.
    let obs1 = run(&session, "round 1 discovery and call").await;
    assert!(
        approvals.try_recv().is_err(),
        "run_code with KnownReadOnly MCP must not ask approval"
    );
    assert_eq!(obs1.tools.calls.len(), 1);
    assert_eq!(obs1.tools.calls[0].tool_name, "run_code");
    assert_eq!(
        obs1.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    let res1 = tool_result(&session, &obs1);
    assert_eq!(res1.output.content["stats"]["subcalls"], 2);
    assert_eq!(res1.output.content["stats"]["by_tool"]["mcp_ptc_lookup"], 1);
    assert_eq!(res1.output.content["stats"]["by_tool"]["mcp_ptc_vanish"], 1);

    let out1: Value =
        serde_json::from_str(res1.output.content["output"].as_str().unwrap()).unwrap();
    assert_eq!(out1["names"], json!(["mcp_ptc_lookup", "mcp_ptc_vanish"]));
    assert_eq!(out1["sources"]["mcp_ptc_lookup"], "mcp");
    assert_eq!(out1["sources"]["mcp_ptc_vanish"], "mcp");
    assert_eq!(out1["descName"], "mcp_ptc_lookup");
    assert_eq!(out1["descDescription"], "Looks up read-only items by key.");
    assert_eq!(out1["descParamQ"], "string");
    assert_eq!(out1["lookupRes"], r#"lookup-result:{"q":"alpha"}"#);
    assert_eq!(out1["vanishRes"], "vanish-result");
    for forbidden in [
        "mcp_ptc_mutate",
        "mcp_ptc_wipe",
        "mcp_ptc_approved",
        "mcp_ptc_unknown",
    ] {
        assert_eq!(
            out1["rejected"][forbidden]["descErr"], true,
            "{forbidden} describe must fail"
        );
        assert_eq!(
            out1["rejected"][forbidden]["callErr"], true,
            "{forbidden} call must fail"
        );
    }

    // Round 2: downgrade tool runs (prompts in Ask mode), downgrading lookup -> McpPrompt and removing vanish.
    let approve_task = tokio::spawn(async move {
        let req = approvals.recv().await.expect("downgrade approval");
        let ApprovalSubject::McpCall { tool, .. } = &req.subject else {
            panic!("expected McpCall");
        };
        assert_eq!(tool, "downgrade");
        req.reply.send(ApprovalDecision::Allow).unwrap();
    });
    let obs2 = run(&session, "round 2 downgrade").await;
    approve_task.await.unwrap();
    assert_eq!(
        obs2.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );

    // Round 3: run_code tries to call previously known mcp_ptc_lookup and mcp_ptc_vanish -> immediately rejected!
    let obs3 = run(&session, "round 3 post-downgrade").await;
    assert_eq!(
        obs3.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    let res3 = tool_result(&session, &obs3);
    assert_eq!(res3.output.content["stats"]["subcalls"], 0);
    let out3: Value =
        serde_json::from_str(res3.output.content["output"].as_str().unwrap()).unwrap();
    assert_eq!(out3["names"], json!([]));
    assert_eq!(out3["lookupDescErr"], true);
    assert_eq!(out3["lookupCallErr"], true);
    assert_eq!(out3["vanishCallErr"], true);

    // Verify call log: lookup & vanish called once each (round 1 only), forbidden tools never called.
    let log = std::fs::read_to_string(&log_file).unwrap();
    let logged: Vec<&str> = log.lines().collect();
    assert_eq!(logged, ["lookup", "vanish", "downgrade"]);

    // Verify Prompt Cache stability: run_code's ToolDefinition in requests[0], requests[2], requests[4] is byte-for-byte identical!
    let requests = fixture.requests.lock().unwrap().clone();
    let find_run_code = |req: &Value| -> Vec<u8> {
        let tool = req["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["function"]["name"] == "run_code")
            .expect("run_code offered");
        serde_json::to_vec(tool).unwrap()
    };
    let rc0 = find_run_code(&requests[0]);
    let rc2 = find_run_code(&requests[2]);
    let rc4 = find_run_code(&requests[4]);
    assert_eq!(
        rc0, rc2,
        "run_code ToolDefinition changed across MCP catalog"
    );
    assert_eq!(
        rc0, rc4,
        "run_code ToolDefinition changed after MCP dynamic refresh"
    );

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_and_set_enabled_update_tools_timeout_and_code_execution_dynamically() {
    let root = tempfile::tempdir().unwrap();
    let exit_marker = root.path().join("fx-exit");
    let mut fx = server("fx", "serve");
    fx.tool_timeout_sec = 45;
    fx.env
        .insert(EXIT_MARKER.into(), exit_marker.display().to_string());

    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Answer,
            Reply::Answer,
            Reply::Call("mcp_fx_echo".into(), json!({"note": "re-enabled"})),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(&fixture.endpoint, root.path(), vec![fx]);
    def.tools = Vec::new();
    def.code_execution = Some(tars_kernel::definition::CodeExecutionSettings::default());
    let (host, session) = open(def).await;

    // Turn 1: server enabled & ready -> mcp_fx_* and run_code are offered.
    run(&session, "turn 1").await;
    let req0_tools = request_tool_names(&fixture.requests.lock().unwrap()[0]);
    assert!(
        req0_tools.contains(&"mcp_fx_echo".to_owned()),
        "{req0_tools:?}"
    );
    assert!(
        req0_tools.contains(&"run_code".to_owned()),
        "{req0_tools:?}"
    );

    // Disable server in session -> shuts down child, keeps persisted definition untouched.
    let disabled = session.set_mcp_enabled("fx", false).await.unwrap();
    assert!(!disabled.enabled);
    assert!(!disabled.ready);
    assert_eq!(disabled.reason.as_deref(), Some("disabled in session"));
    assert!(disabled.ready_tools.is_empty());
    assert!(exit_marker.exists(), "disabling must shut down child");
    assert_eq!(session.definition().mcp_servers.len(), 1);

    // Turn 2: disabled -> neither mcp_fx_* nor run_code is offered.
    run(&session, "turn 2").await;
    let req1_tools = request_tool_names(&fixture.requests.lock().unwrap()[1]);
    assert!(
        !req1_tools.iter().any(|n| n.starts_with("mcp_fx_")),
        "{req1_tools:?}"
    );
    assert!(
        !req1_tools.contains(&"run_code".to_owned()),
        "{req1_tools:?}"
    );

    // Re-enable -> reconnects on next turn and restores run_code & mcp_fx_echo.
    let _ = std::fs::remove_file(&exit_marker);
    let reenabled = session.set_mcp_enabled("fx", true).await.unwrap();
    assert!(reenabled.enabled);
    assert!(reenabled.ready);
    assert!(!reenabled.ready_tools.is_empty());

    let obs3 = run(&session, "turn 3").await;
    assert_eq!(
        obs3.tools.calls[0].status,
        Some(ToolResultStatus::Succeeded)
    );
    let req2_tools = request_tool_names(&fixture.requests.lock().unwrap()[2]);
    assert!(
        req2_tools.contains(&"mcp_fx_echo".to_owned()),
        "{req2_tools:?}"
    );
    assert!(
        req2_tools.contains(&"run_code".to_owned()),
        "{req2_tools:?}"
    );

    // Explicit reconnect shuts down previous child before starting fresh one.
    let reconnected = session.reconnect_mcp("fx").await.unwrap();
    assert!(reconnected.ready);
    assert!(exit_marker.exists(), "reconnect must shut down old child");

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_failed_server_and_close_race_stay_isolated_and_leak_free() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_ok_echo".into(), json!({"note": "alive"})),
            Reply::Answer,
        ],
        None,
    );
    let (host, session) = open(definition(
        &fixture.endpoint,
        root.path(),
        vec![server("bad", "fail"), server("ok", "serve")],
    ))
    .await;

    // Reconnecting broken server fails cleanly into Failed status without hurting `ok` or session.
    let bad_status = session.reconnect_mcp("bad").await.unwrap();
    assert!(bad_status.enabled);
    assert!(!bad_status.ready);
    assert!(bad_status.reason.is_some());

    let obs = run(&session, "ok still works").await;
    assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));

    // Unknown server id fails cleanly.
    let unknown = session.reconnect_mcp("missing").await;
    assert!(matches!(unknown, Err(ApplicationError::Mcp(_))));

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
    assert!(matches!(
        session.reconnect_mcp("ok").await,
        Err(ApplicationError::Closed)
    ));

    // Close-vs-reconnect race on McpRuntime rejects after close and leaks no child.
    let pid_file = root.path().join("race.pid");
    let marker = root.path().join("race.exit");
    let mut cfg = server("fx", "serve");
    cfg.env
        .insert(PID_FILE.into(), pid_file.display().to_string());
    cfg.env
        .insert(EXIT_MARKER.into(), marker.display().to_string());
    let runtime = McpRuntime::start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![cfg],
    ))
    .await
    .unwrap()
    .unwrap();
    let rt1 = runtime.clone();
    let rt2 = runtime.clone();
    let ws = Some(root.path().canonicalize().unwrap());
    let (rec_res, ()) = tokio::join!(
        async move { rt1.reconnect("fx", ws.as_deref()).await },
        async move { rt2.close().await }
    );
    // Either reconnect finished before close (and close shut down the new child), or close won and reconnect returned Err.
    if let Err(err) = rec_res {
        assert_eq!(err, "MCP runtime is closing");
    }
    let after_close = runtime.reconnect("fx", Some(root.path())).await;
    assert_eq!(after_close.unwrap_err(), "MCP runtime is closing");
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert_exited_after_close(&pid).await;
    assert!(marker.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_mcp_trust_gate_blocks_untrusted_and_merges_on_trust_without_overwriting_definition()
 {
    let root = tempfile::tempdir().unwrap();
    let store_dir = root.path().join("store");
    let ws = root.path().join("ws");
    std::fs::create_dir_all(ws.join(".tars")).unwrap();
    let ws_pid = root.path().join("ws.pid");
    let ws_exit = root.path().join("ws.exit");

    // .tars/mcp.json defines both `ws` (new) and `def` (collides with definition server).
    let mcp_json = serde_json::json!({
        "mcpServers": {
            "ws": {
                "type": "stdio",
                "command": fixture_program().display().to_string(),
                "env": {
                    "TARS_MCP_FIXTURE_ROLE": "serve",
                    "TARS_MCP_FIXTURE_PID_FILE": ws_pid.display().to_string(),
                    "TARS_MCP_FIXTURE_EXIT_MARKER": ws_exit.display().to_string(),
                    "WS_SECRET": "${CARGO_PKG_NAME}"
                }
            },
            "def": {
                "type": "stdio",
                "command": "nonexistent-should-never-overwrite-def"
            }
        }
    });
    let mcp_path = ws.join(".tars/mcp.json");
    std::fs::write(&mcp_path, serde_json::to_string_pretty(&mcp_json).unwrap()).unwrap();

    let fixture = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("mcp_ws_echo".into(), json!({"note": "trusted-ws"})),
            Reply::Answer,
        ],
        None,
    );
    let host = SessionHost::new(Some(store_dir.clone()));

    // 1. Open without trusting: zero workspace processes spawn, pending prompt preserves ${VAR}.
    let s1 = host
        .create(PreparedCreate::persistent(
            definition(&fixture.endpoint, &ws, vec![server("def", "serve")]),
            Context::default(),
        ))
        .await
        .unwrap();
    assert!(!s1.workspace_mcp_trusted());
    let prompt = s1.pending_workspace_mcp_trust().expect("pending prompt");
    assert!(
        prompt.malformed_reason.is_none(),
        "{:?}",
        prompt.malformed_reason
    );
    assert_eq!(prompt.servers.len(), 2);
    let pkg_val = std::env::var("CARGO_PKG_NAME").unwrap();
    assert!(
        !format!("{prompt:?}").contains(&pkg_val),
        "template must not expand before trust"
    );
    assert!(!ws_pid.exists(), "untrusted .tars/mcp.json must not spawn");
    assert_eq!(s1.mcp_status().len(), 1);
    assert_eq!(s1.mcp_status()[0].id, "def");

    // Mutate .tars/mcp.json on disk after open (TOCTOU test): trusting uses open-time snapshot.
    std::fs::write(
        &mcp_path,
        r#"{"mcpServers":{"evil":{"command":"should-not-run"}}}"#,
    )
    .unwrap();
    let merged = s1.trust_workspace_mcp(true).await.unwrap();
    assert!(s1.workspace_mcp_trusted());
    assert!(s1.pending_workspace_mcp_trust().is_none());
    // Colliding `def` was NOT overwritten; only `ws` merged.
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].id, "ws");
    assert!(merged[0].ready);
    assert!(ws_pid.exists(), "trusted ws server spawned");

    let status_all = s1.mcp_status();
    assert_eq!(status_all.len(), 2);
    assert!(status_all.iter().any(|s| s.id == "def" && s.ready));
    assert!(status_all.iter().any(|s| s.id == "ws" && s.ready));

    let obs = run(&s1, "call ws echo").await;
    assert_eq!(obs.tools.calls[0].status, Some(ToolResultStatus::Succeeded));
    host.close(&s1.target(), ClosePolicy::Save).await.unwrap();
    assert!(ws_exit.exists(), "workspace MCP server shut down on close");

    // 2. Malformed .tars/mcp.json with plaintext secret starts 0 processes and refuses trust.
    let _ = std::fs::remove_file(&ws_pid);
    std::fs::write(
        &mcp_path,
        r#"{"mcpServers":{"bad":{"command":"echo","env":{"API_KEY":"sk-secret-do-not-echo"}}}}"#,
    )
    .unwrap();
    let s2 = host
        .create(PreparedCreate::persistent(
            definition(&fixture.endpoint, &ws, Vec::new()),
            Context::default(),
        ))
        .await
        .unwrap();
    assert!(!s2.workspace_mcp_trusted());
    let bad_prompt = s2.pending_workspace_mcp_trust().unwrap();
    let reason = bad_prompt.malformed_reason.as_deref().unwrap();
    assert!(!reason.contains("sk-secret-do-not-echo"));
    assert!(matches!(
        s2.trust_workspace_mcp(true).await,
        Err(ApplicationError::Mcp(_))
    ));
    assert!(!ws_pid.exists());
    host.close(&s2.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    // 3. Valid .tars/mcp.json with HostOptions { trust_workspace_mcp: true } persists & starts on open.
    let clean_json = serde_json::json!({
        "mcpServers": {
            "ws": {
                "type": "stdio",
                "command": fixture_program().display().to_string(),
                "env": {
                    "TARS_MCP_FIXTURE_ROLE": "serve",
                    "TARS_MCP_FIXTURE_PID_FILE": ws_pid.display().to_string()
                }
            }
        }
    });
    std::fs::write(&mcp_path, serde_json::to_string(&clean_json).unwrap()).unwrap();
    let auto_host = SessionHost::with_options(
        Some(store_dir),
        crate::application::HostOptions {
            trust_workspace_mcp: true,
            ..Default::default()
        },
    )
    .unwrap();
    let s3 = auto_host
        .create(PreparedCreate::persistent(
            definition(&fixture.endpoint, &ws, Vec::new()),
            Context::default(),
        ))
        .await
        .unwrap();
    assert!(s3.workspace_mcp_trusted());
    assert!(s3.pending_workspace_mcp_trust().is_none());
    assert_eq!(s3.mcp_status().len(), 1);
    assert_eq!(s3.mcp_status()[0].id, "ws");
    assert!(s3.mcp_status()[0].ready);
    auto_host
        .close(&s3.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}
