//! Runtime `<system-reminder>` primitives, safe escaping, coalescing queue,
//! and budget-bounded block assembly.
//!
//! This module defines the shared TARS-layer types used to deliver delta-only
//! runtime state notices (`tars:system-reminder`) to the model without
//! mutating earlier prompt-cache prefixes.

mod assembler;
mod escape;
mod queue;
mod runtime;
mod types;

pub use assembler::{AssembledReminder, ReminderAssembler, extract_reminder_kinds};
pub use escape::{escape_reminder_text, neutralize_reminder_tags, wrap_untrusted_data};
pub use queue::CoalescedReminderQueue;
pub use runtime::{
    ModelFingerprint, ReminderRuntime, ToolCallCounterProcessor, has_open_tool_calls,
};
pub use types::{
    DEFAULT_REMINDER_BUDGET_BYTES, ReminderBudget, ReminderContributor, ReminderItem,
    ReminderPriority, ReminderRoundContext, SMALL_WINDOW_REMINDER_BUDGET_BYTES,
    SMALL_WINDOW_TOKEN_THRESHOLD, SYSTEM_REMINDER_SOURCE, SYSTEM_REMINDER_SOURCE_PREFIX,
    is_synthetic_user_source, is_system_reminder_source,
};

#[cfg(test)]
mod tests;
