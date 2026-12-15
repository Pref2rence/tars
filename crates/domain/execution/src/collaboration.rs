//! Pure event-driven 4-tool multi-agent collaboration surface.
//!
//! Exposes `spawn_agent`, `message_agent`, `read_agent`, and `cancel_agent`
//! backed by [`CollaborationBackend`], with trusted runtime caller binding
//! and zero polling tools (`wait_agent`/`agent_catalog`/`agent_list`).

mod backend;
mod definitions;
mod tools;

pub use backend::{
    CallerSpawnContext, CollaborationBackend, CollaborationError, MessageAgentRequest,
    OperationOutcome, OperationReceipt, ReadAgentResult, SpawnAgentRequest,
};
pub use definitions::{
    CANCEL_AGENT_TOOL_NAME, MESSAGE_AGENT_TOOL_NAME, READ_AGENT_TOOL_NAME, SPAWN_AGENT_TOOL_NAME,
    collaboration_tool_definitions,
};
pub use tools::{CollaborationContext, collaboration_tools};

#[cfg(test)]
mod tests;
