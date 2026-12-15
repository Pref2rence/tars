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
mod helpers;
mod repo;
mod store;

pub(crate) use self::cleanup::{Retained, cleanup_reopened, collect_referenced_artifact_ids};
pub use self::cleanup::{cleanup_records, cleanup_records_for_agent};
pub use self::helpers::{
    context_error_to_store, new_record_id, now_ms, store_error_to_context, validate_history_record,
    validate_index,
};
pub use self::store::HistoryStore;
pub use tars_kernel::history::{
    HISTORY_FORMAT, HistoryRecord, HistoryRecordEntry, MAX_ARTIFACT_BYTES, MAX_HISTORY_BYTES,
    RangeReplacement,
};
pub use tars_kernel::ids::{
    ARTIFACT_ID_PREFIX, is_canonical_uuid, parse_artifact_id, parse_spilled_artifact_id,
};

#[cfg(test)]
mod tests;
