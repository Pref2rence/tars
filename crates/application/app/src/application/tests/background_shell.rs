use super::support::*;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::application::BackgroundShellStatus;
use crate::application::{ClosePolicy, PreparedCreate, SessionHost};
use causa::kernel::{
    CallControl, ModelGateway, ModelInvokeError, ModelInvokeErrorKind, ModelItem, ModelOutput,
    ModelRequest, ModelResponse, ModelStopReason, ToolCallDraft, ToolResultStatus, current_tools,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use serde_json::json;
use std::collections::VecDeque;
use std::path::PathBuf;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_execution::events::{EventSourceKind, SessionEvent, render_task_notifications};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_governance::ApprovalDecision;
use tars_governance::PermissionMode;
use tars_kernel::definition::WorkspaceTool;
use tars_sandbox::Sandbox;
use tokio_util::sync::CancellationToken;

struct Step {
    entered: Option<Arc<Notify>>,
    release: Option<Arc<Notify>>,
    tool_calls: Vec<ToolCallDraft>,
    text: Option<String>,
}

impl Step {
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    fn tool(name: &str, args: serde_json::Value) -> Self {
        Self {
            entered: None,
            release: None,
            tool_calls: vec![ToolCallDraft::new(name, args)],
            text: None,
        }
    }

    fn text(text: &str) -> Self {
        Self {
            entered: None,
            release: None,
            tool_calls: Vec::new(),
            text: Some(text.to_owned()),
        }
    }
}

struct SequenceGateway {
    steps: Mutex<VecDeque<Step>>,
    requests: Arc<Mutex<Vec<Vec<String>>>>,
    tool_results: Arc<Mutex<Vec<(String, ToolResultStatus, serde_json::Value)>>>,
}

impl SequenceGateway {
    fn new(steps: Vec<Step>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into()),
            requests: Arc::new(Mutex::new(Vec::new())),
            tool_results: Arc::new(Mutex::new(Vec::new())),
        })
    }
}

#[async_trait::async_trait]
impl ModelGateway for SequenceGateway {
    async fn invoke(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        let names: Vec<String> = current_tools(&request.frame.blocks)
            .into_iter()
            .map(|t| t.name)
            .collect();
        self.requests.lock().unwrap().push(names);

        let mut call_names = std::collections::HashMap::new();
        let mut results = Vec::new();
        for block in &request.frame.blocks {
            match block.content() {
                BlockContent::ToolCall(call) => {
                    call_names.insert(block.id(), call.tool_name.clone());
                }
                BlockContent::ToolResult(result) => {
                    let name = call_names
                        .get(&result.call_block_id)
                        .cloned()
                        .unwrap_or_default();
                    results.push((name, result.status.clone(), result.output.content.clone()));
                }
                _ => {}
            }
        }
        *self.tool_results.lock().unwrap() = results;

        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Step::text("done"));
        if let Some(entered) = &step.entered {
            entered.notify_one();
        }
        if let Some(release) = &step.release {
            tokio::select! {
                _ = release.notified() => {}
                _ = control.cancellation_token().cancelled() => {
                    return Err(ModelInvokeError::new(
                        ModelInvokeErrorKind::Cancelled,
                        "cancelled",
                    ));
                }
            }
        }
        if !step.tool_calls.is_empty() {
            return Ok(ModelOutput::new(
                ModelResponse {
                    items: step
                        .tool_calls
                        .into_iter()
                        .map(ModelItem::tool_call)
                        .collect(),
                },
                ModelStopReason::ToolUse,
            ));
        }
        Ok(ModelOutput::new(
            ModelResponse {
                items: vec![ModelItem::text(step.text.unwrap_or_else(|| "done".into()))],
            },
            ModelStopReason::EndTurn,
        ))
    }
}

fn command_definition(
    workspace_root: Option<PathBuf>,
    tools: Vec<WorkspaceTool>,
) -> SessionDefinition {
    let mut def = definition();
    def.workspace_root = workspace_root;
    def.tools = tools;
    def.max_model_rounds = Some(16);
    def.max_tool_calls = Some(32);
    def.permission_mode = Some(PermissionMode::WorkspaceAccess);
    def
}

