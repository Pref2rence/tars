//! CLI integration tests for `tars doctor`, session short ID / `latest`
//! selector resolution, `tars session export-markdown`, `tars completions`,
//! and dedicated `--help` outputs.

use causa::kernel::{
    BlockContent, BlockMeta, ContentPart, Context, ContextBlock, Role, TextPayload,
    ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
};
use serde_json::{Value, json};
use std::fs;
use std::process::{Command, Output};

const SECRET_TOKEN: &str = "sk-doctor-super-secret-value-987654321";

fn tars_bin() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tars"));
    command
        .env_remove("TARS_CONFIG")
        .env_remove("TARS_HOME")
        .env("TARS_TEST_KEY", SECRET_TOKEN);
    command
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn assert_no_secret(output: &Output) {
    assert!(
        !text(&output.stdout).contains(SECRET_TOKEN),
        "stdout leaked secret: {}",
        text(&output.stdout)
    );
    assert!(
        !text(&output.stderr).contains(SECRET_TOKEN),
        "stderr leaked secret: {}",
        text(&output.stderr)
    );
}

fn json_out(output: &Output) -> Value {
    assert_no_secret(output);
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"))
}

#[test]
fn doctor_cli_reports_ok_fail_invalid_args_and_never_leaks_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let recovery = dir.path().join("recovery");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(&recovery).unwrap();

    let healthy_cfg = dir.path().join("healthy.toml");
    fs::write(
        &healthy_cfg,
        format!(
            "version = 1\nstore = '{}'\nrecovery_dir = '{}'\ndefault_profile = 'ok'\n[profiles.ok]\nprovider = 'openai-chat'\nmodel = 'gpt-4o'\napi_key_env = 'TARS_TEST_KEY'\n",
            store.display(),
            recovery.display(),
        ),
    )
    .unwrap();

    // Healthy config exits 0 in both text and --json modes and never echoes secret value.
    let ok_text = tars_bin()
        .args(["doctor", "--config"])
        .arg(&healthy_cfg)
        .output()
        .unwrap();
    assert!(ok_text.status.success(), "{ok_text:?}");
    assert_no_secret(&ok_text);
    let stdout = text(&ok_text.stdout);
    assert!(stdout.contains("[ok] [runtime] TARS:"), "{stdout}");
    assert!(stdout.contains("Summary:"), "{stdout}");
    assert!(stdout.contains("0 fail"), "{stdout}");

    let ok_json = tars_bin()
        .args(["doctor", "--config"])
        .arg(&healthy_cfg)
        .arg("--json")
        .output()
        .unwrap();
    assert!(ok_json.status.success(), "{ok_json:?}");
    let val = json_out(&ok_json);
    assert!(val["ok"].as_u64().unwrap() > 0);
    assert_eq!(val["fail"], 0);
    let items = val["items"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|item| item["category"] == "credentials" && item["status"] == "ok")
    );

    // Fail condition: Anthropic profile missing max_tokens and missing env var -> exit 1.
    let bad_cfg = dir.path().join("bad.toml");
    fs::write(
        &bad_cfg,
        format!(
            "version = 1\nstore = '{}'\nrecovery_dir = '{}'\ndefault_profile = 'bad'\n[profiles.bad]\nprovider = 'anthropic'\nmodel = 'claude-sonnet-4'\napi_key_env = 'TARS_MISSING_CRED_FOR_DOCTOR'\n",
            store.display(),
            recovery.display(),
        ),
    )
    .unwrap();

    let fail_text = tars_bin()
        .env_remove("TARS_MISSING_CRED_FOR_DOCTOR")
        .args(["doctor", "--config"])
        .arg(&bad_cfg)
        .output()
        .unwrap();
    assert_eq!(fail_text.status.code(), Some(1), "{fail_text:?}");
    assert_no_secret(&fail_text);
    assert!(text(&fail_text.stdout).contains("[fail]"), "{fail_text:?}");

    let fail_json = tars_bin()
        .env_remove("TARS_MISSING_CRED_FOR_DOCTOR")
        .args(["doctor", "--config"])
        .arg(&bad_cfg)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(fail_json.status.code(), Some(1), "{fail_json:?}");
    let fail_val = json_out(&fail_json);
    assert!(fail_val["fail"].as_u64().unwrap() >= 2, "{fail_val}");

    // Non-existent config file exits 1.
    let missing_cfg = tars_bin()
        .args(["doctor", "--config", "/nonexistent/tars-doctor.toml"])
        .output()
        .unwrap();
    assert_eq!(missing_cfg.status.code(), Some(1));

    // Invalid CLI flags exit 2 with precise diagnostics.
    for (args, expected) in [
        (vec!["doctor", "--bogus"], "unknown option: --bogus"),
        (
            vec!["doctor", "--config", "a.toml", "--no-config"],
            "--config and --no-config are mutually exclusive",
        ),
        (
            vec!["doctor", "--profile"],
            "option --profile requires a value",
        ),
        (
            vec!["doctor", "--store", ""],
            "option --store must not be empty",
        ),
        (
            vec!["doctor", "extra"],
            "unexpected positional argument: extra",
        ),
    ] {
        let out = tars_bin().args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty());
        assert!(
            text(&out.stderr).contains(expected),
            "{args:?}: stderr={}",
            text(&out.stderr)
        );
    }
}

