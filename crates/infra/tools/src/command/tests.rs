//! Platform-specific integration tests for sandboxed `CommandRuntime` execution.

use super::*;
use crate::lifecycle::ExecutionGrant;
use causa::kernel::{CallControl, ToolResultStatus};
use std::time::{Duration, Instant};
use tars_kernel::definition::CommandSettings;
use tars_sandbox::test_support::policy_paths;
use tokio_util::sync::CancellationToken;

fn runtime() -> (tempfile::TempDir, Arc<CommandRuntime>) {
    let root = tempfile::tempdir().unwrap();
    let runtime = CommandRuntime::bind(root.path(), CommandSettings::default(), None).unwrap();
    (root, runtime)
}

fn params(command: &str, timeout_secs: Option<u64>) -> CommandParams {
    CommandParams {
        command: command.into(),
        workdir: None,
        timeout_secs,
        outside_sandbox: None,
        justification: None,
        background: None,
    }
}

fn control(timeout: Duration) -> CallControl {
    CallControl::new(CancellationToken::new(), Some(Instant::now() + timeout))
}

async fn run(
    runtime: &Arc<CommandRuntime>,
    params: CommandParams,
    timeout: Duration,
    max_output_bytes: usize,
) -> CommandExecution {
    let prepared = runtime.check(&params).unwrap();
    let outer = control(Duration::from_secs(20));
    let command_control = outer.with_timeout(timeout);
    let permit = runtime.acquire(&command_control).await.unwrap();
    runtime
        .run(
            &prepared,
            ExecutionGrant::default(),
            permit,
            &command_control,
            max_output_bytes,
            None,
        )
        .await
}

