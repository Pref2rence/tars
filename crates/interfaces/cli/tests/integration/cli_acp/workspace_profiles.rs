//! Deterministic ACP stdio tests for per-cwd `.tars/workspace.toml`, dual trust gate,
//! `replace_all`, orthogonal `session/set_config_option`, `session/load` preservation,
//! and negotiated `tars.dev/workspaceTrust` / `_tars/workspace/trust`.

use super::{Editor, PROVIDER, tools};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};

const BASE_CONTRACT_MARKER: &str = "You are running inside the TARS agent host.";
const REVIEWER_MARKER: &str = "REVIEWER_ONLY_SYSTEM_MARKER_9412";

fn start_with_config(
    config_path: &Path,
    store_dir: &Path,
    temp: Arc<tempfile::TempDir>,
    extra_flags: &[&str],
    capabilities: Value,
) -> (Editor, Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tars"));
    cmd.arg("acp")
        .arg("--config")
        .arg(config_path)
        .arg("--store")
        .arg(store_dir)
        .args(extra_flags)
        .stderr(fs::File::create(temp.path().join("stderr")).unwrap())
        .env("TEST_ACP_KEY", "test-only-secret-token")
        .env("TARS_HOME", temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let output = child.stdout.take().unwrap();
    let (tx, frames) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut editor = Editor {
        child,
        frames,
        temp,
    };
    editor.send(json!({
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": capabilities,
        }
    }));
    let hello = editor.read();
    assert_eq!(hello["result"]["protocolVersion"], 1, "{hello}");
    (editor, hello)
}

fn write_test_config(dir: &Path, endpoint: &str) -> (std::path::PathBuf, String) {
    let path = dir.join("config.toml");
    let content = format!(
        r#"version = 1
default_profile = "primary"

[profiles.primary]
provider = "{PROVIDER}"
model = "model-a"
endpoint = "{endpoint}"
api_key_env = "TEST_ACP_KEY"
max_model_attempts = 1

[profiles.secondary]
provider = "{PROVIDER}"
model = "model-b"
endpoint = "{endpoint}"
api_key_env = "TEST_ACP_KEY"
max_model_attempts = 1
"#
    );
    fs::write(&path, &content).unwrap();
    (path, content)
}

fn runtime_snapshot(e: &mut Editor, req_id: i32, sid: &Value) -> Value {
    e.send(json!({
        "id": req_id,
        "method": "_tars/session/runtime",
        "params": { "sessionId": sid },
    }));
    loop {
        let frame = e.read();
        if frame["id"] == req_id {
            return frame;
        }
    }
}

fn trust_artifact(e: &mut Editor, req_id: i32, sid: &Value, artifact: &str, sha: &str) -> Value {
    e.send(json!({
        "id": req_id,
        "method": "_tars/workspace/trust",
        "params": {
            "sessionId": sid,
            "artifact": artifact,
            "sha256": sha,
        },
    }));
    loop {
        let frame = e.read();
        if frame["id"] == req_id {
            return frame;
        }
    }
}

fn new_session_in(e: &mut Editor, req_id: i32, cwd: &Path) -> Value {
    e.send(json!({
        "id": req_id,
        "method": "session/new",
        "params": { "cwd": cwd, "mcpServers": [] },
    }));
    let frame = e.read();
    assert!(frame["result"]["sessionId"].is_string(), "{frame}");
    frame
}

