//! Core multi-agent `SessionCoordinator` lifecycle and queries.

use super::delivery::InboxEventSource;
use super::fingerprint::*;
use super::shell_hooks::CoordinatorShellHooks;
use super::state::*;
use super::types::*;
use crate::application::agent::{AgentDescriptor, AgentSnapshot, AgentUnit};
use crate::application::entry::Entry;
use crate::application::host::HostInner;
use crate::application::types::*;
use crate::compact::HistoryRecordEntry;
use crate::definition::SessionDefinition;
use crate::events::{
    BackgroundTaskRegistry, BackgroundTaskSnapshot, ConsumedInboxEvents, EventSourceKind,
    InboxEvent, SessionBus, SessionEvent, WakePolicy,
};
use crate::permission::ApprovalsHub;
use crate::session::{WorkRef, WorkResult};
use crate::store::{StoreError, StoredAgentRow, StoredOperationRow};
use crate::tools::BackgroundShellRegistry;
use crate::usage::SessionUsage;
use causa::kernel::{CancellationToken, Context};
use causa::runtime::TurnResult;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

impl SessionCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::application) fn new(
        session_id: String,
        config: CoordinatorConfig,
        persistent: bool,
        host: Arc<HostInner>,
        entry: Weak<Entry>,
        approvals: Arc<ApprovalsHub>,
        writer_gate: Arc<tokio::sync::Mutex<()>>,
        background_shells: Arc<BackgroundShellRegistry>,
        entry_unit: AgentUnit,
        restored_agents: Vec<StoredAgentRow>,
        mut restored_child_vaults: HashMap<String, Arc<crate::media::MediaVault>>,
        restored_operations: Vec<StoredOperationRow>,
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

        let mut op_count_by_agent: HashMap<String, usize> = HashMap::new();
        let mut max_depth_by_agent: HashMap<String, u32> = HashMap::new();
        let mut spawn_mcp_inheritance: HashMap<String, (Option<String>, bool)> = HashMap::new();
        let mut operations = HashMap::new();
        let mut dedup_index = HashMap::new();

        for row in restored_operations {
            *op_count_by_agent
                .entry(row.target_agent_id.clone())
                .or_insert(0) += 1;
            let max_depth = max_depth_by_agent
                .entry(row.target_agent_id.clone())
                .or_insert(1);
            *max_depth = (*max_depth).max(row.depth);
            if let Some((caller_id, inherited)) = parse_spawn_mcp_inherited(&row.input_json) {
                spawn_mcp_inheritance.insert(
                    row.target_agent_id.clone(),
                    (caller_id.or_else(|| row.parent_agent_id.clone()), inherited),
                );
            }

            if let Some(source_block_id) = &row.source_block_id {
                dedup_index.insert(
                    (row.parent_operation_id.clone(), source_block_id.clone()),
                    row.operation_id.clone(),
                );
            }
            let error = parse_error_from_outcome_json(row.outcome_json.as_deref());
            let record = OperationRecord {
                operation_id: row.operation_id.clone(),
                target_agent_id: row.target_agent_id,
                parent_operation_id: row.parent_operation_id,
                parent_agent_id: row.parent_agent_id,
                root_turn_id: None,
                dedup_fingerprint: row.dedup_fingerprint,
                execution_mode: row.execution_mode,
                on_parent_complete: row.on_parent_complete,
                depth: row.depth,
                status: row.status,
                output: if row.status.is_terminal() {
                    OperationOutput::Stored
                } else {
                    OperationOutput::Resident(row.result_text)
                },
                error,
                finished_at_ms: row.finished_at_ms,
                cancel_token: CancellationToken::new(),
                suppress_wake: false,
                completion_notify: Arc::new(Notify::new()),
            };
            operations.insert(row.operation_id, record);
        }

        for row in restored_agents {
            if row.agent_id == entry_agent_id {
                continue;
            }
            let definition = match serde_json::from_str::<SessionDefinition>(&row.definition_json) {
                Ok(def) => def,
                Err(_) => continue,
            };
            let usage = row
                .usage_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<crate::store::WireSessionUsage>(raw).ok())
                .map(|w| w.to_session_usage())
                .unwrap_or_default();

            let pending_events = restored_pending_events
                .remove(&row.agent_id)
                .unwrap_or_default();
            let confirmed_work_count = op_count_by_agent.get(&row.agent_id).copied().unwrap_or(0);
            let depth = max_depth_by_agent.get(&row.agent_id).copied().unwrap_or(1);

            let include_workspace =
                spawn_mcp_inheritance
                    .get(&row.agent_id)
                    .is_some_and(|(parent_id, inherited)| {
                        *inherited
                            && parent_id
                                .as_deref()
                                .is_some_and(|pid| agents.includes_workspace(pid))
                    });
            let id = row.agent_id.clone();
            agent_order.push(id.clone());
            let vault = restored_child_vaults.remove(&id);
            let root = store_root.clone();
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
            let build = move || {
                let context =
                    crate::material::decode_stored(row.context_json.as_bytes()).unwrap_or_default();
                let history: Vec<HistoryRecordEntry> =
                    serde_json::from_str(&row.history_index_json).unwrap_or_default();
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
                );
                unit.mcp_scope = crate::mcp::McpServerScope::new(
                    unit.descriptor
                        .definition
                        .mcp_servers
                        .iter()
                        .map(|s| s.id.clone()),
                    include_workspace,
                );
                if let Some(vault) = vault {
                    if let Some(store) = &unit.history_store {
                        vault.bind_history_store(store.clone());
                    }
                    unit.media_vault = vault;
                }
                unit
            };
            if let Some(snapshot) = initial {
                agents.defer(snapshot, include_workspace, build);
            } else {
                agents.insert(id, build());
            }
        }

        let coord = Arc::new(Self {
            session_id,
            entry_agent_id,
            persistent,
            host,
            entry,
            bus: Arc::new(SessionBus::default()),
            background_tasks: Arc::new(BackgroundTaskRegistry::new()),
            background_shells: background_shells.clone(),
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
                operations,
                dedup_index,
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
    pub(crate) fn set_config(&self, config: CoordinatorConfig) {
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

    pub(crate) fn list_agents(&self) -> Vec<AgentSnapshot> {
        let entry_live = self.entry.upgrade().map(|entry| {
            let s = entry.lock();
            EntryLiveSummary::from_state(&s)
        });
        let state = self.state.lock().expect("coord lock");
        state
            .agent_order
            .iter()
            .filter_map(|id| state.agents.snapshot(id))
            .map(|mut snap| {
                if snap.agent_id == self.entry_agent_id
                    && let Some(live) = &entry_live
                {
                    live.apply_to_snapshot(&mut snap);
                }
                snap
            })
            .collect()
    }

    pub(crate) fn agent_snapshot(&self, agent_id: &str) -> Option<AgentSnapshot> {
        let entry_live = if agent_id == self.entry_agent_id {
            self.entry.upgrade().map(|entry| {
                let s = entry.lock();
                EntryLiveSummary::from_state(&s)
            })
        } else {
            None
        };
        let state = self.state.lock().expect("coord lock");
        let mut snap = state.agents.snapshot(agent_id)?;
        if let Some(live) = entry_live {
            live.apply_to_snapshot(&mut snap);
        }
        Some(snap)
    }

    pub(crate) fn active_finite_background_tasks(&self) -> usize {
        self.background_tasks.active_finite_count()
    }

    pub(crate) fn background_tasks(&self) -> Arc<BackgroundTaskRegistry> {
        self.background_tasks.clone()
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
                .map(|(_, unit)| {
                    if let Some(owner_history) = unit
                        .owner
                        .as_ref()
                        .and_then(|o| o.compaction())
                        .and_then(|c| c.history())
                    {
                        unit.history_store = Some(owner_history);
                    }
                    (
                        unit.handle.take(),
                        unit.owner.take(),
                        unit.permissions.take(),
                    )
                })
                .collect()
        };
        drop(reclaimed);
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
    pub(crate) fn agent_has_live_runtime_for_test(&self, agent_id: &str) -> Option<(bool, bool)> {
        let state = self.state.lock().expect("coord lock");
        let unit = state.agents.get(agent_id)?;
        Some((unit.owner.is_some(), unit.handle.is_some()))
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
            && let Some(owner) = &unit.owner
        {
            owner.set_test_after_prepare_hook(hook);
        }
    }

    pub(crate) fn note_entry_user_submit(&self, work: &WorkRef) {
        let mut state = self.state.lock().expect("coord lock");
        state.active_root_turn = Some(work.turn_id.clone());
        if let Some(unit) = state.agents.get_mut(&self.entry_agent_id) {
            unit.auto_wakeups_in_cycle = 0;
            unit.active_work = Some(work.clone());
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_entry_after_work_finished(
        &self,
        work: &WorkRef,
        result: &WorkResult,
        context: Context,
        history: Vec<HistoryRecordEntry>,
        usage: SessionUsage,
        generation: u64,
        material_revision: Option<u64>,
        consumed: &ConsumedInboxEvents,
    ) {
        let turn_completed = matches!(result, WorkResult::Run(TurnResult::Completed { .. }));
        let (to_cancel_tokens, to_suppress_ids, to_cancel_ops) = {
            let mut state = self.state.lock().expect("coord lock");
            if let Some(unit) = state.agents.get_mut(&self.entry_agent_id) {
                unit.context = context;
                unit.history = history;
                unit.usage = usage;
                unit.generation = generation;
                if let Some(rev) = material_revision {
                    unit.material_revision = rev;
                }
                if unit.active_work.as_ref() == Some(work) {
                    unit.active_work = None;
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

    pub(crate) fn sync_entry_materials_after_save(
        &self,
        material_revision: Option<u64>,
        generation: u64,
        context: Option<Context>,
        history: Option<Vec<HistoryRecordEntry>>,
        usage: Option<SessionUsage>,
        consumed: &ConsumedInboxEvents,
    ) {
        let mut state = self.state.lock().expect("coord lock");
        if let Some(unit) = state.agents.get_mut(&self.entry_agent_id) {
            if let Some(rev) = material_revision {
                unit.material_revision = rev;
            }
            unit.generation = generation;
            if let Some(ctx) = context {
                unit.context = ctx;
            }
            if let Some(hist) = history {
                unit.history = hist;
            }
            if let Some(u) = usage {
                unit.usage = u;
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
            if op.status.is_active() {
                tokens.push(op.cancel_token.clone());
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
        entry_state: &mut crate::application::entry::State,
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
        let entry_ref = self.entry.upgrade();
        let entry_media = entry_ref.as_deref().map(|e| &*e.media_vault);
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
            if passes_agent_guards(
                agent_id,
                &self.entry_agent_id,
                unit,
                entry_state,
                entry_media,
            ) {
                return true;
            }
        }
        false
    }

    /// Check coordinator settlement conditions while the caller already holds `Entry::state`.
    ///
    /// Returns `Err(ApplicationError::SaveBlocked(..))` if a child save/outbox is blocked,
    /// or `Ok(true)` when all finite background tasks, child saves, outboxes, admissions,
    /// active operation tasks, and ready idle-wakeup candidates have settled.
    pub(crate) fn check_settled_with_entry(
        &self,
        entry_state: &mut crate::application::entry::State,
    ) -> Result<bool, ApplicationError> {
        let state = self.state.lock().expect("coord lock");
        if let Some(error) = &state.save_blocked {
            return Err(ApplicationError::SaveBlocked(error.clone()));
        }
        Ok(self.active_finite_background_tasks() == 0
            && state.child_saves_in_flight == 0
            && !state.has_shell_delivery_in_flight()
            && state.pending_admits.is_empty()
            && state.pending_outboxes.is_empty()
            && state.admissions_in_flight == 0
            && state.active_tasks.is_empty()
            && !state.operations.values().any(|op| op.status.is_active())
            && !self.has_ready_wakeup_candidate_locked(&state, entry_state))
    }

    /// Return `true` when any finite background task, in-flight admission, active
    /// operation task, or eligible idle wakeup still requires execution (excluding pure
    /// persistence/saving waits).
    pub(crate) fn has_active_execution_with_entry(
        &self,
        entry_state: &mut crate::application::entry::State,
    ) -> bool {
        let state = self.state.lock().expect("coord lock");
        self.active_finite_background_tasks() > 0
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
                if op.status.is_active() {
                    tokens.push(op.cancel_token.clone());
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
                .is_none_or(|tools| tools.contains(&crate::definition::BuiltinTool::AskUser))
        })
    }
}
