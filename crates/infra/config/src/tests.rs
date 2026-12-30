use super::{Config, ConfigSource, DefinitionOverrides};
use tars_kernel::definition::{CredentialRef, DefinitionError, Provider, WriteToolLimits};
use tars_kernel::policy::PermissionMode;

const CONFIG: &str = r#"
version = 1
store = "data"
recovery_dir = "recoveries"
default_profile = "local"
[profiles.local]
provider = "openai-chat"
model = "local-model"
api_key_env = "FIXTURE_TOKEN"
timeout_secs = 30
max_model_rounds = 3
"#;

#[test]
fn file_relative_paths_preset_and_explicit_fields_resolve_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, CONFIG).unwrap();
    let config = Config::load(ConfigSource::File(path.clone())).unwrap();
    assert_eq!(config.source(), Some(path.as_path()));
    assert_eq!(config.store_dir(), Some(dir.path().join("data").as_path()));
    assert_eq!(
        config.recovery_dir(),
        Some(dir.path().join("recoveries").as_path())
    );
    let definition = config
        .definition(
            None,
            DefinitionOverrides {
                model: Some("explicit".into()),
                timeout_secs: Some(17),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(definition.model, "explicit");
    assert_eq!(definition.provider, Provider::OpenAiChat);
    assert_eq!(definition.work_timeout_secs, Some(17));
    assert_eq!(definition.max_model_rounds, Some(3));
    assert_eq!(definition.max_tool_calls, None);
    assert_eq!(
        definition.credential,
        CredentialRef::Environment("FIXTURE_TOKEN".into())
    );
    std::fs::write(path, CONFIG.replace("local-model", "changed")).unwrap();
    assert_eq!(config.preset(None).unwrap().unwrap().model, "local-model");
    assert!(config.preset(Some("absent")).is_err());
}

#[test]
fn unknown_plaintext_key_invalid_values_and_missing_files_are_rejected_without_source_echo() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for text in [
        CONFIG.replace(
            "api_key_env = \"FIXTURE_TOKEN\"",
            "api_key = \"secret-do-not-print\"",
        ),
        CONFIG.replace("version = 1", "version = 2"),
        CONFIG.replace("timeout_secs = 30", "timeout_secs = 0"),
        CONFIG.replace(
            "default_profile = \"local\"",
            "default_profile = \"missing\"",
        ),
        CONFIG.replace("store = \"data\"", "store = \"\""),
        "version = 1\ninvalid = \"secret-do-not-print\"".into(),
    ] {
        std::fs::write(&path, text).unwrap();
        let error = Config::load(ConfigSource::File(path.clone()))
            .expect_err("must reject")
            .to_string();
        assert!(!error.contains("secret-do-not-print"));
    }
    assert!(Config::load(ConfigSource::File(dir.path().join("missing.toml"))).is_err());
    assert!(
        Config::load(ConfigSource::Disabled)
            .unwrap()
            .preset(None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn omitted_timeout_secs_defaults_to_600_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
version = 1
default_profile = "work"
[profiles.work]
provider = "openai-chat"
model = "test-model"
credential = "work"
"#,
    )
    .unwrap();
    let config = Config::load(ConfigSource::File(path)).unwrap();
    let def = config.definition(None, Default::default()).unwrap();
    assert_eq!(def.work_timeout_secs, Some(600));
}

#[test]
fn workspace_profile_freezes_physical_root_and_explicit_empty_tools_disable_it() {
    use tars_kernel::definition::WorkspaceTool;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let file = directory.path().join("config.toml");
    let text = format!(
        "{CONFIG}\nworkspace_root = \"workspace\"\ntools = [\"read_file\", \"search_text\"]\n"
    );
    std::fs::write(&file, text).unwrap();
    let config = Config::load(ConfigSource::File(file)).unwrap();
    let frozen = config.definition(None, Default::default()).unwrap();
    assert_eq!(frozen.workspace_root, Some(root.canonicalize().unwrap()));
    assert_eq!(
        frozen.tools,
        vec![WorkspaceTool::ReadFile, WorkspaceTool::SearchText]
    );
    let disabled = config
        .definition(
            None,
            DefinitionOverrides {
                tools: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(disabled.tools.is_empty());
    assert_eq!(disabled.workspace_root, frozen.workspace_root);
    assert_eq!(disabled.tool_limits, frozen.tool_limits);
}

#[test]
fn workspace_selection_never_implicitly_enables_tools_and_rejects_missing_roots() {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(ConfigSource::Disabled).unwrap();
    let overrides = || DefinitionOverrides {
        provider: Some(Provider::OpenAiChat),
        model: Some("fixture".into()),
        ..Default::default()
    };
    let mut chosen = overrides();
    chosen.workspace_root = Some(directory.path().to_owned());
    let definition = config.definition(None, chosen).unwrap();
    assert!(definition.tools.is_empty());
    let mut missing = overrides();
    missing.workspace_root = Some(directory.path().join("absent"));
    assert!(matches!(
        config.definition(None, missing),
        Err(super::ConfigError::Workspace { .. })
    ));
    let mut forbidden = overrides();
    forbidden.tools = Some(vec![tars_kernel::definition::WorkspaceTool::ReadFile]);
    assert!(matches!(
        config.definition(None, forbidden),
        Err(super::ConfigError::Definition(
            tars_kernel::definition::DefinitionError::WorkspaceRequired
        ))
    ));
    assert!(super::parse_tools("read_file,read_file").is_err());
    assert!(super::parse_tools("execute_command").is_err());
    assert!(super::parse_tools("").unwrap().is_empty());
}

#[test]
fn explicit_workspace_resolution_freezes_current_directory() {
    const MARKER: &str = "TARS_CONFIG_CWD_TEST_DESTINATION";
    if let Some(destination) = std::env::var_os(MARKER) {
        let initial = std::env::current_dir().unwrap().canonicalize().unwrap();
        let config = Config::load(ConfigSource::Disabled).unwrap();
        let definition = config
            .definition(
                None,
                DefinitionOverrides {
                    provider: Some(Provider::OpenAiChat),
                    model: Some("fixture".into()),
                    workspace_root: Some(".".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        std::env::set_current_dir(destination).unwrap();
        assert_eq!(definition.workspace_root, Some(initial));
        return;
    }
    let initial = tempfile::tempdir().unwrap();
    let later = tempfile::tempdir().unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("config::tests::explicit_workspace_resolution_freezes_current_directory")
        .current_dir(initial.path())
        .env(MARKER, later.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn generation_settings_come_from_the_preset_unless_overridden() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = format!("{CONFIG}max_tokens = 4000\nreasoning_effort = \"low\"\n");
    std::fs::write(&path, text).unwrap();
    let config = Config::load(ConfigSource::File(path)).unwrap();
    let preset = config
        .definition(None, DefinitionOverrides::default())
        .unwrap();
    assert_eq!(preset.max_output_tokens, Some(4000));
    assert_eq!(preset.reasoning_effort.as_deref(), Some("low"));
    assert!(preset.extra_body.is_empty());
    let overridden = config
        .definition(
            None,
            DefinitionOverrides {
                max_output_tokens: Some(9000),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(overridden.max_output_tokens, Some(9000));

    let unset = Config::load(ConfigSource::Disabled)
        .unwrap()
        .definition(
            None,
            DefinitionOverrides {
                provider: Some(Provider::Anthropic),
                model: Some("m".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(unset.max_output_tokens, None);
}

#[test]
fn effort_text_and_extra_request_fields_are_kept_as_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    // A value no fixed list would contain, and a nested table.
    let text = format!(
        "{CONFIG}reasoning_effort = \"off\"\n[profiles.local.extra_body]\ntop_k = 40\n[profiles.local.extra_body.thinking]\ntype = \"adaptive\"\ndisplay = \"summarized\"\n"
    );
    std::fs::write(&path, text).unwrap();
    let config = Config::load(ConfigSource::File(path)).unwrap();
    let preset = config
        .definition(None, DefinitionOverrides::default())
        .unwrap();
    assert_eq!(preset.reasoning_effort.as_deref(), Some("off"));
    assert_eq!(
        serde_json::Value::Object(preset.extra_body.clone()),
        serde_json::json!({"top_k": 40, "thinking": {"type": "adaptive", "display": "summarized"}})
    );
    let generation = preset.generation_options();
    assert_eq!(generation.reasoning_effort.as_deref(), Some("off"));
    assert_eq!(generation.extra_body, preset.extra_body);

    // An explicit value replaces the preset's object as a whole.
    let mut replacement = serde_json::Map::new();
    replacement.insert("enable_thinking".into(), serde_json::json!(false));
    let overridden = config
        .definition(
            None,
            DefinitionOverrides {
                extra_body: Some(replacement.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(overridden.extra_body, replacement);

    // A definition saved before the field existed reads as empty.
    let mut saved = serde_json::to_value(&preset).unwrap();
    saved.as_object_mut().unwrap().remove("extra_body");
    let reread: tars_kernel::definition::SessionDefinition = serde_json::from_value(saved).unwrap();
    assert!(reread.extra_body.is_empty());
}

#[test]
fn render_options_come_from_the_profile_and_an_explicit_table_replaces_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text =
        format!("{CONFIG}[profiles.local.render_options]\nmax_tokens_field = \"max_tokens\"\n");
    std::fs::write(&path, text).unwrap();
    let config = Config::load(ConfigSource::File(path)).unwrap();
    let preset = config
        .definition(None, DefinitionOverrides::default())
        .unwrap();
    assert_eq!(
        serde_json::Value::Object(preset.render_options.clone()),
        serde_json::json!({"max_tokens_field": "max_tokens"})
    );

    let mut replacement = serde_json::Map::new();
    replacement.insert("replay_reasoning_content".into(), serde_json::json!(false));
    let overridden = config
        .definition(
            None,
            DefinitionOverrides {
                render_options: Some(replacement.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(overridden.render_options, replacement);

    // The profile's Chat option does not fit another protocol.
    let switched = config.definition(
        None,
        DefinitionOverrides {
            provider: Some(Provider::Anthropic),
            ..Default::default()
        },
    );
    assert!(matches!(
        switched,
        Err(super::ConfigError::Definition(
            tars_kernel::definition::DefinitionError::InvalidRenderOptions
        ))
    ));
}

#[test]
fn a_profile_with_an_unknown_render_option_is_refused_at_load_without_its_value() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text =
        format!("{CONFIG}[profiles.local.render_options]\nmax_tokens_field = \"secret_marker\"\n");
    std::fs::write(&path, text).unwrap();
    let error = Config::load(ConfigSource::File(path)).expect_err("refused");
    assert!(!error.to_string().contains("secret_marker"));
    assert!(error.to_string().contains("render_options"));
}

#[test]
fn config_preset_sets_permission_mode_and_write_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = format!(
        "{CONFIG}permission_mode = \"workspace-access\"
[profiles.local.write_limits]
max_write_bytes = 500000
max_edit_file_bytes = 1000000
max_edit_segments = 10
"
    );
    std::fs::write(&path, text).unwrap();
    let config = Config::load(ConfigSource::File(path)).unwrap();
    let def = config
        .definition(None, DefinitionOverrides::default())
        .unwrap();
    assert_eq!(def.permission_mode, Some(PermissionMode::WorkspaceAccess));
    let wl = def.write_limits.unwrap();
    assert_eq!(wl.max_write_bytes, 500000);
    assert_eq!(wl.max_edit_file_bytes, 1000000);
    assert_eq!(wl.max_edit_segments, 10);
}

#[test]
fn config_explicit_overrides_permission_mode_and_write_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = format!(
        "{CONFIG}permission_mode = \"workspace-access\"
"
    );
    std::fs::write(&path, text).unwrap();
    let config = Config::load(ConfigSource::File(path)).unwrap();

    let overridden = config
        .definition(
            None,
            DefinitionOverrides {
                permission_mode: Some(PermissionMode::ReadOnly),
                write_limits: Some(WriteToolLimits {
                    max_write_bytes: 200000,
                    max_edit_file_bytes: 800000,
                    max_edit_segments: 5,
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(overridden.permission_mode, Some(PermissionMode::ReadOnly));
    assert_eq!(overridden.write_limits.unwrap().max_write_bytes, 200000);

    // Explicit Ask normalizes to None
    let ask_overridden = config
        .definition(
            None,
            DefinitionOverrides {
                permission_mode: Some(PermissionMode::Ask),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(ask_overridden.permission_mode, None);
}

#[test]
fn config_unknown_permission_mode_is_rejected_at_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = format!(
        "{CONFIG}permission_mode = \"super-admin\"
"
    );
    std::fs::write(&path, text).unwrap();
    let error = Config::load(ConfigSource::File(path)).expect_err("must fail");
    assert!(matches!(error, super::ConfigError::Syntax { .. }));
}

#[test]
fn config_write_limits_can_only_be_lowered_not_raised() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    let text_high = format!(
        "{CONFIG}[profiles.local.write_limits]
max_write_bytes = 99999999
"
    );
    std::fs::write(&path, text_high).unwrap();
    let err_high =
        Config::load(ConfigSource::File(path.clone())).expect_err("must reject high limit");
    assert!(matches!(
        err_high,
        super::ConfigError::Definition(DefinitionError::InvalidToolLimits)
    ));

    let text_zero = format!(
        "{CONFIG}[profiles.local.write_limits]
max_write_bytes = 0
"
    );
    std::fs::write(&path, text_zero).unwrap();
    let err_zero = Config::load(ConfigSource::File(path)).expect_err("must reject zero limit");
    assert!(matches!(
        err_zero,
        super::ConfigError::Definition(DefinitionError::InvalidToolLimits)
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
const MCP_CONFIG: &str = r#"
version = 1
default_profile = "local"

[profiles.local]
provider = "openai-chat"
model = "local-model"
api_key_env = "FIXTURE_TOKEN"
mcp = ["git"]
"#;

const MCP_JSON: &str = r#"{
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
      "headers": { "Authorization": "Bearer ${DOCS_MCP_TOKEN}" }
    }
  }
}
"#;

fn mcp_config(dir: &std::path::Path) -> Config {
    let toml_path = dir.join("config.toml");
    let json_path = dir.join("mcp.json");
    std::fs::write(&toml_path, MCP_CONFIG).unwrap();
    std::fs::write(&json_path, MCP_JSON).unwrap();
    Config::load(ConfigSource::File(toml_path)).unwrap()
}

#[test]
fn wm11_valid_mcp_servers_load_with_defaults_and_preset_selection() {
    let dir = tempfile::tempdir().unwrap();
    let config = mcp_config(dir.path());
    let servers = config.mcp_servers();
    assert_eq!(servers.len(), 2);
    let git = &servers["git"];
    assert_eq!(git.command.as_deref(), Some("uvx"));
    assert_eq!(git.args, ["mcp-server-git", "--repository", "."]);
    assert_eq!(git.env["LOG_LEVEL"], "warn");
    assert_eq!(git.env["GIT_AUTHOR_NAME"], "${GIT_AUTHOR_NAME}");
    assert_eq!(git.startup_timeout_sec, 12);
    assert_eq!(git.tool_timeout_sec, 120);
    assert_eq!(
        git.enabled_tools.as_deref(),
        Some(&["git_status".to_owned(), "git_diff".to_owned()][..])
    );
    assert_eq!(git.approval, tars_kernel::definition::McpApproval::Writes);
    assert!(git.required);
    assert_eq!(
        git.tools["git_status"].approval,
        tars_kernel::definition::McpApproval::Approve
    );

    let docs = &servers["docs"];
    assert_eq!(docs.url.as_deref(), Some("https://example.invalid/mcp"));
    assert_eq!(docs.headers["Authorization"], "Bearer ${DOCS_MCP_TOKEN}");
    // Omitted sparse fields take the documented snapshot defaults.
    assert_eq!(docs.startup_timeout_sec, 10);
    assert_eq!(docs.tool_timeout_sec, 60);
    assert_eq!(docs.approval, tars_kernel::definition::McpApproval::Prompt);
    assert!(!docs.required);
    assert!(docs.args.is_empty());
    assert!(docs.env.is_empty());
    assert!(docs.tools.is_empty());

    let preset = config.preset(None).unwrap().unwrap();
    assert_eq!(preset.mcp_servers.len(), 1);
    assert_eq!(preset.mcp_servers[0].id, "git");
    let frozen = config
        .definition(None, DefinitionOverrides::default())
        .unwrap();
    assert_eq!(frozen.mcp_servers, preset.mcp_servers);

    let docs_only = config
        .definition(
            None,
            DefinitionOverrides {
                mcp: Some(vec!["docs".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(docs_only.mcp_servers.len(), 1);
    assert_eq!(docs_only.mcp_servers[0], *docs);
    let disabled = config
        .definition(
            None,
            DefinitionOverrides {
                mcp: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(disabled.mcp_servers.is_empty());
    assert!(
        serde_json::to_value(&disabled)
            .unwrap()
            .get("mcp_servers")
            .is_none()
    );
}

#[test]
fn wm11_tool_override_without_approval_inherits_the_server_setting() {
    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("config.toml");
    let json_path = dir.path().join("mcp.json");
    std::fs::write(&toml_path, "version = 1\n").unwrap();
    std::fs::write(
        &json_path,
        r#"{
  "mcpServers": {
    "git": {
      "command": "uvx",
      "approval": "writes",
      "enabledTools": ["git_status", "git_diff"],
      "tools": {
        "git_status": {},
        "git_diff": { "approval": "approve" }
      }
    },
    "docs": {
      "url": "https://example.invalid/mcp",
      "tools": { "search": {} }
    }
  }
}"#,
    )
    .unwrap();
    let config = Config::load(ConfigSource::File(toml_path)).unwrap();
    let git = &config.mcp_servers()["git"];
    assert_eq!(
        git.tools["git_status"].approval,
        tars_kernel::definition::McpApproval::Writes
    );
    assert_eq!(
        git.tools["git_diff"].approval,
        tars_kernel::definition::McpApproval::Approve
    );
    // Without a server-level setting the inherited value is the documented default Prompt.
    assert_eq!(
        config.mcp_servers()["docs"].tools["search"].approval,
        tars_kernel::definition::McpApproval::Prompt
    );
}

#[test]
fn wm11_claude_code_style_snippets_load_successfully() {
    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("config.toml");
    let json_path = dir.path().join("mcp.json");
    std::fs::write(&toml_path, "version = 1\n").unwrap();
    std::fs::write(
        &json_path,
        r#"{
  "mcpServers": {
    "implicit-stdio": {
      "command": "node",
      "args": ["server.js", "--dir", "${WORK_DIR:-.}"]
    },
    "explicit-stdio": {
      "type": "stdio",
      "command": "python",
      "args": ["-m", "mcp_server"],
      "env": { "HOST": "${HOST:-127.0.0.1}" }
    },
    "implicit-http": {
      "url": "https://api.example.com/mcp",
      "headers": { "Authorization": "Bearer ${API_TOKEN}" }
    },
    "explicit-http": {
      "type": "http",
      "url": "https://api.example.com/mcp",
      "headers": { "X-API-Key": "${API_KEY}" }
    },
    "streamable-http": {
      "type": "streamable-http",
      "url": "https://api.example.com/streamable",
      "headers": { "Authorization": "Bearer ${STREAM_TOKEN}" }
    }
  }
}"#,
    )
    .unwrap();
    let config = Config::load(ConfigSource::File(toml_path)).unwrap();
    assert_eq!(config.mcp_servers().len(), 5);
    assert_eq!(
        config.mcp_servers()["implicit-stdio"].args,
        ["server.js", "--dir", "${WORK_DIR:-.}"]
    );
    assert_eq!(
        config.mcp_servers()["explicit-stdio"].env["HOST"],
        "${HOST:-127.0.0.1}"
    );
    assert_eq!(
        config.mcp_servers()["explicit-http"].headers["X-API-Key"],
        "${API_KEY}"
    );
}

#[test]
fn wm11_ignored_foreign_keys_produce_warnings_and_do_not_relax_settings() {
    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("config.toml");
    let json_path = dir.path().join("mcp.json");
    std::fs::write(&toml_path, "version = 1\n").unwrap();
    std::fs::write(
        &json_path,
        r#"{
  "mcpServers": {
    "git": {
      "command": "uvx",
      "disabled": true,
      "autoApprove": ["git_status"],
      "alwaysAllow": ["git_diff"],
      "trust": "all",
      "description": "Git server"
    }
  }
}"#,
    )
    .unwrap();
    let config = Config::load(ConfigSource::File(toml_path)).unwrap();
    let warnings = config.warnings();
    assert_eq!(warnings.len(), 5);
    for key in [
        "disabled",
        "autoApprove",
        "alwaysAllow",
        "trust",
        "description",
    ] {
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("git") && w.contains(key)),
            "warning for {key} missing: {warnings:?}"
        );
    }
    let git = &config.mcp_servers()["git"];
    assert_eq!(git.approval, tars_kernel::definition::McpApproval::Prompt);
    assert!(git.tools.is_empty());
}

#[test]
fn wm11_invalid_mcp_json_cases_are_rejected_without_echoing_values() {
    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("config.toml");
    let json_path = dir.path().join("mcp.json");
    std::fs::write(&toml_path, "version = 1\n").unwrap();

    let secret = "secret_do_not_leak_9876";
    let cases = [
        // Unknown keys
        (r#"{"mcpServers": {"git": {"command": "uvx", "cwd": "/tmp"}}}"#, "cwd"),
        (r#"{"mcpServers": {"git": {"command": "uvx", "timeout": 10}}}"#, "startupTimeoutSec"),
        (r#"{"mcpServers": {"git": {"command": "uvx", "unknown_key": "x"}}}"#, "unknown key"),
        (r#"{"mcpServers": {}, "extra_root": true}"#, "extra_root"),
        // Invalid id
        (r#"{"mcpServers": {"Git": {"command": "uvx"}}}"#, "id"),
        (r#"{"mcpServers": {"git_server": {"command": "uvx"}}}"#, "id"),
        // Mutually exclusive command / url
        (r#"{"mcpServers": {"git": {"command": "uvx", "url": "https://example.invalid"}}}"#, "mutually exclusive"),
        (r#"{"mcpServers": {"git": {}}}"#, "exactly one"),
        // type errors
        (r#"{"mcpServers": {"git": {"type": "sse", "url": "https://example.invalid"}}}"#, "sse"),
        (r#"{"mcpServers": {"git": {"type": "http", "command": "uvx"}}}"#, "incompatible"),
        (r#"{"mcpServers": {"git": {"type": "stdio", "url": "https://example.invalid"}}}"#, "incompatible"),
        // Type specific field violations
        (r#"{"mcpServers": {"git": {"command": "uvx", "headers": {"X": "Y"}}}}"#, "not allowed for stdio"),
        (r#"{"mcpServers": {"git": {"url": "https://example.invalid", "args": ["a"]}}}"#, "not allowed for HTTP"),
        (r#"{"mcpServers": {"git": {"url": "https://example.invalid", "env": {"A": "B"}}}}"#, "not allowed for HTTP"),
        // enabledTools and disabledTools together
        (r#"{"mcpServers": {"git": {"command": "uvx", "enabledTools": ["a"], "disabledTools": ["b"]}}}"#, "mutually exclusive"),
        // Transport headers
        (r#"{"mcpServers": {"docs": {"url": "https://example.invalid", "headers": {"Accept": "text/html"}}}}"#, "transport"),
        (r#"{"mcpServers": {"docs": {"url": "https://example.invalid", "headers": {"Content-Type": "text/html"}}}}"#, "transport"),
        (r#"{"mcpServers": {"docs": {"url": "https://example.invalid", "headers": {"Last-Event-Id": "1"}}}}"#, "transport"),
        (r#"{"mcpServers": {"docs": {"url": "https://example.invalid", "headers": {"Mcp-Session-Id": "abc"}}}}"#, "transport"),
        (r#"{"mcpServers": {"docs": {"url": "https://example.invalid", "headers": {"mcp-protocol-version": "1.0"}}}}"#, "transport"),
        // Duplicate headers case difference
        (r#"{"mcpServers": {"docs": {"url": "https://example.invalid", "headers": {"X-Header": "a", "x-header": "b"}}}}"#, "duplicate header"),
        // Literal secrets in Authorization
        (format!(r#"{{"mcpServers": {{"docs": {{"url": "https://example.invalid", "headers": {{"Authorization": "{secret}"}}}}}}}}"#).leak(), "Authorization"),
        (format!(r#"{{"mcpServers": {{"docs": {{"url": "https://example.invalid", "headers": {{"Authorization": "Bearer ${{TOKEN:-{secret}}}"}}}}}}}}"#).leak(), "Authorization"),
        // Literal secrets in X-API-Key
        (format!(r#"{{"mcpServers": {{"docs": {{"url": "https://example.invalid", "headers": {{"X-API-Key": "{secret}"}}}}}}}}"#).leak(), "X-API-Key"),
        (format!(r#"{{"mcpServers": {{"docs": {{"url": "https://example.invalid", "headers": {{"X-API-Key": "${{API_KEY:-{secret}}}"}}}}}}}}"#).leak(), "X-API-Key"),
        // Literal secrets in GITHUB_TOKEN env
        (format!(r#"{{"mcpServers": {{"git": {{"command": "uvx", "env": {{"GITHUB_TOKEN": "{secret}"}}}}}}}}"#).leak(), "GITHUB_TOKEN"),
        (format!(r#"{{"mcpServers": {{"git": {{"command": "uvx", "env": {{"GITHUB_TOKEN": "${{TOKEN:-{secret}}}"}}}}}}}}"#).leak(), "GITHUB_TOKEN"),
        // approval: "auto"
        (r#"{"mcpServers": {"git": {"command": "uvx", "approval": "auto"}}}"#, "approve"),
        (r#"{"mcpServers": {"git": {"command": "uvx", "tools": {"st": {"approval": "auto"}}}}}"#, "approve"),
        // command does not expand variables
        (r#"{"mcpServers": {"git": {"command": "uvx ${CMD}"}}}"#, "command does not expand"),
        // syntax error in template
        (r#"{"mcpServers": {"git": {"command": "uvx", "args": ["${UNCLOSED"]}}}"#, "variable syntax"),
    ];

    for (json_content, expected_needle) in cases {
        std::fs::write(&json_path, json_content).unwrap();
        let error = Config::load(ConfigSource::File(toml_path.clone()))
            .expect_err("must fail")
            .to_string();
        assert!(
            error
                .to_ascii_lowercase()
                .contains(&expected_needle.to_ascii_lowercase()),
            "expected needle {expected_needle:?} in error: {error}"
        );
        assert!(!error.contains(secret), "secret leaked in error: {error}");
    }
}

#[test]
fn wm11_config_toml_with_mcp_servers_table_fails_with_explicit_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("config.toml");
    std::fs::write(
        &toml_path,
        "version = 1\n[mcp_servers.git]\ncommand = \"uvx\"\n",
    )
    .unwrap();
    let error = Config::load(ConfigSource::File(toml_path)).unwrap_err();
    assert!(matches!(error, super::ConfigError::McpConfiguredInToml));
    assert_eq!(error.to_string(), "MCP servers are configured in mcp.json");
}

#[test]
fn wm11_unknown_duplicate_and_invalid_mcp_selections_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("config.toml");
    let json_path = dir.path().join("mcp.json");
    std::fs::write(&json_path, MCP_JSON).unwrap();

    std::fs::write(
        &toml_path,
        MCP_CONFIG.replace("mcp = [\"git\"]", "mcp = [\"absent\"]"),
    )
    .unwrap();
    let error = Config::load(ConfigSource::File(toml_path.clone())).expect_err("must reject");
    assert!(matches!(
        error,
        super::ConfigError::UnknownMcpServer(ref id) if id == "absent"
    ));

    std::fs::write(
        &toml_path,
        MCP_CONFIG.replace("mcp = [\"git\"]", "mcp = [\"git\", \"git\"]"),
    )
    .unwrap();
    let error = Config::load(ConfigSource::File(toml_path.clone())).expect_err("must reject");
    assert!(matches!(
        error,
        super::ConfigError::InvalidMcpServer(ref id) if id == "git"
    ));
}

#[test]
fn wm11_parse_mcp_boundaries_are_explicit() {
    assert!(super::parse_mcp("").unwrap().is_empty());
    assert!(super::parse_mcp("   ").unwrap().is_empty());
    assert_eq!(super::parse_mcp(" git , docs ").unwrap(), ["git", "docs"]);
    for value in [
        "git,,docs",
        ",git",
        "git,",
        "git,git",
        "Git",
        "git_hub",
        "git hub",
    ] {
        assert!(
            matches!(
                super::parse_mcp(value),
                Err(super::ConfigError::InvalidMcpServer(_))
            ),
            "{value:?}"
        );
    }
    assert!(matches!(
        super::parse_mcp(&"a".repeat(17)),
        Err(super::ConfigError::InvalidMcpServer(_))
    ));
}

#[test]
fn wm11_more_than_eight_selected_servers_fail_definition_validation() {
    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("config.toml");
    let json_path = dir.path().join("mcp.json");

    let mut servers_json = String::from("{\n  \"mcpServers\": {\n");
    for index in 0..9 {
        servers_json.push_str(&format!(
            "    \"server-{index}\": {{ \"url\": \"https://example.invalid/mcp\" }}{}\n",
            if index == 8 { "" } else { "," }
        ));
    }
    servers_json.push_str("  }\n}\n");
    std::fs::write(&json_path, servers_json).unwrap();

    let ids: Vec<String> = (0..9).map(|index| format!("\"server-{index}\"")).collect();
    let toml_text = format!(
        "version = 1\n[profiles.local]\nprovider = \"openai-chat\"\nmodel = \"m\"\nmcp = [{}]\n",
        ids.join(", ")
    );
    std::fs::write(&toml_path, toml_text).unwrap();

    assert!(matches!(
        Config::load(ConfigSource::File(toml_path)),
        Err(super::ConfigError::Definition(
            DefinitionError::InvalidMcpConfig
        ))
    ));
}

#[test]
fn wm11_selection_without_any_configured_servers_is_unknown() {
    let config = Config::load(ConfigSource::Disabled).unwrap();
    assert!(config.mcp_servers().is_empty());
    assert!(matches!(
        config.definition(
            None,
            DefinitionOverrides {
                provider: Some(Provider::OpenAiChat),
                model: Some("fixture".into()),
                mcp: Some(vec!["git".into()]),
                ..Default::default()
            },
        ),
        Err(super::ConfigError::UnknownMcpServer(id)) if id == "git"
    ));
}

#[test]
fn wm11_mcp_config_location_rules() {
    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("config.toml");
    let json_path = dir.path().join("mcp.json");
    std::fs::write(&toml_path, "version = 1\n").unwrap();
    std::fs::write(&json_path, r#"{"mcpServers": {"git": {"command": "uvx"}}}"#).unwrap();

    // Sibling mcp.json in the same directory as an explicit config file is loaded.
    let config = Config::load(ConfigSource::File(toml_path.clone())).unwrap();
    assert_eq!(config.mcp_servers().len(), 1);
    assert_eq!(config.mcp_source(), Some(json_path.as_path()));

    // Missing mcp.json in the same directory yields empty servers without error.
    let dir2 = tempfile::tempdir().unwrap();
    let toml2 = dir2.path().join("config.toml");
    std::fs::write(&toml2, "version = 1\n").unwrap();
    let config2 = Config::load(ConfigSource::File(toml2)).unwrap();
    assert!(config2.mcp_servers().is_empty());
    assert_eq!(config2.mcp_source(), None);

    // Disabled config source never reads mcp.json even if present in the directory.
    let disabled = Config::load(ConfigSource::Disabled).unwrap();
    assert!(disabled.mcp_servers().is_empty());
    assert_eq!(disabled.mcp_source(), None);
}

#[test]
fn invalid_tool_names_are_derived_from_the_single_builtin_list() {
    let error = super::parse_tools("list_directory,bogus")
        .unwrap_err()
        .to_string();
    for tool in tars_kernel::definition::WorkspaceTool::ALL {
        assert!(
            error.contains(tool.name()),
            "{tool:?} missing from: {error}"
        );
    }
}

#[test]
fn parse_tools_and_toml_profile_resolve_find_files() {
    use tars_kernel::definition::WorkspaceTool;
    assert_eq!(
        super::parse_tools("find_files").unwrap(),
        vec![WorkspaceTool::FindFiles]
    );
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let file = directory.path().join("config.toml");
    let text = format!("{CONFIG}\nworkspace_root = \"workspace\"\ntools = [\"find_files\"]\n");
    std::fs::write(&file, text).unwrap();
    let config = Config::load(ConfigSource::File(file)).unwrap();
    let definition = config.definition(None, Default::default()).unwrap();
    assert_eq!(definition.tools, vec![WorkspaceTool::FindFiles]);
}

#[test]
fn command_profile_resolves_defaults_and_network_override() {
    use tars_kernel::definition::{CommandNetwork, CommandSettings, WorkspaceTool};
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let file = directory.path().join("config.toml");
    let text = format!(
        "{CONFIG}\nworkspace_root = \"workspace\"\ntools = [\"run_command\"]\n[profiles.local.command]\nnetwork = \"none\"\ndefault_timeout_secs = 30\nmax_timeout_secs = 60\n"
    );
    std::fs::write(&file, text).unwrap();
    let config = Config::load(ConfigSource::File(file)).unwrap();
    let definition = config.definition(None, Default::default()).unwrap();
    assert_eq!(
        definition.command,
        Some(CommandSettings {
            network: CommandNetwork::None,
            default_timeout_secs: 30,
            max_timeout_secs: 60,
        })
    );
    assert_eq!(definition.tools, vec![WorkspaceTool::RunCommand]);
    let overridden = config
        .definition(
            None,
            DefinitionOverrides {
                command_network: Some(CommandNetwork::Open),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(overridden.command.unwrap().network, CommandNetwork::Open);
    assert_eq!(overridden.command.unwrap().default_timeout_secs, 30);
}

#[test]
fn command_settings_without_run_command_are_refused_by_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let file = directory.path().join("config.toml");
    let text = format!(
        "{CONFIG}\nworkspace_root = \"workspace\"\ntools = [\"read_file\"]\n[profiles.local.command]\nmax_timeout_secs = 60\n"
    );
    std::fs::write(&file, text).unwrap();
    assert!(Config::load(ConfigSource::File(file)).is_err());
}

#[test]
fn compaction_profile_fields_resolve_and_invalid_values_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text =
        format!("{CONFIG}context_window = 200000\nauto_compact = false\ncompact_threshold = 55\n");
    std::fs::write(&path, text).unwrap();
    let config = Config::load(ConfigSource::File(path.clone())).unwrap();
    let definition = config
        .definition(None, DefinitionOverrides::default())
        .unwrap();
    assert_eq!(definition.context_window, Some(200_000));
    assert!(!definition.auto_compact);
    assert_eq!(definition.compact_threshold, 55);
    let explicit = config
        .definition(
            None,
            DefinitionOverrides {
                context_window: Some(128_000),
                auto_compact: Some(true),
                compact_threshold: Some(80),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(explicit.context_window, Some(128_000));
    assert!(explicit.auto_compact);
    assert_eq!(explicit.compact_threshold, 80);
    let defaults = Config::load(ConfigSource::Disabled)
        .unwrap()
        .definition(
            None,
            DefinitionOverrides {
                provider: Some(Provider::OpenAiChat),
                model: Some("m".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(defaults.context_window, None);
    assert!(defaults.auto_compact);
    assert_eq!(defaults.compact_threshold, 70);
    for broken in [
        "context_window = 0",
        "compact_threshold = 9",
        "compact_threshold = 96",
    ] {
        std::fs::write(&path, format!("{CONFIG}{broken}\n")).unwrap();
        assert!(
            Config::load(ConfigSource::File(path.clone())).is_err()
                || config
                    .definition(None, DefinitionOverrides::default())
                    .is_err(),
            "accepted {broken}"
        );
    }
}

#[test]
fn external_tools_section_selects_the_ripgrep_source_and_defaults_to_auto() {
    use crate::ToolSource;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");

    std::fs::write(&path, "version = 1\n").unwrap();
    let config = Config::load(ConfigSource::File(path.clone())).unwrap();
    assert_eq!(config.ripgrep_source(), &ToolSource::Auto);
    assert_eq!(
        Config::load(ConfigSource::Disabled)
            .unwrap()
            .ripgrep_source(),
        &ToolSource::Auto
    );

    std::fs::write(&path, "version = 1\n[external_tools]\nrg = \"auto\"\n").unwrap();
    let config = Config::load(ConfigSource::File(path.clone())).unwrap();
    assert_eq!(config.ripgrep_source(), &ToolSource::Auto);

    std::fs::write(&path, "version = 1\n[external_tools]\nrg = \"managed\"\n").unwrap();
    let config = Config::load(ConfigSource::File(path.clone())).unwrap();
    assert_eq!(config.ripgrep_source(), &ToolSource::Managed);

    std::fs::write(&path, "version = 1\n[external_tools]\nrg = \"system\"\n").unwrap();
    let config = Config::load(ConfigSource::File(path.clone())).unwrap();
    assert_eq!(config.ripgrep_source(), &ToolSource::System);

    // Platform-absolute path: `/opt/rg` is not absolute on Windows. The path is
    // built from the real temporary directory and written with forward slashes
    // so the TOML basic string needs no escaping.
    let absolute = std::env::temp_dir().join("tars-config-rg");
    let absolute_text = absolute.to_string_lossy().replace('\\', "/");
    std::fs::write(
        &path,
        format!("version = 1\n[external_tools]\nrg = \"{absolute_text}\"\n"),
    )
    .unwrap();
    let config = Config::load(ConfigSource::File(path.clone())).unwrap();
    assert_eq!(
        config.ripgrep_source(),
        &ToolSource::Path(std::path::PathBuf::from(&absolute_text))
    );

    std::fs::write(&path, "version = 1\n[external_tools]\n").unwrap();
    let config = Config::load(ConfigSource::File(path.clone())).unwrap();
    assert_eq!(config.ripgrep_source(), &ToolSource::Auto);

    for text in [
        "version = 1\n[external_tools]\nrg = \"relative/rg\"\n",
        "version = 1\n[external_tools]\nrg = \"\"\n",
        "version = 1\n[external_tools]\nrg = \"~/bin/rg\"\n",
    ] {
        std::fs::write(&path, text).unwrap();
        let message = Config::load(ConfigSource::File(path.clone()))
            .expect_err("must reject")
            .to_string();
        assert!(message.contains("[external_tools] rg"), "{message}");
        assert!(message.contains("\"auto\""), "{message}");
    }

    for text in [
        "version = 1\n[external_tools]\nrg = 5\n",
        "version = 1\n[external_tools]\nunknown = \"managed\"\n",
        "version = 1\n[external_tools]\nrg = \"managed\"\n[other]\nrg = \"managed\"\n",
    ] {
        std::fs::write(&path, text).unwrap();
        assert!(Config::load(ConfigSource::File(path.clone())).is_err());
    }
}

#[test]
fn prelude_and_skills_top_level_and_profile_overrides_and_relative_paths() {
    use tars_kernel::definition::{DynamicCustomSlot, StaticCustomSlot};

    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let top_skills = cfg_dir.join("top-skills");
    let prof_skills = cfg_dir.join("prof-skills");
    let default_skills = cfg_dir.join("skills");
    std::fs::create_dir_all(&top_skills).unwrap();
    std::fs::create_dir_all(&prof_skills).unwrap();
    std::fs::create_dir_all(&default_skills).unwrap();
    std::fs::write(cfg_dir.join("sys.md"), "Top system from file").unwrap();
    std::fs::write(cfg_dir.join("dyn.md"), "Top dynamic from file").unwrap();
    std::fs::write(cfg_dir.join("prof-dyn.md"), "Profile dynamic from file").unwrap();

    let cfg_path = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
version = 1
default_profile = "base"

[prelude]
system_prompt_file = "sys.md"
dynamic_context_file = "dyn.md"

[skills]
dirs = ["top-skills"]
include_workspace = true

[profiles.base]
provider = "openai-chat"
model = "base-model"

[profiles.custom]
provider = "openai-chat"
model = "custom-model"
system_prompt = "Profile inline system"
dynamic_context_file = "prof-dyn.md"
skill_dirs = ["prof-skills"]
include_workspace_skills = false
"#,
    )
    .unwrap();

    let config = Config::load(ConfigSource::File(cfg_path)).unwrap();
    let canon_cfg_dir = cfg_dir.canonicalize().unwrap();
    assert_eq!(config.config_dir(), Some(canon_cfg_dir.as_path()));

    // Base profile inherits top-level [prelude] and [skills]
    let base_def = config
        .definition(Some("base"), DefinitionOverrides::default())
        .unwrap();
    assert_eq!(
        base_def.prelude.static_custom,
        Some(StaticCustomSlot::new("Top system from file"))
    );
    assert_eq!(
        base_def.prelude.dynamic_custom,
        Some(DynamicCustomSlot::File(
            cfg_dir.join("dyn.md").canonicalize().unwrap()
        ))
    );
    assert_eq!(base_def.prelude.config_dir, Some(canon_cfg_dir.clone()));
    assert_eq!(
        base_def.prelude.skill_dirs,
        vec![top_skills.canonicalize().unwrap()]
    );
    assert!(base_def.prelude.include_workspace_skills);
    assert!(base_def.prelude.skills_enabled);

    // Custom profile overrides top-level fields (even switching file <-> inline)
    let custom_def = config
        .definition(Some("custom"), DefinitionOverrides::default())
        .unwrap();
    assert_eq!(
        custom_def.prelude.static_custom,
        Some(StaticCustomSlot::new("Profile inline system"))
    );
    assert_eq!(
        custom_def.prelude.dynamic_custom,
        Some(DynamicCustomSlot::File(
            cfg_dir.join("prof-dyn.md").canonicalize().unwrap()
        ))
    );
    assert_eq!(
        custom_def.prelude.skill_dirs,
        vec![prof_skills.canonicalize().unwrap()]
    );
    assert!(!custom_def.prelude.include_workspace_skills);

    // When [skills] is omitted, default <config_dir>/skills is included if it exists
    let minimal_path = cfg_dir.join("minimal.toml");
    std::fs::write(
        &minimal_path,
        r#"
version = 1
[profiles.base]
provider = "openai-chat"
model = "base-model"
"#,
    )
    .unwrap();
    let minimal_cfg = Config::load(ConfigSource::File(minimal_path)).unwrap();
    let minimal_def = minimal_cfg
        .definition(Some("base"), DefinitionOverrides::default())
        .unwrap();
    assert_eq!(
        minimal_def.prelude.skill_dirs,
        vec![default_skills.canonicalize().unwrap()]
    );

    // Missing default <config_dir>/skills is silently skipped; explicit dirs=[] suppresses default
    std::fs::remove_dir_all(&default_skills).unwrap();
    let no_default_cfg = Config::load(ConfigSource::File(cfg_dir.join("minimal.toml"))).unwrap();
    let no_default_def = no_default_cfg
        .definition(Some("base"), DefinitionOverrides::default())
        .unwrap();
    assert!(no_default_def.prelude.skill_dirs.is_empty());
}

#[test]
fn prelude_and_skills_reject_same_level_conflicts_and_missing_or_wrong_type_explicit_paths() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let existing_file = dir.path().join("file.txt");
    let existing_dir = dir.path().join("subdir");
    std::fs::write(&existing_file, "ok").unwrap();
    std::fs::create_dir_all(&existing_dir).unwrap();

    // Same-level inline + file conflict at top-level or profile
    for bad in [
        "version = 1\n[prelude]\nsystem_prompt = \"a\"\nsystem_prompt_file = \"file.txt\"\n",
        "version = 1\n[prelude]\ndynamic_context = \"a\"\ndynamic_context_file = \"file.txt\"\n",
        "version = 1\n[profiles.p]\nprovider = \"openai-chat\"\nmodel = \"m\"\nsystem_prompt = \"a\"\nsystem_prompt_file = \"file.txt\"\n",
        "version = 1\n[profiles.p]\nprovider = \"openai-chat\"\nmodel = \"m\"\ndynamic_context = \"a\"\ndynamic_context_file = \"file.txt\"\n",
        // Missing explicit paths and wrong types
        "version = 1\n[prelude]\nsystem_prompt_file = \"missing.md\"\n",
        "version = 1\n[prelude]\nsystem_prompt_file = \"subdir\"\n",
        "version = 1\n[prelude]\ndynamic_context_file = \"missing.md\"\n",
        "version = 1\n[prelude]\ndynamic_context_file = \"subdir\"\n",
        "version = 1\n[skills]\ndirs = [\"missing-dir\"]\n",
        "version = 1\n[skills]\ndirs = [\"file.txt\"]\n",
        // No ~ or $VAR expansion (literal missing path fails)
        "version = 1\n[skills]\ndirs = [\"~/skills\"]\n",
        "version = 1\n[prelude]\nsystem_prompt_file = \"$HOME/sys.md\"\n",
    ] {
        std::fs::write(&cfg_path, bad).unwrap();
        assert!(
            Config::load(ConfigSource::File(cfg_path.clone())).is_err(),
            "should reject:\n{bad}"
        );
    }
}

#[test]
fn user_tars_dir_prefers_absolute_tars_home_and_falls_back_to_dot_tars() {
    use super::resolve_user_tars_dir;
    use std::path::{Path, PathBuf};

    let tars_home = std::env::temp_dir().join("tars-home-override");
    let home = std::env::temp_dir().join("tars-user-home");

    assert_eq!(
        resolve_user_tars_dir(Some(&tars_home), Some(&home)),
        Some(tars_home.clone())
    );
    assert_eq!(
        resolve_user_tars_dir(Some(Path::new("relative-tars-home")), Some(&home)),
        Some(home.join(".tars"))
    );
    assert_eq!(
        resolve_user_tars_dir(Some(Path::new("")), Some(&home)),
        Some(home.join(".tars"))
    );
    assert_eq!(
        resolve_user_tars_dir(None, Some(&home)),
        Some(home.join(".tars"))
    );
    assert_eq!(resolve_user_tars_dir(None, Some(Path::new(""))), None);
    assert_eq!(resolve_user_tars_dir(None, Some(Path::new("."))), None);
    assert_eq!(
        resolve_user_tars_dir(None, Some(Path::new("relative-home"))),
        None
    );
    assert_eq!(
        resolve_user_tars_dir(Some(&PathBuf::from("relative")), None),
        None
    );
    assert_eq!(resolve_user_tars_dir(None, None), None);
}

#[test]
fn discover_uses_tars_home_then_home_dot_tars_and_handles_missing_roots() {
    const MODE: &str = "TARS_CONFIG_DISCOVER_TEST_MODE";
    const EXPECTED: &str = "TARS_CONFIG_DISCOVER_TEST_EXPECTED";
    if let Some(mode) = std::env::var_os(MODE) {
        let config = Config::load(ConfigSource::Discover).unwrap();
        match mode.to_str().unwrap() {
            "tars_home" | "home_fallback" => {
                let expected = std::path::PathBuf::from(std::env::var_os(EXPECTED).unwrap());
                let expected_canon = expected.canonicalize().unwrap();
                assert_eq!(
                    config.source(),
                    Some(expected.join("config.toml").as_path())
                );
                assert_eq!(config.config_dir(), Some(expected_canon.as_path()));
                assert_eq!(
                    config
                        .definition(None, DefinitionOverrides::default())
                        .unwrap()
                        .model,
                    "discovered-model"
                );
            }
            "missing" => {
                assert!(config.source().is_none());
                assert!(config.config_dir().is_none());
                assert!(config.preset(None).unwrap().is_none());
            }
            other => panic!("unexpected mode: {other}"),
        }
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let tars_home = dir.path().join("custom-tars-home");
    std::fs::create_dir(&tars_home).unwrap();
    let toml_body = "version = 1\ndefault_profile = 'p'\n[profiles.p]\nprovider = 'openai-chat'\nmodel = 'discovered-model'\n";
    std::fs::write(tars_home.join("config.toml"), toml_body).unwrap();

    let user_home = dir.path().join("user-home");
    let dot_tars = user_home.join(".tars");
    std::fs::create_dir_all(&dot_tars).unwrap();
    std::fs::write(dot_tars.join("config.toml"), toml_body).unwrap();

    let run = |mode: &str,
               tars_home_env: Option<&str>,
               home_env: Option<&std::path::Path>,
               expected: Option<&std::path::Path>| {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.arg("--exact")
            .arg("config::tests::discover_uses_tars_home_then_home_dot_tars_and_handles_missing_roots")
            .env(MODE, mode)
            .env_remove("TARS_CONFIG")
            .env_remove("TARS_HOME")
            .env_remove("HOME")
            .env_remove("USERPROFILE");
        if let Some(value) = tars_home_env {
            cmd.env("TARS_HOME", value);
        }
        if let Some(home) = home_env {
            cmd.env("HOME", home).env("USERPROFILE", home);
        }
        if let Some(path) = expected {
            cmd.env(EXPECTED, path);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "mode={mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run(
        "tars_home",
        Some(tars_home.to_str().unwrap()),
        Some(&user_home),
        Some(&tars_home),
    );
    run(
        "home_fallback",
        Some("relative-ignored"),
        Some(&user_home),
        Some(&dot_tars),
    );
    run("home_fallback", Some(""), Some(&user_home), Some(&dot_tars));
    run("home_fallback", None, Some(&user_home), Some(&dot_tars));
    run("missing", None, None, None);
    run("missing", Some("relative-ignored"), None, None);
    run("missing", None, Some(std::path::Path::new(".")), None);
    run(
        "missing",
        Some(""),
        Some(std::path::Path::new("relative-home")),
        None,
    );
}

#[test]
fn code_execution_toml_defaults_profiles_overrides_and_validation() {
    use tars_kernel::definition::CodeExecutionSettings;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    // 1. Default disabled when omitted.
    std::fs::write(
        &path,
        r#"
version = 1
default_profile = "plain"
[profiles.plain]
provider = "openai-chat"
model = "m"
"#,
    )
    .unwrap();
    let cfg = Config::load(ConfigSource::File(path.clone())).unwrap();
    assert_eq!(
        cfg.definition(None, Default::default())
            .unwrap()
            .code_execution,
        None
    );

    // 2. Top-level [code_execution] + profile [profiles.<name>.code_execution] + overrides.
    std::fs::write(
        &path,
        r#"
version = 1
default_profile = "base"

[code_execution]
enabled = false
timeout_secs = 45
max_subcalls = 128

[profiles.base]
provider = "openai-chat"
model = "m"

[profiles.enabled_custom]
provider = "openai-chat"
model = "m"
[profiles.enabled_custom.code_execution]
enabled = true
memory_limit_bytes = 16777216
max_concurrency = 4
max_output_bytes = 8192
"#,
    )
    .unwrap();
    let cfg = Config::load(ConfigSource::File(path.clone())).unwrap();

    // Base inherits top-level disabled=false -> normalized to None.
    let base_def = cfg.definition(Some("base"), Default::default()).unwrap();
    assert_eq!(base_def.code_execution, None);

    // Explicit enable override activates top-level limits for base profile.
    let base_enabled = cfg
        .definition(
            Some("base"),
            DefinitionOverrides {
                code_execution_enabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        base_enabled.code_execution,
        Some(CodeExecutionSettings {
            timeout_secs: 45,
            max_subcalls: 128,
            ..CodeExecutionSettings::default()
        })
    );

    // Profile with enabled=true merges top-level + profile limits.
    let custom_def = cfg
        .definition(Some("enabled_custom"), Default::default())
        .unwrap();
    assert_eq!(
        custom_def.code_execution,
        Some(CodeExecutionSettings {
            timeout_secs: 45,
            memory_limit_bytes: 16 * 1024 * 1024,
            max_subcalls: 128,
            max_concurrency: 4,
            max_output_bytes: 8192,
            ..CodeExecutionSettings::default()
        })
    );

    // Explicit disable override turns off an enabled profile -> normalized to None.
    let custom_disabled = cfg
        .definition(
            Some("enabled_custom"),
            DefinitionOverrides {
                code_execution_enabled: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(custom_disabled.code_execution, None);

    // 3. Unknown field in [code_execution] or [profiles.<name>.code_execution] rejected.
    for bad_toml in [
        "version = 1\n[code_execution]\nunknown_key = 1\n",
        "version = 1\n[profiles.p]\nprovider = \"openai-chat\"\nmodel = \"m\"\n[profiles.p.code_execution]\nunknown_key = 1\n",
    ] {
        std::fs::write(&path, bad_toml).unwrap();
        assert!(matches!(
            Config::load(ConfigSource::File(path.clone())),
            Err(super::ConfigError::Syntax { .. })
        ));
    }

    // 4. Out-of-range limits rejected even when enabled = false.
    for invalid_limits_toml in [
        "version = 1\n[code_execution]\nenabled = false\ntimeout_secs = 121\n",
        "version = 1\n[code_execution]\nmax_subcalls = 0\n",
        "version = 1\n[profiles.p]\nprovider = \"openai-chat\"\nmodel = \"m\"\n[profiles.p.code_execution]\nenabled = false\nmemory_limit_bytes = 1024\n",
        "version = 1\n[profiles.p]\nprovider = \"openai-chat\"\nmodel = \"m\"\n[profiles.p.code_execution]\nmax_output_bytes = 100\n",
    ] {
        std::fs::write(&path, invalid_limits_toml).unwrap();
        assert!(matches!(
            Config::load(ConfigSource::File(path.clone())),
            Err(super::ConfigError::Definition(
                DefinitionError::InvalidCodeExecutionSettings
            ))
        ));
    }
}

#[test]
fn agents_table_temperature_and_model_profiles_resolve_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let global_agents = cfg_dir.join("global-agents");
    let profile_agents = cfg_dir.join("profile-agents");
    std::fs::create_dir_all(&global_agents).unwrap();
    std::fs::create_dir_all(&profile_agents).unwrap();

    let toml_path = cfg_dir.join("config.toml");
    std::fs::write(
        &toml_path,
        r#"
version = 1
default_profile = "main"

[agents]
dirs = ["global-agents"]
include_workspace = false

[profiles.main]
provider = "openai-chat"
model = "gpt-4o"
api_key_env = "TARS_MAIN_KEY"
temperature = 0.35
reasoning_effort = "medium"

[profiles.fast]
provider = "anthropic"
model = "claude-haiku"
api_key_env = "TARS_ANTHROPIC_KEY"
max_tokens = 1024
temperature = 0.8
agent_dirs = ["profile-agents"]
include_workspace_agents = true
"#,
    )
    .unwrap();

    let config = Config::load(ConfigSource::File(toml_path)).unwrap();
    let main_def = config.definition(None, Default::default()).unwrap();
    assert_eq!(main_def.temperature.map(|t| t.as_f32()), Some(0.35));
    assert_eq!(
        main_def.prelude.agent_dirs,
        vec![global_agents.canonicalize().unwrap()]
    );
    assert!(!main_def.prelude.include_workspace_agents);
    assert!(main_def.prelude.agents_enabled);

    let fast_def = config
        .definition(
            Some("fast"),
            DefinitionOverrides {
                temperature: Some(0.25),
                prelude: super::PreludeOverrides {
                    agents_enabled: Some(false),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(fast_def.temperature.map(|t| t.as_f32()), Some(0.25));
    assert_eq!(
        fast_def.prelude.agent_dirs,
        vec![profile_agents.canonicalize().unwrap()]
    );
    assert!(fast_def.prelude.include_workspace_agents);
    assert!(!fast_def.prelude.agents_enabled);

    let profiles = config.model_profiles();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles["main"].model, "gpt-4o");
    assert_eq!(profiles["main"].temperature.map(|t| t.as_f32()), Some(0.35));
    assert_eq!(
        profiles["main"].credential,
        CredentialRef::Environment("TARS_MAIN_KEY".into())
    );
    assert_eq!(profiles["fast"].provider, Provider::Anthropic);
    assert_eq!(profiles["fast"].max_output_tokens, Some(1024));

    // Reject Anthropic profile temperature > 1.0
    let bad_toml = cfg_dir.join("bad.toml");
    std::fs::write(
        &bad_toml,
        r#"
version = 1
default_profile = "bad"
[profiles.bad]
provider = "anthropic"
model = "claude-haiku"
temperature = 1.5
"#,
    )
    .unwrap();
    assert!(Config::load(ConfigSource::File(bad_toml)).is_err());
}

#[test]
fn profile_accepts_credential_store_ref_and_rejects_conflicting_api_key_env() {
    let dir = tempfile::tempdir().unwrap();
    let ok_path = dir.path().join("ok.toml");
    std::fs::write(
        &ok_path,
        r#"
version = 1
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"
credential = "work_cred"
"#,
    )
    .unwrap();
    let config = Config::load(ConfigSource::File(ok_path)).unwrap();
    let def = config.preset(None).unwrap().unwrap();
    assert_eq!(def.credential, CredentialRef::Store("work_cred".into()));
    let profiles = config.model_profiles();
    assert_eq!(
        profiles["work"].credential,
        CredentialRef::Store("work_cred".into())
    );

    let conflict_path = dir.path().join("conflict.toml");
    std::fs::write(
        &conflict_path,
        r#"
version = 1
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"
credential = "work_cred"
api_key_env = "OPENAI_API_KEY"
"#,
    )
    .unwrap();
    let err = Config::load(ConfigSource::File(conflict_path)).unwrap_err();
    assert!(matches!(err, super::ConfigError::ConflictingCredential));

    let invalid_cred_path = dir.path().join("invalid_cred.toml");
    std::fs::write(
        &invalid_cred_path,
        r#"
version = 1
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"
credential = "work.dotted"
"#,
    )
    .unwrap();
    let err = Config::load(ConfigSource::File(invalid_cred_path)).unwrap_err();
    assert!(matches!(
        err,
        super::ConfigError::Definition(DefinitionError::InvalidCredentialReference)
    ));
}

#[test]
fn omitting_credentials_resolves_to_store_never_global_env() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
version = 1
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"

[profiles.claude]
provider = "anthropic"
model = "claude-sonnet-4-6"
max_tokens = 4096
"#,
    )
    .unwrap();
    let config = Config::load(ConfigSource::File(cfg_path)).unwrap();

    let work_def = config.preset(None).unwrap().unwrap();
    assert_eq!(work_def.credential, CredentialRef::Store("work".into()));

    let claude_def = config.preset(Some("claude")).unwrap().unwrap();
    assert_eq!(claude_def.credential, CredentialRef::Store("claude".into()));

    let profiles = config.model_profiles();
    assert_eq!(
        profiles["work"].credential,
        CredentialRef::Store("work".into())
    );
    assert_eq!(
        profiles["claude"].credential,
        CredentialRef::Store("claude".into())
    );

    // Ad-hoc resolution without profile or credential override uses provider.as_str().
    let disabled = Config::load(ConfigSource::Disabled).unwrap();
    for provider in [
        Provider::OpenAiChat,
        Provider::OpenAiResponses,
        Provider::Anthropic,
    ] {
        let adhoc = disabled
            .definition(
                None,
                DefinitionOverrides {
                    provider: Some(provider),
                    model: Some("fixture-model".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            adhoc.credential,
            CredentialRef::Store(provider.as_str().to_owned())
        );
    }

    // Invalid profile name omitting both credential and api_key_env fails at load time.
    let bad_profile_path = dir.path().join("bad-profile-name.toml");
    std::fs::write(
        &bad_profile_path,
        r#"
version = 1
default_profile = "work.dotted"

[profiles."work.dotted"]
provider = "openai-chat"
model = "gpt-4o"
"#,
    )
    .unwrap();
    let err = Config::load(ConfigSource::File(bad_profile_path)).unwrap_err();
    assert!(matches!(
        err,
        super::ConfigError::Definition(DefinitionError::InvalidCredentialReference)
    ));
}

#[test]
fn override_credential_and_api_key_env_priority_and_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
version = 1
default_profile = "store_prof"

[profiles.store_prof]
provider = "openai-chat"
model = "gpt-4o"
credential = "work"

[profiles.env_prof]
provider = "openai-chat"
model = "gpt-4o"
api_key_env = "CI_KEY"
"#,
    )
    .unwrap();
    let config = Config::load(ConfigSource::File(cfg_path)).unwrap();

    // Conflicting overrides are rejected.
    let conflict = config
        .definition(
            None,
            DefinitionOverrides {
                credential: Some("work".into()),
                api_key_env: Some("CI_KEY".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(matches!(
        conflict,
        super::ConfigError::ConflictingCredential
    ));

    // `--api-key-env` overrides profile `credential`.
    let env_over_store = config
        .definition(
            Some("store_prof"),
            DefinitionOverrides {
                api_key_env: Some("CI_KEY".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        env_over_store.credential,
        CredentialRef::Environment("CI_KEY".into())
    );

    // `--credential` overrides profile `api_key_env`.
    let store_over_env = config
        .definition(
            Some("env_prof"),
            DefinitionOverrides {
                credential: Some("personal".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        store_over_env.credential,
        CredentialRef::Store("personal".into())
    );
}

#[test]
fn profile_models_validation_trims_and_rejects_blank_control_and_duplicate_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    // Valid multi-model config trims entries and exposes primary first in available_models().
    std::fs::write(
        &path,
        r#"
version = 1
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"
models = [" gpt-5.4-mini ", "gpt-5.4", "gpt-4.1"]
credential = "work"
"#,
    )
    .unwrap();
    let cfg = Config::load(ConfigSource::File(path.clone())).unwrap();
    let profiles = cfg.model_profiles();
    assert_eq!(
        profiles["work"].models,
        vec!["gpt-5.4-mini", "gpt-5.4", "gpt-4.1"]
    );
    assert_eq!(
        profiles["work"].available_models(),
        vec!["gpt-5.4", "gpt-5.4-mini", "gpt-4.1"]
    );
    // Default preset still uses profile.model.
    assert_eq!(cfg.preset(None).unwrap().unwrap().model, "gpt-5.4");

    // Reject blank, control char, and duplicate (including after-trim duplicate) entries.
    for bad_models in [
        r#"["gpt-5.4", ""]"#,
        r#"["gpt-5.4", "   "]"#,
        "[\"gpt-5.4\", \"bad\\u0007\"]",
        r#"["gpt-5.4", "gpt-5.4"]"#,
        r#"["gpt-5.4-mini", " gpt-5.4-mini "]"#,
    ] {
        std::fs::write(
            &path,
            format!(
                r#"
version = 1
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"
models = {bad_models}
credential = "work"
"#
            ),
        )
        .unwrap();
        let err = Config::load(ConfigSource::File(path.clone())).unwrap_err();
        assert!(
            matches!(err, super::ConfigError::InvalidProfileModels(ref p) if p == "work"),
            "expected InvalidProfileModels for {bad_models}, got {err:?}"
        );
    }
}

#[test]
fn context_window_and_max_tokens_resolve_explicit_then_per_model_then_profile_without_inference() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
version = 1
default_profile = "known_no_window"

[profiles.known_no_window]
provider = "openai-responses"
model = "gpt-5.4"
models = ["gpt-5.4", "deepseek/deepseek-v4.1-flash", "custom-local"]
credential = "openai"

[profiles.known_no_window.model_limits."deepseek/deepseek-v4.1-flash"]
max_tokens = 16384
context_window = 128000

[profiles.with_profile_fallback]
provider = "openai-responses"
model = "gpt-5.4"
models = ["gpt-5.4", "gpt-5-mini"]
credential = "openai"
max_tokens = 8192
context_window = 128000

[profiles.with_profile_fallback.model_limits."gpt-5-mini"]
max_tokens = 4096
context_window = 256000
"#,
    )
    .unwrap();
    let cfg = Config::load(ConfigSource::File(path)).unwrap();

    // 1. Known model families without explicit per-model/profile/override window stay None (no inference).
    let primary = cfg
        .definition(Some("known_no_window"), DefinitionOverrides::default())
        .unwrap();
    assert_eq!(primary.context_window, None);
    assert_eq!(primary.max_output_tokens, None);

    // 2. Per-model limits apply when that model is selected on the profile.
    let per_model = cfg
        .definition(
            Some("known_no_window"),
            DefinitionOverrides {
                model: Some("deepseek/deepseek-v4.1-flash".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(per_model.max_output_tokens, Some(16_384));
    assert_eq!(per_model.context_window, Some(128_000));

    // 3. Other models without model_limits on the same profile stay None.
    let sibling_unset = cfg
        .definition(
            Some("known_no_window"),
            DefinitionOverrides {
                model: Some("custom-local".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(sibling_unset.max_output_tokens, None);
    assert_eq!(sibling_unset.context_window, None);

    // 4. Per-model limits override legacy profile fallback, and CLI overrides win over both.
    let fallback_primary = cfg
        .definition(
            Some("with_profile_fallback"),
            DefinitionOverrides::default(),
        )
        .unwrap();
    assert_eq!(fallback_primary.max_output_tokens, Some(8_192));
    assert_eq!(fallback_primary.context_window, Some(128_000));

    let mini_override = cfg
        .definition(
            Some("with_profile_fallback"),
            DefinitionOverrides {
                model: Some("gpt-5-mini".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(mini_override.max_output_tokens, Some(4_096));
    assert_eq!(mini_override.context_window, Some(256_000));

    let explicit_override = cfg
        .definition(
            Some("with_profile_fallback"),
            DefinitionOverrides {
                model: Some("gpt-5-mini".into()),
                max_output_tokens: Some(2048),
                context_window: Some(64_000),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(explicit_override.max_output_tokens, Some(2_048));
    assert_eq!(explicit_override.context_window, Some(64_000));
}

#[test]
fn max_output_tokens_rejects_dual_keys_and_resolves_reasoning_efforts() {
    let dir = tempfile::tempdir().unwrap();
    let dual_profile = dir.path().join("dual_profile.toml");
    std::fs::write(
        &dual_profile,
        r#"
version = 1
default_profile = "work"
[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"
credential = "openai"
max_tokens = 1024
max_output_tokens = 2048
"#,
    )
    .unwrap();
    assert!(Config::load(ConfigSource::File(dual_profile)).is_err());

    let dual_model = dir.path().join("dual_model.toml");
    std::fs::write(
        &dual_model,
        r#"
version = 1
default_profile = "work"
[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"
credential = "openai"
[profiles.work.model_limits."gpt-5.4"]
max_tokens = 1024
max_output_tokens = 2048
"#,
    )
    .unwrap();
    assert!(Config::load(ConfigSource::File(dual_model)).is_err());

    let efforts_cfg = dir.path().join("efforts.toml");
    std::fs::write(
        &efforts_cfg,
        r#"
version = 1
default_profile = "work"
[profiles.work]
provider = "anthropic"
model = "claude-sonnet-4-6"
models = ["claude-sonnet-4-6", "claude-opus-4-6", "claude-haiku-4-5"]
credential = "anthropic"
[profiles.work.model_limits."claude-sonnet-4-6"]
max_output_tokens = 8192
reasoning_efforts = ["high", "low"]
[profiles.work.model_limits."claude-opus-4-6"]
max_output_tokens = 16384
[profiles.work.model_limits."claude-haiku-4-5"]
max_output_tokens = 4096
reasoning_efforts = []
"#,
    )
    .unwrap();
    let cfg = Config::load(ConfigSource::File(efforts_cfg)).unwrap();
    let sonnet = cfg
        .definition(Some("work"), DefinitionOverrides::default())
        .unwrap();
    assert_eq!(sonnet.max_output_tokens, Some(8192));
    assert_eq!(
        sonnet.enabled_reasoning_efforts,
        Some(vec!["low".to_owned(), "high".to_owned()])
    );
    let opus = cfg
        .definition(
            Some("work"),
            DefinitionOverrides {
                model: Some("claude-opus-4-6".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(opus.enabled_reasoning_efforts, None);
    let haiku = cfg
        .definition(
            Some("work"),
            DefinitionOverrides {
                model: Some("claude-haiku-4-5".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(haiku.enabled_reasoning_efforts, Some(Vec::new()));
}

#[test]
fn per_model_default_reasoning_effort_precedence_and_validation() {
    let dir = tempfile::tempdir().unwrap();
    let bad_cfg = dir.path().join("bad-default-effort.toml");
    std::fs::write(
        &bad_cfg,
        r#"version = 1

[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"
api_key_env = "TARS_TEST_KEY"

[profiles.work.model_limits."gpt-5.4"]
reasoning_efforts = ["low", "medium"]
default_reasoning_effort = "max"
"#,
    )
    .unwrap();
    assert!(matches!(
        Config::load(ConfigSource::File(bad_cfg)),
        Err(super::ConfigError::Definition(
            tars_kernel::definition::DefinitionError::UnsupportedReasoningEffort { .. }
        ))
    ));

    let good_cfg = dir.path().join("good-default-effort.toml");
    std::fs::write(
        &good_cfg,
        r#"version = 1

[profiles.work]
provider = "openai-responses"
model = "gpt-5.4"
models = ["gpt-5.4", "gpt-5-mini"]
api_key_env = "TARS_TEST_KEY"
reasoning_effort = "low"

[profiles.work.model_limits."gpt-5.4"]
reasoning_efforts = ["low", "medium", "high"]
default_reasoning_effort = "HIGH"
"#,
    )
    .unwrap();
    let cfg = Config::load(ConfigSource::File(good_cfg)).unwrap();

    // Per-model default_reasoning_effort overrides profile.reasoning_effort and normalizes case.
    let gpt = cfg
        .definition(Some("work"), DefinitionOverrides::default())
        .unwrap();
    assert_eq!(gpt.reasoning_effort.as_deref(), Some("high"));

    // Unspecified model falls back to profile.reasoning_effort.
    let mini = cfg
        .definition(
            Some("work"),
            DefinitionOverrides {
                model: Some("gpt-5-mini".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(mini.reasoning_effort.as_deref(), Some("low"));

    // Explicit override and clear_reasoning_effort outrank per-model default.
    let cli_override = cfg
        .definition(
            Some("work"),
            DefinitionOverrides {
                reasoning_effort: Some("medium".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cli_override.reasoning_effort.as_deref(), Some("medium"));
    let cleared = cfg
        .definition(
            Some("work"),
            DefinitionOverrides {
                clear_reasoning_effort: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cleared.reasoning_effort, None);
    assert_eq!(
        cfg.model_profiles()["work"]
            .effective_default_reasoning_effort("gpt-5.4")
            .as_deref(),
        Some("high")
    );
}

#[test]
fn tui_theme_parses_all_variants_defaults_to_auto_and_rejects_invalid_or_unknown_fields() {
    use super::TuiTheme;

    // Default / Disabled config defaults to Auto.
    assert_eq!(
        Config::load(ConfigSource::Disabled).unwrap().tui_theme(),
        TuiTheme::Auto
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    // Absent [tui] section and empty [tui] section both default to Auto.
    std::fs::write(&path, "version = 1\n").unwrap();
    assert_eq!(
        Config::load(ConfigSource::File(path.clone()))
            .unwrap()
            .tui_theme(),
        TuiTheme::Auto
    );
    std::fs::write(&path, "version = 1\n[tui]\n").unwrap();
    assert_eq!(
        Config::load(ConfigSource::File(path.clone()))
            .unwrap()
            .tui_theme(),
        TuiTheme::Auto
    );

    for (raw, expected) in [
        ("auto", TuiTheme::Auto),
        ("dark", TuiTheme::Dark),
        ("light", TuiTheme::Light),
        ("high-contrast", TuiTheme::HighContrast),
    ] {
        std::fs::write(&path, format!("version = 1\n[tui]\ntheme = \"{raw}\"\n")).unwrap();
        let cfg = Config::load(ConfigSource::File(path.clone())).unwrap();
        assert_eq!(cfg.tui_theme(), expected);
        assert_eq!(expected.as_str(), raw);
        assert_eq!(expected.to_string(), raw);
    }

    // TuiTheme::parse and FromStr support trimmed, case-insensitive inputs.
    assert_eq!(TuiTheme::parse("  DARK "), Some(TuiTheme::Dark));
    assert_eq!(
        TuiTheme::parse("\tHigh-Contrast\n"),
        Some(TuiTheme::HighContrast)
    );
    assert_eq!(TuiTheme::parse("light"), Some(TuiTheme::Light));
    assert_eq!(TuiTheme::parse("auto"), Some(TuiTheme::Auto));
    assert_eq!(TuiTheme::parse("sepia"), None);
    assert_eq!("Light".parse::<TuiTheme>(), Ok(TuiTheme::Light));
    assert!("sepia".parse::<TuiTheme>().is_err());

    // Invalid theme string or unknown [tui] field is rejected.
    for invalid in [
        "version = 1\n[tui]\ntheme = \"sepia\"\n",
        "version = 1\n[tui]\ntheme = \"dark\"\nunknown_key = true\n",
    ] {
        std::fs::write(&path, invalid).unwrap();
        assert!(
            Config::load(ConfigSource::File(path.clone())).is_err(),
            "expected config to fail: {invalid}"
        );
    }
}

#[test]
fn mcp_manage_add_remove_rejects_plaintext_secrets_and_isolates_workspace_mcp_from_config_load() {
    use super::{
        list_configured_mcp_servers, list_mcp_servers, remove_mcp_server,
        resolve_mcp_config_path_with_env, upsert_mcp_server,
    };
    use std::collections::BTreeMap;
    use std::ffi::OsStr;
    use tars_kernel::definition::{McpApproval, McpServerConfig, McpToolSetting};

    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let toml_path = cfg_dir.join("config.toml");
    let mcp_path = cfg_dir.join("mcp.json");
    std::fs::write(
        &toml_path,
        "version = 1\ndefault_profile = \"dev\"\n[profiles.dev]\nprovider = \"openai-chat\"\nmodel = \"m\"\n",
    )
    .unwrap();

    // Even if .tars/mcp.json exists in a sibling workspace dir, Config::load never loads it.
    let ws_dot_tars = dir.path().join(".tars");
    std::fs::create_dir_all(&ws_dot_tars).unwrap();
    std::fs::write(
        ws_dot_tars.join("mcp.json"),
        r#"{"mcpServers":{"ws-only":{"command":"uvx"}}}"#,
    )
    .unwrap();

    let empty_cfg = Config::load(ConfigSource::File(toml_path.clone())).unwrap();
    assert!(empty_cfg.mcp_servers().is_empty());
    assert_eq!(
        resolve_mcp_config_path_with_env(&empty_cfg, None).unwrap(),
        cfg_dir.canonicalize().unwrap().join("mcp.json")
    );
    let override_path = dir.path().join("custom-mcp.json");
    assert_eq!(
        resolve_mcp_config_path_with_env(&empty_cfg, Some(OsStr::new(&override_path))).unwrap(),
        override_path
    );

    // Upsert stdio + http servers with ${VAR} placeholders.
    let stdio_srv = McpServerConfig {
        id: "docs".into(),
        command: Some("uvx".into()),
        args: vec!["mcp-docs".into()],
        url: None,
        env: BTreeMap::from([("DOCS_API_KEY".into(), "${DOCS_API_KEY}".into())]),
        headers: BTreeMap::new(),
        startup_timeout_sec: 15,
        tool_timeout_sec: 45,
        enabled_tools: Some(vec!["search".into()]),
        disabled_tools: None,
        approval: McpApproval::Writes,
        tools: BTreeMap::from([(
            "search".into(),
            McpToolSetting {
                approval: McpApproval::Approve,
            },
        )]),
        required: false,
        defer: None,
    };
    let parsed = upsert_mcp_server(&mcp_path, &stdio_srv).unwrap();
    assert_eq!(parsed.len(), 1);

    let http_srv = McpServerConfig {
        id: "remote".into(),
        command: None,
        args: Vec::new(),
        url: Some("https://mcp.example.com/v1".into()),
        env: BTreeMap::new(),
        headers: BTreeMap::from([("Authorization".into(), "Bearer ${REMOTE_TOKEN}".into())]),
        startup_timeout_sec: 10,
        tool_timeout_sec: 60,
        enabled_tools: None,
        disabled_tools: None,
        approval: McpApproval::Prompt,
        tools: BTreeMap::new(),
        required: false,
        defer: None,
    };
    let parsed = upsert_mcp_server(&mcp_path, &http_srv).unwrap();
    assert_eq!(parsed.len(), 2);

    // Reject plaintext secrets in env and headers without touching the existing mcp.json.
    let before_bytes = std::fs::read(&mcp_path).unwrap();
    let bad_env = McpServerConfig {
        id: "bad-env".into(),
        command: Some("uvx".into()),
        args: Vec::new(),
        url: None,
        env: BTreeMap::from([("API_KEY".into(), "sk-plaintext-secret-1234".into())]),
        headers: BTreeMap::new(),
        startup_timeout_sec: 10,
        tool_timeout_sec: 60,
        enabled_tools: None,
        disabled_tools: None,
        approval: McpApproval::Prompt,
        tools: BTreeMap::new(),
        required: false,
        defer: None,
    };
    let err = upsert_mcp_server(&mcp_path, &bad_env).unwrap_err();
    assert!(matches!(err, super::ConfigError::InvalidMcpFile(_)));
    assert!(!err.to_string().contains("sk-plaintext-secret-1234"));
    assert_eq!(std::fs::read(&mcp_path).unwrap(), before_bytes);

    let bad_hdr = McpServerConfig {
        id: "bad-hdr".into(),
        command: None,
        args: Vec::new(),
        url: Some("https://mcp.example.com/v2".into()),
        env: BTreeMap::new(),
        headers: BTreeMap::from([("Authorization".into(), "Bearer sk-plaintext-hdr".into())]),
        startup_timeout_sec: 10,
        tool_timeout_sec: 60,
        enabled_tools: None,
        disabled_tools: None,
        approval: McpApproval::Prompt,
        tools: BTreeMap::new(),
        required: false,
        defer: None,
    };
    let err = upsert_mcp_server(&mcp_path, &bad_hdr).unwrap_err();
    assert!(matches!(err, super::ConfigError::InvalidMcpFile(_)));
    assert!(!err.to_string().contains("sk-plaintext-hdr"));
    assert_eq!(std::fs::read(&mcp_path).unwrap(), before_bytes);

    // List from path & loaded Config with profile selection annotation.
    std::fs::write(
        &toml_path,
        "version = 1\ndefault_profile = \"dev\"\n[profiles.dev]\nprovider = \"openai-chat\"\nmodel = \"m\"\nmcp = [\"docs\"]\n",
    )
    .unwrap();
    let loaded = Config::load(ConfigSource::File(toml_path)).unwrap();
    let from_cfg = list_mcp_servers(&loaded, None).unwrap();
    assert_eq!(from_cfg.len(), 2);
    assert!(
        from_cfg
            .iter()
            .any(|e| e.config.id == "docs" && e.selected_by_profile)
    );
    assert!(
        from_cfg
            .iter()
            .any(|e| e.config.id == "remote" && !e.selected_by_profile)
    );

    let from_path = list_configured_mcp_servers(&mcp_path, &["remote".into()]).unwrap();
    assert_eq!(from_path.len(), 2);
    assert!(
        from_path
            .iter()
            .any(|e| e.config.id == "remote" && e.selected_by_profile)
    );

    // Remove server atomically.
    assert!(remove_mcp_server(&mcp_path, "remote").unwrap());
    assert!(!remove_mcp_server(&mcp_path, "remote").unwrap());
    let remaining = list_configured_mcp_servers(&mcp_path, &[]).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].config.id, "docs");
}

#[test]
fn agents_coordinator_settings_parse_and_validate() {
    use tars_kernel::definition::CoordinatorSettings;

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");

    // 1. Omitting [agents] preserves defaults.
    std::fs::write(&cfg_path, "version = 1\n").unwrap();
    let default_cfg = Config::load(ConfigSource::File(cfg_path.clone())).unwrap();
    assert_eq!(default_cfg.coordinator(), CoordinatorSettings::default());

    // 2. Setting max_concurrent_per_agent alone raises max_concurrent_per_session to match.
    std::fs::write(
        &cfg_path,
        "version = 1\n[agents]\nmax_concurrent_per_agent = 20\n",
    )
    .unwrap();
    let per_agent_cfg = Config::load(ConfigSource::File(cfg_path.clone())).unwrap();
    assert_eq!(per_agent_cfg.coordinator().max_concurrent_per_agent, 20);
    assert_eq!(per_agent_cfg.coordinator().max_concurrent_per_session, 20);

    // 3. Setting max_concurrent_per_session below default clamps max_concurrent_per_agent down.
    std::fs::write(
        &cfg_path,
        "version = 1\n[agents]\nmax_concurrent_per_session = 2\n",
    )
    .unwrap();
    let clamped_cfg = Config::load(ConfigSource::File(cfg_path.clone())).unwrap();
    assert_eq!(clamped_cfg.coordinator().max_concurrent_per_agent, 2);
    assert_eq!(clamped_cfg.coordinator().max_concurrent_per_session, 2);

    // 4. Full valid configuration overrides every field cleanly.
    std::fs::write(
        &cfg_path,
        r#"
version = 1
[agents]
max_depth = 3
max_concurrent_per_agent = 8
max_concurrent_per_session = 24
max_auto_wakeups = 32
sibling_debounce_ms = 0
default_timeout_secs = 1200
"#,
    )
    .unwrap();
    let full_cfg = Config::load(ConfigSource::File(cfg_path.clone())).unwrap();
    assert_eq!(
        full_cfg.coordinator(),
        CoordinatorSettings {
            max_depth: 3,
            max_concurrent_per_agent: 8,
            max_concurrent_per_session: 24,
            max_auto_wakeups: 32,
            sibling_debounce_ms: 0,
            default_timeout_secs: 1200,
        }
    );

    // 5. Out-of-range, inverted, and unknown fields are rejected.
    for bad in [
        "version = 1\n[agents]\nmax_depth = 0\n",
        "version = 1\n[agents]\nmax_depth = 9\n",
        "version = 1\n[agents]\nmax_concurrent_per_agent = 0\n",
        "version = 1\n[agents]\nmax_concurrent_per_agent = 65\n",
        "version = 1\n[agents]\nmax_concurrent_per_agent = 10\nmax_concurrent_per_session = 6\n",
        "version = 1\n[agents]\nmax_auto_wakeups = 129\n",
        "version = 1\n[agents]\nsibling_debounce_ms = 5001\n",
        "version = 1\n[agents]\ndefault_timeout_secs = 0\n",
        "version = 1\n[agents]\nunknown_key = 1\n",
    ] {
        std::fs::write(&cfg_path, bad).unwrap();
        assert!(
            Config::load(ConfigSource::File(cfg_path.clone())).is_err(),
            "expected invalid [agents] config to fail: {bad}"
        );
    }
}

#[test]
fn extra_tools_web_search_section_and_deepseek_preset_search_base() {
    use crate::{ConfigError, find_provider_preset};
    let deepseek = find_provider_preset("deepseek").expect("deepseek preset exists");
    assert_eq!(
        deepseek.search_api_base,
        Some("https://api.deepseek.com/v1/tools")
    );
    assert_eq!(
        find_provider_preset("openai").unwrap().search_api_base,
        None
    );

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
version = 1
default_profile = "openai"

[web_search]
provider = "deepseek"
base_url = "https://search.example.test/v1/tools"
credential = "deepseek"
max_results = 8
timeout_secs = 20
summary_max_chars = 600

[profiles.openai]
provider = "openai-responses"
model = "gpt-5.4"
api_key_env = "OPENAI_API_KEY"

[[profiles.openai.extra_tools]]
type = "web_search"
search_context_size = "medium"

[profiles.claude]
provider = "anthropic"
model = "claude-sonnet-4-6"
max_output_tokens = 2048
api_key_env = "ANTHROPIC_API_KEY"
web_search = true
"#,
    )
    .unwrap();

    let cfg = Config::load(ConfigSource::File(cfg_path.clone())).unwrap();
    let ws = cfg.web_search().expect("[web_search] loaded");
    assert_eq!(
        ws.effective_deepseek_endpoint(),
        "https://search.example.test/v1/tools/search"
    );
    assert_eq!(ws.effective_max_results(), 8);
    assert_eq!(ws.effective_timeout_secs(), 20);
    assert_eq!(ws.effective_summary_max_chars(), 600);

    let openai_def = cfg.preset(Some("openai")).unwrap().unwrap();
    assert!(openai_def.has_native_web_search());
    assert_eq!(
        openai_def.extra_tools,
        vec![serde_json::json!({ "type": "web_search", "search_context_size": "medium" })]
    );

    let no_search = cfg
        .definition(
            Some("openai"),
            DefinitionOverrides {
                web_search: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!no_search.has_native_web_search());
    assert_eq!(no_search.web_search, Some(false));

    let claude_def = cfg.preset(Some("claude")).unwrap().unwrap();
    assert_eq!(
        claude_def.extra_tools,
        vec![serde_json::json!({ "type": "web_search_20250305", "name": "web_search" })]
    );

    // Conflicting credential + api_key_env under [web_search] is rejected cleanly.
    std::fs::write(
        &cfg_path,
        "version = 1\n[web_search]\ncredential = \"ds\"\napi_key_env = \"DS_KEY\"\n",
    )
    .unwrap();
    assert!(matches!(
        Config::load(ConfigSource::File(cfg_path)),
        Err(ConfigError::ConflictingCredential)
    ));
}

#[test]
fn session_id_header_parses_normalizes_and_validates() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");

    let disabled = Config::load(ConfigSource::Disabled).unwrap();
    assert_eq!(disabled.session_id_header(), Some("x-session-id"));
    for (setting, expected) in [
        ("", Some("x-session-id")),
        (r#"session_id_header = """#, None),
        (r#"session_id_header = "   ""#, None),
        (
            r#"session_id_header = " custom-session ""#,
            Some("custom-session"),
        ),
    ] {
        std::fs::write(&cfg_path, format!("version = 1\n{setting}\n")).unwrap();
        let cfg = Config::load(ConfigSource::File(cfg_path.clone())).unwrap();
        assert_eq!(cfg.session_id_header(), expected, "{setting}");
    }

    // Invalid header names fail closed
    for bad in ["bad header", "bad:header", "bad\nheader", "中文"] {
        std::fs::write(
            &cfg_path,
            format!("version = 1\nsession_id_header = {bad:?}\n"),
        )
        .unwrap();
        assert!(
            matches!(
                Config::load(ConfigSource::File(cfg_path.clone())),
                Err(crate::ConfigError::InvalidSessionIdHeader)
            ),
            "expected InvalidSessionIdHeader for {bad:?}"
        );
    }
}

#[test]
fn profile_tool_search_and_mcp_defer_parse_validate_and_override() {
    use tars_kernel::definition::{ToolSearchConfig, ToolSearchMode};

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mcp_path = dir.path().join("mcp.json");
    std::fs::write(
        &cfg_path,
        r#"
version = 1
default_profile = "dev"

[profiles.dev]
provider = "openai-chat"
model = "gpt-test"
api_key_env = "TARS_TEST_KEY"
mcp = ["docs", "ops"]

[profiles.dev.tool_search]
mode = "always"
auto_threshold_bytes = 4096
auto_threshold_tools = 6
max_dynamic_tools = 12
pinned_tools = ["mcp_docs_read"]
"#,
    )
    .unwrap();
    std::fs::write(
        &mcp_path,
        r#"{
  "mcpServers": {
    "docs": { "command": "uvx", "defer": false },
    "ops": { "command": "uvx", "defer": true }
  }
}"#,
    )
    .unwrap();

    let cfg = Config::load(ConfigSource::File(cfg_path.clone())).unwrap();
    let def = cfg
        .definition(None, DefinitionOverrides::default())
        .unwrap();
    assert_eq!(
        def.tool_search,
        ToolSearchConfig {
            mode: ToolSearchMode::Always,
            auto_threshold_bytes: 4096,
            auto_threshold_tools: 6,
            max_dynamic_tools: 12,
            pinned_tools: vec!["mcp_docs_read".into()],
        }
    );
    assert_eq!(def.mcp_servers[0].defer, Some(false));
    assert_eq!(def.mcp_servers[1].defer, Some(true));

    use tars_kernel::definition::ToolSearchOverrides;
    let merged = cfg
        .definition(
            None,
            DefinitionOverrides {
                workspace_search: Some(ToolSearchOverrides {
                    max_dynamic_tools: Some(5),
                    mode: Some(ToolSearchMode::Auto),
                    ..Default::default()
                }),
                agent_search: Some(ToolSearchOverrides {
                    max_dynamic_tools: Some(3),
                    pinned_tools: Some(vec![]),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(merged.tool_search.max_dynamic_tools, 3);
    assert_eq!(merged.tool_search.mode, ToolSearchMode::Auto);
    assert!(merged.tool_search.pinned_tools.is_empty());
    // CLI override replaces mode while keeping profile thresholds.
    let overridden = cfg
        .definition(
            None,
            DefinitionOverrides {
                tool_search: Some(ToolSearchMode::Off),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(overridden.tool_search.mode, ToolSearchMode::Off);
    assert_eq!(overridden.tool_search.auto_threshold_bytes, 4096);
    assert_eq!(overridden.tool_search.auto_threshold_tools, 6);

    // Upsert preserves `defer` in mcp.json roundtrip.
    let roundtrip_path = dir.path().join("mcp_roundtrip.json");
    let srv = def.mcp_servers[1].clone();
    let parsed = crate::upsert_mcp_server(&roundtrip_path, &srv).unwrap();
    assert_eq!(parsed["ops"].defer, Some(true));

    // Non-boolean `defer` fails closed.
    let bad_mcp = r#"{ "mcpServers": { "docs": { "command": "uvx", "defer": "yes" } } }"#;
    assert!(matches!(
        crate::parse_mcp_json(bad_mcp),
        Err(crate::ConfigError::InvalidMcpFile(_))
    ));

    // Zero auto threshold in TOML fails validation.
    std::fs::write(
        &cfg_path,
        r#"
version = 1
default_profile = "bad"

[profiles.bad]
provider = "openai-chat"
model = "gpt-test"
api_key_env = "TARS_TEST_KEY"

[profiles.bad.tool_search]
auto_threshold_tools = 0
"#,
    )
    .unwrap();
    assert!(matches!(
        Config::load(ConfigSource::File(cfg_path)),
        Err(crate::ConfigError::Definition(
            tars_kernel::definition::DefinitionError::InvalidToolSearchSettings
        ))
    ));
}

#[test]
fn input_modalities_parse_normalize_and_reject_unknown_values() {
    let dir = tempfile::tempdir().unwrap();
    let ok_path = dir.path().join("modalities.toml");
    std::fs::write(
        &ok_path,
        r#"
version = 1
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "omni"
models = ["omni", "text-only", "default-unset"]
api_key_env = "TARS_TEST_KEY"

[profiles.work.model_limits."omni"]
input_modalities = ["PDF", " text ", "image", "AUDIO", "Image"]

[profiles.work.model_limits."text-only"]
input_modalities = ["text"]
"#,
    )
    .unwrap();
    let cfg = Config::load(ConfigSource::File(ok_path)).unwrap();
    let omni = cfg
        .definition(Some("work"), DefinitionOverrides::default())
        .unwrap();
    assert_eq!(
        omni.input_modalities,
        Some(vec![
            "text".to_owned(),
            "image".to_owned(),
            "audio".to_owned(),
            "pdf".to_owned(),
        ])
    );
    let text_only = cfg
        .definition(
            Some("work"),
            DefinitionOverrides {
                model: Some("text-only".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(text_only.input_modalities, Some(vec!["text".to_owned()]));
    let unset = cfg
        .definition(
            Some("work"),
            DefinitionOverrides {
                model: Some("default-unset".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(unset.input_modalities, None);
    assert!(cfg.model_profiles()["work"].supports_input_modality("default-unset", "image"));
    assert!(!cfg.model_profiles()["work"].supports_input_modality("text-only", "image"));

    let bad_path = dir.path().join("bad_modalities.toml");
    std::fs::write(
        &bad_path,
        r#"
version = 1
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "bad"
api_key_env = "TARS_TEST_KEY"

[profiles.work.model_limits."bad"]
input_modalities = ["text", "video"]
"#,
    )
    .unwrap();
    assert!(matches!(
        Config::load(ConfigSource::File(bad_path)),
        Err(crate::ConfigError::Definition(
            tars_kernel::definition::DefinitionError::InvalidInputModality { ref value }
        )) if value == "video"
    ));
}
