//! Pure serializable compaction history constants and rewrite DTOs.

use causa::kernel::{BlockId, ContextBlock};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Wire format of one history rewrite record document.
pub const HISTORY_FORMAT: &str = "tars-history-v1.2";

/// One rewrite document is bounded like one session record (64 MiB).
pub const MAX_HISTORY_BYTES: usize = 64 * 1024 * 1024;

/// One spilled artifact payload is bounded by the same 64 MiB limit.
pub const MAX_ARTIFACT_BYTES: usize = 64 * 1024 * 1024;

/// The kind of rewrite performed on the Context material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RewriteKind {
    /// A run of material replaced by a model-written brief.
    Summarize,
    /// Several earlier briefs merged into one.
    Merge,
    /// Old or superseded tool results folded into compact stubs in place.
    MicroCompact,
}

impl RewriteKind {
    /// Stable lower-case name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Summarize => "summarize",
            Self::Merge => "merge",
            Self::MicroCompact => "micro-compact",
        }
    }
}

/// One range replaced in the Context: the removed blocks and what took their place.
///
/// Every replacement inserts at least one block; expansion puts the originals
/// back where that inserted run stands. A block a summary protected is both
/// an original and an inserted block of its range: it was put back unchanged,
/// with its own id, and does not count as removed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RangeReplacement {
    /// Replaced half-open range, in the coordinates of the Context before the rewrite.
    pub range: Range<usize>,
    /// Full original blocks that were removed.
    pub originals: Vec<ContextBlock>,
    /// IDs of the blocks inserted in place of the range, in order.
    pub inserted_ids: Vec<BlockId>,
}

/// Why a compaction attempt was abandoned before editing the Context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionAbandon {
    /// The summary came back empty or blank.
    EmptySummary,
    /// The brief reply called a tool, so it is not a finished brief.
    ToolCall,
    /// The replacement estimate is not smaller than the estimate before it.
    NoShrink,
    /// The summary model call failed or was stopped by the turn's control.
    RequestFailed,
    /// Current materials still contain tool declarations without results.
    UnpairedMaterials,
    /// The rewrite record file could not be written.
    UnwritableHistory,
    /// The replacement edit was rejected; the record file was deleted.
    EditRejected,
    /// The session has no persistent history directory.
    Unavailable,
    /// The leading system blocks and tool declarations alone are over half
    /// the trigger line, so no summary could help; reported once per session.
    PrefixTooLarge,
}

impl CompactionAbandon {
    /// Stable lower-case name used in progress and diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::EmptySummary => "empty_summary",
            Self::ToolCall => "tool_call",
            Self::NoShrink => "no_shrink",
            Self::RequestFailed => "request_failed",
            Self::UnpairedMaterials => "unpaired_materials",
            Self::UnwritableHistory => "unwritable_history",
            Self::EditRejected => "edit_rejected",
            Self::Unavailable => "unavailable",
            Self::PrefixTooLarge => "prefix_too_large",
        }
    }
}

/// Advisory compaction lifecycle carried through `WorkProgress`.
///
/// Like other progress observations this is losable: reliable facts remain the
/// returned Context and the saved record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompactionProgress {
    /// A summary request is about to start; nothing has changed yet.
    Started {
        /// What asked for this attempt.
        trigger: HistoryTrigger,
        /// Estimated request size before this attempt.
        estimate_before: u64,
    },
    /// The Context was replaced; the record's index entry is saved with the next save.
    Finished {
        /// What asked for this attempt.
        trigger: HistoryTrigger,
        /// Estimated request size before this attempt.
        estimate_before: u64,
        /// Estimated request size after this attempt.
        estimate_after: u64,
        /// Identity of the rewrite record that holds the replaced material.
        record: String,
    },
    /// Old or superseded tool results were folded into compact stubs without a
    /// model call; the record's index entry is saved with the next save.
    MicroCompacted {
        /// What asked for this attempt.
        trigger: HistoryTrigger,
        /// Estimated request size before micro-compaction.
        estimate_before: u64,
        /// Estimated request size after micro-compaction.
        estimate_after: u64,
        /// Number of `ToolResult` blocks folded into stubs.
        cleared_results: usize,
        /// Identity of the rewrite record that holds the replaced material.
        record: String,
    },
    /// The attempt stopped without touching the Context.
    Abandoned {
        /// What asked for this attempt.
        trigger: HistoryTrigger,
        /// Why it stopped.
        reason: CompactionAbandon,
    },
    /// This round's request frame was temporarily trimmed on a copy because
    /// the full frame exceeded the context window; the Context and history
    /// remain unchanged.
    Trimmed {
        /// Estimated request size before trimming.
        before_tokens: u64,
        /// Estimated request size after trimming.
        after_tokens: u64,
    },
}

