//! Core types, source predicates, priority ordering, budgets, and contributor
//! trait for the runtime `<system-reminder>` pipeline.

use std::borrow::Cow;
use std::fmt;

/// Canonical `BlockMeta.source` for committed runtime `<system-reminder>` blocks.
pub const SYSTEM_REMINDER_SOURCE: &str = "tars:system-reminder";

/// `BlockMeta.source` prefix reserved for future scoped `<system-reminder>` subtypes.
pub const SYSTEM_REMINDER_SOURCE_PREFIX: &str = "tars:system-reminder:";

/// Default byte budget for a single assembled `<system-reminder>` block.
pub const DEFAULT_REMINDER_BUDGET_BYTES: usize = 4_096;

/// Tightened byte budget applied when the known context window is below
/// [`SMALL_WINDOW_TOKEN_THRESHOLD`].
pub const SMALL_WINDOW_REMINDER_BUDGET_BYTES: usize = 1_024;

/// Context-window token threshold below which reminder budgets tighten and
/// [`ReminderPriority::Normal`] items are skipped.
pub const SMALL_WINDOW_TOKEN_THRESHOLD: u64 = 32_000;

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
    source.starts_with(crate::prelude::PRELUDE_SOURCE_PREFIX)
        || source == crate::compact::SUMMARY_SOURCE
        || source == crate::skills::SKILL_SOURCE
        || source == crate::events::TASK_NOTIFICATION_SOURCE
        || is_system_reminder_source(source)
}

/// Delivery priority for [`ReminderItem`] sorting and budget trimming.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReminderPriority {
    /// Highest priority: permission mode transitions/revocations, final-round
    /// wrap-up notices.
    Critical,
    /// High priority: post-compaction runtime reconstruction, newly discovered
    /// subdirectory instructions, explicit budget warnings.
    High,
    /// Normal priority: advisory runtime signals (such as future asynchronous
    /// diagnostics) skipped on small context windows.
    Normal,
}

impl ReminderPriority {
    /// Numeric sort rank where smaller values have higher priority
    /// (`Critical = 0`, `High = 1`, `Normal = 2`).
    pub const fn rank(self) -> u8 {
        match self {
            Self::Critical => 0,
            Self::High => 1,
            Self::Normal => 2,
        }
    }

    /// Stable lowercase identifier for diagnostics and display.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Normal => "normal",
        }
    }
}

impl fmt::Display for ReminderPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single structured runtime reminder produced by a [`ReminderContributor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReminderItem {
    /// Short identifier describing the reminder category (for example,
    /// `"permission-mode"` or `"subdir-instructions"`).
    pub kind: Cow<'static, str>,
    /// Delivery priority used for ordering and budget enforcement.
    pub priority: ReminderPriority,
    /// Reminder body text.
    pub body: String,
}

impl ReminderItem {
    /// Construct a new [`ReminderItem`].
    pub fn new(
        kind: impl Into<Cow<'static, str>>,
        priority: ReminderPriority,
        body: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            priority,
            body: body.into(),
        }
    }

    /// Returns `true` when `body` contains only whitespace.
    pub fn is_empty(&self) -> bool {
        self.body.trim().is_empty()
    }
}

/// Byte and priority budget controlling how [`crate::reminder::ReminderAssembler`]
/// formats a round's `<system-reminder>` block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReminderBudget {
    /// Maximum UTF-8 byte length for the assembled `<system-reminder>` text
    /// (including its outer XML envelope when `max_bytes` is at least the
    /// envelope size).
    pub max_bytes: usize,
    /// Whether [`ReminderPriority::Normal`] items are eligible for inclusion.
    pub include_normal: bool,
}

impl Default for ReminderBudget {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_REMINDER_BUDGET_BYTES,
            include_normal: true,
        }
    }
}

impl ReminderBudget {
    /// Derive a [`ReminderBudget`] from the active model's context window.
    ///
    /// When `context_window` is known and strictly below
    /// [`SMALL_WINDOW_TOKEN_THRESHOLD`] (`32_000`), tightens `max_bytes` to
    /// [`SMALL_WINDOW_REMINDER_BUDGET_BYTES`] (`1_024`) and disables
    /// [`ReminderPriority::Normal`] reminders.
    pub const fn for_context_window(context_window: Option<u64>) -> Self {
        match context_window {
            Some(window) if window < SMALL_WINDOW_TOKEN_THRESHOLD => Self {
                max_bytes: SMALL_WINDOW_REMINDER_BUDGET_BYTES,
                include_normal: false,
            },
            _ => Self {
                max_bytes: DEFAULT_REMINDER_BUDGET_BYTES,
                include_normal: true,
            },
        }
    }
}

/// Per-round metadata passed to each [`ReminderContributor`] during collection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReminderRoundContext {
    /// Zero-based model round index within the current work.
    pub round_index: u32,
    /// Monotonic compaction epoch incremented whenever full compaction commits.
    pub window_epoch: u64,
    /// Whether full compaction committed earlier in this `prepare()` call.
    pub post_compaction: bool,
    /// Active model context window in tokens, if known.
    pub context_window: Option<u64>,
}

/// Pluggable producer of runtime [`ReminderItem`] entries evaluated before a
/// model round.
pub trait ReminderContributor: Send + Sync {
    /// Stable contributor name used for diagnostics.
    fn name(&self) -> &'static str;

    /// Collect zero or more reminder items for the upcoming model round.
    fn collect(&self, ctx: &ReminderRoundContext, items: &mut Vec<ReminderItem>);
}
