use super::*;

fn connection(store: &SessionStore) -> rusqlite::Connection {
    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute_batch("PRAGMA recursive_triggers=OFF").unwrap();
    conn
}

fn insert(conn: &rusqlite::Connection, session: &str, id: &str, depth: u32, source: Option<&str>) {
    conn.execute(
        "INSERT OR REPLACE INTO operations(operation_id,session_id,target_agent_id,
         execution_mode,on_parent_complete,depth,status,input_json,created_at_ms,
         parent_operation_id,source_block_id)
         VALUES(?1,?2,?2,'sync','continue',?3,'completed','{}',1000,
                CASE WHEN ?4 IS NOT NULL THEN 'root' END,?4)",
        params![id, session, depth, source],
    )
    .unwrap();
}

#[test]
fn operation_replace_recomputes_depth_and_invalidates_previous_owner() {
    let (_dir, store, session, writer) = setup_session();
    let (other, other_writer) = create_session(&store);
    let conn = connection(&store);
    insert(&conn, &session, "op", 9, None);
    insert(&conn, &other, "other", 2, None);
    let totals = || writer.operation_totals().unwrap();
    assert_eq!(totals(), [(session.clone(), 1, 9)]);
    assert_eq!(
        other_writer.operation_totals().unwrap(),
        [(other.clone(), 1, 2)]
    );

    conn.execute_batch("BEGIN").unwrap();
    insert(&conn, &session, "op", 7, None);
    conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(totals(), [(session.clone(), 1, 9)]);
    insert(&conn, &session, "op", 4, None);
    assert_eq!(totals(), [(session.clone(), 1, 4)]);
    insert(&conn, &other, "op", 3, None);
    assert!(totals().is_empty());
    assert_eq!(other_writer.operation_totals().unwrap(), [(other, 2, 3)]);
}

#[test]
fn operation_replace_handles_source_conflicts_on_insert_and_pending_update() {
    let (_dir, store, session, writer) = setup_session();
    let conn = connection(&store);
    insert(&conn, &session, "root", 1, None);
    insert(&conn, &session, "first", 9, Some("block"));
    let totals = || writer.operation_totals().unwrap();
    assert_eq!(totals(), [(session.clone(), 2, 9)]);
    insert(&conn, &session, "second", 5, Some("block"));
    assert_eq!(totals(), [(session.clone(), 2, 5)]);
    insert(&conn, &session, "third", 3, Some("another"));
    conn.execute(
        "UPDATE operations SET status='failed' WHERE operation_id='third'",
        [],
    )
    .unwrap();
    // A normal append and status change stay incremental.
    assert_eq!(
        conn.query_row("SELECT count(*) FROM operation_delta", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    conn.execute(
        "UPDATE OR REPLACE operations SET source_block_id='block' WHERE operation_id='third'",
        [],
    )
    .unwrap();
    assert_eq!(totals(), [(session, 2, 3)]);
}

#[test]
fn operation_replace_handles_explicit_rowid_conflicts() {
    let (_dir, store, session, writer) = setup_session();
    let conn = connection(&store);
    insert(&conn, &session, "first", 9, None);
    let totals = || writer.operation_totals().unwrap();
    assert_eq!(totals(), [(session.clone(), 1, 9)]);
    conn.execute(
        "INSERT OR REPLACE INTO operations(rowid,operation_id,session_id,target_agent_id,
        execution_mode,on_parent_complete,depth,status,input_json,created_at_ms)
        SELECT rowid,'second',session_id,target_agent_id,execution_mode,on_parent_complete,
        5,status,input_json,created_at_ms FROM operations",
        [],
    )
    .unwrap();
    assert_eq!(totals(), [(session.clone(), 1, 5)]);
    insert(&conn, &session, "third", 2, None);
    conn.execute(
        "UPDATE OR REPLACE operations SET _rowid_=(SELECT rowid FROM operations
         WHERE operation_id='second') WHERE operation_id='third'",
        [],
    )
    .unwrap();
    assert_eq!(totals(), [(session, 1, 2)]);
}

#[test]
fn operation_replace_rebuilds_legacy_v9_totals_once() {
    let (_dir, store, session, writer) = setup_session();
    let conn = connection(&store);
    insert(&conn, &session, "op", 9, None);
    let totals = || writer.operation_totals().unwrap();
    assert_eq!(totals(), [(session.clone(), 1, 9)]);
    // Simulate the original v9 cache with only the three AFTER triggers.
    conn.execute_batch("DROP TRIGGER operation_replace; DROP TRIGGER operation_update_replace;")
        .unwrap();
    insert(&conn, &session, "op", 3, None);
    writer.reconcile_on_reopen(2000).unwrap();
    assert_eq!(totals(), [(session.clone(), 1, 3)]);
    writer.reconcile_on_reopen(3000).unwrap();
    assert_eq!(
        conn.query_row("SELECT count(*) FROM operation_totals", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        schema::read_user_version(&conn).unwrap(),
        schema::SCHEMA_VERSION
    );
}

#[test]
fn operation_replace_clears_both_victims_without_discarding_unrelated_totals() {
    let (_dir, store, session, writer) = setup_session();
    let (other, other_writer) = create_session(&store);
    let (untouched, untouched_writer) = create_session(&store);
    let conn = connection(&store);
    insert(&conn, &session, "root", 1, None);
    insert(&conn, &session, "old", 7, Some("block"));
    insert(&conn, &other, "incoming", 6, None);
    insert(&conn, &untouched, "unrelated", 3, None);
    for current in [&writer, &other_writer, &untouched_writer] {
        current.operation_totals().unwrap();
    }
    // One statement evicts both a source match and a different primary key owner.
    insert(&conn, &session, "incoming", 2, Some("block"));
    assert!(
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_totals WHERE session_id=?1)",
            [&untouched],
            |r| r.get::<_, bool>(0)
        )
        .unwrap()
    );
    assert_eq!(writer.operation_totals().unwrap(), [(session, 2, 2)]);
    assert!(other_writer.operation_totals().unwrap().is_empty());
}

#[test]
fn operation_replace_rejects_trigger_attached_to_wrong_table() {
    let (_dir, store, session, writer) = setup_session();
    let conn = connection(&store);
    insert(&conn, &session, "op", 1, None);
    conn.execute_batch(
        "DROP TRIGGER operation_append;
        CREATE TRIGGER operation_append AFTER INSERT ON sessions BEGIN SELECT 1; END;",
    )
    .unwrap();
    assert!(matches!(
        writer.reconcile_on_reopen(2000),
        Err(StoreError::InvalidDatabase(_))
    ));
}
