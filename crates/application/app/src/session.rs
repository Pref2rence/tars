//! Transitional `Session` owner wrapper re-exporting `tars_execution::session` primitives.

mod owner;

pub use owner::Session;
pub(crate) use tars_execution::session::argument_summary;
pub use tars_execution::session::{
    ConversationId, ModelFailure, ProgressUpdate, RetainedWork, RoundTelemetry, SessionConfig,
    SessionError, SessionHandle, SubmitRejection, SubmitRequest, ToolPhase, ToolProgress,
    ToolProgressSnapshot, ToolReporter, WorkObservation, WorkProgress, WorkReceipt, WorkRef,
    WorkResult, WorkState, WorkerFault,
};

#[cfg(test)]
pub(crate) use tars_execution::session::test_support as progress_tests;
