use super::provider::{AssemblyError, assemble, assemble_with_runner};
use async_trait::async_trait;
use causa::kernel::{
    CallControl, Context, ModelGateway, ModelInvokeError, ModelOutput, ModelRequest,
};
use causa::runtime::{ToolExecutor, TurnInterruption, TurnResult, TurnRunner};
use std::sync::Arc;
use std::time::Duration;
use tars_execution::session::{SubmitRequest, WorkResult, WorkState};
use tars_kernel::definition::{CredentialRef, DefinitionError, Provider, SessionDefinition};
#[cfg(unix)]
use tokio_util::sync::CancellationToken;

fn definition() -> SessionDefinition {
    SessionDefinition {
        provider: Provider::Anthropic,
        model: "explicit-model".into(),
        endpoint: None,
        credential: CredentialRef::Environment(format!(
            "TARS_MISSING_{}",
            uuid::Uuid::now_v7().simple()
        )),
        work_timeout_secs: None,
        retained_work_capacity: 1,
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
fn invalid_definition_is_rejected_before_credential_resolution() {
    let mut definition = definition();
    definition.model.clear();
    assert!(matches!(
        assemble(
            &definition,
            "id".into(),
            Context::default(),
            crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16)),
            tars_governance::PermissionMode::Ask,
            None,
            true,
        ),
        Err(AssemblyError::Definition(DefinitionError::BlankModel))
    ));
}

#[test]
fn missing_credentials_report_only_a_sanitized_resolution_error() {
    let definition = definition();
    let error = match assemble(
        &definition,
        "id".into(),
        Context::default(),
        crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16)),
        tars_governance::PermissionMode::Ask,
        None,
        true,
    ) {
        Ok(_) => panic!("missing credential accepted"),
        Err(error) => error,
    };
    assert!(matches!(error, AssemblyError::CredentialUnavailable(_)));
    assert!(!error.to_string().contains("TARS_MISSING_"));
}

struct MustNotInvoke;
#[async_trait]
impl ModelGateway for MustNotInvoke {
    async fn invoke(
        &self,
        _: &ModelRequest,
        _: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        panic!("zero saved model rounds must prevent invocation")
    }
}

#[tokio::test]
async fn assembled_work_uses_frozen_limits_and_supplied_conversation_identity() {
    let mut definition = definition();
    let runner = Arc::new(TurnRunner::new(
        Arc::new(MustNotInvoke),
        Arc::new(ToolExecutor::new(vec![], Default::default()).unwrap()),
    ));
    let mut session = assemble_with_runner(
        &definition,
        "supplied-id".into(),
        Context::default(),
        runner,
    );
    definition.max_model_rounds = Some(99);
    definition.retained_work_capacity = 0;
    let handle = session.handle();
    let receipt = handle
        .submit(SubmitRequest {
            request_key: "work".into(),
            blocks: vec![],
        })
        .unwrap();
    assert_eq!(receipt.work.conversation_id.as_str(), "supplied-id");
    let observation = handle
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    let WorkState::Finished(result) = observation.state else {
        panic!("work unfinished")
    };
    assert!(matches!(
        &*result,
        WorkResult::Run(TurnResult::Interrupted {
            cause: TurnInterruption::MaxModelRounds { limit: 0, .. }
        })
    ));
    session.shutdown().await;
}

