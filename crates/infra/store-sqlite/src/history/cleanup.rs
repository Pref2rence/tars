//! Orphan history rewrite record and spilled artifact garbage collection.

use super::helpers::{canonical_record_id, validate_history_record};
use crate::error::StoreError;
use crate::schema;
use causa::kernel::{BlockContent, ContentPart, Context, ContextBlock};
use rusqlite::{OptionalExtension, params};
use std::collections::HashSet;
use std::path::Path;
use tars_kernel::history::{HistoryRecord, HistoryRecordEntry, MAX_HISTORY_BYTES};
use tars_kernel::ids::parse_spilled_artifact_id;

/// Remove unreferenced history record rows for `(conversation_id, conversation_id)`.
pub fn cleanup_records(
    store_root: &Path,
    conversation_id: &str,
    entries: &[HistoryRecordEntry],
) -> Result<(), StoreError> {
    cleanup_records_for_agent(store_root, conversation_id, conversation_id, entries)
}

/// Remove unreferenced history record rows for `(conversation_id, agent_id)`.
pub fn cleanup_records_for_agent(
    store_root: &Path,
    conversation_id: &str,
    agent_id: &str,
    entries: &[HistoryRecordEntry],
) -> Result<(), StoreError> {
    let mut referenced = HashSet::with_capacity(entries.len());
    for entry in entries {
        canonical_record_id(&entry.record_id)?;
        referenced.insert(entry.record_id.as_str());
    }
    let db_path = store_root.join("tars.db");
    if !db_path.exists() {
        return Ok(());
    }
    let conn = schema::open_read_write(&db_path)?;
    let tx = schema::ImmediateTx::begin(&conn)?;
    let existing: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT record_id FROM history_records WHERE session_id = ?1 AND agent_id = ?2",
        )?;
        stmt.query_map(params![conversation_id, agent_id], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?
    };
    for record_id in existing {
        if !referenced.contains(record_id.as_str()) {
            conn.execute(
                "DELETE FROM history_records
                 WHERE session_id = ?1 AND agent_id = ?2 AND record_id = ?3",
                params![conversation_id, agent_id, record_id],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Collect spilled artifact UUIDs and managed `media:sha256:*` keys referenced by `blocks`.
fn collect_referenced_artifact_ids(blocks: &[ContextBlock], into: &mut HashSet<String>) {
    let record_media_ref = |reference: &str, into: &mut HashSet<String>| {
        if tars_kernel::ids::is_managed_media_ref(reference) {
            into.insert(reference.to_owned());
        } else if let Ok(artifact_id) = parse_spilled_artifact_id(reference) {
            into.insert(artifact_id.to_owned());
        }
    };
    for block in blocks {
        match block.content() {
            BlockContent::Message { parts, .. } => {
                for part in parts {
                    if let ContentPart::Media(media) = part {
                        record_media_ref(&media.reference, into);
                    }
                }
            }
            BlockContent::ToolResult(result) => {
                if let Some(artifact) = &result.output.artifact
                    && let Ok(artifact_id) = parse_spilled_artifact_id(&artifact.id)
                {
                    into.insert(artifact_id.to_owned());
                }
                for media in &result.media {
                    record_media_ref(&media.reference, into);
                }
            }
            BlockContent::ToolCall(_) | BlockContent::ToolChange(_) => {}
        }
    }
}

/// Read one history record from SQLite for orphan artifact scanning without
/// incrementing a bound store's read counter. Ignores missing or corrupt records
/// so opening still succeeds and reports them on expansion.
fn read_record_for_cleanup(
    conn: &rusqlite::Connection,
    conversation_id: &str,
    agent_id: &str,
    record_id: &str,
) -> Option<HistoryRecord> {
    if canonical_record_id(record_id).is_err() {
        return None;
    }
    let (len_i64, document_json): (i64, String) = conn
        .query_row(
            "SELECT length(CAST(document_json AS BLOB)), document_json
             FROM history_records
             WHERE session_id = ?1 AND agent_id = ?2 AND record_id = ?3",
            params![conversation_id, agent_id, record_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .ok()??;
    let len = u64::try_from(len_i64).ok()?;
    if len > MAX_HISTORY_BYTES as u64 {
        return None;
    }
    let record: HistoryRecord = serde_json::from_str(&document_json).ok()?;
    validate_history_record(&record, conversation_id, record_id).ok()?;
    Some(record)
}

/// Remove unreferenced spilled artifact rows under the session write lock.
///
/// An artifact is kept if it is referenced by the saved `context` or by any
/// original block inside an indexed rewrite record. Only reads rewrite records
/// when `artifacts` contains a row not already referenced by `context`.
pub fn cleanup_artifacts(
    store_root: &Path,
    conversation_id: &str,
    entries: &[HistoryRecordEntry],
    context: Option<&Context>,
) -> Result<(), StoreError> {
    cleanup_artifacts_for_agent(
        store_root,
        conversation_id,
        conversation_id,
        entries,
        context,
    )
}

/// Remove unreferenced spilled artifact rows for a specific `(conversation_id, agent_id)`.
pub fn cleanup_artifacts_for_agent(
    store_root: &Path,
    conversation_id: &str,
    agent_id: &str,
    entries: &[HistoryRecordEntry],
    context: Option<&Context>,
) -> Result<(), StoreError> {
    let db_path = store_root.join("tars.db");
    if !db_path.exists() {
        return Ok(());
    }
    let conn = schema::open_read_write(&db_path)?;
    let tx = schema::ImmediateTx::begin(&conn)?;
    let existing: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT artifact_id FROM artifacts WHERE session_id = ?1 AND agent_id = ?2")?;
        stmt.query_map(params![conversation_id, agent_id], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?
    };
    if existing.is_empty() {
        tx.commit()?;
        return Ok(());
    }
    let mut referenced = HashSet::new();
    if let Some(context) = context {
        collect_referenced_artifact_ids(context.blocks(), &mut referenced);
    }
    if existing.iter().any(|name| !referenced.contains(name)) && !entries.is_empty() {
        for entry in entries {
            if let Some(record) =
                read_record_for_cleanup(&conn, conversation_id, agent_id, &entry.record_id)
            {
                for replacement in &record.replacements {
                    collect_referenced_artifact_ids(&replacement.originals, &mut referenced);
                }
            }
        }
    }
    for artifact_id in existing {
        if !referenced.contains(&artifact_id) {
            conn.execute(
                "DELETE FROM artifacts
                 WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
                params![conversation_id, agent_id, artifact_id],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}
