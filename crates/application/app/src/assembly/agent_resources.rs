//! Assembled runtime subsystem handles and lifecycle hooks owned by `AgentUnit`.

use std::sync::{Arc, Mutex, RwLock};
use tars_execution::session::WorkLifecycleHook;

#[cfg(test)]
pub(crate) type AfterPrepareHook = Arc<dyn Fn() + Send + Sync>;

/// Connects [`TurnEngine`](tars_execution::session::TurnEngine) work admission, start, and
/// settlement callbacks to the agent's compaction, protected-input, and reminder runtimes.
#[derive(Default)]
pub(crate) struct AgentLifecycleSlots {
    compaction: Mutex<Option<Arc<tars_context::compact::CompactionRuntime>>>,
    protected_inputs: Mutex<Option<Arc<tars_context::compact::ProtectedInputs>>>,
    reminder_runtime: Mutex<Option<Arc<tars_context::reminder::ReminderRuntime>>>,
}

impl AgentLifecycleSlots {
    /// Construct lifecycle slots pre-bound to a compaction runtime (used in unit tests).
    #[cfg(test)]
    pub(crate) fn for_compaction(
        compaction: Arc<tars_context::compact::CompactionRuntime>,
    ) -> Arc<Self> {
        Arc::new(Self {
            compaction: Mutex::new(Some(compaction)),
            protected_inputs: Mutex::new(None),
            reminder_runtime: Mutex::new(None),
        })
    }

    pub(crate) fn set_compaction(&self, compaction: Arc<tars_context::compact::CompactionRuntime>) {
        *self.compaction.lock().expect("compaction slot lock") = Some(compaction);
    }

    pub(crate) fn set_protected_inputs(&self, inputs: Arc<tars_context::compact::ProtectedInputs>) {
        *self
            .protected_inputs
            .lock()
            .expect("protected inputs slot lock") = Some(inputs);
    }

    pub(crate) fn set_reminder_runtime(
        &self,
        runtime: Arc<tars_context::reminder::ReminderRuntime>,
    ) {
        *self.reminder_runtime.lock().expect("reminder slot lock") = Some(runtime);
    }

    pub(crate) fn compaction(&self) -> Option<Arc<tars_context::compact::CompactionRuntime>> {
        self.compaction
            .lock()
            .expect("compaction slot lock")
            .clone()
    }

    pub(crate) fn reminder_runtime(&self) -> Option<Arc<tars_context::reminder::ReminderRuntime>> {
        self.reminder_runtime
            .lock()
            .expect("reminder slot lock")
            .clone()
    }
}

impl WorkLifecycleHook for AgentLifecycleSlots {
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

/// Assembled runtime subsystem handles paired with one agent's `TurnEngine`.
pub(crate) struct AssembledAgentResources {
    pub(crate) lifecycle_slots: Arc<AgentLifecycleSlots>,
    pub(crate) mcp: Option<Arc<tars_extensions::mcp::McpRuntime>>,
    pub(crate) command_status: Option<tars_sandbox::SandboxStatus>,
    pub(crate) command_runtime: Option<Arc<tars_tools::CommandRuntime>>,
    pub(crate) loaded_skills: Arc<tars_catalog::skills::LoadedSkillsState>,
    #[cfg_attr(
        not(all(test, any(target_os = "linux", target_os = "macos"))),
        allow(dead_code)
    )]
    pub(crate) activated_tools: Arc<tars_extensions::ActivatedToolsState>,
    pub(crate) deferred_mcp_servers: Arc<RwLock<Vec<String>>>,
    pub(crate) reasoning_effort_override: Arc<RwLock<Option<String>>>,
    pub(crate) usage_tracker: Option<Arc<tars_context::compact::estimate::UsageTracker>>,
    pub(crate) approval_origin_slot: Option<Arc<Mutex<Option<tars_governance::ApprovalOrigin>>>>,
    pub(crate) workspace_tools: Option<Arc<tars_tools::WorkspaceTools>>,
    #[cfg(test)]
    pub(crate) test_before_processors: Arc<Mutex<Vec<Arc<dyn causa::kernel::ToolBatchProcessor>>>>,
    #[cfg(test)]
    pub(crate) test_after_prepare_hook: Arc<Mutex<Option<AfterPrepareHook>>>,
}

