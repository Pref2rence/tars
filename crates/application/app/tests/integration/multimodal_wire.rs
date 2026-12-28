//! End-to-end HTTP capture integration tests for multimodal images (`MM03`–`MM05`, `RF03`–`RF04`).

use crate::workspace_http::{Fixture, Reply};
use base64::Engine as _;
use causa::kernel::BlockContent;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tars_app::application::{ClosePolicy, PreparedCreate, SessionHost, text_input};
use tars_app::material::{load, load_with_media};
use tars_context::media::{MAX_IMAGE_BYTES, MediaError, prepare_image_from_path};
use tars_context::prelude::PreludeDefinition;
use tars_execution::session::{SubmitRequest, WorkState};
use tars_governance::PermissionMode;
use tars_kernel::definition::{
    CredentialRef, McpApproval, McpServerConfig, Provider, SessionDefinition, WorkspaceTool,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const PROTOCOLS: [(&str, Provider); 3] = [
    ("openai-chat", Provider::OpenAiChat),
    ("openai-responses", Provider::OpenAiResponses),
    ("anthropic", Provider::Anthropic),
];

struct McpHttpImageServer {
    url: String,
    stop: Arc<AtomicBool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl McpHttpImageServer {
    async fn start(image_b64: String) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/mcp");
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();

        let task = tokio::spawn(async move {
            loop {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let accept =
                    tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
                let Ok(Ok((mut socket, _))) = accept else {
                    continue;
                };
                let b64 = image_b64.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 16_384];
                    let header_end = loop {
                        let Ok(n) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let (method, content_length) = {
                        let headers = String::from_utf8_lossy(&buf[..header_end]);
                        let first_line = headers.lines().next().unwrap_or("");
                        let method = first_line
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .to_owned();
                        let content_length: usize = headers
                            .lines()
                            .find_map(|line| {
                                let (name, val) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| val.trim().parse().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        (method, content_length)
                    };
                    while buf.len() < header_end + content_length {
                        let Ok(n) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }

                    let resp = match method.as_str() {
                        "POST" => {
                            let req: Value = serde_json::from_slice(
                                &buf[header_end..header_end + content_length],
                            )
                            .unwrap();
                            let rpc_method = req["method"].as_str().unwrap_or("");
                            if let Some(id) = req
                                .get("id")
                                .cloned()
                                .filter(|_| !rpc_method.starts_with("notifications/"))
                            {
                                let result = match rpc_method {
                                    "initialize" => json!({
                                        "protocolVersion": "2025-03-26",
                                        "capabilities": { "tools": {} },
                                        "serverInfo": { "name": "mcp-image-fixture", "version": "1.0.0" }
                                    }),
                                    "tools/list" => json!({
                                        "tools": [{
                                            "name": "snap",
                                            "description": "Returns a PNG image",
                                            "inputSchema": { "type": "object" }
                                        }]
                                    }),
                                    "tools/call" => json!({
                                        "content": [
                                            { "type": "text", "text": "captured png" },
                                            { "type": "image", "data": b64, "mimeType": "image/png" }
                                        ],
                                        "isError": false
                                    }),
                                    _ => json!({}),
                                };
                                let payload =
                                    json!({ "jsonrpc": "2.0", "id": id, "result": result })
                                        .to_string();
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: mcp-wire-session\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                                    payload.len()
                                )
                            } else {
                                "HTTP/1.1 202 Accepted\r\nMcp-Session-Id: mcp-wire-session\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                            }
                        }
                        "DELETE" => {
                            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_owned()
                        }
                        _ => "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_owned(),
                    };
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        Self {
            url,
            stop,
            task: Some(task),
        }
    }
}

impl Drop for McpHttpImageServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn base_definition(provider: Provider, endpoint: &str) -> SessionDefinition {
    SessionDefinition {
        provider,
        model: "multimodal-wire-fixture".into(),
        endpoint: Some(endpoint.into()),
        credential: CredentialRef::Environment("PATH".into()),
        work_timeout_secs: Some(30),
        retained_work_capacity: 8,
        max_model_rounds: Some(4),
        max_tool_calls: Some(4),
        max_output_tokens: (provider == Provider::Anthropic).then_some(1024),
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
        permission_mode: Some(PermissionMode::FullAccess),
        command: None,
        mcp_servers: Vec::new(),
        context_window: None,
        auto_compact: false,
        compact_threshold: 70,
        prompt_cache: true,
        prelude: PreludeDefinition {
            agents_enabled: false,
            ..Default::default()
        },
        code_execution: None,
        tool_search: Default::default(),
    }
}

fn png_bytes(len: usize, seed: u8) -> Vec<u8> {
    assert!(len >= 8);
    let mut bytes = Vec::with_capacity(len);
    bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    for idx in 8..len {
        bytes.push(seed.wrapping_add((idx % 251) as u8));
    }
    bytes
}

fn jpeg_bytes(len: usize, seed: u8) -> Vec<u8> {
    assert!(len >= 12);
    let mut bytes = vec![seed; len];
    bytes[..11].copy_from_slice(b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00");
    bytes
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn decode_b64(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .expect("valid base64 image payload")
}

fn extract_user_image_bytes(provider: Provider, body: &Value) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    match provider {
        Provider::Anthropic => {
            for msg in body["messages"].as_array().unwrap() {
                if msg["role"] == "user"
                    && let Some(parts) = msg["content"].as_array()
                {
                    for part in parts {
                        if part["type"] == "image" {
                            let source = &part["source"];
                            assert_eq!(source["type"], "base64");
                            found.push((
                                source["media_type"].as_str().unwrap().to_owned(),
                                decode_b64(source["data"].as_str().unwrap()),
                            ));
                        }
                    }
                }
            }
        }
        Provider::OpenAiChat => {
            for msg in body["messages"].as_array().unwrap() {
                if msg["role"] == "user"
                    && let Some(parts) = msg["content"].as_array()
                {
                    for part in parts {
                        if part["type"] == "image_url" {
                            let url = part["image_url"]["url"].as_str().unwrap();
                            let (mime, b64) = url
                                .strip_prefix("data:")
                                .unwrap()
                                .split_once(";base64,")
                                .unwrap();
                            found.push((mime.to_owned(), decode_b64(b64)));
                        }
                    }
                }
            }
        }
        Provider::OpenAiResponses => {
            for item in body["input"].as_array().unwrap() {
                if item["role"] == "user"
                    && let Some(parts) = item["content"].as_array()
                {
                    for part in parts {
                        if part["type"] == "input_image" {
                            let url = part["image_url"].as_str().unwrap();
                            let (mime, b64) = url
                                .strip_prefix("data:")
                                .unwrap()
                                .split_once(";base64,")
                                .unwrap();
                            found.push((mime.to_owned(), decode_b64(b64)));
                        }
                    }
                }
            }
        }
    }
    found
}

fn extract_tool_result_image_bytes(provider: Provider, body: &Value) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    match provider {
        Provider::Anthropic => {
            for msg in body["messages"].as_array().unwrap() {
                if msg["role"] == "user" {
                    for part in msg["content"].as_array().into_iter().flatten() {
                        if part["type"] == "tool_result" {
                            for inner in part["content"].as_array().into_iter().flatten() {
                                if inner["type"] == "image" {
                                    let source = &inner["source"];
                                    assert_eq!(source["type"], "base64");
                                    found.push((
                                        source["media_type"].as_str().unwrap().to_owned(),
                                        decode_b64(source["data"].as_str().unwrap()),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        Provider::OpenAiChat => {
            for pair in body["messages"].as_array().unwrap().windows(2) {
                if pair[0]["role"] == "tool" && pair[1]["role"] == "user" {
                    for part in pair[1]["content"].as_array().into_iter().flatten() {
                        if part["type"] == "image_url" {
                            let url = part["image_url"]["url"].as_str().unwrap();
                            let (mime, b64) = url
                                .strip_prefix("data:")
                                .unwrap()
                                .split_once(";base64,")
                                .unwrap();
                            found.push((mime.to_owned(), decode_b64(b64)));
                        }
                    }
                }
            }
        }
        Provider::OpenAiResponses => {
            for item in body["input"].as_array().unwrap() {
                if item["type"] == "function_call_output" {
                    for inner in item["output"].as_array().into_iter().flatten() {
                        if inner["type"] == "input_image" {
                            let url = inner["image_url"].as_str().unwrap();
                            let (mime, b64) = url
                                .strip_prefix("data:")
                                .unwrap()
                                .split_once(";base64,")
                                .unwrap();
                            found.push((mime.to_owned(), decode_b64(b64)));
                        }
                    }
                }
            }
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mm03_three_protocol_user_image_exact_5mib_and_reopen() {
    assert_eq!(MAX_IMAGE_BYTES, 5_242_880);
    let temp = tempfile::tempdir().unwrap();
    let exact_5mib = png_bytes(MAX_IMAGE_BYTES, 0x3c);
    let img_path = write_file(temp.path(), "exact-5mib.png", &exact_5mib);
    let prepared = prepare_image_from_path(&img_path).unwrap();
    let expected_b64 = base64::engine::general_purpose::STANDARD.encode(&exact_5mib);

    for (name, provider) in PROTOCOLS {
        let store = temp.path().join(format!("store-{name}"));
        let host = SessionHost::new(Some(store));
        let fixture = Fixture::new(name, vec![Reply::Answer, Reply::Answer], None);
        fixture.release();

        let def = base_definition(provider, &fixture.endpoint);
        let session = host
            .create(PreparedCreate::prepare_persistent(def, None).unwrap())
            .await
            .unwrap();
        let session_id = session.target().conversation_id().clone();

        let work1 = session
            .submit_with_images(
                format!("turn1-{name}"),
                Some("Inspect exact 5 MiB image"),
                std::slice::from_ref(&prepared),
            )
            .unwrap()
            .work;
        let obs1 = session.wait(&work1, Duration::from_secs(15)).await.unwrap();
        assert!(
            matches!(obs1.state, WorkState::Finished(_)),
            "{name}: {obs1:?}"
        );
        session.wait_saved().await.unwrap();

        host.close(&session.target(), ClosePolicy::Save)
            .await
            .unwrap();
        let reopened = host.open(session_id).await.unwrap();
        assert!(
            reopened.media_vault().contains(&prepared.reference),
            "{name}"
        );

        let work2 = reopened
            .submit(SubmitRequest {
                request_key: format!("turn2-{name}"),
                blocks: vec![text_input("Follow-up after reopen")],
            })
            .unwrap()
            .work;
        let obs2 = reopened
            .wait(&work2, Duration::from_secs(15))
            .await
            .unwrap();
        assert!(
            matches!(obs2.state, WorkState::Finished(_)),
            "{name}: {obs2:?}"
        );
        reopened.wait_saved().await.unwrap();

        let bodies = fixture.bodies();
        assert_eq!(bodies.len(), 2, "{name}: expected 2 HTTP requests");
        for (turn_idx, body) in bodies.iter().enumerate() {
            let images = extract_user_image_bytes(provider, body);
            assert_eq!(images.len(), 1, "{name} turn {turn_idx}");
            assert_eq!(images[0].0, "image/png", "{name} turn {turn_idx}");
            assert_eq!(images[0].1, exact_5mib, "{name} turn {turn_idx}");
        }

        {
            let raws = fixture.raw_requests.lock().unwrap();
            assert!(
                std::str::from_utf8(&raws[0])
                    .unwrap()
                    .contains(&expected_b64)
            );
            assert!(
                std::str::from_utf8(&raws[1])
                    .unwrap()
                    .contains(&expected_b64)
            );
        }

        host.close(&reopened.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mm03_compaction_summary_gateway_omits_raw_image_bytes_and_preserves_history() {
    let temp = tempfile::tempdir().unwrap();
    let sample_png = png_bytes(256, 0x71);
    let img_path = write_file(temp.path(), "compact-pic.png", &sample_png);
    let prepared = prepare_image_from_path(&img_path).unwrap();
    let sample_b64 = base64::engine::general_purpose::STANDARD.encode(&sample_png);

    let (name, provider) = ("openai-chat", Provider::OpenAiChat);
    let host = SessionHost::new(Some(temp.path().join("compact-store")));
    let fixture = Fixture::new(
        name,
        vec![
            Reply::Answer,
            Reply::Answer,
            Reply::Summary("Brief: user shared compact-pic.png and discussed earlier notes."),
            Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let mut def = base_definition(provider, &fixture.endpoint);
    def.context_window = Some(12_000);
    let session = host
        .create(PreparedCreate::prepare_persistent(def, None).unwrap())
        .await
        .unwrap();
    let session_id = session.target().conversation_id().clone();

    let w1 = session
        .submit_with_images(
            "c-turn1",
            Some(&"earlier architecture notes ".repeat(80)),
            std::slice::from_ref(&prepared),
        )
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&w1, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_saved().await.unwrap();

    let w2 = session
        .submit(SubmitRequest {
            request_key: "c-turn2".into(),
            blocks: vec![text_input("keep this recent turn")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&w2, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_saved().await.unwrap();

    let outcome = session.compact().await.unwrap();
    assert!(outcome.estimate_after < outcome.estimate_before);

    let raw_summary = String::from_utf8(fixture.raw_requests.lock().unwrap()[2].clone()).unwrap();
    assert!(!raw_summary.contains(&sample_b64));
    let summary_json: Value = serde_json::from_str(&raw_summary).unwrap();
    assert!(extract_user_image_bytes(provider, &summary_json).is_empty());
    assert!(raw_summary.contains("compact-pic.png") || raw_summary.contains("image/png"));

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    let reopened = host.open(session_id).await.unwrap();
    assert!(!reopened.history().is_empty());
    assert!(reopened.media_vault().contains(&prepared.reference));

    let w3 = reopened
        .submit(SubmitRequest {
            request_key: "c-turn3".into(),
            blocks: vec![text_input("post-compaction turn")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        reopened
            .wait(&w3, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    reopened.wait_saved().await.unwrap();
    assert_eq!(fixture.request_count(), 4);
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mm04_mcp_tool_result_media_three_protocol_wire_payload() {
    let temp = tempfile::tempdir().unwrap();
    let mcp_png = png_bytes(128, 0x44);
    let mcp_b64 = base64::engine::general_purpose::STANDARD.encode(&mcp_png);
    let mcp_server = McpHttpImageServer::start(mcp_b64).await;

    for (name, provider) in PROTOCOLS {
        let store = temp.path().join(format!("mcp-store-{name}"));
        let host = SessionHost::new(Some(store));
        let fixture = Fixture::new(
            name,
            vec![
                Reply::Call("mcp_cam_snap".into(), json!({})),
                Reply::Answer,
                Reply::Answer,
            ],
            None,
        );
        fixture.release();

        let mut def = base_definition(provider, &fixture.endpoint);
        def.mcp_servers = vec![McpServerConfig {
            id: "cam".into(),
            command: None,
            args: Vec::new(),
            url: Some(mcp_server.url.clone()),
            env: Default::default(),
            headers: Default::default(),
            startup_timeout_sec: 10,
            tool_timeout_sec: 10,
            enabled_tools: None,
            disabled_tools: None,
            approval: McpApproval::Approve,
            tools: Default::default(),
            required: true,
            defer: None,
        }];

        let session = host
            .create(PreparedCreate::prepare_persistent(def, None).unwrap())
            .await
            .unwrap();
        let session_id = session.target().conversation_id().clone();

        let w1 = session
            .submit(SubmitRequest {
                request_key: format!("mcp-turn1-{name}"),
                blocks: vec![text_input("Call mcp_cam_snap and inspect image")],
            })
            .unwrap()
            .work;
        let obs1 = session.wait(&w1, Duration::from_secs(15)).await.unwrap();
        assert!(
            matches!(obs1.state, WorkState::Finished(_)),
            "{name}: {obs1:?}"
        );
        session.wait_saved().await.unwrap();

        let materials = session.read_materials().unwrap();
        let tool_media: Vec<_> = materials
            .context
            .blocks()
            .iter()
            .filter_map(|b| match b.content() {
                BlockContent::ToolResult(payload) => Some(&payload.media),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(tool_media.len(), 1, "{name}");
        assert_eq!(tool_media[0].media_type, "image/png", "{name}");
        assert!(tool_media[0].reference.starts_with("artifact:"), "{name}");

        let bodies = fixture.bodies();
        assert_eq!(bodies.len(), 2, "{name}");
        assert_eq!(
            extract_tool_result_image_bytes(provider, &bodies[1]),
            vec![("image/png".to_owned(), mcp_png.clone())],
            "{name}"
        );

        host.close(&session.target(), ClosePolicy::Save)
            .await
            .unwrap();
        let reopened = host.open(session_id).await.unwrap();
        let w2 = reopened
            .submit(SubmitRequest {
                request_key: format!("mcp-turn2-{name}"),
                blocks: vec![text_input("Summarize the captured MCP image")],
            })
            .unwrap()
            .work;
        assert!(matches!(
            reopened
                .wait(&w2, Duration::from_secs(15))
                .await
                .unwrap()
                .state,
            WorkState::Finished(_)
        ));
        reopened.wait_saved().await.unwrap();

        let bodies_after = fixture.bodies();
        assert_eq!(bodies_after.len(), 3, "{name}");
        assert_eq!(
            extract_tool_result_image_bytes(provider, &bodies_after[2]),
            vec![("image/png".to_owned(), mcp_png.clone())],
            "{name}"
        );
        host.close(&reopened.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mm05_fork_delete_sidecar_roundtrip_and_counterexamples() {
    let temp = tempfile::tempdir().unwrap();
    let store = temp.path().join("store");
    let host = SessionHost::new(Some(store.clone()));

    let png_a = png_bytes(96, 0x11);
    let jpg_b = jpeg_bytes(110, 0x22);
    let img_a = prepare_image_from_path(write_file(temp.path(), "a.png", &png_a)).unwrap();
    let img_b = prepare_image_from_path(write_file(temp.path(), "b.jpg", &jpg_b)).unwrap();

    assert!(matches!(
        prepare_image_from_path(write_file(
            temp.path(),
            "spoof.png",
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
        )),
        Err(MediaError::UnsupportedFormat)
    ));
    assert!(matches!(
        prepare_image_from_path(write_file(
            temp.path(),
            "too-big.png",
            &png_bytes(MAX_IMAGE_BYTES + 1, 0x55),
        )),
        Err(MediaError::FileTooLarge {
            size_bytes,
            max_bytes: MAX_IMAGE_BYTES
        }) if size_bytes == (MAX_IMAGE_BYTES + 1) as u64
    ));

    let fixture = Fixture::new("anthropic", vec![Reply::Answer, Reply::Answer], None);
    fixture.release();
    let def = base_definition(Provider::Anthropic, &fixture.endpoint);
    let source = host
        .create(PreparedCreate::prepare_persistent(def, None).unwrap())
        .await
        .unwrap();
    let source_id = source.target().conversation_id().clone();

    let w1 = source
        .submit_with_images("src-t1", None, std::slice::from_ref(&img_a))
        .unwrap()
        .work;
    assert!(matches!(
        source
            .wait(&w1, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    source.wait_saved().await.unwrap();
    assert!(source.title().is_none());

    let fork_id = host
        .fork(source_id.clone(), Some("Visual Fork".into()))
        .await
        .unwrap();
    host.close(&source.target(), ClosePolicy::Save)
        .await
        .unwrap();
    host.delete(source_id).await.unwrap();

    let forked = host.open(fork_id.clone()).await.unwrap();
    let w2 = forked
        .submit_with_images("fork-t2", Some("turn 2 jpg"), std::slice::from_ref(&img_b))
        .unwrap()
        .work;
    assert!(matches!(
        forked
            .wait(&w2, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    forked.wait_saved().await.unwrap();

    let bodies = fixture.bodies();
    assert_eq!(bodies.len(), 2);
    assert_eq!(
        extract_user_image_bytes(Provider::Anthropic, &bodies[1]),
        vec![
            ("image/png".to_owned(), png_a.clone()),
            ("image/jpeg".to_owned(), jpg_b.clone()),
        ]
    );
    host.close(&forked.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let export_path = temp.path().join("exported.json");
    let exported = host
        .export_session_materials(&fork_id, &export_path)
        .await
        .unwrap();
    assert_eq!(exported.media_count, 2);
    let media_dir = exported.media_dir.expect("sidecar .media dir");
    assert!(load(&export_path).is_err());

    let (_ctx, blobs) = load_with_media(&export_path).unwrap();
    assert_eq!(blobs.get(&img_a.reference).unwrap(), &png_a);
    assert_eq!(blobs.get(&img_b.reference).unwrap(), &jpg_b);

    let hex_a = img_a.reference.strip_prefix("media:sha256:").unwrap();
    let sidecar_a = media_dir.join(format!("{hex_a}.bin"));
    let mut tampered = fs::read(&sidecar_a).unwrap();
    *tampered.last_mut().unwrap() ^= 0xFF;
    fs::write(&sidecar_a, &tampered).unwrap();
    assert!(load_with_media(&export_path).is_err());

    let count_before_tamper = fixture.request_count();
    let db = rusqlite::Connection::open(store.join("tars.db")).unwrap();
    let mut tampered_db_blob = png_a;
    *tampered_db_blob.last_mut().unwrap() ^= 0xFF;
    db.execute(
        "UPDATE artifacts SET content = ?3 WHERE session_id = ?1 AND agent_id = ?1 AND artifact_id = ?2",
        rusqlite::params![fork_id.as_str(), &img_a.reference, &tampered_db_blob],
    )
    .unwrap();
    assert!(host.open(fork_id.clone()).await.is_err());
    assert_eq!(fixture.request_count(), count_before_tamper);

    db.execute(
        "DELETE FROM artifacts WHERE session_id = ?1 AND agent_id = ?1 AND artifact_id = ?2",
        rusqlite::params![fork_id.as_str(), &img_a.reference],
    )
    .unwrap();
    assert!(host.open(fork_id).await.is_err());
    assert_eq!(fixture.request_count(), count_before_tamper);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rf03_read_file_image_transient_reopen_fork_and_export() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("workspace")).unwrap();
    let workspace_dir = temp.path().join("workspace").canonicalize().unwrap();
    let png_bytes_data = png_bytes(256, 0x33);
    write_file(&workspace_dir, "diagram.png", &png_bytes_data);
    let (name, provider) = ("openai-chat", Provider::OpenAiChat);

    // 1. Transient session (`tars run` path without persistent SQLite store).
    let host = SessionHost::new(None);
    let fixture = Fixture::new(
        name,
        vec![
            Reply::Call("read_file".into(), json!({ "path": "diagram.png" })),
            Reply::Answer,
        ],
        None,
    );
    fixture.release();
    let mut def = base_definition(provider, &fixture.endpoint);
    def.workspace_root = Some(workspace_dir.clone());
    def.tools = vec![WorkspaceTool::ReadFile];
    let session = host
        .create(PreparedCreate::prepare_transient(def, None).unwrap())
        .await
        .unwrap();
    let work = session
        .submit(SubmitRequest {
            request_key: "rf03-tr".into(),
            blocks: vec![text_input("inspect diagram.png")],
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
    assert_eq!(
        extract_tool_result_image_bytes(provider, &fixture.bodies()[1]),
        vec![("image/png".to_owned(), png_bytes_data.clone())]
    );
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    // 2. Persistent session + reopen + fork + sidecar export.
    let host = SessionHost::new(Some(temp.path().join("rf03-store")));
    let fixture = Fixture::new(
        name,
        vec![
            Reply::Call("read_file".into(), json!({ "path": "diagram.png" })),
            Reply::Answer,
            Reply::Answer,
            Reply::Answer,
        ],
        None,
    );
    fixture.release();
    let mut def = base_definition(provider, &fixture.endpoint);
    def.workspace_root = Some(workspace_dir);
    def.tools = vec![WorkspaceTool::ReadFile];
    let session = host
        .create(PreparedCreate::prepare_persistent(def, None).unwrap())
        .await
        .unwrap();
    let session_id = session.target().conversation_id().clone();
    let w1 = session
        .submit(SubmitRequest {
            request_key: "rf03-p1".into(),
            blocks: vec![text_input("inspect diagram.png")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&w1, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_saved().await.unwrap();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let reopened = host.open(session_id.clone()).await.unwrap();
    let w2 = reopened
        .submit(SubmitRequest {
            request_key: "rf03-p2".into(),
            blocks: vec![text_input("follow-up question")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        reopened
            .wait(&w2, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    reopened.wait_saved().await.unwrap();

    let fork_id = host
        .fork(session_id.clone(), Some("rf03-fork".into()))
        .await
        .unwrap();
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
    host.delete(session_id).await.unwrap();

    let forked = host.open(fork_id.clone()).await.unwrap();
    let w3 = forked
        .submit(SubmitRequest {
            request_key: "rf03-p3".into(),
            blocks: vec![text_input("fork follow-up")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        forked
            .wait(&w3, Duration::from_secs(15))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    forked.wait_saved().await.unwrap();

    let bodies = fixture.bodies();
    assert_eq!(bodies.len(), 4);
    for body in bodies.iter().skip(1) {
        assert_eq!(
            extract_tool_result_image_bytes(provider, body),
            vec![("image/png".to_owned(), png_bytes_data.clone())]
        );
    }

    host.close(&forked.target(), ClosePolicy::Save)
        .await
        .unwrap();
    let export_path = temp.path().join("rf03-export.json");
    let exported = host
        .export_session_materials(&fork_id, &export_path)
        .await
        .unwrap();
    assert_eq!(exported.media_count, 1);
    let (_ctx, blobs) = load_with_media(&export_path).unwrap();
    assert_eq!(blobs.values().next().unwrap(), &png_bytes_data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rf04_child_agent_read_file_image_end_to_end_and_reopen_persistence() {
    use tars_kernel::definition::ModelSwitchTarget;
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("workspace")).unwrap();
    let workspace_dir = temp.path().join("workspace").canonicalize().unwrap();
    let chart_png = png_bytes(192, 0x5c);
    write_file(&workspace_dir, "chart.png", &chart_png);

    let (name, provider) = ("openai-chat", Provider::OpenAiChat);
    let store = temp.path().join("rf04-store");
    let child_fixture = Fixture::new(
        name,
        vec![
            Reply::Call("read_file".into(), json!({ "path": "chart.png" })),
            Reply::Answer,
            Reply::Answer,
        ],
        None,
    );
    child_fixture.release();
    let fixture = Fixture::new(
        name,
        vec![
            Reply::Call(
                "spawn_agent".into(),
                json!({
                    "agent": "general",
                    "prompt": "read chart.png and describe it",
                    "model": { "profile": "child-prof" }
                }),
            ),
            Reply::Answer,
            Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let mut profiles = std::collections::BTreeMap::new();
    profiles.insert(
        "child-prof".to_owned(),
        tars_catalog::agents::ModelProfile {
            name: "child-prof".to_owned(),
            provider,
            model: "mock-model".to_owned(),
            models: Vec::new(),
            model_limits: Default::default(),
            endpoint: Some(child_fixture.endpoint.clone()),
            credential: CredentialRef::Environment("PATH".to_owned()),
            max_output_tokens: None,
            reasoning_effort: None,
            temperature: None,
            extra_body: Default::default(),
            extra_tools: Default::default(),
            web_search: None,
            context_window: None,
            max_model_attempts: None,
            render_options: Default::default(),
        },
    );
    let host = SessionHost::new(Some(store.clone())).with_model_profiles(profiles);

    let mut def = base_definition(provider, &fixture.endpoint);
    def.workspace_root = Some(workspace_dir);
    def.tools = vec![WorkspaceTool::ReadFile];
    def.prelude.agents_enabled = true;

    let session = host
        .create(PreparedCreate::prepare_persistent(def, None).unwrap())
        .await
        .unwrap();
    let session_id = session.target().conversation_id().clone();
    let w1 = session
        .submit(SubmitRequest {
            request_key: "rf04-p1".into(),
            blocks: vec![text_input("delegate inspecting chart.png")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&w1, Duration::from_secs(20))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_settled_after(&w1).await.unwrap();
    session.wait_saved().await.unwrap();

    let child_id = session
        .list_agents()
        .into_iter()
        .find(|a| a.agent_id != session_id.as_str())
        .expect("child agent registered")
        .agent_id;
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let reopen_fixture = Fixture::new(
        name,
        vec![
            Reply::Call(
                "message_agent".into(),
                json!({
                    "agent_id": child_id,
                    "prompt": "confirm chart.png is still visible",
                    "timeout_secs": 15,
                    "max_rounds": 2,
                }),
            ),
            Reply::Answer,
            Reply::Answer,
        ],
        None,
    );
    reopen_fixture.release();
    let reopened = host.open(session_id.clone()).await.unwrap();
    let mut switched_def = reopened.definition();
    switched_def.endpoint = Some(reopen_fixture.endpoint.clone());
    reopened
        .switch_model(ModelSwitchTarget::from_definition(None, &switched_def))
        .unwrap();
    reopened.wait_saved().await.unwrap();

    let w2 = reopened
        .submit(SubmitRequest {
            request_key: "rf04-p2".into(),
            blocks: vec![text_input("ask child to confirm chart.png")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        reopened
            .wait(&w2, Duration::from_secs(20))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    reopened.wait_settled_after(&w2).await.unwrap();
    reopened.wait_saved().await.unwrap();

    let child_bodies = child_fixture.bodies();
    assert_eq!(child_bodies.len(), 3);
    for idx in [1, 2] {
        assert_eq!(
            extract_tool_result_image_bytes(provider, &child_bodies[idx]),
            vec![("image/png".to_owned(), chart_png.clone())]
        );
    }
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let db = rusqlite::Connection::open(store.join("tars.db")).unwrap();
    let deleted = db
        .execute(
            "DELETE FROM artifacts WHERE session_id = ?1 AND agent_id = ?2",
            rusqlite::params![session_id.as_str(), &child_id],
        )
        .unwrap();
    assert_eq!(deleted, 1);
    assert!(host.open(session_id).await.is_err());
}
