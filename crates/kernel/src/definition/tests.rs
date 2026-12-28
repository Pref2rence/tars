use super::{CredentialRef, DefinitionError, Provider, SessionDefinition};

fn definition() -> SessionDefinition {
    SessionDefinition {
        provider: Provider::OpenAiResponses,
        model: "explicit-model".into(),
        endpoint: Some("https://example.test/v1/responses".into()),
        credential: CredentialRef::Environment("MODEL_API_KEY".into()),
        work_timeout_secs: Some(0),
        retained_work_capacity: 0,
        max_model_rounds: Some(0),
        max_tool_calls: Some(0),
        max_output_tokens: None,
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: None,
        tools: vec![],
        tool_limits: Default::default(),
        write_limits: None,
        permission_mode: None,
        command: None,
        mcp_servers: Vec::new(),
        context_window: None,
        auto_compact: true,
        compact_threshold: 70,
        prompt_cache: true,
        prelude: Default::default(),
        code_execution: None,
        tool_search: Default::default(),
    }
}

#[test]
fn roundtrip_preserves_explicit_execution_choices_and_only_credential_reference() {
    let original = definition();
    original.validate().unwrap();
    let encoded = serde_json::to_value(&original).unwrap();
    assert_eq!(encoded["provider"], "openai-responses");
    assert_eq!(encoded["credential"]["environment"], "MODEL_API_KEY");
    assert_eq!(
        serde_json::from_value::<SessionDefinition>(encoded).unwrap(),
        original
    );
    assert_eq!(original.session_config().retained_work_capacity, 0);
    assert_eq!(original.max_model_rounds, Some(0));
    assert_eq!(original.max_tool_calls, Some(0));
}

#[test]
fn unlimited_rounds_and_tool_calls_map_to_u32_max_and_roundtrip_legacy_integers() {
    let mut def = definition();
    def.max_model_rounds = None;
    def.max_tool_calls = None;
    let encoded = serde_json::to_value(&def).unwrap();
    assert_eq!(encoded["max_model_rounds"], serde_json::Value::Null);
    assert_eq!(encoded["max_tool_calls"], serde_json::Value::Null);
    assert_eq!(
        serde_json::from_value::<SessionDefinition>(encoded).unwrap(),
        def
    );
    assert_eq!(def.max_model_rounds, None);
    assert_eq!(def.max_tool_calls, None);

    let mut legacy = serde_json::to_value(&def).unwrap();
    legacy["max_model_rounds"] = 10.into();
    legacy["max_tool_calls"] = 64.into();
    let parsed: SessionDefinition = serde_json::from_value(legacy).unwrap();
    assert_eq!(parsed.max_model_rounds, Some(10));
    assert_eq!(parsed.max_tool_calls, Some(64));

    use super::{limit_exceeds, min_limit};
    assert!(!limit_exceeds(None, None));
    assert!(!limit_exceeds(Some(4), None));
    assert!(limit_exceeds(None, Some(4)));
    assert!(limit_exceeds(Some(5), Some(4)));
    assert!(!limit_exceeds(Some(4), Some(4)));
    assert_eq!(min_limit(None, None), None);
    assert_eq!(min_limit(Some(4), None), Some(4));
    assert_eq!(min_limit(None, Some(4)), Some(4));
    assert_eq!(min_limit(Some(4), Some(7)), Some(4));
}

#[test]
fn unknown_or_missing_choices_do_not_silently_use_new_defaults() {
    let mut encoded = serde_json::to_value(definition()).unwrap();
    encoded["unknown"] = true.into();
    assert!(serde_json::from_value::<SessionDefinition>(encoded.clone()).is_err());
    encoded.as_object_mut().unwrap().remove("unknown");
    encoded.as_object_mut().unwrap().remove("max_tool_calls");
    assert!(serde_json::from_value::<SessionDefinition>(encoded).is_err());
}

#[test]
fn credential_bearing_and_non_http_endpoints_are_rejected_without_echoing_values() {
    for endpoint in [
        "https://name:secret@example.test/v1",
        "https://name@example.test/v1",
        "https://example.test/v1?api_key=secret",
        "https://example.test/v1#secret",
        "file:///tmp/key",
        "not a URL",
        " https://example.test/v1",
    ] {
        let mut candidate = definition();
        candidate.endpoint = Some(endpoint.into());
        let error = candidate.validate().unwrap_err();
        assert_eq!(error, DefinitionError::InvalidEndpoint);
        assert!(!error.to_string().contains("secret"));
        assert!(!error.to_string().contains(endpoint));
    }
}

#[test]
fn invalid_model_reference_and_unrepresentable_deadline_are_rejected() {
    let mut candidate = definition();
    candidate.model = "  ".into();
    assert_eq!(candidate.validate(), Err(DefinitionError::BlankModel));
    candidate.model = "model".into();
    for name in ["", "1KEY", "API-KEY", "A=B", "key with spaces", "密钥"] {
        candidate.credential = CredentialRef::Environment(name.into());
        assert_eq!(
            candidate.validate(),
            Err(DefinitionError::InvalidCredentialReference)
        );
    }
    candidate.credential = CredentialRef::Environment("_KEY2".into());
    candidate.work_timeout_secs = Some(u64::MAX);
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::UnrepresentableTimeout)
    );
}

#[test]
fn workspace_permissions_require_explicit_root_and_bounded_limits() {
    use super::{WorkspaceTool, WorkspaceToolLimits};
    let mut candidate = definition();
    candidate.tools = vec![WorkspaceTool::ReadFile];
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::WorkspaceRequired)
    );
    candidate.workspace_root = Some("relative".into());
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::InvalidWorkspaceRoot)
    );
    candidate.workspace_root = Some(std::env::current_dir().unwrap());
    assert!(candidate.validate().is_ok());
    candidate.tools.push(WorkspaceTool::ReadFile);
    assert_eq!(candidate.validate(), Err(DefinitionError::DuplicateTool));
    candidate.tools.pop();
    candidate.tool_limits.max_concurrent_operations = 5;
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::InvalidToolLimits)
    );
    candidate.tool_limits = WorkspaceToolLimits::default();
    candidate.tool_limits.call_timeout_secs = 0;
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::InvalidToolLimits)
    );
    let mut encoded = serde_json::to_value(definition()).unwrap();
    encoded.as_object_mut().unwrap().remove("tool_limits");
    assert!(serde_json::from_value::<SessionDefinition>(encoded).is_err());
}

#[test]
fn persisted_no_workspace_must_be_explicit_null() {
    let mut encoded = serde_json::to_value(definition()).unwrap();
    assert!(encoded["workspace_root"].is_null());
    encoded.as_object_mut().unwrap().remove("workspace_root");
    assert!(serde_json::from_value::<SessionDefinition>(encoded).is_err());
}

#[test]
fn generation_choices_reach_run_options_and_have_no_default() {
    let mut candidate = definition();
    candidate.provider = Provider::Anthropic;
    // No limit is invented, so the Anthropic renderer rejects the request.
    assert_eq!(candidate.generation_options().max_tokens, None);
    assert_eq!(candidate.generation_options().reasoning_effort, None);

    candidate.max_output_tokens = Some(2048);
    candidate.reasoning_effort = Some("high".into());
    candidate.validate().unwrap();
    let generation = candidate.generation_options();
    assert_eq!(generation.max_tokens, Some(2048));
    assert_eq!(generation.reasoning_effort, Some("high".into()));
    let encoded = serde_json::to_value(&candidate).unwrap();
    assert_eq!(encoded["max_output_tokens"], 2048);
    assert_eq!(encoded["reasoning_effort"], "high");
    assert_eq!(
        serde_json::from_value::<SessionDefinition>(encoded).unwrap(),
        candidate
    );

    candidate.max_output_tokens = Some(0);
    assert_eq!(
        candidate.validate().unwrap_err(),
        DefinitionError::InvalidMaxOutputTokens
    );
}

