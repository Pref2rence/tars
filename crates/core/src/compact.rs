//! Long-session context compaction and history expansion.
//!
//! A session's materials only grow, so a long conversation eventually exceeds
//! the model's context window. Compaction replaces an older part of the
//! Context with a brief written by the same model, keeps the newest material
//! verbatim, and keeps the replaced original blocks as one read-only rewrite
//! record beside the session record. Briefs collect into a chain after the
//! fixed prefix; a chain grown too long is merged into one brief. The leading
//! system blocks and the tool state are never rewritten.
//!
//! The pieces are deliberately split:
//!
//! - `history` owns the `tars-history-v1.2` rewrite files and the index stored in
//!   the session record.
//! - `expansion` expands the current Context into the full conversation.
//! - `estimate` turns a Context into a conservative token estimate and wraps
//!   the model gateway to remember the upstream-reported prompt size.
//! - `segment` decides what a summary replaces: the head it keeps, the cut
//!   point of the retained tail and the protected blocks.
//! - `sealed` removes provider items such as thinking from the replies after
//!   a rewrite, since they are bound to the prefix they followed.
//! - `summary` builds the brief and merge instructions, the brief request
//!   material and the brief block.
//! - `runtime` holds the running settings, the force flag and the pairing of a
//!   written record with the replaced Context.
//! - `preparer` is the Causa `ContextPreparer` installed per work; it decides
//!   whether to compact before a logical model invocation.
//!
//! Causa edits made by a preparer are committed independently, so a record
//! file is always written before the Context is replaced; an abandoned attempt
//! leaves the Context untouched and is cleaned up on the next open.

pub(crate) mod artifacts;
pub(crate) mod block_text;
pub(crate) mod estimate;
pub(crate) mod expansion;
pub(crate) mod history;
pub(crate) mod micro;
pub(crate) mod preparer;
pub(crate) mod recall;
pub(crate) mod runtime;
pub(crate) mod sealed;
pub(crate) mod segment;
pub(crate) mod spill;
pub(crate) mod summary;
pub(crate) mod trim;

pub(crate) use artifacts::HistoryArtifacts;
pub(crate) use block_text::block_to_text;
pub use estimate::{ContextBreakdown, estimate_context_breakdown};
pub(crate) use expansion::expand_conversation;
pub use expansion::{
    BlockStatus, ExpandedBlock, ExpandedConversation, ExpansionCursor, ExpansionStep, RewriteMark,
    UnreadableRecord,
};
pub use history::{HistoryRecord, HistoryRecordEntry, RangeReplacement, RewriteKind};
pub(crate) use recall::RecallTool;
pub use runtime::CompactionOutcome;
pub(crate) use runtime::CompactionRuntime;
pub use segment::fixed_prefix_end;
pub(crate) use spill::OutputSpillProcessor;
pub use summary::SUMMARY_SOURCE;
pub use tars_kernel::history::{CompactionAbandon, CompactionProgress, HistoryTrigger};
pub(crate) use trim::ProtectedInputs;

#[cfg(test)]
mod tests;