#[tokio::test]
async fn run_user_shell_fails_closed_when_workspace_root_missing() {
    let host = SessionHost::new(None);
    host.set_test_gateway(Some(SequenceGateway::new(vec![])));
    let def = command_definition(None, Vec::new());
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();

    let err = session
        .run_user_shell("echo should-not-run".into(), None, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, ApplicationError::CommandUnavailable(_)),
        "{err:?}"
    );
    assert!(err.to_string().contains("workspace_root"), "{err}");

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test]
async fn run_user_shell_fails_closed_when_sandbox_probe_fails() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let backend = tars_sandbox::test_support::RecordingBackend::unavailable();
    let launches = backend.calls();
    let unavail = Sandbox::open_with(Box::new(backend)).unwrap_err();

    let host = SessionHost::new(None);
    host.set_test_gateway(Some(SequenceGateway::new(vec![])));
    host.set_test_command_sandbox(Some(Err(unavail)));
    let def = command_definition(Some(root), Vec::new());
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();

    let err = session
        .run_user_shell("echo never".into(), None, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, ApplicationError::CommandUnavailable(_)),
        "{err:?}"
    );
    assert!(
        launches.lock().unwrap().is_empty(),
        "failed sandbox probe must never start a process"
    );

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test]
async fn sessions_without_run_command_do_not_bind_read_command_output_or_stop_command() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let gateway = SequenceGateway::new(vec![Step::text("ok")]);
    let host = SessionHost::new(None);
    host.set_test_gateway(Some(gateway.clone()));

    let mut def = command_definition(Some(root), vec![WorkspaceTool::ReadFile]);
    def.prelude.agents_enabled = false;
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();
    let receipt = session.submit(request("turn-1")).unwrap();
    let obs = session
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(matches!(obs.state, WorkState::Finished(ref r) if matches!(&**r, WorkResult::Run(_))));

    {
        let reqs = gateway.requests.lock().unwrap();
        assert_eq!(reqs[0], vec!["read_file".to_owned()]);
    }

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wait_for_pid_file(path: &std::path::Path) -> i32 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(pid) = raw.trim().parse::<i32>()
        {
            return pid;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pid file {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[cfg(target_os = "macos")]
fn is_process_alive(pid: i32) -> bool {
    let Some(pid) = rustix::process::Pid::from_raw(pid) else {
        return false;
    };
    !matches!(
        rustix::process::test_kill_process(pid),
        Err(rustix::io::Errno::SRCH)
    )
}

/// On macOS Seatbelt, the child shares the host PID namespace so `test_kill_process`
/// probes it directly. On Linux Bubblewrap `--unshare-pid`, `$$` inside the sandbox is
/// namespace-local (e.g. `2`), so verify liveliness via workspace heartbeat file growth.
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn assert_child_alive(pid: i32, heartbeat: &std::path::Path) {
    #[cfg(target_os = "macos")]
    assert!(is_process_alive(pid), "expected process {pid} to be alive");
    #[cfg(not(target_os = "macos"))]
    let _ = pid;

    let initial = std::fs::metadata(heartbeat).map(|m| m.len()).unwrap_or(0);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let now_len = std::fs::metadata(heartbeat).map(|m| m.len()).unwrap_or(0);
        if now_len > initial {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for background child heartbeat {} to grow beyond {initial}",
            heartbeat.display()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wait_child_dead(desc: &str, pid: i32, heartbeat: &std::path::Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = heartbeat;
        wait_until(desc, || !is_process_alive(pid)).await;
    }
    #[cfg(target_os = "linux")]
    {
        let _ = pid;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut last = std::fs::metadata(heartbeat).map(|m| m.len()).unwrap_or(0);
        let mut quiet_ticks = 0usize;
        while quiet_ticks < 9 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{desc}: background child continued writing heartbeat after termination (len={last})"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
            let now = std::fs::metadata(heartbeat).map(|m| m.len()).unwrap_or(0);
            if now == last {
                quiet_ticks += 1;
            } else {
                last = now;
                quiet_ticks = 0;
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn wait_until(desc: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for condition: {desc}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn run_command_background_does_not_starve_gate_reads_output_stops_and_notifies() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let pid_path = root.join("bg.pid");
    let hb_path = root.join("bg.hb");
    let bg_cmd = format!(
        "echo $$ > '{}'; echo hello-bg-1; echo hello-bg-2 >&2; while :; do printf x >> '{}'; sleep 0.01; done",
        pid_path.display(),
        hb_path.display()
    );

    let gateway = SequenceGateway::new(vec![
        Step::tool(
            "run_command",
            json!({ "command": bg_cmd, "background": true }),
        ),
        Step::tool("run_command", json!({ "command": "echo fg-ok" })),
        Step::text("both started"),
    ]);

    let host = SessionHost::new(None);
    host.set_test_gateway(Some(gateway.clone()));
    let def = command_definition(Some(root.clone()), vec![WorkspaceTool::RunCommand]);
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();
    let mut bus_rx = session.subscribe_events();

    let receipt = session.submit(request("turn-bg")).unwrap();
    let obs = session
        .wait(&receipt.work, Duration::from_secs(10))
        .await
        .unwrap();
    assert!(
        matches!(obs.state, WorkState::Finished(ref r) if matches!(&**r, WorkResult::Run(_))),
        "{:?}",
        obs.state
    );
    session.wait_settled().await.unwrap();

    // Offered tools include run_command, read_command_output, stop_command.
    {
        let reqs = gateway.requests.lock().unwrap();
        assert!(reqs[0].contains(&"run_command".to_owned()));
        assert!(reqs[0].contains(&"read_command_output".to_owned()));
        assert!(reqs[0].contains(&"stop_command".to_owned()));
    }

    // Foreground command ran without starving on CommandRuntime.gate!
    let results = gateway.tool_results.lock().unwrap().clone();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].0, "run_command");
    assert_eq!(results[0].1, ToolResultStatus::Succeeded);
    assert_eq!(results[0].2["status"], "running");
    let cmd_id = results[0].2["command_id"].as_str().unwrap().to_owned();
    assert_eq!(results[1].0, "run_command");
    assert_eq!(results[1].1, ToolResultStatus::Succeeded);
    assert!(results[1].2["output"].as_str().unwrap().contains("fg-ok"));

    // Daemon shell counts in active_background_tasks() but NOT active_finite_background_tasks()!
    assert_eq!(session.active_finite_background_tasks(), 0);
    assert_eq!(session.active_background_tasks(), 1);
    let pid = wait_for_pid_file(&pid_path).await;
    assert_child_alive(pid, &hb_path).await;

    // Wait for initial output to hit the capture buffer, then read via read_command_output & stop via stop_command.
    wait_until("background output captured", || {
        session
            .list_background_shells()
            .unwrap()
            .first()
            .is_some_and(|info| info.bytes_captured >= 20)
    })
    .await;

    let gateway2 = SequenceGateway::new(vec![
        Step::tool("read_command_output", json!({ "command_id": cmd_id })),
        Step::tool("stop_command", json!({ "command_id": cmd_id })),
        Step::text("stopped"),
    ]);
    host.set_test_gateway(Some(gateway2.clone()));

    // Verify ReadCommandOutput + StopCommand work even if session switches to ReadOnly,
    // while new run_command(background: true) is rejected under ReadOnly!
    session
        .set_permission_mode(PermissionMode::ReadOnly)
        .unwrap();
    let gw_ro = SequenceGateway::new(vec![
        Step::tool(
            "run_command",
            json!({ "command": "echo blocked", "background": true }),
        ),
        Step::tool("read_command_output", json!({})),
        Step::tool("read_command_output", json!({ "command_id": cmd_id })),
        Step::tool("stop_command", json!({ "command_id": cmd_id })),
        Step::text("done-ro"),
    ]);
    // Re-open or submit directly on the open session? Note gateway was bound at assembly,
    // so let's verify ReadOnly via tool execution on a ReadOnly-opened session or permission mode!
    // Wait: `SequenceGateway` is bound per-session at assembly, so let's check our first gateway's
    // tools via a dedicated ReadOnly test below, and here stop via `stop_background_shell`!
    drop(gw_ro);
    drop(gateway2);

    let stopped = session.stop_background_shell(&cmd_id).await.unwrap();
    assert_eq!(stopped.status, BackgroundShellStatus::Killed);
    assert_eq!(session.active_background_tasks(), 0);
    wait_child_dead("pid dead after stop_background_shell", pid, &hb_path).await;

    // Verify BackgroundTaskChanged + InboxEventChanged were published on SessionBus,
    // and that the Coordinator's entry inbox received a rendered BackgroundCommand notification.
    let mut saw_bg_running = false;
    let mut saw_bg_cancelled = false;
    while let Ok(ev) = bus_rx.try_recv() {
        if let SessionEvent::BackgroundTaskChanged {
            task_id, status, ..
        } = &*ev
            && task_id == &cmd_id
        {
            match status {
                tars_execution::events::OperationStatus::Running => saw_bg_running = true,
                tars_execution::events::OperationStatus::Cancelled => saw_bg_cancelled = true,
                _ => {}
            }
        }
    }
    assert!(saw_bg_running);
    assert!(saw_bg_cancelled);

    let coord = session.entry.coordinator.get().unwrap();
    let drained = coord.entry_inbox().drain_notification().unwrap();
    assert!(
        drained.contains("source=\"background_command\""),
        "{drained}"
    );
    assert!(
        drained.contains(&format!("command_id=\"{cmd_id}\"")),
        "{drained}"
    );
    assert!(drained.contains("status=\"killed\""), "{drained}");

    // Also verify render_task_notifications handles BackgroundCommand directly.
    let raw = render_task_notifications(
        &[tars_execution::events::InboxEvent {
            event_id: 1,
            session_id: "s".into(),
            target_agent_id: "main".into(),
            priority: tars_execution::events::EventPriority::Normal,
            source_kind: EventSourceKind::BackgroundCommand,
            source_id: cmd_id.clone(),
            coalesce_key: None,
            wake_policy: tars_execution::events::WakePolicy::DeliverOnNextTurn,
            payload_json: serde_json::to_string(
                &tars_execution::events::BackgroundCommandNotificationPayload {
                    command_id: cmd_id.clone(),
                    command: "echo hi".into(),
                    status: "exited".into(),
                    exit_code: Some(0),
                    summary_text: "hi".into(),
                    total_bytes: 2,
                    truncated: false,
                },
            )
            .unwrap(),
            state: tars_execution::events::EventDeliveryState::Pending,
            claimed_op_id: None,
            created_at_ms: 1,
            delivered_at_ms: None,
        }],
        1024,
    );
    assert!(raw.contains("exit_code=\"0\""), "{raw}");

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn read_only_mode_rejects_background_run_command_while_read_and_stop_work() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let pid_path = root.join("ro.pid");
    let hb_path = root.join("ro.hb");
    let bg_cmd = format!(
        "echo $$ > '{}'; echo ro-output; while :; do printf x >> '{}'; sleep 0.01; done",
        pid_path.display(),
        hb_path.display()
    );

    let started_bg = Arc::new(Notify::new());
    let release_after_switch = Arc::new(Notify::new());

    let gateway = SequenceGateway::new(vec![
        Step::tool(
            "run_command",
            json!({ "command": bg_cmd, "background": true }),
        ),
        Step {
            entered: Some(started_bg.clone()),
            release: Some(release_after_switch.clone()),
            tool_calls: vec![
                ToolCallDraft::new(
                    "run_command",
                    json!({ "command": "echo should-reject", "background": true }),
                ),
                ToolCallDraft::new("read_command_output", json!({ "command_id": "cmd-1" })),
                ToolCallDraft::new("stop_command", json!({ "command_id": "cmd-1" })),
            ],
            text: None,
        },
        Step::text("finished"),
    ]);

    let host = SessionHost::new(None);
    host.set_test_gateway(Some(gateway.clone()));
    let def = command_definition(Some(root), vec![WorkspaceTool::RunCommand]);
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();

    let receipt = session.submit(request("turn-ro")).unwrap();
    started_bg.notified().await;
    let pid = wait_for_pid_file(&pid_path).await;
    wait_until("output captured before read_only", || {
        session
            .list_background_shells()
            .unwrap()
            .first()
            .is_some_and(|i| i.bytes_captured >= 9)
    })
    .await;

    // Switch live permission mode to ReadOnly before the second round's tool calls!
    session
        .set_permission_mode(PermissionMode::ReadOnly)
        .unwrap();
    release_after_switch.notify_one();

    let obs = session
        .wait(&receipt.work, Duration::from_secs(10))
        .await
        .unwrap();
    assert!(matches!(obs.state, WorkState::Finished(ref r) if matches!(&**r, WorkResult::Run(_))));

    let results = gateway.tool_results.lock().unwrap().clone();
    assert_eq!(results.len(), 4);
    assert_eq!(results[0].0, "run_command");
    assert_eq!(results[0].1, ToolResultStatus::Succeeded);
    // 2nd run_command(background: true) was rejected under ReadOnly:
    assert_eq!(results[1].0, "run_command");
    assert_eq!(results[1].1, ToolResultStatus::Rejected);
    // read_command_output & stop_command both succeeded under ReadOnly:
    assert_eq!(results[2].0, "read_command_output");
    assert_eq!(results[2].1, ToolResultStatus::Succeeded);
    assert!(
        results[2].2["output"]
            .as_str()
            .unwrap()
            .contains("ro-output")
    );
    assert_eq!(results[3].0, "stop_command");
    assert_eq!(results[3].1, ToolResultStatus::Succeeded);
    assert_eq!(results[3].2["status"], "killed");

    wait_child_dead("pid dead after stop_command", pid, &hb_path).await;

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn ask_mode_prompts_for_background_run_command() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let gateway = SequenceGateway::new(vec![
        Step::tool(
            "run_command",
            json!({ "command": "echo asked-bg", "background": true }),
        ),
        Step::text("done"),
    ]);

    let host = SessionHost::new(None);
    host.set_test_gateway(Some(gateway.clone()));
    let mut def = command_definition(Some(root), vec![WorkspaceTool::RunCommand]);
    def.permission_mode = Some(PermissionMode::Ask);
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();
    let mut approvals = session.connect_approvals();

    let receipt = session.submit(request("turn-ask")).unwrap();
    let req = approvals
        .recv()
        .await
        .expect("approval request for background run_command");
    let _ = req.reply.send(ApprovalDecision::Deny {
        reason: Some("no bg".into()),
    });

    let obs = session
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(matches!(obs.state, WorkState::Finished(ref r) if matches!(&**r, WorkResult::Run(_))));
    let results = gateway.tool_results.lock().unwrap().clone();
    assert_eq!(results[0].1, ToolResultStatus::Rejected);
    assert!(session.list_background_shells().unwrap().is_empty());

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn ctrl_b_handoff_frees_gate_and_session_close_terminates_process_tree() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let pid_path = root.join("ctrlb.pid");
    let hb_path = root.join("ctrlb.hb");
    let fg_cmd = format!(
        "echo $$ > '{}'; echo before-ctrl-b; while :; do printf x >> '{}'; sleep 0.01; done",
        pid_path.display(),
        hb_path.display()
    );

    let gateway = SequenceGateway::new(vec![
        Step::tool("run_command", json!({ "command": fg_cmd })),
        Step::tool("run_command", json!({ "command": "echo gate-free" })),
        Step::text("done"),
    ]);

    let host = SessionHost::new(None);
    host.set_test_gateway(Some(gateway.clone()));
    let def = command_definition(Some(root), vec![WorkspaceTool::RunCommand]);
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();

    // No foreground command running yet -> returns Ok(None).
    assert_eq!(session.background_active_command().unwrap(), None);

    let receipt = session.submit(request("turn-ctrl-b")).unwrap();
    let pid = wait_for_pid_file(&pid_path).await;
    assert_child_alive(pid, &hb_path).await;

    // Trigger Ctrl-B handoff mid-flight!
    let bg_id = session
        .background_active_command()
        .unwrap()
        .expect("active foreground command should be backgrounded");
    assert_eq!(session.active_background_tasks(), 1);
    assert_eq!(session.active_finite_background_tasks(), 0);

    let obs = session
        .wait(&receipt.work, Duration::from_secs(10))
        .await
        .unwrap();
    assert!(matches!(obs.state, WorkState::Finished(ref r) if matches!(&**r, WorkResult::Run(_))));

    let results = gateway.tool_results.lock().unwrap().clone();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].1, ToolResultStatus::Succeeded);
    assert_eq!(results[0].2["status"], "backgrounded");
    assert_eq!(results[0].2["command_id"], bg_id);
    assert_eq!(results[1].1, ToolResultStatus::Succeeded);
    assert!(
        results[1].2["output"]
            .as_str()
            .unwrap()
            .contains("gate-free")
    );
    assert_child_alive(pid, &hb_path).await;

    // Closing the session must terminate and await the daemon background process tree!
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
    wait_child_dead(
        "session close must leave zero lingering child processes",
        pid,
        &hb_path,
    )
    .await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn run_user_shell_works_without_run_command_tool_and_supports_cancel_and_ctrl_b() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let host = SessionHost::new(None);
    host.set_test_gateway(Some(SequenceGateway::new(vec![])));

    // Session intentionally omits RunCommand from definition.tools.
    let def = command_definition(Some(root.clone()), Vec::new());
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();

    // 1. Simple synchronous user shell command succeeds inside sandbox.
    let ok_res = session
        .run_user_shell("echo user-ok".into(), Some(5), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(ok_res.exit_code, Some(0));
    assert!(ok_res.sandboxed);
    assert!(ok_res.output.contains("user-ok"));
    assert!(!ok_res.cancelled);
    assert!(ok_res.background_command_id.is_none());

    // 2. Cooperative cancellation kills process group cleanly.
    let cancel_pid_path = root.join("user-cancel.pid");
    let cancel_hb_path = root.join("user-cancel.hb");
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    let s_clone = session.clone();
    let cancel_cmd = format!(
        "echo $$ > '{}'; while :; do printf x >> '{}'; sleep 0.01; done",
        cancel_pid_path.display(),
        cancel_hb_path.display()
    );
    let task =
        tokio::spawn(async move { s_clone.run_user_shell(cancel_cmd, None, cancel_clone).await });
    let cancel_pid = wait_for_pid_file(&cancel_pid_path).await;
    assert_child_alive(cancel_pid, &cancel_hb_path).await;
    cancel.cancel();
    let cancel_res = task.await.unwrap().unwrap();
    assert!(cancel_res.cancelled);
    wait_child_dead("cancelled user shell dead", cancel_pid, &cancel_hb_path).await;

    // 3. Ctrl-B handoff moves user shell to background and stop_background_shell stops it.
    let bg_pid_path = root.join("user-bg.pid");
    let bg_hb_path = root.join("user-bg.hb");
    let s_clone = session.clone();
    let bg_cmd = format!(
        "echo $$ > '{}'; echo user-bg-out; while :; do printf x >> '{}'; sleep 0.01; done",
        bg_pid_path.display(),
        bg_hb_path.display()
    );
    let bg_task = tokio::spawn(async move {
        s_clone
            .run_user_shell(bg_cmd, None, CancellationToken::new())
            .await
    });
    let bg_pid = wait_for_pid_file(&bg_pid_path).await;
    let bg_id = session
        .background_active_command()
        .unwrap()
        .expect("user shell should hand off on Ctrl-B");
    let bg_res = bg_task.await.unwrap().unwrap();
    assert_eq!(
        bg_res.background_command_id.as_deref(),
        Some(bg_id.as_str())
    );
    assert_child_alive(bg_pid, &bg_hb_path).await;
    assert_eq!(session.active_background_tasks(), 1);
    assert_eq!(session.list_background_shells().unwrap().len(), 1);

    let stopped = session.stop_background_shell(&bg_id).await.unwrap();
    assert_eq!(stopped.status, BackgroundShellStatus::Killed);
    wait_child_dead("user bg dead after stop", bg_pid, &bg_hb_path).await;

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}
