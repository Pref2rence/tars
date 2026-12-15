//! [`SessionStore`], [`Writer`], OS advisory file locks, and fault-injection hooks.

use crate::codec::{SerializedRecordColumns, measure_snapshot_columns};
use crate::error::{CommitStage, StoreError};
pub(crate) use crate::record::RecordFingerprint;
use crate::record::{PreparedCommit, StoredSessionSnapshot, canonical_uuid};
use crate::schema;
use crate::types::{
    AdmitOperationOutcome, AdmitOperationRequest, OutboxCommitRequest, OutboxCommitResult,
};
use rusqlite::Connection;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
pub use tars_kernel::definition::SavedSessionSummary;

#[derive(Debug, Default)]
pub(crate) struct Counters {
    pub(crate) serialization_count: AtomicU64,
    #[cfg_attr(not(any(test, feature = "test-support")), allow(dead_code))]
    pub(crate) snapshot_clones: AtomicU64,
    pub(crate) bytes_written: AtomicU64,
    pub(crate) writes: AtomicU64,
}

/// Resource and serialization counters observed on a [`SessionStore`] (tests only).
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, Default)]
pub struct StoreMetrics {
    /// Number of record column serialization passes.
    pub serialization_count: u64,
    /// Number of snapshot clones performed by optimistic retries.
    pub snapshot_clones: u64,
    /// Total serialized UTF-8/JSON bytes written across commits.
    pub bytes_written: u64,
    /// Total committed write transactions.
    pub writes: u64,
}

/// Fault-injection hook invoked at commit stages (tests only).
#[cfg(any(test, feature = "test-support"))]
pub type FaultHook = Arc<dyn Fn(CommitStage) -> FaultAction + Send + Sync>;

/// Action returned by a test [`FaultHook`].
#[cfg(any(test, feature = "test-support"))]
pub enum FaultAction {
    /// Proceed normally past this commit stage.
    Continue,
    /// Inject a simulated [`io::Error`] at this commit stage.
    Fail(io::Error),
}

/// Persistent SQLite v3 store rooted at `<store_root>`.
///
/// Layout:
/// - `<store_root>/tars.db` (WAL database)
/// - `<store_root>/locks/<session_id>.lock` (OS advisory write lock per session)
#[derive(Clone)]
pub struct SessionStore {
    pub(crate) root: PathBuf,
    pub(crate) db_path: PathBuf,
    pub(crate) locks_dir: PathBuf,
    pub(crate) counters: Arc<Counters>,
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) hook: Arc<Mutex<Option<FaultHook>>>,
}

impl std::fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStore")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl SessionStore {
    /// Create a store handle for `root` without opening the database or lock directory.
    pub fn new(root: PathBuf) -> Self {
        let root = std::path::absolute(&root).unwrap_or(root);
        let root = normalize_root(root);
        let db_path = root.join("tars.db");
        let locks_dir = root.join("locks");
        Self {
            root,
            db_path,
            locks_dir,
            counters: Arc::new(Counters::default()),
            #[cfg(any(test, feature = "test-support"))]
            hook: Arc::new(Mutex::new(None)),
        }
    }

    /// Return the normalized root directory containing `tars.db` and `locks/`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Return the path to the shared SQLite database file (`<store_root>/tars.db`).
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Return the path to `<store_root>/locks` (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn locks_dir(&self) -> &Path {
        &self.locks_dir
    }

    /// Install an optional commit fault-injection hook for new writers (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_fault_hook(&self, hook: Option<FaultHook>) {
        *self.hook.lock().unwrap() = hook;
    }

    /// Acquire the OS advisory write lock for `id` and open a read-write SQLite connection.
    pub fn acquire_writer(&self, id: &str) -> Result<Writer, StoreError> {
        canonical_uuid(id)?;
        fs::create_dir_all(&self.locks_dir)?;
        let lock = open_lock(&self.locks_dir, id)?;
        acquire_lock(&lock, id)?;
        let conn = schema::open_read_write(&self.db_path)?;
        Ok(Writer {
            id: id.into(),
            conn: Mutex::new(conn),
            _lock: lock,
            state: Mutex::new(WriterState::default()),
            counters: self.counters.clone(),
            #[cfg(any(test, feature = "test-support"))]
            hook: Mutex::new(self.hook.lock().unwrap().clone()),
        })
    }

    /// Return current store write/serialization metrics (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn metrics(&self) -> StoreMetrics {
        StoreMetrics {
            serialization_count: self.counters.serialization_count.load(Ordering::Relaxed),
            snapshot_clones: self.counters.snapshot_clones.load(Ordering::Relaxed),
            bytes_written: self.counters.bytes_written.load(Ordering::Relaxed),
            writes: self.counters.writes.load(Ordering::Relaxed),
        }
    }
}

