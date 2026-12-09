//! Integration tests for `tars mcp` subcommands, `--trust-workspace-mcp`, and shell completions.

#[path = "common/tools.rs"]
#[allow(dead_code)]
mod tools;

use serde_json::{Value, json};
use std::fs;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{Command, Output};

fn tars_cmd(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tars"));
    cmd.env_remove("TARS_CONFIG")
        .env_remove("TARS_MCP_CONFIG")
        .env("TARS_HOME", home);
    cmd
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn json_out(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON stdout ({err}): stdout={} stderr={}",
            text(&output.stdout),
            text(&output.stderr)
        )
    })
}

fn assert_no_secret(output: &Output, secret: &str) {
    assert!(
        !text(&output.stdout).contains(secret),
        "stdout leaked secret: {}",
        text(&output.stdout)
    );
    assert!(
        !text(&output.stderr).contains(secret),
        "stderr leaked secret: {}",
        text(&output.stderr)
    );
}

#[cfg(unix)]
fn write_stdio_mcp_script(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script_path = dir.join("mcp_mock.sh");
    let script = r#"#!/bin/sh
if [ -n "$TARS_MOCK_SPAWN_MARKER" ]; then
    printf '%s\n' "$$" > "$TARS_MOCK_SPAWN_MARKER"
fi
if [ "$TARS_MOCK_ROLE" = "fail" ]; then
    printf '%s\n' "mock failure: refused connection" >&2
    exit 2
fi
while IFS= read -r line; do
    id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    case "$line" in
        *'"method":"initialize"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"0.1.0"}}}\n' "$id"
            ;;
        *'"method":"notifications/initialized"'*)
            ;;
        *'"method":"tools/list"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echo note","inputSchema":{"type":"object"}}]}}\n' "$id"
            ;;
        *'"method":"tools/call"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ok"}]}}\n' "$id"
            ;;
        *)
            if [ -n "$id" ]; then
                printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
            fi
            ;;
    esac
done
"#;
    fs::write(&script_path, script).unwrap();
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();
    script_path
}