#[test]
fn unavailable_workspace_is_rejected_before_credentials_or_model_access() {
    let mut definition = definition();
    definition.workspace_root = Some(
        std::env::current_dir()
            .unwrap()
            .join(uuid::Uuid::now_v7().to_string()),
    );
    definition.tools = vec![tars_kernel::definition::WorkspaceTool::ReadFile];
    assert!(matches!(
        assemble(
            &definition,
            "id".into(),
            Context::default(),
            crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16)),
            tars_governance::PermissionMode::Ask,
            None,
            true,
        ),
        Err(AssemblyError::Workspace(_))
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn host_reopens_only_saved_workspace_definition_and_rejects_missing_root() {
    use crate::application::{ClosePolicy, PreparedCreate, SessionHost};
    let workspace = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let root = workspace.path().join("selected");
    std::fs::create_dir(&root).unwrap();
    let mut chosen = definition();
    chosen.credential = CredentialRef::Environment("PATH".into());
    chosen.workspace_root = Some(root.canonicalize().unwrap());
    chosen.tools = vec![tars_kernel::definition::WorkspaceTool::ReadFile];
    chosen.tool_limits.max_concurrent_operations = 2;
    let saved_definition = chosen.clone();
    let host = SessionHost::new(Some(storage.path().to_owned()));
    let prepared = PreparedCreate::persistent(chosen, Context::default());
    let id = prepared.conversation_id().clone();
    let session = host.create(prepared).await.unwrap();
    assert_eq!(session.definition(), saved_definition);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    let reopened = host.open(id.clone()).await.unwrap();
    assert_eq!(reopened.definition(), saved_definition);
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
    std::fs::remove_dir(&root).unwrap();
    let error = match host.open(id).await {
        Ok(_) => panic!("missing saved workspace accepted"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("workspace resource unavailable"));
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
#[test]
fn unsupported_platform_rejects_enabled_workspace_but_still_assembles_empty_catalog() {
    let mut chosen = definition();
    chosen.credential = CredentialRef::Environment("PATH".into());
    chosen.workspace_root = Some(std::env::current_dir().unwrap());
    chosen.tools = vec![tars_kernel::definition::WorkspaceTool::ReadFile];
    assert!(matches!(
        assemble(&chosen, "id".into(), Context::default(), crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16)), tars_governance::PermissionMode::Ask, None, true),
        Err(AssemblyError::Workspace(error)) if matches!(&*error, tars_tools::workspace::WorkspaceError::UnsupportedPlatform)
    ));
    chosen.tools.clear();
    assert!(
        assemble(
            &chosen,
            "id".into(),
            Context::default(),
            crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16)),
            tars_governance::PermissionMode::Ask,
            None,
            true,
        )
        .is_ok()
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn command_runtime_is_allowed_on_reopen_but_not_on_create_without_a_backend() {
    let directory = tempfile::tempdir().unwrap();
    let mut chosen = definition();
    chosen.credential = CredentialRef::Environment("PATH".into());
    chosen.workspace_root = Some(directory.path().canonicalize().unwrap());
    chosen.tools = vec![tars_kernel::definition::WorkspaceTool::RunCommand];
    chosen.command = Some(tars_kernel::definition::CommandSettings::default());
    let unavailable = tars_sandbox::test_support::unavailable(
        tars_sandbox::BackendId::UNAVAILABLE,
        "no sandbox backend on test platform",
    );
    assert!(matches!(
        assemble(
            &chosen,
            "id".into(),
            Context::default(),
            crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
                .with_test_command_sandbox(Err(unavailable.clone())),
            tars_governance::PermissionMode::Ask,
            None,
            false,
        ),
        Err(AssemblyError::CommandUnavailable(_))
    ));
    assert!(
        assemble(
            &chosen,
            "id".into(),
            Context::default(),
            crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
                .with_test_command_sandbox(Err(unavailable)),
            tars_governance::PermissionMode::Ask,
            None,
            true,
        )
        .is_ok()
    );
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
#[test]
fn command_creation_without_a_backend_names_the_build_platform() {
    let directory = tempfile::tempdir().unwrap();
    let mut chosen = definition();
    chosen.credential = CredentialRef::Environment("PATH".into());
    chosen.workspace_root = Some(directory.path().canonicalize().unwrap());
    chosen.tools = vec![tars_kernel::definition::WorkspaceTool::RunCommand];
    chosen.command = Some(tars_kernel::definition::CommandSettings::default());
    let error = match assemble(
        &chosen,
        "id".into(),
        Context::default(),
        crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16)),
        tars_governance::PermissionMode::Ask,
        None,
        false,
    ) {
        Ok(_) => panic!("a platform without a sandbox backend must fail creation"),
        Err(error) => error,
    };
    let reason = error.to_string();
    assert!(
        reason.contains("requires a platform sandbox backend"),
        "{reason}"
    );
    assert!(
        reason.contains(std::env::consts::OS),
        "the error must name the platform: {reason}"
    );
}

