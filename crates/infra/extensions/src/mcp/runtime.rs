//! Starting, owning and closing the MCP servers of one session.

use super::permissions::McpPermissionTable;
use super::source::McpServerSource;
use super::status::{MAX_MCP_SERVERS, McpServerStatus, McpTransport};
use super::transport::connect_server;
use crate::code_execution::{ReadOnlySubcallProvider, SandboxToolDescriptor, SubcallError};
use causa::kernel::{
    BlockId, CallControl, DynamicToolSource, ToolCallContext, ToolCallPayload, ToolExecutionError,
    ToolResultPayload, ToolResultStatus,
};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tars_kernel::definition::{McpServerConfig, SessionDefinition};

/// Why starting a required MCP server prevented the session from opening.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpStartError {
    /// Configured identifier of the server that failed to start.
    pub server_id: String,
    /// Bounded, redacted reason the server failed to start.
    pub reason: String,
}

impl McpStartError {
    /// Configured identifier of the server that failed to start.
    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    /// Bounded, redacted reason the server failed to start.
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl std::fmt::Display for McpStartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "MCP server '{}' failed to start: {}",
            self.server_id, self.reason
        )
    }
}

impl std::error::Error for McpStartError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotOrigin {
    Definition,
    Client,
    Workspace,
}

enum SlotState {
    Ready(Arc<McpServerSource>),
    Failed(McpServerStatus),
    Disabled(McpServerStatus),
}

struct ServerSlot {
    config: McpServerConfig,
    origin: SlotOrigin,
    budget: Option<super::ClientToolBudget>,
    state: SlotState,
}

impl ServerSlot {
    fn status(&self) -> McpServerStatus {
        match &self.state {
            SlotState::Ready(source) => source.status(),
            SlotState::Failed(status) | SlotState::Disabled(status) => status.clone(),
        }
    }
}

fn transport_of(config: &McpServerConfig) -> McpTransport {
    if config.command.is_some() {
        McpTransport::Stdio
    } else {
        McpTransport::Http
    }
}

fn failed_status(config: &McpServerConfig, reason: String) -> McpServerStatus {
    McpServerStatus {
        id: config.id.clone(),
        transport: transport_of(config),
        enabled: true,
        ready: false,
        reason: Some(reason),
        ready_tools: Vec::new(),
        skipped_tools: Vec::new(),
    }
}

fn disabled_status(config: &McpServerConfig) -> McpServerStatus {
    McpServerStatus {
        id: config.id.clone(),
        transport: transport_of(config),
        enabled: false,
        ready: false,
        reason: Some("disabled in session".to_owned()),
        ready_tools: Vec::new(),
        skipped_tools: Vec::new(),
    }
}

/// All MCP connections of one open session, in definition + workspace order.
pub struct McpRuntime {
    servers: RwLock<Vec<ServerSlot>>,
    lifecycle_lock: tokio::sync::Mutex<()>,
    closed: AtomicBool,
    permission_table: Arc<McpPermissionTable>,
}

impl McpRuntime {
    /// Create an empty runtime ready to accept dynamically trusted workspace servers.
    pub fn empty() -> Self {
        Self {
            servers: RwLock::new(Vec::new()),
            lifecycle_lock: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
            permission_table: Arc::new(McpPermissionTable::new()),
        }
    }

    /// Connect the servers named by a frozen definition.
    ///
    /// A non-required server that fails keeps its status and stays absent;
    /// a required failure closes every connection started so far and returns
    /// an error naming the server and its bounded reason.
    pub async fn start(definition: &SessionDefinition) -> Result<Option<Arc<Self>>, McpStartError> {
        if definition.mcp_servers.is_empty() {
            return Ok(None);
        }
        let permission_table = Arc::new(McpPermissionTable::new());
        let mut servers: Vec<ServerSlot> = Vec::with_capacity(definition.mcp_servers.len());
        for config in &definition.mcp_servers {
            match connect_server(
                config,
                definition.workspace_root.as_deref(),
                &permission_table,
            )
            .await
            {
                Ok(source) => {
                    servers.push(ServerSlot {
                        config: config.clone(),
                        budget: None,
                        origin: SlotOrigin::Definition,
                        state: SlotState::Ready(Arc::new(source)),
                    });
                }
                Err(reason) => {
                    if config.required {
                        let ready_sources = take_ready_sources(&mut servers);
                        shutdown_sources(ready_sources).await;
                        return Err(McpStartError {
                            server_id: config.id.clone(),
                            reason,
                        });
                    }
                    servers.push(ServerSlot {
                        config: config.clone(),
                        budget: None,
                        origin: SlotOrigin::Definition,
                        state: SlotState::Failed(failed_status(config, reason)),
                    });
                }
            }
        }
        Ok(Some(Arc::new(Self {
            servers: RwLock::new(servers),
            lifecycle_lock: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
            permission_table,
        })))
    }

