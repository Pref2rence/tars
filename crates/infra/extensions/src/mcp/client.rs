//! Client-authorized launch inputs never become session configuration.
use super::status::MAX_MCP_SERVERS;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use tars_kernel::definition::{McpServerConfig, valid_environment_name, valid_server_id};

/// Literal, non-serializable stdio launch supplied by a trusted client.
#[derive(Clone, PartialEq, Eq)]
pub struct ClientStdio {
    /// TARS server id used to namespace tools.
    pub id: String,
    /// Absolute executable path.
    pub command: PathBuf,
    /// Literal arguments, without TARS template expansion.
    pub args: Vec<String>,
    /// Literal environment overrides.
    pub env: BTreeMap<String, String>,
}

impl std::fmt::Debug for ClientStdio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientStdio(<redacted>)")
    }
}

impl ClientStdio {
    /// Validate the complete batch before starting any process.
    pub fn preflight(
        clients: &[Self],
        configured: &[McpServerConfig],
        workspace: &[McpServerConfig],
    ) -> Result<(), &'static str> {
        if clients.is_empty() {
            return Ok(());
        }
        let mut ids: HashSet<_> = configured.iter().chain(workspace).map(|s| &s.id).collect();
        for client in clients {
            if !ids.insert(&client.id) || !valid_server_id(&client.id) {
                return Err("invalid or conflicting client MCP server id");
            }
            if ids.len() > MAX_MCP_SERVERS {
                return Err("too many MCP servers");
            }
            if !client.command.is_absolute()
                || client.command.as_os_str().as_encoded_bytes().contains(&0)
                || client.env.keys().any(|k| !valid_environment_name(k))
                || client
                    .args
                    .iter()
                    .chain(client.env.values())
                    .any(|s| s.contains('\0'))
            {
                return Err("invalid client MCP launch parameters");
            }
        }
        Ok(())
    }

    // Slots need policy and transport metadata only. Reconnection requires a new launch.
    pub(super) fn policy(&self) -> McpServerConfig {
        McpServerConfig {
            id: self.id.clone(),
            command: Some(self.command.to_string_lossy().into_owned()),
            args: Vec::new(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            url: None,
            startup_timeout_sec: 10,
            tool_timeout_sec: 60,
            enabled_tools: None,
            disabled_tools: None,
            approval: Default::default(),
            tools: BTreeMap::new(),
            required: true,
        }
    }
}
