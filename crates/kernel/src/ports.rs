//! Kernel-level port traits enabling dependency inversion from domain contexts to application wiring.

use crate::definition::{SessionDefinition, SessionModelOverride};
use crate::policy::PermissionDecision;
use causa::kernel::{InvocationId, ToolCallContext, ToolResultStatus};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Optional callback invoked right before a mid-stream retry starts its next attempt.
pub type StreamRetryHook = Arc<dyn Fn(&InvocationId) + Send + Sync>;

/// Read-only view of the live effective model configuration for an agent unit.
///
/// Implemented by the assembly layer's `RuntimeModelSlot` so runtime reminders
/// and prompt preparation inspect active model overrides without depending on
/// `tars-app`.
pub trait EffectiveModelReader: Send + Sync {
    /// Return the current effective [`SessionDefinition`] after applying any runtime model override.
    fn effective_definition(&self) -> SessionDefinition;

    /// Return the active [`SessionModelOverride`], if a runtime model switch occurred.
    fn model_override(&self) -> Option<SessionModelOverride>;
}

/// Failure awaiting a supervised blocking operation submitted through [`ToolProgressPort`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("supervised blocking task panicked or was cancelled")]
pub struct BlockingTaskError;

/// Type-erased synchronous job accepted by [`ToolProgressPort::spawn_blocking_erased`].
pub type BoxedBlockingJob = Box<dyn FnOnce() + Send + 'static>;

/// Pinned future resolving once a supervised blocking job settles.
pub type BoxedBlockingJoin = Pin<Box<dyn Future<Output = Result<(), BlockingTaskError>> + Send>>;

/// Domain port for reporting tool execution lifecycle stages and supervising blocking work.
///
/// Implemented by the session progress tracker (`ToolReporter`) so domain contexts
/// such as `tars-catalog` and `tars-governance` observe progress without depending on
/// session internals.
pub trait ToolProgressPort: Send + Sync {
    /// Report a tool call as waiting on admission or confirmation.
    fn waiting(&self, call: &ToolCallContext);

    /// Report a tool call as actively running.
    fn running(&self, call: &ToolCallContext);

    /// Report that a tool call produced its payload with `status`.
    fn returned(&self, call: &ToolCallContext, status: ToolResultStatus);

    /// Record the pre-dispatch permission decision evaluated for a tool call.
    fn record_permission_decision(
        &self,
        call: &ToolCallContext,
        invocation: &InvocationId,
        decision: PermissionDecision,
    );

    /// Broadcast an advisory compaction lifecycle observation for a logical invocation.
    fn compaction(
        &self,
        _invocation: &InvocationId,
        _progress: crate::history::CompactionProgress,
    ) {
    }

    /// Schedule a synchronous closure on the progress supervisor's blocking pool.
    fn spawn_blocking_erased(&self, operation: BoxedBlockingJob) -> BoxedBlockingJoin;
}

/// Schedule a typed blocking operation through [`ToolProgressPort`] and await its result.
///
/// Starts `operation` eagerly via [`ToolProgressPort::spawn_blocking_erased`] before
/// returning a `'static` future so callers can select on cancellation without borrowing
/// `port` across `.await`.
pub fn spawn_supervised_blocking<F, R>(
    port: &dyn ToolProgressPort,
    operation: F,
) -> impl Future<Output = Result<R, BlockingTaskError>> + Send + 'static
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let join = port.spawn_blocking_erased(Box::new(move || {
        let _ = tx.send(operation());
    }));
    async move {
        join.await?;
        rx.recv().map_err(|_| BlockingTaskError)
    }
}
