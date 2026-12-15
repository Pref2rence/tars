use super::support::*;
use tars_sandbox::{BackendId, SandboxStatus};

/// Display-only coverage: the unavailable status is injected at the fixture
/// seam, so this covers only the `ManagedSession` accessor and the display
/// value. Assembly propagation of a real probe failure is covered by
/// `a_failed_probe_binds_an_unavailable_session_and_rejects_every_call` below.
#[tokio::test]
async fn managed_session_reports_an_injected_unavailable_command_status() {
    let host = SessionHost::new(None);
    let runner = Arc::new(TurnRunner::new(
        Arc::new(Gateway {
            calls: Arc::new(AtomicUsize::new(0)),
            entered: None,
            release: None,
            panic: false,
        }),
        Arc::new(ToolExecutor::new(vec![], ToolExecutorOptions::default()).unwrap()),
    ));
    *host.inner.assemble.lock().unwrap() = Some(Arc::new(move |definition, id, context| {
        let runner = runner.clone();
        let options = definition.run_options();
        Ok(TurnEngine::new(
            id,
            context,
            move |_, _| {
                let runner = runner.clone();
                let options = options.clone();
                async move { Ok((runner, options)) }
            },
            definition.session_config(),
        ))
    }));

    let session = host
        .create(PreparedCreate::transient(definition(), Context::default()))
        .await
        .unwrap();
    session.entry.with_root_unit_mut(|unit| {
        unit.resources = Some(crate::assembly::AssembledAgentResources {
            command_status: Some(SandboxStatus::Unavailable(
                tars_sandbox::test_support::unavailable(
                    BackendId::UNAVAILABLE,
                    "no backend for this platform",
                ),
            )),
            ..Default::default()
        });
    });
    let status = session.command_status().expect("command status");
    assert!(!status.is_available());
    assert_eq!(status.to_string(), "no backend for this platform");
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

/// A failed probe bound through the real assembly path leaves the session open
/// with an unavailable command status, and every bound call is Rejected with
/// the probe reason before a process can start.
///
/// Unix-only: it binds a real workspace, and workspace tools have no
/// implementation on other platforms. The cross-platform failed-probe tool test
/// uses a recording workspace and lives in `tools::command_tool_tests`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_probe_binds_an_unavailable_session_and_rejects_every_call() {
    use causa::kernel::{
        BlockId, CallControl, InvocationId, RoundId, ToolBatch, ToolCallContext, ToolCallPayload,
        ToolResultStatus, TurnId,
    };
    use tars_kernel::definition::{CommandSettings, WorkspaceTool};
    use tokio_util::sync::CancellationToken;

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let backend = tars_sandbox::test_support::RecordingBackend::unavailable();
    let launches = backend.calls();
    let error = tars_sandbox::Sandbox::open_with(Box::new(backend)).unwrap_err();
    let host = SessionHost::new(None);
    host.set_test_command_sandbox(Some(Err(error)));

    let mut selected = definition();
    selected.credential = CredentialRef::Environment("PATH".into());
    selected.workspace_root = Some(workspace.clone());
    selected.tools = vec![WorkspaceTool::RunCommand];
    selected.command = Some(CommandSettings::default());
    let session = host
        .create(PreparedCreate::transient(selected, Context::default()))
        .await
        .expect("a failed probe binds the session with the tool disabled");

    let status = session
        .command_status()
        .expect("the bound command tool reports its probe result");
    assert!(!status.is_available(), "{status}");
    assert!(
        status.to_string().contains("sandbox is unavailable"),
        "{status}"
    );
    assert!(status.to_string().contains("probe failed"), "{status}");

    let calls: Vec<ToolCallContext> = ["first", "second"]
        .into_iter()
        .map(|name| {
            ToolCallContext::new(
                BlockId::new(uuid::Uuid::now_v7()),
                ToolCallPayload::new(
                    "run_command",
                    serde_json::json!({ "command": format!("printf ran > {name}.txt") }),
                ),
            )
        })
        .collect();
    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let report = tars_execution::session::ToolReporter::new(
        tars_execution::session::WorkRef {
            conversation_id: "command-status".into(),
            turn_id: turn_id.clone(),
        },
        tokio::sync::broadcast::channel(128).0,
    );
    report.batch_ready(
        &InvocationId {
            turn_id,
            round_id: RoundId(0),
        },
        &ToolBatch::new(calls.clone()).unwrap(),
    );
    let tools = session
        .workspace_tools()
        .expect("the bound command tool set");
    let tool = tools
        .bind_for_test(&[WorkspaceTool::RunCommand], report.clone())
        .pop()
        .unwrap();
    let control = CallControl::new(CancellationToken::new(), None);
    for invocation in &calls {
        let output = tool.execute(invocation, &control, None).await;
        assert_eq!(output.status, ToolResultStatus::Rejected);
        let reason = output.output.content["error"].as_str().unwrap_or_default();
        assert!(reason.contains("unavailable"), "{reason}");
        assert!(reason.contains("probe failed"), "{reason}");
    }
    assert!(
        launches.lock().unwrap().is_empty(),
        "a failed probe must not launch a process"
    );
    assert!(!workspace.join("first.txt").exists());
    assert!(!workspace.join("second.txt").exists());
    report.drain().await;
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_status_is_none_without_the_tool_and_reports_the_probe_with_it() {
    use tars_kernel::definition::WorkspaceTool;

    let host = SessionHost::new(None);
    let mut plain_def = definition();
    plain_def.credential = CredentialRef::Environment("PATH".into());
    let plain = host
        .create(PreparedCreate::transient(plain_def, Context::default()))
        .await
        .unwrap();
    assert!(plain.command_status().is_none());

    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let mut cmd_def = definition();
    cmd_def.credential = CredentialRef::Environment("PATH".into());
    cmd_def.workspace_root = Some(root);
    cmd_def.tools = vec![WorkspaceTool::RunCommand];
    let with_command = host
        .create(PreparedCreate::transient(cmd_def, Context::default()))
        .await
        .unwrap();
    let status = with_command
        .command_status()
        .expect("a command tool has a probed sandbox");
    assert!(status.is_available());
    let expected_prefix = if cfg!(target_os = "macos") {
        "seatbelt: "
    } else {
        "bwrap: "
    };
    assert!(
        status.to_string().starts_with(&format!(
            "{expected_prefix}file read full; file write full; network full;"
        )),
        "{status}"
    );
    assert!(
        status.brief().starts_with(expected_prefix),
        "{}",
        status.brief()
    );

    host.close(&plain.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
    host.close(&with_command.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
    assert!(with_command.command_status().is_none());
}
