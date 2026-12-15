use super::*;

#[tokio::test]
async fn reopen_loads_only_requested_lineages_and_scopes_replay_to_the_parent() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let gateway = ScriptedGateway::simple("stored");
    host.set_test_gateway(Some(gateway.clone()));
    host.set_test_agent_gateway(Some(Arc::new({
        let gw = gateway.clone();
        move |_, _| Some(gw.clone())
    })));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    session.set_coordinator_config(CoordinatorConfig {
        max_delegation_depth: 4,
        max_auto_wakeups: 0,
        ..Default::default()
    });
    let target = session.target();
    let mut first = spawn_req(&entry_id(&session), "first", "a");
    first.source_block_id = Some("same".into());
    let a_rec = session.spawn_agent(first.clone()).await.unwrap();
    let a = session
        .wait_agent_operation(&a_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(a.status, OperationStatus::Completed);
    let mut nested = spawn_req(&a.agent_id, "second", "b");
    nested.caller_operation_id = Some(a.operation_id.clone());
    nested.source_block_id = Some("same".into());
    let b_rec = session.spawn_agent(nested.clone()).await.unwrap();
    let b = session
        .wait_agent_operation(&b_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(b.status, OperationStatus::Completed);
    let mut sibling = nested.clone();
    sibling.name = "sibling".into();
    sibling.source_block_id = Some("other".into());
    let c_rec = session.spawn_agent(sibling).await.unwrap();
    let c = session
        .wait_agent_operation(&c_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(c.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    host.close(&target, ClosePolicy::Save).await.unwrap();
    let calls = gateway.calls.load(Ordering::SeqCst);
    let entered = Arc::new(Notify::new());
    let held = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(entered.clone()),
            wait_for_cancel: true,
            ..ScriptedStep::text("held")
        }],
        "held",
    );
    host.set_test_agent_gateway(Some(Arc::new({
        let gw = gateway.clone();
        move |name, _| {
            if name == "live" {
                Some(held.clone())
            } else {
                Some(gw.clone())
            }
        }
    })));
    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    reopened.set_coordinator_config(CoordinatorConfig {
        max_delegation_depth: 4,
        ..Default::default()
    });
    let coord = reopened.entry.coordinator.get().unwrap();
    assert_eq!(coord.resident_operation_count(), 0);
    let mut cycle = msg_req(&b.agent_id, &a.agent_id, "cycle");
    cycle.caller_operation_id = Some(b.operation_id.clone());
    assert!(matches!(
        reopened.message_agent(cycle).await,
        Err(CoordinatorError::DelegationCycle)
    ));
    assert_eq!(coord.resident_operation_count(), 2);
    for (request, expected) in [(nested.clone(), &b), (first, &a)] {
        let replay = reopened.spawn_agent(request).await.unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.operation_id, expected.operation_id);
        let replay_out = reopened
            .wait_agent_operation(&replay.operation_id)
            .await
            .unwrap();
        assert_eq!(replay_out.result_text, expected.result_text);
    }
    nested.prompt = "different".into();
    assert!(matches!(reopened.spawn_agent(nested).await,
        Err(CoordinatorError::DedupConflict{existing_operation_id}) if existing_operation_id == b.operation_id));
    assert_eq!(coord.resident_operation_count(), 2);
    // A new live grandchild must remain reachable through the restored parent.
    let mut live = spawn_req(&b.agent_id, "live", "hold");
    live.caller_operation_id = Some(b.operation_id.clone());
    let receipt = reopened.spawn_agent(live).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    assert_eq!(
        reopened.cancel_agent(&a.operation_id).await.unwrap().status,
        OperationStatus::Completed
    );
    assert_eq!(coord.resident_operation_count(), 4);
    assert_eq!(
        reopened
            .read_agent(&receipt.operation_id, 0, 1024)
            .await
            .unwrap()
            .status,
        OperationStatus::Cancelled
    );
    assert_eq!(gateway.calls.load(Ordering::SeqCst), calls);
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_child_context_is_loaded_on_demand_and_failure_is_retryable() {
    idle_child_context_reopen_scenario(|_| {}).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn indexed_idle_child_context_is_loaded_on_demand_and_failure_is_retryable() {
    idle_child_context_reopen_scenario(|root| {
        // Existing databases may still have the optional child-header index.
        let db = rusqlite::Connection::open(root.join("tars.db")).unwrap();
        db.execute_batch(
            "CREATE INDEX idx_agents_child_headers ON agents (
                session_id, agent_id, name, preset_name, interaction, definition_json, material_revision
            ) WHERE agent_id <> session_id;"
        )
            .unwrap();
    })
    .await;
}

