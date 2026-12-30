//! Scoped, non-owning views over a session-shared [`McpRuntime`].

use super::runtime::McpRuntime;
use crate::code_execution::{ReadOnlySubcallProvider, SandboxToolDescriptor, SubcallError};
use causa::kernel::{CallControl, DynamicToolSource, ToolDefinition};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
enum ScopePolicy {
    Unrestricted,
    Filtered {
        allowed_ids: HashSet<String>,
        include_workspace: bool,
    },
}

/// Server visibility filter applied to a [`ScopedMcpRuntime`] view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerScope {
    policy: ScopePolicy,
}

impl Default for McpServerScope {
    fn default() -> Self {
        Self::unrestricted()
    }
}

impl McpServerScope {
    /// Allow every server attached to the shared runtime (definition and workspace).
    pub fn unrestricted() -> Self {
        Self {
            policy: ScopePolicy::Unrestricted,
        }
    }

    /// Allow the named server identifiers, optionally including trusted workspace servers.
    pub fn new(allowed_ids: impl IntoIterator<Item = String>, include_workspace: bool) -> Self {
        Self {
            policy: ScopePolicy::Filtered {
                allowed_ids: allowed_ids.into_iter().collect(),
                include_workspace,
            },
        }
    }

    /// Allow strictly the named server identifiers, excluding implicit workspace servers.
    pub fn allow_list(allowed_ids: impl IntoIterator<Item = String>) -> Self {
        Self::new(allowed_ids, false)
    }

    /// Disallow all MCP servers (both definition and workspace).
    pub fn none() -> Self {
        Self::new(std::iter::empty(), false)
    }

    /// Whether trusted workspace MCP servers are implicitly visible in this scope.
    pub fn includes_workspace(&self) -> bool {
        match &self.policy {
            ScopePolicy::Unrestricted => true,
            ScopePolicy::Filtered {
                include_workspace, ..
            } => *include_workspace,
        }
    }

    /// Check whether a server slot with `server_id` and `is_workspace_origin` is visible.
    pub fn allows(&self, server_id: &str, is_workspace_origin: bool) -> bool {
        match &self.policy {
            ScopePolicy::Unrestricted => true,
            ScopePolicy::Filtered {
                allowed_ids,
                include_workspace,
            } => allowed_ids.contains(server_id) || (*include_workspace && is_workspace_origin),
        }
    }
}

/// Metadata and dynamic source handle for one ready MCP server visible in a [`ScopedMcpRuntime`].
#[derive(Clone)]
pub struct ScopedMcpSourceEntry {
    /// Configured MCP server identifier.
    pub server_id: String,
    /// Whether this server originated from trusted workspace `.tars/mcp.json`.
    pub is_workspace: bool,
    /// Optional per-server deferral override from `mcp.json` / `McpServerConfig`.
    pub defer: Option<bool>,
    /// Client-supplied budget after applying the owning agent's server scope.
    pub budget: Option<super::ClientToolBudget>,
    /// Underlying dynamic tool source for this server.
    pub source: Arc<dyn DynamicToolSource>,
    /// Cached filtered tool definitions from the server's last successful refresh.
    pub tool_definitions: Vec<ToolDefinition>,
}

/// Non-owning, server-filtered view over a session-shared [`McpRuntime`].
///
/// Dropping a [`ScopedMcpRuntime`] never closes the underlying [`McpRuntime`];
/// connection shutdown belongs solely to the owning root session.
#[derive(Clone)]
pub struct ScopedMcpRuntime {
    runtime: Arc<McpRuntime>,
    scope: McpServerScope,
}

impl ScopedMcpRuntime {
    /// Construct a scoped view over `runtime` constrained by `scope`.
    pub fn new(runtime: Arc<McpRuntime>, scope: McpServerScope) -> Self {
        Self { runtime, scope }
    }

    /// Construct an unrestricted view over `runtime` exposing all ready servers.
    pub fn unrestricted(runtime: Arc<McpRuntime>) -> Self {
        Self::new(runtime, McpServerScope::unrestricted())
    }

    /// Server visibility filter bound to this view.
    pub fn scope(&self) -> &McpServerScope {
        &self.scope
    }

    /// Registered dynamic tool sources of ready servers permitted by this scope, in slot order.
    pub fn sources(&self) -> Vec<Arc<dyn DynamicToolSource>> {
        self.runtime
            .sources_where(|id, is_ws| self.scope.allows(id, is_ws))
    }

    /// Ready server entries permitted by this scope, including `defer` overrides
    /// and cached filtered tool definitions for `Auto` threshold evaluation.
    pub fn source_entries(&self) -> Vec<ScopedMcpSourceEntry> {
        self.runtime
            .source_entries_where(|id, is_ws| self.scope.allows(id, is_ws))
    }

    /// Whether at least one enabled, connected MCP server within this scope is active.
    pub fn has_enabled_servers(&self) -> bool {
        self.runtime
            .has_enabled_servers_where(|id, is_ws| self.scope.allows(id, is_ws))
    }

    /// Largest per-call deadline among currently enabled, connected servers within this scope.
    pub fn max_tool_timeout(&self) -> Option<Duration> {
        self.runtime
            .max_tool_timeout_where(|id, is_ws| self.scope.allows(id, is_ws))
    }
}

