//! Pure `tars-extensions::mcp` runtime, transport, truncation, and classification tests.

use crate::code_execution::{ReadOnlySubcallProvider, SubcallError};
use crate::mcp::source::{MAX_ERROR_BYTES, MAX_RESULT_BYTES, limit_error, limit_result};
use crate::mcp::{
    McpRuntime, McpToolAdapter, McpToolInfo, McpTransport, classify_mcp_tool,
    test_mcp_server_connection,
};
use causa::extension::McpToolAnnotations;
use causa::kernel::{
    BlockId, CallControl, CancellationToken, DynamicToolSource, ProcessorContext, RoundId,
    ToolCallContext, ToolCallPayload, ToolDefinition, ToolDescription, ToolExecutionError,
    ToolOutput, ToolResultPayload, ToolResultStatus, Truncation, TurnId,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tars_kernel::definition::{
    CredentialRef, McpApproval, McpServerConfig, McpToolSetting, Provider, SessionDefinition,
    WorkspaceToolLimits,
};
use tars_kernel::policy::{PermissionMode, ToolPermissionClass};
use tars_kernel::tool::{ApprovalPreview, ManagedTool, PreparedCall};

const ROLE: &str = "TARS_MCP_FIXTURE_ROLE";
const PID_FILE: &str = "TARS_MCP_FIXTURE_PID_FILE";
const EXIT_MARKER: &str = "TARS_MCP_FIXTURE_EXIT_MARKER";

/// The fixture example next to this test binary; `cargo test` builds examples.
fn fixture_program() -> PathBuf {
    let exe = std::env::current_exe().expect("test binary path");
    let profile = exe
        .parent()
        .and_then(Path::parent)
        .expect("test binary under target/<profile>/deps");
    let program = profile.join("examples").join("mcp_ext_stdio_fixture");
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
        defer: None,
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
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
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
        tool_search: Default::default(),
    }
}

fn call(name: &str, arguments: Value) -> ToolCallContext {
    ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new(name, arguments),
    )
}

fn control() -> CallControl {
    CallControl::new(CancellationToken::new(), None)
}

async fn start(definition: &SessionDefinition) -> Arc<McpRuntime> {
    McpRuntime::start(definition)
        .await
        .expect("runtime starts")
        .expect("servers configured")
}

fn only_source(runtime: &McpRuntime) -> Arc<dyn DynamicToolSource> {
    let sources = runtime.sources();
    assert_eq!(sources.len(), 1);
    sources[0].clone()
}

async fn names(source: &Arc<dyn DynamicToolSource>) -> Vec<String> {
    source
        .describe()
        .await
        .expect("describe")
        .into_iter()
        .map(|description| description.definition.name)
        .collect()
}

