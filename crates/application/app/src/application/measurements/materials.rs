//! Opt-in single-agent probe. Each re-open runs in its own process on a fresh copy.
use super::*;
use causa::kernel::{
    ArtifactKind, ArtifactRef, BlockContent, BlockMeta, ContextBlock, Role, ToolCallPayload,
    ToolOutput, ToolResultPayload, ToolResultStatus,
};
use causa::runtime::new_block_id;
use rusqlite::{Connection, params};
use std::{path::Path, process::Command};
use tars_kernel::history::{
    HISTORY_FORMAT, HistoryRecord, HistoryTrigger, RangeReplacement, RewriteKind,
};
use uuid::Uuid;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Case {
    turns: usize,
    archive: usize,
    artifacts: usize,
    checkpoints: usize,
}

fn turn(output_size: usize, artifact: Option<String>) -> [ContextBlock; 4] {
    let id = new_block_id();
    let mut output = ToolOutput::new(serde_json::json!("x".repeat(output_size)));
    if let Some(key) = artifact {
        output.artifact = Some(ArtifactRef::new(
            format!("artifact:{key}"),
            16384,
            ArtifactKind::FullOutput,
            true,
        ));
    }
    [
        super::super::text_input("q".repeat(128)),
        ContextBlock::new(
            id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path":"sample.txt"}),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                id,
                ToolResultStatus::Succeeded,
                output,
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::text(Role::Assistant, "a".repeat(128)),
            BlockMeta::default(),
        ),
    ]
}

fn summary() -> ContextBlock {
    ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, "summary"),
        BlockMeta::from_source(tars_kernel::sources::SUMMARY_SOURCE),
    )
}

