//! Spilled tool-output and managed media artifact operations on [`HistoryStore`].

#[cfg(any(test, feature = "test-support"))]
use super::helpers::ensure_stub_parent;
use super::helpers::{is_primary_key_violation, new_record_id, not_found_error};
use super::store::HistoryStore;
use crate::error::StoreError;
use crate::schema;
use rusqlite::{OptionalExtension, params};
use std::ops::Range;
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::Ordering;
use tars_kernel::history::MAX_ARTIFACT_BYTES;
use tars_kernel::ids::{ARTIFACT_ID_PREFIX, is_canonical_uuid};

impl HistoryStore {
    /// Atomically persist one spilled tool-output artifact into SQLite `artifacts`.
    pub fn persist_spilled_artifact(&self, data: &[u8]) -> Result<String, StoreError> {
        if data.len() > MAX_ARTIFACT_BYTES {
            return Err(StoreError::InvalidHistory(format!(
                "artifact exceeds the {MAX_ARTIFACT_BYTES}-byte limit"
            )));
        }
        let artifact_id = new_record_id();
        let conn = schema::open_read_write(&self.db_path)?;
        let tx = schema::ImmediateTx::begin(&conn)?;
        #[cfg(any(test, feature = "test-support"))]
        if self.allow_stub_parent {
            ensure_stub_parent(&conn, &self.conversation_id, &self.agent_id)?;
        }
        let result = conn.execute(
            "INSERT INTO artifacts (session_id, agent_id, artifact_id, content)
             VALUES (?1, ?2, ?3, ?4)",
            params![self.conversation_id, self.agent_id, artifact_id, data],
        );
        if let Err(err) = result {
            if is_primary_key_violation(&err) {
                return Err(StoreError::InvalidHistory(format!(
                    "artifact {artifact_id} already exists"
                )));
            }
            return Err(err.into());
        }
        tx.commit()?;
        Ok(artifact_id)
    }

    /// Read bytes from one spilled artifact in SQLite `artifacts`.
    pub fn read_spilled_artifact(
        &self,
        artifact_id: &str,
        range: Option<Range<u64>>,
    ) -> Result<Vec<u8>, StoreError> {
        if !is_canonical_uuid(artifact_id) {
            return Err(StoreError::InvalidHistory(format!(
                "artifact id is not a canonical UUID: {artifact_id}"
            )));
        }
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Err(not_found_error(format!(
                "artifact {artifact_id} does not exist"
            )));
        };
        let len_i64: i64 = conn
            .query_row(
                "SELECT length(CAST(content AS BLOB)) FROM artifacts
                 WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
                params![self.conversation_id, self.agent_id, artifact_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| not_found_error(format!("artifact {artifact_id} does not exist")))?;
        let len = u64::try_from(len_i64)
            .map_err(|_| StoreError::InvalidDatabase("negative artifact length".into()))?;
        if len > MAX_ARTIFACT_BYTES as u64 {
            return Err(StoreError::HistoryTooLarge {
                limit: MAX_ARTIFACT_BYTES,
            });
        }
        let bytes = match range {
            None => conn.query_row(
                "SELECT CAST(content AS BLOB) FROM artifacts
                 WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
                params![self.conversation_id, self.agent_id, artifact_id],
                |row| row.get::<_, Vec<u8>>(0),
            )?,
            Some(range) => {
                if range.start > len || range.start > range.end {
                    return Err(StoreError::InvalidHistory(format!(
                        "invalid byte range {}..{} for artifact length {len}",
                        range.start, range.end
                    )));
                }
                let clamped_end = range.end.min(len);
                let count = clamped_end - range.start;
                if count == 0 {
                    Vec::new()
                } else {
                    let start_1 = i64::try_from(range.start + 1).map_err(|_| {
                        StoreError::InvalidHistory("artifact offset overflows i64".into())
                    })?;
                    let count_i64 = i64::try_from(count).map_err(|_| {
                        StoreError::InvalidHistory("artifact slice length overflows i64".into())
                    })?;
                    conn.query_row(
                        "SELECT substr(CAST(content AS BLOB), ?4, ?5) FROM artifacts
                         WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
                        params![
                            self.conversation_id,
                            self.agent_id,
                            artifact_id,
                            start_1,
                            count_i64
                        ],
                        |row| row.get::<_, Vec<u8>>(0),
                    )?
                }
            }
        };
        #[cfg(any(test, feature = "test-support"))]
        self.artifact_read_count.fetch_add(1, Ordering::SeqCst);
        Ok(bytes)
    }

    /// Read bounded bytes from one spilled or media artifact in SQLite `artifacts`.
    ///
    /// Accepts either `<uuid>` or `artifact:<uuid>`. Returns `Ok(None)` when the
    /// database or artifact row does not exist, and `Err(StoreError::HistoryTooLarge)`
    /// if the stored payload exceeds `max_bytes`.
    pub fn read_artifact_bytes(
        &self,
        artifact_id: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let id = artifact_id
            .strip_prefix(ARTIFACT_ID_PREFIX)
            .unwrap_or(artifact_id);
        if !is_canonical_uuid(id) {
            return Err(StoreError::InvalidHistory(format!(
                "artifact id is not a canonical UUID: {artifact_id}"
            )));
        }
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(None);
        };
        let Some(len_i64): Option<i64> = conn
            .query_row(
                "SELECT length(CAST(content AS BLOB)) FROM artifacts
                 WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
                params![self.conversation_id, self.agent_id, id],
                |row| row.get(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let len = u64::try_from(len_i64)
            .map_err(|_| StoreError::InvalidDatabase("negative artifact length".into()))?;
        if len > max_bytes as u64 {
            return Err(StoreError::HistoryTooLarge { limit: max_bytes });
        }
        let bytes = conn.query_row(
            "SELECT CAST(content AS BLOB) FROM artifacts
             WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
            params![self.conversation_id, self.agent_id, id],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        #[cfg(any(test, feature = "test-support"))]
        self.artifact_read_count.fetch_add(1, Ordering::SeqCst);
        Ok(Some(bytes))
    }

    /// Verify that a spilled artifact exists in SQLite `artifacts` and fits
    /// the 64 MiB limit without reading its payload bytes.
    pub fn verify_spilled_artifact(&self, artifact_id: &str) -> Result<(), StoreError> {
        if !is_canonical_uuid(artifact_id) {
            return Err(StoreError::InvalidHistory(format!(
                "artifact id is not a canonical UUID: {artifact_id}"
            )));
        }
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Err(not_found_error(format!(
                "artifact {artifact_id} does not exist"
            )));
        };
        let len_i64: i64 = conn
            .query_row(
                "SELECT length(CAST(content AS BLOB)) FROM artifacts
                 WHERE session_id = ?1 AND agent_id = ?2 AND artifact_id = ?3",
                params![self.conversation_id, self.agent_id, artifact_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| not_found_error(format!("artifact {artifact_id} does not exist")))?;
        let len = u64::try_from(len_i64)
            .map_err(|_| StoreError::InvalidDatabase("negative artifact length".into()))?;
        if len > MAX_ARTIFACT_BYTES as u64 {
            return Err(StoreError::HistoryTooLarge {
                limit: MAX_ARTIFACT_BYTES,
            });
        }
        Ok(())
    }
}
