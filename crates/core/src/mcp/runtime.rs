//! Starting, owning and closing the MCP servers of one session.

use super::permissions::McpPermissionTable;
use super::source::McpServerSource;
use super::status::{McpServerStatus, McpTransport, bounded_reason};
use super::stderr::StderrCapture;
use crate::definition::{
    McpServerConfig, SessionDefinition, expand_template_recording, redact_substitutions,
    valid_http_endpoint,
};
use crate::tools::code_execution::{ReadOnlySubcallProvider, SandboxToolDescriptor, SubcallError};
use causa::extension::McpToolSource;
use causa::kernel::{
    BlockId, CallControl, DynamicToolSource, ToolCallContext, ToolCallPayload, ToolExecutionError,
    ToolResultPayload, ToolResultStatus,
};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// Maximum number of MCP servers allowed in one session (definition + workspace combined).
pub(crate) const MAX_MCP_SERVERS: usize = 8;

/// Bounded wait for the stderr reader to reach end of file after a failure.
const STDERR_WAIT: Duration = Duration::from_secs(1);

/// Why starting a required MCP server prevented the session from opening.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpStartError {
    pub(crate) server_id: String,
    pub(crate) reason: String,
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
pub(crate) struct McpRuntime {
    servers: RwLock<Vec<ServerSlot>>,
    lifecycle_lock: tokio::sync::Mutex<()>,
    closed: AtomicBool,
    permission_table: Arc<McpPermissionTable>,
}

