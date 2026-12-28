use super::*;
use tars_kernel::definition::{CredentialRef, DefinitionError};

#[test]
fn provider_presets_cover_all_seven_providers_and_lookup() {
    let ids: Vec<&str> = PROVIDER_PRESETS.iter().map(|p| p.id).collect();
    assert_eq!(
        ids,
        vec![
            "openai",
            "anthropic",
            "openrouter",
            "deepseek",
            "xai",
            "gemini",
            "ollama",
        ]
    );

    let openai = find_provider_preset("openai").unwrap();
    assert_eq!(openai.provider, Provider::OpenAiResponses);
    assert_eq!(openai.endpoint, None);
    assert_eq!(openai.suggested_model, "gpt-5.4");
    assert_eq!(openai.default_max_output_tokens, None);
    assert!(openai.requires_api_key);

    let anthropic = find_provider_preset("anthropic").unwrap();
    assert_eq!(anthropic.provider, Provider::Anthropic);
    assert_eq!(anthropic.endpoint, None);
    assert_eq!(anthropic.suggested_model, "claude-sonnet-4-6");
    assert_eq!(anthropic.default_max_output_tokens, None);
    assert!(anthropic.requires_api_key);

    let ollama = find_provider_preset("ollama").unwrap();
    assert_eq!(ollama.provider, Provider::OpenAiChat);
    assert_eq!(
        ollama.endpoint,
        Some("http://127.0.0.1:11434/v1/chat/completions")
    );
    assert_eq!(ollama.suggested_model, "qwen3:8b");
    assert!(!ollama.requires_api_key);

    assert!(find_provider_preset("custom").is_none());
}

#[test]
fn upsert_profile_in_config_creates_new_config_with_credential_reference_only() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("nested").join("config.toml");

    let config = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "openai".into(),
            provider: Provider::OpenAiResponses,
            model: "gpt-5.4".into(),
            models: Vec::new(),
            credential: "openai".into(),
            endpoint: Some("   ".into()),
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap();

    let def = config.preset(None).unwrap().unwrap();
    assert_eq!(def.provider, Provider::OpenAiResponses);
    assert_eq!(def.model, "gpt-5.4");
    assert_eq!(def.endpoint, None);
    assert_eq!(def.credential, CredentialRef::Store("openai".into()));

    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.contains("default_profile = \"openai\""));
    assert!(text.contains("[profiles.openai]"));
    assert!(text.contains("credential = \"openai\""));
    assert!(!text.contains("api_key"));
}

#[test]
fn upsert_profile_in_config_preserves_comments_multiline_strings_and_subtables() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let initial = r#"# Top-level comment
version = 1
store = "data"
recovery_dir = "."

[prelude]
# Keep fake profile header inside multiline string intact
system_prompt = """
[profiles.openai]
provider = "anthropic"
model = "decoy-inside-prelude"
"""

[profiles.openai]
# Keep profile comment
provider = "openai-chat"
model = "gpt-4o"
api_key_env = "OPENAI_API_KEY"
endpoint = "https://legacy.example.invalid/v1"
temperature = 0.5
tools = [
  # keep array formatting
]

[profiles.openai.extra_body]
reasoning = "high"

[profiles.other]
provider = "anthropic"
model = "claude-sonnet-4-6"
credential = "anthropic"
max_tokens = 8192
"#;
    std::fs::write(&config_path, initial).unwrap();

    let config = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "openai".into(),
            provider: Provider::OpenAiResponses,
            model: "gpt-5.4".into(),
            models: Vec::new(),
            credential: "openai".into(),
            endpoint: None,
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap();

    let updated = std::fs::read_to_string(&config_path).unwrap();
    assert!(updated.contains("# Top-level comment"));
    assert!(updated.contains("default_profile = \"openai\""));
    assert!(updated.contains("model = \"decoy-inside-prelude\""));
    assert!(updated.contains("# Keep profile comment"));
    assert!(updated.contains("temperature = 0.5"));
    assert!(updated.contains("[profiles.openai.extra_body]\nreasoning = \"high\""));
    assert!(updated.contains("[profiles.other]"));
    assert!(!updated.contains("api_key_env"));
    assert!(!updated.contains("https://legacy.example.invalid/v1"));

    let def = config.preset(Some("openai")).unwrap().unwrap();
    assert_eq!(def.provider, Provider::OpenAiResponses);
    assert_eq!(def.model, "gpt-5.4");
    assert_eq!(def.endpoint, None);
    assert_eq!(def.credential, CredentialRef::Store("openai".into()));
    assert_eq!(def.temperature.map(|t| t.as_f32()), Some(0.5));
    assert_eq!(
        def.extra_body.get("reasoning").and_then(|v| v.as_str()),
        Some("high")
    );
}

