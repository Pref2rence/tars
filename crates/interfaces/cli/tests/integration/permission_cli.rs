use serde_json::{Value, json};
use std::fs;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use crate::tools;

fn wait_child_bounded(mut child: Child, timeout: Duration) -> Output {
    let start = Instant::now();
    loop {
        match child.try_wait().expect("try_wait failed") {
            Some(_) => return child.wait_with_output().expect("wait_with_output failed"),
            None => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("child process timed out after {timeout:?}");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[test]
fn ask_mode_non_terminal_write_rejected_without_blocking_and_workspace_access_writes_directly() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();

    let fixture = tools::Fixture::with_responses(
        "openai-chat",
        vec![
            tools::tool(
                "openai-chat",
                "write_file",
                json!({"path": "out.txt", "content": "should not exist"}),
                "call_1",
            ),
            tools::answer_with_text("openai-chat", "model observed write rejection"),
            tools::tool(
                "openai-chat",
                "write_file",
                json!({"path": "accepted.txt", "content": "written by workspace-access"}),
                "call_2",
            ),
            tools::answer_with_text("openai-chat", "write succeeded"),
        ],
    );

    // 1. Non-TTY `ask` mode rejects write without blocking on stdin/stderr prompt.
    let ask_child = Command::new(env!("CARGO_BIN_EXE_tars"))
        .args([
            "run",
            "--no-config",
            "--provider",
            "openai-chat",
            "--model",
            "test-model",
            "--api-key-env",
            "PATH",
            "--endpoint",
            &fixture.endpoint,
            "--workspace",
        ])
        .arg(&workspace)
        .args([
            "--tools",
            "read_file,write_file",
            "--permission-mode",
            "ask",
            "--input",
            "Write the file",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let ask_out = wait_child_bounded(ask_child, Duration::from_secs(10));
    assert!(
        ask_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ask_out.stderr)
    );
    assert!(!workspace.join("out.txt").exists());
    let report: Value = serde_json::from_slice(&ask_out.stdout).expect("parse stdout json");
    assert_eq!(report["status"], "completed");
    assert_eq!(report["text"], "model observed write rejection");
    assert!(report["error"].is_null());
    assert!(!String::from_utf8_lossy(&ask_out.stderr).contains("Allow this write? [y/n] "));
    assert!(
        fixture.requests.lock().unwrap()[1]
            .to_string()
            .contains("no confirmation route available")
    );

    // 2. `workspace-access` mode executes write directly without prompting.
    let wa_child = Command::new(env!("CARGO_BIN_EXE_tars"))
        .args([
            "run",
            "--no-config",
            "--provider",
            "openai-chat",
            "--model",
            "test-model",
            "--api-key-env",
            "PATH",
            "--endpoint",
            &fixture.endpoint,
            "--workspace",
        ])
        .arg(&workspace)
        .args([
            "--tools",
            "read_file,write_file",
            "--permission-mode",
            "workspace-access",
            "--input",
            "Write the file",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let wa_out = wait_child_bounded(wa_child, Duration::from_secs(10));
    assert!(
        wa_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&wa_out.stderr)
    );
    assert_eq!(
        fs::read_to_string(workspace.join("accepted.txt")).unwrap(),
        "written by workspace-access"
    );
    assert!(!String::from_utf8_lossy(&wa_out.stderr).contains("Allow this write? [y/n] "));
}
