use super::state::*;
use crate::application::entry::Entry;
use crate::application::saving;
use crate::application::types::*;
use crate::events::{
    DrainedNotification, EventDeliveryState, OnParentComplete, OperationExecutionMode,
    OperationStatus, SessionEvent, TASK_NOTIFICATION_SOURCE, WakePolicy,
};
use crate::session::SubmitRequest;
use crate::store::{AdmitOperationOutcome, AdmitOperationRequest};
use causa::kernel::{BlockContent, BlockMeta, CancellationToken, ContextBlock, Role};
use causa::runtime::new_block_id;
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl SessionCoordinator {
    // -----------------------------------------------------------------------
    // Plane 1: 7-Guard Idle Reactive Wakeup Scheduler + 0ms / 50ms Debounce
    // -----------------------------------------------------------------------

    pub(super) async fn run_scheduler(self: Arc<Self>) {
        loop {
            // Drop the candidate-search `notified` future before entering sibling debounce
            // so its FIFO waiter slot cannot swallow the final sibling's wakeup signal.
            let target_agent_id = loop {
                let notified = self.wakeup_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.shutdown.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(candidate) = self.find_wakeup_candidate().await {
                    break candidate;
                }
                notified.await;
            };

            // Sibling debounce: 0 ms if no active finite sibling tasks exist; otherwise up to sibling_debounce (50 ms).
            let debounce = self
                .state
                .lock()
                .expect("coord lock")
                .config
                .sibling_debounce;
            if self
                .background_tasks
                .active_sibling_count(&target_agent_id, None)
                > 0
                && !debounce.is_zero()
            {
                let deadline = tokio::time::Instant::now() + debounce;
                loop {
                    if self.shutdown.load(Ordering::SeqCst)
                        || self
                            .background_tasks
                            .active_sibling_count(&target_agent_id, None)
                            == 0
                    {
                        break;
                    }
                    let woken = self.wakeup_notify.notified();
                    tokio::pin!(woken);
                    woken.as_mut().enable();
                    if self.shutdown.load(Ordering::SeqCst)
                        || self
                            .background_tasks
                            .active_sibling_count(&target_agent_id, None)
                            == 0
                    {
                        break;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep_until(deadline) => break,
                        _ = woken => {}
                    }
                }
            }

            if self.shutdown.load(Ordering::SeqCst) {
                return;
            }

            // Re-evaluate all 7 guards after debounce, then submit reactive turn atomically!
            self.try_trigger_wakeup(&target_agent_id).await;
        }
    }

    async fn find_wakeup_candidate(&self) -> Option<String> {
        let entry = self.entry.upgrade()?;
        loop {
            enum Step {
                Ready(String),
                VerifySpilled(
                    String,
                    u64,
                    crate::application::repair::PendingAdmissionCheck,
                ),
                Overflow(String, usize),
                None,
            }
            let step = {
                let entry_state = entry.lock();
                if entry_state.lifecycle != Lifecycle::Open
                    || entry_state.closing.is_some()
                    || matches!(entry_state.save, SaveStatus::SaveBlocked { .. })
                    || entry_state.fault.is_some()
                {
                    return None;
                }

                let state = self.state.lock().expect("coord lock");
                if state.save_blocked.is_some() {
                    return None;
                }
                let max_auto = state.config.max_auto_wakeups;
                let mut found = Step::None;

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
                    if !passes_agent_guards(agent_id, &self.entry_agent_id, unit, &entry_state) {
                        continue;
                    }
                    let Ok(check) = unit.prepare_admission_check() else {
                        continue;
                    };
                    if check.has_immediate_failure() {
                        continue;
                    }
                    if check.has_spilled_checks() {
                        found = Step::VerifySpilled(agent_id.clone(), unit.generation, check);
                        break;
                    }
                    if unit.auto_wakeups_in_cycle >= max_auto {
                        found = Step::Overflow(agent_id.clone(), max_auto);
                        break;
                    }
                    found = Step::Ready(agent_id.clone());
                    break;
                }
                found
            };

            match step {
                Step::Ready(id) => return Some(id),
                Step::None => return None,
                Step::Overflow(agent_id, max_auto) => {
                    self.downgrade_overflow_wakeups(&entry, &agent_id, max_auto)
                        .await;
                    return None;
                }
                Step::VerifySpilled(agent_id, checked_gen, check) => {
                    let ok = saving::io_semaphore(&self.entry_io_or_host(), move || check.finish())
                        .await
                        .is_ok();
                    if ok {
                        // Re-check overflow/guards on next iteration or return candidate if under limit.
                        let under_limit = {
                            let entry_state = entry.lock();
                            let state = self.state.lock().expect("coord lock");
                            let max_auto = state.config.max_auto_wakeups;
                            state.agents.initialized(&agent_id).and_then(|unit| {
                                if unit.generation == checked_gen
                                    && unit
                                        .pending_events
                                        .iter()
                                        .any(|e| e.wake_policy == WakePolicy::WakeIfIdle)
                                    && passes_agent_guards(
                                        &agent_id,
                                        &self.entry_agent_id,
                                        unit,
                                        &entry_state,
                                    )
                                {
                                    Some(unit.auto_wakeups_in_cycle < max_auto)
                                } else {
                                    None
                                }
                            })
                        };
                        match under_limit {
                            Some(true) => return Some(agent_id),
                            Some(false) | None => continue,
                        }
                    } else {
                        {
                            let mut state = self.state.lock().expect("coord lock");
                            if let Some(unit) = state.agents.get_mut(&agent_id)
                                && unit.generation == checked_gen
                            {
                                unit.wakeup_repair_blocked_gen = Some(checked_gen);
                            }
                        }
                        self.state_changed.notify_waiters();
                        continue;
                    }
                }
            }
        }
    }

    async fn downgrade_overflow_wakeups(
        &self,
        entry: &Arc<Entry>,
        agent_id: &str,
        max_auto_wakeups: usize,
    ) {
        let mut downgraded_ids = Vec::new();
        let writer_for_outbox = if self.persistent {
            entry.lock().writer.clone()
        } else {
            None
        };
        if let Some(writer) = writer_for_outbox {
            let _g = self.writer_gate.lock().await;
            let aid = agent_id.to_owned();
            if let Ok(ids) =
                saving::io(&self.host, move || writer.downgrade_agent_wakeups(&aid)).await
            {
                downgraded_ids = ids;
            }
        }
        {
            let mut state = self.state.lock().expect("coord lock");
            if let Some(unit) = state.agents.get_mut(agent_id) {
                for ev in &mut unit.pending_events {
                    if ev.wake_policy == WakePolicy::WakeIfIdle {
                        ev.wake_policy = WakePolicy::DeliverOnNextTurn;
                        if !self.persistent {
                            downgraded_ids.push(ev.event_id);
                        }
                    }
                }
            }
        }
        for event_id in downgraded_ids {
            self.bus.publish(SessionEvent::InboxEventChanged {
                session_id: self.session_id.clone(),
                target_agent_id: agent_id.to_owned(),
                event_id,
                state: EventDeliveryState::Pending,
                wake_policy: WakePolicy::DeliverOnNextTurn,
            });
        }
        self.bus.publish(SessionEvent::AutoWakeupLimitReached {
            session_id: self.session_id.clone(),
            agent_id: agent_id.to_owned(),
            max_auto_wakeups,
        });
        self.state_changed.notify_waiters();
    }

    async fn try_trigger_wakeup(self: &Arc<Self>, target_agent_id: &str) {
        let Some(entry) = self.entry.upgrade() else {
            return;
        };

        let mut verified_spilled_gen: Option<u64> = None;
        let mut overflow_max = None;
        let mut submitted_root_op_id: Option<String> = None;
        let child_reactive_work: Option<(
            String,
            DrainedNotification,
            u64,
            u32,
            CancellationToken,
        )> = loop {
            let pending_spilled = {
                let mut entry_state = entry.lock();
                if entry_state.lifecycle != Lifecycle::Open
                    || entry_state.closing.is_some()
                    || entry_state.forking > 0
                    || entry_state.rewinding
                    || matches!(entry_state.save, SaveStatus::SaveBlocked { .. })
                    || entry_state.fault.is_some()
                {
                    return;
                }

                let mut state = self.state.lock().expect("coord lock");
                if state.save_blocked.is_some() {
                    return;
                }
                let max_auto = state.config.max_auto_wakeups;
                let timeout_secs = state.config.default_operation_timeout_secs;
                let (is_overflow, spilled_check) = {
                    let Some(unit) = state.agents.get(target_agent_id) else {
                        return;
                    };
                    if !unit
                        .pending_events
                        .iter()
                        .any(|e| e.wake_policy == WakePolicy::WakeIfIdle)
                    {
                        return;
                    }
                    if !passes_agent_guards(
                        target_agent_id,
                        &self.entry_agent_id,
                        unit,
                        &entry_state,
                    ) {
                        return;
                    }
                    let Ok(check) = unit.prepare_admission_check() else {
                        return;
                    };
                    if check.has_immediate_failure() {
                        return;
                    }
                    let spilled = if check.has_spilled_checks()
                        && verified_spilled_gen != Some(unit.generation)
                    {
                        Some((unit.generation, check))
                    } else {
                        None
                    };
                    (unit.auto_wakeups_in_cycle >= max_auto, spilled)
                };
                if let Some(spilled) = spilled_check {
                    Some(spilled)
                } else if is_overflow {
                    overflow_max = Some(max_auto);
                    break None;
                } else if target_agent_id == self.entry_agent_id {
                    let capacity = entry_state
                        .definition
                        .as_ref()
                        .map(|d| d.retained_work_capacity);
                    let (handle, pre_turn_block_count, pre_turn_history, drained) = {
                        let state_ref = &mut *state;
                        let agents = &mut state_ref.agents;
                        let auto_wakeup_turns = &mut state_ref.auto_wakeup_turns;
                        let Some(unit) = agents.get_mut(target_agent_id) else {
                            return;
                        };
                        let Some(handle) = unit.handle.clone() else {
                            return;
                        };
                        if let (Some(capacity), Some(engine)) = (capacity, unit.engine.as_mut()) {
                            while engine.retained_count() >= capacity {
                                if let Some(candidate) = engine
                                    .retained()
                                    .into_iter()
                                    .find(|w| w.finished && w.read && !w.uncommitted)
                                    .map(|w| w.work)
                                {
                                    if engine.forget(&candidate).is_err() {
                                        break;
                                    }
                                    auto_wakeup_turns.remove(&candidate.turn_id);
                                    continue;
                                }
                                if let Some(wakeup_candidate) = engine
                                    .retained()
                                    .into_iter()
                                    .find(|w| {
                                        w.finished
                                            && !w.uncommitted
                                            && auto_wakeup_turns.contains(&w.work.turn_id)
                                    })
                                    .map(|w| w.work)
                                {
                                    let _ = handle.observe(&wakeup_candidate);
                                    if engine.forget(&wakeup_candidate).is_err() {
                                        break;
                                    }
                                    auto_wakeup_turns.remove(&wakeup_candidate.turn_id);
                                    continue;
                                }
                                break;
                            }
                        }
                        let Some(drained) = unit.inbox.drain_notification_detailed() else {
                            return;
                        };
                        unit.auto_wakeups_in_cycle += 1;
                        if let Some(wt) = unit.resources.as_ref().and_then(|r| r.workspace_tools())
                        {
                            let _ = wt.take_staged_checkpoint_files();
                        }
                        let count = unit.inspect_context(|ctx| ctx.blocks().len()).unwrap_or(0);
                        let history = unit.history_entries();
                        (handle, count, history, drained)
                    };
                    let block = ContextBlock::new(
                        new_block_id(),
                        BlockContent::text(Role::User, drained.rendered.clone()),
                        BlockMeta::from_source(TASK_NOTIFICATION_SOURCE),
                    );
                    let anchor_blocks = [block.clone()];
                    match handle.submit(SubmitRequest {
                        request_key: uuid::Uuid::now_v7().to_string(),
                        blocks: vec![block],
                    }) {
                        Ok(receipt) => {
                            submitted_root_op_id = Some(receipt.work.turn_id.0.clone());
                            if let Some(unit) = state.agents.get_mut(target_agent_id) {
                                unit.active_work = Some(receipt.work.clone());
                                unit.active_operation_id = Some(receipt.work.turn_id.0.clone());
                            }
                            state.active_root_turn = Some(receipt.work.turn_id.clone());
                            state.auto_wakeup_turns.insert(receipt.work.turn_id.clone());
                            let turn_seq = entry_state.next_checkpoint_turn();
                            entry_state.pending_turn_anchor =
                                Some(crate::application::checkpoints::build_pending_anchor(
                                    receipt.work.clone(),
                                    turn_seq,
                                    &anchor_blocks,
                                    &[],
                                    pre_turn_block_count,
                                    &pre_turn_history,
                                ));
                            entry_state.root_work_seq = entry_state.root_work_seq.saturating_add(1);
                            entry_state.last_root_work = Some(receipt.work);
                            if entry_state.persistent {
                                entry_state.save = SaveStatus::Dirty {
                                    base_revision: entry_state.revision,
                                    material_version: crate::application::MaterialVersion {
                                        target: entry.target.clone(),
                                        generation: state
                                            .agents
                                            .get(target_agent_id)
                                            .map_or(0, |u| u.generation),
                                    },
                                };
                            }
                            entry.notify();
                        }
                        Err(_) => {
                            // Rollback counter and restore mailbox so failed wakeup never loses events.
                            if let Some(unit) = state.agents.get_mut(target_agent_id) {
                                unit.auto_wakeups_in_cycle =
                                    unit.auto_wakeups_in_cycle.saturating_sub(1);
                                unit.inbox.restore_drained(&drained);
                            }
                        }
                    }
                    break None;
                } else {
                    let Some(unit) = state.agents.get_mut(target_agent_id) else {
                        return;
                    };
                    let Some(drained) = unit.inbox.drain_notification_detailed() else {
                        return;
                    };
                    let _ = unit.inbox.take_consumed();
                    unit.auto_wakeups_in_cycle += 1;
                    let op_id = uuid::Uuid::now_v7().to_string();
                    unit.active_operation_id = Some(op_id.clone());
                    let timeout = unit
                        .descriptor
                        .definition
                        .work_timeout_secs
                        .unwrap_or(timeout_secs);
                    let depth = unit.depth;
                    let cancel_token = CancellationToken::new();
                    state.operations.insert(
                        op_id.clone(),
                        OperationRecord {
                            operation_id: op_id.clone(),
                            target_agent_id: target_agent_id.to_owned(),
                            parent_operation_id: None,
                            parent_agent_id: None,
                            root_turn_id: None,
                            dedup_fingerprint: None,
                            execution_mode: OperationExecutionMode::Background,
                            on_parent_complete: OnParentComplete::Continue,
                            depth,
                            status: OperationStatus::Creating,
                            output: OperationOutput::Resident(None),
                            error: None,
                            finished_at_ms: None,
                            runtime: Some(OperationRuntime::new(cancel_token.clone())),
                            suppress_wake: false,
                        },
                    );
                    break Some((op_id, drained, timeout, depth, cancel_token));
                }
            };
            if let Some((checked_gen, check)) = pending_spilled {
                let ok = saving::io_semaphore(&self.entry_io_or_host(), move || check.finish())
                    .await
                    .is_ok();
                if ok {
                    verified_spilled_gen = Some(checked_gen);
                    continue;
                }
                {
                    let mut state = self.state.lock().expect("coord lock");
                    if let Some(unit) = state.agents.get_mut(target_agent_id)
                        && unit.generation == checked_gen
                    {
                        unit.wakeup_repair_blocked_gen = Some(checked_gen);
                    }
                }
                self.state_changed.notify_waiters();
                self.wakeup_notify.notify_one();
                return;
            }
        };

        if let Some(operation_id) = submitted_root_op_id {
            self.bus.publish(SessionEvent::OperationStateChanged {
                session_id: self.session_id.clone(),
                operation_id,
                target_agent_id: self.entry_agent_id.clone(),
                parent_operation_id: None,
                status: OperationStatus::Running,
            });
            self.state_changed.notify_waiters();
        }

        if let Some(max_auto) = overflow_max {
            self.downgrade_overflow_wakeups(&entry, target_agent_id, max_auto)
                .await;
            return;
        }

        if let Some((op_id, drained, timeout, depth, cancel_token)) = child_reactive_work {
            let prompt = drained.rendered.clone();
            let writer = if self.persistent {
                entry.lock().writer.clone()
            } else {
                None
            };
            if let Some(writer) = writer {
                let _writer_guard = self.writer_gate.lock().await;
                let aborted = self.check_open_and_unblocked(&entry).is_err()
                    || cancel_token.is_cancelled()
                    || self.shutdown.load(Ordering::SeqCst);
                if aborted {
                    let mut state = self.state.lock().expect("coord lock");
                    rollback_child_reactive_wakeup(&mut state, &op_id, target_agent_id, &drained);
                    drop(state);
                    self.state_changed.notify_waiters();
                    return;
                }
                let input_json = serde_json::to_string(&serde_json::json!({
                    "kind": "reactive_wakeup",
                    "prompt": &prompt,
                }))
                .unwrap_or_else(|_| "{}".into());
                let admit_req = AdmitOperationRequest {
                    commit_id: uuid::Uuid::now_v7().to_string(),
                    operation_id: op_id.clone(),
                    target_agent_id: target_agent_id.to_owned(),
                    parent_operation_id: None,
                    parent_agent_id: None,
                    source_block_id: None,
                    dedup_fingerprint: None,
                    execution_mode: OperationExecutionMode::Background,
                    on_parent_complete: OnParentComplete::Continue,
                    depth,
                    input_json,
                    created_at_ms: crate::time::current_time_ms(),
                    new_agent: None,
                };
                let w = writer.clone();
                let req_clone = admit_req.clone();
                match saving::write_io(&self.host, req_clone.commit_id.clone(), move || {
                    w.admit_operation(&req_clone)
                })
                .await
                {
                    Ok(AdmitOperationOutcome::Admitted {
                        session_revision, ..
                    }) => {
                        entry.lock().reflect_writer_revision(session_revision);
                    }
                    Ok(AdmitOperationOutcome::Replayed(_))
                    | Ok(AdmitOperationOutcome::DedupConflict { .. }) => {
                        let mut state = self.state.lock().expect("coord lock");
                        rollback_child_reactive_wakeup(
                            &mut state,
                            &op_id,
                            target_agent_id,
                            &drained,
                        );
                        drop(state);
                        self.state_changed.notify_waiters();
                        return;
                    }
                    Err(store_err) => {
                        self.handle_child_reactive_admit_failure(
                            &entry, &writer, store_err, admit_req, prompt, timeout, drained,
                        );
                        return;
                    }
                }
            }
            self.bus.publish(SessionEvent::OperationStateChanged {
                session_id: self.session_id.clone(),
                operation_id: op_id.clone(),
                target_agent_id: target_agent_id.to_owned(),
                parent_operation_id: None,
                status: OperationStatus::Creating,
            });
            self.spawn_operation_task(op_id, prompt, timeout, None, None, Some(drained));
            self.state_changed.notify_waiters();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_child_reactive_admit_failure(
        &self,
        entry: &Arc<Entry>,
        writer: &crate::store::Writer,
        store_err: Arc<crate::store::StoreError>,
        admit_req: AdmitOperationRequest,
        prompt: String,
        timeout_secs: u64,
        drained: DrainedNotification,
    ) {
        let is_pending_commit = matches!(&*store_err, crate::store::StoreError::PendingCommit);
        let retain_pending_admit = !is_pending_commit
            && (writer.pending_kind() == crate::store::PendingWriterKind::Admit
                || matches!(
                    &*store_err,
                    crate::store::StoreError::CommitOutcomeUnknown { .. }
                        | crate::store::StoreError::Poisoned
                ));
        // Strictly maintain Entry::state -> Coordinator::state lock ordering.
        {
            let mut es = entry.lock();
            if !is_pending_commit || !matches!(es.save, SaveStatus::SaveBlocked { .. }) {
                es.save = SaveStatus::SaveBlocked {
                    error: store_err.clone(),
                    commit_id: admit_req.commit_id.clone(),
                    material_version: entry.version(&es),
                };
                es.error = Some(ApplicationError::SaveBlocked(store_err.clone()));
                entry.changed();
            }
            let mut state = self.state.lock().expect("coord lock");
            if state.save_blocked.is_none() || !is_pending_commit {
                state.save_blocked = Some(store_err);
            }
            if retain_pending_admit {
                state.pending_admits.push_back(PendingReactiveAdmit {
                    admit_req,
                    prompt,
                    timeout_secs,
                    drained,
                });
            } else {
                let op_id = admit_req.operation_id;
                let target_agent_id = admit_req.target_agent_id;
                rollback_child_reactive_wakeup(&mut state, &op_id, &target_agent_id, &drained);
            }
        }
        self.state_changed.notify_waiters();
    }
}
