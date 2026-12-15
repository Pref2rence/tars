//! Domain rewrite commit orchestration and bounded in-session written-record cache.

use crate::ports::{CompactionHistoryStore, Rewrite, RewriteError};
use causa::kernel::{Context, ContextBlock};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tars_kernel::history::{HISTORY_FORMAT, HistoryRecord, HistoryRecordEntry, RangeReplacement};
use tars_kernel::ids::is_canonical_uuid;

/// Bound on the number of records written by this process cached in memory per session.
const MAX_CACHED_WRITTEN_RECORDS: usize = 64;

type WrittenRecordMap = (VecDeque<String>, HashMap<String, Arc<HistoryRecord>>);

/// Bounded FIFO cache of [`HistoryRecord`] documents committed during the active session.
pub(super) struct WrittenRecordCache {
    inner: Mutex<WrittenRecordMap>,
}

impl Default for WrittenRecordCache {
    fn default() -> Self {
        Self {
            inner: Mutex::new((VecDeque::new(), HashMap::new())),
        }
    }
}

impl WrittenRecordCache {
    pub(super) fn insert(&self, record: Arc<HistoryRecord>) {
        let mut guard = self
            .inner
            .lock()
            .expect("written records cache has no callbacks");
        let (order, records) = &mut *guard;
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

    pub(super) fn remove(&self, record_id: &str) {
        let mut guard = self
            .inner
            .lock()
            .expect("written records cache has no callbacks");
        guard.1.remove(record_id);
        guard.0.retain(|id| id != record_id);
    }

    pub(super) fn list(&self) -> Vec<Arc<HistoryRecord>> {
        self.inner
            .lock()
            .expect("written records cache has no callbacks")
            .1
            .values()
            .cloned()
            .collect()
    }

    pub(super) fn get(&self, record_id: &str) -> Option<Arc<HistoryRecord>> {
        self.inner
            .lock()
            .expect("written records cache has no callbacks")
            .1
            .get(record_id)
            .cloned()
    }
}

/// Shared domain commit path for every [`Context`] compaction rewrite.
///
/// Validates the rewrite ranges against `context`, persists the resulting
/// [`HistoryRecord`] via `store`, applies all replacements in one atomic
/// `context.edit()` … `commit()`, and appends the committed index entry. If the
/// `Context` edit is rejected, rolls back the persisted record so both
/// `context` and the store index remain unchanged.
pub fn commit_rewrite<S: CompactionHistoryStore + ?Sized>(
    store: &S,
    context: &mut Context,
    rewrite: Rewrite,
) -> Result<HistoryRecordEntry, RewriteError> {
    commit_rewrite_record(store, context, rewrite).map(|(_, entry)| entry)
}

pub(super) fn commit_rewrite_record<S: CompactionHistoryStore + ?Sized>(
    store: &S,
    context: &mut Context,
    rewrite: Rewrite,
) -> Result<(Arc<HistoryRecord>, HistoryRecordEntry), RewriteError> {
    if !is_canonical_uuid(&rewrite.record_id) {
        return Err(RewriteError::Rejected(format!(
            "record identity is not a canonical UUID: {}",
            rewrite.record_id
        )));
    }
    if store.has_record(&rewrite.record_id) {
        return Err(RewriteError::Rejected(format!(
            "record {} is already in the history index",
            rewrite.record_id
        )));
    }
    let record = Arc::new(build_history_record(
        store.conversation_id(),
        context.blocks(),
        &rewrite,
    )?);
    store.write_record(&record)?;
    let mut edit = context.edit();
    for replacement in rewrite.replacements {
        edit = edit.replace(replacement.range, replacement.with);
    }
    if let Err(failure) = edit.commit() {
        store.rollback_record(&record.record_id);
        return Err(RewriteError::Rejected(format!("{:?}", failure.reason)));
    }
    let entry = record.index_entry();
    store.append_entry(entry.clone());
    Ok((record, entry))
}

fn build_history_record(
    conversation_id: &str,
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
        conversation_id: conversation_id.to_owned(),
        record_id: rewrite.record_id.clone(),
        created_at_ms: super::now_ms(),
        trigger: rewrite.trigger,
        kind: rewrite.kind,
        estimate_before: rewrite.estimate_before,
        estimate_after: rewrite.estimate_after,
        replacements,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{ArtifactArchiveReader, ContextStoreError, PlannedReplacement};
    use causa::kernel::{BlockId, Role};
    use std::ops::Range;
    use tars_kernel::history::{HistoryTrigger, RewriteKind};

    #[derive(Default)]
    struct FakeStore {
        entries: Mutex<Vec<HistoryRecordEntry>>,
        written: Mutex<HashMap<String, HistoryRecord>>,
    }

    impl ArtifactArchiveReader for FakeStore {
        fn entries(&self) -> Vec<HistoryRecordEntry> {
            self.entries.lock().unwrap().clone()
        }
        fn has_record(&self, record_id: &str) -> bool {
            self.entries
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.record_id == record_id)
        }
        fn read_record(&self, record_id: &str) -> Result<HistoryRecord, ContextStoreError> {
            self.written
                .lock()
                .unwrap()
                .get(record_id)
                .cloned()
                .ok_or_else(|| ContextStoreError::NotFound(record_id.to_owned()))
        }
        fn read_original_block(
            &self,
            record_id: &str,
            _: BlockId,
        ) -> Result<ContextBlock, ContextStoreError> {
            Err(ContextStoreError::NotFound(record_id.to_owned()))
        }
        fn read_original_block_text(
            &self,
            record_id: &str,
            _: BlockId,
        ) -> Result<String, ContextStoreError> {
            Err(ContextStoreError::NotFound(record_id.to_owned()))
        }
        fn verify_artifact_reference(
            &self,
            record_id: &str,
            _: BlockId,
        ) -> Result<(), ContextStoreError> {
            Err(ContextStoreError::NotFound(record_id.to_owned()))
        }
        fn read_spilled_artifact(
            &self,
            artifact_id: &str,
            _: Option<Range<u64>>,
        ) -> Result<Vec<u8>, ContextStoreError> {
            Err(ContextStoreError::NotFound(artifact_id.to_owned()))
        }
        fn read_artifact_bytes(
            &self,
            _: &str,
            _: usize,
        ) -> Result<Option<Vec<u8>>, ContextStoreError> {
            Ok(None)
        }
        fn verify_spilled_artifact(&self, artifact_id: &str) -> Result<(), ContextStoreError> {
            Err(ContextStoreError::NotFound(artifact_id.to_owned()))
        }
    }

