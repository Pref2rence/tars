use super::execute::TestGate;
use super::{ToolResources, WorkspaceTools};
use crate::definition::{WorkspaceTool, WorkspaceToolLimits};
use crate::session::{ToolPhase, ToolReporter, WorkRef};
use crate::workspace::Workspace;
use causa::kernel::{
    BlockId, CallControl, InvocationId, RoundId, ToolBatch, ToolCallContext, ToolCallPayload,
    ToolResultStatus, TurnId,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn call(name: &str, arguments: Value) -> ToolCallContext {
    ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new(name, arguments),
    )
}
fn reporter(calls: &[ToolCallContext]) -> ToolReporter {
    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let reporter = ToolReporter::new(
        WorkRef {
            conversation_id: "test".into(),
            turn_id: turn_id.clone(),
        },
        tokio::sync::broadcast::channel(128).0,
    );
    let batch = ToolBatch::new(calls.to_vec()).unwrap();
    reporter.batch_ready(
        &InvocationId {
            turn_id,
            round_id: RoundId(0),
        },
        &batch,
    );
    reporter
}
fn tools(limits: WorkspaceToolLimits) -> (tempfile::TempDir, Arc<WorkspaceTools>) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    (
        dir,
        WorkspaceTools::new(workspace, limits, ToolResources::new(16)),
    )
}
fn control() -> CallControl {
    CallControl::new(CancellationToken::new(), None)
}
async fn invoke(
    shared: &Arc<WorkspaceTools>,
    kind: WorkspaceTool,
    arguments: Value,
) -> causa::kernel::ToolResultPayload {
    let call = call(kind.name(), arguments);
    let reporter = reporter(std::slice::from_ref(&call));
    let tool = shared
        .bind_for_test(&[kind], reporter.clone())
        .pop()
        .unwrap();
    let result = tool.execute(&call, &control(), None).await;
    reporter.drain().await;
    result
}

#[tokio::test]
async fn real_directory_and_read_report_paths_and_lines() {
    let (dir, shared) = tools(WorkspaceToolLimits::default());
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/data"),
        "first\n恢复: retry_save\nlast\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("empty"), "").unwrap();
    let listed = invoke(&shared, WorkspaceTool::ListDirectory, json!({"path":"."})).await;
    assert_eq!(listed.status, ToolResultStatus::Succeeded);
    assert_eq!(
        listed.output.content["entries"].as_array().unwrap().len(),
        2
    );
    let read = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path":"src/data","start_line":2,"max_lines":1}),
    )
    .await;
    assert_eq!(read.output.content["text"], "恢复: retry_save\n");
    assert_eq!(read.output.content["end_line"], 2);
    assert_eq!(read.output.content["limit_reason"], "max_lines");
    // `search_text` now runs sandboxed ripgrep; without a bound search runtime
    // it must fail closed instead of walking the workspace in-process. The real
    // search behavior is covered by `search_acceptance_tests`.
    let unconfigured = invoke(
        &shared,
        WorkspaceTool::SearchText,
        json!({"path":".","query":"retry_save"}),
    )
    .await;
    assert_eq!(unconfigured.status, ToolResultStatus::Rejected);
    let empty = invoke(&shared, WorkspaceTool::ReadFile, json!({"path":"empty"})).await;
    assert_eq!(empty.output.content["text"], "");
    assert_eq!(empty.output.content["end_line"], Value::Null);
    assert_eq!(shared.metrics().active, 0);
    assert_eq!(shared.metrics().started, shared.metrics().completed);
}

#[tokio::test]
async fn invalid_inputs_do_not_start_filesystem_jobs() {
    let (_dir, shared) = tools(WorkspaceToolLimits::default());
    for input in [
        json!({"path":"../escape"}),
        json!({"path":"/etc"}),
        json!({"path":".","extra":true}),
        json!({"path":1}),
        json!({"path":".","limit":0}),
        json!({"path":".","limit":201}),
        json!({"path":".","limit":null}),
        json!({"path":"x".repeat(4097)}),
    ] {
        assert_eq!(
            invoke(&shared, WorkspaceTool::ListDirectory, input)
                .await
                .status,
            ToolResultStatus::Rejected
        );
    }
    for input in [
        json!({"path":".","query":""}),
        json!({"path":".","query":"first\nsecond"}),
        json!({"path":".","query":"first\rsecond"}),
        json!({"path":".","query":"x".repeat(1025)}),
        json!({"path":".","query":"x","max_matches":201}),
    ] {
        assert_eq!(
            invoke(&shared, WorkspaceTool::SearchText, input)
                .await
                .status,
            ToolResultStatus::Rejected
        );
    }
    assert_eq!(shared.metrics().started, 0);
}

