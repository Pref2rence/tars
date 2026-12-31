use crate::code_execution::host::{
    BuiltinBindings, ReadOnlySubcallProvider, SandboxToolDescriptor, SubcallError, SubcallHost,
};
use crate::code_execution::sandbox::{bound_output_payload, run_quickjs_blocking};
use crate::code_execution::tool::RunCodeTool;
use async_trait::async_trait;
use causa::kernel::{
    BlockId, CallControl, InvocationId, RoundId, Tool, ToolBatch, ToolCallContext, ToolCallPayload,
    ToolResultStatus, TurnId,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tars_execution::session::ToolReporter;
use tars_kernel::definition::{CodeExecutionSettings, WorkspaceTool, WorkspaceToolLimits};
use tars_kernel::ids::WorkRef;
use tars_tools::{ManagedTool, ToolResources, WorkspaceTools};
use tokio_util::sync::CancellationToken;

fn test_reporter(calls: &[ToolCallContext]) -> ToolReporter {
    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let reporter = ToolReporter::new(
        WorkRef {
            conversation_id: "ptc-test".into(),
            turn_id: turn_id.clone(),
        },
        tokio::sync::broadcast::channel(128).0,
    );
    if !calls.is_empty() {
        reporter.batch_ready(
            &InvocationId {
                turn_id,
                round_id: RoundId(0),
            },
            &ToolBatch::new(calls.to_vec()).unwrap(),
        );
    }
    reporter
}

fn make_call(name: &str, arguments: Value) -> ToolCallContext {
    ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new(name, arguments),
    )
}

struct DummyReadOnlyProvider {
    delay: Duration,
}

#[async_trait]
impl ReadOnlySubcallProvider for DummyReadOnlyProvider {
    async fn list_tools(&self) -> Vec<SandboxToolDescriptor> {
        vec![SandboxToolDescriptor {
            name: "dummy_read".into(),
            description: "dummy read".into(),
            parameters: json!({"type":"object"}),
            source: "mcp".into(),
        }]
    }

    async fn describe_tool(&self, name: &str) -> Option<SandboxToolDescriptor> {
        (name == "dummy_read").then(|| SandboxToolDescriptor {
            name: "dummy_read".into(),
            description: "dummy read".into(),
            parameters: json!({"type":"object"}),
            source: "mcp".into(),
        })
    }

    async fn call_tool(
        &self,
        _name: &str,
        arguments: Value,
        _control: &CallControl,
    ) -> Result<Value, SubcallError> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        Ok(json!({ "echo": arguments }))
    }
}

