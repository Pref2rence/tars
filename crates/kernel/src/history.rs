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
