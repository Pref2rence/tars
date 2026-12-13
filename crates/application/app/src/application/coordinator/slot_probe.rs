//! Measure only quota reservation, excluding admission I/O and guard rollback.
use super::CoordinatorError;
use super::state::*;
use std::{sync::Arc, time::Instant};

impl SessionCoordinator {
    pub(crate) fn measure_slots(self: &Arc<Self>, count: usize) -> Vec<[u64; 4]> {
        let root = self.entry_agent_id.as_str();
        let mut samples = Vec::with_capacity(count);
        for _ in 0..count {
            let start = Instant::now();
            let mut state = self.state.lock().unwrap();
            let acquired = Instant::now();
            reserve_concurrency_slot_in_state(&mut state, root, root, true).unwrap();
            let reserved = Instant::now();
            drop(state);
            let done = Instant::now();
            let guard = ConcurrencyReservationGuard::new(self, root, true);
            let mut state = self.state.lock().unwrap();
            assert_eq!(state.pending_child_ops, 1);
            let full = Instant::now();
            let rejected = reserve_concurrency_slot_in_state(&mut state, root, root, true);
            let denied = full.elapsed();
            assert!(matches!(
                rejected,
                Err(CoordinatorError::AgentConcurrencyLimit { limit: 5 })
            ));
            drop(state);
            drop(guard);
            samples.push(
                [acquired - start, reserved - acquired, done - start, denied]
                    .map(|d| d.as_nanos() as u64),
            );
        }
        samples
    }

    // Join two real records in a detached map to exercise a parent hop
    // without changing the measured session or inventing a live task.
    pub(crate) fn check_history_chain(&self, parent_id: &str, child_id: &str) {
        let state = self.state.lock().unwrap();
        let parent = state.operations[parent_id].clone();
        let mut child = state.operations[child_id].clone();
        assert_ne!(child.target_agent_id, parent.target_agent_id);
        child.parent_operation_id = Some(parent_id.to_owned());
        let target = parent.target_agent_id.clone();
        let chain = std::collections::HashMap::from([
            (parent_id.to_owned(), parent),
            (child_id.to_owned(), child),
        ]);
        assert!(has_ancestor_agent(&chain, Some(child_id), &target));
        assert!(!has_ancestor_agent(
            &chain,
            Some(child_id),
            &self.entry_agent_id
        ));
    }

    pub(crate) fn check_slots(&self, history: usize, active: usize, last: &str) {
        let s = self.state.lock().unwrap();
        assert!(s.pending_caller_ops.is_empty());
        assert_eq!(s.pending_child_ops, 0);
        assert_eq!(s.operations.len(), history);
        for op in s.operations.values() {
            assert_eq!(op.runtime.is_some(), op.status.is_active());
        }
        assert_eq!(
            s.operations
                .values()
                .filter(|op| op.status.is_active())
                .count(),
            active
        );
        if !last.is_empty() {
            let op = &s.operations[last];
            assert!(has_ancestor_agent(
                &s.operations,
                Some(last),
                &op.target_agent_id
            ));
            assert!(!has_ancestor_agent(
                &s.operations,
                Some(last),
                &self.entry_agent_id
            ));
        }
    }
}