#[test]
fn a_record_saved_before_the_generation_fields_reads_them_as_unset() {
    let mut encoded = serde_json::to_value(definition()).unwrap();
    let object = encoded.as_object_mut().unwrap();
    object.remove("max_output_tokens").unwrap();
    object.remove("reasoning_effort").unwrap();
    let read = serde_json::from_value::<SessionDefinition>(encoded).unwrap();
    assert_eq!(read, definition());
}

#[test]
fn the_attempt_limit_is_optional_positive_and_absent_from_older_records() {
    let mut candidate = definition();
    candidate.max_model_attempts = Some(0);
    assert_eq!(
        candidate.validate().unwrap_err(),
        DefinitionError::InvalidModelAttempts
    );
    candidate.max_model_attempts = Some(3);
    candidate.validate().unwrap();
    let mut encoded = serde_json::to_value(&candidate).unwrap();
    assert_eq!(encoded["max_model_attempts"], 3);
    encoded
        .as_object_mut()
        .unwrap()
        .remove("max_model_attempts")
        .unwrap();
    let read = serde_json::from_value::<SessionDefinition>(encoded).unwrap();
    assert_eq!(read.max_model_attempts, None);
}

#[test]
fn render_options_are_read_as_the_protocol_type_and_kept_as_written() {
    use super::RenderOptions;
    use causa::protocol::translation::render_options::ChatMaxTokensField;
    let mut candidate = definition();
    candidate.provider = Provider::OpenAiChat;
    assert!(matches!(
        candidate.protocol_render_options().unwrap(),
        RenderOptions::Chat(options) if options.max_tokens_field == ChatMaxTokensField::MaxCompletionTokens
    ));
    // An empty table is left out of the record.
    assert!(
        serde_json::to_value(&candidate)
            .unwrap()
            .get("render_options")
            .is_none()
    );

    candidate.render_options =
        serde_json::from_value(serde_json::json!({"max_tokens_field": "max_tokens"})).unwrap();
    candidate.validate().unwrap();
    let RenderOptions::Chat(options) = candidate.protocol_render_options().unwrap() else {
        panic!("chat options");
    };
    assert_eq!(options.max_tokens_field, ChatMaxTokensField::MaxTokens);
    // Only the written key is saved; defaults are not expanded into the record.
    let mut encoded = serde_json::to_value(&candidate).unwrap();
    assert_eq!(
        encoded["render_options"],
        serde_json::json!({"max_tokens_field": "max_tokens"})
    );
    assert_eq!(
        serde_json::from_value::<SessionDefinition>(encoded.clone()).unwrap(),
        candidate
    );
    // A record saved before the field existed reads as empty.
    encoded.as_object_mut().unwrap().remove("render_options");
    let read = serde_json::from_value::<SessionDefinition>(encoded).unwrap();
    assert!(read.render_options.is_empty());

    let mut responses = definition();
    responses.render_options = serde_json::from_value(serde_json::json!({"store": true})).unwrap();
    assert!(matches!(
        responses.protocol_render_options().unwrap(),
        RenderOptions::Responses(options) if options.store == Some(true)
    ));
}

#[test]
fn render_options_the_protocol_does_not_accept_are_rejected_without_echoing_them() {
    for (provider, table) in [
        (
            Provider::OpenAiChat,
            serde_json::json!({"secret_marker_key": true}),
        ),
        (
            Provider::OpenAiChat,
            serde_json::json!({"max_tokens_field": "secret_marker_value"}),
        ),
        (
            Provider::OpenAiChat,
            serde_json::json!({"max_tokens_field": 300}),
        ),
        // A Chat option is unknown to the other protocols.
        (
            Provider::Anthropic,
            serde_json::json!({"max_tokens_field": "max_tokens"}),
        ),
        (
            Provider::OpenAiResponses,
            serde_json::json!({"max_tokens_field": "max_tokens"}),
        ),
    ] {
        let mut candidate = definition();
        candidate.provider = provider;
        candidate.render_options = serde_json::from_value(table).unwrap();
        let error = candidate.validate().unwrap_err();
        assert_eq!(error, DefinitionError::InvalidRenderOptions);
        assert!(!error.to_string().contains("secret_marker"));
    }
}

#[test]
fn write_tools_are_accepted_during_definition_validation() {
    use super::WorkspaceTool;

    let mut def = definition();
    // A path that is absolute on every target; "/workspace" is not absolute on
    // Windows because it has no drive.
    def.workspace_root = Some(std::env::temp_dir());
    def.tools = vec![WorkspaceTool::WriteFile];
    assert!(def.validate().is_ok());

    def.tools = vec![WorkspaceTool::EditFile];
    assert!(def.validate().is_ok());

    def.tools = vec![
        WorkspaceTool::ReadFile,
        WorkspaceTool::WriteFile,
        WorkspaceTool::EditFile,
    ];
    assert!(def.validate().is_ok());
}

#[test]
fn write_tool_limits_validation_and_serialization() {
    use super::WriteToolLimits;

    let default_limits = WriteToolLimits::default();
    assert_eq!(default_limits.max_edit_file_bytes, 2 * 1024 * 1024);
    assert_eq!(default_limits.max_write_bytes, 1024 * 1024);
    assert_eq!(default_limits.max_edit_segments, 32);
    assert!(default_limits.validate().is_ok());

    let zero_edit = WriteToolLimits {
        max_edit_file_bytes: 0,
        ..default_limits
    };
    assert_eq!(
        zero_edit.validate().unwrap_err(),
        DefinitionError::InvalidToolLimits
    );

    let zero_write = WriteToolLimits {
        max_write_bytes: 0,
        ..default_limits
    };
    assert_eq!(
        zero_write.validate().unwrap_err(),
        DefinitionError::InvalidToolLimits
    );

    let zero_segments = WriteToolLimits {
        max_edit_segments: 0,
        ..default_limits
    };
    assert_eq!(
        zero_segments.validate().unwrap_err(),
        DefinitionError::InvalidToolLimits
    );

    let high_edit = WriteToolLimits {
        max_edit_file_bytes: default_limits.max_edit_file_bytes + 1,
        ..default_limits
    };
    assert_eq!(
        high_edit.validate().unwrap_err(),
        DefinitionError::InvalidToolLimits
    );

    let high_write = WriteToolLimits {
        max_write_bytes: default_limits.max_write_bytes + 1,
        ..default_limits
    };
    assert_eq!(
        high_write.validate().unwrap_err(),
        DefinitionError::InvalidToolLimits
    );

    let high_segments = WriteToolLimits {
        max_edit_segments: default_limits.max_edit_segments + 1,
        ..default_limits
    };
    assert_eq!(
        high_segments.validate().unwrap_err(),
        DefinitionError::InvalidToolLimits
    );

    let mut def = definition();
    def.write_limits = Some(WriteToolLimits {
        max_edit_file_bytes: 1024 * 1024,
        max_write_bytes: 512 * 1024,
        max_edit_segments: 16,
    });
    assert!(def.validate().is_ok());
    let json_val = serde_json::to_value(&def).unwrap();
    assert_eq!(json_val["write_limits"]["max_edit_segments"], 16);
    let roundtripped: SessionDefinition = serde_json::from_value(json_val).unwrap();
    assert_eq!(roundtripped.write_limits, def.write_limits);
}

