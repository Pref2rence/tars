//! SQLite HistoryStore, index validation, orphan cleanup, and spilled-artifact byte-slice tests.

use super::{
    HISTORY_FORMAT, HistoryRecord, HistoryRecordEntry, HistoryStore, MAX_ARTIFACT_BYTES,
    RangeReplacement, validate_index,
};
use causa::kernel::{
    ArtifactHint, ArtifactKind, ArtifactStore, BlockId, Context, ContextBlock, Role, StoreError,
};
use std::ops::Range;
use std::sync::Arc;
use tars_context::compact::artifacts::HistoryArtifacts;
use tars_context::compact::{HistoryTrigger, RewriteKind};

fn big_block(bytes: usize) -> ContextBlock {
    ContextBlock::text(
        BlockId::new(uuid::Uuid::now_v7()),
        Role::User,
        "y".repeat(bytes),
    )
}

fn history_files(directory: &std::path::Path, conversation: &str) -> Vec<String> {
    let db_path = directory.join("tars.db");
    let Ok(Some(conn)) = crate::schema::open_read_only(&db_path) else {
        return Vec::new();
    };
    let mut stmt = conn
        .prepare(
            "SELECT record_id FROM history_records
             WHERE session_id = ?1 AND agent_id = ?1
             ORDER BY record_id ASC",
        )
        .unwrap();
    stmt.query_map(rusqlite::params![conversation], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap()
}

fn summarize_rewrite(
    replacements: Vec<tars_context::compact::PlannedReplacement>,
) -> tars_context::compact::Rewrite {
    tars_context::compact::Rewrite {
        record_id: super::new_record_id(),
        trigger: HistoryTrigger::Auto,
        kind: RewriteKind::Summarize,
        estimate_before: 500,
        estimate_after: 100,
        replacements,
    }
}

#[test]
fn history_store_writes_reads_and_cleans_unreferenced_records() {
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(directory.path(), "conversation", Vec::new());
    let record_id_value = uuid::Uuid::now_v7().to_string();
    let summary_id = BlockId::new(uuid::Uuid::now_v7());
    let document = HistoryRecord {
        format: HISTORY_FORMAT.into(),
        conversation_id: "conversation".into(),
        record_id: record_id_value.clone(),
        created_at_ms: 1,
        trigger: HistoryTrigger::Auto,
        kind: RewriteKind::Summarize,
        estimate_before: 100,
        estimate_after: 10,
        replacements: vec![RangeReplacement {
            range: 0..1,
            originals: vec![big_block(30)],
            inserted_ids: vec![summary_id],
        }],
    };
    store.write(&document).unwrap();
    store.append(document.index_entry());
    let read = store.read(&record_id_value).unwrap();
    assert_eq!(read.replacements[0].originals.len(), 1);
    assert_eq!(read.trigger, HistoryTrigger::Auto);
    // Writing the same record again never overwrites it.
    assert!(store.write(&document).is_err());
    // A stray row is removed; the referenced one stays.
    let stray_id = uuid::Uuid::now_v7().to_string();
    {
        let conn = crate::schema::open_read_write(&directory.path().join("tars.db")).unwrap();
        conn.execute(
            "INSERT INTO history_records (session_id, agent_id, record_id, seq, kind, summary_json, document_json)
             VALUES ('conversation', 'conversation', ?1, 99, 'summarize', '{}', '{}')",
            rusqlite::params![stray_id],
        )
        .unwrap();
    }
    super::cleanup_records(directory.path(), "conversation", &store.entries()).unwrap();
    assert_eq!(
        history_files(directory.path(), "conversation"),
        vec![record_id_value.clone()]
    );
    // A missing referenced row is reported on read, not on validation.
    store.remove(&record_id_value);
    assert!(store.read(&record_id_value).is_err());
}

#[test]
fn history_index_validation_rejects_duplicates_and_bad_identity() {
    let id = uuid::Uuid::now_v7().to_string();
    let entry = |id: &str| HistoryRecordEntry {
        record_id: id.into(),
        created_at_ms: 0,
        trigger: HistoryTrigger::Manual,
        kind: RewriteKind::Summarize,
        removed_block_count: 1,
        inserted_block_ids: vec![BlockId::new(uuid::Uuid::now_v7())],
    };
    assert!(validate_index(&[entry(&id)]).is_ok());
    assert!(validate_index(&[entry(&id), entry(&id)]).is_err());
    assert!(validate_index(&[entry("not-a-uuid")]).is_err());
}

#[test]
fn test_be01_shared_commit_path_v1_1_format_multi_range_and_abandonment() {
    use tars_context::compact::{PlannedReplacement, RewriteError};
    let directory = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(directory.path(), "conversation-1", Vec::new());

    let b0 = ContextBlock::text(BlockId::new(uuid::Uuid::now_v7()), Role::User, "b0");
    let b1 = ContextBlock::text(BlockId::new(uuid::Uuid::now_v7()), Role::Assistant, "b1");
    let b2 = ContextBlock::text(BlockId::new(uuid::Uuid::now_v7()), Role::User, "b2");
    let b3 = ContextBlock::text(BlockId::new(uuid::Uuid::now_v7()), Role::Assistant, "b3");
    let mut context =
        Context::from_blocks(vec![b0.clone(), b1.clone(), b2.clone(), b3.clone()]).unwrap();

    let r0_id = BlockId::new(uuid::Uuid::now_v7());
    let r0 = ContextBlock::text(r0_id, Role::User, "r0-replacement");
    let r2a_id = BlockId::new(uuid::Uuid::now_v7());
    let r2a = ContextBlock::text(r2a_id, Role::User, "r2-replacement-a");
    let r2b_id = BlockId::new(uuid::Uuid::now_v7());
    let r2b = ContextBlock::text(r2b_id, Role::User, "r2-replacement-b");

    // Two ranges around a kept block go through one edit.
    let entry = tars_context::compact::commit_rewrite(
        &store,
        &mut context,
        summarize_rewrite(vec![
            PlannedReplacement {
                range: 0..1,
                with: vec![r0.clone()],
            },
            PlannedReplacement {
                range: 2..4,
                with: vec![r2a.clone(), r2b.clone()],
            },
        ]),
    )
    .unwrap();
    let ids = context
        .blocks()
        .iter()
        .map(ContextBlock::id)
        .collect::<Vec<_>>();
    assert_eq!(ids, vec![r0_id, b1.id(), r2a_id, r2b_id]);

    let record_id = entry.record_id.clone();
    let stored_doc_json: String = crate::schema::open_read_only(&directory.path().join("tars.db"))
        .unwrap()
        .unwrap()
        .query_row(
            "SELECT document_json FROM history_records
             WHERE session_id = 'conversation-1' AND agent_id = 'conversation-1' AND record_id = ?1",
            rusqlite::params![&record_id],
            |row| row.get(0),
        )
        .unwrap();
    let file_json: serde_json::Value = serde_json::from_str(&stored_doc_json).unwrap();
    assert_eq!(file_json["format"], "tars-history-v1.2");
    assert_eq!(file_json["kind"], "summarize");
    assert_eq!(file_json["record_id"], record_id.as_str());
    let replacements = file_json["replacements"].as_array().unwrap();
    assert_eq!(replacements.len(), 2);
    assert_eq!(
        replacements[0]["range"],
        serde_json::json!({"start": 0, "end": 1})
    );
    assert_eq!(
        replacements[0]["originals"],
        serde_json::to_value(vec![&b0]).unwrap()
    );
    assert_eq!(
        replacements[0]["inserted_ids"],
        serde_json::to_value(vec![r0_id]).unwrap()
    );
    assert_eq!(
        replacements[1]["range"],
        serde_json::json!({"start": 2, "end": 4})
    );
    assert_eq!(
        replacements[1]["originals"],
        serde_json::to_value(vec![&b2, &b3]).unwrap()
    );
    assert_eq!(
        replacements[1]["inserted_ids"],
        serde_json::to_value(vec![r2a_id, r2b_id]).unwrap()
    );
    assert_eq!(store.read(&record_id).unwrap().index_entry(), entry);

    assert_eq!(entry.kind, RewriteKind::Summarize);
    assert_eq!(entry.removed_block_count, 3);
    assert_eq!(entry.inserted_block_ids, vec![r0_id, r2a_id, r2b_id]);
    assert_eq!(store.entries(), vec![entry.clone()]);

    // Refused before writing: a range past the end, overlapping ranges, or an
    // empty insertion leave no file, no index entry and the same Context.
    let before = context.blocks().to_vec();
    for replacements in [
        vec![PlannedReplacement {
            range: 3..9,
            with: vec![ContextBlock::text(
                BlockId::new(uuid::Uuid::now_v7()),
                Role::User,
                "x",
            )],
        }],
        vec![
            PlannedReplacement {
                range: 0..2,
                with: vec![ContextBlock::text(
                    BlockId::new(uuid::Uuid::now_v7()),
                    Role::User,
                    "x",
                )],
            },
            PlannedReplacement {
                range: 1..3,
                with: vec![ContextBlock::text(
                    BlockId::new(uuid::Uuid::now_v7()),
                    Role::User,
                    "y",
                )],
            },
        ],
        vec![PlannedReplacement {
            range: 1..2,
            with: Vec::new(),
        }],
        Vec::new(),
    ] {
        let error = tars_context::compact::commit_rewrite(
            &store,
            &mut context,
            summarize_rewrite(replacements),
        )
        .unwrap_err();
        assert!(matches!(error, RewriteError::Rejected(_)), "{error}");
    }
    assert_eq!(context.blocks(), before.as_slice());
    assert_eq!(
        history_files(directory.path(), "conversation-1"),
        vec![record_id.clone()]
    );
    assert_eq!(store.entries(), vec![entry.clone()]);

    // Refused by Causa after the record was written: reusing a kept block's
    // identity with other content. The written row is removed again.
    let error = tars_context::compact::commit_rewrite(
        &store,
        &mut context,
        summarize_rewrite(vec![PlannedReplacement {
            range: 0..1,
            with: vec![ContextBlock::text(b1.id(), Role::User, "changed")],
        }]),
    )
    .unwrap_err();
    assert!(matches!(error, RewriteError::Rejected(_)), "{error}");
    assert_eq!(context.blocks(), before.as_slice());
    assert_eq!(
        history_files(directory.path(), "conversation-1"),
        vec![record_id.clone()]
    );
    assert_eq!(store.entries(), vec![entry]);

    // An unindexed row left by an interrupted rewrite is removed on reopen.
    let stray_id = uuid::Uuid::now_v7().to_string();
    crate::schema::open_read_write(&directory.path().join("tars.db"))
        .unwrap()
        .execute(
            "INSERT INTO history_records (session_id, agent_id, record_id, seq, kind, summary_json, document_json)
             VALUES ('conversation-1', 'conversation-1', ?1, 99, 'summarize', '{}', '{}')",
            rusqlite::params![&stray_id],
        )
        .unwrap();
    super::cleanup_records(directory.path(), "conversation-1", &store.entries()).unwrap();
    assert_eq!(
        history_files(directory.path(), "conversation-1"),
        vec![record_id]
    );
}

#[tokio::test]
async fn test_be06_history_artifacts_read_range_and_errors() {
    use causa::kernel::{
        ArtifactHint, ArtifactKind, ArtifactStore, BlockContent, BlockId, BlockMeta, ContentPart,
        Context, ContextBlock, MediaRef, Role, StoreError, TextPayload, ToolCallPayload,
        ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use tars_context::compact::HistoryTrigger;
    use tars_context::compact::artifacts::HistoryArtifacts;
    use tars_context::compact::{PlannedReplacement, Rewrite, RewriteKind};

    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(HistoryStore::new(
        dir.path(),
        "conversation-be06",
        Vec::new(),
    ));
    let artifacts = HistoryArtifacts::new(store.clone());

    let b0 = ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::Message {
            role: Role::User,
            parts: vec![
                ContentPart::Text(TextPayload::new("user prompt")),
                ContentPart::Media(MediaRef::new("image/png", "img-1").with_name("spec.png")),
            ],
        },
        BlockMeta::default(),
    );
    let b1 = ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::ToolCall(ToolCallPayload::new(
            "search",
            serde_json::json!({"q": "rust"}),
        )),
        BlockMeta::default(),
    );
    let b2 = ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::ToolResult(ToolResultPayload::new(
            b1.id(),
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::Value::String("string search output".into())),
        )),
        BlockMeta::default(),
    );
    let b3 = ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::ToolResult(
            ToolResultPayload::new(
                b1.id(),
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({"found": 3})),
            )
            .with_media(vec![MediaRef::new("application/pdf", "report.pdf")]),
        ),
        BlockMeta::default(),
    );

    let mut context = Context::new();
    let edit = context
        .edit()
        .append(vec![b0.clone(), b1.clone(), b2.clone(), b3.clone()]);
    edit.commit().unwrap();

    let brief = ContextBlock::text(
        BlockId::new(uuid::Uuid::now_v7()),
        Role::User,
        "compact brief",
    );
    let record_id = super::new_record_id();
    let rewrite = Rewrite {
        record_id: record_id.clone(),
        trigger: HistoryTrigger::Auto,
        kind: RewriteKind::Summarize,
        estimate_before: 1000,
        estimate_after: 200,
        replacements: vec![PlannedReplacement {
            range: 0..4,
            with: vec![brief.clone()],
        }],
    };

    tars_context::compact::commit_rewrite(&store, &mut context, rewrite).unwrap();

    // Verify reading with range = None returns exact block-to-text bytes for each original
    for block in &[&b0, &b1, &b2, &b3] {
        let expected_text = tars_context::compact::block_to_text(block);
        let id = format!("{record_id}/{}", block.id().0);
        let bytes = artifacts
            .read(&id, None)
            .await
            .expect("read should succeed");
        assert_eq!(String::from_utf8(bytes).unwrap(), expected_text);
    }

    // Range testing on b2
    let b2_text = tars_context::compact::block_to_text(&b2);
    let b2_bytes = b2_text.as_bytes();
    let b2_id = format!("{record_id}/{}", b2.id().0);
    let len = b2_bytes.len() as u64;

    // Exact subslice
    let slice = artifacts.read(&b2_id, Some(2..7)).await.unwrap();
    assert_eq!(slice, &b2_bytes[2..7]);

    // Clamped end: end past length is clamped
    let clamped = artifacts.read(&b2_id, Some(3..(len + 50))).await.unwrap();
    assert_eq!(clamped, &b2_bytes[3..]);

    // start > len fails with StoreError::Read
    let err_start_gt_len = artifacts
        .read(&b2_id, Some((len + 1)..(len + 10)))
        .await
        .unwrap_err();
    assert!(matches!(err_start_gt_len, StoreError::Read(_)));

    // start > end fails with StoreError::Read
    let err_start_gt_end = artifacts
        .read(&b2_id, Some(std::ops::Range { start: 10, end: 5 }))
        .await
        .unwrap_err();
    assert!(matches!(err_start_gt_end, StoreError::Read(_)));

    // Errors:
    // 1. Malformed id
    let err_malformed = artifacts.read("not-a-valid-id", None).await.unwrap_err();
    assert!(matches!(err_malformed, StoreError::Read(_)));

    // 2. Record id not in index while a row with that id exists in SQLite
    let stray_id = uuid::Uuid::now_v7().to_string();
    crate::schema::open_read_write(&dir.path().join("tars.db"))
        .unwrap()
        .execute(
            "INSERT INTO history_records (session_id, agent_id, record_id, seq, kind, summary_json, document_json)
             VALUES ('conversation-be06', 'conversation-be06', ?1, 99, 'summarize', '{}', '{}')",
            rusqlite::params![&stray_id],
        )
        .unwrap();
    let err_not_in_index = artifacts
        .read(&format!("{stray_id}/{}", b0.id().0), None)
        .await
        .unwrap_err();
    assert!(matches!(err_not_in_index, StoreError::Read(_)));

    // 3. Block id not in record (e.g. brief id or random UUID)
    let err_missing_block = artifacts
        .read(&format!("{record_id}/{}", brief.id().0), None)
        .await
        .unwrap_err();
    assert!(matches!(err_missing_block, StoreError::Read(_)));
    let random_block_id = uuid::Uuid::now_v7();
    let err_random_block = artifacts
        .read(&format!("{record_id}/{random_block_id}"), None)
        .await
        .unwrap_err();
    assert!(matches!(err_random_block, StoreError::Read(_)));

    // 4. Record in index but row deleted
    store.remove(&record_id);
    let err_file_deleted = artifacts
        .read(&format!("{record_id}/{}", b0.id().0), None)
        .await
        .unwrap_err();
    assert!(matches!(err_file_deleted, StoreError::Read(_)));

    // 5. persist writes atomically to .artifacts/ and read returns bytes and ranges
    let hint = ArtifactHint::new("tool", b1.id(), ArtifactKind::FullOutput);
    let payload = b"spilled full tool output bytes\nline 2";
    let persisted = artifacts.persist(payload, hint).await.unwrap();
    assert!(persisted.id.starts_with("artifact:"));
    assert_eq!(persisted.size_bytes, payload.len());
    assert_eq!(persisted.kind, ArtifactKind::FullOutput);
    assert!(persisted.persisted);
    assert_eq!(artifacts.read(&persisted.id, None).await.unwrap(), payload);
    assert_eq!(
        artifacts.read(&persisted.id, Some(8..14)).await.unwrap(),
        b"full t"
    );
    let err_spilled_oob = artifacts
        .read(&persisted.id, Some(1000..1005))
        .await
        .unwrap_err();
    assert!(matches!(err_spilled_oob, StoreError::Read(_)));
    let err_spilled_malformed = artifacts
        .read("artifact:not-a-uuid", None)
        .await
        .unwrap_err();
    assert!(matches!(err_spilled_malformed, StoreError::Read(_)));
}

