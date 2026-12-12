use super::coordinator::SessionCoordinator;
use super::types::*;
use crate::agents::{AgentPreset, AgentRegistry, ModelProfile, WorkspaceAgentsSnapshot};
use crate::definition::{SessionDefinition, SessionModelOverride};
use crate::events::ConsumedInboxEvents;
use crate::session::{Session, SessionHandle, WorkRef};
use crate::store::{PreparedCommit, SessionStore, Writer};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use tokio::sync::{Notify, Semaphore};

#[derive(Clone, Debug)]
pub(crate) struct WorkspaceRulesSnapshot {
    pub workspace_root: PathBuf,
    pub raw_text: String,
    pub rules: Vec<crate::permission::CommandRule>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckpointFileRecord {
    pub rel_path: String,
    pub existed: bool,
    pub file_mode: Option<u32>,
    pub pre_sha256: Option<String>,
    pub post_sha256: Option<String>,
    pub pre_blob_id: Option<String>,
    pub pre_bytes: Option<Vec<u8>>,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckpointRecord {
    pub checkpoint_id: String,
    pub turn_seq: u64,
    pub work_id: Option<String>,
    pub prompt_preview: String,
    pub anchor_block_id: String,
    pub context_block_count: usize,
    pub history_record_count: usize,
    pub last_history_record_id: Option<String>,
    pub created_at_ms: u64,
    pub files: Vec<CheckpointFileRecord>,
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
    pub model_profiles: Arc<BTreeMap<String, ModelProfile>>,
    pub media_vault: Arc<crate::media::MediaVault>,
    pub discovered_instruction_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
    pub background_shells: Arc<crate::tools::BackgroundShellRegistry>,
    pub on_demand_command_runtime: Mutex<Option<Arc<crate::tools::CommandRuntime>>>,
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
    pub owner: Option<Session>,
    pub permissions: Option<Arc<crate::permission::PermissionHub>>,
    pub runtime_model_slot: Option<Arc<crate::assembly::RuntimeModelSlot>>,
    pub handle: Option<SessionHandle>,
    pub writer: Option<Arc<Writer>>,
    pub revision: Option<u64>,
    pub generation: u64,
    pub lifecycle: Lifecycle,
    pub save: SaveStatus,
    pub error: Option<ApplicationError>,
    pub fault: Option<ApplicationError>,
    pub active: Option<WorkRef>,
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
    pub checkpoints: Vec<CheckpointRecord>,
    pub pending_checkpoints: Vec<crate::store::NewCheckpointCommit>,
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
    pub pending_workspace_mcp_prompt: Option<crate::mcp::WorkspaceMcpTrustPrompt>,
    pub workspace_mcp_snapshot: Option<crate::mcp::WorkspaceMcpSnapshot>,
    /// Title and last-activity time of the last stored record.
    pub saved: crate::store::RecordMetadata,
    /// Explicit live title override set by `ManagedSession::rename` (`None` = preserve auto-derive).
    pub desired_title: Option<Option<String>>,
    /// Effective permission mode of the last stored (or reopened-downgraded) record.
    pub saved_effective_mode: Option<crate::policy::PermissionMode>,
    /// Effective compaction settings `(auto_compact, compact_threshold)` of the last stored record.
    pub saved_compaction_settings: Option<(bool, u8)>,
    /// Effective reasoning effort of the last stored record (`None` before initialization).
    pub saved_reasoning_effort: Option<Option<String>>,
    /// Runtime model/profile override of the last stored record (`None` before initialization).
    pub saved_model_override: Option<Option<SessionModelOverride>>,
    /// Non-fatal prelude diagnostics recorded during creation or last submit.
    pub prelude_diagnostics: Vec<crate::prelude::PreludeDiagnostic>,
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
            generation: 0,
        };
        let saved = crate::store::RecordMetadata::unsaved(target.conversation_id.as_str());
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
            model_profiles: Arc::new(model_profiles),
            media_vault: Arc::new(crate::media::MediaVault::new()),
            discovered_instruction_dirs: Arc::new(Mutex::new(BTreeSet::new())),
            background_shells: Arc::new(crate::tools::BackgroundShellRegistry::new()),
            on_demand_command_runtime: Mutex::new(None),
            snapshot_clones,
            state: Mutex::new(State {
                definition: prepared.as_ref().map(|p| p.definition.clone()),
                prepared,
                persistent,
                owner: None,
                permissions: None,
                runtime_model_slot: None,
                handle: None,
                writer: None,
                revision: None,
                generation: 0,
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
                active: None,
                root_work_seq: 0,
                last_root_work: None,
                compacting: false,
                rewinding: false,
                forking: 0,
                pending: None,
                pending_consumed: ConsumedInboxEvents::default(),
                pending_turn_anchor: None,
                checkpoints: Vec::new(),
                pending_checkpoints: Vec::new(),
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
    pub fn version(&self, state: &State) -> MaterialVersion {
        MaterialVersion {
            target: self.target.clone(),
            generation: state.generation,
        }
    }
    pub fn status(&self) -> SessionStatus {
        let state = self.lock();
        SessionStatus {
            target: self.target.clone(),
            lifecycle: state.lifecycle,
            save: state.save.clone(),
            active_work: state.active.clone(),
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
        match &state.save {
            SaveStatus::SaveBlocked { error, .. } => {
                return Err(ApplicationError::SaveBlocked(error.clone()));
            }
            SaveStatus::Saving { .. } | SaveStatus::Dirty { .. } if state.active.is_none() => {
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
        if let Some(work) = &state.active {
            // The application barrier deliberately survives low Finished.
            let handle = state.handle.as_ref().expect("active owner");
            return match handle.observe(work)?.state {
                crate::session::WorkState::Finished(_) => Err(ApplicationError::Saving),
                _ => Err(crate::session::SessionError::Busy { work: work.clone() }.into()),
            };
        }
        Ok(())
    }
}

impl State {
    pub(crate) fn reflect_writer_revision(&mut self, revision: u64) {
        self.revision = Some(revision);
        if let SaveStatus::Saved {
            revision: saved, ..
        } = &mut self.save
        {
            *saved = revision;
        }
    }

    /// Whether live title, permission mode, or compaction settings differ from the last
    /// saved/opened snapshot and still need a commit.
    pub fn has_uncommitted_metadata_or_settings(&self) -> bool {
        if self
            .desired_title
            .as_ref()
            .is_some_and(|desired| desired != &self.saved.title)
        {
            return true;
        }
        if let (Some(permissions), Some(saved_mode)) =
            (&self.permissions, self.saved_effective_mode)
            && permissions.get().0 != saved_mode
        {
            return true;
        }
        if let (Some(runtime), Some(saved_comp)) = (
            self.owner.as_ref().and_then(|owner| owner.compaction()),
            self.saved_compaction_settings,
        ) && runtime.settings() != saved_comp
        {
            return true;
        }
        if let Some(saved_effort) = &self.saved_reasoning_effort
            && &self.current_reasoning_effort() != saved_effort
        {
            return true;
        }
        if let Some(saved_model) = &self.saved_model_override
            && &self.current_model_override() != saved_model
        {
            return true;
        }
        false
    }

    /// Current live runtime model/profile override if set on the runtime slot.
    pub fn current_model_override(&self) -> Option<SessionModelOverride> {
        if let Some(slot) = &self.runtime_model_slot {
            return slot.model_override();
        }
        self.saved_model_override.clone().flatten()
    }

    /// Current effective definition with any active [`SessionModelOverride`] overlaid.
    pub fn effective_definition(&self) -> Option<SessionDefinition> {
        if let Some(slot) = &self.runtime_model_slot {
            return Some(slot.effective_definition());
        }
        self.definition.as_ref().map(|def| {
            def.with_model_override(self.saved_model_override.as_ref().and_then(|o| o.as_ref()))
        })
    }

    /// Current effective `reasoning_effort` (runtime override or effective definition default).
    pub fn current_reasoning_effort(&self) -> Option<String> {
        let runtime = self.owner.as_ref().and_then(|owner| {
            owner
                .reasoning_effort_override()
                .read()
                .expect("reasoning_effort lock")
                .clone()
        });
        runtime.or_else(|| {
            self.effective_definition()
                .and_then(|def| def.reasoning_effort)
        })
    }

    /// Runtime `reasoning_effort` override to store in [`SavedSessionRecord`], omitted
    /// when `None` or identical to the effective definition default.
    pub fn reasoning_effort_record_override(&self) -> Option<String> {
        let runtime = self.owner.as_ref().and_then(|owner| {
            owner
                .reasoning_effort_override()
                .read()
                .expect("reasoning_effort lock")
                .clone()
        })?;
        let def_effort = self
            .effective_definition()
            .and_then(|def| def.reasoning_effort);
        (Some(runtime.as_str()) != def_effort.as_deref()).then_some(runtime)
    }
}
