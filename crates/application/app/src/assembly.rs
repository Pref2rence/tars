//! Resolve fixed definitions into runtime resources; never persist plaintext keys.

mod agent_resources;
mod gateway;
mod model_slot;
pub(crate) mod preparer;
mod provider;
mod resources;
mod retry;
mod sandbox_warmup;
mod workspace_binding;

#[cfg(test)]
pub(crate) use agent_resources::AgentLifecycleSlots;
pub(crate) use agent_resources::AssembledAgentResources;
#[cfg(test)]
pub(crate) use gateway::protocol_gateway;
pub use gateway::{AssemblyError, CredentialUnavailableReason};
pub(crate) use model_slot::RuntimeModelSlot;
pub(crate) use provider::{AssembledSession, assemble};
pub(crate) use resources::SessionResources;
pub(crate) use retry::StreamRetryHook;

#[cfg(test)]
mod retry_tests;
#[cfg(test)]
mod tests;