#[test]
fn upsert_profile_in_config_appends_profile_and_validates_with_sibling_mcp_json() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let mcp_path = dir.path().join("mcp.json");

    std::fs::write(
        &mcp_path,
        r#"{
  "mcpServers": {
    "echo": {
      "command": "echo",
      "args": ["ok"]
    }
  }
}"#,
    )
    .unwrap();

    std::fs::write(
        &config_path,
        r#"version = 1
default_profile = "base"

[profiles.base]
provider = "openai-chat"
model = "gpt-4o"
credential = "base"
mcp = ["echo"]
"#,
    )
    .unwrap();

    let config = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "deepseek".into(),
            provider: Provider::OpenAiChat,
            model: "deepseek-chat".into(),
            models: Vec::new(),
            credential: "deepseek".into(),
            endpoint: Some("https://api.deepseek.com/v1/chat/completions".into()),
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap();

    let deepseek = config.preset(Some("deepseek")).unwrap().unwrap();
    assert_eq!(deepseek.credential, CredentialRef::Store("deepseek".into()));
    assert_eq!(
        deepseek.endpoint.as_deref(),
        Some("https://api.deepseek.com/v1/chat/completions")
    );
    // Existing default_profile must stay "base".
    let base = config.preset(None).unwrap().unwrap();
    assert_eq!(base.mcp_servers.len(), 1);
    assert_eq!(base.mcp_servers[0].id, "echo");

    // If an existing profile references an unknown MCP server, upsert must fail
    // without corrupting config.toml.
    let broken_toml = r#"version = 1
default_profile = "base"

[profiles.base]
provider = "openai-chat"
model = "gpt-4o"
credential = "base"
mcp = ["missing_server"]
"#;
    std::fs::write(&config_path, broken_toml).unwrap();
    let err = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "deepseek".into(),
            provider: Provider::OpenAiChat,
            model: "deepseek-chat".into(),
            models: Vec::new(),
            credential: "deepseek".into(),
            endpoint: None,
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap_err();
    assert!(matches!(err, ConfigError::UnknownMcpServer(ref id) if id == "missing_server"));
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), broken_toml);
}

#[test]
fn upsert_profile_in_config_rejects_invalid_inputs_and_unsupported_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");

    let valid_input = ProfileUpsertInput {
        profile_name: "openai".into(),
        provider: Provider::OpenAiResponses,
        model: "gpt-5.4".into(),
        models: Vec::new(),
        credential: "openai".into(),
        endpoint: None,
        max_output_tokens: None,
        context_window: None,
        model_limits: BTreeMap::new(),
        clear_profile_limits: false,
    };

    // Validation checks before disk writes
    assert!(matches!(
        upsert_profile_in_config(
            &config_path,
            &ProfileUpsertInput {
                profile_name: "bad.name".into(),
                ..valid_input.clone()
            },
        )
        .unwrap_err(),
        ConfigError::InvalidProfileName
    ));
    assert!(matches!(
        upsert_profile_in_config(
            &config_path,
            &ProfileUpsertInput {
                credential: "bad.cred".into(),
                ..valid_input.clone()
            },
        )
        .unwrap_err(),
        ConfigError::Definition(DefinitionError::InvalidCredentialReference)
    ));
    assert!(matches!(
        upsert_profile_in_config(
            &config_path,
            &ProfileUpsertInput {
                provider: Provider::Anthropic,
                max_output_tokens: None,
                ..valid_input.clone()
            },
        )
        .unwrap_err(),
        ConfigError::AnthropicRequiresMaxOutputTokens
    ));

    for unsupported in [
        "version = 1\nprofiles = { openai = { provider = \"openai-chat\", model = \"m\" } }\n",
        "version = 1\n[profiles]\nopenai = { provider = \"openai-chat\", model = \"m\" }\n",
        "version = 1\n[[profiles]]\nprovider = \"openai-chat\"\nmodel = \"m\"\n",
    ] {
        std::fs::write(&config_path, unsupported).unwrap();
        let err = upsert_profile_in_config(&config_path, &valid_input).unwrap_err();
        assert!(
            matches!(err, ConfigError::UnsupportedProfileLayout),
            "expected UnsupportedProfileLayout for {unsupported:?}, got {err:?}"
        );
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), unsupported);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real = dir.path().join("real.toml");
        std::fs::write(&real, "version = 1\n").unwrap();
        let live_link = dir.path().join("live_config.toml");
        symlink(&real, &live_link).unwrap();
        assert!(matches!(
            upsert_profile_in_config(&live_link, &valid_input).unwrap_err(),
            ConfigError::SymlinkNotAllowed(_)
        ));
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "version = 1\n");

        let dangling_link = dir.path().join("dangling_config.toml");
        symlink(dir.path().join("absent.toml"), &dangling_link).unwrap();
        assert!(matches!(
            upsert_profile_in_config(&dangling_link, &valid_input).unwrap_err(),
            ConfigError::SymlinkNotAllowed(_)
        ));
        assert!(!dir.path().join("absent.toml").exists());
    }
}

