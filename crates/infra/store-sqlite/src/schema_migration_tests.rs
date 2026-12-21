use super::*;
use tars_kernel::definition::SessionModelOverride;

const SCHEMA_V1_DDL: &str = "
CREATE TABLE sessions (
    session_id TEXT PRIMARY KEY, revision INTEGER NOT NULL CHECK (revision >= 0),
    last_commit_id TEXT NOT NULL, policy_json TEXT NOT NULL, entry_agent_id TEXT NOT NULL,
    title TEXT, permission_mode TEXT, auto_compact INTEGER, compact_threshold INTEGER,
    usage_json TEXT, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL
);
CREATE TABLE agents (
    session_id TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL, name TEXT NOT NULL, preset_name TEXT,
    interaction TEXT NOT NULL CHECK (interaction IN ('single_work', 'reusable')),
    definition_json TEXT NOT NULL, material_revision INTEGER NOT NULL CHECK (material_revision >= 0),
    context_json TEXT NOT NULL, history_index_json TEXT NOT NULL DEFAULT '[]', usage_json TEXT,
    created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (session_id, agent_id)
);
CREATE TABLE operations (
    operation_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, target_agent_id TEXT NOT NULL,
    parent_operation_id TEXT REFERENCES operations(operation_id), parent_agent_id TEXT,
    source_block_id TEXT, dedup_fingerprint TEXT,
    execution_mode TEXT NOT NULL CHECK (execution_mode IN ('sync', 'background')),
    on_parent_complete TEXT NOT NULL CHECK (on_parent_complete IN ('continue', 'cancel')),
    depth INTEGER NOT NULL CHECK (depth >= 0),
    status TEXT NOT NULL CHECK (status IN ('creating','running','completed','cancelled','failed','deadline','faulted','interrupted')),
    input_json TEXT NOT NULL, outcome_json TEXT, result_text TEXT, result_bytes INTEGER,
    created_at_ms INTEGER NOT NULL, finished_at_ms INTEGER,
    FOREIGN KEY (session_id, target_agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
);
CREATE TABLE agent_events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, target_agent_id TEXT NOT NULL,
    priority TEXT NOT NULL CHECK (priority IN ('urgent', 'normal', 'low')),
    source_kind TEXT NOT NULL CHECK (source_kind IN ('agent_operation', 'background_command', 'timer', 'user_steer')),
    source_id TEXT NOT NULL, coalesce_key TEXT,
    wake_policy TEXT NOT NULL CHECK (wake_policy IN ('wake_if_idle', 'deliver_on_next_turn', 'suppress_wake')),
    payload_json TEXT NOT NULL, state TEXT NOT NULL CHECK (state IN ('pending', 'claimed', 'delivered', 'dropped')),
    claimed_op_id TEXT, created_at_ms INTEGER NOT NULL, delivered_at_ms INTEGER,
    FOREIGN KEY (session_id, target_agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
);
CREATE TABLE history_records (
    session_id TEXT NOT NULL, agent_id TEXT NOT NULL, record_id TEXT NOT NULL,
    seq INTEGER NOT NULL, kind TEXT NOT NULL, summary_json TEXT NOT NULL, document_json TEXT NOT NULL,
    PRIMARY KEY (session_id, agent_id, record_id),
    FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
);
CREATE TABLE artifacts (
    session_id TEXT NOT NULL, agent_id TEXT NOT NULL, artifact_id TEXT NOT NULL, content BLOB NOT NULL,
    PRIMARY KEY (session_id, agent_id, artifact_id),
    FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
);
CREATE TABLE workspace_trust (
    workspace_hash TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('permissions_toml', 'workspace_agents')),
    workspace_root TEXT NOT NULL, content_sha256 TEXT NOT NULL,
    content TEXT NOT NULL, trusted_at_ms INTEGER NOT NULL,
    PRIMARY KEY (workspace_hash, kind)
);";