fn stdio_server() -> super::McpServerConfig {
    use std::collections::BTreeMap;
    super::McpServerConfig {
        id: "git".into(),
        command: Some("uvx".into()),
        args: vec!["mcp-server-git".into(), "--repository".into(), ".".into()],
        url: None,
        env: BTreeMap::from([
            ("LOG_LEVEL".into(), "warn".into()),
            ("GIT_AUTHOR_NAME".into(), "${GIT_AUTHOR_NAME}".into()),
        ]),
        headers: BTreeMap::new(),
        startup_timeout_sec: 10,
        tool_timeout_sec: 60,
        enabled_tools: None,
        disabled_tools: None,
        approval: super::McpApproval::Prompt,
        tools: BTreeMap::new(),
        required: false,
        defer: None,
    }
}

fn http_server() -> super::McpServerConfig {
    use std::collections::BTreeMap;
    super::McpServerConfig {
        id: "docs".into(),
        command: None,
        args: vec![],
        url: Some("https://example.invalid/mcp".into()),
        env: Default::default(),
        headers: BTreeMap::from([("Authorization".into(), "Bearer ${DOCS_MCP_TOKEN}".into())]),
        startup_timeout_sec: 10,
        tool_timeout_sec: 60,
        enabled_tools: Some(vec!["search".into()]),
        disabled_tools: None,
        approval: super::McpApproval::Writes,
        tools: Default::default(),
        required: true,
        defer: None,
    }
}

#[test]
fn wm11_valid_stdio_and_http_servers_pass_and_definition_roundtrips() {
    let mut candidate = definition();
    candidate.mcp_servers = vec![stdio_server(), http_server()];
    candidate.validate().unwrap();

    let encoded = serde_json::to_value(&candidate).unwrap();
    let stdio = &encoded["mcp_servers"][0];
    assert_eq!(stdio["id"], "git");
    assert_eq!(stdio["command"], "uvx");
    assert_eq!(stdio["startup_timeout_sec"], 10);
    assert_eq!(stdio["tool_timeout_sec"], 60);
    assert_eq!(stdio["approval"], "prompt");
    assert_eq!(stdio["required"], false);
    assert!(stdio.get("url").is_none());
    assert!(stdio.get("headers").is_none());
    assert!(stdio.get("enabled_tools").is_none());
    assert!(stdio.get("disabled_tools").is_none());

    let http = &encoded["mcp_servers"][1];
    assert_eq!(http["id"], "docs");
    assert_eq!(http["url"], "https://example.invalid/mcp");
    assert_eq!(http["headers"]["Authorization"], "Bearer ${DOCS_MCP_TOKEN}");
    assert_eq!(http["approval"], "writes");
    assert_eq!(http["required"], true);
    // Empty stdio-only collections are omitted from a remote snapshot.
    for key in ["command", "args", "env", "tools"] {
        assert!(http.get(key).is_none(), "{key} must be omitted");
    }

    let read = serde_json::from_value::<SessionDefinition>(encoded).unwrap();
    assert_eq!(read, candidate);
}

#[test]
fn wm10_servers_omitted_from_a_record_read_as_empty() {
    let encoded = serde_json::to_value(definition()).unwrap();
    assert!(encoded.get("mcp_servers").is_none());
    let read = serde_json::from_value::<SessionDefinition>(encoded).unwrap();
    assert!(read.mcp_servers.is_empty());
    assert!(
        serde_json::to_value(&read)
            .unwrap()
            .get("mcp_servers")
            .is_none()
    );
}

#[test]
fn wm10_stage_g_record_converts_env_vars_bearer_and_auto_approval() {
    let raw = serde_json::json!({
        "id": "git",
        "command": "uvx",
        "args": ["mcp-git"],
        "env": { "LOG_LEVEL": "info", "OVERWRITE": "old_literal" },
        "env_vars": ["GIT_USER", "OVERWRITE"],
        "startup_timeout_sec": 15,
        "tool_timeout_sec": 45,
        "approval": "auto",
        "tools": {
            "status": { "approval": "auto" }
        },
        "required": false
    });
    let server: super::McpServerConfig = serde_json::from_value(raw).unwrap();
    assert_eq!(server.id, "git");
    assert_eq!(server.approval, super::McpApproval::Approve);
    assert_eq!(server.tools["status"].approval, super::McpApproval::Approve);
    assert_eq!(server.env["LOG_LEVEL"], "info");
    assert_eq!(server.env["GIT_USER"], "${GIT_USER}");
    // env_vars overrides same-name env literal
    assert_eq!(server.env["OVERWRITE"], "${OVERWRITE}");

    let raw_http = serde_json::json!({
        "id": "docs",
        "url": "https://example.invalid/mcp",
        "bearer_token_env_var": "DOCS_TOKEN",
        "startup_timeout_sec": 10,
        "tool_timeout_sec": 60,
        "approval": "prompt",
        "required": true
    });
    let server_http: super::McpServerConfig = serde_json::from_value(raw_http).unwrap();
    assert_eq!(server_http.headers["Authorization"], "Bearer ${DOCS_TOKEN}");

    // Reserialization produces new shape and "approve", without old fields
    let reserialized = serde_json::to_value(&server).unwrap();
    assert_eq!(reserialized["approval"], "approve");
    assert_eq!(reserialized["tools"]["status"]["approval"], "approve");
    assert!(reserialized.get("env_vars").is_none());
    assert!(reserialized.get("bearer_token_env_var").is_none());

    // Unknown fields in records are still rejected
    let bad = serde_json::json!({
        "id": "git",
        "command": "uvx",
        "startup_timeout_sec": 10,
        "tool_timeout_sec": 60,
        "approval": "prompt",
        "required": false,
        "unknown_extra_field": true
    });
    assert!(serde_json::from_value::<super::McpServerConfig>(bad).is_err());
}

#[test]
fn wm11_server_id_length_and_character_rules_are_enforced() {
    for id in [
        "".to_owned(),
        "Git".to_owned(),
        "git_hub".to_owned(),
        "git hub".to_owned(),
        "git.server".to_owned(),
        "a".repeat(16),
        "a".repeat(17),
    ] {
        let mut candidate = stdio_server();
        candidate.id = id;
        let expected_valid = candidate.id.len() == 16;
        assert_eq!(
            candidate.validate().is_ok(),
            expected_valid,
            "id {:?}",
            candidate.id
        );
    }
}

#[test]
fn wm11_command_and_url_are_exclusive_and_type_specific_fields_are_rejected() {
    let mut candidate = stdio_server();
    candidate.url = Some("https://example.invalid/mcp".into());
    assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));

    let mut candidate = stdio_server();
    candidate.command = None;
    assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));

    for command in ["", "uvx\0hidden", "uvx ${CMD}"] {
        let mut candidate = stdio_server();
        candidate.command = Some(command.into());
        assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));
    }

    let mut candidate = stdio_server();
    candidate.headers = std::collections::BTreeMap::from([("X-Custom".into(), "val".into())]);
    assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));

    for mutate in [
        (|server: &mut super::McpServerConfig| server.args = vec!["x".into()])
            as fn(&mut super::McpServerConfig),
        |server: &mut super::McpServerConfig| {
            server.env = std::collections::BTreeMap::from([("LOG".into(), "x".into())]);
        },
    ] {
        let mut candidate = http_server();
        mutate(&mut candidate);
        assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));
    }
}

