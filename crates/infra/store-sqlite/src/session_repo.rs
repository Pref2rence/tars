//! Session lifecycle queries and unlocked session mutations on [`SessionStore`].

use crate::codec::{
    RawSessionRow, RawSessionSummaryRow, decode_session_row, decode_session_summary_row,
    read_session_record, read_session_record_with_entry_agent, serialize_record_columns,
    session_select_sql, session_summary_select_sql, upsert_session_and_entry_agent,
};
use crate::connection::{
    AdvisoryLockGuard, ListedSession, ListedSessionSummary, SelectorResolution, SessionStore,
    acquire_lock, check_lock_active, existing_lock_names, lock_path, open_lock,
};
use crate::error::StoreError;
use crate::history::{HistoryRecord, validate_history_record};
use crate::media::{
    collect_record_managed_media_block_ids, load_managed_media_blobs_from_conn, missing_media_error,
};
use crate::record::{
    RECORD_FORMAT, SavedSessionRecord, canonical_uuid, derive_fork_title, validate_session_title,
};
use crate::schema::{self, ImmediateTx};
use rusqlite::{OptionalExtension, params};
use std::fs;
use tars_kernel::history::MAX_HISTORY_BYTES;
use tars_kernel::policy::PermissionMode;
use tars_kernel::time::current_time_ms;

impl SessionStore {
    /// Read and validate one saved record without locking or mutating any files.
    pub fn read_saved(&self, id: &str) -> Result<Option<SavedSessionRecord>, StoreError> {
        canonical_uuid(id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(None);
        };
        read_session_record(&conn, id)
    }

