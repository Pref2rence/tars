use super::*;

fn sorted_operation_ids(rows: &[StoredOperationRow]) -> Vec<&str> {
    let mut ids: Vec<_> = rows.iter().map(|row| row.operation_id.as_str()).collect();
    ids.sort_unstable();
    ids
}

#[test]
fn read_operation_lineage_walks_self_and_every_ancestor_inside_one_session() {
    let (_dir, store, session_id, _writer) = setup_session();
    let (other_session, _other_writer) = create_session(&store);

    let root = "00000000-0000-4000-8000-0000000000a1";
    let child = "00000000-0000-4000-8000-0000000000a2";
    let grandchild = "00000000-0000-4000-8000-0000000000a3";
    let sibling = "00000000-0000-4000-8000-0000000000a4";

    let conn = schema::open_read_write(store.db_path()).unwrap();
    for (id, parent) in [
        (root, None),
        (child, Some(root)),
        (grandchild, Some(child)),
        (sibling, Some(root)),
    ] {
        conn.execute(
            "INSERT INTO operations (operation_id,session_id,target_agent_id,parent_operation_id,
             execution_mode,on_parent_complete,depth,status,input_json,result_text,result_bytes,
             created_at_ms) VALUES (?1,?2,?2,?3,'sync','continue',1,'completed','{}','terminal',8,1000)",
            params![id, session_id, parent],
        )
        .unwrap();
    }
    // A cross-session parent link is data, not ancestry: recursion stays local.
    let foreign = Uuid::now_v7().to_string();
    conn.execute(
        "INSERT INTO operations (operation_id,session_id,target_agent_id,parent_operation_id,
         execution_mode,on_parent_complete,depth,status,input_json,created_at_ms)
         VALUES (?1,?2,?2,?3,'sync','continue',1,'creating','{}',1000)",
        params![foreign, other_session, grandchild],
    )
    .unwrap();

    let deepest = store
        .read_operation_lineage(&session_id, grandchild)
        .unwrap();
    assert_eq!(sorted_operation_ids(&deepest), [root, child, grandchild]);
    assert_eq!(
        sorted_operation_ids(&store.read_operation_branch(&session_id, child).unwrap()),
        [root, child, grandchild]
    );
    // Terminal rows keep the reopen projection: no finished result text.
    assert!(deepest.iter().all(|row| row.result_text.is_none()));
    assert_eq!(
        sorted_operation_ids(&store.read_operation_lineage(&session_id, root).unwrap()),
        [root]
    );
    assert_eq!(
        sorted_operation_ids(&store.read_operation_lineage(&session_id, sibling).unwrap()),
        [root, sibling]
    );
    // The foreign row only reaches itself; unknown ids and sessions stay empty.
    assert_eq!(
        sorted_operation_ids(
            &store
                .read_operation_lineage(&other_session, &foreign)
                .unwrap()
        ),
        [foreign.as_str()]
    );
    assert!(
        store
            .read_operation_lineage(&session_id, &Uuid::now_v7().to_string())
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .read_operation_lineage(&Uuid::now_v7().to_string(), grandchild)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn read_operation_lineage_truncates_corrupt_parent_cycles() {
    let (_dir, store, session_id, _writer) = setup_session();
    let cycle_a = "00000000-0000-4000-8000-0000000000b1";
    let cycle_b = "00000000-0000-4000-8000-0000000000b2";
    let self_cycle = "00000000-0000-4000-8000-0000000000b3";

    let conn = schema::open_read_write(store.db_path()).unwrap();
    for (id, parent) in [
        (cycle_a, None),
        (cycle_b, Some(cycle_a)),
        (self_cycle, None),
    ] {
        conn.execute(
            "INSERT INTO operations (operation_id,session_id,target_agent_id,parent_operation_id,
             execution_mode,on_parent_complete,depth,status,input_json,created_at_ms)
             VALUES (?1,?2,?2,?3,'sync','continue',1,'creating','{}',1000)",
            params![id, session_id, parent],
        )
        .unwrap();
    }
    // Parent links are plain foreign keys, so a corrupt store can hold cycles.
    conn.execute(
        "UPDATE operations SET parent_operation_id = ?1 WHERE operation_id = ?2",
        params![cycle_b, cycle_a],
    )
    .unwrap();
    conn.execute(
        "UPDATE operations SET parent_operation_id = ?1 WHERE operation_id = ?1",
        params![self_cycle],
    )
    .unwrap();

    assert_eq!(
        sorted_operation_ids(&store.read_operation_lineage(&session_id, cycle_a).unwrap()),
        [cycle_a, cycle_b]
    );
    assert_eq!(
        sorted_operation_ids(&store.read_operation_branch(&session_id, cycle_b).unwrap()),
        [cycle_a, cycle_b]
    );
    assert_eq!(
        sorted_operation_ids(
            &store
                .read_operation_lineage(&session_id, self_cycle)
                .unwrap()
        ),
        [self_cycle]
    );
}

