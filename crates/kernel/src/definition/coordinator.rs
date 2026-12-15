use super::types::{DEFAULT_OPERATION_TIMEOUT_SECS, DefinitionError};
use serde::{Deserialize, Serialize};

/// Default maximum delegation depth (`operations.depth`) from the entry agent.
pub const DEFAULT_DELEGATION_MAX_DEPTH: u32 = 1;
/// Minimum allowed delegation depth (`operations.depth`) from the entry agent.
pub const MIN_DELEGATION_DEPTH: u32 = 1;
/// Maximum allowed delegation depth (`operations.depth`) from the entry agent.
pub const MAX_DELEGATION_DEPTH: u32 = 8;

/// Default maximum concurrent active delegated operations initiated by a single agent.
pub const DEFAULT_AGENT_CONCURRENCY: usize = 4;
/// Minimum allowed per-agent concurrency ceiling.
pub const MIN_AGENT_CONCURRENCY: usize = 1;
/// Maximum allowed per-agent concurrency ceiling.
pub const MAX_AGENT_CONCURRENCY: usize = 64;

/// Default maximum concurrent active child operations across a single session.
pub const DEFAULT_SESSION_AGENT_CONCURRENCY: usize = 4;
/// Minimum allowed per-session child concurrency ceiling.
pub const MIN_SESSION_AGENT_CONCURRENCY: usize = 1;
/// Maximum allowed per-session child concurrency ceiling.
pub const MAX_SESSION_AGENT_CONCURRENCY: usize = 64;

/// Default automatic idle-wakeup budget per user interaction cycle.
pub const DEFAULT_AGENT_AUTO_WAKEUPS: usize = 16;
/// Minimum allowed automatic idle-wakeup budget.
pub const MIN_AGENT_AUTO_WAKEUPS: usize = 1;
/// Maximum allowed automatic idle-wakeup budget.
pub const MAX_AGENT_AUTO_WAKEUPS: usize = 128;

/// Default debounce window (in milliseconds) while sibling finite background tasks remain active.
pub const DEFAULT_AGENT_SIBLING_DEBOUNCE_MS: u64 = 50;
/// Minimum allowed sibling debounce window (in milliseconds).
pub const MIN_AGENT_SIBLING_DEBOUNCE_MS: u64 = 0;
/// Maximum allowed sibling debounce window (in milliseconds).
pub const MAX_AGENT_SIBLING_DEBOUNCE_MS: u64 = 5_000;

/// Minimum allowed default subagent operation timeout (in seconds).
pub const MIN_AGENT_TIMEOUT_SECS: u64 = 1;
/// Maximum allowed default subagent operation timeout (in seconds).
pub const MAX_AGENT_TIMEOUT_SECS: u64 = 86_400;

/// Default retained-work record capacity for persistent sessions (`session create`, TUI).
pub const DEFAULT_PERSISTENT_RETAINED_WORK_CAPACITY: usize = 256;

/// Validated multi-agent coordinator limits configured under `[agents]` in `config.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoordinatorSettings {
    /// Maximum delegation depth (`operations.depth`) from the entry agent (`1..=8`, default `1`).
    #[serde(default = "default_max_depth")]
    pub max_depth: u32,
    /// Maximum concurrent active delegated operations per agent (`1..=64`, default `4`).
    #[serde(default = "default_max_concurrent_per_agent")]
    pub max_concurrent_per_agent: usize,
    /// Maximum concurrent active child operations per session (`1..=64`, default `4`).
    #[serde(default = "default_max_concurrent_per_session")]
    pub max_concurrent_per_session: usize,
    /// Maximum automatic idle wakeups per agent per user cycle (`1..=128`, default `16`).
    #[serde(default = "default_max_auto_wakeups")]
    pub max_auto_wakeups: usize,
    /// Debounce window in milliseconds while finite siblings run (`0..=5000`, default `50`).
    #[serde(default = "default_sibling_debounce_ms")]
    pub sibling_debounce_ms: u64,
    /// Default subagent operation timeout in seconds (`1..=86400`, default `600`).
    #[serde(default = "default_timeout_secs")]
    pub default_timeout_secs: u64,
}

