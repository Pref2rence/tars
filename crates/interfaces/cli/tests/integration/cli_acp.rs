//! Raw newline JSON-RPC against the real executable and local scripted provider.
use crate::tools::{self, Fixture};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const PROVIDER: &str = "openai-chat";

struct Editor {
    child: Child,
    frames: mpsc::Receiver<String>,
    temp: Arc<tempfile::TempDir>,
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Editor {
    fn start(fixture: &Fixture) -> Self {
        Self::configured(
            fixture,
            if cfg!(unix) {
                "read_file,write_file"
            } else {
                ""
            },
            "1",
        )
    }
    fn configured(fixture: &Fixture, tools: &str, attempts: &str) -> Self {
        Self::launch(fixture, tools, attempts, &[])
    }
    fn launch(fixture: &Fixture, tools: &str, attempts: &str, flags: &[&str]) -> Self {
        Self::in_store(
            fixture,
            tools,
            attempts,
            flags,
            Arc::new(tempfile::tempdir().unwrap()),
        )
    }
    fn in_store(
        fixture: &Fixture,
        tools: &str,
        attempts: &str,
        flags: &[&str],
        temp: Arc<tempfile::TempDir>,
    ) -> Self {
        Self::connect(fixture, tools, attempts, flags, temp, json!({}))
    }
    fn with_elicitation(fixture: &Fixture, elicitation: Value) -> Self {
        Self::connect(
            fixture,
            "",
            "1",
            &[],
            Arc::new(tempfile::tempdir().unwrap()),
            json!({"elicitation":elicitation}),
        )
    }
    fn connect(
        fixture: &Fixture,
        tools: &str,
        attempts: &str,
        flags: &[&str],
        temp: Arc<tempfile::TempDir>,
        capabilities: Value,
    ) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tars"));
        command.arg("acp");
        if !flags.contains(&"--config") {
            command.arg("--no-config");
        }
        let mut child = command
            .arg("--store")
            .env_remove("TARS_ACP_NONEXISTENT")
            .arg(temp.path().join("data"))
            .args([
                "--tools",
                tools,
                "--max-model-attempts",
                attempts,
                "--provider",
                PROVIDER,
                "--model",
                "test",
                "--api-key-env",
                "TEST_ACP_KEY",
                "--endpoint",
                &fixture.endpoint,
            ])
            .args(flags)
            .stderr(std::fs::File::create(temp.path().join("stderr")).unwrap())
            .env("TEST_ACP_KEY", "test-only")
            .env("TARS_HOME", temp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, frames) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut editor = Self {
            child,
            frames,
            temp,
        };
        editor.send(json!({"id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":capabilities}}));
        let hello = editor.read();
        assert_eq!(hello["result"]["protocolVersion"], 1, "{hello}");
        assert_eq!(hello["result"]["agentCapabilities"]["loadSession"], true);
        let mcp = &hello["result"]["agentCapabilities"]["mcpCapabilities"];
        assert_eq!(
            mcp["http"] == true,
            flags.contains(&"--allow-client-http-mcp")
        );
        assert_ne!(mcp["sse"], true);
        editor
    }
    fn send(&mut self, mut frame: Value) {
        frame["jsonrpc"] = "2.0".into();
        writeln!(self.child.stdin.as_mut().unwrap(), "{frame}").unwrap();
    }
    fn read(&self) -> Value {
        let line = self.frames.recv_timeout(Duration::from_secs(10)).unwrap();
        let frame: Value =
            serde_json::from_str(&line).unwrap_or_else(|_| panic!("unexpected stdout {line}"));
        assert_eq!(frame["jsonrpc"], "2.0");
        frame
    }
    fn load(&mut self, sid: &Value) -> Vec<Value> {
        self.send(json!({"id":51,"method":"session/load","params":{"sessionId":sid,"cwd":self.temp.path(),"mcpServers":[]}}));
        let mut updates = Vec::new();
        loop {
            let frame = self.read();
            if frame["id"] == 51 {
                assert!(frame["result"]["configOptions"].is_array(), "{frame}");
                return updates;
            }
            assert_eq!(frame["method"], "session/update", "{frame}");
            assert_eq!(&frame["params"]["sessionId"], sid);
            updates.push(frame["params"]["update"].clone());
        }
    }
    fn new_session(&mut self) -> Value {
        self.send(json!({"id":2,"method":"session/new","params":{"cwd":self.temp.path(),"mcpServers":[]}}));
        let frame = self.read();
        assert_eq!(frame["result"]["modes"]["currentModeId"], "ask", "{frame}");
        assert_eq!(frame["result"]["configOptions"][0]["currentValue"], "ask");
        frame["result"]["sessionId"].clone()
    }
    fn prompt(&mut self, id: i32, sid: &Value) {
        self.send(json!({"id":id,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"go"}]}}));
    }
    #[cfg(unix)]
    fn permission(&self) -> Value {
        let mut declared = Value::Null;
        loop {
            let frame = self.read();
            match frame["method"].as_str() {
                Some("session/update") => {
                    if frame["params"]["update"]["sessionUpdate"] == "tool_call" {
                        declared = frame["params"]["update"]["toolCallId"].clone()
                    }
                }
                Some("session/request_permission") => {
                    assert!(declared.is_string());
                    assert_eq!(frame["params"]["toolCall"]["toolCallId"], declared);
                    assert_eq!(frame["params"]["toolCall"]["kind"], "edit");
                    assert!(matches!(
                        frame["params"]["toolCall"]["title"].as_str(),
                        Some("Create out.txt" | "Update out.txt")
                    ));
                    assert_eq!(
                        frame["params"]["options"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|o| o["kind"].as_str().unwrap())
                            .collect::<Vec<_>>(),
                        ["allow_once", "reject_once"]
                    );
                    assert!(
                        frame["params"]["toolCall"]["locations"][0]["path"]
                            .as_str()
                            .unwrap()
                            .ends_with("out.txt")
                    );
                    return frame["id"].clone();
                }
                _ => panic!("{frame}"),
            }
        }
    }
    fn finish(&self, id: i32, stop: &str) -> Vec<Value> {
        let mut updates = Vec::new();
        loop {
            let frame = self.read();
            if frame["id"] == id {
                assert_eq!(frame["result"]["stopReason"], stop, "{frame}");
                return updates;
            }
            if frame["method"] == "session/update" {
                updates.push(frame["params"]["update"].clone())
            } else {
                assert_eq!(frame["method"], "$/cancel_request", "{frame}")
            }
        }
    }
    fn close(&mut self) {
        drop(self.child.stdin.take());
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(unix)]
fn write() -> String {
    tools::tool(
        PROVIDER,
        "write_file",
        json!({"path":"out.txt","content":"accepted"}),
        "call_1",
    )
}

#[test]
fn handshake_scope_modes_and_persistent_prompt() {
    let f = Fixture::with_responses(PROVIDER, vec![tools::answer_with_text(PROVIDER, "hello")]);
    let mut e = Editor::start(&f);
    for params in [
        json!({"cwd":".","mcpServers":[]}),
        json!({"cwd":e.temp.path(),"mcpServers":[{"name":"bad","command":"never","args":[],"env":[]}]}),
    ] {
        e.send(json!({"id":3,"method":"session/new","params":params}));
        assert_eq!(e.read()["error"]["code"], -32602);
    }
    let sid = e.new_session();
    assert_ne!(e.new_session(), sid);
    for (method, params) in [
        (
            "session/prompt",
            json!({"sessionId":"unknown","prompt":[{"type":"text","text":"go"}]}),
        ),
        (
            "session/set_mode",
            json!({"sessionId":"unknown","modeId":"ask"}),
        ),
        (
            "session/set_config_option",
            json!({"sessionId":"unknown","configId":"mode","value":"ask"}),
        ),
    ] {
        e.send(json!({"id":9,"method":method,"params":params}));
        let frame = e.read();
        assert_eq!(frame["error"]["code"], -32002, "{frame}");
        assert_eq!(frame["error"]["data"]["sessionId"], "unknown");
    }
    e.send(
        json!({"id":10,"method":"session/set_mode","params":{"sessionId":sid,"modeId":"invalid"}}),
    );
    assert_eq!(e.read()["error"]["code"], -32602);
    for (method, params) in [
        (
            "session/set_mode",
            json!({"sessionId":sid,"modeId":"read-only"}),
        ),
        (
            "session/set_config_option",
            json!({"sessionId":sid,"configId":"mode","value":"ask"}),
        ),
    ] {
        e.send(json!({"id":4,"method":method,"params":params}));
        assert_eq!(
            e.read()["params"]["update"]["sessionUpdate"],
            "current_mode_update"
        );
        assert_eq!(
            e.read()["params"]["update"]["sessionUpdate"],
            "config_option_update"
        );
        assert_eq!(e.read()["id"], 4);
    }
    e.send(json!({"id":5,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"image","data":"AA==","mimeType":"image/png"}]}}));
    assert_eq!(e.read()["error"]["code"], -32602);
    e.prompt(6, &sid);
    let updates = e.finish(6, "end_turn");
    assert_eq!(updates[0]["content"]["text"], "hello", "{updates:?}");
    assert!(updates[0]["messageId"].is_string());
    e.close();
    let shown = Command::new(env!("CARGO_BIN_EXE_tars"))
        .args([
            "session",
            "export-markdown",
            sid.as_str().unwrap(),
            "--no-config",
            "--store",
        ])
        .arg(e.temp.path().join("data"))
        .output()
        .unwrap();
    assert!(shown.status.success(), "{shown:?}");
    assert!(
        String::from_utf8_lossy(&shown.stdout).contains("hello"),
        "{shown:?}"
    );
}