#[test]
fn operation_cache_rebuilds_and_never_acknowledges_an_invalid_delta() {
    let (_dir, store, session, writer) = setup_session();
    let conn = schema::open_read_write(store.db_path()).unwrap();
    // A v9 database predating the cache must work without migration.
    conn.execute_batch(
        "DROP TRIGGER operation_append; DROP TRIGGER operation_edit;
        DROP TRIGGER operation_remove; DROP TRIGGER operation_replace;
        DROP TRIGGER operation_update_replace; DROP TABLE operation_delta; DROP TABLE operation_totals;
        DROP INDEX idx_operations_spawn_candidates; DROP INDEX idx_operations_active_session;",
    )
    .unwrap();
    assert!(!writer.reconcile_on_reopen(2000).unwrap().has_operations);
    let insert = |op: &str, depth: i64| {
        conn.execute(
            "INSERT INTO operations(operation_id,session_id,target_agent_id,execution_mode,
            on_parent_complete,depth,status,input_json,created_at_ms)
            VALUES(?1,?2,?2,'sync','continue',?3,'running','{}',1000)",
            params![op, session, depth],
        )
        .unwrap();
    };
    let pending = || {
        conn.query_row("SELECT count(*) FROM operation_delta", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    let totals = |count, depth| vec![(session.clone(), count, depth)];
    let first = Uuid::now_v7().to_string();
    let second = Uuid::now_v7().to_string();
    insert(&first, 2);
    assert_eq!(
        writer
            .reconcile_on_reopen(2000)
            .unwrap()
            .interrupted_operations,
        1
    );
    assert_eq!(writer.operation_totals().unwrap(), totals(1, 2));
    conn.execute("UPDATE operation_totals SET totals=x'ff'", [])
        .unwrap();
    assert_eq!(writer.operation_totals().unwrap(), totals(1, 2));
    insert(&second, i64::from(u32::MAX) + 1);
    assert_eq!(
        writer
            .reconcile_on_reopen(3000)
            .unwrap()
            .interrupted_operations,
        1
    );
    assert!(writer.operation_totals().is_err());
    assert_eq!(pending(), 1);
    conn.execute(
        "UPDATE operations SET depth=4 WHERE operation_id=?1",
        [&second],
    )
    .unwrap();
    assert_eq!(pending(), 1);
    assert_eq!(writer.operation_totals().unwrap(), totals(2, 4));
    assert_eq!(pending(), 0);
    // A missing trigger can hide an append. Reinstallation discards the snapshot.
    conn.execute_batch("DROP TRIGGER operation_append").unwrap();
    conn.execute(
        "INSERT INTO operations(operation_id,session_id,target_agent_id,execution_mode,
        on_parent_complete,depth,status,input_json,created_at_ms)
        VALUES(?1,?2,?2,'sync','continue',7,'completed','{}',1000)",
        params![Uuid::now_v7().to_string(), session],
    )
    .unwrap();
    assert_eq!(pending(), 0);
    writer.reconcile_on_reopen(4000).unwrap();
    assert_eq!(writer.operation_totals().unwrap(), totals(3, 7));
    assert_eq!(
        schema::read_user_version(&conn).unwrap(),
        schema::SCHEMA_VERSION
    );
}

