//! Actual persistent CLI processes, with local HTTP and request barriers.
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const KEY: &str = "fixture-secret";

use crate::sse;

#[test]
fn global_profile_changes_do_not_replace_a_reopened_definition() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(1);
    let config_path = dir.path().join("config.toml");
    let config = format!(
        "version = 1\ndefault_profile = 'local'\n[profiles.local]\nprovider = 'openai-chat'\nmodel = 'original-profile-model'\napi_key_env = 'TARS_TEST_KEY'\nendpoint = '{}'\n",
        fixture.endpoint
    );
    fs::write(&config_path, &config).unwrap();
    let output = tars_bin()
        .args(["session", "create", "--store"])
        .arg(dir.path())
        .args(["--json", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let id = report(&output)["conversation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::write(
        &config_path,
        config.replace("original-profile-model", "changed-profile-model"),
    )
    .unwrap();
    let child = spawn(
        tars_bin()
            .args(["session", "run", &id, "--store"])
            .arg(dir.path())
            .args(["--input", "use saved definition", "--json", "--config"])
            .arg(&config_path),
    );
    let request = fixture.request();
    let (_, body) = request.split_once("\r\n\r\n").unwrap();
    let body_json: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body_json["model"], "original-profile-model");
    assert_ne!(body_json["model"], "changed-profile-model");
    fixture.answer("saved definition result");
    let output = finished(child);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report(&output)["text"], "saved definition result");
}

struct Fixture {
    endpoint: String,
    requests: mpsc::Receiver<String>,
    responses: mpsc::Sender<(u16, Value)>,
    #[cfg_attr(windows, allow(dead_code))]
    answered: mpsc::Receiver<()>,
}
impl Fixture {
    fn new(count: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/fixture", listener.local_addr().unwrap());
        let (request_tx, requests) = mpsc::channel();
        let (responses, response_rx) = mpsc::channel::<(u16, Value)>();
        let (answered_tx, answered) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..count {
                let mut socket = sse::accept_post(&listener).unwrap();
                let request = read_request(&mut socket);
                if request_tx.send(request).is_err() {
                    return;
                }
                let Ok((status, body)) = response_rx.recv_timeout(Duration::from_secs(10)) else {
                    return;
                };
                let (content_type, body) = sse::reply(status, body);
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status} Fixture\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.flush();
                let _ = socket.shutdown(std::net::Shutdown::Write);
                let _ = socket.set_read_timeout(Some(Duration::from_millis(250)));
                let _ = socket.read(&mut [0; 1]);
                drop(socket);
                let _ = answered_tx.send(());
            }
        });
        Self {
            endpoint,
            requests,
            responses,
            answered,
        }
    }
    fn request(&self) -> String {
        self.requests.recv_timeout(Duration::from_secs(5)).unwrap()
    }
    fn answer(&self, text: &str) {
        self.responses.send((200, json!({"choices":[{"message":{"role":"assistant","content":text},"finish_reason":"stop"}]}))).unwrap();
    }
    #[cfg(unix)]
    fn wait_answered(&self) {
        self.answered.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}
fn read_request(socket: &mut TcpStream) -> String {
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut bytes = Vec::new();
    let split = loop {
        let mut chunk = [0; 4096];
        let count = socket.read(&mut chunk).unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let headers = String::from_utf8(bytes[..split].to_vec()).unwrap();
    let length: usize = headers
        .lines()
        .find_map(|line| {
            line.to_lowercase()
                .strip_prefix("content-length: ")
                .map(str::to_owned)
        })
        .unwrap()
        .parse()
        .unwrap();
    while bytes.len() < split + length {
        let mut chunk = [0; 4096];
        let count = socket.read(&mut chunk).unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&chunk[..count]);
    }
    String::from_utf8(bytes).unwrap()
}
fn tars_bin() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tars"));
    command
        .env_remove("TARS_CONFIG")
        .env_remove("TARS_HOME")
        .env("TARS_TEST_KEY", KEY);
    command
}