/// What triggered one compaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryTrigger {
    /// The request estimate crossed the configured threshold.
    Auto,
    /// The previous round ended on the provider's context-window limit.
    Passive,
    /// A user asked for compaction explicitly.
    Manual,
    /// A trigger written by a newer version this one does not know.
    #[serde(other)]
    Unknown,
}

impl HistoryTrigger {
    /// Stable lower-case name used by history documents and progress.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Passive => "passive",
            Self::Manual => "manual",
            Self::Unknown => "unknown",
        }
    }
}

/// One rewrite record as written to its own file (`tars-history-v1.2`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRecord {
    /// `tars-history-v1.2`.
    pub format: String,
    /// Owning conversation identity.
    pub conversation_id: String,
    /// Canonical UUID of this rewrite record.
    pub record_id: String,
    /// Wall-clock creation time in milliseconds since the Unix epoch.
    pub created_at_ms: u64,
    /// What triggered this rewrite.
    pub trigger: HistoryTrigger,
    /// What kind of rewrite was performed (`summarize`, `merge`, `micro-compact`).
    pub kind: RewriteKind,
    /// Estimated request size before the replacement.
    pub estimate_before: u64,
    /// Estimated request size after the replacement.
    pub estimate_after: u64,
    /// In order, each replaced range with its removed original blocks and inserted block IDs.
    pub replacements: Vec<RangeReplacement>,
}

impl HistoryRecord {
    /// Validate pure structural invariants against the expected conversation and record identity.
    pub fn validate_fields(&self, conversation_id: &str, record_id: &str) -> Result<(), String> {
        if self.format != HISTORY_FORMAT {
            return Err(format!(
                "unsupported history format: {}; expected {}",
                self.format, HISTORY_FORMAT
            ));
        }
        if self.conversation_id != conversation_id {
            return Err("history record belongs to a different conversation".into());
        }
        if self.record_id != record_id {
            return Err("history record file name does not match its identity".into());
        }
        if self.replacements.is_empty()
            || self
                .replacements
                .iter()
                .any(|replacement| replacement.inserted_ids.is_empty())
        {
            return Err("history record has a replacement without inserted blocks".into());
        }
        Ok(())
    }

    /// Derive the lightweight index entry describing this record.
    pub fn index_entry(&self) -> HistoryRecordEntry {
        HistoryRecordEntry {
            record_id: self.record_id.clone(),
            created_at_ms: self.created_at_ms,
            trigger: self.trigger,
            kind: self.kind,
            removed_block_count: self
                .replacements
                .iter()
                .map(|r| {
                    r.originals
                        .iter()
                        .filter(|block| !r.inserted_ids.contains(&block.id()))
                        .count()
                })
                .sum(),
            inserted_block_ids: self
                .replacements
                .iter()
                .flat_map(|r| r.inserted_ids.iter().copied())
                .collect(),
        }
    }
}

/// One rewrite record index entry as stored in the session record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRecordEntry {
    /// Canonical UUID of the history rewrite file (`<record_id>.json`).
    pub record_id: String,
    /// Wall-clock creation time in milliseconds since the Unix epoch.
    pub created_at_ms: u64,
    /// What triggered the rewrite.
    pub trigger: HistoryTrigger,
    /// The kind of rewrite (`summarize`, `merge`, `micro-compact`).
    pub kind: RewriteKind,
    /// Number of blocks removed by this rewrite.
    pub removed_block_count: usize,
    /// IDs of all blocks inserted by this rewrite, in range order.
    pub inserted_block_ids: Vec<BlockId>,
}

/// Validate that all rewrite index entries carry unique canonical UUIDs.
pub fn validate_history_index(entries: &[HistoryRecordEntry]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::with_capacity(entries.len());
    for entry in entries {
        if !crate::ids::is_canonical_uuid(&entry.record_id) {
            return Err(format!(
                "history record identity is not a canonical UUID: {}",
                entry.record_id
            ));
        }
        if !seen.insert(entry.record_id.as_str()) {
            return Err(format!("duplicate history record {}", entry.record_id));
        }
    }
    Ok(())
}
