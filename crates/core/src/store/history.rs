//! SQLite-backed compaction history rewrite records, spilled artifacts, and index store.
//!
//! Each compaction or micro-compaction replaces material in the current
//! Context and stores its replaced original blocks as one rewrite record in
//! SQLite `history_records` inside `<store_root>/tars.db`, keyed by
//! `(session_id, agent_id, record_id)`. Spilled tool outputs live in
//! `artifacts` inside the same database. The session record carries the
//! authoritative `history` index so uncommitted rows never become visible.

mod artifacts;
mod cleanup;

pub(crate) use cleanup::{
    cleanup_artifacts, cleanup_artifacts_for_agent, cleanup_records, cleanup_records_for_agent,
};
pub use tars_kernel::history::{
    HISTORY_FORMAT, HistoryRecord, HistoryRecordEntry, MAX_ARTIFACT_BYTES, MAX_HISTORY_BYTES,
    RangeReplacement,
};
pub use tars_kernel::ids::{
    ARTIFACT_ID_PREFIX, is_canonical_uuid, parse_artifact_id, parse_spilled_artifact_id,
};

use super::{StoreError, schema};
use causa::kernel::{BlockId, Context, ContextBlock};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tars_context::compact::block_to_text;
use tars_context::ports::{ContextStoreError, HistoryArchiveRepository, Rewrite, RewriteError};
use tars_kernel::history::validate_history_index;

/// Current wall-clock time in Unix milliseconds.
pub(crate) fn now_ms() -> u64 {
    tars_kernel::time::current_time_ms()
}

/// Generate a fresh canonical UUIDv7 history rewrite identifier.
pub(crate) fn new_record_id() -> String {
    uuid::Uuid::now_v7().hyphenated().to_string()
}

/// Validate one [`HistoryRecord`] and lift pure invariant failures into [`StoreError::InvalidHistory`].
pub(crate) fn validate_history_record(
    record: &HistoryRecord,
    conversation_id: &str,
    record_id: &str,
) -> Result<(), StoreError> {
    record
        .validate_fields(conversation_id, record_id)
        .map_err(StoreError::InvalidHistory)
}

/// Validate an index entry slice read from a session record.
pub(crate) fn validate_index(entries: &[HistoryRecordEntry]) -> Result<(), StoreError> {
    validate_history_index(entries).map_err(StoreError::InvalidHistory)
}

/// Lift a [`StoreError`] into the hexagonal [`ContextStoreError`] boundary.
pub(crate) fn store_error_to_context(err: StoreError) -> ContextStoreError {
    match err {
        StoreError::Io(io_err) => {
            if io_err.kind() == io::ErrorKind::NotFound {
                ContextStoreError::NotFound(io_err.to_string())
            } else {
                ContextStoreError::Io(io_err.kind().to_string())
            }
        }
        StoreError::InvalidHistory(msg) => ContextStoreError::InvalidHistory(msg),
        StoreError::HistoryTooLarge { limit } => ContextStoreError::TooLarge { limit },
        other => ContextStoreError::Other(other.to_string()),
    }
}

/// Convert a [`ContextStoreError`] back into [`StoreError`] at the application/store boundary.
pub(crate) fn context_error_to_store(err: ContextStoreError) -> StoreError {
    match err {
        ContextStoreError::NotFound(msg) => not_found_error(msg),
        ContextStoreError::Io(msg) => StoreError::Io(Arc::new(io::Error::other(msg))),
        ContextStoreError::InvalidHistory(msg) => StoreError::InvalidHistory(msg),
        ContextStoreError::TooLarge { limit } => StoreError::HistoryTooLarge { limit },
        ContextStoreError::Other(msg) => StoreError::InvalidHistory(msg),
    }
}

/// Bound on the number of records whose original block ID sets are cached.
///
/// Each entry holds only the 16-byte IDs of one record's originals; records
/// never change after they are written, so an entry stays valid until the
/// record is removed.
const MAX_CACHED_ORIGINAL_IDS: usize = 512;

/// Bound on the number of records written by this process cached in memory per session.
///
/// Limits heap memory for sessions that perform many rewrites.
const MAX_CACHED_WRITTEN_RECORDS: usize = 64;

type WrittenRecordCache = (VecDeque<String>, HashMap<String, Arc<HistoryRecord>>);