/// Unix-only: assembly opens a real workspace, and workspace tools have no
/// implementation on other platforms. The platform-naming creation test above
/// runs on every non-macOS platform because command binding fails first there.
#[cfg(unix)]
#[test]
fn a_failed_probe_binds_the_session_with_an_unavailable_status() {
    let directory = tempfile::tempdir().unwrap();
    let mut chosen = definition();
    chosen.credential = CredentialRef::Environment("PATH".into());
    chosen.workspace_root = Some(directory.path().canonicalize().unwrap());
    chosen.tools = vec![tars_kernel::definition::WorkspaceTool::RunCommand];
    chosen.command = Some(tars_kernel::definition::CommandSettings::default());
    let backend = tars_sandbox::test_support::RecordingBackend::unavailable();
    let launches = backend.calls();
    let error = tars_sandbox::Sandbox::open_with(Box::new(backend)).unwrap_err();
    let resources = crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
        .with_test_command_sandbox(Err(error));
    let resources = assemble(
        &chosen,
        "id".into(),
        Context::default(),
        resources,
        tars_governance::PermissionMode::Ask,
        None,
        false,
    )
    .expect("a failed probe binds the tool with the session still open")
    .resources;
    let status = resources.command_status().expect("command status");
    assert!(!status.is_available(), "{status}");
    assert!(status.to_string().contains("probe failed"), "{status}");
    assert!(
        launches.lock().unwrap().is_empty(),
        "a failed probe must not launch a process"
    );
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn search_definition(directory: &std::path::Path) -> SessionDefinition {
    let mut chosen = definition();
    chosen.credential = CredentialRef::Environment("PATH".into());
    chosen.workspace_root = Some(directory.canonicalize().unwrap());
    chosen.tools = vec![tars_kernel::definition::WorkspaceTool::SearchText];
    chosen
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn search_call(arguments: serde_json::Value) -> causa::kernel::ToolCallContext {
    causa::kernel::ToolCallContext::new(
        causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::ToolCallPayload::new("search_text", arguments),
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn search_reporter(
    calls: &[causa::kernel::ToolCallContext],
) -> tars_execution::session::ToolReporter {
    use causa::kernel::{InvocationId, RoundId, ToolBatch, TurnId};
    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let reporter = tars_execution::session::ToolReporter::new(
        tars_execution::session::WorkRef {
            conversation_id: "assembly-search-tests".into(),
            turn_id: turn_id.clone(),
        },
        tokio::sync::broadcast::channel(128).0,
    );
    reporter.batch_ready(
        &InvocationId {
            turn_id,
            round_id: RoundId(0),
        },
        &ToolBatch::new(calls.to_vec()).unwrap(),
    );
    reporter
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_failed_search_probe_keeps_the_session_open_and_rejects_every_call() {
    use tars_governance::PermissionMode;
    let directory = tempfile::tempdir().unwrap();
    let chosen = search_definition(directory.path());
    let backend = tars_sandbox::test_support::RecordingBackend::unavailable();
    let launches = backend.calls();
    let error = tars_sandbox::Sandbox::open_with(Box::new(backend)).unwrap_err();
    let resources = crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
        .with_test_search_sandbox(Err(error));
    let resources = assemble(
        &chosen,
        "id".into(),
        Context::default(),
        resources,
        PermissionMode::Ask,
        None,
        false,
    )
    .expect("a failed search probe must not close the session")
    .resources;
    let shared = resources.workspace_tools().expect("workspace tools");
    let invocation = search_call(serde_json::json!({"path": ".", "query": "needle"}));
    let tool = shared
        .bind_for_test(
            &[tars_kernel::definition::WorkspaceTool::SearchText],
            search_reporter(std::slice::from_ref(&invocation)),
        )
        .pop()
        .unwrap();
    let output = tool
        .execute(
            &invocation,
            &CallControl::new(CancellationToken::new(), None),
            None,
        )
        .await;
    assert_eq!(output.status, causa::kernel::ToolResultStatus::Rejected);
    let reason = output.output.content["error"].as_str().unwrap();
    assert!(reason.contains("requires a platform sandbox"), "{reason}");
    assert!(reason.contains("probe failed"), "{reason}");
    assert!(
        launches.lock().unwrap().is_empty(),
        "a failed probe must not launch a process"
    );
}

/// Platforms without a workspace/sandbox implementation:
/// creating a session with `search_text` rejects workspace opening rather than
/// failing with `CommandUnavailable`.
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
#[tokio::test]
async fn search_creation_without_a_backend_keeps_the_session_open() {
    use tars_governance::PermissionMode;
    let directory = tempfile::tempdir().unwrap();
    let chosen = search_definition(directory.path());
    let assembled = assemble(
        &chosen,
        "id".into(),
        Context::default(),
        crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16)),
        PermissionMode::Ask,
        None,
        false,
    );
    assert!(matches!(
        assembled,
        Err(super::provider::AssemblyError::Workspace(error))
            if matches!(&*error, tars_tools::workspace::WorkspaceError::UnsupportedPlatform)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn the_host_hands_resolved_external_tools_to_the_search_runtime() {
    use crate::application::{PreparedCreate, SessionHost};
    use tars_config::{Config, ConfigSource};
    use tars_tools::external_tools::ExternalTools;
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let rg = directory.path().join("fixture-rg");
    std::fs::write(
        &rg,
        "#!/bin/sh\nprintf 'ripgrep 15.2.0 (test fixture)\\n'\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&rg, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let config_path = directory.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = 1\n[external_tools]\nrg = \"{}\"\n", rg.display()),
    )
    .unwrap();
    let config = Config::load(ConfigSource::File(config_path)).unwrap();
    let tools = ExternalTools::resolve(&config);
    assert!(tools.rg().is_ready(), "{:?}", tools.rg());
    let host = SessionHost::new(None).with_external_tools(tools);
    let chosen = search_definition(&workspace);
    let session = host
        .create(PreparedCreate::transient(chosen, Context::default()))
        .await
        .expect("the host must create a session with a bound search runtime");
    let shared = session.workspace_tools().expect("workspace tools");
    assert!(
        shared.search().is_some(),
        "selecting search_text must bind the search runtime"
    );
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let runtime = shared.search().unwrap();
        let params = tars_tools::parameters::SearchParams {
            path: ".".into(),
            query: "needle".into(),
            max_matches: None,
            regex: None,
            ignore_case: None,
            glob: None,
            context_lines: None,
            include_ignored: None,
        };
        runtime
            .check(&params, shared.limits())
            .expect("the resolved external-tool path must reach the search runtime");
    }
    host.close(
        &session.target(),
        crate::application::ClosePolicy::DiscardLocal,
    )
    .await
    .unwrap();
}

#[test]
fn store_credential_assembly_enforces_isolation_permissions_and_zero_secret_echo() {
    use super::provider::CredentialUnavailableReason;
    use crate::application::WorkOutcome;
    use tars_config::CredentialsStore;

    let dir = tempfile::tempdir().unwrap();
    let mut def = definition();
    def.credential = CredentialRef::Store("work".into());

    // 1. Disabled (`credentials_path: None`, e.g. --no-config) fails closed even if env var exists.
    let err = match assemble(
        &def,
        "id".into(),
        Context::default(),
        crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16)),
        tars_governance::PermissionMode::Ask,
        None,
        true,
    ) {
        Ok(_) => panic!("store credential without path must fail closed"),
        Err(err) => err,
    };
    assert!(matches!(
        &err,
        AssemblyError::CredentialUnavailable(CredentialUnavailableReason::StoreDisabled { name })
            if name == "work"
    ));
    let outcome = WorkOutcome::from_assembly_error(&err);
    assert!(outcome.summary.contains("API key"));
    assert!(
        outcome
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("tars auth set work") && h.contains("--api-key-env"))
    );

    // 2. Missing credentials.toml fails closed with StoreMissing.
    let creds_path = dir.path().join("credentials.toml");
    let err = match assemble(
        &def,
        "id".into(),
        Context::default(),
        crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
            .with_credentials_path(Some(creds_path.clone())),
        tars_governance::PermissionMode::Ask,
        None,
        true,
    ) {
        Ok(_) => panic!("missing credentials file must fail"),
        Err(err) => err,
    };
    assert!(matches!(
        &err,
        AssemblyError::CredentialUnavailable(CredentialUnavailableReason::StoreMissing { name })
            if name == "work"
    ));

    // 3. Valid 0600 credentials.toml with another key -> StoreMissing for "work".
    let secret = "sk-store-secret-do-not-leak-98765";
    CredentialsStore::set(&creds_path, "other", secret).unwrap();
    let err = match assemble(
        &def,
        "id".into(),
        Context::default(),
        crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
            .with_credentials_path(Some(creds_path.clone())),
        tars_governance::PermissionMode::Ask,
        None,
        true,
    ) {
        Ok(_) => panic!("missing key in store must fail"),
        Err(err) => err,
    };
    assert!(matches!(
        &err,
        AssemblyError::CredentialUnavailable(CredentialUnavailableReason::StoreMissing { name })
            if name == "work"
    ));

    // 4. Valid 0600 credentials.toml with "work" -> succeeds!
    CredentialsStore::set(&creds_path, "work", secret).unwrap();
    assert!(
        assemble(
            &def,
            "id".into(),
            Context::default(),
            crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
                .with_credentials_path(Some(creds_path.clone())),
            tars_governance::PermissionMode::Ask,
            None,
            true,
        )
        .is_ok()
    );

    // 5. Corrupt TOML containing secret -> StoreInvalid, zero secret echo.
    let corrupt_path = dir.path().join("corrupt.toml");
    std::fs::write(
        &corrupt_path,
        format!("version = 1\n[credentials.work]\napi_key = \"{secret}\"\nbad_toml = ["),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&corrupt_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let err = match assemble(
        &def,
        "id".into(),
        Context::default(),
        crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
            .with_credentials_path(Some(corrupt_path)),
        tars_governance::PermissionMode::Ask,
        None,
        true,
    ) {
        Ok(_) => panic!("corrupt credentials.toml must fail"),
        Err(err) => err,
    };
    assert!(matches!(
        &err,
        AssemblyError::CredentialUnavailable(CredentialUnavailableReason::StoreInvalid { .. })
    ));
    let outcome = WorkOutcome::from_assembly_error(&err);
    assert!(!err.to_string().contains(secret));
    assert!(!format!("{err:?}").contains(secret));
    assert!(!outcome.summary.contains(secret));
    assert!(!outcome.detail.as_deref().unwrap_or("").contains(secret));

    // 6. Unix 0644 permissions and symlink fail closed with zero secret echo.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        std::fs::set_permissions(&creds_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = match assemble(
            &def,
            "id".into(),
            Context::default(),
            crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
                .with_credentials_path(Some(creds_path.clone())),
            tars_governance::PermissionMode::Ask,
            None,
            true,
        ) {
            Ok(_) => panic!("0644 credentials.toml must fail closed"),
            Err(err) => err,
        };
        assert!(matches!(
            &err,
            AssemblyError::CredentialUnavailable(
                CredentialUnavailableReason::StoreInsecurePermissions { .. }
            )
        ));
        let outcome = WorkOutcome::from_assembly_error(&err);
        assert!(
            outcome
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("chmod 600"))
        );
        assert!(!err.to_string().contains(secret));
        assert!(!format!("{err:?}").contains(secret));

        std::fs::set_permissions(&creds_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link_path = dir.path().join("link.toml");
        symlink(&creds_path, &link_path).unwrap();
        let err = match assemble(
            &def,
            "id".into(),
            Context::default(),
            crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
                .with_credentials_path(Some(link_path)),
            tars_governance::PermissionMode::Ask,
            None,
            true,
        ) {
            Ok(_) => panic!("symlink credentials.toml must fail closed"),
            Err(err) => err,
        };
        assert!(matches!(
            &err,
            AssemblyError::CredentialUnavailable(CredentialUnavailableReason::StoreInvalid { .. })
        ));
        assert!(!err.to_string().contains(secret));
        assert!(!format!("{err:?}").contains(secret));
    }
}

