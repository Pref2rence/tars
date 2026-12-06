use super::fingerprint::map_coordinator_error;
use super::types::*;
use crate::application::entry::Entry;
use causa::kernel::CancellationToken;
use std::sync::Weak;

/// Adapter backing `tars_execution::collaboration` tools via an `Entry`'s `SessionCoordinator`.
pub(crate) struct EntryCollaborationBackend {
    entry: Weak<Entry>,
}

impl EntryCollaborationBackend {
    /// Wrap a weak `Entry` reference to serve collaboration tool calls.
    pub(crate) fn new(entry: Weak<Entry>) -> Self {
        Self { entry }
    }
}

#[async_trait::async_trait]
impl tars_execution::collaboration::CollaborationBackend for EntryCollaborationBackend {
    fn resolve_caller_spawn_context(
        &self,
        caller_agent_id: &str,
        preset_name: &str,
    ) -> Result<
        tars_execution::collaboration::CallerSpawnContext,
        tars_execution::collaboration::CollaborationError,
    > {
        use tars_execution::collaboration::{CallerSpawnContext, CollaborationError};
        let Some(entry) = self.entry.upgrade() else {
            return Err(CollaborationError::Failed(
                "session instance is no longer active".into(),
            ));
        };
        let Some(coord) = entry.coordinator.get().cloned() else {
            return Err(CollaborationError::Failed(
                "session coordinator is unavailable".into(),
            ));
        };
        let preset = {
            let guard = entry.agent_registry.read().expect("agent registry lock");
            guard.get(preset_name).cloned()
        };
        let Some(preset) = preset else {
            return Err(CollaborationError::Rejected(format!(
                "unknown or untrusted agent preset '{preset_name}'"
            )));
        };
        let (caller_definition, caller_live_mode) = coord
            .caller_definition_and_mode(caller_agent_id)
            .map_err(map_coordinator_error)?;
        let caller_permits_ask_user = coord.agent_permits_ask_user(&entry, caller_agent_id);
        Ok(CallerSpawnContext {
            preset,
            caller_definition,
            caller_live_mode,
            model_profiles: entry.model_profiles.clone(),
            caller_permits_ask_user,
        })
    }

    async fn spawn_agent(
        &self,
        req: SpawnAgentRequest,
        cancel: CancellationToken,
    ) -> Result<SpawnAgentOutcome, tars_execution::collaboration::CollaborationError> {
        use tars_execution::collaboration::CollaborationError;
        let Some(entry) = self.entry.upgrade() else {
            return Err(CollaborationError::Failed(
                "session instance is no longer active".into(),
            ));
        };
        let Some(coord) = entry.coordinator.get().cloned() else {
            return Err(CollaborationError::Failed(
                "session coordinator is unavailable".into(),
            ));
        };
        coord
            .spawn_agent_with_cancel(req, cancel)
            .await
            .map_err(map_coordinator_error)
    }

    async fn message_agent(
        &self,
        req: MessageAgentRequest,
        cancel: CancellationToken,
    ) -> Result<SpawnAgentOutcome, tars_execution::collaboration::CollaborationError> {
        use tars_execution::collaboration::CollaborationError;
        let Some(entry) = self.entry.upgrade() else {
            return Err(CollaborationError::Failed(
                "session instance is no longer active".into(),
            ));
        };
        let Some(coord) = entry.coordinator.get().cloned() else {
            return Err(CollaborationError::Failed(
                "session coordinator is unavailable".into(),
            ));
        };
        coord
            .message_agent_with_cancel(req, cancel)
            .await
            .map_err(map_coordinator_error)
    }

    async fn read_agent(
        &self,
        operation_id: &str,
        offset_bytes: usize,
        limit_bytes: usize,
    ) -> Result<ReadAgentResult, tars_execution::collaboration::CollaborationError> {
        use tars_execution::collaboration::CollaborationError;
        let Some(entry) = self.entry.upgrade() else {
            return Err(CollaborationError::Failed(
                "session instance is no longer active".into(),
            ));
        };
        let Some(coord) = entry.coordinator.get().cloned() else {
            return Err(CollaborationError::Failed(
                "session coordinator is unavailable".into(),
            ));
        };
        coord
            .read_agent(operation_id, offset_bytes, limit_bytes)
            .await
            .map_err(map_coordinator_error)
    }

    async fn cancel_agent(
        &self,
        operation_id: &str,
    ) -> Result<OperationOutcome, tars_execution::collaboration::CollaborationError> {
        use tars_execution::collaboration::CollaborationError;
        let Some(entry) = self.entry.upgrade() else {
            return Err(CollaborationError::Failed(
                "session instance is no longer active".into(),
            ));
        };
        let Some(coord) = entry.coordinator.get().cloned() else {
            return Err(CollaborationError::Failed(
                "session coordinator is unavailable".into(),
            ));
        };
        coord
            .cancel_agent(operation_id)
            .await
            .map_err(map_coordinator_error)
    }
}
