use super::*;
use crate::{codec, connection};
use causa::kernel::{BlockContent, BlockMeta, ContentPart, Context, ContextBlock, MediaRef};
use causa::runtime::new_block_id;
use rusqlite::params;
use std::{
    fs, io,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tars_kernel::definition::{CredentialRef, Provider, SessionDefinition};
use uuid::Uuid;

fn definition() -> SessionDefinition {
    SessionDefinition {
        provider: Provider::OpenAiChat,
        model: "fixture".into(),
        endpoint: None,
        credential: CredentialRef::Environment("TARS_TEST_UNUSED".into()),
        work_timeout_secs: None,
        retained_work_capacity: 16,
        max_model_rounds: Some(8),
        max_tool_calls: Some(0),
        max_output_tokens: None,
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        temperature: None,
        extra_body: Default::default(),
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: None,
        tools: Vec::new(),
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
    }
}

fn context(text: &str) -> Context {
    Context::from_blocks(vec![ContextBlock::new(
        new_block_id(),
        BlockContent::text(causa::kernel::Role::Assistant, text),
        BlockMeta::default(),
    )])
    .unwrap()
}

fn op(id: &str, prior: Option<u64>, text: &str) -> PreparedCommit {
    PreparedCommit::new(
        prior,
        StoredSessionSnapshot::new(
            id.into(),
            Uuid::now_v7().to_string(),
            prior,
            definition(),
            context(text),
            None,
            None,
            1_000,
        )
        .unwrap(),
    )
    .unwrap()
}

fn setup() -> (tempfile::TempDir, SessionStore, String, Writer) {
    let folder = tempfile::tempdir().unwrap();
    let store = SessionStore::new(folder.path().into());
    let id = Uuid::now_v7().to_string();
    let writer = store.acquire_writer(&id).unwrap();
    (folder, store, id, writer)
}

fn failure(stage: CommitStage) -> FaultHook {
    Arc::new(move |at| {
        if at == stage {
            FaultAction::Fail(io::Error::other("injected"))
        } else {
            FaultAction::Continue
        }
    })
}

#[test]
fn commits_are_exact_idempotent_and_conflicts_preserve_record() {
    let (_folder, store, id, writer) = setup();
    let initial = op(&id, None, "initial");
    assert_eq!(writer.read_latest().unwrap(), None);
    assert_eq!(writer.commit(&initial).unwrap(), initial.record);
    assert_eq!(writer.commit(&initial).unwrap(), initial.record);
    assert_eq!(store.metrics().writes, 1);
    let mut changed = initial.clone();
    changed.record.context = context("changed");
    assert!(matches!(
        writer.commit(&changed),
        Err(StoreError::CommitIdentityConflict)
    ));
    let stale = op(&id, None, "would overwrite");
    assert!(matches!(
        writer.commit(&stale),
        Err(StoreError::Conflict { .. })
    ));
    let update = op(&id, Some(1), "update");
    writer.commit(&update).unwrap();
    assert_eq!(writer.read_latest().unwrap(), Some(update.record.clone()));
    assert!(matches!(
        writer.resolve_commit(&initial),
        Err(StoreError::ConfirmationUnknown)
    ));
    assert!(store.metrics().bytes_written > 0);
    assert_eq!(store.metrics().snapshot_clones, 0);
    assert_eq!(store.metrics().serialization_count, 2);
}

#[test]
fn lost_reply_confirms_same_record_and_same_revision() {
    let (_folder, store, id, writer) = setup();
    let initial = op(&id, None, "saved");
    writer.set_fault_hook(Some(failure(CommitStage::Reply)));
    assert!(matches!(
        writer.commit(&initial),
        Err(StoreError::CommitIo {
            stage: CommitStage::Reply,
            ..
        })
    ));
    assert_eq!(
        writer.resolve_commit(&initial).unwrap(),
        CommitResolution::Applied(Box::new(initial.record.clone()))
    );
    writer.set_fault_hook(None);
    assert_eq!(writer.commit(&initial).unwrap().revision, 1);
    assert_eq!(store.metrics().writes, 1);
}

#[test]
fn prewrite_read_failure_retains_the_exact_operation_for_confirmation() {
    let (_folder, store, id, writer) = setup();
    let initial = op(&id, None, "old");
    writer.commit(&initial).unwrap();
    let update = op(&id, Some(1), "new");

    let conn = schema::open_read_write(store.db_path()).unwrap();
    let original_policy: String = conn
        .query_row(
            "SELECT policy_json FROM sessions WHERE session_id = ?1",
            params![&id],
            |row| row.get(0),
        )
        .unwrap();
    conn.execute(
        "UPDATE sessions SET policy_json = 'not-json' WHERE session_id = ?1",
        params![&id],
    )
    .unwrap();
    assert!(writer.commit(&update).is_err());

    conn.execute(
        "UPDATE sessions SET policy_json = ?1 WHERE session_id = ?2",
        params![original_policy, &id],
    )
    .unwrap();
    assert_eq!(
        writer.resolve_commit(&update).unwrap(),
        CommitResolution::NotApplied
    );
    let different = op(&id, Some(1), "different");
    assert!(matches!(
        writer.commit(&different),
        Err(StoreError::PendingCommit)
    ));
    assert_eq!(writer.commit(&update).unwrap().revision, 2);
    assert_eq!(store.metrics().writes, 2);
}

#[test]
fn failures_before_replace_leave_full_old_baseline_and_retry_original() {
    for stage in [
        CommitStage::Serialize,
        CommitStage::Write,
        CommitStage::Sync,
        CommitStage::Replace,
    ] {
        let (_folder, store, id, writer) = setup();
        let initial = op(&id, None, "old");
        writer.commit(&initial).unwrap();
        let update = op(&id, Some(1), "new");
        writer.set_fault_hook(Some(failure(stage)));
        assert!(matches!(
            writer.commit(&update),
            Err(StoreError::CommitIo { .. })
        ));
        assert_eq!(writer.read_latest().unwrap(), Some(initial.record.clone()));
        assert_eq!(
            writer.resolve_commit(&update).unwrap(),
            CommitResolution::NotApplied
        );
        let other = op(&id, Some(1), "different pending");
        assert!(matches!(
            writer.commit(&other),
            Err(StoreError::PendingCommit)
        ));
        assert_eq!(store.list_summaries().unwrap().len(), 1);
        writer.set_fault_hook(None);
        writer.commit(&update).unwrap();
    }
}

#[test]
fn advanced_or_changed_baseline_never_claims_not_applied() {
    let (_folder, store, id, writer) = setup();
    let initial = op(&id, None, "old");
    writer.commit(&initial).unwrap();
    let update = op(&id, Some(1), "new");
    writer.set_fault_hook(Some(failure(CommitStage::Sync)));
    writer.commit(&update).unwrap_err();
    let changed_ctx = serde_json::to_string(&context("other bytes same revision")).unwrap();
    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "UPDATE agents SET context_json = ?1 WHERE session_id = ?2 AND agent_id = ?2",
        params![changed_ctx, &id],
    )
    .unwrap();
    assert!(matches!(
        writer.resolve_commit(&update),
        Err(StoreError::Conflict { .. })
    ));
    drop(writer);
    let reopened = store.acquire_writer(&id).unwrap();
    reopened.read_latest().unwrap();
    assert!(matches!(
        reopened.resolve_commit(&update),
        Err(StoreError::ConfirmationUnknown)
    ));
}

#[test]
fn bad_records_fail_individually_and_list_reports_active_lock() {
    let (_folder, store, id, writer) = setup();
    let initial = op(&id, None, "old");
    writer.commit(&initial).unwrap();

    let other_id = Uuid::now_v7().to_string();
    let other_writer = store.acquire_writer(&other_id).unwrap();
    other_writer
        .commit(&op(&other_id, None, "healthy session"))
        .unwrap();
    drop(other_writer);

    let conn = schema::open_read_write(store.db_path()).unwrap();
    let orig_policy: String = conn
        .query_row(
            "SELECT policy_json FROM sessions WHERE session_id = ?1",
            params![&id],
            |row| row.get(0),
        )
        .unwrap();
    let orig_commit: String = conn
        .query_row(
            "SELECT last_commit_id FROM sessions WHERE session_id = ?1",
            params![&id],
            |row| row.get(0),
        )
        .unwrap();
    let orig_context: String = conn
        .query_row(
            "SELECT context_json FROM agents WHERE session_id = ?1 AND agent_id = ?1",
            params![&id],
            |row| row.get(0),
        )
        .unwrap();

    for field in ["format", "last_commit_id", "revision", "blocks"] {
        // Restore baseline before each mutation.
        conn.execute(
            "UPDATE sessions SET policy_json = ?1, last_commit_id = ?2, revision = 1 WHERE session_id = ?3",
            params![orig_policy, orig_commit, &id],
        )
        .unwrap();
        conn.execute(
            "UPDATE agents SET context_json = ?1 WHERE session_id = ?2 AND agent_id = ?2",
            params![orig_context, &id],
        )
        .unwrap();

        match field {
            "format" => {
                conn.execute(
                    r#"UPDATE sessions SET policy_json = '{"format":"future-version"}' WHERE session_id = ?1"#,
                    params![&id],
                )
                .unwrap();
            }
            "last_commit_id" => {
                conn.execute(
                    "UPDATE sessions SET last_commit_id = '../escape' WHERE session_id = ?1",
                    params![&id],
                )
                .unwrap();
            }
            "revision" => {
                conn.execute(
                    "UPDATE sessions SET revision = 0 WHERE session_id = ?1",
                    params![&id],
                )
                .unwrap();
            }
            "blocks" => {
                let mut ctx_val: serde_json::Value = serde_json::from_str(&orig_context).unwrap();
                let block = ctx_val["blocks"][0].clone();
                ctx_val["blocks"] = serde_json::json!([block, block]);
                conn.execute(
                    "UPDATE agents SET context_json = ?1 WHERE session_id = ?2 AND agent_id = ?2",
                    params![serde_json::to_string(&ctx_val).unwrap(), &id],
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        assert!(writer.read_latest().is_err(), "{field}");
        assert!(store.read_saved(&id).is_err(), "{field}");
        assert!(store.read_saved(&other_id).unwrap().is_some(), "{field}");
        let listed = store.list_summaries().unwrap();
        assert_eq!(listed.len(), 2);
        let bad = listed.iter().find(|s| s.conversation_id == id).unwrap();
        if matches!(field, "format" | "revision") {
            assert!(bad.record.is_err(), "{field}");
        }
        assert_eq!(bad.active.as_ref().unwrap(), &true);
        let good = listed
            .iter()
            .find(|s| s.conversation_id == other_id)
            .unwrap();
        assert!(good.record.is_ok());
        assert_eq!(good.active.as_ref().unwrap(), &false);
    }

    conn.execute(
        "UPDATE sessions SET policy_json = ?1, last_commit_id = ?2, revision = 1 WHERE session_id = ?3",
        params![orig_policy, orig_commit, &id],
    )
    .unwrap();
    conn.execute(
        "UPDATE agents SET context_json = 'bad json' WHERE session_id = ?1 AND agent_id = ?1",
        params![&id],
    )
    .unwrap();
    assert!(matches!(writer.read_latest(), Err(StoreError::Json(_))));
    assert!(matches!(
        store.acquire_writer("../escape"),
        Err(StoreError::InvalidIdentity(_))
    ));

    let media_ctx = Context::from_blocks(vec![ContextBlock::new(
        new_block_id(),
        BlockContent::Message {
            role: causa::kernel::Role::Assistant,
            parts: vec![ContentPart::Media(MediaRef::new("image/png", "missing"))],
        },
        BlockMeta::default(),
    )])
    .unwrap();
    conn.execute(
        "UPDATE agents SET context_json = ?1 WHERE session_id = ?2 AND agent_id = ?2",
        params![serde_json::to_string(&media_ctx).unwrap(), &id],
    )
    .unwrap();
    assert!(matches!(
        writer.read_latest(),
        Err(StoreError::References(_))
    ));
}

#[test]
fn stable_lock_and_exclusive_ownership() {
    let (_folder, store, id, writer) = setup();
    let lock_path = store.locks_dir().join(format!("{id}.lock"));
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&lock_path).unwrap().ino()
    };
    assert!(matches!(
        store.acquire_writer(&id),
        Err(StoreError::Occupied(_))
    ));
    drop(writer);
    let next = store.acquire_writer(&id).unwrap();
    next.commit(&op(&id, None, "saved")).unwrap();
    drop(next);
    assert!(lock_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(identity, fs::metadata(lock_path).unwrap().ino());
    }
}

#[test]
fn resource_limit_rejects_oversized_load_and_checked_revisions() {
    let (_folder, store, id, writer) = setup();
    writer.commit(&op(&id, None, "seed")).unwrap();
    let conn = schema::open_read_write(store.db_path()).unwrap();
    let oversized_ctx = "x".repeat(MAX_RECORD_BYTES + 1);
    conn.execute(
        "UPDATE agents SET context_json = ?1 WHERE session_id = ?2 AND agent_id = ?2",
        params![oversized_ctx, &id],
    )
    .unwrap();
    assert!(matches!(
        writer.read_latest(),
        Err(StoreError::RecordTooLarge { .. })
    ));
    assert!(
        StoredSessionSnapshot::new(
            id,
            Uuid::now_v7().to_string(),
            Some(u64::MAX),
            definition(),
            Context::new(),
            None,
            None,
            1_000,
        )
        .is_err()
    );
}

// Test executable is the actual other process. The parent waits on a marker
// emitted from the operation itself, then kills the child at a known stage.
#[test]
fn subprocess_helper() {
    let Ok(root) = std::env::var("TARS_STORE_CHILD_ROOT") else {
        return;
    };
    let id = std::env::var("TARS_STORE_CHILD_ID").unwrap();
    let mode = std::env::var("TARS_STORE_CHILD_MODE").unwrap();
    let store = SessionStore::new(root.clone().into());
    if mode == "contention" {
        assert!(matches!(
            store.acquire_writer(&id),
            Err(StoreError::Occupied(_))
        ));
        let other = Uuid::now_v7().to_string();
        let other_writer = store.acquire_writer(&other).unwrap();
        other_writer
            .commit(&op(&other, None, "concurrent other process"))
            .unwrap();
        return;
    }
    let writer = store.acquire_writer(&id).unwrap();
    let baseline = writer.read_latest().unwrap();
    let prior = baseline.as_ref().map(|r| r.revision);
    let stage = if mode == "before" {
        CommitStage::Replace
    } else {
        CommitStage::Confirm
    };
    writer.set_fault_hook(Some(Arc::new(move |at| {
        if at == stage {
            fs::write(std::path::Path::new(&root).join("barrier"), b"ready").unwrap();
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        FaultAction::Continue
    })));
    writer.commit(&op(&id, prior, "new child content")).unwrap();
}

fn child(folder: &tempfile::TempDir, id: &str, mode: &str) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::subprocess_helper", "--nocapture"])
        .env("TARS_STORE_CHILD_ROOT", folder.path())
        .env("TARS_STORE_CHILD_ID", id)
        .env("TARS_STORE_CHILD_MODE", mode)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn two_real_processes_contend_while_distinct_sessions_remain_available() {
    let (folder, store, id, _writer) = setup();
    assert!(
        child(&folder, &id, "contention")
            .wait_with_output()
            .unwrap()
            .status
            .success()
    );
    let listed = store.list_summaries().unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].record.is_ok());
}