fn text(payload: &ToolResultPayload) -> String {
    match &payload.output.content {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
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
async fn uncallable_tool_names_are_skipped_and_reported() {
    let root = tempfile::tempdir().unwrap();
    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![server("fx", "serve")],
    ))
    .await;
    let source = only_source(&runtime);
    let listed = names(&source).await;
    assert_eq!(
        listed,
        [
            "mcp_fx_echo",
            "mcp_fx_env",
            "mcp_fx_cwd",
            "mcp_fx_big",
            "mcp_fx_hang",
            "mcp_fx_big_error",
            "mcp_fx_lookup",
            "mcp_fx_mutate",
            "mcp_fx_wipe",
            "mcp_fx_unlock",
        ]
    );
    let skipped: Vec<(String, String)> = runtime.status()[0]
        .skipped_tools
        .iter()
        .map(|tool| (tool.name.clone(), tool.reason.clone()))
        .collect();
    assert_eq!(
        skipped,
        [
            ("mcp_fx_bad.name".to_owned(), "invalid name".to_owned()),
            (
                "mcp_fx_a_tool_name_that_is_far_too_long_to_fit_any_provider_limit_xyz".to_owned(),
                "too long".to_owned()
            ),
        ]
    );
    let refused = source
        .invoke(&call("mcp_fx_bad.name", json!({})), &control(), None)
        .await;
    assert!(matches!(refused, Err(ToolExecutionError::UnknownTool(_))));
    runtime.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enabled_and_disabled_tools_filter_the_listing_and_calls() {
    let root = tempfile::tempdir().unwrap();
    let endpoint = "http://127.0.0.1:9/v1/chat/completions";

    let mut enabled = server("fx", "serve");
    enabled.enabled_tools = Some(vec!["echo".into()]);
    let runtime = start(&definition(endpoint, root.path(), vec![enabled])).await;
    let source = only_source(&runtime);
    assert_eq!(names(&source).await, ["mcp_fx_echo"]);
    let skipped = &runtime.status()[0].skipped_tools;
    assert!(
        skipped
            .iter()
            .any(|tool| tool.name == "mcp_fx_env" && tool.reason == "not enabled"),
        "{skipped:?}"
    );
    let refused = source
        .invoke(&call("mcp_fx_env", json!({})), &control(), None)
        .await;
    assert!(matches!(refused, Err(ToolExecutionError::UnknownTool(_))));
    let echoed = source
        .invoke(&call("mcp_fx_echo", json!({"n": 1})), &control(), None)
        .await
        .expect("enabled tool runs");
    assert!(text(&echoed).starts_with("echo-result:"));
    runtime.close().await;

    let mut disabled = server("fx", "serve");
    disabled.disabled_tools = Some(vec!["echo".into()]);
    let runtime = start(&definition(endpoint, root.path(), vec![disabled])).await;
    let source = only_source(&runtime);
    let listed = names(&source).await;
    assert!(!listed.contains(&"mcp_fx_echo".to_owned()), "{listed:?}");
    assert!(listed.contains(&"mcp_fx_env".to_owned()), "{listed:?}");
    assert!(
        runtime.status()[0]
            .skipped_tools
            .iter()
            .any(|tool| tool.name == "mcp_fx_echo" && tool.reason == "disabled")
    );
    let refused = source
        .invoke(&call("mcp_fx_echo", json!({})), &control(), None)
        .await;
    assert!(matches!(refused, Err(ToolExecutionError::UnknownTool(_))));
    runtime.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_results_lose_their_middle_within_the_limit() {
    let root = tempfile::tempdir().unwrap();
    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![server("fx", "serve")],
    ))
    .await;
    let source = only_source(&runtime);
    let _ = names(&source).await;
    let payload = source
        .invoke(
            &call("mcp_fx_big", json!({"bytes": 300_000})),
            &control(),
            None,
        )
        .await
        .expect("big result");
    let serialized = serde_json::to_vec(&payload).unwrap().len();
    assert!(serialized <= MAX_RESULT_BYTES, "{serialized} bytes");
    assert_eq!(payload.output.truncation, Truncation::Middle);
    let body = text(&payload);
    assert!(body.starts_with("HEAD-MARK "), "{}", &body[..40]);
    assert!(body.ends_with(" TAIL-MARK"));
    assert!(body.contains("bytes omitted from the middle"));
    runtime.close().await;
}

fn omitted(body: &str) -> usize {
    let start = body.find("[... truncated: ").expect("notice") + "[... truncated: ".len();
    let end = start + body[start..].find(' ').expect("count end");
    body[start..end].parse().expect("count")
}

