//! Run with cargo test --release -p tars-app --lib long_session_probe -- --ignored --nocapture
use super::*;
use std::path::Path;
use std::process::Command;

pub(crate) static RECONCILE: AtomicU64 = AtomicU64::new(0);
pub(crate) static READ: AtomicU64 = AtomicU64::new(0);
pub(crate) static BUILD: AtomicU64 = AtomicU64::new(0);

fn seed_request(root: &str) -> SpawnAgentRequest {
    let mut req = spawn_request(root, "archive", "seed", AgentInteraction::Reusable);
    req.source_block_id = Some("seed".into());
    req
}

async fn seed(dir: &Path) -> (String, String) {
    let host = SessionHost::new(Some(dir.into()));
    let calls = Arc::new(AtomicU64::new(0));
    host.set_test_gateway(Some(Arc::new(ProbeGateway(calls.clone()))));
    host.set_test_agent_gateway(Some(Arc::new(move |_, _| {
        Some(ControlledChildGateway::instant(calls.clone(), "seed"))
    })));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::default()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let root = session.target().conversation_id().as_str().to_owned();
    let receipt = session.spawn_agent(seed_request(&root)).await.unwrap();
    let first = session
        .wait_agent_operation(&receipt.operation_id)
        .await
        .unwrap();
    assert_eq!(first.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    (root, first.operation_id)
}

// Keep material, agent count and pending events constant. Only operation rows vary.
fn populate(path: &Path, first: &str, n: usize, bytes: usize) -> String {
    let mut db = rusqlite::Connection::open(path).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute("DELETE FROM agent_events", []).unwrap();
    let payload = "x".repeat(bytes);
    assert_eq!(
        tx.execute(
            "UPDATE operations SET result_text=?1,result_bytes=?2",
            rusqlite::params![payload, bytes as i64]
        )
        .unwrap(),
        1
    );
    let mut last = first.to_owned();
    if n == 0 {
        tx.execute("DELETE FROM operations", []).unwrap();
        last.clear();
    }
    let mut insert = tx.prepare("INSERT INTO operations
          (operation_id,session_id,target_agent_id,parent_agent_id,source_block_id,dedup_fingerprint,
           execution_mode,on_parent_complete,depth,status,input_json,outcome_json,result_text,result_bytes,created_at_ms,finished_at_ms)
          SELECT ?1,session_id,target_agent_id,parent_agent_id,?1,dedup_fingerprint,
           execution_mode,on_parent_complete,depth,status,input_json,outcome_json,?2,result_bytes,created_at_ms+?3,finished_at_ms+?3
          FROM operations WHERE operation_id=?4").unwrap();
    let tail = "y".repeat(bytes);
    for i in 1..n {
        last = uuid::Uuid::now_v7().to_string();
        let text = if i + 1 == n { &tail } else { &payload };
        let changed = insert
            .execute(rusqlite::params![last, text, i as i64, first])
            .unwrap();
        assert_eq!(changed, 1);
    }
    drop(insert);
    let actual: (i64,i64) = tx.query_row(
        "SELECT count(*),coalesce(sum(length(cast(result_text as blob))),0) FROM operations WHERE status='completed'",
        [], |r|Ok((r.get(0)?,r.get(1)?))
    ).unwrap();
    assert_eq!(actual, (n as i64, (n * bytes) as i64));
    tx.commit().unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    last
}

#[tokio::test]
#[ignore = "long history resource measurement, one process per sample"]
async fn long_session_probe() {
    if let Ok(data) = std::env::var("TARS_LONG_SESSION_SAMPLE") {
        let (db, root, first, last, n, bytes): (String, String, String, String, usize, usize) =
            serde_json::from_str(&data).unwrap();
        sample(Path::new(&db), &root, &first, &last, n, bytes).await;
        return;
    }
    let base = tempfile::tempdir().unwrap();
    let (root, first) = seed(base.path()).await;
    let mut cases = Vec::new();
    for (n, bytes) in [
        (0, 0),
        (100, 0),
        (100, 1024),
        (1000, 0),
        (1000, 1024),
        (10000, 0),
        (10000, 1024),
    ] {
        let db = base.path().join(format!("{n}-{bytes}.db"));
        std::fs::copy(base.path().join("tars.db"), &db).unwrap();
        let last = populate(&db, &first, n, bytes);
        cases.push(serde_json::json!([db, root, first, last, n, bytes]).to_string());
    }
    for _ in 0..10 {
        for case in &cases {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["long_session_probe", "--ignored", "--nocapture"])
                .env("TARS_LONG_SESSION_SAMPLE", case)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{case}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            println!(
                "{}",
                stdout
                    .lines()
                    .find(|s| s.starts_with("TARS_LONG "))
                    .unwrap()
            );
        }
        cases.rotate_left(1);
    }
}

async fn sample(db: &Path, root: &str, first: &str, last: &str, n: usize, bytes: usize) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(db, dir.path().join("tars.db")).unwrap();
    // Optional priming uses the actual writer on this disposable copy. Keep
    // both the first-open and the cache-hit paths independently measurable.
    if n > 0 && std::env::var_os("TARS_LONG_PRIME").is_some() {
        let store = tars_store_sqlite::SessionStore::new(dir.path().into());
        let writer = store.acquire_writer(root).unwrap();
        writer.reconcile_on_reopen(2000).unwrap();
        let mut count = 0;
        writer
            .operation_history(|_, _| Some(()), |_, n, _, _| count += n)
            .unwrap();
        assert_eq!(count, n);
    }
    let host = SessionHost::new(Some(dir.path().into()));
    let calls = Arc::new(AtomicU64::new(0));
    host.set_test_gateway(Some(Arc::new(ProbeGateway(calls.clone()))));
    let entered = Arc::new(Notify::new());
    let gateway = ControlledChildGateway::cancellable(calls.clone(), entered.clone());
    host.set_test_agent_gateway(Some(Arc::new(move |_, _| Some(gateway.clone()))));
    let id = root.to_owned().into();
    let start = Instant::now();
    let session = host.open(id).await.unwrap();
    let open_ns = start.elapsed().as_nanos() as u64;
    let rss = sample_rss_kib().unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let idle = sample_rss_kib().unwrap();
    let coord = session.entry.coordinator.get().unwrap();
    coord.check_slots(0, 0, "");
    // Record demand costs after idle RSS sampling. Empty histories skip both calls.
    let mut first_read_ns = None;
    let mut replay_ns = None;
    let mut loaded = 0;
    if n > 0 {
        for (id, ch) in [(first, "x"), (last, "y")] {
            let start = Instant::now();
            let read = session.read_agent(id, 0, 2048).await.unwrap();
            first_read_ns.get_or_insert(start.elapsed().as_nanos() as u64);
            assert_eq!(read.page.content, ch.repeat(bytes));
        }
        let start = Instant::now();
        let replay = session.spawn_agent(seed_request(root)).await.unwrap();
        replay_ns = Some(start.elapsed().as_nanos() as u64);
        assert!(replay.replayed);
        assert_eq!(session.cancel_agent(last).await.unwrap().operation_id, last);
        loaded = if first == last { 1 } else { 2 };
        coord.check_slots(loaded, 0, last);
        assert_eq!(replay.operation_id, first);
        let replay_out = session
            .wait_agent_operation(&replay.operation_id)
            .await
            .unwrap();
        assert_eq!(replay_out.result_text, Some("x".repeat(bytes)));
        assert_eq!(replay_out.result_bytes, bytes);
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    session.set_coordinator_config(CoordinatorConfig {
        max_active_ops_per_agent: 5,
        max_active_child_ops_per_session: 5,
        ..Default::default()
    });
    let mut first_admit_ns = None;
    let mut ids = Vec::new();
    for i in 0..4 {
        let mut req = spawn_request(
            root,
            &format!("active-{i}"),
            "hold",
            AgentInteraction::SingleWork,
        );
        req.source_block_id = Some(format!("active-{i}"));
        let start = Instant::now();
        let receipt = session.spawn_agent(req).await.unwrap();
        first_admit_ns.get_or_insert(start.elapsed().as_nanos() as u64);
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        ids.push(receipt.operation_id);
    }
    coord.check_slots(loaded + 4, 4, last);
    let slots = coord.measure_slots(200);
    coord.check_slots(loaded + 4, 4, last);
    if n > 0 {
        coord.check_history_chain(last, &ids[0]);
    }
    for id in ids {
        assert_eq!(
            session.cancel_agent(&id).await.unwrap().status,
            OperationStatus::Cancelled
        );
    }
    coord.check_slots(loaded + 4, 0, last);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 4);
    println!(
        "TARS_LONG {}",
        serde_json::json!({
            "n": n, "bytes": bytes, "open_ns": open_ns,
            "reconcile_ns": RECONCILE.load(Ordering::Relaxed),
            "read_ns": READ.load(Ordering::Relaxed),
            "build_ns": BUILD.load(Ordering::Relaxed),
            "first_read_ns": first_read_ns, "replay_ns": replay_ns,
            "first_admit_ns": first_admit_ns,
            "rss_kib": rss, "idle_kib": idle, "slots_ns": slots,
        })
    );
}