#[test]
fn export_markdown_supports_stdout_file_last_agent_dynamic_fences_and_unreadable_records() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let conv_id = "01940000-0000-7000-8000-000000000010";
    let child_id = "01940000-0000-7000-8000-000000000020";
    let hist_id = "01940000-0000-7000-8000-000000000030";

    // Import a legacy session with 1 history record so we can test both clean expansion
    // and unreadable history records.
    let call_id = causa::runtime::new_block_id();
    let res_id = causa::runtime::new_block_id();
    let orig_user = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::User,
            parts: vec![ContentPart::Text(TextPayload::new("archived question"))],
        },
        BlockMeta::default(),
    );
    let brief_block = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![ContentPart::Text(TextPayload::new("summary brief"))],
        },
        BlockMeta::from_source(tars_context::compact::SUMMARY_SOURCE),
    );
    let prelude_block = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::System,
            parts: vec![ContentPart::Text(TextPayload::new("INTERNAL PRELUDE"))],
        },
        BlockMeta::from_source(tars_context::prelude::PRELUDE_BASE_SOURCE),
    );
    let live_user = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::User,
            parts: vec![ContentPart::Text(TextPayload::new("show fence test"))],
        },
        BlockMeta::default(),
    );
    let call_block = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "read_file",
            json!({ "path": "demo.md" }),
        )),
        BlockMeta::default(),
    );
    let res_block = ContextBlock::new(
        res_id,
        BlockContent::ToolResult(ToolResultPayload::new(
            call_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(json!("before\n```\ninner\n```\nafter")),
        )),
        BlockMeta::default(),
    );

    let history_doc = json!({
        "format": "tars-history-v1.2",
        "conversation_id": conv_id,
        "record_id": hist_id,
        "created_at_ms": 500,
        "trigger": "auto",
        "kind": "summarize",
        "estimate_before": 500,
        "estimate_after": 100,
        "replacements": [{
            "range": { "start": 0, "end": 1 },
            "originals": [orig_user],
            "inserted_ids": [brief_block.id()],
        }],
    });
    let legacy_json = json!({
        "format": "tars-session-v2.4",
        "conversation_id": conv_id,
        "revision": 2,
        "last_commit_id": "01940000-0000-7000-8000-000000000011",
        "title": "Markdown Demo",
        "updated_at_ms": 1700000000000i64,
        "definition": {
            "provider": "openai-chat",
            "model": "root-model",
            "endpoint": null,
            "credential": { "environment": "TARS_TEST_KEY" },
            "work_timeout_secs": null,
            "retained_work_capacity": 16,
            "max_model_rounds": 8,
            "max_tool_calls": 4,
            "workspace_root": null,
            "tools": [],
            "tool_limits": {
                "max_concurrent_operations": 4,
                "call_timeout_secs": 10,
                "max_output_bytes": 65536,
                "max_directory_entries": 200,
                "max_file_scan_bytes": 2097152,
                "max_search_files": 1000,
                "max_search_depth": 32,
                "max_search_scan_bytes": 8388608,
                "max_search_matches": 200
            }
        },
        "context": { "blocks": [prelude_block, brief_block, live_user, call_block, res_block] },
        "history": [{
            "record_id": hist_id,
            "created_at_ms": 500,
            "trigger": "auto",
            "kind": "summarize",
            "removed_block_count": 1,
            "inserted_block_ids": [brief_block.id()]
        }]
    });

    let legacy_dir = dir.path().join("legacy");
    let legacy_hist_dir = legacy_dir.join(format!("{conv_id}.history"));
    fs::create_dir_all(&legacy_hist_dir).unwrap();
    let legacy_record = legacy_dir.join(format!("{conv_id}.json"));
    fs::write(&legacy_record, serde_json::to_vec(&legacy_json).unwrap()).unwrap();
    fs::write(
        legacy_hist_dir.join(format!("{hist_id}.json")),
        serde_json::to_vec(&history_doc).unwrap(),
    )
    .unwrap();

    let import_out = tars_bin()
        .args(["session", "import-legacy", "--no-config", "--record"])
        .arg(&legacy_record)
        .arg("--store")
        .arg(&store)
        .output()
        .unwrap();
    assert!(import_out.status.success(), "{import_out:?}");

    // Insert a child agent with its own frozen model and conversation blocks.
    let conn = rusqlite::Connection::open(store.join("tars.db")).unwrap();
    let root_def_json: String = conn
        .query_row(
            "SELECT definition_json FROM agents WHERE session_id = ?1 AND agent_id = ?1",
            rusqlite::params![conv_id],
            |r| r.get(0),
        )
        .unwrap();
    let mut child_def: Value = serde_json::from_str(&root_def_json).unwrap();
    child_def["model"] = json!("child-specialist-model");
    let child_ctx = Context::from_blocks(vec![
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![ContentPart::Text(TextPayload::new("child inspect prompt"))],
            },
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![ContentPart::Text(TextPayload::new("child inspect answer"))],
            },
            BlockMeta::default(),
        ),
    ])
    .unwrap();
    conn.execute(
        "INSERT INTO agents (session_id, agent_id, name, preset_name, interaction, definition_json, material_revision, context_json, history_index_json, created_at_ms, updated_at_ms)
         VALUES (?1, ?2, 'specialist', 'explore', 'reusable', ?3, 1, ?4, '[]', 1000, 1000)",
        rusqlite::params![
            conv_id,
            child_id,
            child_def.to_string(),
            serde_json::to_string(&child_ctx).unwrap(),
        ],
    )
    .unwrap();
    drop(conn);

    // 1. stdout text mode: skips prelude, expands history, uses dynamic 4-backtick fence for ``` in tool output.
    let md_stdout = tars_bin()
        .args([
            "session",
            "export-markdown",
            "01940000",
            "--no-config",
            "--store",
        ])
        .arg(&store)
        .output()
        .unwrap();
    assert!(md_stdout.status.success(), "{md_stdout:?}");
    let md = text(&md_stdout.stdout);
    assert!(md.starts_with("# Markdown Demo\n"), "{md}");
    assert!(md.contains("- **Model:** `root-model`\n"), "{md}");
    assert!(!md.contains("INTERNAL PRELUDE"), "{md}");
    assert!(md.contains("archived question"), "{md}");
    assert!(
        md.contains("````text\nbefore\n```\ninner\n```\nafter\n````\n"),
        "{md}"
    );

    // 2. stdout --json mode.
    let md_json = tars_bin()
        .args([
            "session",
            "export-markdown",
            "latest",
            "--no-config",
            "--store",
        ])
        .arg(&store)
        .arg("--json")
        .output()
        .unwrap();
    assert!(md_json.status.success(), "{md_json:?}");
    let json_val = json_out(&md_json);
    assert_eq!(json_val["status"], "exported");
    assert_eq!(json_val["conversation_id"], conv_id);
    assert!(json_val["agent"].is_null());
    assert_eq!(json_val["unreadable_records"], 0);
    assert!(
        json_val["markdown"]
            .as_str()
            .unwrap()
            .contains("Markdown Demo")
    );

    // 3. --last 1 restricts blocks exported.
    let md_last = tars_bin()
        .args([
            "session",
            "export-markdown",
            conv_id,
            "--last",
            "1",
            "--no-config",
            "--store",
        ])
        .arg(&store)
        .output()
        .unwrap();
    assert!(md_last.status.success(), "{md_last:?}");
    let last_text = text(&md_last.stdout);
    assert!(last_text.contains("### Tool Result (ok)"), "{last_text}");
    assert!(!last_text.contains("archived question"), "{last_text}");

    // Invalid --last 0 exits 2.
    let bad_last = tars_bin()
        .args([
            "session",
            "export-markdown",
            conv_id,
            "--last",
            "0",
            "--no-config",
            "--store",
        ])
        .arg(&store)
        .output()
        .unwrap();
    assert_eq!(bad_last.status.code(), Some(2));

    // 4. --agent <child> exports child conversation with child's model & agent label.
    let md_child = tars_bin()
        .args([
            "session",
            "export-markdown",
            conv_id,
            "--agent",
            "specialist",
            "--no-config",
            "--store",
        ])
        .arg(&store)
        .arg("--json")
        .output()
        .unwrap();
    assert!(md_child.status.success(), "{md_child:?}");
    let child_val = json_out(&md_child);
    assert_eq!(child_val["agent"], "specialist");
    let child_md = child_val["markdown"].as_str().unwrap();
    assert!(
        child_md.contains("- **Model:** `child-specialist-model`\n"),
        "{child_md}"
    );
    assert!(child_md.contains("- **Agent:** specialist\n"), "{child_md}");
    assert!(child_md.contains("child inspect prompt"), "{child_md}");
    assert!(child_md.contains("child inspect answer"), "{child_md}");

    // 5. --output <new-file> text & --json, plus refusing existing file without overwriting.
    let out_file_text = dir.path().join("exported.md");
    let file_text_res = tars_bin()
        .args([
            "session",
            "export-markdown",
            conv_id,
            "--no-config",
            "--store",
        ])
        .arg(&store)
        .arg("--output")
        .arg(&out_file_text)
        .output()
        .unwrap();
    assert!(file_text_res.status.success(), "{file_text_res:?}");
    assert_eq!(
        text(&file_text_res.stdout),
        format!("{}\n", out_file_text.display())
    );
    assert!(
        fs::read_to_string(&out_file_text)
            .unwrap()
            .contains("Markdown Demo")
    );

    let out_file_json = dir.path().join("exported-json.md");
    let file_json_res = tars_bin()
        .args([
            "session",
            "export-markdown",
            conv_id,
            "--no-config",
            "--store",
        ])
        .arg(&store)
        .arg("--output")
        .arg(&out_file_json)
        .arg("--json")
        .output()
        .unwrap();
    assert!(file_json_res.status.success(), "{file_json_res:?}");
    let fj_val = json_out(&file_json_res);
    assert_eq!(fj_val["status"], "exported");
    assert_eq!(fj_val["path"], out_file_json.to_str().unwrap());

    // Refuses overwrite of existing file and exits 1.
    fs::write(&out_file_text, "sentinel content").unwrap();
    let overwrite_err = tars_bin()
        .args([
            "session",
            "export-markdown",
            conv_id,
            "--no-config",
            "--store",
        ])
        .arg(&store)
        .arg("--output")
        .arg(&out_file_text)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(overwrite_err.status.code(), Some(1), "{overwrite_err:?}");
    assert!(
        json_out(&overwrite_err)["error"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );
    assert_eq!(
        fs::read_to_string(&out_file_text).unwrap(),
        "sentinel content"
    );

    // 6. Corrupt history record exits 1 after outputting readable content and reporting unreadable record on stderr.
    let conn = rusqlite::Connection::open(store.join("tars.db")).unwrap();
    conn.execute(
        "UPDATE history_records SET document_json = 'corrupt-json' WHERE session_id = ?1 AND record_id = ?2",
        rusqlite::params![conv_id, hist_id],
    )
    .unwrap();
    drop(conn);

    let corrupt_out = tars_bin()
        .args([
            "session",
            "export-markdown",
            conv_id,
            "--no-config",
            "--store",
        ])
        .arg(&store)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(corrupt_out.status.code(), Some(1), "{corrupt_out:?}");
    let corrupt_val = json_out(&corrupt_out);
    assert_eq!(corrupt_val["unreadable_records"], 1);
    assert!(
        corrupt_val["markdown"]
            .as_str()
            .unwrap()
            .contains("show fence test")
    );
    assert!(
        text(&corrupt_out.stderr).contains(hist_id),
        "stderr={}",
        text(&corrupt_out.stderr)
    );
}