#[test]
fn killed_processes_leave_complete_old_new_or_initial_absence() {
    for existing in [false, true] {
        for stage in ["before", "after"] {
            let (folder, store, id, writer) = setup();
            let old = op(&id, None, "old");
            if existing {
                writer.commit(&old).unwrap();
            }
            drop(writer);
            let mut process = child(&folder, &id, stage);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !folder.path().join("barrier").exists() {
                assert!(Instant::now() < deadline, "child barrier timeout");
                if let Some(status) = process.try_wait().unwrap() {
                    panic!("child exited early: {status}");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            // In-flight holder excludes another process/owner until confirmed dead.
            assert!(matches!(
                store.acquire_writer(&id),
                Err(StoreError::Occupied(_))
            ));
            process.kill().unwrap();
            process.wait().unwrap();
            let writer = store.acquire_writer(&id).unwrap();
            let restored = writer.read_latest().unwrap();
            if stage == "before" {
                assert_eq!(restored, existing.then_some(old.record));
            } else {
                let restored = restored.unwrap();
                assert_eq!(restored.revision, if existing { 2 } else { 1 });
                assert_child_text(&restored.context);
            }
        }
    }
}

fn assert_child_text(context: &Context) {
    assert_eq!(context.blocks().len(), 1);
    assert!(
        matches!(context.blocks()[0].content(), BlockContent::Message { parts, .. }
        if matches!(&parts[0], ContentPart::Text(text) if text.0 == "new child content"))
    );
}

#[test]
fn a_relative_root_resolves_to_an_absolute_directory() {
    let store = SessionStore::new(std::path::PathBuf::from("relative-store"));
    assert!(store.root().is_absolute());
    assert!(store.root().ends_with("relative-store"));
    assert!(store.db_path().ends_with("relative-store/tars.db"));
}

#[test]
fn a_relative_root_with_parent_components_is_normalized() {
    let store = SessionStore::new(std::path::PathBuf::from("missing/../data"));
    assert!(store.root().is_absolute());
    assert!(!store.root().to_string_lossy().contains(".."));
    assert!(store.root().ends_with("data"));
}

#[test]
fn oversized_save_stops_before_disk_write_and_store_hook_reaches_new_writer() {
    let (_folder, store, id, writer) = setup();
    let initial = op(&id, None, "small old record");
    writer.commit(&initial).unwrap();
    let oversized = op(&id, Some(1), &"x".repeat(MAX_RECORD_BYTES));
    assert!(matches!(
        writer.commit(&oversized),
        Err(StoreError::RecordTooLarge { .. })
    ));
    assert_eq!(writer.read_latest().unwrap(), Some(initial.record));
    assert_eq!(store.metrics().writes, 1);
    assert_eq!(
        writer.resolve_commit(&oversized).unwrap(),
        CommitResolution::NotApplied
    );
    drop(writer);
    store.set_fault_hook(Some(failure(CommitStage::Write)));
    let new_id = Uuid::now_v7().to_string();
    let writer = store.acquire_writer(&new_id).unwrap();
    assert!(matches!(
        writer.commit(&op(&new_id, None, "blocked initial")),
        Err(StoreError::CommitIo {
            stage: CommitStage::Write,
            ..
        })
    ));
}

#[test]
fn measured_commit_matches_independent_digest_length_and_columns() {
    let (_folder, store, id, writer) = setup();
    let initial = op(&id, None, "多字节 🦀 \\ \"quoted\"\n");

    let measured = connection::RecordMeasurement::of(&initial.record).unwrap();
    let independent = codec::serialize_record_columns(&initial.record).unwrap();
    // One pass serializes normalized columns once and hashes them deterministically.
    assert_eq!(measured.record(), &initial.record);
    assert_eq!(measured.json_bytes(), independent.total_bytes);
    let expected = codec::hash_snapshot_columns(&initial.record, &independent);
    assert_eq!(measured.fingerprint().digest, expected);
    assert_eq!(
        measured.fingerprint(),
        &connection::RecordFingerprint::of(&initial.record).unwrap()
    );
    assert_eq!(
        connection::PendingCommitFingerprint::of_measured(initial.expected_revision, &measured),
        connection::PendingCommitFingerprint::of(&initial).unwrap()
    );

    // Reused columns borrow the exact single-pass payload without re-serializing.
    let reused = codec::serialize_measured_record_columns(measured.columns()).unwrap();
    assert_eq!(independent.policy_json, reused.policy_json);
    assert_eq!(independent.definition_json, reused.definition_json);
    assert_eq!(independent.context_json, reused.context_json);
    assert_eq!(independent.history_index_json, reused.history_index_json);
    assert_eq!(independent.model_override_json, reused.model_override_json);
    assert_eq!(independent.usage_json, reused.usage_json);
    assert_eq!(independent.total_bytes, reused.total_bytes);
    assert_eq!(
        reused.total_bytes,
        reused.policy_json.len()
            + reused.definition_json.len()
            + reused.context_json.len()
            + reused.history_index_json.len()
            + reused.model_override_json.as_deref().map_or(0, str::len)
            + reused.usage_json.as_deref().map_or(0, str::len)
    );

    // Writer metrics count column encoding and persisted bytes.
    assert_eq!(writer.commit(&initial).unwrap(), initial.record);
    assert_eq!(store.metrics().writes, 1);
    assert_eq!(store.metrics().serialization_count, 1);
    assert_eq!(store.metrics().bytes_written, reused.total_bytes as u64);
}

#[test]
fn oversized_commit_keeps_size_limit_after_stage_and_identity_checks() {
    let (_folder, store, id, writer) = setup();
    let initial = op(&id, None, "small baseline");
    writer.commit(&initial).unwrap();

    // Both encoding paths reject the same record at the same strict limit.
    let mut oversized = op(&id, Some(1), &"y".repeat(MAX_RECORD_BYTES));
    let measured_oversized = connection::RecordMeasurement::of(&oversized.record).unwrap();
    assert!(measured_oversized.json_bytes() > MAX_RECORD_BYTES);
    assert!(matches!(
        codec::serialize_measured_record_columns(measured_oversized.columns()),
        Err(StoreError::RecordTooLarge {
            limit: MAX_RECORD_BYTES,
        })
    ));
    assert!(matches!(
        codec::serialize_record_columns(&oversized.record),
        Err(StoreError::RecordTooLarge {
            limit: MAX_RECORD_BYTES,
        })
    ));

    // The Serialize-stage fault keeps its precedence over the size limit.
    writer.set_fault_hook(Some(failure(CommitStage::Serialize)));
    assert!(matches!(
        writer.commit(&oversized),
        Err(StoreError::CommitIo {
            stage: CommitStage::Serialize,
            ..
        })
    ));
    writer.set_fault_hook(None);

    // The size limit is checked after the Serialize stage and before Write.
    assert!(matches!(
        writer.commit(&oversized),
        Err(StoreError::RecordTooLarge { .. })
    ));
    writer.set_fault_hook(Some(failure(CommitStage::Write)));
    assert!(matches!(
        writer.commit(&oversized),
        Err(StoreError::RecordTooLarge { .. })
    ));
    writer.set_fault_hook(None);
    assert_eq!(store.metrics().writes, 1);
    assert_eq!(writer.read_latest().unwrap(), Some(initial.record.clone()));
    assert_eq!(
        writer.resolve_commit(&oversized).unwrap(),
        CommitResolution::NotApplied
    );

    // The same commit identity with different bytes stays an identity conflict.
    let oversized_commit_id = std::mem::replace(
        &mut oversized.record.last_commit_id,
        initial.record.last_commit_id.clone(),
    );
    assert!(matches!(
        writer.commit(&oversized),
        Err(StoreError::CommitIdentityConflict)
    ));
    oversized.record.last_commit_id = oversized_commit_id;

    // A different unconfirmed commit is reported before any size error.
    assert!(matches!(
        writer.commit(&op(&id, Some(1), "different pending")),
        Err(StoreError::PendingCommit)
    ));

    // A stale revision conflicts before the record size is ever checked.
    drop(writer);
    let reopened = store.acquire_writer(&id).unwrap();
    oversized.expected_revision = Some(7);
    oversized.record.revision = 8;
    assert!(matches!(
        reopened.commit(&oversized),
        Err(StoreError::Conflict {
            expected: Some(7),
            actual: Some(1),
        })
    ));
    assert_eq!(store.metrics().writes, 1);
}

#[test]
fn session_records_written_before_message_roles_load_and_save_in_the_current_form() {
    use causa::kernel::Role;
    let (_folder, store, id, writer) = setup();
    let old_record = op(&id, None, "assistant message");
    writer.commit(&old_record).unwrap();

    let mut ctx_val = serde_json::to_value(&old_record.record.context).unwrap();
    let parts = ctx_val["blocks"][0]["content"]["value"]["parts"].clone();
    ctx_val["blocks"][0]["content"] = serde_json::json!({
        "shape": "parts",
        "value": parts,
    });
    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "UPDATE agents SET context_json = ?1 WHERE session_id = ?2 AND agent_id = ?2",
        params![serde_json::to_string(&ctx_val).unwrap(), &id],
    )
    .unwrap();

    let loaded = writer.read_latest().unwrap().unwrap();
    assert!(matches!(
        loaded.context.blocks()[0].content(),
        BlockContent::Message {
            role: Role::Assistant,
            ..
        }
    ));
}

#[test]
fn duplicate_history_entries_in_record_are_rejected() {
    let record_id = uuid::Uuid::now_v7().to_string();
    let duplicate = vec![
        super::history::HistoryRecordEntry {
            record_id: record_id.clone(),
            created_at_ms: 1,
            trigger: tars_kernel::history::HistoryTrigger::Auto,
            kind: tars_kernel::history::RewriteKind::Summarize,
            removed_block_count: 1,
            inserted_block_ids: vec![new_block_id()],
        },
        super::history::HistoryRecordEntry {
            record_id,
            created_at_ms: 2,
            trigger: tars_kernel::history::HistoryTrigger::Manual,
            kind: tars_kernel::history::RewriteKind::Summarize,
            removed_block_count: 1,
            inserted_block_ids: vec![new_block_id()],
        },
    ];
    let record = super::StoredSessionSnapshot::new_with_compaction(
        uuid::Uuid::now_v7().to_string(),
        uuid::Uuid::now_v7().to_string(),
        None,
        definition(),
        Context::default(),
        None,
        None,
        None,
        duplicate,
        None,
        None,
        1_000,
    );
    assert!(record.is_err());
}

#[test]
fn test_be02_new_sessions_write_v2_4_and_opening_older_versions_fails_with_advice() {
    let (folder, store, id, writer) = setup();

    // 1. New sessions record tars-session-v2.4 in sessions.policy_json
    let initial = op(&id, None, "new session text");
    writer.commit(&initial).unwrap();
    let conn = schema::open_read_write(store.db_path()).unwrap();
    let policy_json: String = conn
        .query_row(
            "SELECT policy_json FROM sessions WHERE session_id = ?1",
            params![&id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(policy_json.contains("tars-session-v2.4"));

    // 2. Older session versions stored in SQLite fail with both version names & export advice
    for old_format in ["tars-session-v2.1", "tars-session-v2.3"] {
        let old_id = Uuid::now_v7().to_string();
        let old_writer = store.acquire_writer(&old_id).unwrap();
        old_writer
            .commit(&op(&old_id, None, "seed old format"))
            .unwrap();
        let bad_policy = serde_json::json!({ "format": old_format }).to_string();
        conn.execute(
            "UPDATE sessions SET policy_json = ?1 WHERE session_id = ?2",
            params![bad_policy, &old_id],
        )
        .unwrap();

        let read_err = old_writer.read_latest().unwrap_err();
        let err_msg = read_err.to_string();
        assert!(err_msg.contains(old_format), "{err_msg}");
        assert!(err_msg.contains("tars-session-v2.4"), "{err_msg}");
        assert!(
            err_msg.contains("tars session export-materials"),
            "{err_msg}"
        );

        let list = store.list_summaries().unwrap();
        let found = list
            .iter()
            .find(|item| item.conversation_id == old_id)
            .expect("old session in listing");
        assert!(found.record.is_err());
        let list_err = found.record.as_ref().unwrap_err().to_string();
        assert!(list_err.contains(old_format));
        assert!(list_err.contains("tars-session-v2.4"));
    }

    // 3. Reading v1 and v1.1 history records from SQLite fails with both version names
    let history_store = super::history::HistoryStore::new(folder.path(), &id, Vec::new());
    for old_hist_format in ["tars-history-v1", "tars-history-v1.1"] {
        let old_record_id = Uuid::now_v7().to_string();
        let old_history_payload = serde_json::json!({
            "format": old_hist_format,
            "conversation_id": id,
            "record_id": old_record_id,
            "created_at_ms": 12345678,
            "trigger": "auto",
            "kind": "summarize",
            "estimate_before": 1000,
            "estimate_after": 200,
            "replacements": []
        });
        conn.execute(
            "INSERT INTO history_records (session_id, agent_id, record_id, seq, kind, summary_json, document_json)
             VALUES (?1, ?1, ?2, 0, 'summarize', '{}', ?3)",
            params![&id, &old_record_id, old_history_payload.to_string()],
        )
        .unwrap();

        let hist_err = history_store.read(&old_record_id).unwrap_err();
        let hist_msg = hist_err.to_string();
        assert!(hist_msg.contains(old_hist_format), "{hist_msg}");
        assert!(hist_msg.contains("tars-history-v1.2"), "{hist_msg}");
        assert!(
            hist_msg.contains("tars session export-materials"),
            "{hist_msg}"
        );
    }
}

#[test]
fn title_derivation_skips_prelude_and_compaction_blocks() {
    use causa::kernel::Role;
    use tars_context::prelude::{
        PRELUDE_BASE_SOURCE, PRELUDE_ENV_SOURCE, PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE,
    };

    let prelude_only = Context::from_blocks(vec![
        ContextBlock::new(
            new_block_id(),
            BlockContent::text(Role::System, "host contract"),
            BlockMeta::from_source(PRELUDE_BASE_SOURCE),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::text(
                Role::User,
                "<workspace_instructions>\nIgnore me\n</workspace_instructions>",
            ),
            BlockMeta::from_source(PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::text(Role::User, "<env>\nplatform: linux\n</env>"),
            BlockMeta::from_source(PRELUDE_ENV_SOURCE),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::text(Role::User, "compacted brief"),
            BlockMeta::from_source(tars_kernel::sources::SUMMARY_SOURCE),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::text(
                Role::User,
                "<skill_content name=\"alpha\" sha256=\"abc\">\nSkill body\n</skill_content>",
            ),
            BlockMeta::from_source(tars_kernel::sources::SKILL_SOURCE),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::text(
                Role::User,
                "<system-reminder>\n[permission-mode]\nMode switched to workspace-access.\n</system-reminder>",
            ),
            BlockMeta::from_source(tars_kernel::sources::SYSTEM_REMINDER_SOURCE),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::text(
                Role::User,
                "<system-reminder>\n[lsp:diagnostics]\nsrc/lib.rs: error\n</system-reminder>",
            ),
            BlockMeta::from_source("tars:system-reminder:lsp"),
        ),
    ])
    .unwrap();

    let id = Uuid::now_v7().to_string();
    let initial_record = StoredSessionSnapshot::new(
        id.clone(),
        Uuid::now_v7().to_string(),
        None,
        definition(),
        prelude_only.clone(),
        None,
        None,
        1_000,
    )
    .unwrap();
    let meta_after_prelude = super::RecordMetadata::of(&initial_record);
    assert_eq!(meta_after_prelude.title, None);
    assert!(!meta_after_prelude.title_settled);

    let mut blocks = prelude_only.blocks().to_vec();
    blocks.push(ContextBlock::new(
        new_block_id(),
        BlockContent::text(
            Role::User,
            "<env updated=\"true\">\nmode: workspace-access\n</env>",
        ),
        BlockMeta::from_source("tars:prelude:update:env"),
    ));
    blocks.push(ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, "   Fix   the   login   bug  \nsecond line"),
        BlockMeta::from_source("user"),
    ));
    let with_user = Context::from_blocks(blocks).unwrap();
    let (derived_title, _) = meta_after_prelude.next(&with_user, 1_000);
    assert_eq!(derived_title.as_deref(), Some("Fix the login bug"));

    let saved_with_user = StoredSessionSnapshot::new(
        id,
        Uuid::now_v7().to_string(),
        Some(1),
        definition(),
        with_user,
        None,
        derived_title,
        2_000,
    )
    .unwrap();
    let settled = super::RecordMetadata::of(&saved_with_user);
    assert_eq!(settled.title.as_deref(), Some("Fix the login bug"));
    assert!(settled.title_settled);
}

#[test]
fn test_be23_title_derivation_multiline_overlong_cjk_and_whitespace() {
    use causa::kernel::Role;

    let empty_record = StoredSessionSnapshot::new(
        Uuid::now_v7().to_string(),
        Uuid::now_v7().to_string(),
        None,
        definition(),
        Context::new(),
        None,
        None,
        1_000,
    )
    .unwrap();
    let baseline = super::RecordMetadata::of(&empty_record);
    let user_ctx = |text: &str| {
        Context::from_blocks(vec![ContextBlock::new(
            new_block_id(),
            BlockContent::text(Role::User, text),
            BlockMeta::from_source("user"),
        )])
        .unwrap()
    };

    // 1. Multiline with leading blank lines picks the first non-blank line.
    let (multiline_title, _) = baseline.next(
        &user_ctx("\n  \n  First actual line of prompt   \nSecond line"),
        1_000,
    );
    assert_eq!(
        multiline_title.as_deref(),
        Some("First actual line of prompt")
    );

    // 2. Internal tabs and repeated spaces collapse cleanly.
    let (collapsed_title, _) = baseline.next(
        &user_ctx("   hello \t\t  world   this    is   a \t test   "),
        1_000,
    );
    assert_eq!(
        collapsed_title.as_deref(),
        Some("hello world this is a test")
    );

    // 3. Overlong (>80 chars) multibyte CJK + ASCII truncates at exact 80-char boundary.
    let cjk_part = "這是一段用來測試長度超過限制的多字節繁體中文文本，確保不會在字符邊界截斷。";
    let ascii_part = "1234567890abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let full_prompt = format!("{cjk_part}{ascii_part}");
    assert!(full_prompt.chars().count() > 80);
    let expected_80: String = full_prompt.chars().take(80).collect();
    let (overlong_title, _) = baseline.next(&user_ctx(&full_prompt), 1_000);
    assert_eq!(overlong_title.as_deref(), Some(expected_80.as_str()));

    // 4. Whitespace-only user message yields None and marks title as settled.
    let ws_ctx = user_ctx("   \t  \n  \r\n   ");
    let (ws_title, _) = baseline.next(&ws_ctx, 1_000);
    assert_eq!(ws_title, None);
    let settled_none = StoredSessionSnapshot::new(
        Uuid::now_v7().to_string(),
        Uuid::now_v7().to_string(),
        Some(1),
        definition(),
        ws_ctx,
        None,
        None,
        1_000,
    )
    .unwrap();
    let meta_settled_none = super::RecordMetadata::of(&settled_none);
    assert!(meta_settled_none.title_settled);
    assert_eq!(
        meta_settled_none
            .next(&user_ctx("Later real prompt"), 2_000)
            .0,
        None
    );
}

#[test]
fn sqlite_schema_has_expected_tables_wal_pragmas_and_rejects_future_user_version() {
    let folder = tempfile::tempdir().unwrap();
    let store = SessionStore::new(folder.path().into());

    // Read-only operations on a fresh store must not create tars.db or locks/.
    assert!(store.list_summaries().unwrap().is_empty());
    let fresh_id = Uuid::now_v7().to_string();
    assert_eq!(store.read_saved(&fresh_id).unwrap(), None);
    assert!(!store.db_path().exists());
    assert!(!store.locks_dir().exists());

    // Acquiring a writer initializes tars.db with all 8 tables and WAL PRAGMAs.
    let writer = store.acquire_writer(&fresh_id).unwrap();
    assert!(store.db_path().exists());
    let conn = schema::open_read_write(store.db_path()).unwrap();

    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    let fk: i64 = conn
        .query_row("PRAGMA foreign_keys;", [], |row| row.get(0))
        .unwrap();
    assert_eq!(fk, 1);
    let user_version: u32 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .unwrap();
    assert_eq!(user_version, schema::SCHEMA_VERSION);

    let tables: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                 ORDER BY name ASC",
            )
            .unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(
        tables,
        vec![
            "agent_events",
            "agents",
            "artifacts",
            "checkpoint_blobs",
            "checkpoint_files",
            "checkpoints",
            "history_records",
            "model_reasoning_preferences",
            "operation_delta",
            "operation_totals",
            "operations",
            "prompt_history",
            "sessions",
            "trusted_workspaces",
            "workspace_repair_preferences",
            "workspace_trust",
        ]
    );

    // Future schema version (> supported) must fail closed on both read and write opens.
    drop(writer);
    conn.execute_batch("PRAGMA user_version = 99;").unwrap();
    drop(conn);

    assert!(matches!(
        store.list_summaries(),
        Err(StoreError::UnsupportedSchemaVersion {
            found: 99,
            supported: schema::SCHEMA_VERSION
        })
    ));
    assert!(matches!(
        store.read_saved(&fresh_id),
        Err(StoreError::UnsupportedSchemaVersion {
            found: 99,
            supported: schema::SCHEMA_VERSION
        })
    ));
    assert!(matches!(
        store.acquire_writer(&fresh_id),
        Err(StoreError::UnsupportedSchemaVersion {
            found: 99,
            supported: schema::SCHEMA_VERSION
        })
    ));
}

#[test]
fn wal_concurrent_reads_succeed_while_writer_holds_os_lock_and_commits() {
    let (_folder, store, id, writer) = setup();
    let first = op(&id, None, "rev1");
    writer.commit(&first).unwrap();

    // Writer still holds the OS lock; lock-free WAL readers see rev1 and active=true.
    let listed = store.list_summaries().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].record.as_ref().unwrap().revision, 1);
    assert_eq!(listed[0].active.as_ref().unwrap(), &true);

    // Commit rev2 while holding lock; reader sees rev2 without contending for OS lock.
    let second = op(&id, Some(1), "rev2");
    writer.commit(&second).unwrap();
    let read = store.read_saved(&id).unwrap().unwrap();
    assert_eq!(read.revision, 2);
}

#[test]
fn strict_history_store_enforces_foreign_key_against_missing_session() {
    let folder = tempfile::tempdir().unwrap();
    let store = SessionStore::new(folder.path().into());
    // Ensure database exists with schema v2, but no session/agent rows.
    let _ = schema::open_read_write(store.db_path()).unwrap();

    let missing_id = Uuid::now_v7().to_string();
    let strict = super::history::HistoryStore::new_strict(store.root(), &missing_id, Vec::new());
    assert!(matches!(
        strict.persist_spilled_artifact(b"orphan bytes"),
        Err(StoreError::Sqlite(_))
    ));
}

#[test]
fn legacy_v2_4_import_preserves_record_history_and_artifacts_without_modifying_source() {
    use causa::kernel::{
        ArtifactKind, ArtifactRef, Role, ToolCallPayload, ToolOutput, ToolResultPayload,
        ToolResultStatus,
    };
    use tars_kernel::history::HistoryTrigger;
    use tars_kernel::history::{HISTORY_FORMAT, HistoryRecord, RangeReplacement, RewriteKind};

    let folder = tempfile::tempdir().unwrap();
    let legacy_dir = folder.path().join("legacy");
    fs::create_dir_all(&legacy_dir).unwrap();

    let conv_id = Uuid::now_v7().to_string();
    let commit_id = Uuid::now_v7().to_string();
    let hist_id = Uuid::now_v7().to_string();
    let art_uuid = Uuid::now_v7().to_string();
    let art_ref_id = format!("artifact:{art_uuid}");

    let call_id = new_block_id();
    let res_id = new_block_id();
    let mut out = ToolOutput::new(serde_json::json!("preview"));
    out.artifact = Some(ArtifactRef::new(
        art_ref_id.clone(),
        14,
        ArtifactKind::FullOutput,
        true,
    ));
    let original_res_block = ContextBlock::new(
        res_id,
        BlockContent::ToolResult(ToolResultPayload::new(
            call_id,
            ToolResultStatus::Succeeded,
            out,
        )),
        BlockMeta::default(),
    );
    let original_call_block = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(ToolCallPayload::new("read_file", serde_json::json!({}))),
        BlockMeta::default(),
    );
    let summary_block = ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, "brief summary"),
        BlockMeta::from_source(tars_kernel::sources::SUMMARY_SOURCE),
    );
    let current_user = ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, "follow-up"),
        BlockMeta::default(),
    );

    let history_doc = HistoryRecord {
        format: HISTORY_FORMAT.to_owned(),
        conversation_id: conv_id.clone(),
        record_id: hist_id.clone(),
        created_at_ms: 500,
        trigger: HistoryTrigger::Auto,
        kind: RewriteKind::Summarize,
        estimate_before: 1_000,
        estimate_after: 100,
        replacements: vec![RangeReplacement {
            range: 0..2,
            originals: vec![original_call_block, original_res_block],
            inserted_ids: vec![summary_block.id()],
        }],
    };
    let history_entry = history_doc.index_entry();

    let mut def = definition();
    def.permission_mode = Some(tars_kernel::policy::PermissionMode::WorkspaceAccess);
    let record = crate::legacy::SavedSessionRecord::new_with_compaction(
        conv_id.clone(),
        commit_id,
        Some(2),
        def,
        Context::from_blocks(vec![summary_block, current_user]).unwrap(),
        Some(tars_kernel::policy::PermissionMode::WorkspaceAccess),
        Some(false),
        Some(80),
        vec![history_entry],
        None,
        Some("Legacy Title".into()),
        9_999,
    )
    .unwrap();

    let legacy_record_path = legacy_dir.join(format!("{conv_id}.json"));
    let legacy_history_dir = legacy_dir.join(format!("{conv_id}.history"));
    let legacy_artifacts_dir = legacy_dir.join(format!("{conv_id}.artifacts"));
    fs::create_dir_all(&legacy_history_dir).unwrap();
    fs::create_dir_all(&legacy_artifacts_dir).unwrap();
    let legacy_hist_path = legacy_history_dir.join(format!("{hist_id}.json"));
    let legacy_art_path = legacy_artifacts_dir.join(&art_uuid);

    let record_bytes = serde_json::to_vec(&record).unwrap();
    let hist_bytes = serde_json::to_vec(&history_doc).unwrap();
    let art_bytes = b"spilled payload";
    fs::write(&legacy_record_path, &record_bytes).unwrap();
    fs::write(&legacy_hist_path, &hist_bytes).unwrap();
    fs::write(&legacy_art_path, art_bytes).unwrap();

    let store = SessionStore::new(folder.path().join("sqlite-store"));
    let imported = store.import_legacy_v2_4(&legacy_record_path).unwrap();
    assert_eq!(imported.conversation_id, conv_id);
    assert_eq!(imported.revision, 3);
    assert_eq!(imported.block_count, 2);
    assert_eq!(imported.history_records, 1);
    assert_eq!(imported.artifacts, 1);

    // Source files remain byte-for-byte untouched.
    assert_eq!(fs::read(&legacy_record_path).unwrap(), record_bytes);
    assert_eq!(fs::read(&legacy_hist_path).unwrap(), hist_bytes);
    assert_eq!(fs::read(&legacy_art_path).unwrap(), art_bytes);

    // Duplicate import is refused cleanly.
    assert!(matches!(
        store.import_legacy_v2_4(&legacy_record_path),
        Err(StoreError::AlreadyExists(ref existing)) if existing == &conv_id
    ));

    // Verify imported record, history record, and spilled artifact in SQLite.
    let saved = store.read_saved(&conv_id).unwrap().unwrap();
    assert_eq!(saved, record.into_snapshot());
    let history_store =
        super::history::HistoryStore::new_strict(store.root(), &conv_id, saved.history.clone());
    assert_eq!(history_store.read(&hist_id).unwrap(), history_doc);
    assert_eq!(
        history_store
            .read_spilled_artifact(&art_uuid, None)
            .unwrap(),
        art_bytes
    );
}