pub(crate) fn normalize_root(root: PathBuf) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(&root) {
        return canonical;
    }
    let mut normalized = PathBuf::new();
    for component in root.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

/// Summary of one session produced by [`SessionStore::list_summaries`].
#[derive(Debug)]
pub struct ListedSessionSummary {
    /// Canonical session conversation UUID.
    pub conversation_id: String,
    /// Validated summary metadata or per-row store error.
    pub record: Result<SavedSessionSummary, StoreError>,
    /// Whether an active writer currently holds this session's advisory lock.
    pub active: Result<bool, StoreError>,
}

/// Result of resolving a CLI/app session selector directly against SQLite.
#[derive(Debug)]
pub enum SelectorResolution {
    /// Selector resolved unambiguously to this canonical/raw session ID.
    Matched(String),
    /// No persisted session matched the selector.
    NotFound,
    /// Multiple sessions matched the case-insensitive prefix (up to 5 top candidates).
    Ambiguous {
        /// Total number of matching sessions before truncating to 5 candidates.
        total_matches: usize,
        /// Top candidates ordered by valid-first, descending `updated_at_ms`, then ID.
        candidates: Vec<ListedSessionSummary>,
    },
}

/// Kind of unconfirmed commit currently staged on [`Writer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingWriterKind {
    /// No pending write is retained on the writer.
    None,
    /// A root snapshot/session commit is pending confirmation/retry.
    RootCommit,
    /// An operation admission is pending confirmation/retry.
    Admit,
    /// A multi-agent outbox commit is pending confirmation/retry.
    Outbox,
}

/// Bind a fingerprint and pre-serialized SQLite columns to the exact snapshot
/// measured in a single pass. The byte count is only a size limit check, never
/// part of commit identity.
#[derive(Debug)]
pub(crate) struct RecordMeasurement<'a> {
    #[cfg(test)]
    record: &'a StoredSessionSnapshot,
    #[cfg(not(test))]
    _marker: std::marker::PhantomData<&'a StoredSessionSnapshot>,
    columns: Option<SerializedRecordColumns>,
    #[cfg(test)]
    total_bytes: usize,
    fingerprint: RecordFingerprint,
}

impl<'a> RecordMeasurement<'a> {
    /// Serialize the normalized SQLite columns of `record` once and hash them.
    pub(crate) fn of(record: &'a StoredSessionSnapshot) -> Result<Self, StoreError> {
        let measured = measure_snapshot_columns(record)?;
        Ok(Self {
            #[cfg(test)]
            record,
            #[cfg(not(test))]
            _marker: std::marker::PhantomData,
            fingerprint: RecordFingerprint {
                revision: record.revision,
                last_commit_id: record.last_commit_id.clone(),
                digest: measured.digest,
            },
            columns: measured.columns,
            #[cfg(test)]
            total_bytes: measured.total_bytes,
        })
    }

