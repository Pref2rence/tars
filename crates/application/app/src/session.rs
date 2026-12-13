//! Execution session primitives re-exported from `tars_execution::session`.

pub(crate) use tars_execution::session::argument_summary;
pub use tars_execution::session::{
    ConversationId, ModelFailure, ProgressUpdate, RetainedWork, RoundTelemetry, SessionConfig,
    SessionError, SessionHandle, SubmitRejection, SubmitRequest, ToolPhase, ToolProgress,
    ToolProgressSnapshot, ToolReporter, TurnEngine, WorkLifecycleHook, WorkObservation,
    WorkProgress, WorkReceipt, WorkRef, WorkResult, WorkState, WorkerFault,
};

#[cfg(test)]
pub(crate) use tars_execution::session::test_support as progress_tests;
