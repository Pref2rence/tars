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
fn ask_mode_non_terminal_write_rejected_without_blocking() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();

    fs::write(workspace.join("sample.txt"), "sample file content\n").unwrap();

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
                "read_file",
                json!({"path": "sample.txt"}),
                "call_2",
            ),
            tools::answer_with_text("openai-chat", "read sample completed"),
        ],
    );

    let child = Command::new(env!("CARGO_BIN_EXE_tars"))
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

    let output = wait_child_bounded(child, Duration::from_secs(10));
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let target_file = workspace.join("out.txt");
    assert!(!target_file.exists(), "target file must not be created");

    let stdout_str = String::from_utf8_lossy(&output.stdout);
    let report: Value = serde_json::from_str(&stdout_str).expect("parse stdout json");
    assert_eq!(report["status"], "completed");
    assert_eq!(report["text"], "model observed write rejection");
    assert!(report["error"].is_null());

    let stderr_str = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr_str.contains("Allow this write? [y/n] "));

    let reqs = fixture.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let second_req = reqs[1].to_string();
    assert!(
        second_req.contains("no confirmation route available"),
        "model second round should show rejected error: {second_req}"
    );
    drop(reqs);

    // The read-only call runs under the same fixture so report keys must match.
    let readonly_child = Command::new(env!("CARGO_BIN_EXE_tars"))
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
            "Read the sample file",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let readonly_output = wait_child_bounded(readonly_child, Duration::from_secs(10));
    assert!(
        readonly_output.status.success(),
        "readonly stderr: {}",
        String::from_utf8_lossy(&readonly_output.stderr)
    );
    let readonly_stdout = String::from_utf8_lossy(&readonly_output.stdout);
    let readonly_report: Value =
        serde_json::from_str(&readonly_stdout).expect("parse readonly json");

    let write_keys: std::collections::BTreeSet<_> = report
        .as_object()
        .expect("report is object")
        .keys()
        .cloned()
        .collect();
    let readonly_keys: std::collections::BTreeSet<_> = readonly_report
        .as_object()
        .expect("readonly report is object")
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        write_keys, readonly_keys,
        "top-level keys of rejected write report must match readonly run report"
    );
}

#[test]
fn accept_edits_mode_executes_write_without_asking() {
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
                json!({"path": "accepted.txt", "content": "written by workspace-access"}),
                "call_1",
            ),
            tools::answer_with_text("openai-chat", "write succeeded"),
        ],
    );

    let child = Command::new(env!("CARGO_BIN_EXE_tars"))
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

    let output = wait_child_bounded(child, Duration::from_secs(10));
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let target_file = workspace.join("accepted.txt");
    assert!(target_file.exists(), "target file must be created");
    assert_eq!(
        fs::read_to_string(target_file).unwrap(),
        "written by workspace-access"
    );

    let stderr_str = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr_str.contains("Allow this write? [y/n] "));
}

#[test]
fn read_only_mode_rejects_with_mode_name() {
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
                json!({"path": "readonly.txt", "content": "should fail"}),
                "call_1",
            ),
            tools::answer_with_text("openai-chat", "write was read-only rejected"),
        ],
    );

    let child = Command::new(env!("CARGO_BIN_EXE_tars"))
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
            "read-only",
            "--input",
            "Write file in read-only",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let output = wait_child_bounded(child, Duration::from_secs(10));
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let target_file = workspace.join("readonly.txt");
    assert!(!target_file.exists(), "readonly write must not create file");

    let reqs = fixture.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let second_req = reqs[1].to_string();
    assert!(
        second_req.contains("read-only"),
        "rejection should include mode name 'read-only': {second_req}"
    );
}

#[test]
fn session_lifecycle_full_access_reverts_to_ask_on_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let store = temp.path().join("store");
    fs::create_dir_all(&store).unwrap();

    let fixture = tools::Fixture::with_responses(
        "openai-chat",
        vec![
            // Run 1: write under full-access
            tools::tool(
                "openai-chat",
                "write_file",
                json!({"path": "fa.txt", "content": "written in full-access"}),
                "call_1",
            ),
            tools::answer_with_text("openai-chat", "fa done"),
            // Run 2: reopen without flags reverts full-access to ask, so a
            // non-terminal write is rejected.
            tools::tool(
                "openai-chat",
                "write_file",
                json!({"path": "revert.txt", "content": "should be rejected"}),
                "call_2",
            ),
            tools::answer_with_text("openai-chat", "reopen rejection handled"),
        ],
    );

    let out = Command::new(env!("CARGO_BIN_EXE_tars"))
        .args([
            "session",
            "create",
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--provider",
            "openai-chat",
            "--model",
            "m",
            "--api-key-env",
            "PATH",
            "--endpoint",
            &fixture.endpoint,
            "--workspace",
            workspace.to_str().unwrap(),
            "--tools",
            "read_file,write_file",
            "--permission-mode",
            "ask",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = rep["conversation_id"].as_str().unwrap().to_owned();

    let child1 = Command::new(env!("CARGO_BIN_EXE_tars"))
        .args([
            "session",
            "run",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--permission-mode",
            "full-access",
            "--input",
            "run full-access",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let out1 = wait_child_bounded(child1, Duration::from_secs(10));
    assert!(
        out1.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(workspace.join("fa.txt").exists());

    let perm_mode: Option<String> = {
        let conn = rusqlite::Connection::open(store.join("tars.db")).unwrap();
        conn.query_row(
            "SELECT permission_mode FROM sessions WHERE session_id = ?1",
            rusqlite::params![&id],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!(perm_mode.as_deref(), Some("full-access"));

    // Reopen without flags: full-access reverts to ask, so the write is rejected.
    let child2 = Command::new(env!("CARGO_BIN_EXE_tars"))
        .args([
            "session",
            "run",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--input",
            "reopen run",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let out2 = wait_child_bounded(child2, Duration::from_secs(10));
    assert!(
        out2.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(
        !workspace.join("revert.txt").exists(),
        "write must be rejected under reverted ask mode"
    );

    let reqs = fixture.requests.lock().unwrap();
    assert_eq!(reqs.len(), 4);
    let last_req = reqs[3].to_string();
    assert!(
        last_req.contains("no confirmation route available"),
        "reverted ask mode must report no confirmation route available: {last_req}"
    );
}