    /// The exact snapshot whose columns were serialized and hashed.
    #[cfg(test)]
    pub(crate) fn record(&self) -> &'a StoredSessionSnapshot {
        self.record
    }

    /// Pre-serialized SQLite column payloads when total size fits [`crate::MAX_RECORD_BYTES`].
    pub(crate) fn columns(&self) -> Option<&SerializedRecordColumns> {
        self.columns.as_ref()
    }

    /// Identity of the hashed columns, without the measured length.
    pub(crate) fn fingerprint(&self) -> &RecordFingerprint {
        &self.fingerprint
    }

    /// Exact total UTF-8 byte count across all persisted columns.
    #[cfg(test)]
    pub(crate) fn json_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Keep only the commit identity of the measured columns.
    pub(crate) fn into_fingerprint(self) -> RecordFingerprint {
        self.fingerprint
    }
}

impl RecordFingerprint {
    pub(crate) fn of(record: &StoredSessionSnapshot) -> Result<Self, StoreError> {
        Ok(RecordMeasurement::of(record)?.into_fingerprint())
    }

    pub(crate) fn of_opt(
        record: Option<&StoredSessionSnapshot>,
    ) -> Result<Option<Self>, StoreError> {
        record.map(Self::of).transpose()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingCommitFingerprint {
    pub(crate) expected_revision: Option<u64>,
    pub(crate) record: RecordFingerprint,
}

impl PendingCommitFingerprint {
    pub(crate) fn of(op: &PreparedCommit) -> Result<Self, StoreError> {
        Ok(Self {
            expected_revision: op.expected_revision,
            record: RecordFingerprint::of(&op.record)?,
        })
    }

    /// Identity of a commit whose record bytes were already hashed and counted.
    pub(crate) fn of_measured(
        expected_revision: Option<u64>,
        measured: &RecordMeasurement<'_>,
    ) -> Self {
        Self {
            expected_revision,
            record: measured.fingerprint().clone(),
        }
    }
}

// The outer Option distinguishes an unread baseline from confirmed absence.
#[derive(Default)]
pub(crate) struct WriterState {
    pub(crate) baseline: Option<Option<RecordFingerprint>>,
    pub(crate) pending: Option<(PendingCommitFingerprint, Option<RecordFingerprint>)>,
    pub(crate) pending_admit: Option<PendingAdmission>,
    pub(crate) pending_outbox: Option<(OutboxCommitRequest, Option<OutboxCommitResult>)>,
}

pub(crate) struct PendingAdmission {
    pub(crate) request: AdmitOperationRequest,
    pub(crate) base_revision: u64,
    pub(crate) result: Option<AdmitOperationOutcome>,
}

/// Exclusive per-session writer holding the OS advisory lock and a SQLite connection.
pub struct Writer {
    pub(crate) id: String,
    pub(crate) conn: Mutex<Connection>,
    pub(crate) _lock: File,
    pub(crate) state: Mutex<WriterState>,
    pub(crate) counters: Arc<Counters>,
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) hook: Mutex<Option<FaultHook>>,
}

impl std::fmt::Debug for Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writer")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

// Arc ownership ensures this runs only after every blocking operation stops.
// Explicit release also avoids a fork-to-exec descriptor briefly extending the
// lock after the activity's own File is closed. Failure still closes the file.
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}

impl Writer {
    /// Install an optional commit fault-injection hook on this writer (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_fault_hook(&self, hook: Option<FaultHook>) {
        *self.hook.lock().unwrap() = hook;
    }

    /// Return which kind of uncommitted operation is currently retained on this writer.
    pub fn pending_kind(&self) -> PendingWriterKind {
        let Ok(state) = self.state.lock() else {
            return PendingWriterKind::None;
        };
        if state.pending.is_some() {
            PendingWriterKind::RootCommit
        } else if state.pending_admit.is_some() {
            PendingWriterKind::Admit
        } else if state.pending_outbox.is_some() {
            PendingWriterKind::Outbox
        } else {
            PendingWriterKind::None
        }
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.id
    }

    pub(crate) fn lock_state_and_conn(
        &self,
    ) -> Result<
        (
            std::sync::MutexGuard<'_, WriterState>,
            std::sync::MutexGuard<'_, Connection>,
        ),
        StoreError,
    > {
        let state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        Ok((state, conn))
    }

    pub(crate) fn record_write_bytes(&self, bytes: usize) {
        self.counters
            .bytes_written
            .fetch_add(bytes as u64, Ordering::Relaxed);
        self.counters.writes.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn with_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        f(&conn)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn hit(&self, stage: CommitStage) -> Result<(), StoreError> {
        let hook = self.hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            match hook(stage) {
                FaultAction::Continue => {}
                FaultAction::Fail(error) => return Err(commit_error(stage, error)),
            }
        }
        Ok(())
    }

    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) fn hit(&self, _stage: CommitStage) -> Result<(), StoreError> {
        Ok(())
    }
}