#[test]
fn upsert_profile_in_config_writes_multi_model_and_cleans_stale_multiline_models() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        r#"# Keep top comment
version = 1
default_profile = "openrouter"

[profiles.openrouter]
# Keep profile comment
provider = "openai-chat"
model = "old-model"
models = [
  "old-model",
  "legacy-a",
]
credential = "openrouter"
temperature = 0.2
"#,
    )
    .unwrap();

    // Update with >= 2 unique models: replaces multiline models, puts primary first, deduplicates.
    let cfg_multi = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "openrouter".into(),
            provider: Provider::OpenAiChat,
            model: "anthropic/claude-sonnet-4.6".into(),
            models: vec![
                "openai/gpt-5.4".into(),
                "anthropic/claude-sonnet-4.6".into(),
                " openai/gpt-5.4 ".into(),
                "google/gemini-2.5-pro".into(),
            ],
            credential: "openrouter".into(),
            endpoint: Some("https://openrouter.ai/api/v1/chat/completions".into()),
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap();
    let text_multi = std::fs::read_to_string(&config_path).unwrap();
    assert!(text_multi.contains("# Keep top comment"));
    assert!(text_multi.contains("# Keep profile comment"));
    assert!(text_multi.contains("temperature = 0.2"));
    assert!(text_multi.contains(
        r#"models = ["anthropic/claude-sonnet-4.6", "openai/gpt-5.4", "google/gemini-2.5-pro"]"#
    ));
    assert!(!text_multi.contains("legacy-a"));
    assert_eq!(
        cfg_multi.model_profiles()["openrouter"].available_models(),
        vec![
            "anthropic/claude-sonnet-4.6",
            "openai/gpt-5.4",
            "google/gemini-2.5-pro",
        ]
    );

    // Update back to single model (only primary in models): omits models and strips old line.
    let cfg_single = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "openrouter".into(),
            provider: Provider::OpenAiChat,
            model: "openai/gpt-5.4".into(),
            models: vec!["openai/gpt-5.4".into()],
            credential: "openrouter".into(),
            endpoint: Some("https://openrouter.ai/api/v1/chat/completions".into()),
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap();
    let text_single = std::fs::read_to_string(&config_path).unwrap();
    assert!(text_single.contains("# Keep profile comment"));
    assert!(text_single.contains("temperature = 0.2"));
    assert!(!text_single.contains("models ="));
    assert_eq!(
        cfg_single.model_profiles()["openrouter"].available_models(),
        vec!["openai/gpt-5.4"]
    );

    // Multiline models removal on update to empty models list.
    std::fs::write(
        &config_path,
        r#"version = 1
default_profile = "openrouter"

[profiles.openrouter]
provider = "openai-chat"
model = "m1"
credential = "openrouter"
models = [
  "m1",
  "m2",
]
"#,
    )
    .unwrap();
    let cfg_cleaned = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "openrouter".into(),
            provider: Provider::OpenAiChat,
            model: "m1".into(),
            models: Vec::new(),
            credential: "openrouter".into(),
            endpoint: None,
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap();
    let cleaned_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(!cleaned_text.contains("models"));
    assert!(!cleaned_text.contains("m2"));
    assert_eq!(
        cfg_cleaned.model_profiles()["openrouter"].available_models(),
        vec!["m1"]
    );

    // Validation rejects blank or control characters in input.models before touching disk.
    for bad in ["", "   ", "bad\nmodel"] {
        let err = upsert_profile_in_config(
            &config_path,
            &ProfileUpsertInput {
                profile_name: "openrouter".into(),
                provider: Provider::OpenAiChat,
                model: "m1".into(),
                models: vec![bad.into()],
                credential: "openrouter".into(),
                endpoint: None,
                max_output_tokens: None,
                context_window: None,
                model_limits: BTreeMap::new(),
                clear_profile_limits: false,
            },
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::InvalidProfileModels(ref p) if p == "openrouter"));
    }
}

