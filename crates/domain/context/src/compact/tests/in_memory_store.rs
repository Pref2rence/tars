//! Pure in-memory [`CompactionHistoryStore`] and [`ToolProgressPort`] test doubles for Ring 1 compaction unit tests.

use crate::compact::{block_to_text, new_record_id};
use crate::ports::{ArtifactArchiveReader, CompactionHistoryStore, ContextStoreError};
use causa::kernel::{BlockId, ContextBlock, InvocationId, ToolCallContext, ToolResultStatus};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use tars_kernel::history::{
    HISTORY_FORMAT, HistoryRecord, HistoryRecordEntry, MAX_ARTIFACT_BYTES, MAX_HISTORY_BYTES,
};
use tars_kernel::ids::{ARTIFACT_ID_PREFIX, is_canonical_uuid};
use tars_kernel::policy::PermissionDecision;
use tars_kernel::ports::{
    BlockingTaskError, BoxedBlockingJob, BoxedBlockingJoin, ToolProgressPort,
};

/// Pure in-memory repository implementing [`ArtifactArchiveReader`] and [`CompactionHistoryStore`]
/// without SQLite or filesystem I/O.
pub(super) struct InMemoryCompactionStore {
    conversation_id: String,
    entries: Mutex<Vec<HistoryRecordEntry>>,
    records: Mutex<HashMap<String, String>>,
    original_ids: Mutex<HashMap<String, HashSet<BlockId>>>,
    artifacts: Mutex<HashMap<String, Vec<u8>>>,
    read_count: AtomicUsize,
    artifact_read_count: AtomicUsize,
}

#[allow(dead_code)]
impl InMemoryCompactionStore {
    pub(super) fn new(
        _ignored_dir: &Path,
        conversation_id: &str,
        entries: Vec<HistoryRecordEntry>,
    ) -> Self {
        Self {
            conversation_id: conversation_id.to_owned(),
            entries: Mutex::new(entries),
            records: Mutex::new(HashMap::new()),
            original_ids: Mutex::new(HashMap::new()),
            artifacts: Mutex::new(HashMap::new()),
            read_count: AtomicUsize::new(0),
            artifact_read_count: AtomicUsize::new(0),
        }
    }

    pub(super) fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    pub(super) fn entries(&self) -> Vec<HistoryRecordEntry> {
        self.entries.lock().unwrap().clone()
    }

