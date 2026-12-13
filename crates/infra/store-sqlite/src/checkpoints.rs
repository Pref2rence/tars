//! Dedicated SQLite checkpoint metadata and pre-write blob storage (`v5+`).

use crate::connection::{SessionStore, Writer};
use crate::error::StoreError;
use crate::record::canonical_uuid;
use crate::schema::{self, ImmediateTx};
use crate::types::{NewCheckpointCommit, StoredCheckpoint, StoredCheckpointFile};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;

impl SessionStore {
    /// List persisted checkpoints for `(session_id, agent_id)` ordered newest-first.
    ///
    /// Returns an empty vector when `<store_root>/tars.db` does not exist or has
    /// an unmigrated schema version (`< 5`).
    pub fn list_checkpoints(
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
    pub fn read_checkpoint_blobs(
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
    pub fn list_checkpoints(&self, agent_id: &str) -> Result<Vec<StoredCheckpoint>, StoreError> {
        canonical_uuid(agent_id)?;
        self.with_connection(|conn| {
            if schema::read_user_version(conn)? < 5 {
                return Ok(Vec::new());
            }
            list_checkpoints_from_conn(conn, self.session_id(), agent_id)
        })
    }

    /// Newest-first headers with all their files and whether older turns remain.
    /// Reverse rowid breaks ties just as reversing the chronological list does.
    pub fn checkpoint_page(
        &self,
        agent_id: &str,
        through: u64,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<StoredCheckpoint>, bool), StoreError> {
        canonical_uuid(agent_id)?;
        let through_i64 = encode_turn_seq(through)?;
        let offset_i64 = i64::try_from(offset).map_err(|_| {
            StoreError::InvalidDatabase("checkpoint page offset overflows i64".into())
        })?;
        // A page larger than i64::MAX cannot be represented; clamp instead of
        // failing so oversized requests simply return everything available.
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        self.with_connection(|conn| {
            if schema::read_user_version(conn)? < 5 {
                return Ok((Vec::new(), false));
            }
            checkpoint_page_from_conn(
                conn,
                self.session_id(),
                agent_id,
                through_i64,
                offset_i64,
                limit_i64,
            )
        })
    }

    /// Return the highest persisted `turn_seq` for `(self.session_id(), agent_id)`.
    ///
    /// Served by `idx_checkpoints_session_turn` with `LIMIT 1`, so SQLite seeks the
    /// newest index entry instead of decoding every stored checkpoint. Returns
    /// `Ok(None)` when the agent has no checkpoints yet or the database is on an
    /// unmigrated schema (`< 5`).
    pub fn latest_checkpoint_turn(&self, agent_id: &str) -> Result<Option<u64>, StoreError> {
        canonical_uuid(agent_id)?;
        self.with_connection(|conn| {
            if schema::read_user_version(conn)? < 5 {
                return Ok(None);
            }
            latest_turn(conn, self.session_id(), agent_id)
        })
    }

    /// Return the persisted `turn_seq` of checkpoint `checkpoint_id` for
    /// `(self.session_id(), agent_id)`.
    ///
    /// Looks the row up through the `checkpoints` primary key, so it costs one
    /// index seek rather than a full agent scan. Returns `Ok(None)` when the
    /// checkpoint is unknown, belongs to another session/agent, or the database
    /// is on an unmigrated schema (`< 5`).
    pub fn checkpoint_turn(
        &self,
        agent_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<u64>, StoreError> {
        canonical_uuid(agent_id)?;
        self.with_connection(|conn| {
            if schema::read_user_version(conn)? < 5 {
                return Ok(None);
            }
            let turn_seq: Option<i64> = conn
                .query_row(
                    "SELECT turn_seq
                     FROM checkpoints
                     WHERE checkpoint_id = ?1 AND session_id = ?2 AND agent_id = ?3",
                    params![checkpoint_id, self.session_id(), agent_id],
                    |row| row.get(0),
                )
                .optional()?;
            turn_seq.map(decode_turn_seq).transpose()
        })
    }

    /// Read persisted checkpoints for `(self.session_id(), agent_id)` whose
    /// `turn_seq` falls inside the closed interval `from..=through`.
    ///
    /// Ordering and decoding match [`Writer::list_checkpoints`] (newest-first,
    /// `turn_seq DESC, created_at_ms DESC`), and the `turn_seq` bounds let SQLite
    /// seek a contiguous slice of `idx_checkpoints_session_turn`. Returns an empty
    /// vector when `from > through`, no checkpoint matches, or the database is on
    /// an unmigrated schema (`< 5`).
    pub fn checkpoints_in_range(
        &self,
        agent_id: &str,
        from: u64,
        through: u64,
    ) -> Result<Vec<StoredCheckpoint>, StoreError> {
        canonical_uuid(agent_id)?;
        if from > through {
            return Ok(Vec::new());
        }
        self.with_connection(|conn| {
            if schema::read_user_version(conn)? < 5 {
                return Ok(Vec::new());
            }
            checkpoints_from_conn(
                conn,
                self.session_id(),
                agent_id,
                encode_turn_seq(from)?,
                encode_turn_seq(through)?,
            )
        })
    }

    /// Newest-first identifiers for resolving a turn number or partial ID.
    pub fn checkpoint_keys(
        &self,
        agent_id: &str,
        through: u64,
    ) -> Result<Vec<(String, u64)>, StoreError> {
        canonical_uuid(agent_id)?;
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT checkpoint_id, turn_seq FROM checkpoints
                WHERE session_id = ?1 AND agent_id = ?2 AND turn_seq <= ?3
                ORDER BY turn_seq DESC, created_at_ms DESC",
            )?;
            let mut rows = stmt.query(params![
                self.session_id(),
                agent_id,
                encode_turn_seq(through)?
            ])?;
            let mut keys = Vec::new();
            while let Some(row) = rows.next()? {
                keys.push((row.get(0)?, decode_turn_seq(row.get(1)?)?));
            }
            Ok(keys)
        })
    }

