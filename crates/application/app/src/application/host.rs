mod mutations;
mod preferences;
mod queries;

use super::entry::Entry;
use super::managed::ManagedSession;
use super::supervisor;
use super::types::*;
use causa::kernel::ToolBatch;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use tars_execution::session::{ConversationId, WorkRef};
use tars_store_sqlite::SessionStore;
use tokio::sync::Semaphore;

/// Runtime configuration fields updatable in place on an active [`SessionHost`].
#[derive(Clone, Debug, Default)]
pub(super) struct HostRuntimeConfig {
    pub credentials_path: Option<PathBuf>,
    pub user_rules_path: Option<PathBuf>,
    pub model_profiles: BTreeMap<String, tars_catalog::agents::ModelProfile>,
    pub web_search: Option<tars_kernel::definition::WebSearchConfig>,
}

/// Shared lifecycle owner. Dropping a view or waiter never closes a session.
pub struct SessionHost {
    pub(super) inner: Arc<HostInner>,
}
pub(super) struct HostInner {
    pub id: uuid::Uuid,
    pub entries: Mutex<HashMap<ConversationId, Arc<Entry>>>,
    pub store: Option<SessionStore>,
    pub options: HostOptions,
    pub runtime_config: RwLock<HostRuntimeConfig>,
    pub live_web_search: Arc<RwLock<crate::assembly::LiveWebSearchRuntime>>,
    pub io: Arc<Semaphore>,
    pub tool_resources: Arc<tars_tools::ToolResources>,
    /// Process-wide external-tool check, when the entry point resolved one.
    pub external_tools: Option<tars_tools::external_tools::ExternalTools>,
    /// Process-wide sandbox handle shared across sessions, subagents, and user shells.
    pub shared_sandbox: Option<tars_sandbox::LazySandbox>,
    pub snapshot_clones: Arc<std::sync::atomic::AtomicU64>,
    pub external_hosts: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub assemble: Mutex<Option<Arc<TestAssembly>>>,
    /// Test-only model gateway injection for the real assembly path.
    #[cfg(test)]
    pub gateway_override: Mutex<Option<Arc<dyn causa::kernel::ModelGateway>>>,
    /// Test-only per-agent gateway factory for deterministic multi-agent tests.
    #[cfg(test)]
    pub agent_gateway_override: Mutex<Option<Arc<TestAgentGatewayFactory>>>,
    /// Test-only command sandbox probe injection for the real assembly path.
    #[cfg(test)]
    pub command_sandbox:
        Mutex<Option<Result<tars_sandbox::Sandbox, tars_sandbox::SandboxUnavailable>>>,
    /// Test-only millisecond overrides for `(call_timeout, work_timeout)` to exercise timeout boundaries without multi-second sleeps.
    #[cfg(test)]
    pub test_timeouts: Mutex<(Option<std::time::Duration>, Option<std::time::Duration>)>,
}
#[cfg(test)]
pub(super) type TestAgentGatewayFactory = dyn Fn(
        &str,
        &tars_kernel::definition::SessionDefinition,
    ) -> Option<Arc<dyn causa::kernel::ModelGateway>>
    + Send
    + Sync;
#[cfg(test)]
pub(super) type TestAssembly = dyn Fn(
        &tars_kernel::definition::SessionDefinition,
        ConversationId,
        causa::kernel::Context,
    ) -> Result<tars_execution::session::TurnEngine, ApplicationError>
    + Send
    + Sync;

impl HostInner {
    pub(super) fn credentials_path(&self) -> Option<PathBuf> {
        self.runtime_config
            .read()
            .expect("runtime config lock")
            .credentials_path
            .clone()
    }

    pub(super) fn user_rules_path(&self) -> Option<PathBuf> {
        self.runtime_config
            .read()
            .expect("runtime config lock")
            .user_rules_path
            .clone()
    }

    pub(super) fn model_profiles(&self) -> BTreeMap<String, tars_catalog::agents::ModelProfile> {
        self.runtime_config
            .read()
            .expect("runtime config lock")
            .model_profiles
            .clone()
    }

    pub(super) fn web_search(&self) -> Option<tars_kernel::definition::WebSearchConfig> {
        self.runtime_config
            .read()
            .expect("runtime config lock")
            .web_search
            .clone()
    }