fn command(store: &Path, operation: &str) -> Command {
    let mut command = tars_bin();
    command.args(["session", operation]);
    if operation != "run" {
        command
            .arg("--no-config")
            .arg("--store")
            .arg(store)
            .arg("--json");
    }
    command
}
fn create(store: &Path, endpoint: &str, timeout: &str) -> String {
    let output = command(store, "create")
        .args([
            "--provider",
            "openai-chat",
            "--model",
            "saved-fixture-model",
            "--api-key-env",
            "TARS_TEST_KEY",
            "--endpoint",
            endpoint,
            "--timeout-secs",
            timeout,
            "--capacity",
            "7",
            "--max-model-rounds",
            "3",
            "--max-tool-calls",
            "0",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let value = report(&output);
    assert_eq!(value["status"], "created");
    assert_eq!(value["saved"], true);
    assert_eq!(value["revision"], 1);
    value["conversation_id"].as_str().unwrap().to_owned()
}
fn run(store: &Path, id: &str, input: &str) -> Command {
    let mut command = command(store, "run");
    command
        .arg(id)
        .arg("--no-config")
        .arg("--store")
        .arg(store)
        .args(["--input", input, "--json"]);
    command
}
fn spawn(command: &mut Command) -> Child {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}
fn finished(mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!("CLI did not finish within 10 seconds: {output:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn report(output: &Output) -> Value {
    assert!(!String::from_utf8_lossy(&output.stdout).contains(KEY));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(KEY));
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"))
}
fn record(store: &Path, id: &str) -> Value {
    struct DbRow {
        revision: i64,
        last_commit_id: String,
        policy_json: String,
        title: Option<String>,
        permission_mode: Option<String>,
        auto_compact: Option<i64>,
        compact_threshold: Option<i64>,
        usage_json: Option<String>,
        updated_at_ms: i64,
        def_json: String,
        ctx_json: String,
        history_json: String,
    }
    let conn = rusqlite::Connection::open(store.join("tars.db")).unwrap();
    let row = conn
        .query_row(
            "SELECT
                s.revision,
                s.last_commit_id,
                s.policy_json,
                s.title,
                s.permission_mode,
                s.auto_compact,
                s.compact_threshold,
                s.usage_json,
                s.updated_at_ms,
                a.definition_json,
                a.context_json,
                a.history_index_json
             FROM sessions s
             JOIN agents a
               ON s.session_id = a.session_id
              AND s.entry_agent_id = a.agent_id
             WHERE s.session_id = ?1",
            rusqlite::params![id],
            |row| {
                Ok(DbRow {
                    revision: row.get(0)?,
                    last_commit_id: row.get(1)?,
                    policy_json: row.get(2)?,
                    title: row.get(3)?,
                    permission_mode: row.get(4)?,
                    auto_compact: row.get(5)?,
                    compact_threshold: row.get(6)?,
                    usage_json: row.get(7)?,
                    updated_at_ms: row.get(8)?,
                    def_json: row.get(9)?,
                    ctx_json: row.get(10)?,
                    history_json: row.get(11)?,
                })
            },
        )
        .unwrap();
    assert!(!row.def_json.contains(KEY) && !row.ctx_json.contains(KEY));
    let policy: Value = serde_json::from_str(&row.policy_json).unwrap();
    let mut obj = serde_json::Map::new();
    obj.insert("format".into(), policy["format"].clone());
    obj.insert("conversation_id".into(), json!(id));
    obj.insert("revision".into(), json!(row.revision));
    obj.insert("last_commit_id".into(), json!(row.last_commit_id));
    obj.insert(
        "definition".into(),
        serde_json::from_str(&row.def_json).unwrap(),
    );
    obj.insert(
        "context".into(),
        serde_json::from_str(&row.ctx_json).unwrap(),
    );
    if let Some(title) = row.title {
        obj.insert("title".into(), json!(title));
    }
    obj.insert("updated_at_ms".into(), json!(row.updated_at_ms));
    if let Some(mode) = row.permission_mode {
        obj.insert("permission_mode".into(), json!(mode));
    }
    if let Some(auto) = row.auto_compact {
        obj.insert("auto_compact".into(), json!(auto != 0));
    }
    if let Some(thresh) = row.compact_threshold {
        obj.insert("compact_threshold".into(), json!(thresh));
    }
    let history: Vec<Value> = serde_json::from_str(&row.history_json).unwrap();
    if !history.is_empty() {
        obj.insert("history".into(), Value::Array(history));
    }
    if let Some(usage) = row.usage_json {
        obj.insert("usage".into(), serde_json::from_str(&usage).unwrap());
    }
    Value::Object(obj)
}
fn body(request: &str) -> Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[test]
fn reopen_delivers_pending_completion_once_across_cli_processes() {
    let folder = tempfile::tempdir().unwrap();
    let store = folder.path().join("store");
    let fixture = Fixture::new(2);
    let id = create(&store, &fixture.endpoint, "10");
    let conn = rusqlite::Connection::open(store.join("tars.db")).unwrap();
    // Simulate exit after the event commit but before its first delivery.
    let marker = "durable-completion-719";
    let payload = json!({
        "command_id": "cmd-719", "command": "echo done", "status": "exited",
        "exit_code": 0, "summary_text": marker, "total_bytes": marker.len(), "truncated": false
    });
    conn.execute(
        "INSERT INTO agent_events(session_id,target_agent_id,priority,source_kind,source_id,
         wake_policy,payload_json,state,created_at_ms) VALUES
         (?1,?1,'normal','background_command','cmd-719','wake_if_idle',?2,'pending',1)",
        rusqlite::params![id, payload.to_string()],
    )
    .unwrap();
    for input in ["explicit resume", "continue after delivery"] {
        fixture.answer("confirmed");
        let output = finished(spawn(&mut run(&store, &id, input)));
        assert!(output.status.success(), "{output:?}");
        assert_eq!(report(&output)["saved"], true);
        let request = body(&fixture.request()).to_string();
        assert!(request.contains(input));
        // History retains the original notification. A duplicate would occur twice.
        assert_eq!(request.matches(marker).count(), 1);
        let saved = record(&store, &id);
        assert_eq!(saved["context"].to_string().matches(marker).count(), 1);
        let state: String = conn
            .query_row(
                "SELECT state FROM agent_events WHERE session_id=?1 AND source_id='cmd-719'",
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "delivered");
    }
}

#[test]
fn create_t1_close_reopen_t2_preserve_definition_identity_and_block_ids() {
    let folder = tempfile::tempdir().unwrap();
    let store = folder.path().join("store");
    let fixture = Fixture::new(2);
    // Responses are queued so an unexpected create-time request cannot hang.
    fixture.answer("first answer");
    let id = create(&store, &fixture.endpoint, "10");
    assert!(
        fixture
            .requests
            .recv_timeout(Duration::from_millis(100))
            .is_err(),
        "create called model"
    );
    let original = record(&store, &id);
    let original_blocks = original["context"]["blocks"].as_array().unwrap();
    assert_eq!(original_blocks.len(), 3);
    assert_eq!(original_blocks[0]["meta"]["source"], "tars:prelude:base");
    assert_eq!(original_blocks[1]["meta"]["source"], "tars:prelude:agents");
    assert_eq!(original_blocks[2]["meta"]["source"], "tars:prelude:env");
    assert_eq!(
        original["definition"]["credential"],
        json!({"environment":"TARS_TEST_KEY"})
    );
    let first = finished(spawn(&mut run(&store, &id, "T1 input")));
    assert!(first.status.success(), "{first:?}");
    let first_report = report(&first);
    assert_eq!(first_report["conversation_id"], id);
    assert_eq!(first_report["status"], "completed");
    assert_eq!(first_report["kind"], "completed");
    assert_eq!(first_report["text"], "first answer");
    assert_eq!(first_report["saved"], true);
    assert_eq!(first_report["revision"], 2);
    let first_request = fixture.request();
    assert!(first_request.contains("authorization: Bearer fixture-secret"));
    assert_eq!(body(&first_request)["model"], "saved-fixture-model");
    let first_record = record(&store, &id);
    assert_eq!(first_record["definition"], original["definition"]);
    let first_blocks = first_record["context"]["blocks"].as_array().unwrap();
    assert_eq!(first_blocks.len(), 6);
    assert_eq!(&first_blocks[..3], original_blocks);
    let invalid = run(&store, &id, "attempt override")
        .args(["--model", "different"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(fixture.requests.try_recv().is_err());
    fixture.answer("second answer");
    let second = finished(spawn(
        run(&store, &id, "T2 input").env("TARS_TEST_KEY", "reopened-fixture-key"),
    ));
    assert!(second.status.success(), "{second:?}");
    let second_report = report(&second);
    assert_eq!(second_report["conversation_id"], id);
    assert_eq!(second_report["revision"], 3);
    assert_eq!(second_report["saved"], true);
    assert_ne!(first_report["work_id"], second_report["work_id"]);
    let second_request = fixture.request();
    assert!(second_request.contains("authorization: Bearer reopened-fixture-key"));
    let second_body = body(&second_request);
    assert_eq!(second_body["model"], "saved-fixture-model");
    assert!(second_body.to_string().contains("T1 input"));
    assert!(second_body.to_string().contains("first answer"));
    assert!(second_body.to_string().contains("T2 input"));
    let second_record = record(&store, &id);
    assert_eq!(second_record["definition"], original["definition"]);
    let second_blocks = second_record["context"]["blocks"].as_array().unwrap();
    assert_eq!(second_blocks.len(), 8);
    assert_eq!(&second_blocks[..6], first_blocks);
    assert!(second_record.get("usage").is_some());
    assert_eq!(second_record.as_object().unwrap().len(), 9); // No request keys/results/execution archive.
    let listed = command(&store, "list").output().unwrap();
    assert!(listed.status.success());
    let listed = report(&listed);
    assert_eq!(listed["sessions"][0]["active"], false);
    assert_eq!(listed["sessions"][0]["revision"], 3);
}

#[test]
fn real_running_process_excludes_second_process_and_list_reports_active() {
    let folder = tempfile::tempdir().unwrap();
    let store = folder.path().join("store");
    let fixture = Fixture::new(1);
    let id = create(&store, &fixture.endpoint, "10");
    let child = spawn(&mut run(&store, &id, "owner input"));
    fixture.request();
    let listed = command(&store, "list").output().unwrap();
    assert!(listed.status.success());
    assert_eq!(report(&listed)["sessions"][0]["active"], true);
    let rejected = run(&store, &id, "second process input").output().unwrap();
    assert_eq!(rejected.status.code(), Some(1), "{rejected:?}");
    let rejected = report(&rejected);
    assert_eq!(rejected["status"], "not_started");
    assert!(rejected["work_id"].is_null());
    assert!(rejected["error"].as_str().unwrap().contains("occupied"));
    assert!(fixture.requests.try_recv().is_err());
    fixture.answer("owner answer");
    let output = finished(child);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report(&output)["saved"], true);
    assert_eq!(
        record(&store, &id)["context"]["blocks"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
}

#[test]
fn failed_model_and_timeout_keep_input_and_confirm_saved_revision() {
    for (timeout, reply, code, status, kind) in [
        (
            "10",
            Some((401, json!({"error":KEY}))),
            1,
            "failed",
            "model_failed",
        ),
        ("1", None, 124, "timed_out", "timed_out"),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let store = folder.path().join("store");
        let fixture = Fixture::new(1);
        let id = create(&store, &fixture.endpoint, timeout);
        let child = spawn(&mut run(&store, &id, "keep actual input"));
        fixture.request();
        if let Some(reply) = reply {
            fixture.responses.send(reply).unwrap();
        }
        let output = finished(child);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let result = report(&output);
        assert_eq!(result["status"], status);
        assert_eq!(result["kind"], kind);
        assert_eq!(result["saved"], true);
        assert_eq!(result["revision"], 2);
        assert!(result["save_error"].is_null());
        let saved = record(&store, &id);
        assert_eq!(saved["context"]["blocks"].as_array().unwrap().len(), 5);
        assert!(saved.to_string().contains("keep actual input"));
    }
}

#[cfg(unix)]
#[test]
fn ctrl_c_still_saves_materials_and_closes_before_process_exit() {
    let folder = tempfile::tempdir().unwrap();
    let store = folder.path().join("store");
    let fixture = Fixture::new(1);
    let id = create(&store, &fixture.endpoint, "10");
    let child = spawn(&mut run(&store, &id, "cancel actual input"));
    fixture.request();
    assert!(
        Command::new("kill")
            .args(["-s", "INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let output = finished(child);
    assert_eq!(output.status.code(), Some(130), "{output:?}");
    let result = report(&output);
    assert_eq!(result["status"], "cancelled");
    assert_eq!(result["kind"], "cancelled");
    assert_eq!(result["saved"], true);
    assert_eq!(result["revision"], 2);
    assert_eq!(
        record(&store, &id)["context"]["blocks"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    let listed = command(&store, "list").output().unwrap();
    assert_eq!(report(&listed)["sessions"][0]["active"], false);
}

#[cfg(unix)]
#[test]
fn second_sigint_abandons_a_blocked_save_and_exports_importable_recovery() {
    let folder = tempfile::tempdir().unwrap();
    let store = folder.path().join("store");
    let recovery = folder.path().join("recovery");
    std::fs::create_dir(&recovery).unwrap();
    let fixture = Fixture::new(1);
    let id = create(&store, &fixture.endpoint, "10");
    let (mut child, stderr) = capture_stderr(spawn(
        run(&store, &id, "blocked save input")
            .arg("--recovery-dir")
            .arg(&recovery),
    ));
    fixture.request();
    let conn = rusqlite::Connection::open(store.join("tars.db")).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
    fixture.answer("blocked but returned answer");
    fixture.wait_answered();
    // Wait for client TCP FIN (`wait_answered`), then briefly poll in 5ms increments so the
    // child enters the blocked SQLite commit before the first SIGINT arrives.
    for _ in 0..4 {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    interrupt_until_prompt(&child, &stderr);
    assert!(
        child.try_wait().unwrap().is_none(),
        "first SIGINT must not exit"
    );
    interrupt(&child);
    let output = finished(child);
    let _ = conn.execute_batch("ROLLBACK;");
    drop(conn);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let result = report(&output);
    assert_eq!(result["save_wait_abandoned"], true);
    assert_eq!(result["saved"], false);
    assert_eq!(result["recovery_importable"], true);
    let path = Path::new(result["recovery_file"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), recovery);
    let materials = tars_app::material::load(path).unwrap();
    assert_eq!(materials.blocks().len(), 6);

    let imported_store = folder.path().join("imported");
    let imported = tars_bin()
        .args([
            "session",
            "create",
            "--no-config",
            "--store",
            imported_store.to_str().unwrap(),
            "--json",
            "--provider",
            "openai-chat",
            "--model",
            "imported-model",
            "--api-key-env",
            "TARS_TEST_KEY",
            "--load",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(imported.status.success(), "{imported:?}");
}

#[cfg(unix)]
fn capture_stderr(mut child: Child) -> (Child, mpsc::Receiver<String>) {
    use std::io::BufRead;
    let stderr = child.stderr.take().expect("piped stderr");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    (child, rx)
}

#[cfg(unix)]
fn interrupt_until_prompt(child: &Child, stderr: &mpsc::Receiver<String>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        interrupt(child);
        if let Ok(line) = stderr.recv_timeout(Duration::from_secs(1))
            && line.contains("press Ctrl-C again")
        {
            return;
        }
    }
    panic!("saving prompt did not appear");
}

#[cfg(unix)]
fn interrupt(child: &Child) {
    assert!(
        Command::new("kill")
            .args(["-s", "INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
}