    /// Read all managed `media:sha256:*` blobs referenced by `record.context` and
    /// entry-agent `history_records`, failing closed if any blob is missing.
    pub fn load_managed_media_blobs(
        &self,
        id: &str,
        record: &SavedSessionRecord,
    ) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        canonical_uuid(id)?;
        let refs = collect_record_managed_media_block_ids(record);
        if refs.is_empty() && record.history.is_empty() {
            return Ok(Vec::new());
        }
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            if let Some((first_ref, first_block_id)) = refs.into_iter().next() {
                return Err(missing_media_error(first_block_id, &first_ref));
            }
            return Ok(Vec::new());
        };
        load_managed_media_blobs_from_conn(&conn, id, id, &record.context, &record.history)
    }

    /// List persisted session summaries via a lock-free WAL snapshot without
    /// deserializing full `Context` ASTs into memory.
    pub fn list_summaries(&self) -> Result<Vec<ListedSessionSummary>, StoreError> {
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(Vec::new());
        };
        let lock_names = existing_lock_names(&self.locks_dir)?;
        let version = schema::read_user_version(&conn)?;
        let sql = session_summary_select_sql(version, None, Some("s.session_id ASC"));
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut raw_rows = Vec::new();
        while let Some(row) = rows.next()? {
            let session_id = raw_session_id(row)?;
            let raw = RawSessionSummaryRow::from_row(row).map_err(StoreError::from);
            raw_rows.push((session_id, raw));
        }

        let mut result = Vec::with_capacity(raw_rows.len());
        for (id, raw_result) in raw_rows {
            let record = canonical_uuid(&id)
                .and_then(|()| raw_result.and_then(|raw| decode_session_summary_row(raw, &id)));
            let active = (|| {
                canonical_uuid(&id)?;
                let lock_name = format!("{id}.lock");
                if lock_names.contains(std::ffi::OsStr::new(&lock_name)) {
                    check_lock_active(&self.locks_dir, &id)
                } else {
                    Ok(false)
                }
            })();
            result.push(ListedSessionSummary {
                conversation_id: id,
                record,
                active,
            });
        }
        result.sort_by(|a, b| a.conversation_id.cmp(&b.conversation_id));
        Ok(result)
    }

    /// Resolve a CLI/app selector (`<full-id>`, `"latest"`, or case-insensitive prefix)
    /// directly in SQLite without loading unrelated session `Context` records.
    pub fn resolve_selector(&self, selector: &str) -> Result<SelectorResolution, StoreError> {
        let trimmed = selector.trim();
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(SelectorResolution::NotFound);
        };

        // 1. Exact ID lookup via primary key index (including corrupt rows for repair/delete).
        let exact: Option<String> = conn
            .query_row(
                "SELECT CAST(session_id AS TEXT) FROM sessions WHERE session_id = ?1",
                params![trimmed],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = exact {
            return Ok(SelectorResolution::Matched(id));
        }

        let version = schema::read_user_version(&conn)?;

        // 2. "latest" -> first valid row ordered by descending updated_at_ms, then descending ID.
        if trimmed == "latest" {
            let sql = session_summary_select_sql(
                version,
                None,
                Some("s.updated_at_ms DESC, s.session_id DESC"),
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let id = raw_session_id(row)?;
                let Ok(raw) = RawSessionSummaryRow::from_row(row) else {
                    continue;
                };
                if canonical_uuid(&id).is_ok() && decode_session_summary_row(raw, &id).is_ok() {
                    return Ok(SelectorResolution::Matched(id));
                }
            }
            return Ok(SelectorResolution::NotFound);
        }

        // 3. ASCII case-insensitive prefix match.
        let pattern = format!("{}%", escape_like_prefix(&trimmed.to_ascii_lowercase()));
        let mut stmt = conn.prepare(
            "SELECT CAST(session_id AS TEXT)
             FROM sessions
             WHERE lower(CAST(session_id AS TEXT)) LIKE ?1 ESCAPE '\\'",
        )?;
        let matches: Vec<String> = stmt
            .query_map(params![&pattern], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        match matches.len() {
            0 => Ok(SelectorResolution::NotFound),
            1 => Ok(SelectorResolution::Matched(
                matches.into_iter().next().expect("one match"),
            )),
            total_matches => {
                let sql = session_summary_select_sql(
                    version,
                    Some("lower(CAST(s.session_id AS TEXT)) LIKE ?1 ESCAPE '\\'"),
                    None,
                );
                let mut detail_stmt = conn.prepare(&sql)?;
                let mut detail_rows = detail_stmt.query(params![&pattern])?;
                let mut candidates = Vec::with_capacity(total_matches);
                while let Some(row) = detail_rows.next()? {
                    let id = raw_session_id(row)?;
                    let raw_result = RawSessionSummaryRow::from_row(row).map_err(StoreError::from);
                    let record = canonical_uuid(&id).and_then(|()| {
                        raw_result.and_then(|raw| decode_session_summary_row(raw, &id))
                    });
                    candidates.push(ListedSessionSummary {
                        conversation_id: id,
                        record,
                        active: Ok(false),
                    });
                }
                candidates.sort_by(|a, b| {
                    let a_key = a
                        .record
                        .as_ref()
                        .map_or((false, 0), |rec| (true, rec.updated_at_ms));
                    let b_key = b
                        .record
                        .as_ref()
                        .map_or((false, 0), |rec| (true, rec.updated_at_ms));
                    b_key
                        .cmp(&a_key)
                        .then_with(|| a.conversation_id.cmp(&b.conversation_id))
                });
                candidates.truncate(5);
                Ok(SelectorResolution::Ambiguous {
                    total_matches,
                    candidates,
                })
            }
        }
    }

    /// List all persisted sessions via a lock-free WAL read-only snapshot.
    pub fn list(&self) -> Result<Vec<ListedSession>, StoreError> {
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Ok(Vec::new());
        };
        let lock_names = existing_lock_names(&self.locks_dir)?;
        let version = schema::read_user_version(&conn)?;
        let sql = session_select_sql(version, None, Some("s.session_id ASC"));
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut raw_rows = Vec::new();
        while let Some(row) = rows.next()? {
            let session_id = raw_session_id(row)?;
            let raw = RawSessionRow::from_row(row).map_err(StoreError::from);
            raw_rows.push((session_id, raw));
        }

        let mut result = Vec::with_capacity(raw_rows.len());
        for (id, raw_result) in raw_rows {
            let record = canonical_uuid(&id)
                .and_then(|()| raw_result.and_then(|raw| decode_session_row(raw, &id)));
            let active = (|| {
                canonical_uuid(&id)?;
                let lock_name = format!("{id}.lock");
                if lock_names.contains(std::ffi::OsStr::new(&lock_name)) {
                    check_lock_active(&self.locks_dir, &id)
                } else {
                    Ok(false)
                }
            })();
            result.push(ListedSession {
                conversation_id: id,
                record,
                active,
            });
        }
        result.sort_by(|a, b| a.conversation_id.cmp(&b.conversation_id));
        Ok(result)
    }

    /// Atomically set or clear the title of an unlocked saved session (`WF01`).
    ///
    /// Fails closed with [`StoreError::Occupied`] when another writer holds the
    /// session's OS advisory lock, or [`StoreError::NotFound`] when the store
    /// database or session row does not exist (never creating `tars.db`).
    pub fn rename_session(
        &self,
        id: &str,
        title: Option<&str>,
    ) -> Result<SavedSessionRecord, StoreError> {
        canonical_uuid(id)?;
        let validated_title = validate_session_title(title)?;
        if !self.db_path.exists() {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        let lock_file_path = lock_path(&self.locks_dir, id);
        let lock_existed = lock_file_path.exists();
        fs::create_dir_all(&self.locks_dir)?;
        let lock = open_lock(&self.locks_dir, id)?;
        acquire_lock(&lock, id)?;
        let mut lock_guard =
            AdvisoryLockGuard::new(lock, (!lock_existed).then_some(lock_file_path));

        let conn = schema::open_read_write(&self.db_path)?;
        let tx = ImmediateTx::begin(&conn)?;
        let Some((existing, entry_agent_id)) = read_session_record_with_entry_agent(&conn, id)?
        else {
            return Err(StoreError::NotFound(id.to_owned()));
        };
        let new_revision = existing
            .revision
            .checked_add(1)
            .ok_or(StoreError::InvalidRevision)?;
        let revision_i64 = i64::try_from(new_revision)
            .map_err(|_| StoreError::InvalidDatabase("revision overflows i64".into()))?;
        let last_commit_id = uuid::Uuid::now_v7().to_string();
        let now_ms = current_time_ms().max(existing.updated_at_ms);
        let updated_at_ms_i64 = i64::try_from(now_ms)
            .map_err(|_| StoreError::InvalidDatabase("updated_at_ms overflows i64".into()))?;

        conn.execute(
            "UPDATE sessions
             SET title = ?1, revision = ?2, last_commit_id = ?3, updated_at_ms = ?4
             WHERE session_id = ?5",
            params![
                validated_title,
                revision_i64,
                last_commit_id,
                updated_at_ms_i64,
                id,
            ],
        )?;
        conn.execute(
            "UPDATE agents
             SET updated_at_ms = ?1
             WHERE session_id = ?2 AND agent_id = ?3",
            params![updated_at_ms_i64, id, entry_agent_id],
        )?;
        tx.commit()?;
        lock_guard.set_cleanup_path(None);

        read_session_record(&conn, id)?.ok_or_else(|| {
            StoreError::InvalidDatabase(format!("renamed session {id} missing after commit"))
        })
    }

    /// Permanently delete an unlocked saved session and its owned rows (`WF02`).
    ///
    /// Unbinds `operations.parent_operation_id` before deleting the `sessions` row
    /// so nested child operations (`depth >= 2`) cascade cleanly without foreign-key
    /// failures. Never touches `workspace_trust` or `trusted_workspaces`. Best-effort removes
    /// `<locks_dir>/<id>.lock` after releasing the OS lock.
    pub fn delete_session(&self, id: &str) -> Result<(), StoreError> {
        canonical_uuid(id)?;
        if !self.db_path.exists() {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        let lock_file_path = lock_path(&self.locks_dir, id);
        let lock_existed = lock_file_path.exists();
        fs::create_dir_all(&self.locks_dir)?;
        let lock = open_lock(&self.locks_dir, id)?;
        acquire_lock(&lock, id)?;
        let mut lock_guard =
            AdvisoryLockGuard::new(lock, (!lock_existed).then_some(lock_file_path.clone()));

        let conn = schema::open_read_write(&self.db_path)?;
        let tx = ImmediateTx::begin(&conn)?;
        conn.execute(
            "UPDATE operations SET parent_operation_id = NULL WHERE session_id = ?1",
            params![id],
        )?;
        let affected = conn.execute("DELETE FROM sessions WHERE session_id = ?1", params![id])?;
        if affected == 0 {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        if affected != 1 {
            return Err(StoreError::InvalidDatabase(format!(
                "expected 1 deleted session row for {id}, got {affected}"
            )));
        }
        tx.commit()?;
        drop(conn);
        lock_guard.set_cleanup_path(Some(lock_file_path));
        drop(lock_guard);
        Ok(())
    }

    /// Fork an unlocked saved session into a physically isolated new session (`WF03`).
    pub fn fork_session(
        &self,
        source_id: &str,
        new_id: &str,
        title: Option<&str>,
    ) -> Result<SavedSessionRecord, StoreError> {
        self.fork_session_with_lock_check(source_id, new_id, title, true)
    }

    /// Fork a saved session into `new_id`, optionally verifying that `source_id`'s OS lock
    /// is currently unheld (`require_source_unlocked = true` for external/unopened callers;
    /// `false` when the calling host holds the lock and already verified idle/saved state).
    pub fn fork_session_with_lock_check(
        &self,
        source_id: &str,
        new_id: &str,
        title: Option<&str>,
        require_source_unlocked: bool,
    ) -> Result<SavedSessionRecord, StoreError> {
        canonical_uuid(source_id)?;
        canonical_uuid(new_id)?;
        if source_id == new_id {
            return Err(StoreError::InvalidIdentity(
                "source and target session identities must differ".into(),
            ));
        }
        let explicit_title = validate_session_title(title)?;
        if !self.db_path.exists() {
            return Err(StoreError::NotFound(source_id.to_owned()));
        }
        if require_source_unlocked && check_lock_active(&self.locks_dir, source_id)? {
            return Err(StoreError::Occupied(source_id.to_owned()));
        }

        let new_lock_path = lock_path(&self.locks_dir, new_id);
        let new_lock_existed = new_lock_path.exists();
        fs::create_dir_all(&self.locks_dir)?;
        let new_lock = open_lock(&self.locks_dir, new_id)?;
        acquire_lock(&new_lock, new_id)?;
        let mut lock_guard =
            AdvisoryLockGuard::new(new_lock, (!new_lock_existed).then_some(new_lock_path));

        let conn = schema::open_read_write(&self.db_path)?;
        let tx = ImmediateTx::begin(&conn)?;
        let new_exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM sessions WHERE session_id = ?1",
                params![new_id],
                |row| row.get(0),
            )
            .optional()?;
        if new_exists.is_some() {
            return Err(StoreError::AlreadyExists(new_id.to_owned()));
        }

        let Some((existing, source_entry_agent_id)) =
            read_session_record_with_entry_agent(&conn, source_id)?
        else {
            return Err(StoreError::NotFound(source_id.to_owned()));
        };

        let forked_title = explicit_title.or_else(|| derive_fork_title(existing.title.as_deref()));
        let permission_mode = match existing.permission_mode {
            Some(PermissionMode::FullAccess)
                if existing.definition.initial_permission_mode() != PermissionMode::FullAccess =>
            {
                Some(PermissionMode::Ask)
            }
            other => other,
        };
        let now_ms = current_time_ms();
        let last_commit_id = uuid::Uuid::now_v7().to_string();
        let new_record = SavedSessionRecord {
            format: RECORD_FORMAT.into(),
            conversation_id: new_id.to_owned(),
            revision: 1,
            last_commit_id,
            definition: existing.definition,
            context: existing.context,
            title: forked_title,
            updated_at_ms: now_ms,
            permission_mode,
            auto_compact: existing.auto_compact,
            compact_threshold: existing.compact_threshold,
            reasoning_effort: existing.reasoning_effort,
            model_override: existing.model_override,
            history: existing.history,
            usage: None,
        };
        new_record.validate(new_id)?;
        let serialized = serialize_record_columns(&new_record)?;
        upsert_session_and_entry_agent(&conn, &new_record, &serialized)?;

        {
            let mut stmt = conn.prepare(
                "SELECT record_id, seq, kind, summary_json, document_json
                 FROM history_records
                 WHERE session_id = ?1 AND agent_id = ?2
                 ORDER BY seq ASC",
            )?;
            let mut rows = stmt.query(params![source_id, &source_entry_agent_id])?;
            let mut insert_stmt = conn.prepare(
                "INSERT INTO history_records (
                    session_id, agent_id, record_id, seq, kind, summary_json, document_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            while let Some(row) = rows.next()? {
                let record_id: String = row.get(0)?;
                let seq: i64 = row.get(1)?;
                let kind: String = row.get(2)?;
                let summary_json: String = row.get(3)?;
                let document_json: String = row.get(4)?;
                if document_json.len() > MAX_HISTORY_BYTES {
                    return Err(StoreError::HistoryTooLarge {
                        limit: MAX_HISTORY_BYTES,
                    });
                }
                let mut doc: HistoryRecord = serde_json::from_str(&document_json)?;
                validate_history_record(&doc, source_id, &record_id)?;
                doc.conversation_id = new_id.to_owned();
                let new_document_json = serde_json::to_string(&doc)?;
                if new_document_json.len() > MAX_HISTORY_BYTES {
                    return Err(StoreError::HistoryTooLarge {
                        limit: MAX_HISTORY_BYTES,
                    });
                }
                insert_stmt.execute(params![
                    new_id,
                    new_id,
                    record_id,
                    seq,
                    kind,
                    summary_json,
                    new_document_json,
                ])?;
            }
        }

        conn.execute(
            "INSERT INTO artifacts (session_id, agent_id, artifact_id, content)
             SELECT ?1, ?1, artifact_id, content
             FROM artifacts
             WHERE session_id = ?2 AND agent_id = ?3",
            params![new_id, source_id, &source_entry_agent_id],
        )?;

        tx.commit()?;
        lock_guard.set_cleanup_path(None);

        read_session_record(&conn, new_id)?.ok_or_else(|| {
            StoreError::InvalidDatabase(format!("forked session {new_id} missing after commit"))
        })
    }
}

fn raw_session_id(row: &rusqlite::Row<'_>) -> Result<String, StoreError> {
    Ok(match row.get_ref(0)? {
        rusqlite::types::ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        rusqlite::types::ValueRef::Integer(n) => n.to_string(),
        rusqlite::types::ValueRef::Real(r) => r.to_string(),
        rusqlite::types::ValueRef::Blob(_) => "<blob>".to_owned(),
        rusqlite::types::ValueRef::Null => "<null>".to_owned(),
    })
}

fn escape_like_prefix(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}
