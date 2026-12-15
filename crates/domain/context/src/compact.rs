//! Long-session context compaction and history expansion.
//!
//! A session's materials only grow, so a long conversation eventually exceeds
//! the model's context window. Compaction replaces an older part of the
//! Context with a brief written by the same model, keeps the newest material
//! verbatim, and keeps the replaced original blocks as one read-only rewrite
//! record behind [`crate::ports::CompactionHistoryStore`] and
//! [`crate::ports::ArtifactArchiveReader`]. Briefs collect into
//! a chain after the fixed prefix; a chain grown too long is merged into one
//! brief. The leading system blocks and the tool state are never rewritten.

pub mod artifacts;
pub mod block_text;
pub mod estimate;
pub mod expansion;
pub mod micro;
pub mod planning;
pub mod recall;
mod rewrite;
pub mod runtime;
pub mod sealed;
pub mod segment;
pub mod spill;
pub mod summary;
pub mod trim;

pub use crate::ports::{PlannedReplacement, Rewrite, RewriteError};
pub use artifacts::HistoryArtifacts;
pub use block_text::block_to_text;
pub use estimate::{ContextBreakdown, estimate_context_breakdown};
pub use expansion::{
    BlockStatus, ExpandedBlock, ExpandedConversation, ExpansionCursor, ExpansionStep, RewriteMark,
    UnreadableRecord, expand_conversation,
};
pub use recall::RecallTool;
pub use rewrite::commit_rewrite;
pub use runtime::{CompactionOutcome, CompactionRuntime};
pub use segment::fixed_prefix_end;
pub use spill::OutputSpillProcessor;
pub use summary::SUMMARY_SOURCE;
pub use tars_kernel::history::{
    CompactionAbandon, CompactionProgress, HISTORY_FORMAT, HistoryRecord, HistoryRecordEntry,
    HistoryTrigger, MAX_ARTIFACT_BYTES, MAX_HISTORY_BYTES, RangeReplacement, RewriteKind,
};
pub use trim::ProtectedInputs;

/// Current wall-clock time in Unix milliseconds.
pub fn now_ms() -> u64 {
    tars_kernel::time::current_time_ms()
}

/// Generate a fresh canonical UUIDv7 history rewrite identifier.
pub fn new_record_id() -> String {
    uuid::Uuid::now_v7().hyphenated().to_string()
}

#[cfg(test)]
mod tests;
