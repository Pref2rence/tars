//! Managed `media:sha256:*` blob persistence and verification against SQLite `artifacts`.

pub(crate) use crate::archived_media::missing_media_error;
use crate::error::StoreError;
use crate::history::{
    HistoryRecord, HistoryRecordEntry, MAX_HISTORY_BYTES, collect_referenced_artifact_ids,
    validate_history_record,
};
use crate::record::StoredSessionSnapshot;
use crate::schema::{ImmediateTx, open_read_only, open_read_write};
use causa::kernel::{BlockContent, BlockId, ContentPart, Context, ContextBlock};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tars_context::media::{is_managed_media_ref, parse_managed_media_sha256};
use tars_context::ports::{ContextStoreError, MediaBlobRepository};

/// Collect unique managed `media:sha256:*` references and their first block IDs.
pub(crate) fn collect_blocks_managed_media_block_ids(
    blocks: &[ContextBlock],
    into: &mut BTreeMap<String, BlockId>,
) {
    for block in blocks {
        match block.content() {
            BlockContent::Message { parts, .. } => {
                for part in parts {
                    if let ContentPart::Media(media) = part
                        && is_managed_media_ref(&media.reference)
                    {
                        into.entry(media.reference.clone()).or_insert(block.id());
                    }
                }
            }
            BlockContent::ToolResult(result) => {
                for media in &result.media {
                    if is_managed_media_ref(&media.reference) {
                        into.entry(media.reference.clone()).or_insert(block.id());
                    }
                }
            }
            BlockContent::ToolCall(_) | BlockContent::ToolChange(_) => {}
        }
    }
}

/// Collect all managed media references in `record.context` paired with block IDs.
pub(crate) fn collect_record_managed_media_block_ids(
    record: &StoredSessionSnapshot,
) -> BTreeMap<String, BlockId> {
    let mut map = BTreeMap::new();
    collect_blocks_managed_media_block_ids(record.context.blocks(), &mut map);
    map
}

/// Insert all `media_blobs` for `(session_id, agent_id)` inside an active transaction and verify
/// every managed media reference present in `context` exists in `artifacts`.
pub(crate) fn persist_and_verify_media_in_tx(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
    context: &Context,
    media_blobs: &[(String, Arc<[u8]>)],
) -> Result<(), StoreError> {
    for (reference, bytes) in media_blobs {
        if parse_managed_media_sha256(reference).is_none() {
            return Err(StoreError::InvalidDatabase(format!(
                "invalid managed media reference: {reference}"
            )));
        }
        conn.execute(
            "INSERT OR IGNORE INTO artifacts (session_id, agent_id, artifact_id, content)
             VALUES (?1, ?2, ?3, ?4)",
            params![session_id, agent_id, reference, bytes.as_ref()],
        )?;
    }
    let mut required = BTreeMap::new();
    collect_blocks_managed_media_block_ids(context.blocks(), &mut required);
    for (reference, block_id) in required {
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM artifacts
                 WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
                params![session_id, agent_id, reference],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(missing_media_error(block_id, &reference));
        }
    }
    Ok(())
}

/// Load all managed media blobs referenced across `context` and `history` records.
pub(crate) fn load_managed_media_blobs_from_conn(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
    context: &Context,
    history: &[HistoryRecordEntry],
) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
    Ok(scan_media(conn, session_id, agent_id, context, history, None)?.blobs)
}

pub(crate) struct MediaScan {
    pub(crate) archived: Vec<(String, usize)>,
    pub(crate) verified: crate::archived_media::Verified,
    pub(crate) pending: crate::archive_refs::Pending,
    pub(crate) blobs: Vec<(String, Vec<u8>)>,
    /// None for read-only callers or when history was incomplete.
    pub(crate) artifacts: Option<HashSet<String>>,
}

