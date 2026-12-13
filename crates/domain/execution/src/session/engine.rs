//! Slim single-agent [`TurnEngine`] managing conversation materials, work supervision, and Causa runs.

use super::handle::SessionHandle;
use super::state::{Shared, State};
use super::tool_progress::ToolReporter;
use super::types::*;
use crate::usage::UsageHub;
use causa::kernel::{CallControl, Context, ContextBlock, ToolBatch, TurnId};
use causa::runtime::{TurnRunOptions, TurnRunner};
use std::collections::HashMap;
use std::error::Error;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tars_kernel::ports::StreamRetryHook;

/// Optional lifecycle observer invoked by [`TurnEngine`] at admission, worker start, and settlement.
///
/// Allows higher application/context layers to coordinate compaction inputs,
/// protected blocks, and per-work reminder budgets without coupling subsystem
/// locators onto [`TurnEngine`].
pub trait WorkLifecycleHook: Send + Sync {
    /// Invoked synchronously right after a work's original input blocks commit into [`Context`].
    fn on_work_admitted(&self, _blocks: &[ContextBlock]) {}

    /// Invoked on the worker task once assembly finishes and execution limits are known.
    fn on_work_started(&self, _max_model_rounds: u32, _max_tool_calls: u32) {}

    /// Invoked during work settlement right before the terminal state becomes visible.
    fn on_work_finished(&self, _context_window_exceeded: bool) {}
}

/// Pure turn execution owner for one conversation's current materials.
pub struct TurnEngine {
    pub(super) shared: Arc<Shared>,
    standard_builtin_repair: bool,
}

impl TurnEngine {
    /// Construct a [`TurnEngine`] without tool reporter wiring, worker creation, or history recovery.
    pub fn new<F, Fut>(
        conversation_id: ConversationId,
        context: Context,
        assemble: F,
        config: SessionConfig,
    ) -> Self
    where
        F: Fn(WorkRef, CallControl) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(Arc<TurnRunner>, TurnRunOptions), Box<dyn Error + Send + Sync>>>
            + Send
            + 'static,
    {
        Self::new_with_tools(
            conversation_id,
            context,
            move |work, control, _| assemble(work, control),
            config,
        )
    }

    /// Construct a [`TurnEngine`] whose per-work assembly receives a bound [`ToolReporter`].
    pub fn new_with_tools<F, Fut>(
        conversation_id: ConversationId,
        context: Context,
        assemble: F,
        config: SessionConfig,
    ) -> Self
    where
        F: Fn(WorkRef, CallControl, ToolReporter) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(Arc<TurnRunner>, TurnRunOptions), Box<dyn Error + Send + Sync>>>
            + Send
            + 'static,
    {
        Self {
            standard_builtin_repair: false,
            shared: Arc::new(Shared {
                conversation_id,
                state: Mutex::new(State {
                    context: Some(context),
                    active: None,
                    closed: false,
                    faulted: false,
                    records: HashMap::new(),
                    keys: HashMap::new(),
                    claims_revision: 0,
                }),
                assemble: Arc::new(move |work, control, reporter| {
                    Box::pin(assemble(work, control, reporter))
                }),
                config,
                candidate: Arc::new(|| TurnId::new(uuid::Uuid::now_v7().to_string())),
                progress: tokio::sync::broadcast::channel(super::progress::PROGRESS_CAPACITY).0,
                usage: Arc::new(UsageHub::new()),
                lifecycle_hook: None,
                preview_reset_slot: None,
            }),
        }
    }

    /// Attach a shared [`WorkLifecycleHook`] before any handle is cloned.
    pub fn with_lifecycle_hook(mut self, hook: Arc<dyn WorkLifecycleHook>) -> Self {
        Arc::get_mut(&mut self.shared)
            .expect("attach lifecycle hook before cloning handles")
            .lifecycle_hook = Some(hook);
        self
    }

    /// Attach the shared slot used to re-emit `ProgressUpdate::ModelStarted`
    /// when a retry gateway starts a mid-stream retry attempt.
    pub fn with_preview_reset_slot(mut self, slot: Arc<Mutex<Option<StreamRetryHook>>>) -> Self {
        Arc::get_mut(&mut self.shared)
            .expect("attach preview reset slot before cloning handles")
            .preview_reset_slot = Some(slot);
        self
    }

    /// Attach the session-wide [`UsageHub`] before any handle is cloned.
    pub fn with_usage(mut self, usage: Arc<UsageHub>) -> Self {
        Arc::get_mut(&mut self.shared)
            .expect("attach usage before cloning handles")
            .usage = usage;
        self
    }

    /// Snapshot cumulative model usage tracked by this engine's [`UsageHub`].
    pub fn session_usage(&self) -> crate::usage::SessionUsage {
        self.shared.usage.snapshot()
    }

    /// Look up usage statistics for a specific retained work.
    pub fn work_usage(&self, work: &WorkRef) -> Option<crate::usage::WorkUsage> {
        self.handle().work_usage(work)
    }

    /// Clone a handle with admission, observation, cancellation, and retained-work access.
    pub fn handle(&self) -> SessionHandle {
        SessionHandle {
            shared: self.shared.clone(),
        }
    }

    /// Mark that this engine was assembled via reviewed application assembly and can use builtin repair.
    pub fn allow_builtin_repair(mut self) -> Self {
        self.standard_builtin_repair = true;
        self
    }

