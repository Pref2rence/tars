//! Shared TOML is exercised through actual CLI processes, without live models.
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Output},
};

fn config() -> &'static str {
    "version = 1\nstore = 'configured-data'\nrecovery_dir = '.'\ndefault_profile = 'first'\n[profiles.first]\nprovider = 'openai-chat'\nmodel = 'saved-model'\napi_key_env = 'TARS_CONFIG_TEST_KEY'\ntimeout_secs = 17\n[profiles.second]\nprovider = 'anthropic'\nmodel = 'second-model'\napi_key_env = 'TARS_CONFIG_TEST_KEY'\n"
}
fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tars"));
    command
        .env_remove("TARS_CONFIG")
        .env("TARS_HOME", home.join("tars-home"))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("TARS_CONFIG_TEST_KEY", "fixture-only");
    command
}
fn json(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}
fn read_db_record(store: &Path, id: &str) -> Value {
    let conn = rusqlite::Connection::open(store.join("tars.db")).unwrap();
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
    let DbRow {
        revision,
        last_commit_id,
        policy_json,
        title,
        permission_mode,
        auto_compact,
        compact_threshold,
        usage_json,
        updated_at_ms,
        def_json,
        ctx_json,
        history_json,
    } = conn
        .query_row(
            "SELECT
                s.revision, s.last_commit_id, s.policy_json, s.title, s.permission_mode,
                s.auto_compact, s.compact_threshold, s.usage_json, s.updated_at_ms,
                a.definition_json, a.context_json, a.history_index_json
             FROM sessions s
             JOIN agents a ON s.session_id = a.session_id AND s.entry_agent_id = a.agent_id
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
    let policy: Value = serde_json::from_str(&policy_json).unwrap();
    let mut obj = serde_json::Map::new();
    obj.insert("format".into(), policy["format"].clone());
    obj.insert("conversation_id".into(), serde_json::json!(id));
    obj.insert("revision".into(), serde_json::json!(revision));
    obj.insert("last_commit_id".into(), serde_json::json!(last_commit_id));
    obj.insert(
        "definition".into(),
        serde_json::from_str(&def_json).unwrap(),
    );
    obj.insert("context".into(), serde_json::from_str(&ctx_json).unwrap());
    if let Some(t) = title {
        obj.insert("title".into(), serde_json::json!(t));
    }
    obj.insert("updated_at_ms".into(), serde_json::json!(updated_at_ms));
    if let Some(m) = permission_mode {
        obj.insert("permission_mode".into(), serde_json::json!(m));
    }
    if let Some(a) = auto_compact {
        obj.insert("auto_compact".into(), serde_json::json!(a != 0));
    }
    if let Some(ct) = compact_threshold {
        obj.insert("compact_threshold".into(), serde_json::json!(ct));
    }
    let history: Vec<Value> = serde_json::from_str(&history_json).unwrap();
    if !history.is_empty() {
        obj.insert("history".into(), Value::Array(history));
    }
    if let Some(u) = usage_json {
        obj.insert("usage".into(), serde_json::from_str(&u).unwrap());
    }
    Value::Object(obj)
}

#[test]
fn explicit_config_and_overrides_share_paths_and_do_not_mutate_saved_definitions() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, config()).unwrap();
    let created = json(
        cli(dir.path())
            .args(["session", "create", "--config"])
            .arg(&config_path)
            .arg("--json")
            .output()
            .unwrap(),
    );
    let id = created["conversation_id"].as_str().unwrap();
    let configured_store = dir.path().join("configured-data");
    let before = serde_json::to_string(&read_db_record(&configured_store, id)).unwrap();
    assert!(before.contains("saved-model"));
    assert!(!before.contains("fixture-only"));
    let other = json(
        cli(dir.path())
            .args(["session", "create", "--config"])
            .arg(&config_path)
            .args(["--profile", "second", "--model", "explicit-model", "--json"])
            .output()
            .unwrap(),
    );
    let listing = json(
        cli(dir.path())
            .args(["session", "list", "--config"])
            .arg(&config_path)
            .arg("--json")
            .output()
            .unwrap(),
    );
    let record = listing["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["conversation_id"] == other["conversation_id"])
        .unwrap();
    assert_eq!(record["definition"]["provider"], "anthropic");
    assert_eq!(record["definition"]["model"], "explicit-model");
    std::fs::write(
        &config_path,
        config().replace("saved-model", "changed-global-model"),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_string(&read_db_record(&configured_store, id)).unwrap(),
        before
    );
    let explicit_store = dir.path().join("explicit-data");
    let listed = json(
        cli(dir.path())
            .args(["session", "list", "--config"])
            .arg(&config_path)
            .arg("--store")
            .arg(explicit_store)
            .arg("--json")
            .output()
            .unwrap(),
    );
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 0);
}
#[test]
fn discovery_precedence_disabled_and_invalid_config_are_observable() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("tars-home");
    std::fs::create_dir(&global).unwrap();
    std::fs::write(global.join("config.toml"), config()).unwrap();
    let default = json(
        cli(dir.path())
            .args(["session", "create", "--json"])
            .output()
            .unwrap(),
    );
    assert!(global.join("configured-data/tars.db").exists());
    let _ = read_db_record(
        &global.join("configured-data"),
        default["conversation_id"].as_str().unwrap(),
    );
    let fallback_home = dir.path().join("fallback-home");
    let dot_tars = fallback_home.join(".tars");
    std::fs::create_dir_all(&dot_tars).unwrap();
    std::fs::write(dot_tars.join("config.toml"), config()).unwrap();
    let fallback = json(
        cli(dir.path())
            .env("TARS_HOME", "relative-ignored")
            .env("HOME", &fallback_home)
            .env("USERPROFILE", &fallback_home)
            .args(["session", "create", "--json"])
            .output()
            .unwrap(),
    );
    assert!(dot_tars.join("configured-data/tars.db").exists());
    let _ = read_db_record(
        &dot_tars.join("configured-data"),
        fallback["conversation_id"].as_str().unwrap(),
    );
    let env_path = dir.path().join("environment.toml");
    std::fs::write(&env_path, config().replace("saved-model", "env-model")).unwrap();
    let environment = json(
        cli(dir.path())
            .env("TARS_CONFIG", &env_path)
            .args(["session", "create", "--json"])
            .output()
            .unwrap(),
    );
    let record = read_db_record(
        &dir.path().join("configured-data"),
        environment["conversation_id"].as_str().unwrap(),
    );
    assert_eq!(record["definition"]["model"], "env-model");
    let missing = dir.path().join("missing.toml");
    let output = cli(dir.path())
        .env("TARS_CONFIG", missing)
        .args(["session", "list", "--no-config", "--store"])
        .arg(dir.path().join("empty"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success());
    let invalid = dir.path().join("invalid.toml");
    std::fs::write(&invalid, "version = 1\napi_key = 'secret-must-not-appear'").unwrap();
    let output = cli(dir.path())
        .args(["session", "list", "--config"])
        .arg(invalid)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("invalid TOML"));
    assert!(!error.contains("secret-must-not-appear"));
}