#[test]
fn mcp_help_and_argument_validation_and_shell_completions() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");

    // 1. Top-level & subcommand help flags.
    for (args, expected) in [
        (vec!["mcp", "--help"], "Usage: tars mcp list"),
        (vec!["mcp", "-h"], "Manage and test MCP servers"),
        (vec!["mcp", "list", "--help"], "Usage: tars mcp list"),
        (vec!["mcp", "add", "--help"], "Usage: tars mcp add"),
        (vec!["mcp", "remove", "--help"], "Usage: tars mcp remove"),
        (vec!["mcp", "test", "--help"], "Usage: tars mcp test"),
        (vec!["mcp", "list", "-h"], "List configured MCP servers"),
        (vec!["mcp", "add", "-h"], "Add or update one MCP server"),
        (vec!["mcp", "remove", "-h"], "Remove one MCP server"),
        (vec!["mcp", "test", "-h"], "Probe one configured MCP server"),
    ] {
        let out = tars_cmd(&home).args(&args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert!(
            text(&out.stdout).contains(expected),
            "{args:?}: stdout={}",
            text(&out.stdout)
        );
    }

    // 2. `--no-config` rejected on add/remove/test with exit code 2.
    for args in [
        vec!["mcp", "add", "fx", "--command", "echo", "--no-config"],
        vec!["mcp", "remove", "fx", "--no-config"],
        vec!["mcp", "test", "fx", "--no-config"],
        vec!["mcp", "add", "BadId", "--command", "echo"],
        vec![
            "mcp",
            "add",
            "fx",
            "--command",
            "echo",
            "--url",
            "https://x",
        ],
        vec![
            "mcp",
            "add",
            "fx",
            "--command",
            "echo",
            "--enabled-tool",
            "a",
            "--disabled-tool",
            "b",
        ],
        vec![
            "mcp",
            "add",
            "fx",
            "--command",
            "echo",
            "--env",
            "NO_EQUALS",
        ],
        vec!["mcp", "list", "--config", "a.toml", "--no-config"],
    ] {
        let out = tars_cmd(&home).args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
    }

    // 3. `tars run --trust-workspace-mcp` and `tars -p --trust-workspace-mcp` without resume exit 2.
    let bad_run = tars_cmd(&home)
        .args([
            "run",
            "--no-config",
            "--provider",
            "openai-chat",
            "--model",
            "m",
            "--api-key-env",
            "PATH",
            "--trust-workspace-mcp",
            "--input",
            "hi",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_run.status.code(), Some(2), "{bad_run:?}");

    let bad_print = tars_cmd(&home)
        .args([
            "-p",
            "--no-config",
            "--provider",
            "openai-chat",
            "--model",
            "m",
            "--api-key-env",
            "PATH",
            "--trust-workspace-mcp",
            "hi",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_print.status.code(), Some(2), "{bad_print:?}");

    // 4. Shell completions include `mcp`, subcommands, and `--trust-workspace-mcp`.
    for shell in ["bash", "zsh", "fish"] {
        let out = tars_cmd(&home)
            .args(["completions", shell])
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell}: {out:?}");
        let script = text(&out.stdout);
        for token in [
            "mcp",
            "list",
            "add",
            "remove",
            "test",
            "trust-workspace-mcp",
        ] {
            assert!(
                script.contains(token),
                "{shell} completion missing '{token}'"
            );
        }
    }
}

#[test]
fn mcp_add_list_remove_and_plaintext_secret_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cfg_dir = dir.path().join("cfg");
    fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    let mcp_path = cfg_dir.join("mcp.json");
    fs::write(
        &cfg_path,
        "\
version = 1
default_profile = \"main\"

[profiles.main]
provider = \"openai-chat\"
model = \"m\"
api_key_env = \"PATH\"
",
    )
    .unwrap();

    // 1. `--no-config` on `list` exits 0 and reports disabled cleanly.
    let no_cfg = tars_cmd(&home)
        .args(["mcp", "list", "--no-config", "--json"])
        .output()
        .unwrap();
    assert!(no_cfg.status.success(), "{no_cfg:?}");
    let no_cfg_json = json_out(&no_cfg);
    assert_eq!(no_cfg_json["disabled"], json!(true));
    assert_eq!(no_cfg_json["servers"], json!([]));

    // 2. Empty `list` exits 0.
    let empty_list = tars_cmd(&home)
        .args([
            "mcp",
            "list",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(empty_list.status.success(), "{empty_list:?}");
    assert_eq!(json_out(&empty_list)["servers"], json!([]));

    // 3. Add stdio server (`--env` with ${VAR}).
    let add_stdio = tars_cmd(&home)
        .args([
            "mcp",
            "add",
            "local",
            "--command",
            "echo",
            "--arg",
            "hello",
            "--env",
            "API_KEY=${LOCAL_MCP_KEY}",
            "--approval",
            "writes",
            "--enabled-tool",
            "ping",
            "--startup-timeout",
            "15",
            "--tool-timeout",
            "120",
            "--required",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(add_stdio.status.success(), "{add_stdio:?}");
    assert_eq!(json_out(&add_stdio)["status"], json!("saved"));
    assert_eq!(json_out(&add_stdio)["transport"], json!("stdio"));

    // 4. Add HTTP server (`--header` with ${VAR}).
    let add_http = tars_cmd(&home)
        .args([
            "mcp",
            "add",
            "remote",
            "--url",
            "https://example.invalid/mcp",
            "--header",
            "Authorization=Bearer ${REMOTE_TOKEN}",
            "--approval",
            "approve",
            "--config",
            cfg_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(add_http.status.success(), "{add_http:?}");

    // 5. Reject plaintext secrets and invalid URLs without echoing secret!
    let secret_env = "sk-plaintext-env-never-echo";
    let bad_env = tars_cmd(&home)
        .args([
            "mcp",
            "add",
            "bad",
            "--command",
            "echo",
            "--env",
            &format!("API_KEY={secret_env}"),
            "--config",
            cfg_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!bad_env.status.success(), "{bad_env:?}");
    assert_no_secret(&bad_env, secret_env);

    let secret_hdr = "sk-plaintext-header-never-echo";
    let bad_hdr = tars_cmd(&home)
        .args([
            "mcp",
            "add",
            "bad",
            "--url",
            "https://example.invalid/mcp",
            "--header",
            &format!("Authorization=Bearer {secret_hdr}"),
            "--config",
            cfg_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!bad_hdr.status.success(), "{bad_hdr:?}");
    assert_no_secret(&bad_hdr, secret_hdr);

    let bad_url = tars_cmd(&home)
        .args([
            "mcp",
            "add",
            "bad",
            "--url",
            "https://user:pass-never-echo@example.invalid/mcp",
            "--config",
            cfg_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!bad_url.status.success(), "{bad_url:?}");
    assert_no_secret(&bad_url, "pass-never-echo");

    // 6. Select `local` in profile, then `list --json` shows both servers with profile selection and redacted keys only.
    fs::write(
        &cfg_path,
        "\
version = 1
default_profile = \"main\"

[profiles.main]
provider = \"openai-chat\"
model = \"m\"
api_key_env = \"PATH\"
mcp = [\"local\"]
",
    )
    .unwrap();
    let list_out = tars_cmd(&home)
        .args([
            "mcp",
            "list",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(list_out.status.success(), "{list_out:?}");
    let list_json = json_out(&list_out);
    let servers = list_json["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 2);
    let local = servers.iter().find(|s| s["id"] == "local").unwrap();
    assert_eq!(local["transport"], json!("stdio"));
    assert_eq!(local["selected_by_profile"], json!(true));
    assert_eq!(local["env_keys"], json!(["API_KEY"]));
    assert_eq!(local["approval"], json!("writes"));
    assert_eq!(local["required"], json!(true));

    let remote = servers.iter().find(|s| s["id"] == "remote").unwrap();
    assert_eq!(remote["transport"], json!("http"));
    assert_eq!(remote["selected_by_profile"], json!(false));
    assert_eq!(remote["header_keys"], json!(["Authorization"]));

    // 7. `remove` removes `remote` and reports `not_found` on repeat.
    let rem1 = tars_cmd(&home)
        .args([
            "mcp",
            "remove",
            "remote",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(rem1.status.success(), "{rem1:?}");
    assert_eq!(json_out(&rem1)["removed"], json!(true));

    let rem2 = tars_cmd(&home)
        .args([
            "mcp",
            "remove",
            "remote",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(rem2.status.success(), "{rem2:?}");
    assert_eq!(json_out(&rem2)["removed"], json!(false));

    let mcp_disk = fs::read_to_string(&mcp_path).unwrap();
    assert!(mcp_disk.contains("\"local\"") && !mcp_disk.contains("\"remote\""));
}

#[cfg(unix)]
#[test]
fn mcp_test_probes_ready_and_failing_servers() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cfg_dir = dir.path().join("cfg");
    fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(&cfg_path, "version = 1\n").unwrap();
    let script = write_stdio_mcp_script(dir.path());

    // Add ready and failing servers.
    let add_ok = tars_cmd(&home)
        .args([
            "mcp",
            "add",
            "fx",
            "--command",
            script.to_str().unwrap(),
            "--env",
            "TARS_MOCK_ROLE=serve",
            "--approval",
            "writes",
            "--config",
            cfg_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(add_ok.status.success(), "{add_ok:?}");

    let add_bad = tars_cmd(&home)
        .args([
            "mcp",
            "add",
            "bad",
            "--command",
            script.to_str().unwrap(),
            "--env",
            "TARS_MOCK_ROLE=fail",
            "--config",
            cfg_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(add_bad.status.success(), "{add_bad:?}");

    // 1. Live `test` on `fx` exits 0 with transport and ready_tools.
    let test_ok = tars_cmd(&home)
        .args([
            "mcp",
            "test",
            "fx",
            "--workspace",
            dir.path().to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(test_ok.status.success(), "{test_ok:?}");
    let ok_json = json_out(&test_ok);
    assert_eq!(ok_json["id"], json!("fx"));
    assert_eq!(ok_json["transport"], json!("stdio"));
    assert_eq!(ok_json["ready"], json!(true));
    assert_eq!(ok_json["ready_tools"][0]["name"], json!("mcp_fx_echo"));
    assert_eq!(ok_json["ready_tools"][0]["approval"], json!("writes"));

    // 2. Failing server exits 1 with bounded failure reason.
    let test_bad = tars_cmd(&home)
        .args([
            "mcp",
            "test",
            "bad",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(test_bad.status.code(), Some(1), "{test_bad:?}");
    let bad_json = json_out(&test_bad);
    assert_eq!(bad_json["ready"], json!(false));
    assert!(!bad_json["reason"].as_str().unwrap_or("").is_empty());

    // 3. Missing server exits 1 (both human and `--json` without duplicate stderr).
    let test_missing = tars_cmd(&home)
        .args([
            "mcp",
            "test",
            "missing",
            "--config",
            cfg_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(test_missing.status.code(), Some(1), "{test_missing:?}");

    let test_missing_json = tars_cmd(&home)
        .args([
            "mcp",
            "test",
            "missing",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        test_missing_json.status.code(),
        Some(1),
        "{test_missing_json:?}"
    );
    assert!(
        test_missing_json.stderr.is_empty(),
        "json error must not duplicate TARS: message on stderr: {}",
        String::from_utf8_lossy(&test_missing_json.stderr)
    );
    let missing_json = json_out(&test_missing_json);
    assert_eq!(missing_json["id"], json!("missing"));
    assert_eq!(missing_json["ready"], json!(false));
    assert!(
        missing_json["reason"]
            .as_str()
            .unwrap_or("")
            .contains("not found")
    );
}

#[cfg(unix)]
#[test]
fn cli_trust_workspace_mcp_gates_and_persists_across_session_and_print_resume() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let store = dir.path().join("store");
    let ws = dir.path().join("ws");
    fs::create_dir_all(ws.join(".tars")).unwrap();
    let script = write_stdio_mcp_script(dir.path());
    let marker = dir.path().join("ws_mcp_spawned.marker");

    let mcp_json = json!({
        "mcpServers": {
            "ws": {
                "type": "stdio",
                "command": script.display().to_string(),
                "env": {
                    "TARS_MOCK_ROLE": "serve",
                    "TARS_MOCK_SPAWN_MARKER": marker.display().to_string()
                }
            }
        }
    });
    fs::write(
        ws.join(".tars/mcp.json"),
        serde_json::to_string_pretty(&mcp_json).unwrap(),
    )
    .unwrap();

    let server = tools::Fixture::with_responses(
        "openai-chat",
        vec![
            tools::answer_with_text("openai-chat", "untrusted ok"),
            tools::answer_with_text("openai-chat", "trusted ok"),
            tools::answer_with_text("openai-chat", "persisted ok"),
            tools::answer_with_text("openai-chat", "print resume ok"),
        ],
    );

    // 1. `session create` without `--trust-workspace-mcp` warns on stderr and starts 0 servers.
    let created = tars_cmd(&home)
        .args([
            "session",
            "create",
            "--no-config",
            "--json",
            "--store",
            store.to_str().unwrap(),
            "--provider",
            "openai-chat",
            "--model",
            "fixture-model",
            "--api-key-env",
            "PATH",
            "--endpoint",
            &server.endpoint,
            "--workspace",
            ws.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    assert!(
        text(&created.stderr).contains("workspace MCP config is untrusted"),
        "stderr={}",
        text(&created.stderr)
    );
    assert!(!marker.exists());
    let conv_id = json_out(&created)["conversation_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. `session run` without `--trust-workspace-mcp` warns, spawns 0 workspace servers, omits mcp_ws_echo.
    let run_untrusted = tars_cmd(&home)
        .args([
            "session",
            "run",
            &conv_id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--input",
            "turn 1",
        ])
        .output()
        .unwrap();
    assert!(run_untrusted.status.success(), "{run_untrusted:?}");
    assert!(
        text(&run_untrusted.stderr).contains("workspace MCP config is untrusted"),
        "stderr={}",
        text(&run_untrusted.stderr)
    );
    assert!(!marker.exists());
    let req0 = server.requests.lock().unwrap()[0].to_string();
    assert!(
        !req0.contains("mcp_ws_echo"),
        "untrusted MCP leaked: {req0}"
    );

    // 3. `session run --trust-workspace-mcp` persists trust and exposes mcp_ws_echo.
    let run_trusted = tars_cmd(&home)
        .args([
            "session",
            "run",
            &conv_id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--trust-workspace-mcp",
            "--input",
            "turn 2",
        ])
        .output()
        .unwrap();
    assert!(run_trusted.status.success(), "{run_trusted:?}");
    assert!(
        !text(&run_trusted.stderr).contains("workspace MCP config is untrusted"),
        "stderr={}",
        text(&run_trusted.stderr)
    );
    assert!(marker.exists());
    let req1 = server.requests.lock().unwrap()[1].to_string();
    assert!(req1.contains("mcp_ws_echo"), "trusted MCP missing: {req1}");

    // 4. Subsequent `session run` without flag remembers persisted trust.
    let run_after = tars_cmd(&home)
        .args([
            "session",
            "run",
            &conv_id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--input",
            "turn 3",
        ])
        .output()
        .unwrap();
    assert!(run_after.status.success(), "{run_after:?}");
    assert!(!text(&run_after.stderr).contains("workspace MCP config is untrusted"));
    let req2 = server.requests.lock().unwrap()[2].to_string();
    assert!(req2.contains("mcp_ws_echo"), "{req2}");

    // 5. Modify .tars/mcp.json and resume with `tars -p --resume <id> --trust-workspace-mcp`.
    let _ = fs::remove_file(&marker);
    let updated_mcp = json!({
        "mcpServers": {
            "ws": {
                "type": "stdio",
                "command": script.display().to_string(),
                "args": ["--updated"],
                "env": {
                    "TARS_MOCK_ROLE": "serve",
                    "TARS_MOCK_SPAWN_MARKER": marker.display().to_string()
                }
            }
        }
    });
    fs::write(
        ws.join(".tars/mcp.json"),
        serde_json::to_string_pretty(&updated_mcp).unwrap(),
    )
    .unwrap();

    let print_resume = tars_cmd(&home)
        .args([
            "-p",
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--resume",
            &conv_id,
            "--trust-workspace-mcp",
            "turn 4",
        ])
        .output()
        .unwrap();
    assert!(print_resume.status.success(), "{print_resume:?}");
    assert!(marker.exists());
    let req3 = server.requests.lock().unwrap()[3].to_string();
    assert!(req3.contains("mcp_ws_echo"), "{req3}");

    // 6. Malformed .tars/mcp.json fails closed when `--trust-workspace-mcp` is passed without echoing secret.
    let secret = "sk-cli-ws-secret-never-echo";
    fs::write(
        ws.join(".tars/mcp.json"),
        format!(
            "{{\"mcpServers\":{{\"bad\":{{\"type\":\"stdio\",\"command\":\"echo\",\"env\":{{\"API_KEY\":\"{secret}\"}}}}}}}}"
        ),
    )
    .unwrap();
    let bad_trust = tars_cmd(&home)
        .args([
            "session",
            "run",
            &conv_id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--trust-workspace-mcp",
            "--input",
            "turn 5",
        ])
        .output()
        .unwrap();
    assert!(!bad_trust.status.success(), "{bad_trust:?}");
    assert_no_secret(&bad_trust, secret);
}
