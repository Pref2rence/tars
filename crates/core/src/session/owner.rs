//! Transitional `Session` owner wrapper delegating execution to `tars_execution::session::TurnEngine`.

use std::collections::BTreeSet;
use std::error::Error;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use tars_execution::session::{
    ConversationId, RetainedWork, SessionConfig, SessionError, SessionHandle, ToolReporter,
    TurnEngine, WorkLifecycleHook, WorkRef, WorkResult,
};
use tars_kernel::ports::StreamRetryHook;

#[cfg(test)]
type AfterPrepareHook = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct SessionLifecycleSlots {
    compaction: Mutex<Option<Arc<crate::compact::CompactionRuntime>>>,
    protected_inputs: Mutex<Option<Arc<crate::compact::ProtectedInputs>>>,
    reminder_runtime: Mutex<Option<Arc<crate::reminder::ReminderRuntime>>>,
}

impl WorkLifecycleHook for SessionLifecycleSlots {
    fn on_work_admitted(&self, blocks: &[causa::kernel::ContextBlock]) {
        if let Some(runtime) = self
            .compaction
            .lock()
            .expect("compaction slot lock")
            .as_ref()
        {
            runtime.set_current_work_inputs(blocks);
        }
        if let Some(inputs) = self
            .protected_inputs
            .lock()
            .expect("protected inputs slot lock")
            .as_ref()
        {
            inputs.set(blocks);
        }
    }

    fn on_work_started(&self, max_model_rounds: u32, max_tool_calls: u32) {
        if let Some(reminder) = self
            .reminder_runtime
            .lock()
            .expect("reminder slot lock")
            .as_ref()
        {
            reminder.begin_work(max_model_rounds, max_tool_calls);
        }
    }

    fn on_work_finished(&self, context_window_exceeded: bool) {
        if let Some(inputs) = self
            .protected_inputs
            .lock()
            .expect("protected inputs slot lock")
            .as_ref()
        {
            inputs.clear();
        }
        if let Some(runtime) = self
            .compaction
            .lock()
            .expect("compaction slot lock")
            .as_ref()
        {
            runtime.clear_current_work_inputs();
            if context_window_exceeded {
                // One forced compaction on the session's next round, even with
                // automatic compaction switched off; failure does not retry.
                runtime.request_force();
            }
        }
    }
}

/// Exclusive lifecycle owner for one conversation's current materials.
pub struct Session {
    engine: TurnEngine,
    lifecycle_slots: Arc<SessionLifecycleSlots>,
    mcp: Option<Arc<crate::mcp::McpRuntime>>,
    command_status: Option<crate::sandbox::SandboxStatus>,
    command_runtime: Option<Arc<crate::tools::CommandRuntime>>,
    skill_registry: Arc<RwLock<crate::skills::SkillRegistry>>,
    loaded_skills: Arc<crate::skills::LoadedSkillsState>,
    discovered_instruction_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
    reasoning_effort_override: Arc<RwLock<Option<String>>>,
    runtime_model_slot: Option<Arc<crate::assembly::RuntimeModelSlot>>,
    usage_tracker: Option<Arc<crate::compact::estimate::UsageTracker>>,
    approval_origin_slot: Option<Arc<Mutex<Option<crate::permission::ApprovalOrigin>>>>,
    pub(crate) workspace_tools: Option<Arc<crate::tools::WorkspaceTools>>,
    #[cfg(test)]
    pub(crate) test_before_processors:
        Arc<std::sync::Mutex<Vec<Arc<dyn causa::kernel::ToolBatchProcessor>>>>,
    #[cfg(test)]
    pub(crate) test_after_prepare_hook: Arc<std::sync::Mutex<Option<AfterPrepareHook>>>,
}

impl Session {
    pub(crate) fn with_mcp(mut self, mcp: Arc<crate::mcp::McpRuntime>) -> Self {
        self.mcp = Some(mcp);
        self
    }

    pub(crate) fn with_command_status(mut self, status: crate::sandbox::SandboxStatus) -> Self {
        self.command_status = Some(status);
        self
    }