const MIGRATION_STEPS: &[(u32, &str)] = &[
    (
        2,
        "CREATE TABLE trusted_workspaces (workspace_hash TEXT PRIMARY KEY, workspace_root TEXT NOT NULL, trusted_at_ms INTEGER NOT NULL);",
    ),
    (3, "ALTER TABLE sessions ADD COLUMN reasoning_effort TEXT;"),
    (
        4,
        "CREATE TABLE prompt_history (id INTEGER PRIMARY KEY AUTOINCREMENT, workspace_hash TEXT, prompt_text TEXT NOT NULL, created_at_ms INTEGER NOT NULL);",
    ),
    (
        5,
        "CREATE TABLE checkpoints (checkpoint_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, agent_id TEXT NOT NULL, turn_seq INTEGER NOT NULL, work_id TEXT, prompt_preview TEXT NOT NULL, anchor_block_id TEXT NOT NULL, context_block_count INTEGER NOT NULL, history_record_count INTEGER NOT NULL, last_history_record_id TEXT, created_at_ms INTEGER NOT NULL, FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE);
         CREATE TABLE checkpoint_files (checkpoint_id TEXT NOT NULL REFERENCES checkpoints(checkpoint_id) ON DELETE CASCADE, rel_path TEXT NOT NULL, existed INTEGER NOT NULL, file_mode INTEGER, pre_sha256 TEXT, post_sha256 TEXT, pre_blob_id TEXT, size_bytes INTEGER NOT NULL, PRIMARY KEY (checkpoint_id, rel_path));
         CREATE TABLE checkpoint_blobs (session_id TEXT NOT NULL, agent_id TEXT NOT NULL, blob_id TEXT PRIMARY KEY, content BLOB NOT NULL, FOREIGN KEY (session_id, agent_id) REFERENCES agents(session_id, agent_id) ON DELETE CASCADE);",
    ),
    (
        6,
        "DROP TABLE workspace_trust;
         CREATE TABLE workspace_trust (workspace_hash TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('permissions_toml', 'workspace_agents', 'workspace_mcp')), workspace_root TEXT NOT NULL, content_sha256 TEXT NOT NULL, content TEXT NOT NULL, trusted_at_ms INTEGER NOT NULL, PRIMARY KEY (workspace_hash, kind));",
    ),
    (7, "ALTER TABLE sessions ADD COLUMN model_override_json TEXT;"),
    (
        8,
        "CREATE TABLE model_reasoning_preferences (model TEXT PRIMARY KEY, reasoning_effort TEXT NOT NULL, updated_at_ms INTEGER NOT NULL);",
    ),
    (
        9,
        "CREATE TABLE workspace_repair_preferences (workspace_hash TEXT PRIMARY KEY, workspace_root TEXT NOT NULL, auto_repair_side_effects INTEGER NOT NULL CHECK (auto_repair_side_effects IN (0, 1)), updated_at_ms INTEGER NOT NULL);",
    ),
];

fn seed_unmigrated_db(db_path: &std::path::Path, target_version: u32) -> rusqlite::Connection {
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(db_path).unwrap();
    conn.execute_batch(SCHEMA_V1_DDL).unwrap();
    for (v, ddl) in MIGRATION_STEPS {
        if target_version >= *v {
            conn.execute_batch(ddl).unwrap();
        }
    }
    conn.execute_batch(&format!("PRAGMA user_version = {target_version};"))
        .unwrap();
    conn
}

