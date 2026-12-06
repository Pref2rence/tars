//! Hexagonal [`HistoryArchiveRepository`] port implementation for [`HistoryStore`].

use super::helpers::store_error_to_context;
use super::store::HistoryStore;
use causa::kernel::{BlockId, Context, ContextBlock};
use std::ops::Range;
use std::sync::Arc;
use tars_context::ports::{ContextStoreError, HistoryArchiveRepository, Rewrite, RewriteError};
use tars_kernel::history::{HistoryRecord, HistoryRecordEntry};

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

    #[cfg(any(test, feature = "test-support"))]
    fn read_count(&self) -> usize {
        HistoryStore::read_count(self)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn artifact_read_count(&self) -> usize {
        HistoryStore::artifact_read_count(self)
    }
}
