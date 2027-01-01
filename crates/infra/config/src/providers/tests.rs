use super::*;
use tars_kernel::definition::{CredentialRef, DefinitionError};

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