async fn idle_child_context_reopen_scenario(before_first_open: impl FnOnce(&std::path::Path)) {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let gateway = ScriptedGateway::simple("child response");
    host.set_test_gateway(Some(ScriptedGateway::simple("root ok")));
    host.set_test_agent_gateway(Some(Arc::new({
        let gw = gateway.clone();
        move |_, _| Some(gw.clone())
    })));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let target = session.target();
    let main = entry_id(&session);
    let mut request = spawn_req(&main, "idle", "first");
    request.interaction = AgentInteraction::Reusable;
    let child_rec = session.spawn_agent(request).await.unwrap();
    let child = session
        .wait_agent_operation(&child_rec.operation_id)
        .await
        .unwrap();
    assert_eq!(child.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();
    let id = child.agent_id;
    let expected = session.read_agent_materials(&id).unwrap().context;
    host.close(&target, ClosePolicy::Save).await.unwrap();
    before_first_open(root.path());
    // Check before opening so a fallback scan cannot mask a missing marker.
    let saved = rusqlite::Connection::open_with_flags(
        root.path().join("tars.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let marked: bool = saved
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agents JOIN plain_agents
                 USING(session_id,agent_id,material_revision) WHERE session_id=?1 AND agent_id=?2)",
            rusqlite::params![target.conversation_id().as_str(), id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(marked);
    drop(saved);
    let open = || host.open(target.conversation_id().clone());
    let session = open().await.unwrap();
    let coord = session.entry.coordinator.get().unwrap();
    let db = rusqlite::Connection::open(root.path().join("tars.db")).unwrap();
    db.execute_batch(
        "CREATE TEMP TABLE backup AS SELECT * FROM plain_agents; DELETE FROM plain_agents;",
    )
    .unwrap();
    assert_eq!(session.list_agents().len(), 2);
    assert_eq!(coord.initialized_agent_count(), 1);
    assert!(session.read_agent_materials(&id).is_err());
    assert_eq!(coord.initialized_agent_count(), 1);
    db.execute_batch("INSERT INTO plain_agents SELECT * FROM backup;")
        .unwrap();
    std::thread::scope(|scope| {
        let read = || {
            assert_eq!(
                session.read_agent_materials(&id).unwrap().context.blocks(),
                expected.blocks()
            )
        };
        scope.spawn(read);
        read();
    });
    assert_eq!(coord.initialized_agent_count(), 2);
    assert_eq!(gateway.calls.load(Ordering::SeqCst), 1);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    let session = open().await.unwrap();
    let rec2 = session
        .message_agent(msg_req(&main, &id, "again"))
        .await
        .unwrap();
    let result = session
        .wait_agent_operation(&rec2.operation_id)
        .await
        .unwrap();
    assert_eq!(result.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    assert_eq!(gateway.calls.load(Ordering::SeqCst), 2);
    assert!(
        session
            .read_agent_materials(&id)
            .unwrap()
            .context
            .blocks()
            .starts_with(expected.blocks())
    );
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test]
async fn idle_child_restores_history_and_verifies_active_images_on_use() {
    use causa::kernel::{ContentPart, MediaRef, Role};
    use rusqlite::params;
    use tars_kernel::history::{
        HISTORY_FORMAT, HistoryRecord, HistoryTrigger, RangeReplacement, RewriteKind,
    };
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let gateway = ScriptedGateway::simple("unused");
    host.set_test_gateway(Some(gateway.clone()));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();
    let id = target.conversation_id().as_str();
    let child = uuid::Uuid::now_v7().to_string();
    let key = format!(
        "media:sha256:{}",
        tars_context::media::sha256_hex(b"GIF89a")
    );
    let image = causa::kernel::ContextBlock::new(
        new_block_id(),
        BlockContent::Message {
            role: Role::User,
            parts: vec![ContentPart::Media(MediaRef::new("image/gif", key.clone()))],
        },
        BlockMeta::default(),
    );
    let doc = HistoryRecord {
        format: HISTORY_FORMAT.into(),
        conversation_id: id.into(),
        record_id: uuid::Uuid::now_v7().to_string(),
        created_at_ms: 1,
        trigger: HistoryTrigger::Manual,
        kind: RewriteKind::Summarize,
        estimate_before: 100,
        estimate_after: 10,
        replacements: vec![RangeReplacement {
            range: 0..1,
            inserted_ids: vec![image.id()],
            originals: vec![causa::kernel::ContextBlock::new(
                new_block_id(),
                BlockContent::text(Role::User, "old"),
                BlockMeta::default(),
            )],
        }],
    };
    let context = Context::from_blocks(vec![image]).unwrap();
    let entry = doc.index_entry();
    let db = rusqlite::Connection::open(root.path().join("tars.db")).unwrap();
    db.execute(
        "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
          context_json,history_index_json,created_at_ms,updated_at_ms)
        SELECT session_id,?2,'idle','reusable',definition_json,1,?3,?4,1,1
        FROM agents WHERE session_id=?1 AND agent_id=?1",
        params![
            id,
            child,
            serde_json::to_string(&context).unwrap(),
            serde_json::to_string(&[&entry]).unwrap()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO history_records VALUES(?1,?2,?3,1,'summarize',?4,?5)",
        params![
            id,
            child,
            doc.record_id,
            serde_json::to_string(&entry).unwrap(),
            serde_json::to_string(&doc).unwrap()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO artifacts VALUES(?1,?2,?3,?4)",
        params![id, child, key, b"GIF89a"],
    )
    .unwrap();
    let open = || host.open(target.conversation_id().clone());
    let first = open().await.unwrap();
    host.close(&first.target(), ClosePolicy::Save)
        .await
        .unwrap();
    let hit = open().await.unwrap();
    let snap = hit.read_agent_materials(&child).unwrap();
    assert_eq!(snap.context.blocks(), context.blocks());
    assert_eq!(snap.history, vec![entry]);
    // The active image is registered, but reading the Context has not fetched its bytes.
    let replace = |data: &[u8]| {
        db.execute(
            "UPDATE artifacts SET content=?4 WHERE session_id=?1 AND agent_id=?2 AND artifact_id=?3",
            params![id, child, key, data],
        ).unwrap()
    };
    assert_eq!(replace(b"broken"), 1);
    assert!(
        hit.edit_agent_materials(snap.version.clone(), context.blocks().to_vec())
            .is_err()
    );
    assert_eq!(replace(b"GIF89a"), 1);
    hit.edit_agent_materials(snap.version, context.blocks().to_vec())
        .unwrap();
    host.close(&hit.target(), ClosePolicy::Save).await.unwrap();
    assert_eq!(gateway.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn reopen_resolves_include_workspace_topologically_for_same_ms_smaller_uuid_grandchild() {
    use rusqlite::params;

    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let gateway = ScriptedGateway::simple("unused");
    host.set_test_gateway(Some(gateway));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    let sid = target.conversation_id().as_str();
    let parent = "ffffffff-ffff-7fff-8fff-ffffffffffff";
    let grandchild = "00000000-0000-7000-8000-000000000001";
    let untrusted_parent = "ffffffff-ffff-7fff-8fff-fffffffffff0";
    let untrusted_grandchild = "00000000-0000-7000-8000-000000000002";

    let db = rusqlite::Connection::open(root.path().join("tars.db")).unwrap();
    for (aid, name) in [
        (parent, "parent"),
        (grandchild, "grandchild"),
        (untrusted_parent, "untrusted-parent"),
        (untrusted_grandchild, "untrusted-grandchild"),
    ] {
        db.execute(
            "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
              context_json,history_index_json,created_at_ms,updated_at_ms)
             SELECT session_id,?2,?3,'reusable',definition_json,1,context_json,'[]',1000,1000
             FROM agents WHERE session_id=?1 AND agent_id=?1",
            params![sid, aid, name],
        )
        .unwrap();
    }

    let insert_spawn = |op_id: &str,
                        target_aid: &str,
                        caller_aid: &str,
                        depth: i64,
                        inherited: bool| {
        let mcp_ids = if inherited {
            serde_json::Value::Null
        } else {
            serde_json::json!([])
        };
        let input = serde_json::json!({
            "kind": "spawn_agent",
            "caller_agent_id": caller_aid,
            "narrowing": { "mcp_server_ids": mcp_ids },
            "prompt": "work",
        })
        .to_string();
        db.execute(
                "INSERT INTO operations(operation_id,session_id,target_agent_id,parent_operation_id,
                  parent_agent_id,source_block_id,dedup_fingerprint,execution_mode,on_parent_complete,
                  depth,status,input_json,outcome_json,result_text,result_bytes,created_at_ms,
                  finished_at_ms)
                 VALUES(?1,?2,?3,NULL,?4,NULL,NULL,'sync','continue',?5,'completed',?6,NULL,'ok',2,1000,1000)",
                params![op_id, sid, target_aid, caller_aid, depth, input],
            )
            .unwrap();
    };
    insert_spawn(&uuid::Uuid::now_v7().to_string(), parent, sid, 1, true);
    insert_spawn(
        &uuid::Uuid::now_v7().to_string(),
        grandchild,
        parent,
        2,
        true,
    );
    insert_spawn(
        &uuid::Uuid::now_v7().to_string(),
        untrusted_parent,
        sid,
        1,
        false,
    );
    insert_spawn(
        &uuid::Uuid::now_v7().to_string(),
        untrusted_grandchild,
        untrusted_parent,
        2,
        true,
    );
    drop(db);

    // First reopen validates and populates `plain_agents`; second reopen exercises `Slot::Stored`.
    let first = host.open(target.conversation_id().clone()).await.unwrap();
    {
        let coord = first.entry.coordinator.get().unwrap();
        assert!(coord.agent_includes_workspace(parent));
        assert!(
            coord.agent_includes_workspace(grandchild),
            "grandchild with same created_at_ms and smaller UUID must inherit workspace MCP"
        );
        assert!(!coord.agent_includes_workspace(untrusted_parent));
        assert!(!coord.agent_includes_workspace(untrusted_grandchild));
    }
    host.close(&first.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let second = host.open(target.conversation_id().clone()).await.unwrap();
    let coord = second.entry.coordinator.get().unwrap();
    assert_eq!(coord.initialized_agent_count(), 1);
    assert!(
        second
            .try_read_resident_agent_materials(grandchild)
            .unwrap()
            .is_none(),
        "try_read_resident_agent_materials must not perform SQLite load_idle on Slot::Stored"
    );
    assert_eq!(coord.initialized_agent_count(), 1);
    assert!(coord.agent_includes_workspace(grandchild));
    let _ = second.read_agent_materials(grandchild).unwrap();
    assert!(
        second
            .try_read_resident_agent_materials(grandchild)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        coord.resident_unit_includes_workspace(grandchild),
        Some(true)
    );
    host.close(&second.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test]
async fn cold_reopen_isolates_corrupt_child_json_without_gc_or_empty_context_overwrite() {
    use rusqlite::params;
    use tars_kernel::history::{
        HISTORY_FORMAT, HistoryRecord, HistoryTrigger, RangeReplacement, RewriteKind,
    };

    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let gateway = ScriptedGateway::simple("ok");
    host.set_test_gateway(Some(gateway));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    let sid = target.conversation_id().as_str();
    let good_child = uuid::Uuid::now_v7().to_string();
    let bad_ctx_child = uuid::Uuid::now_v7().to_string();
    let bad_hist_child = uuid::Uuid::now_v7().to_string();
    let invalid_def_child = uuid::Uuid::now_v7().to_string();

    let mut invalid_def_json: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&definition()).unwrap()).unwrap();
    invalid_def_json["compact_threshold"] = serde_json::json!(99);
    let invalid_def_raw = serde_json::to_string(&invalid_def_json).unwrap();

    let db = rusqlite::Connection::open(root.path().join("tars.db")).unwrap();
    let good_ctx = Context::from_blocks(vec![causa::kernel::ContextBlock::new(
        new_block_id(),
        BlockContent::text(causa::kernel::Role::User, "good child"),
        BlockMeta::default(),
    )])
    .unwrap();
    let good_ctx_raw = serde_json::to_string(&good_ctx).unwrap();

    db.execute(
        "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
          context_json,history_index_json,created_at_ms,updated_at_ms)
         SELECT session_id,?2,'good','reusable',definition_json,1,?3,'[]',1,1
         FROM agents WHERE session_id=?1 AND agent_id=?1",
        params![sid, good_child, good_ctx_raw],
    )
    .unwrap();
    db.execute(
        "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
          context_json,history_index_json,created_at_ms,updated_at_ms)
         SELECT session_id,?2,'bad-ctx','reusable',definition_json,1,'{','[]',2,2
         FROM agents WHERE session_id=?1 AND agent_id=?1",
        params![sid, bad_ctx_child],
    )
    .unwrap();
    db.execute(
        "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
          context_json,history_index_json,created_at_ms,updated_at_ms)
         SELECT session_id,?2,'bad-hist','reusable',definition_json,1,?3,'{',3,3
         FROM agents WHERE session_id=?1 AND agent_id=?1",
        params![sid, bad_hist_child, good_ctx_raw],
    )
    .unwrap();
    db.execute(
        "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
          context_json,history_index_json,created_at_ms,updated_at_ms)
         VALUES(?1,?2,'bad-def','reusable',?3,1,?4,'[]',4,4)",
        params![sid, invalid_def_child, invalid_def_raw, good_ctx_raw],
    )
    .unwrap();

    // Attach history_records and artifacts to both corrupt children to verify reopen GC never deletes them.
    for aid in [&bad_ctx_child, &bad_hist_child] {
        let doc = HistoryRecord {
            format: HISTORY_FORMAT.into(),
            conversation_id: sid.into(),
            record_id: uuid::Uuid::now_v7().to_string(),
            created_at_ms: 1,
            trigger: HistoryTrigger::Manual,
            kind: RewriteKind::Summarize,
            estimate_before: 100,
            estimate_after: 10,
            replacements: vec![RangeReplacement {
                range: 0..1,
                inserted_ids: vec![new_block_id()],
                originals: vec![causa::kernel::ContextBlock::new(
                    new_block_id(),
                    BlockContent::text(causa::kernel::Role::User, "archived"),
                    BlockMeta::default(),
                )],
            }],
        };
        db.execute(
            "INSERT INTO history_records VALUES(?1,?2,?3,1,'summarize','{}',?4)",
            params![
                sid,
                aid,
                doc.record_id,
                serde_json::to_string(&doc).unwrap()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO artifacts VALUES(?1,?2,'keep-art',x'0102')",
            params![sid, aid],
        )
        .unwrap();
    }
    drop(db);

    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    assert_eq!(
        reopened
            .read_agent_materials(&good_child)
            .unwrap()
            .context
            .blocks(),
        good_ctx.blocks()
    );
    assert!(
        reopened.agent_snapshot(&invalid_def_child).is_none(),
        "child failing SessionDefinition::validate() must be skipped"
    );

    for bad_id in [&bad_ctx_child, &bad_hist_child] {
        let snap = reopened
            .agent_snapshot(bad_id)
            .expect("listed corrupt child");
        assert!(!snap.executable);
        assert!(snap.assembly_error.is_some());
        assert!(matches!(
            reopened.read_agent_materials(bad_id),
            Err(CoordinatorError::Application(ApplicationError::Store(_))
                | CoordinatorError::Store(_))
        ));
        assert!(matches!(
            reopened.try_read_resident_agent_materials(bad_id),
            Err(CoordinatorError::Store(_))
        ));
        assert!(matches!(
            reopened.inspect_agent_repair(bad_id, None),
            Err(CoordinatorError::Application(ApplicationError::Store(_))
                | CoordinatorError::Store(_))
        ));
        assert!(matches!(
            reopened.prepare_agent_repair(bad_id, RepairMode::RemoveUnpaired),
            Err(CoordinatorError::Application(ApplicationError::Store(_))
                | CoordinatorError::Store(_))
        ));
        assert!(matches!(
            reopened.edit_agent_materials(
                AgentMaterialVersion {
                    target: reopened.target(),
                    agent_id: bad_id.clone(),
                    generation: 0,
                },
                vec![],
            ),
            Err(CoordinatorError::Application(ApplicationError::Store(_))
                | CoordinatorError::Store(_))
        ));
        assert!(matches!(
            reopened
                .message_agent(msg_req(&entry_id(&reopened), bad_id, "hi"))
                .await,
            Err(CoordinatorError::Store(_))
        ));
        assert!(matches!(
            reopened.expanded_agent_conversation(bad_id, None).await,
            Err(ApplicationError::Store(_))
        ));
    }
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // Verify SQLite never overwrote corrupt columns with empty materials and never GC'd their records/artifacts.
    let db = rusqlite::Connection::open(root.path().join("tars.db")).unwrap();
    let raw_ctx: String = db
        .query_row(
            "SELECT context_json FROM agents WHERE session_id=?1 AND agent_id=?2",
            params![sid, bad_ctx_child],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw_ctx, "{");
    let raw_hist: String = db
        .query_row(
            "SELECT history_index_json FROM agents WHERE session_id=?1 AND agent_id=?2",
            params![sid, bad_hist_child],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw_hist, "{");
    for aid in [&bad_ctx_child, &bad_hist_child] {
        let rec_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM history_records WHERE session_id=?1 AND agent_id=?2",
                params![sid, aid],
                |r| r.get(0),
            )
            .unwrap();
        let art_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM artifacts WHERE session_id=?1 AND agent_id=?2",
                params![sid, aid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((rec_count, art_count), (1, 1));
    }
}

#[tokio::test]
async fn outbox_settle_blocks_on_corrupt_archived_media_and_recovers_on_retry_save() {
    use causa::kernel::{ContentPart, MediaRef, Role};
    use rusqlite::params;

    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let gateway = ScriptedGateway::simple("reply");
    host.set_test_gateway(Some(gateway.clone()));
    host.set_test_agent_gateway(Some(Arc::new(move |_, _| Some(gateway.clone()))));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    let sid = target.conversation_id().as_str();
    let child = uuid::Uuid::now_v7().to_string();
    let key = format!(
        "media:sha256:{}",
        tars_context::media::sha256_hex(b"GIF89a")
    );
    let image = causa::kernel::ContextBlock::new(
        new_block_id(),
        BlockContent::Message {
            role: Role::User,
            parts: vec![ContentPart::Media(MediaRef::new("image/gif", key.clone()))],
        },
        BlockMeta::default(),
    );
    let context = Context::from_blocks(vec![image]).unwrap();
    let db = rusqlite::Connection::open(root.path().join("tars.db")).unwrap();
    db.execute(
        "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
          context_json,history_index_json,created_at_ms,updated_at_ms)
         SELECT session_id,?2,'media-child','reusable',definition_json,1,?3,'[]',1,1
         FROM agents WHERE session_id=?1 AND agent_id=?1",
        params![sid, child, serde_json::to_string(&context).unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO artifacts VALUES(?1,?2,?3,?4)",
        params![sid, child, key, b"GIF89a"],
    )
    .unwrap();
    drop(db);

    // First reopen records v2 media marker so second reopen registers lazy archived media without reading bytes.
    let first = host.open(target.conversation_id().clone()).await.unwrap();
    host.close(&first.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    // Corrupt the archived media bytes on disk before running an operation on `media-child`.
    let db = rusqlite::Connection::open(root.path().join("tars.db")).unwrap();
    db.execute_batch("DROP TRIGGER IF EXISTS plain_agents_artifacts_update;")
        .unwrap();
    db.execute(
        "UPDATE artifacts SET content=?4 WHERE session_id=?1 AND agent_id=?2 AND artifact_id=?3",
        params![sid, child, key, b"broken"],
    )
    .unwrap();

    let req = msg_req(&entry_id(&reopened), &child, "follow up");
    let rec = reopened.message_agent(req).await.unwrap();
    let out = reopened
        .wait_agent_operation(&rec.operation_id)
        .await
        .unwrap();
    assert_eq!(out.status, OperationStatus::Completed);

    // Instead of swallowing `CorruptMedia` via `.ok().unwrap_or_default()`, outbox settlement enters SaveBlocked.
    let blocked = reopened.wait_saved().await;
    assert!(
        matches!(blocked, Err(ApplicationError::SaveBlocked(_))),
        "expected SaveBlocked on corrupt archived media during outbox settlement, got {blocked:?}"
    );

    // Repairing the underlying artifact bytes allows `retry_save()` to re-snapshot and commit cleanly.
    db.execute(
        "UPDATE artifacts SET content=?4 WHERE session_id=?1 AND agent_id=?2 AND artifact_id=?3",
        params![sid, child, key, b"GIF89a"],
    )
    .unwrap();
    drop(db);

    let saved = reopened.retry_save().await.unwrap();
    assert!(matches!(saved, SaveStatus::Saved { .. }), "{saved:?}");
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test]
async fn cold_reopen_stores_verified_idle_child_without_retaining_context_and_defers_when_marker_unavailable()
 {
    use rusqlite::params;
    use tars_kernel::history::{
        HISTORY_FORMAT, HistoryRecord, HistoryTrigger, RangeReplacement, RewriteKind,
    };

    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    host.set_test_gateway(Some(ScriptedGateway::simple("ok")));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let target = session.target();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    let sid = target.conversation_id().as_str();
    let clean_child = uuid::Uuid::now_v7().to_string();
    let missing_doc_child = uuid::Uuid::now_v7().to_string();

    let clean_ctx = Context::from_blocks(vec![causa::kernel::ContextBlock::new(
        new_block_id(),
        BlockContent::text(causa::kernel::Role::User, "clean cold child"),
        BlockMeta::default(),
    )])
    .unwrap();
    let doc = HistoryRecord {
        format: HISTORY_FORMAT.into(),
        conversation_id: sid.into(),
        record_id: uuid::Uuid::now_v7().to_string(),
        created_at_ms: 1,
        trigger: HistoryTrigger::Manual,
        kind: RewriteKind::Summarize,
        estimate_before: 100,
        estimate_after: 10,
        replacements: vec![RangeReplacement {
            range: 0..1,
            inserted_ids: vec![new_block_id()],
            originals: vec![causa::kernel::ContextBlock::new(
                new_block_id(),
                BlockContent::text(causa::kernel::Role::User, "missing doc"),
                BlockMeta::default(),
            )],
        }],
    };
    let missing_ctx = Context::from_blocks(vec![causa::kernel::ContextBlock::new(
        doc.replacements[0].inserted_ids[0],
        BlockContent::text(causa::kernel::Role::User, "summary"),
        BlockMeta::from_source(tars_kernel::sources::SUMMARY_SOURCE),
    )])
    .unwrap();
    let missing_hist = serde_json::to_string(&[doc.index_entry()]).unwrap();

    let db = rusqlite::Connection::open(root.path().join("tars.db")).unwrap();
    db.execute(
        "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
          context_json,history_index_json,created_at_ms,updated_at_ms)
         SELECT session_id,?2,'clean','reusable',definition_json,1,?3,'[]',1,1
         FROM agents WHERE session_id=?1 AND agent_id=?1",
        params![sid, clean_child, serde_json::to_string(&clean_ctx).unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO agents(session_id,agent_id,name,interaction,definition_json,material_revision,
          context_json,history_index_json,created_at_ms,updated_at_ms)
         SELECT session_id,?2,'missing-doc','reusable',definition_json,1,?3,?4,2,2
         FROM agents WHERE session_id=?1 AND agent_id=?1",
        params![
            sid,
            missing_doc_child,
            serde_json::to_string(&missing_ctx).unwrap(),
            missing_hist
        ],
    )
    .unwrap();
    drop(db);

    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    let coord = reopened.entry.coordinator.get().unwrap();
    assert_eq!(coord.initialized_agent_count(), 1);
    assert!(
        reopened
            .try_read_resident_agent_materials(&clean_child)
            .unwrap()
            .is_none(),
        "clean cold child with persisted plain_agents summary must enter Slot::Stored"
    );
    assert_eq!(
        reopened
            .read_agent_materials(&clean_child)
            .unwrap()
            .context
            .blocks(),
        clean_ctx.blocks()
    );
    assert_eq!(
        reopened
            .read_agent_materials(&missing_doc_child)
            .unwrap()
            .context
            .blocks(),
        missing_ctx.blocks()
    );
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}