    pub(super) fn has_record(&self, record_id: &str) -> bool {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.record_id == record_id)
    }

    fn cache_original_ids(&self, record: &HistoryRecord) {
        let ids = record
            .replacements
            .iter()
            .flat_map(|r| &r.originals)
            .map(ContextBlock::id)
            .collect();
        self.original_ids
            .lock()
            .unwrap()
            .insert(record.record_id.clone(), ids);
    }

    pub(super) fn write(&self, document: &HistoryRecord) -> Result<(), ContextStoreError> {
        document
            .validate_fields(&self.conversation_id, &document.record_id)
            .map_err(ContextStoreError::InvalidHistory)?;
        let json = serde_json::to_string(document)
            .map_err(|e| ContextStoreError::InvalidHistory(e.to_string()))?;
        if json.len() > MAX_HISTORY_BYTES {
            return Err(ContextStoreError::TooLarge {
                limit: MAX_HISTORY_BYTES,
            });
        }
        let mut records = self.records.lock().unwrap();
        if records.contains_key(&document.record_id) {
            return Err(ContextStoreError::InvalidHistory(format!(
                "history record {} already exists",
                document.record_id
            )));
        }
        records.insert(document.record_id.clone(), json);
        drop(records);
        self.cache_original_ids(document);
        Ok(())
    }

    pub(super) fn append(&self, entry: HistoryRecordEntry) {
        self.entries.lock().unwrap().push(entry);
    }

    pub(super) fn read(&self, record_id: &str) -> Result<HistoryRecord, ContextStoreError> {
        if !is_canonical_uuid(record_id) {
            return Err(ContextStoreError::InvalidHistory(format!(
                "history record identity is not a canonical UUID: {record_id}"
            )));
        }
        let json = self
            .records
            .lock()
            .unwrap()
            .get(record_id)
            .cloned()
            .ok_or_else(|| {
                ContextStoreError::NotFound(format!("history record {record_id} does not exist"))
            })?;
        if json.len() > MAX_HISTORY_BYTES {
            return Err(ContextStoreError::TooLarge {
                limit: MAX_HISTORY_BYTES,
            });
        }
        #[derive(Deserialize)]
        struct FormatCheck {
            format: String,
        }
        let check: FormatCheck = serde_json::from_str(&json)
            .map_err(|e| ContextStoreError::InvalidHistory(e.to_string()))?;
        if check.format != HISTORY_FORMAT {
            return Err(ContextStoreError::InvalidHistory(format!(
                "unsupported history format: {}; expected {}",
                check.format, HISTORY_FORMAT
            )));
        }
        let document: HistoryRecord = serde_json::from_str(&json)
            .map_err(|e| ContextStoreError::InvalidHistory(e.to_string()))?;
        document
            .validate_fields(&self.conversation_id, record_id)
            .map_err(ContextStoreError::InvalidHistory)?;
        self.read_count.fetch_add(1, Ordering::SeqCst);
        Ok(document)
    }

    pub(super) fn remove(&self, record_id: &str) {
        self.original_ids.lock().unwrap().remove(record_id);
        self.records.lock().unwrap().remove(record_id);
    }

    pub(super) fn remove_entry(&self, record_id: &str) {
        self.original_ids.lock().unwrap().remove(record_id);
        self.entries
            .lock()
            .unwrap()
            .retain(|e| e.record_id != record_id);
    }

    pub(super) fn corrupt_record(&self, record_id: &str) {
        self.original_ids.lock().unwrap().remove(record_id);
        self.records
            .lock()
            .unwrap()
            .insert(record_id.to_owned(), "corrupted content".into());
    }

    pub(super) fn record_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.records.lock().unwrap().keys().cloned().collect();
        ids.sort();
        ids
    }

    pub(super) fn artifact_count(&self) -> usize {
        self.artifacts.lock().unwrap().len()
    }

    pub(super) fn read_count(&self) -> usize {
        self.read_count.load(Ordering::SeqCst)
    }

    pub(super) fn artifact_read_count(&self) -> usize {
        self.artifact_read_count.load(Ordering::SeqCst)
    }

    fn ensure_indexed_present(&self, record_id: &str) -> Result<(), ContextStoreError> {
        if !self.has_record(record_id) {
            return Err(ContextStoreError::InvalidHistory(format!(
                "record {record_id} is not in this session's history index"
            )));
        }
        if !self.records.lock().unwrap().contains_key(record_id) {
            return Err(ContextStoreError::NotFound(format!(
                "history record {record_id} does not exist"
            )));
        }
        Ok(())
    }

    pub(super) fn verify_artifact_reference(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<(), ContextStoreError> {
        self.ensure_indexed_present(record_id)?;
        let cached = self
            .original_ids
            .lock()
            .unwrap()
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
                    .flat_map(|r| &r.originals)
                    .any(|o| o.id() == block_id)
            }
        };
        if found {
            Ok(())
        } else {
            Err(ContextStoreError::InvalidHistory(format!(
                "block {} is not among the originals of history record {record_id}",
                block_id.0
            )))
        }
    }

    pub(super) fn read_original_block(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<ContextBlock, ContextStoreError> {
        self.ensure_indexed_present(record_id)?;
        let record = self.read(record_id)?;
        self.cache_original_ids(&record);
        record
            .replacements
            .into_iter()
            .flat_map(|r| r.originals)
            .find(|o| o.id() == block_id)
            .ok_or_else(|| {
                ContextStoreError::InvalidHistory(format!(
                    "block {} is not among the originals of history record {record_id}",
                    block_id.0
                ))
            })
    }

    pub(super) fn read_original_block_text(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<String, ContextStoreError> {
        self.read_original_block(record_id, block_id)
            .map(|b| block_to_text(&b))
    }

    pub(super) fn persist_spilled_artifact(
        &self,
        data: &[u8],
    ) -> Result<String, ContextStoreError> {
        if data.len() > MAX_ARTIFACT_BYTES {
            return Err(ContextStoreError::InvalidHistory(format!(
                "artifact exceeds the {MAX_ARTIFACT_BYTES}-byte limit"
            )));
        }
        let id = new_record_id();
        self.artifacts
            .lock()
            .unwrap()
            .insert(id.clone(), data.to_vec());
        Ok(id)
    }

    pub(super) fn read_spilled_artifact(
        &self,
        artifact_id: &str,
        range: Option<Range<u64>>,
    ) -> Result<Vec<u8>, ContextStoreError> {
        if !is_canonical_uuid(artifact_id) {
            return Err(ContextStoreError::InvalidHistory(format!(
                "artifact id is not a canonical UUID: {artifact_id}"
            )));
        }
        let bytes = self
            .artifacts
            .lock()
            .unwrap()
            .get(artifact_id)
            .cloned()
            .ok_or_else(|| {
                ContextStoreError::NotFound(format!("artifact {artifact_id} does not exist"))
            })?;
        let len = bytes.len() as u64;
        if len > MAX_ARTIFACT_BYTES as u64 {
            return Err(ContextStoreError::TooLarge {
                limit: MAX_ARTIFACT_BYTES,
            });
        }
        let out = match range {
            None => bytes,
            Some(r) => {
                if r.start > len || r.start > r.end {
                    return Err(ContextStoreError::InvalidHistory(format!(
                        "invalid byte range {}..{} for artifact length {len}",
                        r.start, r.end
                    )));
                }
                let end = r.end.min(len) as usize;
                bytes[r.start as usize..end].to_vec()
            }
        };
        self.artifact_read_count.fetch_add(1, Ordering::SeqCst);
        Ok(out)
    }

    pub(super) fn read_artifact_bytes(
        &self,
        artifact_id: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, ContextStoreError> {
        let id = artifact_id
            .strip_prefix(ARTIFACT_ID_PREFIX)
            .unwrap_or(artifact_id);
        if !is_canonical_uuid(id) {
            return Err(ContextStoreError::InvalidHistory(format!(
                "artifact id is not a canonical UUID: {artifact_id}"
            )));
        }
        let Some(bytes) = self.artifacts.lock().unwrap().get(id).cloned() else {
            return Ok(None);
        };
        if bytes.len() > max_bytes {
            return Err(ContextStoreError::TooLarge { limit: max_bytes });
        }
        self.artifact_read_count.fetch_add(1, Ordering::SeqCst);
        Ok(Some(bytes))
    }

    pub(super) fn verify_spilled_artifact(
        &self,
        artifact_id: &str,
    ) -> Result<(), ContextStoreError> {
        let id = artifact_id
            .strip_prefix(ARTIFACT_ID_PREFIX)
            .unwrap_or(artifact_id);
        if !is_canonical_uuid(id) {
            return Err(ContextStoreError::InvalidHistory(format!(
                "artifact id is not a canonical UUID: {artifact_id}"
            )));
        }
        let Some(len) = self.artifacts.lock().unwrap().get(id).map(Vec::len) else {
            return Err(ContextStoreError::NotFound(format!(
                "artifact {id} does not exist"
            )));
        };
        if len > MAX_ARTIFACT_BYTES {
            return Err(ContextStoreError::TooLarge {
                limit: MAX_ARTIFACT_BYTES,
            });
        }
        Ok(())
    }
}

impl ArtifactArchiveReader for InMemoryCompactionStore {
    fn entries(&self) -> Vec<HistoryRecordEntry> {
        InMemoryCompactionStore::entries(self)
    }

    fn has_record(&self, record_id: &str) -> bool {
        InMemoryCompactionStore::has_record(self, record_id)
    }

    fn read_record(&self, record_id: &str) -> Result<HistoryRecord, ContextStoreError> {
        InMemoryCompactionStore::read(self, record_id)
    }

    fn read_original_block(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<ContextBlock, ContextStoreError> {
        InMemoryCompactionStore::read_original_block(self, record_id, block_id)
    }

    fn read_original_block_text(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<String, ContextStoreError> {
        InMemoryCompactionStore::read_original_block_text(self, record_id, block_id)
    }

    fn verify_artifact_reference(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<(), ContextStoreError> {
        InMemoryCompactionStore::verify_artifact_reference(self, record_id, block_id)
    }

    fn read_spilled_artifact(
        &self,
        artifact_id: &str,
        range: Option<Range<u64>>,
    ) -> Result<Vec<u8>, ContextStoreError> {
        InMemoryCompactionStore::read_spilled_artifact(self, artifact_id, range)
    }

    fn read_artifact_bytes(
        &self,
        artifact_id: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, ContextStoreError> {
        InMemoryCompactionStore::read_artifact_bytes(self, artifact_id, max_bytes)
    }

    fn verify_spilled_artifact(&self, artifact_id: &str) -> Result<(), ContextStoreError> {
        InMemoryCompactionStore::verify_spilled_artifact(self, artifact_id)
    }

    fn read_count(&self) -> usize {
        InMemoryCompactionStore::read_count(self)
    }

    fn artifact_read_count(&self) -> usize {
        InMemoryCompactionStore::artifact_read_count(self)
    }
}

impl CompactionHistoryStore for InMemoryCompactionStore {
    fn conversation_id(&self) -> &str {
        InMemoryCompactionStore::conversation_id(self)
    }

    fn write_record(&self, record: &HistoryRecord) -> Result<(), ContextStoreError> {
        InMemoryCompactionStore::write(self, record)
    }

    fn append_entry(&self, entry: HistoryRecordEntry) {
        InMemoryCompactionStore::append(self, entry);
    }

    fn rollback_record(&self, record_id: &str) {
        InMemoryCompactionStore::remove(self, record_id);
        InMemoryCompactionStore::remove_entry(self, record_id);
    }

    fn persist_spilled_artifact(&self, data: &[u8]) -> Result<String, ContextStoreError> {
        InMemoryCompactionStore::persist_spilled_artifact(self, data)
    }
}

/// Lightweight [`ToolProgressPort`] tracking blocking tasks for `RecallTool` domain tests.
#[derive(Clone, Default)]
pub(super) struct TestProgressPort {
    jobs: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl TestProgressPort {
    pub(super) async fn drain(&self) {
        let handles: Vec<_> = std::mem::take(&mut *self.jobs.lock().unwrap());
        for handle in handles {
            let _ = handle.await;
        }
    }
}

impl ToolProgressPort for TestProgressPort {
    fn waiting(&self, _call: &ToolCallContext) {}

    fn running(&self, _call: &ToolCallContext) {}

    fn returned(&self, _call: &ToolCallContext, _status: ToolResultStatus) {}

    fn record_permission_decision(
        &self,
        _call: &ToolCallContext,
        _invocation: &InvocationId,
        _decision: PermissionDecision,
    ) {
    }

    fn spawn_blocking_erased(&self, operation: BoxedBlockingJob) -> BoxedBlockingJoin {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let join = tokio::task::spawn_blocking(move || {
            operation();
            let _ = done_tx.send(());
        });
        self.jobs.lock().unwrap().push(join);
        Box::pin(async move { done_rx.await.map_err(|_| BlockingTaskError) })
    }
}

/// Deterministic blocking gate for pausing `RecallTool` search workers mid-flight.
pub(super) struct TestGate {
    before_return: bool,
    pub(super) reached: tokio::sync::Notify,
    released: Mutex<bool>,
    changed: Condvar,
}

impl TestGate {
    pub(super) fn new(before_return: bool) -> Arc<Self> {
        Arc::new(Self {
            before_return,
            reached: tokio::sync::Notify::new(),
            released: Mutex::new(false),
            changed: Condvar::new(),
        })
    }

    pub(super) fn pause(&self, before_return: bool) {
        if self.before_return != before_return {
            return;
        }
        self.reached.notify_one();
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.changed.wait(released).unwrap();
        }
    }

    pub(super) fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

pub(super) struct ReleaseGate(pub(super) Arc<TestGate>);

impl Drop for ReleaseGate {
    fn drop(&mut self) {
        self.0.release();
    }
}