    /// Start a session with separately authorized, in-memory client servers.
    pub async fn start_with_clients(
        definition: &SessionDefinition,
        workspace: &[McpServerConfig],
        clients: &[super::ClientMcp],
    ) -> Result<Arc<Self>, McpStartError> {
        super::ClientMcp::preflight(clients, &definition.mcp_servers, workspace).map_err(
            |reason| McpStartError {
                server_id: "client".into(),
                reason: reason.into(),
            },
        )?;
        let runtime = Self::start(definition)
            .await?
            .unwrap_or_else(|| Arc::new(Self::empty()));
        for client in clients {
            let config = client.policy();
            let source = match super::transport::connect_client(
                client,
                &config,
                definition.workspace_root.as_deref(),
                runtime.permission_table.clone(),
            )
            .await
            {
                Ok(source) => source,
                Err(reason) => {
                    runtime.close().await;
                    return Err(McpStartError {
                        server_id: config.id.clone(),
                        reason,
                    });
                }
            };
            runtime
                .servers
                .write()
                .expect("MCP runtime servers lock")
                .push(ServerSlot {
                    config,
                    budget: client.budget().cloned(),
                    origin: SlotOrigin::Client,
                    state: SlotState::Ready(Arc::new(source)),
                });
        }
        Ok(runtime)
    }

    /// Registered sources of the servers that started, in slot order.
    pub fn sources(&self) -> Vec<Arc<dyn DynamicToolSource>> {
        self.sources_where(|_, _| true)
    }

    pub(super) fn sources_where(
        &self,
        allow: impl Fn(&str, bool) -> bool,
    ) -> Vec<Arc<dyn DynamicToolSource>> {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .filter(|slot| allow(&slot.config.id, slot.origin == SlotOrigin::Workspace))
            .filter_map(|slot| match &slot.state {
                SlotState::Ready(source) => Some(source.clone() as Arc<dyn DynamicToolSource>),
                SlotState::Failed(_) | SlotState::Disabled(_) => None,
            })
            .collect()
    }

    pub(super) fn source_entries_where(
        &self,
        allow: impl Fn(&str, bool) -> bool,
    ) -> Vec<super::scope::ScopedMcpSourceEntry> {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .filter(|slot| allow(&slot.config.id, slot.origin == SlotOrigin::Workspace))
            .filter_map(|slot| match &slot.state {
                SlotState::Ready(source) => Some(super::scope::ScopedMcpSourceEntry {
                    server_id: slot.config.id.clone(),
                    is_workspace: slot.origin == SlotOrigin::Workspace,
                    defer: slot.config.defer,
                    budget: slot.budget.clone(),
                    source: source.clone() as Arc<dyn DynamicToolSource>,
                    tool_definitions: source.cached_tool_definitions(),
                }),
                SlotState::Failed(_) | SlotState::Disabled(_) => None,
            })
            .collect()
    }

    /// Whether at least one enabled, connected MCP server slot is active.
    pub fn has_enabled_servers(&self) -> bool {
        self.has_enabled_servers_where(|_, _| true)
    }

    pub(super) fn has_enabled_servers_where(&self, allow: impl Fn(&str, bool) -> bool) -> bool {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .filter(|slot| allow(&slot.config.id, slot.origin == SlotOrigin::Workspace))
            .any(|slot| matches!(slot.state, SlotState::Ready(_)))
    }