#[test]
fn truncation_cuts_on_character_boundaries_and_counts_the_omission() {
    let original: String = "é漢\"\\\n\u{1}🙂".repeat(20_000);
    let mut payload = ToolResultPayload::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolResultStatus::Succeeded,
        ToolOutput::new(Value::String(original.clone())),
    );
    limit_result(&mut payload);
    assert!(serde_json::to_vec(&payload).unwrap().len() <= MAX_RESULT_BYTES);
    assert_eq!(payload.output.truncation, Truncation::Middle);
    let body = text(&payload);
    let notice_start = body.find("\n[... truncated: ").unwrap();
    let notice_end = body.find(" ...]\n").unwrap() + " ...]\n".len();
    let (head, tail) = (&body[..notice_start], &body[notice_end..]);
    assert!(original.starts_with(head) && !head.is_empty());
    assert!(original.ends_with(tail) && !tail.is_empty());
    assert_eq!(omitted(&body), original.len() - head.len() - tail.len());

    let structured = json!({ "rows": vec!["x".repeat(100); 2_000] });
    let mut payload = ToolResultPayload::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolResultStatus::Succeeded,
        ToolOutput::new(structured.clone()),
    );
    limit_result(&mut payload);
    assert!(serde_json::to_vec(&payload).unwrap().len() <= MAX_RESULT_BYTES);
    assert!(text(&payload).starts_with("{\"rows\":[\"xxx"));

    let small = ToolResultPayload::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolResultStatus::Succeeded,
        ToolOutput::new(json!({"ok": true})),
    );
    let mut unchanged = small.clone();
    limit_result(&mut unchanged);
    assert_eq!(unchanged, small);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stdio_server_sees_only_the_allowed_environment_and_starts_in_the_workspace() {
    let forwarded = "CARGO_PKG_NAME";
    let unlisted = "CARGO_MANIFEST_DIR";
    let forwarded_value = std::env::var(forwarded).expect("cargo sets CARGO_PKG_NAME");
    assert!(
        std::env::var_os(unlisted).is_some(),
        "cargo sets {unlisted}"
    );

    let root = tempfile::tempdir().unwrap();
    let mut config = server("fx", "serve");
    config
        .env
        .insert("TARS_FIXTURE_LITERAL".into(), "literal-value".into());
    config
        .env
        .insert(forwarded.into(), format!("${{{forwarded}}}"));
    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![config],
    ))
    .await;
    let source = only_source(&runtime);
    let _ = names(&source).await;
    let payload = source
        .invoke(&call("mcp_fx_env", json!({})), &control(), None)
        .await
        .expect("env tool");
    let environment: BTreeMap<String, String> = serde_json::from_str(&text(&payload)).unwrap();

    let mut expected: Vec<&str> = ["PATH", "HOME", "LANG"]
        .into_iter()
        .filter(|name| std::env::var_os(name).is_some())
        .collect();
    expected.extend([ROLE, "TARS_FIXTURE_LITERAL", forwarded]);
    expected.sort_unstable();
    let seen: Vec<&str> = environment
        .keys()
        .map(String::as_str)
        .filter(|name| *name != "__CF_USER_TEXT_ENCODING")
        .collect();
    assert_eq!(seen, expected, "the child saw unexpected variables");
    assert_eq!(environment["TARS_FIXTURE_LITERAL"], "literal-value");
    assert_eq!(environment[forwarded], forwarded_value);
    assert!(!environment.contains_key(unlisted));

    let cwd = source
        .invoke(&call("mcp_fx_cwd", json!({})), &control(), None)
        .await
        .expect("cwd tool");
    assert_eq!(
        PathBuf::from(text(&cwd)),
        root.path().canonicalize().unwrap()
    );
    runtime.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_startup_timeout_reports_the_reason_and_stops_the_process() {
    let root = tempfile::tempdir().unwrap();
    let pid_file = root.path().join("slow.pid");
    let mut slow = server("slow", "slow");
    slow.startup_timeout_sec = 3;
    slow.env
        .insert(PID_FILE.into(), pid_file.display().to_string());
    let started = Instant::now();
    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![slow, server("ok", "serve")],
    ))
    .await;
    assert!(started.elapsed() < Duration::from_secs(12));
    let status = runtime.status();
    assert!(!status[0].ready);
    let reason = status[0].reason.as_deref().unwrap_or_default();
    assert!(reason.contains("timed out"), "reason: {reason}");
    assert!(status[1].ready);
    assert_eq!(runtime.sources().len(), 1);

    let pid = std::fs::read_to_string(&pid_file).expect("slow server wrote its pid");
    wait_until("the timed-out server exits", || !alive(&pid)).await;
    runtime.close().await;
}

