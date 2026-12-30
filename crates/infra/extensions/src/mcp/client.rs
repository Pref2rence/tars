//! Client-authorized launch inputs never become session configuration.
use super::status::MAX_MCP_SERVERS;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use tars_kernel::definition::{
    McpServerConfig, is_transport_header, valid_environment_name, valid_header_name,
    valid_http_endpoint, valid_server_id,
};

/// Optional client-scoped tool exposure limits, never a permission grant.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientToolBudget {
    /// Server-local names to keep available whenever the server offers them.
    #[serde(default)]
    pub pinned: Vec<String>,
    /// Maximum simultaneously active non-pinned definitions.
    pub max_dynamic: u8,
}

impl ClientToolBudget {
    /// Check the same bounds for direct callers and ACP clients.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(1..=64).contains(&self.max_dynamic)
            || self.pinned.len() > 16
            || self.pinned.iter().any(|n| {
                n.is_empty()
                    || n.len() > 64
                    || !n
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            })
            || self.pinned.iter().collect::<HashSet<_>>().len() != self.pinned.len()
        {
            return Err("invalid client MCP tool budget");
        }
        Ok(())
    }
}

/// Literal, non-serializable connection supplied by a trusted client.
#[derive(Clone, PartialEq, Eq)]
pub enum ClientMcp {
    /// Local process with literal arguments and environment overrides.
    Stdio {
        /// Optional definition budget for this attachment.
        budget: Option<ClientToolBudget>,
        /// Server namespace.
        id: String,
        /// Absolute executable.
        command: PathBuf,
        /// Process arguments.
        args: Vec<String>,
        /// Process environment.
        env: BTreeMap<String, String>,
    },
    /// Streamable HTTP connection.
    Http {
        /// Optional definition budget for this attachment.
        budget: Option<ClientToolBudget>,
        /// Server namespace.
        id: String,
        /// Literal endpoint.
        url: String,
        /// Lowercase header names and literal values.
        headers: BTreeMap<String, String>,
    },
}

impl std::fmt::Debug for ClientMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientMcp(<redacted>)")
    }
}

impl ClientMcp {
    pub(super) fn budget(&self) -> Option<&ClientToolBudget> {
        match self {
            Self::Stdio { budget, .. } | Self::Http { budget, .. } => budget.as_ref(),
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Stdio { id, .. } | Self::Http { id, .. } => id,
        }
    }

    /// Validate the complete batch before starting any process or connection.
    pub fn preflight(
        clients: &[Self],
        configured: &[McpServerConfig],
        workspace: &[McpServerConfig],
    ) -> Result<(), &'static str> {
        if clients.is_empty() {
            return Ok(());
        }
        let mut ids: HashSet<_> = configured
            .iter()
            .chain(workspace)
            .map(|s| s.id.as_str())
            .collect();
        for client in clients {
            if let Some(budget) = client.budget() {
                budget.validate()?;
            }
            if !ids.insert(client.id()) || !valid_server_id(client.id()) {
                return Err("invalid or conflicting client MCP server id");
            }
            if ids.len() > MAX_MCP_SERVERS {
                return Err("too many MCP servers");
            }
            match client {
                Self::Stdio {
                    command, args, env, ..
                } => {
                    if !command.is_absolute()
                        || command.as_os_str().as_encoded_bytes().contains(&0)
                        || env.keys().any(|k| !valid_environment_name(k))
                        || args.iter().chain(env.values()).any(|s| s.contains('\0'))
                    {
                        return Err("invalid client MCP launch parameters");
                    }
                }
                Self::Http { url, headers, .. } => {
                    if !valid_http_endpoint(url)
                        || url.chars().any(char::is_control)
                        || headers.iter().any(|(name, value)| {
                            !valid_header_name(name)
                                || name.len() > 32768
                                || name.bytes().any(|b| b.is_ascii_uppercase())
                                || is_transport_header(name)
                                || matches!(
                                    name.as_str(),
                                    "host"
                                        | "connection"
                                        | "transfer-encoding"
                                        | "content-length"
                                        | "upgrade"
                                        | "trailer"
                                        | "te"
                                        | "proxy-authorization"
                                        | "proxy-connection"
                                )
                                || value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
                        })
                    {
                        return Err("invalid client MCP HTTP endpoint or headers");
                    }
                }
            }
        }
        Ok(())
    }

    // Slots need policy and transport metadata only. Reconnection requires a new launch.
    pub(super) fn policy(&self) -> McpServerConfig {
        McpServerConfig {
            id: self.id().to_owned(),
            command: match self {
                Self::Stdio { command, .. } => Some(command.to_string_lossy().into_owned()),
                Self::Http { .. } => None,
            },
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
            defer: self.budget().map(|_| true),
        }
    }
}
