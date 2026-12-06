//! Shared validation helpers, error conversions, and stub parent seeding for history stores.

use crate::error::StoreError;
use causa::kernel::BlockId;
#[cfg(any(test, feature = "test-support"))]
use rusqlite::{OptionalExtension, params};
use std::io;
use std::sync::Arc;
use tars_context::ports::ContextStoreError;
use tars_kernel::history::{HistoryRecord, HistoryRecordEntry, validate_history_index};
use tars_kernel::ids::is_canonical_uuid;

/// Current wall-clock time in Unix milliseconds.
pub fn now_ms() -> u64 {
    tars_kernel::time::current_time_ms()
}

/// Generate a fresh canonical UUIDv7 history rewrite identifier.
pub fn new_record_id() -> String {
    uuid::Uuid::now_v7().hyphenated().to_string()
}

/// Validate one [`HistoryRecord`] and lift pure invariant failures into [`StoreError::InvalidHistory`].
pub fn validate_history_record(
    record: &HistoryRecord,
    conversation_id: &str,
    record_id: &str,
) -> Result<(), StoreError> {
    record
        .validate_fields(conversation_id, record_id)
        .map_err(StoreError::InvalidHistory)
}

/// Validate an index entry slice read from a session record.
pub fn validate_index(entries: &[HistoryRecordEntry]) -> Result<(), StoreError> {
    validate_history_index(entries).map_err(StoreError::InvalidHistory)
}

/// Lift a [`StoreError`] into the hexagonal [`ContextStoreError`] boundary.
pub fn store_error_to_context(err: StoreError) -> ContextStoreError {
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
pub fn context_error_to_store(err: ContextStoreError) -> StoreError {
    match err {
        ContextStoreError::NotFound(msg) => not_found_error(msg),
        ContextStoreError::Io(msg) => StoreError::Io(Arc::new(io::Error::other(msg))),
        ContextStoreError::InvalidHistory(msg) => StoreError::InvalidHistory(msg),
        ContextStoreError::TooLarge { limit } => StoreError::HistoryTooLarge { limit },
        ContextStoreError::Other(msg) => StoreError::InvalidHistory(msg),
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

#[cfg(any(test, feature = "test-support"))]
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

pub(super) fn missing_block(record_id: &str, block_id: BlockId) -> StoreError {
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
