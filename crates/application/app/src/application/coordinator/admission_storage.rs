use super::fingerprint::extract_role_prompt;
use super::state::{OperationOutput, OperationRecord, SessionCoordinator};
use crate::application::agent::{AgentDescriptor, AgentUnit};
use crate::application::entry::Entry;
use crate::application::saving;
use crate::application::{ApplicationError, SaveStatus};
use crate::events::SessionEvent;
use crate::store::{AdmitOperationOutcome, AdmitOperationRequest, StoreError, Writer};
use causa::kernel::CancellationToken;
use std::sync::Arc;
use tokio::sync::Notify;

impl SessionCoordinator {
    /// Called under the writer gate so confirmation cannot race another commit.
    pub(super) async fn persist_explicit_admission(
        &self,
        entry: &Entry,
        writer: Arc<Writer>,
        request: AdmitOperationRequest,
    ) -> Result<AdmitOperationOutcome, ApplicationError> {
        let w = writer.clone();
        let req = request.clone();
        let failure = match saving::write_io(&self.host, req.commit_id.clone(), move || {
            w.admit_operation(&req)
        })
        .await
        {
            Ok(outcome) => return Ok(outcome),
            Err(error) if matches!(&*error, StoreError::PendingCommit) => {
                return Err(ApplicationError::Store(error));
            }
            Err(error) => error,
        };
        let req = request.clone();
        match saving::io(&self.host, move || writer.confirm_admission(&req, None)).await {
            Ok(Some(applied)) => Ok(applied),
            Ok(None) => Err(ApplicationError::Store(failure)),
            Err(error) => {
                let error = if matches!(&*failure, StoreError::CommitOutcomeUnknown { .. }) {
                    failure
                } else {
                    Arc::new(StoreError::CommitOutcomeUnknown {
                        commit_id: request.commit_id.clone(),
                        reason: format!("{failure}; confirmation failed: {error}"),
                    })
                };
                let mut es = entry.lock();
                es.save = SaveStatus::SaveBlocked {
                    error: error.clone(),
                    commit_id: request.commit_id.clone(),
                    material_version: entry.version(&es),
                };
                es.error = Some(ApplicationError::SaveBlocked(error.clone()));
                let mut state = self.state.lock().expect("coord lock");
                state.abandoned_admit = Some(request);
                state.save_blocked = Some(error.clone());
                drop(state);
                drop(es);
                entry.changed();
                self.state_changed.notify_waiters();
                Err(ApplicationError::SaveBlocked(error))
            }
        }
    }

    /// Confirm an admission whose caller already received an error. A persisted
    /// operation becomes interrupted, so retrying the save never launches it.
    pub(super) async fn recover_abandoned_admission(
        &self,
        entry: &Entry,
        writer: &Arc<Writer>,
    ) -> Result<(), ApplicationError> {
        let request = self
            .state
            .lock()
            .expect("coord lock")
            .abandoned_admit
            .clone();
        let Some(request) = request else {
            return Ok(());
        };
        let w = writer.clone();
        let req = request.clone();
        let result = saving::write_io(&self.host, req.commit_id.clone(), move || {
            w.confirm_admission(&req, Some(crate::time::current_time_ms()))
        })
        .await;
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                let error = Arc::new(StoreError::CommitOutcomeUnknown {
                    commit_id: request.commit_id.clone(),
                    reason: format!("confirmation failed: {error}"),
                });
                let mut es = entry.lock();
                es.save = SaveStatus::SaveBlocked {
                    error: error.clone(),
                    commit_id: request.commit_id.clone(),
                    material_version: entry.version(&es),
                };
                es.error = Some(ApplicationError::SaveBlocked(error.clone()));
                self.state.lock().expect("coord lock").save_blocked = Some(error.clone());
                entry.changed();
                self.state_changed.notify_waiters();
                return Err(ApplicationError::SaveBlocked(error));
            }
        };
        if let Some(AdmitOperationOutcome::Admitted {
            operation,
            session_revision,
        }) = result
        {
            let mut registered = None;
            let unit = request
                .new_agent
                .map(|row| {
                    let context = crate::material::decode_stored(row.context_json.as_bytes())
                        .map_err(|error| StoreError::InvalidDatabase(error.to_string()))?;
                    let descriptor = AgentDescriptor {
                        agent_id: row.agent_id,
                        name: row.name,
                        preset_name: row.preset_name,
                        interaction: row.interaction,
                        definition: serde_json::from_str(&row.definition_json)?,
                        role_prompt: extract_role_prompt(&context),
                        created_at_ms: row.created_at_ms,
                    };
                    registered = Some(SessionEvent::AgentRegistered {
                        session_id: self.session_id.clone(),
                        agent_id: descriptor.agent_id.clone(),
                        name: descriptor.name.clone(),
                        preset_name: descriptor.preset_name.clone(),
                        interaction: descriptor.interaction,
                    });
                    Ok::<_, StoreError>(AgentUnit::new(
                        &self.session_id,
                        descriptor,
                        operation.depth,
                        0,
                        context,
                        Default::default(),
                        Default::default(),
                        Default::default(),
                        0,
                        self.host.store.as_ref().map(|store| store.root()),
                    ))
                })
                .transpose()?;
            entry.lock().reflect_writer_revision(session_revision);
            let mut state = self.state.lock().expect("coord lock");
            if let Some(unit) = unit {
                state.agent_order.push(operation.target_agent_id.clone());
                state.agents.insert(operation.target_agent_id.clone(), unit);
            }
            if let Some(source) = operation.source_block_id {
                state.dedup_index.insert(
                    (operation.parent_operation_id.clone(), source),
                    operation.operation_id.clone(),
                );
            }
            state.operations.insert(
                operation.operation_id.clone(),
                OperationRecord {
                    operation_id: operation.operation_id.clone(),
                    target_agent_id: operation.target_agent_id.clone(),
                    parent_operation_id: operation.parent_operation_id.clone(),
                    parent_agent_id: operation.parent_agent_id,
                    root_turn_id: None,
                    dedup_fingerprint: operation.dedup_fingerprint,
                    execution_mode: operation.execution_mode,
                    on_parent_complete: operation.on_parent_complete,
                    depth: operation.depth,
                    status: operation.status,
                    output: OperationOutput::Resident(operation.result_text),
                    error: None,
                    finished_at_ms: operation.finished_at_ms,
                    cancel_token: CancellationToken::new(),
                    suppress_wake: true,
                    completion_notify: Arc::new(Notify::new()),
                },
            );
            drop(state);
            if let Some(registered) = registered {
                self.bus.publish(registered);
            }
            self.bus.publish(SessionEvent::OperationStateChanged {
                session_id: self.session_id.clone(),
                operation_id: operation.operation_id,
                target_agent_id: operation.target_agent_id,
                parent_operation_id: operation.parent_operation_id,
                status: operation.status,
            });
        }
        self.state.lock().expect("coord lock").abandoned_admit = None;
        self.state_changed.notify_waiters();
        Ok(())
    }
}
