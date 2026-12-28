//! End-to-end local HTTP wire integration tests for P3 multi-agent collaboration
//! on a single representative wire protocol (`OpenAiChat`):
//! - `<available_agents>` dynamic prelude & workspace trust gating
//! - `spawn_agent` with `model` profile, `reasoning_effort`, `temperature`, `max_tokens` wire fields
//! - Asynchronous parallel fan-out via `spawn_agent`
//! - Background event mid-turn injection (`ToolResult` immediately followed by `Role::User` `<task-notification>`)
//! - `read_agent` UTF-8 safe pagination & `cancel_agent` cooperative cancellation
//! - SQLite reopen without auto-wakeup & store-backed credentials (`CR03`)

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tars_app::application::{
    ClosePolicy, PreparedCreate, SavedOperationSummary, SessionHost, text_input,
};
use tars_catalog::agents::ModelProfile;
use tars_execution::events::OperationStatus;
use tars_execution::session::{ConversationId, SubmitRequest, WorkState};
use tars_kernel::definition::{CredentialRef, Provider, SessionDefinition, WorkspaceTool};

#[derive(Clone, Debug)]
enum WireReply {
    Text(String),
    Calls(Vec<(String, Value)>),
}

type Responder = Arc<dyn Fn(usize, &Value) -> WireReply + Send + Sync>;

struct WireServer {
    endpoint: String,
    requests: Arc<Mutex<Vec<Value>>>,
    headers: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    task: Option<std::thread::JoinHandle<()>>,
}

impl WireServer {
    fn start(responder: Responder) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let path = "/v1/chat/completions";
        let endpoint = format!("http://{}{path}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        let captured_headers = Arc::new(Mutex::new(Vec::new()));
        let headers_for_server = captured_headers.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();

        let task = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            let call_counter = AtomicUsize::new(0);
            loop {
                let mut socket = loop {
                    if stopped.load(Ordering::SeqCst) || Instant::now() > deadline {
                        return;
                    }
                    match listener.accept() {
                        Ok((socket, _)) if is_post(&socket) => break socket,
                        Ok(_) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(err) => panic!("wire server accept: {err}"),
                    }
                };

                let captured = captured.clone();
                let captured_headers = headers_for_server.clone();
                let responder = responder.clone();
                let idx = call_counter.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let (start, length, raw_headers) = loop {
                        let mut chunk = [0; 4096];
                        let Ok(count) = socket.read(&mut chunk) else {
                            return;
                        };
                        if count == 0 {
                            return;
                        }
                        bytes.extend_from_slice(&chunk[..count]);
                        if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                            let headers = std::str::from_utf8(&bytes[..end]).unwrap();
                            assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1"));
                            let length = headers
                                .lines()
                                .find_map(|line| {
                                    let (name, value) = line.split_once(':')?;
                                    name.eq_ignore_ascii_case("content-length")
                                        .then(|| value.trim().parse::<usize>().unwrap())
                                })
                                .unwrap();
                            break (end + 4, length, headers.to_owned());
                        }
                    };
                    while bytes.len() < start + length {
                        let mut chunk = [0; 4096];
                        let Ok(count) = socket.read(&mut chunk) else {
                            return;
                        };
                        if count == 0 {
                            return;
                        }
                        bytes.extend_from_slice(&chunk[..count]);
                    }
                    let req_json: Value =
                        serde_json::from_slice(&bytes[start..start + length]).unwrap();
                    captured_headers.lock().unwrap().push(raw_headers);
                    captured.lock().unwrap().push(req_json.clone());
                    let body = encode_chat_sse(responder(idx, &req_json), idx);
                    let _ = write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });

        Self {
            endpoint,
            requests,
            headers: captured_headers,
            stop,
            task: Some(task),
        }
    }
}

impl Drop for WireServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

