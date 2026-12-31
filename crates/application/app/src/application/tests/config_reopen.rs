use crate::application::{ClosePolicy, PreparedCreate, SessionHost};
use causa::kernel::Context;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_config::DefinitionOverrides;
use tars_config::{Config, ConfigSource};
use tars_kernel::definition::CodeExecutionSettings;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_kernel::definition::CredentialRef;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_kernel::policy::PermissionMode;

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
const BASE_CONFIG: &str = r#"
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn modifying_config_file_does_not_affect_reopened_session() {
    let dir = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let text1 = format!("{BASE_CONFIG}permission_mode = \"workspace-access\"\n");
    std::fs::write(&cfg_path, &text1).unwrap();

    let config = Config::load(ConfigSource::File(cfg_path.clone())).unwrap();
    let mut def = config
        .definition(None, DefinitionOverrides::default())
        .unwrap();
    def.credential = CredentialRef::Environment("PATH".into());
    assert_eq!(def.permission_mode, Some(PermissionMode::WorkspaceAccess));

    let host = SessionHost::new(Some(storage.path().to_owned()));
    let prepared = PreparedCreate::persistent(def, Context::default());
    let id = prepared.conversation_id().clone();
    let session = host.create(prepared).await.unwrap();
    assert_eq!(
        session.permission_mode(),
        Some((PermissionMode::WorkspaceAccess, 0))
    );
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let text2 = format!("{BASE_CONFIG}permission_mode = \"read-only\"\n");
    std::fs::write(&cfg_path, &text2).unwrap();

    // Reopening uses the saved definition, not the changed configuration.
    let reopened = host.open(id).await.unwrap();
    assert_eq!(
        reopened.definition().permission_mode,
        Some(PermissionMode::WorkspaceAccess)
    );
    assert_eq!(
        reopened.permission_mode(),
        Some((PermissionMode::WorkspaceAccess, 0))
    );
}

#[tokio::test]
async fn reopening_saved_session_preserves_saved_code_execution_over_toml_changes() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        r#"
version = 1
default_profile = "dev"
[profiles.dev]
provider = "openai-chat"
model = "fixture"
api_key_env = "PATH"
[profiles.dev.code_execution]
enabled = true
timeout_secs = 22
max_subcalls = 64
"#,
    )
    .unwrap();

    let cfg = Config::load(ConfigSource::File(config_path.clone())).unwrap();
    let def = cfg.definition(None, Default::default()).unwrap();
    let expected = Some(CodeExecutionSettings {
        timeout_secs: 22,
        max_subcalls: 64,
        ..CodeExecutionSettings::default()
    });
    assert_eq!(def.code_execution, expected);

    let host = SessionHost::new(Some(store_dir.clone()));
    let created = host
        .create(PreparedCreate::persistent(def, Context::default()))
        .await
        .unwrap();
    let id = created.target().conversation_id().clone();
    host.close(&created.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // Mutate TOML on disk to disable code_execution; reopening must keep saved definition.
    std::fs::write(
        &config_path,
        r#"
version = 1
default_profile = "dev"
[profiles.dev]
provider = "openai-chat"
model = "fixture"
api_key_env = "PATH"
[profiles.dev.code_execution]
enabled = false
"#,
    )
    .unwrap();
    let _reloaded_cfg = Config::load(ConfigSource::File(config_path)).unwrap();
    let host2 = SessionHost::new(Some(store_dir));
    let reopened = host2.open(id).await.unwrap();
    assert_eq!(reopened.definition().code_execution, expected);
    host2
        .close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}