#[test]
fn prepare_validates_code_parameter_and_rejects_unknown_fields() {
    let bindings = BuiltinBindings::from_session(&[WorkspaceTool::ReadFile], false);
    let host = SubcallHost::new(CodeExecutionSettings::default(), bindings, None, None);
    let reporter = test_reporter(&[]);
    let tool = RunCodeTool::new(host, CodeExecutionSettings::default(), reporter);

    assert_eq!(
        tool.classify(&json!({ "code": "return 1;" })).class,
        tars_kernel::policy::ToolPermissionClass::KnownReadOnly
    );

    let rt = tokio::runtime::Runtime::new().unwrap();
    let ctrl = CallControl::new(CancellationToken::new(), None);
    let mut batch = tars_tools::BatchPrepareState::new();

    for bad_args in [
        json!({}),
        json!({ "code": "" }),
        json!({ "code": "   \n\t " }),
        json!({ "code": 123 }),
        json!({ "code": "return 1;", "extra": true }),
        json!({ "code": "a\0b" }),
        json!({ "code": "x".repeat(64 * 1024 + 1) }),
    ] {
        let call = make_call("run_code", bad_args);
        let res = rt.block_on(tool.prepare(&call, &mut batch, &ctrl));
        assert!(res.is_err());
    }

    let ok_call = make_call("run_code", json!({ "code": "return 42;" }));
    assert!(
        rt.block_on(tool.prepare(&ok_call, &mut batch, &ctrl))
            .is_ok()
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptc04_search_text_subcall_reuses_sandboxed_search_runtime() {
    use tars_sandbox::test_support::RecordingBackend;
    use tars_sandbox::{BackendId, BackendReport, Capability, Limitation, Sandbox};
    use tars_tools::SearchRuntime;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("alpha.rs"), "pub fn needle_fn() {}\n").unwrap();

    let rg = dir.path().join("fake-rg");
    std::fs::write(&rg, "#!/bin/sh\nexit 0\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&rg, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let backend = RecordingBackend::available(BackendReport::new(
        BackendId::RECORDING,
        Capability::Full,
        Capability::Full,
        Capability::Full,
        Capability::Full,
        Capability::Partial(Limitation::ProcessGroupEscape),
    ));
    let launches = backend.calls();
    let sandbox = Sandbox::open_with(Box::new(backend)).unwrap();
    let ws = tars_tools::Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let search_rt =
        SearchRuntime::bind_with_parts(ws.clone(), dir.path(), Ok(rg), Ok(sandbox)).unwrap();
    let wt = WorkspaceTools::with_search(
        ws,
        WorkspaceToolLimits::default(),
        Default::default(),
        ToolResources::new(8),
        Some(search_rt),
    );
    let host = SubcallHost::new(
        CodeExecutionSettings::default(),
        BuiltinBindings::from_session(&[WorkspaceTool::SearchText], false),
        Some(wt),
        None,
    );
    let call = make_call(
        "run_code",
        json!({
            "code": r#"
let escaped = false;
try {
    await tools.search_text({ path: "../outside", query: "needle_fn" });
} catch (e) {
    escaped = true;
}
const res = await tools.search_text({ path: ".", query: "needle_fn" });
return { escaped, complete: res.complete, isArray: Array.isArray(res.matches) };
"#
        }),
    );
    let reporter = test_reporter(std::slice::from_ref(&call));
    let tool = RunCodeTool::new(host, CodeExecutionSettings::default(), reporter.clone());
    let payload = tool
        .execute(
            &call,
            &CallControl::new(CancellationToken::new(), None),
            None,
        )
        .await;
    reporter.drain().await;
    assert_eq!(
        payload.status,
        ToolResultStatus::Succeeded,
        "{:?}",
        payload.output.content
    );
    let parsed: Value =
        serde_json::from_str(payload.output.content["output"].as_str().unwrap()).unwrap();
    assert_eq!(parsed["escaped"], true);
    assert_eq!(parsed["complete"], true);
    assert_eq!(parsed["isArray"], true);
    assert_eq!(launches.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptc06_promise_all_concurrency_enforces_max_concurrency() {
    let settings = CodeExecutionSettings {
        max_concurrency: 2,
        ..CodeExecutionSettings::default()
    };
    let host = SubcallHost::new(settings, BuiltinBindings::default(), None, None)
        .with_extra_provider(Arc::new(DummyReadOnlyProvider {
            delay: Duration::from_millis(40),
        }));
    // Call 4 concurrent subcalls using a small helper exposed via extra_provider?
    // Wait: extra_provider isn't registered on globalThis unless bound or called directly;
    // let's also test real WorkspaceTools Promise.all below on Unix!
    let sess = host.new_run_session();
    let ctrl = CallControl::new(CancellationToken::new(), None);
    let futs = (0..4).map(|i| sess.call_tool("dummy_read", json!({ "i": i }), &ctrl));
    let results = futures_util::future::join_all(futs).await;
    assert!(results.iter().all(|r| r.is_ok()));
    let stats = sess.stats();
    assert_eq!(stats.subcalls, 4);
    assert_eq!(stats.max_in_flight, 2);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptc06_promise_all_real_workspace_concurrency_and_bounds() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "b\n").unwrap();
    std::fs::write(dir.path().join("c.txt"), "c\n").unwrap();

    let ws = tars_tools::Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let wt = WorkspaceTools::with_write_limits(
        ws,
        WorkspaceToolLimits {
            max_concurrent_operations: 4,
            ..Default::default()
        },
        Default::default(),
        ToolResources::new(4),
    );
    struct ReleaseGateOnDrop(Arc<tars_tools::TestGate>);
    impl Drop for ReleaseGateOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    let gate = tars_tools::TestGate::new(false);
    *wt.gate.lock().unwrap() = Some(gate.clone());
    let _release_guard = ReleaseGateOnDrop(gate.clone());

    let settings = CodeExecutionSettings {
        max_concurrency: 2,
        ..CodeExecutionSettings::default()
    };
    let host = SubcallHost::new(
        settings,
        BuiltinBindings::from_session(&[WorkspaceTool::ReadFile], false),
        Some(wt.clone()),
        None,
    );
    let call = make_call(
        "run_code",
        json!({
            "code": r#"
const [a, b, c] = await Promise.all([
    read_file("a.txt"),
    read_file("b.txt"),
    read_file("c.txt"),
]);
return [a.text.trim(), b.text.trim(), c.text.trim()].join(",");
"#
        }),
    );
    let reporter = test_reporter(std::slice::from_ref(&call));
    let tool = Arc::new(RunCodeTool::new(host, settings, reporter.clone()));
    let tool_clone = Arc::clone(&tool);
    let call_clone = call.clone();
    let exec_handle = tokio::spawn(async move {
        tool_clone
            .execute(
                &call_clone,
                &CallControl::new(CancellationToken::new(), None),
                None,
            )
            .await
    });

    // Wait for 2 concurrent read_file workers to hit the gate while the 3rd waits on max_concurrency=2.
    tokio::time::timeout(Duration::from_secs(2), async {
        while wt.metrics().active < 2 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("two concurrent read_file workers did not become active in time");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(wt.metrics().active, 2);
    gate.release();

    let payload = exec_handle.await.unwrap();
    reporter.drain().await;
    assert_eq!(payload.status, ToolResultStatus::Succeeded);
    assert_eq!(payload.output.content["output"], "a,b,c");
    assert_eq!(payload.output.content["stats"]["subcalls"], 3);
    assert_eq!(payload.output.content["stats"]["max_in_flight"], 2);
    assert_eq!(wt.metrics().peak_active, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptc06_timeout_oom_stack_subcall_limit_and_cancellation() {
    let settings = CodeExecutionSettings {
        timeout_secs: 1,
        memory_limit_bytes: 4 * 1024 * 1024,
        // Unoptimized Windows MSVC debug builds need >64 KiB for rquickjs async eval entry;
        // 256 KiB still trips immediately on infinite recursion (production default is 512 KiB).
        stack_limit_bytes: 256 * 1024,
        max_subcalls: 3,
        max_concurrency: 4,
        max_output_bytes: 1024,
    };
    let host = SubcallHost::new(
        settings,
        BuiltinBindings::from_session(&[WorkspaceTool::ReadFile], false),
        None,
        None,
    );

    // 1. Infinite loop interrupts within timeout_secs (1s) quickly.
    let t0 = Instant::now();
    let handle = tokio::runtime::Handle::current();
    let outcome_loop = tokio::task::spawn_blocking({
        let host = Arc::clone(&host);
        let handle = handle.clone();
        move || {
            run_quickjs_blocking(
                host,
                "while (true) {}".into(),
                settings,
                CallControl::new(CancellationToken::new(), None),
                handle,
            )
        }
    })
    .await
    .unwrap();
    assert!(!outcome_loop.ok);
    assert!(outcome_loop.timed_out);
    assert!(t0.elapsed() < Duration::from_secs(3));

    // 2. OOM (new Uint8Array exceeding 4 MiB).
    let outcome_oom = tokio::task::spawn_blocking({
        let host = Arc::clone(&host);
        let handle = handle.clone();
        move || {
            run_quickjs_blocking(
                host,
                "const b = new Uint8Array(16 * 1024 * 1024); return b.length;".into(),
                settings,
                CallControl::new(CancellationToken::new(), None),
                handle,
            )
        }
    })
    .await
    .unwrap();
    assert!(!outcome_oom.ok);
    assert!(
        outcome_oom
            .error
            .as_deref()
            .unwrap_or("")
            .to_lowercase()
            .contains("memory"),
        "expected memory error, got {:?}",
        outcome_oom.error
    );

    // 3. Stack overflow.
    let outcome_stack = tokio::task::spawn_blocking({
        let host = Arc::clone(&host);
        let handle = handle.clone();
        move || {
            run_quickjs_blocking(
                host,
                "function f(n) { return f(n + 1); } return f(0);".into(),
                settings,
                CallControl::new(CancellationToken::new(), None),
                handle,
            )
        }
    })
    .await
    .unwrap();
    assert!(!outcome_stack.ok);
    assert!(
        outcome_stack
            .error
            .as_deref()
            .unwrap_or("")
            .to_lowercase()
            .contains("stack"),
        "expected stack error, got {:?}",
        outcome_stack.error
    );

    // 4. Max output truncation at 1024 bytes.
    let outcome_trunc = tokio::task::spawn_blocking({
        let host = Arc::clone(&host);
        let handle = handle.clone();
        move || {
            run_quickjs_blocking(
                host,
                "return 'x'.repeat(5000);".into(),
                settings,
                CallControl::new(CancellationToken::new(), None),
                handle,
            )
        }
    })
    .await
    .unwrap();
    assert!(outcome_trunc.ok);
    assert!(outcome_trunc.truncated);
    assert!(outcome_trunc.output.len() < 1024);
    let _ = bound_output_payload(outcome_trunc.output, &outcome_trunc.stats, 1024);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptc06_max_subcalls_uncatchable_in_try_catch_and_call_control_cancel() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "alpha\n").unwrap();
    let ws = tars_tools::Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let wt = WorkspaceTools::with_write_limits(
        ws,
        WorkspaceToolLimits::default(),
        Default::default(),
        ToolResources::new(8),
    );
    let settings = CodeExecutionSettings {
        max_subcalls: 3,
        timeout_secs: 10,
        ..CodeExecutionSettings::default()
    };
    let host = SubcallHost::new(
        settings,
        BuiltinBindings::from_session(&[WorkspaceTool::ReadFile], false),
        Some(wt.clone()),
        None,
    );

    // 1. Exceeding max_subcalls inside try/catch must abort uncatchably even with trailing code.
    let js_try_catch = r#"
for (let i = 0; i < 6; i++) {
    try {
        await read_file("a.txt");
    } catch (e) {}
}
return "escaped";
"#;
    let handle = tokio::runtime::Handle::current();
    let outcome = tokio::task::spawn_blocking({
        let host = Arc::clone(&host);
        let handle = handle.clone();
        move || {
            run_quickjs_blocking(
                host,
                js_try_catch.into(),
                settings,
                CallControl::new(CancellationToken::new(), None),
                handle,
            )
        }
    })
    .await
    .unwrap();
    assert!(!outcome.ok);
    assert_eq!(outcome.stats.subcalls, 3);
    assert_eq!(wt.metrics().started, 3);
    assert!(
        outcome
            .error
            .as_deref()
            .unwrap_or("")
            .contains("subcall limit"),
        "got {:?}",
        outcome.error
    );

    // 2. CallControl cancellation stops in-flight / subsequent subcalls cleanly.
    struct ReleaseGateOnDrop(Arc<tars_tools::TestGate>);
    impl Drop for ReleaseGateOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }
    let gate = tars_tools::TestGate::new(false);
    *wt.gate.lock().unwrap() = Some(gate.clone());
    let _release_guard = ReleaseGateOnDrop(gate.clone());
    let token = CancellationToken::new();
    let call = make_call(
        "run_code",
        json!({
            "code": r#"
await read_file("a.txt");
await read_file("a.txt");
await read_file("a.txt");
return "done";
"#
        }),
    );
    let reporter = test_reporter(std::slice::from_ref(&call));
    let tool = Arc::new(RunCodeTool::new(host, settings, reporter.clone()));
    let tool_clone = Arc::clone(&tool);
    let call_clone = call.clone();
    let ctrl = CallControl::new(token.clone(), None);
    let exec = tokio::spawn(async move { tool_clone.execute(&call_clone, &ctrl, None).await });

    tokio::time::timeout(Duration::from_secs(2), gate.reached.notified())
        .await
        .expect("worker did not reach gate in time");
    token.cancel();
    gate.release();

    let payload = exec.await.unwrap();
    reporter.drain().await;
    assert_eq!(payload.status, ToolResultStatus::Cancelled);
    assert_eq!(
        wt.metrics().started,
        4,
        "only 1 additional call before cancel"
    );
}

#[test]
fn ptc06_interrupted_promise_produces_zero_rquickjs_stdout_noise() {
    const CHILD_ENV: &str = "TARS_PTC_STDOUT_PROBE";
    if std::env::var_os(CHILD_ENV).is_some() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let settings = CodeExecutionSettings {
            timeout_secs: 1,
            max_subcalls: 1,
            ..CodeExecutionSettings::default()
        };
        let host = SubcallHost::new(settings, BuiltinBindings::default(), None, None)
            .with_extra_provider(Arc::new(DummyReadOnlyProvider {
                delay: Duration::from_millis(50),
            }));
        let outcome = rt.block_on(async move {
            let handle = tokio::runtime::Handle::current();
            let token = CancellationToken::new();
            let cancel_clone = token.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                cancel_clone.cancel();
            });
            tokio::task::spawn_blocking(move || {
                run_quickjs_blocking(
                    host,
                    "while (true) {}".into(),
                    settings,
                    CallControl::new(token, None),
                    handle,
                )
            })
            .await
            .unwrap()
        });
        assert!(!outcome.ok);
        return;
    }

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("code_execution_tests::ptc06_interrupted_promise_produces_zero_rquickjs_stdout_noise")
        .arg("--nocapture")
        .env(CHILD_ENV, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "child failed: {:?}", output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("promise handle function returned error")
            && !stdout.contains("Exception generated by QuickJS"),
        "unexpected rquickjs stdout noise: {stdout}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptc09_tools_namespace_lists_describes_calls_and_enforces_readonly_filter() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "hello-ptc09\n").unwrap();
    let ws = tars_tools::Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let wt = WorkspaceTools::with_write_limits(
        ws,
        WorkspaceToolLimits::default(),
        Default::default(),
        ToolResources::new(4),
    );
    let settings = CodeExecutionSettings::default();
    let host = SubcallHost::new(
        settings,
        BuiltinBindings::from_session(&[WorkspaceTool::ReadFile], false),
        Some(wt),
        None,
    )
    .with_extra_provider(Arc::new(DummyReadOnlyProvider {
        delay: Duration::ZERO,
    }));

    let call = make_call(
        "run_code",
        json!({
            "code": r#"
const list = await tools.list();
const rfDesc = await tools.describe("read_file");
const dummyDesc = await tools.describe("dummy_read");
const rfRes = await tools.call("read_file", { path: "note.txt" });
const dummyRes = await tools.call("dummy_read", { k: "v" });

let rejectedWriteDesc = false;
try { await tools.describe("write_file"); } catch (e) { rejectedWriteDesc = true; }
let rejectedWriteCall = false;
try { await tools.call("write_file", { path: "x.txt", content: "bad" }); } catch (e) { rejectedWriteCall = true; }
let rejectedUnknownDesc = false;
try { await tools.describe("nonexistent"); } catch (e) { rejectedUnknownDesc = true; }

return {
    list,
    rfDescName: rfDesc.name,
    rfDescHasProps: Boolean(rfDesc.parameters && rfDesc.parameters.properties && rfDesc.parameters.properties.path),
    dummyDescSource: dummyDesc.source,
    rfText: rfRes.text.trim(),
    dummyEcho: dummyRes.echo.k,
    rejectedWriteDesc,
    rejectedWriteCall,
    rejectedUnknownDesc,
};
"#
        }),
    );
    let reporter = test_reporter(std::slice::from_ref(&call));
    let tool = RunCodeTool::new(host, settings, reporter.clone());
    let payload = tool
        .execute(
            &call,
            &CallControl::new(CancellationToken::new(), None),
            None,
        )
        .await;
    reporter.drain().await;
    assert_eq!(
        payload.status,
        ToolResultStatus::Succeeded,
        "{:?}",
        payload.output.content
    );
    assert_eq!(payload.output.content["stats"]["subcalls"], 2);
    assert_eq!(payload.output.content["stats"]["by_tool"]["read_file"], 1);
    assert_eq!(payload.output.content["stats"]["by_tool"]["dummy_read"], 1);

    let out: Value =
        serde_json::from_str(payload.output.content["output"].as_str().unwrap()).unwrap();
    let list = out["list"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["name"], "read_file");
    assert_eq!(list[0]["source"], "builtin");
    assert_eq!(list[1]["name"], "dummy_read");
    assert_eq!(list[1]["source"], "mcp");
    assert_eq!(out["rfDescName"], "read_file");
    assert_eq!(out["rfDescHasProps"], true);
    assert_eq!(out["dummyDescSource"], "mcp");
    assert_eq!(out["rfText"], "hello-ptc09");
    assert_eq!(out["dummyEcho"], "v");
    assert_eq!(out["rejectedWriteDesc"], true);
    assert_eq!(out["rejectedWriteCall"], true);
    assert_eq!(out["rejectedUnknownDesc"], true);
}

#[cfg(unix)]
#[tokio::test]
async fn ptc_find_files_works_when_bound_and_rejects_when_unbound() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
    std::fs::write(dir.path().join("README.md"), "# readme\n").unwrap();
    let ws = tars_tools::Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let wt = WorkspaceTools::with_write_limits(
        ws,
        WorkspaceToolLimits::default(),
        Default::default(),
        ToolResources::new(4),
    );
    let settings = CodeExecutionSettings::default();

    // 1. Bound `find_files`: 0-arg `find_files()`, object `find_files({ pattern })`,
    //    and `tools.call("find_files", ...)` all work.
    let host_bound = SubcallHost::new(
        settings,
        BuiltinBindings::from_session(&[WorkspaceTool::FindFiles], false),
        Some(wt.clone()),
        None,
    );
    let call = make_call(
        "run_code",
        json!({
            "code": r#"
const list = await tools.list();
const all = await find_files();
const rs = await find_files({ pattern: "*.rs" });
const viaCall = await tools.call("find_files", { path: "src", pattern: "*.rs" });
const pos = await find_files("src", "*.rs");
return {
    names: list.map(t => t.name),
    allFiles: all.files,
    rsFiles: rs.files,
    viaCallFiles: viaCall.files,
    posFiles: pos.files,
};
"#
        }),
    );
    let reporter = test_reporter(std::slice::from_ref(&call));
    let tool = RunCodeTool::new(host_bound, settings, reporter.clone());
    let payload = tool
        .execute(
            &call,
            &CallControl::new(CancellationToken::new(), None),
            None,
        )
        .await;
    reporter.drain().await;
    assert_eq!(
        payload.status,
        ToolResultStatus::Succeeded,
        "{:?}",
        payload.output.content
    );
    let out: Value =
        serde_json::from_str(payload.output.content["output"].as_str().unwrap()).unwrap();
    assert_eq!(out["names"], json!(["find_files"]));
    assert_eq!(out["allFiles"], json!(["README.md", "src/lib.rs"]));
    assert_eq!(out["rsFiles"], json!(["src/lib.rs"]));
    assert_eq!(out["viaCallFiles"], json!(["src/lib.rs"]));
    assert_eq!(out["posFiles"], json!(["src/lib.rs"]));

    // 2. Unbound `find_files` (only `read_file` bound): rejected inside `run_code`.
    let host_unbound = SubcallHost::new(
        settings,
        BuiltinBindings::from_session(&[WorkspaceTool::ReadFile], false),
        Some(wt),
        None,
    );
    let call_unbound = make_call(
        "run_code",
        json!({
            "code": r#"
const list = await tools.list();
let descRejected = false;
try { await tools.describe("find_files"); } catch (e) { descRejected = true; }
let callRejected = false;
try { await tools.call("find_files", {}); } catch (e) { callRejected = true; }
return { names: list.map(t => t.name), descRejected, callRejected };
"#
        }),
    );
    let reporter2 = test_reporter(std::slice::from_ref(&call_unbound));
    let tool2 = RunCodeTool::new(host_unbound, settings, reporter2.clone());
    let payload2 = tool2
        .execute(
            &call_unbound,
            &CallControl::new(CancellationToken::new(), None),
            None,
        )
        .await;
    reporter2.drain().await;
    assert_eq!(payload2.status, ToolResultStatus::Succeeded);
    let out2: Value =
        serde_json::from_str(payload2.output.content["output"].as_str().unwrap()).unwrap();
    assert_eq!(out2["names"], json!(["read_file"]));
    assert_eq!(out2["descRejected"], true);
    assert_eq!(out2["callRejected"], true);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptc10_subcall_read_file_bypasses_2000_line_and_64kib_llm_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let entries: Vec<String> = (0..2_600)
        .map(|i| format!("  {{\"id\": {i}, \"value\": \"item-{i:04}-payload\"}}"))
        .collect();
    let big_json = format!("[\n{}\n]\n", entries.join(",\n"));
    assert!(big_json.len() > 70 * 1024);
    assert!(big_json.lines().count() > 2_600);
    std::fs::write(dir.path().join("big.json"), &big_json).unwrap();

    let ws = tars_tools::Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let limits = WorkspaceToolLimits::default();
    let resources = ToolResources::new(8);
    let wt = WorkspaceTools::new(ws, limits, resources);
    let settings = CodeExecutionSettings::default();
    let host = SubcallHost::new(
        settings,
        BuiltinBindings::from_session(&[WorkspaceTool::ReadFile], false),
        Some(wt.clone()),
        None,
    );

    let call = make_call(
        "run_code",
        json!({
            "code": r#"
const desc = await tools.describe("read_file");
const res = await read_file({ path: "big.json" });
const parsed = JSON.parse(res.text);
const explicit = await read_file({ path: "big.json", max_lines: 2605 });
return {
  truncated: res.truncated,
  count: parsed.length,
  lastId: parsed[parsed.length - 1].id,
  explicitTruncated: explicit.truncated,
  hasMaxCap: desc.parameters.properties.max_lines.maximum !== undefined
};
"#
        }),
    );
    let reporter = test_reporter(std::slice::from_ref(&call));
    let tool = RunCodeTool::new(host, settings, reporter.clone());
    assert!(tool.definition().description.contains("no `fs`"));
    assert!(tool.definition().description.contains("run_command"));

    let payload = tool
        .execute(
            &call,
            &CallControl::new(CancellationToken::new(), None),
            None,
        )
        .await;
    reporter.drain().await;
    assert_eq!(
        payload.status,
        ToolResultStatus::Succeeded,
        "{:?}",
        payload.output.content
    );
    let out: Value =
        serde_json::from_str(payload.output.content["output"].as_str().unwrap()).unwrap();
    assert_eq!(out["truncated"], false);
    assert_eq!(out["count"], 2600);
    assert_eq!(out["lastId"], 2599);
    assert_eq!(out["explicitTruncated"], false);
    assert_eq!(out["hasMaxCap"], false);
}

