//! Resolve fixed definitions into runtime resources; never persist plaintext keys.

mod active_tasks;
mod agent_resources;
mod compaction_support;
mod gateway;
mod media_resolver;
mod model_slot;
pub(crate) mod preparer;
mod provider;
mod resources;
mod retry;
mod run_options;
mod sandbox_warmup;
mod tool_search;
mod web_search;
mod workspace_binding;

pub(crate) use active_tasks::ActiveTasksAdapter;
#[cfg(test)]
pub(crate) use agent_resources::AgentLifecycleSlots;
pub(crate) use agent_resources::AssembledAgentResources;
pub(crate) use compaction_support::{UsageHubLastCallClock, resolve_persisted_anchor};
pub use gateway::{AssemblyError, CredentialUnavailableReason};
pub(crate) use media_resolver::MediaVaultResolver;
pub(crate) use model_slot::RuntimeModelSlot;
pub(crate) use provider::{AssembledSession, assemble};
pub(crate) use resources::{LiveWebSearchRuntime, SessionResources};
pub(crate) use retry::StreamRetryHook;
pub(crate) use run_options::SessionDefinitionRuntimeExt;

#[cfg(test)]
mod compaction_tests;
#[cfg(test)]
mod retry_tests;
#[cfg(test)]
mod tests;