#[test]
fn legacy_record_has_an_offline_non_overwriting_material_export_path() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let material = dir.path().join("initial.json");
    let context = causa::kernel::Context::from_blocks(vec![tars_app::application::text_input(
        "legacy material retained",
    )])
    .unwrap();
    tars_app::material::save_new(&material, &context).unwrap();
    let created = json(
        cli(dir.path())
            .args(["session", "create", "--no-config", "--store"])
            .arg(&store)
            .args([
                "--provider",
                "openai-chat",
                "--model",
                "fixture",
                "--api-key-env",
                "TARS_CONFIG_TEST_KEY",
                "--load",
            ])
            .arg(&material)
            .arg("--json")
            .output()
            .unwrap(),
    );
    let id = created["conversation_id"].as_str().unwrap();
    let mut value = read_db_record(&store, id);
    value["format"] = serde_json::json!("tars-session-v1");
    for key in ["workspace_root", "tools", "tool_limits"] {
        value["definition"].as_object_mut().unwrap().remove(key);
    }
    let record = dir.path().join(format!("{id}-v1.json"));
    std::fs::write(&record, serde_json::to_vec(&value).unwrap()).unwrap();
    let original = std::fs::read(&record).unwrap();
    let import_store = dir.path().join("import-store");
    let imported = cli(dir.path())
        .args(["session", "import-legacy", "--no-config", "--record"])
        .arg(&record)
        .arg("--store")
        .arg(&import_store)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(imported.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&imported.stdout).contains("unsupported session format"));
    let exported = dir.path().join("export.json");
    let result = cli(dir.path())
        .env("TARS_CONFIG", dir.path().join("missing.toml"))
        .env_remove("TARS_CONFIG_TEST_KEY")
        .args(["session", "export-materials", "--record"])
        .arg(&record)
        .arg("--output")
        .arg(&exported)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let exported_context = tars_app::material::load(&exported).unwrap();
    assert!(tars_context::prelude::has_prelude(
        exported_context.blocks()
    ));
    assert_eq!(
        &exported_context.blocks()[exported_context.blocks().len() - context.blocks().len()..],
        context.blocks()
    );
    assert_eq!(std::fs::read(&record).unwrap(), original);
    let previous = std::fs::read(&exported).unwrap();
    let overwrite = cli(dir.path())
        .args(["session", "export-materials", "--record"])
        .arg(&record)
        .arg("--output")
        .arg(&exported)
        .output()
        .unwrap();
    assert_eq!(overwrite.status.code(), Some(1));
    assert_eq!(std::fs::read(exported).unwrap(), previous);
}

