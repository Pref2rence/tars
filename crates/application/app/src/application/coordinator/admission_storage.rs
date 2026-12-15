use super::fingerprint::extract_role_prompt;
use super::state::{OperationOutput, OperationRecord, OperationRuntime, SessionCoordinator};
use super::types::CoordinatorError;
use crate::application::agent::{AgentDescriptor, AgentUnit};
use crate::application::entry::{Entry, PendingPersistenceOp};
use crate::application::saving;
use crate::application::{ApplicationError, ClosePolicy, SaveStatus};
use std::sync::Arc;
use tars_execution::events::SessionEvent;
use tars_store_sqlite::{AdmitOperationOutcome, AdmitOperationRequest, StoreError, Writer};

impl SessionCoordinator {
    /// Flush any unblocked queued persistence items before admitting a new operation under `writer_gate`.
    pub(super) async fn flush_unblocked_persistence(
        &self,
        entry: &Arc<Entry>,
    ) -> Result<(), CoordinatorError> {
        let should_flush = {
            let es = entry.lock();
            !matches!(es.save, SaveStatus::SaveBlocked { .. }) && !es.persistence_queue.is_empty()
        };
        if should_flush {
            saving::drive_persistence_queue_locked(&self.host, entry).await?;
        }
        Ok(())
    }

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
                es.persistence_queue
                    .push_back(PendingPersistenceOp::AbandonedAdmit(request));
                drop(es);
                entry.changed();
                self.state_changed.notify_waiters();
                Err(ApplicationError::SaveBlocked(error))
            }
        }
    }

    /// Confirm an abandoned explicit admission at the head of the unified persistence queue.
    /// A persisted operation becomes interrupted, so retrying the save never launches it.
    pub(in crate::application) async fn drive_head_abandoned_admission(
        &self,
        entry: &Arc<Entry>,
        writer: &Arc<Writer>,
        request: AdmitOperationRequest,
    ) -> Result<(), ApplicationError> {
        let w = writer.clone();
        let req = request.clone();
        let result = saving::write_io(&self.host, req.commit_id.clone(), move || {
            w.confirm_admission(&req, Some(tars_kernel::time::current_time_ms()))
        })
        .await;
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                let error = Arc::new(StoreError::CommitOutcomeUnknown {
                    commit_id: request.commit_id.clone(),
                    reason: format!("confirmation failed: {error}"),
                });
                {
                    let mut es = entry.lock();
                    es.save = SaveStatus::SaveBlocked {
                        error: error.clone(),
                        commit_id: request.commit_id.clone(),
                        material_version: entry.version(&es),
                    };
                    es.error = Some(ApplicationError::SaveBlocked(error.clone()));
                    if es.closing == Some(ClosePolicy::Save) {
                        es.close_in_flight = false;
                    }
                }
                self.settle_parked_outbox_operations(entry);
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
                        self.media_vault.clone(),
                    ))
                })
                .transpose()?;
            {
                let mut es = entry.lock();
                let popped = es.persistence_queue.pop_front();
                debug_assert!(matches!(
                    popped,
                    Some(PendingPersistenceOp::AbandonedAdmit(_))
                ));
                es.reflect_writer_revision(session_revision);
                if es.persistence_queue.is_empty()
                    && matches!(
                        es.save,
                        SaveStatus::SaveBlocked { .. } | SaveStatus::Saving { .. }
                    )
                {
                    es.save = SaveStatus::Saved {
                        revision: session_revision,
                        material_version: entry.version(&es),
                    };
                    es.error = None;
                }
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
                        on_parent_complete: operation.on_parent_complete,
                        depth: operation.depth,
                        status: operation.status,
                        output: OperationOutput::Resident(operation.result_text),
                        error: None,
                        finished_at_ms: operation.finished_at_ms,
                        runtime: OperationRuntime::restore(operation.status),
                        suppress_wake: true,
                    },
                );
            }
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
        } else {
            let mut es = entry.lock();
            let popped = es.persistence_queue.pop_front();
            debug_assert!(matches!(
                popped,
                Some(PendingPersistenceOp::AbandonedAdmit(_))
            ));
            if es.persistence_queue.is_empty()
                && matches!(
                    es.save,
                    SaveStatus::SaveBlocked { .. } | SaveStatus::Saving { .. }
                )
            {
                if let Some(rev) = es.revision {
                    es.save = SaveStatus::Saved {
                        revision: rev,
                        material_version: entry.version(&es),
                    };
                } else {
                    es.save = SaveStatus::NotTracked;
                }
                es.error = None;
            }
        }
        entry.changed();
        self.state_changed.notify_waiters();
        Ok(())
    }
}
