use super::*;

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

    {
        let conn = schema::open_read_write(store.db_path()).unwrap();
        conn.execute(
            "UPDATE agents SET context_json = 'broken json' WHERE session_id = ?1",
            params![id_corrupt],
        )
        .unwrap();
    }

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

    assert!(matches!(
        store.resolve_selector(id_corrupt).unwrap(),
        SelectorResolution::Matched(ref matched) if matched == id_corrupt
    ));
    assert!(matches!(
        store.resolve_selector("latest").unwrap(),
        SelectorResolution::Matched(ref matched) if matched == id_new
    ));
    assert!(matches!(
        store.resolve_selector("DEAD0002").unwrap(),
        SelectorResolution::Matched(ref matched) if matched == id_new
    ));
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
    let mk_agent = |id: &str, name: &str, ts: u64| NewAgentRow {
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
        .admit_operation(&AdmitOperationRequest {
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
        .admit_operation(&AdmitOperationRequest {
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

    assert_eq!(store.list_agents(&session_id).unwrap().len(), 3);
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
    record.history.push(crate::history::HistoryRecordEntry {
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
        [i64::try_from(crate::history::MAX_HISTORY_BYTES + 1).unwrap()],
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
        .unwrap();
    };
    add_image();
    scan().unwrap();
    assert!(!deferred(&child));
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
