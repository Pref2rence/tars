use super::directory::AgentDirectory;
use super::types::*;
use crate::application::agent::{AgentSnapshot, AgentUnit};
use crate::application::entry::Entry;
use crate::application::host::HostInner;
use crate::application::repair;
use crate::events::{
    BackgroundTaskRegistry, ConsumedInboxEvents, DrainedNotification, EventSourceKind, InboxEvent,
    OnParentComplete, OperationExecutionMode, OperationStatus, SessionBus, WakePolicy,
};
use crate::permission::ApprovalsHub;
use crate::store::{AdmitOperationRequest, OutboxCommitRequest, StoreError};
use crate::tools::BackgroundShellRegistry;
use crate::usage::SessionUsage;
use causa::kernel::{CancellationToken, TurnId};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

pub(super) const ROLE_PROMPT_SOURCE: &str = "tars:agent-role";

/// A restored result is distinct from a live operation with no output.
#[derive(Clone)]
pub(super) enum OperationOutput {
    Resident(Option<String>),
    Stored,
}

/// Only active operations own cancellation and waiter state. Terminal
/// records retain their identity and outcome for replay and ancestry.
#[derive(Clone)]
pub(super) struct OperationRuntime {
    pub(super) cancel_token: CancellationToken,
    pub(super) completion_notify: Arc<Notify>,
}

impl OperationRuntime {
    pub(super) fn new(cancel_token: CancellationToken) -> Self {
        Self {
            cancel_token,
            completion_notify: Arc::new(Notify::new()),
        }
    }

    pub(super) fn restore(status: OperationStatus) -> Option<Self> {
        status
            .is_active()
            .then(|| Self::new(CancellationToken::new()))
    }
}

#[derive(Clone)]
pub(super) struct OperationRecord {
    pub(super) operation_id: String,
    pub(super) target_agent_id: String,
    pub(super) parent_operation_id: Option<String>,
    pub(super) parent_agent_id: Option<String>,
    pub(super) root_turn_id: Option<TurnId>,
    pub(super) dedup_fingerprint: Option<String>,
    pub(super) execution_mode: OperationExecutionMode,
    pub(super) on_parent_complete: OnParentComplete,
    pub(super) depth: u32,
    pub(super) status: OperationStatus,
    pub(super) output: OperationOutput,
    pub(super) error: Option<String>,
    pub(super) finished_at_ms: Option<u64>,
    pub(super) runtime: Option<OperationRuntime>,
    pub(super) suppress_wake: bool,
}

impl OperationRecord {
    pub(super) fn to_receipt(&self, replayed: bool) -> OperationReceipt {
        OperationReceipt {
            agent_id: self.target_agent_id.clone(),
            operation_id: self.operation_id.clone(),
            status: self.status,
            replayed,
        }
    }

    pub(super) fn to_outcome(&self, result_text: Option<String>) -> OperationOutcome {
        let result_bytes = result_text.as_deref().map_or(0, str::len);
        OperationOutcome {
            agent_id: self.target_agent_id.clone(),
            operation_id: self.operation_id.clone(),
            status: self.status,
            result_text,
            result_bytes,
            error: self.error.clone(),
        }
    }
}

pub(super) struct QueuedOutbox {
    pub(super) req: OutboxCommitRequest,
    /// `true` when queued after `StoreError::PendingCommit` (never touched
    /// `WriterState::pending_outbox`), so `expected_session_revision` can safely
    /// refresh on retry once the blocking commit clears.
    pub(super) deferred_before_write: bool,
}

pub(super) struct PendingReactiveAdmit {
    pub(super) admit_req: AdmitOperationRequest,
    pub(super) prompt: String,
    pub(super) timeout_secs: u64,
    pub(super) drained: DrainedNotification,
}

#[derive(Default)]
pub(super) struct ShellDeliveryState {
    pub(super) finishing: bool,
    pub(super) suppress_wake: bool,
}

pub(super) struct CoordinatorState {
    pub(super) config: CoordinatorConfig,
    pub(super) agents: AgentDirectory,
    pub(super) agent_order: Vec<String>,
    pub(super) operations: HashMap<String, OperationRecord>,
    pub(super) dedup_index: HashMap<(Option<String>, String), String>,
    pub(super) active_root_turn: Option<TurnId>,
    pub(super) auto_wakeup_turns: HashSet<TurnId>,
    pub(super) save_blocked: Option<Arc<StoreError>>,
    pub(super) abandoned_admit: Option<AdmitOperationRequest>,
    pub(super) pending_admits: VecDeque<PendingReactiveAdmit>,
    pub(super) pending_outboxes: VecDeque<QueuedOutbox>,
    /// Track shell wake suppression from registration to inbox publication.
    pub(super) shell_deliveries: HashMap<String, ShellDeliveryState>,
    pub(super) active_tasks: HashMap<String, JoinHandle<()>>,
    pub(super) utility_tasks: Vec<JoinHandle<()>>,
    pub(super) scheduler_task: Option<JoinHandle<()>>,
    pub(super) child_saves_in_flight: usize,
    pub(super) admissions_in_flight: usize,
    pub(super) pending_caller_ops: HashMap<String, usize>,
    pub(super) pending_child_ops: usize,
}

