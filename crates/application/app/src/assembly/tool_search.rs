//! Per-agent MCP tool-search deferral planning for session and subagent assembly.

use causa::kernel::DynamicToolSource;
use std::sync::{Arc, RwLock};
use tars_extensions::mcp::ScopedMcpRuntime;
use tars_extensions::{
    ActivatedToolsState, DeferredMcpSource, DeferredToolCatalog, DeferredToolEntry,
    serialized_tool_definition_bytes,
};
use tars_kernel::definition::{ToolSearchConfig, ToolSearchMode};

/// Resolved dynamic tool sources and `tool_search` binding decision for one work.
pub(crate) struct McpDeferralPlan {
    /// Eager and deferred-wrapped dynamic tool sources in slot order.
    pub(crate) sources: Vec<Arc<dyn DynamicToolSource>>,
    /// Configured IDs of servers wrapped behind `tool_search` for this work.
    #[allow(dead_code)]
    pub(crate) deferred_server_ids: Vec<String>,
    /// Whether `tool_search` must be bound (`true` when at least one tool is deferred).
    pub(crate) bind_tool_search: bool,
}

/// Evaluate `config` against one agent's scoped MCP runtime and update its
/// deferred catalog and status slot.
pub(crate) fn plan_mcp_sources(
    mcp: &ScopedMcpRuntime,
    config: ToolSearchConfig,
    context_window: Option<u64>,
    activated: &Arc<ActivatedToolsState>,
    catalog: &Arc<DeferredToolCatalog>,
    deferred_servers_slot: &Arc<RwLock<Vec<String>>>,
) -> McpDeferralPlan {
    let entries = mcp.source_entries();
    if config.mode == ToolSearchMode::Off || entries.is_empty() {
        catalog.replace_all(std::iter::empty());
        *deferred_servers_slot
            .write()
            .expect("deferred MCP servers lock") = Vec::new();
        return McpDeferralPlan {
            sources: entries.into_iter().map(|entry| entry.source).collect(),
            deferred_server_ids: Vec::new(),
            bind_tool_search: false,
        };
    }

    let (eligible_tools, eligible_bytes) = entries
        .iter()
        .filter(|entry| entry.defer != Some(false))
        .fold((0usize, 0usize), |(tools, bytes), entry| {
            let entry_bytes: usize = entry
                .tool_definitions
                .iter()
                .map(serialized_tool_definition_bytes)
                .sum();
            (
                tools.saturating_add(entry.tool_definitions.len()),
                bytes.saturating_add(entry_bytes),
            )
        });

    let auto_triggered = config.mode == ToolSearchMode::Always
        || config.meets_auto_threshold(eligible_tools, eligible_bytes, context_window);

    let mut sources = Vec::with_capacity(entries.len());
    let mut deferred_server_ids = Vec::new();
    let mut deferred_entries = Vec::new();

    for entry in entries {
        let should_defer = match entry.defer {
            Some(false) => false,
            Some(true) => true,
            None => auto_triggered,
        };
        if should_defer {
            if let Some(budget) = &entry.budget {
                activated.configure_budget(
                    &entry.server_id,
                    budget,
                    entry.tool_definitions.iter().map(|d| d.name.as_str()),
                );
            }
            deferred_server_ids.push(entry.server_id.clone());
            for def in &entry.tool_definitions {
                deferred_entries.push(DeferredToolEntry::from_definition(&entry.server_id, def));
            }
            sources.push(Arc::new(
                DeferredMcpSource::new(entry.server_id, entry.source, activated.clone())
                    .with_budget(entry.budget)
                    .with_catalog(catalog.clone()),
            ) as Arc<dyn DynamicToolSource>);
        } else {
            sources.push(entry.source);
        }
    }

    let bind_tool_search = !deferred_entries.is_empty();
    catalog.replace_all(deferred_entries);
    *deferred_servers_slot
        .write()
        .expect("deferred MCP servers lock") = deferred_server_ids.clone();

    McpDeferralPlan {
        sources,
        deferred_server_ids,
        bind_tool_search,
    }
}