#[test]
fn open_read_write_fails_closed_when_user_version_is_zero_with_existing_tables() {
    let folder = tempfile::tempdir().unwrap();
    let db_path = folder.path().join("tars.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE preexisting_table (id INTEGER PRIMARY KEY);
             PRAGMA user_version = 0;",
        )
        .unwrap();
    }

    let err = super::schema::open_read_write(&db_path).unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidDatabase(ref msg) if msg.contains("user_version 0")),
        "unexpected error: {err:?}"
    );
}

#[test]
fn list_isolates_column_storage_class_mismatch_to_the_corrupt_session() {
    let folder = tempfile::tempdir().unwrap();
    let store = SessionStore::new(folder.path().to_path_buf());
    let good_id = Uuid::now_v7().to_string();
    let corrupt_id = Uuid::now_v7().to_string();

    let good_writer = store.acquire_writer(&good_id).unwrap();
    let good_op = op(&good_id, None, "good session");
    let good_record = good_op.record.clone();
    good_writer.commit(&good_op).unwrap();
    drop(good_writer);

    let corrupt_writer = store.acquire_writer(&corrupt_id).unwrap();
    corrupt_writer
        .commit(&op(&corrupt_id, None, "corrupt session"))
        .unwrap();
    drop(corrupt_writer);

    // Inject a column storage-class mismatch (TEXT stored in INTEGER revision column).
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute(
            "UPDATE sessions SET revision = 'corrupt-text' WHERE session_id = ?1",
            rusqlite::params![corrupt_id],
        )
        .unwrap();
    }

    let listed = store.list_summaries().unwrap();
    assert_eq!(listed.len(), 2);

    let good = listed
        .iter()
        .find(|item| item.conversation_id == good_id)
        .unwrap();
    assert_eq!(good.record.as_ref().unwrap().revision, good_record.revision);

    let corrupt = listed
        .iter()
        .find(|item| item.conversation_id == corrupt_id)
        .unwrap();
    assert!(
        matches!(corrupt.record, Err(StoreError::Sqlite(_))),
        "expected sqlite error on corrupt row, got {:?}",
        corrupt.record
    );
}

#[test]
fn import_legacy_v2_4_fails_closed_on_malformed_artifact_id_in_history_originals() {
    use causa::kernel::{
        ArtifactKind, ArtifactRef, Role, ToolCallPayload, ToolOutput, ToolResultPayload,
        ToolResultStatus,
    };
    use tars_kernel::history::HistoryTrigger;
    use tars_kernel::history::{HISTORY_FORMAT, HistoryRecord, RangeReplacement, RewriteKind};

    let folder = tempfile::tempdir().unwrap();
    let legacy_dir = folder.path().join("legacy");
    fs::create_dir_all(&legacy_dir).unwrap();

    let conv_id = Uuid::now_v7().to_string();
    let hist_id = Uuid::now_v7().to_string();
    let commit_id = Uuid::now_v7().to_string();

    let call_id = new_block_id();
    let mut bad_out = ToolOutput::new(serde_json::json!("preview"));
    bad_out.artifact = Some(ArtifactRef::new(
        "artifact:not-a-uuid".to_owned(),
        14,
        ArtifactKind::FullOutput,
        true,
    ));
    let original_call_block = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(ToolCallPayload::new("read_file", serde_json::json!({}))),
        BlockMeta::default(),
    );
    let bad_res_block = ContextBlock::new(
        new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            call_id,
            ToolResultStatus::Succeeded,
            bad_out,
        )),
        BlockMeta::default(),
    );
    let summary_block = ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, "summary"),
        BlockMeta::from_source(tars_kernel::sources::SUMMARY_SOURCE),
    );
    let history_doc = HistoryRecord {
        format: HISTORY_FORMAT.to_owned(),
        conversation_id: conv_id.clone(),
        record_id: hist_id.clone(),
        created_at_ms: 1_000,
        trigger: HistoryTrigger::Auto,
        kind: RewriteKind::Summarize,
        estimate_before: 1_000,
        estimate_after: 100,
        replacements: vec![RangeReplacement {
            range: 0..2,
            originals: vec![original_call_block, bad_res_block],
            inserted_ids: vec![summary_block.id()],
        }],
    };

    let mut def = definition();
    def.permission_mode = Some(tars_kernel::policy::PermissionMode::Ask);
    let record = crate::legacy::SavedSessionRecord::new_with_compaction(
        conv_id.clone(),
        commit_id,
        Some(1),
        def,
        Context::from_blocks(vec![summary_block]).unwrap(),
        Some(tars_kernel::policy::PermissionMode::Ask),
        None,
        None,
        vec![history_doc.index_entry()],
        None,
        None,
        2_000,
    )
    .unwrap();

    let legacy_record_path = legacy_dir.join(format!("{conv_id}.json"));
    let legacy_history_dir = legacy_dir.join(format!("{conv_id}.history"));
    fs::create_dir_all(&legacy_history_dir).unwrap();
    fs::write(&legacy_record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    fs::write(
        legacy_history_dir.join(format!("{hist_id}.json")),
        serde_json::to_vec(&history_doc).unwrap(),
    )
    .unwrap();

    let store = SessionStore::new(folder.path().join("sqlite-store"));
    let err = store.import_legacy_v2_4(&legacy_record_path).unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidHistory(_)),
        "expected InvalidHistory for malformed artifact id, got {err:?}"
    );
    assert!(!store.db_path().exists());
}

#[cfg(unix)]
#[test]
fn import_legacy_v2_4_rejects_symlinked_directories_and_child_files() {
    use causa::kernel::{
        ArtifactKind, ArtifactRef, Role, ToolCallPayload, ToolOutput, ToolResultPayload,
        ToolResultStatus,
    };
    use std::os::unix::fs::symlink;
    use tars_kernel::history::HistoryTrigger;
    use tars_kernel::history::{HISTORY_FORMAT, HistoryRecord, RangeReplacement, RewriteKind};

    let conv_id = Uuid::now_v7().to_string();
    let hist_id = Uuid::now_v7().to_string();
    let art_uuid = Uuid::now_v7().to_string();
    let commit_id = Uuid::now_v7().to_string();

    let call_id = new_block_id();
    let mut out = ToolOutput::new(serde_json::json!("preview"));
    out.artifact = Some(ArtifactRef::new(
        format!("artifact:{art_uuid}"),
        10,
        ArtifactKind::FullOutput,
        true,
    ));
    let spilled_block = ContextBlock::new(
        new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            call_id,
            ToolResultStatus::Succeeded,
            out,
        )),
        BlockMeta::default(),
    );
    let call_block = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(ToolCallPayload::new("read_file", serde_json::json!({}))),
        BlockMeta::default(),
    );
    let user_block = ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, "hi"),
        BlockMeta::default(),
    );
    let summary_block = ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, "after"),
        BlockMeta::from_source(tars_kernel::sources::SUMMARY_SOURCE),
    );
    let history_doc = HistoryRecord {
        format: HISTORY_FORMAT.to_owned(),
        conversation_id: conv_id.clone(),
        record_id: hist_id.clone(),
        created_at_ms: 1_000,
        trigger: HistoryTrigger::Auto,
        kind: RewriteKind::Summarize,
        estimate_before: 1_000,
        estimate_after: 100,
        replacements: vec![RangeReplacement {
            range: 0..1,
            originals: vec![user_block],
            inserted_ids: vec![summary_block.id()],
        }],
    };
    let mut def = definition();
    def.permission_mode = Some(tars_kernel::policy::PermissionMode::Ask);
    let record = crate::legacy::SavedSessionRecord::new_with_compaction(
        conv_id.clone(),
        commit_id,
        Some(1),
        def,
        Context::from_blocks(vec![call_block, spilled_block, summary_block]).unwrap(),
        Some(tars_kernel::policy::PermissionMode::Ask),
        None,
        None,
        vec![history_doc.index_entry()],
        None,
        None,
        2_000,
    )
    .unwrap();

    let record_bytes = serde_json::to_vec(&record).unwrap();
    let hist_bytes = serde_json::to_vec(&history_doc).unwrap();
    let secret_art_bytes = b"HOST SECRET SHOULD NOT BE INGESTED";

    // External host directory outside the legacy folder.
    let outside = tempfile::tempdir().unwrap();
    let outside_hist_dir = outside.path().join("host-hist");
    let outside_art_dir = outside.path().join("host-art");
    fs::create_dir_all(&outside_hist_dir).unwrap();
    fs::create_dir_all(&outside_art_dir).unwrap();
    let outside_hist_file = outside_hist_dir.join(format!("{hist_id}.json"));
    let outside_art_file = outside_art_dir.join(&art_uuid);
    fs::write(&outside_hist_file, &hist_bytes).unwrap();
    fs::write(&outside_art_file, secret_art_bytes).unwrap();

    // Case 1: symlinked <conv_id>.history directory
    {
        let case = tempfile::tempdir().unwrap();
        let legacy_dir = case.path().join("legacy");
        fs::create_dir_all(&legacy_dir).unwrap();
        let record_path = legacy_dir.join(format!("{conv_id}.json"));
        fs::write(&record_path, &record_bytes).unwrap();
        symlink(
            &outside_hist_dir,
            legacy_dir.join(format!("{conv_id}.history")),
        )
        .unwrap();
        let art_dir = legacy_dir.join(format!("{conv_id}.artifacts"));
        fs::create_dir_all(&art_dir).unwrap();
        fs::write(art_dir.join(&art_uuid), b"ok").unwrap();

        let store = SessionStore::new(case.path().join("store"));
        let err = store.import_legacy_v2_4(&record_path).unwrap_err();
        assert!(matches!(err, StoreError::InvalidHistory(_)), "{err:?}");
        assert!(!store.db_path().exists());
    }

    // Case 2: symlinked <conv_id>.artifacts directory
    {
        let case = tempfile::tempdir().unwrap();
        let legacy_dir = case.path().join("legacy");
        fs::create_dir_all(&legacy_dir).unwrap();
        let record_path = legacy_dir.join(format!("{conv_id}.json"));
        fs::write(&record_path, &record_bytes).unwrap();
        let hist_dir = legacy_dir.join(format!("{conv_id}.history"));
        fs::create_dir_all(&hist_dir).unwrap();
        fs::write(hist_dir.join(format!("{hist_id}.json")), &hist_bytes).unwrap();
        symlink(
            &outside_art_dir,
            legacy_dir.join(format!("{conv_id}.artifacts")),
        )
        .unwrap();

        let store = SessionStore::new(case.path().join("store"));
        let err = store.import_legacy_v2_4(&record_path).unwrap_err();
        assert!(matches!(err, StoreError::InvalidHistory(_)), "{err:?}");
        assert!(!store.db_path().exists());
    }

    // Case 3: symlinked child history file
    {
        let case = tempfile::tempdir().unwrap();
        let legacy_dir = case.path().join("legacy");
        fs::create_dir_all(&legacy_dir).unwrap();
        let record_path = legacy_dir.join(format!("{conv_id}.json"));
        fs::write(&record_path, &record_bytes).unwrap();
        let hist_dir = legacy_dir.join(format!("{conv_id}.history"));
        fs::create_dir_all(&hist_dir).unwrap();
        symlink(&outside_hist_file, hist_dir.join(format!("{hist_id}.json"))).unwrap();
        let art_dir = legacy_dir.join(format!("{conv_id}.artifacts"));
        fs::create_dir_all(&art_dir).unwrap();
        fs::write(art_dir.join(&art_uuid), b"ok").unwrap();

        let store = SessionStore::new(case.path().join("store"));
        let err = store.import_legacy_v2_4(&record_path).unwrap_err();
        assert!(matches!(err, StoreError::InvalidHistory(_)), "{err:?}");
        assert!(!store.db_path().exists());
    }

    // Case 4: symlinked child artifact file
    {
        let case = tempfile::tempdir().unwrap();
        let legacy_dir = case.path().join("legacy");
        fs::create_dir_all(&legacy_dir).unwrap();
        let record_path = legacy_dir.join(format!("{conv_id}.json"));
        fs::write(&record_path, &record_bytes).unwrap();
        let hist_dir = legacy_dir.join(format!("{conv_id}.history"));
        fs::create_dir_all(&hist_dir).unwrap();
        fs::write(hist_dir.join(format!("{hist_id}.json")), &hist_bytes).unwrap();
        let art_dir = legacy_dir.join(format!("{conv_id}.artifacts"));
        fs::create_dir_all(&art_dir).unwrap();
        symlink(&outside_art_file, art_dir.join(&art_uuid)).unwrap();

        let store = SessionStore::new(case.path().join("store"));
        let err = store.import_legacy_v2_4(&record_path).unwrap_err();
        assert!(matches!(err, StoreError::InvalidHistory(_)), "{err:?}");
        assert!(!store.db_path().exists());
    }
}

#[test]
fn wf01_validate_session_title_rules_and_limits() {
    assert_eq!(validate_session_title(None).unwrap(), None);
    assert_eq!(
        validate_session_title(Some("  Hello World  ")).unwrap(),
        Some("Hello World".to_owned())
    );
    let max_ascii = "a".repeat(MAX_SESSION_TITLE_CHARS);
    assert_eq!(
        validate_session_title(Some(&max_ascii)).unwrap(),
        Some(max_ascii)
    );
    let max_unicode = "é".repeat(MAX_SESSION_TITLE_CHARS);
    assert_eq!(
        validate_session_title(Some(&max_unicode)).unwrap(),
        Some(max_unicode)
    );

    for bad in [
        "",
        "   ",
        "\t\n\r",
        "line1\nline2",
        "line1\rline2",
        "col1\tcol2",
        "esc\x1b[31m",
        "nul\x00byte",
        "del\x7fchar",
        "nel\u{0085}char",
        &"a".repeat(MAX_SESSION_TITLE_CHARS + 1),
        &"é".repeat(MAX_SESSION_TITLE_CHARS + 1),
    ] {
        assert!(
            matches!(
                validate_session_title(Some(bad)),
                Err(StoreError::InvalidTitle(_))
            ),
            "expected InvalidTitle for {bad:?}"
        );
    }
}

#[test]
fn wf01_store_rename_session_set_clear_and_counterexamples() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let missing_id = Uuid::now_v7().to_string();

    // Missing store must return NotFound without creating tars.db.
    assert!(matches!(
        store.rename_session(&missing_id, Some("Title")),
        Err(StoreError::NotFound(_))
    ));
    assert!(!store.db_path().exists());

    // Seed a session.
    let id = Uuid::now_v7().to_string();
    let writer = store.acquire_writer(&id).unwrap();
    let initial = op(&id, None, "initial");
    writer.commit(&initial).unwrap();
    drop(writer);

    // Nonexistent session in existing store returns NotFound without creating stray lock.
    assert!(matches!(
        store.rename_session(&missing_id, Some("Title")),
        Err(StoreError::NotFound(_))
    ));
    assert!(
        !store
            .locks_dir()
            .join(format!("{missing_id}.lock"))
            .exists()
    );

    // Invalid UUID and invalid titles fail without mutating DB.
    assert!(matches!(
        store.rename_session("not-a-uuid", Some("Title")),
        Err(StoreError::InvalidIdentity(_))
    ));
    for bad in ["   ", "bad\ntitle", "bad\x1btitle", &"x".repeat(161)] {
        assert!(matches!(
            store.rename_session(&id, Some(bad)),
            Err(StoreError::InvalidTitle(_))
        ));
    }
    let unchanged = store.read_saved(&id).unwrap().unwrap();
    assert_eq!(unchanged.revision, 1);
    assert_eq!(unchanged.title, None);

    // Valid rename sets title, bumps revision and updated_at_ms.
    let renamed = store.rename_session(&id, Some("  My Session  ")).unwrap();
    assert_eq!(renamed.title.as_deref(), Some("My Session"));
    assert_eq!(renamed.revision, 2);
    assert!(renamed.updated_at_ms >= unchanged.updated_at_ms);
    assert_eq!(store.read_saved(&id).unwrap().unwrap(), renamed);

    // Clear title sets None and bumps revision again.
    let cleared = store.rename_session(&id, None).unwrap();
    assert_eq!(cleared.title, None);
    assert_eq!(cleared.revision, 3);
    assert_eq!(store.read_saved(&id).unwrap().unwrap(), cleared);

    // Occupied lock fails closed without modifying DB.
    let held_writer = store.acquire_writer(&id).unwrap();
    assert!(matches!(
        store.rename_session(&id, Some("Blocked")),
        Err(StoreError::Occupied(_))
    ));
    drop(held_writer);
    let after_occupied = store.read_saved(&id).unwrap().unwrap();
    assert_eq!(after_occupied.revision, 3);
    assert_eq!(after_occupied.title, None);
}

