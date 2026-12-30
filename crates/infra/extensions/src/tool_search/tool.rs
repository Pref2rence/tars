//! Built-in read-only `tool_search` [`Tool`] implementing search-and-activate semantics.

use super::catalog::DeferredToolCatalog;
use super::search::{
    DEFAULT_TOOL_SEARCH_LIMIT, MAX_TOOL_SEARCH_LIMIT, SearchQuery, search_deferred_tools,
};
use super::state::ActivatedToolsState;
use async_trait::async_trait;
use causa::kernel::{
    ArtifactStore, CallControl, Tool, ToolCallContext, ToolDefinition, ToolMetadata, ToolOutput,
    ToolResultPayload, ToolResultStatus,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tars_kernel::definition::BuiltinTool;
use tars_kernel::ports::ToolProgressPort;
use tars_kernel::tool::{ReadOnlyManagedTool, managed_tool_metadata};

/// Model-facing name of the built-in tool-search tool.
pub const TOOL_SEARCH_TOOL_NAME: &str = BuiltinTool::ToolSearch.name();

/// Maximum characters retained for each activated tool description in the result payload.
const MAX_ACTIVATED_DESCRIPTION_CHARS: usize = 200;
/// Maximum number of already-active tool names echoed in a single result payload.
const MAX_ALREADY_ACTIVE_ECHO: usize = 20;

/// Purely static, prompt-cache-stable [`ToolDefinition`] for `tool_search`.
///
/// Dynamic tool names are never embedded as JSON schema `enum` values.
pub fn tool_search_tool_definition() -> ToolDefinition {
    ToolDefinition::new(
        TOOL_SEARCH_TOOL_NAME,
        "Search deferred MCP tools and activate matching schemas for immediate use on the next model round. \
         Supports keyword search (BM25), exact selection (`select:<name>[,<name>...]`), and bounded regex (`regex:<pattern>`).",
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keyword query, `select:<name>[,<name>...]` for exact activation, or `regex:<pattern>`."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TOOL_SEARCH_LIMIT,
                    "description": "Maximum number of newly matched tools to activate per call (default 5, range 1..=20; ignored for `select:` up to 20)."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolSearchParams {
    query: String,
    #[serde(default)]
    limit: Option<i64>,
}

/// Built-in read-only tool discovering and activating deferred tools for one agent.
pub struct ToolSearchTool {
    catalog: Arc<DeferredToolCatalog>,
    activated: Arc<ActivatedToolsState>,
    reporter: Option<Arc<dyn ToolProgressPort>>,
}

impl ToolSearchTool {
    /// Construct a `tool_search` tool bound to one agent's deferred catalog and activation state.
    pub fn new(catalog: Arc<DeferredToolCatalog>, activated: Arc<ActivatedToolsState>) -> Self {
        Self {
            catalog,
            activated,
            reporter: None,
        }
    }

    /// Attach a [`ToolProgressPort`] to emit running/returned lifecycle events.
    pub fn with_reporter(mut self, reporter: Arc<dyn ToolProgressPort>) -> Self {
        self.reporter = Some(reporter);
        self
    }

    fn finish(&self, call: &ToolCallContext, payload: ToolResultPayload) -> ToolResultPayload {
        if let Some(reporter) = &self.reporter {
            reporter.returned(call, payload.status.clone());
        }
        payload
    }
}

fn bounded_description(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= MAX_ACTIVATED_DESCRIPTION_CHARS {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed
        .chars()
        .take(MAX_ACTIVATED_DESCRIPTION_CHARS.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

fn failed(call: &ToolCallContext, message: impl Into<String>) -> ToolResultPayload {
    ToolResultPayload::new(
        call.call_block_id,
        ToolResultStatus::Failed,
        ToolOutput::new(json!({ "error": message.into() })),
    )
}

fn stopped(call: &ToolCallContext, control: &CallControl) -> ToolResultPayload {
    let status = if control.is_cancelled() {
        ToolResultStatus::Cancelled
    } else {
        ToolResultStatus::TimedOut
    };
    ToolResultPayload::new(
        call.call_block_id,
        status,
        ToolOutput::new(json!({
            "error": "operation stopped before obtaining a result"
        })),
    )
}

#[async_trait]
impl Tool for ToolSearchTool {
    fn definition(&self) -> ToolDefinition {
        tool_search_tool_definition()
    }

    fn metadata(&self) -> ToolMetadata {
        managed_tool_metadata(Arc::new(ReadOnlyManagedTool))
    }

    async fn execute(
        &self,
        call: &ToolCallContext,
        control: &CallControl,
        _store: Option<&dyn ArtifactStore>,
    ) -> ToolResultPayload {
        if control.check().is_err() {
            return self.finish(call, stopped(call, control));
        }
        if let Some(reporter) = &self.reporter {
            reporter.running(call);
        }

        let params: ToolSearchParams = match serde_json::from_value(call.input.arguments.clone()) {
            Ok(params) => params,
            Err(error) => {
                return self.finish(
                    call,
                    failed(call, format!("invalid tool_search parameters: {error}")),
                );
            }
        };

        let query = match SearchQuery::parse(&params.query) {
            Ok(query) => query,
            Err(error) => {
                return self.finish(call, failed(call, error.to_string()));
            }
        };

        let limit = params
            .limit
            .unwrap_or(DEFAULT_TOOL_SEARCH_LIMIT as i64)
            .clamp(1, MAX_TOOL_SEARCH_LIMIT as i64) as usize;

        let snapshot = self.catalog.entries();
        let outcome = match search_deferred_tools(&query, &snapshot) {
            Ok(outcome) => outcome,
            Err(error) => {
                return self.finish(call, failed(call, error.to_string()));
            }
        };

        let mut candidates_to_activate = Vec::new();
        let mut already_active = Vec::new();
        for entry in &outcome.matches {
            if !outcome.is_select && self.activated.is_active(&entry.name) {
                if already_active.len() < MAX_ALREADY_ACTIVE_ECHO {
                    already_active.push(entry.name.clone());
                }
            } else if outcome.is_select || candidates_to_activate.len() < limit {
                candidates_to_activate.push(entry);
            }
        }

        let batch = self
            .activated
            .activate_batch(candidates_to_activate.iter().map(|e| e.name.as_str()));
        already_active.retain(|name| !batch.evicted.contains(name));
        for name in batch.active {
            if already_active.len() < MAX_ALREADY_ACTIVE_ECHO && !already_active.contains(&name) {
                already_active.push(name);
            }
        }

        let activated: Vec<Value> = batch
            .added
            .iter()
            .filter_map(|name| outcome.matches.iter().find(|e| e.name == *name))
            .map(|entry| {
                json!({
                    "name": entry.name,
                    "server": entry.source_id,
                    "description": bounded_description(&entry.description),
                })
            })
            .collect();

        let remaining_deferred = snapshot
            .iter()
            .filter(|entry| !self.activated.is_active(&entry.name))
            .count();

        let mut output = json!({
            "activated": activated,
            "already_active": already_active,
            "not_found": outcome.not_found,
            "remaining_deferred": remaining_deferred,
        });
        if !batch.evicted.is_empty() {
            output["evicted"] = json!(batch.evicted);
        }
        if !batch.skipped.is_empty() {
            output["skipped_by_budget"] = json!(batch.skipped);
        }
        let payload = ToolResultPayload::new(
            call.call_block_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(output),
        );
        self.finish(call, payload)
    }
}
