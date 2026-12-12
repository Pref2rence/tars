//! Single-owner conversation materials with retained, supervised work records.
//!
//! [`TurnEngine`] owns one agent's active [`causa::kernel::Context`], work admission
//! idempotency, bounded observation broadcast, and Causa turn supervision without
//! embedding external subsystem locators.

mod engine;
mod failure;
mod handle;
mod progress;
mod state;
mod tool_progress;
mod types;
mod worker;

pub use engine::{TurnEngine, WorkLifecycleHook};
pub use failure::ModelFailure;
pub use handle::SessionHandle;
pub use tool_progress::{
    ToolPhase, ToolProgress, ToolProgressSnapshot, ToolReporter, argument_summary,
};
pub use types::{
    ConversationId, ProgressUpdate, RetainedWork, RoundTelemetry, SessionConfig, SessionError,
    SubmitRejection, SubmitRequest, WorkObservation, WorkProgress, WorkReceipt, WorkRef,
    WorkResult, WorkState, WorkerFault,
};

#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
mod progress_tests;
