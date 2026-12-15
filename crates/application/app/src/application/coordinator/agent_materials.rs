use super::state::*;
use super::types::*;
use crate::application::agent::AgentUnit;
use crate::application::entry::Entry;
use crate::application::repair::{self, RepairInspection, RepairMode, RepairPlan};
use crate::application::saving;
use crate::application::types::*;
use causa::kernel::{Context, ContextBlock};
use std::sync::Arc;
use tars_execution::session::{SessionError, WorkRef};
use tars_store_sqlite::StoreError;

impl SessionCoordinator {
    pub(crate) fn read_agent_materials(
        &self,
        agent_id: &str,
    ) -> Result<MaterialSnapshot, CoordinatorError> {
        self.read_agent_materials_with_history(agent_id)
            .map(|(snapshot, _)| snapshot)
    }

    pub(crate) fn try_read_resident_agent_materials(
        &self,
        agent_id: &str,
    ) -> Result<Option<MaterialSnapshot>, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if agent_id == self.entry_agent_id {
            return self.read_agent_materials(agent_id).map(Some);
        }
        let entry_state = entry.lock();
        if entry_state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed.into());
        }
        let state = self.state.lock().expect("coord lock");
        if let Some(err) = state.agents.corrupt(agent_id) {
            return Err(CoordinatorError::Store(err));
        }
        if state.agents.stored(agent_id).is_some() {
            return Ok(None);
        }
        let unit = state
            .agents
            .get(agent_id)
            .ok_or_else(|| CoordinatorError::UnknownAgent(agent_id.to_owned()))?;
        if let Some(active_op) = &unit.active_operation_id {
            return Err(CoordinatorError::AgentBusy {
                agent_id: agent_id.to_owned(),
                active_operation_id: active_op.clone(),
            });
        }
        Ok(Some(MaterialSnapshot {
            version: MaterialVersion {
                target: entry.target.clone(),
                agent_id: agent_id.to_owned(),
                generation: unit.generation,
            },
            context: unit.context.clone(),
            history: unit.history.clone(),
        }))
    }

    pub(crate) fn read_agent_materials_with_history(
        &self,
        agent_id: &str,
    ) -> Result<
        (
            MaterialSnapshot,
            Option<Arc<dyn tars_context::ports::ArtifactArchiveReader>>,
        ),
        CoordinatorError,
    > {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if agent_id == self.entry_agent_id {
            return entry.read_root_materials_with_history().map_err(Into::into);
        }

        self.load_idle(agent_id)?;
        let entry_state = entry.lock();
        if entry_state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed.into());
        }
        let state = self.state.lock().expect("coord lock");
        let unit = state
            .agents
            .get(agent_id)
            .ok_or_else(|| CoordinatorError::UnknownAgent(agent_id.to_owned()))?;
        if let Some(active_op) = &unit.active_operation_id {
            return Err(CoordinatorError::AgentBusy {
                agent_id: agent_id.to_owned(),
                active_operation_id: active_op.clone(),
            });
        }
        let history_store = unit.effective_history_store();
        Ok((
            MaterialSnapshot {
                version: MaterialVersion {
                    target: entry.target.clone(),
                    agent_id: agent_id.to_owned(),
                    generation: unit.generation,
                },
                context: unit.context.clone(),
                history: unit.history.clone(),
            },
            history_store,
        ))
    }

    pub(crate) fn edit_agent_materials(
        self: &Arc<Self>,
        base: MaterialVersion,
        blocks: Vec<ContextBlock>,
    ) -> Result<MaterialVersion, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if base.target != entry.target {
            return Err(ApplicationError::StaleInstance.into());
        }
        if base.agent_id == self.entry_agent_id {
            return entry.edit_root_materials(base, blocks).map_err(Into::into);
        }

        self.commit_child_materials(
            &entry,
            base,
            |unit| {
                let mut candidate = unit.context.clone();
                let len = candidate.blocks().len();
                candidate
                    .edit()
                    .replace(0..len, blocks)
                    .commit()
                    .map_err(|failure| SessionError::ContextEdit(failure.reason))?;
                Ok(candidate)
            },
            |_| Ok(()),
        )
    }

    pub(crate) fn inspect_agent_repair(
        &self,
        agent_id: &str,
        work: Option<&WorkRef>,
    ) -> Result<RepairInspection, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if agent_id == self.entry_agent_id {
            return entry.inspect_root_repair(work).map_err(Into::into);
        }

        self.load_idle(agent_id)?;
        let (version, original, context, history, artifacts, media_vault, definition) = {
            let entry_state = entry.lock();
            if entry_state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed.into());
            }
            let state = self.state.lock().expect("coord lock");
            let unit = state
                .agents
                .get(agent_id)
                .ok_or_else(|| CoordinatorError::UnknownAgent(agent_id.to_owned()))?;
            if let Some(active_op) = &unit.active_operation_id {
                return Err(CoordinatorError::AgentBusy {
                    agent_id: agent_id.to_owned(),
                    active_operation_id: active_op.clone(),
                });
            }
            let version = MaterialVersion {
                target: entry.target.clone(),
                agent_id: agent_id.to_owned(),
                generation: unit.generation,
            };
            let original = match (work, &unit.engine) {
                (Some(work), Some(engine)) => Some(repair::inspect_original_batch(engine, work)?),
                _ => None,
            };
            (
                version,
                original,
                unit.context.clone(),
                unit.history.clone(),
                unit.effective_history_store(),
                unit.media_vault.clone(),
                unit.descriptor.definition.clone(),
            )
        };
        let diagnosis = repair::diagnose_with_media(
            &context,
            &history,
            artifacts.as_deref(),
            Some(&media_vault),
            &definition,
        );
        Ok(repair::build_repair_inspection(
            version, &context, diagnosis, original,
        ))
    }

    pub(crate) fn prepare_agent_repair(
        &self,
        agent_id: &str,
        mode: RepairMode,
    ) -> Result<RepairPlan, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if agent_id == self.entry_agent_id {
            return entry.plan_root_repair(mode).map_err(Into::into);
        }

        self.load_idle(agent_id)?;
        let (
            base,
            claims_revision,
            context,
            history,
            artifacts,
            media_vault,
            definition,
            uncommitted,
        ) = {
            let entry_state = entry.lock();
            self.check_open_entry_state(&entry_state)?;
            let state = self.state.lock().expect("coord lock");
            let unit = state
                .agents
                .get(agent_id)
                .ok_or_else(|| CoordinatorError::UnknownAgent(agent_id.to_owned()))?;
            if let Some(active_op) = &unit.active_operation_id {
                return Err(CoordinatorError::AgentBusy {
                    agent_id: agent_id.to_owned(),
                    active_operation_id: active_op.clone(),
                });
            }
            if !unit.is_idle_for_wakeup() {
                return Err(CoordinatorError::AgentBusy {
                    agent_id: agent_id.to_owned(),
                    active_operation_id: "saving_or_compacting".to_owned(),
                });
            }
            let base = MaterialVersion {
                target: entry.target.clone(),
                agent_id: agent_id.to_owned(),
                generation: unit.generation,
            };
            let claims_revision = unit.engine.as_ref().map_or(0, |e| e.claims_revision());
            let uncommitted = repair::capture_uncommitted_for_mode(unit.engine.as_ref(), &mode);
            (
                base,
                claims_revision,
                unit.context.clone(),
                unit.history.clone(),
                unit.effective_history_store(),
                unit.media_vault.clone(),
                unit.descriptor.definition.clone(),
                uncommitted,
            )
        };
        let built = repair::build_repair_plan_from_snapshot(
            &context,
            &history,
            artifacts.as_deref(),
            Some(&media_vault),
            &definition,
            uncommitted,
            &mode,
        )?;
        Ok(RepairPlan {
            base,
            claims_revision,
            mode,
            candidate: built.candidate,
            summary: built.summary,
            clear_observations_on_apply: false,
        })
    }

    pub(crate) fn apply_agent_repair(
        self: &Arc<Self>,
        plan: RepairPlan,
    ) -> Result<MaterialVersion, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if plan.base.target != entry.target {
            return Err(ApplicationError::StaleInstance.into());
        }
        if plan.base.agent_id == self.entry_agent_id {
            return entry.apply_root_repair(&plan).map_err(Into::into);
        }

        let RepairPlan {
            base,
            claims_revision,
            mode,
            candidate,
            ..
        } = plan;
        self.commit_child_materials(
            &entry,
            base,
            |_| Ok(candidate),
            |unit| {
                let current = unit
                    .engine
                    .as_ref()
                    .map_or(0, |engine| engine.claims_revision());
                if claims_revision != current {
                    return Err(crate::application::RepairError::StaleEvidence.into());
                }
                if let RepairMode::AdoptOriginal(work) = &mode {
                    let engine = unit
                        .engine
                        .as_ref()
                        .ok_or(crate::application::RepairError::OriginalUnavailable)?;
                    engine.inspect_uncommitted(work, repair::source_check)??;
                }
                Ok(())
            },
        )
    }

    /// Archived media and spilled artifacts may require SQLite reads. Preflight
    /// all references, blobs, and wire size limits outside locks before mutating
    /// the in-memory `AgentUnit`.
    fn commit_child_materials(
        self: &Arc<Self>,
        entry: &Entry,
        base: MaterialVersion,
        prepare: impl FnOnce(&AgentUnit) -> Result<Context, CoordinatorError>,
        revalidate: impl Fn(&AgentUnit) -> Result<(), CoordinatorError>,
    ) -> Result<MaterialVersion, CoordinatorError> {
        self.load_idle(&base.agent_id)?;
        let (
            media_vault,
            history_entries,
            history_store,
            initial_history_json,
            initial_usage_json,
            candidate,
        ) = {
            let entry_state = entry.lock();
            self.check_open_entry_state(&entry_state)?;
            let mut state = self.state.lock().expect("coord lock");
            let unit = idle_child_unit(&mut state, &base)?;
            revalidate(unit)?;
            let (history_json, usage_json) = material_commit_json(unit)?;
            (
                unit.media_vault.clone(),
                unit.history.clone(),
                unit.effective_history_store(),
                history_json,
                usage_json,
                prepare(unit)?,
            )
        };
        let next_gen = base
            .generation
            .checked_add(1)
            .ok_or_else(|| ApplicationError::Faulted("material generation exhausted".into()))?;
        if self.persistent {
            crate::application::saving::check_blocks_artifact_references(
                candidate.blocks(),
                &history_entries,
                history_store.as_deref(),
                None,
            )
            .map_err(|err| CoordinatorError::Store(Arc::new(err)))?;
        } else {
            tars_context::material::validate_managed_references(&candidate, &history_entries)
                .map_err(|err| {
                    CoordinatorError::Store(Arc::new(StoreError::References(Arc::new(err))))
                })?;
        }
        let media_refs = tars_context::media::collect_context_managed_media_refs(&candidate);
        let media_blobs = media_vault
            .snapshot_blobs_for_refs(&media_refs)
            .map_err(ApplicationError::from)?;
        let context_json = if self.persistent {
            let raw = serde_json::to_string(&candidate)
                .map_err(|err| CoordinatorError::Store(Arc::new(StoreError::from(err))))?;
            check_child_record_bytes(&raw, &initial_history_json, initial_usage_json.as_deref())?;
            Some(raw)
        } else {
            None
        };

        let enqueued = {
            let mut entry_state = entry.lock();
            self.check_open_entry_state(&entry_state)?;
            let mut state = self.state.lock().expect("coord lock");
            let unit = idle_child_unit(&mut state, &base)?;
            revalidate(unit)?;
            if unit.history != history_entries {
                return Err(ApplicationError::StaleMaterial.into());
            }
            let (history_json, usage_json) = material_commit_json(unit)?;
            if let Some(raw_ctx) = &context_json {
                check_child_record_bytes(raw_ctx, &history_json, usage_json.as_deref())?;
            }
            if let Some(engine) = &mut unit.engine {
                engine.with_context(|ctx| *ctx = candidate.clone())?;
            }
            unit.context = candidate;
            unit.generation = next_gen;
            unit.wakeup_repair_blocked_gen = None;
            let material_revision = unit.material_revision;
            if self.persistent
                && entry_state.writer.is_some()
                && let Some(context_json) = context_json
            {
                unit.saving = true;
                let req = tars_store_sqlite::OutboxCommitRequest {
                    commit_id: uuid::Uuid::now_v7().to_string(),
                    expected_session_revision: entry_state.revision.unwrap_or(0),
                    updated_at_ms: tars_kernel::time::current_time_ms(),
                    agent_update: Some(tars_store_sqlite::AgentMaterialUpdate {
                        agent_id: base.agent_id.clone(),
                        expected_material_revision: material_revision,
                        context_json,
                        history_index_json: history_json,
                        usage_json,
                        media_blobs,
                    }),
                    operation_update: None,
                    new_events: Vec::new(),
                    delivered_event_ids: Vec::new(),
                    dropped_event_ids: Vec::new(),
                };
                entry_state.persistence_queue.push_back(
                    crate::application::entry::PendingPersistenceOp::Outbox {
                        item: QueuedOutbox {
                            req,
                            deferred_before_write: true,
                            media_snapshot_pending: None,
                        },
                        clear_agent_saving: Some(base.agent_id.clone()),
                        op_settlement: None,
                    },
                );
                entry_state.save_requested = true;
                if let Ok(rt) = tokio::runtime::Handle::try_current()
                    && let Some(entry_for_save) = self.entry.upgrade()
                {
                    let host = self.host.clone();
                    let task = rt.spawn(async move {
                        saving::save(&host, &entry_for_save).await;
                    });
                    state.utility_tasks.retain(|h| !h.is_finished());
                    state.utility_tasks.push(task);
                }
                true
            } else {
                false
            }
        };
        if enqueued {
            entry.notify();
            self.state_changed.notify_waiters();
        }
        Ok(MaterialVersion {
            target: entry.target.clone(),
            agent_id: base.agent_id,
            generation: next_gen,
        })
    }
}

