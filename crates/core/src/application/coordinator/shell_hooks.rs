use super::state::*;
use crate::application::saving;
use crate::application::types::*;
use crate::events::{
    BackgroundCommandNotificationPayload, BackgroundTaskKind, BackgroundTaskRegistration,
    DEFAULT_NOTIFICATION_INLINE_MAX_BYTES, EventDeliveryState, EventPriority, EventSourceKind,
    InboxEvent, NewInboxEvent, OperationStatus, SessionEvent, TaskLifecyclePolicy, WakePolicy,
    truncate_utf8_boundary,
};
use crate::store::OutboxCommitRequest;
use crate::tools::{BackgroundShellCompletion, BackgroundShellHooks};
use causa::kernel::CancellationToken;
use std::sync::Weak;
use std::sync::atomic::Ordering;
use tokio::task::JoinHandle;

impl SessionCoordinator {
    pub(super) async fn handle_background_shell_finished(
        &self,
        completion: BackgroundShellCompletion,
    ) {
        let _ = self
            .background_tasks
            .transition(&completion.command_id, completion.op_status);
        self.bus.publish(SessionEvent::BackgroundTaskChanged {
            session_id: self.session_id.clone(),
            task_id: completion.command_id.clone(),
            kind: BackgroundTaskKind::ShellCommand,
            status: completion.op_status,
        });

        let Some(entry) = self.entry.upgrade() else {
            self.state_changed.notify_waiters();
            return;
        };
        let entry_closing = {
            let entry_state = entry.lock();
            matches!(
                entry_state.lifecycle,
                Lifecycle::Closing | Lifecycle::Closed | Lifecycle::Faulted
            ) || entry_state.closing.is_some()
        };
        if self.shutdown.load(Ordering::SeqCst) || entry_closing {
            self.state_changed.notify_waiters();
            return;
        }

        let finished_at_ms = crate::time::current_time_ms();
        let target_agent_id = {
            let state = self.state.lock().expect("coord lock");
            if state.agents.contains_key(&completion.owner_agent_id) {
                completion.owner_agent_id.clone()
            } else {
                self.entry_agent_id.clone()
            }
        };
        let (summary_prefix, inline_truncated) = truncate_utf8_boundary(
            &completion.summary_text,
            DEFAULT_NOTIFICATION_INLINE_MAX_BYTES,
        );
        let payload = BackgroundCommandNotificationPayload {
            command_id: completion.command_id.clone(),
            command: completion.command,
            status: completion.status.as_str().to_owned(),
            exit_code: completion.exit_code,
            summary_text: summary_prefix.to_owned(),
            total_bytes: completion.total_bytes,
            truncated: completion.truncated || inline_truncated,
        };
        let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
        let wake_policy = if completion.deliver_on_next_turn {
            WakePolicy::DeliverOnNextTurn
        } else {
            WakePolicy::WakeIfIdle
        };
        let new_event = NewInboxEvent {
            target_agent_id: target_agent_id.clone(),
            priority: EventPriority::Normal,
            source_kind: EventSourceKind::BackgroundCommand,
            source_id: completion.command_id.clone(),
            coalesce_key: None,
            wake_policy,
            payload_json,
            created_at_ms: finished_at_ms,
        };

        let mut inserted_event: Option<InboxEvent> = None;
        let writer_for_outbox = if self.persistent {
            entry.lock().writer.clone()
        } else {
            None
        };
        if let Some(writer) = writer_for_outbox {
            let _writer_guard = self.writer_gate.lock().await;
            let expected_session_revision = entry.lock().revision.unwrap_or(0);
            let outbox_req = OutboxCommitRequest {
                commit_id: uuid::Uuid::now_v7().to_string(),
                expected_session_revision,
                updated_at_ms: finished_at_ms,
                agent_update: None,
                operation_update: None,
                new_events: vec![new_event.clone()],
                delivered_event_ids: Vec::new(),
                dropped_event_ids: Vec::new(),
            };
            let w = writer.clone();
            let req_clone = outbox_req.clone();
            match saving::io(&self.host, move || w.commit_outbox(&req_clone)).await {
                Ok(out) => {
                    entry.lock().revision = Some(out.session_revision);
                    if let Some(&event_id) = out.inserted_event_ids.first() {
                        inserted_event = Some(InboxEvent {
                            event_id,
                            session_id: self.session_id.clone(),
                            target_agent_id: new_event.target_agent_id.clone(),
                            priority: new_event.priority,
                            source_kind: new_event.source_kind,
                            source_id: new_event.source_id.clone(),
                            coalesce_key: new_event.coalesce_key.clone(),
                            wake_policy: new_event.wake_policy,
                            payload_json: new_event.payload_json.clone(),
                            state: EventDeliveryState::Pending,
                            claimed_op_id: None,
                            created_at_ms: new_event.created_at_ms,
                            delivered_at_ms: None,
                        });
                    }
                }
                Err(ApplicationError::Store(store_err)) => {
                    let deferred_before_write =
                        matches!(&*store_err, crate::store::StoreError::PendingCommit);
                    {
                        let mut es = entry.lock();
                        es.save = SaveStatus::SaveBlocked {
                            error: store_err.clone(),
                            commit_id: outbox_req.commit_id.clone(),
                            material_version: entry.version(&es),
                        };
                        es.error = Some(ApplicationError::SaveBlocked(store_err.clone()));
                        entry.changed();
                    }
                    let mut state = self.state.lock().expect("coord lock");
                    state.save_blocked = Some(store_err);
                    state.pending_outboxes.push_back(QueuedOutbox {
                        req: outbox_req,
                        deferred_before_write,
                    });
                }
                Err(_) => {}
            }
        } else {
            let event_id = self.transient_event_seq.fetch_add(1, Ordering::Relaxed);
            inserted_event = Some(InboxEvent {
                event_id,
                session_id: self.session_id.clone(),
                target_agent_id: new_event.target_agent_id.clone(),
                priority: new_event.priority,
                source_kind: new_event.source_kind,
                source_id: new_event.source_id.clone(),
                coalesce_key: new_event.coalesce_key.clone(),
                wake_policy: new_event.wake_policy,
                payload_json: new_event.payload_json.clone(),
                state: EventDeliveryState::Pending,
                claimed_op_id: None,
                created_at_ms: new_event.created_at_ms,
                delivered_at_ms: None,
            });
        }

        if let Some(mut inbox_ev) = inserted_event {
            let should_suppress = self.shutdown.load(Ordering::SeqCst);
            if should_suppress && inbox_ev.wake_policy == WakePolicy::WakeIfIdle {
                inbox_ev.wake_policy = WakePolicy::SuppressWake;
            }
            {
                let mut state = self.state.lock().expect("coord lock");
                if let Some(unit) = state.agents.get_mut(&inbox_ev.target_agent_id) {
                    unit.inbox.enqueue(inbox_ev.clone());
                    unit.pending_events.push(inbox_ev.clone());
                }
            }
            self.bus.publish(SessionEvent::InboxEventChanged {
                session_id: self.session_id.clone(),
                target_agent_id: inbox_ev.target_agent_id,
                event_id: inbox_ev.event_id,
                state: inbox_ev.state,
                wake_policy: inbox_ev.wake_policy,
            });
        }

        self.state_changed.notify_waiters();
        self.wakeup_notify.notify_one();
    }
}