#[test]
fn schema_v1_migrates_in_place_to_v9_preserving_data_fork_and_corrupt_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let canon_ws = fs::canonicalize(&workspace).unwrap();
    let ws_hash = sha256_hex(canon_ws.as_os_str().as_encoded_bytes());
    let sid = Uuid::now_v7().to_string();
    let def_json = serde_json::to_string(&definition()).unwrap();
    let ctx_json = serde_json::to_string(&context("v1 session")).unwrap();

    {
        let conn = seed_unmigrated_db(store.db_path(), 1);
        conn.execute(
            "INSERT INTO sessions (session_id, revision, last_commit_id, policy_json, entry_agent_id, title, created_at_ms, updated_at_ms)
             VALUES (?1, 1, ?2, '{\"format\":\"tars-session-v2.4\"}', ?1, 'V1 Title', 1000, 1000)",
            params![&sid, Uuid::now_v7().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agents (session_id, agent_id, name, interaction, definition_json, material_revision, context_json, history_index_json, created_at_ms, updated_at_ms)
             VALUES (?1, ?1, 'main', 'reusable', ?2, 1, ?3, '[]', 1000, 1000)",
            params![&sid, &def_json, &ctx_json],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO artifacts VALUES (?1, ?1, 'art-1', X'CAFE')",
            params![&sid],
        )
        .unwrap();
        let rules = "version = 1\n";
        conn.execute(
            "INSERT INTO workspace_trust VALUES (?1, 'permissions_toml', ?2, ?3, ?4, 1000)",
            params![
                &ws_hash,
                canon_ws.to_str().unwrap(),
                sha256_hex(rules.as_bytes()),
                rules
            ],
        )
        .unwrap();
    }

    let conn = schema::open_read_write(store.db_path()).unwrap();
    assert_eq!(
        schema::read_user_version(&conn).unwrap(),
        schema::SCHEMA_VERSION
    );
    drop(conn);

    let loaded = store.read_saved(&sid).unwrap().expect("migrated v1 row");
    assert_eq!(
        (
            loaded.title.as_deref(),
            loaded.reasoning_effort,
            loaded.model_override
        ),
        (Some("V1 Title"), None, None)
    );
    assert_eq!(
        store
            .read_workspace_rules_trust(&workspace)
            .unwrap()
            .as_deref(),
        Some("version = 1\n")
    );

    store.trust_workspace_folder(&workspace).unwrap();
    assert!(store.is_workspace_folder_trusted(&workspace).unwrap());
    store
        .record_prompt_history(Some(&workspace), "migrated prompt")
        .unwrap();
    assert_eq!(
        store
            .list_prompt_history(Some(&workspace), true, 10)
            .unwrap()
            .len(),
        1
    );
    store
        .write_workspace_mcp_trust(&workspace, "{\"mcpServers\":{}}\n")
        .unwrap();
    store
        .record_model_reasoning_effort("gpt-5.4", "high")
        .unwrap();
    assert_eq!(
        store
            .read_model_reasoning_effort("gpt-5.4")
            .unwrap()
            .as_deref(),
        Some("high")
    );
    store.set_workspace_auto_repair(&workspace, true).unwrap();
    assert!(store.is_workspace_auto_repair_enabled(&workspace).unwrap());

    let mut override_def = definition();
    override_def.provider = Provider::Anthropic;
    override_def.model = "claude-sonnet-4-5".into();
    let override_cfg = SessionModelOverride::from_definition(Some("alt".into()), &override_def);
    let mut snap = StoredSessionSnapshot::new(
        sid.clone(),
        Uuid::now_v7().to_string(),
        Some(1),
        definition(),
        context("v9 updated"),
        None,
        Some("V9 Title".into()),
        3_000,
    )
    .unwrap();
    snap.reasoning_effort = Some("high".into());
    snap.model_override = Some(override_cfg.clone());
    let blob_id = Uuid::now_v7().to_string();
    let cp = NewCheckpointCommit {
        checkpoint: StoredCheckpoint {
            checkpoint_id: Uuid::now_v7().to_string(),
            session_id: sid.clone(),
            agent_id: sid.clone(),
            turn_seq: 1,
            work_id: None,
            prompt_preview: "p".into(),
            anchor_block_id: "b".into(),
            context_block_count: 1,
            history_record_count: 0,
            last_history_record_id: None,
            created_at_ms: 3_000,
            files: vec![StoredCheckpointFile {
                rel_path: "f.rs".into(),
                existed: true,
                file_mode: Some(0o644),
                pre_sha256: None,
                post_sha256: None,
                pre_blob_id: Some(blob_id.clone()),
                size_bytes: 2,
            }],
        },
        blobs: vec![(blob_id, b"ok".to_vec())],
    };
    let writer = store.acquire_writer(&sid).unwrap();
    writer
        .commit_with_consumed_events_media_and_checkpoints(
            &PreparedCommit::new(Some(1), snap).unwrap(),
            &sid,
            &[],
            &[],
            &[],
            &[cp],
        )
        .unwrap();
    drop(writer);
    assert_eq!(store.list_checkpoints(&sid, &sid).unwrap().len(), 1);

    let forked_id = Uuid::now_v7().to_string();
    let forked = store.fork_session(&sid, &forked_id, None).unwrap();
    assert_eq!(forked.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(forked.model_override.as_ref(), Some(&override_cfg));

    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "UPDATE sessions SET model_override_json = '{bad' WHERE session_id = ?1",
        params![&forked_id],
    )
    .unwrap();
    drop(conn);
    let summaries = store.list_summaries().unwrap();
    assert!(
        summaries
            .iter()
            .find(|s| s.conversation_id == sid)
            .unwrap()
            .record
            .is_ok()
    );
    assert!(matches!(
        summaries
            .iter()
            .find(|s| s.conversation_id == forked_id)
            .unwrap()
            .record,
        Err(StoreError::Json(_))
    ));
}