#[test]
fn wm11_remote_urls_reuse_the_endpoint_rules() {
    for url in [
        "https://name:secret@example.invalid/mcp",
        "https://name@example.invalid/mcp",
        "https://example.invalid/mcp?token=secret",
        "https://example.invalid/mcp#secret",
        "file:///tmp/mcp",
        "not a URL",
        " https://example.invalid/mcp",
    ] {
        let mut candidate = http_server();
        candidate.url = Some(url.into());
        let error = candidate.validate().unwrap_err();
        assert_eq!(error, DefinitionError::InvalidMcpConfig, "url {url:?}");
        assert!(!error.to_string().contains("secret"));
    }
    for url in [
        "http://127.0.0.1:1/mcp",
        "https://example.invalid/mcp",
        "https://example.invalid/${DOCS_PATH}",
        "https://${DOCS_HOST}/mcp",
        "${DOCS_URL}",
    ] {
        let mut candidate = http_server();
        candidate.url = Some(url.into());
        assert!(candidate.validate().is_ok(), "{url}");
    }
}

#[test]
fn wm11_timeout_environment_and_filter_fields_are_bounded() {
    for (startup, tool) in [(0, 60), (61, 60), (10, 0), (10, 3601)] {
        let mut candidate = stdio_server();
        candidate.startup_timeout_sec = startup;
        candidate.tool_timeout_sec = tool;
        assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));
    }
    for name in ["", "1KEY", "API-KEY", "A=B", "key with spaces"] {
        let mut candidate = stdio_server();
        candidate.env = std::collections::BTreeMap::from([(name.into(), "value".into())]);
        assert_eq!(
            candidate.validate(),
            Err(DefinitionError::InvalidMcpConfig),
            "env var name {name:?}"
        );
    }
    for bad_template in ["${UNCLOSED", "${123}", "${FOO${BAR}}"] {
        let mut candidate = stdio_server();
        candidate.env =
            std::collections::BTreeMap::from([("VALID_NAME".into(), bad_template.into())]);
        assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));

        let mut candidate = stdio_server();
        candidate.args = vec![bad_template.into()];
        assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));
    }
    for (name, val) in [
        ("Bad Name", "value"),
        ("Accept", "application/json"),
        ("Content-Type", "application/json"),
        ("Last-Event-Id", "123"),
        ("Mcp-Protocol-Version", "1.0"),
        ("mcp-custom", "value"),
        ("Valid-Header", "bad\nvalue"),
        ("Valid-Header", "bad\rvalue"),
        ("Valid-Header", "${UNCLOSED"),
    ] {
        let mut candidate = http_server();
        candidate.headers = std::collections::BTreeMap::from([(name.into(), val.into())]);
        assert_eq!(
            candidate.validate(),
            Err(DefinitionError::InvalidMcpConfig),
            "header {name}: {val}"
        );
    }

    let mut candidate = stdio_server();
    candidate.enabled_tools = Some(vec!["status".into()]);
    candidate.disabled_tools = Some(vec!["diff".into()]);
    assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));
    for filter in [
        vec![],
        vec!["".into()],
        vec!["status".into(), "status".into()],
    ] {
        let mut candidate = stdio_server();
        candidate.enabled_tools = Some(filter.clone());
        assert_eq!(
            candidate.validate(),
            Err(DefinitionError::InvalidMcpConfig),
            "enabled {filter:?}"
        );
        let mut candidate = stdio_server();
        candidate.disabled_tools = Some(filter);
        assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));
    }
}

#[test]
fn wm11_tool_overrides_must_agree_with_the_selected_filter() {
    use super::{McpApproval, McpToolSetting};
    use std::collections::BTreeMap;

    let mut candidate = stdio_server();
    candidate.tools = BTreeMap::from([(
        "".into(),
        McpToolSetting {
            approval: McpApproval::Approve,
        },
    )]);
    assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));

    let mut candidate = stdio_server();
    candidate.enabled_tools = Some(vec!["status".into()]);
    candidate.tools = BTreeMap::from([(
        "diff".into(),
        McpToolSetting {
            approval: McpApproval::Approve,
        },
    )]);
    assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));

    let mut candidate = stdio_server();
    candidate.disabled_tools = Some(vec!["diff".into()]);
    candidate.tools = BTreeMap::from([(
        "diff".into(),
        McpToolSetting {
            approval: McpApproval::Approve,
        },
    )]);
    assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));

    candidate.disabled_tools = Some(vec!["other".into()]);
    assert!(candidate.validate().is_ok());
    let encoded = serde_json::to_value(&candidate).unwrap();
    assert_eq!(encoded["tools"]["diff"]["approval"], "approve");
}

#[test]
fn wm11_duplicate_ids_and_the_server_count_limit_are_rejected() {
    let mut candidate = definition();
    candidate.mcp_servers = vec![stdio_server(), stdio_server()];
    assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));

    let mut candidate = definition();
    candidate.mcp_servers = (0..9)
        .map(|index| {
            let mut server = http_server();
            server.id = format!("server-{index}");
            server
        })
        .collect();
    assert_eq!(candidate.validate(), Err(DefinitionError::InvalidMcpConfig));
    candidate.mcp_servers.truncate(8);
    assert!(candidate.validate().is_ok());
}

#[test]
fn wm11_mcp_errors_never_echo_environment_values() {
    let marker = "mcp-secret-value-marker";
    let mut candidate = definition();
    let mut server = stdio_server();
    server.env = std::collections::BTreeMap::from([(marker.into(), marker.into())]);
    server.tool_timeout_sec = 0;
    candidate.mcp_servers = vec![server];
    let error = candidate.validate().unwrap_err();
    assert_eq!(error, DefinitionError::InvalidMcpConfig);
    assert!(!error.to_string().contains(marker));
}

#[test]
fn wm11_redact_substitutions_rules() {
    use super::{expand_template, redact_substitutions};
    assert_eq!(expand_template("literal").unwrap(), "literal");

    let substitutions = vec![
        ("${SHORT}".to_string(), "abc".to_string()),
        ("${LONG}".to_string(), "secret_token_12345".to_string()),
        ("${SUB}".to_string(), "secret".to_string()),
    ];

    let text = "error connecting to http://127.0.0.1/path/secret_token_12345/sub/abc";
    let redacted = redact_substitutions(text, &substitutions);

    assert!(redacted.contains("${LONG}"));
    assert!(!redacted.contains("secret_token_12345"));
    assert!(redacted.contains("/abc"));
    assert!(!redacted.contains("${SHORT}"));
}

#[test]
fn command_settings_roundtrip_old_records_and_validation() {
    use super::{CommandNetwork, CommandSettings, WorkspaceTool};

    let mut candidate = definition();
    candidate.workspace_root = Some(std::env::current_dir().unwrap());
    candidate.tools = vec![WorkspaceTool::RunCommand];
    candidate.command = Some(CommandSettings {
        network: CommandNetwork::Open,
        default_timeout_secs: 30,
        max_timeout_secs: 60,
    });
    candidate.validate().unwrap();
    let encoded = serde_json::to_value(&candidate).unwrap();
    assert_eq!(encoded["command"]["network"], "open");
    assert_eq!(encoded["command"]["default_timeout_secs"], 30);
    assert_eq!(
        serde_json::from_value::<SessionDefinition>(encoded).unwrap(),
        candidate
    );

    let old = serde_json::to_value(definition()).unwrap();
    assert!(old.get("command").is_none());
    let old = serde_json::from_value::<SessionDefinition>(old).unwrap();
    assert_eq!(old.command, None);

    candidate.command = None;
    candidate.validate().unwrap();
    assert_eq!(
        candidate.effective_command_settings(),
        Some(CommandSettings::default())
    );

    candidate.command = Some(CommandSettings::default());
    candidate.tools.clear();
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::CommandSettingsWithoutTool)
    );

    candidate.tools = vec![WorkspaceTool::RunCommand];
    candidate.command = Some(CommandSettings {
        default_timeout_secs: 61,
        max_timeout_secs: 60,
        ..CommandSettings::default()
    });
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::InvalidCommandSettings)
    );
}

