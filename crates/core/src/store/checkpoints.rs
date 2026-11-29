//! Dedicated SQLite checkpoint metadata and pre-write blob storage (`v5+`).

use super::{
    SessionStore, StoreError, Writer,
    record::canonical_uuid,
    schema::{self, ImmediateTx},
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;

/// One persisted file snapshot attached to a [`StoredCheckpoint`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredCheckpointFile {
    pub(crate) rel_path: String,
    pub(crate) existed: bool,
    pub(crate) file_mode: Option<u32>,
    pub(crate) pre_sha256: Option<String>,
    pub(crate) post_sha256: Option<String>,
    pub(crate) pre_blob_id: Option<String>,
    pub(crate) size_bytes: u64,
}

/// One persisted turn-level checkpoint row with its deduplicated file snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredCheckpoint {
    pub(crate) checkpoint_id: String,
    pub(crate) session_id: String,
    pub(crate) agent_id: String,
    pub(crate) turn_seq: u64,
    pub(crate) work_id: Option<String>,
    pub(crate) prompt_preview: String,
    pub(crate) anchor_block_id: String,
    pub(crate) context_block_count: usize,
    pub(crate) history_record_count: usize,
    pub(crate) last_history_record_id: Option<String>,
    pub(crate) created_at_ms: u64,
    pub(crate) files: Vec<StoredCheckpointFile>,
}

/// Pending checkpoint row and pre-write blobs queued to commit atomically via [`Writer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewCheckpointCommit {
    pub(crate) checkpoint: StoredCheckpoint,
    pub(crate) blobs: Vec<(String, Vec<u8>)>,
}

impl SessionStore {
    /// List persisted checkpoints for `(session_id, agent_id)` ordered newest-first.
    ///
    /// Returns an empty vector when `<store_root>/tars.db` does not exist or has
    /// an unmigrated schema version (`< 5`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn list_checkpoints(
        &self,
        session_id: &str,
        agent_id: &str,
    ) -> Result<Vec<StoredCheckpoint>, StoreError> {
        canonical_uuid(session_id)?;
        canonical_uuid(agent_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(Vec::new());
        };
        if schema::read_user_version(&conn)? < 5 {
            return Ok(Vec::new());
        }
        list_checkpoints_from_conn(&conn, session_id, agent_id)
    }

    /// Read raw pre-write file blobs for `(session_id, agent_id)` by `blob_id`.
    ///
    /// Returns an empty vector when `<store_root>/tars.db` does not exist,
    /// `blob_ids` is empty, or the database is on an unmigrated schema (`< 5`).
    pub(crate) fn read_checkpoint_blobs(
        &self,
        session_id: &str,
        agent_id: &str,
        blob_ids: &[String],
    ) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        canonical_uuid(session_id)?;
        canonical_uuid(agent_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(Vec::new());
        };
        if schema::read_user_version(&conn)? < 5 {
            return Ok(Vec::new());
        }
        if blob_ids.is_empty() {
            return Ok(Vec::new());
        }
        let unique: BTreeSet<&str> = blob_ids.iter().map(String::as_str).collect();
        let mut stmt = conn.prepare(
            "SELECT CAST(content AS BLOB)
             FROM checkpoint_blobs
             WHERE session_id = ?1 AND agent_id = ?2 AND blob_id = ?3",
        )?;
        let mut blobs = Vec::with_capacity(unique.len());
        for blob_id in unique {
            let content: Option<Vec<u8>> = stmt
                .query_row(params![session_id, agent_id, blob_id], |row| row.get(0))
                .optional()?;
            if let Some(bytes) = content {
                blobs.push((blob_id.to_owned(), bytes));
            }
        }
        Ok(blobs)
    }
}

impl Writer {
    /// Read persisted checkpoints for `(self.session_id(), agent_id)` newest-first.
    pub(crate) fn list_checkpoints(
        &self,
        agent_id: &str,
    ) -> Result<Vec<StoredCheckpoint>, StoreError> {
        canonical_uuid(agent_id)?;
        self.with_connection(|conn| {
            if schema::read_user_version(conn)? < 5 {
                return Ok(Vec::new());
            }
            list_checkpoints_from_conn(conn, self.session_id(), agent_id)
        })
    }