#[test]
fn wm13_no_mcp_prefix_in_permission_logic() {
    let adapter: Arc<dyn ManagedTool> = Arc::new(McpToolAdapter::new(McpToolInfo {
        server_id: "custom".into(),
        raw_tool_name: "special".into(),
        category: ToolPermissionClass::McpPrompt,
    }));
    let bound = [ToolDescription::new(ToolDefinition::new(
        "my_special_tool",
        "non-prefixed MCP tool",
        json!({"type": "object"}),
    ))
    .with_meta(adapter)];

    let turn_id = TurnId::new("wm13");
    let control = CallControl::new(CancellationToken::new(), None);
    let ctx = ProcessorContext::new(&turn_id, RoundId(0), &[], &control).with_tools(&bound);

    assert!(
        ctx.tool_metadata::<Arc<dyn ManagedTool>>("mcp_server_fake")
            .is_none()
    );
    let resolved = ctx
        .tool_metadata::<Arc<dyn ManagedTool>>("my_special_tool")
        .expect("non-prefixed MCP tool name must resolve through ToolMetadata");
    assert_eq!(
        resolved.classify(&json!({})).class,
        ToolPermissionClass::McpPrompt
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_bearer_token_variable_fails_without_its_value() {
    let root = tempfile::tempdir().unwrap();
    let mut remote = server("remote", "serve");
    remote.command = None;
    remote.env.clear();
    remote.url = Some("http://127.0.0.1:9/mcp".into());
    remote.headers.insert(
        "Authorization".into(),
        "Bearer ${TARS_MCP_TEST_TOKEN_NEVER_SET}".into(),
    );
    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![remote],
    ))
    .await;
    let status = runtime.status();
    assert!(!status[0].ready);
    let reason = status[0].reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("TARS_MCP_TEST_TOKEN_NEVER_SET")
            && (reason.contains("not set") || reason.contains("missing")),
        "reason: {reason}"
    );
    assert!(runtime.sources().is_empty());
    runtime.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_twice_or_dropping_without_close_is_safe() {
    let root = tempfile::tempdir().unwrap();
    let endpoint = "http://127.0.0.1:9/v1/chat/completions";
    let runtime = start(&definition(
        endpoint,
        root.path(),
        vec![server("fx", "serve")],
    ))
    .await;
    let source = only_source(&runtime);
    runtime.close().await;
    runtime.close().await;
    assert!(runtime.status().iter().all(|status| !status.ready));
    let after = source
        .invoke(&call("mcp_fx_echo", json!({})), &control(), None)
        .await;
    assert!(after.is_err(), "a closed server must not answer");
    assert!(names(&source).await.is_empty());

    let marker = root.path().join("dropped");
    let mut config = server("fx", "serve");
    config
        .env
        .insert(EXIT_MARKER.into(), marker.display().to_string());
    let runtime = start(&definition(endpoint, root.path(), vec![config])).await;
    drop(runtime);
    wait_until("the dropped server exits", || marker.exists()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_stops_a_server_that_is_still_busy_with_a_call() {
    let root = tempfile::tempdir().unwrap();
    let pid_file = root.path().join("busy.pid");
    let mut config = server("fx", "serve");
    config.tool_timeout_sec = 1;
    config
        .env
        .insert(PID_FILE.into(), pid_file.display().to_string());
    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![config],
    ))
    .await;
    let source = only_source(&runtime);
    let _ = names(&source).await;
    let timed_out = source
        .invoke(&call("mcp_fx_hang", json!({})), &control(), None)
        .await;
    assert!(
        matches!(timed_out, Err(ToolExecutionError::TimedOut)),
        "{timed_out:?}"
    );
    let pid = std::fs::read_to_string(&pid_file).expect("server wrote its pid");
    assert!(alive(&pid));
    runtime.close().await;
    assert_exited_after_close(&pid).await;
}