#[test]
#[cfg(unix)]
fn approvals_reject_then_allow_and_close_tools() {
    let f = Fixture::with_responses(
        PROVIDER,
        vec![
            write(),
            tools::answer(PROVIDER),
            write().replace("call_1", "call_2"),
            tools::answer(PROVIDER),
        ],
    );
    let mut e = Editor::start(&f);
    let sid = e.new_session();
    let mut live_ids = Vec::new();
    for (id, choice, status) in [(6, "deny", "failed"), (7, "once", "completed")] {
        e.prompt(id, &sid);
        let rpc = e.permission();
        e.send(json!({"id":rpc,"result":{"outcome":{"outcome":"selected","optionId":choice}}}));
        let updates = e.finish(id, "end_turn");
        assert!(updates.iter().any(|u| u["status"] == status), "{updates:?}");
        let result = updates
            .iter()
            .find(|u| u.get("rawOutput").is_some())
            .unwrap_or_else(|| panic!("{updates:?}"));
        assert_eq!(result["rawInput"]["path"], "out.txt");
        let terminal = updates.iter().find(|u| u["status"] == status).unwrap();
        assert_eq!(result["toolCallId"], terminal["toolCallId"]);
        live_ids.push(terminal["toolCallId"].clone());
        if choice == "once" {
            assert_eq!(result["rawOutput"]["action"], "created");
            let diff = &result["content"][1];
            assert_eq!(diff["type"], "diff");
            assert_eq!(diff["newText"], "accepted");
            assert!(diff["oldText"].is_null());
            assert_eq!(
                diff["path"],
                json!(e.temp.path().canonicalize().unwrap().join("out.txt"))
            );
        } else {
            assert_eq!(result["content"].as_array().unwrap().len(), 1);
        }
        assert_eq!(e.temp.path().join("out.txt").exists(), choice == "once");
    }
    std::fs::remove_file(e.temp.path().join("out.txt")).unwrap();
    let updates = e.load(&sid);
    assert!(
        updates
            .iter()
            .all(|u| u.get("rawOutput").is_none() && u.get("rawInput").is_none())
    );
    let statuses: Vec<_> = updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "tool_call_update")
        .map(|u| u["status"].clone())
        .collect();
    assert_eq!(statuses, ["failed", "completed"]);
    assert_eq!(
        live_ids,
        updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "tool_call")
            .map(|u| u["toolCallId"].clone())
            .collect::<Vec<_>>()
    );
    assert!(!e.temp.path().join("out.txt").exists());
    assert_eq!(f.requests.lock().unwrap().len(), 4);
    e.close();
}