/// Look up an idle child agent under the coordinator lock and re-validate `base` against it.
fn idle_child_unit<'a>(
    state: &'a mut CoordinatorState,
    base: &MaterialVersion,
) -> Result<&'a mut AgentUnit, CoordinatorError> {
    let unit = state
        .agents
        .get_mut(&base.agent_id)
        .ok_or_else(|| CoordinatorError::UnknownAgent(base.agent_id.clone()))?;
    if base.generation != unit.generation {
        return Err(ApplicationError::StaleMaterial.into());
    }
    if let Some(active_operation_id) = &unit.active_operation_id {
        return Err(CoordinatorError::AgentBusy {
            agent_id: base.agent_id.clone(),
            active_operation_id: active_operation_id.clone(),
        });
    }
    if !unit.is_idle_for_wakeup() {
        return Err(CoordinatorError::AgentBusy {
            agent_id: base.agent_id.clone(),
            active_operation_id: "saving_or_compacting".to_owned(),
        });
    }
    Ok(unit)
}

/// Serialize one agent's history index and non-empty usage for a material commit.
fn material_commit_json(unit: &AgentUnit) -> Result<(String, Option<String>), CoordinatorError> {
    let store_err =
        |err: serde_json::Error| CoordinatorError::Store(Arc::new(StoreError::from(err)));
    let history_json = serde_json::to_string(&unit.history).map_err(store_err)?;
    let usage = tars_store_sqlite::WireSessionUsage::from_session_usage(&unit.usage);
    let usage_json = (!usage.is_empty())
        .then(|| serde_json::to_string(&usage))
        .transpose()
        .map_err(store_err)?;
    Ok((history_json, usage_json))
}

fn check_child_record_bytes(
    context_json: &str,
    history_json: &str,
    usage_json: Option<&str>,
) -> Result<(), CoordinatorError> {
    let total = context_json
        .len()
        .saturating_add(history_json.len())
        .saturating_add(usage_json.map_or(0, str::len));
    if total > tars_store_sqlite::MAX_RECORD_BYTES {
        return Err(CoordinatorError::Store(Arc::new(
            StoreError::RecordTooLarge {
                limit: tars_store_sqlite::MAX_RECORD_BYTES,
            },
        )));
    }
    Ok(())
}
