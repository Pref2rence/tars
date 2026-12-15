use super::coordinator::SessionCoordinator;
use super::saving;
use super::types::*;
use causa::kernel::{Context, ContextBlock};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use tars_catalog::agents::{AgentPreset, AgentRegistry, ModelProfile, WorkspaceAgentsSnapshot};
use tars_context::ports::ArtifactArchiveReader;
use tars_execution::events::ConsumedInboxEvents;
use tars_execution::session::{SessionError, SessionHandle, WorkRef};
use tars_kernel::definition::{SessionDefinition, SessionModelOverride};
use tars_store_sqlite::{PreparedCommit, SessionStore, StoredCheckpoint, Writer};
use tokio::sync::{Notify, Semaphore};

#[derive(Clone, Debug)]
pub(crate) struct WorkspaceRulesSnapshot {
    pub workspace_root: PathBuf,
    pub raw_text: String,
    pub rules: Vec<tars_governance::CommandRule>,
}

#[derive(Clone, Debug)]
pub(crate) struct PendingTurnAnchor {
    pub work: WorkRef,
    pub turn_seq: u64,
    pub prompt_preview: String,
    pub anchor_block_id: String,
    pub context_block_count: usize,
    pub history_record_count: usize,
    pub last_history_record_id: Option<String>,
}