impl McpRuntime {
    /// Create an empty runtime ready to accept dynamically trusted workspace servers.
    pub(crate) fn empty() -> Self {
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
    pub(crate) async fn start(
        definition: &SessionDefinition,
    ) -> Result<Option<Arc<Self>>, McpStartError> {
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

    /// Registered sources of the servers that started, in slot order.
    pub(crate) fn sources(&self) -> Vec<Arc<dyn DynamicToolSource>> {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .filter_map(|slot| match &slot.state {
                SlotState::Ready(source) => Some(source.clone() as Arc<dyn DynamicToolSource>),
                SlotState::Failed(_) | SlotState::Disabled(_) => None,
            })
            .collect()
    }

    /// Whether at least one enabled, connected MCP server slot is active.
    pub(crate) fn has_enabled_servers(&self) -> bool {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .any(|slot| matches!(slot.state, SlotState::Ready(_)))
    }

    /// Read-only handle to the shared MCP permission table.
    #[cfg(test)]
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub(crate) fn permission_table(&self) -> Arc<McpPermissionTable> {
        self.permission_table.clone()
    }

    /// Largest per-call deadline among currently enabled, connected servers.
    pub(crate) fn max_tool_timeout(&self) -> Option<Duration> {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .filter_map(|slot| match &slot.state {
                SlotState::Ready(_) => Some(Duration::from_secs(slot.config.tool_timeout_sec)),
                SlotState::Failed(_) | SlotState::Disabled(_) => None,
            })
            .max()
    }

    /// Snapshot of every configured server, started, failed, or disabled, in slot order.
    pub(crate) fn status(&self) -> Vec<McpServerStatus> {
        self.servers
            .read()
            .expect("MCP runtime servers lock")
            .iter()
            .map(ServerSlot::status)
            .collect()
    }

    /// Reconnect one configured server in place without mutating the saved definition.
    pub(crate) async fn reconnect(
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
    pub(crate) async fn set_enabled(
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
    pub(crate) fn preflight_merge_workspace_servers(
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
        let def_ids: HashSet<&str> = guard
            .iter()
            .filter(|slot| slot.origin == SlotOrigin::Definition)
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
    pub(crate) async fn merge_trusted_workspace_servers(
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
                .filter(|slot| slot.origin == SlotOrigin::Definition)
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
                        origin: SlotOrigin::Workspace,
                        state: SlotState::Ready(arc_source),
                    }
                }
                Err(reason) => {
                    let status = failed_status(&config, reason);
                    statuses.push(status.clone());
                    ServerSlot {
                        config,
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
    pub(crate) async fn close(self: &Arc<Self>) {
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

    async fn refresh_if_stale(&self) {
        let sources: Vec<Arc<McpServerSource>> = {
            self.servers
                .read()
                .expect("MCP runtime servers lock")
                .iter()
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
}

/// Test a single MCP server configuration with an isolated one-shot connection,
/// discovering its tools and cleanly shutting down before returning.
pub async fn test_mcp_server_connection(
    config: &McpServerConfig,
    workspace_root: Option<&Path>,
) -> Result<McpServerStatus, String> {
    config
        .validate()
        .map_err(|_| "invalid MCP server configuration".to_owned())?;
    let permission_table = Arc::new(McpPermissionTable::new());
    let source = connect_server(config, workspace_root, &permission_table).await?;
    let status = source.status();
    source.shutdown().await;
    Ok(status)
}

#[async_trait::async_trait]
impl ReadOnlySubcallProvider for McpRuntime {
    async fn list_tools(&self) -> Vec<SandboxToolDescriptor> {
        self.refresh_if_stale().await;
        self.permission_table
            .readonly_tools()
            .into_iter()
            .map(|entry| SandboxToolDescriptor {
                name: entry.name,
                description: entry.description,
                parameters: entry.parameters,
                source: "mcp".to_owned(),
            })
            .collect()
    }

    async fn describe_tool(&self, name: &str) -> Option<SandboxToolDescriptor> {
        self.refresh_if_stale().await;
        self.permission_table
            .readonly_tool(name)
            .map(|entry| SandboxToolDescriptor {
                name: entry.name,
                description: entry.description,
                parameters: entry.parameters,
                source: "mcp".to_owned(),
            })
    }

    async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
        control: &CallControl,
    ) -> Result<serde_json::Value, SubcallError> {
        self.refresh_if_stale().await;
        if let Err(err) = control.check() {
            return Err(SubcallError::Fatal(err.to_string()));
        }
        // Re-verify live classification in McpPermissionTable right before dispatching.
        let Some(entry) = self.permission_table.readonly_tool(name) else {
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

async fn connect_server(
    config: &McpServerConfig,
    workspace_root: Option<&Path>,
    permission_table: &Arc<McpPermissionTable>,
) -> Result<McpServerSource, String> {
    let startup = Duration::from_secs(config.startup_timeout_sec);
    let mut capture = None;
    let mut substitutions = Vec::new();
    let attempt = if let Some(program) = config.command.as_deref() {
        match std::io::pipe() {
            Ok((reader, writer)) => {
                let sink = StderrCapture::start(reader);
                capture = Some(sink.clone());
                match stdio_command(program, config, workspace_root, &mut substitutions) {
                    Ok(command) => {
                        match tokio::time::timeout(
                            startup,
                            connect_stdio(
                                config,
                                command,
                                writer,
                                sink,
                                substitutions.clone(),
                                permission_table.clone(),
                            ),
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(_) => Err(format!(
                                "startup timed out after {}s",
                                config.startup_timeout_sec
                            )),
                        }
                    }
                    Err(reason) => Err(reason),
                }
            }
            Err(error) => Err(format!("could not create a stderr pipe: {error}")),
        }
    } else {
        match tokio::time::timeout(
            startup,
            connect_http(config, &mut substitutions, permission_table.clone()),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(format!(
                "startup timed out after {}s",
                config.startup_timeout_sec
            )),
        }
    };
    match attempt {
        Ok(source) => Ok(source),
        Err(reason) => {
            let stderr = match &capture {
                Some(capture) => capture.text(STDERR_WAIT).await,
                None => None,
            };
            Err(failure_reason(&reason, stderr.as_deref(), &substitutions))
        }
    }
}

async fn connect_stdio(
    config: &McpServerConfig,
    command: tokio::process::Command,
    writer: std::io::PipeWriter,
    stderr: Arc<StderrCapture>,
    substitutions: Vec<(String, String)>,
    permission_table: Arc<McpPermissionTable>,
) -> Result<McpServerSource, String> {
    let inner = McpToolSource::connect_stdio_with_stderr(&config.id, command, writer)
        .await
        .map_err(|error| error.to_string())?;
    let source = McpServerSource::new(
        config.clone(),
        inner,
        Some(stderr),
        substitutions,
        permission_table,
    );
    if let Err(err) = source.refresh().await {
        source.shutdown().await;
        return Err(err);
    }
    Ok(source)
}

async fn connect_http(
    config: &McpServerConfig,
    substitutions: &mut Vec<(String, String)>,
    permission_table: Arc<McpPermissionTable>,
) -> Result<McpServerSource, String> {
    let url_template = config
        .url
        .as_deref()
        .ok_or_else(|| "missing server URL".to_owned())?;
    let mut url_substitutions = Vec::new();
    let url = expand_template_recording(url_template, &mut url_substitutions)?;
    // Connection errors quote the URL after percent-encoding and host
    // normalization, so a value changed that way would escape redaction.
    if url_substitutions
        .iter()
        .any(|(_, value)| !value.bytes().all(url_safe_byte))
    {
        return Err(
            "a variable in the URL expands to characters that are not allowed there".to_string(),
        );
    }
    substitutions.extend(url_substitutions);
    if !valid_http_endpoint(&url) {
        return Err("expanded URL is not a valid HTTP endpoint".to_string());
    }
    let mut headers = Vec::new();
    for (name, val_template) in &config.headers {
        let val = expand_template_recording(val_template, substitutions)?;
        headers.push((name.as_str(), val));
    }
    let inner = McpToolSource::connect_http_with_headers(&config.id, url, headers)
        .await
        .map_err(|error| error.to_string())?;
    let source = McpServerSource::new(
        config.clone(),
        inner,
        None,
        substitutions.clone(),
        permission_table,
    );
    if let Err(err) = source.refresh().await {
        source.shutdown().await;
        return Err(err);
    }
    Ok(source)
}

/// Printable ASCII that the URL parser keeps as written in every component
/// a valid endpoint can have.
fn url_safe_byte(byte: u8) -> bool {
    byte.is_ascii_graphic()
        && !matches!(
            byte,
            b'"' | b'<' | b'>' | b'`' | b'{' | b'}' | b'\'' | b'\\'
        )
}

/// A child gets only the minimal inherited environment plus the configured
/// literals and expanded variable values. Everything else stays with TARS.
fn stdio_command(
    program: &str,
    config: &McpServerConfig,
    workspace_root: Option<&Path>,
    substitutions: &mut Vec<(String, String)>,
) -> Result<tokio::process::Command, String> {
    let mut command = tokio::process::Command::new(program);
    // Causa bounds its close at two seconds; rmcp may still drain in-flight
    // responses for up to two seconds, close stdin, then wait three seconds
    // before killing the child. `kill_on_drop` covers a runtime that ends
    // before that kill runs.
    command.kill_on_drop(true);
    let mut expanded_args = Vec::with_capacity(config.args.len());
    for arg in &config.args {
        expanded_args.push(expand_template_recording(arg, substitutions)?);
    }
    command.args(&expanded_args);
    command.env_clear();
    for name in ["PATH", "HOME", "LANG"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for (name, value_template) in &config.env {
        let value = expand_template_recording(value_template, substitutions)?;
        command.env(name, value);
    }
    if let Some(root) = workspace_root {
        command.current_dir(root);
    }
    Ok(command)
}

fn failure_reason(base: &str, stderr: Option<&str>, substitutions: &[(String, String)]) -> String {
    let text = match stderr.map(str::trim).filter(|text| !text.is_empty()) {
        Some(stderr) => format!("{base}: {stderr}"),
        None => base.to_owned(),
    };
    let redacted = redact_substitutions(&text, substitutions);
    bounded_reason(&redacted)
}