#[test]
fn workspace_trust_capability_negotiation_and_bounded_summary() {
    let f = tools::Fixture::with_responses(PROVIDER, vec![tools::answer(PROVIDER)]);
    let temp = Arc::new(tempfile::tempdir().unwrap());
    let ws = temp.path().join("ws");
    fs::create_dir_all(ws.join(".tars/agents")).unwrap();
    fs::create_dir_all(ws.join(".tars/commands")).unwrap();
    fs::write(
        ws.join(".tars/workspace.toml"),
        "schema_version = 1\ndefault_profile = \"reviewer\"\n",
    )
    .unwrap();
    fs::write(
        ws.join(".tars/agents/reviewer.md"),
        format!(
            "---\nname: reviewer\ndescription: Reviewer\nsystem_prompt_mode: replace_all\ntools:\n  - read_file\nmodel:\n  profile: primary\n---\n{REVIEWER_MARKER}\n"
        ),
    )
    .unwrap();
    fs::write(ws.join(".tars/commands/hello.md"), "Say hello.\n").unwrap();
    let (cfg_path, _) = write_test_config(temp.path(), &f.endpoint);
    let store_dir = temp.path().join("store");

    // 1. Client WITHOUT tars.dev/workspaceTrust gets -32601 and no workspace field.
    let (mut plain, hello_plain) = start_with_config(
        &cfg_path,
        &store_dir,
        temp.clone(),
        &[],
        json!({ "_meta": { "tars.dev/sessionRuntime": 1 } }),
    );
    assert!(
        hello_plain["result"]["agentCapabilities"]["_meta"]["tars.dev/workspaceTrust"].is_null()
    );
    let sid = new_session_in(&mut plain, 2, &ws)["result"]["sessionId"].clone();
    let snap = runtime_snapshot(&mut plain, 3, &sid);
    assert!(snap["result"]["workspace"].is_null(), "{snap}");
    let denied = trust_artifact(&mut plain, 4, &sid, "workspace_config", &"a".repeat(64));
    assert_eq!(denied["error"]["code"], -32601, "{denied}");
    plain.close();

    // 2. Version 2 is not negotiated.
    let (mut bad_ver, hello_v2) = start_with_config(
        &cfg_path,
        &store_dir,
        temp.clone(),
        &[],
        json!({ "_meta": { "tars.dev/sessionRuntime": 1, "tars.dev/workspaceTrust": 2 } }),
    );
    assert!(hello_v2["result"]["agentCapabilities"]["_meta"]["tars.dev/workspaceTrust"].is_null());
    bad_ver.close();

    // 3. Negotiated client sees bounded trust state, replace_all visibility, no paths/bodies/secrets.
    let (mut rich, hello_rich) = start_with_config(
        &cfg_path,
        &store_dir,
        temp.clone(),
        &[],
        json!({ "_meta": { "tars.dev/sessionRuntime": 1, "tars.dev/workspaceTrust": 1 } }),
    );
    assert_eq!(
        hello_rich["result"]["agentCapabilities"]["_meta"]["tars.dev/workspaceTrust"],
        1
    );
    let sid2 = new_session_in(&mut rich, 2, &ws)["result"]["sessionId"].clone();
    let snap2 = runtime_snapshot(&mut rich, 3, &sid2);
    let raw = snap2.to_string();
    assert!(
        !raw.contains(REVIEWER_MARKER),
        "instruction body leaked: {raw}"
    );
    assert!(
        !raw.contains("test-only-secret-token"),
        "secret leaked: {raw}"
    );
    assert!(
        !raw.contains(ws.to_str().unwrap()),
        "workspace path leaked: {raw}"
    );
    let ws_info = &snap2["result"]["workspace"];
    assert_eq!(ws_info["defaultProfile"], "reviewer", "{snap2}");
    assert_eq!(ws_info["systemPromptMode"], "append", "{snap2}");
    assert_eq!(
        ws_info["artifacts"]["workspaceConfig"]["status"], "untrusted",
        "{snap2}"
    );
    assert_eq!(
        ws_info["artifacts"]["workspaceConfig"]["requiresWorkspaceAgents"], true,
        "{snap2}"
    );
    assert_eq!(
        ws_info["artifacts"]["workspaceConfig"]["active"], false,
        "{snap2}"
    );
    assert_eq!(
        ws_info["artifacts"]["workspaceAgents"]["status"], "untrusted",
        "{snap2}"
    );
    assert_eq!(
        ws_info["artifacts"]["workspaceAgents"]["profiles"][0]["systemPromptMode"], "replace_all",
        "{snap2}"
    );
    assert_eq!(
        ws_info["artifacts"]["workspaceAgents"]["profiles"][0]["tools"],
        json!(["read_file"]),
        "{snap2}"
    );
    assert_eq!(
        ws_info["artifacts"]["workspaceAgents"]["profiles"][0]["modelProfile"], "primary",
        "{snap2}"
    );
    assert_eq!(
        ws_info["artifacts"]["commands"]["status"], "folder-untrusted",
        "{snap2}"
    );
    assert_eq!(ws_info["artifacts"]["commands"]["count"], 1, "{snap2}");
    rich.close();
}