pub(crate) struct Entry {
    pub target: SessionTarget,
    pub state: Mutex<State>,
    pub changed: Notify,
    pub wake: Notify,
    pub store: Option<SessionStore>,
    pub io: Arc<Semaphore>,
    pub writer_gate: Arc<tokio::sync::Mutex<()>>,
    pub save_retry_gate: tokio::sync::Mutex<()>,
    pub coordinator: OnceLock<Arc<SessionCoordinator>>,
    pub agent_registry: Arc<RwLock<AgentRegistry>>,
    pub skill_registry: Arc<RwLock<tars_catalog::skills::SkillRegistry>>,
    pub model_profiles: Arc<BTreeMap<String, ModelProfile>>,
    pub media_vault: Arc<tars_context::media::MediaVault>,
    pub discovered_instruction_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
    pub background_shells: Arc<tars_tools::BackgroundShellRegistry>,
    pub on_demand_command_runtime: Mutex<Option<Arc<tars_tools::CommandRuntime>>>,
    #[cfg(test)]
    pub panic_owner: Notify,
    #[cfg(test)]
    pub before_close: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    #[cfg(test)]
    pub after_coordinator_shutdown: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    pub snapshot_clones: Arc<std::sync::atomic::AtomicU64>,
}
pub(crate) struct State {
    pub prepared: Option<PreparedCreate>,
    pub definition: Option<SessionDefinition>,
    pub persistent: bool,
    pub writer: Option<Arc<Writer>>,
    pub revision: Option<u64>,
    pub lifecycle: Lifecycle,
    pub save: SaveStatus,
    pub error: Option<ApplicationError>,
    pub fault: Option<ApplicationError>,
    /// Monotonically incremented whenever a root work (user or reactive wakeup) is submitted.
    pub root_work_seq: u64,
    /// Most recent root [`WorkRef`] submitted to this session.
    pub last_root_work: Option<WorkRef>,
    /// A manual compaction is between its material snapshot and its edit.
    pub compacting: bool,
    /// A rewind operation is currently checking/applying file and Context changes.
    pub rewinding: bool,
    /// Number of active in-flight `SessionHost::fork` operations reading this open session.
    pub forking: usize,
    pub pending: Option<Arc<PreparedCommit>>,
    pub pending_consumed: ConsumedInboxEvents,
    pub pending_turn_anchor: Option<PendingTurnAnchor>,
    /// Latest turn from before open. New turns stay in the suffix even after save.
    pub checkpoint_prefix_end: Option<u64>,
    pub checkpoints: Vec<StoredCheckpoint>,
    pub pending_checkpoints: Vec<tars_store_sqlite::NewCheckpointCommit>,
    /// Pre-write file payloads for transient sessions that have no SQLite `checkpoint_blobs` store.
    pub transient_checkpoint_blobs: HashMap<String, Vec<u8>>,
    pub save_requested: bool,
    pub save_in_flight: bool,
    pub pending_attempted: bool,
    pub initialized: bool,
    pub closing: Option<ClosePolicy>,
    pub close_in_flight: bool,
    pub close_outcome: Option<CloseOutcome>,
    pub open_report: OpenReport,
    pub workspace_rules_snapshot: Option<WorkspaceRulesSnapshot>,
    pub workspace_agents_snapshot: Option<WorkspaceAgentsSnapshot>,
    pub trusted_workspace_agents: Vec<AgentPreset>,
    pub pending_workspace_mcp_prompt: Option<tars_extensions::mcp::WorkspaceMcpTrustPrompt>,
    pub workspace_mcp_snapshot: Option<tars_extensions::mcp::WorkspaceMcpSnapshot>,
    /// Title and last-activity time of the last stored record.
    pub saved: tars_store_sqlite::RecordMetadata,
    /// Explicit live title override set by `ManagedSession::rename` (`None` = preserve auto-derive).
    pub desired_title: Option<Option<String>>,
    /// Effective permission mode of the last stored (or reopened-downgraded) record.
    pub saved_effective_mode: Option<tars_kernel::policy::PermissionMode>,
    /// Effective compaction settings `(auto_compact, compact_threshold)` of the last stored record.
    pub saved_compaction_settings: Option<(bool, u8)>,
    /// Effective reasoning effort of the last stored record (`None` before initialization).
    pub saved_reasoning_effort: Option<Option<String>>,
    /// Runtime model/profile override of the last stored record (`None` before initialization).
    pub saved_model_override: Option<Option<SessionModelOverride>>,
    /// Non-fatal prelude diagnostics recorded during creation or last submit.
    pub prelude_diagnostics: Vec<tars_context::prelude::PreludeDiagnostic>,
}
impl Entry {
    pub fn new(
        target: SessionTarget,
        prepared: Option<PreparedCreate>,
        snapshot_clones: Arc<std::sync::atomic::AtomicU64>,
        store: Option<SessionStore>,
        io: Arc<Semaphore>,
        model_profiles: BTreeMap<String, ModelProfile>,
    ) -> Self {
        let persistent = prepared.as_ref().is_none_or(|p| p.persistent);
        let version = MaterialVersion {
            target: target.clone(),
            agent_id: target.conversation_id.as_str().to_owned(),
            generation: 0,
        };
        let saved = tars_store_sqlite::RecordMetadata::unsaved(target.conversation_id.as_str());
        let prelude_diagnostics = prepared
            .as_ref()
            .map(|p| p.prelude_diagnostics.clone())
            .unwrap_or_default();
        Self {
            target,
            store,
            io,
            writer_gate: Arc::new(tokio::sync::Mutex::new(())),
            save_retry_gate: tokio::sync::Mutex::new(()),
            coordinator: OnceLock::new(),
            agent_registry: Arc::new(RwLock::new(AgentRegistry::new())),
            skill_registry: Arc::new(RwLock::new(tars_catalog::skills::SkillRegistry::new())),
            model_profiles: Arc::new(model_profiles),
            media_vault: Arc::new(tars_context::media::MediaVault::new()),
            discovered_instruction_dirs: Arc::new(Mutex::new(BTreeSet::new())),
            background_shells: Arc::new(tars_tools::BackgroundShellRegistry::new()),
            on_demand_command_runtime: Mutex::new(None),
            snapshot_clones,
            state: Mutex::new(State {
                definition: prepared.as_ref().map(|p| p.definition.clone()),
                prepared,
                persistent,
                writer: None,
                revision: None,
                lifecycle: Lifecycle::Opening,
                save: if persistent {
                    SaveStatus::Dirty {
                        base_revision: None,
                        material_version: version,
                    }
                } else {
                    SaveStatus::NotTracked
                },
                error: None,
                fault: None,
                root_work_seq: 0,
                last_root_work: None,
                compacting: false,
                rewinding: false,
                forking: 0,
                pending: None,
                pending_consumed: ConsumedInboxEvents::default(),
                pending_turn_anchor: None,
                checkpoint_prefix_end: None,
                checkpoints: Vec::new(),
                pending_checkpoints: Vec::new(),
                transient_checkpoint_blobs: HashMap::new(),
                save_requested: false,
                save_in_flight: false,
                pending_attempted: false,
                initialized: false,
                closing: None,
                close_in_flight: false,
                close_outcome: None,
                open_report: OpenReport::default(),
                workspace_rules_snapshot: None,
                workspace_agents_snapshot: None,
                trusted_workspace_agents: Vec::new(),
                pending_workspace_mcp_prompt: None,
                workspace_mcp_snapshot: None,
                saved,
                desired_title: None,
                saved_effective_mode: None,
                saved_compaction_settings: None,
                saved_reasoning_effort: None,
                saved_model_override: None,
                prelude_diagnostics,
            }),
            changed: Notify::new(),
            wake: Notify::new(),
            #[cfg(test)]
            panic_owner: Notify::new(),
            #[cfg(test)]
            before_close: Mutex::new(None),
            #[cfg(test)]
            after_coordinator_shutdown: Mutex::new(None),
        }
    }
    pub fn lock(&self) -> MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                self.state.clear_poison();
                state.lifecycle = Lifecycle::Faulted;
                state.error = Some(ApplicationError::Faulted(
                    "owner coordination panicked".into(),
                ));
                state.fault = state.error.clone();
                state
            }
        }
    }
    /// Access the authoritative root [`AgentUnit`](super::agent::AgentUnit) under `Coordinator::state`.
    ///
    /// Callers holding `Entry::state` may invoke this safely (`Entry -> Coordinator` lock order).
    pub(crate) fn with_root_unit<R>(
        &self,
        f: impl FnOnce(&super::agent::AgentUnit) -> R,
    ) -> Option<R> {
        self.coordinator
            .get()
            .and_then(|coord| coord.with_entry_unit(f))
    }

    /// Mutate the authoritative root [`AgentUnit`](super::agent::AgentUnit) under `Coordinator::state`.
    ///
    /// Callers holding `Entry::state` may invoke this safely (`Entry -> Coordinator` lock order).
    pub(crate) fn with_root_unit_mut<R>(
        &self,
        f: impl FnOnce(&mut super::agent::AgentUnit) -> R,
    ) -> Option<R> {
        self.coordinator
            .get()
            .and_then(|coord| coord.with_entry_unit_mut(f))
    }

    pub(crate) fn root_handle(&self) -> Option<SessionHandle> {
        self.with_root_unit(|unit| unit.handle.clone()).flatten()
    }

    pub(crate) fn root_active_work(&self) -> Option<WorkRef> {
        self.with_root_unit(|unit| unit.active_work.clone())
            .flatten()
    }

    pub(crate) fn root_is_saving_work(&self) -> bool {
        self.with_root_unit(|unit| unit.saving).unwrap_or(false)
    }

    pub fn version(&self, _state: &State) -> MaterialVersion {
        MaterialVersion {
            target: self.target.clone(),
            agent_id: self.target.conversation_id.as_str().to_owned(),
            generation: self.with_root_unit(|unit| unit.generation).unwrap_or(0),
        }
    }

    pub(in crate::application) fn read_root_materials_with_history(
        &self,
    ) -> Result<(MaterialSnapshot, Option<Arc<dyn ArtifactArchiveReader>>), ApplicationError> {
        let state = self.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if let Some(work) = self.root_active_work()
            && state.pending.is_none()
            && state.fault.is_none()
        {
            return Err(SessionError::Busy { work }.into());
        }
        let version = self.version(&state);
        let (history, context, history_store) = self
            .with_root_unit_mut(|unit| {
                if unit.engine.is_none() {
                    return Err(ApplicationError::InstanceGone);
                }
                let history = unit.history_entries();
                let history_store = unit.effective_history_store();
                let context = unit.with_context(|context| {
                    self.cloned_snapshot();
                    context.clone()
                })?;
                Ok::<_, ApplicationError>((history, context, history_store))
            })
            .ok_or(ApplicationError::InstanceGone)??;
        Ok((
            MaterialSnapshot {
                version,
                context,
                history,
            },
            history_store,
        ))
    }

    pub(in crate::application) fn edit_root_materials(
        &self,
        base: MaterialVersion,
        blocks: Vec<ContextBlock>,
    ) -> Result<MaterialVersion, ApplicationError> {
        let mut state = self.lock();
        if base.target != self.target {
            return Err(ApplicationError::StaleInstance);
        }
        if base != self.version(&state) {
            return Err(ApplicationError::StaleMaterial);
        }
        self.new_mutation(&state)?;
        let mut candidate = self
            .with_root_unit_mut(|unit| {
                unit.with_context(|context| {
                    self.cloned_snapshot();
                    context.clone()
                })
            })
            .ok_or(ApplicationError::InstanceGone)??;
        let len = candidate.blocks().len();
        candidate
            .edit()
            .replace(0..len, blocks)
            .commit()
            .map_err(|failure| SessionError::ContextEdit(failure.reason))?;
        self.commit_root_materials(&mut state, candidate)
    }

    pub(in crate::application) fn commit_root_materials(
        &self,
        state: &mut State,
        candidate: Context,
    ) -> Result<MaterialVersion, ApplicationError> {
        let next = self
            .with_root_unit(|unit| unit.generation)
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| ApplicationError::Faulted("material generation exhausted".into()))?;
        let pending = if state.persistent {
            self.cloned_snapshot();
            let record = saving::build_record(self, state, candidate.clone())?;
            Some(Arc::new(PreparedCommit::new(state.revision, record)?))
        } else {
            None
        };
        self.with_root_unit_mut(|unit| {
            unit.with_context(|context| *context = candidate)?;
            unit.generation = next;
            Ok::<_, SessionError>(())
        })
        .ok_or(ApplicationError::InstanceGone)??;
        if let Some(pending) = pending {
            state.pending = Some(pending);
            state.pending_attempted = false;
            state.save_requested = true;
            state.save = SaveStatus::Dirty {
                base_revision: state.revision,
                material_version: self.version(state),
            };
        }
        self.notify();
        Ok(self.version(state))
    }
    pub fn status(&self) -> SessionStatus {
        let state = self.lock();
        let active_work = self
            .with_root_unit(|unit| {
                if unit.active_work.is_some() {
                    unit.active_work.clone()
                } else if unit.saving && state.pending.is_some() {
                    state.last_root_work.clone()
                } else {
                    None
                }
            })
            .flatten();
        SessionStatus {
            target: self.target.clone(),
            lifecycle: state.lifecycle,
            save: state.save.clone(),
            active_work,
            error: state.error.clone(),
        }
    }
    pub fn cloned_snapshot(&self) {
        self.snapshot_clones
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn changed(&self) {
        self.changed.notify_waiters();
    }
    pub fn notify(&self) {
        self.wake.notify_one();
        self.changed();
    }
    pub fn new_mutation(&self, state: &State) -> Result<(), ApplicationError> {
        match state.lifecycle {
            Lifecycle::Closing => return Err(ApplicationError::Closing),
            Lifecycle::Closed => return Err(ApplicationError::Closed),
            Lifecycle::Faulted => {
                return Err(state
                    .error
                    .clone()
                    .unwrap_or_else(|| ApplicationError::Faulted("worker lost materials".into())));
            }
            Lifecycle::Failed => {
                return Err(state
                    .error
                    .clone()
                    .unwrap_or(ApplicationError::InstanceGone));
            }
            Lifecycle::Opening | Lifecycle::InitializationBlocked => {
                return Err(ApplicationError::Saving);
            }
            Lifecycle::Open => {}
        }
        let (active_work, handle) = self
            .with_root_unit(|unit| (unit.active_work.clone(), unit.handle.clone()))
            .unwrap_or((None, None));
        match &state.save {
            SaveStatus::SaveBlocked { error, .. } => {
                return Err(ApplicationError::SaveBlocked(error.clone()));
            }
            SaveStatus::Saving { .. } | SaveStatus::Dirty { .. } if active_work.is_none() => {
                return Err(ApplicationError::Saving);
            }
            _ => {}
        }
        if state.compacting {
            return Err(ApplicationError::Compacting);
        }
        if state.rewinding {
            return Err(ApplicationError::RewindBlocked(
                "session materials are being rewound".into(),
            ));
        }
        if state.forking > 0 {
            return Err(ApplicationError::ForkNotReady(
                "session is currently being forked".into(),
            ));
        }
        if let Some(work) = &active_work {
            // The application barrier deliberately survives low Finished.
            let handle = handle.as_ref().expect("active handle");
            return match handle.observe(work)?.state {
                tars_execution::session::WorkState::Finished(_) => Err(ApplicationError::Saving),
                _ => Err(tars_execution::session::SessionError::Busy { work: work.clone() }.into()),
            };
        }
        Ok(())
    }

    /// Whether live title, permission mode, or compaction settings differ from the last
    /// saved/opened snapshot and still need a commit.
    pub fn has_uncommitted_metadata_or_settings(&self, state: &State) -> bool {
        if state
            .desired_title
            .as_ref()
            .is_some_and(|desired| desired != &state.saved.title)
        {
            return true;
        }
        let unit_flags = self.with_root_unit(|unit| {
            let mode_changed = match (&unit.permissions, state.saved_effective_mode) {
                (Some(permissions), Some(saved_mode)) => permissions.get().0 != saved_mode,
                _ => false,
            };
            let comp_changed = match (
                unit.resources.as_ref().and_then(|r| r.compaction()),
                state.saved_compaction_settings,
            ) {
                (Some(runtime), Some(saved_comp)) => runtime.settings() != saved_comp,
                _ => false,
            };
            mode_changed || comp_changed
        });
        if unit_flags.unwrap_or(false) {
            return true;
        }
        if let Some(saved_effort) = &state.saved_reasoning_effort
            && &self.current_reasoning_effort(state) != saved_effort
        {
            return true;
        }
        if let Some(saved_model) = &state.saved_model_override
            && &self.current_model_override(state) != saved_model
        {
            return true;
        }
        false
    }

    /// Current live runtime model/profile override if set on the runtime slot.
    pub fn current_model_override(&self, state: &State) -> Option<SessionModelOverride> {
        if let Some(Some(slot)) =
            self.with_root_unit(|unit| unit.runtime_model_slot.as_ref().map(|s| s.model_override()))
        {
            return slot;
        }
        state.saved_model_override.clone().flatten()
    }

    /// Current effective definition with any active [`SessionModelOverride`] overlaid.
    pub fn effective_definition(&self, state: &State) -> Option<SessionDefinition> {
        if let Some(Some(def)) = self.with_root_unit(|unit| {
            unit.runtime_model_slot
                .as_ref()
                .map(|slot| slot.effective_definition())
        }) {
            return Some(def);
        }
        state.definition.as_ref().map(|def| {
            def.with_model_override(state.saved_model_override.as_ref().and_then(|o| o.as_ref()))
        })
    }

    /// Current effective `reasoning_effort` (runtime override or effective definition default).
    pub fn current_reasoning_effort(&self, state: &State) -> Option<String> {
        let runtime = self
            .with_root_unit(|unit| {
                unit.resources.as_ref().and_then(|r| {
                    r.reasoning_effort_override()
                        .read()
                        .expect("reasoning_effort lock")
                        .clone()
                })
            })
            .flatten();
        runtime.or_else(|| {
            self.effective_definition(state)
                .and_then(|def| def.reasoning_effort)
        })
    }

    /// Runtime `reasoning_effort` override to store in [`SavedSessionRecord`], omitted
    /// when `None` or identical to the effective definition default.
    pub fn reasoning_effort_record_override(&self, state: &State) -> Option<String> {
        let runtime = self
            .with_root_unit(|unit| {
                unit.resources.as_ref().and_then(|r| {
                    r.reasoning_effort_override()
                        .read()
                        .expect("reasoning_effort lock")
                        .clone()
                })
            })
            .flatten()?;
        let def_effort = self
            .effective_definition(state)
            .and_then(|def| def.reasoning_effort);
        (Some(runtime.as_str()) != def_effort.as_deref()).then_some(runtime)
    }
}

impl State {
    pub(crate) fn next_checkpoint_turn(&self) -> u64 {
        self.checkpoints
            .last()
            .map(|cp| cp.turn_seq)
            .or(self.checkpoint_prefix_end)
            .unwrap_or(0)
            + 1
    }

    pub(crate) fn reflect_writer_revision(&mut self, revision: u64) {
        self.revision = Some(revision);
        if let SaveStatus::Saved {
            revision: saved, ..
        } = &mut self.save
        {
            *saved = revision;
        }
    }
}
