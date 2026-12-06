use super::state::*;
use super::types::*;
use crate::application::RepairMode;
use crate::application::agent::{
    AgentMaterialSnapshot, AgentMaterialVersion, AgentRepairInspection, AgentRepairPlan,
};
use crate::application::repair;
use crate::application::types::*;
use crate::session::{SessionError, WorkRef};
use crate::store::StoreError;
use causa::kernel::ContextBlock;
use std::sync::Arc;

impl SessionCoordinator {
    pub(crate) fn read_agent_materials(
        &self,
        agent_id: &str,
    ) -> Result<AgentMaterialSnapshot, CoordinatorError> {
        self.read_agent_materials_with_history(agent_id)
            .map(|(snapshot, _)| snapshot)
    }

    pub(crate) fn read_agent_materials_with_history(
        &self,
        agent_id: &str,
    ) -> Result<
        (
            AgentMaterialSnapshot,
            Option<Arc<dyn tars_context::ports::HistoryArchiveRepository>>,
        ),
        CoordinatorError,
    > {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if agent_id == self.entry_agent_id {
            let managed = crate::application::ManagedSession {
                entry: entry.clone(),
            };
            let snap = managed.read_materials()?;
            let history_store = entry
                .lock()
                .owner
                .as_ref()
                .and_then(|owner| owner.compaction())
                .and_then(|runtime| runtime.history());
            return Ok((
                AgentMaterialSnapshot {
                    version: AgentMaterialVersion {
                        target: snap.version.target,
                        agent_id: agent_id.to_owned(),
                        generation: snap.version.generation,
                    },
                    context: snap.context,
                    history: snap.history,
                },
                history_store,
            ));
        }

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
        let owner_history = unit
            .owner
            .as_ref()
            .and_then(|o| o.compaction())
            .and_then(|c| c.history());
        let history_store = owner_history.or_else(|| unit.history_store.clone());
        Ok((
            AgentMaterialSnapshot {
                version: AgentMaterialVersion {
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
        base: AgentMaterialVersion,
        blocks: Vec<ContextBlock>,
    ) -> Result<AgentMaterialVersion, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if base.target != entry.target {
            return Err(ApplicationError::StaleInstance.into());
        }
        if base.agent_id == self.entry_agent_id {
            let managed = crate::application::ManagedSession { entry };
            let next = managed.edit(
                MaterialVersion {
                    target: base.target,
                    generation: base.generation,
                },
                blocks,
            )?;
            return Ok(AgentMaterialVersion {
                target: next.target,
                agent_id: base.agent_id,
                generation: next.generation,
            });
        }

        let (writer, agent_id, mat_rev, candidate, history_json, usage_json, media_blobs, next_gen) = {
            let entry_state = entry.lock();
            self.check_open_entry_state(&entry_state)?;
            let mut state = self.state.lock().expect("coord lock");
            if let Some(err) = &state.save_blocked {
                return Err(ApplicationError::SaveBlocked(err.clone()).into());
            }
            let unit = state
                .agents
                .get_mut(&base.agent_id)
                .ok_or_else(|| CoordinatorError::UnknownAgent(base.agent_id.clone()))?;
            if base.generation != unit.generation {
                return Err(ApplicationError::StaleMaterial.into());
            }
            if let Some(active_op) = &unit.active_operation_id {
                return Err(CoordinatorError::AgentBusy {
                    agent_id: base.agent_id.clone(),
                    active_operation_id: active_op.clone(),
                });
            }
            if !unit.is_idle_for_wakeup() {
                return Err(CoordinatorError::AgentBusy {
                    agent_id: base.agent_id.clone(),
                    active_operation_id: "saving_or_compacting".to_owned(),
                });
            }
            let mut candidate = unit.context.clone();
            let len = candidate.blocks().len();
            candidate
                .edit()
                .replace(0..len, blocks)
                .commit()
                .map_err(|failure| SessionError::ContextEdit(failure.reason))?;
            let media_refs = crate::media::collect_context_managed_media_refs(&candidate);
            let media_blobs = unit
                .media_vault
                .snapshot_blobs_for_refs(&media_refs)
                .map_err(ApplicationError::from)?;
            let next_gen = unit
                .generation
                .checked_add(1)
                .ok_or_else(|| ApplicationError::Faulted("material generation exhausted".into()))?;
            if let Some(owner) = &mut unit.owner {
                owner.with_context(|ctx| *ctx = candidate.clone())?;
            }
            unit.context = candidate.clone();
            unit.generation = next_gen;
            let history_json = serde_json::to_string(&unit.history)
                .map_err(|err| CoordinatorError::Store(Arc::new(StoreError::from(err))))?;
            let usage_json = crate::store::WireSessionUsage::from_session_usage(&unit.usage);
            let usage_json = (!usage_json.is_empty())
                .then(|| serde_json::to_string(&usage_json))
                .transpose()
                .map_err(|err| CoordinatorError::Store(Arc::new(StoreError::from(err))))?;
            let mat_rev = unit.material_revision;
            if self.persistent && entry_state.writer.is_some() {
                unit.saving = true;
                state.child_saves_in_flight += 1;
            }
            (
                entry_state.writer.clone(),
                base.agent_id.clone(),
                mat_rev,
                candidate,
                history_json,
                usage_json,
                media_blobs,
                next_gen,
            )
        };

        if self.persistent
            && let Some(writer) = writer
        {
            self.spawn_child_material_save(
                writer,
                agent_id.clone(),
                mat_rev,
                candidate,
                history_json,
                usage_json,
                media_blobs,
            );
        }
        Ok(AgentMaterialVersion {
            target: entry.target.clone(),
            agent_id,
            generation: next_gen,
        })
    }

    pub(crate) fn inspect_agent_repair(
        &self,
        agent_id: &str,
        work: Option<&WorkRef>,
    ) -> Result<AgentRepairInspection, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if agent_id == self.entry_agent_id {
            let managed = crate::application::ManagedSession { entry };
            let inspection = managed.inspect_repair(work)?;
            return Ok(AgentRepairInspection {
                version: AgentMaterialVersion {
                    target: inspection.version.target,
                    agent_id: agent_id.to_owned(),
                    generation: inspection.version.generation,
                },
                diagnosis: inspection.diagnosis,
                original: inspection.original,
            });
        }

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
        let version = AgentMaterialVersion {
            target: entry.target.clone(),
            agent_id: agent_id.to_owned(),
            generation: unit.generation,
        };
        let original = match (work, &unit.owner) {
            (Some(work), Some(owner)) => Some(repair::inspect_original_batch(owner, work)?),
            _ => None,
        };
        let owner_history = unit
            .owner
            .as_ref()
            .and_then(|o| o.compaction())
            .and_then(|c| c.history());
        let artifacts = owner_history.as_deref().or(unit.history_store.as_deref());
        let diagnosis = repair::diagnose_with_media(
            &unit.context,
            &unit.history,
            artifacts,
            Some(&unit.media_vault),
            &unit.descriptor.definition,
        );
        Ok(AgentRepairInspection {
            version,
            diagnosis,
            original,
        })
    }

    pub(crate) fn prepare_agent_repair(
        &self,
        agent_id: &str,
        mode: RepairMode,
    ) -> Result<AgentRepairPlan, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if agent_id == self.entry_agent_id {
            let managed = crate::application::ManagedSession { entry };
            let plan = managed.plan_repair(mode)?;
            return Ok(AgentRepairPlan::new(
                AgentMaterialVersion {
                    target: plan.base().target.clone(),
                    agent_id: agent_id.to_owned(),
                    generation: plan.base().generation,
                },
                plan.claims_revision,
                plan.mode,
                plan.candidate,
                plan.summary,
            ));
        }

        let entry_state = entry.lock();
        self.check_open_entry_state(&entry_state)?;
        let state = self.state.lock().expect("coord lock");
        if let Some(err) = &state.save_blocked {
            return Err(ApplicationError::SaveBlocked(err.clone()).into());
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
        if !unit.is_idle_for_wakeup() {
            return Err(CoordinatorError::AgentBusy {
                agent_id: agent_id.to_owned(),
                active_operation_id: "saving_or_compacting".to_owned(),
            });
        }
        let base = AgentMaterialVersion {
            target: entry.target.clone(),
            agent_id: agent_id.to_owned(),
            generation: unit.generation,
        };
        let claims_revision = unit.owner.as_ref().map_or(0, |o| o.claims_revision());
        let owner_history = unit
            .owner
            .as_ref()
            .and_then(|o| o.compaction())
            .and_then(|c| c.history());
        let artifacts = owner_history.as_deref().or(unit.history_store.as_deref());
        let built = repair::build_repair_plan(
            &unit.context,
            &unit.history,
            artifacts,
            Some(&unit.media_vault),
            &unit.descriptor.definition,
            unit.owner.as_ref(),
            &mode,
        )?;
        Ok(AgentRepairPlan::new(
            base,
            claims_revision,
            mode,
            built.candidate,
            built.summary,
        ))
    }

    pub(crate) fn apply_agent_repair(
        self: &Arc<Self>,
        plan: AgentRepairPlan,
    ) -> Result<AgentMaterialVersion, CoordinatorError> {
        let Some(entry) = self.entry.upgrade() else {
            return Err(ApplicationError::InstanceGone.into());
        };
        if plan.base.target != entry.target {
            return Err(ApplicationError::StaleInstance.into());
        }
        if plan.base.agent_id == self.entry_agent_id {
            let repair_plan = crate::application::RepairPlan {
                base: MaterialVersion {
                    target: plan.base.target,
                    generation: plan.base.generation,
                },
                claims_revision: plan.claims_revision,
                mode: plan.mode,
                candidate: plan.candidate,
                summary: plan.summary,
                clear_observations_on_apply: false,
            };
            let managed = crate::application::ManagedSession { entry };
            let next = managed.apply_repair(&repair_plan)?;
            return Ok(AgentMaterialVersion {
                target: next.target,
                agent_id: self.entry_agent_id.clone(),
                generation: next.generation,
            });
        }

        let (writer, agent_id, mat_rev, candidate, history_json, usage_json, media_blobs, next_gen) = {
            let entry_state = entry.lock();
            self.check_open_entry_state(&entry_state)?;
            let mut state = self.state.lock().expect("coord lock");
            if let Some(err) = &state.save_blocked {
                return Err(ApplicationError::SaveBlocked(err.clone()).into());
            }
            let unit = state
                .agents
                .get_mut(&plan.base.agent_id)
                .ok_or_else(|| CoordinatorError::UnknownAgent(plan.base.agent_id.clone()))?;
            if plan.base.generation != unit.generation {
                return Err(ApplicationError::StaleMaterial.into());
            }
            if let Some(active_op) = &unit.active_operation_id {
                return Err(CoordinatorError::AgentBusy {
                    agent_id: plan.base.agent_id.clone(),
                    active_operation_id: active_op.clone(),
                });
            }
            if !unit.is_idle_for_wakeup() {
                return Err(CoordinatorError::AgentBusy {
                    agent_id: plan.base.agent_id.clone(),
                    active_operation_id: "saving_or_compacting".to_owned(),
                });
            }
            let claims_rev = unit.owner.as_ref().map_or(0, |o| o.claims_revision());
            if plan.claims_revision != claims_rev {
                return Err(crate::application::RepairError::StaleEvidence.into());
            }
            if let RepairMode::AdoptOriginal(work) = &plan.mode {
                let owner = unit
                    .owner
                    .as_ref()
                    .ok_or(crate::application::RepairError::OriginalUnavailable)?;
                owner.inspect_uncommitted(work, repair::source_check)??;
            }
            let next_gen = unit
                .generation
                .checked_add(1)
                .ok_or_else(|| ApplicationError::Faulted("material generation exhausted".into()))?;
            let candidate = plan.candidate;
            let media_refs = crate::media::collect_context_managed_media_refs(&candidate);
            let media_blobs = unit
                .media_vault
                .snapshot_blobs_for_refs(&media_refs)
                .map_err(ApplicationError::from)?;
            if let Some(owner) = &mut unit.owner {
                owner.with_context(|ctx| *ctx = candidate.clone())?;
            }
            unit.context = candidate.clone();
            unit.generation = next_gen;
            let history_json = serde_json::to_string(&unit.history)
                .map_err(|err| CoordinatorError::Store(Arc::new(StoreError::from(err))))?;
            let usage_json = crate::store::WireSessionUsage::from_session_usage(&unit.usage);
            let usage_json = (!usage_json.is_empty())
                .then(|| serde_json::to_string(&usage_json))
                .transpose()
                .map_err(|err| CoordinatorError::Store(Arc::new(StoreError::from(err))))?;
            let mat_rev = unit.material_revision;
            if self.persistent && entry_state.writer.is_some() {
                unit.saving = true;
                state.child_saves_in_flight += 1;
            }
            (
                entry_state.writer.clone(),
                plan.base.agent_id,
                mat_rev,
                candidate,
                history_json,
                usage_json,
                media_blobs,
                next_gen,
            )
        };

        if self.persistent
            && let Some(writer) = writer
        {
            self.spawn_child_material_save(
                writer,
                agent_id.clone(),
                mat_rev,
                candidate,
                history_json,
                usage_json,
                media_blobs,
            );
        }
        Ok(AgentMaterialVersion {
            target: entry.target.clone(),
            agent_id,
            generation: next_gen,
        })
    }
}