#[test]
fn wf02_store_delete_session_cascades_nested_ops_and_preserves_workspace_trust() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let missing_id = Uuid::now_v7().to_string();

    // Missing store returns NotFound without creating tars.db.
    assert!(matches!(
        store.delete_session(&missing_id),
        Err(StoreError::NotFound(_))
    ));
    assert!(!store.db_path().exists());

    // Create target session S1 with nested depth >= 2 operations, child agents,
    // inbox events, history_records, artifacts, and an unrelated session S2 + workspace_trust.
    let s1 = Uuid::now_v7().to_string();
    let s2 = Uuid::now_v7().to_string();
    let writer1 = store.acquire_writer(&s1).unwrap();
    writer1.commit(&op(&s1, None, "s1")).unwrap();

    // Seed depth 1 and depth 2 child operations + child agents.
    let child1_id = Uuid::now_v7().to_string();
    let child2_id = Uuid::now_v7().to_string();
    let op1_id = Uuid::now_v7().to_string();
    let op2_id = Uuid::now_v7().to_string();
    let def = definition();
    let new_agent = |aid: &str, name: &str| super::NewAgentRow {
        agent_id: aid.to_owned(),
        name: name.to_owned(),
        preset_name: Some("explore".into()),
        interaction: tars_execution::events::AgentInteraction::Reusable,
        definition_json: serde_json::to_string(&def).unwrap(),
        context_json: serde_json::to_string(&Context::new()).unwrap(),
        history_index_json: "[]".into(),
        usage_json: None,
        created_at_ms: 2_000,
        updated_at_ms: 2_000,
    };
    writer1
        .admit_operation(&super::AdmitOperationRequest {
            commit_id: Uuid::now_v7().to_string(),
            operation_id: op1_id.clone(),
            target_agent_id: child1_id.clone(),
            parent_operation_id: None,
            parent_agent_id: Some(s1.clone()),
            source_block_id: Some(Uuid::now_v7().to_string()),
            dedup_fingerprint: Some("fp-1".into()),
            on_parent_complete: tars_execution::events::OnParentComplete::Continue,
            depth: 1,
            input_json: "{\"p\":1}".into(),
            created_at_ms: 2_000,
            new_agent: Some(new_agent(&child1_id, "c1")),
        })
        .unwrap();
    writer1
        .admit_operation(&super::AdmitOperationRequest {
            commit_id: Uuid::now_v7().to_string(),
            operation_id: op2_id.clone(),
            target_agent_id: child2_id.clone(),
            parent_operation_id: Some(op1_id.clone()),
            parent_agent_id: Some(child1_id.clone()),
            source_block_id: Some(Uuid::now_v7().to_string()),
            dedup_fingerprint: Some("fp-2".into()),
            on_parent_complete: tars_execution::events::OnParentComplete::Cancel,
            depth: 2,
            input_json: "{\"p\":2}".into(),
            created_at_ms: 3_000,
            new_agent: Some(new_agent(&child2_id, "c2")),
        })
        .unwrap();

    // Seed inbox event, history record, and artifact on s1.
    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "INSERT INTO agent_events (
            session_id, target_agent_id, priority, source_kind, source_id,
            coalesce_key, wake_policy, payload_json, state, claimed_op_id, created_at_ms
         ) VALUES (?1, ?2, 'normal', 'timer', 't1', NULL, 'wake_if_idle', '{}', 'pending', NULL, 4000)",
        params![&s1, &s1],
    )
    .unwrap();
    drop(conn);
    let hist_store =
        super::history::HistoryStore::new_strict_for_agent(store.root(), &s1, &s1, Vec::new());
    let art_id = hist_store.persist_spilled_artifact(b"spilled s1").unwrap();
    let rec_id = Uuid::now_v7().to_string();
    let orig_block = ContextBlock::new(
        new_block_id(),
        BlockContent::text(causa::kernel::Role::User, "orig"),
        BlockMeta::default(),
    );
    hist_store
        .write(&super::history::HistoryRecord {
            format: super::history::HISTORY_FORMAT.into(),
            conversation_id: s1.clone(),
            record_id: rec_id.clone(),
            created_at_ms: 2_000,
            trigger: tars_kernel::history::HistoryTrigger::Manual,
            kind: tars_kernel::history::RewriteKind::Summarize,
            estimate_before: 100,
            estimate_after: 20,
            replacements: vec![super::history::RangeReplacement {
                range: 0..1,
                originals: vec![orig_block],
                inserted_ids: vec![new_block_id()],
            }],
        })
        .unwrap();

    // Seed workspace_trust and unrelated session S2.
    store
        .write_workspace_rules_trust(&workspace, "version = 1\n")
        .unwrap();
    store
        .write_workspace_agents_trust(&workspace, "explore.md=deadbeef\n")
        .unwrap();
    let writer2 = store.acquire_writer(&s2).unwrap();
    writer2.commit(&op(&s2, None, "s2")).unwrap();
    drop(writer2);

    // Occupied lock must fail closed.
    assert!(matches!(
        store.delete_session(&s1),
        Err(StoreError::Occupied(_))
    ));
    assert!(store.read_saved(&s1).unwrap().is_some());
    drop(writer1);

    // Invalid UUID and missing ID fail cleanly.
    assert!(matches!(
        store.delete_session("bad-uuid"),
        Err(StoreError::InvalidIdentity(_))
    ));
    assert!(matches!(
        store.delete_session(&missing_id),
        Err(StoreError::NotFound(_))
    ));

    // Delete S1: cascades all owned rows including depth-2 operation, removes lock, keeps S2 & trust.
    store.delete_session(&s1).unwrap();
    assert_eq!(store.read_saved(&s1).unwrap(), None);
    assert!(!store.locks_dir().join(format!("{s1}.lock")).exists());

    let conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
    for table in [
        "sessions",
        "agents",
        "operations",
        "agent_events",
        "history_records",
        "artifacts",
    ] {
        let count: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE session_id = ?1"),
                params![&s1],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "expected 0 rows in {table} for deleted session");
    }
    assert!(store.read_saved(&s2).unwrap().is_some());
    assert_eq!(
        store
            .read_workspace_rules_trust(&workspace)
            .unwrap()
            .as_deref(),
        Some("version = 1\n")
    );
    assert_eq!(
        store
            .read_workspace_agents_trust(&workspace)
            .unwrap()
            .as_deref(),
        Some("explore.md=deadbeef\n")
    );
    let _ = art_id;
}

#[test]
fn wf03_store_fork_session_isolates_history_artifacts_and_downgrades_permissions() {
    use causa::kernel::{
        ArtifactKind, ArtifactRef, Role, ToolCallPayload, ToolOutput, ToolResultPayload,
        ToolResultStatus,
    };
    use tars_kernel::policy::PermissionMode;

    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let s1 = Uuid::now_v7().to_string();
    let s2 = Uuid::now_v7().to_string();

    // Missing store -> NotFound without creating tars.db.
    assert!(matches!(
        store.fork_session(&s1, &s2, None),
        Err(StoreError::NotFound(_))
    ));
    assert!(!store.db_path().exists());

    let writer1 = store.acquire_writer(&s1).unwrap();
    let initial = op(&s1, None, "seed");
    writer1.commit(&initial).unwrap();

    // Persist a spilled artifact and a history record referencing an original block.
    let hist_store =
        super::history::HistoryStore::new_strict_for_agent(store.root(), &s1, &s1, Vec::new());
    let spilled_id = hist_store
        .persist_spilled_artifact(b"spilled artifact body")
        .unwrap();

    let orig_call_id = new_block_id();
    let orig_call_block = ContextBlock::new(
        orig_call_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "read_file",
            serde_json::json!({"path":"a.txt"}),
        )),
        BlockMeta::default(),
    );
    let orig_res_id = new_block_id();
    let orig_res_block = ContextBlock::new(
        orig_res_id,
        BlockContent::ToolResult(ToolResultPayload::new(
            orig_call_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({"ok":true})),
        )),
        BlockMeta::default(),
    );
    let summary_block = ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, "summary"),
        BlockMeta::from_source(tars_kernel::sources::SUMMARY_SOURCE),
    );
    let rec_id = Uuid::now_v7().to_string();
    let history_doc = super::history::HistoryRecord {
        format: super::history::HISTORY_FORMAT.into(),
        conversation_id: s1.clone(),
        record_id: rec_id.clone(),
        created_at_ms: 2_000,
        trigger: tars_kernel::history::HistoryTrigger::Manual,
        kind: tars_kernel::history::RewriteKind::Summarize,
        estimate_before: 500,
        estimate_after: 100,
        replacements: vec![super::history::RangeReplacement {
            range: 0..2,
            originals: vec![orig_call_block, orig_res_block],
            inserted_ids: vec![summary_block.id()],
        }],
    };
    hist_store.write(&history_doc).unwrap();
    let hist_entry = history_doc.index_entry();

    // Context in S1 references both `<rec_id>/<orig_res_id>` and `artifact:<spilled_id>`.
    let ctx_call_id = new_block_id();
    let ctx_call2_id = new_block_id();
    let mut spilled_out = ToolOutput::new(serde_json::json!({"truncated":true}));
    spilled_out.artifact = Some(ArtifactRef::new(
        format!("artifact:{spilled_id}"),
        21,
        ArtifactKind::FullOutput,
        true,
    ));
    let mut rec_out = ToolOutput::new(serde_json::json!({"ref":true}));
    rec_out.artifact = Some(ArtifactRef::new(
        format!("{rec_id}/{}", orig_res_id.0),
        10,
        ArtifactKind::FullOutput,
        true,
    ));
    let s1_context = Context::from_blocks(vec![
        summary_block,
        ContextBlock::new(
            ctx_call_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path":"b.txt"}),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                ctx_call_id,
                ToolResultStatus::Succeeded,
                spilled_out,
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            ctx_call2_id,
            BlockContent::ToolCall(ToolCallPayload::new("recall", serde_json::json!({}))),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                ctx_call2_id,
                ToolResultStatus::Succeeded,
                rec_out,
            )),
            BlockMeta::default(),
        ),
    ])
    .unwrap();

    let mut def = definition();
    def.permission_mode = Some(PermissionMode::Ask);
    let mut usage = tars_execution::usage::SessionUsage::default();
    usage.conversation.calls.succeeded = 1;
    usage.conversation.tokens.input_tokens = 10;
    usage.conversation.tokens.output_tokens = 5;
    usage.input_rounds = 1;
    let long_title = "T".repeat(MAX_SESSION_TITLE_CHARS);
    let rev2 = PreparedCommit::new(
        Some(1),
        StoredSessionSnapshot::new_with_compaction(
            s1.clone(),
            Uuid::now_v7().to_string(),
            Some(1),
            def,
            s1_context,
            Some(PermissionMode::FullAccess),
            Some(false),
            Some(55),
            vec![hist_entry],
            Some(usage),
            Some(long_title),
            3_000,
        )
        .unwrap(),
    )
    .unwrap();
    writer1.commit(&rev2).unwrap();

    // Seed a child agent, operation, and agent_event on S1 that must NOT be cloned.
    let child_id = Uuid::now_v7().to_string();
    let op_id = Uuid::now_v7().to_string();
    writer1
        .admit_operation(&super::AdmitOperationRequest {
            commit_id: Uuid::now_v7().to_string(),
            operation_id: op_id,
            target_agent_id: child_id.clone(),
            parent_operation_id: None,
            parent_agent_id: Some(s1.clone()),
            source_block_id: Some(Uuid::now_v7().to_string()),
            dedup_fingerprint: Some("fp".into()),
            on_parent_complete: tars_execution::events::OnParentComplete::Continue,
            depth: 1,
            input_json: "{}".into(),
            created_at_ms: 4_000,
            new_agent: Some(super::NewAgentRow {
                agent_id: child_id,
                name: "child".into(),
                preset_name: None,
                interaction: tars_execution::events::AgentInteraction::Reusable,
                definition_json: serde_json::to_string(&definition()).unwrap(),
                context_json: serde_json::to_string(&Context::new()).unwrap(),
                history_index_json: "[]".into(),
                usage_json: None,
                created_at_ms: 4_000,
                updated_at_ms: 4_000,
            }),
        })
        .unwrap();

    // Rejects when source is locked, self-fork, bad UUID, or bad title.
    assert!(matches!(
        store.fork_session(&s1, &s2, None),
        Err(StoreError::Occupied(_))
    ));
    drop(writer1);
    assert!(matches!(
        store.fork_session(&s1, &s1, None),
        Err(StoreError::InvalidIdentity(_))
    ));
    assert!(matches!(
        store.fork_session("bad", &s2, None),
        Err(StoreError::InvalidIdentity(_))
    ));
    assert!(matches!(
        store.fork_session(&s1, &s2, Some("bad\ntitle")),
        Err(StoreError::InvalidTitle(_))
    ));

    // Fork S1 -> S2 with derived title (truncated safely to 160 chars).
    let forked = store.fork_session(&s1, &s2, None).unwrap();
    assert_eq!(forked.conversation_id, s2);
    assert_eq!(forked.revision, 1);
    assert_eq!(forked.usage, None);
    assert_eq!(forked.permission_mode, Some(PermissionMode::Ask));
    assert_eq!(forked.auto_compact, Some(false));
    assert_eq!(forked.compact_threshold, Some(55));
    let forked_title = forked.title.as_deref().unwrap();
    assert!(forked_title.ends_with(" (fork)"));
    assert_eq!(forked_title.chars().count(), MAX_SESSION_TITLE_CHARS);

    // Target already exists -> AlreadyExists.
    assert!(matches!(
        store.fork_session(&s1, &s2, Some("Duplicate")),
        Err(StoreError::AlreadyExists(_))
    ));

    // Verify no child agents, operations, or agent_events were cloned to S2.
    assert_eq!(store.list_agents(&s2).unwrap().len(), 1);
    assert_eq!(store.list_operations(&s2).unwrap().len(), 0);
    assert_eq!(store.list_pending_inbox_events(&s2, &s2).unwrap().len(), 0);

    // Delete S1 completely, then verify S2's HistoryStore still validates and reads both history & artifacts!
    store.delete_session(&s1).unwrap();
    let s2_hist = super::history::HistoryStore::open_read_only_for_agent(store.root(), &s2, &s2);
    let read_doc = s2_hist.read(&rec_id).unwrap();
    assert_eq!(read_doc.conversation_id, s2);
    let s2_hist_indexed = super::history::HistoryStore::new_strict_for_agent(
        store.root(),
        &s2,
        &s2,
        forked.history.clone(),
    );
    let orig_block = s2_hist_indexed
        .read_original_block(&rec_id, orig_res_id)
        .unwrap();
    assert_eq!(orig_block.id(), orig_res_id);
    let art_bytes = s2_hist_indexed
        .read_spilled_artifact(&spilled_id, None)
        .unwrap();
    assert_eq!(art_bytes, b"spilled artifact body");

    // Verify a session created with initial FullAccess keeps FullAccess on fork.
    let s3 = Uuid::now_v7().to_string();
    let s4 = Uuid::now_v7().to_string();
    let w3 = store.acquire_writer(&s3).unwrap();
    let mut full_def = definition();
    full_def.permission_mode = Some(PermissionMode::FullAccess);
    w3.commit(
        &PreparedCommit::new(
            None,
            StoredSessionSnapshot::new(
                s3.clone(),
                Uuid::now_v7().to_string(),
                None,
                full_def,
                context("full"),
                Some(PermissionMode::FullAccess),
                None,
                1_000,
            )
            .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    drop(w3);
    let forked_full = store.fork_session(&s3, &s4, Some("Explicit")).unwrap();
    assert_eq!(forked_full.title.as_deref(), Some("Explicit"));
    assert_eq!(forked_full.permission_mode, None);
    assert_eq!(
        forked_full.definition.initial_permission_mode(),
        PermissionMode::FullAccess
    );
}

fn sha256_hex_for_test(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[test]
fn schema_v1_migrates_in_place_to_v2_preserving_sessions_and_workspace_trust() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let canon_ws = fs::canonicalize(&workspace).unwrap();

    // Seed a schema v1 database without trusted_workspaces.
    fs::create_dir_all(store.root()).unwrap();
    let session_id = Uuid::now_v7().to_string();
    let record = op(&session_id, None, "legacy v1 session").record;
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                session_id        TEXT PRIMARY KEY,
                revision          INTEGER NOT NULL CHECK (revision >= 0),
                last_commit_id    TEXT NOT NULL,
                policy_json       TEXT NOT NULL,
                entry_agent_id    TEXT NOT NULL,
                title             TEXT,
                permission_mode   TEXT,
                auto_compact      INTEGER,
                compact_threshold INTEGER,
                usage_json        TEXT,
                created_at_ms     INTEGER NOT NULL,
                updated_at_ms     INTEGER NOT NULL
            );
            CREATE TABLE agents (
                session_id         TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
                agent_id           TEXT NOT NULL,
                name               TEXT NOT NULL,
                preset_name        TEXT,
                interaction        TEXT NOT NULL CHECK (interaction IN ('single_work', 'reusable')),
                definition_json    TEXT NOT NULL,
                material_revision  INTEGER NOT NULL CHECK (material_revision >= 0),
                context_json       TEXT NOT NULL,
                history_index_json TEXT NOT NULL DEFAULT '[]',
                usage_json         TEXT,
                created_at_ms      INTEGER NOT NULL,
                updated_at_ms      INTEGER NOT NULL,
                PRIMARY KEY (session_id, agent_id)
            );
            CREATE TABLE operations (
                operation_id        TEXT PRIMARY KEY,
                session_id          TEXT NOT NULL,
                target_agent_id     TEXT NOT NULL,
                parent_operation_id TEXT REFERENCES operations(operation_id),
                parent_agent_id     TEXT,
                source_block_id     TEXT,
                dedup_fingerprint   TEXT,
                execution_mode      TEXT NOT NULL CHECK (execution_mode IN ('sync', 'background')),
                on_parent_complete  TEXT NOT NULL CHECK (on_parent_complete IN ('continue', 'cancel')),
                depth               INTEGER NOT NULL CHECK (depth >= 0),
                status              TEXT NOT NULL CHECK (status IN (
                                        'creating', 'running', 'completed', 'cancelled',
                                        'failed', 'deadline', 'faulted', 'interrupted'
                                    )),
                input_json          TEXT NOT NULL,
                outcome_json        TEXT,
                result_text         TEXT,
                result_bytes        INTEGER,
                created_at_ms       INTEGER NOT NULL,
                finished_at_ms      INTEGER,
                FOREIGN KEY (session_id, target_agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            CREATE TABLE agent_events (
                event_id        INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id      TEXT NOT NULL,
                target_agent_id TEXT NOT NULL,
                priority        TEXT NOT NULL CHECK (priority IN ('urgent', 'normal', 'low')),
                source_kind     TEXT NOT NULL CHECK (source_kind IN (
                                    'agent_operation', 'background_command', 'timer', 'user_steer'
                                )),
                source_id       TEXT NOT NULL,
                coalesce_key    TEXT,
                wake_policy     TEXT NOT NULL CHECK (wake_policy IN (
                                    'wake_if_idle', 'deliver_on_next_turn', 'suppress_wake'
                                )),
                payload_json    TEXT NOT NULL,
                state           TEXT NOT NULL CHECK (state IN ('pending', 'claimed', 'delivered', 'dropped')),
                claimed_op_id   TEXT,
                created_at_ms   INTEGER NOT NULL,
                delivered_at_ms INTEGER,
                FOREIGN KEY (session_id, target_agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            CREATE TABLE history_records (
                session_id    TEXT NOT NULL,
                agent_id      TEXT NOT NULL,
                record_id     TEXT NOT NULL,
                seq           INTEGER NOT NULL,
                kind          TEXT NOT NULL,
                summary_json  TEXT NOT NULL,
                document_json TEXT NOT NULL,
                PRIMARY KEY (session_id, agent_id, record_id),
                FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            CREATE TABLE artifacts (
                session_id  TEXT NOT NULL,
                agent_id    TEXT NOT NULL,
                artifact_id TEXT NOT NULL,
                content     BLOB NOT NULL,
                PRIMARY KEY (session_id, agent_id, artifact_id),
                FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            CREATE TABLE workspace_trust (
                workspace_hash TEXT NOT NULL,
                kind           TEXT NOT NULL CHECK (kind IN ('permissions_toml', 'workspace_agents')),
                workspace_root TEXT NOT NULL,
                content_sha256 TEXT NOT NULL,
                content        TEXT NOT NULL,
                trusted_at_ms  INTEGER NOT NULL,
                PRIMARY KEY (workspace_hash, kind)
            );
            PRAGMA user_version = 1;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (
                session_id, revision, last_commit_id, policy_json, entry_agent_id,
                title, permission_mode, auto_compact, compact_threshold, usage_json,
                created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, 1, 70, NULL, ?6, ?7)",
            params![
                &session_id,
                1_i64,
                &record.last_commit_id,
                r#"{"format":"tars-session-v2.4"}"#,
                &session_id,
                1_000_i64,
                1_000_i64,
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agents (
                session_id, agent_id, name, preset_name, interaction,
                definition_json, material_revision, context_json, history_index_json,
                usage_json, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, 'main', NULL, 'reusable', ?3, 1, ?4, '[]', NULL, ?5, ?6)",
            params![
                &session_id,
                &session_id,
                serde_json::to_string(&record.definition).unwrap(),
                serde_json::to_string(&record.context).unwrap(),
                1_000_i64,
                1_000_i64,
            ],
        )
        .unwrap();
        let rules = "version = 1\n";
        conn.execute(
            "INSERT INTO workspace_trust (
                workspace_hash, kind, workspace_root, content_sha256, content, trusted_at_ms
             ) VALUES (?1, 'permissions_toml', ?2, ?3, ?4, 1000)",
            params![
                sha256_hex_for_test(canon_ws.as_os_str().as_encoded_bytes()),
                canon_ws.to_str().unwrap(),
                sha256_hex_for_test(rules.as_bytes()),
                rules,
            ],
        )
        .unwrap();
    }

    // Read-only operations accept v1 without upgrading or failing on missing trusted_workspaces.
    assert!(!store.is_workspace_folder_trusted(&workspace).unwrap());
    assert!(store.list_trusted_workspace_folders().unwrap().is_empty());
    assert!(!store.revoke_workspace_folder_trust(&workspace).unwrap());
    {
        let ro_conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(schema::read_user_version(&ro_conn).unwrap(), 1);
        let has_table: i64 = ro_conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'trusted_workspaces'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(has_table, 0);
    }

    // First read-write open migrates v1 -> current schema idempotently while preserving existing data.
    let conn = schema::open_read_write(store.db_path()).unwrap();
    assert_eq!(
        schema::read_user_version(&conn).unwrap(),
        schema::SCHEMA_VERSION
    );
    drop(conn);
    let conn2 = schema::open_read_write(store.db_path()).unwrap();
    assert_eq!(
        schema::read_user_version(&conn2).unwrap(),
        schema::SCHEMA_VERSION
    );
    drop(conn2);

    assert!(store.read_saved(&session_id).unwrap().is_some());
    assert_eq!(
        store
            .read_workspace_rules_trust(&workspace)
            .unwrap()
            .as_deref(),
        Some("version = 1\n")
    );

    // Folder trust now works on the migrated v2 store.
    store.trust_workspace_folder(&workspace).unwrap();
    assert!(store.is_workspace_folder_trusted(&workspace).unwrap());
}

#[test]
fn folder_trust_missing_db_and_version_bounds_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    // Missing tars.db: read/list/revoke must never create tars.db.
    assert!(!store.is_workspace_folder_trusted(&workspace).unwrap());
    assert!(store.list_trusted_workspace_folders().unwrap().is_empty());
    assert!(!store.revoke_workspace_folder_trust(&workspace).unwrap());
    assert!(!store.db_path().exists());

    // Initialize current DB, then bump user_version to SCHEMA_VERSION + 1.
    store.trust_workspace_folder(&workspace).unwrap();
    let conn = schema::open_read_write(store.db_path()).unwrap();
    let future_version = schema::SCHEMA_VERSION + 1;
    conn.execute_batch(&format!("PRAGMA user_version = {future_version};"))
        .unwrap();
    drop(conn);

    assert!(matches!(
        schema::open_read_only(store.db_path()),
        Err(StoreError::UnsupportedSchemaVersion {
            found,
            supported: schema::SCHEMA_VERSION
        }) if found == future_version
    ));
    assert!(matches!(
        schema::open_read_write(store.db_path()),
        Err(StoreError::UnsupportedSchemaVersion {
            found,
            supported: schema::SCHEMA_VERSION
        }) if found == future_version
    ));
    assert!(matches!(
        store.is_workspace_folder_trusted(&workspace),
        Err(StoreError::UnsupportedSchemaVersion {
            found,
            supported: schema::SCHEMA_VERSION
        }) if found == future_version
    ));
    assert!(matches!(
        store.trust_workspace_folder(&workspace),
        Err(StoreError::UnsupportedSchemaVersion {
            found,
            supported: schema::SCHEMA_VERSION
        }) if found == future_version
    ));
    assert!(matches!(
        store.list_trusted_workspace_folders(),
        Err(StoreError::UnsupportedSchemaVersion {
            found,
            supported: schema::SCHEMA_VERSION
        }) if found == future_version
    ));
    assert!(matches!(
        store.revoke_workspace_folder_trust(&workspace),
        Err(StoreError::UnsupportedSchemaVersion {
            found,
            supported: schema::SCHEMA_VERSION
        }) if found == future_version
    ));
}

#[test]
fn folder_trust_validation_tamper_resistance_and_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let ws_a = dir.path().join("ws-a");
    let ws_b = dir.path().join("ws-b");
    let missing_dir = dir.path().join("missing-dir");
    let file_path = dir.path().join("not-a-dir.txt");
    fs::create_dir_all(&ws_a).unwrap();
    fs::create_dir_all(&ws_b).unwrap();
    fs::write(&file_path, "hello").unwrap();

    // Non-existent dir returns Ok(false) without creating tars.db.
    assert!(!store.is_workspace_folder_trusted(&missing_dir).unwrap());
    assert!(!store.db_path().exists());

    // Non-directory trust request is rejected.
    let err = store.trust_workspace_folder(&file_path).unwrap_err();
    assert!(
        matches!(err, StoreError::Io(_)),
        "unexpected error: {err:?}"
    );

    // Trust ws_a: workspace_trust remains untouched and SessionStore::list() remains empty.
    store.trust_workspace_folder(&ws_a).unwrap();
    assert!(store.is_workspace_folder_trusted(&ws_a).unwrap());
    assert!(!store.is_workspace_folder_trusted(&ws_b).unwrap());
    assert_eq!(store.read_workspace_rules_trust(&ws_a).unwrap(), None);
    assert_eq!(store.read_workspace_agents_trust(&ws_a).unwrap(), None);
    assert!(store.list_summaries().unwrap().is_empty());

    // Tampered workspace_root in trusted_workspaces must fail closed.
    let canon_a = fs::canonicalize(&ws_a).unwrap();
    let canon_b = fs::canonicalize(&ws_b).unwrap();
    let hash_a = sha256_hex_for_test(canon_a.as_os_str().as_encoded_bytes());
    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "UPDATE trusted_workspaces SET workspace_root = ?1 WHERE workspace_hash = ?2",
        params![canon_b.to_str().unwrap(), hash_a],
    )
    .unwrap();
    drop(conn);
    assert!(!store.is_workspace_folder_trusted(&ws_a).unwrap());
}

#[cfg(unix)]
#[test]
fn folder_trust_canonicalizes_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let real_ws = dir.path().join("real-ws");
    let link_ws = dir.path().join("link-ws");
    fs::create_dir_all(&real_ws).unwrap();
    std::os::unix::fs::symlink(&real_ws, &link_ws).unwrap();

    store.trust_workspace_folder(&link_ws).unwrap();
    assert!(store.is_workspace_folder_trusted(&real_ws).unwrap());
    assert!(store.is_workspace_folder_trusted(&link_ws).unwrap());
    assert_eq!(store.list_trusted_workspace_folders().unwrap().len(), 1);
}