pub(crate) fn scan_media(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
    context: &Context,
    history: &[HistoryRecordEntry],
    mut cleanup_refs: Option<HashSet<String>>,
) -> Result<MediaScan, StoreError> {
    let mut refs = BTreeMap::new();
    collect_blocks_managed_media_block_ids(context.blocks(), &mut refs);

    if let Some(referenced) = cleanup_refs.as_mut() {
        collect_referenced_artifact_ids(context.blocks(), referenced);
    }
    let defer = cleanup_refs.is_some() && !history.is_empty();
    let active: HashSet<_> = if defer {
        refs.keys().cloned().collect()
    } else {
        HashSet::new()
    };
    let mut pending = crate::archive_refs::Pending::default();
    if !history.is_empty() {
        let mut index = cleanup_refs
            .as_ref()
            .map(|_| crate::archive_refs::Index::open(conn, session_id, agent_id))
            .transpose()?;
        let mut stmt = conn.prepare(
            "SELECT document_json FROM history_records
             WHERE session_id = ?1 AND agent_id = ?2 AND record_id = ?3",
        )?;
        for entry in history {
            let cached = match index.as_mut() {
                Some(index) => index.lookup(&entry.record_id)?,
                None => None,
            };
            let record_refs = if let Some(hit) = cached {
                hit
            } else {
                let mut rows = stmt.query(params![session_id, agent_id, entry.record_id])?;
                let Some(row) = rows.next()? else {
                    // A missing document may still own artifacts. Continue checking
                    // the remaining media but never infer orphans from this subset.
                    cleanup_refs = None;
                    continue;
                };
                let document_json = row.get_ref(0)?.as_str().map_err(|_| {
                    StoreError::InvalidDatabase("invalid history document text".into())
                })?;
                if document_json.len() > MAX_HISTORY_BYTES {
                    return Err(StoreError::HistoryTooLarge {
                        limit: MAX_HISTORY_BYTES,
                    });
                }
                let doc: HistoryRecord = serde_json::from_str(document_json)?;
                validate_history_record(&doc, session_id, &entry.record_id)?;
                let mut found = crate::archive_refs::References::default();
                for replacement in &doc.replacements {
                    collect_blocks_managed_media_block_ids(
                        &replacement.originals,
                        &mut found.media,
                    );
                    if cleanup_refs.is_some() {
                        collect_referenced_artifact_ids(
                            &replacement.originals,
                            &mut found.artifacts,
                        );
                    }
                }
                if cleanup_refs.is_some() {
                    pending.add(&entry.record_id, &found)?;
                }
                found
            };
            for (key, block) in record_refs.media {
                refs.entry(key).or_insert(block);
            }
            if let Some(keep) = cleanup_refs.as_mut() {
                keep.extend(record_refs.artifacts);
            }
        }
    }
    let mut blobs = Vec::new();
    let mut archived = Vec::new();
    let mut verified = crate::archived_media::Verified::default();
    if defer && refs.len() > active.len() {
        crate::schema::media_index::ensure(conn)?;
    }
    for (reference, block_id) in refs {
        if defer && !active.contains(&reference) {
            let size = verified.check(conn, session_id, agent_id, &reference, block_id)?;
            archived.push((reference, size));
            continue;
        }
        let bytes: Option<Vec<u8>> = conn
            .query_row(
                "SELECT CAST(content AS BLOB) FROM artifacts
                 WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
                params![session_id, agent_id, &reference],
                |row| row.get(0),
            )
            .optional()?;
        let Some(bytes) = bytes else {
            return Err(missing_media_error(block_id, &reference));
        };
        blobs.push((reference, bytes));
    }
    Ok(MediaScan {
        archived,
        verified,
        pending,
        blobs,
        artifacts: cleanup_refs,
    })
}

/// SQLite-backed implementation of [`MediaBlobRepository`] for a `(session_id, agent_id)` scope.
#[derive(Clone, Debug)]
pub struct SqliteMediaBlobRepository {
    db_path: PathBuf,
    session_id: String,
    agent_id: String,
}

impl SqliteMediaBlobRepository {
    /// Construct a managed media repository bound to `<store_root>/tars.db`.
    pub fn new(
        store_root: impl Into<PathBuf>,
        session_id: impl Into<String>,
        agent_id: impl Into<String>,
    ) -> Self {
        Self {
            db_path: store_root.into().join("tars.db"),
            session_id: session_id.into(),
            agent_id: agent_id.into(),
        }
    }
}

impl MediaBlobRepository for SqliteMediaBlobRepository {
    fn read_managed_blob(&self, reference: &str) -> Result<Option<Vec<u8>>, ContextStoreError> {
        if parse_managed_media_sha256(reference).is_none() {
            return Err(ContextStoreError::invalid_history(format!(
                "invalid managed media reference: {reference}"
            )));
        }
        let Some(conn) = open_read_only(&self.db_path).map_err(ContextStoreError::io)? else {
            return Ok(None);
        };
        conn.query_row(
            "SELECT CASE WHEN length(CAST(content AS BLOB)) <= ?4 THEN CAST(content AS BLOB) END FROM artifacts
             WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
            params![
                self.session_id,
                self.agent_id,
                reference,
                tars_context::media::MAX_IMAGE_BYTES as i64
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()
        .map_err(ContextStoreError::io)
    }

    fn write_managed_blob(&self, reference: &str, bytes: &[u8]) -> Result<(), ContextStoreError> {
        if parse_managed_media_sha256(reference).is_none() {
            return Err(ContextStoreError::invalid_history(format!(
                "invalid managed media reference: {reference}"
            )));
        }
        let conn = open_read_write(&self.db_path).map_err(ContextStoreError::io)?;
        let tx = ImmediateTx::begin(&conn).map_err(ContextStoreError::io)?;
        conn.execute(
            "INSERT OR IGNORE INTO artifacts (session_id, agent_id, artifact_id, content)
             VALUES (?1, ?2, ?3, ?4)",
            params![self.session_id, self.agent_id, reference, bytes],
        )
        .map_err(ContextStoreError::io)?;
        tx.commit().map_err(ContextStoreError::io)?;
        Ok(())
    }
}