    pub(super) fn session_id_header(&self) -> Option<String> {
        self.options.session_id_header.clone()
    }
}

impl SessionHost {
    /// Construct a host with explicit optional local storage and default bounds.
    pub fn new(store_root: Option<PathBuf>) -> Self {
        Self::with_options(store_root, HostOptions::default()).expect("positive defaults")
    }
    /// Attach the process-wide external-tool check used to bind `search_text`.
    ///
    /// Entry points resolve it once from their loaded configuration. A host
    /// without it still creates sessions; search calls are then rejected as
    /// unconfigured instead of failing creation.
    #[must_use]
    pub fn with_external_tools(mut self, tools: tars_tools::external_tools::ExternalTools) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("external tools are attached before the host is cloned")
            .external_tools = Some(tools);
        self
    }
    /// Attach a process-wide [`tars_sandbox::LazySandbox`] handle shared across sessions,
    /// subagents, and on-demand user shells bound by this host.
    #[must_use]
    pub fn with_shared_sandbox(mut self, sandbox: tars_sandbox::LazySandbox) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("shared sandbox is attached before the host is cloned")
            .shared_sandbox = Some(sandbox);
        self
    }

    /// Return the process-wide [`tars_sandbox::LazySandbox`] handle, if one was attached.
    pub fn shared_sandbox(&self) -> Option<&tars_sandbox::LazySandbox> {
        self.inner.shared_sandbox.as_ref()
    }

    /// Attach an optional isolated credentials store file path (`credentials.toml`).
    ///
    /// By default no credentials file is read, keeping tests and unconfigured
    /// hosts isolated from `~/.tars/credentials.toml`.
    #[must_use]
    pub fn with_credentials_path(mut self, path: Option<PathBuf>) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("credentials path is attached before the host is cloned");
        inner.options.credentials_path = path.clone();
        inner
            .runtime_config
            .get_mut()
            .expect("runtime config lock")
            .credentials_path = path;
        self
    }
    /// Attach an optional user-level command permissions file path (`permissions.toml`).
    ///
    /// By default no user-level rules file is read, keeping tests and unconfigured
    /// hosts isolated from `~/.tars/permissions.toml`. Entry points pass
    /// `config.config_dir().map(|dir| dir.join("permissions.toml"))`.
    #[must_use]
    pub fn with_user_rules_path(mut self, path: Option<PathBuf>) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("user rules path is attached before the host is cloned");
        inner.options.user_rules_path = path.clone();
        inner
            .runtime_config
            .get_mut()
            .expect("runtime config lock")
            .user_rules_path = path;
        self
    }
    /// Attach authorized named model profiles selectable by child agents via `spawn_agent`.
    #[must_use]
    pub fn with_model_profiles(
        mut self,
        profiles: BTreeMap<String, tars_catalog::agents::ModelProfile>,
    ) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("model profiles are attached before the host is cloned");
        inner.options.model_profiles = profiles.clone();
        inner
            .runtime_config
            .get_mut()
            .expect("runtime config lock")
            .model_profiles = profiles;
        self
    }
    /// Enable or disable the built-in `ask_user` interactive clarification tool for sessions on this host.
    #[must_use]
    pub fn with_ask_user_enabled(mut self, enabled: bool) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("ask_user_enabled is configured before the host is cloned")
            .options
            .ask_user_enabled = enabled;
        self
    }
    /// Attach validated multi-agent coordinator limits for sessions opened on this host.
    #[must_use]
    pub fn with_coordinator_config(
        mut self,
        coordinator: super::coordinator::CoordinatorSettings,
    ) -> Self {
        coordinator
            .validate()
            .expect("coordinator limits must be within supported bounds");
        Arc::get_mut(&mut self.inner)
            .expect("coordinator config is configured before the host is cloned")
            .options
            .coordinator = coordinator;
        self
    }
    /// Attach validated `[web_search]` client configuration for sessions opened on this host.
    #[must_use]
    pub fn with_web_search_config(
        mut self,
        web_search: Option<tars_kernel::definition::WebSearchConfig>,
    ) -> Self {
        if let Some(cfg) = &web_search {
            cfg.validate()
                .expect("web_search config must pass validation");
        }
        let inner = Arc::get_mut(&mut self.inner)
            .expect("web_search config is configured before the host is cloned");
        inner.options.web_search = web_search.clone();
        inner
            .runtime_config
            .get_mut()
            .expect("runtime config lock")
            .web_search = web_search.clone();
        inner
            .live_web_search
            .write()
            .expect("live web_search lock")
            .web_search = web_search;
        self
    }
    /// Read the active host-level `[web_search]` backend configuration.
    pub fn web_search_config(&self) -> Option<tars_kernel::definition::WebSearchConfig> {
        self.inner.web_search()
    }
    /// Attach an optional HTTP header name used to send the active session/agent id on model requests.
    ///
    /// Empty or whitespace-only values are normalized to `None` (header omitted).
    #[must_use]
    pub fn with_session_id_header(mut self, header: Option<String>) -> Self {
        let normalized = header
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        Arc::get_mut(&mut self.inner)
            .expect("session_id_header is configured before the host is cloned")
            .options
            .session_id_header = normalized;
        self
    }
    /// Read the configured session id HTTP header name, if any.
    pub fn session_id_header(&self) -> Option<&str> {
        self.inner.options.session_id_header.as_deref()
    }
    /// Validate and update the host-level `[web_search]` backend configuration
    /// in place so open sessions pick up changes immediately on their next turn.
    pub fn update_web_search_config(
        &self,
        web_search: Option<tars_kernel::definition::WebSearchConfig>,
    ) -> Result<(), ApplicationError> {
        if let Some(cfg) = &web_search {
            cfg.validate()?;
        }
        {
            let mut config = self
                .inner
                .runtime_config
                .write()
                .expect("runtime config lock");
            config.web_search = web_search.clone();
        }
        self.inner
            .live_web_search
            .write()
            .expect("live web_search lock")
            .web_search = web_search;
        Ok(())
    }
    /// Update the runtime credentials path, user rules path, and child-agent
    /// model profiles in place without replacing the host's open session table.
    pub fn update_runtime_config(
        &self,
        credentials_path: Option<PathBuf>,
        user_rules_path: Option<PathBuf>,
        model_profiles: BTreeMap<String, tars_catalog::agents::ModelProfile>,
    ) {
        {
            let mut config = self
                .inner
                .runtime_config
                .write()
                .expect("runtime config lock");
            config.credentials_path = credentials_path.clone();
            config.user_rules_path = user_rules_path;
            config.model_profiles = model_profiles.clone();
        }
        let mut live = self
            .inner
            .live_web_search
            .write()
            .expect("live web_search lock");
        live.credentials_path = credentials_path;
        live.model_profiles = model_profiles;
    }
    /// Construct with validated count limits; no directory or credential is read yet.
    pub fn with_options(
        store_root: Option<PathBuf>,
        options: HostOptions,
    ) -> Result<Self, ApplicationError> {
        if options.max_active_sessions == 0
            || options.max_storage_operations == 0
            || options.max_storage_operations > Semaphore::MAX_PERMITS
        {
            return Err(ApplicationError::InvalidOptions);
        }
        options
            .coordinator
            .validate()
            .map_err(|_| ApplicationError::InvalidOptions)?;
        let runtime_config = HostRuntimeConfig {
            credentials_path: options.credentials_path.clone(),
            user_rules_path: options.user_rules_path.clone(),
            model_profiles: options.model_profiles.clone(),
            web_search: options.web_search.clone(),
        };
        let live_web_search = Arc::new(RwLock::new(crate::assembly::LiveWebSearchRuntime {
            web_search: runtime_config.web_search.clone(),
            model_profiles: runtime_config.model_profiles.clone(),
            credentials_path: runtime_config.credentials_path.clone(),
        }));
        Ok(Self {
            inner: Arc::new(HostInner {
                id: uuid::Uuid::now_v7(),
                entries: Mutex::new(HashMap::new()),
                store: store_root.map(SessionStore::new),
                io: Arc::new(Semaphore::new(options.max_storage_operations)),
                tool_resources: tars_tools::ToolResources::new(16),
                external_tools: None,
                shared_sandbox: None,
                options,
                runtime_config: RwLock::new(runtime_config),
                live_web_search,
                external_hosts: std::sync::atomic::AtomicUsize::new(1),
                snapshot_clones: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                #[cfg(test)]
                assemble: Mutex::new(None),
                #[cfg(test)]
                gateway_override: Mutex::new(None),
                #[cfg(test)]
                agent_gateway_override: Mutex::new(None),
                #[cfg(test)]
                command_sandbox: Mutex::new(None),
                #[cfg(test)]
                test_timeouts: Mutex::new((None, None)),
            }),
        })
    }
    /// Register or join a fixed creation operation, then await initial confirmation.
    /// Cancellation after registration only abandons this caller's wait.
    pub async fn create(
        &self,
        prepared: PreparedCreate,
    ) -> Result<ManagedSession, ApplicationError> {
        prepared.definition.validate()?;
        if prepared.persistent && self.inner.store.is_none() {
            return Err(ApplicationError::StoreUnavailable);
        }
        let entry = self.register(prepared.conversation_id.clone(), Some(prepared), None)?;
        self.wait_ready(entry).await
    }
    /// Route the real assembly path through a scripted gateway during tests.
    #[cfg(test)]
    pub(crate) fn set_test_gateway(&self, gateway: Option<Arc<dyn causa::kernel::ModelGateway>>) {
        *self.inner.gateway_override.lock().expect("test gateway") = gateway;
    }

    /// Route per-agent assembly through a custom gateway factory during tests.
    #[cfg(test)]
    pub(crate) fn set_test_agent_gateway(&self, factory: Option<Arc<TestAgentGatewayFactory>>) {
        *self
            .inner
            .agent_gateway_override
            .lock()
            .expect("test agent gateway") = factory;
    }

    /// Override session assembly during tests to construct a fixture without permissions.
    #[cfg(test)]
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub(crate) fn set_test_assemble(&self, assemble: Option<Arc<TestAssembly>>) {
        *self.inner.assemble.lock().expect("test fixture") = assemble;
    }

    /// Bind the real assembly path's command runtime with an injected probe
    /// result instead of probing the platform backend during tests.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_test_command_sandbox(
        &self,
        sandbox: Option<Result<tars_sandbox::Sandbox, tars_sandbox::SandboxUnavailable>>,
    ) {
        *self
            .inner
            .command_sandbox
            .lock()
            .expect("test command sandbox") = sandbox;
    }

    /// Override `(call_timeout, work_timeout)` with sub-second durations during tests.
    #[cfg(test)]
    pub(crate) fn set_test_timeouts(
        &self,
        call_timeout: Option<std::time::Duration>,
        work_timeout: Option<std::time::Duration>,
    ) {
        *self.inner.test_timeouts.lock().expect("test timeouts") = (call_timeout, work_timeout);
    }

    /// Join an existing opening or load a saved record without replaying old work.
    pub async fn open(&self, id: ConversationId) -> Result<ManagedSession, ApplicationError> {
        let entry = self.register(id, None, None)?;
        self.wait_ready(entry).await
    }
    /// Open a saved session exclusively. Check its workspace under the writer
    /// lock before recovery or starting any workspace or client programs.
    pub async fn open_in_workspace(
        &self,
        id: ConversationId,
        root: PathBuf,
        clients: Vec<tars_extensions::mcp::ClientMcp>,
    ) -> Result<ManagedSession, ApplicationError> {
        let entry = self.register(id, None, Some(WorkspaceOpen { root, clients }))?;
        self.wait_ready(entry).await
    }

    fn register(
        &self,
        id: ConversationId,
        prepared: Option<PreparedCreate>,
        workspace: Option<WorkspaceOpen>,
    ) -> Result<Arc<Entry>, ApplicationError> {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| tars_execution::session::SessionError::RuntimeUnavailable)?;
        let mut entries = self
            .inner
            .entries
            .lock()
            .expect("directory has no callbacks");
        if let Some(entry) = entries.get(&id) {
            if workspace.is_some() {
                return Err(ApplicationError::SessionLocked(id.as_str().to_owned()));
            }
            if let Some(candidate) = prepared {
                let mut state = entry.lock();
                let matching = state.prepared.as_ref().is_some_and(|original| {
                    original.commit_id == candidate.commit_id
                        && original.client_mcp == candidate.client_mcp
                        && original.definition == candidate.definition
                        && original.persistent == candidate.persistent
                        && original.context.blocks() == candidate.context.blocks()
                });
                if !matching {
                    return Err(ApplicationError::CreationConflict);
                }
                if state.lifecycle == Lifecycle::InitializationBlocked && !state.save_requested {
                    state.save_requested = true;
                    state.error = None;
                    state.lifecycle = Lifecycle::Opening;
                    entry.notify();
                }
            }
            return Ok(entry.clone());
        }
        if prepared.is_none() && self.inner.store.is_none() {
            return Err(ApplicationError::StoreUnavailable);
        }
        if entries.len() >= self.inner.options.max_active_sessions {
            return Err(ApplicationError::Capacity {
                capacity: self.inner.options.max_active_sessions,
            });
        }
        let target = SessionTarget {
            host: self.inner.id,
            generation: uuid::Uuid::now_v7(),
            conversation_id: id.clone(),
        };
        let entry = Arc::new(Entry::new(
            target,
            prepared,
            self.inner.snapshot_clones.clone(),
            self.inner.store.clone(),
            self.inner.io.clone(),
            self.inner.model_profiles(),
        ));
        // Registration and supervision are synchronous; no caller-owned await gap.
        entries.insert(id, entry.clone());
        let host = self.inner.clone();
        let task_entry = entry.clone();
        runtime.spawn(async move {
            supervisor::supervise(host, task_entry, workspace).await;
        });
        Ok(entry)
    }
    async fn wait_ready(&self, entry: Arc<Entry>) -> Result<ManagedSession, ApplicationError> {
        loop {
            let changed = entry.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let state = entry.lock();
                match state.lifecycle {
                    Lifecycle::Open => {
                        return Ok(ManagedSession {
                            entry: entry.clone(),
                        });
                    }
                    Lifecycle::Closing => return Err(ApplicationError::Closing),
                    Lifecycle::Closed => return Err(ApplicationError::Closed),
                    Lifecycle::InitializationBlocked | Lifecycle::Faulted | Lifecycle::Failed => {
                        return Err(state.error.clone().unwrap_or_else(|| {
                            ApplicationError::Faulted("opening failed".into())
                        }));
                    }
                    Lifecycle::Opening => {}
                }
            }
            changed.await;
        }
    }

    /// Locate an opening or active instance without returning mutable access.
    pub fn lookup(&self, id: &ConversationId) -> Option<SessionStatus> {
        self.inner
            .entries
            .lock()
            .expect("directory has no callbacks")
            .get(id)
            .map(|entry| entry.status())
    }
    /// Claim the original owned uncommitted batch atomically, once per retained work.
    /// The caller is responsible for deciding who is authorized to invoke this method.
    pub fn take_uncommitted_tool_batch(
        &self,
        target: &SessionTarget,
        work: &WorkRef,
    ) -> Result<Option<ToolBatch>, ApplicationError> {
        let entries = self
            .inner
            .entries
            .lock()
            .expect("directory has no callbacks");
        let entry = self.inner.resolve(&entries, target)?;
        let state = entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::InstanceGone);
        }
        entry
            .with_root_unit_mut(|unit| {
                unit.engine
                    .as_mut()
                    .ok_or(ApplicationError::Saving)?
                    .take_uncommitted_tool_batch(work)
                    .map_err(ApplicationError::from)
            })
            .ok_or(ApplicationError::Saving)?
    }
    /// Stop new admission and supervise cancellation, persistence and lock release.
    /// A dropped wait does not abandon the close. Same-policy concurrent calls join.
    pub async fn close(
        &self,
        target: &SessionTarget,
        policy: ClosePolicy,
    ) -> Result<CloseOutcome, ApplicationError> {
        let entry = {
            let entries = self
                .inner
                .entries
                .lock()
                .expect("directory has no callbacks");
            let entry = self.inner.resolve(&entries, target)?.clone();
            {
                let mut state = entry.lock();
                if state.lifecycle == Lifecycle::Closed {
                    return Ok(state.close_outcome.clone().unwrap_or_else(|| CloseOutcome {
                        policy,
                        save: state.save.clone(),
                        pending_commit: None,
                        discarded_unconfirmed: !matches!(
                            state.save,
                            SaveStatus::Saved { .. } | SaveStatus::NotTracked
                        ),
                    }));
                }
                if state.lifecycle == Lifecycle::Failed {
                    return Err(state
                        .error
                        .clone()
                        .unwrap_or(ApplicationError::InstanceGone));
                }
                if state.closing.is_some_and(|current| current != policy) && state.close_in_flight {
                    return Err(ApplicationError::ClosePolicyConflict);
                }
                state.closing = Some(policy);
                state.close_in_flight = true;
                state.lifecycle = Lifecycle::Closing;
                state.error = None;
                if let Some(handle) = entry.root_handle() {
                    handle.begin_shutdown();
                }
                if policy == ClosePolicy::Save && !state.persistence_queue.is_empty() {
                    state.save_requested = true;
                }
                entry.notify();
            }
            if let Some(coord) = entry.coordinator.get() {
                coord.begin_session_shutdown();
            }
            entry
        };
        loop {
            let changed = entry.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let state = entry.lock();
                if state.lifecycle == Lifecycle::Closed {
                    return Ok(state.close_outcome.clone().unwrap_or_else(|| CloseOutcome {
                        policy,
                        save: state.save.clone(),
                        pending_commit: None,
                        discarded_unconfirmed: !matches!(
                            state.save,
                            SaveStatus::Saved { .. } | SaveStatus::NotTracked
                        ),
                    }));
                }
                if !state.close_in_flight
                    && let Some(error) = &state.error
                {
                    return Err(error.clone());
                }
            }
            changed.await;
        }
    }
}

