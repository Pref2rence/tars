use super::*;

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

    assert!(matches!(
        store.rename_session(&missing_id, Some("Title")),
        Err(StoreError::NotFound(_))
    ));
    assert!(!store.db_path().exists());

    let id = Uuid::now_v7().to_string();
    let writer = store.acquire_writer(&id).unwrap();
    let initial = op(&id, None, "initial");
    writer.commit(&initial).unwrap();
    drop(writer);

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

    let renamed = store.rename_session(&id, Some("  My Session  ")).unwrap();
    assert_eq!(renamed.title.as_deref(), Some("My Session"));
    assert_eq!(renamed.revision, 2);
    assert!(renamed.updated_at_ms >= unchanged.updated_at_ms);
    assert_eq!(store.read_saved(&id).unwrap().unwrap(), renamed);

    let cleared = store.rename_session(&id, None).unwrap();
    assert_eq!(cleared.title, None);
    assert_eq!(cleared.revision, 3);
    assert_eq!(store.read_saved(&id).unwrap().unwrap(), cleared);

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

    assert!(matches!(
        store.delete_session(&missing_id),
        Err(StoreError::NotFound(_))
    ));
    assert!(!store.db_path().exists());

    let s1 = Uuid::now_v7().to_string();
    let s2 = Uuid::now_v7().to_string();
    let writer1 = store.acquire_writer(&s1).unwrap();
    writer1.commit(&op(&s1, None, "s1")).unwrap();

    let child1_id = Uuid::now_v7().to_string();
    let child2_id = Uuid::now_v7().to_string();
    let op1_id = Uuid::now_v7().to_string();
    let op2_id = Uuid::now_v7().to_string();
    let def = definition();
    let new_agent = |aid: &str, name: &str| NewAgentRow {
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
        .admit_operation(&AdmitOperationRequest {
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
        .admit_operation(&AdmitOperationRequest {
            commit_id: Uuid::now_v7().to_string(),
            operation_id: op2_id,
            target_agent_id: child2_id.clone(),
            parent_operation_id: Some(op1_id),
            parent_agent_id: Some(child1_id),
            source_block_id: Some(Uuid::now_v7().to_string()),
            dedup_fingerprint: Some("fp-2".into()),
            on_parent_complete: tars_execution::events::OnParentComplete::Cancel,
            depth: 2,
            input_json: "{\"p\":2}".into(),
            created_at_ms: 3_000,
            new_agent: Some(new_agent(&child2_id, "c2")),
        })
        .unwrap();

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
        crate::history::HistoryStore::new_strict_for_agent(store.root(), &s1, &s1, Vec::new());
    let _art_id = hist_store.persist_spilled_artifact(b"spilled s1").unwrap();
    let rec_id = Uuid::now_v7().to_string();
    let orig_block = ContextBlock::new(
        new_block_id(),
        BlockContent::text(causa::kernel::Role::User, "orig"),
        BlockMeta::default(),
    );
    hist_store
        .write(&crate::history::HistoryRecord {
            format: crate::history::HISTORY_FORMAT.into(),
            conversation_id: s1.clone(),
            record_id: rec_id,
            created_at_ms: 2_000,
            trigger: tars_kernel::history::HistoryTrigger::Manual,
            kind: tars_kernel::history::RewriteKind::Summarize,
            estimate_before: 100,
            estimate_after: 20,
            replacements: vec![crate::history::RangeReplacement {
                range: 0..1,
                originals: vec![orig_block],
                inserted_ids: vec![new_block_id()],
            }],
        })
        .unwrap();

    store
        .write_workspace_rules_trust(&workspace, "version = 1\n")
        .unwrap();
    store
        .write_workspace_agents_trust(&workspace, "explore.md=deadbeef\n")
        .unwrap();
    let writer2 = store.acquire_writer(&s2).unwrap();
    writer2.commit(&op(&s2, None, "s2")).unwrap();
    drop(writer2);

    assert!(matches!(
        store.delete_session(&s1),
        Err(StoreError::Occupied(_))
    ));
    assert!(store.read_saved(&s1).unwrap().is_some());
    drop(writer1);

    assert!(matches!(
        store.delete_session("bad-uuid"),
        Err(StoreError::InvalidIdentity(_))
    ));
    assert!(matches!(
        store.delete_session(&missing_id),
        Err(StoreError::NotFound(_))
    ));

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

    assert!(matches!(
        store.fork_session(&s1, &s2, None),
        Err(StoreError::NotFound(_))
    ));
    assert!(!store.db_path().exists());

    let writer1 = store.acquire_writer(&s1).unwrap();
    writer1.commit(&op(&s1, None, "seed")).unwrap();

    let hist_store =
        crate::history::HistoryStore::new_strict_for_agent(store.root(), &s1, &s1, Vec::new());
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
    let history_doc = crate::history::HistoryRecord {
        format: crate::history::HISTORY_FORMAT.into(),
        conversation_id: s1.clone(),
        record_id: rec_id.clone(),
        created_at_ms: 2_000,
        trigger: tars_kernel::history::HistoryTrigger::Manual,
        kind: tars_kernel::history::RewriteKind::Summarize,
        estimate_before: 500,
        estimate_after: 100,
        replacements: vec![crate::history::RangeReplacement {
            range: 0..2,
            originals: vec![orig_call_block, orig_res_block],
            inserted_ids: vec![summary_block.id()],
        }],
    };
    hist_store.write(&history_doc).unwrap();
    let hist_entry = history_doc.index_entry();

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

    let child_id = Uuid::now_v7().to_string();
    writer1
        .admit_operation(&AdmitOperationRequest {
            commit_id: Uuid::now_v7().to_string(),
            operation_id: Uuid::now_v7().to_string(),
            target_agent_id: child_id.clone(),
            parent_operation_id: None,
            parent_agent_id: Some(s1.clone()),
            source_block_id: Some(Uuid::now_v7().to_string()),
            dedup_fingerprint: Some("fp".into()),
            on_parent_complete: tars_execution::events::OnParentComplete::Continue,
            depth: 1,
            input_json: "{}".into(),
            created_at_ms: 4_000,
            new_agent: Some(NewAgentRow {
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

    assert!(matches!(
        store.fork_session(&s1, &s2, Some("Duplicate")),
        Err(StoreError::AlreadyExists(_))
    ));

    assert_eq!(store.list_agents(&s2).unwrap().len(), 1);
    assert_eq!(store.list_operations(&s2).unwrap().len(), 0);
    assert_eq!(store.list_pending_inbox_events(&s2, &s2).unwrap().len(), 0);

    store.delete_session(&s1).unwrap();
    let s2_hist = crate::history::HistoryStore::open_read_only_for_agent(store.root(), &s2, &s2);
    assert_eq!(s2_hist.read(&rec_id).unwrap().conversation_id, s2);
    let s2_hist_indexed = crate::history::HistoryStore::new_strict_for_agent(
        store.root(),
        &s2,
        &s2,
        forked.history.clone(),
    );
    assert_eq!(
        s2_hist_indexed
            .read_original_block(&rec_id, orig_res_id)
            .unwrap()
            .id(),
        orig_res_id
    );
    assert_eq!(
        s2_hist_indexed
            .read_spilled_artifact(&spilled_id, None)
            .unwrap(),
        b"spilled artifact body"
    );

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

#[test]
fn folder_trust_missing_db_and_version_bounds_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    assert!(!store.is_workspace_folder_trusted(&workspace).unwrap());
    assert!(store.list_trusted_workspace_folders().unwrap().is_empty());
    assert!(!store.revoke_workspace_folder_trust(&workspace).unwrap());
    assert!(!store.db_path().exists());

    store.trust_workspace_folder(&workspace).unwrap();
    let conn = schema::open_read_write(store.db_path()).unwrap();
    let future_version = schema::SCHEMA_VERSION + 1;
    conn.execute_batch(&format!("PRAGMA user_version = {future_version};"))
        .unwrap();
    drop(conn);

    for err in [
        schema::open_read_only(store.db_path()).unwrap_err(),
        schema::open_read_write(store.db_path()).unwrap_err(),
        store.is_workspace_folder_trusted(&workspace).unwrap_err(),
        store.trust_workspace_folder(&workspace).unwrap_err(),
        store.list_trusted_workspace_folders().unwrap_err(),
        store.revoke_workspace_folder_trust(&workspace).unwrap_err(),
    ] {
        assert!(matches!(
            err,
            StoreError::UnsupportedSchemaVersion {
                found,
                supported: schema::SCHEMA_VERSION
            } if found == future_version
        ));
    }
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

    assert!(!store.is_workspace_folder_trusted(&missing_dir).unwrap());
    assert!(!store.db_path().exists());
    assert!(matches!(
        store.trust_workspace_folder(&file_path).unwrap_err(),
        StoreError::Io(_)
    ));

    store.trust_workspace_folder(&ws_a).unwrap();
    assert!(store.is_workspace_folder_trusted(&ws_a).unwrap());
    assert!(!store.is_workspace_folder_trusted(&ws_b).unwrap());
    assert_eq!(store.read_workspace_rules_trust(&ws_a).unwrap(), None);
    assert_eq!(store.read_workspace_agents_trust(&ws_a).unwrap(), None);
    assert!(store.list_summaries().unwrap().is_empty());

    let canon_a = fs::canonicalize(&ws_a).unwrap();
    let canon_b = fs::canonicalize(&ws_b).unwrap();
    let hash_a = sha256_hex(canon_a.as_os_str().as_encoded_bytes());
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

    let conn = schema::open_read_write(store.db_path()).unwrap();
    for (canon, ts) in [
        (&canon_alpha, 1000_i64),
        (&canon_beta, 1000_i64),
        (&canon_gamma, 2000_i64),
    ] {
        let hash = sha256_hex(canon.as_os_str().as_encoded_bytes());
        conn.execute(
            "UPDATE trusted_workspaces SET trusted_at_ms = ?1 WHERE workspace_hash = ?2",
            params![ts, hash],
        )
        .unwrap();
    }
    drop(conn);

    assert_eq!(
        store.list_trusted_workspace_folders().unwrap(),
        vec![
            TrustedWorkspaceFolder {
                workspace_root: canon_gamma,
                trusted_at_ms: 2000,
            },
            TrustedWorkspaceFolder {
                workspace_root: canon_alpha,
                trusted_at_ms: 1000,
            },
            TrustedWorkspaceFolder {
                workspace_root: canon_beta,
                trusted_at_ms: 1000,
            },
        ]
    );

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

    let sid = Uuid::now_v7().to_string();
    let writer = store.acquire_writer(&sid).unwrap();
    writer.commit(&op(&sid, None, "keep me")).unwrap();
    drop(writer);
    store
        .write_workspace_rules_trust(&ws, "version = 1\n")
        .unwrap();
    store.trust_workspace_folder(&ws).unwrap();
    store.trust_workspace_folder(&deleted_ws).unwrap();

    assert!(store.revoke_workspace_folder_trust(&ws).unwrap());
    assert!(!store.is_workspace_folder_trusted(&ws).unwrap());
    assert!(!store.revoke_workspace_folder_trust(&ws).unwrap());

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
        )
        .unwrap();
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

    let cp1 = NewCheckpointCommit {
        checkpoint: StoredCheckpoint {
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
            files: vec![StoredCheckpointFile {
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
    let cp2 = NewCheckpointCommit {
        checkpoint: StoredCheckpoint {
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
                StoredCheckpointFile {
                    rel_path: "b.txt".into(),
                    existed: true,
                    file_mode: Some(0o755),
                    pre_sha256: Some("pre2".into()),
                    post_sha256: Some("post2".into()),
                    pre_blob_id: Some(blob2_id.clone()),
                    size_bytes: 7,
                },
                StoredCheckpointFile {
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

    let writer_b = store.acquire_writer(&sid_b).unwrap();
    let commit_b = op(&sid_b, None, "session B");
    let blob_b_id = Uuid::now_v7().to_string();
    let cp_b = NewCheckpointCommit {
        checkpoint: StoredCheckpoint {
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
            files: vec![StoredCheckpointFile {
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

    let listed_a = store.list_checkpoints(&sid_a, &sid_a).unwrap();
    assert_eq!(listed_a.len(), 2);
    assert_eq!(listed_a[0].checkpoint_id, cp2_id);
    assert_eq!(listed_a[1].checkpoint_id, cp1_id);
    assert_eq!(
        store
            .read_checkpoint_blobs(&sid_a, &sid_a, &[blob1_id.clone(), blob2_id.clone()])
            .unwrap()
            .len(),
        2
    );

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
    assert_eq!(
        store
            .read_checkpoint_blobs(&sid_a, &sid_a, &[blob1_id.clone(), blob2_id])
            .unwrap(),
        vec![(blob1_id, b"hello".to_vec())]
    );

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

    assert_eq!(store.list_checkpoints(&sid_b, &sid_b).unwrap().len(), 1);
    assert_eq!(
        store
            .read_checkpoint_blobs(&sid_b, &sid_b, std::slice::from_ref(&blob_b_id))
            .unwrap(),
        vec![(blob_b_id, b"keep".to_vec())]
    );
}

#[test]
fn workspace_repair_preferences_persist_revoke_canonicalize_and_fail_closed_on_tamper() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let ws = dir.path().join("workspace");
    fs::create_dir_all(&ws).unwrap();

    assert!(!store.is_workspace_auto_repair_enabled(&ws).unwrap());
    assert!(!store.db_path().exists());

    store.set_workspace_auto_repair(&ws, true).unwrap();
    assert!(store.is_workspace_auto_repair_enabled(&ws).unwrap());

    #[cfg(unix)]
    {
        let symlink_ws = dir.path().join("workspace-link");
        std::os::unix::fs::symlink(&ws, &symlink_ws).unwrap();
        assert!(store.is_workspace_auto_repair_enabled(&symlink_ws).unwrap());
    }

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

    store.set_workspace_auto_repair(&ws, true).unwrap();
    assert!(store.is_workspace_auto_repair_enabled(&ws).unwrap());
    fs::remove_dir_all(&ws).unwrap();
    store.set_workspace_auto_repair(&ws, false).unwrap();
    assert!(!store.is_workspace_auto_repair_enabled(&ws).unwrap());
}