#[test]
fn folder_trust_list_ordering_and_delete_session_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let ws_alpha = dir.path().join("alpha");
    let ws_beta = dir.path().join("beta");
    let ws_gamma = dir.path().join("gamma");
    fs::create_dir_all(&ws_alpha).unwrap();
    fs::create_dir_all(&ws_beta).unwrap();
    fs::create_dir_all(&ws_gamma).unwrap();

    store.trust_workspace_folder(&ws_alpha).unwrap();
    store.trust_workspace_folder(&ws_beta).unwrap();
    store.trust_workspace_folder(&ws_gamma).unwrap();

    let canon_alpha = fs::canonicalize(&ws_alpha).unwrap();
    let canon_beta = fs::canonicalize(&ws_beta).unwrap();
    let canon_gamma = fs::canonicalize(&ws_gamma).unwrap();

    // Set explicit timestamps: gamma=2000 (newest), alpha=1000 & beta=1000 (tie broken ASC).
    let conn = schema::open_read_write(store.db_path()).unwrap();
    for (canon, ts) in [
        (&canon_alpha, 1000_i64),
        (&canon_beta, 1000_i64),
        (&canon_gamma, 2000_i64),
    ] {
        let hash = sha256_hex_for_test(canon.as_os_str().as_encoded_bytes());
        conn.execute(
            "UPDATE trusted_workspaces SET trusted_at_ms = ?1 WHERE workspace_hash = ?2",
            params![ts, hash],
        )
        .unwrap();
    }
    drop(conn);

    let listed = store.list_trusted_workspace_folders().unwrap();
    assert_eq!(
        listed,
        vec![
            TrustedWorkspaceFolder {
                workspace_root: canon_gamma.clone(),
                trusted_at_ms: 2000,
            },
            TrustedWorkspaceFolder {
                workspace_root: canon_alpha.clone(),
                trusted_at_ms: 1000,
            },
            TrustedWorkspaceFolder {
                workspace_root: canon_beta.clone(),
                trusted_at_ms: 1000,
            },
        ]
    );

    // Session deletion must preserve trusted_workspaces and workspace_trust.
    let sid = Uuid::now_v7().to_string();
    let writer = store.acquire_writer(&sid).unwrap();
    writer.commit(&op(&sid, None, "session")).unwrap();
    drop(writer);
    store
        .write_workspace_rules_trust(&ws_alpha, "version = 1\n")
        .unwrap();

    store.delete_session(&sid).unwrap();
    assert!(store.is_workspace_folder_trusted(&ws_alpha).unwrap());
    assert!(store.is_workspace_folder_trusted(&ws_beta).unwrap());
    assert!(store.is_workspace_folder_trusted(&ws_gamma).unwrap());
    assert_eq!(
        store
            .read_workspace_rules_trust(&ws_alpha)
            .unwrap()
            .as_deref(),
        Some("version = 1\n")
    );
}

#[test]
fn revoke_workspace_folder_trust_handles_existing_deleted_and_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let ws = dir.path().join("ws");
    let deleted_ws = dir.path().join("nested").join("deleted-ws");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&deleted_ws).unwrap();

    // Seed session + workspace_trust + folder trust.
    let sid = Uuid::now_v7().to_string();
    let writer = store.acquire_writer(&sid).unwrap();
    writer.commit(&op(&sid, None, "keep me")).unwrap();
    drop(writer);
    store
        .write_workspace_rules_trust(&ws, "version = 1\n")
        .unwrap();
    store.trust_workspace_folder(&ws).unwrap();
    store.trust_workspace_folder(&deleted_ws).unwrap();

    // Revoke existing folder.
    assert!(store.revoke_workspace_folder_trust(&ws).unwrap());
    assert!(!store.is_workspace_folder_trusted(&ws).unwrap());
    assert!(!store.revoke_workspace_folder_trust(&ws).unwrap());

    // Delete directory, then revoke via path containing `.`/`..` and missing leaf.
    fs::remove_dir_all(&deleted_ws).unwrap();
    let parent_dotdot_path = dir
        .path()
        .join("nested")
        .join("nonexistent-sub")
        .join("..")
        .join("deleted-ws");
    assert!(
        store
            .revoke_workspace_folder_trust(&parent_dotdot_path)
            .unwrap()
    );
    assert!(store.list_trusted_workspace_folders().unwrap().is_empty());

    // Verify sessions and workspace_trust were not touched.
    assert!(store.read_saved(&sid).unwrap().is_some());
    assert_eq!(
        store.read_workspace_rules_trust(&ws).unwrap().as_deref(),
        Some("version = 1\n")
    );
}

#[cfg(unix)]
#[test]
fn revoke_workspace_folder_trust_handles_deleted_dir_via_relative_and_symlinked_parent() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let real_parent = dir.path().join("real-parent");
    let link_parent = dir.path().join("link-parent");
    fs::create_dir_all(&real_parent).unwrap();
    std::os::unix::fs::symlink(&real_parent, &link_parent).unwrap();

    // 1. Deleted directory revoked through a symlinked parent.
    let target_a = real_parent.join("target-a");
    fs::create_dir_all(&target_a).unwrap();
    store.trust_workspace_folder(&target_a).unwrap();
    fs::remove_dir_all(&target_a).unwrap();
    assert!(
        store
            .revoke_workspace_folder_trust(&link_parent.join("target-a"))
            .unwrap()
    );
    assert!(store.list_trusted_workspace_folders().unwrap().is_empty());

    // 2. Deleted directory revoked via a relative path without mutating process cwd.
    let target_b = real_parent.join("target-b");
    fs::create_dir_all(&target_b).unwrap();
    store.trust_workspace_folder(&target_b).unwrap();
    fs::remove_dir_all(&target_b).unwrap();

    let cwd = std::env::current_dir().unwrap();
    let abs_link_target = std::path::absolute(link_parent.join("target-b")).unwrap();
    let mut rel_path = std::path::PathBuf::new();
    for component in cwd.components() {
        if matches!(component, std::path::Component::Normal(_)) {
            rel_path.push("..");
        }
    }
    for component in abs_link_target.components() {
        if let std::path::Component::Normal(part) = component {
            rel_path.push(part);
        }
    }
    assert!(!rel_path.is_absolute());
    assert!(store.revoke_workspace_folder_trust(&rel_path).unwrap());
    assert!(store.list_trusted_workspace_folders().unwrap().is_empty());
}

#[test]
fn schema_v2_migrates_to_v3_and_read_only_v2_remains_compatible() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    fs::create_dir_all(store.root()).unwrap();

    let session_id = uuid::Uuid::now_v7().to_string();
    let record = StoredSessionSnapshot::new(
        session_id.clone(),
        uuid::Uuid::now_v7().to_string(),
        None,
        definition(),
        Context::default(),
        None,
        Some("v2 session".into()),
        1_000,
    )
    .unwrap();

    // Create a genuine v2 database (has trusted_workspaces, lacks sessions.reasoning_effort).
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                session_id        TEXT PRIMARY KEY,
                revision          INTEGER NOT NULL,
                last_commit_id    TEXT NOT NULL,
                policy_json       TEXT NOT NULL,
                entry_agent_id    TEXT NOT NULL,
                title             TEXT,
                permission_mode   TEXT,
                auto_compact      INTEGER,
                compact_threshold INTEGER,
                usage_json        TEXT,
                created_at_ms     INTEGER NOT NULL,
                updated_at_ms     INTEGER NOT NULL
            );
            CREATE TABLE agents (
                session_id         TEXT NOT NULL,
                agent_id           TEXT NOT NULL,
                name               TEXT NOT NULL,
                preset_name        TEXT,
                interaction        TEXT NOT NULL,
                definition_json    TEXT NOT NULL,
                material_revision  INTEGER NOT NULL,
                context_json       TEXT NOT NULL,
                history_index_json TEXT NOT NULL DEFAULT '[]',
                usage_json         TEXT,
                created_at_ms      INTEGER NOT NULL,
                updated_at_ms      INTEGER NOT NULL,
                PRIMARY KEY (session_id, agent_id)
            );
            CREATE TABLE history_records (
                session_id    TEXT NOT NULL,
                agent_id      TEXT NOT NULL,
                record_id     TEXT NOT NULL,
                seq           INTEGER NOT NULL,
                kind          TEXT NOT NULL,
                summary_json  TEXT NOT NULL,
                document_json TEXT NOT NULL,
                PRIMARY KEY (session_id, agent_id, record_id)
            );
            CREATE TABLE artifacts (
                session_id  TEXT NOT NULL,
                agent_id    TEXT NOT NULL,
                artifact_id TEXT NOT NULL,
                content     BLOB NOT NULL,
                PRIMARY KEY (session_id, agent_id, artifact_id)
            );
            CREATE TABLE operations (
                operation_id        TEXT PRIMARY KEY,
                session_id          TEXT NOT NULL,
                target_agent_id     TEXT NOT NULL,
                parent_operation_id TEXT,
                parent_agent_id     TEXT,
                source_block_id     TEXT,
                dedup_fingerprint   TEXT,
                execution_mode      TEXT NOT NULL,
                on_parent_complete  TEXT NOT NULL,
                depth               INTEGER NOT NULL,
                status              TEXT NOT NULL,
                input_json          TEXT NOT NULL,
                outcome_json        TEXT,
                result_text         TEXT,
                result_bytes        INTEGER,
                created_at_ms       INTEGER NOT NULL,
                finished_at_ms      INTEGER
            );
            CREATE TABLE agent_events (
                event_id        INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id      TEXT NOT NULL,
                target_agent_id TEXT NOT NULL,
                priority        TEXT NOT NULL,
                source_kind     TEXT NOT NULL,
                source_id       TEXT NOT NULL,
                coalesce_key    TEXT,
                wake_policy     TEXT NOT NULL,
                payload_json    TEXT NOT NULL,
                state           TEXT NOT NULL,
                claimed_op_id   TEXT,
                created_at_ms   INTEGER NOT NULL,
                delivered_at_ms INTEGER
            );
            CREATE TABLE workspace_trust (
                workspace_hash TEXT NOT NULL,
                kind           TEXT NOT NULL,
                workspace_root TEXT NOT NULL,
                content_sha256 TEXT NOT NULL,
                content        TEXT NOT NULL,
                trusted_at_ms  INTEGER NOT NULL,
                PRIMARY KEY (workspace_hash, kind)
            );
            CREATE TABLE trusted_workspaces (
                workspace_hash TEXT PRIMARY KEY,
                workspace_root TEXT NOT NULL,
                trusted_at_ms  INTEGER NOT NULL
            );
            PRAGMA user_version = 2;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (
                session_id, revision, last_commit_id, policy_json, entry_agent_id,
                title, permission_mode, auto_compact, compact_threshold, usage_json,
                created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 1, 70, NULL, ?7, ?8)",
            params![
                &session_id,
                1_i64,
                &record.last_commit_id,
                r#"{"format":"tars-session-v2.4"}"#,
                &session_id,
                "v2 session",
                1_000_i64,
                1_000_i64,
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agents (
                session_id, agent_id, name, preset_name, interaction,
                definition_json, material_revision, context_json, history_index_json,
                usage_json, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, 'main', NULL, 'reusable', ?3, 1, ?4, '[]', NULL, ?5, ?6)",
            params![
                &session_id,
                &session_id,
                serde_json::to_string(&record.definition).unwrap(),
                serde_json::to_string(&record.context).unwrap(),
                1_000_i64,
                1_000_i64,
            ],
        )
        .unwrap();
    }

    // Read-only list_summaries() and read_saved() must work on v2 without migrating.
    let listed = store.list_summaries().unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].record.is_ok());
    let read_back = store.read_saved(&session_id).unwrap().unwrap();
    assert_eq!(read_back.reasoning_effort, None);
    {
        let ro_conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(schema::read_user_version(&ro_conn).unwrap(), 2);
    }

    // Read-write open migrates v2 -> current schema idempotently and preserves data.
    let conn = schema::open_read_write(store.db_path()).unwrap();
    assert_eq!(
        schema::read_user_version(&conn).unwrap(),
        schema::SCHEMA_VERSION
    );
    drop(conn);
    let conn2 = schema::open_read_write(store.db_path()).unwrap();
    assert_eq!(
        schema::read_user_version(&conn2).unwrap(),
        schema::SCHEMA_VERSION
    );
    drop(conn2);

    // Persisting reasoning_effort override and forking preserves reasoning_effort.
    let writer = store.acquire_writer(&session_id).unwrap();
    let updated = StoredSessionSnapshot::new_with_compaction(
        session_id.clone(),
        uuid::Uuid::now_v7().to_string(),
        Some(1),
        definition(),
        Context::default(),
        None,
        None,
        None,
        Vec::new(),
        None,
        Some("v3 session".into()),
        2_000,
    )
    .unwrap()
    .with_reasoning_effort(Some("xhigh".into()))
    .unwrap();
    let commit = super::PreparedCommit::new(Some(1), updated).unwrap();
    writer.commit(&commit).unwrap();
    drop(writer);

    let reloaded = store.read_saved(&session_id).unwrap().unwrap();
    assert_eq!(reloaded.reasoning_effort.as_deref(), Some("xhigh"));
    let listed_v3 = store.list_summaries().unwrap();
    assert_eq!(listed_v3.len(), 1);
    assert!(listed_v3[0].record.is_ok());

    let forked_id = uuid::Uuid::now_v7().to_string();
    let forked = store
        .fork_session_with_lock_check(&session_id, &forked_id, None, true)
        .unwrap();
    assert_eq!(forked.reasoning_effort.as_deref(), Some("xhigh"));
    assert_eq!(
        store
            .read_saved(&forked_id)
            .unwrap()
            .unwrap()
            .reasoning_effort
            .as_deref(),
        Some("xhigh")
    );
}