    /// Delete downstream checkpoints (`turn_seq >= from_turn_seq`) and orphan blobs
    /// for `(self.session_id(), agent_id)` inside a single `BEGIN IMMEDIATE` transaction.
    pub(crate) fn prune_checkpoints_from_turn(
        &self,
        agent_id: &str,
        from_turn_seq: u64,
    ) -> Result<(), StoreError> {
        canonical_uuid(agent_id)?;
        let from_seq_i64 = i64::try_from(from_turn_seq)
            .map_err(|_| StoreError::InvalidDatabase("turn_seq overflows i64".into()))?;
        let (_state, conn) = self.lock_state_and_conn()?;
        if schema::read_user_version(&conn)? < 5 {
            return Ok(());
        }
        let tx = ImmediateTx::begin(&conn)?;
        conn.execute(
            "DELETE FROM checkpoints
             WHERE session_id = ?1 AND agent_id = ?2 AND turn_seq >= ?3",
            params![self.session_id(), agent_id, from_seq_i64],
        )?;
        conn.execute(
            "DELETE FROM checkpoint_blobs
             WHERE session_id = ?1 AND agent_id = ?2
               AND blob_id NOT IN (
                   SELECT cf.pre_blob_id
                   FROM checkpoint_files cf
                   JOIN checkpoints c ON c.checkpoint_id = cf.checkpoint_id
                   WHERE c.session_id = ?1 AND c.agent_id = ?2
                     AND cf.pre_blob_id IS NOT NULL
               )",
            params![self.session_id(), agent_id],
        )?;
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn persist_checkpoints_in_tx(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
    commits: &[NewCheckpointCommit],
) -> Result<(), StoreError> {
    if commits.is_empty() {
        return Ok(());
    }
    let mut blob_stmt = conn.prepare(
        "INSERT OR IGNORE INTO checkpoint_blobs (session_id, agent_id, blob_id, content)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    let mut cp_stmt = conn.prepare(
        "INSERT OR IGNORE INTO checkpoints (
            checkpoint_id, session_id, agent_id, turn_seq, work_id,
            prompt_preview, anchor_block_id, context_block_count,
            history_record_count, last_history_record_id, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?;
    let mut file_stmt = conn.prepare(
        "INSERT OR IGNORE INTO checkpoint_files (
            checkpoint_id, rel_path, existed, file_mode,
            pre_sha256, post_sha256, pre_blob_id, size_bytes
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;

    for commit in commits {
        let cp = &commit.checkpoint;
        if cp.session_id != session_id || cp.agent_id != agent_id {
            return Err(StoreError::InvalidDatabase(
                "checkpoint session/agent mismatch".into(),
            ));
        }
        for (blob_id, content) in &commit.blobs {
            blob_stmt.execute(params![session_id, agent_id, blob_id, content.as_slice()])?;
        }
        let turn_seq_i64 = i64::try_from(cp.turn_seq)
            .map_err(|_| StoreError::InvalidDatabase("turn_seq overflows i64".into()))?;
        let block_count_i64 = i64::try_from(cp.context_block_count)
            .map_err(|_| StoreError::InvalidDatabase("context_block_count overflows i64".into()))?;
        let hist_count_i64 = i64::try_from(cp.history_record_count).map_err(|_| {
            StoreError::InvalidDatabase("history_record_count overflows i64".into())
        })?;
        let created_at_i64 = i64::try_from(cp.created_at_ms)
            .map_err(|_| StoreError::InvalidDatabase("created_at_ms overflows i64".into()))?;
        cp_stmt.execute(params![
            &cp.checkpoint_id,
            session_id,
            agent_id,
            turn_seq_i64,
            cp.work_id.as_deref(),
            &cp.prompt_preview,
            &cp.anchor_block_id,
            block_count_i64,
            hist_count_i64,
            cp.last_history_record_id.as_deref(),
            created_at_i64,
        ])?;
        for file in &cp.files {
            let existed_i64 = i64::from(file.existed);
            let mode_i64 = file.file_mode.map(i64::from);
            let size_i64 = i64::try_from(file.size_bytes)
                .map_err(|_| StoreError::InvalidDatabase("size_bytes overflows i64".into()))?;
            file_stmt.execute(params![
                &cp.checkpoint_id,
                &file.rel_path,
                existed_i64,
                mode_i64,
                file.pre_sha256.as_deref(),
                file.post_sha256.as_deref(),
                file.pre_blob_id.as_deref(),
                size_i64,
            ])?;
        }
    }
    Ok(())
}

fn list_checkpoints_from_conn(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
) -> Result<Vec<StoredCheckpoint>, StoreError> {
    let mut cp_stmt = conn.prepare(
        "SELECT checkpoint_id, turn_seq, work_id, prompt_preview,
                anchor_block_id, context_block_count, history_record_count,
                last_history_record_id, created_at_ms
         FROM checkpoints
         WHERE session_id = ?1 AND agent_id = ?2
         ORDER BY turn_seq DESC, created_at_ms DESC",
    )?;
    let mut file_stmt = conn.prepare(
        "SELECT rel_path, existed, file_mode, pre_sha256,
                post_sha256, pre_blob_id, size_bytes
         FROM checkpoint_files
         WHERE checkpoint_id = ?1
         ORDER BY rel_path ASC",
    )?;

    let mut checkpoints = Vec::new();
    let mut cp_rows = cp_stmt.query(params![session_id, agent_id])?;
    while let Some(row) = cp_rows.next()? {
        let checkpoint_id: String = row.get(0)?;
        let turn_seq_i64: i64 = row.get(1)?;
        let turn_seq = u64::try_from(turn_seq_i64)
            .map_err(|_| StoreError::InvalidDatabase("negative checkpoint turn_seq".into()))?;
        let work_id: Option<String> = row.get(2)?;
        let prompt_preview: String = row.get(3)?;
        let anchor_block_id: String = row.get(4)?;
        let block_count_i64: i64 = row.get(5)?;
        let context_block_count = usize::try_from(block_count_i64).map_err(|_| {
            StoreError::InvalidDatabase("invalid checkpoint context_block_count".into())
        })?;
        let hist_count_i64: i64 = row.get(6)?;
        let history_record_count = usize::try_from(hist_count_i64).map_err(|_| {
            StoreError::InvalidDatabase("invalid checkpoint history_record_count".into())
        })?;
        let last_history_record_id: Option<String> = row.get(7)?;
        let created_at_i64: i64 = row.get(8)?;
        let created_at_ms = u64::try_from(created_at_i64)
            .map_err(|_| StoreError::InvalidDatabase("negative checkpoint created_at_ms".into()))?;

        let mut files = Vec::new();
        let mut f_rows = file_stmt.query(params![&checkpoint_id])?;
        while let Some(f_row) = f_rows.next()? {
            let rel_path: String = f_row.get(0)?;
            let existed_i64: i64 = f_row.get(1)?;
            let existed = match existed_i64 {
                0 => false,
                1 => true,
                other => {
                    return Err(StoreError::InvalidDatabase(format!(
                        "invalid checkpoint_files.existed flag: {other}"
                    )));
                }
            };
            let mode_i64: Option<i64> = f_row.get(2)?;
            let file_mode = mode_i64
                .map(|m| {
                    u32::try_from(m).map_err(|_| {
                        StoreError::InvalidDatabase(format!(
                            "invalid checkpoint_files.file_mode: {m}"
                        ))
                    })
                })
                .transpose()?;
            let pre_sha256: Option<String> = f_row.get(3)?;
            let post_sha256: Option<String> = f_row.get(4)?;
            let pre_blob_id: Option<String> = f_row.get(5)?;
            let size_i64: i64 = f_row.get(6)?;
            let size_bytes = u64::try_from(size_i64).map_err(|_| {
                StoreError::InvalidDatabase("negative checkpoint_files.size_bytes".into())
            })?;
            files.push(StoredCheckpointFile {
                rel_path,
                existed,
                file_mode,
                pre_sha256,
                post_sha256,
                pre_blob_id,
                size_bytes,
            });
        }
        checkpoints.push(StoredCheckpoint {
            checkpoint_id,
            session_id: session_id.to_owned(),
            agent_id: agent_id.to_owned(),
            turn_seq,
            work_id,
            prompt_preview,
            anchor_block_id,
            context_block_count,
            history_record_count,
            last_history_record_id,
            created_at_ms,
            files,
        });
    }
    Ok(checkpoints)
}
