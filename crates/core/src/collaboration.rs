//! Pure event-driven 4-tool multi-agent collaboration surface.

#[cfg(test)]
mod tests;

pub use tars_execution::collaboration::{
    CANCEL_AGENT_TOOL_NAME, CollaborationBackend, CollaborationError, MESSAGE_AGENT_TOOL_NAME,
    READ_AGENT_TOOL_NAME, SPAWN_AGENT_TOOL_NAME, collaboration_tool_definitions,
};
pub(crate) use tars_execution::collaboration::{CollaborationContext, collaboration_tools};