    impl CompactionHistoryStore for FakeStore {
        fn conversation_id(&self) -> &str {
            "conv-domain-test"
        }
        fn write_record(&self, record: &HistoryRecord) -> Result<(), ContextStoreError> {
            self.written
                .lock()
                .unwrap()
                .insert(record.record_id.clone(), record.clone());
            Ok(())
        }
        fn append_entry(&self, entry: HistoryRecordEntry) {
            self.entries.lock().unwrap().push(entry);
        }
        fn rollback_record(&self, record_id: &str) {
            self.written.lock().unwrap().remove(record_id);
            self.entries
                .lock()
                .unwrap()
                .retain(|e| e.record_id != record_id);
        }
        fn persist_spilled_artifact(&self, _: &[u8]) -> Result<String, ContextStoreError> {
            Ok(crate::compact::new_record_id())
        }
    }

    #[test]
    fn commit_rewrite_rolls_back_persisted_record_when_context_edit_is_rejected() {
        let store = FakeStore::default();
        let b0 = ContextBlock::text(BlockId::new(uuid::Uuid::now_v7()), Role::User, "first");
        let b1 = ContextBlock::text(BlockId::new(uuid::Uuid::now_v7()), Role::Assistant, "kept");
        let mut context = Context::from_blocks(vec![b0, b1.clone()]).unwrap();
        let record_id = crate::compact::new_record_id();
        // Reusing kept block `b1`'s BlockId with altered content is rejected by Causa's Context::edit.
        let bad_rewrite = Rewrite {
            record_id,
            trigger: HistoryTrigger::Manual,
            kind: RewriteKind::Summarize,
            estimate_before: 100,
            estimate_after: 50,
            replacements: vec![PlannedReplacement {
                range: 0..1,
                with: vec![ContextBlock::text(b1.id(), Role::User, "changed")],
            }],
        };
        let err = commit_rewrite(&store, &mut context, bad_rewrite).unwrap_err();
        assert!(matches!(err, RewriteError::Rejected(_)));
        assert!(store.written.lock().unwrap().is_empty());
        assert!(store.entries().is_empty());
        assert_eq!(context.blocks().len(), 2);
    }
}
