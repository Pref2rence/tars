//! Hexagonal port traits and error contracts enabling dependency inversion out of `tars-context`.

use causa::kernel::{BlockId, Context, ContextBlock};
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use tars_kernel::history::{HistoryRecord, HistoryRecordEntry, HistoryTrigger, RewriteKind};

/// Domain-level storage error returned by [`HistoryArchiveRepository`] and [`MediaBlobRepository`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ContextStoreError {
    /// Requested history record or artifact does not exist.
    #[error("session store I/O failed: {0}")]
    NotFound(String),
    /// Underlying filesystem or database I/O failure.
    #[error("storage I/O failure: {0}")]
    Io(String),
    /// Invalid or corrupt history/artifact record invariant.
    #[error("invalid history record: {0}")]
    InvalidHistory(String),
    /// A history record or spilled artifact exceeds the configured byte limit.
    #[error("history record exceeds the {limit}-byte resource limit")]
    TooLarge {
        /// Configured byte limit.
        limit: usize,
    },
    /// Other repository error.
    #[error("{0}")]
    Other(String),
}

impl ContextStoreError {
    /// Construct an [`Self::Io`] error from any displayable failure.
    pub fn io(err: impl fmt::Display) -> Self {
        Self::Io(err.to_string())
    }

    /// Construct an [`Self::InvalidHistory`] error from a diagnostic string.
    pub fn invalid_history(msg: impl Into<String>) -> Self {
        Self::InvalidHistory(msg.into())
    }
}

/// One replacement range inside a [`Rewrite`]: original slice bounds and replacement blocks.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedReplacement {
    /// Slice range within the current Context blocks to replace.
    pub range: Range<usize>,
    /// Replacement blocks inserted at `range` (must be non-empty).
    pub with: Vec<ContextBlock>,
}

/// A planned Context rewrite: the record id to write and the replacements to apply.
#[derive(Clone, Debug)]
pub struct Rewrite {
    /// Canonical UUID of this rewrite record.
    pub record_id: String,
    /// What asked for this rewrite.
    pub trigger: HistoryTrigger,
    /// What kind of rewrite this is.
    pub kind: RewriteKind,
    /// Estimated request size before the replacement.
    pub estimate_before: u64,
    /// Estimated request size after the replacement.
    pub estimate_after: u64,
    /// Ranges to replace, ascending and non-overlapping, each with a non-empty insertion.
    pub replacements: Vec<PlannedReplacement>,
}

impl Rewrite {
    /// The Context this rewrite would leave, without writing its record.
    ///
    /// Used to plan a merge before the summary it follows is committed.
    pub fn preview(&self, context: &Context) -> Option<Context> {
        let mut copy = context.clone();
        let mut edit = copy.edit();
        for replacement in &self.replacements {
            edit = edit.replace(replacement.range.clone(), replacement.with.clone());
        }
        edit.commit().ok()?;
        Some(copy)
    }
}

/// Why the shared commit path did not change the Context.
#[derive(Debug, thiserror::Error)]
pub enum RewriteError {
    /// The record could not be persisted; no edit to the Context ran.
    #[error(transparent)]
    Store(#[from] ContextStoreError),
    /// The replacements were refused before or by the Context edit; no record remains.
    #[error("context edit rejected: {0}")]
    Rejected(String),
}

/// Repository port for durable compaction history rewrite records and spilled artifacts.
pub trait HistoryArchiveRepository: Send + Sync {
    /// Current history index entries in chronological creation order.
    fn entries(&self) -> Vec<HistoryRecordEntry>;

    /// Whether `record_id` is in the committed history index.
    fn has_record(&self, record_id: &str) -> bool;

    /// Snapshot of rewrite records written during this session (used by inspection/tests).
    fn written_records(&self) -> Vec<Arc<HistoryRecord>>;

    /// Look up a cached written record by `record_id`, if written in this session.
    fn get_written_record(&self, record_id: &str) -> Option<Arc<HistoryRecord>>;

    /// Read one committed rewrite record document by `record_id`.
    fn read_record(&self, record_id: &str) -> Result<HistoryRecord, ContextStoreError>;

    /// Read one original block from a committed history rewrite record.
    fn read_original_block(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<ContextBlock, ContextStoreError>;

    /// Read the rendered text of one original block from a committed rewrite record.
    fn read_original_block_text(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<String, ContextStoreError>;

    /// Verify that `record_id/block_id` exists in an indexed rewrite record without exposing content.
    fn verify_artifact_reference(
        &self,
        record_id: &str,
        block_id: BlockId,
    ) -> Result<(), ContextStoreError>;

    /// Persist a spilled tool output artifact and return its canonical UUID string.
    fn persist_spilled_artifact(&self, data: &[u8]) -> Result<String, ContextStoreError>;

    /// Read raw bytes (optionally sliced to `range`) of a spilled artifact.
    fn read_spilled_artifact(
        &self,
        artifact_id: &str,
        range: Option<Range<u64>>,
    ) -> Result<Vec<u8>, ContextStoreError>;

    /// Read up to `max_bytes` raw bytes for a spilled `artifact_id`, returning `None` if missing or oversize.
    fn read_artifact_bytes(
        &self,
        artifact_id: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, ContextStoreError>;

    /// Verify that a spilled `artifact_id` exists without exceeding size bounds.
    fn verify_spilled_artifact(&self, artifact_id: &str) -> Result<(), ContextStoreError>;

    /// Atomically persist the rewrite record, apply edits to `context`, and append to the index.
    fn commit_rewrite(
        &self,
        context: &mut Context,
        rewrite: Rewrite,
    ) -> Result<HistoryRecordEntry, RewriteError>;

    /// Roll back a previously committed record from persistent storage and the in-memory index.
    fn rollback_record(&self, record_id: &str);

    /// Number of persistent history record reads observed by this repository instance (tests).
    #[cfg(any(test, feature = "test-support"))]
    fn read_count(&self) -> usize {
        0
    }

    /// Number of persistent spilled-artifact reads observed by this repository instance (tests).
    #[cfg(any(test, feature = "test-support"))]
    fn artifact_read_count(&self) -> usize {
        0
    }
}

/// Persistence port for reading and storing managed `media:sha256:<hex>` image blobs.
pub trait MediaBlobRepository: Send + Sync {
    /// Read the persisted raw bytes for `reference`, or `None` if absent.
    fn read_managed_blob(&self, reference: &str) -> Result<Option<Vec<u8>>, ContextStoreError>;

    /// Persist raw bytes for content-addressed `reference`.
    fn write_managed_blob(&self, reference: &str, bytes: &[u8]) -> Result<(), ContextStoreError>;
}

/// Read-only port supplying running background shells owned by an agent for post-compaction reminders.
pub trait RunningShellsReader: Send + Sync {
    /// Return `(shell_id, command)` pairs for running background shells visible to `owner_agent_id`.
    fn running_shells_for_owner(&self, owner_agent_id: Option<&str>) -> Vec<(String, String)>;
}

/// Read-only port supplying active finite non-shell background tasks for post-compaction reminders.
pub trait ActiveTasksReader: Send + Sync {
    /// Return `(task_id, kind, status)` tuples for active background tasks visible to `owner_agent_id`.
    fn active_non_shell_tasks_for_owner(
        &self,
        owner_agent_id: Option<&str>,
    ) -> Vec<(String, String, String)>;
}

/// Clock port returning the Unix-millisecond timestamp of the most recent successful model call.
pub trait LastCallClock: Send + Sync {
    /// Return the Unix-millisecond timestamp of the latest recorded successful model call, if any.
    fn last_call_at_unix_ms(&self) -> Option<u64>;
}
