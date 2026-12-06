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

#[tokio::test]
async fn outside_writes_are_rejected_by_the_sandbox() {
    let (root, runtime) = runtime();
    let outside = root
        .path()
        .parent()
        .unwrap()
        .join(format!("tars-command-outside-{}", uuid::Uuid::now_v7()));
    let script = format!("printf x > '{}'", outside.display());
    let result = run(
        &runtime,
        params(&script, None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(result.status, ToolResultStatus::Succeeded);
    assert_ne!(result.content["exit_code"], 0);
    assert!(!outside.exists());
}

#[tokio::test]
async fn workspace_dot_tars_is_read_only_and_non_creatable_in_sandbox() {
    let root = tempfile::tempdir().unwrap();
    let runtime = CommandRuntime::bind(root.path(), CommandSettings::default(), None).unwrap();

    if cfg!(target_os = "macos") {
        // When `.tars` does not exist yet, macOS Seatbelt denies creating
        // it (including case variants) while normal workspace writes succeed.
        // On Linux `bwrap`, non-existent `.tars` leaves are not pre-created on
        // the host (Decision 1A).
        let missing_script = r#"set -u
if mkdir .tars 2>/dev/null; then exit 1; fi
if mkdir .TARS 2>/dev/null; then exit 2; fi
if printf x > .tars 2>/dev/null; then exit 3; fi
if printf x > .TARS 2>/dev/null; then exit 4; fi
if mkdir -p .tars/skills/a 2>/dev/null; then exit 5; fi
printf ok > normal.txt || exit 6
echo missing-tars-ok
"#;
        let missing = run(
            &runtime,
            params(missing_script, None),
            Duration::from_secs(5),
            64 * 1024,
        )
        .await;
        assert_eq!(missing.status, ToolResultStatus::Succeeded, "{missing:?}");
        assert_eq!(missing.content["exit_code"], 0, "{missing:?}");
        assert!(
            missing.content["output"]
                .as_str()
                .unwrap()
                .contains("missing-tars-ok")
        );
        assert!(!root.path().join(".tars").exists());
        assert_eq!(
            std::fs::read_to_string(root.path().join("normal.txt")).unwrap(),
            "ok"
        );
    }

    // Once `.tars/skills/...` exists, reading it succeeds while modifying,
    // creating, renaming or deleting `.tars` or its contents fails.
    std::fs::create_dir_all(root.path().join(".tars/skills/alpha")).unwrap();
    std::fs::write(
        root.path().join(".tars/skills/alpha/SKILL.md"),
        "---\nname: alpha\ndescription: test\n---\nbody\n",
    )
    .unwrap();
    let runtime = CommandRuntime::bind(root.path(), CommandSettings::default(), None).unwrap();
    let case_checks = if cfg!(target_os = "macos") {
        "if printf pwn > .TARS/skills/alpha/SKILL.md 2>/dev/null; then exit 3; fi\n\
         if printf pwn > .TARS/new.txt 2>/dev/null; then exit 5; fi\n"
    } else {
        ""
    };
    let existing_script = format!(
        r#"set -u
if ! grep -q 'name: alpha' .tars/skills/alpha/SKILL.md; then exit 1; fi
if printf pwn > .tars/skills/alpha/SKILL.md 2>/dev/null; then exit 2; fi
{case_checks}if printf pwn > .tars/new.txt 2>/dev/null; then exit 4; fi
if mv .tars .tars_moved 2>/dev/null; then exit 6; fi
if rm -rf .tars 2>/dev/null; then exit 7; fi
echo existing-tars-ok
"#
    );
    let existing = run(
        &runtime,
        params(&existing_script, None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(existing.status, ToolResultStatus::Succeeded, "{existing:?}");
    assert_eq!(existing.content["exit_code"], 0, "{existing:?}");
    assert!(
        existing.content["output"]
            .as_str()
            .unwrap()
            .contains("existing-tars-ok")
    );
    assert!(
        std::fs::read_to_string(root.path().join(".tars/skills/alpha/SKILL.md"))
            .unwrap()
            .contains("name: alpha")
    );
    assert!(!root.path().join(".tars/new.txt").exists());
    assert!(!root.path().join(".tars_moved").exists());
}

#[tokio::test]
async fn in_workspace_store_is_read_only_and_ancestor_locked_in_sandbox() {
    // Direct child store: `root/data`.
    let root_direct = tempfile::tempdir().unwrap();
    let store_direct = root_direct.path().join("data");
    std::fs::create_dir_all(store_direct.join("sessions")).unwrap();
    std::fs::write(store_direct.join("sessions/s1.json"), "{\"ok\":true}\n").unwrap();

    let runtime = CommandRuntime::bind(
        root_direct.path(),
        CommandSettings::default(),
        Some(store_direct.clone()),
    )
    .unwrap();
    let direct_script = r#"set -u
if ! grep -q '"ok":true' data/sessions/s1.json; then exit 1; fi
if printf pwn > data/sessions/s1.json 2>/dev/null; then exit 2; fi
if printf pwn > data/sessions/new.json 2>/dev/null; then exit 3; fi
if mv data data_bak 2>/dev/null; then exit 4; fi
if rm -rf data 2>/dev/null; then exit 5; fi
printf ok > work.txt || exit 6
echo direct-store-ok
"#;
    let direct = run(
        &runtime,
        params(direct_script, None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(direct.status, ToolResultStatus::Succeeded, "{direct:?}");
    assert_eq!(direct.content["exit_code"], 0, "{direct:?}");
    assert!(
        direct.content["output"]
            .as_str()
            .unwrap()
            .contains("direct-store-ok")
    );
    assert_eq!(
        std::fs::read_to_string(store_direct.join("sessions/s1.json")).unwrap(),
        "{\"ok\":true}\n"
    );
    assert!(!store_direct.join("sessions/new.json").exists());
    assert!(!root_direct.path().join("data_bak").exists());

    // Nested store: `root/nested/data`.
    let root_nested = tempfile::tempdir().unwrap();
    let store_nested = root_nested.path().join("nested/data");
    std::fs::create_dir_all(store_nested.join("sessions")).unwrap();
    std::fs::write(store_nested.join("sessions/s2.json"), "{\"nested\":true}\n").unwrap();

    let runtime = CommandRuntime::bind(
        root_nested.path(),
        CommandSettings::default(),
        Some(store_nested.clone()),
    )
    .unwrap();
    let nested_script = r#"set -u
if ! grep -q '"nested":true' nested/data/sessions/s2.json; then exit 1; fi
if printf pwn > nested/data/sessions/s2.json 2>/dev/null; then exit 2; fi
if printf pwn > nested/data/new.json 2>/dev/null; then exit 3; fi
if mv nested/data nested/data_bak 2>/dev/null; then exit 4; fi
if mv nested nested_bak 2>/dev/null; then exit 5; fi
if rm -rf nested/data 2>/dev/null; then exit 6; fi
printf sibling > nested/sibling.txt || exit 7
echo nested-store-ok
"#;
    let nested = run(
        &runtime,
        params(nested_script, None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(nested.status, ToolResultStatus::Succeeded, "{nested:?}");
    assert_eq!(nested.content["exit_code"], 0, "{nested:?}");
    assert!(
        nested.content["output"]
            .as_str()
            .unwrap()
            .contains("nested-store-ok")
    );
    assert_eq!(
        std::fs::read_to_string(store_nested.join("sessions/s2.json")).unwrap(),
        "{\"nested\":true}\n"
    );
    assert_eq!(
        std::fs::read_to_string(root_nested.path().join("nested/sibling.txt")).unwrap(),
        "sibling"
    );
    assert!(!root_nested.path().join("nested_bak").exists());
}

#[tokio::test]
async fn storage_equal_or_wrapping_workspace_makes_entire_workspace_read_only() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("existing.txt"), "keep\n").unwrap();
    let runtime = CommandRuntime::bind(
        root.path(),
        CommandSettings::default(),
        Some(root.path().to_path_buf()),
    )
    .unwrap();

    let script = r#"set -u
if ! grep -q keep existing.txt; then exit 1; fi
if printf pwn > existing.txt 2>/dev/null; then exit 2; fi
if printf pwn > new.txt 2>/dev/null; then exit 3; fi
if mkdir subdir 2>/dev/null; then exit 4; fi
echo whole-workspace-ro-ok
"#;
    let result = run(
        &runtime,
        params(script, None),
        Duration::from_secs(5),
        64 * 1024,
    )
    .await;
    assert_eq!(result.status, ToolResultStatus::Succeeded, "{result:?}");
    assert_eq!(result.content["exit_code"], 0, "{result:?}");
    assert!(
        result.content["output"]
            .as_str()
            .unwrap()
            .contains("whole-workspace-ro-ok")
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("existing.txt")).unwrap(),
        "keep\n"
    );
    assert!(!root.path().join("new.txt").exists());
    assert!(!root.path().join("subdir").exists());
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
