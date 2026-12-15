use super::state::{CoordinatorState, SessionCoordinator};
use crate::application::entry::State;
use crate::application::types::Lifecycle;
use std::sync::atomic::Ordering;
use tars_execution::events::{
    EventDeliveryState, EventSourceKind, InboxEvent, NewInboxEvent, OperationStatus, SessionEvent,
    WakePolicy,
};

pub(super) type InboxEventSource = (EventSourceKind, String);

pub(super) struct InboxDelivery {
    events: Vec<InboxEvent>,
    suppressions: Vec<InboxEventSource>,
}

impl SessionCoordinator {
    /// Reflect committed events in both the model inbox and the scheduler's pending list.
    /// The caller holds Entry::state and Coordinator::state in that order.
    pub(super) fn stage_inbox_delivery(
        &self,
        entry: &State,
        state: &mut CoordinatorState,
        events: &[NewInboxEvent],
        event_ids: &[i64],
    ) -> InboxDelivery {
        let session_suppressed = entry.lifecycle != Lifecycle::Open
            || entry.closing.is_some()
            || entry.fault.is_some()
            || self.shutdown.load(Ordering::SeqCst);
        let mut delivery = InboxDelivery {
            events: Vec::new(),
            suppressions: Vec::new(),
        };
        for (new_event, &event_id) in events.iter().zip(event_ids) {
            let source_suppressed = match new_event.source_kind {
                EventSourceKind::AgentOperation => state
                    .operations
                    .get(&new_event.source_id)
                    .is_some_and(|op| {
                        op.suppress_wake
                            || op
                                .parent_operation_id
                                .as_deref()
                                .and_then(|id| state.operations.get(id))
                                .is_some_and(|parent| {
                                    parent.suppress_wake
                                        || (parent.status.is_terminal()
                                            && parent.status != OperationStatus::Completed)
                                })
                    }),
                EventSourceKind::BackgroundCommand => state
                    .shell_deliveries
                    .remove(&new_event.source_id)
                    .is_some_and(|shell| shell.suppress_wake),
                EventSourceKind::Timer | EventSourceKind::UserSteer => false,
            };
            let mut wake_policy = new_event.wake_policy;
            if wake_policy == WakePolicy::WakeIfIdle && (session_suppressed || source_suppressed) {
                wake_policy = WakePolicy::SuppressWake;
                delivery
                    .suppressions
                    .push((new_event.source_kind, new_event.source_id.clone()));
            }
            let Some(unit) = state.agents.get_mut(&new_event.target_agent_id) else {
                continue;
            };
            let event = InboxEvent {
                event_id,
                session_id: self.session_id.clone(),
                target_agent_id: new_event.target_agent_id.clone(),
                priority: new_event.priority,
                source_kind: new_event.source_kind,
                source_id: new_event.source_id.clone(),
                coalesce_key: new_event.coalesce_key.clone(),
                wake_policy,
                payload_json: new_event.payload_json.clone(),
                state: EventDeliveryState::Pending,
                claimed_op_id: None,
                created_at_ms: new_event.created_at_ms,
                delivered_at_ms: None,
            };
            if unit.inbox.enqueue(event.clone()) {
                unit.pending_events.push(event.clone());
                delivery.events.push(event);
            }
        }
        delivery
    }

    pub(super) fn publish_inbox_delivery(&self, delivery: InboxDelivery) {
        self.suppress_inbox_sources_sync_best_effort(&delivery.suppressions);
        for event in delivery.events {
            self.bus.publish(SessionEvent::InboxEventChanged {
                session_id: self.session_id.clone(),
                target_agent_id: event.target_agent_id,
                event_id: event.event_id,
                state: event.state,
                wake_policy: event.wake_policy,
            });
        }
    }
}