    pub(crate) fn with_command_runtime(
        mut self,
        runtime: Arc<crate::tools::CommandRuntime>,
    ) -> Self {
        self.command_runtime = Some(runtime);
        self
    }

    pub(crate) fn command_runtime(&self) -> Option<Arc<crate::tools::CommandRuntime>> {
        self.command_runtime.clone()
    }

    pub(crate) fn with_skills(
        mut self,
        skill_registry: Arc<RwLock<crate::skills::SkillRegistry>>,
        loaded_skills: Arc<crate::skills::LoadedSkillsState>,
    ) -> Self {
        self.skill_registry = skill_registry;
        self.loaded_skills = loaded_skills;
        self
    }

    pub(crate) fn skill_registry(&self) -> Arc<RwLock<crate::skills::SkillRegistry>> {
        self.skill_registry.clone()
    }

    pub(crate) fn loaded_skills(&self) -> Arc<crate::skills::LoadedSkillsState> {
        self.loaded_skills.clone()
    }

    pub(crate) fn with_discovered_instruction_dirs(
        mut self,
        dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
    ) -> Self {
        self.discovered_instruction_dirs = dirs;
        self
    }

    pub(crate) fn discovered_instruction_dirs(&self) -> Arc<Mutex<BTreeSet<PathBuf>>> {
        self.discovered_instruction_dirs.clone()
    }

    pub(crate) fn with_reasoning_effort_override(
        mut self,
        slot: Arc<RwLock<Option<String>>>,
    ) -> Self {
        self.reasoning_effort_override = slot;
        self
    }

    pub(crate) fn reasoning_effort_override(&self) -> Arc<RwLock<Option<String>>> {
        self.reasoning_effort_override.clone()
    }

    pub(crate) fn with_runtime_model_slot(
        mut self,
        slot: Arc<crate::assembly::RuntimeModelSlot>,
    ) -> Self {
        self.runtime_model_slot = Some(slot);
        self
    }

    pub(crate) fn runtime_model_slot(&self) -> Option<&Arc<crate::assembly::RuntimeModelSlot>> {
        self.runtime_model_slot.as_ref()
    }

    pub(crate) fn with_usage_tracker(
        mut self,
        tracker: Arc<crate::compact::estimate::UsageTracker>,
    ) -> Self {
        self.usage_tracker = Some(tracker);
        self
    }

    pub(crate) fn reset_prompt_usage(&self) {
        if let Some(tracker) = &self.usage_tracker {
            tracker.reset();
        } else if let Some(compaction) = self.compaction() {
            compaction.usage().reset();
        }
    }

    /// The probed command sandbox captured when this instance was assembled.
    ///
    /// Returns `None` for instances without the command tool and for instances
    /// constructed without assembly (such as test fixtures). The status is
    /// frozen at assembly and does not change while the instance is open.
    pub(crate) fn command_status(&self) -> Option<crate::sandbox::SandboxStatus> {
        self.command_status.clone()
    }

    /// Release the instance's MCP connections so the close path can await them
    /// without holding the application lock.
    pub(crate) fn take_mcp(&mut self) -> Option<Arc<crate::mcp::McpRuntime>> {
        self.mcp.take()
    }

    pub(crate) fn mcp(&self) -> Option<Arc<crate::mcp::McpRuntime>> {
        self.mcp.clone()
    }

    pub(crate) fn mcp_status(&self) -> Vec<crate::McpServerStatus> {
        self.mcp.as_ref().map_or_else(Vec::new, |mcp| mcp.status())
    }

    pub(crate) fn with_approval_origin_slot(
        mut self,
        slot: Arc<Mutex<Option<crate::permission::ApprovalOrigin>>>,
    ) -> Self {
        self.approval_origin_slot = Some(slot);
        self
    }

    pub(crate) fn set_approval_origin(&self, origin: crate::permission::ApprovalOrigin) {
        if let Some(slot) = &self.approval_origin_slot {
            *slot.lock().expect("approval origin slot lock") = Some(origin);
        }
    }

