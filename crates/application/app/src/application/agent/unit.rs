//! Homogeneous in-memory execution unit (`AgentUnit`) for any agent in a session.

use super::types::{AgentDescriptor, AgentSnapshot};
use crate::assembly::{AssembledAgentResources, AssembledSession, RuntimeModelSlot};
use causa::kernel::Context;
use std::path::Path;
use std::sync::Arc;
use tars_context::compact::HistoryRecordEntry;
use tars_context::ports::ArtifactArchiveReader;
use tars_execution::events::{DEFAULT_NOTIFICATION_INLINE_MAX_BYTES, InboxDrainHandle, InboxEvent};
use tars_execution::session::{SessionError, SessionHandle, TurnEngine, WorkRef};
use tars_execution::usage::SessionUsage;
use tars_governance::{ApprovalOrigin, PermissionHub};
use tars_store_sqlite::history::HistoryStore;

/// Heavy runtime handles reclaimed from an [`AgentUnit`] outside locks.
pub(crate) struct ReleasedAgentRuntime {
    pub(crate) _handle: Option<SessionHandle>,
    pub(crate) _engine: Option<TurnEngine>,
    pub(crate) _resources: Option<AssembledAgentResources>,
    pub(crate) _permissions: Option<Arc<PermissionHub>>,
    pub(crate) _runtime_model_slot: Option<Arc<RuntimeModelSlot>>,
}

/// Homogeneous runtime state for any agent (entry or child) managed by `SessionCoordinator`.
pub(crate) struct AgentUnit {
    pub(crate) descriptor: AgentDescriptor,
    pub(crate) depth: u32,
    pub(crate) material_revision: u64,
    pub(crate) generation: u64,
    /// Idle authoritative Context snapshot when `engine` is `None` (unopened/reclaimed child).
    pub(crate) context: Context,
    pub(crate) history: Vec<HistoryRecordEntry>,
    pub(crate) usage: SessionUsage,
    pub(crate) engine: Option<TurnEngine>,
    pub(crate) resources: Option<AssembledAgentResources>,
    pub(crate) handle: Option<SessionHandle>,
    pub(crate) permissions: Option<Arc<PermissionHub>>,
    pub(crate) runtime_model_slot: Option<Arc<RuntimeModelSlot>>,
    pub(crate) mcp_scope: tars_extensions::mcp::McpServerScope,
    pub(crate) assembly_error: Option<String>,
    pub(crate) inbox: Arc<InboxDrainHandle>,
    pub(crate) active_operation_id: Option<String>,
    pub(crate) active_op_slot: Arc<std::sync::Mutex<Option<String>>>,
    pub(crate) active_work: Option<WorkRef>,
    pub(crate) saving: bool,
    pub(crate) compacting: bool,
    pub(crate) auto_wakeups_in_cycle: usize,
    pub(crate) confirmed_work_count: usize,
    /// Generation verified outside locks to require repair (prevents repeated wakeup spins).
    pub(crate) wakeup_repair_blocked_gen: Option<u64>,
    /// Authoritative mirror of pending `agent_events` targeting this agent.
    pub(crate) pending_events: Vec<InboxEvent>,
    pub(crate) history_store: Option<Arc<dyn ArtifactArchiveReader>>,
    pub(crate) media_vault: Arc<tars_context::media::MediaVault>,
}