#[tokio::test]
async fn links_and_binary_files_are_not_readable() {
    let (dir, shared) = tools(WorkspaceToolLimits::default());
    std::fs::write(dir.path().join("data"), "safe").unwrap();
    std::os::unix::fs::symlink("/etc/passwd", dir.path().join("link")).unwrap();
    assert_eq!(
        invoke(&shared, WorkspaceTool::ReadFile, json!({"path":"link"}))
            .await
            .status,
        ToolResultStatus::Rejected
    );
    assert_eq!(
        invoke(&shared, WorkspaceTool::ReadFile, json!({"path":"missing"}))
            .await
            .status,
        ToolResultStatus::Failed
    );
    for bytes in [vec![0, 65], vec![255]] {
        std::fs::write(dir.path().join("binary"), bytes).unwrap();
        assert_eq!(
            invoke(&shared, WorkspaceTool::ReadFile, json!({"path":"binary"}))
                .await
                .status,
            ToolResultStatus::Failed
        );
    }
    assert!(dir.path().join("data").exists());
}

#[tokio::test]
async fn budgets_include_json_escaping_for_reads_and_listings() {
    let limits = WorkspaceToolLimits {
        max_output_bytes: 2048,
        max_file_scan_bytes: 64,
        max_search_scan_bytes: 80,
        max_directory_entries: 2,
        max_search_matches: 2,
        ..Default::default()
    };
    let (dir, shared) = tools(limits);
    for n in 0..5 {
        std::fs::write(dir.path().join(format!("f{n}")), "\"\t\\\n".repeat(1000)).unwrap();
    }
    let list = invoke(&shared, WorkspaceTool::ListDirectory, json!({"path":"."})).await;
    assert_eq!(list.output.content["entries"].as_array().unwrap().len(), 2);
    assert_eq!(list.output.content["truncated"], true);
    let read = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path":"f0","start_line":1000}),
    )
    .await;
    assert_eq!(read.output.content["scanned_bytes"], 64);
    assert_eq!(read.output.content["text"], "");
    assert_eq!(read.output.content["truncated"], true);
    let long = "\"".repeat(100_000);
    std::fs::write(dir.path().join("long"), long).unwrap();
    let read = invoke(&shared, WorkspaceTool::ReadFile, json!({"path":"long"})).await;
    assert!(serde_json::to_vec(&read).unwrap().len() <= 2048);
}

#[test]
fn json_escaped_len_matches_serde_json() {
    for code in 0_u32..=0x7f {
        let ch = char::from_u32(code).unwrap();
        let serialized = serde_json::to_vec(&ch.to_string()).unwrap();
        assert_eq!(
            super::operations::json_escaped_len(ch),
            serialized.len() - 2,
            "mismatch for ASCII/control code {code:#x}"
        );
    }
    for ch in ['é', '中', '🦀'] {
        let serialized = serde_json::to_vec(&ch.to_string()).unwrap();
        assert_eq!(
            super::operations::json_escaped_len(ch),
            serialized.len() - 2,
            "mismatch for UTF-8 char {ch:?}"
        );
    }
}

#[tokio::test]
async fn read_file_30kib_ascii_and_cjk_utf8_fit_default_64kib_budget() {
    let (dir, shared) = tools(WorkspaceToolLimits::default());
    assert_eq!(WorkspaceToolLimits::default().max_output_bytes, 65_536);

    // 30 KiB ASCII across 600 lines (well past the old ~10.7 KiB 6x-worst-case cutoff)
    let ascii: String = (1..=600)
        .map(|i| format!("line-{i:03}: {}\n", "a".repeat(41)))
        .collect();
    assert!(ascii.len() >= 30 * 1024);
    std::fs::write(dir.path().join("ascii.txt"), &ascii).unwrap();
    let res_ascii = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "ascii.txt", "max_lines": 2000}),
    )
    .await;
    assert_eq!(res_ascii.status, ToolResultStatus::Succeeded);
    assert_eq!(res_ascii.output.content["truncated"], false);
    assert_eq!(res_ascii.output.content["limit_reason"], json!(null));
    assert_eq!(res_ascii.output.content["end_line"], 600);
    assert_eq!(res_ascii.output.content["text"], ascii);
    assert!(serde_json::to_vec(&res_ascii).unwrap().len() <= 65_536);

    // 30 KiB Chinese UTF-8 across 600 lines (well past the old ~3.5 KiB 18-byte-per-CJK cutoff)
    let cjk: String = (1..=600)
        .map(|i| format!("第{i:03}行：{}\n", "中文测试内容".repeat(3)))
        .collect();
    assert!(cjk.len() >= 30 * 1024);
    std::fs::write(dir.path().join("cjk.txt"), &cjk).unwrap();
    let res_cjk = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "cjk.txt", "max_lines": 2000}),
    )
    .await;
    assert_eq!(res_cjk.status, ToolResultStatus::Succeeded);
    assert_eq!(res_cjk.output.content["truncated"], false);
    assert_eq!(res_cjk.output.content["limit_reason"], json!(null));
    assert_eq!(res_cjk.output.content["end_line"], 600);
    assert_eq!(res_cjk.output.content["text"], cjk);
    assert!(serde_json::to_vec(&res_cjk).unwrap().len() <= 65_536);
}