#[test]
fn upsert_profile_in_config_writes_and_preserves_context_window_and_rejects_zero() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");

    let zero_err = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "local".into(),
            provider: Provider::OpenAiChat,
            model: "local-model".into(),
            models: Vec::new(),
            credential: "local".into(),
            endpoint: None,
            max_output_tokens: None,
            context_window: Some(0),
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap_err();
    assert!(matches!(
        zero_err,
        ConfigError::Definition(DefinitionError::InvalidContextWindow)
    ));
    assert!(!config_path.exists());

    let created = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "local".into(),
            provider: Provider::OpenAiChat,
            model: "local-model".into(),
            models: Vec::new(),
            credential: "local".into(),
            endpoint: None,
            max_output_tokens: None,
            context_window: Some(262_144),
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap();
    assert_eq!(
        created.model_profiles()["local"].context_window,
        Some(262_144)
    );
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.contains("context_window = 262144"), "{text}");

    // Reconfiguring with context_window: None must preserve existing manual context_window.
    let preserved = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "local".into(),
            provider: Provider::OpenAiChat,
            model: "custom-model-v2".into(),
            models: Vec::new(),
            credential: "local".into(),
            endpoint: Some("http://127.0.0.1:11434/v1/chat/completions".into()),
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap();
    assert_eq!(
        preserved.model_profiles()["local"].context_window,
        Some(262_144)
    );
    let preserved_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        preserved_text.contains("context_window = 262144"),
        "{preserved_text}"
    );

    // Updating with Some(new_window) replaces existing context_window in place.
    let replaced = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "local".into(),
            provider: Provider::OpenAiChat,
            model: "custom-model-v2".into(),
            models: Vec::new(),
            credential: "local".into(),
            endpoint: None,
            max_output_tokens: None,
            context_window: Some(524_288),
            model_limits: BTreeMap::new(),
            clear_profile_limits: false,
        },
    )
    .unwrap();
    assert_eq!(
        replaced.model_profiles()["local"].context_window,
        Some(524_288)
    );
    let replaced_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(replaced_text.contains("context_window = 524288"));
    assert!(!replaced_text.contains("262144"));
}