#[test]
fn schema_v6_rebuilds_or_creates_workspace_trust_expanding_mcp_kind_check() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let canon = fs::canonicalize(&workspace).unwrap();
    let ws_hash = sha256_hex(canon.as_os_str().as_encoded_bytes());
    {
        let conn = seed_unmigrated_db(store.db_path(), 5);
        for (kind, body) in [
            ("permissions_toml", "version = 1\n"),
            ("workspace_agents", "reviewer.md=deadbeef\n"),
        ] {
            conn.execute(
                "INSERT INTO workspace_trust VALUES (?1, ?2, ?3, ?4, ?5, 1000)",
                params![
                    &ws_hash,
                    kind,
                    canon.to_str().unwrap(),
                    sha256_hex(body.as_bytes()),
                    body
                ],
            )
            .unwrap();
        }
        assert!(
            conn.execute(
                "INSERT INTO workspace_trust VALUES (?1, 'workspace_mcp', ?2, 'h', '{}', 1000)",
                params![&ws_hash, canon.to_str().unwrap()],
            )
            .is_err()
        );
    }

    let conn = schema::open_read_write(store.db_path()).unwrap();
    assert_eq!(
        schema::read_user_version(&conn).unwrap(),
        schema::SCHEMA_VERSION
    );
    assert!(
        conn.execute(
            "INSERT INTO workspace_trust VALUES ('h', 'unknown_kind', '/tmp', 'h', 'x', 1)",
            []
        )
        .is_err()
    );
    drop(conn);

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
        Some("reviewer.md=deadbeef\n")
    );
    store
        .write_workspace_mcp_trust(&workspace, "mcp=sha256\n")
        .unwrap();
    assert_eq!(
        store
            .read_workspace_mcp_trust(&workspace)
            .unwrap()
            .as_deref(),
        Some("mcp=sha256\n")
    );

    let dir2 = tempfile::tempdir().unwrap();
    let store2 = SessionStore::new(dir2.path().join("store"));
    seed_unmigrated_db(store2.db_path(), 5)
        .execute_batch("DROP TABLE workspace_trust;")
        .unwrap();
    store2
        .write_workspace_mcp_trust(&workspace, "created=1\n")
        .unwrap();
    assert_eq!(
        store2
            .read_workspace_mcp_trust(&workspace)
            .unwrap()
            .as_deref(),
        Some("created=1\n")
    );
}

