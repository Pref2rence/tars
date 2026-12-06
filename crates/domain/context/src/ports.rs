//! Hexagonal port traits and error contracts enabling dependency inversion out of `tars-context`.

use std::fmt;

/// Domain-level storage error returned by [`HistoryArchiveRepository`] and [`MediaBlobRepository`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ContextStoreError {
    /// Underlying filesystem or database I/O failure.
    #[error("storage I/O failure: {0}")]
    Io(String),
    /// Invalid or corrupt history/artifact record invariant.
    #[error("invalid history record or artifact: {0}")]
    InvalidHistory(String),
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

/// Read-only archive lookup port consumed by [`crate::media::MediaVault`] for spilled artifacts.
pub trait HistoryArchiveRepository: Send + Sync {
    /// Read up to `max_bytes` raw bytes for a spilled `artifact_id`, returning `None` if missing or oversize.
    fn read_artifact_bytes(
        &self,
        artifact_id: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, ContextStoreError>;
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
