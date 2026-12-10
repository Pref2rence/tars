use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::sse;

fn server(status: u16, body: Value, delay: Duration) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/fixture", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut socket = sse::accept_post(&listener).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut bytes = vec![];
        let split = loop {
            let mut chunk = [0; 4096];
            let count = socket.read(&mut chunk).unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&chunk[..count]);
            if let Some(index) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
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
        tx.send(String::from_utf8(bytes).unwrap()).unwrap();
        std::thread::sleep(delay);
        let (content_type, body) = sse::reply(status, body);
        let _ = write!(
            socket,
            "HTTP/1.1 {status} Fixture\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    });
    (endpoint, rx)
}

fn command(provider: &str, endpoint: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tars"));
    command
        .env_remove("TARS_CONFIG")
        .env_remove("TARS_HOME")
        .args([
            "run",
            "--no-config",
            "--provider",
            provider,
            "--model",
            "fixture-model",
            "--api-key-env",
            "TARS_TEST_KEY",
            "--endpoint",
            endpoint,
        ])
        .env("TARS_TEST_KEY", "fixture-secret");
    if provider == "anthropic" {
        command.args(["--max-tokens", "1024"]);
    }
    command
}
fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"))
}
fn chat() -> Value {
    json!({"choices":[{"message":{"role":"assistant","content":"fixture answer"},"finish_reason":"stop"}]})
}

#[test]
fn actual_provider_protocols_receive_selected_model_input_and_credentials() {
    for (provider, body, header) in [
        (
            "openai-chat",
            chat(),
            "authorization: Bearer fixture-secret",
        ),
        (
            "openai-responses",
            json!({"status":"completed", "output":[{"type":"message", "role":"assistant", "content":[{"type":"output_text","text":"fixture answer"}]}]}),
            "authorization: Bearer fixture-secret",
        ),
        (
            "anthropic",
            json!({"content":[{"type":"text","text":"fixture answer"}],"stop_reason":"end_turn"}),
            "x-api-key: fixture-secret",
        ),
    ] {
        let (endpoint, requests) = server(200, body, Duration::ZERO);
        let output = command(provider, &endpoint)
            .args(["--input", "user question", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let report = report(&output);
        assert_eq!(report["status"], "completed");
        assert_eq!(report["kind"], "completed");
        assert_eq!(report["text"], "fixture answer");
        assert_eq!(report["saved"], false);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("fixture-secret"));
        let request = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(request.starts_with("POST /fixture HTTP/1.1"));
        assert!(request.contains(header), "{request}");
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["model"], "fixture-model");
        assert_eq!(body["stream"], true);
        assert!(body.to_string().contains("user question"));
        let tool_names: Vec<&str> = body["tools"]
            .as_array()
            .expect("default collaboration tools declared")
            .iter()
            .map(|tool| {
                tool["name"]
                    .as_str()
                    .or_else(|| tool["function"]["name"].as_str())
                    .expect("tool name")
            })
            .collect();
        assert_eq!(
            tool_names,
            vec!["spawn_agent", "message_agent", "read_agent", "cancel_agent"]
        );
    }
}

#[test]
fn provider_failure_and_deadline_save_actual_input_with_distinct_exit_codes() {
    for (status, body, delay, exit, state, kind) in [
        (
            401,
            json!({"error":"fixture-secret"}),
            Duration::ZERO,
            1,
            "failed",
            "model_failed",
        ),
        (
            200,
            chat(),
            Duration::from_secs(2),
            124,
            "timed_out",
            "timed_out",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("material.json");
        let (endpoint, requests) = server(status, body, delay);
        let output = command("openai-chat", &endpoint)
            .args([
                "--input",
                "keep me",
                "--json",
                "--timeout-secs",
                "1",
                "--save",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(exit), "{output:?}");
        let report = report(&output);
        assert_eq!(report["status"], state);
        assert_eq!(report["kind"], kind);
        assert_eq!(report["saved"], true);
        assert_eq!(tars_app::material::load(&path).unwrap().blocks().len(), 5);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture-secret"));
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}

#[test]
fn malformed_options_and_missing_configuration_do_not_start_execution() {
    for args in [
        vec![],
        vec!["--input", "a", "--stdin"],
        vec!["--input", "a", "--json", "--json"],
        vec!["--input", "a", "--timeout-secs", "0"],
        vec!["--input", "a", "--timeout-secs", "86401"],
    ] {
        let output = command("openai-chat", "http://127.0.0.1:1")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
    }
    let output = command("openai-chat", "http://127.0.0.1:1")
        .env_remove("TARS_TEST_KEY")
        .args(["--input", "a", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(report(&output)["status"], "not_started");
}

#[cfg(unix)]
#[test]
fn ctrl_c_cancels_http_work_and_saves_returned_materials() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cancelled.json");
    let (endpoint, requests) = server(200, chat(), Duration::from_secs(2));
    let child = command("openai-chat", &endpoint)
        .args(["--input", "cancel me", "--json", "--save"])
        .arg(&path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    requests.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        Command::new("kill")
            .args(["-s", "INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130), "{output:?}");
    assert_eq!(report(&output)["status"], "cancelled");
    assert_eq!(report(&output)["kind"], "cancelled");
    assert_eq!(report(&output)["saved"], true);
    assert_eq!(tars_app::material::load(&path).unwrap().blocks().len(), 5);
}