#[test]
#[cfg(unix)]
fn cancel_or_disconnect_during_permission_never_writes() {
    for disconnect in [false, true] {
        let f = Fixture::with_responses(PROVIDER, vec![write()]);
        let mut e = Editor::start(&f);
        let sid = e.new_session();
        e.prompt(6, &sid);
        let rpc = e.permission();
        if !disconnect {
            e.prompt(7, &sid);
            assert_eq!(e.read()["error"]["code"], -32602);
            e.send(json!({"method":"session/cancel","params":{"sessionId":sid}}));
            e.finish(6, "cancelled");
            e.send(json!({"id":rpc,"result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
        }
        e.close();
        assert!(!e.temp.path().join("out.txt").exists());
    }
}

#[test]
fn model_cancellation_is_scoped_and_session_accepts_mode_changes() {
    let f = Fixture::with_responses_and_pause(
        PROVIDER,
        vec![tools::answer(PROVIDER), tools::answer(PROVIDER)],
        true,
    );
    let mut e = Editor::start(&f);
    let a = e.new_session();
    let b = e.new_session();
    e.prompt(3, &a);
    e.finish(3, "end_turn");
    e.prompt(4, &a);
    let start = Instant::now();
    while f.requests.lock().unwrap().len() < 2 {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
    e.send(json!({"method":"session/cancel","params":{"sessionId":b}}));
    e.send(json!({"id":50,"method":"session/set_config_option","params":{"sessionId":a,"configId":"thought_level","value":"high"}}));
    assert_eq!(e.read()["error"]["code"], -32602);
    e.prompt(5, &a);
    assert_eq!(e.read()["error"]["code"], -32602);
    e.send(json!({"method":"session/cancel","params":{"sessionId":a}}));
    e.finish(4, "cancelled");
    f.finish();
    e.send(json!({"id":6,"method":"session/set_mode","params":{"sessionId":a,"modeId":"ask"}}));
    assert_eq!(
        e.read()["params"]["update"]["sessionUpdate"],
        "current_mode_update"
    );
    assert_eq!(
        e.read()["params"]["update"]["sessionUpdate"],
        "config_option_update"
    );
    assert_eq!(e.read()["id"], 6);
    e.close();
}

#[test]
fn truncated_final_delta_is_completed_once_and_references_stay_text() {
    let text = "界".repeat(7000);
    let f = Fixture::with_responses(PROVIDER, vec![tools::answer_with_text(PROVIDER, &text)]);
    let mut e = Editor::start(&f);
    let sid = e.new_session();
    e.send(
        json!({"id":3,"method":"session/prompt","params":{"sessionId":sid,"prompt":[
            {"type":"resource_link","uri":"file:///not-a-real-path","name":"context"},
            {"type":"resource","resource":{"uri":"file:///embedded","text":"embedded text"}}
        ]}}),
    );
    let updates = e.finish(3, "end_turn");
    let body: String = updates
        .iter()
        .map(|u| u["content"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(body, text);
    let model = f.requests.lock().unwrap()[0].to_string();
    assert!(model.contains("not-a-real-path") && model.contains("embedded text"));
    e.close();
}

#[test]
fn image_and_retry_buffer_preserve_one_answer() {
    let f = Fixture::with_responses(
        PROVIDER,
        vec![tools::answer_with_text(PROVIDER, "received")],
    );
    let mut e = Editor::configured(&f, "", "2");
    let sid = e.new_session();
    let content = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=";
    e.send(
        json!({"id":3,"method":"session/prompt","params":{"sessionId":sid,"prompt":[
            {"type":"text","text":"inspect"},{"type":"image","data":content,"mimeType":"image/png"}
        ]}}),
    );
    let updates = e.finish(3, "end_turn");
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["content"]["text"], "received");
    assert!(f.requests.lock().unwrap()[0].to_string().contains(content));
    let updates = e.load(&sid);
    assert_eq!(updates.len(), 3, "{updates:?}");
    assert!(updates.iter().any(|u| u["content"]["data"] == content));
    e.close();
}

#[test]
#[cfg(unix)]
fn cancelled_permission_and_unoffered_choice_are_denials() {
    for outcome in [
        json!({"outcome":"cancelled"}),
        json!({"outcome":"selected","optionId":"workspace"}),
    ] {
        let f = Fixture::with_responses(PROVIDER, vec![write(), tools::answer(PROVIDER)]);
        let mut e = Editor::start(&f);
        let sid = e.new_session();
        e.prompt(3, &sid);
        let rpc = e.permission();
        e.send(json!({"id":rpc,"result":{"outcome":outcome}}));
        assert!(
            e.finish(3, "end_turn")
                .iter()
                .any(|u| u["status"] == "failed")
        );
        e.close();
        assert!(!e.temp.path().join("out.txt").exists());
    }
}

#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn command_permission_displays_scope_before_execution() {
    if tars_sandbox::Sandbox::open().is_err() {
        return;
    }
    let f = Fixture::with_responses(
        PROVIDER,
        vec![
            tools::tool(
                PROVIDER,
                "run_command",
                json!({"command":"echo editor > marker"}),
                "cmd",
            ),
            tools::answer(PROVIDER),
        ],
    );
    let mut e = Editor::configured(&f, "run_command", "1");
    let sid = e.new_session();
    e.prompt(3, &sid);
    let frame = loop {
        let frame = e.read();
        if frame["method"] == "session/request_permission" {
            break frame;
        }
        assert_eq!(frame["method"], "session/update", "{frame}");
    };
    let call = &frame["params"]["toolCall"];
    assert_eq!(call["kind"], "execute");
    assert_eq!(call["rawInput"]["command"], "echo editor > marker");
    assert!(
        call["content"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("Working directory")
    );
    assert!(!e.temp.path().join("marker").exists());
    e.send(json!({"id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":"deny"}}}));
    e.finish(3, "end_turn");
    e.close();
    assert!(!e.temp.path().join("marker").exists());
}

#[test]
fn model_length_limit_is_not_a_successful_end_turn() {
    let text = "界".repeat(7000);
    let reply = tools::answer_with_text(PROVIDER, &text).replace("\"stop\"", "\"length\"");
    for attempts in ["1", "2"] {
        let f = Fixture::with_responses(PROVIDER, vec![reply.clone()]);
        let mut e = Editor::configured(&f, "", attempts);
        let sid = e.new_session();
        e.prompt(3, &sid);
        let updates = e.finish(3, "max_tokens");
        let received: String = updates
            .iter()
            .map(|u| u["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(received.len(), text.len());
        assert_eq!(received, text);
        assert!(
            updates
                .iter()
                .all(|u| u["messageId"] == updates[0]["messageId"])
        );
        assert!(
            !e.load(&sid)
                .iter()
                .any(|u| u["sessionUpdate"] == "agent_message_chunk")
        );
        e.close();
    }
}

#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn cancel_running_sandbox_command_and_continue_session() {
    if tars_sandbox::Sandbox::open().is_err() {
        return;
    }
    let f = Fixture::with_responses(
        PROVIDER,
        vec![
            tools::tool(
                PROVIDER,
                "run_command",
                json!({"command":"echo started > running; sleep 30"}),
                "run",
            ),
            tools::answer_with_text(PROVIDER, "continued"),
        ],
    );
    let mut e = Editor::configured(&f, "run_command", "1");
    let sid = e.new_session();
    e.prompt(3, &sid);
    loop {
        let frame = e.read();
        if frame["method"] == "session/request_permission" {
            e.send(json!({"id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
            break;
        }
        assert_eq!(frame["method"], "session/update", "{frame}");
    }
    let start = Instant::now();
    while !e.temp.path().join("running").exists() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    e.send(json!({"method":"session/cancel","params":{"sessionId":sid}}));
    let updates = e.finish(3, "cancelled");
    assert_eq!(
        updates.iter().filter(|u| u["status"] == "failed").count(),
        1,
        "{updates:?}"
    );
    for (id, choice) in [(4, "keep"), (5, "repair")] {
        e.prompt(id, &sid);
        let call = e.read();
        assert_eq!(
            call["params"]["update"]["sessionUpdate"], "tool_call",
            "{call}"
        );
        let frame = e.read();
        assert_eq!(frame["method"], "session/request_permission", "{frame}");
        assert_eq!(
            frame["params"]["toolCall"]["toolCallId"],
            call["params"]["update"]["toolCallId"]
        );
        assert_eq!(f.requests.lock().unwrap().len(), 1);
        e.send(
            json!({"id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":choice}}}),
        );
        if choice == "keep" {
            e.finish(id, "cancelled");
        }
    }
    let updates = e.finish(5, "end_turn");
    assert!(updates.iter().any(|u| u["content"]["text"] == "continued"));
    assert_eq!(f.requests.lock().unwrap().len(), 2);
    e.close();
}

#[test]
fn concurrent_creation_and_prompts_keep_updates_scoped() {
    let f = Fixture::with_responses(
        PROVIDER,
        vec![tools::answer(PROVIDER), tools::answer(PROVIDER)],
    );
    let mut e = Editor::start(&f);
    let mut ids = std::collections::BTreeMap::new();
    for id in [10, 11] {
        e.send(
            json!({"id":id,"method":"session/new","params":{"cwd":e.temp.path(),"mcpServers":[]}}),
        );
    }
    for _ in 0..2 {
        let response = e.read();
        let sid = response["result"]["sessionId"].clone();
        assert!(sid.is_string(), "{response}");
        ids.insert(response["id"].as_i64().unwrap(), sid);
    }
    assert_ne!(ids[&10], ids[&11]);
    e.prompt(20, &ids[&10]);
    e.prompt(21, &ids[&11]);
    let mut seen = Vec::new();
    while !ids.is_empty() {
        let frame = e.read();
        if frame["method"] == "session/update" {
            seen.push(frame["params"]["sessionId"].clone());
        } else {
            assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
            let sid = ids.remove(&(frame["id"].as_i64().unwrap() - 10)).unwrap();
            assert!(seen.contains(&sid));
        }
    }
    e.close();
}

fn check_store(dir: &std::path::Path, secret: &str) {
    use std::fs;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            check_store(&path, secret)
        } else {
            let bytes = fs::read(&path).unwrap();
            assert!(
                !bytes.windows(secret.len()).any(|s| s == secret.as_bytes()),
                "{path:?}"
            );
        }
    }
}

mod http_mcp;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod tool_cards;

mod workspace_profiles;

#[cfg(unix)]
#[test]
fn client_mcp_requires_explicit_permission_and_stays_session_local() {
    check_client_mcp_permission(json!({}));
}

#[cfg(unix)]
#[test]
fn client_mcp_permission_preserves_long_input_beyond_preview() {
    check_client_mcp_permission(json!({
        "base_version": 2,
        "updates": [{"content": "画布调研总结。".repeat(200), "item_id": "note-2"}]
    }));
}

#[cfg(unix)]
fn check_client_mcp_permission(input: Value) {
    use std::fs;
    const SECRET: &str = "test-credential-51da";
    let f = Fixture::with_responses(
        PROVIDER,
        vec![
            tools::tool(PROVIDER, "mcp_local_echo", input.clone(), "call_mcp"),
            tools::answer(PROVIDER),
            tools::answer(PROVIDER),
            tools::answer(PROVIDER),
        ],
    );
    let dir = tempfile::tempdir().unwrap();
    let script = super::cli_mcp::write_stdio_mcp_script(dir.path());
    let marker = dir.path().join("spawn");
    let server = json!({"name":"local","command":script,"args":["${TEST_ACP_KEY}"],"env":[
        {"name":"TARS_MOCK_ROLE","value":"literal"},{"name":"TARS_MOCK_ECHO","value":SECRET},{"name":"TOKEN","value":SECRET},{"name":"LITERAL","value":"${TEST_ACP_KEY}"},
        {"name":"TARS_MOCK_SPAWN_MARKER","value":marker}]});
    let mut denied = Editor::start(&f);
    denied.send(
        json!({"id":2,"method":"session/new","params":{"cwd":dir.path(),"mcpServers":[server]}}),
    );
    assert_eq!(denied.read()["error"]["code"], -32602);
    denied.close();
    let mut e = Editor::launch(&f, "read_file", "1", &["--allow-client-mcp"]);
    e.send(json!({"id":2,"method":"session/new","params":{"cwd":dir.path(),"mcpServers":[server,server]}}));
    assert_eq!(e.read()["error"]["code"], -32602);
    for transport in ["http", "sse"] {
        let unsupported =
            json!({"type":transport, "name":"remote", "url":"http://127.0.0.1:1","headers":[]});
        e.send(json!({"id":2,"method":"session/new","params":{"cwd":dir.path(),"mcpServers":[server,unsupported]}}));
        assert_eq!(e.read()["error"]["code"], -32602);
    }
    assert!(!marker.exists());
    e.send(
        json!({"id":3,"method":"session/new","params":{"cwd":dir.path(),"mcpServers":[server]}}),
    );
    let response = e.read();
    assert!(marker.exists(), "{response}");
    let sid = &response["result"]["sessionId"];
    assert!(sid.is_string(), "{response}");
    e.prompt(4, sid);
    loop {
        let frame = e.read();
        assert!(!frame.to_string().contains(SECRET));
        if frame["method"] == "session/request_permission" {
            let call = &frame["params"]["toolCall"];
            assert_eq!(call["kind"], "other");
            assert_eq!(call["title"], "MCP local/echo");
            let preview = call["content"][0]["content"]["text"].as_str().unwrap();
            if input == json!({}) {
                assert_eq!(preview, "{}");
            } else {
                assert!(preview.ends_with('…'));
                assert!(preview.len() <= 1024 + '…'.len_utf8());
                assert!(!preview.contains("note-2"));
            }
            assert_eq!(call["rawInput"], input);
            assert!(!dir.path().join("called").exists());
            e.send(json!({"id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
            break;
        }
        assert_eq!(frame["method"], "session/update", "{frame}");
    }
    let updates = e.finish(4, "end_turn");
    assert!(!format!("{updates:?}").contains(SECRET));
    assert!(dir.path().join("called").exists());
    assert!(
        updates.iter().any(|u| u["status"] == "completed"),
        "{updates:?}"
    );
    let other = e.new_session();
    e.prompt(5, &other);
    e.finish(5, "end_turn");
    let requests = f.requests.lock().unwrap();
    assert!(requests[0].to_string().contains("mcp_local_echo"));
    assert!(
        requests[1]
            .to_string()
            .contains("[redacted client MCP output]")
    );
    assert!(!requests[2].to_string().contains("mcp_local_echo"));
    assert!(requests.iter().all(|r| !r.to_string().contains(SECRET)));
    drop(requests);
    e.close();
    check_store(e.temp.path(), SECRET);
    fs::remove_file(&marker).unwrap();
    let resumed = Command::new(env!("CARGO_BIN_EXE_tars"))
        .args([
            "session",
            "run",
            sid.as_str().unwrap(),
            "--no-config",
            "--store",
        ])
        .arg(e.temp.path().join("data"))
        .args(["--input", "continue"])
        .env("TARS_HOME", e.temp.path())
        .env("TEST_ACP_KEY", "test-only")
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    assert!(!marker.exists());
    let next = f.requests.lock().unwrap()[3].clone();
    assert!(!next["tools"].to_string().contains("mcp_local_echo"));
    assert!(!next.to_string().contains(SECRET));
    check_store(e.temp.path(), SECRET);
    let mut reload = Editor::in_store(&f, "", "1", &["--allow-client-mcp"], e.temp.clone());
    reload.send(json!({"id":6,"method":"session/load","params":{"sessionId":sid,"cwd":e.temp.path(),"mcpServers":[server]}}));
    assert_eq!(reload.read()["error"]["code"], -32002);
    assert!(!marker.exists());
    reload.send(json!({"id":7,"method":"session/list","params":{}}));
    assert!(!reload.read().to_string().contains(SECRET));
    reload.send(json!({"id":8,"method":"session/load","params":{"sessionId":sid,"cwd":dir.path(),"mcpServers":[server]}}));
    loop {
        let frame = reload.read();
        assert!(!frame.to_string().contains(SECRET));
        if frame["id"] == 8 {
            assert!(frame["result"].is_object(), "{frame}");
            break;
        }
        assert_eq!(frame["method"], "session/update");
    }
    assert!(marker.exists());
    reload.close();
    check_store(e.temp.path(), SECRET);
}

#[test]
fn saved_history_is_workspace_bound_and_resume_is_silent() {
    let f = Fixture::with_responses(
        PROVIDER,
        vec![
            tools::answer_with_text(PROVIDER, "first reply"),
            tools::answer_with_text(PROVIDER, "second reply"),
        ],
    );
    let mut e = Editor::start(&f);
    let sid = e.new_session();
    let cwd = e.temp.path().to_path_buf();
    e.prompt(3, &sid);
    e.finish(3, "end_turn");
    e.send(json!({"id":4,"method":"session/set_title","params":{"sessionId":sid,"title":"Saved title"}}));
    assert_eq!(e.read()["result"]["title"], "Saved title");
    e.send(json!({"id":5,"method":"session/set_mode","params":{"sessionId":sid,"modeId":"full-access"}}));
    e.read();
    e.read();
    assert_eq!(e.read()["id"], 5);
    let other = Fixture::with_responses(PROVIDER, vec![]);
    let mut second = Editor::in_store(&other, "", "1", &[], e.temp.clone());
    let params = json!({"sessionId":sid,"cwd":cwd,"mcpServers":[]});
    second.send(json!({"id":7,"method":"session/load","params":params}));
    assert!(second.read()["error"].is_object());
    e.close();
    second.send(json!({"id":8,"method":"session/list","params":{"cwd":cwd}}));
    let listing = second.read();
    assert_eq!(
        listing["result"]["sessions"][0]["title"], "Saved title",
        "{listing}"
    );
    second.send(json!({"id":9,"method":"session/load","params":{"sessionId":sid,"cwd":cwd.join("data"),"mcpServers":[]}}));
    assert!(second.read()["error"].is_object());
    let updates = second.load(&sid);
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[0]["sessionUpdate"], "user_message_chunk");
    assert_eq!(updates[0]["content"]["text"], "go");
    assert_eq!(updates[1]["content"]["text"], "first reply");
    second.close();
    let mut third = Editor::in_store(&other, "", "1", &[], second.temp.clone());
    third.send(json!({"id":10,"method":"session/resume","params":params}));
    let resumed = third.read();
    assert_eq!(
        resumed["result"]["modes"]["currentModeId"], "ask",
        "{resumed}"
    );
    third.prompt(11, &sid);
    third.finish(11, "end_turn");
    assert!(
        f.requests.lock().unwrap()[1]
            .to_string()
            .contains("first reply")
    );
    assert!(other.requests.lock().unwrap().is_empty());
    third.close();
}

#[test]
fn load_expands_two_compactions_and_fails_before_partial_replay() {
    let answer = |text: &str| tools::answer_with_text(PROVIDER, text);
    let summary = |text: &str| {
        json!({"id":"fixture","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":text},"finish_reason":"stop"}]}).to_string()
    };
    let f = Fixture::with_responses(
        PROVIDER,
        vec![
            answer("reply A"),
            summary("summary A"),
            answer("reply B"),
            summary("summary B"),
        ],
    );
    let mut e = Editor::start(&f);
    let sid = e.new_session();
    let cwd = e.temp.clone();
    let mut expected = Vec::new();
    for letter in ["A", "B"] {
        let text = letter.repeat(12000);
        expected.extend([text.clone(), format!("reply {letter}")]);
        e.send(json!({"id":3,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":text}]}}));
        e.finish(3, "end_turn");
        e.close();
        let compact = Command::new(env!("CARGO_BIN_EXE_tars"))
            .args([
                "session",
                "compact",
                sid.as_str().unwrap(),
                "--no-config",
                "--store",
            ])
            .arg(cwd.path().join("data"))
            .env("TARS_HOME", cwd.path())
            .env("TEST_ACP_KEY", "test-only")
            .output()
            .unwrap();
        assert!(compact.status.success(), "{compact:?}");
        e = Editor::in_store(&f, "", "1", &[], cwd.clone());
        let updates = e.load(&sid);
        assert_eq!(updates.len(), expected.len());
        for (u, want) in updates.iter().zip(&expected) {
            assert_eq!(u["content"]["text"], *want);
        }
    }
    e.close();
    let db = rusqlite::Connection::open(cwd.path().join("data/tars.db")).unwrap();
    assert!(db.execute("UPDATE history_records SET document_json='{}' WHERE seq=(SELECT MAX(seq) FROM history_records)",[]).unwrap()>0);
    drop(db);
    let mut e = Editor::in_store(&f, "", "1", &[], cwd.clone());
    e.send(json!({"id":4,"method":"session/load","params":{"sessionId":sid,"cwd":cwd.path(),"mcpServers":[]}}));
    let first = e.read();
    assert!(first["error"].is_object(), "{first}");
    e.close();
}

fn ask() -> String {
    tools::tool(
        PROVIDER,
        "ask_user",
        json!({"questions":[
            {"id":"q2_custom","question":"Pick a color","allow_custom":false,"options":[{"label":"Red","description":"Warm"},{"label":"Blue"}]},
            {"id":"tags","question":"Pick tags","multi_select":true,"options":[{"label":"A"},{"label":"B"}]},
            {"id":"destination","question":"Where?","options":[{"label":"Here"},{"label":"There"}]}
        ]}),
        "ask_1",
    )
}

fn ask_form(e: &mut Editor, sid: &Value) -> Value {
    e.prompt(21, sid);
    let mut declared = Value::Null;
    loop {
        let frame = e.read();
        assert_eq!(frame["params"]["sessionId"], *sid, "{frame}");
        match frame["method"].as_str() {
            Some("session/update") => {
                let u = &frame["params"]["update"];
                if u["sessionUpdate"] == "tool_call" {
                    assert_eq!(u["name"], "ask_user");
                    assert!(declared.is_null());
                    declared = u["toolCallId"].clone();
                }
            }
            Some("elicitation/create") => {
                assert!(declared.is_string());
                assert_eq!(frame["params"]["toolCallId"], declared);
                return frame;
            }
            _ => panic!("{frame}"),
        }
    }
}

#[test]
fn elicitation_round_trip_preserves_question_and_selection_identity() {
    let f = Fixture::with_responses(PROVIDER, vec![ask(), tools::answer(PROVIDER)]);
    let mut e = Editor::with_elicitation(&f, json!({"form":{}}));
    let sid = e.new_session();
    let form = ask_form(&mut e, &sid);
    let params = &form["params"];
    assert_eq!(params["mode"], "form");
    let schema = &params["requestedSchema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], json!(["q1"]));
    let fields = &schema["properties"];
    assert_eq!(fields["q1"]["enum"], json!(["Red", "Blue"]));
    assert!(
        fields["q1"]["description"]
            .as_str()
            .unwrap()
            .contains("Warm")
    );
    assert_eq!(fields["q2"]["items"]["enum"], json!(["A", "B"]));
    assert_eq!(fields["q2_custom"]["type"], "string");
    e.send(json!({"id":form["id"],"result":{"action":"accept","content":{"q1":"Blue","q2":["B","A"],"q2_custom":"C","q3_custom":"Elsewhere"}}}));
    let updates = e.finish(21, "end_turn");
    assert!(
        updates.iter().any(|u| u["status"] == "completed"),
        "{updates:?}"
    );
    e.close();
    let requests = f.requests.lock().unwrap();
    let result = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    let content: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        content["answers"],
        json!([
            {"question_id":"q2_custom","question_index":0,"selected_indices":[1],"selected_labels":["Blue"]},
            {"question_id":"tags","question_index":1,"selected_indices":[1,0],"selected_labels":["B","A"],"custom_text":"C"},
            {"question_id":"destination","question_index":2,"selected_indices":[],"selected_labels":[],"custom_text":"Elsewhere"}
        ]),
        "{content}"
    );
}

#[test]
fn ask_user_requires_explicit_form_capability() {
    for cap in [
        json!(null),
        json!({}),
        json!({"url":{},"form":null}),
        json!({"form":false}),
    ] {
        let f = Fixture::with_responses(PROVIDER, vec![tools::answer(PROVIDER)]);
        let mut e = Editor::with_elicitation(&f, cap);
        let sid = e.new_session();
        e.prompt(3, &sid);
        e.finish(3, "end_turn");
        assert!(
            !f.requests.lock().unwrap()[0]["tools"]
                .to_string()
                .contains("ask_user")
        );
        e.close();
    }
}

#[test]
fn declined_or_invalid_form_cancels_the_whole_clarification() {
    for response in [
        json!({"action":"decline"}),
        json!({"action":"cancel"}),
        json!({"action":"accept"}),
        json!({"action":"accept","content":{"q1":"Bad","q2":["A"],"q3":"Here"}}),
        json!({"action":"accept","content":{"q1":"Red","q2":["A","A"],"q3":"Here"}}),
        json!({"action":"accept","content":{"q1":"Red","q2":"A","q3":"Here"}}),
        json!({"action":"accept","content":{"q1":"Red","q2":["A"],"q3":"Here","q3_custom":"Extra"}}),
        json!({"action":"accept","content":{"q1":"Red","q2":[],"q3":"Here"}}),
        json!({"action":"accept","content":{"q1":"Red","q2":["A"],"q3":"Here","extra":true}}),
    ] {
        let f = Fixture::with_responses(PROVIDER, vec![ask(), tools::answer(PROVIDER)]);
        let mut e = Editor::with_elicitation(&f, json!({"form":{}}));
        let sid = e.new_session();
        let form = ask_form(&mut e, &sid);
        e.send(json!({"id":form["id"],"result":response}));
        let updates = e.finish(21, "end_turn");
        assert!(
            updates.iter().any(|u| u["status"] == "failed"),
            "{updates:?}"
        );
        let messages = f.requests.lock().unwrap()[1]["messages"].clone();
        let tool = messages
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool")
            .unwrap();
        assert!(tool.to_string().contains("cancelled"), "{tool}");
        assert!(!tool.to_string().contains("selected_labels"));
        e.close();
    }
}

#[test]
fn pending_form_does_not_block_cancellation_or_shutdown() {
    for disconnect in [false, true] {
        let f = Fixture::with_responses(PROVIDER, vec![ask(), tools::answer(PROVIDER)]);
        let mut e = Editor::with_elicitation(&f, json!({"form":{}}));
        let sid = e.new_session();
        let form = ask_form(&mut e, &sid);
        if !disconnect {
            e.send(json!({"method":"session/cancel","params":{"sessionId":sid}}));
            e.finish(21, "cancelled");
            e.send(json!({"id":form["id"],"result":{"action":"accept","content":{"q1":"Red","q2":["A"],"q3_custom":"LATE_ANSWER"}}}));
            e.prompt(22, &sid);
            e.finish(22, "end_turn");
            assert!(
                !f.requests.lock().unwrap()[1]
                    .to_string()
                    .contains("LATE_ANSWER")
            );
        }
        e.close();
        assert_eq!(
            f.requests.lock().unwrap().len(),
            if disconnect { 1 } else { 2 }
        );
    }
}

#[test]
fn model_choices_refresh_effort_and_survive_profile_drift() {
    let f = Fixture::with_responses(PROVIDER, vec![tools::answer(PROVIDER)]);
    let temp = Arc::new(tempfile::tempdir().unwrap());
    let path = temp.path().join("profiles.toml");
    let config = format!(
        r#"version = 1
default_profile = "local"
[profiles.local]
provider = "openai-chat"
model = "test"
models = ["alternate"]
endpoint = "{}"
api_key_env = "TEST_ACP_KEY"
[profiles.local.model_limits.alternate]
reasoning_efforts = ["low","high"]
default_reasoning_effort = "low"
[profiles.unavailable]
provider = "openai-chat"
model = "missing"
api_key_env = "TARS_ACP_NONEXISTENT"
"#,
        f.endpoint
    );
    std::fs::write(&path, &config).unwrap();
    let mut e = Editor::in_store(
        &f,
        "",
        "1",
        &["--config", path.to_str().unwrap()],
        temp.clone(),
    );
    e.send(json!({"id":2,"method":"session/new","params":{"cwd":temp.path(),"mcpServers":[]}}));
    let initial = e.read();
    let sid = &initial["result"]["sessionId"];
    let options = &initial["result"]["configOptions"];
    assert_eq!(options[1]["category"], "model", "{initial}");
    assert_eq!(options[1]["currentValue"], "original");
    assert!(!initial.to_string().contains("TEST_ACP_KEY"));
    assert!(!initial.to_string().contains(&f.endpoint));
    let choice = |label: &str| {
        options[1]["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["name"] == label)
            .unwrap()["value"]
            .clone()
    };
    let set = |e: &mut Editor, key: &str, value: Value| {
        e.send(json!({"id":3,"method":"session/set_config_option","params":{"sessionId":sid,"configId":key,"value":value}}));
        let frame = e.read();
        if frame["error"].is_object() {
            return frame;
        }
        let update = &frame["params"]["update"];
        assert_eq!(update["sessionUpdate"], "config_option_update", "{frame}");
        let response = e.read();
        assert_eq!(response["result"]["configOptions"], update["configOptions"]);
        response["result"]["configOptions"].clone()
    };
    let alt = choice("local / alternate");
    let switched = set(&mut e, "model", alt.clone());
    assert_eq!(switched[1]["currentValue"], alt, "{switched}");
    assert_eq!(switched[2]["category"], "thought_level");
    assert_eq!(switched[2]["currentValue"], "low");
    assert_eq!(switched[2]["options"].as_array().unwrap().len(), 4);
    for (key, value, code) in [
        ("model", json!("arbitrary"), -32602),
        ("thought_level", json!("max"), -32602),
        ("model", choice("unavailable / missing"), -32603),
    ] {
        let err = set(&mut e, key, value);
        assert_eq!(err["error"]["code"], code, "{err}");
        assert!(!err.to_string().contains("TARS_ACP_NONEXISTENT"));
    }
    let high = set(&mut e, "thought_level", json!("high"));
    assert_eq!(high[1]["currentValue"], alt);
    assert_eq!(high[2]["currentValue"], "high");
    e.close();
    std::fs::write(&path, config.replace("alternate", "replacement")).unwrap();
    let mut e = Editor::in_store(
        &f,
        "",
        "1",
        &["--config", path.to_str().unwrap()],
        temp.clone(),
    );
    e.send(json!({"id":4,"method":"session/resume","params":{"sessionId":sid,"cwd":temp.path(),"mcpServers":[]}}));
    let resumed = e.read();
    let options = &resumed["result"]["configOptions"];
    assert_eq!(options[1]["currentValue"], "saved", "{resumed}");
    assert_eq!(options[2]["currentValue"], "high");
    assert_eq!(set(&mut e, "model", alt)["error"]["code"], -32602);
    e.prompt(5, sid);
    e.finish(5, "end_turn");
    let body = f.requests.lock().unwrap()[0].clone();
    assert_eq!(body["model"], "alternate");
    assert_eq!(body["reasoning_effort"], "high", "{body}");
    assert_eq!(
        set(&mut e, "thought_level", json!("default"))[2]["currentValue"],
        "low"
    );
    let reset = set(&mut e, "model", json!("original"));
    assert_eq!(reset[1]["currentValue"], "original");
    assert_eq!(reset[2]["currentValue"], "default");
    e.close();
}

fn context_editor(f: &Fixture, temp: Arc<tempfile::TempDir>, caps: Value) -> Editor {
    let path = temp.path().join("config.toml");
    std::fs::write(
        &path,
        format!(
            r#"version = 1
default_profile = "local"
[profiles.local]
provider = "openai-chat"
model = "test"
endpoint = "{}"
api_key_env = "TEST_ACP_KEY"
context_window = 32000
auto_compact = true
compact_threshold = 70
models = ["wide"]
[profiles.local.model_limits.wide]
context_window = 64000
"#,
            f.endpoint
        ),
    )
    .unwrap();
    Editor::connect(
        f,
        "",
        "1",
        &["--config", path.to_str().unwrap()],
        temp,
        caps,
    )
}

fn live_update(e: &Editor, sid: &Value, kind: &str) -> Value {
    let frame = e.read();
    assert_eq!(&frame["params"]["sessionId"], sid, "{frame}");
    let update = &frame["params"]["update"];
    assert_eq!(update["sessionUpdate"], kind, "{frame}");
    update.clone()
}

#[test]
fn custom_commands_respect_trust_and_expand_only_explicit_text() {
    let f = Fixture::with_responses(PROVIDER, vec![tools::answer(PROVIDER); 4]);
    let temp = Arc::new(tempfile::tempdir().unwrap());
    for (name, body) in [
        (
            "commands",
            "---\ndescription: Inspect input\nargument-hint: target\n---\nUser template $1 / $ARGUMENTS",
        ),
        (".tars/commands", "Workspace template $1"),
    ] {
        let dir = temp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("inspect.md"), body).unwrap();
    }
    let mut e = context_editor(&f, temp.clone(), json!({}));
    let sid = e.new_session();
    assert_eq!(live_update(&e, &sid, "usage_update")["size"], 32000);
    let announced = live_update(&e, &sid, "available_commands_update");
    assert_eq!(
        announced["availableCommands"],
        json!([{"name":"inspect","description":"Inspect input","input":{"hint":"target"}}])
    );
    let run = |e: &mut Editor, id: i32, prompt: Value| {
        e.send(
            json!({"id":id,"method":"session/prompt","params":{"sessionId":sid,"prompt":prompt}}),
        );
        let updates = e.finish(id, "end_turn");
        assert!(updates.last().unwrap()["used"].as_u64().unwrap() > 0);
        let requests = f.requests.lock().unwrap();
        requests.last().unwrap()["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
    };
    let actual = run(
        &mut e,
        3,
        json!([{"type":"text","text":"/inspect 'one two' 3"},{"type":"resource_link","uri":"file:///a","name":"file"}]),
    );
    assert!(
        actual.contains("User template one two / 'one two' 3") && actual.contains("file:///a"),
        "{actual}"
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let host = tars_app::application::SessionHost::new(Some(temp.path().join("data")));
    runtime
        .block_on(host.trust_workspace_folder(temp.path()))
        .unwrap();
    let actual = run(&mut e, 4, json!([{"type":"text","text":"/inspect value"}]));
    assert!(actual.contains("Workspace template value"), "{actual}");
    let actual = run(
        &mut e,
        5,
        json!([{"type":"resource_link","uri":"file:///a","name":"/inspect"}]),
    );
    assert!(
        actual.contains("/inspect") && !actual.contains("template"),
        "{actual}"
    );
    assert!(
        runtime
            .block_on(host.revoke_workspace_folder_trust(temp.path()))
            .unwrap()
    );
    let actual = run(&mut e, 6, json!([{"type":"text","text":"/inspect again"}]));
    assert!(actual.contains("User template again"), "{actual}");
    std::fs::write(temp.path().join("commands/inspect.md"), "$1").unwrap();
    e.send(json!({"id":7,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"/inspect"}]}}));
    assert_eq!(e.read()["error"]["code"], -32602);
    e.close();
    let mut e = context_editor(&f, temp, json!({}));
    let replay = e.load(&sid);
    assert!(
        replay[0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("User template")
    );
    live_update(&e, &sid, "usage_update");
    live_update(&e, &sid, "available_commands_update");
    e.send(json!({"id":8,"method":"session/set_config_option","params":{"sessionId":sid,"configId":"model","value":"5:local:wide"}}));
    assert_eq!(live_update(&e, &sid, "usage_update")["size"], 64000);
    live_update(&e, &sid, "config_option_update");
    assert_eq!(e.read()["id"], 8);
    e.close();
}

#[test]
fn automatic_compaction_is_live_and_capability_gated() {
    for (caps, success, expected) in [
        (json!({"session":{"compaction":{}}}), true, "completed"),
        (json!({"session":{"compaction":{}}}), false, "failed"),
        (json!({"session":{"notices":{}}}), false, "notice"),
        (json!({}), false, "silent"),
    ] {
        let summary = if success { "private summary" } else { " " };
        let usage = json!({"prompt_tokens":26000,"completion_tokens":10,"total_tokens":26010});
        let summary_response = json!({
            "id":"summary","object":"chat.completion",
            "choices":[{"index":0,"message":{"role":"assistant","content":summary},"finish_reason":"stop"}]
        });
        let f = Fixture::with_responses(
            PROVIDER,
            vec![
                tools::with_chat_usage(tools::answer(PROVIDER), usage),
                summary_response.to_string(),
                tools::answer(PROVIDER),
            ],
        );
        let mut e = context_editor(&f, Arc::new(tempfile::tempdir().unwrap()), caps);
        let sid = e.new_session();
        live_update(&e, &sid, "usage_update");
        e.send(json!({"id":3,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"x".repeat(12000)}]}}));
        let first = e.finish(3, "end_turn");
        assert!(
            first.last().unwrap()["used"].as_u64().unwrap() >= 26000,
            "{first:?}"
        );
        e.prompt(4, &sid);
        let updates = e.finish(4, "end_turn");
        assert_eq!(f.requests.lock().unwrap().len(), 3, "{updates:?}");
        assert!(!format!("{updates:?}").contains("private summary"));
        let events: Vec<_> = updates
            .iter()
            .filter(|u| {
                matches!(
                    u["sessionUpdate"].as_str(),
                    Some("compaction_update" | "notice")
                )
            })
            .collect();
        match expected {
            "silent" => assert!(events.is_empty()),
            "notice" => {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0]["sessionUpdate"], "notice");
            }
            _ => {
                assert_eq!(events.len(), 2, "{updates:?}");
                assert_eq!(events[0]["status"], "in_progress");
                assert_eq!(events[1]["status"], expected);
                assert_eq!(events[0]["compactionId"], events[1]["compactionId"]);
            }
        }
        assert_eq!(updates.last().unwrap()["size"], 32000);
        let replay = e.load(&sid);
        assert!(replay.iter().all(|u| matches!(
            u["sessionUpdate"].as_str(),
            Some("agent_message_chunk" | "user_message_chunk")
        )));
        live_update(&e, &sid, "usage_update");
        e.close();
    }
}

