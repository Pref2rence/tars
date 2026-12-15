//! Hexagonal [`ArtifactArchiveReader`] and [`CompactionHistoryStore`] implementations for [`HistoryStore`].

use super::helpers::store_error_to_context;
use super::store::HistoryStore;
use causa::kernel::{BlockId, ContextBlock};
use std::ops::Range;
use tars_context::ports::{ArtifactArchiveReader, CompactionHistoryStore, ContextStoreError};
use tars_kernel::history::{HistoryRecord, HistoryRecordEntry};

impl ArtifactArchiveReader for HistoryStore {
    fn entries(&self) -> Vec<HistoryRecordEntry> {
        HistoryStore::entries(self)
    }

    fn has_record(&self, record_id: &str) -> bool {
        HistoryStore::has_record(self, record_id)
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

    fn read_spilled_artifact(
        &self,
        artifact_id: &str,
        range: Option<Range<u64>>,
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

    #[cfg(any(test, feature = "test-support"))]
    fn read_count(&self) -> usize {
        HistoryStore::read_count(self)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn artifact_read_count(&self) -> usize {
        HistoryStore::artifact_read_count(self)
    }
}

impl CompactionHistoryStore for HistoryStore {
    fn conversation_id(&self) -> &str {
        HistoryStore::conversation_id(self)
    }

    fn write_record(&self, record: &HistoryRecord) -> Result<(), ContextStoreError> {
        HistoryStore::write(self, record).map_err(store_error_to_context)
    }

    fn append_entry(&self, entry: HistoryRecordEntry) {
        HistoryStore::append(self, entry);
    }

    fn rollback_record(&self, record_id: &str) {
        HistoryStore::remove(self, record_id);
        HistoryStore::remove_entry(self, record_id);
    }

    fn persist_spilled_artifact(&self, data: &[u8]) -> Result<String, ContextStoreError> {
        HistoryStore::persist_spilled_artifact(self, data).map_err(store_error_to_context)
    }
}
