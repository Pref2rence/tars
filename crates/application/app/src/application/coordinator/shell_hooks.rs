use super::state::*;
use crate::application::saving;
use crate::application::types::*;
use causa::kernel::CancellationToken;
use std::sync::Weak;
use std::sync::atomic::Ordering;
use tars_execution::events::{
    BackgroundCommandNotificationPayload, BackgroundTaskKind, BackgroundTaskRegistration,
    DEFAULT_NOTIFICATION_INLINE_MAX_BYTES, EventPriority, EventSourceKind, NewInboxEvent,
    OperationStatus, SessionEvent, TaskLifecyclePolicy, WakePolicy, truncate_utf8_boundary,
};
use tars_store_sqlite::OutboxCommitRequest;
use tars_tools::{BackgroundShellCompletion, BackgroundShellHooks};
use tokio::task::JoinHandle;

impl SessionCoordinator {
    pub(super) async fn handle_background_shell_finished(
        &self,
        completion: BackgroundShellCompletion,
    ) {
        let entry = self.entry.upgrade();
        let target_agent_id = entry.as_ref().and_then(|entry| {
            let entry_state = entry.lock();
            let mut state = self.state.lock().expect("coord lock");
            if entry_state.lifecycle != Lifecycle::Open
                || entry_state.closing.is_some()
                || self.shutdown.load(Ordering::SeqCst)
            {
                state.shell_deliveries.remove(&completion.command_id);
                return None;
            }
            let shell = state
                .shell_deliveries
                .entry(completion.command_id.clone())
                .or_default();
            shell.finishing = true;
            shell.suppress_wake |= completion.op_status == OperationStatus::Cancelled;
            Some(if state.agents.contains_key(&completion.owner_agent_id) {
                completion.owner_agent_id.clone()
            } else {
                self.entry_agent_id.clone()
            })
        });
        let _ = self
            .background_tasks
            .transition(&completion.command_id, completion.op_status);
        self.bus.publish(SessionEvent::BackgroundTaskChanged {
            session_id: self.session_id.clone(),
            task_id: completion.command_id.clone(),
            kind: BackgroundTaskKind::ShellCommand,
            status: completion.op_status,
        });
        let (Some(entry), Some(target_agent_id)) = (entry, target_agent_id) else {
            self.state_changed.notify_waiters();
            return;
        };
        let finished_at_ms = tars_kernel::time::current_time_ms();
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
            target_agent_id,
            priority: EventPriority::Normal,
            source_kind: EventSourceKind::BackgroundCommand,
            source_id: completion.command_id.clone(),
            coalesce_key: None,
            wake_policy,
            payload_json,
            created_at_ms: finished_at_ms,
        };

        let writer_for_outbox = if self.persistent {
            entry.lock().writer.clone()
        } else {
            None
        };
        let _writer_guard = if writer_for_outbox.is_some() {
            Some(self.writer_gate.lock().await)
        } else {
            None
        };
        let inserted_event_ids = if let Some(writer) = writer_for_outbox {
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
            match saving::write_io(&self.host, req_clone.commit_id.clone(), move || {
                w.commit_outbox(&req_clone)
            })
            .await
            {
                Ok(out) => {
                    entry.lock().reflect_writer_revision(out.session_revision);
                    out.inserted_event_ids
                }
                Err(store_err) => {
                    self.block_outbox(
                        &entry,
                        QueuedOutbox {
                            req: outbox_req,
                            deferred_before_write: true,
                            media_snapshot_pending: None,
                        },
                        store_err,
                        false,
                    );
                    Vec::new()
                }
            }
        } else {
            vec![self.transient_event_seq.fetch_add(1, Ordering::Relaxed)]
        };
        let delivery = {
            let entry_state = entry.lock();
            let mut state = self.state.lock().expect("coord lock");
            self.stage_inbox_delivery(&entry_state, &mut state, &[new_event], &inserted_event_ids)
        };
        self.publish_inbox_delivery(delivery);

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
        coord
            .state
            .lock()
            .expect("coord lock")
            .shell_deliveries
            .entry(task_id.to_owned())
            .or_default();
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
        coord
            .state
            .lock()
            .expect("coord lock")
            .shell_deliveries
            .remove(task_id);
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