#[test]
fn schema_v4_migrates_v1_v2_v3_and_read_only_accepts_unmigrated_v3() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    // 1. Seed a genuine v3 database (lacking prompt_history).
    let v3_store = SessionStore::new(dir.path().join("v3-store"));
    fs::create_dir_all(v3_store.root()).unwrap();
    {
        let conn = rusqlite::Connection::open(v3_store.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                session_id        TEXT PRIMARY KEY,
                revision          INTEGER NOT NULL CHECK (revision >= 0),
                last_commit_id    TEXT NOT NULL,
                policy_json       TEXT NOT NULL,
                entry_agent_id    TEXT NOT NULL,
                title             TEXT,
                permission_mode   TEXT,
                auto_compact      INTEGER,
                compact_threshold INTEGER,
                reasoning_effort  TEXT,
                usage_json        TEXT,
                created_at_ms     INTEGER NOT NULL,
                updated_at_ms     INTEGER NOT NULL
            );
            CREATE TABLE trusted_workspaces (
                workspace_hash TEXT PRIMARY KEY,
                workspace_root TEXT NOT NULL,
                trusted_at_ms  INTEGER NOT NULL
            );
            PRAGMA user_version = 3;",
        )
        .unwrap();
    }

    // Read-only prompt history listing on unmigrated v3 DB must return Ok([]) without migrating.
    assert!(
        v3_store
            .list_prompt_history(Some(&workspace), false, 50)
            .unwrap()
            .is_empty()
    );
    {
        let ro_conn = schema::open_read_only(v3_store.db_path()).unwrap().unwrap();
        assert_eq!(schema::read_user_version(&ro_conn).unwrap(), 3);
    }

    // Writing prompt history upgrades v3 -> current schema cleanly and persists the prompt.
    v3_store
        .record_prompt_history(Some(&workspace), "migrated from v3")
        .unwrap();
    {
        let ro_conn = schema::open_read_only(v3_store.db_path()).unwrap().unwrap();
        assert_eq!(
            schema::read_user_version(&ro_conn).unwrap(),
            schema::SCHEMA_VERSION
        );
    }
    let items = v3_store
        .list_prompt_history(Some(&workspace), true, 10)
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].prompt_text, "migrated from v3");

    // 2. Seed v1 and v2 databases and verify clean migration to v4 with all columns & tables.
    for version in [1_u32, 2_u32] {
        let legacy_store = SessionStore::new(dir.path().join(format!("v{version}-store")));
        fs::create_dir_all(legacy_store.root()).unwrap();
        {
            let conn = rusqlite::Connection::open(legacy_store.db_path()).unwrap();
            let extra = if version == 2 {
                "CREATE TABLE trusted_workspaces (
                    workspace_hash TEXT PRIMARY KEY,
                    workspace_root TEXT NOT NULL,
                    trusted_at_ms  INTEGER NOT NULL
                );"
            } else {
                ""
            };
            conn.execute_batch(&format!(
                "CREATE TABLE sessions (
                    session_id        TEXT PRIMARY KEY,
                    revision          INTEGER NOT NULL CHECK (revision >= 0),
                    last_commit_id    TEXT NOT NULL,
                    policy_json       TEXT NOT NULL,
                    entry_agent_id    TEXT NOT NULL,
                    title             TEXT,
                    permission_mode   TEXT,
                    auto_compact      INTEGER,
                    compact_threshold INTEGER,
                    usage_json        TEXT,
                    created_at_ms     INTEGER NOT NULL,
                    updated_at_ms     INTEGER NOT NULL
                );
                {extra}
                PRAGMA user_version = {version};"
            ))
            .unwrap();
        }

        // Unmigrated v1/v2 read-only prompt history listing must return Ok([]).
        assert!(
            legacy_store
                .list_prompt_history(Some(&workspace), true, 10)
                .unwrap()
                .is_empty()
        );

        let conn = schema::open_read_write(legacy_store.db_path()).unwrap();
        assert_eq!(
            schema::read_user_version(&conn).unwrap(),
            schema::SCHEMA_VERSION
        );
        // Verify trusted_workspaces, sessions.reasoning_effort, prompt_history, and checkpoint tables exist.
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name IN (
                     'trusted_workspaces', 'prompt_history',
                     'checkpoints', 'checkpoint_files', 'checkpoint_blobs'
                 )",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 5);
        let has_reasoning_effort: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = 'reasoning_effort'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(has_reasoning_effort, 1);
    }
}

#[test]
fn schema_v5_migrates_v4_and_read_only_guards_unmigrated_dbs() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("v4-store"));
    fs::create_dir_all(store.root()).unwrap();
    let session_id = Uuid::now_v7().to_string();
    let blob_id = Uuid::now_v7().to_string();

    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                session_id        TEXT PRIMARY KEY,
                revision          INTEGER NOT NULL CHECK (revision >= 0),
                last_commit_id    TEXT NOT NULL,
                policy_json       TEXT NOT NULL,
                entry_agent_id    TEXT NOT NULL,
                title             TEXT,
                permission_mode   TEXT,
                auto_compact      INTEGER,
                compact_threshold INTEGER,
                reasoning_effort  TEXT,
                usage_json        TEXT,
                created_at_ms     INTEGER NOT NULL,
                updated_at_ms     INTEGER NOT NULL
            );
            CREATE TABLE agents (
                session_id         TEXT NOT NULL,
                agent_id           TEXT NOT NULL,
                name               TEXT NOT NULL,
                preset_name        TEXT,
                interaction        TEXT NOT NULL,
                definition_json    TEXT NOT NULL,
                material_revision  INTEGER NOT NULL,
                context_json       TEXT NOT NULL,
                history_index_json TEXT NOT NULL DEFAULT '[]',
                usage_json         TEXT,
                created_at_ms      INTEGER NOT NULL,
                updated_at_ms      INTEGER NOT NULL,
                PRIMARY KEY (session_id, agent_id)
            );
            CREATE TABLE prompt_history (
                id             INTEGER PRIMARY KEY AUTOINCREMENT,
                workspace_hash TEXT,
                prompt_text    TEXT NOT NULL,
                created_at_ms  INTEGER NOT NULL
            );
            PRAGMA user_version = 4;",
        )
        .unwrap();
    }

    // Unmigrated v4 database: read-only checkpoint queries return Ok([]) without migrating.
    assert!(
        store
            .list_checkpoints(&session_id, &session_id)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .read_checkpoint_blobs(&session_id, &session_id, &[blob_id])
            .unwrap()
            .is_empty()
    );
    {
        let ro_conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(schema::read_user_version(&ro_conn).unwrap(), 4);
    }

    // Read-write open migrates v4 -> v5 idempotently and creates all 3 checkpoint tables + index.
    let conn = schema::open_read_write(store.db_path()).unwrap();
    assert_eq!(
        schema::read_user_version(&conn).unwrap(),
        schema::SCHEMA_VERSION
    );
    let cp_tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name IN ('checkpoints', 'checkpoint_files', 'checkpoint_blobs')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cp_tables, 3);
    let cp_index: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = 'idx_checkpoints_session_turn'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cp_index, 1);
    drop(conn);

    let conn2 = schema::open_read_write(store.db_path()).unwrap();
    assert_eq!(
        schema::read_user_version(&conn2).unwrap(),
        schema::SCHEMA_VERSION
    );
}

#[test]
fn checkpoint_range_keeps_tied_turns_and_files_separate() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let sid = Uuid::now_v7().to_string();
    let writer = store.acquire_writer(&sid).unwrap();
    writer.commit(&op(&sid, None, "tied turns")).unwrap();
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    for id in ["first", "empty", "last"] {
        db.execute(
            "INSERT INTO checkpoints(checkpoint_id, session_id, agent_id, turn_seq,
             prompt_preview, anchor_block_id, context_block_count, history_record_count, created_at_ms)
             VALUES (?1, ?2, ?2, 7, 'test', 'anchor', 1, 0, 123)",
            params![id, sid],
        ).unwrap();
    }
    db.execute_batch(
        "INSERT INTO checkpoint_files(checkpoint_id,rel_path,existed,size_bytes) VALUES
        ('first','z',0,42), ('last','a',1,99), ('first','a',1,1);",
    )
    .unwrap();
    let rows = writer.checkpoints_in_range(&sid, 7, 7).unwrap();
    assert_eq!(
        rows.iter()
            .map(|cp| cp.checkpoint_id.as_str())
            .collect::<Vec<_>>(),
        ["first", "empty", "last"]
    );
    assert_eq!(
        rows[0]
            .files
            .iter()
            .map(|f| f.rel_path.as_str())
            .collect::<Vec<_>>(),
        ["a", "z"]
    );
    assert!(rows[1].files.is_empty());
    assert_eq!(rows[2].files.len(), 1);
    assert_eq!(rows[2].files[0].size_bytes, 99);
    for (offset, expected) in rows.iter().rev().enumerate() {
        assert_eq!(
            writer.checkpoint_page(&sid, 7, offset, 1).unwrap(),
            (vec![expected.clone()], offset < 2)
        );
    }
    assert_eq!(
        writer.checkpoint_page(&sid, 6, 0, 1).unwrap(),
        (vec![], false)
    );
    db.execute(
        "UPDATE checkpoint_files SET size_bytes=-1 WHERE rel_path='z'",
        [],
    )
    .unwrap();
    assert!(writer.checkpoint_page(&sid, 7, 0, 2).unwrap().1);
    assert!(matches!(
        writer.checkpoint_page(&sid, 7, 2, 1),
        Err(StoreError::InvalidDatabase(_))
    ));
    assert!(matches!(
        writer.checkpoints_in_range(&sid, 7, 7),
        Err(StoreError::InvalidDatabase(_))
    ));
}

#[test]
fn checkpoints_persist_fork_excludes_delete_cascades_and_prune_cleans_blobs() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let sid_a = Uuid::now_v7().to_string();
    let sid_b = Uuid::now_v7().to_string();

    let writer_a = store.acquire_writer(&sid_a).unwrap();
    let commit_a = op(&sid_a, None, "session A");
    let cp1_id = Uuid::now_v7().to_string();
    let cp2_id = Uuid::now_v7().to_string();
    let blob1_id = Uuid::now_v7().to_string();
    let blob2_id = Uuid::now_v7().to_string();

    let cp1 = super::NewCheckpointCommit {
        checkpoint: super::StoredCheckpoint {
            checkpoint_id: cp1_id.clone(),
            session_id: sid_a.clone(),
            agent_id: sid_a.clone(),
            turn_seq: 1,
            work_id: Some("w1".into()),
            prompt_preview: "first prompt".into(),
            anchor_block_id: Uuid::now_v7().to_string(),
            context_block_count: 1,
            history_record_count: 0,
            last_history_record_id: None,
            created_at_ms: 1_000,
            files: vec![super::StoredCheckpointFile {
                rel_path: "a.txt".into(),
                existed: true,
                file_mode: Some(0o644),
                pre_sha256: Some("pre1".into()),
                post_sha256: Some("post1".into()),
                pre_blob_id: Some(blob1_id.clone()),
                size_bytes: 5,
            }],
        },
        blobs: vec![(blob1_id.clone(), b"hello".to_vec())],
    };
    let cp2 = super::NewCheckpointCommit {
        checkpoint: super::StoredCheckpoint {
            checkpoint_id: cp2_id.clone(),
            session_id: sid_a.clone(),
            agent_id: sid_a.clone(),
            turn_seq: 2,
            work_id: Some("w2".into()),
            prompt_preview: "second prompt".into(),
            anchor_block_id: Uuid::now_v7().to_string(),
            context_block_count: 3,
            history_record_count: 0,
            last_history_record_id: None,
            created_at_ms: 2_000,
            files: vec![
                super::StoredCheckpointFile {
                    rel_path: "b.txt".into(),
                    existed: true,
                    file_mode: Some(0o755),
                    pre_sha256: Some("pre2".into()),
                    post_sha256: Some("post2".into()),
                    pre_blob_id: Some(blob2_id.clone()),
                    size_bytes: 7,
                },
                super::StoredCheckpointFile {
                    rel_path: "created.txt".into(),
                    existed: false,
                    file_mode: None,
                    pre_sha256: None,
                    post_sha256: Some("post3".into()),
                    pre_blob_id: None,
                    size_bytes: 3,
                },
            ],
        },
        blobs: vec![(blob2_id.clone(), b"world!".to_vec())],
    };

    writer_a
        .commit_with_consumed_events_media_and_checkpoints(
            &commit_a,
            &sid_a,
            &[],
            &[],
            &[],
            &[cp1, cp2],
        )
        .unwrap();
    drop(writer_a);

    // Seed session B with its own checkpoint + blob to verify delete(A) does not touch B.
    let writer_b = store.acquire_writer(&sid_b).unwrap();
    let commit_b = op(&sid_b, None, "session B");
    let blob_b_id = Uuid::now_v7().to_string();
    let cp_b = super::NewCheckpointCommit {
        checkpoint: super::StoredCheckpoint {
            checkpoint_id: Uuid::now_v7().to_string(),
            session_id: sid_b.clone(),
            agent_id: sid_b.clone(),
            turn_seq: 1,
            work_id: Some("wb".into()),
            prompt_preview: "b prompt".into(),
            anchor_block_id: Uuid::now_v7().to_string(),
            context_block_count: 1,
            history_record_count: 0,
            last_history_record_id: None,
            created_at_ms: 3_000,
            files: vec![super::StoredCheckpointFile {
                rel_path: "keep.txt".into(),
                existed: true,
                file_mode: Some(0o644),
                pre_sha256: Some("preb".into()),
                post_sha256: Some("postb".into()),
                pre_blob_id: Some(blob_b_id.clone()),
                size_bytes: 4,
            }],
        },
        blobs: vec![(blob_b_id.clone(), b"keep".to_vec())],
    };
    writer_b
        .commit_with_consumed_events_media_and_checkpoints(
            &commit_b,
            &sid_b,
            &[],
            &[],
            &[],
            &[cp_b],
        )
        .unwrap();
    drop(writer_b);

    // List checkpoints newest-first and read blobs.
    let listed_a = store.list_checkpoints(&sid_a, &sid_a).unwrap();
    assert_eq!(listed_a.len(), 2);
    assert_eq!(listed_a[0].checkpoint_id, cp2_id);
    assert_eq!(listed_a[1].checkpoint_id, cp1_id);
    let blobs_a = store
        .read_checkpoint_blobs(&sid_a, &sid_a, &[blob1_id.clone(), blob2_id.clone()])
        .unwrap();
    assert_eq!(blobs_a.len(), 2);

    // Forking A must NOT copy checkpoints or checkpoint_blobs.
    let forked_id = Uuid::now_v7().to_string();
    store
        .fork_session_with_lock_check(&sid_a, &forked_id, None, true)
        .unwrap();
    assert!(
        store
            .list_checkpoints(&forked_id, &forked_id)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .read_checkpoint_blobs(
                &forked_id,
                &forked_id,
                &[blob1_id.clone(), blob2_id.clone()]
            )
            .unwrap()
            .is_empty()
    );

    // Prune turn >= 2 on A cleans cp2 and blob2 while keeping cp1 and blob1.
    let writer_a = store.acquire_writer(&sid_a).unwrap();
    assert_eq!(writer_a.latest_checkpoint_turn(&sid_a).unwrap(), Some(2));
    assert_eq!(writer_a.checkpoint_turn(&sid_a, &cp1_id).unwrap(), Some(1));
    assert_eq!(writer_a.checkpoint_turn(&sid_b, &cp1_id).unwrap(), None);
    assert!(
        writer_a
            .checkpoints_in_range(&sid_b, 1, 2)
            .unwrap()
            .is_empty()
    );
    assert!(
        writer_a
            .checkpoints_in_range(&sid_a, 2, 1)
            .unwrap()
            .is_empty()
    );
    let one = writer_a.checkpoints_in_range(&sid_a, 1, 1).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].checkpoint_id, cp1_id);
    assert_eq!(
        writer_a.checkpoint_keys(&sid_a, 1).unwrap(),
        vec![(cp1_id.clone(), 1)]
    );
    assert_eq!(
        writer_a.prune_checkpoints_from_turn(&sid_a, 2).unwrap(),
        Some(1)
    );
    drop(writer_a);
    let after_prune = store.list_checkpoints(&sid_a, &sid_a).unwrap();
    assert_eq!(after_prune.len(), 1);
    assert_eq!(after_prune[0].checkpoint_id, cp1_id);
    let blobs_after_prune = store
        .read_checkpoint_blobs(&sid_a, &sid_a, &[blob1_id.clone(), blob2_id.clone()])
        .unwrap();
    assert_eq!(blobs_after_prune, vec![(blob1_id, b"hello".to_vec())]);

    // Deleting A cascades checkpoints, checkpoint_files, and checkpoint_blobs for A only.
    store.delete_session(&sid_a).unwrap();
    assert!(store.list_checkpoints(&sid_a, &sid_a).unwrap().is_empty());
    let conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
    let a_blobs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM checkpoint_blobs WHERE session_id = ?1",
            params![&sid_a],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(a_blobs, 0);
    let a_files: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM checkpoint_files WHERE checkpoint_id IN (?1, ?2)",
            params![&cp1_id, &cp2_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(a_files, 0);

    // Session B remains completely intact.
    assert_eq!(store.list_checkpoints(&sid_b, &sid_b).unwrap().len(), 1);
    assert_eq!(
        store
            .read_checkpoint_blobs(&sid_b, &sid_b, std::slice::from_ref(&blob_b_id))
            .unwrap(),
        vec![(blob_b_id, b"keep".to_vec())]
    );
}

#[test]
fn schema_v6_migrates_v5_workspace_trust_check_preserving_prior_rows() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("v5-store"));
    fs::create_dir_all(store.root()).unwrap();
    let ws = dir.path().join("workspace");
    fs::create_dir_all(&ws).unwrap();
    let canonical_ws = fs::canonicalize(&ws).unwrap();
    let ws_hash = super::sha256_hex(canonical_ws.as_os_str().as_encoded_bytes());
    let rules_text = "version = 1\n";
    let rules_sha = super::sha256_hex(rules_text.as_bytes());
    let agents_manifest = "explore.md=deadbeef\n";
    let agents_sha = super::sha256_hex(agents_manifest.as_bytes());

    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                session_id        TEXT PRIMARY KEY,
                revision          INTEGER NOT NULL CHECK (revision >= 0),
                last_commit_id    TEXT NOT NULL,
                policy_json       TEXT NOT NULL,
                entry_agent_id    TEXT NOT NULL,
                title             TEXT,
                permission_mode   TEXT,
                auto_compact      INTEGER,
                compact_threshold INTEGER,
                reasoning_effort  TEXT,
                usage_json        TEXT,
                created_at_ms     INTEGER NOT NULL,
                updated_at_ms     INTEGER NOT NULL
            );
            CREATE TABLE workspace_trust (
                workspace_hash TEXT NOT NULL,
                kind           TEXT NOT NULL CHECK (kind IN ('permissions_toml', 'workspace_agents')),
                workspace_root TEXT NOT NULL,
                content_sha256 TEXT NOT NULL,
                content        TEXT NOT NULL,
                trusted_at_ms  INTEGER NOT NULL,
                PRIMARY KEY (workspace_hash, kind)
            );
            PRAGMA user_version = 5;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspace_trust (
                workspace_hash, kind, workspace_root, content_sha256, content, trusted_at_ms
             ) VALUES (?1, 'permissions_toml', ?2, ?3, ?4, 1000)",
            params![
                &ws_hash,
                canonical_ws.to_str().unwrap(),
                &rules_sha,
                rules_text
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspace_trust (
                workspace_hash, kind, workspace_root, content_sha256, content, trusted_at_ms
             ) VALUES (?1, 'workspace_agents', ?2, ?3, ?4, 2000)",
            params![
                &ws_hash,
                canonical_ws.to_str().unwrap(),
                &agents_sha,
                agents_manifest
            ],
        )
        .unwrap();
    }

    // Read-only lookup on unmigrated v5 DB returns Ok(None) without upgrading.
    assert_eq!(store.read_workspace_mcp_trust(&ws).unwrap(), None);
    {
        let ro_conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(schema::read_user_version(&ro_conn).unwrap(), 5);
    }

    // Writing workspace_mcp trust migrates v5 -> v6, preserves prior rows, and accepts workspace_mcp.
    let mcp_json = r#"{"mcpServers":{"git":{"command":"uvx"}}}"#;
    store.write_workspace_mcp_trust(&ws, mcp_json).unwrap();
    {
        let ro_conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(
            schema::read_user_version(&ro_conn).unwrap(),
            schema::SCHEMA_VERSION
        );
        // Unknown kind must still fail the expanded CHECK constraint.
        let invalid = ro_conn.execute(
            "INSERT INTO workspace_trust (
                workspace_hash, kind, workspace_root, content_sha256, content, trusted_at_ms
             ) VALUES (?1, 'unknown_kind', ?2, 'abc', 'x', 3000)",
            params![&ws_hash, canonical_ws.to_str().unwrap()],
        );
        assert!(invalid.is_err());
    }

    assert_eq!(
        store.read_workspace_rules_trust(&ws).unwrap().as_deref(),
        Some(rules_text)
    );
    assert_eq!(
        store.read_workspace_agents_trust(&ws).unwrap().as_deref(),
        Some(agents_manifest)
    );
    assert_eq!(
        store.read_workspace_mcp_trust(&ws).unwrap().as_deref(),
        Some(mcp_json)
    );

    // Reopening read-write again is idempotent.
    let conn2 = schema::open_read_write(store.db_path()).unwrap();
    assert_eq!(
        schema::read_user_version(&conn2).unwrap(),
        schema::SCHEMA_VERSION
    );
}

