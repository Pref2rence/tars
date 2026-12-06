//! Sandboxed read-only JavaScript orchestration (`run_code`) powered by `rquickjs`.
//!
//! Each `run_code` call executes a fresh, stateless ES2020 async script inside a
//! dedicated `rquickjs::AsyncRuntime` / `AsyncContext` hosted on a blocking thread
//! with a single-threaded Tokio runtime and `LocalSet`. Read-only subcalls bridge
//! back to the outer Tokio runtime and reuse the session's real
//! [`WorkspaceTools`](tars_tools::execute::WorkspaceTools) and
//! [`RecallTool`](tars_context::compact::RecallTool) implementations without
//! emitting `ToolReporter` snapshots or triggering inner compaction spills.

pub mod host;
#[cfg(any(test, feature = "test-support"))]
pub mod sandbox;
#[cfg(not(any(test, feature = "test-support")))]
mod sandbox;
pub mod tool;

pub use host::{
    BuiltinBindings, ReadOnlySubcallProvider, SandboxToolDescriptor, SandboxToolSummary,
    SubcallError, SubcallHost, SubcallStats,
};
pub use tool::{MAX_CODE_BYTES, RunCodeTool, run_code_tool_definition};