#[tokio::test]
async fn read_file_extreme_json_escaping_counterexamples_respect_budget() {
    let limits = WorkspaceToolLimits {
        max_output_bytes: 2048,
        ..Default::default()
    };
    let (dir, shared) = tools(limits);

    std::fs::write(dir.path().join("quotes.txt"), "\"".repeat(10_000)).unwrap();
    let quotes_res = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "quotes.txt"}),
    )
    .await;
    assert_eq!(quotes_res.status, ToolResultStatus::Succeeded);
    assert!(serde_json::to_vec(&quotes_res).unwrap().len() <= 2048);
    assert_eq!(quotes_res.output.content["truncated"], true);
    assert_eq!(quotes_res.output.content["limit_reason"], "output_bytes");
    assert!(
        !quotes_res.output.content["text"]
            .as_str()
            .unwrap()
            .is_empty()
    );

    std::fs::write(dir.path().join("ctrl.txt"), "\x01".repeat(10_000)).unwrap();
    let ctrl_res = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "ctrl.txt"}),
    )
    .await;
    assert_eq!(ctrl_res.status, ToolResultStatus::Succeeded);
    assert!(serde_json::to_vec(&ctrl_res).unwrap().len() <= 2048);
    assert_eq!(ctrl_res.output.content["truncated"], true);
    assert_eq!(ctrl_res.output.content["limit_reason"], "output_bytes");
    assert!(!ctrl_res.output.content["text"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn waiting_cancellation_and_deadline_never_start_operations() {
    let (_dir, shared) = tools(WorkspaceToolLimits {
        max_concurrent_operations: 1,
        ..Default::default()
    });
    let permit = shared.local.clone().acquire_owned().await.unwrap();
    let call = call("list_directory", json!({"path":"."}));
    let reporter = reporter(std::slice::from_ref(&call));
    let tool = shared
        .bind_for_test(&[WorkspaceTool::ListDirectory], reporter.clone())
        .pop()
        .unwrap();
    let cancellation = CancellationToken::new();
    let control = CallControl::new(cancellation.clone(), None);
    let task = tokio::spawn({
        let call = call.clone();
        let tool = tool.clone();
        async move { tool.execute(&call, &control, None).await }
    });
    tokio::task::yield_now().await;
    cancellation.cancel();
    assert_eq!(task.await.unwrap().status, ToolResultStatus::Cancelled);
    assert_eq!(shared.metrics().started, 0);
    let deadline = CallControl::new(CancellationToken::new(), Some(Instant::now()));
    assert_eq!(
        tool.execute(&call, &deadline, None).await.status,
        ToolResultStatus::TimedOut
    );
    assert_eq!(shared.metrics().started, 0);
    reporter.drain().await;
    drop(permit);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_future_retains_permits_until_actual_tracked_worker_cleanup() {
    let (dir, shared) = tools(WorkspaceToolLimits {
        max_concurrent_operations: 1,
        ..Default::default()
    });
    std::fs::write(dir.path().join("file"), "text").unwrap();
    let gate = TestGate::new(false);
    *shared.gate.lock().unwrap() = Some(gate.clone());
    let call = call("read_file", json!({"path":"file"}));
    let report = reporter(std::slice::from_ref(&call));
    let tool = shared
        .bind_for_test(&[WorkspaceTool::ReadFile], report.clone())
        .pop()
        .unwrap();
    let task = tokio::spawn(async move { tool.execute(&call, &control(), None).await });
    tokio::time::timeout(Duration::from_secs(3), gate.reached.notified())
        .await
        .unwrap();
    assert_eq!(report.snapshot().calls[0].phase, ToolPhase::Running);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(shared.metrics().active, 1);
    assert_eq!(shared.local.available_permits(), 0);
    let drain = tokio::spawn({
        let report = report.clone();
        async move { report.drain().await }
    });
    tokio::task::yield_now().await;
    assert!(!drain.is_finished());
    gate.release();
    tokio::time::timeout(Duration::from_secs(3), drain)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shared.metrics().active, 0);
    assert_eq!(shared.local.available_permits(), 1);
    assert_eq!(shared.metrics().scanned_bytes, 0);
    *shared.gate.lock().unwrap() = None;
    assert_eq!(
        invoke(&shared, WorkspaceTool::ReadFile, json!({"path":"file"}))
            .await
            .status,
        ToolResultStatus::Succeeded
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn returned_result_and_duplicate_declaration_identities_are_independent() {
    let (dir, shared) = tools(WorkspaceToolLimits::default());
    std::fs::write(dir.path().join("file"), "text").unwrap();
    let first = call("read_file", json!({"path":"file"}));
    let second = call("read_file", json!({"path":"file"}));
    let report = reporter(&[first.clone(), second.clone()]);
    let tool = shared
        .bind_for_test(&[WorkspaceTool::ReadFile], report.clone())
        .pop()
        .unwrap();
    let control = control();
    let (one, two) = tokio::join!(
        tool.execute(&first, &control, None),
        tool.execute(&second, &control, None)
    );
    assert_eq!(one.call_block_id, first.call_block_id);
    assert_eq!(two.call_block_id, second.call_block_id);
    assert_ne!(one.call_block_id, two.call_block_id);
    report.drain().await;
    assert_eq!(shared.metrics().started, 2);
    assert!(
        report
            .snapshot()
            .calls
            .iter()
            .all(|c| c.phase == ToolPhase::Returned)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_at_return_boundary_preserves_observed_success() {
    let (dir, shared) = tools(WorkspaceToolLimits::default());
    std::fs::write(dir.path().join("file"), "result already read").unwrap();
    let gate = TestGate::new(true);
    *shared.gate.lock().unwrap() = Some(gate.clone());
    let call = call("read_file", json!({"path":"file"}));
    let report = reporter(std::slice::from_ref(&call));
    let tool = shared
        .bind_for_test(&[WorkspaceTool::ReadFile], report.clone())
        .pop()
        .unwrap();
    let cancellation = CancellationToken::new();
    let control = CallControl::new(cancellation.clone(), None);
    let task = tokio::spawn(async move { tool.execute(&call, &control, None).await });
    tokio::time::timeout(Duration::from_secs(3), gate.reached.notified())
        .await
        .unwrap();
    assert_eq!(shared.metrics().scanned_bytes, 19);
    cancellation.cancel();
    gate.release();
    let output = task.await.unwrap();
    assert_eq!(output.status, ToolResultStatus::Succeeded);
    assert_eq!(output.output.content["text"], "result already read");
    report.drain().await;
    assert_eq!(shared.metrics().completed, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_host_slots_bound_actual_operations_across_instances() {
    let host = ToolResources::new(1);
    let (dir, _) = tools(WorkspaceToolLimits::default());
    let workspace = Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let first = WorkspaceTools::new(
        workspace.clone(),
        WorkspaceToolLimits::default(),
        host.clone(),
    );
    let second = WorkspaceTools::new(workspace, WorkspaceToolLimits::default(), host.clone());
    std::fs::write(dir.path().join("file"), "data").unwrap();
    let gate = TestGate::new(false);
    *first.gate.lock().unwrap() = Some(gate.clone());
    let call = call("read_file", json!({"path":"file"}));
    let report = reporter(std::slice::from_ref(&call));
    let tool = first
        .bind_for_test(&[WorkspaceTool::ReadFile], report.clone())
        .pop()
        .unwrap();
    let task = tokio::spawn({
        let call = call.clone();
        async move { tool.execute(&call, &control(), None).await }
    });
    tokio::time::timeout(Duration::from_secs(3), gate.reached.notified())
        .await
        .unwrap();
    let report_second = reporter(std::slice::from_ref(&call));
    let tool = second
        .bind_for_test(&[WorkspaceTool::ReadFile], report_second.clone())
        .pop()
        .unwrap();
    let cancellation = CancellationToken::new();
    let control = CallControl::new(cancellation.clone(), None);
    let waiting = tokio::spawn(async move { tool.execute(&call, &control, None).await });
    tokio::time::timeout(Duration::from_secs(3), async {
        while second.local.available_permits() == 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(report_second.snapshot().calls[0].phase, ToolPhase::Waiting);
    assert_eq!(first.metrics().active + second.metrics().active, 1);
    assert_eq!(host.slots.available_permits(), 0);
    cancellation.cancel();
    assert_eq!(waiting.await.unwrap().status, ToolResultStatus::Cancelled);
    assert_eq!(second.metrics().started, 0);
    gate.release();
    assert_eq!(task.await.unwrap().status, ToolResultStatus::Succeeded);
    report.drain().await;
    report_second.drain().await;
    assert_eq!(host.slots.available_permits(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "resource probe: run the test binary under /usr/bin/time -l"]
async fn resource_probe() {
    fn option(name: &str, fallback: usize, cap: usize) -> usize {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(fallback)
            .min(cap)
    }
    let files = option("TARS_TOOL_PROBE_FILES", 100, 2000);
    let bytes = option("TARS_TOOL_PROBE_BYTES", 8192, 4 * 1024 * 1024);
    let sessions = option("TARS_TOOL_PROBE_SESSIONS", 1, 32).max(1);
    let depth = option("TARS_TOOL_PROBE_DEPTH", 0, 40);
    let dense = option("TARS_TOOL_PROBE_DENSE", 0, 1) == 1;
    let dir = tempfile::tempdir().unwrap();
    let mut folder = dir.path().to_path_buf();
    for _ in 0..depth {
        folder = folder.join("d");
        std::fs::create_dir(&folder).unwrap();
    }
    let line = if dense {
        "needle\n"
    } else {
        "ordinary fixture text\n"
    };
    let mut data = line.repeat(bytes / line.len() + 1);
    data.truncate(bytes);
    for index in 0..files {
        std::fs::write(folder.join(format!("f{index}")), &data).unwrap();
    }
    drop(data);
    let host = ToolResources::new(16);
    let workspace = Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let first_file = folder
        .join("f0")
        .strip_prefix(dir.path())
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let start = Instant::now();
    let mut jobs = Vec::new();
    for _ in 0..sessions {
        let first_file = first_file.clone();
        let shared = WorkspaceTools::new(
            workspace.clone(),
            WorkspaceToolLimits::default(),
            host.clone(),
        );
        jobs.push(tokio::spawn(async move {
            let (listed, read) = tokio::join!(
                invoke(&shared, WorkspaceTool::ListDirectory, json!({"path":"."})),
                invoke(&shared, WorkspaceTool::ReadFile, json!({"path":first_file}))
            );
            (
                shared.metrics(),
                [
                    serde_json::to_vec(&listed).unwrap().len(),
                    serde_json::to_vec(&read).unwrap().len(),
                ],
                listed.output.content,
            )
        }));
    }
    for (index, job) in jobs.into_iter().enumerate() {
        let (metrics, size, content) = job.await.unwrap();
        println!(
            "probe_session={index} metrics={metrics:?} serialized_result_bytes={size:?} content_stats={}",
            json!({
                "entries": content["entries"].as_array().map(Vec::len),
                "truncated": content["truncated"],
                "reason": content["limit_reason"],
            })
        );
        assert_eq!(metrics.started, metrics.completed);
        assert_eq!(metrics.active, 0);
        assert!(metrics.peak_active <= 4);
        assert!(size.iter().all(|size| *size <= 64 * 1024));
    }
    println!(
        "probe files={files} file_bytes={bytes} depth={depth} dense={dense} sessions={sessions} elapsed_ms={}",
        start.elapsed().as_millis()
    );
    let host_metrics = host.counters.snapshot();
    println!("probe_host metrics={host_metrics:?}");
    assert!(host_metrics.peak_active <= 16);
    assert_eq!(host_metrics.active, 0);
}

#[tokio::test]
#[ignore = "compact actual tool observation sizing probe"]
async fn observation_probe() {
    use crate::session::{ProgressUpdate, ToolProgress, ToolProgressSnapshot, WorkProgress};
    let (dir, shared) = tools(WorkspaceToolLimits::default());
    std::fs::write(dir.path().join("file"), "actual file data\n").unwrap();
    // A long workspace path exercises the argument-summary bound without the
    // search tool, whose observation now belongs to the sandboxed runtime.
    let long_name = "p".repeat(200);
    std::fs::write(dir.path().join(&long_name), "actual file data\n").unwrap();
    let declarations = [
        (WorkspaceTool::ListDirectory, json!({"path":"."})),
        (WorkspaceTool::ReadFile, json!({"path":"file"})),
        (WorkspaceTool::ReadFile, json!({"path": long_name})),
    ];
    let mut total_events = 0;
    let mut max_event = 0;
    for (kind, args) in declarations {
        let call = call(kind.name(), args);
        let (sender, mut receiver) = tokio::sync::broadcast::channel(128);
        let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
        let work = WorkRef {
            conversation_id: "observation-probe".into(),
            turn_id: turn_id.clone(),
        };
        let report = ToolReporter::new(work, sender);
        report.batch_ready(
            &InvocationId {
                turn_id,
                round_id: RoundId(0),
            },
            &ToolBatch::new(vec![call.clone()]).unwrap(),
        );
        let tool = shared.bind_for_test(&[kind], report.clone()).pop().unwrap();
        let output = tool.execute(&call, &control(), None).await;
        report.drain().await;
        let snapshot = report.snapshot();
        let mut events = 0;
        while let Ok(event) = receiver.try_recv() {
            let mut strings = event.work.conversation_id.as_str().len()
                + event.work.turn_id.0.len()
                + event.invocation_id.turn_id.0.len();
            if let ProgressUpdate::Tool(item) = &event.update {
                strings += item.tool_name.len()
                    + item.arguments_summary.len()
                    + item.invocation_id.turn_id.0.len();
            }
            let estimate =
                std::mem::size_of::<WorkProgress>() + 2 * std::mem::size_of::<usize>() + strings;
            max_event = max_event.max(estimate);
            events += 1;
        }
        let snapshot_strings: usize = snapshot
            .calls
            .iter()
            .map(|row| {
                row.invocation_id.turn_id.0.len()
                    + row.tool_name.len()
                    + row.arguments_summary.len()
            })
            .sum();
        let snapshot_estimate = std::mem::size_of::<ToolProgressSnapshot>()
            + snapshot.calls.len() * std::mem::size_of::<ToolProgress>()
            + 2 * std::mem::size_of::<usize>()
            + snapshot_strings;
        println!(
            "observation tool={} events={events} snapshot_rows={} snapshot_struct_plus_payload_bytes={snapshot_estimate} result_bytes={} argument_summary_bytes={}",
            kind.name(),
            snapshot.calls.len(),
            serde_json::to_vec(&output).unwrap().len(),
            snapshot.calls[0].arguments_summary.len()
        );
        assert_eq!(output.status, ToolResultStatus::Succeeded);
        assert!(events <= 3);
        assert!(snapshot.calls[0].arguments_summary.len() <= 256);
        total_events += events;
    }
    println!(
        "observation total_events={total_events} max_event_struct_plus_payload_bytes={max_event} WorkProgress_size={} ToolProgress_size={} note=includes_Arc_header_and_string_lengths_excludes_allocator_and_spare_capacity",
        std::mem::size_of::<WorkProgress>(),
        std::mem::size_of::<ToolProgress>()
    );
    assert_eq!(shared.metrics().started, 3);
}

#[tokio::test]
async fn absolute_paths_inside_workspace_normalize_while_outside_and_escapes_fail() {
    let (dir, shared) = tools(WorkspaceToolLimits::default());
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(root.join(".git/config"), "[core]\n").unwrap();
    std::fs::write(root.join("sub/hello.txt"), "hello\n").unwrap();

    // Workspace root and nested file given as workspace-internal absolute paths work.
    let listed = invoke(
        &shared,
        WorkspaceTool::ListDirectory,
        json!({"path": root.to_string_lossy()}),
    )
    .await;
    assert_eq!(listed.status, ToolResultStatus::Succeeded);

    let abs_file = root.join("sub/hello.txt").to_string_lossy().into_owned();
    let read = invoke(&shared, WorkspaceTool::ReadFile, json!({"path": abs_file})).await;
    assert_eq!(read.status, ToolResultStatus::Succeeded);
    assert_eq!(read.output.content["text"], "hello\n");

    let found = invoke(
        &shared,
        WorkspaceTool::FindFiles,
        json!({"path": root.join("sub").to_string_lossy()}),
    )
    .await;
    assert_eq!(found.status, ToolResultStatus::Succeeded);

    // Command workdir accepts workspace-internal absolute path and normalizes to relative.
    let decoded_cmd = crate::tools::parameters::Params::decode(
        WorkspaceTool::RunCommand,
        &json!({
            "command": "true",
            "workdir": root.join("sub").to_string_lossy()
        }),
        shared.limits(),
        shared.write_limits(),
        shared.command_settings(),
        Some(&root),
    )
    .expect("workspace-internal workdir decodes cleanly");
    match decoded_cmd {
        crate::tools::parameters::Params::Command(cmd) => {
            assert_eq!(cmd.workdir.as_deref(), Some("sub"));
        }
        _ => unreachable!(),
    }

    // Outside workspace, sibling prefix collisions (`/root2`), parent traversal, VCS metadata, and symlink escapes fail.
    let mut sibling_prefix = root.to_string_lossy().into_owned();
    sibling_prefix.push_str("2/file.txt");
    for bad in [
        "/etc/passwd".to_owned(),
        sibling_prefix,
        format!("{}/../etc/passwd", root.display()),
    ] {
        let rejected = invoke(&shared, WorkspaceTool::ReadFile, json!({"path": bad})).await;
        assert_eq!(rejected.status, ToolResultStatus::Rejected);
    }

    let vcs_find = invoke(
        &shared,
        WorkspaceTool::FindFiles,
        json!({"path": root.join(".git").to_string_lossy()}),
    )
    .await;
    assert_eq!(vcs_find.status, ToolResultStatus::Rejected);

    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, "secret").unwrap();
        std::os::unix::fs::symlink(&outside_file, root.join("sub/escape.txt")).unwrap();
        let symlink_read = invoke(
            &shared,
            WorkspaceTool::ReadFile,
            json!({"path": root.join("sub/escape.txt").to_string_lossy()}),
        )
        .await;
        assert_eq!(symlink_read.status, ToolResultStatus::Rejected);
    }
}

#[tokio::test]
async fn rf01_rf02_read_file_supports_raster_images_and_isolates_observations_and_ranges() {
    use base64::Engine as _;
    use causa::providers::MediaResolver;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let workspace = Workspace::open(&root).unwrap();
    let vault = Arc::new(crate::media::MediaVault::new());
    let shared = WorkspaceTools::new(
        workspace,
        WorkspaceToolLimits::default(),
        ToolResources::new(16),
    )
    .with_media_vault(Some(vault.clone()));

    let mut png = vec![0x2a; 48];
    png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    let jpeg = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01,
    ];
    let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec();
    let webp = b"RIFF\x10\x00\x00\x00WEBPVP8 \x00\x00\x00\x00".to_vec();

    std::fs::create_dir_all(root.join("assets")).unwrap();
    std::fs::write(root.join("assets/shot.png"), &png).unwrap();
    // Renamed extension still matches JPEG via magic bytes.
    std::fs::write(root.join("assets/renamed.txt"), &jpeg).unwrap();
    std::fs::write(root.join("assets/anim.gif"), &gif).unwrap();
    std::fs::write(root.join("assets/photo.webp"), &webp).unwrap();
    // UTF-8 .svg and text file masquerading with `.png` extension stay UTF-8 text reads.
    std::fs::write(root.join("assets/icon.svg"), "<svg>ok</svg>\n").unwrap();
    std::fs::write(root.join("assets/fake.png"), "not really a png\n").unwrap();
    // Corrupt binary, empty file, and > 5 MiB oversized image fail closed.
    std::fs::write(root.join("assets/corrupt.png"), [0x00, 0xff, 0x00, 0x01]).unwrap();
    std::fs::write(root.join("assets/empty.png"), []).unwrap();
    let mut big_png = vec![0x11; crate::media::MAX_IMAGE_BYTES + 1];
    big_png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    std::fs::write(root.join("assets/too_big.png"), &big_png).unwrap();

    // 1. Supported raster images succeed with metadata JSON + MediaRef, accepting workspace-internal abs path & start_line=1.
    for (rel_or_abs, expected_mime, raw) in [
        (
            root.join("assets/shot.png").to_string_lossy().into_owned(),
            "image/png",
            png.as_slice(),
        ),
        (
            "assets/renamed.txt".to_owned(),
            "image/jpeg",
            jpeg.as_slice(),
        ),
        ("assets/anim.gif".to_owned(), "image/gif", gif.as_slice()),
        (
            "assets/photo.webp".to_owned(),
            "image/webp",
            webp.as_slice(),
        ),
    ] {
        let res = invoke(
            &shared,
            WorkspaceTool::ReadFile,
            json!({ "path": rel_or_abs, "start_line": 1, "max_lines": 50 }),
        )
        .await;
        assert_eq!(
            res.status,
            ToolResultStatus::Succeeded,
            "{:?}",
            res.output.content
        );
        assert_eq!(res.output.content["kind"], "image");
        assert_eq!(res.output.content["media_type"], expected_mime);
        assert_eq!(res.output.content["size_bytes"], raw.len());
        assert_eq!(res.output.content["truncated"], false);
        assert_eq!(res.media.len(), 1);
        let media_ref = &res.media[0];
        assert_eq!(media_ref.media_type, expected_mime);
        // Host absolute directory must not leak into MediaRef.name.
        assert!(!media_ref.name.as_deref().unwrap().contains('/'));
        let resolved = crate::media::MediaVaultResolver((*vault).clone())
            .resolve(media_ref)
            .expect("vault must resolve read image");
        let causa::providers::MediaSource::Inline { data_base64 } = resolved.source else {
            panic!("expected inline payload");
        };
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(data_base64)
                .unwrap(),
            raw
        );
    }
    assert_eq!(vault.len(), 4);

    // 2. Reading identical image again deduplicates by content hash.
    let reread = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "assets/renamed.txt"}),
    )
    .await;
    assert_eq!(reread.status, ToolResultStatus::Succeeded);
    assert_eq!(vault.len(), 4);

    // 3. `start_line > 1` is rejected on image files.
    let bad_range = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({ "path": "assets/shot.png", "start_line": 2 }),
    )
    .await;
    assert_eq!(bad_range.status, ToolResultStatus::Rejected);

    // 4. Image reads must NEVER populate text `observations` (edit_file / write_file remain blocked).
    assert!(shared.observations().lock().unwrap().is_empty());
    let edit_img = invoke(
        &shared,
        WorkspaceTool::EditFile,
        json!({
            "path": "assets/shot.png",
            "edits": [{ "old_text": "a", "new_text": "b" }]
        }),
    )
    .await;
    assert_eq!(edit_img.status, ToolResultStatus::Rejected);
    let overwrite_img = invoke(
        &shared,
        WorkspaceTool::WriteFile,
        json!({ "path": "assets/shot.png", "content": "replaced" }),
    )
    .await;
    assert_eq!(overwrite_img.status, ToolResultStatus::Rejected);

    // 5. UTF-8 SVG and spoofed `.png` text still read as text.
    let svg = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "assets/icon.svg"}),
    )
    .await;
    assert_eq!(svg.status, ToolResultStatus::Succeeded);
    assert!(svg.media.is_empty());
    assert_eq!(svg.output.content["text"], "<svg>ok</svg>\n");

    let fake_txt = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "assets/fake.png"}),
    )
    .await;
    assert_eq!(fake_txt.status, ToolResultStatus::Succeeded);
    assert!(fake_txt.media.is_empty());
    assert_eq!(fake_txt.output.content["text"], "not really a png\n");

    // 6. Corrupt binary and oversized PNG fail closed without inserting into vault.
    let corrupt = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "assets/corrupt.png"}),
    )
    .await;
    assert_eq!(corrupt.status, ToolResultStatus::Failed);
    let too_big = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "assets/too_big.png"}),
    )
    .await;
    assert_eq!(too_big.status, ToolResultStatus::Failed);
    assert_eq!(vault.len(), 4);

    // 7. Empty `.png` stays harmless text (0 bytes, empty text, no media).
    let empty_png = invoke(
        &shared,
        WorkspaceTool::ReadFile,
        json!({"path": "assets/empty.png"}),
    )
    .await;
    assert_eq!(empty_png.status, ToolResultStatus::Succeeded);
    assert!(empty_png.media.is_empty());

    // 8. Session media quota (64 MiB) rejection fails closed cleanly.
    let mut quota_img = vec![0u8; crate::media::MAX_IMAGE_BYTES];
    quota_img[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    for idx in 0..13usize {
        quota_img[8] = idx as u8;
        let name = format!("assets/q_{idx}.png");
        std::fs::write(root.join(&name), &quota_img).unwrap();
        let out = invoke(&shared, WorkspaceTool::ReadFile, json!({"path": name})).await;
        if idx < 12 {
            assert_eq!(out.status, ToolResultStatus::Succeeded, "idx={idx}");
        } else {
            assert_eq!(out.status, ToolResultStatus::Failed);
            assert!(
                out.output.content["error"]
                    .as_str()
                    .unwrap()
                    .contains("quota")
            );
        }
    }
}