#[cfg(unix)]
#[test]
fn shared_sandbox_is_reused_by_command_and_search_runtimes() {
    use tars_kernel::definition::{CommandSettings, WorkspaceTool};
    use tars_sandbox::test_support::RecordingBackend;
    use tars_sandbox::{BackendId, BackendReport, Capability, LazySandbox, Sandbox};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let report = BackendReport::new(
        BackendId::RECORDING,
        Capability::Full,
        Capability::Full,
        Capability::Full,
        Capability::Full,
        Capability::Full,
    );
    let sandbox =
        Arc::new(Sandbox::open_with(Box::new(RecordingBackend::available(report))).unwrap());
    let shared = LazySandbox::from_result(Ok(sandbox.clone()));

    let mut def = definition();
    def.workspace_root = Some(root);
    def.tools = vec![WorkspaceTool::RunCommand, WorkspaceTool::SearchText];
    def.command = Some(CommandSettings::default());

    let bound = super::workspace_binding::bind_workspace_tools(
        &def,
        def.effective_command_settings(),
        tars_tools::ToolResources::new(16),
        None,
        None,
        Some(shared.clone()),
        None,
        None,
        "agent-1",
        true,
        None,
        None,
    )
    .unwrap();

    let bound_sandbox = bound.lazy_sandbox.expect("shared lazy sandbox surfaced");
    assert!(bound_sandbox.is_probed());
    assert!(Arc::ptr_eq(bound_sandbox.get_or_probe().unwrap(), &sandbox));
    let cmd_sandbox = bound
        .workspace_tools
        .as_ref()
        .and_then(|wt| wt.command_runtime())
        .expect("command runtime bound")
        .shared_sandbox();
    assert!(Arc::ptr_eq(cmd_sandbox.get_or_probe().unwrap(), &sandbox));
    let search_sandbox = bound
        .search_runtime
        .as_ref()
        .expect("search runtime bound")
        .shared_sandbox();
    assert!(Arc::ptr_eq(
        search_sandbox.get_or_probe().unwrap(),
        &sandbox
    ));
}