    /// Read-only handle to the shared MCP permission table (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn permission_table(&self) -> Arc<McpPermissionTable> {
        self.permission_table.clone()
    }

    /// Largest per-call deadline among currently enabled, connected servers.
    pub fn max_tool_timeout(&self) -> Option<Duration> {
        self.max_tool_timeout_where(|_, _| true)
    }

    pub(super) fn max_tool_timeout_where(
        &self,
        allow: impl Fn(&str, bool) -> bool,
    ) -> Option<Duration> {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .filter(|slot| allow(&slot.config.id, slot.origin == SlotOrigin::Workspace))
            .filter_map(|slot| match &slot.state {
                SlotState::Ready(_) => Some(Duration::from_secs(slot.config.tool_timeout_sec)),
                SlotState::Failed(_) | SlotState::Disabled(_) => None,
            })
            .max()
    }

    /// Snapshot of every configured server, started, failed, or disabled, in slot order.
    pub fn status(&self) -> Vec<McpServerStatus> {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .map(ServerSlot::status)
            .collect()
    }

    /// Reconnect one configured server in place without mutating the saved definition.
    pub async fn reconnect(
        &self,
        server_id: &str,
        workspace_root: Option<&Path>,
    ) -> Result<McpServerStatus, String> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err("MCP runtime is closing".to_owned());
        }
        self.reconnect_locked(server_id, workspace_root).await
    }

    /// Enable or disable one server slot for the remainder of the open session.
    pub async fn set_enabled(
        &self,
        server_id: &str,
        enabled: bool,
        workspace_root: Option<&Path>,
    ) -> Result<McpServerStatus, String> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err("MCP runtime is closing".to_owned());
        }
        if enabled {
            return self.reconnect_locked(server_id, workspace_root).await;
        }
        let (old_source, status) = {
            let mut guard = self.servers.write().expect("MCP runtime servers lock");
            let Some(slot) = guard.iter_mut().find(|slot| slot.config.id == server_id) else {
                return Err(format!("unknown MCP server '{server_id}'"));
            };
            let status = disabled_status(&slot.config);
            let prev = std::mem::replace(&mut slot.state, SlotState::Disabled(status.clone()));
            let old_source = match prev {
                SlotState::Ready(source) => Some(source),
                SlotState::Failed(_) | SlotState::Disabled(_) => None,
            };
            (old_source, status)
        };
        self.permission_table.remove_server(server_id);
        if let Some(source) = old_source {
            source.shutdown().await;
        }
        Ok(status)
    }

    /// Validate whether `servers` can be merged into this runtime without exceeding `MAX_MCP_SERVERS`.
    pub fn preflight_merge_workspace_servers(
        &self,
        servers: &[McpServerConfig],
    ) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("MCP runtime is closing".to_owned());
        }
        let mut seen = HashSet::new();
        for server in servers {
            if !seen.insert(server.id.as_str()) {
                return Err(format!("duplicate workspace MCP server id '{}'", server.id));
            }
            server
                .validate()
                .map_err(|_| format!("invalid workspace MCP server '{}'", server.id))?;
        }
        let guard = self.servers.read().expect("MCP runtime servers lock");
        if guard
            .iter()
            .any(|slot| slot.origin == SlotOrigin::Client && seen.contains(slot.config.id.as_str()))
        {
            return Err("workspace server conflicts with client MCP server".into());
        }
        let def_ids: HashSet<&str> = guard
            .iter()
            .filter(|slot| slot.origin != SlotOrigin::Workspace)
            .map(|slot| slot.config.id.as_str())
            .collect();
        let accepted_count = servers
            .iter()
            .filter(|server| !def_ids.contains(server.id.as_str()))
            .count();
        let total = def_ids.len() + accepted_count;
        if total > MAX_MCP_SERVERS {
            return Err(format!(
                "cannot merge workspace MCP servers: total servers ({total}) exceeds limit of {MAX_MCP_SERVERS}"
            ));
        }
        Ok(())
    }

    /// Merge newly trusted workspace `.tars/mcp.json` servers without overwriting definition servers.
    pub async fn merge_trusted_workspace_servers(
        &self,
        servers: Vec<McpServerConfig>,
        workspace_root: Option<&Path>,
    ) -> Result<Vec<McpServerStatus>, String> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err("MCP runtime is closing".to_owned());
        }
        self.preflight_merge_workspace_servers(&servers)?;
        let (accepted, old_workspace_sources, old_workspace_ids) = {
            let mut guard = self.servers.write().expect("MCP runtime servers lock");
            let def_ids: HashSet<String> = guard
                .iter()
                .filter(|slot| slot.origin != SlotOrigin::Workspace)
                .map(|slot| slot.config.id.clone())
                .collect();
            let accepted: Vec<McpServerConfig> = servers
                .into_iter()
                .filter(|server| !def_ids.contains(&server.id))
                .collect();
            let mut retained = Vec::with_capacity(guard.len());
            let mut old_sources = Vec::new();
            let mut old_ids = Vec::new();
            for slot in guard.drain(..) {
                if slot.origin == SlotOrigin::Workspace {
                    old_ids.push(slot.config.id.clone());
                    if let SlotState::Ready(source) = slot.state {
                        old_sources.push(source);
                    }
                } else {
                    retained.push(slot);
                }
            }
            *guard = retained;
            (accepted, old_sources, old_ids)
        };
        for id in &old_workspace_ids {
            self.permission_table.remove_server(id);
        }
        shutdown_sources(old_workspace_sources).await;

        let mut new_slots = Vec::with_capacity(accepted.len());
        let mut statuses = Vec::with_capacity(accepted.len());
        for config in accepted {
            let slot = match connect_server(&config, workspace_root, &self.permission_table).await {
                Ok(source) => {
                    let arc_source = Arc::new(source);
                    statuses.push(arc_source.status());
                    ServerSlot {
                        config,
                        budget: None,
                        origin: SlotOrigin::Workspace,
                        state: SlotState::Ready(arc_source),
                    }
                }
                Err(reason) => {
                    let status = failed_status(&config, reason);
                    statuses.push(status.clone());
                    ServerSlot {
                        config,
                        budget: None,
                        origin: SlotOrigin::Workspace,
                        state: SlotState::Failed(status),
                    }
                }
            };
            new_slots.push(slot);
        }
        self.servers
            .write()
            .expect("MCP runtime servers lock")
            .extend(new_slots);
        Ok(statuses)
    }

    async fn reconnect_locked(
        &self,
        server_id: &str,
        workspace_root: Option<&Path>,
    ) -> Result<McpServerStatus, String> {
        let (config, old_source) = {
            let mut guard = self.servers.write().expect("MCP runtime servers lock");
            let Some(slot) = guard.iter_mut().find(|slot| slot.config.id == server_id) else {
                return Err(format!("unknown MCP server '{server_id}'"));
            };
            if slot.origin == SlotOrigin::Client {
                return Err("client servers require a new authorized launch".into());
            }
            let config = slot.config.clone();
            let temp_status = failed_status(&config, "reconnecting".to_owned());
            let prev = std::mem::replace(&mut slot.state, SlotState::Failed(temp_status));
            let old_source = match prev {
                SlotState::Ready(source) => Some(source),
                SlotState::Failed(_) | SlotState::Disabled(_) => None,
            };
            (config, old_source)
        };
        if let Some(source) = old_source {
            source.shutdown().await;
        }
        self.permission_table.remove_server(server_id);

        let (next_state, status) =
            match connect_server(&config, workspace_root, &self.permission_table).await {
                Ok(source) => {
                    let arc_source = Arc::new(source);
                    let status = arc_source.status();
                    (SlotState::Ready(arc_source), status)
                }
                Err(reason) => {
                    self.permission_table.remove_server(server_id);
                    let status = failed_status(&config, reason);
                    (SlotState::Failed(status.clone()), status)
                }
            };

        let mut guard = self.servers.write().expect("MCP runtime servers lock");
        if let Some(slot) = guard.iter_mut().find(|slot| slot.config.id == server_id) {
            slot.state = next_state;
        }
        Ok(status)
    }

    /// Close every connection, waiting for the child processes or HTTP sessions
    /// to end. Repeated calls are no-ops and individual failures are ignored.
    pub async fn close(self: &Arc<Self>) {
        let _lifecycle = self.lifecycle_lock.lock().await;
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let sources = {
            let guard = self.servers.read().expect("MCP runtime servers lock");
            guard
                .iter()
                .filter_map(|slot| match &slot.state {
                    SlotState::Ready(source) => Some(source.clone()),
                    SlotState::Failed(_) | SlotState::Disabled(_) => None,
                })
                .collect::<Vec<_>>()
        };
        shutdown_sources(sources).await;
    }

    async fn refresh_if_stale_where(&self, allow: &impl Fn(&str, bool) -> bool) {
        let sources: Vec<Arc<McpServerSource>> = {
            self.servers
                .read()
                .expect("MCP runtime servers lock")
                .iter()
                .filter(|slot| allow(&slot.config.id, slot.origin == SlotOrigin::Workspace))
                .filter_map(|slot| match &slot.state {
                    SlotState::Ready(source) => Some(source.clone()),
                    SlotState::Failed(_) | SlotState::Disabled(_) => None,
                })
                .collect()
        };
        for source in sources {
            source.refresh_if_stale().await;
        }
    }

    fn server_is_workspace(&self, server_id: &str) -> bool {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .find(|slot| slot.config.id == server_id)
            .is_some_and(|slot| slot.origin == SlotOrigin::Workspace)
    }

    fn ready_source(&self, server_id: &str) -> Option<Arc<McpServerSource>> {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .find_map(|slot| match &slot.state {
                SlotState::Ready(source) if source.id() == server_id => Some(source.clone()),
                _ => None,
            })
    }

    pub(super) async fn list_readonly_tools_where(
        &self,
        allow: impl Fn(&str, bool) -> bool,
    ) -> Vec<SandboxToolDescriptor> {
        self.refresh_if_stale_where(&allow).await;
        self.permission_table
            .readonly_tools()
            .into_iter()
            .filter(|entry| allow(&entry.server_id, self.server_is_workspace(&entry.server_id)))
            .map(|entry| SandboxToolDescriptor {
                name: entry.name,
                description: entry.description,
                parameters: entry.parameters,
                source: "mcp".to_owned(),
            })
            .collect()
    }

    pub(super) async fn describe_readonly_tool_where(
        &self,
        name: &str,
        allow: impl Fn(&str, bool) -> bool,
    ) -> Option<SandboxToolDescriptor> {
        self.refresh_if_stale_where(&allow).await;
        self.permission_table
            .readonly_tool(name)
            .filter(|entry| allow(&entry.server_id, self.server_is_workspace(&entry.server_id)))
            .map(|entry| SandboxToolDescriptor {
                name: entry.name,
                description: entry.description,
                parameters: entry.parameters,
                source: "mcp".to_owned(),
            })
    }

    pub(super) async fn call_readonly_tool_where(
        &self,
        name: &str,
        arguments: serde_json::Value,
        control: &CallControl,
        allow: impl Fn(&str, bool) -> bool,
    ) -> Result<serde_json::Value, SubcallError> {
        self.refresh_if_stale_where(&allow).await;
        if let Err(err) = control.check() {
            return Err(SubcallError::Fatal(err.to_string()));
        }
        // Re-verify live classification in McpPermissionTable right before dispatching.
        let Some(entry) = self
            .permission_table
            .readonly_tool(name)
            .filter(|entry| allow(&entry.server_id, self.server_is_workspace(&entry.server_id)))
        else {
            return Err(SubcallError::Rejected(format!(
                "tool '{name}' is not a read-only tool available inside run_code"
            )));
        };
        let Some(source) = self.ready_source(&entry.server_id) else {
            return Err(SubcallError::Rejected(format!(
                "MCP server '{}' is not available",
                entry.server_id
            )));
        };
        if self.permission_table.readonly_tool(name).is_none() {
            return Err(SubcallError::Rejected(format!(
                "tool '{name}' is no longer read-only inside run_code"
            )));
        }
        let call = ToolCallContext::new(
            BlockId::new(uuid::Uuid::now_v7()),
            ToolCallPayload::new(name, arguments),
        );
        match source.invoke(&call, control, None).await {
            Ok(payload) => map_mcp_payload(payload, control),
            Err(err) => Err(map_mcp_execution_error(name, err, control)),
        }
    }

    #[cfg(test)]
    pub(super) fn is_closed_for_test(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(super) fn insert_test_failed_workspace_slot(&self, id: &str) {
        let config = McpServerConfig {
            id: id.to_owned(),
            command: Some("true".to_owned()),
            args: Vec::new(),
            url: None,
            env: Default::default(),
            headers: Default::default(),
            startup_timeout_sec: 5,
            tool_timeout_sec: 5,
            enabled_tools: None,
            disabled_tools: None,
            approval: tars_kernel::definition::McpApproval::Writes,
            tools: Default::default(),
            required: false,
            defer: None,
        };
        let status = failed_status(&config, "test placeholder".to_owned());
        self.servers
            .write()
            .expect("MCP runtime servers lock")
            .push(ServerSlot {
                config,
                budget: None,
                origin: SlotOrigin::Workspace,
                state: SlotState::Failed(status),
            });
    }
}

