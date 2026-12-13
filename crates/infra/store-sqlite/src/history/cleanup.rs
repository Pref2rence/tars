//! Orphan history rewrite record and spilled artifact garbage collection.

use super::helpers::canonical_record_id;
use crate::error::StoreError;
use crate::schema;
use causa::kernel::{BlockContent, ContentPart, ContextBlock};
use rusqlite::{Connection, params};
use std::collections::HashSet;
use std::path::Path;
use tars_kernel::history::HistoryRecordEntry;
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
        referenced.insert(entry.record_id.clone());
    }
    let db_path = store_root.join("tars.db");
    if !db_path.exists() {
        return Ok(());
    }
    let conn = schema::open_read_write(&db_path)?;
    let tx = schema::ImmediateTx::begin(&conn)?;
    remove_orphan_records(&conn, conversation_id, agent_id, &referenced)?;
    tx.commit()
}

fn remove_orphan_records(
    conn: &Connection,
    conversation_id: &str,
    agent_id: &str,
    referenced: &HashSet<String>,
) -> Result<(), StoreError> {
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
    Ok(())
}

/// Collect spilled artifact UUIDs and managed `media:sha256:*` keys referenced by `blocks`.
pub(crate) fn collect_referenced_artifact_ids(blocks: &[ContextBlock], into: &mut HashSet<String>) {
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

pub(crate) struct Retained {
    pub(crate) child_marker: Option<(u64, String)>,
    pub(crate) verified: crate::archived_media::Verified,
    pub(crate) pending: crate::archive_refs::Pending,
    pub(crate) agent_id: String,
    pub(crate) records: HashSet<String>,
    pub(crate) artifacts: HashSet<String>,
}

pub(crate) fn cleanup_reopened(
    conn: &Connection,
    session_id: &str,
    retained: Vec<Retained>,
    upgrades: Vec<(&str, u64, String)>,
) -> Result<(), StoreError> {
    let tx = schema::ImmediateTx::begin(conn)?;
    for (id, revision, tail) in upgrades {
        // Do not resurrect a marker evicted since the header scan.
        conn.execute(
            "UPDATE plain_agents SET tail=?4,checksum=?5
             WHERE session_id=?1 AND agent_id=?2 AND material_revision=?3",
            params![
                session_id,
                id,
                crate::multi_agent_codec::to_i64(revision, "material_revision")?,
                tail,
                schema::idle_agents::stamp(session_id, id, revision, &tail)
            ],
        )?;
    }
    for keep in retained {
        keep.verified.persist(conn, session_id, &keep.agent_id)?;
        keep.pending.persist(conn, session_id, &keep.agent_id)?;
        remove_orphan_records(conn, session_id, &keep.agent_id, &keep.records)?;
        let mut stmt = conn
            .prepare("SELECT artifact_id FROM artifacts WHERE session_id = ?1 AND agent_id = ?2")?;
        let existing = stmt
            .query_map(params![session_id, keep.agent_id], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for id in existing {
            if !keep.artifacts.contains(&id) {
                conn.execute(
                    "DELETE FROM artifacts
                         WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
                    params![session_id, keep.agent_id, id],
                )?;
            }
        }
        // Removing orphans can evict an older marker. Publish after cleanup.
        if let Some((rev, tail)) = keep.child_marker {
            schema::idle_agents::remember(conn, session_id, &keep.agent_id, rev, &tail)?;
        }
    }
    tx.commit()
}
