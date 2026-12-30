//! Per-agent gating wrapper over a [`DynamicToolSource`] (e.g., `McpServerSource`).

use super::catalog::{DeferredToolCatalog, DeferredToolEntry};
use super::state::ActivatedToolsState;
use async_trait::async_trait;
use causa::kernel::{
    ArtifactStore, CallControl, DynamicToolSource, SourceError, ToolCallContext, ToolDefinition,
    ToolDescription, ToolExecutionError, ToolResultPayload,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Wraps one [`DynamicToolSource`] so only tools activated in `activated` are
/// advertised or invocable by the owning agent.
///
/// - [`DynamicToolSource::version`] packs both the underlying source version
///   and the agent's [`ActivatedToolsState::version`] so either `tool_search`
///   activations or MCP `tools/list_changed` notifications trigger re-binding.
/// - [`DynamicToolSource::describe`] caches `(inner_version, Vec<ToolDescription>)`
///   so activating tools via `tool_search` never triggers redundant `tools/list`
///   RPCs on unchanged servers; it refreshes from `inner` only when uncached or
///   when `inner.version()` advances.
/// - [`DynamicToolSource::describe`] returns activated tools in deterministic
///   append order matching [`ActivatedToolsState::ordered_names`], preserving
///   all [`ToolDescription::metadata`] (including `McpToolAdapter`).
/// - [`DynamicToolSource::invoke`] fails closed with
///   [`ToolExecutionError::UnknownTool`] for any unactivated tool name.
pub struct DeferredMcpSource {
    server_id: String,
    inner: Arc<dyn DynamicToolSource>,
    activated: Arc<ActivatedToolsState>,
    catalog: Option<Arc<DeferredToolCatalog>>,
    budget: Option<crate::mcp::ClientToolBudget>,
    cache: Mutex<Option<(u64, Vec<ToolDescription>)>>,
}

impl DeferredMcpSource {
    /// Wrap `inner` for server `server_id`, gated by `activated`.
    pub fn new(
        server_id: impl Into<String>,
        inner: Arc<dyn DynamicToolSource>,
        activated: Arc<ActivatedToolsState>,
    ) -> Self {
        Self {
            server_id: server_id.into(),
            inner,
            activated,
            catalog: None,
            budget: None,
            cache: Mutex::new(None),
        }
    }

    /// Restrict this source to the client's pinned and recently used tools.
    pub fn with_budget(mut self, budget: Option<crate::mcp::ClientToolBudget>) -> Self {
        self.budget = budget;
        self
    }

    /// Attach a [`DeferredToolCatalog`] to keep synchronized whenever `inner` refreshes.
    pub fn with_catalog(mut self, catalog: Arc<DeferredToolCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// Server identifier associated with this deferred source.
    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    async fn load_cached_descriptions(&self) -> Result<Vec<ToolDescription>, SourceError> {
        let mut cache = self.cache.lock().await;
        let current_inner_version = self.inner.version();
        if let Some((cached_version, cached)) = cache.as_ref()
            && *cached_version == current_inner_version
        {
            return Ok(cached.clone());
        }
        let all = self.inner.describe().await?;
        if let Some(budget) = &self.budget {
            self.activated.configure_budget(
                &self.server_id,
                budget,
                all.iter().map(|d| d.definition.name.as_str()),
            );
        }
        if let Some(catalog) = &self.catalog {
            let entries = all
                .iter()
                .map(|desc| DeferredToolEntry::from_definition(&self.server_id, &desc.definition));
            catalog.replace_source(&self.server_id, entries);
        }
        *cache = Some((current_inner_version, all.clone()));
        Ok(all)
    }
}

#[async_trait]
impl DynamicToolSource for DeferredMcpSource {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn version(&self) -> u64 {
        // Pack underlying source version (upper 32 bits) and activation version (lower 32 bits)
        // so either counter advancing yields a distinct version without shared locking.
        ((self.inner.version() & 0xffff_ffff) << 32) | (self.activated.version() & 0xffff_ffff)
    }

    async fn list(&self) -> Result<Vec<ToolDefinition>, SourceError> {
        Ok(self
            .describe()
            .await?
            .into_iter()
            .map(|description| description.definition)
            .collect())
    }

    async fn describe(&self) -> Result<Vec<ToolDescription>, SourceError> {
        let all = self.load_cached_descriptions().await?;
        let ordered = self.activated.ordered_names();
        if ordered.is_empty() {
            return Ok(Vec::new());
        }
        let mut by_name: HashMap<String, ToolDescription> = all
            .into_iter()
            .map(|desc| (desc.definition.name.clone(), desc))
            .collect();
        let mut active = Vec::new();
        for name in ordered {
            if let Some(desc) = by_name.remove(&name) {
                active.push(desc);
            }
        }
        Ok(active)
    }

    async fn invoke(
        &self,
        call: &ToolCallContext,
        control: &CallControl,
        store: Option<&dyn ArtifactStore>,
    ) -> Result<ToolResultPayload, ToolExecutionError> {
        if !self.activated.record_use(&call.input.tool_name) {
            return Err(ToolExecutionError::UnknownTool(
                call.input.tool_name.clone(),
            ));
        }
        self.inner.invoke(call, control, store).await
    }
}