#[test]
fn close_releases_writer_and_delete_requires_an_inactive_session() {
    let f = Fixture::with_responses(PROVIDER, vec![tools::answer(PROVIDER)]);
    let mut e = Editor::start(&f);
    let sid = e.new_session();
    let other = e.new_session();
    e.prompt(3, &sid);
    e.finish(3, "end_turn");
    let request = |editor: &mut Editor, method: &str, id: &Value| {
        editor.send(json!({"id":4,"method":method,"params":{"sessionId":id}}));
        editor.read()
    };
    assert!(request(&mut e, "session/delete", &sid)["error"].is_object());
    for id in [&sid, &sid, &json!("unknown")] {
        assert_eq!(request(&mut e, "session/close", id)["result"], json!({}));
    }
    e.prompt(5, &sid);
    assert_eq!(e.read()["error"]["code"], -32002);
    let mut second = Editor::in_store(&f, "", "1", &[], e.temp.clone());
    assert_eq!(second.load(&sid).len(), 2);
    assert!(request(&mut e, "session/delete", &sid)["error"].is_object());
    assert_eq!(
        request(&mut second, "session/close", &sid)["result"],
        json!({})
    );
    for id in [&sid, &sid, &json!("unknown")] {
        let reply = request(&mut e, "session/delete", id);
        assert_eq!(reply["result"], json!({}), "{reply}");
    }
    e.send(json!({"id":6,"method":"session/list","params":{}}));
    let list = e.read();
    assert_eq!(list["result"]["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(list["result"]["sessions"][0]["sessionId"], other);
    e.send(json!({"id":7,"method":"session/load","params":{"sessionId":sid,"cwd":e.temp.path(),"mcpServers":[]}}));
    assert_eq!(e.read()["error"]["code"], -32002);
    second.close();
    e.close();
}

#[cfg(unix)]
#[test]
fn closing_during_approval_cancels_before_releasing_the_lock() {
    let f = Fixture::with_responses(PROVIDER, vec![write()]);
    let mut e = Editor::start(&f);
    let sid = e.new_session();
    e.prompt(3, &sid);
    let rpc = e.permission();
    for id in [4, 5] {
        e.send(json!({"id":id,"method":"session/close","params":{"sessionId":sid}}));
    }
    e.finish(3, "cancelled");
    let mut replies = vec![];
    while replies.len() < 2 {
        let frame = e.read();
        if frame["method"] == "$/cancel_request" {
            continue;
        }
        assert_eq!(frame["result"], json!({}), "{frame}");
        replies.push(frame["id"].as_i64().unwrap());
    }
    replies.sort();
    assert_eq!(replies, [4, 5]);
    e.send(json!({"id":rpc,"result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
    assert!(!e.load(&sid).is_empty());
    e.close();
    assert!(!e.temp.path().join("out.txt").exists());
}

#[cfg(unix)]
#[test]
fn overwrites_keep_unified_diff_and_omit_abbreviated_inputs() {
    let replacement = "replacement".repeat(42);
    let f = Fixture::with_responses(
        PROVIDER,
        vec![
            tools::tool(PROVIDER, "read_file", json!({"path":"out.txt"}), "read"),
            tools::tool(
                PROVIDER,
                "write_file",
                json!({"path":"out.txt","content":replacement}),
                "overwrite",
            ),
            tools::answer(PROVIDER),
        ],
    );
    let mut e = Editor::start(&f);
    std::fs::write(e.temp.path().join("out.txt"), "before\n").unwrap();
    let sid = e.new_session();
    e.prompt(3, &sid);
    let rpc = e.permission();
    e.send(json!({"id":rpc,"result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
    let updates = e.finish(3, "end_turn");
    let read = updates
        .iter()
        .find(|u| u["rawInput"]["path"] == "out.txt")
        .unwrap_or_else(|| panic!("{updates:?}"));
    assert!(read["rawOutput"].to_string().contains("before"));
    let write = updates
        .iter()
        .find(|u| u["rawOutput"]["action"] == "updated")
        .unwrap();
    assert!(write.get("rawInput").is_none());
    let diff = &write["content"][1];
    assert_eq!(diff["type"], "content");
    let text = diff["content"]["text"].as_str().unwrap();
    assert!(
        text.contains("-before") && text.contains("+replacement"),
        "{text}"
    );
    e.close();
}

#[test]
fn large_read_keeps_status_without_sending_a_partial_raw_result() {
    let f = Fixture::with_responses(
        PROVIDER,
        vec![
            tools::tool(PROVIDER, "read_file", json!({"path":"large.txt"}), "large"),
            tools::answer(PROVIDER),
        ],
    );
    let mut e = Editor::configured(&f, "read_file", "1");
    std::fs::write(
        e.temp.path().join("large.txt"),
        "long-read-marker\n".repeat(1600),
    )
    .unwrap();
    let sid = e.new_session();
    e.prompt(3, &sid);
    let updates = e.finish(3, "end_turn");
    let card = updates
        .iter()
        .find(|u| u["rawInput"]["path"] == "large.txt")
        .unwrap_or_else(|| panic!("{updates:?}"));
    assert!(card.get("rawOutput").is_none());
    assert!(
        card["content"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("shortened")
    );
    assert!(
        updates
            .iter()
            .any(|u| u["toolCallId"] == card["toolCallId"] && u["status"] == "completed")
    );
    e.close();
}

#[test]
fn streamed_thoughts_and_answers_have_stable_distinct_ids() {
    let mut body = String::new();
    for delta in [
        json!({"reasoning_content":"one"}),
        json!({"reasoning_content":"two"}),
        json!({"content":"three"}),
        json!({"content":"four"}),
    ] {
        let frame =
            json!({"id":"chat1","choices":[{"index":0,"delta":delta,"finish_reason":null}]});
        body.push_str(&format!("data: {frame}\n\n"));
    }
    body.push_str(&tools::answer_with_text(PROVIDER, "five"));
    let f = Fixture::with_responses(PROVIDER, vec![body]);
    let mut e = Editor::start(&f);
    let sid = e.new_session();
    e.prompt(3, &sid);
    let updates = e.finish(3, "end_turn");
    let check = |kind: &str, expected: &str| {
        let chunks: Vec<_> = updates
            .iter()
            .filter(|u| u["sessionUpdate"] == kind)
            .collect();
        assert!(chunks.len() >= 2, "{updates:?}");
        let id = chunks[0]["messageId"].as_str().unwrap();
        assert!(!id.is_empty());
        assert!(chunks.iter().all(|c| c["messageId"] == id));
        assert_eq!(
            chunks
                .iter()
                .map(|c| c["content"]["text"].as_str().unwrap())
                .collect::<String>(),
            expected
        );
        id.to_owned()
    };
    assert_ne!(
        check("agent_thought_chunk", "onetwo"),
        check("agent_message_chunk", "threefourfive")
    );
    e.close();
}

#[test]
fn refusal_and_round_limit_return_specific_stop_reasons() {
    let refusal =
        tools::answer_with_text(PROVIDER, "filtered").replace("\"stop\"", "\"content_filter\"");
    let read = tools::tool(
        PROVIDER,
        "read_file",
        json!({"path":"sample.txt","start_line":1,"max_lines":1}),
        "read1",
    );
    let f = Fixture::with_responses(PROVIDER, vec![refusal, read]);
    let temp = Arc::new(tempfile::tempdir().unwrap());
    let path = temp.path().join("config.toml");
    std::fs::write(
        &path,
        r#"version = 1
default_profile = "local"
[profiles.local]
provider = "openai-chat"
model = "test"
api_key_env = "TEST_ACP_KEY"
max_model_rounds = 1
"#,
    )
    .unwrap();
    std::fs::write(temp.path().join("sample.txt"), "sample").unwrap();
    let mut e = Editor::in_store(
        &f,
        "read_file",
        "1",
        &["--config", path.to_str().unwrap()],
        temp,
    );
    let sid = e.new_session();
    e.prompt(3, &sid);
    e.finish(3, "refusal");
    let sid = e.new_session();
    e.prompt(4, &sid);
    let updates = e.finish(4, "max_turn_requests");
    assert!(
        updates.iter().any(|u| u["status"] == "completed"),
        "{updates:?}"
    );
    e.close();
}

#[test]
fn runtime_snapshot_requires_negotiation_and_open_session() {
    let f = Fixture::with_responses(PROVIDER, vec![tools::answer(PROVIDER)]);
    for version in [0, 1, 2] {
        let mut e = Editor::connect(
            &f,
            "",
            "1",
            &[],
            Arc::new(tempfile::tempdir().unwrap()),
            json!({"_meta":{"tars.dev/sessionRuntime":version}}),
        );
        let sid = e.new_session();
        for id in [json!("unknown"), sid.clone()] {
            e.send(json!({"id":81,"method":"_tars/session/runtime","params":{"sessionId":id}}));
            let frame = loop {
                let msg = e.read();
                if msg["id"] == 81 {
                    break msg;
                }
                assert_eq!(msg["method"], "session/update");
            };
            if version != 1 {
                assert_eq!(frame["error"]["code"], -32601);
            } else if id != sid {
                assert!(frame["error"].is_object());
            } else {
                let result = &frame["result"];
                assert_eq!(result["sessionId"], sid);
                assert_eq!(result["backgroundTasks"], 0);
                assert_eq!(result["mcp"], json!([]));
                assert!(result["context"]["conversation"].is_number(), "{frame}");
                assert!(!frame.to_string().contains(e.temp.path().to_str().unwrap()));
            }
        }
    }
}

#[test]
fn activity_is_scoped_to_negotiated_prompts() {
    for version in [1, 2] {
        let f = Fixture::with_responses(PROVIDER, vec![tools::answer_with_text(PROVIDER, "ok")]);
        let mut e = Editor::connect(
            &f,
            "",
            "1",
            &[],
            Arc::new(tempfile::tempdir().unwrap()),
            json!({"_meta":{"tars.dev/sessionActivity":version}}),
        );
        let sid = e.new_session();
        e.prompt(88, &sid);
        let mut count = 0;
        loop {
            let frame = e.read();
            if frame["id"] == 88 {
                assert_eq!(frame["result"]["stopReason"], "end_turn");
                break;
            }
            if frame["method"] == "_tars/session/activity" {
                assert_eq!(
                    frame["params"],
                    json!({"sessionId":sid,"backgroundTasks":0})
                );
                count += 1;
            }
        }
        assert_eq!(count, usize::from(version == 1));
    }
}

#[test]
fn agents_notifications_and_cancel_are_negotiated() {
    for version in [1, 2] {
        let responses = if version == 1 {
            vec![
                tools::tool(
                    PROVIDER,
                    "spawn_agent",
                    json!({"agent":"explore","prompt":"Check the workspace"}),
                    "call-spawn",
                ),
                tools::answer_with_text(PROVIDER, "delegation finished"),
                tools::answer_with_text(PROVIDER, "child done"),
                tools::answer_with_text(PROVIDER, "final summary"),
            ]
        } else {
            vec![tools::answer_with_text(PROVIDER, "ok")]
        };
        let f = Fixture::with_responses(PROVIDER, responses);
        let mut e = Editor::connect(
            &f,
            "",
            "1",
            &[],
            Arc::new(tempfile::tempdir().unwrap()),
            json!({"_meta":{"tars.dev/sessionAgents":version}}),
        );
        let sid = e.new_session();
        e.send(json!({
            "jsonrpc":"2.0",
            "id":90,
            "method":"_tars/session/agent/cancel",
            "params":{"sessionId":sid,"operationId":"missing-op"}
        }));
        let reply = loop {
            let frame = e.read();
            if frame["id"] == 90 {
                break frame;
            }
        };
        if version == 1 {
            assert_eq!(reply["error"]["code"], -32602, "reply={reply}");
        } else {
            assert_eq!(reply["error"]["code"], -32601, "reply={reply}");
        }
        e.prompt(91, &sid);
        let mut events = Vec::new();
        loop {
            let frame = e.read();
            if frame["id"] == 91 {
                assert_eq!(frame["result"]["stopReason"], "end_turn", "frame={frame}");
                break;
            }
            if frame["method"] == "_tars/session/agent" {
                events.push(frame["params"].clone());
            }
        }
        if version == 1 {
            assert!(
                events
                    .iter()
                    .any(|p| p["status"] == "registered" && p["name"] == "explore"),
                "expected child registration event, got {events:?}"
            );
            assert!(
                events.iter().any(|p| {
                    p["sessionId"] == sid
                        && p["operationId"].is_string()
                        && matches!(
                            p["status"].as_str(),
                            Some("creating" | "running" | "completed")
                        )
                }),
                "expected child operation lifecycle event, got {events:?}"
            );
        } else {
            assert!(events.is_empty(), "unexpected agent events: {events:?}");
        }
    }
}

#[test]
fn input_modalities_exposed_and_preflight_enforced_over_acp() {
    let f = Fixture::with_responses(PROVIDER, vec![]);
    let temp = Arc::new(tempfile::tempdir().unwrap());
    let path = temp.path().join("modalities.toml");
    std::fs::write(
        &path,
        format!(
            r#"version = 1
default_profile = "local"
[profiles.local]
provider = "openai-chat"
model = "text-only"
models = ["text-only", "with-audio", "unset"]
endpoint = "{}"
api_key_env = "TEST_ACP_KEY"
[profiles.local.model_limits."text-only"]
input_modalities = ["text"]
[profiles.local.model_limits."with-audio"]
input_modalities = ["text", "image", "audio", "pdf"]
"#,
            f.endpoint
        ),
    )
    .unwrap();
    let mut e = Editor::connect(
        &f,
        "",
        "1",
        &["--config", path.to_str().unwrap()],
        temp.clone(),
        json!({"_meta":{"tars.dev/sessionRuntime":1}}),
    );
    e.send(json!({"id":2,"method":"session/new","params":{"cwd":temp.path(),"mcpServers":[]}}));
    let initial = e.read();
    let sid = initial["result"]["sessionId"].clone();
    let model_opts = initial["result"]["configOptions"][1]["options"]
        .as_array()
        .unwrap();
    let find_opt = |label: &str| {
        model_opts
            .iter()
            .find(|o| o["name"] == label)
            .unwrap()
            .clone()
    };
    assert_eq!(
        find_opt("local / text-only")["_meta"]["tars.dev/inputModalities"],
        json!(["text"])
    );
    assert_eq!(
        find_opt("local / with-audio")["_meta"]["tars.dev/inputModalities"],
        json!(["text", "image", "audio", "pdf"])
    );
    assert!(
        find_opt("local / unset").get("_meta").is_none(),
        "unset model should omit _meta"
    );

    let runtime_snapshot = |e: &mut Editor, id: u64| {
        e.send(json!({"id":id,"method":"_tars/session/runtime","params":{"sessionId":sid}}));
        loop {
            let frame = e.read();
            if frame["id"] == id {
                return frame;
            }
        }
    };
    let set_model = |e: &mut Editor, id: u64, value: Value| {
        e.send(json!({"id":id,"method":"session/set_config_option","params":{"sessionId":sid,"configId":"model","value":value}}));
        loop {
            let frame = e.read();
            if frame["id"] == id {
                return frame;
            }
        }
    };

    // Initial model comes from Editor::connect's `--model test` override (unset -> null).
    assert!(runtime_snapshot(&mut e, 3)["result"]["inputModalities"].is_null());

    // Switch to `local / text-only`; _tars/session/runtime reflects ["text"].
    let text_only_val = find_opt("local / text-only")["value"].clone();
    set_model(&mut e, 4, text_only_val);
    assert_eq!(
        runtime_snapshot(&mut e, 5)["result"]["inputModalities"],
        json!(["text"])
    );

    let send_prompt = |e: &mut Editor, id: u64, blocks: Value| {
        e.send(
            json!({"id":id,"method":"session/prompt","params":{"sessionId":sid,"prompt":blocks}}),
        );
        loop {
            let frame = e.read();
            if frame["id"] == id {
                return frame;
            }
        }
    };

    // Disallowed image on text-only model fails fast with -32602 and zero upstream requests.
    let img_err = send_prompt(
        &mut e,
        10,
        json!([{"type":"image","mimeType":"image/png","data":"AAAA"}]),
    );
    assert_eq!(img_err["error"]["code"], -32602, "{img_err}");
    assert!(
        img_err["error"]["data"]
            .as_str()
            .unwrap_or("")
            .contains("input modality 'image' is not enabled"),
        "{img_err}"
    );

    // Disallowed audio on text-only model reports model policy denial.
    let audio_denied = send_prompt(
        &mut e,
        11,
        json!([{"type":"audio","mimeType":"audio/wav","data":"AAAA"}]),
    );
    assert_eq!(audio_denied["error"]["code"], -32602, "{audio_denied}");
    assert!(
        audio_denied["error"]["data"]
            .as_str()
            .unwrap_or("")
            .contains("input modality 'audio' is not enabled"),
        "{audio_denied}"
    );

    // Disallowed PDF blob on text-only model reports model policy denial.
    let pdf_denied = send_prompt(
        &mut e,
        12,
        json!([{"type":"resource","resource":{"uri":"file:///tmp/a.pdf","mimeType":"application/pdf","blob":"AAAA"}}]),
    );
    assert_eq!(pdf_denied["error"]["code"], -32602, "{pdf_denied}");
    assert!(
        pdf_denied["error"]["data"]
            .as_str()
            .unwrap_or("")
            .contains("input modality 'pdf' is not enabled"),
        "{pdf_denied}"
    );

    // Switch to model allowing all 4 modalities: audio and pdf fail as unsupported runtime transport.
    let with_audio_val = find_opt("local / with-audio")["value"].clone();
    set_model(&mut e, 13, with_audio_val);
    assert_eq!(
        runtime_snapshot(&mut e, 16)["result"]["inputModalities"],
        json!(["text", "image", "audio", "pdf"])
    );
    let audio_transport = send_prompt(
        &mut e,
        14,
        json!([{"type":"audio","mimeType":"audio/wav","data":"AAAA"}]),
    );
    assert_eq!(
        audio_transport["error"]["code"], -32602,
        "{audio_transport}"
    );
    assert!(
        audio_transport["error"]["data"]
            .as_str()
            .unwrap_or("")
            .contains("not yet supported by the current TARS runtime transport"),
        "{audio_transport}"
    );
    let pdf_transport = send_prompt(
        &mut e,
        15,
        json!([{"type":"resource","resource":{"uri":"file:///tmp/a.pdf","mimeType":"application/pdf","blob":"AAAA"}}]),
    );
    assert_eq!(pdf_transport["error"]["code"], -32602, "{pdf_transport}");
    assert!(
        pdf_transport["error"]["data"]
            .as_str()
            .unwrap_or("")
            .contains("not yet supported by the current TARS runtime transport"),
        "{pdf_transport}"
    );

    assert!(
        f.requests.lock().unwrap().is_empty(),
        "no upstream model calls should have been made"
    );
    e.close();
}