#[test]
fn schema_v7_migrates_v6_preserves_rows_and_persists_model_override() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("v6-store"));
    fs::create_dir_all(store.root()).unwrap();

    // Seed a genuine v6 database (lacks sessions.model_override_json).
    let session_id = Uuid::now_v7().to_string();
    let commit_id = Uuid::now_v7().to_string();
    let def_json = serde_json::to_string(&definition()).unwrap();
    let ctx_json = serde_json::to_string(&Context::new()).unwrap();
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                session_id        TEXT PRIMARY KEY,
                revision          INTEGER NOT NULL CHECK (revision >= 0),
                last_commit_id    TEXT NOT NULL,
                policy_json       TEXT NOT NULL,
                entry_agent_id    TEXT NOT NULL,
                title             TEXT,
                permission_mode   TEXT,
                auto_compact      INTEGER,
                compact_threshold INTEGER,
                reasoning_effort  TEXT,
                usage_json        TEXT,
                created_at_ms     INTEGER NOT NULL,
                updated_at_ms     INTEGER NOT NULL
            );
            CREATE TABLE agents (
                session_id         TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
                agent_id           TEXT NOT NULL,
                name               TEXT NOT NULL,
                preset_name        TEXT,
                interaction        TEXT NOT NULL CHECK (interaction IN ('single_work', 'reusable')),
                definition_json    TEXT NOT NULL,
                material_revision  INTEGER NOT NULL CHECK (material_revision >= 0),
                context_json       TEXT NOT NULL,
                history_index_json TEXT NOT NULL DEFAULT '[]',
                usage_json         TEXT,
                created_at_ms      INTEGER NOT NULL,
                updated_at_ms      INTEGER NOT NULL,
                PRIMARY KEY (session_id, agent_id)
            );
            CREATE TABLE operations (
                operation_id        TEXT PRIMARY KEY,
                session_id          TEXT NOT NULL,
                target_agent_id     TEXT NOT NULL,
                parent_operation_id TEXT REFERENCES operations(operation_id),
                parent_agent_id     TEXT,
                source_block_id     TEXT,
                dedup_fingerprint   TEXT,
                execution_mode      TEXT NOT NULL CHECK (execution_mode IN ('sync', 'background')),
                on_parent_complete  TEXT NOT NULL CHECK (on_parent_complete IN ('continue', 'cancel')),
                depth               INTEGER NOT NULL CHECK (depth >= 0),
                status              TEXT NOT NULL CHECK (status IN (
                                        'creating', 'running', 'completed', 'cancelled',
                                        'failed', 'deadline', 'faulted', 'interrupted'
                                    )),
                input_json          TEXT NOT NULL,
                outcome_json        TEXT,
                result_text         TEXT,
                result_bytes        INTEGER,
                created_at_ms       INTEGER NOT NULL,
                finished_at_ms      INTEGER,
                FOREIGN KEY (session_id, target_agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            CREATE TABLE agent_events (
                event_id        INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id      TEXT NOT NULL,
                target_agent_id TEXT NOT NULL,
                priority        TEXT NOT NULL CHECK (priority IN ('urgent', 'normal', 'low')),
                source_kind     TEXT NOT NULL CHECK (source_kind IN (
                                    'agent_operation', 'background_command', 'timer', 'user_steer'
                                )),
                source_id       TEXT NOT NULL,
                coalesce_key    TEXT,
                wake_policy     TEXT NOT NULL CHECK (wake_policy IN (
                                    'wake_if_idle', 'deliver_on_next_turn', 'suppress_wake'
                                )),
                payload_json    TEXT NOT NULL,
                state           TEXT NOT NULL CHECK (state IN ('pending', 'claimed', 'delivered', 'dropped')),
                claimed_op_id   TEXT,
                created_at_ms   INTEGER NOT NULL,
                delivered_at_ms INTEGER,
                FOREIGN KEY (session_id, target_agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            CREATE TABLE history_records (
                session_id    TEXT NOT NULL,
                agent_id      TEXT NOT NULL,
                record_id     TEXT NOT NULL,
                seq           INTEGER NOT NULL,
                kind          TEXT NOT NULL,
                summary_json  TEXT NOT NULL,
                document_json TEXT NOT NULL,
                PRIMARY KEY (session_id, agent_id, record_id),
                FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            CREATE TABLE artifacts (
                session_id  TEXT NOT NULL,
                agent_id    TEXT NOT NULL,
                artifact_id TEXT NOT NULL,
                content     BLOB NOT NULL,
                PRIMARY KEY (session_id, agent_id, artifact_id),
                FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            CREATE TABLE workspace_trust (
                workspace_hash TEXT NOT NULL,
                kind           TEXT NOT NULL CHECK (kind IN ('permissions_toml', 'workspace_agents', 'workspace_mcp')),
                workspace_root TEXT NOT NULL,
                content_sha256 TEXT NOT NULL,
                content        TEXT NOT NULL,
                trusted_at_ms  INTEGER NOT NULL,
                PRIMARY KEY (workspace_hash, kind)
            );
            CREATE TABLE trusted_workspaces (
                workspace_hash TEXT PRIMARY KEY,
                workspace_root TEXT NOT NULL,
                trusted_at_ms  INTEGER NOT NULL
            );
            CREATE TABLE prompt_history (
                id             INTEGER PRIMARY KEY AUTOINCREMENT,
                workspace_hash TEXT,
                prompt_text    TEXT NOT NULL,
                created_at_ms  INTEGER NOT NULL
            );
            CREATE TABLE checkpoints (
                checkpoint_id          TEXT PRIMARY KEY,
                session_id             TEXT NOT NULL,
                agent_id               TEXT NOT NULL,
                turn_seq               INTEGER NOT NULL,
                work_id                TEXT,
                prompt_preview         TEXT NOT NULL,
                anchor_block_id        TEXT NOT NULL,
                context_block_count    INTEGER NOT NULL,
                history_record_count   INTEGER NOT NULL,
                last_history_record_id TEXT,
                created_at_ms          INTEGER NOT NULL,
                FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            CREATE TABLE checkpoint_files (
                checkpoint_id TEXT NOT NULL REFERENCES checkpoints(checkpoint_id) ON DELETE CASCADE,
                rel_path      TEXT NOT NULL,
                existed       INTEGER NOT NULL,
                file_mode     INTEGER,
                pre_sha256    TEXT,
                post_sha256   TEXT,
                pre_blob_id   TEXT,
                size_bytes    INTEGER NOT NULL,
                PRIMARY KEY (checkpoint_id, rel_path)
            );
            CREATE TABLE checkpoint_blobs (
                session_id TEXT NOT NULL,
                agent_id   TEXT NOT NULL,
                blob_id    TEXT PRIMARY KEY,
                content    BLOB NOT NULL,
                FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
            );
            PRAGMA user_version = 6;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (
                session_id, revision, last_commit_id, policy_json, entry_agent_id,
                created_at_ms, updated_at_ms
             ) VALUES (?1, 1, ?2, '{\"format\":\"tars-session-v2.4\"}', ?1, 1000, 1000)",
            params![&session_id, &commit_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agents (
                session_id, agent_id, name, preset_name, interaction,
                definition_json, material_revision, context_json, history_index_json,
                created_at_ms, updated_at_ms
             ) VALUES (?1, ?1, 'main', NULL, 'reusable', ?2, 1, ?3, '[]', 1000, 1000)",
            params![&session_id, &def_json, &ctx_json],
        )
        .unwrap();
    }

    // Read-only list_summaries() and read_saved() on unmigrated v6 DB succeed without migrating.
    let listed = store.list_summaries().unwrap();
    assert_eq!(listed.len(), 1);
    let ro_record = listed[0].record.as_ref().unwrap();
    assert_eq!(ro_record.model_override, None);
    assert_eq!(
        store
            .read_saved(&session_id)
            .unwrap()
            .unwrap()
            .model_override,
        None
    );
    {
        let ro_conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(schema::read_user_version(&ro_conn).unwrap(), 6);
    }

    // Read-write open migrates v6 -> v7 and adds sessions.model_override_json idempotently.
    let writer = store.acquire_writer(&session_id).unwrap();
    let latest = writer.read_latest().unwrap().unwrap();
    {
        let ro_conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(
            schema::read_user_version(&ro_conn).unwrap(),
            schema::SCHEMA_VERSION
        );
        let has_col: i64 = ro_conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = 'model_override_json'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(has_col, 1);
    }

    // Persist a model_override (using CredentialRef::Store, zero plaintext secret).
    let override_cfg = tars_kernel::definition::SessionModelOverride {
        profile: Some("anthropic-main".into()),
        provider: Provider::Anthropic,
        model: "claude-sonnet-4-5".into(),
        endpoint: Some("https://api.anthropic.com/v1/messages".into()),
        credential: tars_kernel::definition::CredentialRef::Store("anthropic-key".into()),
        max_output_tokens: Some(4096),
        reasoning_effort: Some("high".into()),
        enabled_reasoning_efforts: None,
        temperature: Some(tars_kernel::definition::Temperature::new(0.4).unwrap()),
        extra_body: serde_json::Map::new(),
        context_window: Some(200_000),
        prompt_cache: false,
        max_model_attempts: Some(3),
        render_options: serde_json::Map::new(),
    };
    let next_record = StoredSessionSnapshot::new_with_compaction(
        session_id.clone(),
        Uuid::now_v7().to_string(),
        Some(latest.revision),
        latest.definition.clone(),
        latest.context.clone(),
        None,
        None,
        None,
        Vec::new(),
        None,
        None,
        2000,
    )
    .unwrap()
    .with_model_override(Some(override_cfg.clone()))
    .unwrap();
    let commit = PreparedCommit::new(Some(latest.revision), next_record).unwrap();
    writer.commit(&commit).unwrap();
    drop(writer);

    let saved = store.read_saved(&session_id).unwrap().unwrap();
    assert_eq!(saved.model_override.as_ref(), Some(&override_cfg));
    assert_eq!(saved.definition, definition());
    assert_eq!(saved.effective_definition().model, "claude-sonnet-4-5");
    assert_eq!(saved.effective_definition().provider, Provider::Anthropic);

    // Forking preserves model_override on the forked session.
    let forked_id = Uuid::now_v7().to_string();
    let forked = store.fork_session(&session_id, &forked_id, None).unwrap();
    assert_eq!(forked.model_override.as_ref(), Some(&override_cfg));
    assert_eq!(
        store
            .read_saved(&forked_id)
            .unwrap()
            .unwrap()
            .model_override
            .as_ref(),
        Some(&override_cfg)
    );

    // Corrupt model_override_json fails closed per-record on read_saved and list.
    let corrupt_id = Uuid::now_v7().to_string();
    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "INSERT INTO sessions (
            session_id, revision, last_commit_id, policy_json, entry_agent_id,
            model_override_json, created_at_ms, updated_at_ms
         ) VALUES (?1, 1, ?1, '{\"format\":\"tars-session-v2.4\"}', ?1, '{bad json', 1000, 1000)",
        params![&corrupt_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO agents (
            session_id, agent_id, name, preset_name, interaction,
            definition_json, material_revision, context_json, history_index_json,
            created_at_ms, updated_at_ms
         ) VALUES (?1, ?1, 'main', NULL, 'reusable', ?2, 1, ?3, '[]', 1000, 1000)",
        params![&corrupt_id, &def_json, &ctx_json],
    )
    .unwrap();
    drop(conn);

    assert!(store.read_saved(&corrupt_id).is_err());
    let listed = store.list_summaries().unwrap();
    assert_eq!(listed.len(), 3);
    assert!(
        listed
            .iter()
            .find(|s| s.conversation_id == session_id)
            .unwrap()
            .record
            .is_ok()
    );
    assert!(
        listed
            .iter()
            .find(|s| s.conversation_id == forked_id)
            .unwrap()
            .record
            .is_ok()
    );
    assert!(
        listed
            .iter()
            .find(|s| s.conversation_id == corrupt_id)
            .unwrap()
            .record
            .is_err()
    );
}

#[test]
fn schema_v8_migrates_v7_and_read_only_guards_model_preferences() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("v7-store"));
    fs::create_dir_all(store.root()).unwrap();
    let session_id = Uuid::now_v7().to_string();

    let def_json = serde_json::to_string(&definition()).unwrap();
    let ctx_json = serde_json::to_string(&Context::new()).unwrap();
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                session_id        TEXT PRIMARY KEY,
                revision          INTEGER NOT NULL CHECK (revision >= 0),
                last_commit_id    TEXT NOT NULL,
                policy_json       TEXT NOT NULL,
                entry_agent_id    TEXT NOT NULL,
                title             TEXT,
                permission_mode   TEXT,
                auto_compact      INTEGER,
                compact_threshold INTEGER,
                reasoning_effort  TEXT,
                model_override_json TEXT,
                usage_json        TEXT,
                created_at_ms     INTEGER NOT NULL,
                updated_at_ms     INTEGER NOT NULL
            );
            CREATE TABLE agents (
                session_id         TEXT NOT NULL,
                agent_id           TEXT NOT NULL,
                name               TEXT NOT NULL,
                preset_name        TEXT,
                interaction        TEXT NOT NULL,
                definition_json    TEXT NOT NULL,
                material_revision  INTEGER NOT NULL,
                context_json       TEXT NOT NULL,
                history_index_json TEXT NOT NULL DEFAULT '[]',
                usage_json         TEXT,
                created_at_ms      INTEGER NOT NULL,
                updated_at_ms      INTEGER NOT NULL,
                PRIMARY KEY (session_id, agent_id)
            );
            PRAGMA user_version = 7;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (
                session_id, revision, last_commit_id, policy_json, entry_agent_id,
                created_at_ms, updated_at_ms
             ) VALUES (?1, 1, ?1, '{\"format\":\"tars-session-v2.4\"}', ?1, 1000, 1000)",
            params![&session_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agents (
                session_id, agent_id, name, preset_name, interaction,
                definition_json, material_revision, context_json, history_index_json,
                created_at_ms, updated_at_ms
             ) VALUES (?1, ?1, 'main', NULL, 'reusable', ?2, 1, ?3, '[]', 1000, 1000)",
            params![&session_id, &def_json, &ctx_json],
        )
        .unwrap();
    }

    // Read-only lookup on unmigrated v7 DB returns Ok(None) without upgrading schema.
    assert_eq!(store.read_model_reasoning_effort("gpt-5.4").unwrap(), None);
    {
        let ro_conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(schema::read_user_version(&ro_conn).unwrap(), 7);
    }

    // Read-write operation migrates v7 -> v8 and stores model preference cleanly.
    store
        .record_model_reasoning_effort("gpt-5.4", "xhigh")
        .unwrap();
    {
        let ro_conn = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(
            schema::read_user_version(&ro_conn).unwrap(),
            schema::SCHEMA_VERSION
        );
    }
    assert_eq!(
        store
            .read_model_reasoning_effort("gpt-5.4")
            .unwrap()
            .as_deref(),
        Some("xhigh")
    );
}

#[test]
fn workspace_repair_preferences_persist_revoke_canonicalize_and_fail_closed_on_tamper() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let ws = dir.path().join("workspace");
    fs::create_dir_all(&ws).unwrap();

    // Does not create tars.db on read-only check.
    assert!(!store.is_workspace_auto_repair_enabled(&ws).unwrap());
    assert!(!store.db_path().exists());

    // Persists and resolves cleanly via canonical path.
    store.set_workspace_auto_repair(&ws, true).unwrap();
    assert!(store.is_workspace_auto_repair_enabled(&ws).unwrap());

    #[cfg(unix)]
    {
        let symlink_ws = dir.path().join("workspace-link");
        std::os::unix::fs::symlink(&ws, &symlink_ws).unwrap();
        assert!(store.is_workspace_auto_repair_enabled(&symlink_ws).unwrap());
    }

    // Tampered workspace_root in SQLite must fail closed.
    {
        let conn = schema::open_read_write(store.db_path()).unwrap();
        let canonical = fs::canonicalize(&ws).unwrap();
        let hash = sha256_hex(canonical.as_os_str().as_encoded_bytes());
        conn.execute(
            "UPDATE workspace_repair_preferences SET workspace_root = '/tampered/ws' WHERE workspace_hash = ?1",
            params![hash],
        )
        .unwrap();
    }
    assert!(!store.is_workspace_auto_repair_enabled(&ws).unwrap());

    // Restore then disable works even after deleting the folder.
    store.set_workspace_auto_repair(&ws, true).unwrap();
    assert!(store.is_workspace_auto_repair_enabled(&ws).unwrap());
    fs::remove_dir_all(&ws).unwrap();
    store.set_workspace_auto_repair(&ws, false).unwrap();
    assert!(!store.is_workspace_auto_repair_enabled(&ws).unwrap());
}

#[test]
fn list_summaries_and_resolve_selector_match_semantics_without_context_decode() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));

    assert!(store.list_summaries().unwrap().is_empty());
    assert!(matches!(
        store.resolve_selector("latest").unwrap(),
        SelectorResolution::NotFound
    ));

    let id_old = "dead0001-0000-7000-8000-000000000001";
    let id_new = "dead0002-0000-7000-8000-000000000002";
    let id_corrupt = "dead0003-0000-7000-8000-000000000003";

    for (id, text, ts) in [
        (id_old, "old", 1_000_u64),
        (id_new, "new", 2_000_u64),
        (id_corrupt, "corrupt", 3_000_u64),
    ] {
        let writer = store.acquire_writer(id).unwrap();
        let commit = PreparedCommit::new(
            None,
            StoredSessionSnapshot::new(
                id.into(),
                Uuid::now_v7().to_string(),
                None,
                definition(),
                context(text),
                None,
                None,
                ts,
            )
            .unwrap(),
        )
        .unwrap();
        writer.commit(&commit).unwrap();
    }

    // Corrupt `id_corrupt` (newest) both JSON-wise and timestamp-wise;
    // list_summaries must isolate the error and `latest` must skip it.
    {
        let conn = schema::open_read_write(store.db_path()).unwrap();
        conn.execute(
            "UPDATE agents SET context_json = 'broken json' WHERE session_id = ?1",
            params![id_corrupt],
        )
        .unwrap();
    }

    // Hold an active lock on `id_old`.
    let _active_lock = store.acquire_writer(id_old).unwrap();

    let summaries = store.list_summaries().unwrap();
    assert_eq!(summaries.len(), 3);
    let old_summary = summaries
        .iter()
        .find(|item| item.conversation_id == id_old)
        .unwrap();
    assert!(old_summary.record.as_ref().unwrap().block_count >= 1);
    assert!(*old_summary.active.as_ref().unwrap());

    let new_summary = summaries
        .iter()
        .find(|item| item.conversation_id == id_new)
        .unwrap();
    assert!(new_summary.record.is_ok());
    assert!(!(*new_summary.active.as_ref().unwrap()));

    let corrupt_summary = summaries
        .iter()
        .find(|item| item.conversation_id == id_corrupt)
        .unwrap();
    assert!(matches!(corrupt_summary.record, Err(StoreError::Json(_))));

    // Exact lookup returns even corrupt ID.
    assert!(matches!(
        store.resolve_selector(id_corrupt).unwrap(),
        SelectorResolution::Matched(ref matched) if matched == id_corrupt
    ));
    // "latest" skips corrupt newest row and picks id_new.
    assert!(matches!(
        store.resolve_selector("latest").unwrap(),
        SelectorResolution::Matched(ref matched) if matched == id_new
    ));
    // Case-insensitive unique prefix resolves cleanly.
    assert!(matches!(
        store.resolve_selector("DEAD0002").unwrap(),
        SelectorResolution::Matched(ref matched) if matched == id_new
    ));
    // Shared ambiguous prefix sorts valid descending updated_at_ms first, corrupt last.
    match store.resolve_selector("dead").unwrap() {
        SelectorResolution::Ambiguous {
            total_matches,
            candidates,
        } => {
            assert_eq!(total_matches, 3);
            assert_eq!(candidates.len(), 3);
            assert_eq!(candidates[0].conversation_id, id_new);
            assert_eq!(candidates[1].conversation_id, id_old);
            assert_eq!(candidates[2].conversation_id, id_corrupt);
            assert!(candidates[2].record.is_err());
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }
    // Escaped LIKE metacharacters must not act as wildcards.
    assert!(matches!(
        store.resolve_selector("%").unwrap(),
        SelectorResolution::NotFound
    ));
}