#[tokio::test]
async fn merges_streams_and_reports_exit() {
    let (_root, runtime) = runtime();
    let result = run(
        &runtime,
        params("printf out; printf err >&2; printf out2", None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(result.status, ToolResultStatus::Succeeded);
    let output = result.content["output"].as_str().unwrap();
    assert_eq!(output, "outerrout2");
    assert_eq!(result.content["exit_code"], 0);
    assert_eq!(result.content["truncated"], false);
}

#[tokio::test]
async fn keeps_head_and_tail_and_reports_omitted_bytes() {
    let (_root, runtime) = runtime();
    let script = "i=0; while [ $i -lt 12000 ]; do printf '0123456789'; i=$((i+1)); done";
    let result = run(
        &runtime,
        params(script, None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(result.status, ToolResultStatus::Succeeded);
    assert_eq!(result.content["truncated"], true);
    assert!(result.content["omitted_bytes"].as_u64().unwrap() > 0);
    let output = result.content["output"].as_str().unwrap();
    assert!(output.starts_with("0123456789"));
    assert!(output.ends_with("0123456789"));
    assert!(serde_json::to_vec(&result.content).unwrap().len() <= 64 * 1024);
}

#[tokio::test]
async fn escaped_output_fits_the_result_budget_without_losing_metadata() {
    let (_root, runtime) = runtime();
    let script = "i=0; while [ $i -lt 2000 ]; do printf '\\\"'; i=$((i+1)); done";
    let result = run(&runtime, params(script, None), Duration::from_secs(5), 1024).await;
    assert_eq!(result.status, ToolResultStatus::Succeeded);
    assert_eq!(result.content["exit_code"], 0);
    assert_eq!(result.content["truncated"], true);
    assert!(
        serde_json::to_vec(&result.content).unwrap().len() <= 1024,
        "serialized command result exceeds the bound"
    );
}

#[tokio::test]
async fn nonzero_exit_and_signal_are_still_succeeded() {
    let (_root, runtime) = runtime();
    let nonzero = run(
        &runtime,
        params("exit 7", None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(nonzero.status, ToolResultStatus::Succeeded);
    assert_eq!(nonzero.content["exit_code"], 7);

    let signal = run(
        &runtime,
        params("kill -TERM $$", None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(signal.status, ToolResultStatus::Succeeded);
    assert_eq!(signal.content["exit_code"], 143);
    if cfg!(target_os = "macos") {
        assert_eq!(signal.content["signal"], 15);
    } else if cfg!(target_os = "linux") {
        // Under Linux `bwrap --unshare-pid`, `bwrap` runs as PID 1 inside
        // the PID namespace, reaps the signalled inner shell (PID 2), and
        // exits normally with status `128 + signal`, so the host sees
        // `exit_code == 143` without a host-level `signal`.
        assert!(
            signal.content.get("signal").is_none(),
            "unexpected signal field: {:?}",
            signal.content
        );
    }
}

#[tokio::test]
async fn empty_non_utf8_and_control_output_is_normalized() {
    let (_root, runtime) = runtime();
    let empty = run(
        &runtime,
        params("true", None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(empty.content["output"], "(no output)");

    let weird = run(
        &runtime,
        params("printf '\\377\\001ok\\n'", None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    let output = weird.content["output"].as_str().unwrap();
    assert!(output.contains("ok"));
    assert!(!output.chars().any(|c| c == '\u{1}'));
    assert!(output.contains('\u{fffd}'));
}

#[tokio::test]
async fn timeout_marks_timed_out_and_stops_the_command() {
    let (_root, runtime) = runtime();
    let started = Instant::now();
    let result = run(
        &runtime,
        params("sleep 5", Some(1)),
        Duration::from_secs(1),
        64 * 1024,
    )
    .await;
    assert_eq!(result.status, ToolResultStatus::TimedOut);
    assert_eq!(result.content["may_have_partially_executed"], true);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn in_workspace_dot_tars_and_store_are_protected_in_policy() {
    // 1. Default workspace without in-workspace store protects `.tars`.
    let (root, default_rt) = runtime();
    let canonical_root = root.path().canonicalize().unwrap();
    let default_policy = default_rt.policy().unwrap();
    let [_, write_roots, ro_subpaths, protected_entries, _] = policy_paths(&default_policy);
    assert!(write_roots.contains(&canonical_root));
    assert!(ro_subpaths.contains(&canonical_root.join(".tars")));
    assert!(protected_entries.contains(&canonical_root.join(".tars")));

    // 2. Nested in-workspace store (`root/nested/data`) marks store read-only and locks ancestors.
    let root_nested = tempfile::tempdir().unwrap();
    let canonical_nested = root_nested.path().canonicalize().unwrap();
    let store_nested = canonical_nested.join("nested/data");
    std::fs::create_dir_all(&store_nested).unwrap();
    let nested_rt = CommandRuntime::bind(
        &canonical_nested,
        CommandSettings::default(),
        Some(store_nested.clone()),
    )
    .unwrap();
    let nested_policy = nested_rt.policy().unwrap();
    let [_, nested_writes, nested_ro, nested_protected, _] = policy_paths(&nested_policy);
    assert!(nested_writes.contains(&canonical_nested));
    assert!(nested_ro.contains(&store_nested));
    assert!(nested_protected.contains(&store_nested));
    assert!(nested_protected.contains(&canonical_nested.join("nested")));

    // 3. Store equal to workspace root omits workspace root from `write_roots`.
    let root_eq = tempfile::tempdir().unwrap();
    let canonical_eq = root_eq.path().canonicalize().unwrap();
    let eq_rt = CommandRuntime::bind(
        &canonical_eq,
        CommandSettings::default(),
        Some(canonical_eq.clone()),
    )
    .unwrap();
    let eq_policy = eq_rt.policy().unwrap();
    let [eq_reads, eq_writes, _, _, _] = policy_paths(&eq_policy);
    assert!(eq_reads.contains(&canonical_eq));
    assert!(!eq_writes.contains(&canonical_eq));
}

#[test]
fn outside_storage_uses_denied_paths_without_extra_read_only_subpaths() {
    let base = tempfile::tempdir().unwrap();
    let workspace = base.path().join("workspace");
    let outside = base.path().join("store");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&outside).unwrap();

    let runtime = CommandRuntime::bind(
        &workspace,
        CommandSettings::default(),
        Some(outside.clone()),
    )
    .unwrap();
    let policy = runtime.policy().unwrap();
    let [_, _, read_only_subpaths, _, denied_paths] = policy_paths(&policy);
    let canonical_outside = outside.canonicalize().unwrap();
    assert!(denied_paths.contains(&canonical_outside));
    assert!(!read_only_subpaths.contains(&canonical_outside));
}