impl CoordinatorState {
    pub(super) fn has_shell_delivery_in_flight(&self) -> bool {
        self.shell_deliveries.values().any(|shell| shell.finishing)
    }
}

pub(super) struct AdmissionInFlightGuard(pub(super) Arc<SessionCoordinator>);

impl Drop for AdmissionInFlightGuard {
    fn drop(&mut self) {
        {
            let mut state = self.0.state.lock().expect("coord lock");
            state.admissions_in_flight = state.admissions_in_flight.saturating_sub(1);
        }
        self.0.state_changed.notify_waiters();
    }
}

pub(super) struct ConcurrencyReservationGuard {
    pub(super) coord: Arc<SessionCoordinator>,
    caller_agent_id: String,
    counts_as_child: bool,
    pub(super) committed: bool,
}

impl ConcurrencyReservationGuard {
    pub(super) fn new(
        coord: &Arc<SessionCoordinator>,
        caller_agent_id: &str,
        counts_as_child: bool,
    ) -> Self {
        Self {
            coord: Arc::clone(coord),
            caller_agent_id: caller_agent_id.to_owned(),
            counts_as_child,
            committed: false,
        }
    }

    pub(super) fn commit_under_lock(&mut self, state: &mut CoordinatorState) {
        if !self.committed {
            Self::release_from_state(state, &self.caller_agent_id, self.counts_as_child);
            self.committed = true;
        }
    }

    fn release_from_state(
        state: &mut CoordinatorState,
        caller_agent_id: &str,
        counts_as_child: bool,
    ) {
        if let Some(count) = state.pending_caller_ops.get_mut(caller_agent_id) {
            if *count <= 1 {
                state.pending_caller_ops.remove(caller_agent_id);
            } else {
                *count -= 1;
            }
        }
        if counts_as_child {
            state.pending_child_ops = state.pending_child_ops.saturating_sub(1);
        }
    }
}

impl Drop for ConcurrencyReservationGuard {
    fn drop(&mut self) {
        if !self.committed {
            let mut state = self.coord.state.lock().expect("coord lock");
            Self::release_from_state(&mut state, &self.caller_agent_id, self.counts_as_child);
        }
    }
}

pub(super) struct TargetAgentReservation {
    pub(super) coord: Arc<SessionCoordinator>,
    pub(super) target_agent_id: String,
    pub(super) operation_id: String,
    pub(super) committed: bool,
}

impl Drop for TargetAgentReservation {
    fn drop(&mut self) {
        if !self.committed {
            {
                let mut state = self.coord.state.lock().expect("coord lock");
                if let Some(unit) = state.agents.get_mut(&self.target_agent_id)
                    && unit.active_operation_id.as_deref() == Some(&self.operation_id)
                {
                    unit.active_operation_id = None;
                }
                state.active_tasks.remove(&self.operation_id);
            }
            self.coord.wakeup_notify.notify_one();
            self.coord.state_changed.notify_waiters();
        }
    }
}

pub(super) enum AdmittedOutcome {
    Immediate(SpawnAgentOutcome),
    WaitSync(String),
}

/// Event-driven multi-agent coordinator owned per active session instance.
pub(crate) struct SessionCoordinator {
    pub(super) session_id: String,
    pub(super) entry_agent_id: String,
    pub(super) persistent: bool,
    pub(in crate::application) host: Arc<HostInner>,
    pub(super) entry: Weak<Entry>,
    pub(super) bus: Arc<SessionBus>,
    pub(super) background_tasks: Arc<BackgroundTaskRegistry>,
    pub(super) background_shells: Arc<BackgroundShellRegistry>,
    pub(super) approvals: Arc<ApprovalsHub>,
    pub(super) writer_gate: Arc<tokio::sync::Mutex<()>>,
    pub(crate) wakeup_notify: Arc<Notify>,
    pub(crate) state_changed: Arc<Notify>,
    pub(super) shutdown: AtomicBool,
    pub(super) transient_event_seq: std::sync::atomic::AtomicI64,
    pub(super) state: Mutex<CoordinatorState>,
}

pub(super) type InboxDrainHandleSnapshot = crate::events::InboxDrainHandle;

pub(super) struct EntryLiveSummary {
    generation: u64,
    material_revision: Option<u64>,
    active_operation_id: Option<String>,
    usage: Option<SessionUsage>,
}

