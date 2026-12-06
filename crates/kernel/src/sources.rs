//! Canonical block metadata source markers and synthetic user-block predicates.

/// Prefix shared by all committed and incremental session prelude blocks.
pub const PRELUDE_SOURCE_PREFIX: &str = "tars:prelude:";

/// Canonical `BlockMeta.source` for compaction summary blocks.
pub const SUMMARY_SOURCE: &str = "tars:compaction";

/// Canonical `BlockMeta.source` for standalone loaded skill blocks.
pub const SKILL_SOURCE: &str = "tars:skill";

/// Canonical `BlockMeta.source` for causal `<task-notification>` blocks injected into a Context.
pub const TASK_NOTIFICATION_SOURCE: &str = "tars:task-notification";

/// Canonical `BlockMeta.source` for committed runtime `<system-reminder>` blocks.
pub const SYSTEM_REMINDER_SOURCE: &str = "tars:system-reminder";

/// `BlockMeta.source` prefix reserved for future scoped `<system-reminder>` subtypes.
pub const SYSTEM_REMINDER_SOURCE_PREFIX: &str = "tars:system-reminder:";

/// Returns `true` if `source` identifies a TARS `<system-reminder>` block
/// (`"tars:system-reminder"` or `"tars:system-reminder:*"`).
pub fn is_system_reminder_source(source: &str) -> bool {
    source == SYSTEM_REMINDER_SOURCE || source.starts_with(SYSTEM_REMINDER_SOURCE_PREFIX)
}

/// Returns `true` if `source` identifies a host-injected synthetic `Role::User`
/// block rather than direct human user input.
///
/// Covers prelude blocks (`tars:prelude:*`), compaction summaries
/// (`tars:compaction`), standalone loaded skills (`tars:skill`), causal task
/// notifications (`tars:task-notification`), and runtime system reminders
/// (`tars:system-reminder` / `tars:system-reminder:*`).
pub fn is_synthetic_user_source(source: &str) -> bool {
    source.starts_with(PRELUDE_SOURCE_PREFIX)
        || source == SUMMARY_SOURCE
        || source == SKILL_SOURCE
        || source == TASK_NOTIFICATION_SOURCE
        || is_system_reminder_source(source)
}