#[async_trait::async_trait]
impl ReadOnlySubcallProvider for McpRuntime {
    async fn list_tools(&self) -> Vec<SandboxToolDescriptor> {
        self.list_readonly_tools_where(|_, _| true).await
    }

    async fn describe_tool(&self, name: &str) -> Option<SandboxToolDescriptor> {
        self.describe_readonly_tool_where(name, |_, _| true).await
    }

    async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
        control: &CallControl,
    ) -> Result<serde_json::Value, SubcallError> {
        self.call_readonly_tool_where(name, arguments, control, |_, _| true)
            .await
    }
}

fn extract_mcp_error(content: &serde_json::Value) -> String {
    content
        .get("error")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| content.to_string())
}

fn map_mcp_payload(
    payload: ToolResultPayload,
    control: &CallControl,
) -> Result<serde_json::Value, SubcallError> {
    match payload.status {
        ToolResultStatus::Succeeded => Ok(payload.output.content),
        ToolResultStatus::Cancelled | ToolResultStatus::TimedOut => {
            if let Err(err) = control.check() {
                Err(SubcallError::Fatal(err.to_string()))
            } else {
                Err(SubcallError::Failed(extract_mcp_error(
                    &payload.output.content,
                )))
            }
        }
        ToolResultStatus::Rejected => Err(SubcallError::Rejected(extract_mcp_error(
            &payload.output.content,
        ))),
        ToolResultStatus::Failed | ToolResultStatus::UnknownOutcome => Err(SubcallError::Failed(
            extract_mcp_error(&payload.output.content),
        )),
    }
}