#[test]
fn compaction_settings_validate_ranges_and_read_defaults_when_absent() {
    let mut candidate = definition();
    candidate.context_window = Some(0);
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::InvalidContextWindow)
    );
    candidate.context_window = Some(200_000);
    candidate.compact_threshold = 9;
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::InvalidCompactThreshold)
    );
    candidate.compact_threshold = 96;
    assert_eq!(
        candidate.validate(),
        Err(DefinitionError::InvalidCompactThreshold)
    );
    for threshold in [10, 70, 95] {
        candidate.compact_threshold = threshold;
        assert!(candidate.validate().is_ok());
    }
    let mut encoded = serde_json::to_value(definition()).unwrap();
    assert_eq!(encoded["auto_compact"], true);
    assert_eq!(encoded["compact_threshold"], 70);
    assert!(encoded.get("context_window").is_none());
    encoded.as_object_mut().unwrap().remove("auto_compact");
    encoded.as_object_mut().unwrap().remove("compact_threshold");
    let decoded: SessionDefinition = serde_json::from_value(encoded).unwrap();
    assert!(decoded.auto_compact);
    assert_eq!(decoded.compact_threshold, 70);
    assert_eq!(decoded.context_window, None);
}

#[test]
fn prelude_definition_roundtrips_and_rejects_relative_or_empty_paths() {
    use super::{DynamicCustomSlot, PreludeDefinition, StaticCustomSlot};

    let mut candidate = definition();
    candidate.prelude = PreludeDefinition {
        static_custom: Some(StaticCustomSlot::new("frozen system")),
        system_prompt_mode: super::SystemPromptMode::Append,
        dynamic_custom: Some(DynamicCustomSlot::File(std::env::temp_dir().join("dyn.md"))),
        config_dir: Some(std::env::temp_dir()),
        skill_dirs: vec![std::env::temp_dir().join("skills")],
        include_workspace_skills: false,
        skills_enabled: true,
        ..Default::default()
    };
    candidate.validate().unwrap();
    let encoded = serde_json::to_value(&candidate).unwrap();
    let decoded: SessionDefinition = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, candidate);

    let mut bad_dyn = candidate.clone();
    bad_dyn.prelude.dynamic_custom = Some(DynamicCustomSlot::File("relative.md".into()));
    assert_eq!(
        bad_dyn.validate(),
        Err(DefinitionError::InvalidPreludeConfig)
    );

    let mut bad_cfg = candidate.clone();
    bad_cfg.prelude.config_dir = Some("relative-cfg".into());
    assert_eq!(
        bad_cfg.validate(),
        Err(DefinitionError::InvalidPreludeConfig)
    );

    let mut bad_skill = candidate;
    bad_skill.prelude.skill_dirs = vec!["relative-skills".into()];
    assert_eq!(
        bad_skill.validate(),
        Err(DefinitionError::InvalidPreludeConfig)
    );
}

#[test]
fn workspace_and_builtin_tool_names_roundtrip_exhaustively() {
    use super::{BuiltinTool, WorkspaceTool};
    use std::collections::HashSet;

    let mut workspace_names = HashSet::new();
    for tool in WorkspaceTool::ALL {
        let name = tool.name();
        assert!(workspace_names.insert(name));
        assert_eq!(WorkspaceTool::from_name(name), Some(tool));
        assert_eq!(
            BuiltinTool::from_name(name),
            Some(BuiltinTool::Workspace(tool))
        );
        assert!(BuiltinTool::is_builtin_name(name));
    }
    assert_eq!(WorkspaceTool::from_name("recall"), None);
    assert_eq!(WorkspaceTool::from_name("load_skill"), None);
    assert_eq!(WorkspaceTool::from_name("ask_user"), None);
    assert_eq!(WorkspaceTool::from_name("mcp_fx_echo"), None);

    let mut builtin_names = HashSet::new();
    for tool in BuiltinTool::ALL {
        let name = tool.name();
        assert!(builtin_names.insert(name));
        assert_eq!(BuiltinTool::from_name(name), Some(tool));
        assert!(BuiltinTool::is_builtin_name(name));
    }
    assert_eq!(builtin_names.len(), 15);
    assert!(BuiltinTool::is_builtin_name("tool_search"));
    assert!(!BuiltinTool::is_builtin_name("mcp_fx_echo"));
    assert!(!BuiltinTool::is_builtin_name(""));
}

#[test]
fn code_execution_settings_validate_and_v22_records_deserialize_without_field() {
    use super::CodeExecutionSettings;

    let base = definition();
    let mut legacy_json = serde_json::to_value(&base).unwrap();
    assert!(legacy_json.get("code_execution").is_none());
    let decoded_legacy: SessionDefinition = serde_json::from_value(legacy_json.clone()).unwrap();
    assert_eq!(decoded_legacy.code_execution, None);
    decoded_legacy.validate().unwrap();

    // Simulate an explicit v2.2-shaped payload without optional new fields.
    legacy_json.as_object_mut().unwrap().remove("prelude");
    let decoded_v22: SessionDefinition = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(decoded_v22.code_execution, None);

    let mut enabled = base.clone();
    enabled.code_execution = Some(CodeExecutionSettings::default());
    enabled.validate().unwrap();
    let encoded_enabled = serde_json::to_value(&enabled).unwrap();
    assert_eq!(
        serde_json::from_value::<SessionDefinition>(encoded_enabled).unwrap(),
        enabled
    );

    let mut invalid = base;
    invalid.code_execution = Some(CodeExecutionSettings {
        max_subcalls: 0,
        ..CodeExecutionSettings::default()
    });
    assert_eq!(
        invalid.validate(),
        Err(DefinitionError::InvalidCodeExecutionSettings)
    );
}

#[test]
fn temperature_normalizes_negative_zero_validates_bounds_and_wires_run_options() {
    use super::Temperature;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let neg_zero = Temperature::new(-0.0).unwrap();
    let pos_zero = Temperature::new(0.0).unwrap();
    assert_eq!(neg_zero, pos_zero);
    assert_eq!(neg_zero.as_f32().to_bits(), 0.0f32.to_bits());

    let mut h1 = DefaultHasher::new();
    let mut h2 = DefaultHasher::new();
    neg_zero.hash(&mut h1);
    pos_zero.hash(&mut h2);
    assert_eq!(h1.finish(), h2.finish());

    assert!(Temperature::new(2.0).is_ok());
    assert_eq!(
        Temperature::new(-0.01),
        Err(DefinitionError::InvalidTemperature)
    );
    assert_eq!(
        Temperature::new(2.01),
        Err(DefinitionError::InvalidTemperature)
    );
    assert_eq!(
        Temperature::new(f32::NAN),
        Err(DefinitionError::InvalidTemperature)
    );
    assert_eq!(
        Temperature::new(f32::INFINITY),
        Err(DefinitionError::InvalidTemperature)
    );
    assert!(serde_json::from_str::<Temperature>("-0.1").is_err());
    assert!(serde_json::from_str::<Temperature>("2.1").is_err());
    assert!(serde_json::from_str::<Temperature>("null").is_err());

    let mut def = definition();
    def.temperature = Some(Temperature::new(1.5).unwrap());
    def.validate().unwrap();
    assert_eq!(def.generation_options().temperature, Some(1.5));

    def.provider = Provider::Anthropic;
    def.max_output_tokens = Some(1024);
    assert_eq!(def.validate(), Err(DefinitionError::InvalidTemperature));
    def.temperature = Some(Temperature::new(1.0).unwrap());
    def.validate().unwrap();
}