/// SQLite-backed history rewrite records, spilled artifacts, and index for one conversation.
pub(crate) struct HistoryStore {
    db_path: PathBuf,
    conversation_id: String,
    agent_id: String,
    entries: Mutex<Vec<HistoryRecordEntry>>,
    original_ids: Mutex<HashMap<String, HashSet<BlockId>>>,
    written_records: Mutex<WrittenRecordCache>,
    #[cfg(test)]
    allow_stub_parent: bool,
    #[cfg(test)]
    read_count: AtomicUsize,
    #[cfg(test)]
    artifact_read_count: AtomicUsize,
}

impl HistoryStore {
    /// Bind one conversation's SQLite history and artifact store to its restored index
    /// for standalone unit tests (automatically seeds a stub parent row on write).
    #[cfg(test)]
    pub(crate) fn new(
        store_root: &Path,
        conversation_id: &str,
        entries: Vec<HistoryRecordEntry>,
    ) -> Self {
        Self::with_mode(store_root, conversation_id, conversation_id, entries, true)
    }

    /// Bind one conversation's SQLite history and artifact store with strict FK enforcement.
    #[allow(dead_code)]
    pub(crate) fn new_strict(
        store_root: &Path,
        conversation_id: &str,
        entries: Vec<HistoryRecordEntry>,
    ) -> Self {
        Self::new_strict_for_agent(store_root, conversation_id, conversation_id, entries)
    }

    /// Bind a specific agent's SQLite history and artifact store with strict FK enforcement.
    pub(crate) fn new_strict_for_agent(
        store_root: &Path,
        conversation_id: &str,
        agent_id: &str,
        entries: Vec<HistoryRecordEntry>,
    ) -> Self {
        Self::with_mode(store_root, conversation_id, agent_id, entries, false)
    }

    /// Bind a read-only view of one agent's SQLite `history_records` table.
    ///
    /// Reading via [`Self::read`] only opens a read-only WAL connection and never
    /// creates or mutates any files.
    pub(crate) fn open_read_only_for_agent(
        store_root: &Path,
        session_id: &str,
        agent_id: &str,
    ) -> Self {
        Self::new_strict_for_agent(store_root, session_id, agent_id, Vec::new())
    }

    fn with_mode(
        store_root: &Path,
        conversation_id: &str,
        agent_id: &str,
        entries: Vec<HistoryRecordEntry>,
        #[allow(unused_variables)] allow_stub_parent: bool,
    ) -> Self {
        Self {
            db_path: store_root.join("tars.db"),
            conversation_id: conversation_id.to_owned(),
            agent_id: agent_id.to_owned(),
            entries: Mutex::new(entries),
            original_ids: Mutex::new(HashMap::new()),
            written_records: Mutex::new((VecDeque::new(), HashMap::new())),
            #[cfg(test)]
            allow_stub_parent,
            #[cfg(test)]
            read_count: AtomicUsize::new(0),
            #[cfg(test)]
            artifact_read_count: AtomicUsize::new(0),
        }
    }

    /// Copy of the current index, in creation order.
    pub(crate) fn entries(&self) -> Vec<HistoryRecordEntry> {
        self.entries
            .lock()
            .expect("history index has no callbacks")
            .clone()
    }

    /// Whether this session's history index contains the given record ID.
    pub(crate) fn has_record(&self, record_id: &str) -> bool {
        self.entries
            .lock()
            .expect("history index has no callbacks")
            .iter()
            .any(|entry| entry.record_id == record_id)
    }

    fn cache_original_ids(&self, record: &HistoryRecord) {
        let ids = record
            .replacements
            .iter()
            .flat_map(|replacement| &replacement.originals)
            .map(ContextBlock::id)
            .collect();
        let mut cache = self.original_ids.lock().expect("cache has no callbacks");
        if cache.len() >= MAX_CACHED_ORIGINAL_IDS
            && !cache.contains_key(&record.record_id)
            && let Some(evicted) = cache.keys().next().cloned()
        {
            cache.remove(&evicted);
        }
        cache.insert(record.record_id.clone(), ids);
    }

    fn uncache(&self, record_id: &str) {
        self.original_ids
            .lock()
            .expect("cache has no callbacks")
            .remove(record_id);
    }