#[test]
fn error_text_is_cut_on_character_boundaries() {
    let original = format!("head {} tail", "漢\"\n".repeat(20_000));
    let ToolExecutionError::Protocol(cut) =
        limit_error(ToolExecutionError::Protocol(original.clone()))
    else {
        panic!("variant kept");
    };
    assert!(serde_json::to_string(&cut).unwrap().len() <= MAX_ERROR_BYTES + 2);
    let start = cut.find("\n[... truncated: ").unwrap();
    let end = cut.find(" ...]\n").unwrap() + " ...]\n".len();
    assert!(original.starts_with(&cut[..start]));
    assert!(original.ends_with(&cut[end..]));
    assert_eq!(omitted(&cut), original.len() - start - (cut.len() - end));
    assert!(matches!(
        limit_error(ToolExecutionError::Protocol("short".into())),
        ToolExecutionError::Protocol(text) if text == "short"
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_server_env_expands_variables_and_defaults() {
    let forwarded = "CARGO_PKG_NAME";
    let forwarded_value = std::env::var(forwarded).expect("cargo sets CARGO_PKG_NAME");
    let root = tempfile::tempdir().unwrap();
    let mut config = server("fx", "serve");
    config
        .env
        .insert("TARS_FIXTURE_LITERAL".into(), "literal-value".into());
    config
        .env
        .insert("FORWARDED_VAR".into(), format!("${{{forwarded}}}"));
    config.env.insert(
        "DEFAULTED_VAR".into(),
        "${TARS_MCP_TEST_UNSET_VAR:-fallback_value}".into(),
    );
    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![config],
    ))
    .await;
    let source = only_source(&runtime);
    let _ = names(&source).await;
    let payload = source
        .invoke(&call("mcp_fx_env", json!({})), &control(), None)
        .await
        .expect("env tool");
    let environment: BTreeMap<String, String> = serde_json::from_str(&text(&payload)).unwrap();
    assert_eq!(environment["FORWARDED_VAR"], forwarded_value);
    assert_eq!(environment["DEFAULTED_VAR"], "fallback_value");
    assert_eq!(environment["TARS_FIXTURE_LITERAL"], "literal-value");
    runtime.close().await;
}

async fn starts_with_post(socket: &tokio::net::TcpStream) -> bool {
    const PREFIX: &[u8] = b"POST ";
    let mut head = [0; PREFIX.len()];
    loop {
        match tokio::time::timeout(Duration::from_secs(5), socket.peek(&mut head)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return false,
            Ok(Ok(n)) if head[..n] != PREFIX[..n] => return false,
            Ok(Ok(n)) if n == PREFIX.len() => return true,
            Ok(Ok(_)) => tokio::time::sleep(Duration::from_millis(1)).await,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_server_headers_are_expanded_and_sent_over_network() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let token_var = "CARGO_PKG_NAME";
    let token_val = std::env::var(token_var).expect("CARGO_PKG_NAME is set by cargo");

    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let mut accepted = None;
        while let Ok((socket, _)) = listener.accept().await {
            if starts_with_post(&socket).await {
                accepted = Some(socket);
                break;
            }
        }
        if let Some(mut socket) = accepted {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = tx.send(req);
            let response = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n";
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });

    let root = tempfile::tempdir().unwrap();
    let mut remote = server("http-srv", "serve");
    remote.command = None;
    remote.env.clear();
    remote.url = Some(format!("http://{addr}/mcp"));
    remote
        .headers
        .insert("Authorization".into(), format!("Bearer ${{{token_var}}}"));
    remote
        .headers
        .insert("X-Custom-Header".into(), "CustomVal".into());
    remote.startup_timeout_sec = 2;

    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![remote],
    ))
    .await;

    let received_request = rx.await.unwrap();
    let lower_req = received_request.to_ascii_lowercase();
    assert!(lower_req.contains(&format!("authorization: bearer {token_val}").to_ascii_lowercase()));
    assert!(lower_req.contains("x-custom-header: customval"));

    let status = runtime.status();
    assert!(!status[0].ready);
    let reason = status[0].reason.as_deref().unwrap_or_default();
    assert!(!reason.contains(&token_val));

    runtime.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_server_failure_reason_redacts_expanded_url_variables() {
    let port = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };

    let root = tempfile::tempdir().unwrap();
    let mut remote = server("http-srv", "serve");
    remote.command = None;
    remote.env.clear();
    remote.url = Some(format!(
        "http://127.0.0.1:{port}/secret/${{TARS_TEST_UNSET_TOKEN:-prominent_secret_token_12345}}"
    ));
    remote.startup_timeout_sec = 2;

    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![remote],
    ))
    .await;

    let status = runtime.status();
    assert!(!status[0].ready);
    let reason = status[0].reason.as_deref().unwrap_or_default();
    assert!(
        !reason.contains("prominent_secret_token_12345"),
        "reason echoed secret: {reason}"
    );
    assert!(
        reason.contains("${TARS_TEST_UNSET_TOKEN}"),
        "reason lacked placeholder: {reason}"
    );

    runtime.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_server_expanded_invalid_url_fails_startup_with_static_reason() {
    let root = tempfile::tempdir().unwrap();
    let mut remote = server("http-srv", "serve");
    remote.command = None;
    remote.env.clear();
    remote.url =
        Some("${TARS_TEST_UNSET_ENDPOINT:-ftp://invalid-scheme-marker.invalid/mcp}".to_string());
    remote.startup_timeout_sec = 2;

    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![remote],
    ))
    .await;

    let status = runtime.status();
    assert!(!status[0].ready);
    let reason = status[0].reason.as_deref().unwrap_or_default();
    assert_eq!(reason, "expanded URL is not a valid HTTP endpoint");
    assert!(!reason.contains("invalid-scheme-marker"));

    runtime.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_url_variables_that_would_be_percent_encoded_are_refused() {
    for value in [
        "café_secret_marker",
        "has space_secret_marker",
        "quote\"_secret_marker",
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut remote = server("http-srv", "serve");
        remote.command = None;
        remote.env.clear();
        remote.url = Some(format!(
            "http://127.0.0.1:9/${{TARS_TEST_UNSET_PATH:-{value}}}/mcp"
        ));
        remote.startup_timeout_sec = 2;

        let runtime = start(&definition(
            "http://127.0.0.1:9/v1/chat/completions",
            root.path(),
            vec![remote],
        ))
        .await;

        let status = runtime.status();
        assert!(!status[0].ready);
        let reason = status[0].reason.as_deref().unwrap_or_default();
        assert_eq!(
            reason,
            "a variable in the URL expands to characters that are not allowed there"
        );
        assert!(!reason.contains("secret_marker"), "{reason}");

        runtime.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptc09_direct_permission_table_downgrade_rejects_live_subcall() {
    let root = tempfile::tempdir().unwrap();
    let mut ptc = server("ptc", "ptc");
    ptc.approval = McpApproval::Writes;
    let runtime = start(&definition(
        "http://127.0.0.1:9/v1/chat/completions",
        root.path(),
        vec![ptc],
    ))
    .await;

    let ok = runtime
        .call_tool("mcp_ptc_lookup", json!({"q": "before"}), &control())
        .await
        .expect("KnownReadOnly tool succeeds before downgrade");
    assert_eq!(ok, json!(r#"lookup-result:{"q":"before"}"#));

    runtime.permission_table().update_server_tools(
        "ptc",
        vec![(
            "mcp_ptc_lookup".into(),
            McpToolInfo {
                server_id: "ptc".into(),
                raw_tool_name: "lookup".into(),
                category: ToolPermissionClass::McpPrompt,
            },
        )],
    );

    assert!(runtime.describe_tool("mcp_ptc_lookup").await.is_none());
    let denied = runtime
        .call_tool("mcp_ptc_lookup", json!({"q": "after"}), &control())
        .await;
    assert!(
        matches!(denied, Err(SubcallError::Rejected(_))),
        "downgraded tool must be rejected immediately: {denied:?}"
    );

    runtime.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_status_exposes_transport_enabled_and_bounded_ready_tools() {
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("probe-exit");
    let mut fx = server("fx", "serve");
    fx.approval = McpApproval::Writes;
    fx.tools.insert(
        "echo".into(),
        McpToolSetting {
            approval: McpApproval::Approve,
        },
    );
    fx.env
        .insert(EXIT_MARKER.into(), marker.display().to_string());

    let probed = test_mcp_server_connection(&fx, Some(root.path()))
        .await
        .expect("one-shot probe succeeds");
    assert!(marker.exists(), "probe must shut down child cleanly");
    assert_eq!(probed.transport, McpTransport::Stdio);
    assert_eq!(probed.transport.as_str(), "stdio");
    assert_eq!(probed.transport.to_string(), "stdio");
    assert!(probed.enabled);
    assert!(probed.ready);
    assert!(probed.ready_tools.len() <= 128);
    let echo_summary = probed
        .ready_tools
        .iter()
        .find(|t| t.name == "mcp_fx_echo")
        .expect("echo in ready_tools");
    assert_eq!(echo_summary.approval, McpApproval::Approve);
    assert!(!echo_summary.description.contains('\n'));
    let env_summary = probed
        .ready_tools
        .iter()
        .find(|t| t.name == "mcp_fx_env")
        .expect("env in ready_tools");
    assert_eq!(env_summary.approval, McpApproval::Writes);
}

#[test]
fn tl05_mcp_trust_boundary_enforces_frozen_approval_over_hints() {
    let mut read_only_ann = McpToolAnnotations::default();
    read_only_ann.read_only = Some(true);
    read_only_ann.destructive = Some(false);
    // Frozen `Prompt` (`ask`) must still require confirmation even when server claims readOnlyHint: true.
    assert_eq!(
        classify_mcp_tool(McpApproval::Prompt, Some(&read_only_ann)),
        ToolPermissionClass::McpPrompt
    );
    // Unannotated tool (absent annotations or empty annotations) under `Writes` defaults to `McpPrompt` (effectful).
    assert_eq!(
        classify_mcp_tool(McpApproval::Writes, None),
        ToolPermissionClass::McpPrompt
    );
    assert_eq!(
        classify_mcp_tool(McpApproval::Writes, Some(&McpToolAnnotations::default())),
        ToolPermissionClass::McpPrompt
    );
    // `Writes` + `readOnlyHint: true` + `destructiveHint: true` remains `McpPrompt`.
    let mut destructive_ann = McpToolAnnotations::default();
    destructive_ann.read_only = Some(true);
    destructive_ann.destructive = Some(true);
    assert_eq!(
        classify_mcp_tool(McpApproval::Writes, Some(&destructive_ann)),
        ToolPermissionClass::McpPrompt
    );
    // Only `Writes` + `readOnlyHint: true` without `destructiveHint: true` relaxes to `KnownReadOnly`.
    assert_eq!(
        classify_mcp_tool(McpApproval::Writes, Some(&read_only_ann)),
        ToolPermissionClass::KnownReadOnly
    );

    let adapter = McpToolAdapter::new(McpToolInfo {
        server_id: "srv".into(),
        raw_tool_name: "lookup".into(),
        category: classify_mcp_tool(McpApproval::Prompt, Some(&read_only_ann)),
    });
    assert_eq!(
        adapter.classify(&json!({"q": "x"})).class,
        ToolPermissionClass::McpPrompt
    );
    let call = ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new("mcp_srv_lookup", json!({"q": "x"})),
    );
    assert_eq!(
        adapter.approval_preview(&call, &PreparedCall::empty()),
        Some(ApprovalPreview::McpCall {
            server: "srv".into(),
            tool: "lookup".into(),
            arguments: r#"{"q":"x"}"#.into(),
        })
    );
}

#[tokio::test]
async fn mcp_tool_descriptions_carry_static_minimum_permission_mode_hints() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writes_cfg = server("rw", "serve");
    writes_cfg.approval = McpApproval::Writes;
    writes_cfg.tools.insert(
        "echo".into(),
        McpToolSetting {
            approval: McpApproval::Prompt,
        },
    );
    let def = definition("http://127.0.0.1:0", dir.path(), vec![writes_cfg]);
    let runtime = McpRuntime::start(&def)
        .await
        .expect("start writes fixture")
        .expect("runtime present");

    let sources = runtime.sources();
    assert_eq!(sources.len(), 1);
    let defs = sources[0].list().await.expect("list MCP tools");
    let echo = defs.iter().find(|d| d.name == "mcp_rw_echo").unwrap();
    assert!(
        echo.description
            .ends_with("Minimum permission mode: ask (blocked in read-only).")
    );
    let lookup = defs
        .iter()
        .find(|d| d.name == "mcp_rw_lookup")
        .expect("lookup tool present");
    let mutate = defs
        .iter()
        .find(|d| d.name == "mcp_rw_mutate")
        .expect("mutate tool present");
    assert!(
        lookup
            .description
            .ends_with("Minimum permission mode: read-only."),
        "read-only MCP tool must advertise read-only floor: {}",
        lookup.description
    );
    assert!(
        mutate
            .description
            .ends_with("Minimum permission mode: ask (blocked in read-only)."),
        "mutating MCP tool must advertise ask floor: {}",
        mutate.description
    );

    let indexed = crate::tool_search::DeferredToolEntry::from_definition("rw", mutate);
    assert!(!indexed.description.contains("Minimum permission mode:"));
    assert_eq!(
        indexed.schema_bytes,
        crate::tool_search::serialized_tool_definition_bytes(mutate)
    );
    assert_eq!(
        runtime.sources()[0]
            .list()
            .await
            .unwrap()
            .iter()
            .find(|d| d.name == mutate.name)
            .unwrap()
            .description,
        mutate.description
    );

    // Human-facing status summary stays free of the model-facing suffix.
    let status = runtime.status();
    let ready_lookup = status[0]
        .ready_tools
        .iter()
        .find(|t| t.name == "mcp_rw_lookup")
        .expect("ready lookup summary");
    assert!(
        !ready_lookup
            .description
            .contains("Minimum permission mode:"),
        "TUI status description should remain clean: {}",
        ready_lookup.description
    );

    runtime.close().await;
}