pub(super) struct CoordinatorShellHooks(pub(super) Weak<SessionCoordinator>);

#[async_trait::async_trait]
impl BackgroundShellHooks for CoordinatorShellHooks {
    fn is_shutting_down(&self) -> bool {
        self.0
            .upgrade()
            .is_none_or(|coord| coord.shutdown.load(Ordering::SeqCst))
    }

    fn on_registered(
        &self,
        task_id: &str,
        owner_agent_id: &str,
        created_at_ms: u64,
        cancel_token: CancellationToken,
    ) {
        let Some(coord) = self.0.upgrade() else {
            cancel_token.cancel();
            return;
        };
        let _ = coord.background_tasks.register(BackgroundTaskRegistration {
            task_id: task_id.to_owned(),
            kind: BackgroundTaskKind::ShellCommand,
            owner_agent_id: owner_agent_id.to_owned(),
            parent_operation_id: None,
            policy: TaskLifecyclePolicy::Daemon,
            status: OperationStatus::Running,
            cancel_token: cancel_token.clone(),
            created_at_ms,
        });
        coord.bus.publish(SessionEvent::BackgroundTaskChanged {
            session_id: coord.session_id.clone(),
            task_id: task_id.to_owned(),
            kind: BackgroundTaskKind::ShellCommand,
            status: OperationStatus::Running,
        });
        if coord.shutdown.load(Ordering::SeqCst) {
            cancel_token.cancel();
        }
        coord.state_changed.notify_waiters();
    }

    fn on_spawned_watcher(&self, handle: JoinHandle<()>) {
        let Some(coord) = self.0.upgrade() else {
            return;
        };
        {
            let mut state = coord.state.lock().expect("coord lock");
            state.utility_tasks.retain(|h| !h.is_finished());
            state.utility_tasks.push(handle);
        }
        coord.state_changed.notify_waiters();
    }

    fn on_rollback(&self, task_id: &str) {
        let Some(coord) = self.0.upgrade() else {
            return;
        };
        let _ = coord
            .background_tasks
            .transition(task_id, OperationStatus::Failed);
        coord.bus.publish(SessionEvent::BackgroundTaskChanged {
            session_id: coord.session_id.clone(),
            task_id: task_id.to_owned(),
            kind: BackgroundTaskKind::ShellCommand,
            status: OperationStatus::Failed,
        });
        coord.state_changed.notify_waiters();
    }

    async fn on_finished(&self, completion: BackgroundShellCompletion) {
        if let Some(coord) = self.0.upgrade() {
            coord.handle_background_shell_finished(completion).await;
        }
    }
}