#[test]
fn operation_totals_tracks_appends_edits_deletes_and_rollbacks_per_session() {
    let (_dir, store, session, writer) = setup_session();
    let (other, other_writer) = create_session(&store);

    let op1 = "00000000-0000-4000-8000-0000000000c1";
    let op2 = "00000000-0000-4000-8000-0000000000c2";
    let op3 = "00000000-0000-4000-8000-0000000000c3";
    let conn = schema::open_read_write(store.db_path()).unwrap();
    let insert = |owner: &str, op: &str, depth: i64| {
        conn.execute(
            "INSERT INTO operations (operation_id,session_id,target_agent_id,execution_mode,
             on_parent_complete,depth,status,input_json,created_at_ms)
             VALUES (?1,?2,?2,'background','continue',?3,'completed','{}',1000)",
            params![op, owner, depth],
        )
        .unwrap();
    };
    let totals = || writer.operation_totals().unwrap();
    let want = |count: usize, depth: u32| [(session.clone(), count, depth)];

    insert(&session, op1, 1);
    insert(&session, op2, 3);
    assert!(writer.reconcile_on_reopen(2_000).unwrap().has_operations);
    assert_eq!(totals(), want(2, 3));
    assert_eq!(totals(), want(2, 3));

    insert(&session, op3, 2);
    assert_eq!(totals(), want(3, 3));

    conn.execute(
        "UPDATE operations SET depth = 5 WHERE operation_id = ?1",
        [op3],
    )
    .unwrap();
    assert_eq!(totals(), want(3, 5));

    conn.execute_batch("BEGIN").unwrap();
    conn.execute("DELETE FROM operations WHERE operation_id = ?1", [op3])
        .unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(totals(), want(3, 5));

    conn.execute("DELETE FROM operations WHERE operation_id = ?1", [op2])
        .unwrap();
    assert_eq!(totals(), want(2, 5));

    insert(&other, &other, 1);
    assert!(
        other_writer
            .reconcile_on_reopen(2_000)
            .unwrap()
            .has_operations
    );
    assert_eq!(totals(), want(2, 5));
    assert_eq!(
        other_writer.operation_totals().unwrap(),
        [(other.clone(), 1usize, 1u32)]
    );
}

#[test]
fn saved_child_summaries_exclude_history_media_and_spilled_references() {
    use causa::kernel::{ContentPart, MediaRef};
    use tars_kernel::history::{HistoryRecordEntry, HistoryTrigger, RewriteKind};
    let (_dir, store, session, writer) = setup_session();
    let child = Uuid::now_v7().to_string();
    let db = schema::open_read_write(store.db_path()).unwrap();
    db.execute(
        "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
            context_json,created_at_ms,updated_at_ms)
         SELECT session_id,?2,'child','reusable',definition_json,0,context_json,1,5000
         FROM agents WHERE session_id=?1 AND agent_id=?1",
        params![session, child],
    )
    .unwrap();
    let save = |rev: u64, context: Context, history: Vec<HistoryRecordEntry>, media_blobs| {
        writer
            .commit_outbox(&OutboxCommitRequest {
                commit_id: Uuid::now_v7().to_string(),
                expected_session_revision: rev + 1,
                updated_at_ms: 3000,
                agent_update: Some(AgentMaterialUpdate {
                    agent_id: child.clone(),
                    expected_material_revision: rev,
                    context_json: serde_json::to_string(&context).unwrap(),
                    history_index_json: serde_json::to_string(&history).unwrap(),
                    usage_json: None,
                    media_blobs,
                }),
                operation_update: None,
                new_events: vec![],
                delivered_event_ids: vec![],
                dropped_event_ids: vec![],
            })
            .unwrap();
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM plain_agents WHERE session_id=?1 AND agent_id=?2)",
            params![session, child],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    };
    let media = |reference: String| {
        Context::from_blocks(vec![ContextBlock::new(
            new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![ContentPart::Media(MediaRef::new("image/png", reference))],
            },
            BlockMeta::default(),
        )])
        .unwrap()
    };
    assert!(save(0, Context::new(), vec![], vec![]));
    let projected = writer.reopen_children(|_| false).unwrap();
    assert_eq!(projected[0].updated_at_ms, 5000);
    assert!(projected[0].context_json.is_none());
    let entry = HistoryRecordEntry {
        record_id: Uuid::now_v7().to_string(),
        created_at_ms: 1,
        trigger: HistoryTrigger::Manual,
        kind: RewriteKind::Summarize,
        removed_block_count: 1,
        inserted_block_ids: vec![new_block_id()],
    };
    assert!(!save(1, Context::new(), vec![entry], vec![]));
    assert!(!save(
        2,
        media(format!("artifact:{}", Uuid::now_v7())),
        vec![],
        vec![]
    ));
    let key = format!("media:sha256:{}", "a".repeat(64));
    assert!(!save(
        3,
        media(key.clone()),
        vec![],
        vec![(key, Arc::from(&b"invalid"[..]))]
    ));
}