    fn cache_written_record(&self, record: Arc<HistoryRecord>) {
        let mut written = self
            .written_records
            .lock()
            .expect("written records cache has no callbacks");
        let (order, records) = &mut *written;
        if !records.contains_key(&record.record_id) {
            while records.len() >= MAX_CACHED_WRITTEN_RECORDS {
                if let Some(evicted) = order.pop_front() {
                    records.remove(&evicted);
                } else {
                    break;
                }
            }
            order.push_back(record.record_id.clone());
        }
        records.insert(record.record_id.clone(), record);
    }

    /// Return all rewrite records written by this process for this session.
    pub(crate) fn written_records(&self) -> Vec<Arc<HistoryRecord>> {
        self.written_records
            .lock()
            .expect("written records cache has no callbacks")
            .1
            .values()
            .cloned()
            .collect()
    }

    /// Return a rewrite record written by this process for this session by its ID, if cached.
    pub(crate) fn get_written_record(&self, record_id: &str) -> Option<Arc<HistoryRecord>> {
        self.written_records
            .lock()
            .expect("written records cache has no callbacks")
            .1
            .get(record_id)
            .cloned()
    }

    /// Check that an indexed record row still exists before trusting it.
    fn indexed_record_file(&self, record_id: &str) -> Result<(), StoreError> {
        if !self.has_record(record_id) {
            return Err(StoreError::InvalidHistory(format!(
                "record {record_id} is not in this session's history index"
            )));
        }
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Err(not_found_error(format!(
                "history record {record_id} does not exist"
            )));
        };
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM history_records
                 WHERE session_id = ?1 AND agent_id = ?2 AND record_id = ?3",
                params![self.conversation_id, self.agent_id, record_id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(not_found_error(format!(
                "history record {record_id} does not exist"
            )));
        }
        Ok(())
    }

    /// Verify that an indexed record file exists and has `block_id` among its
    /// originals. The original IDs are cached, so an unchanged reference costs
    /// one metadata call per save instead of a full record read.
    pub(crate) fn verify_artifact_reference(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<(), StoreError> {
        self.indexed_record_file(record_id)?;
        let cached = self
            .original_ids
            .lock()
            .expect("cache has no callbacks")
            .get(record_id)
            .map(|ids| ids.contains(&block_id));
        let found = match cached {
            Some(found) => found,
            None => {
                let record = self.read(record_id)?;
                self.cache_original_ids(&record);
                record
                    .replacements
                    .iter()
                    .flat_map(|replacement| &replacement.originals)
                    .any(|original| original.id() == block_id)
            }
        };
        if found {
            Ok(())
        } else {
            Err(missing_block(record_id, block_id))
        }
    }

    /// Read one original block of an indexed record. The record file is read
    /// on every call.
    pub(crate) fn read_original_block(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<ContextBlock, StoreError> {
        self.indexed_record_file(record_id)?;
        let record = self.read(record_id)?;
        self.cache_original_ids(&record);
        record
            .replacements
            .into_iter()
            .flat_map(|replacement| replacement.originals)
            .find(|original| original.id() == block_id)
            .ok_or_else(|| missing_block(record_id, block_id))
    }

    /// Read the deterministic plain text of one original block of an indexed record.
    pub(crate) fn read_original_block_text(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<String, StoreError> {
        self.read_original_block(record_id, block_id)
            .map(|block| block_to_text(&block))
    }

    /// Number of record files read through this store.
    #[cfg(test)]
    pub(crate) fn read_count(&self) -> usize {
        self.read_count.load(Ordering::SeqCst)
    }

    /// Number of spilled artifact files read through this store.
    #[cfg(test)]
    pub(crate) fn artifact_read_count(&self) -> usize {
        self.artifact_read_count.load(Ordering::SeqCst)
    }

    /// Write one rewrite record document into SQLite `history_records`.
    ///
    /// The caller must write this before it edits the Context. A record that
    /// already exists is never overwritten: a repeated write is an error.
    pub(crate) fn write(&self, document: &HistoryRecord) -> Result<(), StoreError> {
        validate_history_record(document, &self.conversation_id, &document.record_id)?;
        let document_json = serde_json::to_string(document)?;
        if document_json.len() > MAX_HISTORY_BYTES {
            return Err(StoreError::HistoryTooLarge {
                limit: MAX_HISTORY_BYTES,
            });
        }
        let summary_json = serde_json::to_string(&document.index_entry())?;
        let conn = schema::open_read_write(&self.db_path)?;
        let tx = schema::ImmediateTx::begin(&conn)?;
        #[cfg(test)]
        if self.allow_stub_parent {
            ensure_stub_parent(&conn, &self.conversation_id, &self.agent_id)?;
        }
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM history_records
                 WHERE session_id = ?1 AND agent_id = ?2 AND record_id = ?3",
                params![self.conversation_id, self.agent_id, document.record_id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Err(StoreError::InvalidHistory(format!(
                "history record {} already exists",
                document.record_id
            )));
        }
        let seq: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), -1) + 1 FROM history_records
             WHERE session_id = ?1 AND agent_id = ?2",
            params![self.conversation_id, self.agent_id],
            |row| row.get(0),
        )?;
        let result = conn.execute(
            "INSERT INTO history_records (
                session_id, agent_id, record_id, seq, kind, summary_json, document_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                self.conversation_id,
                self.agent_id,
                document.record_id,
                seq,
                document.kind.name(),
                summary_json,
                document_json,
            ],
        );
        if let Err(err) = result {
            if is_primary_key_violation(&err) {
                return Err(StoreError::InvalidHistory(format!(
                    "history record {} already exists",
                    document.record_id
                )));
            }
            return Err(err.into());
        }
        tx.commit()?;
        Ok(())
    }

    /// Shared commit path for every Context rewrite.
    ///
    /// Builds the record from the current Context, writes and fsyncs it,
    /// applies all replacements in one `context.edit()` … `commit()`, and only
    /// then appends the index entry. A refused edit removes the written file
    /// and leaves the Context and the index unchanged.
    pub(crate) fn commit_rewrite(
        &self,
        context: &mut Context,
        rewrite: Rewrite,
    ) -> Result<HistoryRecordEntry, RewriteError> {
        if !is_canonical_uuid(&rewrite.record_id) {
            return Err(RewriteError::Rejected(format!(
                "record identity is not a canonical UUID: {}",
                rewrite.record_id
            )));
        }
        if self.has_record(&rewrite.record_id) {
            return Err(RewriteError::Rejected(format!(
                "record {} is already in the history index",
                rewrite.record_id
            )));
        }
        let record = Arc::new(self.record_for(context.blocks(), &rewrite)?);
        self.write(&record).map_err(store_error_to_context)?;
        let mut edit = context.edit();
        for replacement in rewrite.replacements {
            edit = edit.replace(replacement.range, replacement.with);
        }
        if let Err(failure) = edit.commit() {
            self.remove(&record.record_id);
            return Err(RewriteError::Rejected(format!("{:?}", failure.reason)));
        }
        self.cache_original_ids(&record);
        self.cache_written_record(record.clone());
        let entry = record.index_entry();
        self.append(entry.clone());
        Ok(entry)
    }

    fn record_for(
        &self,
        blocks: &[ContextBlock],
        rewrite: &Rewrite,
    ) -> Result<HistoryRecord, RewriteError> {
        if rewrite.replacements.is_empty() {
            return Err(RewriteError::Rejected(
                "a rewrite replaces at least one range".into(),
            ));
        }
        let mut replacements = Vec::with_capacity(rewrite.replacements.len());
        let mut previous_end = 0;
        for (index, planned) in rewrite.replacements.iter().enumerate() {
            let range = planned.range.clone();
            if range.start > range.end
                || range.start < previous_end
                || (index > 0 && range.start == range.end && range.start == previous_end)
                || range.end > blocks.len()
            {
                return Err(RewriteError::Rejected(format!(
                    "range {}..{} is inverted, out of order or past the end of {} blocks",
                    range.start,
                    range.end,
                    blocks.len()
                )));
            }
            if planned.with.is_empty() {
                return Err(RewriteError::Rejected(format!(
                    "range {}..{} inserts no blocks",
                    range.start, range.end
                )));
            }
            previous_end = range.end;
            replacements.push(RangeReplacement {
                originals: blocks[range.clone()].to_vec(),
                inserted_ids: planned.with.iter().map(ContextBlock::id).collect(),
                range,
            });
        }
        Ok(HistoryRecord {
            format: HISTORY_FORMAT.to_owned(),
            conversation_id: self.conversation_id.clone(),
            record_id: rewrite.record_id.clone(),
            created_at_ms: now_ms(),
            trigger: rewrite.trigger,
            kind: rewrite.kind,
            estimate_before: rewrite.estimate_before,
            estimate_after: rewrite.estimate_after,
            replacements,
        })
    }

    /// Append one index entry after its document and Context edit are in place.
    pub(crate) fn append(&self, entry: HistoryRecordEntry) {
        self.entries
            .lock()
            .expect("history index has no callbacks")
            .push(entry);
    }

    /// Read one rewrite record document from SQLite `history_records`.
    pub(crate) fn read(&self, record_id: &str) -> Result<HistoryRecord, StoreError> {
        canonical_record_id(record_id)?;
        let Some(conn) = schema::open_read_only(&self.db_path)? else {
            return Err(not_found_error(format!(
                "history record {record_id} does not exist"
            )));
        };
        let row: Option<(i64, String)> = conn
            .query_row(
                "SELECT length(CAST(document_json AS BLOB)), document_json
                 FROM history_records
                 WHERE session_id = ?1 AND agent_id = ?2 AND record_id = ?3",
                params![self.conversation_id, self.agent_id, record_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((len_i64, document_json)) = row else {
            return Err(not_found_error(format!(
                "history record {record_id} does not exist"
            )));
        };
        let length = u64::try_from(len_i64)
            .map_err(|_| StoreError::InvalidDatabase("negative history record length".into()))?;
        if length > MAX_HISTORY_BYTES as u64 {
            return Err(StoreError::HistoryTooLarge {
                limit: MAX_HISTORY_BYTES,
            });
        }

        #[derive(Deserialize)]
        struct FormatCheck {
            format: String,
        }
        let check: FormatCheck = serde_json::from_str(&document_json)?;
        if check.format != HISTORY_FORMAT {
            return Err(StoreError::InvalidHistory(format!(
                "unsupported history format: {}; expected {}. Older history records cannot be read; export materials with `tars session export-materials` to preserve conversation materials.",
                check.format, HISTORY_FORMAT
            )));
        }

        let document: HistoryRecord = serde_json::from_str(&document_json)?;
        validate_history_record(&document, &self.conversation_id, record_id)?;
        #[cfg(test)]
        self.read_count.fetch_add(1, Ordering::SeqCst);
        Ok(document)
    }

    /// Drop one index entry after its Context edit turned out not to happen.
    pub(crate) fn remove_entry(&self, record_id: &str) {
        self.uncache(record_id);
        let mut written = self
            .written_records
            .lock()
            .expect("written records cache has no callbacks");
        written.1.remove(record_id);
        written.0.retain(|id| id != record_id);
        drop(written);
        self.entries
            .lock()
            .expect("history index has no callbacks")
            .retain(|entry| entry.record_id != record_id);
    }

    /// Delete one record row from SQLite `history_records`, ignoring absence.
    pub(crate) fn remove(&self, record_id: &str) {
        self.uncache(record_id);
        let mut written = self
            .written_records
            .lock()
            .expect("written records cache has no callbacks");
        written.1.remove(record_id);
        written.0.retain(|id| id != record_id);
        drop(written);
        if self.db_path.exists()
            && let Ok(conn) = schema::open_read_write(&self.db_path)
            && let Ok(tx) = schema::ImmediateTx::begin(&conn)
        {
            let _ = conn.execute(
                "DELETE FROM history_records
                 WHERE session_id = ?1 AND agent_id = ?2 AND record_id = ?3",
                params![self.conversation_id, self.agent_id, record_id],
            );
            let _ = tx.commit();
        }
    }
}

impl HistoryArchiveRepository for HistoryStore {
    fn entries(&self) -> Vec<HistoryRecordEntry> {
        HistoryStore::entries(self)
    }

    fn has_record(&self, record_id: &str) -> bool {
        HistoryStore::has_record(self, record_id)
    }

    fn written_records(&self) -> Vec<Arc<HistoryRecord>> {
        HistoryStore::written_records(self)
    }

    fn get_written_record(&self, record_id: &str) -> Option<Arc<HistoryRecord>> {
        HistoryStore::get_written_record(self, record_id)
    }

    fn read_record(&self, record_id: &str) -> Result<HistoryRecord, ContextStoreError> {
        HistoryStore::read(self, record_id).map_err(store_error_to_context)
    }

    fn read_original_block(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<ContextBlock, ContextStoreError> {
        HistoryStore::read_original_block(self, record_id, block_id).map_err(store_error_to_context)
    }

    fn read_original_block_text(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<String, ContextStoreError> {
        HistoryStore::read_original_block_text(self, record_id, block_id)
            .map_err(store_error_to_context)
    }

    fn verify_artifact_reference(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<(), ContextStoreError> {
        HistoryStore::verify_artifact_reference(self, record_id, block_id)
            .map_err(store_error_to_context)
    }

    fn persist_spilled_artifact(&self, data: &[u8]) -> Result<String, ContextStoreError> {
        HistoryStore::persist_spilled_artifact(self, data).map_err(store_error_to_context)
    }

    fn read_spilled_artifact(
        &self,
        artifact_id: &str,
        range: Option<std::ops::Range<u64>>,
    ) -> Result<Vec<u8>, ContextStoreError> {
        HistoryStore::read_spilled_artifact(self, artifact_id, range)
            .map_err(store_error_to_context)
    }

    fn read_artifact_bytes(
        &self,
        artifact_id: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, ContextStoreError> {
        HistoryStore::read_artifact_bytes(self, artifact_id, max_bytes)
            .map_err(store_error_to_context)
    }

    fn verify_spilled_artifact(&self, artifact_id: &str) -> Result<(), ContextStoreError> {
        HistoryStore::verify_spilled_artifact(self, artifact_id).map_err(store_error_to_context)
    }

    fn commit_rewrite(
        &self,
        context: &mut Context,
        rewrite: Rewrite,
    ) -> Result<HistoryRecordEntry, RewriteError> {
        HistoryStore::commit_rewrite(self, context, rewrite)
    }

    fn rollback_record(&self, record_id: &str) {
        HistoryStore::remove(self, record_id);
        HistoryStore::remove_entry(self, record_id);
    }

    #[cfg(test)]
    fn read_count(&self) -> usize {
        HistoryStore::read_count(self)
    }

    #[cfg(test)]
    fn artifact_read_count(&self) -> usize {
        HistoryStore::artifact_read_count(self)
    }
}

pub(super) fn not_found_error(message: String) -> StoreError {
    StoreError::Io(Arc::new(io::Error::new(io::ErrorKind::NotFound, message)))
}

pub(super) fn is_primary_key_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(sqlite_err, _)
            if matches!(
                sqlite_err.extended_code,
                rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY | rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
            )
    )
}

#[cfg(test)]
pub(super) fn ensure_stub_parent(
    conn: &rusqlite::Connection,
    session_id: &str,
    agent_id: &str,
) -> Result<(), StoreError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM agents WHERE session_id = ?1 AND agent_id = ?2",
            params![session_id, agent_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        conn.execute(
            "INSERT OR IGNORE INTO sessions (
                session_id, revision, last_commit_id, policy_json, entry_agent_id,
                created_at_ms, updated_at_ms
             ) VALUES (?1, 0, ?2, '{\"format\":\"tars-session-v2.4\"}', ?3, 0, 0)",
            params![session_id, session_id, agent_id],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO agents (
                session_id, agent_id, name, preset_name, interaction,
                definition_json, material_revision, context_json, history_index_json,
                created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, 'test-stub', NULL, 'reusable', '{}', 0, '{\"blocks\":[]}', '[]', 0, 0)",
            params![session_id, agent_id],
        )?;
    }
    Ok(())
}

fn missing_block(record_id: &str, block_id: BlockId) -> StoreError {
    StoreError::InvalidHistory(format!(
        "block {} is not among the originals of history record {record_id}",
        block_id.0
    ))
}

pub(super) fn canonical_record_id(record_id: &str) -> Result<(), StoreError> {
    if is_canonical_uuid(record_id) {
        Ok(())
    } else {
        Err(StoreError::InvalidHistory(format!(
            "history record identity is not a canonical UUID: {record_id}"
        )))
    }
}