#[tokio::test]
async fn test_be16_artifacts_persist_atomic_and_read_ranges_and_64mib_cap() {
    let dir = tempfile::tempdir().unwrap();
    let conv_id = "0190a000-0000-7000-8000-000000000016";
    let store = Arc::new(HistoryStore::new(dir.path(), conv_id, Vec::new()));
    let artifacts = HistoryArtifacts::new(store.clone());

    let content = b"alpha\nbeta\ngamma\ndelta\n";
    let hint = ArtifactHint::new(
        "read_file",
        BlockId::new(uuid::Uuid::now_v7()),
        ArtifactKind::FullOutput,
    );
    let art_ref = artifacts.persist(content, hint).await.unwrap();
    let artifact_uuid = art_ref
        .id
        .strip_prefix("artifact:")
        .expect("artifact: prefix");
    assert_eq!(art_ref.size_bytes, content.len());
    assert_eq!(art_ref.kind, ArtifactKind::FullOutput);
    assert!(art_ref.persisted);

    let conn = crate::schema::open_read_write(&dir.path().join("tars.db")).unwrap();
    let stored_bytes: Vec<u8> = conn
        .query_row(
            "SELECT content FROM artifacts WHERE session_id = ?1 AND agent_id = ?1 AND artifact_id = ?2",
            rusqlite::params![conv_id, artifact_uuid],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored_bytes, content);
    let entries: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT artifact_id FROM artifacts WHERE session_id = ?1 AND agent_id = ?1")
            .unwrap();
        stmt.query_map(rusqlite::params![conv_id], |row| row.get(0))
            .unwrap()
            .collect::<Result<Vec<String>, _>>()
            .unwrap()
    };
    assert_eq!(entries, vec![artifact_uuid.to_owned()]);

    // Range reads (full, slice, clamped, invalid)
    assert_eq!(artifacts.read(&art_ref.id, None).await.unwrap(), content);
    assert_eq!(
        artifacts.read(&art_ref.id, Some(6..10)).await.unwrap(),
        b"beta"
    );
    assert_eq!(
        artifacts.read(&art_ref.id, Some(17..999)).await.unwrap(),
        b"delta\n"
    );
    assert!(matches!(
        artifacts.read(&art_ref.id, Some(100..105)).await,
        Err(StoreError::Read(_))
    ));
    assert!(matches!(
        artifacts
            .read(&art_ref.id, Some(Range { start: 8, end: 4 }))
            .await,
        Err(StoreError::Read(_))
    ));

    // Reject oversized (> 64 MiB) artifact on read
    let huge_id = uuid::Uuid::now_v7().to_string();
    conn.execute(
        "INSERT INTO artifacts (session_id, agent_id, artifact_id, content)
         VALUES (?1, ?1, ?2, zeroblob(?3))",
        rusqlite::params![conv_id, &huge_id, (MAX_ARTIFACT_BYTES as i64) + 1],
    )
    .unwrap();
    let huge_err = artifacts
        .read(&format!("artifact:{huge_id}"), None)
        .await
        .unwrap_err();
    assert!(matches!(huge_err, StoreError::Read(_)));
}