fn map_mcp_execution_error(
    name: &str,
    err: ToolExecutionError,
    control: &CallControl,
) -> SubcallError {
    match err {
        ToolExecutionError::Cancelled | ToolExecutionError::TimedOut => {
            if let Err(ctrl_err) = control.check() {
                SubcallError::Fatal(ctrl_err.to_string())
            } else {
                SubcallError::Failed(err.to_string())
            }
        }
        ToolExecutionError::UnknownTool(msg) => {
            SubcallError::Rejected(format!("tool '{name}' is not available: {msg}"))
        }
        ToolExecutionError::Unavailable(msg) | ToolExecutionError::Protocol(msg) => {
            SubcallError::Failed(msg)
        }
    }
}

fn take_ready_sources(servers: &mut Vec<ServerSlot>) -> Vec<Arc<McpServerSource>> {
    servers
        .drain(..)
        .filter_map(|slot| match slot.state {
            SlotState::Ready(source) => Some(source),
            SlotState::Failed(_) | SlotState::Disabled(_) => None,
        })
        .collect()
}

/// Shut every started server down at once, so one slow server does not
/// stretch the others' waits; each shutdown is bounded on its own.
async fn shutdown_sources(sources: Vec<Arc<McpServerSource>>) {
    let mut shutdowns = tokio::task::JoinSet::new();
    for source in sources {
        shutdowns.spawn(async move { source.shutdown().await });
    }
    while shutdowns.join_next().await.is_some() {}
}

