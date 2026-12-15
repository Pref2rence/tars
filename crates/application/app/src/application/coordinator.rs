//! Multi-agent session coordinator, event-driven scheduling loop, and public request/outcome types.

mod admission_message;
mod admission_spawn;
mod admission_storage;
mod agent_materials;
mod child_assembly;
mod delivery;
mod directory;
mod engine;
mod execution;
mod fingerprint;
mod outbox;
mod port_impl;
mod restore;
mod scheduler;
mod shell_hooks;
mod state;
mod types;

pub(crate) use port_impl::EntryCollaborationBackend;
pub(super) use restore::RestoredOperations;
pub(super) use state::SessionCoordinator;
pub(in crate::application) use state::{
    PendingOperationSettlement, PendingReactiveAdmit, QueuedOutbox,
};
pub use types::{
    CoordinatorError, CoordinatorSettings, DEFAULT_OPERATION_TIMEOUT_SECS, MessageAgentRequest,
    OperationOutcome, OperationReceipt, ReadAgentResult, SpawnAgentRequest,
};

#[cfg(all(test, unix))]
mod slot_probe;

#[cfg(test)]
mod material_tests;