#[tokio::test]
async fn rf02_run_code_subcall_rejects_workspace_image_reads() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut png = vec![0x42; 32];
    png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    std::fs::write(root.join("shot.png"), &png).unwrap();

    let ws = tars_tools::Workspace::open(&root).unwrap();
    let vault = Arc::new(tars_context::media::MediaVault::new());
    let wt = WorkspaceTools::new(ws, WorkspaceToolLimits::default(), ToolResources::new(8))
        .with_media_vault(Some(vault.clone()));
    let settings = CodeExecutionSettings::default();
    let host = SubcallHost::new(
        settings,
        BuiltinBindings::from_session(&[WorkspaceTool::ReadFile], false),
        Some(wt),
        None,
    );

    let call = make_call(
        "run_code",
        json!({
            "code": r#"
let errMsg = null;
try {
  await read_file({ path: "shot.png" });
} catch (err) {
  errMsg = String(err && err.message ? err.message : err);
}
return { errMsg };
"#
        }),
    );
    let reporter = test_reporter(std::slice::from_ref(&call));
    let tool = RunCodeTool::new(host, settings, reporter.clone());
    let payload = tool
        .execute(
            &call,
            &CallControl::new(CancellationToken::new(), None),
            None,
        )
        .await;
    reporter.drain().await;
    assert_eq!(payload.status, ToolResultStatus::Succeeded);
    let out: Value =
        serde_json::from_str(payload.output.content["output"].as_str().unwrap()).unwrap();
    let err_msg = out["errMsg"].as_str().unwrap();
    assert!(
        err_msg.contains("run_code") && err_msg.contains("read_file"),
        "{err_msg}"
    );
    assert!(vault.is_empty());
}
