//! Core multi-agent `SessionCoordinator` lifecycle and queries.

use super::delivery::InboxEventSource;
use super::fingerprint::*;
use super::restore::{RestoredOperations, resolve_include_workspace};
use super::shell_hooks::CoordinatorShellHooks;
use super::state::*;
use super::types::*;
use crate::application::agent::{AgentDescriptor, AgentSnapshot, AgentUnit};
use crate::application::entry::Entry;
use crate::application::host::HostInner;
use crate::application::types::*;
use causa::kernel::CancellationToken;
use causa::runtime::TurnResult;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tars_execution::events::{
    BackgroundTaskRegistry, BackgroundTaskSnapshot, ConsumedInboxEvents, EventSourceKind,
    InboxEvent, SessionBus, SessionEvent, WakePolicy,
};
use tars_execution::session::{WorkRef, WorkResult};
use tars_governance::ApprovalsHub;
use tars_store_sqlite::{DecodedChildMap, StoreError, StoredAgentRow};
use tars_tools::BackgroundShellRegistry;
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

impl SessionCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::application) fn new(
        session_id: String,
        config: CoordinatorSettings,
        persistent: bool,
        host: Arc<HostInner>,
        entry: Weak<Entry>,
        approvals: Arc<ApprovalsHub>,
        background_tasks: Arc<BackgroundTaskRegistry>,
        writer_gate: Arc<tokio::sync::Mutex<()>>,
        background_shells: Arc<BackgroundShellRegistry>,
        media_vault: Arc<tars_context::media::MediaVault>,
        entry_unit: AgentUnit,
        restored_agents: Vec<StoredAgentRow<Option<String>>>,
        mut decoded_children: DecodedChildMap,
        restored_operations: RestoredOperations,
        mut restored_pending_events: HashMap<String, Vec<InboxEvent>>,
    ) -> Arc<Self> {
        let store_root = persistent
            .then(|| host.store.as_ref().map(|s| s.root().to_path_buf()))
            .flatten();
        let mut agents = super::directory::AgentDirectory::default();
        let mut agent_order = Vec::new();
        let entry_agent_id = entry_unit.descriptor.agent_id.clone();
        agent_order.push(entry_agent_id.clone());
        agents.insert(entry_agent_id.clone(), entry_unit);

        let RestoredOperations {
            mut by_agent,
            has_operation_history,
        } = restored_operations;

        let mut valid_agents = HashSet::with_capacity(restored_agents.len() + 1);
        valid_agents.insert(entry_agent_id.clone());
        for row in &restored_agents {
            if row.agent_id == entry_agent_id {
                continue;
            }
            if row.context_json.is_none() || decoded_children.contains_key(&row.agent_id) {
                valid_agents.insert(row.agent_id.clone());
            }
        }
        let mut workspace_memo: HashMap<String, bool> = HashMap::with_capacity(valid_agents.len());
        for id in &valid_agents {
            if id != &entry_agent_id {
                let mut visiting = HashSet::new();
                resolve_include_workspace(
                    id,
                    &entry_agent_id,
                    &valid_agents,
                    &by_agent,
                    &mut workspace_memo,
                    &mut visiting,
                );
            }
        }

        for row in restored_agents {
            if row.agent_id == entry_agent_id {
                continue;
            }
            let cold_decoded = if row.context_json.is_some() {
                let Some(decoded) = decoded_children.remove(&row.agent_id) else {
                    continue;
                };
                Some(decoded)
            } else {
                None
            };
            let usage = row
                .usage_json
                .as_deref()
                .and_then(|raw| {
                    serde_json::from_str::<tars_store_sqlite::WireSessionUsage>(raw).ok()
                })
                .map(|w| w.to_session_usage())
                .unwrap_or_default();

            let pending_events = restored_pending_events
                .remove(&row.agent_id)
                .unwrap_or_default();
            let history = by_agent.remove(&row.agent_id).unwrap_or_default();
            let confirmed_work_count = history.count;
            let depth = history.max_depth.max(1);
            let include_workspace = workspace_memo.get(&row.agent_id).copied().unwrap_or(false);
            let id = row.agent_id.clone();
            agent_order.push(id.clone());
            let shared_vault = media_vault.clone();
            let root = store_root.clone();
            if let Some(Err(err)) = cold_decoded {
                let snapshot = AgentSnapshot {
                    agent_id: id,
                    name: row.name,
                    preset_name: row.preset_name,
                    interaction: row.interaction,
                    material_revision: row.material_revision,
                    generation: 0,
                    active_operation_id: None,
                    pending_inbox_count: pending_events.len(),
                    executable: false,
                    assembly_error: Some(err.to_string()),
                    usage,
                };
                agents.corrupt_slot(snapshot, include_workspace, err);
                continue;
            }
            let initial = pending_events.is_empty().then(|| AgentSnapshot {
                agent_id: id.clone(),
                name: row.name.clone(),
                preset_name: row.preset_name.clone(),
                interaction: row.interaction,
                material_revision: row.material_revision,
                generation: 0,
                active_operation_id: None,
                pending_inbox_count: 0,
                executable: true,
                assembly_error: None,
                usage,
            });
            let build = move |(context, definition, history): super::directory::IdleMaterials| {
                let role_prompt = extract_role_prompt(&context);
                let descriptor = AgentDescriptor {
                    agent_id: row.agent_id.clone(),
                    name: row.name,
                    preset_name: row.preset_name,
                    interaction: row.interaction,
                    definition,
                    role_prompt,
                    created_at_ms: row.created_at_ms,
                };
                let mut unit = AgentUnit::new(
                    &row.session_id,
                    descriptor,
                    depth,
                    row.material_revision,
                    context,
                    history,
                    usage,
                    pending_events,
                    confirmed_work_count,
                    root.as_deref(),
                    shared_vault,
                );
                unit.mcp_scope = tars_extensions::mcp::McpServerScope::new(
                    unit.descriptor
                        .definition
                        .mcp_servers
                        .iter()
                        .map(|s| s.id.clone()),
                    include_workspace,
                );
                unit
            };
            match (initial, cold_decoded) {
                (Some(snapshot), None | Some(Ok(None))) => {
                    agents.store(snapshot, include_workspace, build)
                }
                (initial, Some(Ok(Some(materials)))) => {
                    let restore = move || build(materials);
                    if let Some(snapshot) = initial {
                        agents.defer(snapshot, include_workspace, restore);
                    } else {
                        agents.insert(id, restore());
                    }
                }
                (_, Some(Err(_))) => unreachable!("handled corrupt child branch above"),
                (None, None | Some(Ok(None))) => {
                    unreachable!("pending agents retain decoded materials during reopen")
                }
            }
        }

        let coord = Arc::new(Self {
            session_id,
            entry_agent_id,
            persistent,
            has_operation_history,
            host,
            entry,
            bus: Arc::new(SessionBus::default()),
            background_tasks,
            background_shells: background_shells.clone(),
            media_vault,
            approvals,
            writer_gate,
            wakeup_notify: Arc::new(Notify::new()),
            state_changed: Arc::new(Notify::new()),
            shutdown: AtomicBool::new(false),
            transient_event_seq: std::sync::atomic::AtomicI64::new(1),
            state: Mutex::new(CoordinatorState {
                config,
                agents,
                agent_order,
                operations: HashMap::new(),
                dedup_index: HashMap::new(),
                active_root_turn: None,
                auto_wakeup_turns: HashSet::new(),
                save_blocked: None,
                abandoned_admit: None,
                pending_admits: VecDeque::new(),
                pending_outboxes: VecDeque::new(),
                shell_deliveries: HashMap::new(),
                active_tasks: HashMap::new(),
                utility_tasks: Vec::new(),
                scheduler_task: None,
                child_saves_in_flight: 0,
                admissions_in_flight: 0,
                pending_caller_ops: HashMap::new(),
                pending_child_ops: 0,
            }),
        });
        background_shells.attach_hooks(Arc::new(CoordinatorShellHooks(Arc::downgrade(&coord))));
        coord
    }

    pub(crate) fn start_scheduler(self: &Arc<Self>, runtime: &tokio::runtime::Handle) {
        let coord = self.clone();
        let handle = runtime.spawn(async move {
            coord.run_scheduler().await;
        });
        self.state.lock().expect("coord lock").scheduler_task = Some(handle);
    }

    pub(crate) fn subscribe_events(&self) -> broadcast::Receiver<Arc<SessionEvent>> {
        self.bus.subscribe()
    }

    pub(crate) fn publish_lifecycle(&self, lifecycle: Lifecycle) {
        let label = match lifecycle {
            Lifecycle::Opening => "opening",
            Lifecycle::InitializationBlocked => "initialization_blocked",
            Lifecycle::Open => "open",
            Lifecycle::Closing => "closing",
            Lifecycle::Closed => "closed",
            Lifecycle::Faulted => "faulted",
            Lifecycle::Failed => "failed",
        };
        self.bus.publish(SessionEvent::SessionLifecycleChanged {
            session_id: self.session_id.clone(),
            lifecycle: label.to_owned(),
        });
    }

    #[cfg(test)]
    pub(crate) fn set_config(&self, config: CoordinatorSettings) {
        self.state.lock().expect("coord lock").config = config;
    }

    pub(crate) fn entry_inbox(&self) -> Arc<InboxDrainHandleSnapshot> {
        let state = self.state.lock().expect("coord lock");
        state
            .agents
            .get(&self.entry_agent_id)
            .expect("entry agent unit")
            .inbox
            .clone()
    }

    pub(crate) fn with_entry_unit<R>(&self, f: impl FnOnce(&AgentUnit) -> R) -> Option<R> {
        let state = self.state.lock().expect("coord lock");
        state.agents.get(&self.entry_agent_id).map(f)
    }

    pub(crate) fn with_entry_unit_mut<R>(&self, f: impl FnOnce(&mut AgentUnit) -> R) -> Option<R> {
        let mut state = self.state.lock().expect("coord lock");
        state.agents.get_mut(&self.entry_agent_id).map(f)
    }

    pub(crate) fn release_entry_runtime_on_close(&self) {
        let mut state = self.state.lock().expect("coord lock");
        if let Some(unit) = state.agents.get_mut(&self.entry_agent_id) {
            unit.active_work = None;
            unit.active_operation_id = None;
            unit.saving = false;
            unit.release_on_close();
        }
    }

    pub(crate) fn list_agents(&self) -> Vec<AgentSnapshot> {
        let state = self.state.lock().expect("coord lock");
        state
            .agent_order
            .iter()
            .filter_map(|id| state.agents.snapshot(id))
            .collect()
    }

    pub(crate) fn agent_snapshot(&self, agent_id: &str) -> Option<AgentSnapshot> {
        let state = self.state.lock().expect("coord lock");
        state.agents.snapshot(agent_id)
    }

    pub(crate) fn active_finite_background_tasks(&self) -> usize {
        self.background_tasks.active_finite_count()
    }

    pub(crate) fn active_background_tasks(&self) -> usize {
        self.background_tasks.active_background_count()
    }

    pub(crate) fn background_task_snapshot(&self) -> Vec<BackgroundTaskSnapshot> {
        self.background_tasks.snapshot()
    }

    pub(crate) async fn wait_background_tasks_settled(&self) {
        self.background_tasks.wait_all_finite_settled().await;
    }

    pub(crate) fn has_pending_child_saves(&self) -> bool {
        let state = self.state.lock().expect("coord lock");
        state.child_saves_in_flight > 0
            || state.has_shell_delivery_in_flight()
            || state.abandoned_admit.is_some()
            || !state.pending_admits.is_empty()
            || !state.pending_outboxes.is_empty()
    }

    pub(crate) fn save_blocked_error(&self) -> Option<Arc<StoreError>> {
        self.state.lock().expect("coord lock").save_blocked.clone()
    }

    pub(crate) fn release_all_child_runtimes(&self) {
        let reclaimed: Vec<_> = {
            let mut state = self.state.lock().expect("coord lock");
            let entry_id = self.entry_agent_id.clone();
            state
                .agents
                .initialized_mut()
                .filter(|(id, _)| **id != entry_id)
                .map(|(_, unit)| unit.release_runtime())
                .collect()
        };
        drop(reclaimed);
    }

    #[cfg(test)]
    pub(crate) fn resident_operation_count(&self) -> usize {
        self.state.lock().expect("coord lock").operations.len()
    }

    #[cfg(test)]
    pub(crate) fn has_operation_runtime(&self, id: &str) -> bool {
        self.state
            .lock()
            .expect("coord lock")
            .operations
            .get(id)
            .is_some_and(|op| op.runtime.is_some())
    }

    #[cfg(test)]
    pub(crate) fn initialized_agent_count(&self) -> usize {
        self.state
            .lock()
            .expect("coord lock")
            .agents
            .initialized_mut()
            .count()
    }

    #[cfg(test)]
    pub(crate) fn agent_includes_workspace(&self, id: &str) -> bool {
        self.state
            .lock()
            .expect("coord lock")
            .agents
            .includes_workspace(id)
    }

    #[cfg(test)]
    pub(crate) fn resident_unit_includes_workspace(&self, id: &str) -> Option<bool> {
        self.state
            .lock()
            .expect("coord lock")
            .agents
            .get(id)
            .map(|u| u.mcp_scope.includes_workspace())
    }

    #[cfg(test)]
    pub(crate) fn agent_has_live_runtime_for_test(&self, agent_id: &str) -> Option<(bool, bool)> {
        let state = self.state.lock().expect("coord lock");
        let unit = state.agents.get(agent_id)?;
        Some((unit.engine.is_some(), unit.handle.is_some()))
    }

    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_test_agent_after_prepare_hook(
        &self,
        agent_id: &str,
        hook: Arc<dyn Fn() + Send + Sync>,
    ) {
        let state = self.state.lock().expect("coord lock");
        if let Some(unit) = state.agents.get(agent_id)
            && let Some(resources) = &unit.resources
        {
            resources.set_test_after_prepare_hook(hook);
        }
    }

    pub(crate) fn note_entry_user_submit(&self, work: &WorkRef) {
        let mut state = self.state.lock().expect("coord lock");
        state.active_root_turn = Some(work.turn_id.clone());
        if let Some(unit) = state.agents.get_mut(&self.entry_agent_id) {
            unit.auto_wakeups_in_cycle = 0;
            unit.active_work = Some(work.clone());
            unit.active_operation_id = Some(work.turn_id.0.clone());
        }
    }

    pub(crate) fn on_entry_work_finished(
        &self,
        work: &WorkRef,
        result: &WorkResult,
        consumed: &ConsumedInboxEvents,
    ) {
        let turn_completed = matches!(result, WorkResult::Run(TurnResult::Completed { .. }));
        let (to_cancel_tokens, to_suppress_ids, to_cancel_ops) = {
            let mut state = self.state.lock().expect("coord lock");
            if let Some(unit) = state.agents.get_mut(&self.entry_agent_id) {
                if unit.active_work.as_ref() == Some(work) {
                    unit.active_work = None;
                    unit.active_operation_id = None;
                }
                remove_consumed_from_pending(&mut unit.pending_events, consumed);
                if turn_completed {
                    unit.confirmed_work_count = unit.confirmed_work_count.saturating_add(1);
                }
            }
            if state.active_root_turn.as_ref() == Some(&work.turn_id) {
                state.active_root_turn = None;
            }
            collect_root_turn_cascade(&mut state, &work.turn_id, turn_completed)
        };

        for token in to_cancel_tokens {
            token.cancel();
        }
        self.suppress_events_sync_best_effort(&to_suppress_ids);
        let _ = to_cancel_ops;
        let status = work_result_to_terminal_status(result, false);
        self.bus.publish(SessionEvent::OperationStateChanged {
            session_id: self.session_id.clone(),
            operation_id: work.turn_id.0.clone(),
            target_agent_id: self.entry_agent_id.clone(),
            parent_operation_id: None,
            status,
        });
        self.wakeup_notify.notify_one();
        self.state_changed.notify_waiters();
    }

    pub(crate) fn note_entry_save_completed(
        &self,
        material_revision: Option<u64>,
        consumed: &ConsumedInboxEvents,
    ) {
        let mut state = self.state.lock().expect("coord lock");
        if let Some(unit) = state.agents.get_mut(&self.entry_agent_id) {
            if let Some(rev) = material_revision {
                unit.material_revision = rev;
            }
            unit.saving = false;
            remove_consumed_from_pending(&mut unit.pending_events, consumed);
        }
        self.wakeup_notify.notify_one();
        self.state_changed.notify_waiters();
    }

    /// Synchronously signal cooperative cancellation for active children associated
    /// with an entry-agent root work (for example when `ManagedSession::cancel` is called).
    pub(crate) fn cancel_children_of_root_work(&self, work: &WorkRef) {
        let (tokens, suppress_ids, _) = {
            let mut state = self.state.lock().expect("coord lock");
            collect_root_turn_cascade(&mut state, &work.turn_id, false)
        };
        for token in tokens {
            token.cancel();
        }
        self.suppress_events_sync_best_effort(&suppress_ids);
        self.wakeup_notify.notify_one();
        self.state_changed.notify_waiters();
    }

    /// Collect active operation cancel tokens and wake-suppression IDs under `Coordinator::state`.
    ///
    /// Callers holding `Entry::state` may invoke this while keeping the `Entry -> Coordinator`
    /// lock order intact, then drop both locks before calling [`Self::apply_cancel_all_active`].
    pub(crate) fn collect_cancel_all_active(
        &self,
    ) -> (Vec<CancellationToken>, Vec<InboxEventSource>) {
        let mut state = self.state.lock().expect("coord lock");
        let mut tokens = Vec::new();
        let mut suppress_ids = Vec::new();
        for op in state.operations.values_mut() {
            // A terminal result can still have an outstanding outbox commit.
            op.suppress_wake = true;
            if let Some(runtime) = &op.runtime {
                tokens.push(runtime.cancel_token.clone());
                suppress_ids.push((EventSourceKind::AgentOperation, op.operation_id.clone()));
            }
        }
        for shell in state.shell_deliveries.values_mut() {
            shell.suppress_wake = true;
        }
        for (_, unit) in state.agents.initialized_mut() {
            for ev in &mut unit.pending_events {
                if ev.wake_policy == WakePolicy::WakeIfIdle {
                    ev.wake_policy = WakePolicy::SuppressWake;
                    let source = (ev.source_kind, ev.source_id.clone());
                    if !suppress_ids.contains(&source) {
                        suppress_ids.push(source);
                    }
                }
            }
        }
        (tokens, suppress_ids)
    }

    /// Execute cooperative cancellation, background-task cancellation, wake suppression,
    /// and waiter notifications after releasing locks.
    pub(crate) fn apply_cancel_all_active(
        &self,
        tokens: Vec<CancellationToken>,
        suppress_ids: Vec<InboxEventSource>,
    ) {
        let _ = self.background_tasks.cancel_all();
        for token in tokens {
            token.cancel();
        }
        self.suppress_inbox_sources_sync_best_effort(&suppress_ids);
        self.wakeup_notify.notify_waiters();
        self.state_changed.notify_waiters();
    }

    /// Cancel all active child operations and suppress pending idle wakeups without
    /// shutting down the session coordinator.
    #[allow(dead_code)]
    pub(crate) fn cancel_all_active_operations(&self) {
        let (tokens, suppress_ids) = self.collect_cancel_all_active();
        self.apply_cancel_all_active(tokens, suppress_ids);
    }

    /// Return `true` if any agent currently has a `WakeIfIdle` pending event and passes
    /// all admission guards (meaning the scheduler is about to wake or downgrade it).
    pub(super) fn has_ready_wakeup_candidate_locked(
        &self,
        state: &CoordinatorState,
        entry_state: &crate::application::entry::State,
    ) -> bool {
        if entry_state.lifecycle != Lifecycle::Open
            || entry_state.closing.is_some()
            || entry_state.forking > 0
            || matches!(entry_state.save, SaveStatus::SaveBlocked { .. })
            || entry_state.fault.is_some()
            || state.save_blocked.is_some()
        {
            return false;
        }
        for agent_id in &state.agent_order {
            let Some(unit) = state.agents.initialized(agent_id) else {
                continue;
            };
            if !unit
                .pending_events
                .iter()
                .any(|e| e.wake_policy == WakePolicy::WakeIfIdle)
            {
                continue;
            }
            if passes_agent_guards(agent_id, &self.entry_agent_id, unit, entry_state) {
                return true;
            }
        }
        false
    }

    /// Check coordinator settlement conditions while the caller already holds `Entry::state`.
    ///
    /// Returns `Err(ApplicationError::SaveBlocked(..))` if a child save/outbox is blocked,
    /// or `Ok(true)` when root work, all finite background tasks, child saves, outboxes,
    /// admissions, active operation tasks, and ready idle-wakeup candidates have settled.
    pub(crate) fn check_settled_with_entry(
        &self,
        entry_state: &crate::application::entry::State,
    ) -> Result<bool, ApplicationError> {
        let state = self.state.lock().expect("coord lock");
        if let Some(error) = &state.save_blocked {
            return Err(ApplicationError::SaveBlocked(error.clone()));
        }
        let root_settled = state
            .agents
            .get(&self.entry_agent_id)
            .is_none_or(|unit| unit.active_work.is_none() && !unit.saving);
        Ok(root_settled
            && self.active_finite_background_tasks() == 0
            && state.child_saves_in_flight == 0
            && !state.has_shell_delivery_in_flight()
            && state.pending_admits.is_empty()
            && state.pending_outboxes.is_empty()
            && state.admissions_in_flight == 0
            && state.active_tasks.is_empty()
            && !state.operations.values().any(|op| op.status.is_active())
            && !self.has_ready_wakeup_candidate_locked(&state, entry_state))
    }

    /// Return `true` when root execution, any finite background task, in-flight admission,
    /// active operation task, or eligible idle wakeup still requires execution (excluding pure
    /// persistence/saving waits).
    pub(crate) fn has_active_execution_with_entry(
        &self,
        entry_state: &crate::application::entry::State,
    ) -> bool {
        let state = self.state.lock().expect("coord lock");
        let root_executing = entry_state.pending.is_none()
            && entry_state.fault.is_none()
            && state
                .agents
                .get(&self.entry_agent_id)
                .is_some_and(|unit| unit.active_work.is_some());
        root_executing
            || self.active_finite_background_tasks() > 0
            || state.admissions_in_flight > 0
            || !state.active_tasks.is_empty()
            || state.operations.values().any(|op| op.status.is_active())
            || self.has_ready_wakeup_candidate_locked(&state, entry_state)
    }

    /// Cancel all active operations and background tasks for session shutdown.
    pub(crate) fn begin_session_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let tokens = {
            let mut state = self.state.lock().expect("coord lock");
            let mut tokens = Vec::new();
            for op in state.operations.values_mut() {
                op.suppress_wake = true;
                if let Some(runtime) = &op.runtime {
                    tokens.push(runtime.cancel_token.clone());
                }
            }
            for (_, unit) in state.agents.initialized_mut() {
                for event in &mut unit.pending_events {
                    event.wake_policy = WakePolicy::SuppressWake;
                }
            }
            tokens
        };
        let _ = self.background_tasks.cancel_all();
        for token in tokens {
            token.cancel();
        }
        self.wakeup_notify.notify_waiters();
        self.state_changed.notify_waiters();
    }

    /// Await all supervised background operation tasks, scheduler loop, and pending child saves.
    pub(crate) async fn wait_all_tasks_settled(&self) {
        self.begin_session_shutdown();
        let (scheduler, tasks) = {
            let mut state = self.state.lock().expect("coord lock");
            let scheduler = state.scheduler_task.take();
            let tasks: Vec<JoinHandle<()>> = state.active_tasks.drain().map(|(_, h)| h).collect();
            (scheduler, tasks)
        };
        if let Some(scheduler) = scheduler {
            let _ = scheduler.await;
        }
        for task in tasks {
            let _ = task.await;
        }
        loop {
            self.begin_session_shutdown();
            let notified = self.state_changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (more, utility, child_saves, admissions) = {
                let mut state = self.state.lock().expect("coord lock");
                let more: Vec<JoinHandle<()>> =
                    state.active_tasks.drain().map(|(_, h)| h).collect();
                let utility: Vec<JoinHandle<()>> = std::mem::take(&mut state.utility_tasks);
                (
                    more,
                    utility,
                    state.child_saves_in_flight,
                    state.admissions_in_flight,
                )
            };
            let had_more = !more.is_empty() || !utility.is_empty();
            for task in more {
                let _ = task.await;
            }
            for task in utility {
                let _ = task.await;
            }
            if !had_more && child_saves == 0 && admissions == 0 {
                break;
            }
            if !had_more {
                notified.await;
            }
        }
    }

    pub(crate) fn shutdown_has_tasks_to_join(&self) -> bool {
        let state = self.state.lock().expect("coord lock");
        !state.active_tasks.is_empty()
            || !state.utility_tasks.is_empty()
            || state.child_saves_in_flight > 0
            || state.admissions_in_flight > 0
    }

    #[cfg(test)]
    pub(crate) fn track_test_shutdown_task(&self, handle: tokio::task::JoinHandle<()>) {
        self.state
            .lock()
            .expect("coord lock")
            .utility_tasks
            .push(handle);
    }

    // -----------------------------------------------------------------------
    // Internal scheduling, execution, outbox, and wakeup engine
    // -----------------------------------------------------------------------

    pub(super) fn entry_io_or_host(&self) -> Arc<tokio::sync::Semaphore> {
        self.host.io.clone()
    }

    pub(super) fn check_open_and_unblocked(&self, entry: &Entry) -> Result<(), CoordinatorError> {
        let entry_state = entry.lock();
        self.check_open_entry_state(&entry_state)?;
        drop(entry_state);
        if let Some(err) = self.save_blocked_error() {
            return Err(ApplicationError::SaveBlocked(err).into());
        }
        Ok(())
    }

    pub(super) fn check_open_entry_state(
        &self,
        state: &crate::application::entry::State,
    ) -> Result<(), CoordinatorError> {
        match state.lifecycle {
            Lifecycle::Closing => return Err(ApplicationError::Closing.into()),
            Lifecycle::Closed => return Err(ApplicationError::Closed.into()),
            Lifecycle::Faulted => {
                return Err(state
                    .error
                    .clone()
                    .unwrap_or_else(|| ApplicationError::Faulted("worker lost materials".into()))
                    .into());
            }
            Lifecycle::Failed => {
                return Err(state
                    .error
                    .clone()
                    .unwrap_or(ApplicationError::InstanceGone)
                    .into());
            }
            Lifecycle::Opening | Lifecycle::InitializationBlocked => {
                return Err(ApplicationError::Saving.into());
            }
            Lifecycle::Open => {}
        }
        if let SaveStatus::SaveBlocked { error, .. } = &state.save {
            return Err(ApplicationError::SaveBlocked(error.clone()).into());
        }
        if state.forking > 0 {
            return Err(
                ApplicationError::ForkNotReady("session is currently being forked".into()).into(),
            );
        }
        Ok(())
    }

    pub(crate) fn agent_permits_ask_user(&self, entry: &Entry, agent_id: &str) -> bool {
        if !self.host.options.ask_user_enabled {
            return false;
        }
        if agent_id == self.entry_agent_id {
            return true;
        }
        let preset_name = {
            let state = self.state.lock().expect("coord lock");
            let Some(unit) = state.agents.get(agent_id) else {
                return false;
            };
            unit.descriptor.preset_name.clone()
        };
        let Some(preset_name) = preset_name else {
            return true;
        };
        let registry = entry.agent_registry.read().expect("agent registry lock");
        registry.get(&preset_name).is_some_and(|preset| {
            preset
                .tools
                .as_ref()
                .is_none_or(|tools| tools.contains(&tars_kernel::definition::BuiltinTool::AskUser))
        })
    }

    #[cfg(test)]
    pub(crate) fn agent_media_vault(
        &self,
        agent_id: &str,
    ) -> Option<Arc<tars_context::media::MediaVault>> {
        self.state
            .lock()
            .expect("coord lock")
            .agents
            .get(agent_id)
            .map(|unit| unit.media_vault.clone())
    }
}
