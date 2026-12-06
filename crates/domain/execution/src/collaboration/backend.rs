//! Hexagonal port and pure request/outcome DTOs for multi-agent collaboration tools.

use crate::events::{
    AgentInteraction, OnParentComplete, OperationExecutionMode, OperationStatus, Utf8PageSlice,
};
use async_trait::async_trait;
use causa::kernel::CancellationToken;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use tars_catalog::agents::AgentPreset;
use tars_kernel::definition::{ChildNarrowingRequest, ModelProfile, SessionDefinition};
use tars_kernel::policy::PermissionMode;

/// Request to spawn a new child agent and admit its initial operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnAgentRequest {
    /// Canonical identifier of the calling agent.
    pub caller_agent_id: String,
    /// Optional calling operation identifier; `None` when called from a root turn.
    pub caller_operation_id: Option<String>,
    /// Optional source `ToolCall` block identifier for idempotent deduplication.
    pub source_block_id: Option<String>,
    /// Human-readable agent name.
    pub name: String,
    /// Optional preset name from which the agent was created.
    pub preset_name: Option<String>,
    /// Optional frozen system role prompt prepended to the child's initial Context.
    pub role_prompt: Option<String>,
    /// Initial user prompt to submit to the child agent.
    pub prompt: String,
    /// Monotonic capability and permission narrowing bounds (`child <= parent`).
    pub narrowing: ChildNarrowingRequest,
    /// Interaction lifetime policy (`SingleWork` or `Reusable`).
    pub interaction: AgentInteraction,
    /// Whether the caller awaits completion (`Sync`) or returns immediately (`Background`).
    pub execution_mode: OperationExecutionMode,
    /// Policy applied to this operation if its parent completes normally.
    pub on_parent_complete: OnParentComplete,
    /// Optional operation timeout override in seconds (`<= parent` when parent sets one).
    pub timeout_secs: Option<u64>,
    /// Optional model round ceiling override (`<= parent.max_model_rounds`).
    pub max_rounds: Option<u32>,
    /// Optional coalescing key attached to background completion notifications.
    pub coalesce_key: Option<String>,
}

/// Request to send follow-up instructions to an existing `Reusable` idle agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageAgentRequest {
    /// Canonical identifier of the calling agent.
    pub caller_agent_id: String,
    /// Optional calling operation identifier; `None` when called from a root turn.
    pub caller_operation_id: Option<String>,
    /// Optional source `ToolCall` block identifier for idempotent deduplication.
    pub source_block_id: Option<String>,
    /// Canonical identifier of the target `Reusable` agent.
    pub target_agent_id: String,
    /// Follow-up prompt to submit to the target agent.
    pub prompt: String,
    /// Whether the caller awaits completion (`Sync`) or returns immediately (`Background`).
    pub execution_mode: OperationExecutionMode,
    /// Policy applied to this operation if its parent completes normally.
    pub on_parent_complete: OnParentComplete,
    /// Optional operation timeout override in seconds (`<= parent` and `<= target` bounds).
    pub timeout_secs: Option<u64>,
    /// Optional model round ceiling override (`<= caller` and `<= target` bounds).
    pub max_rounds: Option<u32>,
    /// Optional coalescing key attached to background completion notifications.
    pub coalesce_key: Option<String>,
}

/// Immediate admission receipt returned for background operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationReceipt {
    /// Canonical identifier of the target agent executing the operation.
    pub agent_id: String,
    /// Canonical identifier of the admitted operation.
    pub operation_id: String,
    /// Operation status at admission or replay.
    pub status: OperationStatus,
    /// Whether this receipt came from idempotent source-block deduplication replay.
    pub replayed: bool,
}

/// Terminal archived outcome of a completed, cancelled, or failed operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationOutcome {
    /// Canonical identifier of the target agent that executed the operation.
    pub agent_id: String,
    /// Canonical identifier of the operation.
    pub operation_id: String,
    /// Terminal lifecycle status.
    pub status: OperationStatus,
    /// Full archived output text produced by the operation, if any.
    pub result_text: Option<String>,
    /// Total UTF-8 byte length of `result_text` (`0` when `None`).
    pub result_bytes: usize,
    /// Optional error message when the operation did not complete normally.
    pub error: Option<String>,
}

/// Result returned when spawning or messaging a child agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnAgentOutcome {
    /// Returned immediately for `OperationExecutionMode::Background`.
    Background(OperationReceipt),
    /// Returned after operation settlement for `OperationExecutionMode::Sync`.
    Completed(OperationOutcome),
}

/// Read-only paginated output view returned by `read_agent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadAgentResult {
    /// Queried operation identifier.
    pub operation_id: String,
    /// Target agent identifier that owns this operation.
    pub target_agent_id: String,
    /// Current operation lifecycle status.
    pub status: OperationStatus,
    /// UTF-8 safe page slice of the archived output text.
    pub page: Utf8PageSlice,
    /// Optional archived error detail if the operation failed or faulted.
    pub error: Option<String>,
}

/// Failure category returned by [`CollaborationBackend`] and mapped directly to `ToolResultStatus`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CollaborationError {
    /// Caller-cancelled operation (`ToolResultStatus::Cancelled`).
    Cancelled(String),
    /// Policy, schema, capability, or validation rejection (`ToolResultStatus::Rejected`).
    Rejected(String),
    /// Coordinator/storage failure or unavailable runtime (`ToolResultStatus::Failed`).
    Failed(String),
}

impl fmt::Display for CollaborationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled(msg) | Self::Rejected(msg) | Self::Failed(msg) => f.write_str(msg),
        }
    }
}

/// Resolved preset, caller bounds, and profile table needed to narrow a child spawn request.
#[derive(Clone, Debug)]
pub struct CallerSpawnContext {
    /// Validated target agent preset.
    pub preset: AgentPreset,
    /// Effective definition of the calling agent.
    pub caller_definition: SessionDefinition,
    /// Active live permission mode of the calling agent.
    pub caller_live_mode: PermissionMode,
    /// Configured model profiles available for preset/argument resolution.
    pub model_profiles: Arc<BTreeMap<String, ModelProfile>>,
    /// Whether `ask_user` is enabled on the calling agent.
    pub caller_permits_ask_user: bool,
}

/// Domain port implemented by `SessionCoordinator` to serve the 4 collaboration tools.
#[async_trait]
pub trait CollaborationBackend: Send + Sync {
    /// Resolve `preset_name` together with the calling agent's live narrowing bounds.
    fn resolve_caller_spawn_context(
        &self,
        caller_agent_id: &str,
        preset_name: &str,
    ) -> Result<CallerSpawnContext, CollaborationError>;

    /// Spawn a narrowed child agent and enqueue its initial operation.
    async fn spawn_agent(
        &self,
        req: SpawnAgentRequest,
        cancel: CancellationToken,
    ) -> Result<SpawnAgentOutcome, CollaborationError>;

    /// Deliver follow-up instructions to an existing `Reusable` child agent.
    async fn message_agent(
        &self,
        req: MessageAgentRequest,
        cancel: CancellationToken,
    ) -> Result<SpawnAgentOutcome, CollaborationError>;

    /// Read one UTF-8-aligned page of an operation's archived output.
    async fn read_agent(
        &self,
        operation_id: &str,
        offset_bytes: usize,
        limit_bytes: usize,
    ) -> Result<ReadAgentResult, CollaborationError>;

    /// Cooperatively cancel `operation_id` and any active child operations.
    async fn cancel_agent(
        &self,
        operation_id: &str,
    ) -> Result<OperationOutcome, CollaborationError>;
}