#[test]
fn upsert_profile_in_config_writes_updates_and_cleans_per_model_limits() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");

    std::fs::write(
        &config_path,
        r#"version = 1
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "old-a"
credential = "work"
max_tokens = 999999
context_window = 50000

[profiles.work.extra_body]
foo = "bar"

[profiles.other]
provider = "openai-chat"
model = "other-m"
credential = "other"
"#,
    )
    .unwrap();

    let limits_1 = BTreeMap::from([
        (
            "deepseek/deepseek-v4.1-flash".into(),
            ModelLimits {
                max_output_tokens: Some(16_384),
                context_window: Some(128_000),
                reasoning_efforts: Some(vec!["low".into(), "high".into()]),
                default_reasoning_effort: Some("high".into()),
                input_modalities: Some(vec![
                    "PDF".into(),
                    "text".into(),
                    "image".into(),
                    "audio".into(),
                ]),
            },
        ),
        (
            "gpt-5.4".into(),
            ModelLimits {
                max_output_tokens: Some(32_768),
                context_window: None,
                reasoning_efforts: Some(vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                    "max".into(),
                ]),
                default_reasoning_effort: None,
                input_modalities: None,
            },
        ),
    ]);
    let updated = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "work".into(),
            provider: Provider::OpenAiResponses,
            model: "deepseek/deepseek-v4.1-flash".into(),
            models: vec!["deepseek/deepseek-v4.1-flash".into(), "gpt-5.4".into()],
            credential: "work".into(),
            endpoint: None,
            max_output_tokens: None,
            context_window: None,
            model_limits: limits_1,
            clear_profile_limits: true,
        },
    )
    .unwrap();
    let text_1 = std::fs::read_to_string(&config_path).unwrap();
    assert!(!text_1.contains("999999"), "{text_1}");
    assert!(!text_1.contains("50000"), "{text_1}");
    assert!(!text_1.contains("max_tokens ="), "{text_1}");
    assert!(text_1.contains("max_output_tokens = 16384"), "{text_1}");
    assert!(
        text_1.contains("reasoning_efforts = [\"low\", \"high\"]"),
        "{text_1}"
    );
    assert!(
        text_1.contains("default_reasoning_effort = \"high\""),
        "{text_1}"
    );
    assert!(
        text_1.contains("input_modalities = [\"text\", \"image\", \"audio\", \"pdf\"]"),
        "{text_1}"
    );
    assert!(text_1.contains("[profiles.work.extra_body]"), "{text_1}");
    assert!(text_1.contains("[profiles.other]"), "{text_1}");
    assert!(
        text_1.contains("[profiles.work.model_limits.\"deepseek/deepseek-v4.1-flash\"]"),
        "{text_1}"
    );
    assert!(
        text_1.contains("[profiles.work.model_limits.\"gpt-5.4\"]"),
        "{text_1}"
    );
    assert_eq!(
        updated.model_profiles()["work"]
            .effective_max_output_tokens("deepseek/deepseek-v4.1-flash"),
        Some(16_384)
    );
    assert_eq!(
        updated.model_profiles()["work"].effective_context_window("deepseek/deepseek-v4.1-flash"),
        Some(128_000)
    );
    assert_eq!(
        updated.model_profiles()["work"]
            .effective_reasoning_efforts("deepseek/deepseek-v4.1-flash"),
        vec!["low", "high"]
    );
    assert_eq!(
        updated.model_profiles()["work"]
            .effective_default_reasoning_effort("deepseek/deepseek-v4.1-flash")
            .as_deref(),
        Some("high")
    );
    assert_eq!(
        updated.model_profiles()["work"].effective_input_modalities("deepseek/deepseek-v4.1-flash"),
        Some(vec![
            "text".to_owned(),
            "image".to_owned(),
            "audio".to_owned(),
            "pdf".to_owned(),
        ])
    );
    assert_eq!(
        updated.model_profiles()["work"].effective_max_output_tokens("gpt-5.4"),
        Some(32_768)
    );
    assert_eq!(
        updated.model_profiles()["work"].effective_context_window("gpt-5.4"),
        None
    );
    assert_eq!(
        updated.model_profiles()["work"].effective_reasoning_efforts("gpt-5.4"),
        vec!["low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(
        updated.model_profiles()["work"]
            .limits_for("gpt-5.4")
            .and_then(|l| l.reasoning_efforts.as_ref()),
        None
    );

    // Removing a model and clearing all limits strips stale `[profiles.work.model_limits.*]` cleanly.
    let cleared = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "work".into(),
            provider: Provider::OpenAiResponses,
            model: "gpt-5.4".into(),
            models: vec!["gpt-5.4".into()],
            credential: "work".into(),
            endpoint: None,
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::new(),
            clear_profile_limits: true,
        },
    )
    .unwrap();
    let text_2 = std::fs::read_to_string(&config_path).unwrap();
    assert!(!text_2.contains("model_limits"), "{text_2}");
    assert!(!text_2.contains("deepseek/deepseek-v4.1-flash"), "{text_2}");
    assert!(text_2.contains("[profiles.work.extra_body]"), "{text_2}");
    assert!(text_2.contains("[profiles.other]"), "{text_2}");
    assert_eq!(
        cleared.model_profiles()["work"].effective_max_output_tokens("gpt-5.4"),
        None
    );

    // Anthropic requires every selected model to have a positive max_output_tokens (per-model counts).
    let err = upsert_profile_in_config(
        &config_path,
        &ProfileUpsertInput {
            profile_name: "claude".into(),
            provider: Provider::Anthropic,
            model: "claude-a".into(),
            models: vec!["claude-a".into(), "claude-b".into()],
            credential: "claude".into(),
            endpoint: None,
            max_output_tokens: None,
            context_window: None,
            model_limits: BTreeMap::from([(
                "claude-a".into(),
                ModelLimits {
                    max_output_tokens: Some(8192),
                    context_window: Some(200_000),
                    reasoning_efforts: None,
                    default_reasoning_effort: None,
                    input_modalities: None,
                },
            )]),
            clear_profile_limits: true,
        },
    )
    .unwrap_err();
    assert!(matches!(err, ConfigError::AnthropicRequiresMaxOutputTokens));
}