    /// Number of retained works, including terminal and unread ones.
    pub fn retained_count(&self) -> usize {
        self.shared.lock().records.len()
    }

    /// Release facts for every retained work, oldest first.
    pub fn retained(&self) -> Vec<RetainedWork> {
        self.handle().retained()
    }

    /// Current monotonic claims revision counter incremented on batch claims and record forgetting.
    pub fn claims_revision(&self) -> u64 {
        self.shared.lock().claims_revision
    }

    /// Inspect finished work and any unclaimed uncommitted [`ToolBatch`] without consuming it.
    pub fn inspect_uncommitted<R>(
        &self,
        work: &WorkRef,
        inspect: impl FnOnce(bool, &WorkResult, Option<&ToolBatch>) -> R,
    ) -> Result<R, SessionError> {
        let state = self.shared.lock();
        let record = self.shared.record(&state, work)?;
        let WorkState::Finished(result) = record.snapshot().state else {
            return Err(SessionError::NotFinished { work: work.clone() });
        };
        Ok(inspect(
            self.standard_builtin_repair,
            &result,
            state
                .records
                .get(&work.turn_id)
                .expect("retained record")
                .uncommitted
                .as_ref(),
        ))
    }

    /// Read idle materials under the admission lock without mutating [`Context`].
    pub fn inspect_context<R>(&self, f: impl FnOnce(&Context) -> R) -> Result<R, SessionError> {
        let state = self.shared.lock();
        if let Some(work) = &state.active {
            return Err(SessionError::Busy { work: work.clone() });
        }
        let context = state
            .context
            .as_ref()
            .ok_or(SessionError::ContextUnavailable)?;
        if self.shared.state.is_poisoned() {
            return Err(SessionError::Faulted);
        }
        Ok(f(context))
    }

    /// Access idle materials under the admission lock.
    ///
    /// The callback must be short, synchronous, and non-reentrant. Successful edits
    /// are not rolled back by its return value or a panic. A panic poisons the
    /// engine and prevents fresh execution.
    pub fn with_context<R>(
        &mut self,
        f: impl FnOnce(&mut Context) -> R,
    ) -> Result<R, SessionError> {
        let mut state = self.shared.lock();
        if let Some(work) = &state.active {
            return Err(SessionError::Busy { work: work.clone() });
        }
        let context = state
            .context
            .as_mut()
            .ok_or(SessionError::ContextUnavailable)?;
        // Preserve ContextUnavailable as the precise lost-worker diagnosis.
        if self.shared.state.is_poisoned() {
            return Err(SessionError::Faulted);
        }
        Ok(f(context))
    }

    /// Claim the original uncommitted batch once, independently of result `Arc` counts.
    pub fn take_uncommitted_tool_batch(
        &mut self,
        work: &WorkRef,
    ) -> Result<Option<ToolBatch>, SessionError> {
        let mut state = self.shared.lock();
        let record = self.shared.record(&state, work)?;
        if !matches!(record.snapshot().state, WorkState::Finished(_)) {
            return Err(SessionError::NotFinished { work: work.clone() });
        }
        if state
            .records
            .get(&work.turn_id)
            .expect("record located")
            .uncommitted
            .is_some()
        {
            state.claims_revision = state
                .claims_revision
                .checked_add(1)
                .ok_or(SessionError::Faulted)?;
        }
        Ok(state
            .records
            .get_mut(&work.turn_id)
            .expect("record located")
            .uncommitted
            .take())
    }

    /// Explicitly release a terminal record, its key, original input, and unclaimed batch.
    pub fn forget(&mut self, work: &WorkRef) -> Result<(), SessionError> {
        let mut state = self.shared.lock();
        let record = self.shared.record(&state, work)?;
        if !matches!(record.snapshot().state, WorkState::Finished(_)) {
            return Err(SessionError::NotFinished { work: work.clone() });
        }
        state.claims_revision = state
            .claims_revision
            .checked_add(1)
            .ok_or(SessionError::Faulted)?;
        let entry = state.records.remove(&work.turn_id).expect("record located");
        state.keys.remove(&entry.request_key);
        drop(state);
        drop(entry);
        Ok(())
    }

    /// Close new admission, cooperatively cancel active work, and await worker settlement.
    pub async fn shutdown(&mut self) {
        let active = {
            let mut state = self.shared.lock();
            state.closed = true;
            state
                .active
                .as_ref()
                .and_then(|work| self.shared.record(&state, work).ok())
        };
        if let Some(record) = active {
            record.control.cancellation_token().cancel();
            record.wait_finished().await;
        }
    }
}

impl Drop for TurnEngine {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.closed = true;
        if let Some(work) = &state.active
            && let Ok(record) = self.shared.record(&state, work)
        {
            record.control.cancellation_token().cancel();
        }
    }
}

#[cfg(test)]
impl TurnEngine {
    pub(super) fn set_candidate(&mut self, candidate: impl Fn() -> TurnId + Send + Sync + 'static) {
        Arc::get_mut(&mut self.shared)
            .expect("inject before handles")
            .candidate = Arc::new(candidate);
    }
}

/// Type-erased boxed assembly future produced for each admitted work.
pub(super) type BoxedAssemblyFuture = Pin<
    Box<
        dyn Future<Output = Result<(Arc<TurnRunner>, TurnRunOptions), Box<dyn Error + Send + Sync>>>
            + Send,
    >,
>;