    /// Delete downstream checkpoints (`turn_seq >= from_turn_seq`) and orphan blobs
    /// for `(self.session_id(), agent_id)` inside a single `BEGIN IMMEDIATE` transaction.
    /// Returns the latest remaining turn, including when sequence numbers have gaps.
    pub fn prune_checkpoints_from_turn(
        &self,
        agent_id: &str,
        from_turn_seq: u64,
    ) -> Result<Option<u64>, StoreError> {
        canonical_uuid(agent_id)?;
        let from_seq_i64 = encode_turn_seq(from_turn_seq)?;
        let (_state, conn) = self.lock_state_and_conn()?;
        if schema::read_user_version(&conn)? < 5 {
            return Ok(None);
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
        let latest = latest_turn(&conn, self.session_id(), agent_id)?;
        tx.commit()?;
        Ok(latest)
    }
}

pub(crate) fn persist_checkpoints_in_tx(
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
        let turn_seq_i64 = encode_turn_seq(cp.turn_seq)?;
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

fn latest_turn(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
) -> Result<Option<u64>, StoreError> {
    let turn_seq: Option<i64> = conn
        .query_row(
            "SELECT turn_seq
                     FROM checkpoints
                     WHERE session_id = ?1 AND agent_id = ?2
                     ORDER BY turn_seq DESC, created_at_ms DESC
                     LIMIT 1",
            params![session_id, agent_id],
            |row| row.get(0),
        )
        .optional()?;
    turn_seq.map(decode_turn_seq).transpose()
}

/// Convert a persisted signed `turn_seq` back into its unsigned domain value.
fn decode_turn_seq(turn_seq: i64) -> Result<u64, StoreError> {
    u64::try_from(turn_seq)
        .map_err(|_| StoreError::InvalidDatabase("negative checkpoint turn_seq".into()))
}

/// Convert a `turn_seq` into the signed SQLite storage domain.
fn encode_turn_seq(turn_seq: u64) -> Result<i64, StoreError> {
    i64::try_from(turn_seq)
        .map_err(|_| StoreError::InvalidDatabase("turn_seq overflows i64".into()))
}

/// Decode every checkpoint row of `(session_id, agent_id)` newest-first.
fn list_checkpoints_from_conn(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
) -> Result<Vec<StoredCheckpoint>, StoreError> {
    checkpoints_from_conn(conn, session_id, agent_id, i64::MIN, i64::MAX)
}

/// Decode checkpoint rows of `(session_id, agent_id)`, newest-first, within inclusive bounds.
fn checkpoints_from_conn(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
    from: i64,
    through: i64,
) -> Result<Vec<StoredCheckpoint>, StoreError> {
    // The turn index ends in rowid. Include it before the path so even tied
    // turns form separate contiguous groups in the original index order.
    let mut stmt = conn.prepare(
        "SELECT c.checkpoint_id, c.turn_seq, c.work_id, c.prompt_preview,
                c.anchor_block_id, c.context_block_count, c.history_record_count,
                c.last_history_record_id, c.created_at_ms, c.rowid,
                f.rel_path, f.existed, f.file_mode, f.pre_sha256,
                f.post_sha256, f.pre_blob_id, f.size_bytes
         FROM checkpoints c LEFT JOIN checkpoint_files f ON f.checkpoint_id = c.checkpoint_id
         WHERE c.session_id = ?1 AND c.agent_id = ?2 AND c.turn_seq BETWEEN ?3 AND ?4
         ORDER BY c.turn_seq DESC, c.created_at_ms DESC, c.rowid, f.rel_path",
    )?;
    let mut rows = stmt.query(params![session_id, agent_id, from, through])?;
    decode_checkpoint_rows(&mut rows, session_id, agent_id)
}

fn checkpoint_page_from_conn(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
    through: i64,
    offset: i64,
    limit: i64,
) -> Result<(Vec<StoredCheckpoint>, bool), StoreError> {
    // Only cardinality matters for the probe. Skip index entries without
    // sorting ties or decoding any part of the next checkpoint.
    let probe_offset = offset.saturating_add(limit);
    let has_more = conn
        .query_row(
            "SELECT 1
             FROM checkpoints
             WHERE session_id = ?1 AND agent_id = ?2 AND turn_seq <= ?3
             LIMIT 1 OFFSET ?4",
            params![session_id, agent_id, through, probe_offset],
            |_| Ok(()),
        )
        .optional()?
        .is_some();

    let mut stmt = conn.prepare(
        "SELECT c.checkpoint_id, c.turn_seq, c.work_id, c.prompt_preview,
                c.anchor_block_id, c.context_block_count, c.history_record_count,
                c.last_history_record_id, c.created_at_ms, c.rowid,
                f.rel_path, f.existed, f.file_mode, f.pre_sha256,
                f.post_sha256, f.pre_blob_id, f.size_bytes
         FROM checkpoints c LEFT JOIN checkpoint_files f ON f.checkpoint_id = c.checkpoint_id
         WHERE c.rowid IN (
             SELECT rowid
             FROM checkpoints
             WHERE session_id = ?1 AND agent_id = ?2 AND turn_seq <= ?3
             ORDER BY turn_seq DESC, created_at_ms DESC, rowid DESC
             LIMIT ?4 OFFSET ?5
         )
         ORDER BY c.turn_seq DESC, c.created_at_ms DESC, c.rowid DESC, f.rel_path",
    )?;
    let mut rows = stmt.query(params![session_id, agent_id, through, limit, offset])?;
    let checkpoints = decode_checkpoint_rows(&mut rows, session_id, agent_id)?;
    Ok((checkpoints, has_more))
}

/// Decode a `checkpoints`-left-join-`checkpoint_files` row stream newest-first.
///
/// Every checkpoint query in this module shares one column layout: the header
/// occupies columns `0..=9` (with `rowid` at `9`) and each joined file row carries
/// its `rel_path` in column `10`. Rows must arrive grouped by header `rowid`.
fn decode_checkpoint_rows(
    rows: &mut rusqlite::Rows<'_>,
    session_id: &str,
    agent_id: &str,
) -> Result<Vec<StoredCheckpoint>, StoreError> {
    let mut checkpoints = Vec::new();
    let mut previous = None;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(9)?;
        if previous != Some(id) {
            checkpoints.push(decode_checkpoint(row, session_id, agent_id)?);
            previous = Some(id);
        }
        // rel_path is NOT NULL except in the unmatched side of this join.
        if !matches!(row.get_ref(10)?, rusqlite::types::ValueRef::Null) {
            let cp = checkpoints.last_mut().expect("header precedes file");
            if cp.files.is_empty() {
                cp.files.reserve_exact(1);
            }
            cp.files.push(decode_file(row)?);
        }
    }
    Ok(checkpoints)
}

fn decode_checkpoint(
    row: &rusqlite::Row<'_>,
    session_id: &str,
    agent_id: &str,
) -> Result<StoredCheckpoint, StoreError> {
    let checkpoint_id: String = row.get(0)?;
    let turn_seq_i64: i64 = row.get(1)?;
    let turn_seq = decode_turn_seq(turn_seq_i64)?;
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

    Ok(StoredCheckpoint {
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
        files: Vec::new(),
    })
}

fn decode_file(row: &rusqlite::Row<'_>) -> Result<StoredCheckpointFile, StoreError> {
    let rel_path: String = row.get(10)?;
    let existed_i64: i64 = row.get(11)?;
    let existed = match existed_i64 {
        0 => false,
        1 => true,
        other => {
            return Err(StoreError::InvalidDatabase(format!(
                "invalid checkpoint_files.existed flag: {other}"
            )));
        }
    };
    let mode_i64: Option<i64> = row.get(12)?;
    let file_mode = mode_i64
        .map(|m| {
            u32::try_from(m).map_err(|_| {
                StoreError::InvalidDatabase(format!("invalid checkpoint_files.file_mode: {m}"))
            })
        })
        .transpose()?;
    let pre_sha256: Option<String> = row.get(13)?;
    let post_sha256: Option<String> = row.get(14)?;
    let pre_blob_id: Option<String> = row.get(15)?;
    let size_i64: i64 = row.get(16)?;
    let size_bytes = u64::try_from(size_i64)
        .map_err(|_| StoreError::InvalidDatabase("negative checkpoint_files.size_bytes".into()))?;
    Ok(StoredCheckpointFile {
        rel_path,
        existed,
        file_mode,
        pre_sha256,
        post_sha256,
        pre_blob_id,
        size_bytes,
    })
}