impl AgentUnit {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        session_id: &str,
        descriptor: AgentDescriptor,
        depth: u32,
        material_revision: u64,
        context: Context,
        history: Vec<HistoryRecordEntry>,
        usage: SessionUsage,
        pending_events: Vec<InboxEvent>,
        confirmed_work_count: usize,
        store_root: Option<&Path>,
    ) -> Self {
        let inbox = Arc::new(InboxDrainHandle::with_initial(
            pending_events.clone(),
            DEFAULT_NOTIFICATION_INLINE_MAX_BYTES,
        ));
        let history_store: Option<Arc<dyn ArtifactArchiveReader>> = store_root.map(|root| {
            Arc::new(HistoryStore::new_strict_for_agent(
                root,
                session_id,
                &descriptor.agent_id,
                history.clone(),
            )) as Arc<dyn ArtifactArchiveReader>
        });
        let media_vault = Arc::new(tars_context::media::MediaVault::new());
        if let Some(store) = &history_store {
            media_vault.bind_history_store(store.clone());
        }
        let mcp_scope = tars_extensions::mcp::McpServerScope::allow_list(
            descriptor
                .definition
                .mcp_servers
                .iter()
                .map(|s| s.id.clone()),
        );
        Self {
            descriptor,
            depth,
            material_revision,
            generation: 0,
            context,
            history,
            usage,
            engine: None,
            resources: None,
            handle: None,
            permissions: None,
            runtime_model_slot: None,
            mcp_scope,
            assembly_error: None,
            inbox,
            active_operation_id: None,
            active_op_slot: Arc::new(std::sync::Mutex::new(None)),
            active_work: None,
            saving: false,
            compacting: false,
            auto_wakeups_in_cycle: 0,
            confirmed_work_count,
            wakeup_repair_blocked_gen: None,
            pending_events,
            history_store,
            media_vault,
        }
    }

    /// Attach a fully assembled runtime (`TurnEngine` + subsystem handles + permissions + model slot).
    pub(crate) fn attach_assembled(&mut self, assembled: AssembledSession) {
        if let Some(hs) = assembled
            .resources
            .compaction()
            .and_then(|c| c.artifact_reader())
        {
            self.media_vault.bind_history_store(hs.clone());
            self.history_store = Some(hs);
        }
        self.handle = Some(assembled.engine.handle());
        self.engine = Some(assembled.engine);
        self.resources = Some(assembled.resources);
        self.permissions = Some(assembled.permissions);
        self.runtime_model_slot = Some(assembled.runtime_model_slot);
        self.assembly_error = None;
    }

    /// Attach a bare `TurnEngine` injected by a test fixture.
    #[cfg(test)]
    pub(crate) fn attach_engine_only(&mut self, engine: TurnEngine) {
        self.handle = Some(engine.handle());
        self.engine = Some(engine);
        self.resources = None;
        self.permissions = None;
        self.runtime_model_slot = None;
        self.assembly_error = None;
    }

    /// Reclaim all heavy runtime handles (used for `SingleWork` child completion and shutdown).
    pub(crate) fn release_runtime(&mut self) -> ReleasedAgentRuntime {
        if let Some(hs) = self
            .resources
            .as_ref()
            .and_then(|r| r.compaction())
            .and_then(|c| c.artifact_reader())
        {
            self.history_store = Some(hs);
        }
        ReleasedAgentRuntime {
            _handle: self.handle.take(),
            _engine: self.engine.take(),
            _resources: self.resources.take(),
            _permissions: self.permissions.take(),
            _runtime_model_slot: self.runtime_model_slot.take(),
        }
    }

    /// Drop entry runtime resources on session close while keeping `handle` for post-close queries.
    pub(crate) fn release_on_close(&mut self) {
        self.engine = None;
        self.resources = None;
        self.permissions = None;
        self.runtime_model_slot = None;
    }

    /// Read idle Context without mutating it, delegating to `TurnEngine` when assembled.
    pub(crate) fn inspect_context<R>(
        &self,
        f: impl FnOnce(&Context) -> R,
    ) -> Result<R, SessionError> {
        match &self.engine {
            Some(engine) => engine.inspect_context(f),
            None => Ok(f(&self.context)),
        }
    }

    /// Access or mutate idle Context, delegating to `TurnEngine` when assembled.
    pub(crate) fn with_context<R>(
        &mut self,
        f: impl FnOnce(&mut Context) -> R,
    ) -> Result<R, SessionError> {
        match &mut self.engine {
            Some(engine) => engine.with_context(f),
            None => Ok(f(&mut self.context)),
        }
    }

    /// Live rewrite record index from `CompactionRuntime` when assembled, else stored `history`.
    pub(crate) fn history_entries(&self) -> Vec<HistoryRecordEntry> {
        self.resources
            .as_ref()
            .and_then(|res| res.compaction())
            .map(|runtime| runtime.entries())
            .unwrap_or_else(|| self.history.clone())
    }

    /// Cumulative model usage from live `TurnEngine` when assembled, else stored `usage`.
    pub(crate) fn session_usage(&self) -> SessionUsage {
        self.engine
            .as_ref()
            .map(|engine| engine.session_usage())
            .unwrap_or(self.usage)
    }

    /// Effective read-only artifact archive handle (`CompactionRuntime` reader when assembled, else `history_store`).
    pub(crate) fn effective_history_store(&self) -> Option<Arc<dyn ArtifactArchiveReader>> {
        self.resources
            .as_ref()
            .and_then(|r| r.compaction())
            .and_then(|c| c.artifact_reader())
            .or_else(|| self.history_store.clone())
    }

    /// Whether this agent is currently idle and eligible for reactive wakeup evaluation.
    pub(crate) fn is_idle_for_wakeup(&self) -> bool {
        self.active_operation_id.is_none()
            && self.active_work.is_none()
            && !self.saving
            && !self.compacting
    }

    /// Produce a public read-only [`AgentSnapshot`] of this agent's current state.
    pub(crate) fn snapshot(&self) -> AgentSnapshot {
        AgentSnapshot {
            agent_id: self.descriptor.agent_id.clone(),
            name: self.descriptor.name.clone(),
            preset_name: self.descriptor.preset_name.clone(),
            interaction: self.descriptor.interaction,
            material_revision: self.material_revision,
            generation: self.generation,
            active_operation_id: self.active_operation_id.clone(),
            pending_inbox_count: self.pending_events.len(),
            executable: self.assembly_error.is_none(),
            assembly_error: self.assembly_error.clone(),
            usage: self.session_usage(),
        }
    }

    /// Prepare an in-memory admission repair check without performing any storage I/O.
    ///
    /// Returns `Err(())` if the unit's Context cannot currently be inspected (e.g. busy/faulted).
    pub(crate) fn prepare_admission_check(
        &self,
    ) -> Result<super::super::repair::PendingAdmissionCheck, ()> {
        let history = self.history_entries();
        let artifacts = self.effective_history_store();
        let media_vault = &self.media_vault;
        self.inspect_context(|ctx| {
            super::super::repair::PendingAdmissionCheck::prepare(
                ctx,
                &history,
                artifacts,
                Some(media_vault),
            )
        })
        .map_err(|_| ())
    }

    /// Pure in-memory check used while holding `Entry`/`Coordinator` locks:
    /// returns `true` if `Context` has an immediate structural/vault issue or if
    /// `self.generation` was already marked blocked by an unlocked spilled-artifact check.
    pub(crate) fn has_known_repair_blocker(&self) -> bool {
        if self.wakeup_repair_blocked_gen == Some(self.generation) {
            return true;
        }
        match self.prepare_admission_check() {
            Ok(check) => check.has_immediate_failure(),
            Err(()) => true,
        }
    }

    /// Update the live approval origin on the assembled resources when starting an operation.
    pub(crate) fn set_approval_origin(&self, operation_id: &str) {
        if let Some(resources) = &self.resources {
            resources.set_approval_origin(ApprovalOrigin::new(
                &self.descriptor.agent_id,
                &self.descriptor.name,
                operation_id,
            ));
        }
    }
}
