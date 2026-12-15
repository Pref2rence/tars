//! Public request, outcome, configuration, and error types for [`super::SessionCoordinator`].

use crate::application::ApplicationError;
use crate::application::repair::RepairError;
use std::sync::Arc;
use std::time::Duration;
pub use tars_execution::collaboration::{
    MessageAgentRequest, OperationOutcome, OperationReceipt, ReadAgentResult, SpawnAgentRequest,
};
use tars_execution::events::{
    DEFAULT_DELEGATION_MAX_DEPTH, DEFAULT_MAX_ACTIVE_CHILD_OPS_PER_SESSION,
    DEFAULT_MAX_ACTIVE_OPS_PER_AGENT, DEFAULT_MAX_AUTO_WAKEUPS, DEFAULT_SIBLING_DEBOUNCE_MS,
};
use tars_execution::session::SessionError;
use tars_kernel::definition::NarrowingError;
use tars_store_sqlite::StoreError;

pub use tars_kernel::definition::{
    CoordinatorSettings, DEFAULT_OPERATION_TIMEOUT_SECS, MAX_AGENT_AUTO_WAKEUPS,
    MAX_AGENT_CONCURRENCY, MAX_AGENT_SIBLING_DEBOUNCE_MS, MAX_AGENT_TIMEOUT_SECS,
    MAX_DELEGATION_DEPTH, MAX_SESSION_AGENT_CONCURRENCY, MIN_AGENT_AUTO_WAKEUPS,
    MIN_AGENT_CONCURRENCY, MIN_AGENT_SIBLING_DEBOUNCE_MS, MIN_AGENT_TIMEOUT_SECS,
    MIN_DELEGATION_DEPTH, MIN_SESSION_AGENT_CONCURRENCY,
};

/// Resource limits and scheduling parameters for a session's `SessionCoordinator`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoordinatorConfig {
    /// Maximum delegation depth (`operations.depth`) from the entry agent.
    pub max_delegation_depth: u32,
    /// Maximum concurrent active delegated operations initiated by a single agent.
    pub max_active_ops_per_agent: usize,
    /// Maximum concurrent active child operations across a single session.
    pub max_active_child_ops_per_session: usize,
    /// Maximum automatic idle wakeups per agent per user interaction cycle.
    pub max_auto_wakeups: usize,
    /// Debounce window while sibling finite background tasks remain active.
    pub sibling_debounce: Duration,
    /// Default operation timeout in seconds.
    pub default_operation_timeout_secs: u64,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            max_delegation_depth: DEFAULT_DELEGATION_MAX_DEPTH,
            max_active_ops_per_agent: DEFAULT_MAX_ACTIVE_OPS_PER_AGENT,
            max_active_child_ops_per_session: DEFAULT_MAX_ACTIVE_CHILD_OPS_PER_SESSION,
            max_auto_wakeups: DEFAULT_MAX_AUTO_WAKEUPS,
            sibling_debounce: Duration::from_millis(DEFAULT_SIBLING_DEBOUNCE_MS),
            default_operation_timeout_secs: DEFAULT_OPERATION_TIMEOUT_SECS,
        }
    }
}

impl From<CoordinatorSettings> for CoordinatorConfig {
    fn from(settings: CoordinatorSettings) -> Self {
        Self {
            max_delegation_depth: settings.max_depth,
            max_active_ops_per_agent: settings.max_concurrent_per_agent,
            max_active_child_ops_per_session: settings.max_concurrent_per_session,
            max_auto_wakeups: settings.max_auto_wakeups,
            sibling_debounce: Duration::from_millis(settings.sibling_debounce_ms),
            default_operation_timeout_secs: settings.default_timeout_secs,
        }
    }
}

impl CoordinatorConfig {
    pub(crate) fn validate(&self) -> Result<(), ApplicationError> {
        let debounce_ms = u64::try_from(self.sibling_debounce.as_millis())
            .map_err(|_| ApplicationError::InvalidOptions)?;
        if !(MIN_DELEGATION_DEPTH..=MAX_DELEGATION_DEPTH).contains(&self.max_delegation_depth)
            || !(MIN_AGENT_CONCURRENCY..=MAX_AGENT_CONCURRENCY)
                .contains(&self.max_active_ops_per_agent)
            || !(MIN_SESSION_AGENT_CONCURRENCY..=MAX_SESSION_AGENT_CONCURRENCY)
                .contains(&self.max_active_child_ops_per_session)
            || self.max_active_ops_per_agent > self.max_active_child_ops_per_session
            || !(MIN_AGENT_AUTO_WAKEUPS..=MAX_AGENT_AUTO_WAKEUPS).contains(&self.max_auto_wakeups)
            || !(MIN_AGENT_SIBLING_DEBOUNCE_MS..=MAX_AGENT_SIBLING_DEBOUNCE_MS)
                .contains(&debounce_ms)
            || !(MIN_AGENT_TIMEOUT_SECS..=MAX_AGENT_TIMEOUT_SECS)
                .contains(&self.default_operation_timeout_secs)
        {
            return Err(ApplicationError::InvalidOptions);
        }
        Ok(())
    }
}