impl Default for CoordinatorSettings {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_DELEGATION_MAX_DEPTH,
            max_concurrent_per_agent: DEFAULT_AGENT_CONCURRENCY,
            max_concurrent_per_session: DEFAULT_SESSION_AGENT_CONCURRENCY,
            max_auto_wakeups: DEFAULT_AGENT_AUTO_WAKEUPS,
            sibling_debounce_ms: DEFAULT_AGENT_SIBLING_DEBOUNCE_MS,
            default_timeout_secs: DEFAULT_OPERATION_TIMEOUT_SECS,
        }
    }
}

impl CoordinatorSettings {
    /// Sibling debounce window as a [`std::time::Duration`].
    pub const fn sibling_debounce(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.sibling_debounce_ms)
    }

    /// Minimum retained-work capacity required so one initial user submission plus up to
    /// `max_auto_wakeups` reactive wakeups remain inspectable until convergence completes.
    pub const fn min_retained_work_capacity(&self) -> usize {
        let needed = self.max_auto_wakeups.saturating_add(1);
        let floor = DEFAULT_AGENT_AUTO_WAKEUPS + 1;
        if needed > floor { needed } else { floor }
    }

    /// Default retained-work capacity when neither `--capacity` nor `profile.capacity` is set.
    ///
    /// Persistent sessions default to [`DEFAULT_PERSISTENT_RETAINED_WORK_CAPACITY`] (`256`,
    /// bounded below by [`Self::min_retained_work_capacity`]); transient runs stay bounded to
    /// [`Self::min_retained_work_capacity`].
    pub const fn default_retained_work_capacity(&self, persistent: bool) -> usize {
        let min = self.min_retained_work_capacity();
        if persistent && DEFAULT_PERSISTENT_RETAINED_WORK_CAPACITY > min {
            DEFAULT_PERSISTENT_RETAINED_WORK_CAPACITY
        } else {
            min
        }
    }

    /// Reject settings outside supported floors/ceilings or with inverted concurrency limits.
    pub fn validate(&self) -> Result<(), DefinitionError> {
        if !(MIN_DELEGATION_DEPTH..=MAX_DELEGATION_DEPTH).contains(&self.max_depth)
            || !(MIN_AGENT_CONCURRENCY..=MAX_AGENT_CONCURRENCY)
                .contains(&self.max_concurrent_per_agent)
            || !(MIN_SESSION_AGENT_CONCURRENCY..=MAX_SESSION_AGENT_CONCURRENCY)
                .contains(&self.max_concurrent_per_session)
            || self.max_concurrent_per_agent > self.max_concurrent_per_session
            || !(MIN_AGENT_AUTO_WAKEUPS..=MAX_AGENT_AUTO_WAKEUPS).contains(&self.max_auto_wakeups)
            || !(MIN_AGENT_SIBLING_DEBOUNCE_MS..=MAX_AGENT_SIBLING_DEBOUNCE_MS)
                .contains(&self.sibling_debounce_ms)
            || !(MIN_AGENT_TIMEOUT_SECS..=MAX_AGENT_TIMEOUT_SECS)
                .contains(&self.default_timeout_secs)
        {
            return Err(DefinitionError::InvalidAgentSettings);
        }
        Ok(())
    }
}

const fn default_max_depth() -> u32 {
    DEFAULT_DELEGATION_MAX_DEPTH
}

const fn default_max_concurrent_per_agent() -> usize {
    DEFAULT_AGENT_CONCURRENCY
}

const fn default_max_concurrent_per_session() -> usize {
    DEFAULT_SESSION_AGENT_CONCURRENCY
}

const fn default_max_auto_wakeups() -> usize {
    DEFAULT_AGENT_AUTO_WAKEUPS
}

const fn default_sibling_debounce_ms() -> u64 {
    DEFAULT_AGENT_SIBLING_DEBOUNCE_MS
}