#[test]
fn legacy_sync_operation_rows_decode_replay_and_invalid_execution_mode_fails_closed() {
    let (_dir, store, session_id, writer) = setup_session();
    let child_id = Uuid::now_v7().to_string();
    let sync_op_id = Uuid::now_v7().to_string();
    let def = definition();

    writer
        .admit_operation(&AdmitOperationRequest {
            commit_id: Uuid::now_v7().to_string(),
            operation_id: sync_op_id.clone(),
            target_agent_id: child_id.clone(),
            parent_operation_id: None,
            parent_agent_id: Some(session_id.clone()),
            source_block_id: Some("legacy-sync-block".into()),
            dedup_fingerprint: Some("fp-legacy-sync".into()),
            on_parent_complete: OnParentComplete::Continue,
            depth: 1,
            input_json: "{\"prompt\":\"legacy sync\"}".into(),
            created_at_ms: 2_000,
            new_agent: Some(new_agent_row(&child_id, "legacy-worker", &def)),
        })
        .unwrap();

    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "UPDATE operations
         SET execution_mode = 'sync',
             status = 'completed',
             result_text = 'legacy sync output',
             result_bytes = 18,
             finished_at_ms = 2500
         WHERE session_id = ?1 AND operation_id = ?2",
        params![&session_id, &sync_op_id],
    )
    .unwrap();

    let decoded = store
        .read_operation(&session_id, &sync_op_id)
        .unwrap()
        .expect("legacy sync row");
    assert_eq!(decoded.status, OperationStatus::Completed);
    assert_eq!(decoded.result_text.as_deref(), Some("legacy sync output"));
    assert_eq!(store.list_operations(&session_id).unwrap().len(), 1);

    let page = store
        .read_agent_output_page(&session_id, &sync_op_id, 0, 64)
        .unwrap()
        .expect("page");
    assert_eq!(page.page.content, "legacy sync output");

    let mut visited = Vec::new();
    store
        .visit_operations_for_reopen(&session_id, |row| visited.push(row.operation_id))
        .unwrap();
    assert_eq!(visited, vec![sync_op_id.clone()]);

    let replay = writer
        .admit_operation(&AdmitOperationRequest {
            commit_id: Uuid::now_v7().to_string(),
            operation_id: Uuid::now_v7().to_string(),
            target_agent_id: child_id.clone(),
            parent_operation_id: None,
            parent_agent_id: Some(session_id.clone()),
            source_block_id: Some("legacy-sync-block".into()),
            dedup_fingerprint: Some("fp-legacy-sync".into()),
            on_parent_complete: OnParentComplete::Continue,
            depth: 1,
            input_json: "{\"prompt\":\"legacy sync\"}".into(),
            created_at_ms: 3_000,
            new_agent: None,
        })
        .unwrap();
    assert_eq!(replay, AdmitOperationOutcome::Replayed(decoded));

    assert!(
        conn.execute(
            "UPDATE operations SET execution_mode = 'bogus' WHERE session_id = ?1 AND operation_id = ?2",
            params![&session_id, &sync_op_id],
        )
        .is_err()
    );

    conn.execute_batch("PRAGMA ignore_check_constraints = ON;")
        .unwrap();
    conn.execute(
        "UPDATE operations SET execution_mode = 'bogus' WHERE session_id = ?1 AND operation_id = ?2",
        params![&session_id, &sync_op_id],
    )
    .unwrap();
    drop(conn);

    for err in [
        store.read_operation(&session_id, &sync_op_id).unwrap_err(),
        store.list_operations(&session_id).unwrap_err(),
        store
            .read_agent_output_page(&session_id, &sync_op_id, 0, 64)
            .unwrap_err(),
        store
            .visit_operations_for_reopen(&session_id, |_| {})
            .unwrap_err(),
    ] {
        match err {
            StoreError::InvalidDatabase(msg) => {
                assert!(
                    msg.contains("unknown operation execution mode: 'bogus'"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected StoreError::InvalidDatabase, got {other:?}"),
        }
    }
}
