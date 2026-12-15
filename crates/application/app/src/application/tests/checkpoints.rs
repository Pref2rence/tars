//! Integration tests for turn checkpoint capture, `/diff`, and `/rewind`.

use super::support::*;
use super::workspace_http as wire;
use crate::application::{
    ApplicationError, ClosePolicy, PreparedCreate, RewindMode, SessionHost, WorkspaceDiffSource,
    WorkspaceDiffStatus,
};
use causa::kernel::Context;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use tars_execution::session::{SessionError, SubmitRequest};
use tars_governance::PermissionMode;
use tars_kernel::definition::{CredentialRef, Provider, SessionDefinition, WorkspaceTool};
use tars_store_sqlite::{CommitStage, FaultAction};
use tars_tools::TestGate;

fn write_session_def(
    endpoint: &str,
    workspace_root: Option<std::path::PathBuf>,
) -> SessionDefinition {
    let mut def = definition();
    def.provider = Provider::OpenAiChat;
    def.endpoint = Some(endpoint.to_owned());
    def.credential = CredentialRef::Environment("PATH".into());
    def.workspace_root = workspace_root;
    def.tools = vec![
        WorkspaceTool::ReadFile,
        WorkspaceTool::WriteFile,
        WorkspaceTool::EditFile,
    ];
    def.max_model_rounds = Some(6);
    def.max_tool_calls = Some(8);
    def.permission_mode = Some(PermissionMode::FullAccess);
    def
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .status()
        .is_ok_and(|s| s.success())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_diff_unset_root_returns_empty_and_non_git_falls_back_to_checkpoints() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().join("store")));
    normal_fixture(&host);

    // 1. No workspace_root -> Empty with notice.
    let no_ws = host
        .create(PreparedCreate::transient(definition(), Context::new()))
        .await
        .unwrap();
    let empty_report = no_ws.workspace_diff().await.unwrap();
    assert_eq!(empty_report.source, WorkspaceDiffSource::Empty);
    assert!(empty_report.files.is_empty());
    assert!(empty_report.notice.is_some());
    host.close(&no_ws.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    // 2. Non-Git workspace -> Checkpoints fallback synthesizes unified diffs.
    let workspace = dir.path().join("non-git-ws");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("a.txt"), "line1\n").unwrap();

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Read("a.txt"),
            wire::Reply::Calls(vec![
                wire::ScriptedToolCall {
                    name: "edit_file".into(),
                    arguments: serde_json::json!({
                        "path": "a.txt",
                        "edits": [{"old_text": "line1\n", "new_text": "line1\nline2\n"}]
                    }),
                },
                wire::ScriptedToolCall {
                    name: "write_file".into(),
                    arguments: serde_json::json!({
                        "path": "sub/b.txt",
                        "content": "created\n"
                    }),
                },
            ]),
            wire::Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let ws_host = SessionHost::new(Some(dir.path().join("store2")));
    let def = write_session_def(
        &fixture.endpoint,
        Some(std::fs::canonicalize(&workspace).unwrap()),
    );
    let session = ws_host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let work = session
        .submit(SubmitRequest {
            request_key: "t1".into(),
            blocks: vec![text_input("update a and create b")],
        })
        .unwrap()
        .work;
    finished(&session, &work).await;
    session.wait_saved().await.unwrap();

    let report = session.workspace_diff().await.unwrap();
    assert_eq!(report.source, WorkspaceDiffSource::Checkpoints);
    assert_eq!(report.files.len(), 2);
    assert_eq!(report.files[0].path, "a.txt");
    assert_eq!(report.files[0].status, WorkspaceDiffStatus::Modified);
    assert_eq!(report.files[0].lines_added, 1);
    assert_eq!(report.files[0].lines_removed, 0);
    assert!(report.files[0].diff.contains("+line2"));

    assert_eq!(report.files[1].path, "sub/b.txt");
    assert_eq!(report.files[1].status, WorkspaceDiffStatus::Added);
    assert_eq!(report.files[1].lines_added, 1);
    assert!(report.files[1].diff.contains("+created"));

    ws_host
        .close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_diff_git_worktree_reports_tracked_and_untracked_changes() {
    if !git_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("git-ws");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("tracked.txt"), "alpha\nbeta\n").unwrap();

    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&workspace)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args([
                "-c",
                "user.name=tars",
                "-c",
                "user.email=tars@example.invalid",
                "add",
                "tracked.txt",
            ])
            .current_dir(&workspace)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args([
                "-c",
                "user.name=tars",
                "-c",
                "user.email=tars@example.invalid",
                "commit",
                "-q",
                "-m",
                "init",
            ])
            .current_dir(&workspace)
            .status()
            .unwrap()
            .success()
    );

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Read("tracked.txt"),
            wire::Reply::Calls(vec![
                wire::ScriptedToolCall {
                    name: "edit_file".into(),
                    arguments: serde_json::json!({
                        "path": "tracked.txt",
                        "edits": [{"old_text": "beta\n", "new_text": "beta-updated\ngamma\n"}]
                    }),
                },
                wire::ScriptedToolCall {
                    name: "write_file".into(),
                    arguments: serde_json::json!({
                        "path": "untracked.txt",
                        "content": "hello git\n"
                    }),
                },
            ]),
            wire::Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let host = SessionHost::new(Some(dir.path().join("store")));
    let def = write_session_def(
        &fixture.endpoint,
        Some(std::fs::canonicalize(&workspace).unwrap()),
    );
    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let work = session
        .submit(SubmitRequest {
            request_key: "git-t1".into(),
            blocks: vec![text_input("edit tracked and create untracked")],
        })
        .unwrap()
        .work;
    finished(&session, &work).await;
    session.wait_saved().await.unwrap();

    let report = session.workspace_diff().await.unwrap();
    assert_eq!(report.source, WorkspaceDiffSource::Git);
    assert_eq!(report.files.len(), 2);

    assert_eq!(report.files[0].path, "tracked.txt");
    assert_eq!(report.files[0].status, WorkspaceDiffStatus::Modified);
    assert_eq!(report.files[0].lines_added, 2);
    assert_eq!(report.files[0].lines_removed, 1);
    assert!(report.files[0].diff.contains("+beta-updated"));

    assert_eq!(report.files[1].path, "untracked.txt");
    assert_eq!(report.files[1].status, WorkspaceDiffStatus::Added);
    assert_eq!(report.files[1].lines_added, 1);
    assert!(report.files[1].diff.contains("+hello git"));

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rewind_both_restores_content_and_mode_removes_created_files_and_clears_observations() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir(&workspace).unwrap();
    let script_path = workspace.join("script.sh");
    std::fs::write(&script_path, "echo old\n").unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            // Turn 1: read script.sh, write mid, create first.txt
            wire::Reply::Read("script.sh"),
            wire::Reply::Calls(vec![
                wire::ScriptedToolCall {
                    name: "write_file".into(),
                    arguments: serde_json::json!({
                        "path": "script.sh",
                        "content": "echo mid\n"
                    }),
                },
                wire::ScriptedToolCall {
                    name: "write_file".into(),
                    arguments: serde_json::json!({
                        "path": "first.txt",
                        "content": "from turn 1\n"
                    }),
                },
            ]),
            wire::Reply::Answer,
            // Turn 2: overwrite script.sh to new, create second.txt
            wire::Reply::Calls(vec![
                wire::ScriptedToolCall {
                    name: "write_file".into(),
                    arguments: serde_json::json!({
                        "path": "script.sh",
                        "content": "echo new\n"
                    }),
                },
                wire::ScriptedToolCall {
                    name: "write_file".into(),
                    arguments: serde_json::json!({
                        "path": "second.txt",
                        "content": "from turn 2\n"
                    }),
                },
            ]),
            wire::Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let store_dir = dir.path().join("store");
    let host = SessionHost::new(Some(store_dir.clone()));
    let def = write_session_def(
        &fixture.endpoint,
        Some(std::fs::canonicalize(&workspace).unwrap()),
    );
    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let conv_id = session.target().conversation_id().clone();

    let w1 = session
        .submit(SubmitRequest {
            request_key: "t1".into(),
            blocks: vec![text_input("first turn\nsecond line")],
        })
        .unwrap()
        .work;
    finished(&session, &w1).await;
    session.wait_saved().await.unwrap();

    let w2 = session
        .submit(SubmitRequest {
            request_key: "t2".into(),
            blocks: vec![text_input("second turn")],
        })
        .unwrap()
        .work;
    finished(&session, &w2).await;
    session.wait_saved().await.unwrap();

    // Close and reopen to verify checkpoints survive SQLite round-trip.
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    let db = rusqlite::Connection::open(store_dir.join("tars.db")).unwrap();
    // Corrupt an older detail before open. Only consumers of turn one should fail.
    db.execute(
        "UPDATE checkpoint_files SET existed=2 WHERE rel_path='first.txt'",
        [],
    )
    .unwrap();
    let host2 = SessionHost::new(Some(store_dir));
    let reopened = host2.open(conv_id.clone()).await.unwrap();

    assert!(reopened.entry.lock().checkpoints.is_empty());
    let (page, more) = reopened.rewind_page(0, 1).await.unwrap();
    assert!(more);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].files_changed, ["script.sh", "second.txt"]);
    assert!(matches!(
        reopened.rewind_page(1, 1).await,
        Err(ApplicationError::Store(_))
    ));
    let keys = reopened.checkpoint_keys().await.unwrap();
    assert_eq!(keys.iter().map(|k| k.1).collect::<Vec<_>>(), vec![2, 1]);
    assert!(matches!(
        reopened.list_rewind_points().await,
        Err(ApplicationError::Store(_))
    ));
    assert!(matches!(
        reopened.rewind(&keys[1].0, RewindMode::Both, false).await,
        Err(ApplicationError::Store(_))
    ));
    assert!(workspace.join("second.txt").exists());
    db.execute(
        "UPDATE checkpoint_files SET existed=0 WHERE rel_path='first.txt'",
        [],
    )
    .unwrap();
    let points = reopened.list_rewind_points().await.unwrap();
    assert_eq!(page, points[..1]);
    assert_eq!(
        reopened.rewind_page(1, 1).await.unwrap(),
        (points[1..].to_vec(), false)
    );
    assert_eq!(reopened.rewind_page(2, 1).await.unwrap(), (vec![], false));
    assert_eq!(reopened.workspace_diff().await.unwrap().files.len(), 3);
    assert!(reopened.entry.lock().checkpoints.is_empty());
    assert_eq!(points.len(), 2);
    assert_eq!(points[0].turn_seq, 2);
    assert_eq!(points[0].prompt_preview, "second turn");
    assert_eq!(points[0].files_changed, vec!["script.sh", "second.txt"]);
    assert!(points[0].can_rewind_conversation);
    assert_eq!(points[1].turn_seq, 1);
    assert_eq!(points[1].prompt_preview, "first turn");
    assert_eq!(points[1].files_changed, vec!["first.txt", "script.sh"]);
    assert!(points[1].can_rewind_conversation);

    // Seed an observation to verify file rewind clears observations.
    {
        let wt = reopened.workspace_tools().unwrap();
        let stat = std::fs::metadata(&script_path).unwrap();
        let version = tars_tools::workspace::FileVersion {
            dev: 1,
            ino: 1,
            size: stat.len(),
            mtime_secs: 0,
            mtime_nanos: 0,
            hash: 42,
        };
        wt.observations()
            .lock()
            .unwrap()
            .insert(version.identity(), version);
        assert_eq!(wt.observations().lock().unwrap().len(), 1);
    }

    // Rewind to before Turn 2, without even decoding the older turn.
    db.execute(
        "UPDATE checkpoint_files SET existed=2 WHERE rel_path='first.txt'",
        [],
    )
    .unwrap();
    let outcome2 = reopened
        .rewind(&points[0].checkpoint_id, RewindMode::Both, false)
        .await
        .unwrap();
    assert_eq!(outcome2.restored_files, vec!["script.sh"]);
    assert_eq!(outcome2.removed_files, vec!["second.txt"]);
    assert!(outcome2.blocks_removed > 0);
    assert_eq!(std::fs::read_to_string(&script_path).unwrap(), "echo mid\n");
    assert_eq!(
        std::fs::metadata(&script_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o755
    );
    assert!(workspace.join("first.txt").exists());
    assert!(!workspace.join("second.txt").exists());
    assert!(
        reopened
            .workspace_tools()
            .unwrap()
            .observations()
            .lock()
            .unwrap()
            .is_empty(),
        "observations must be cleared after file rewind"
    );

    db.execute(
        "UPDATE checkpoint_files SET existed=0 WHERE rel_path='first.txt'",
        [],
    )
    .unwrap();
    assert_eq!(reopened.entry.lock().next_checkpoint_turn(), 2);
    let remaining = reopened.list_rewind_points().await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].checkpoint_id, points[1].checkpoint_id);

    // Rewind to before Turn 1.
    let outcome1 = reopened
        .rewind(&remaining[0].checkpoint_id, RewindMode::Both, false)
        .await
        .unwrap();
    assert_eq!(outcome1.restored_files, vec!["script.sh"]);
    assert_eq!(outcome1.removed_files, vec!["first.txt"]);
    assert_eq!(std::fs::read_to_string(&script_path).unwrap(), "echo old\n");
    assert_eq!(
        std::fs::metadata(&script_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o755
    );
    assert!(!workspace.join("first.txt").exists());
    assert!(reopened.list_rewind_points().await.unwrap().is_empty());
    assert_eq!(reopened.read_materials().unwrap().context.blocks().len(), 0);

    host2
        .close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rewind_detects_manual_edit_conflict_and_allows_force_override() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("a.txt"), "original\n").unwrap();

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Read("a.txt"),
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "a.txt", "content": "agent edit\n"}),
            ),
            wire::Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let host = SessionHost::new(Some(dir.path().join("store")));
    let def = write_session_def(
        &fixture.endpoint,
        Some(std::fs::canonicalize(&workspace).unwrap()),
    );
    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    let w1 = session
        .submit(SubmitRequest {
            request_key: "t1".into(),
            blocks: vec![text_input("edit a.txt")],
        })
        .unwrap()
        .work;
    finished(&session, &w1).await;
    session.wait_saved().await.unwrap();

    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();
    let session = host.open(target.conversation_id().clone()).await.unwrap();
    // User manually edits a.txt after the agent's write.
    std::fs::write(workspace.join("a.txt"), "manual user edit\n").unwrap();
    let points = session.list_rewind_points().await.unwrap();
    assert_eq!(points.len(), 1);

    let err = session
        .rewind(&points[0].checkpoint_id, RewindMode::FilesOnly, false)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ApplicationError::RewindConflict(paths) if paths == &vec!["a.txt".to_owned()]),
        "unexpected error: {err:?}"
    );
    // Manual edit must remain untouched on conflict rejection.
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "manual user edit\n"
    );

    // Even force cannot bypass missing or damaged pre-images. Both failures
    // must leave the context and files intact and release the rewind guard.
    let db = rusqlite::Connection::open(dir.path().join("store/tars.db")).unwrap();
    db.execute_batch(
        "CREATE TEMP TABLE backup AS SELECT * FROM checkpoint_blobs;
        DELETE FROM checkpoint_blobs;",
    )
    .unwrap();
    let before = session.read_materials().unwrap().context.blocks().len();
    for reason in ["missing checkpoint blob", "invalid checkpoint pre-image"] {
        let error = session
            .rewind(&points[0].checkpoint_id, RewindMode::Both, true)
            .await
            .unwrap_err();
        assert!(
            matches!(error, ApplicationError::RewindBlocked(ref msg) if msg.contains(reason)),
            "{error:?}"
        );
        assert_eq!(
            session.read_materials().unwrap().context.blocks().len(),
            before
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
            "manual user edit\n"
        );
        db.execute_batch(
            "INSERT OR REPLACE INTO checkpoint_blobs SELECT * FROM backup;
            UPDATE checkpoint_blobs SET content=x'ff';",
        )
        .unwrap();
    }
    db.execute_batch("INSERT OR REPLACE INTO checkpoint_blobs SELECT * FROM backup;")
        .unwrap();
    // With force == true, restore succeeds.
    let outcome = session
        .rewind(&points[0].checkpoint_id, RewindMode::FilesOnly, true)
        .await
        .unwrap();
    assert_eq!(outcome.restored_files, vec!["a.txt"]);
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "original\n"
    );

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rewind_conversation_only_and_compaction_boundary_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("a.txt"), "before\n").unwrap();

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Read("a.txt"),
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "a.txt", "content": "after t1\n"}),
            ),
            wire::Reply::Answer,
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "a.txt", "content": "after t2\n"}),
            ),
            wire::Reply::Answer,
            wire::Reply::Summary("Summary brief."),
        ],
        None,
    );
    fixture.release();

    let host = SessionHost::new(Some(dir.path().join("store")));
    let def = write_session_def(
        &fixture.endpoint,
        Some(std::fs::canonicalize(&workspace).unwrap()),
    );
    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();

    let w1 = session
        .submit(SubmitRequest {
            request_key: "t1".into(),
            blocks: vec![text_input("turn 1")],
        })
        .unwrap()
        .work;
    finished(&session, &w1).await;
    session.wait_saved().await.unwrap();

    let w2 = session
        .submit(SubmitRequest {
            request_key: "t2".into(),
            blocks: vec![text_input("turn 2")],
        })
        .unwrap()
        .work;
    finished(&session, &w2).await;
    session.wait_saved().await.unwrap();

    let points = session.list_rewind_points().await.unwrap();
    assert_eq!(points.len(), 2);

    // 1. ConversationOnly rewinds Context to before turn 2 without changing a.txt on disk.
    let conv_outcome = session
        .rewind(
            &points[0].checkpoint_id,
            RewindMode::ConversationOnly,
            false,
        )
        .await
        .unwrap();
    assert!(conv_outcome.restored_files.is_empty());
    assert!(conv_outcome.removed_files.is_empty());
    assert!(conv_outcome.blocks_removed > 0);
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "after t2\n"
    );

    // Manually restore disk to "after t1\n" so Turn 1 post_sha256 matches, then compact!
    std::fs::write(workspace.join("a.txt"), "after t1\n").unwrap();
    session.compact().await.unwrap();
    session.wait_saved().await.unwrap();

    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();
    let session = host.open(target.conversation_id().clone()).await.unwrap();
    let after_compact = session.list_rewind_points().await.unwrap();
    assert_eq!(after_compact.len(), 1);
    assert!(!after_compact[0].can_rewind_conversation);
    assert!(
        after_compact[0]
            .conversation_block_reason
            .as_deref()
            .is_some_and(|r| r.contains("FilesOnly"))
    );

    // Both and ConversationOnly fail closed BEFORE touching a.txt.
    let err_both = session
        .rewind(&after_compact[0].checkpoint_id, RewindMode::Both, false)
        .await
        .unwrap_err();
    assert!(
        matches!(err_both, ApplicationError::RewindBlocked(_)),
        "expected RewindBlocked, got {err_both:?}"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "after t1\n"
    );

    // FilesOnly is still allowed across compaction boundary.
    let files_only = session
        .rewind(
            &after_compact[0].checkpoint_id,
            RewindMode::FilesOnly,
            false,
        )
        .await
        .unwrap();
    assert_eq!(files_only.restored_files, vec!["a.txt"]);
    assert_eq!(files_only.blocks_removed, 0);
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "before\n"
    );

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rewind_rejects_busy_and_save_blocked_states_and_supports_transient_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("f.txt"), "v0\n").unwrap();

    // 1. Transient session checkpoints work in memory.
    let wire_fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Read("f.txt"),
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "f.txt", "content": "v1\n"}),
            ),
            wire::Reply::Answer,
        ],
        None,
    );
    wire_fixture.release();
    let transient_host = SessionHost::new(None);
    let t_def = write_session_def(
        &wire_fixture.endpoint,
        Some(std::fs::canonicalize(&workspace).unwrap()),
    );
    let transient = transient_host
        .create(PreparedCreate::transient(t_def, Context::new()))
        .await
        .unwrap();
    let tw = transient
        .submit(SubmitRequest {
            request_key: "t1".into(),
            blocks: vec![text_input("transient edit")],
        })
        .unwrap()
        .work;
    finished(&transient, &tw).await;
    until(|| transient.status().active_work.is_none()).await;
    let t_points = transient.list_rewind_points().await.unwrap();
    assert_eq!(t_points.len(), 1);
    assert_eq!(transient.workspace_diff().await.unwrap().files.len(), 1);
    transient
        .rewind(&t_points[0].checkpoint_id, RewindMode::Both, false)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(workspace.join("f.txt")).unwrap(),
        "v0\n"
    );
    transient_host
        .close(&transient.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    // 2. Busy rejection & SaveBlocked rejection.
    let host = SessionHost::new(Some(dir.path().join("store")));
    let gw_entered = Arc::new(Notify::new());
    let gw_release = Arc::new(Notify::new());
    let gw_calls = Arc::new(AtomicUsize::new(0));
    fixture(
        &host,
        Gateway {
            calls: gw_calls,
            entered: Some(gw_entered.clone()),
            release: Some(gw_release.clone()),
            panic: false,
        },
    );
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();

    let w1 = session
        .submit(SubmitRequest {
            request_key: "busy".into(),
            blocks: vec![text_input("running turn")],
        })
        .unwrap()
        .work;
    gw_entered.notified().await;
    let busy_err = session
        .rewind("missing-or-busy", RewindMode::ConversationOnly, false)
        .await
        .unwrap_err();
    assert!(
        matches!(
            busy_err,
            ApplicationError::Session(SessionError::Busy { .. })
        ),
        "expected Busy, got {busy_err:?}"
    );
    gw_release.notify_one();
    finished(&session, &w1).await;
    session.wait_saved().await.unwrap();

    // Trigger SaveBlocked on next turn.
    session.set_writer_fault_hook(Some(Arc::new(|stage| {
        if stage == CommitStage::Write {
            FaultAction::Fail(std::io::Error::other("injected save failure"))
        } else {
            FaultAction::Continue
        }
    })));
    let w2 = session
        .submit(SubmitRequest {
            request_key: "blocked".into(),
            blocks: vec![text_input("blocked turn")],
        })
        .unwrap()
        .work;
    gw_entered.notified().await;
    gw_release.notify_one();
    finished(&session, &w2).await;
    let _ = session.wait_saved().await;

    let pts = session.list_rewind_points().await.unwrap();
    let blocked_err = session
        .rewind(&pts[0].checkpoint_id, RewindMode::ConversationOnly, false)
        .await
        .unwrap_err();
    assert!(
        matches!(blocked_err, ApplicationError::SaveBlocked(_)),
        "expected SaveBlocked, got {blocked_err:?}"
    );

    session.set_writer_fault_hook(None);
    session.retry_save().await.unwrap();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_write_before_rename_creates_checkpoint_with_zero_files() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("file.txt"), "old\n").unwrap();

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Read("file.txt"),
            wire::Reply::Answer,
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "file.txt", "content": "new\n"}),
            ),
            wire::Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let host = SessionHost::new(Some(dir.path().join("store")));
    let def = write_session_def(
        &fixture.endpoint,
        Some(std::fs::canonicalize(&workspace).unwrap()),
    );
    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();

    let r1 = session
        .submit(SubmitRequest {
            request_key: "r1".into(),
            blocks: vec![text_input("read")],
        })
        .unwrap()
        .work;
    finished(&session, &r1).await;
    session.wait_saved().await.unwrap();

    let gate = TestGate::new(false);
    session
        .workspace_tools()
        .unwrap()
        .set_write_gate(Some(gate.clone()));
    let r2 = session
        .submit(SubmitRequest {
            request_key: "r2".into(),
            blocks: vec![text_input("cancelled write")],
        })
        .unwrap()
        .work;
    gate.reached.notified().await;
    session.cancel(&r2).unwrap();
    gate.release();
    finished(&session, &r2).await;
    session.wait_saved().await.unwrap();
    session.workspace_tools().unwrap().set_write_gate(None);

    let pts = session.list_rewind_points().await.unwrap();
    assert_eq!(pts.len(), 2);
    assert!(pts[0].files_changed.is_empty());

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}