/// Typed failures produced by multi-agent coordination, admission, isolation, and repair.
#[derive(Clone, Debug, thiserror::Error)]
pub enum CoordinatorError {
    /// Underlying session application lifecycle or admission error.
    #[error(transparent)]
    Application(#[from] ApplicationError),
    /// Capability or permission narrowing (`child <= parent`) failed.
    #[error(transparent)]
    Narrowing(#[from] NarrowingError),
    /// Persistent store failure.
    #[error("session store: {0}")]
    Store(#[from] Arc<StoreError>),
    /// Referenced agent does not exist in this session.
    #[error("unknown agent: {0}")]
    UnknownAgent(String),
    /// Referenced operation does not exist in this session.
    #[error("unknown operation: {0}")]
    UnknownOperation(String),
    /// An agent attempted to delegate to or message itself.
    #[error("agent cannot delegate to or message itself")]
    SelfDelegation,
    /// Delegation or messaging would form a cycle with an ancestor agent.
    #[error("delegation cycle detected")]
    DelegationCycle,
    /// Delegation depth exceeded the configured ceiling.
    #[error("delegation depth {depth} exceeds maximum {max_depth}")]
    DepthExceeded {
        /// Attempted operation depth.
        depth: u32,
        /// Configured session ceiling.
        max_depth: u32,
    },
    /// Caller agent reached its concurrent active delegated operation limit.
    #[error("agent active operation concurrency limit ({limit}) reached")]
    AgentConcurrencyLimit {
        /// Per-caller concurrency limit.
        limit: usize,
    },
    /// Session reached its concurrent active child operation limit.
    #[error("session active child operation concurrency limit ({limit}) reached")]
    SessionConcurrencyLimit {
        /// Session-wide concurrency limit.
        limit: usize,
    },
    /// Delegation prompt exceeded [`tars_execution::events::MAX_PROMPT_BYTES`].
    #[error("prompt size ({bytes} bytes) exceeds limit ({limit} bytes)")]
    PromptTooLarge {
        /// Prompt byte length.
        bytes: usize,
        /// Configured byte limit.
        limit: usize,
    },
    /// Serialized operation input exceeded [`tars_execution::events::MAX_OPERATION_INPUT_BYTES`].
    #[error("operation input size ({bytes} bytes) exceeds limit ({limit} bytes)")]
    InputTooLarge {
        /// Serialized input byte length.
        bytes: usize,
        /// Configured byte limit.
        limit: usize,
    },
    /// Matching `(session_id, parent_operation_id, source_block_id)` had different parameters.
    #[error("deduplication conflict with existing operation {existing_operation_id}")]
    DedupConflict {
        /// Existing operation occupying the source block key.
        existing_operation_id: String,
    },
    /// Target agent has `SingleWork` interaction policy and cannot accept follow-up messages.
    #[error("agent {0} is single_work and does not accept follow-up messages")]
    NotReusable(String),
    /// Target agent is currently busy executing, saving, or compacting.
    #[error("agent {agent_id} is busy with operation {active_operation_id}")]
    AgentBusy {
        /// Target agent identifier.
        agent_id: String,
        /// Active operation or barrier description.
        active_operation_id: String,
    },
    /// Target agent's Context requires structural repair before accepting new work.
    #[error("agent {0} needs repair before accepting new work")]
    AgentNeedsRepair(String),
    /// Caller's frozen capabilities do not cover the target agent's frozen capabilities.
    #[error("caller capabilities cannot invoke target agent: {0}")]
    CapabilityMismatch(String),
    /// `caller_operation_id` belongs to a different agent than `caller_agent_id`.
    #[error("operation belongs to agent {expected_agent_id}, not {actual_agent_id}")]
    CrossAgentOperation {
        /// Actual target agent of the operation.
        expected_agent_id: String,
        /// Supplied caller agent identifier.
        actual_agent_id: String,
    },
    /// Coordinated operation or waiter was cancelled.
    #[error("operation cancelled")]
    Cancelled,
}

impl From<StoreError> for CoordinatorError {
    fn from(error: StoreError) -> Self {
        Self::Store(Arc::new(error))
    }
}

impl From<SessionError> for CoordinatorError {
    fn from(error: SessionError) -> Self {
        Self::Application(ApplicationError::Session(error))
    }
}

impl From<RepairError> for CoordinatorError {
    fn from(error: RepairError) -> Self {
        Self::Application(ApplicationError::Repair(error))
    }
}