#[tokio::test]
async fn assembly_exposes_client_web_search_and_forwards_extra_tools() {
    use causa::kernel::{
        BlockContent, BlockMeta, ContextBlock, ModelItem, ModelResponse, ModelStopReason, Role,
        current_tools,
    };
    use tars_tools::{WebSearchBackend, WebSearchError, WebSearchSource};

    struct CapturingGateway {
        seen_tools: std::sync::Mutex<Vec<(Vec<String>, Vec<serde_json::Value>)>>,
    }
    #[async_trait]
    impl ModelGateway for CapturingGateway {
        async fn invoke(
            &self,
            request: &ModelRequest,
            _control: &CallControl,
        ) -> Result<ModelOutput, ModelInvokeError> {
            let fn_names = current_tools(&request.frame.blocks)
                .into_iter()
                .map(|t| t.name.clone())
                .collect();
            let extra_tools = request.generation.extra_tools.clone();
            self.seen_tools
                .lock()
                .unwrap()
                .push((fn_names, extra_tools));
            Ok(ModelOutput::new(
                ModelResponse {
                    items: vec![ModelItem::text("ok")],
                },
                ModelStopReason::EndTurn,
            ))
        }
    }
    struct StubSearchBackend;
    #[async_trait]
    impl WebSearchBackend for StubSearchBackend {
        async fn search(
            &self,
            _query: &str,
            _max_results: usize,
            _cancel: tokio_util::sync::CancellationToken,
        ) -> Result<Vec<WebSearchSource>, WebSearchError> {
            Ok(Vec::new())
        }
    }

    // 1. DeepSeek / Chat session without native search binds client `web_search`.
    let gw_client = Arc::new(CapturingGateway {
        seen_tools: Default::default(),
    });
    let mut def = definition();
    def.provider = Provider::OpenAiChat;
    def.max_model_rounds = Some(2);
    def.max_tool_calls = Some(2);
    let assembled = assemble(
        &def,
        "01900000-0000-7000-8000-000000000010".into(),
        Context::default(),
        crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
            .with_test_gateway(gw_client.clone())
            .with_test_web_search_backend(Arc::new(StubSearchBackend)),
        tars_governance::PermissionMode::Ask,
        None,
        true,
    )
    .unwrap();
    let handle = assembled.engine.handle();
    let req = SubmitRequest {
        request_key: "01900000-0000-7000-8000-000000000011".into(),
        blocks: vec![ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "hi"),
            BlockMeta::default(),
        )],
    };
    let receipt = handle.submit(req).unwrap();
    let _ = handle
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    {
        let seen = gw_client.seen_tools.lock().unwrap();
        assert!(seen[0].0.iter().any(|n| n == "web_search"));
        assert!(seen[0].1.is_empty());
    }

    // 2. Native search session suppresses client `web_search` and sends `extra_tools`.
    let gw_native = Arc::new(CapturingGateway {
        seen_tools: Default::default(),
    });
    let mut native_def = definition();
    native_def.provider = Provider::OpenAiResponses;
    native_def.max_model_rounds = Some(2);
    native_def.max_tool_calls = Some(2);
    native_def.extra_tools = vec![serde_json::json!({ "type": "web_search" })];
    let assembled_native = assemble(
        &native_def,
        "01900000-0000-7000-8000-000000000012".into(),
        Context::default(),
        crate::assembly::SessionResources::new(tars_tools::ToolResources::new(16))
            .with_test_gateway(gw_native.clone())
            .with_test_web_search_backend(Arc::new(StubSearchBackend)),
        tars_governance::PermissionMode::Ask,
        None,
        true,
    )
    .unwrap();
    let handle2 = assembled_native.engine.handle();
    let req2 = SubmitRequest {
        request_key: "01900000-0000-7000-8000-000000000013".into(),
        blocks: vec![ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "hi"),
            BlockMeta::default(),
        )],
    };
    let receipt2 = handle2.submit(req2).unwrap();
    let _ = handle2
        .wait(&receipt2.work, Duration::from_secs(5))
        .await
        .unwrap();
    let seen_native = gw_native.seen_tools.lock().unwrap();
    assert!(!seen_native[0].0.iter().any(|n| n == "web_search"));
    assert_eq!(
        seen_native[0].1,
        vec![serde_json::json!({ "type": "web_search" })]
    );
}
