//! Assembly-level bridges connecting `tars_execution::usage` to `tars_context::compact`.

use std::sync::Arc;
use tars_context::compact::estimate;
use tars_execution::usage::{SessionUsage, UsageHub, UsagePurpose};

/// Adapter exposing [`UsageHub::last_call_at_unix_ms`] to
/// [`tars_context::compact::CompactionRuntime`] via [`tars_context::ports::LastCallClock`].
pub(crate) struct UsageHubLastCallClock(pub(crate) Arc<UsageHub>);

impl tars_context::ports::LastCallClock for UsageHubLastCallClock {
    fn last_call_at_unix_ms(&self) -> Option<u64> {
        self.0.last_call_at_unix_ms()
    }
}

/// Resolve the prompt-size anchor to apply to a persisted context.
///
/// Prefers an explicitly persisted [`estimate::PromptUsageAnchor`]. For legacy
/// saved records created before `prompt_anchor` existed, safely falls back to
/// the last conversation call's total (`prompt + output`) only when no
/// compaction has occurred and that total is strictly smaller than the
/// conservative byte estimate.
pub(crate) fn resolve_persisted_anchor(
    current_bytes: u64,
    persisted_anchor: Option<estimate::PromptUsageAnchor>,
    usage: Option<&SessionUsage>,
    has_compaction_history: bool,
) -> Option<estimate::PromptUsageAnchor> {
    if let Some(anchor) = persisted_anchor {
        return Some(anchor);
    }
    if has_compaction_history {
        return None;
    }
    let usage = usage?;
    if usage.compaction.calls.succeeded > 0 {
        return None;
    }
    let last_call = usage.last_call?;
    if last_call.purpose != UsagePurpose::Conversation {
        return None;
    }
    let call_total = last_call.usage?.call_total();
    if call_total == 0 || call_total >= estimate::estimate_bytes(current_bytes) {
        return None;
    }
    Some(estimate::PromptUsageAnchor {
        prompt_tokens: call_total,
        prepared_bytes: current_bytes,
    })
}