impl EntryLiveSummary {
    pub(super) fn from_state(state: &crate::application::entry::State) -> Self {
        Self {
            generation: state.generation,
            material_revision: state.revision,
            active_operation_id: state.active.as_ref().map(|w| w.turn_id.0.clone()),
            usage: state.owner.as_ref().map(|o| o.session_usage()),
        }
    }

    pub(super) fn apply_to_snapshot(&self, snap: &mut AgentSnapshot) {
        snap.generation = self.generation;
        if let Some(rev) = self.material_revision {
            snap.material_revision = rev;
        }
        if let Some(active_id) = &self.active_operation_id {
            snap.active_operation_id = Some(active_id.clone());
        }
        if let Some(usage) = &self.usage {
            snap.usage = *usage;
        }
    }
}

pub(super) fn passes_agent_guards(
    agent_id: &str,
    entry_agent_id: &str,
    unit: &AgentUnit,
    entry_state: &mut crate::application::entry::State,
    entry_media_vault: Option<&crate::media::MediaVault>,
) -> bool {
    if !unit.is_idle_for_wakeup() || unit.assembly_error.is_some() {
        return false;
    }
    if agent_id == entry_agent_id {
        if entry_state.active.is_some()
            || entry_state.pending.is_some()
            || entry_state.save_requested
            || entry_state.compacting
            || entry_state.forking > 0
        {
            return false;
        }
        let Some(owner) = entry_state.owner.as_mut() else {
            return false;
        };
        let history = owner.history_entries();
        let artifacts = owner.compaction().and_then(|c| c.history());
        let ready = owner
            .with_context(|ctx| {
                repair::admission_check_with_media(
                    ctx,
                    &history,
                    artifacts.as_deref(),
                    entry_media_vault,
                )
            })
            .is_ok_and(|res| res.is_ok());
        return ready;
    }
    !unit.needs_repair()
}

pub(super) fn remove_consumed_from_pending(
    pending: &mut Vec<InboxEvent>,
    consumed: &ConsumedInboxEvents,
) {
    if consumed.delivered_ids.is_empty() && consumed.dropped_ids.is_empty() {
        return;
    }
    pending.retain(|ev| {
        !consumed.delivered_ids.contains(&ev.event_id)
            && !consumed.dropped_ids.contains(&ev.event_id)
    });
}

pub(super) fn collect_root_turn_cascade(
    state: &mut CoordinatorState,
    turn_id: &TurnId,
    parent_completed_normally: bool,
) -> (Vec<CancellationToken>, Vec<String>, Vec<String>) {
    let direct_children: Vec<String> = state
        .operations
        .values()
        .filter(|op| op.root_turn_id.as_ref() == Some(turn_id) && op.parent_operation_id.is_none())
        .map(|op| op.operation_id.clone())
        .collect();

    if direct_children.is_empty() {
        return (Vec::new(), Vec::new(), Vec::new());
    }

    let mut tokens = Vec::new();
    let mut suppress_ids = Vec::new();
    let mut cancelled_ops = Vec::new();

    if parent_completed_normally {
        for child_id in direct_children {
            let should_cancel = state.operations.get(&child_id).is_some_and(|op| {
                op.status.is_active() && op.on_parent_complete == OnParentComplete::Cancel
            });
            if should_cancel {
                let subtree = collect_operation_subtree(&state.operations, &child_id);
                for id in subtree {
                    if let Some(op) = state.operations.get_mut(&id) {
                        op.suppress_wake = true;
                        if let Some(runtime) = &op.runtime {
                            tokens.push(runtime.cancel_token.clone());
                            cancelled_ops.push(id.clone());
                        }
                    }
                    suppress_ids.push(id);
                }
            }
        }
    } else {
        for child_id in direct_children {
            let subtree = collect_operation_subtree(&state.operations, &child_id);
            for id in subtree {
                if let Some(op) = state.operations.get_mut(&id) {
                    op.suppress_wake = true;
                    if let Some(runtime) = &op.runtime {
                        tokens.push(runtime.cancel_token.clone());
                        cancelled_ops.push(id.clone());
                    }
                }
                suppress_ids.push(id);
            }
        }
    }

    suppress_in_memory_events_for_sources(&mut state.agents, &suppress_ids);
    (tokens, suppress_ids, cancelled_ops)
}

pub(super) fn collect_normal_completion_cascade(
    operations: &mut HashMap<String, OperationRecord>,
    agents: &mut AgentDirectory,
    parent_operation_id: &str,
) -> (Vec<CancellationToken>, Vec<String>) {
    let direct_cancel_children: Vec<String> = operations
        .values()
        .filter(|op| {
            op.parent_operation_id.as_deref() == Some(parent_operation_id)
                && op.status.is_active()
                && op.on_parent_complete == OnParentComplete::Cancel
        })
        .map(|op| op.operation_id.clone())
        .collect();

    if direct_cancel_children.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut tokens = Vec::new();
    let mut suppress_ids = Vec::new();
    for child_id in direct_cancel_children {
        let subtree = collect_operation_subtree(operations, &child_id);
        for id in subtree {
            if let Some(op) = operations.get_mut(&id) {
                op.suppress_wake = true;
                if let Some(runtime) = &op.runtime {
                    tokens.push(runtime.cancel_token.clone());
                }
            }
            suppress_ids.push(id);
        }
    }
    suppress_in_memory_events_for_sources(agents, &suppress_ids);
    (tokens, suppress_ids)
}