fn is_post(socket: &TcpStream) -> bool {
    const PREFIX: &[u8] = b"POST ";
    if socket.set_nonblocking(false).is_err()
        || socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .is_err()
    {
        return false;
    }
    let mut head = [0; PREFIX.len()];
    loop {
        match socket.peek(&mut head) {
            Ok(0) | Err(_) => return false,
            Ok(n) if head[..n] != PREFIX[..n] => return false,
            Ok(n) if n == PREFIX.len() => return true,
            Ok(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

fn data_sse(value: Value) -> String {
    format!("data: {value}\n\n")
}

fn encode_chat_sse(reply: WireReply, step_idx: usize) -> String {
    match reply {
        WireReply::Text(text) => {
            data_sse(
                json!({"id":"chat","choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]}),
            ) + &data_sse(
                json!({"id":"chat","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
            ) + "data: [DONE]\n\n"
        }
        WireReply::Calls(calls) => {
            let deltas: Vec<Value> = calls
                .into_iter()
                .enumerate()
                .map(|(i, (name, args))| {
                    json!({
                        "index": i,
                        "id": format!("call-{step_idx}-{i}"),
                        "type": "function",
                        "function": { "name": name, "arguments": args.to_string() }
                    })
                })
                .collect();
            data_sse(
                json!({"id":"chat","choices":[{"index":0,"delta":{"tool_calls":deltas},"finish_reason":null}]}),
            ) + &data_sse(
                json!({"id":"chat","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
            ) + "data: [DONE]\n\n"
        }
    }
}

fn wire_definition(endpoint: &str, ws_root: &Path) -> SessionDefinition {
    SessionDefinition {
        provider: Provider::OpenAiChat,
        model: "parent-wire-model".into(),
        endpoint: Some(endpoint.to_owned()),
        credential: CredentialRef::Environment("PATH".into()),
        work_timeout_secs: Some(30),
        retained_work_capacity: 16,
        max_model_rounds: Some(8),
        max_tool_calls: Some(16),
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
        workspace_root: Some(ws_root.canonicalize().unwrap()),
        tools: vec![WorkspaceTool::ReadFile],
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

fn is_main_request(req: &Value) -> bool {
    req.to_string()
        .contains("You are running inside the TARS agent host.")
}

fn make_child_profile(name: &str, endpoint: &str) -> ModelProfile {
    ModelProfile {
        name: name.to_owned(),
        provider: Provider::OpenAiChat,
        model: "child-wire-model".into(),
        models: Vec::new(),
        model_limits: Default::default(),
        endpoint: Some(endpoint.to_owned()),
        credential: CredentialRef::Environment("PATH".into()),
        max_output_tokens: None,
        reasoning_effort: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        context_window: None,
        max_model_attempts: None,
        render_options: Default::default(),
    }
}

async fn inspect_all_operations(
    host: &SessionHost,
    conv_id: &ConversationId,
) -> Vec<SavedOperationSummary> {
    let sess_insp = host.inspect(conv_id).await.unwrap();
    let mut all_ops = Vec::new();
    for agent in &sess_insp.agents {
        all_ops.extend(
            host.inspect_agent(conv_id, &agent.agent_id)
                .await
                .unwrap()
                .operations,
        );
    }
    all_ops
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_p3_discovery_profile_override_parallel_fanout_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let ws_agents = ws.join(".tars/agents");
    let store = dir.path().join("store");
    fs::create_dir_all(&ws_agents).unwrap();
    fs::write(ws.join("notes.txt"), "hello workspace\n").unwrap();
    fs::write(
        ws_agents.join("reviewer.md"),
        "---\nname: reviewer\ndescription: Wire reviewer preset\ntools: [read_file]\n---\nYou are a wire reviewer.\n",
    )
    .unwrap();

    let child_server = WireServer::start(Arc::new(|_, _| WireReply::Text("reviewer done".into())));
    let main_step = Arc::new(AtomicUsize::new(0));
    let main_step_clone = main_step.clone();
    let parent_server = WireServer::start(Arc::new(move |_, req| {
        if !is_main_request(req) {
            return WireReply::Text("explore done".into());
        }
        match main_step_clone.fetch_add(1, Ordering::SeqCst) {
            0 => WireReply::Text("turn1 untrusted".into()),
            1 => WireReply::Calls(vec![
                (
                    "spawn_agent".into(),
                    json!({
                        "agent": "reviewer",
                        "prompt": "review code",
                        "model": {
                            "profile": "child-prof",
                            "reasoning_effort": "high",
                            "temperature": 0.4,
                            "max_tokens": 777
                        }
                    }),
                ),
                (
                    "spawn_agent".into(),
                    json!({ "agent": "explore", "prompt": "explore code" }),
                ),
            ]),
            2 => WireReply::Text("parallel children launched".into()),
            _ => WireReply::Text("parallel fan-out finished".into()),
        }
    }));

    let mut profiles = BTreeMap::new();
    profiles.insert(
        "child-prof".to_owned(),
        make_child_profile("child-prof", &child_server.endpoint),
    );

    let host = SessionHost::new(Some(store.clone())).with_model_profiles(profiles);
    let session = host
        .create(
            PreparedCreate::prepare_persistent(wire_definition(&parent_server.endpoint, &ws), None)
                .unwrap(),
        )
        .await
        .unwrap();
    let conv_id = session.target().conversation_id().clone();
    assert!(!session.workspace_agents_trusted());

    let w1 = session
        .submit(SubmitRequest {
            request_key: "t1".into(),
            blocks: vec![text_input("turn 1")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&w1, Duration::from_secs(10))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_saved().await.unwrap();

    {
        let r0 = parent_server.requests.lock().unwrap()[0].to_string();
        assert!(r0.contains("<available_agents>"));
        assert!(r0.contains("<name>explore</name>"));
        assert!(r0.contains("child-prof"));
        assert!(!r0.contains("<name>reviewer</name>"));
    }

    assert_eq!(session.trust_workspace_agents().await.unwrap(), 1);
    let w2 = session
        .submit(SubmitRequest {
            request_key: "t2".into(),
            blocks: vec![text_input("turn 2")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&w2, Duration::from_secs(10))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_settled_after(&w2).await.unwrap();
    session.wait_saved().await.unwrap();

    let reviewer_agent_id = {
        let child_reqs = child_server.requests.lock().unwrap();
        assert_eq!(child_reqs.len(), 1);
        let body = &child_reqs[0];
        assert_eq!(body["model"], "child-wire-model");
        assert!((body["temperature"].as_f64().unwrap() - 0.4).abs() < 1e-4);
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["max_completion_tokens"], 777);
        assert!(body.to_string().contains("You are a wire reviewer."));

        let last_main = parent_server
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .to_string();
        assert!(last_main.contains("<name>reviewer</name>"));
        assert!(last_main.contains("reviewer done"));
        assert!(last_main.contains("explore done"));

        session
            .list_agents()
            .into_iter()
            .find(|a| a.name == "reviewer")
            .unwrap()
            .agent_id
    };

    let parent_req_count_before_close = parent_server.requests.lock().unwrap().len();
    let child_req_count_before_close = child_server.requests.lock().unwrap().len();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    drop(session);

    let host2 = SessionHost::new(Some(store));
    let reopened = host2.open(conv_id).await.unwrap();
    tokio::task::yield_now().await;
    assert_eq!(
        parent_server.requests.lock().unwrap().len(),
        parent_req_count_before_close
    );
    assert_eq!(
        child_server.requests.lock().unwrap().len(),
        child_req_count_before_close
    );
    assert_eq!(
        reopened.agent_snapshot(&reviewer_agent_id).unwrap().name,
        "reviewer"
    );
    host2
        .close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_p3_background_mid_turn_injection_pagination_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let store = dir.path().join("store");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("data.txt"), "alpha\nbeta\n").unwrap();

    let utf8_payload = "第一页🦀第二页🚀第三页!".repeat(3);
    let child_step = Arc::new(AtomicUsize::new(0));
    let child_step_clone = child_step.clone();
    let bg_done_flag = Arc::new(AtomicBool::new(false));
    let bg_done_clone = bg_done_flag.clone();
    let slow_child_entered = Arc::new(AtomicBool::new(false));
    let slow_child_entered_clone = slow_child_entered.clone();
    let slow_child_released = Arc::new(AtomicBool::new(false));
    let slow_child_released_clone = slow_child_released.clone();
    let utf8_for_child = utf8_payload.clone();

    let child_server = WireServer::start(Arc::new(move |_, _| {
        if child_step_clone.fetch_add(1, Ordering::SeqCst) == 0 {
            bg_done_clone.store(true, Ordering::SeqCst);
            WireReply::Text(utf8_for_child.clone())
        } else {
            slow_child_entered_clone.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && !slow_child_released_clone.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            WireReply::Text("never reached".into())
        }
    }));

    let bg_op_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let bg_op_id_clone = bg_op_id.clone();
    let cancel_op_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let cancel_op_id_clone = cancel_op_id.clone();
    let main_step = Arc::new(AtomicUsize::new(0));
    let main_step_clone = main_step.clone();
    let round2_req: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let round2_req_clone = round2_req.clone();
    let round3_req: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let round3_req_clone = round3_req.clone();
    let session_holder: Arc<Mutex<Option<tars_app::application::ManagedSession>>> =
        Arc::new(Mutex::new(None));
    let session_for_server = session_holder.clone();

    let parent_server = WireServer::start(Arc::new(move |_, req| {
        match main_step_clone.fetch_add(1, Ordering::SeqCst) {
            0 => WireReply::Calls(vec![(
                "spawn_agent".into(),
                json!({
                    "agent": "general",
                    "prompt": "produce utf8",
                    "model": { "profile": "bg-prof" }
                }),
            )]),
            1 => {
                let op_id = extract_json_field_from_req(req, "operation_id").unwrap();
                *bg_op_id_clone.lock().unwrap() = Some(op_id);
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    let settled = session_for_server
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|s| {
                            s.active_finite_background_tasks() == 0
                                && bg_done_flag.load(Ordering::SeqCst)
                        });
                    if settled {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                WireReply::Calls(vec![(
                    "read_file".into(),
                    json!({ "path": "data.txt", "start_line": 1, "max_lines": 2 }),
                )])
            }
            2 => {
                *round2_req_clone.lock().unwrap() = Some(req.clone());
                let op_id = bg_op_id_clone.lock().unwrap().clone().unwrap();
                WireReply::Calls(vec![(
                    "read_agent".into(),
                    json!({ "operation_id": op_id, "offset_bytes": 0, "limit_bytes": 17 }),
                )])
            }
            3 => {
                *round3_req_clone.lock().unwrap() = Some(req.clone());
                WireReply::Calls(vec![(
                    "spawn_agent".into(),
                    json!({
                        "agent": "general",
                        "prompt": "slow job",
                        "model": { "profile": "bg-prof" }
                    }),
                )])
            }
            4 => {
                let op_id = extract_json_field_from_req(req, "operation_id").unwrap();
                *cancel_op_id_clone.lock().unwrap() = Some(op_id.clone());
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline && !slow_child_entered.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                WireReply::Calls(vec![(
                    "cancel_agent".into(),
                    json!({ "operation_id": op_id }),
                )])
            }
            _ => WireReply::Text("all p3 wire checks complete".into()),
        }
    }));

    let mut profiles = BTreeMap::new();
    profiles.insert(
        "bg-prof".to_owned(),
        make_child_profile("bg-prof", &child_server.endpoint),
    );

    let host = SessionHost::new(Some(store.clone())).with_model_profiles(profiles);
    let session = host
        .create(
            PreparedCreate::prepare_persistent(wire_definition(&parent_server.endpoint, &ws), None)
                .unwrap(),
        )
        .await
        .unwrap();
    *session_holder.lock().unwrap() = Some(session.clone());
    let conv_id = session.target().conversation_id().clone();

    let work = session
        .submit(SubmitRequest {
            request_key: "t-bg".into(),
            blocks: vec![text_input("run background + read + cancel")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&work, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    slow_child_released.store(true, Ordering::SeqCst);
    session.wait_saved().await.unwrap();
    *session_holder.lock().unwrap() = None;

    let r2 = round2_req.lock().unwrap().take().expect("round 2 request");
    let msgs = r2["messages"].as_array().unwrap();
    assert!(
        msgs.windows(2).any(|pair| {
            pair[0]["role"] == "tool"
                && pair[0]["content"]
                    .as_str()
                    .is_some_and(|s| s.contains("alpha"))
                && pair[1]["role"] == "user"
                && pair[1]["content"]
                    .as_str()
                    .is_some_and(|s| s.contains("<task-notification"))
        }),
        "OpenAI Chat must have tool result immediately followed by user <task-notification>: {msgs:?}"
    );

    let bg_id = bg_op_id.lock().unwrap().clone().unwrap();
    let expected_first_page = tars_execution::events::slice_utf8_page(&utf8_payload, 0, 17);
    assert!(expected_first_page.has_more && expected_first_page.content.len() <= 17);
    let r3 = round3_req.lock().unwrap().take().expect("round 3 request");
    assert!(r3.to_string().contains(&expected_first_page.content));

    let all_ops = inspect_all_operations(&host, &conv_id).await;
    let bg_op = all_ops.iter().find(|op| op.operation_id == bg_id).unwrap();
    assert_eq!(bg_op.status, OperationStatus::Completed);
    assert_eq!(bg_op.result_bytes, Some(utf8_payload.len()));

    let cancel_id = cancel_op_id.lock().unwrap().clone().unwrap();
    let cancelled_op = all_ops
        .iter()
        .find(|op| op.operation_id == cancel_id)
        .unwrap();
    assert_eq!(cancelled_op.status, OperationStatus::Cancelled);
    assert_eq!(session.active_finite_background_tasks(), 0);

    let reqs_before_reopen = parent_server.requests.lock().unwrap().len();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    drop(session);

    let host2 = SessionHost::new(Some(store));
    let reopened = host2.open(conv_id.clone()).await.unwrap();
    tokio::task::yield_now().await;
    assert_eq!(
        parent_server.requests.lock().unwrap().len(),
        reqs_before_reopen
    );
    let reopened_ops = inspect_all_operations(&host2, &conv_id).await;
    let reopened_bg = reopened_ops
        .iter()
        .find(|op| op.operation_id == bg_id)
        .unwrap();
    assert_eq!(reopened_bg.status, OperationStatus::Completed);
    assert_eq!(reopened_bg.result_bytes, Some(utf8_payload.len()));
    host2
        .close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

fn extract_json_field_from_req(req: &Value, field: &str) -> Option<String> {
    let raw = req.to_string();
    for needle in [format!("\\\"{field}\\\":\\\""), format!("\"{field}\":\"")] {
        if let Some(pos) = raw.rfind(&needle) {
            let rest = &raw[pos + needle.len()..];
            let end = rest.find(['\\', '"'])?;
            return Some(rest[..end].to_owned());
        }
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn store_backed_credentials_work_for_root_and_child_agents_and_update_runtime_config_preserves_open_sessions()
 {
    use tars_app::application::{ApplicationError, AssemblyError, CredentialUnavailableReason};
    use tars_config::CredentialsStore;

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let store = dir.path().join("store");
    let creds_path = dir.path().join("credentials.toml");
    let root_secret = "tars-test-root-cred-value";
    let child_secret = "tars-test-child-cred-value";
    CredentialsStore::set(&creds_path, "root-cred", root_secret).unwrap();
    CredentialsStore::set(&creds_path, "child-cred", child_secret).unwrap();

    let isolated_host = SessionHost::new(Some(store.clone()));
    let mut blocked_def = wire_definition("http://127.0.0.1:1/unused", &ws);
    blocked_def.credential = CredentialRef::Store("root-cred".into());
    let err = match isolated_host
        .create(PreparedCreate::prepare_transient(blocked_def, None).unwrap())
        .await
    {
        Ok(_) => panic!("unconfigured host must reject CredentialRef::Store"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        ApplicationError::Assembly(AssemblyError::CredentialUnavailable(
            CredentialUnavailableReason::StoreDisabled { ref name }
        )) if name == "root-cred"
    ));

    let host = SessionHost::new(Some(store.clone()));
    let existing_session = host
        .create(
            PreparedCreate::prepare_persistent(
                wire_definition("http://127.0.0.1:1/unused", &ws),
                None,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let existing_id = existing_session.target().conversation_id().clone();

    let parent_server = WireServer::start(Arc::new(|call_idx, _req| match call_idx {
        0 => WireReply::Calls(vec![(
            "spawn_agent".into(),
            json!({
                "agent": "explore",
                "prompt": "do child work",
                "model": { "profile": "child-prof" }
            }),
        )]),
        1 => WireReply::Text("child dispatched".into()),
        _ => WireReply::Text("root done".into()),
    }));
    let child_server = WireServer::start(Arc::new(|_, _| WireReply::Text("child done".into())));

    let mut updated_profiles = BTreeMap::new();
    let mut child_profile = make_child_profile("child-prof", &child_server.endpoint);
    child_profile.credential = CredentialRef::Store("child-cred".into());
    updated_profiles.insert("child-prof".into(), child_profile);

    host.update_runtime_config(Some(creds_path), None, updated_profiles);

    assert!(host.lookup(&existing_id).is_some());
    host.close(&existing_session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    drop(existing_session);

    let mut root_def = wire_definition(&parent_server.endpoint, &ws);
    root_def.credential = CredentialRef::Store("root-cred".into());
    let session = host
        .create(PreparedCreate::prepare_persistent(root_def, None).unwrap())
        .await
        .unwrap();
    let work = session
        .submit(SubmitRequest {
            request_key: "store-turn".into(),
            blocks: vec![text_input("delegate to child")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&work, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_settled_after(&work).await.unwrap();

    let parent_headers = parent_server
        .headers
        .lock()
        .unwrap()
        .join("\n")
        .to_ascii_lowercase();
    let child_headers = child_server
        .headers
        .lock()
        .unwrap()
        .join("\n")
        .to_ascii_lowercase();
    assert!(parent_headers.contains(&format!("authorization: bearer {root_secret}")));
    assert!(child_headers.contains(&format!("authorization: bearer {child_secret}")));

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    drop(session);
    let db_bytes = fs::read(store.join("tars.db")).unwrap();
    let db_lossy = String::from_utf8_lossy(&db_bytes);
    assert!(!db_lossy.contains(root_secret));
    assert!(!db_lossy.contains(child_secret));
}