const fn default_timeout_secs() -> u64 {
    DEFAULT_OPERATION_TIMEOUT_SECS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_bounds_are_stable() {
        let settings = CoordinatorSettings::default();
        assert_eq!(settings.max_depth, 1);
        assert_eq!(settings.max_concurrent_per_agent, 4);
        assert_eq!(settings.max_concurrent_per_session, 4);
        assert_eq!(settings.max_auto_wakeups, 16);
        assert_eq!(settings.sibling_debounce_ms, 50);
        assert_eq!(
            settings.sibling_debounce(),
            std::time::Duration::from_millis(50)
        );
        assert_eq!(settings.min_retained_work_capacity(), 17);
        assert_eq!(settings.default_retained_work_capacity(false), 17);
        assert_eq!(settings.default_retained_work_capacity(true), 256);
        assert_eq!(settings.default_timeout_secs, 600);
        assert!(settings.validate().is_ok());

        let max_bounds = CoordinatorSettings {
            max_depth: MAX_DELEGATION_DEPTH,
            max_concurrent_per_agent: MAX_AGENT_CONCURRENCY,
            max_concurrent_per_session: MAX_SESSION_AGENT_CONCURRENCY,
            max_auto_wakeups: MAX_AGENT_AUTO_WAKEUPS,
            sibling_debounce_ms: MAX_AGENT_SIBLING_DEBOUNCE_MS,
            default_timeout_secs: MAX_AGENT_TIMEOUT_SECS,
        };
        assert!(max_bounds.validate().is_ok());
        assert_eq!(
            max_bounds.min_retained_work_capacity(),
            MAX_AGENT_AUTO_WAKEUPS + 1
        );
        let low_wakeups = CoordinatorSettings {
            max_auto_wakeups: 4,
            ..CoordinatorSettings::default()
        };
        assert_eq!(low_wakeups.min_retained_work_capacity(), 17);

        let min_bounds = CoordinatorSettings {
            max_depth: MIN_DELEGATION_DEPTH,
            max_concurrent_per_agent: MIN_AGENT_CONCURRENCY,
            max_concurrent_per_session: MIN_SESSION_AGENT_CONCURRENCY,
            max_auto_wakeups: MIN_AGENT_AUTO_WAKEUPS,
            sibling_debounce_ms: MIN_AGENT_SIBLING_DEBOUNCE_MS,
            default_timeout_secs: MIN_AGENT_TIMEOUT_SECS,
        };
        assert!(min_bounds.validate().is_ok());
    }

    #[test]
    fn invalid_bounds_and_inverted_concurrency_are_rejected() {
        let invalid = [
            CoordinatorSettings {
                max_depth: 0,
                ..Default::default()
            },
            CoordinatorSettings {
                max_depth: MAX_DELEGATION_DEPTH + 1,
                ..Default::default()
            },
            CoordinatorSettings {
                max_concurrent_per_agent: 0,
                ..Default::default()
            },
            CoordinatorSettings {
                max_concurrent_per_agent: 8,
                max_concurrent_per_session: 4,
                ..Default::default()
            },
            CoordinatorSettings {
                max_concurrent_per_session: MAX_SESSION_AGENT_CONCURRENCY + 1,
                ..Default::default()
            },
            CoordinatorSettings {
                max_auto_wakeups: 0,
                ..Default::default()
            },
            CoordinatorSettings {
                max_auto_wakeups: MAX_AGENT_AUTO_WAKEUPS + 1,
                ..Default::default()
            },
            CoordinatorSettings {
                sibling_debounce_ms: MAX_AGENT_SIBLING_DEBOUNCE_MS + 1,
                ..Default::default()
            },
            CoordinatorSettings {
                default_timeout_secs: 0,
                ..Default::default()
            },
            CoordinatorSettings {
                default_timeout_secs: MAX_AGENT_TIMEOUT_SECS + 1,
                ..Default::default()
            },
        ];
        for case in invalid {
            assert_eq!(case.validate(), Err(DefinitionError::InvalidAgentSettings));
        }
    }
}