#[cfg(test)]
mod client_tests {
    use super::*;
    use crate::mcp::ClientMcp;

    #[tokio::test]
    async fn workspace_refresh_preserves_client_slots_and_rejects_collisions() {
        let client = ClientMcp::Stdio {
            budget: None,
            id: "editor".to_owned(),
            command: std::env::current_exe().unwrap(),
            args: vec!["private-argument".into()],
            env: [("TOKEN".into(), "private-token".into())].into(),
        };
        assert!(!format!("{client:?}").contains("private"));
        let config = client.policy();
        let one = std::slice::from_ref(&config);
        let clients = std::slice::from_ref(&client);
        assert!(ClientMcp::preflight(clients, one, &[]).is_err());
        assert!(ClientMcp::preflight(clients, &[], one).is_err());
        let runtime = McpRuntime::empty();
        runtime.servers.write().unwrap().push(ServerSlot {
            config: config.clone(),
            budget: None,
            origin: SlotOrigin::Client,
            state: SlotState::Disabled(disabled_status(&config)),
        });
        runtime.insert_test_failed_workspace_slot("old");
        assert!(
            runtime
                .merge_trusted_workspace_servers(vec![config], None)
                .await
                .is_err()
        );
        assert_eq!(runtime.status().len(), 2);
        runtime
            .merge_trusted_workspace_servers(vec![], None)
            .await
            .unwrap();
        let statuses = runtime.status();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].id, "editor");
        assert!(runtime.reconnect("editor", None).await.is_err());
    }
}