impl HostInner {
    pub fn resolve<'a>(
        &self,
        entries: &'a HashMap<ConversationId, Arc<Entry>>,
        target: &SessionTarget,
    ) -> Result<&'a Arc<Entry>, ApplicationError> {
        if target.host != self.id {
            return Err(ApplicationError::StaleInstance);
        }
        let entry = entries
            .get(&target.conversation_id)
            .ok_or(ApplicationError::InstanceGone)?;
        if entry.target != *target {
            return Err(ApplicationError::StaleInstance);
        }
        Ok(entry)
    }
}

impl Clone for SessionHost {
    fn clone(&self) -> Self {
        self.inner
            .external_hosts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            inner: self.inner.clone(),
        }
    }
}
impl Drop for SessionHost {
    fn drop(&mut self) {
        if self
            .inner
            .external_hosts
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
            != 1
        {
            return;
        }
        // Application-owner disposal requests supervised cleanup; unlike view
        // disposal, no external authority remains to explicitly close these slots.
        let entries = self
            .inner
            .entries
            .lock()
            .expect("directory has no callbacks");
        for entry in entries.values() {
            let mut state = entry.lock();
            if matches!(state.lifecycle, Lifecycle::Closed | Lifecycle::Failed) {
                continue;
            }
            state.closing = Some(ClosePolicy::DiscardLocal);
            state.close_in_flight = true;
            state.lifecycle = Lifecycle::Closing;
            if let Some(handle) = entry.root_handle() {
                handle.begin_shutdown();
            }
            entry.notify();
            drop(state);
            if let Some(coord) = entry.coordinator.get() {
                coord.begin_session_shutdown();
            }
        }
    }
}

pub(super) fn map_workflow_store_error(err: tars_store_sqlite::StoreError) -> ApplicationError {
    match err {
        tars_store_sqlite::StoreError::NotFound(_) => ApplicationError::NotFound,
        tars_store_sqlite::StoreError::Occupied(id) => ApplicationError::SessionLocked(id),
        tars_store_sqlite::StoreError::InvalidTitle(msg) => ApplicationError::InvalidTitle(msg),
        other => ApplicationError::Store(Arc::new(other)),
    }
}

pub(super) struct WorkspaceOpen {
    pub root: PathBuf,
    pub clients: Vec<tars_extensions::mcp::ClientMcp>,
}