#[test]
fn unmigrated_v1_through_v8_open_read_only_returns_defaults_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    fs::create_dir_all(&workspace).unwrap();
    let def_json = serde_json::to_string(&definition()).unwrap();
    let ctx_json = serde_json::to_string(&context("ro")).unwrap();

    for version in 1..schema::SCHEMA_VERSION {
        let store = SessionStore::new(dir.path().join(format!("store-v{version}")));
        let sid = Uuid::now_v7().to_string();
        let tables_before: Vec<String> = {
            let conn = seed_unmigrated_db(store.db_path(), version);
            conn.execute(
                "INSERT INTO sessions (session_id, revision, last_commit_id, policy_json, entry_agent_id, title, created_at_ms, updated_at_ms)
                 VALUES (?1, 1, ?2, '{\"format\":\"tars-session-v2.4\"}', ?1, 'RO', 100, 100)",
                params![&sid, Uuid::now_v7().to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO agents (session_id, agent_id, name, interaction, definition_json, material_revision, context_json, history_index_json, created_at_ms, updated_at_ms)
                 VALUES (?1, ?1, 'main', 'reusable', ?2, 1, ?3, '[]', 100, 100)",
                params![&sid, &def_json, &ctx_json],
            )
            .unwrap();
            conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };

        assert_eq!(store.list_summaries().unwrap().len(), 1, "v{version}");
        let saved = store.read_saved(&sid).unwrap().expect("v1..v8 session");
        assert_eq!(
            (saved.reasoning_effort, saved.model_override),
            (None, None),
            "v{version}"
        );
        assert!(!store.is_workspace_folder_trusted(&workspace).unwrap());
        assert!(store.list_trusted_workspace_folders().unwrap().is_empty());
        assert!(
            store
                .list_prompt_history(Some(&workspace), false, 10)
                .unwrap()
                .is_empty()
        );
        assert!(store.list_checkpoints(&sid, &sid).unwrap().is_empty());
        assert!(
            store
                .read_checkpoint_blobs(&sid, &sid, &["b1".into()])
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.read_model_reasoning_effort("gpt-5.4").unwrap(), None);
        assert!(!store.is_workspace_auto_repair_enabled(&workspace).unwrap());
        assert_eq!(store.read_workspace_config_trust(&workspace).unwrap(), None);

        let ro = schema::open_read_only(store.db_path()).unwrap().unwrap();
        assert_eq!(schema::read_user_version(&ro).unwrap(), version);
        let tables_after: Vec<String> = ro
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(tables_after, tables_before, "v{version} mutated schema");
    }
}

#[test]
fn migrate_v9_to_v10_preserves_workspace_trust_and_widens_kind_check() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let canon_ws = fs::canonicalize(&ws).unwrap();
    let store = SessionStore::new(dir.path().join("store-v9"));

    {
        let conn = seed_unmigrated_db(store.db_path(), 9);
        let ws_hash = crate::trust::sha256_hex(canon_ws.as_os_str().as_encoded_bytes());
        let content = "version = 1\n";
        let content_sha = crate::trust::sha256_hex(content.as_bytes());
        conn.execute(
            "INSERT INTO workspace_trust (workspace_hash, kind, workspace_root, content_sha256, content, trusted_at_ms)
             VALUES (?1, 'permissions_toml', ?2, ?3, ?4, 123)",
            params![ws_hash, canon_ws.to_str().unwrap(), content_sha, content],
        )
        .unwrap();
    }

    // Read-only calls never migrate v9 -> v10.
    assert_eq!(store.read_schema_version().unwrap(), Some(9));
    assert_eq!(store.read_workspace_config_trust(&ws).unwrap(), None);
    assert_eq!(store.read_schema_version().unwrap(), Some(9));

    // Write migrates cleanly to v10, preserves existing rows, and accepts workspace_config.
    let ws_cfg = "schema_version = 1\n";
    store.write_workspace_config_trust(&ws, ws_cfg).unwrap();
    assert_eq!(store.read_schema_version().unwrap(), Some(10));
    assert_eq!(
        store.read_workspace_rules_trust(&ws).unwrap().as_deref(),
        Some("version = 1\n")
    );
    assert_eq!(
        store.read_workspace_config_trust(&ws).unwrap().as_deref(),
        Some(ws_cfg)
    );
}