// Generate a chain of rewrites. Only the last summary remains in the live Context.
fn archive(db: &mut Connection, root: &str, case: Case, last: ContextBlock) {
    let tx = db.transaction().unwrap();
    let mut index = Vec::new();
    let mut next = last;
    for i in (0..case.archive).rev() {
        let artifact = (i < case.artifacts).then(|| Uuid::now_v7().to_string());
        if let Some(key) = &artifact {
            tx.execute("INSERT INTO artifacts(session_id,agent_id,artifact_id,content) VALUES(?1,?1,?2,zeroblob(16384))",params![root,key]).unwrap();
        }
        let mut originals = Vec::new();
        if i > 0 {
            originals.push(summary());
        }
        originals.extend(turn(8192, artifact));
        let inserted = next.id();
        next = originals[0].clone();
        let doc = HistoryRecord {
            format: HISTORY_FORMAT.to_owned(),
            conversation_id: root.into(),
            record_id: Uuid::now_v7().to_string(),
            created_at_ms: i as u64 + 1,
            trigger: HistoryTrigger::Auto,
            kind: RewriteKind::Summarize,
            estimate_before: 2200,
            estimate_after: 10,
            replacements: vec![RangeReplacement {
                range: 0..originals.len(),
                originals,
                inserted_ids: vec![inserted],
            }],
        };
        let entry = doc.index_entry();
        tx.execute(
            "INSERT INTO history_records(session_id,agent_id,record_id,seq,kind,summary_json,document_json)
             VALUES(?1,?1,?2,?3,?4,?5,?6)",
            params![root, doc.record_id, i as i64 + 1, doc.kind.name(),
                serde_json::to_string(&entry).unwrap(), serde_json::to_string(&doc).unwrap()],
        ).unwrap();
        index.push(entry);
    }
    index.reverse();
    tx.execute(
        "UPDATE agents SET history_index_json=?1 WHERE agent_id=?2",
        params![serde_json::to_string(&index).unwrap(), root],
    )
    .unwrap();
    // Metadata-only checkpoints isolate listing cost from file content size.
    for i in 1..=case.checkpoints as i64 {
        tx.execute(
            "INSERT INTO checkpoints(checkpoint_id,session_id,agent_id,turn_seq,prompt_preview,
            anchor_block_id,context_block_count,history_record_count,created_at_ms)
            VALUES(?1,?2,?2,?3,'question',?4,1,0,?3)",
            params![
                Uuid::now_v7().to_string(),
                root,
                i,
                Uuid::now_v7().to_string()
            ],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
}

async fn seed(path: &Path, case: Case) -> String {
    let host = SessionHost::new(Some(path.into()));
    host.set_test_gateway(Some(Arc::new(ProbeGateway(Arc::new(AtomicU64::new(0))))));
    let last = summary();
    let mut blocks = vec![last.clone()];
    for _ in 0..case.turns {
        blocks.extend(turn(768, None));
    }
    let session = host
        .create(PreparedCreate::persistent(
            definition(),
            Context::from_blocks(blocks).unwrap(),
        ))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let id = session.target().conversation_id().as_str().to_owned();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    drop(session);
    drop(host);
    archive(
        &mut Connection::open(path.join("tars.db")).unwrap(),
        &id,
        case,
        last,
    );
    id
}

async fn sample(path: &Path, id: String, case: Case) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("tars.db");
    std::fs::copy(path.join("tars.db"), &file).unwrap();
    // Optional control: warm the OS file cache without opening SQLite or
    // allocating a database-sized buffer that would contaminate peak RSS.
    let warm = std::env::var_os("TARS_MATERIAL_WARM").is_some();
    if warm {
        let mut input = std::fs::File::open(&file).unwrap();
        std::io::copy(&mut input, &mut std::io::sink()).unwrap();
    }
    let host = SessionHost::new(Some(dir.path().into()));
    let calls = Arc::new(AtomicU64::new(0));
    host.set_test_gateway(Some(Arc::new(ProbeGateway(calls.clone()))));
    let start = Instant::now();
    let session = host.open(id.into()).await.unwrap();
    let open_ms = millis(start);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let rss = sample_rss_kib().unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    {
        let snapshot = session.read_materials().unwrap();
        assert_eq!(snapshot.history.len(), case.archive);
        assert_eq!(snapshot.context.blocks().len(), 4 * case.turns + 1);
    }
    // Stage markers are cumulative from submit. A single turn may commit more
    // than once, so preserve every event in order instead of overwriting times.
    let marks = Arc::new(std::sync::Mutex::new(Vec::with_capacity(12)));
    let events = marks.clone();
    let start = Instant::now();
    session.set_writer_fault_hook(Some(Arc::new(move |stage| {
        events.lock().unwrap().push((stage, millis(start)));
        tars_store_sqlite::FaultAction::Continue
    })));
    complete(&session, "continue").await;
    let save_ms = millis(start);
    session.set_writer_fault_hook(None);
    let stages: Vec<_> = marks
        .lock()
        .unwrap()
        .iter()
        .map(|(stage, ms)| (format!("{stage:?}"), *ms))
        .collect();
    let start = Instant::now();
    let total = case.checkpoints + 1;
    let (points, more) = if std::env::var_os("TARS_MATERIAL_PAGE").is_some() {
        session.rewind_page(0, 20).await.unwrap()
    } else {
        (session.list_rewind_points().await.unwrap(), false)
    };
    let list_ms = millis(start);
    assert_eq!(
        more,
        total > 20 && std::env::var_os("TARS_MATERIAL_PAGE").is_some()
    );
    assert_eq!(points.len(), if more { 20 } else { total });
    for (index, point) in points.iter().enumerate() {
        assert_eq!(point.turn_seq, (total - index) as u64);
    }
    assert_eq!(points[0].turn_seq, case.checkpoints as u64 + 1);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let db = Connection::open(file).unwrap();
    for (table, count) in [
        ("operations", 0),
        ("agents", 1),
        ("history_records", case.archive),
        ("artifacts", case.artifacts),
        ("checkpoints", case.checkpoints + 1),
    ] {
        let actual: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(actual, count as i64, "{table}");
    }
    println!(
        "TARS_MATERIAL {}",
        serde_json::json!({"case":case,"open_ms":open_ms,"continue_ms":save_ms,"rss_kib":rss,"list_ms":list_ms,"commit_stages_ms":stages,"warm":warm})
    );
}