    /// Append an extra before processor after the permission processor during test runs.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn add_test_before_processor(
        &self,
        processor: Arc<dyn causa::kernel::ToolBatchProcessor>,
    ) {
        self.test_before_processors
            .lock()
            .expect("test processors lock")
            .push(processor);
    }

    /// Register a test hook invoked after `prepare` and before live re-decision in `ToolPolicyProcessor`.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_test_after_prepare_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self
            .test_after_prepare_hook
            .lock()
            .expect("test after prepare hook lock") = Some(hook);
    }

    /// Construct without assembly, worker creation, input edits or history recovery.
    pub fn new<F, Fut>(
        conversation_id: ConversationId,
        context: causa::kernel::Context,
        assemble: F,
        config: SessionConfig,
    ) -> Self
    where
        F: Fn(WorkRef, causa::kernel::CallControl) -> Fut + Send + Sync + 'static,
        Fut: Future<
                Output = Result<
                    (
                        Arc<causa::runtime::TurnRunner>,
                        causa::runtime::TurnRunOptions,
                    ),
                    Box<dyn Error + Send + Sync>,
                >,
            > + Send
            + 'static,
    {
        Self::new_with_tools(
            conversation_id,
            context,
            move |work, control, _| assemble(work, control),
            config,
        )
    }

    /// Construct an owner whose per-work assembly receives tool observation and
    /// resource supervision tied to that accepted work.
    pub fn new_with_tools<F, Fut>(
        conversation_id: ConversationId,
        context: causa::kernel::Context,
        assemble: F,
        config: SessionConfig,
    ) -> Self
    where
        F: Fn(WorkRef, causa::kernel::CallControl, ToolReporter) -> Fut + Send + Sync + 'static,
        Fut: Future<
                Output = Result<
                    (
                        Arc<causa::runtime::TurnRunner>,
                        causa::runtime::TurnRunOptions,
                    ),
                    Box<dyn Error + Send + Sync>,
                >,
            > + Send
            + 'static,
    {
        let lifecycle_slots = Arc::new(SessionLifecycleSlots::default());
        let engine = TurnEngine::new_with_tools(conversation_id, context, assemble, config)
            .with_lifecycle_hook(lifecycle_slots.clone());
        Self {
            engine,
            lifecycle_slots,
            mcp: None,
            command_status: None,
            command_runtime: None,
            skill_registry: Arc::new(RwLock::new(crate::skills::SkillRegistry::new())),
            loaded_skills: Arc::new(crate::skills::LoadedSkillsState::new()),
            discovered_instruction_dirs: Arc::new(Mutex::new(BTreeSet::new())),
            reasoning_effort_override: Arc::new(RwLock::new(None)),
            runtime_model_slot: None,
            usage_tracker: None,
            approval_origin_slot: None,
            workspace_tools: None,
            #[cfg(test)]
            test_before_processors: Arc::new(std::sync::Mutex::new(Vec::new())),
            #[cfg(test)]
            test_after_prepare_hook: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Attach the shared slot used to re-emit `ProgressUpdate::ModelStarted`
    /// when `StreamRetryGateway` starts a mid-stream retry attempt.
    pub(crate) fn with_preview_reset_slot(
        mut self,
        slot: Arc<Mutex<Option<StreamRetryHook>>>,
    ) -> Self {
        self.engine = self.engine.with_preview_reset_slot(slot);
        self
    }

    /// Attach the session-wide usage hub before any handle is cloned.
    pub(crate) fn with_usage(mut self, usage: Arc<crate::usage::UsageHub>) -> Self {
        self.engine = self.engine.with_usage(usage);
        self
    }

    /// Cumulative model usage across this session instance.
    pub fn session_usage(&self) -> crate::usage::SessionUsage {
        self.engine.session_usage()
    }

    /// Usage statistics for a specific retained work.
    pub fn work_usage(&self, work: &WorkRef) -> Option<crate::usage::WorkUsage> {
        self.engine.work_usage(work)
    }

    /// Attach the session-wide compaction runtime before any handle is cloned.
    pub(crate) fn with_compaction(
        self,
        compaction: Arc<crate::compact::CompactionRuntime>,
    ) -> Self {
        *self
            .lifecycle_slots
            .compaction
            .lock()
            .expect("compaction slot lock") = Some(compaction);
        self
    }

    /// Attach the session-wide active work input tracker before any handle is cloned.
    pub(crate) fn with_protected_inputs(
        self,
        inputs: Arc<crate::compact::ProtectedInputs>,
    ) -> Self {
        *self
            .lifecycle_slots
            .protected_inputs
            .lock()
            .expect("protected inputs slot lock") = Some(inputs);
        self
    }

    /// Attach the session-wide reminder runtime before any handle is cloned.
    pub(crate) fn with_reminder_runtime(
        self,
        runtime: Arc<crate::reminder::ReminderRuntime>,
    ) -> Self {
        *self
            .lifecycle_slots
            .reminder_runtime
            .lock()
            .expect("reminder slot lock") = Some(runtime);
        self
    }

    /// The session's reminder runtime, when assembled through the host path.
    pub(crate) fn reminder_runtime(&self) -> Option<Arc<crate::reminder::ReminderRuntime>> {
        self.lifecycle_slots
            .reminder_runtime
            .lock()
            .expect("reminder slot lock")
            .clone()
    }

    /// The session's compaction runtime, when history can be kept.
    pub(crate) fn compaction(&self) -> Option<Arc<crate::compact::CompactionRuntime>> {
        self.lifecycle_slots
            .compaction
            .lock()
            .expect("compaction slot lock")
            .clone()
    }

    /// The live rewrite record index; empty for sessions without compaction.
    pub(crate) fn history_entries(&self) -> Vec<crate::compact::HistoryRecordEntry> {
        self.compaction()
            .map(|runtime| runtime.entries())
            .unwrap_or_default()
    }

    /// Clone a handle with submission and retained work access only.
    pub fn handle(&self) -> SessionHandle {
        self.engine.handle()
    }

    pub(crate) fn allow_builtin_repair(mut self) -> Self {
        self.engine = self.engine.allow_builtin_repair();
        self
    }

    pub(crate) fn workspace_tools(&self) -> Option<Arc<crate::tools::WorkspaceTools>> {
        self.workspace_tools.clone()
    }

    /// Number of retained works, including terminal and unread ones.
    pub(crate) fn retained_count(&self) -> usize {
        self.engine.retained_count()
    }

    /// Release facts for every retained work, oldest first.
    pub(crate) fn retained(&self) -> Vec<RetainedWork> {
        self.engine.retained()
    }

    pub(crate) fn claims_revision(&self) -> u64 {
        self.engine.claims_revision()
    }

    pub(crate) fn inspect_uncommitted<R>(
        &self,
        work: &WorkRef,
        inspect: impl FnOnce(bool, &WorkResult, Option<&causa::kernel::ToolBatch>) -> R,
    ) -> Result<R, SessionError> {
        self.engine.inspect_uncommitted(work, inspect)
    }

    /// Access idle materials under the admission lock.
    pub fn with_context<R>(
        &mut self,
        f: impl FnOnce(&mut causa::kernel::Context) -> R,
    ) -> Result<R, SessionError> {
        self.engine.with_context(f)
    }

    /// Claim the original uncommitted batch once, independently of result Arc counts.
    pub fn take_uncommitted_tool_batch(
        &mut self,
        work: &WorkRef,
    ) -> Result<Option<causa::kernel::ToolBatch>, SessionError> {
        self.engine.take_uncommitted_tool_batch(work)
    }

    /// Explicitly release a terminal record, its key, original input and unclaimed batch.
    pub fn forget(&mut self, work: &WorkRef) -> Result<(), SessionError> {
        self.engine.forget(work)
    }

    /// Close new admission, cooperatively cancel active work and await supervision.
    pub async fn shutdown(&mut self) {
        self.engine.shutdown().await;
    }
}