#[test]
fn credential_ref_store_roundtrips_and_preserves_environment_wire_format() {
    let mut env_def = definition();
    env_def.credential = CredentialRef::Environment("PATH".into());
    env_def.validate().unwrap();
    let env_json = serde_json::to_value(&env_def).unwrap();
    assert_eq!(
        env_json["credential"],
        serde_json::json!({"environment": "PATH"})
    );
    assert_eq!(
        serde_json::from_value::<SessionDefinition>(env_json).unwrap(),
        env_def
    );

    let mut store_def = definition();
    store_def.credential = CredentialRef::Store("work_openai-1".into());
    store_def.validate().unwrap();
    let store_json = serde_json::to_value(&store_def).unwrap();
    assert_eq!(
        store_json["credential"],
        serde_json::json!({"store": "work_openai-1"})
    );
    assert_eq!(
        serde_json::from_value::<SessionDefinition>(store_json).unwrap(),
        store_def
    );
}

#[test]
fn valid_credential_name_and_session_definition_reject_invalid_names_without_echoing() {
    use super::valid_credential_name;

    let max_len_name = "a".repeat(64);
    for good in [
        "a",
        "0",
        "openai",
        "openai-responses",
        "work_2",
        &max_len_name,
    ] {
        assert!(valid_credential_name(good), "expected valid: {good}");
        let mut def = definition();
        def.credential = CredentialRef::Store(good.to_owned());
        assert!(def.validate().is_ok(), "expected valid def for {good}");
    }

    let overlong_name = "a".repeat(65);
    for bad in [
        "",
        "_lead",
        "-lead",
        "work.prod",
        "a b",
        " lead",
        "trail ",
        "a/b",
        "a\\b",
        "a=secret",
        "a:b",
        "key\n",
        "key\0",
        "密钥",
        &overlong_name,
    ] {
        assert!(!valid_credential_name(bad), "expected invalid: {bad:?}");
        let mut def = definition();
        def.credential = CredentialRef::Store(bad.to_owned());
        let err = def.validate().unwrap_err();
        assert_eq!(err, DefinitionError::InvalidCredentialReference);
        if !bad.is_empty() && bad != "a" {
            assert!(!err.to_string().contains(bad));
        }
    }
}