#[test]
fn workspace_profile_dual_gate_orthogonal_switch_and_load_preservation() {
    let f = tools::Fixture::with_responses(
        PROVIDER,
        vec![
            tools::answer_with_text(PROVIDER, "untrusted"),
            tools::answer_with_text(PROVIDER, "config-only"),
            tools::answer_with_text(PROVIDER, "active"),
            tools::answer_with_text(PROVIDER, "switched"),
            tools::answer_with_text(PROVIDER, "modified-new"),
        ],
    );
    let temp = Arc::new(tempfile::tempdir().unwrap());
    let ws = temp.path().join("ws");
    fs::create_dir_all(ws.join(".tars/agents")).unwrap();
    fs::create_dir_all(ws.join(".tars/commands")).unwrap();
    let ws_cfg = "schema_version = 1\ndefault_profile = \"reviewer\"\n";
    let agent_doc = format!(
        "---\nname: reviewer\ndescription: Reviewer\nsystem_prompt_mode: replace_all\ntools:\n  - read_file\nmodel:\n  profile: primary\n---\n{REVIEWER_MARKER}\n"
    );
    fs::write(ws.join(".tars/workspace.toml"), ws_cfg).unwrap();
    fs::write(ws.join(".tars/agents/reviewer.md"), &agent_doc).unwrap();
    fs::write(ws.join(".tars/commands/hello.md"), "Say hello.\n").unwrap();

    let (cfg_path, orig_cfg_text) = write_test_config(temp.path(), &f.endpoint);
    let store_dir = temp.path().join("store");

    // Pre-grant folder-level trust (trusted_workspaces): must NOT activate workspace.toml or agents!
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let host = tars_app::application::SessionHost::new(Some(store_dir.clone()));
        host.trust_workspace_folder(&ws).await.unwrap();
    });

    let (mut e, _) = start_with_config(
        &cfg_path,
        &store_dir,
        temp.clone(),
        &[],
        json!({ "_meta": { "tars.dev/sessionRuntime": 1, "tars.dev/workspaceTrust": 1 } }),
    );

    // 1. Folder-trusted only -> still inactive.
    let sid0 = new_session_in(&mut e, 10, &ws)["result"]["sessionId"].clone();
    let snap0 = runtime_snapshot(&mut e, 11, &sid0);
    assert_eq!(
        snap0["result"]["workspace"]["artifacts"]["commands"]["status"],
        "folder-trusted"
    );
    assert_eq!(
        snap0["result"]["workspace"]["artifacts"]["workspaceConfig"]["status"],
        "untrusted"
    );
    e.prompt(12, &sid0);
    e.finish(12, "end_turn");
    let req0 = f.requests.lock().unwrap()[0].to_string();
    assert!(!req0.contains(REVIEWER_MARKER), "{req0}");
    assert!(req0.contains(BASE_CONTRACT_MARKER), "{req0}");

    // 2. Reject invalid artifact kinds and stale SHA-256 (TOCTOU).
    let bad_kind = trust_artifact(&mut e, 13, &sid0, "trusted_workspaces", &"0".repeat(64));
    assert_eq!(bad_kind["error"]["code"], -32602, "{bad_kind}");
    let stale_sha = trust_artifact(&mut e, 14, &sid0, "workspace_config", &"0".repeat(64));
    assert_eq!(stale_sha["error"]["code"], -32602, "{stale_sha}");

    // 3. Trust workspace_config ONLY -> workspace_agents remains untrusted, dual gate holds.
    let cfg_sha = snap0["result"]["workspace"]["artifacts"]["workspaceConfig"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let agents_sha = snap0["result"]["workspace"]["artifacts"]["workspaceAgents"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let tr_cfg = trust_artifact(&mut e, 15, &sid0, "workspace_config", &cfg_sha);
    assert_eq!(tr_cfg["result"]["status"], "trusted", "{tr_cfg}");
    assert_eq!(tr_cfg["result"]["artifact"], "workspace_config");

    let sid1 = new_session_in(&mut e, 16, &ws)["result"]["sessionId"].clone();
    let snap1 = runtime_snapshot(&mut e, 17, &sid1);
    assert_eq!(
        snap1["result"]["workspace"]["artifacts"]["workspaceConfig"]["status"],
        "trusted"
    );
    assert_eq!(
        snap1["result"]["workspace"]["artifacts"]["workspaceAgents"]["status"],
        "untrusted"
    );
    assert_eq!(
        snap1["result"]["workspace"]["artifacts"]["workspaceConfig"]["active"],
        false
    );
    e.prompt(18, &sid1);
    e.finish(18, "end_turn");
    let req1 = f.requests.lock().unwrap()[1].to_string();
    assert!(!req1.contains(REVIEWER_MARKER), "{req1}");

    // 4. Trust workspace_agents -> both trusted, new session activates replace_all + restricted tools!
    let tr_agents = trust_artifact(&mut e, 19, &sid1, "workspace_agents", &agents_sha);
    assert_eq!(tr_agents["result"]["status"], "trusted", "{tr_agents}");

    let sid_active = new_session_in(&mut e, 20, &ws)["result"]["sessionId"].clone();
    let snap_active = runtime_snapshot(&mut e, 21, &sid_active);
    assert_eq!(
        snap_active["result"]["workspace"]["systemPromptMode"],
        "replace_all"
    );
    assert_eq!(
        snap_active["result"]["workspace"]["artifacts"]["workspaceConfig"]["active"],
        true
    );
    e.prompt(22, &sid_active);
    e.finish(22, "end_turn");
    let req2 = f.requests.lock().unwrap()[2].clone();
    let req2_str = req2.to_string();
    assert!(req2_str.contains(REVIEWER_MARKER), "{req2_str}");
    assert!(!req2_str.contains(BASE_CONTRACT_MARKER), "{req2_str}");
    let tool_names: Vec<&str> = req2["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert!(tool_names.contains(&"read_file"), "{tool_names:?}");
    assert!(!tool_names.contains(&"write_file"), "{tool_names:?}");

    // 5. Orthogonal model switch via session/set_config_option keeps Agent Profile intact
    //    and never mutates config.toml.
    let secondary_id = format!("{}:secondary:model-b", "secondary".len());
    e.send(json!({
        "id": 23,
        "method": "session/set_config_option",
        "params": {
            "sessionId": sid_active,
            "configId": "model",
            "value": secondary_id,
        },
    }));
    loop {
        let frame = e.read();
        if frame["id"] == 23 {
            assert!(frame["result"]["configOptions"].is_array(), "{frame}");
            break;
        }
    }
    e.prompt(24, &sid_active);
    e.finish(24, "end_turn");
    let req3 = f.requests.lock().unwrap()[3].clone();
    let req3_str = req3.to_string();
    assert_eq!(req3["model"], "model-b", "{req3}");
    assert!(req3_str.contains(REVIEWER_MARKER), "{req3_str}");
    assert!(!req3_str.contains(BASE_CONTRACT_MARKER), "{req3_str}");
    let tool_names_after: Vec<&str> = req3["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert!(
        tool_names_after.contains(&"read_file"),
        "{tool_names_after:?}"
    );
    assert!(
        !tool_names_after.contains(&"write_file"),
        "{tool_names_after:?}"
    );
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), orig_cfg_text);

    // 6. Edit workspace.toml and agents/*.md on disk:
    //    - new session sees "modified" and does NOT activate
    //    - session/load on sid_active preserves saved definition + model-b override
    fs::write(
        ws.join(".tars/workspace.toml"),
        "schema_version = 1\ndefault_profile = \"reviewer\"\nauto_compact = false\n",
    )
    .unwrap();
    fs::write(
        ws.join(".tars/agents/reviewer.md"),
        agent_doc.replace(REVIEWER_MARKER, "EDITED_MARKER"),
    )
    .unwrap();
    let sid_mod = new_session_in(&mut e, 25, &ws)["result"]["sessionId"].clone();
    let snap_mod = runtime_snapshot(&mut e, 26, &sid_mod);
    assert_eq!(
        snap_mod["result"]["workspace"]["artifacts"]["workspaceConfig"]["status"],
        "modified"
    );
    assert_eq!(
        snap_mod["result"]["workspace"]["artifacts"]["workspaceAgents"]["status"],
        "modified"
    );
    e.prompt(27, &sid_mod);
    e.finish(27, "end_turn");
    let req4 = f.requests.lock().unwrap()[4].to_string();
    assert!(!req4.contains("EDITED_MARKER"), "{req4}");
    assert!(req4.contains(BASE_CONTRACT_MARKER), "{req4}");

    // Close and reopen sid_active in a fresh process -> saved model-b + replace_all preserved.
    e.close();
    let (mut e2, _) = start_with_config(
        &cfg_path,
        &store_dir,
        temp.clone(),
        &[],
        json!({ "_meta": { "tars.dev/sessionRuntime": 1, "tars.dev/workspaceTrust": 1 } }),
    );
    e2.send(json!({
        "id": 30,
        "method": "session/load",
        "params": { "sessionId": sid_active, "cwd": ws, "mcpServers": [] },
    }));
    let load_resp = loop {
        let frame = e2.read();
        if frame["id"] == 30 {
            break frame;
        }
    };
    let model_opt = load_resp["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == "model")
        .unwrap();
    assert_eq!(model_opt["currentValue"], secondary_id, "{load_resp}");
    let reloaded_snap = runtime_snapshot(&mut e2, 31, &sid_active);
    assert_eq!(
        reloaded_snap["result"]["workspace"]["systemPromptMode"], "replace_all",
        "{reloaded_snap}"
    );
    e2.close();
}

#[cfg(unix)]
#[test]
fn workspace_trust_rejects_symlinks_malformed_files_and_missing_profiles() {
    use std::os::unix::fs::symlink;

    let f = tools::Fixture::with_responses(PROVIDER, vec![tools::answer(PROVIDER)]);
    let temp = Arc::new(tempfile::tempdir().unwrap());
    let (cfg_path, _) = write_test_config(temp.path(), &f.endpoint);
    let store_dir = temp.path().join("store");

    // 1. Symlinked workspace.toml and symlinked agent file rejected by _tars/workspace/trust.
    let ws_sym = temp.path().join("ws_sym");
    fs::create_dir_all(ws_sym.join(".tars/agents")).unwrap();
    let outside = temp.path().join("outside.toml");
    fs::write(&outside, "schema_version = 1\n").unwrap();
    symlink(&outside, ws_sym.join(".tars/workspace.toml")).unwrap();
    let outside_agent = temp.path().join("outside.md");
    fs::write(
        &outside_agent,
        "---\nname: evil\ndescription: Evil\n---\nbody\n",
    )
    .unwrap();
    symlink(&outside_agent, ws_sym.join(".tars/agents/evil.md")).unwrap();

    let (mut e, _) = start_with_config(
        &cfg_path,
        &store_dir,
        temp.clone(),
        &[],
        json!({ "_meta": { "tars.dev/sessionRuntime": 1, "tars.dev/workspaceTrust": 1 } }),
    );
    let sid = new_session_in(&mut e, 2, &ws_sym)["result"]["sessionId"].clone();
    let sym_cfg_err = trust_artifact(&mut e, 3, &sid, "workspace_config", &"a".repeat(64));
    assert_eq!(sym_cfg_err["error"]["code"], -32602, "{sym_cfg_err}");
    let sym_agent_err = trust_artifact(&mut e, 4, &sid, "workspace_agents", &"a".repeat(64));
    assert_eq!(sym_agent_err["error"]["code"], -32602, "{sym_agent_err}");
    e.close();

    // 2. Startup flags reject malformed workspace.toml (forbidden `provider` field).
    let ws_bad = temp.path().join("ws_bad");
    fs::create_dir_all(ws_bad.join(".tars")).unwrap();
    fs::write(
        ws_bad.join(".tars/workspace.toml"),
        "schema_version = 1\nprovider = \"openai-chat\"\n",
    )
    .unwrap();
    let (mut e_bad, _) = start_with_config(
        &cfg_path,
        &store_dir,
        temp.clone(),
        &["--trust-workspace-config"],
        json!({}),
    );
    e_bad.send(json!({
        "id": 2,
        "method": "session/new",
        "params": { "cwd": ws_bad, "mcpServers": [] },
    }));
    let err = e_bad.read();
    assert_eq!(err["error"]["code"], -32602, "{err}");
    e_bad.close();

    // 3. Startup flags fail cleanly when trusted workspace.toml references a missing default_profile.
    let ws_missing = temp.path().join("ws_missing");
    fs::create_dir_all(ws_missing.join(".tars")).unwrap();
    fs::write(
        ws_missing.join(".tars/workspace.toml"),
        "schema_version = 1\ndefault_profile = \"does-not-exist\"\n",
    )
    .unwrap();
    let (mut e_miss, _) = start_with_config(
        &cfg_path,
        &store_dir,
        temp.clone(),
        &["--trust-workspace-config", "--trust-workspace-agents"],
        json!({}),
    );
    e_miss.send(json!({
        "id": 2,
        "method": "session/new",
        "params": { "cwd": ws_missing, "mcpServers": [] },
    }));
    let err_miss = e_miss.read();
    assert_eq!(err_miss["error"]["code"], -32602, "{err_miss}");
    assert!(
        err_miss["error"]["data"]
            .as_str()
            .unwrap_or("")
            .contains("does-not-exist"),
        "{err_miss}"
    );
    e_miss.close();

    // 4. Startup flags activate valid profile on first session/new and report missing model.profile cleanly.
    let ws_bad_mp = temp.path().join("ws_bad_mp");
    fs::create_dir_all(ws_bad_mp.join(".tars/agents")).unwrap();
    fs::write(
        ws_bad_mp.join(".tars/workspace.toml"),
        "schema_version = 1\ndefault_profile = \"broken\"\n",
    )
    .unwrap();
    fs::write(
        ws_bad_mp.join(".tars/agents/broken.md"),
        "---\nname: broken\ndescription: Broken model profile\nmodel:\n  profile: missing-model-prof\n---\nbody\n",
    )
    .unwrap();
    let (mut e_mp, _) = start_with_config(
        &cfg_path,
        &store_dir,
        temp.clone(),
        &["--trust-workspace-config", "--trust-workspace-agents"],
        json!({}),
    );
    e_mp.send(json!({
        "id": 2,
        "method": "session/new",
        "params": { "cwd": ws_bad_mp, "mcpServers": [] },
    }));
    let err_mp = e_mp.read();
    assert_eq!(err_mp["error"]["code"], -32602, "{err_mp}");
    assert!(
        err_mp["error"]["data"]
            .as_str()
            .unwrap_or("")
            .contains("missing-model-prof"),
        "{err_mp}"
    );
    e_mp.close();
}

#[cfg(unix)]
#[test]
fn workspace_budget_applies_to_client_servers_without_private_metadata() {
    let f = tools::Fixture::with_responses(PROVIDER, vec![tools::answer(PROVIDER)]);
    let temp = Arc::new(tempfile::tempdir().unwrap());
    let ws = temp.path().join("ws");
    fs::create_dir_all(ws.join(".tars/agents")).unwrap();
    fs::write(
        ws.join(".tars/workspace.toml"),
        "default_profile = \"reviewer\"\n[tool_search]\nmode = \"always\"\nmax_dynamic_tools = 2\n",
    )
    .unwrap();
    fs::write(ws.join(".tars/agents/reviewer.md"),"---\nname: reviewer\ndescription: Reviewer\ntool_search:\n  pinned_tools: [mcp_mera_echo]\n---\n").unwrap();
    let (cfg, _) = write_test_config(temp.path(), &f.endpoint);
    let (mut e, _) = start_with_config(
        &cfg,
        &temp.path().join("store"),
        temp.clone(),
        &["--allow-client-mcp"],
        json!({"_meta":{"tars.dev/sessionRuntime":1,"tars.dev/workspaceTrust":1}}),
    );
    let sid = new_session_in(&mut e, 2, &ws)["result"]["sessionId"].clone();
    let snapshot = runtime_snapshot(&mut e, 3, &sid);
    for (id, key, artifact) in [
        (4, "workspaceConfig", "workspace_config"),
        (5, "workspaceAgents", "workspace_agents"),
    ] {
        let sha = snapshot["result"]["workspace"]["artifacts"][key]["sha256"]
            .as_str()
            .unwrap();
        let confirmed = trust_artifact(&mut e, id, &sid, artifact, sha);
        assert_eq!(confirmed["result"]["status"], "trusted", "{confirmed}");
    }
    let script = super::super::cli_mcp::write_stdio_mcp_script(temp.path());
    let servers =
        ["mera", "other"].map(|name| json!({"name":name,"command":script,"args":[],"env":[]}));
    e.send(json!({"id":6,"method":"session/new","params":{"cwd":ws,"mcpServers":servers}}));
    let session = loop {
        let frame = e.read();
        if frame["id"] == 6 {
            assert!(frame["result"]["sessionId"].is_string(), "{frame}");
            break frame["result"]["sessionId"].clone();
        }
    };
    e.prompt(7, &session);
    e.finish(7, "end_turn");
    let req = f.requests.lock().unwrap()[0].clone();
    let names: Vec<_> = req["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    assert!(
        names.contains(&"tool_search")
            && names.contains(&"mcp_mera_echo")
            && !names.contains(&"mcp_other_echo"),
        "{names:?}"
    );
    e.close();
}