/// TOML basic strings treat backslashes as escapes, so Windows paths must be
/// doubled before they are interpolated into a quoted value.
fn toml_path(path: &Path) -> String {
    path.display().to_string().replace('\\', "\\\\")
}

/// MCP-focused profile: a workspace root without workspace tools, so session
/// creation does not need the Unix-only workspace backend.
fn mcp_config(workspace: &Path) -> String {
    format!(
        r#"version = 1
store = "store"
recovery_dir = "."
default_profile = "local"

[profiles.local]
provider = "openai-chat"
model = "mcp-model"
api_key_env = "TARS_CONFIG_TEST_KEY"
workspace_root = "{}"
mcp = ["git"]
"#,
        toml_path(workspace)
    )
}

fn mcp_json() -> &'static str {
    r#"{
  "mcpServers": {
    "git": {
      "command": "uvx",
      "args": ["mcp-server-git", "--repository", "."],
      "env": { "LOG_LEVEL": "warn", "GIT_AUTHOR_NAME": "${GIT_AUTHOR_NAME}" },
      "startupTimeoutSec": 12,
      "toolTimeoutSec": 120,
      "enabledTools": ["git_status", "git_diff"],
      "approval": "writes",
      "required": true,
      "tools": { "git_status": { "approval": "approve" } }
    },
    "docs": {
      "type": "http",
      "url": "https://example.invalid/mcp",
      "headers": { "Authorization": "Bearer ${DOCS_MCP_TOKEN}" },
      "disabledTools": ["danger"],
      "tools": { "search": { "approval": "approve" } }
    }
  }
}"#
}

#[test]
fn wm11_cli_rejects_unknown_mcp_ids_and_keeps_secrets_out_of_errors() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, mcp_config(&workspace)).unwrap();
    std::fs::write(dir.path().join("mcp.json"), mcp_json()).unwrap();
    let secret = "mcp-secret-error-value";

    let run_unknown = cli(dir.path())
        .env("DOCS_MCP_TOKEN", secret)
        .args(["run", "--config"])
        .arg(&config_path)
        .args(["--mcp", "absent", "--input", "hello"])
        .output()
        .unwrap();
    assert_eq!(run_unknown.status.code(), Some(2), "{run_unknown:?}");
    assert!(!String::from_utf8_lossy(&run_unknown.stderr).contains(secret));

    for args in [
        vec!["--mcp", "absent"],
        vec!["--mcp", "git,git"],
        vec!["--mcp", "Git"],
    ] {
        let output = cli(dir.path())
            .env("DOCS_MCP_TOKEN", secret)
            .args(["session", "create", "--config"])
            .arg(&config_path)
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!error.contains(secret), "{error}");
    }

    // A malformed, unselected server fails at load without echoing values.
    std::fs::write(
        dir.path().join("mcp.json"),
        r#"{"mcpServers": {"broken": {"command": "uvx", "env": {"BAD-NAME": "secret-marker"}}}}"#,
    )
    .unwrap();
    let output = cli(dir.path())
        .args(["session", "list", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!error.contains("secret-marker"), "{error}");

    std::fs::write(
        &config_path,
        format!(
            "{}\n[mcp_servers.broken]\ncommand = \"uvx\"\n",
            mcp_config(&workspace)
        ),
    )
    .unwrap();
    let output = cli(dir.path())
        .args(["session", "list", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("mcp.json"), "{error}");

    // --mcp needs a value and is not accepted when reopening a session.
    let output = cli(dir.path())
        .args(["session", "create", "--config"])
        .arg(&config_path)
        .arg("--mcp")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("option --mcp requires a value"));
    let output = cli(dir.path())
        .args([
            "session",
            "run",
            "00000000-0000-0000-0000-000000000000",
            "--mcp",
            "git",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("option --mcp is not applicable to session run")
    );
}

#[test]
fn exit_codes_separate_configuration_errors_from_argument_errors() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, config()).unwrap();

    let invalid = dir.path().join("invalid.toml");
    std::fs::write(&invalid, "version = 1\nunknown_key = true").unwrap();
    let output = cli(dir.path())
        .args(["session", "list", "--config"])
        .arg(&invalid)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid TOML"));

    let output = cli(dir.path())
        .args(["session", "create", "--config"])
        .arg(&config_path)
        .args(["--profile", "absent"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown configuration profile"));

    for arguments in [
        vec!["session", "list", "--bogus"],
        vec!["session", "list", "--store"],
    ] {
        let output = cli(dir.path()).args(&arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {output:?}");
    }

    let output = cli(dir.path())
        .args(["session", "create", "--config"])
        .arg(&config_path)
        .args(["--tools", "list_directory,bogus"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    for tool in tars_kernel::definition::WorkspaceTool::ALL {
        assert!(error.contains(tool.name()), "{tool:?} missing: {error}");
    }
}