pub(super) fn collect_operation_subtree(
    operations: &HashMap<String, OperationRecord>,
    root_op_id: &str,
) -> Vec<String> {
    let mut children_by_parent: HashMap<&str, Vec<&str>> = HashMap::new();
    for op in operations.values() {
        if let Some(parent) = op.parent_operation_id.as_deref() {
            children_by_parent
                .entry(parent)
                .or_default()
                .push(op.operation_id.as_str());
        }
    }

    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut result = Vec::new();
    if operations.contains_key(root_op_id) {
        visited.insert(root_op_id.to_owned());
        queue.push_back(root_op_id.to_owned());
        result.push(root_op_id.to_owned());
    }
    while let Some(current) = queue.pop_front() {
        let Some(children) = children_by_parent.get(current.as_str()) else {
            continue;
        };
        for &child in children {
            if visited.insert(child.to_owned()) {
                result.push(child.to_owned());
                queue.push_back(child.to_owned());
            }
        }
    }
    result
}

pub(super) fn suppress_in_memory_events_for_sources(
    agents: &mut AgentDirectory,
    source_ids: &[String],
) {
    if source_ids.is_empty() {
        return;
    }
    for (_, unit) in agents.initialized_mut() {
        for ev in &mut unit.pending_events {
            if ev.source_kind == EventSourceKind::AgentOperation
                && source_ids.iter().any(|id| id == &ev.source_id)
            {
                ev.wake_policy = WakePolicy::SuppressWake;
            }
        }
    }
}

pub(super) fn has_ancestor_agent<'a>(
    operations: &'a HashMap<String, OperationRecord>,
    mut current_op_id: Option<&'a str>,
    target_agent_id: &str,
) -> bool {
    let mut visited = HashSet::new();
    while let Some(op_id) = current_op_id {
        if !visited.insert(op_id) {
            break;
        }
        let Some(op) = operations.get(op_id) else {
            break;
        };
        if op.target_agent_id == target_agent_id {
            return true;
        }
        current_op_id = op.parent_operation_id.as_deref();
    }
    false
}

pub(super) fn reserve_concurrency_slot_in_state(
    state: &mut CoordinatorState,
    caller_agent_id: &str,
    entry_agent_id: &str,
    counts_as_child: bool,
) -> Result<(), CoordinatorError> {
    let caller_pending = state
        .pending_caller_ops
        .get(caller_agent_id)
        .copied()
        .unwrap_or(0);
    let caller_active = state
        .operations
        .values()
        .filter(|op| {
            op.status.is_active() && op.parent_agent_id.as_deref() == Some(caller_agent_id)
        })
        .count()
        + caller_pending;
    if caller_active >= state.config.max_active_ops_per_agent {
        return Err(CoordinatorError::AgentConcurrencyLimit {
            limit: state.config.max_active_ops_per_agent,
        });
    }
    let session_child_active = state
        .operations
        .values()
        .filter(|op| op.status.is_active() && op.target_agent_id != entry_agent_id)
        .count()
        + state.pending_child_ops;
    if session_child_active >= state.config.max_active_child_ops_per_session {
        return Err(CoordinatorError::SessionConcurrencyLimit {
            limit: state.config.max_active_child_ops_per_session,
        });
    }
    *state
        .pending_caller_ops
        .entry(caller_agent_id.to_owned())
        .or_insert(0) += 1;
    if counts_as_child {
        state.pending_child_ops += 1;
    }
    Ok(())
}

pub(super) fn rollback_child_reactive_wakeup(
    state: &mut CoordinatorState,
    op_id: &str,
    target_agent_id: &str,
    drained: &DrainedNotification,
) {
    state.operations.remove(op_id);
    if let Some(unit) = state.agents.get_mut(target_agent_id) {
        if unit.active_operation_id.as_deref() == Some(op_id) {
            unit.active_operation_id = None;
        }
        unit.auto_wakeups_in_cycle = unit.auto_wakeups_in_cycle.saturating_sub(1);
        unit.inbox.restore_drained(drained);
    }
}

pub(super) struct ActiveOperationSlotGuard(pub(super) Arc<Mutex<Option<String>>>);

impl Drop for ActiveOperationSlotGuard {
    fn drop(&mut self) {
        *self.0.lock().expect("active op slot lock") = None;
    }
}