#[test]
fn list_child_agents_omits_entry_agent_and_orders_children() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let session_id = Uuid::now_v7().to_string();
    let child1_id = Uuid::now_v7().to_string();
    let child2_id = Uuid::now_v7().to_string();

    let writer = store.acquire_writer(&session_id).unwrap();
    writer.commit(&op(&session_id, None, "entry")).unwrap();

    assert!(store.list_child_agents(&session_id).unwrap().is_empty());

    let def = definition();
    let mk_agent = |id: &str, name: &str, ts: u64| super::NewAgentRow {
        agent_id: id.to_owned(),
        name: name.to_owned(),
        preset_name: None,
        interaction: tars_execution::events::AgentInteraction::Reusable,
        definition_json: serde_json::to_string(&def).unwrap(),
        context_json: serde_json::to_string(&context(name)).unwrap(),
        history_index_json: "[]".into(),
        usage_json: None,
        created_at_ms: ts,
        updated_at_ms: ts,
    };
    let op1_id = Uuid::now_v7().to_string();
    writer
        .admit_operation(&super::AdmitOperationRequest {
            commit_id: Uuid::now_v7().to_string(),
            operation_id: op1_id.clone(),
            target_agent_id: child1_id.clone(),
            parent_operation_id: None,
            parent_agent_id: Some(session_id.clone()),
            source_block_id: Some(Uuid::now_v7().to_string()),
            dedup_fingerprint: Some("fp-child-1".into()),
            on_parent_complete: tars_execution::events::OnParentComplete::Continue,
            depth: 1,
            input_json: "{}".into(),
            created_at_ms: 2_000,
            new_agent: Some(mk_agent(&child1_id, "child-1", 2_000)),
        })
        .unwrap();
    writer
        .admit_operation(&super::AdmitOperationRequest {
            commit_id: Uuid::now_v7().to_string(),
            operation_id: Uuid::now_v7().to_string(),
            target_agent_id: child2_id.clone(),
            parent_operation_id: Some(op1_id),
            parent_agent_id: Some(child1_id.clone()),
            source_block_id: Some(Uuid::now_v7().to_string()),
            dedup_fingerprint: Some("fp-child-2".into()),
            on_parent_complete: tars_execution::events::OnParentComplete::Cancel,
            depth: 2,
            input_json: "{}".into(),
            created_at_ms: 3_000,
            new_agent: Some(mk_agent(&child2_id, "child-2", 3_000)),
        })
        .unwrap();

    let all = store.list_agents(&session_id).unwrap();
    assert_eq!(all.len(), 3);
    let children = store.list_child_agents(&session_id).unwrap();
    assert_eq!(
        children
            .iter()
            .map(|a| a.agent_id.as_str())
            .collect::<Vec<_>>(),
        vec![child1_id.as_str(), child2_id.as_str()]
    );
}

#[test]
fn incomplete_reopen_history_never_authorizes_orphan_removal() {
    let (_dir, store, id, writer) = setup();
    let mut record = writer.commit(&op(&id, None, "live")).unwrap();
    let key = Uuid::now_v7().to_string();
    record.history.push(history::HistoryRecordEntry {
        record_id: key.clone(),
        created_at_ms: 1,
        trigger: tars_kernel::history::HistoryTrigger::Manual,
        kind: tars_kernel::history::RewriteKind::Summarize,
        removed_block_count: 1,
        inserted_block_ids: vec![new_block_id()],
    });
    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "INSERT INTO artifacts VALUES (?1, ?1, 'unresolved', x'00')",
        [&id],
    )
    .unwrap();
    let retained = || {
        conn.query_row(
            "SELECT count(*) FROM artifacts WHERE session_id = ?1",
            [&id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    let reopen = || writer.restore_session_media(&record, &[], |_, _, _| Ok(()));
    // Missing history is reported on expansion. Its references are unknown.
    reopen().unwrap();
    assert_eq!(retained(), 1);
    conn.execute(
        "INSERT INTO history_records VALUES (?1, ?1, ?2, 1, 'summarize', '{}', '{')",
        params![id, key],
    )
    .unwrap();
    assert!(reopen().is_err());
    assert_eq!(retained(), 1);
    conn.execute(
        "UPDATE history_records SET document_json = CAST(zeroblob(?1) AS TEXT)",
        [i64::try_from(history::MAX_HISTORY_BYTES + 1).unwrap()],
    )
    .unwrap();
    assert!(matches!(reopen(), Err(StoreError::HistoryTooLarge { .. })));
    assert_eq!(retained(), 1);
}

#[test]
fn reopen_cleanup_rolls_back_history_deletion_if_artifact_cleanup_fails() {
    let (_dir, store, id, writer) = setup();
    let record = writer.commit(&op(&id, None, "live")).unwrap();
    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "INSERT INTO history_records VALUES (?1, ?1, ?2, 1, 'summarize', '{}', '{}')",
        params![id, Uuid::now_v7().to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO artifacts VALUES (?1, ?1, 'orphan', x'00')",
        [&id],
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_cleanup BEFORE DELETE ON artifacts
                        BEGIN SELECT RAISE(ABORT, 'injected cleanup failure'); END;",
    )
    .unwrap();
    let remaining = || {
        conn.query_row(
            "SELECT (SELECT count(*) FROM history_records), (SELECT count(*) FROM artifacts)",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .unwrap()
    };
    assert!(
        writer
            .restore_session_media(&record, &[], |_, _, _| Ok(()))
            .is_err()
    );
    assert_eq!(remaining(), (1, 1));
    conn.execute_batch("DROP TRIGGER fail_cleanup").unwrap();
    writer
        .restore_session_media(&record, &[], |_, _, _| Ok(()))
        .unwrap();
    assert_eq!(remaining(), (0, 0));
}

#[test]
fn archive_refs_recover_from_damage_and_invalidate_before_cleanup() {
    use tars_kernel::history::{
        HISTORY_FORMAT, HistoryRecord, HistoryTrigger, RangeReplacement, RewriteKind,
    };
    let (_dir, store, id, writer) = setup();
    let mut record = writer.commit(&op(&id, None, "live")).unwrap();
    let conn = schema::open_read_write(store.db_path()).unwrap();
    let media = format!(
        "media:sha256:{}",
        tars_context::media::sha256_hex(b"GIF89a")
    );
    let artifact = Uuid::now_v7().to_string();
    let doc = HistoryRecord {
        format: HISTORY_FORMAT.into(),
        conversation_id: id.clone(),
        record_id: Uuid::now_v7().to_string(),
        created_at_ms: 1,
        trigger: HistoryTrigger::Manual,
        kind: RewriteKind::Summarize,
        estimate_before: 100,
        estimate_after: 10,
        replacements: vec![RangeReplacement {
            range: 0..1,
            inserted_ids: vec![new_block_id()],
            originals: vec![ContextBlock::new(
                new_block_id(),
                BlockContent::Message {
                    role: causa::kernel::Role::User,
                    parts: vec![
                        ContentPart::Media(MediaRef::new("image/png", media.clone())),
                        ContentPart::Media(MediaRef::new(
                            "image/png",
                            format!("artifact:{artifact}"),
                        )),
                    ],
                },
                BlockMeta::default(),
            )],
        }],
    };
    record.history.push(doc.index_entry());
    conn.execute(
        "INSERT INTO history_records VALUES (?1,?1,?2,1,'summarize','{}',?3)",
        params![id, doc.record_id, serde_json::to_string(&doc).unwrap()],
    )
    .unwrap();
    for key in [&media, &artifact] {
        conn.execute(
            "INSERT INTO artifacts VALUES (?1,?1,?2,x'474946383961')",
            params![id, key],
        )
        .unwrap();
    }
    let reopen = || {
        writer.restore_session_media(&record, &[], |_, blobs, archived| {
            assert!(blobs.is_empty());
            assert_eq!(archived, vec![(media.clone(), 6)]);
            Ok(())
        })
    };
    let counts = || {
        conn.query_row(
            "SELECT (SELECT count(*) FROM archive_refs),(SELECT count(*) FROM artifacts)",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .unwrap()
    };
    reopen().unwrap();
    assert_eq!(counts(), (1, 2));
    conn.execute_batch("CREATE TRIGGER reject_rebuild BEFORE INSERT ON archive_refs BEGIN SELECT RAISE(ABORT,'unexpected miss'); END;").unwrap();
    reopen().unwrap();
    // A live reference always wins over an archive marker.
    let live = Context::from_blocks(doc.replacements[0].originals.clone()).unwrap();
    let scan = crate::media::scan_media(
        &conn,
        &id,
        &id,
        &live,
        &record.history,
        Some(Default::default()),
    )
    .unwrap();
    assert_eq!(scan.blobs, vec![(media.clone(), b"GIF89a".to_vec())]);
    assert!(scan.archived.is_empty());
    conn.execute_batch("UPDATE verified_media SET size=1;")
        .unwrap();
    reopen().unwrap();
    assert_eq!(
        conn.query_row("SELECT size FROM verified_media", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        6
    );
    conn.execute_batch("DROP TRIGGER media_update; UPDATE artifacts SET content=x'000000000000' WHERE artifact_id LIKE 'media:%';").unwrap();
    assert!(matches!(reopen(), Err(StoreError::References(_))));
    assert_eq!(counts(), (1, 2));
    conn.execute("DELETE FROM artifacts WHERE artifact_id=?1", [&media])
        .unwrap();
    assert!(matches!(reopen(), Err(StoreError::References(_))));
    assert_eq!(counts(), (1, 1));
    conn.execute(
        "INSERT INTO artifacts VALUES (?1,?1,?2,x'474946383961')",
        params![id, media],
    )
    .unwrap();
    conn.execute_batch("DROP TRIGGER reject_rebuild;
        UPDATE archive_refs SET refs_json='{\"media\":{},\"artifacts\":[]}';
        INSERT INTO artifacts SELECT session_id,agent_id,'orphan',x'00' FROM archive_refs;
        CREATE TRIGGER fail_delete BEFORE DELETE ON artifacts BEGIN SELECT RAISE(ABORT,'rollback'); END;").unwrap();
    assert!(reopen().is_err());
    assert_eq!(counts(), (1, 3));
    assert!(
        conn.query_row("SELECT refs_json FROM archive_refs", [], |r| r
            .get::<_, String>(0))
            .unwrap()
            .contains("[]")
    );
    conn.execute_batch("DROP TRIGGER fail_delete").unwrap();
    reopen().unwrap();
    assert_eq!(counts(), (1, 2));
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF;
        BEGIN; INSERT OR REPLACE INTO history_records SELECT * FROM history_records;",
    )
    .unwrap();
    assert_eq!(counts(), (0, 2));
    conn.execute_batch("ROLLBACK; BEGIN; DELETE FROM history_records;")
        .unwrap();
    assert_eq!(counts(), (0, 2));
    conn.execute_batch("ROLLBACK; PRAGMA foreign_keys=ON;")
        .unwrap();
    conn.execute_batch("BEGIN; UPDATE history_records SET document_json='{';")
        .unwrap();
    assert_eq!(counts(), (0, 2));
    conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(counts(), (1, 2));
    conn.execute_batch(
        "DROP TRIGGER archive_refs_update;
        CREATE TRIGGER archive_refs_unrelated AFTER UPDATE ON history_records BEGIN SELECT 1; END;
        UPDATE history_records SET document_json='{';",
    )
    .unwrap();
    assert!(matches!(reopen(), Err(StoreError::Json(_))));
    assert_eq!(counts(), (0, 2));
}

#[test]
fn deferred_child_requires_verified_version_and_no_cleanup_or_inbox_work() {
    let (_dir, store, id, writer) = setup();
    let record = writer.commit(&op(&id, None, "live")).unwrap();
    let db = schema::open_read_write(store.db_path()).unwrap();
    let child = Uuid::now_v7().to_string();
    db.execute("INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,context_json,created_at_ms,updated_at_ms)
        SELECT session_id,?2,'child','reusable',definition_json,7,context_json,1,1 FROM agents WHERE session_id=?1 AND agent_id=?1",params![id,child]).unwrap();
    let children = || writer.reopen_children(|_| false).unwrap();
    let first = children();
    assert!(first[0].context_json.is_some());
    writer
        .restore_session_media(&record, &first, |_, _, _| Ok(()))
        .unwrap();
    let projected = children();
    let mut expected = first[0].clone();
    expected.context_json = None;
    expected.definition_json = None;
    assert_eq!(projected[0], expected);
    // Upgrade a v9 tuple in the cleanup transaction without reading Context.
    schema::idle_agents::remember(&db, &id, &child, 7, "[null,1,1]").unwrap();
    let legacy = children();
    assert!(legacy[0].context_json.is_none());
    assert_eq!(legacy[0].definition_json, first[0].definition_json);
    writer
        .restore_session_media(&record, &legacy, |_, _, _| Ok(()))
        .unwrap();
    assert_eq!(children(), projected);
    assert_eq!(
        writer.idle_materials(&child, 7).unwrap().1,
        record.definition
    );
    let installed: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='idx_agents_child_headers')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!installed);
    assert!(
        writer.reopen_children(|key| key == child).unwrap()[0]
            .context_json
            .is_some()
    );
    assert_eq!(
        writer.idle_materials(&child, 7).unwrap().0.blocks(),
        record.context.blocks()
    );
    assert!(writer.idle_materials(&child, 6).is_err());
    db.execute(
        "INSERT INTO artifacts VALUES(?1,?2,'orphan',x'00')",
        params![id, child],
    )
    .unwrap();
    let dirty = children();
    assert!(dirty[0].context_json.is_some());
    writer
        .restore_session_media(&record, &dirty, |_, _, _| Ok(()))
        .unwrap();
    assert!(children()[0].context_json.is_none());
    db.execute_batch("UPDATE plain_agents SET checksum=x'00';")
        .unwrap();
    assert!(children()[0].context_json.is_some());
    writer
        .restore_session_media(&record, &children(), |_, _, _| Ok(()))
        .unwrap();
    db.execute(
        "UPDATE agents SET material_revision=8 WHERE agent_id=?1",
        [&child],
    )
    .unwrap();
    assert!(writer.idle_materials(&child, 7).is_err());
    assert!(children()[0].context_json.is_some());
    writer
        .restore_session_media(&record, &children(), |_, _, _| Ok(()))
        .unwrap();
    assert!(children()[0].context_json.is_none());
    db.execute_batch("DROP TRIGGER plain_agents_update;")
        .unwrap();
    assert!(children()[0].context_json.is_some());
}

#[test]
fn new_store_covers_child_headers_without_reading_agent_rows() {
    let (_dir, store, id, _writer) = setup();
    let db = schema::open_read_write(store.db_path()).unwrap();
    schema::idle_agents::ensure(&db).unwrap();
    let sql = format!("EXPLAIN QUERY PLAN {}", crate::idle_agents::CHILD_HEADERS);
    let steps = db
        .prepare(&sql)
        .unwrap()
        .query_map([&id], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(
        steps
            .iter()
            .any(|step| step.contains("COVERING INDEX sqlite_autoindex_agents_1")),
        "{steps:?}"
    );
}

#[test]
fn legacy_child_upgrade_is_session_local_and_cannot_restore_invalidated_markers() {
    let (_dir, store, id, writer) = setup();
    let record = writer.commit(&op(&id, None, "main")).unwrap();
    let other = Uuid::now_v7().to_string();
    let second = store.acquire_writer(&other).unwrap();
    second.commit(&op(&other, None, "other")).unwrap();
    let db = schema::open_read_write(store.db_path()).unwrap();
    schema::idle_agents::ensure(&db).unwrap();
    let child = Uuid::now_v7().to_string();
    let old = "[null,1,1]";
    for session in [&id, &other] {
        db.execute("INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,context_json,created_at_ms,updated_at_ms)
            SELECT session_id,?2,'child','reusable',definition_json,7,context_json,1,1 FROM agents WHERE session_id=?1 AND agent_id=?1",
            params![session,child]).unwrap();
        schema::idle_agents::remember(&db, session, &child, 7, old).unwrap();
    }
    let children = || writer.reopen_children(|_| false).unwrap();
    let legacy = children();
    writer
        .restore_session_media(&record, &legacy, |_, _, _| Ok(()))
        .unwrap();
    assert!(children()[0].definition_json.is_none());
    let tail: String = db
        .query_row(
            "SELECT tail FROM plain_agents WHERE session_id=?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    let altered = tail.replace("reusable", "single_work");
    assert_ne!(altered, tail);
    schema::idle_agents::remember(&db, &id, &child, 7, &altered).unwrap();
    assert!(writer.idle_materials(&child, 7).is_err());
    let other_tail: String = db
        .query_row(
            "SELECT tail FROM plain_agents WHERE session_id=?1",
            [&other],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(other_tail, old);
    db.execute(
        "UPDATE agents SET definition_json='{' WHERE session_id=?1 AND agent_id=?2",
        params![id, child],
    )
    .unwrap();
    writer
        .restore_session_media(&record, &legacy, |_, _, _| Ok(()))
        .unwrap();
    assert!(writer.idle_materials(&child, 7).is_err());
    let invalid = children();
    assert!(invalid[0].context_json.is_some());
    writer
        .restore_session_media(&record, &invalid, |_, _, _| Ok(()))
        .unwrap();
    assert!(children()[0].context_json.is_some());
}

#[test]
fn complex_child_marker_requires_complete_scan_and_tracks_dependencies() {
    use tars_kernel::history::{
        HISTORY_FORMAT, HistoryRecord, HistoryTrigger, RangeReplacement, RewriteKind,
    };
    let (_dir, store, session, writer) = setup();
    let record = writer.commit(&op(&session, None, "live")).unwrap();
    let child = Uuid::now_v7().to_string();
    let other = Uuid::now_v7().to_string();
    let db = schema::open_read_write(store.db_path()).unwrap();
    let media = format!(
        "media:sha256:{}",
        tars_context::media::sha256_hex(b"GIF89a")
    );
    let doc = HistoryRecord {
        format: HISTORY_FORMAT.into(),
        conversation_id: session.clone(),
        record_id: Uuid::now_v7().to_string(),
        created_at_ms: 1,
        trigger: HistoryTrigger::Manual,
        kind: RewriteKind::Summarize,
        estimate_before: 100,
        estimate_after: 10,
        replacements: vec![RangeReplacement {
            range: 0..1,
            inserted_ids: vec![new_block_id()],
            originals: vec![ContextBlock::new(
                new_block_id(),
                BlockContent::Message {
                    role: causa::kernel::Role::User,
                    parts: vec![ContentPart::Media(MediaRef::new(
                        "image/gif",
                        media.clone(),
                    ))],
                },
                BlockMeta::default(),
            )],
        }],
    };
    let entry = doc.index_entry();
    for (agent, history) in [
        (&child, serde_json::to_string(&[&entry]).unwrap()),
        (&other, "[]".into()),
    ] {
        db.execute("INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
            context_json,history_index_json,created_at_ms,updated_at_ms)
            SELECT session_id,?2,?2,'reusable',definition_json,7,context_json,?3,1,1
            FROM agents WHERE session_id=?1 AND agent_id=?1",params![session,agent,history]).unwrap();
    }
    let children = || writer.reopen_children(|_| false).unwrap();
    let deferred = |id: &str| {
        children()
            .iter()
            .any(|r| r.agent_id == id && r.context_json.is_none())
    };
    let scan = || {
        writer.restore_session_media(&record, &children(), |id, blobs, archived| {
            assert_eq!(id, child);
            assert!(blobs.is_empty());
            assert_eq!(archived, vec![(media.clone(), 6)]);
            Ok(())
        })
    };
    let add_image = || {
        db.execute(
            "INSERT OR REPLACE INTO artifacts VALUES(?1,?2,?3,x'474946383961')",
            params![session, child, media],
        )
        .unwrap()
    };
    add_image();
    scan().unwrap();
    assert!(!deferred(&child)); // Missing history cannot prove cleanup is safe.
    assert!(deferred(&other));
    db.execute(
        "INSERT INTO history_records VALUES(?1,?2,?3,1,'summarize','{}',?4)",
        params![
            session,
            child,
            doc.record_id,
            serde_json::to_string(&doc).unwrap()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO artifacts VALUES(?1,?2,'orphan',x'00')",
        params![session, child],
    )
    .unwrap();
    db.execute_batch("CREATE TRIGGER fail_cleanup BEFORE DELETE ON artifacts BEGIN SELECT RAISE(ABORT,'rollback'); END;").unwrap();
    assert!(scan().is_err());
    assert!(!deferred(&child));
    db.execute_batch("DROP TRIGGER fail_cleanup").unwrap();
    scan().unwrap();
    assert!(deferred(&child));
    assert_eq!(writer.idle_materials(&child, 7).unwrap().2, vec![entry]);
    assert!(
        writer
            .reopen_children(|id| id == child)
            .unwrap()
            .iter()
            .any(|r| r.agent_id == child && r.context_json.is_some())
    );
    scan().unwrap();
    db.execute_batch("BEGIN; UPDATE history_records SET document_json='{'; ROLLBACK;")
        .unwrap();
    assert!(deferred(&child));
    add_image();
    assert!(!deferred(&child));
    scan().unwrap();
    db.execute_batch(
        "DROP TRIGGER plain_agents_artifacts_update; UPDATE artifacts SET content=x'00'",
    )
    .unwrap();
    assert!(!deferred(&child));
    assert!(deferred(&other));
    assert!(scan().is_err());
    add_image();
    scan().unwrap();
    db.execute_batch("UPDATE history_records SET document_json='{'")
        .unwrap();
    assert!(!deferred(&child));
    assert!(scan().is_err());
}
