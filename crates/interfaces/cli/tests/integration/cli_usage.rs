use serde_json::{Value, json};
use std::fs;
use std::process::Command;

use crate::tools;

fn run_json(workspace: &std::path::Path, endpoint: &str, tools: &str) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_tars"))
        .args([
            "run",
            "--no-config",
            "--provider",
            "openai-chat",
            "--model",
            "fixture-model",
            "--api-key-env",
            "PATH",
            "--endpoint",
            endpoint,
            "--workspace",
        ])
        .arg(workspace)
        .args(["--tools", tools, "--input", "read recovery.rs", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn workspace(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let workspace = dir.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    fs::write(workspace.join("recovery.rs"), "line1\nline2\nline3\n").unwrap();
    workspace
}

#[test]
fn us09_tars_run_json_reports_the_work_of_a_two_round_tool_loop() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = workspace(&dir);
    // OpenAI Chat reports prompt tokens including cached ones; TARS gets the
    // uncached input as prompt - cached. Only the second round reports reasoning.
    let responses = vec![
        tools::with_chat_usage(
            tools::tool(
                "openai-chat",
                "read_file",
                json!({"path": "recovery.rs", "start_line": 1, "max_lines": 2}),
                "call_1",
            ),
            json!({"prompt_tokens": 55, "completion_tokens": 10, "total_tokens": 65,
                "prompt_tokens_details": {"cached_tokens": 5}}),
        ),
        tools::with_chat_usage(
            tools::answer_with_text("openai-chat", "done reading file"),
            json!({"prompt_tokens": 70, "completion_tokens": 15, "total_tokens": 85,
                "prompt_tokens_details": {"cached_tokens": 10},
                "completion_tokens_details": {"reasoning_tokens": 4}}),
        ),
    ];
    let fixture = tools::Fixture::with_responses("openai-chat", responses);
    let rep = run_json(&workspace, &fixture.endpoint, "read_file");
    assert_eq!(rep["status"], "completed");

    let usage = &rep["usage"];
    assert_eq!(
        usage["calls"],
        json!({"succeeded": 2, "failed": 0, "usage_unreported": 0})
    );
    assert_eq!(usage["model_rounds"], 2);
    assert_eq!(usage["input_tokens"], 110);
    assert_eq!(usage["cache_read_tokens"], 15);
    assert!(usage["cache_write_tokens"].is_null());
    assert_eq!(usage["output_tokens"], 25);
    assert_eq!(usage["reasoning_tokens"], 4);
    assert_eq!(usage["prompt_tokens"], 125);
    assert_eq!(usage["total_tokens"], 150);
    assert!((usage["cache_hit_rate"].as_f64().unwrap() - 15.0 / 125.0).abs() < 1e-9);

    assert_eq!(usage["conversation"]["calls"]["succeeded"], 2);
    assert_eq!(usage["conversation"]["total_tokens"], 150);
    assert!(usage["conversation"].get("model_rounds").is_none());
    assert_eq!(usage["compaction"]["calls"]["succeeded"], 0);
    assert!(usage["compaction"]["input_tokens"].is_null());

    let last = &usage["last_call"];
    assert_eq!(last["purpose"], "conversation");
    assert_eq!(last["input_tokens"], 60);
    assert_eq!(last["output_tokens"], 15);
    assert_eq!(last["reasoning_tokens"], 4);
    assert_eq!(last["prompt_tokens"], 70);
    assert!(last["at_unix_ms"].as_u64().unwrap() > 0);
}