#[tokio::test]
#[ignore = "single-agent context and archived material measurement"]
async fn session_material_probe() {
    if let Ok(data) = std::env::var("TARS_MATERIAL_SAMPLE") {
        let (path, id, case): (String, String, Case) = serde_json::from_str(&data).unwrap();
        sample(Path::new(&path), id, case).await;
        return;
    }
    let mut inputs = Vec::new();
    let checkpoint_probe = std::env::var_os("TARS_CHECKPOINT_PROBE").is_some();
    for (turns, archive, artifacts, checkpoints) in [
        (1, 0, 0, 0),
        (100, 0, 0, 0),
        (1000, 0, 0, 0),
        (2500, 0, 0, 0),
        (1, 100, 0, 0),
        (1, 1000, 0, 0),
        (1, 100, 1, 0),
        (1, 1000, 1, 0),
        (1, 100, 100, 0),
        (1, 1000, 1000, 0),
        (1, 0, 0, 100),
        (1, 0, 0, 1000),
        (1, 1000, 1000, 1000),
        (1, 0, 0, 10000),
    ] {
        if checkpoint_probe {
            if turns != 1 || archive != 0 || artifacts != 0 {
                continue;
            }
        } else if checkpoints == 10000 {
            continue;
        }
        let case = Case {
            turns,
            archive,
            artifacts,
            checkpoints,
        };
        let dir = tempfile::tempdir().unwrap();
        let id = seed(dir.path(), case).await;
        let db = Connection::open(dir.path().join("tars.db")).unwrap();
        if checkpoint_probe {
            db.execute_batch("INSERT INTO checkpoint_files(checkpoint_id,rel_path,existed,post_sha256,size_bytes)
                SELECT checkpoint_id,'example.txt',0,hex(zeroblob(32)),64 FROM checkpoints;
                PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        }
        let sizes: (i64, i64) = db
            .query_row(
                "SELECT length(cast(context_json AS blob)),
                (SELECT coalesce(sum(length(cast(document_json AS blob))),0) FROM history_records)
             FROM agents",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        println!(
            "TARS_BYTES {}",
            serde_json::json!({"case":case,"context":sizes.0,"documents":sizes.1})
        );
        inputs.push((dir, id, case));
    }
    for _ in 0..10 {
        for (dir, id, case) in &inputs {
            let input = serde_json::json!([dir.path(), id, case]);
            let exe = std::env::current_exe().unwrap();
            #[cfg(target_os = "macos")]
            let mut command = {
                let mut time = Command::new("/usr/bin/time");
                time.arg("-l").arg(exe).env("LC_ALL", "C");
                time
            };
            #[cfg(not(target_os = "macos"))]
            let mut command = Command::new(exe);
            let output = command
                .args(["session_material_probe", "--ignored", "--nocapture"])
                .env("TARS_MATERIAL_SAMPLE", input.to_string())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{input}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            let sample = stdout
                .lines()
                .find_map(|line| line.strip_prefix("TARS_MATERIAL "))
                .unwrap();
            #[cfg(target_os = "macos")]
            let sample = {
                // Darwin time -l reports process high-water RSS in bytes,
                // including list, close and verification, not just open.
                let peak_bytes = std::str::from_utf8(&output.stderr)
                    .unwrap()
                    .lines()
                    .find_map(|line| line.trim().strip_suffix("maximum resident set size"))
                    .expect("missing peak RSS")
                    .trim()
                    .parse::<u64>()
                    .unwrap();
                let mut value: serde_json::Value = serde_json::from_str(sample).unwrap();
                value["process_peak_rss_kib"] = (peak_bytes / 1024).into();
                value.to_string()
            };
            println!("TARS_MATERIAL {sample}");
        }
        inputs.rotate_left(1);
    }
}