#[tokio::test]
async fn read_spilled_artifact_uses_byte_offsets_for_multibyte_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let conv_id = "0190a000-0000-7000-8000-000000000018";
    let store = Arc::new(HistoryStore::new(dir.path(), conv_id, Vec::new()));
    let artifacts = Arc::new(HistoryArtifacts::new(store.clone()));

    let text = "αβ🚀日本語\n";
    let bytes = text.as_bytes();
    assert_eq!(bytes.len(), 18); // 2 + 2 + 4 + 3 + 3 + 3 + 1

    let art_ref = artifacts
        .persist(
            bytes,
            ArtifactHint::new(
                "read_file",
                BlockId::new(uuid::Uuid::now_v7()),
                ArtifactKind::FullOutput,
            ),
        )
        .await
        .unwrap();
    let art_uuid = art_ref.id.strip_prefix("artifact:").unwrap();

    // Verify exact byte slices (including inside a 4-byte UTF-8 sequence).
    store.verify_spilled_artifact(art_uuid).unwrap();
    assert_eq!(artifacts.read(&art_ref.id, None).await.unwrap(), bytes);
    assert_eq!(
        artifacts.read(&art_ref.id, Some(4..8)).await.unwrap(),
        "🚀".as_bytes()
    );
    assert_eq!(
        artifacts.read(&art_ref.id, Some(2..5)).await.unwrap(),
        &bytes[2..5]
    );
    assert_eq!(
        artifacts.read(&art_ref.id, Some(14..999)).await.unwrap(),
        &bytes[14..18]
    );

    // Force SQLite TEXT storage class to verify CAST(content AS BLOB) uses byte offsets, not char counts.
    let text_art_uuid = uuid::Uuid::now_v7().to_string();
    let conn = rusqlite::Connection::open(dir.path().join("tars.db")).unwrap();
    conn.execute(
        "INSERT INTO artifacts (session_id, agent_id, artifact_id, content)
         VALUES (?1, ?1, ?2, ?3)",
        rusqlite::params![conv_id, &text_art_uuid, text],
    )
    .unwrap();
    store.verify_spilled_artifact(&text_art_uuid).unwrap();
    assert_eq!(
        store
            .read_spilled_artifact(&text_art_uuid, Some(4..8))
            .unwrap(),
        "🚀".as_bytes()
    );
    assert_eq!(
        store
            .read_spilled_artifact(&text_art_uuid, Some(14..999))
            .unwrap(),
        &bytes[14..18]
    );
}