#[async_trait::async_trait]
impl ReadOnlySubcallProvider for ScopedMcpRuntime {
    async fn list_tools(&self) -> Vec<SandboxToolDescriptor> {
        self.runtime
            .list_readonly_tools_where(|id, is_ws| self.scope.allows(id, is_ws))
            .await
    }

    async fn describe_tool(&self, name: &str) -> Option<SandboxToolDescriptor> {
        self.runtime
            .describe_readonly_tool_where(name, |id, is_ws| self.scope.allows(id, is_ws))
            .await
    }

    async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
        control: &CallControl,
    ) -> Result<serde_json::Value, SubcallError> {
        self.runtime
            .call_readonly_tool_where(name, arguments, control, |id, is_ws| {
                self.scope.allows(id, is_ws)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::McpToolInfo;
    use causa::kernel::CancellationToken;
    use serde_json::json;
    use tars_kernel::policy::ToolPermissionClass;

    fn populate_readonly_tools(runtime: &McpRuntime) {
        runtime.permission_table().update_server_catalog(
            "srv_a",
            vec![(
                "mcp_srv_a_lookup".to_owned(),
                McpToolInfo {
                    server_id: "srv_a".to_owned(),
                    raw_tool_name: "lookup".to_owned(),
                    category: ToolPermissionClass::KnownReadOnly,
                },
                "Lookup A".to_owned(),
                json!({ "type": "object" }),
            )],
        );
        runtime.permission_table().update_server_catalog(
            "srv_b",
            vec![(
                "mcp_srv_b_lookup".to_owned(),
                McpToolInfo {
                    server_id: "srv_b".to_owned(),
                    raw_tool_name: "lookup".to_owned(),
                    category: ToolPermissionClass::KnownReadOnly,
                },
                "Lookup B".to_owned(),
                json!({ "type": "object" }),
            )],
        );
        runtime.permission_table().update_server_catalog(
            "ws_srv",
            vec![(
                "mcp_ws_srv_lookup".to_owned(),
                McpToolInfo {
                    server_id: "ws_srv".to_owned(),
                    raw_tool_name: "lookup".to_owned(),
                    category: ToolPermissionClass::KnownReadOnly,
                },
                "Lookup Workspace".to_owned(),
                json!({ "type": "object" }),
            )],
        );
        runtime.insert_test_failed_workspace_slot("ws_srv");
    }

    #[test]
    fn scope_policy_distinguishes_allow_list_inheritance_and_none() {
        let unrestricted = McpServerScope::unrestricted();
        assert!(unrestricted.includes_workspace());
        assert!(unrestricted.allows("srv_a", false));
        assert!(unrestricted.allows("ws_srv", true));

        let allow_only_a = McpServerScope::allow_list(["srv_a".to_owned()]);
        assert!(!allow_only_a.includes_workspace());
        assert!(allow_only_a.allows("srv_a", false));
        assert!(!allow_only_a.allows("srv_b", false));
        assert!(!allow_only_a.allows("ws_srv", true));

        let inherited = McpServerScope::new(["srv_a".to_owned()], true);
        assert!(inherited.includes_workspace());
        assert!(inherited.allows("srv_a", false));
        assert!(!inherited.allows("srv_b", false));
        assert!(inherited.allows("ws_srv", true));

        let none = McpServerScope::none();
        assert!(!none.includes_workspace());
        assert!(!none.allows("srv_a", false));
        assert!(!none.allows("ws_srv", true));
    }

    #[tokio::test]
    async fn scoped_runtime_filters_readonly_subcall_discovery_and_rejects_excluded_calls() {
        let runtime = Arc::new(McpRuntime::empty());
        populate_readonly_tools(&runtime);

        let only_a = ScopedMcpRuntime::new(
            runtime.clone(),
            McpServerScope::allow_list(["srv_a".to_owned()]),
        );
        let listed = only_a.list_tools().await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "mcp_srv_a_lookup");

        assert!(only_a.describe_tool("mcp_srv_a_lookup").await.is_some());
        assert!(only_a.describe_tool("mcp_srv_b_lookup").await.is_none());
        assert!(only_a.describe_tool("mcp_ws_srv_lookup").await.is_none());

        let ctrl = CallControl::new(CancellationToken::new(), None);
        let err = only_a
            .call_tool("mcp_srv_b_lookup", json!({}), &ctrl)
            .await
            .expect_err("excluded server tool must be rejected");
        assert!(
            matches!(&err, SubcallError::Rejected(msg) if msg.contains("not a read-only tool")),
            "unexpected error: {err:?}"
        );

        let inherited = ScopedMcpRuntime::new(
            runtime.clone(),
            McpServerScope::new(["srv_a".to_owned()], true),
        );
        let inherited_names: Vec<String> = inherited
            .list_tools()
            .await
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(
            inherited_names,
            vec![
                "mcp_srv_a_lookup".to_owned(),
                "mcp_ws_srv_lookup".to_owned()
            ]
        );

        // Dropping scoped views never marks the underlying shared runtime closed.
        drop(only_a);
        drop(inherited);
        assert!(!runtime.is_closed_for_test());
    }
}
