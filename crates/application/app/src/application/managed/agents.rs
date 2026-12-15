use super::super::coordinator::CoordinatorError;
#[cfg(any(test, feature = "test-support"))]
use super::super::coordinator::{
    MessageAgentRequest, OperationOutcome, OperationReceipt, ReadAgentResult, SpawnAgentRequest,
};
use super::super::repair::RepairMode;
use super::super::types::*;
use super::ManagedSession;
use crate::application::agent::{
    AgentMaterialSnapshot, AgentMaterialVersion, AgentRepairInspection, AgentRepairPlan,
    AgentSnapshot,
};
use causa::kernel::ContextBlock;
use std::sync::Arc;
use tars_execution::events::SessionEvent;
use tars_execution::session::WorkRef;

impl ManagedSession {
    /// Subscribe to Plane 2 non-blocking observability events for this session.
    pub fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<Arc<SessionEvent>> {
        match self.entry.coordinator.get() {
            Some(coord) => coord.subscribe_events(),
            None => {
                let (tx, rx) = tokio::sync::broadcast::channel(1);
                drop(tx);
                rx
            }
        }
    }

    /// Return point-in-time read-only snapshots of all registered agents in this session.
    pub fn list_agents(&self) -> Vec<AgentSnapshot> {
        self.entry
            .coordinator
            .get()
            .map_or_else(Vec::new, |coord| coord.list_agents())
    }

    /// Return a point-in-time read-only snapshot for a single agent in this session.
    pub fn agent_snapshot(&self, agent_id: &str) -> Option<AgentSnapshot> {
        self.entry
            .coordinator
            .get()
            .and_then(|coord| coord.agent_snapshot(agent_id))
    }

    /// Spawn a new narrowed child agent and admit its initial operation.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn spawn_agent(
        &self,
        request: SpawnAgentRequest,
    ) -> Result<OperationReceipt, CoordinatorError> {
        self.coordinator()?.spawn_agent_operation(request).await
    }

    /// Send follow-up instructions to an existing `Reusable` idle agent.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn message_agent(
        &self,
        request: MessageAgentRequest,
    ) -> Result<OperationReceipt, CoordinatorError> {
        self.coordinator()?.message_agent_operation(request).await
    }

    /// Await terminal settlement of `operation_id` and return its archived [`OperationOutcome`].
    #[cfg(test)]
    pub(crate) async fn wait_agent_operation(
        &self,
        operation_id: &str,
    ) -> Result<OperationOutcome, CoordinatorError> {
        self.coordinator()?
            .wait_operation_outcome(operation_id)
            .await
    }

    /// Read-only paginated output slice for a fixed `operation_id`.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn read_agent(
        &self,
        operation_id: &str,
        offset_bytes: usize,
        limit_bytes: usize,
    ) -> Result<ReadAgentResult, CoordinatorError> {
        self.coordinator()?
            .read_agent(operation_id, offset_bytes, limit_bytes)
            .await
    }

    /// Cooperatively cancel `operation_id` (and all active descendants) and await settlement.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn cancel_agent(
        &self,
        operation_id: &str,
    ) -> Result<OperationOutcome, CoordinatorError> {
        self.coordinator()?.cancel_agent(operation_id).await
    }

    /// Cooperatively cancel an active child operation (`operation_id`) and suppress its idle wakeup.
    ///
    /// Returns `Ok(true)` if the operation was active and cancelled, `Ok(false)` if the operation
    /// exists in this session but is already terminal, or `Err(ApplicationError::...)` if the
    /// session is closed/invalid or the operation ID is unknown.
    pub async fn cancel_agent_operation(
        &self,
        operation_id: &str,
    ) -> Result<bool, ApplicationError> {
        let coord = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing {
                return Err(ApplicationError::Closing);
            }
            if !self
                .entry
                .with_root_unit(|unit| unit.engine.is_some())
                .unwrap_or(false)
            {
                return Err(ApplicationError::InstanceGone);
            }
            self.entry
                .coordinator
                .get()
                .cloned()
                .ok_or(ApplicationError::InstanceGone)?
        };
        coord
            .cancel_operation(operation_id)
            .await
            .map_err(|err| match err {
                CoordinatorError::Application(app_err) => app_err,
                CoordinatorError::UnknownOperation(id) => ApplicationError::UnknownOperation(id),
                CoordinatorError::Store(store_err) => ApplicationError::Store(store_err),
                other => ApplicationError::Faulted(other.to_string()),
            })
    }

    /// Read idle materials for a specific agent scoped by `agent_id`.
    pub fn read_agent_materials(
        &self,
        agent_id: &str,
    ) -> Result<AgentMaterialSnapshot, CoordinatorError> {
        self.coordinator()?.read_agent_materials(agent_id)
    }

    /// Read idle materials for `agent_id` only when already resident in memory,
    /// returning `Ok(None)` without performing SQLite I/O if the child is still cold.
    pub fn try_read_resident_agent_materials(
        &self,
        agent_id: &str,
    ) -> Result<Option<AgentMaterialSnapshot>, CoordinatorError> {
        self.coordinator()?
            .try_read_resident_agent_materials(agent_id)
    }

    /// Atomically replace an idle agent's Context blocks bound to `(SessionTarget, agent_id, generation)`.
    pub fn edit_agent_materials(
        &self,
        base: AgentMaterialVersion,
        blocks: Vec<ContextBlock>,
    ) -> Result<AgentMaterialVersion, CoordinatorError> {
        self.coordinator()?.edit_agent_materials(base, blocks)
    }

    /// Inspect an agent's idle materials for repair issues without mutating Context.
    pub fn inspect_agent_repair(
        &self,
        agent_id: &str,
        work: Option<&WorkRef>,
    ) -> Result<AgentRepairInspection, CoordinatorError> {
        self.coordinator()?.inspect_agent_repair(agent_id, work)
    }

    /// Prepare a validated repair candidate strictly bound to `(SessionTarget, agent_id, generation)`.
    pub fn prepare_agent_repair(
        &self,
        agent_id: &str,
        mode: RepairMode,
    ) -> Result<AgentRepairPlan, CoordinatorError> {
        self.coordinator()?.prepare_agent_repair(agent_id, mode)
    }

    /// Apply a previously prepared [`AgentRepairPlan`] to its exact target agent and generation.
    pub fn apply_agent_repair(
        &self,
        plan: AgentRepairPlan,
    ) -> Result<AgentMaterialVersion, CoordinatorError> {
        self.coordinator()?.apply_agent_repair(plan)
    }
}