impl Default for AssembledAgentResources {
    fn default() -> Self {
        Self {
            lifecycle_slots: Arc::new(AgentLifecycleSlots::default()),
            mcp: None,
            command_status: None,
            command_runtime: None,
            loaded_skills: Arc::new(tars_catalog::skills::LoadedSkillsState::new()),
            activated_tools: Arc::new(tars_extensions::ActivatedToolsState::new()),
            deferred_mcp_servers: Arc::new(RwLock::new(Vec::new())),
            reasoning_effort_override: Arc::new(RwLock::new(None)),
            usage_tracker: None,
            approval_origin_slot: None,
            workspace_tools: None,
            #[cfg(test)]
            test_before_processors: Arc::new(Mutex::new(Vec::new())),
            #[cfg(test)]
            test_after_prepare_hook: Arc::new(Mutex::new(None)),
        }
    }
}

impl AssembledAgentResources {
    pub(crate) fn compaction(&self) -> Option<Arc<tars_context::compact::CompactionRuntime>> {
        self.lifecycle_slots.compaction()
    }

    pub(crate) fn reminder_runtime(&self) -> Option<Arc<tars_context::reminder::ReminderRuntime>> {
        self.lifecycle_slots.reminder_runtime()
    }

    pub(crate) fn prompt_usage_anchor(
        &self,
    ) -> Option<tars_context::compact::estimate::PromptUsageAnchor> {
        if let Some(tracker) = &self.usage_tracker {
            tracker.snapshot_anchor()
        } else {
            self.compaction()?.usage().snapshot_anchor()
        }
    }

    pub(crate) fn reset_prompt_usage(&self) {
        if let Some(tracker) = &self.usage_tracker {
            tracker.reset();
        } else if let Some(compaction) = self.compaction() {
            compaction.usage().reset();
        }
    }

    pub(crate) fn command_status(&self) -> Option<tars_sandbox::SandboxStatus> {
        self.command_status.clone()
    }

    pub(crate) fn command_runtime(&self) -> Option<Arc<tars_tools::CommandRuntime>> {
        self.command_runtime.clone()
    }

    pub(crate) fn take_mcp(&mut self) -> Option<Arc<tars_extensions::mcp::McpRuntime>> {
        self.mcp.take()
    }

    pub(crate) fn mcp(&self) -> Option<Arc<tars_extensions::mcp::McpRuntime>> {
        self.mcp.clone()
    }

    pub(crate) fn mcp_status(&self) -> Vec<tars_extensions::mcp::McpServerStatus> {
        self.mcp.as_ref().map_or_else(Vec::new, |mcp| mcp.status())
    }

    pub(crate) fn deferred_mcp_servers(&self) -> Vec<String> {
        self.deferred_mcp_servers
            .read()
            .expect("deferred MCP servers lock")
            .clone()
    }

    pub(crate) fn set_approval_origin(&self, origin: tars_governance::ApprovalOrigin) {
        if let Some(slot) = &self.approval_origin_slot {
            *slot.lock().expect("approval origin slot lock") = Some(origin);
        }
    }

    pub(crate) fn workspace_tools(&self) -> Option<Arc<tars_tools::WorkspaceTools>> {
        self.workspace_tools.clone()
    }

    pub(crate) fn reasoning_effort_override(&self) -> Arc<RwLock<Option<String>>> {
        self.reasoning_effort_override.clone()
    }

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

    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_test_after_prepare_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self
            .test_after_prepare_hook
            .lock()
            .expect("test after prepare hook lock") = Some(hook);
    }
}