#[test]
fn apply_reasoning_effort_maps_anthropic_thinking_and_preserves_explicit_thinking() {
    use super::apply_reasoning_effort;

    // OpenAI Chat & Responses pass effort verbatim without touching extra_body.
    for provider in [Provider::OpenAiChat, Provider::OpenAiResponses] {
        let mut opts = causa::kernel::GenerationOptions::default();
        apply_reasoning_effort(provider, Some("xhigh".into()), &mut opts);
        assert_eq!(opts.reasoning_effort.as_deref(), Some("xhigh"));
        assert!(!opts.extra_body.contains_key("thinking"));

        apply_reasoning_effort(provider, Some("off".into()), &mut opts);
        assert_eq!(opts.reasoning_effort.as_deref(), Some("off"));
        assert!(!opts.extra_body.contains_key("thinking"));
    }

    // Anthropic: None leaves extra_body untouched.
    let mut opts = causa::kernel::GenerationOptions::default();
    apply_reasoning_effort(Provider::Anthropic, None, &mut opts);
    assert_eq!(opts.reasoning_effort, None);
    assert!(!opts.extra_body.contains_key("thinking"));

    // Anthropic: "off" / "none" (case-insensitive) -> disabled + None.
    for off_val in ["off", "OFF", "none", "None"] {
        let mut opts = causa::kernel::GenerationOptions::default();
        apply_reasoning_effort(Provider::Anthropic, Some(off_val.into()), &mut opts);
        assert_eq!(opts.reasoning_effort, None);
        assert_eq!(
            opts.extra_body.get("thinking"),
            Some(&serde_json::json!({"type": "disabled"}))
        );
    }

    // Anthropic: active effort -> adaptive + Some(effort).
    let mut opts = causa::kernel::GenerationOptions::default();
    apply_reasoning_effort(Provider::Anthropic, Some("high".into()), &mut opts);
    assert_eq!(opts.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(
        opts.extra_body.get("thinking"),
        Some(&serde_json::json!({"type": "adaptive"}))
    );

    // Anthropic: explicit extra_body.thinking is NEVER overwritten.
    let explicit = serde_json::json!({"type": "enabled", "budget_tokens": 4096});
    for effort in [None, Some("off".into()), Some("high".into())] {
        let mut opts = causa::kernel::GenerationOptions::default();
        opts.extra_body.insert("thinking".into(), explicit.clone());
        apply_reasoning_effort(Provider::Anthropic, effort.clone(), &mut opts);
        assert_eq!(opts.extra_body.get("thinking"), Some(&explicit));
        assert_eq!(opts.reasoning_effort, effort);
    }

    // SessionDefinition::validate rejects blank or control-char reasoning_effort.
    for bad in ["", "   ", "high\n", "low\0"] {
        let mut def = definition();
        def.reasoning_effort = Some(bad.into());
        assert_eq!(
            def.validate().unwrap_err(),
            DefinitionError::InvalidReasoningEffort
        );
    }
}

#[test]
fn session_model_override_validate_overlay_and_normalization() {
    use super::{ModelLimits, ModelProfile};
    use super::{ModelSwitchTarget, SessionModelOverride, Temperature};
    use std::collections::BTreeMap;

    let mut base = definition();
    base.max_output_tokens = Some(1024);
    base.context_window = Some(64_000);
    base.reasoning_effort = Some("low".into());
    base.temperature = Some(Temperature::new(0.5).unwrap());

    // Roundtrip from definition with no profile normalizes back to None.
    let same = SessionModelOverride::from_definition(None, &base);
    assert!(same.validate().is_ok());
    assert!(same.same_model_fields_as(&base));
    assert!(same.matches_definition(&base));
    assert_eq!(same.normalized_against(&base), None);

    // Same model fields with an explicit profile name keep the profile metadata.
    let with_profile = SessionModelOverride::from_definition(Some("default".into()), &base);
    assert!(!with_profile.matches_definition(&base));
    assert_eq!(
        with_profile.normalized_against(&base),
        Some(with_profile.clone())
    );

    // Invalid profile / model / Anthropic temperature / zero bounds / render_options are rejected.
    for bad_profile in ["", "   ", "fast\n", "bad\0"] {
        let mut cfg = with_profile.clone();
        cfg.profile = Some(bad_profile.into());
        assert_eq!(cfg.validate(), Err(DefinitionError::InvalidProfile));
    }
    for bad_model in ["", "  ", "gpt\n5"] {
        let mut cfg = with_profile.clone();
        cfg.model = bad_model.into();
        assert_eq!(cfg.validate(), Err(DefinitionError::BlankModel));
    }
    let mut bad_anthropic = with_profile.clone();
    bad_anthropic.provider = Provider::Anthropic;
    bad_anthropic.temperature = Some(Temperature::new(1.5).unwrap());
    assert_eq!(
        bad_anthropic.validate(),
        Err(DefinitionError::InvalidTemperature)
    );

    let mut bad_render = with_profile.clone();
    bad_render.provider = Provider::Anthropic;
    bad_render
        .render_options
        .insert("store".into(), serde_json::json!(true));
    assert_eq!(
        bad_render.validate(),
        Err(DefinitionError::InvalidRenderOptions)
    );

    // Overlay updates only model/gateway/generation fields, preserving workspace/tools/bounds.
    let mut profile_limits = BTreeMap::new();
    profile_limits.insert(
        "claude-sonnet".into(),
        ModelLimits {
            max_output_tokens: Some(4096),
            context_window: Some(200_000),
            reasoning_efforts: None,
            default_reasoning_effort: None,
            input_modalities: None,
        },
    );
    let profile = ModelProfile {
        name: "claude".into(),
        provider: Provider::Anthropic,
        model: "claude-haiku".into(),
        models: vec!["claude-sonnet".into()],
        model_limits: profile_limits,
        endpoint: Some("https://api.anthropic.com/v1/messages".into()),
        credential: CredentialRef::Store("anthropic".into()),
        max_output_tokens: Some(2048),
        reasoning_effort: Some("medium".into()),
        temperature: Some(Temperature::new(0.7).unwrap()),
        extra_body: serde_json::Map::new(),
        extra_tools: Default::default(),
        web_search: None,
        context_window: Some(100_000),
        max_model_attempts: Some(3),
        render_options: serde_json::Map::new(),
    };
    let target: ModelSwitchTarget =
        ModelSwitchTarget::from_profile(&profile, Some("claude-sonnet"), false).unwrap();
    assert_eq!(target.profile.as_deref(), Some("claude"));
    assert_eq!(target.max_output_tokens, Some(4096));
    assert_eq!(target.context_window, Some(200_000));
    assert!(!target.prompt_cache);

    let overlaid = base.with_model_override(Some(&target));
    assert_eq!(overlaid.provider, Provider::Anthropic);
    assert_eq!(overlaid.model, "claude-sonnet");
    assert_eq!(overlaid.max_output_tokens, Some(4096));
    assert_eq!(overlaid.context_window, Some(200_000));
    assert!(!overlaid.prompt_cache);
    assert_eq!(overlaid.workspace_root, base.workspace_root);
    assert_eq!(overlaid.tools, base.tools);
    assert_eq!(overlaid.compact_threshold, base.compact_threshold);
    assert_eq!(overlaid.auto_compact, base.auto_compact);
    assert_eq!(overlaid.retained_work_capacity, base.retained_work_capacity);
}

#[test]
fn legacy_max_tokens_json_deserializes_and_effort_helpers_validate() {
    use super::{
        STANDARD_REASONING_EFFORTS, SessionModelOverride, canonical_reasoning_efforts,
        is_all_standard_efforts, normalize_reasoning_efforts, validate_effort_for_model,
    };

    // Legacy SessionDefinition JSON with `"max_tokens"` deserializes into `max_output_tokens`.
    let mut legacy_def_json = serde_json::to_value(definition()).unwrap();
    let obj = legacy_def_json.as_object_mut().unwrap();
    obj.remove("max_output_tokens");
    obj.insert("max_tokens".into(), serde_json::json!(4096));
    let decoded_def: SessionDefinition = serde_json::from_value(legacy_def_json).unwrap();
    assert_eq!(decoded_def.max_output_tokens, Some(4096));

    // Legacy SessionModelOverride JSON with `"max_tokens"` deserializes into `max_output_tokens`.
    let mut legacy_ovr_json =
        serde_json::to_value(SessionModelOverride::from_definition(None, &decoded_def)).unwrap();
    let ovr_obj = legacy_ovr_json.as_object_mut().unwrap();
    ovr_obj.remove("max_output_tokens");
    ovr_obj.insert("max_tokens".into(), serde_json::json!(2048));
    let decoded_ovr: SessionModelOverride = serde_json::from_value(legacy_ovr_json).unwrap();
    assert_eq!(decoded_ovr.max_output_tokens, Some(2048));

    // Effort normalization preserves canonical order, deduplicates, and expands None to 5 levels.
    assert_eq!(
        canonical_reasoning_efforts(None),
        STANDARD_REASONING_EFFORTS
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>()
    );
    let normalized =
        normalize_reasoning_efforts(&["MAX".into(), "low".into(), "high".into(), "Low".into()])
            .unwrap();
    assert_eq!(normalized, vec!["low", "high", "max"]);
    assert!(!is_all_standard_efforts(&normalized));
    let all = normalize_reasoning_efforts(
        &STANDARD_REASONING_EFFORTS
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(is_all_standard_efforts(&all));
    assert_eq!(
        normalize_reasoning_efforts(&["unknown".into()]).unwrap_err(),
        DefinitionError::InvalidReasoningEffort
    );
    assert_eq!(
        validate_effort_for_model("HIGH", Some(&normalized)).unwrap(),
        "high"
    );
    assert_eq!(validate_effort_for_model("off", Some(&[])).unwrap(), "off");
    assert!(matches!(
        validate_effort_for_model("medium", Some(&normalized)),
        Err(DefinitionError::UnsupportedReasoningEffort { .. })
    ));
}

#[test]
fn extra_tools_and_web_search_roundtrip_validate_and_apply_protocol_defaults() {
    use super::{
        WebSearchConfig, apply_web_search_to_extra_tools, default_native_web_search_tool,
        is_deepseek_official_endpoint, is_native_web_search_tool,
        normalize_deepseek_search_endpoint,
    };

    let mut def = definition();
    def.extra_tools = vec![serde_json::json!({ "type": "web_search" })];
    def.web_search = Some(true);
    def.validate().unwrap();
    assert!(def.has_native_web_search());
    assert_eq!(def.generation_options().extra_tools, def.extra_tools);

    let encoded = serde_json::to_value(&def).unwrap();
    let mut legacy = encoded.clone();
    legacy.as_object_mut().unwrap().remove("extra_tools");
    legacy.as_object_mut().unwrap().remove("web_search");
    let reread: SessionDefinition = serde_json::from_value(legacy).unwrap();
    assert!(reread.extra_tools.is_empty());
    assert_eq!(reread.web_search, None);
    assert!(!reread.has_native_web_search());

    for bad in [
        serde_json::json!("web_search"),
        serde_json::json!({}),
        serde_json::json!({ "type": "   " }),
    ] {
        let mut invalid = definition();
        invalid.extra_tools = vec![bad];
        assert_eq!(invalid.validate(), Err(DefinitionError::InvalidExtraTools));
    }

    assert!(is_native_web_search_tool(
        &serde_json::json!({ "type": "web_search_20250305" })
    ));
    assert!(is_deepseek_official_endpoint(Some(
        "https://api.deepseek.com/v1/chat/completions"
    )));
    assert!(!is_deepseek_official_endpoint(Some(
        "https://proxy.example.com/v1"
    )));
    assert_eq!(
        default_native_web_search_tool(Provider::OpenAiResponses, None),
        Some(serde_json::json!({ "type": "web_search" }))
    );
    assert_eq!(
        default_native_web_search_tool(Provider::Anthropic, None),
        Some(serde_json::json!({ "type": "web_search_20250305", "name": "web_search" }))
    );
    assert_eq!(
        default_native_web_search_tool(
            Provider::OpenAiResponses,
            Some("https://api.deepseek.com/v1/responses")
        ),
        None
    );

    let mut stripped = vec![
        serde_json::json!({ "type": "web_search" }),
        serde_json::json!({ "type": "code_execution" }),
    ];
    apply_web_search_to_extra_tools(Provider::OpenAiResponses, None, Some(false), &mut stripped);
    assert_eq!(
        stripped,
        vec![serde_json::json!({ "type": "code_execution" })]
    );

    assert_eq!(
        normalize_deepseek_search_endpoint("https://api.deepseek.com/v1/tools/"),
        "https://api.deepseek.com/v1/tools/search"
    );
    assert_eq!(
        normalize_deepseek_search_endpoint("https://api.deepseek.com/v1/tools/search"),
        "https://api.deepseek.com/v1/tools/search"
    );
    let bad_ws = WebSearchConfig {
        max_results: Some(0),
        ..Default::default()
    };
    assert_eq!(
        bad_ws.validate(),
        Err(DefinitionError::InvalidWebSearchSettings)
    );
}

#[test]
fn retired_skill_preference_is_readable_but_not_saved() {
    let prelude: super::PreludeDefinition =
        serde_json::from_str(r#"{"skill_suggestions_off":true,"disabled_skills":["review"]}"#)
            .unwrap();
    let saved = serde_json::to_value(prelude).unwrap();
    assert!(saved.get("skill_suggestions_off").is_none());
    assert_eq!(saved["disabled_skills"][0], "review");
}

#[test]
fn tool_search_config_defaults_validate_thresholds_and_backward_compat() {
    use super::{
        DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_BYTES, DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_TOOLS,
        ToolSearchConfig, ToolSearchMode,
    };

    let def = definition();
    let mut legacy_json = serde_json::to_value(&def).unwrap();
    // Default tool_search is omitted on serialization for backward compatibility.
    assert!(legacy_json.get("tool_search").is_none());
    legacy_json.as_object_mut().unwrap().remove("tool_search");
    let decoded: SessionDefinition = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(decoded.tool_search, ToolSearchConfig::default());
    assert_eq!(decoded.tool_search.mode, ToolSearchMode::Auto);
    assert_eq!(
        decoded.tool_search.auto_threshold_bytes,
        DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_BYTES
    );
    assert_eq!(
        decoded.tool_search.auto_threshold_tools,
        DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_TOOLS
    );

    // Zero thresholds are rejected by validate().
    let mut zero_bytes = definition();
    zero_bytes.tool_search.auto_threshold_bytes = 0;
    assert_eq!(
        zero_bytes.validate(),
        Err(DefinitionError::InvalidToolSearchSettings)
    );
    let mut zero_tools = definition();
    zero_tools.tool_search.auto_threshold_tools = 0;
    assert_eq!(
        zero_tools.validate(),
        Err(DefinitionError::InvalidToolSearchSettings)
    );

    // Threshold checks: empty catalog never triggers; bytes, count, or 10% context_window triggers.
    let cfg = ToolSearchConfig::default();
    assert!(!cfg.meets_auto_threshold(0, 100_000, Some(1000)));
    assert!(!cfg.meets_auto_threshold(5, 4_000, Some(100_000)));
    assert!(cfg.meets_auto_threshold(16, 100, None));
    assert!(cfg.meets_auto_threshold(1, 16_384, None));
    // 10% of 10_000 tokens = 1_000 tokens -> 4_000 bytes.
    assert!(cfg.meets_auto_threshold(2, 4_000, Some(10_000)));
    assert!(!cfg.meets_auto_threshold(2, 3_996, Some(10_000)));

    // Legacy McpServerConfig without `defer` deserializes as None and omits default.
    let mut srv_json = serde_json::to_value(stdio_server()).unwrap();
    assert!(srv_json.get("defer").is_none());
    let srv_decoded: super::McpServerConfig = serde_json::from_value(srv_json.clone()).unwrap();
    assert_eq!(srv_decoded.defer, None);
    srv_json["defer"] = serde_json::json!(true);
    let srv_deferred: super::McpServerConfig = serde_json::from_value(srv_json).unwrap();
    assert_eq!(srv_deferred.defer, Some(true));

    // Mode parsing.
    assert_eq!("AUTO".parse::<ToolSearchMode>(), Ok(ToolSearchMode::Auto));
    assert_eq!(
        " always ".parse::<ToolSearchMode>(),
        Ok(ToolSearchMode::Always)
    );
    assert_eq!("off".parse::<ToolSearchMode>(), Ok(ToolSearchMode::Off));
    assert!("invalid".parse::<ToolSearchMode>().is_err());
}

#[test]
fn input_modalities_normalize_validate_and_preserve_backward_compat() {
    use super::{
        ModelLimits, ModelProfile, STANDARD_INPUT_MODALITIES, canonical_input_modalities,
        normalize_input_modalities, supports_input_modality, validate_input_modality,
    };

    assert_eq!(STANDARD_INPUT_MODALITIES, ["text", "image", "audio", "pdf"]);
    assert_eq!(
        normalize_input_modalities(&[
            " PDF ".into(),
            "Image".into(),
            "text".into(),
            "AUDIO".into(),
            "image".into(),
        ]),
        Ok(vec![
            "text".to_owned(),
            "image".to_owned(),
            "audio".to_owned(),
            "pdf".to_owned(),
        ])
    );
    assert_eq!(normalize_input_modalities(&[]), Ok(Vec::new()));
    assert!(matches!(
        normalize_input_modalities(&["video".into()]),
        Err(DefinitionError::InvalidInputModality { ref value }) if value == "video"
    ));
    assert!(matches!(
        normalize_input_modalities(&["  ".into()]),
        Err(DefinitionError::InvalidInputModality { .. })
    ));
    assert!(matches!(
        normalize_input_modalities(&["text\n".into()]),
        Err(DefinitionError::InvalidInputModality { .. })
    ));

    // None preserves unrestricted backwards compatibility.
    assert!(supports_input_modality(None, "image"));
    assert!(supports_input_modality(None, "audio"));
    assert!(validate_input_modality(None, "pdf").is_ok());
    assert_eq!(
        canonical_input_modalities(None),
        vec!["text", "image", "audio", "pdf"]
    );

    let text_only = vec!["text".to_owned()];
    assert!(supports_input_modality(Some(&text_only), "TEXT"));
    assert!(!supports_input_modality(Some(&text_only), "image"));
    assert!(matches!(
        validate_input_modality(Some(&text_only), "image"),
        Err(DefinitionError::UnsupportedInputModality { ref modality, ref allowed })
            if modality == "image" && allowed == &text_only
    ));

    // Legacy SessionDefinition JSON omitting input_modalities deserializes cleanly as None.
    let def = definition();
    let mut json = serde_json::to_value(&def).unwrap();
    assert!(json.get("input_modalities").is_none());
    json.as_object_mut().unwrap().remove("input_modalities");
    let decoded: SessionDefinition = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.input_modalities, None);

    // ModelProfile helpers respect per-model configuration without collapsing all-4 to None.
    let profile = ModelProfile {
        name: "multi".into(),
        provider: Provider::OpenAiResponses,
        model: "text-only".into(),
        models: vec!["all-four".into(), "unconfigured".into()],
        model_limits: std::collections::BTreeMap::from([
            (
                "text-only".into(),
                ModelLimits {
                    input_modalities: Some(vec!["TEXT".into()]),
                    ..Default::default()
                },
            ),
            (
                "all-four".into(),
                ModelLimits {
                    input_modalities: Some(vec![
                        "pdf".into(),
                        "text".into(),
                        "audio".into(),
                        "image".into(),
                    ]),
                    ..Default::default()
                },
            ),
        ]),
        endpoint: None,
        credential: CredentialRef::Store("multi".into()),
        max_output_tokens: None,
        reasoning_effort: None,
        temperature: None,
        extra_body: serde_json::Map::new(),
        extra_tools: Vec::new(),
        web_search: None,
        context_window: None,
        max_model_attempts: None,
        render_options: serde_json::Map::new(),
    };
    assert_eq!(
        profile.effective_input_modalities("text-only"),
        Some(vec!["text".to_owned()])
    );
    assert!(profile.supports_input_modality("text-only", "text"));
    assert!(!profile.supports_input_modality("text-only", "image"));
    assert_eq!(
        profile.effective_input_modalities("all-four"),
        Some(vec![
            "text".to_owned(),
            "image".to_owned(),
            "audio".to_owned(),
            "pdf".to_owned(),
        ])
    );
    assert_eq!(profile.effective_input_modalities("unconfigured"), None);
    assert!(profile.supports_input_modality("unconfigured", "image"));
}