#[test]
fn upsert_web_search_in_config_creates_updates_and_preserves_comments_and_profiles() {
    use super::upsert_web_search_in_config;
    use tars_kernel::definition::{CredentialRef, WebSearchConfig, WebSearchProviderKind};

    let dir = tempfile::tempdir().unwrap();
    let fresh_path = dir.path().join("fresh.toml");
    let cfg = upsert_web_search_in_config(
        &fresh_path,
        &WebSearchConfig {
            enabled: Some(true),
            provider: WebSearchProviderKind::Deepseek,
            endpoint: Some("https://api.deepseek.com/v1/tools".into()),
            credential: Some(CredentialRef::Store("deepseek".into())),
            max_results: Some(15),
            timeout_secs: Some(45),
            summary_max_chars: Some(1000),
        },
    )
    .unwrap();
    let loaded = cfg.web_search().unwrap();
    assert_eq!(loaded.enabled, Some(true));
    assert_eq!(
        loaded.effective_deepseek_endpoint(),
        "https://api.deepseek.com/v1/tools/search"
    );
    assert_eq!(
        loaded.credential,
        Some(CredentialRef::Store("deepseek".into()))
    );
    assert_eq!(loaded.max_results, Some(15));
    assert_eq!(loaded.timeout_secs, Some(45));
    assert_eq!(loaded.summary_max_chars, Some(1000));

    let existing_path = dir.path().join("existing.toml");
    std::fs::write(
        &existing_path,
        "# header comment\nversion = 1\ndefault_profile = \"work\"\n\n[web_search]\n# keep web comment\nenabled = false\nbase_url = \"https://old.example/v1/tools\"\napi_key_env = \"OLD_KEY\"\n\n[profiles.work]\nprovider = \"openai-responses\"\nmodel = \"gpt-5.4\"\ncredential = \"work\"\n",
    )
    .unwrap();
    let updated = upsert_web_search_in_config(
        &existing_path,
        &WebSearchConfig {
            enabled: None,
            provider: WebSearchProviderKind::Deepseek,
            endpoint: None,
            credential: Some(CredentialRef::Store("web_search".into())),
            max_results: None,
            timeout_secs: None,
            summary_max_chars: None,
        },
    )
    .unwrap();
    let text = std::fs::read_to_string(&existing_path).unwrap();
    assert!(text.contains("# header comment"), "{text}");
    assert!(text.contains("# keep web comment"), "{text}");
    assert!(text.contains("[profiles.work]"), "{text}");
    assert!(!text.contains("base_url"), "{text}");
    assert!(!text.contains("OLD_KEY"), "{text}");
    assert_eq!(
        updated.web_search().unwrap().credential,
        Some(CredentialRef::Store("web_search".into()))
    );
    assert_eq!(updated.web_search().unwrap().enabled, None);
    assert_eq!(updated.web_search().unwrap().endpoint, None);
    assert_eq!(updated.model_profiles()["work"].model, "gpt-5.4");
}
