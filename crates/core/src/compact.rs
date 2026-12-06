//! Long-session context compaction and history expansion.

pub use tars_context::compact::*;

/// Adapter exposing [`tars_execution::usage::UsageHub::last_call_at_unix_ms`]
/// to [`CompactionRuntime`] via [`tars_context::ports::LastCallClock`].
pub(crate) struct UsageHubLastCallClock(pub(crate) std::sync::Arc<tars_execution::usage::UsageHub>);

impl tars_context::ports::LastCallClock for UsageHubLastCallClock {
    fn last_call_at_unix_ms(&self) -> Option<u64> {
        self.0.last_call_at_unix_ms()
    }
}

#[cfg(test)]
mod tests;
