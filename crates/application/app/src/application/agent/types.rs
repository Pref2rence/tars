//! Public and internal domain types for homogeneous session agents.

use tars_execution::events::AgentInteraction;
use tars_execution::usage::SessionUsage;
use tars_kernel::definition::SessionDefinition;

/// Frozen identity and effective execution definition of one agent inside a session.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentDescriptor {
    /// Canonical UUIDv7 identifier of this agent (equals `session_id` for the entry agent).
    pub agent_id: String,
    /// Display name of this agent (for example, `"main"` or `"explore"`).
    pub name: String,
    /// Optional preset name from which this agent was spawned.
    pub preset_name: Option<String>,
    /// Interaction lifetime policy (`single_work` or `reusable`).
    pub interaction: AgentInteraction,
    /// Frozen, capability-narrowed execution definition.
    pub definition: SessionDefinition,
    /// Optional frozen system role prompt prepended on creation.
    pub role_prompt: Option<String>,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: u64,
}

/// Point-in-time read-only status snapshot of one agent inside a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSnapshot {
    /// Canonical agent identifier.
    pub agent_id: String,
    /// Display name of the agent.
    pub name: String,
    /// Optional preset name from which the agent was created.
    pub preset_name: Option<String>,
    /// Interaction lifetime policy (`single_work` or `reusable`).
    pub interaction: AgentInteraction,
    /// Current persisted `agents.material_revision`.
    pub material_revision: u64,
    /// Current in-memory material generation for optimistic concurrency edits.
    pub generation: u64,
    /// Active operation identifier if the agent is currently executing, otherwise `None`.
    pub active_operation_id: Option<String>,
    /// Number of unconsumed pending `agent_events` in this agent's causal mailbox.
    pub pending_inbox_count: usize,
    /// Whether this agent can currently be assembled and executed.
    pub executable: bool,
    /// Last assembly failure recorded for this agent (for example, missing credentials).
    pub assembly_error: Option<String>,
    /// Cumulative model usage totals for this agent.
    pub usage: SessionUsage,
}