/// Outcome of confirming whether a previously interrupted root commit was applied.
#[derive(Debug, Clone, PartialEq)]
pub enum CommitResolution {
    /// The commit was found applied in SQLite with the returned baseline snapshot.
    Applied(Box<StoredSessionSnapshot>),
    /// The commit was never applied in SQLite.
    NotApplied,
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn commit_error(stage: CommitStage, source: io::Error) -> StoreError {
    StoreError::CommitIo {
        stage,
        source: Arc::new(source),
    }
}

pub(crate) fn lock_path(locks_dir: &Path, id: &str) -> PathBuf {
    locks_dir.join(format!("{id}.lock"))
}

pub(crate) struct AdvisoryLockGuard {
    file: Option<File>,
    cleanup_path: Option<PathBuf>,
}

impl AdvisoryLockGuard {
    pub(crate) fn new(file: File, cleanup_path: Option<PathBuf>) -> Self {
        Self {
            file: Some(file),
            cleanup_path,
        }
    }

    pub(crate) fn set_cleanup_path(&mut self, path: Option<PathBuf>) {
        self.cleanup_path = path;
    }
}

impl Drop for AdvisoryLockGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
        }
        if let Some(path) = self.cleanup_path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

pub(crate) fn open_lock(locks_dir: &Path, id: &str) -> Result<File, StoreError> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(locks_dir, id))?)
}

pub(crate) fn existing_lock_names(locks_dir: &Path) -> Result<HashSet<OsString>, StoreError> {
    let entries = match fs::read_dir(locks_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error.into()),
    };
    let mut names = HashSet::new();
    for entry in entries {
        names.insert(entry?.file_name());
    }
    Ok(names)
}

pub(crate) fn check_lock_active(locks_dir: &Path, id: &str) -> Result<bool, StoreError> {
    let path = lock_path(locks_dir, id);
    let file = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    match acquire_lock(&file, id) {
        Ok(()) => {
            let _ = file.unlock();
            Ok(false)
        }
        Err(StoreError::Occupied(_)) => Ok(true),
        Err(error) => Err(error),
    }
}

pub(crate) fn acquire_lock(lock: &File, id: &str) -> Result<(), StoreError> {
    match lock.try_lock() {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => Err(StoreError::Occupied(id.into())),
        Err(TryLockError::Error(error)) => Err(classify_lock_error(error)),
    }
}

fn classify_lock_error(error: io::Error) -> StoreError {
    if error.kind() == io::ErrorKind::Unsupported {
        StoreError::LockUnsupported(Arc::new(error))
    } else {
        StoreError::Io(Arc::new(error))
    }
}

#[cfg(test)]
mod lock_tests {
    use super::*;

    #[test]
    fn unsupported_and_other_lock_errors_keep_distinct_original_causes() {
        let error = classify_lock_error(io::Error::new(
            io::ErrorKind::Unsupported,
            "fixture unsupported",
        ));
        assert!(
            matches!(error, StoreError::LockUnsupported(source) if source.kind() == io::ErrorKind::Unsupported)
        );
        let error = classify_lock_error(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "fixture denied",
        ));
        assert!(
            matches!(error, StoreError::Io(source) if source.kind() == io::ErrorKind::PermissionDenied)
        );
    }
}
