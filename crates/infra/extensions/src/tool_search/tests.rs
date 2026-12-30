use super::*;
use async_trait::async_trait;
use causa::kernel::{
    ArtifactStore, BlockContent, BlockId, BlockMeta, CallControl, CancellationToken, ContextBlock,
    DynamicToolSource, SourceError, Tool, ToolCallContext, ToolCallPayload, ToolDefinition,
    ToolDescription, ToolExecutionError, ToolMetadata, ToolOutput, ToolResultPayload,
    ToolResultStatus,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tars_kernel::policy::ToolPermissionClass;
use tars_kernel::tool::{ManagedTool, ReadOnlyManagedTool};

fn make_def(name: &str, description: &str, properties: Value) -> ToolDefinition {
    ToolDefinition::new(
        name,
        description,
        json!({
            "type": "object",
            "properties": properties,
        }),
    )
}

fn sample_entries() -> Vec<DeferredToolEntry> {
    vec![
        DeferredToolEntry::from_definition(
            "github",
            &make_def(
                "mcp_github_list_issues",
                "List repository issues filtered by label and state.",
                json!({
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "state": { "type": "string" }
                }),
            ),
        ),
        DeferredToolEntry::from_definition(
            "github",
            &make_def(
                "mcp_github_create_pull_request",
                "Open a new pull request against a target branch.",
                json!({
                    "title": { "type": "string" },
                    "headBranch": { "type": "string" }
                }),
            ),
        ),
        DeferredToolEntry::from_definition(
            "slack",
            &make_def(
                "mcp_slack_postMessage",
                "Send a message to a Slack channel or thread.",
                json!({
                    "channelId": { "type": "string" },
                    "text": { "type": "string" }
                }),
            ),
        ),
        DeferredToolEntry::from_definition(
            "db",
            &make_def(
                "mcp_db_query_sql",
                "Execute a read-only SQL query against analytics tables.",
                json!({
                    "sqlQuery": { "type": "string" }
                }),
            ),
        ),
        DeferredToolEntry::from_definition(
            "linear",
            &make_def(
                "mcp_linear_update_issue_status",
                "Move an engineering issue to a workflow state.",
                json!({
                    "issueId": { "type": "string" },
                    "workflowState": { "type": "string" }
                }),
            ),
        ),
    ]
}

fn make_call(name: &str, args: Value) -> ToolCallContext {
    ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new(name, args),
    )
}

#[derive(Default)]
struct FakeSource {
    id: String,
    version: AtomicU64,
    describe_calls: AtomicU64,
    descriptions: Mutex<Vec<ToolDescription>>,
    invoked: Mutex<Vec<String>>,
}

impl FakeSource {
    fn new(id: &str, defs: Vec<ToolDefinition>) -> Self {
        let descriptions = defs
            .into_iter()
            .map(|definition| {
                let mut metadata = ToolMetadata::new();
                metadata.insert(Arc::new(ReadOnlyManagedTool) as Arc<dyn ManagedTool>);
                ToolDescription::new(definition).with_metadata(metadata)
            })
            .collect();
        Self {
            id: id.to_owned(),
            version: AtomicU64::new(1),
            describe_calls: AtomicU64::new(0),
            descriptions: Mutex::new(descriptions),
            invoked: Mutex::new(Vec::new()),
        }
    }

    fn set_definitions(&self, defs: Vec<ToolDefinition>) {
        let descriptions = defs
            .into_iter()
            .map(|definition| {
                let mut metadata = ToolMetadata::new();
                metadata.insert(Arc::new(ReadOnlyManagedTool) as Arc<dyn ManagedTool>);
                ToolDescription::new(definition).with_metadata(metadata)
            })
            .collect();
        *self.descriptions.lock().unwrap() = descriptions;
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    fn invoked_names(&self) -> Vec<String> {
        self.invoked.lock().unwrap().clone()
    }

    fn describe_calls(&self) -> u64 {
        self.describe_calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl DynamicToolSource for FakeSource {
    fn id(&self) -> &str {
        &self.id
    }

    fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    async fn list(&self) -> Result<Vec<ToolDefinition>, SourceError> {
        Ok(self
            .descriptions
            .lock()
            .unwrap()
            .iter()
            .map(|d| d.definition.clone())
            .collect())
    }

    async fn describe(&self) -> Result<Vec<ToolDescription>, SourceError> {
        self.describe_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.descriptions.lock().unwrap().clone())
    }

    async fn invoke(
        &self,
        call: &ToolCallContext,
        _control: &CallControl,
        _store: Option<&dyn ArtifactStore>,
    ) -> Result<ToolResultPayload, ToolExecutionError> {
        self.invoked
            .lock()
            .unwrap()
            .push(call.input.tool_name.clone());
        Ok(ToolResultPayload::new(
            call.call_block_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(json!({ "ok": true, "tool": call.input.tool_name })),
        ))
    }
}

#[test]
fn tokenizer_handles_delimiters_and_camel_case_boundaries() {
    assert_eq!(
        tokenize_identifier("mcp_github_getUserID-v2.0"),
        vec!["mcp", "github", "get", "user", "id", "v2", "0"]
    );
    assert_eq!(
        tokenize_identifier("postMessage channelId"),
        vec!["post", "message", "channel", "id"]
    );
    assert_eq!(
        tokenize_identifier("XMLHttpRequest"),
        vec!["xml", "http", "request"]
    );
}

#[test]
fn bm25_ranks_name_source_property_and_description_deterministically() {
    let entries = sample_entries();

    let query = SearchQuery::parse("issue").unwrap();
    let outcome = search_deferred_tools(&query, &entries).unwrap();
    let names: Vec<&str> = outcome.matches.iter().map(|e| e.name.as_str()).collect();
    // Both linear update_issue_status and github list_issues match; verify deterministic order.
    assert!(names.contains(&"mcp_linear_update_issue_status"));
    assert!(names.contains(&"mcp_github_list_issues"));

    // Repeat query yields byte-identical ordering.
    let again = search_deferred_tools(&query, &entries).unwrap();
    assert_eq!(outcome, again);

    // CamelCase property match (`channelId`).
    let prop_query = SearchQuery::parse("channel id").unwrap();
    let prop_outcome = search_deferred_tools(&prop_query, &entries).unwrap();
    assert_eq!(prop_outcome.matches[0].name, "mcp_slack_postMessage");

    // Exact source ID match (`slack`).
    let source_query = SearchQuery::parse("slack").unwrap();
    let source_outcome = search_deferred_tools(&source_query, &entries).unwrap();
    assert_eq!(source_outcome.matches[0].name, "mcp_slack_postMessage");

    // Tie-breaking is deterministic by canonical name.
    let tied = vec![
        DeferredToolEntry::from_definition(
            "srv",
            &make_def("mcp_srv_beta", "same words", json!({})),
        ),
        DeferredToolEntry::from_definition(
            "srv",
            &make_def("mcp_srv_alpha", "same words", json!({})),
        ),
    ];
    let tie_outcome =
        search_deferred_tools(&SearchQuery::parse("same words").unwrap(), &tied).unwrap();
    assert_eq!(
        tie_outcome
            .matches
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        vec!["mcp_srv_alpha", "mcp_srv_beta"]
    );
}

#[test]
fn select_query_trims_deduplicates_reports_not_found_and_caps_at_20() {
    let entries = sample_entries();
    let query =
        SearchQuery::parse("select:  mcp_github_list_issues , missing_tool , mcp_github_list_issues , mcp_db_query_sql ")
            .unwrap();
    let outcome = search_deferred_tools(&query, &entries).unwrap();
    assert!(outcome.is_select);
    assert_eq!(
        outcome
            .matches
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        vec!["mcp_github_list_issues", "mcp_db_query_sql"]
    );
    assert_eq!(outcome.not_found, vec!["missing_tool"]);

    assert_eq!(
        SearchQuery::parse("select: , , "),
        Err(SearchError::EmptySelection)
    );

    let too_many = (0..21)
        .map(|i| format!("t_{i}"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        SearchQuery::parse(&format!("select:{too_many}")),
        Err(SearchError::TooManySelections)
    );
}

#[test]
fn regex_query_matches_fields_and_rejects_invalid_or_empty_patterns() {
    let entries = sample_entries();
    let query = SearchQuery::parse("regex:^mcp_(db|slack)_").unwrap();
    let outcome = search_deferred_tools(&query, &entries).unwrap();
    let names: Vec<&str> = outcome.matches.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["mcp_db_query_sql", "mcp_slack_postMessage"]);

    // Invalid regex returns clean SearchError without panicking.
    let invalid = SearchQuery::parse("regex:[unclosed").unwrap();
    assert!(matches!(
        search_deferred_tools(&invalid, &entries),
        Err(SearchError::InvalidRegex(_))
    ));

    assert_eq!(
        SearchQuery::parse("regex:   "),
        Err(SearchError::EmptyRegex)
    );
    assert_eq!(SearchQuery::parse("   "), Err(SearchError::BlankQuery));
}

#[tokio::test]
async fn tool_search_activates_immediately_and_reports_already_active_and_not_found() {
    let catalog = Arc::new(DeferredToolCatalog::from_entries(sample_entries()));
    let activated = Arc::new(ActivatedToolsState::new());
    let tool = ToolSearchTool::new(catalog.clone(), activated.clone());
    let ctrl = CallControl::new(CancellationToken::new(), None);

    // Static schema has no dynamic enum.
    let def = tool.definition();
    assert_eq!(def.name, "tool_search");
    assert!(def.parameters["properties"]["query"].get("enum").is_none());
    assert_eq!(def.parameters["additionalProperties"], false);

    // Metadata declares ReadOnlyManagedTool.
    let meta = tool.metadata();
    let managed = meta
        .get::<Arc<dyn ManagedTool>>()
        .expect("managed tool metadata");
    assert_eq!(
        managed.classify(&json!({})).class,
        ToolPermissionClass::KnownReadOnly
    );

    // First call activates up to `limit = 1`.
    let call1 = make_call("tool_search", json!({ "query": "github", "limit": 1 }));
    let res1 = tool.execute(&call1, &ctrl, None).await;
    assert_eq!(res1.status, ToolResultStatus::Succeeded);
    assert_eq!(
        res1.output.content["activated"].as_array().unwrap().len(),
        1
    );
    assert_eq!(res1.output.content["remaining_deferred"], 4);
    assert_eq!(activated.version(), 1);

    // Calling again with same keyword activates the *other* github tool while reporting already_active.
    let call2 = make_call("tool_search", json!({ "query": "github", "limit": 2 }));
    let res2 = tool.execute(&call2, &ctrl, None).await;
    assert_eq!(res2.status, ToolResultStatus::Succeeded);
    assert_eq!(
        res2.output.content["activated"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        res2.output.content["already_active"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(res2.output.content["remaining_deferred"], 3);
    assert_eq!(activated.version(), 2);

    // Invalid regex fails the tool call cleanly without panicking.
    let call3 = make_call("tool_search", json!({ "query": "regex:(broken" }));
    let res3 = tool.execute(&call3, &ctrl, None).await;
    assert_eq!(res3.status, ToolResultStatus::Failed);
    assert!(
        res3.output.content["error"]
            .as_str()
            .unwrap()
            .contains("invalid regex")
    );

    // Explicit select reports activated, already_active, and not_found.
    let call4 = make_call(
        "tool_search",
        json!({ "query": "select:mcp_github_list_issues,mcp_db_query_sql,parent_only_tool" }),
    );
    let res4 = tool.execute(&call4, &ctrl, None).await;
    assert_eq!(res4.status, ToolResultStatus::Succeeded);
    assert_eq!(
        res4.output.content["activated"][0]["name"],
        "mcp_db_query_sql"
    );
    assert_eq!(
        res4.output.content["already_active"],
        json!(["mcp_github_list_issues"])
    );
    assert_eq!(
        res4.output.content["not_found"],
        json!(["parent_only_tool"])
    );
    assert_eq!(res4.output.content["remaining_deferred"], 2);
}

#[tokio::test]
async fn deferred_source_gates_describe_preserves_order_and_metadata_and_fails_closed() {
    let inner = Arc::new(FakeSource::new(
        "github",
        vec![
            make_def("mcp_github_alpha", "Alpha tool", json!({})),
            make_def("mcp_github_beta", "Beta tool", json!({})),
        ],
    ));
    let catalog = Arc::new(DeferredToolCatalog::new());
    let activated = Arc::new(ActivatedToolsState::new());
    let source = DeferredMcpSource::new("github", inner.clone(), activated.clone())
        .with_catalog(catalog.clone());
    let ctrl = CallControl::new(CancellationToken::new(), None);

    let initial_version = source.version();
    let initial_desc = source.describe().await.unwrap();
    assert!(initial_desc.is_empty());
    assert_eq!(inner.describe_calls(), 1);
    // describe() populated the deferred catalog automatically.
    assert_eq!(catalog.len(), 2);

    // Unactivated invoke fails closed without calling inner source.
    let err = source
        .invoke(&make_call("mcp_github_alpha", json!({})), &ctrl, None)
        .await
        .expect_err("unactivated tool must fail closed");
    assert!(matches!(err, ToolExecutionError::UnknownTool(ref name) if name == "mcp_github_alpha"));
    assert!(inner.invoked_names().is_empty());

    // Activate beta first, then alpha; describe() must preserve append order [beta, alpha] and metadata,
    // WITHOUT issuing another inner.describe() RPC while inner.version() is unchanged.
    assert!(activated.activate("mcp_github_beta"));
    assert!(activated.activate("mcp_github_alpha"));
    let active_version = source.version();
    assert_ne!(active_version, initial_version);

    let active_desc = source.describe().await.unwrap();
    assert_eq!(
        inner.describe_calls(),
        1,
        "activation must not refetch inner.describe()"
    );
    let active_names: Vec<&str> = active_desc
        .iter()
        .map(|d| d.definition.name.as_str())
        .collect();
    assert_eq!(active_names, vec!["mcp_github_beta", "mcp_github_alpha"]);
    for desc in &active_desc {
        assert!(desc.metadata.get::<Arc<dyn ManagedTool>>().is_some());
    }

    // Activated invoke delegates to inner source.
    let res = source
        .invoke(&make_call("mcp_github_beta", json!({})), &ctrl, None)
        .await
        .expect("activated tool should invoke inner");
    assert_eq!(res.status, ToolResultStatus::Succeeded);
    assert_eq!(inner.invoked_names(), vec!["mcp_github_beta"]);

    // `tools/list_changed` on inner source changes version, refreshes inner.describe(), and updates catalog.
    let catalog_ver_before = catalog.version();
    inner.set_definitions(vec![
        make_def("mcp_github_alpha", "Alpha tool", json!({})),
        make_def("mcp_github_beta", "Beta tool", json!({})),
        make_def("mcp_github_gamma", "Gamma tool", json!({})),
    ]);
    assert_ne!(source.version(), active_version);
    let _ = source.describe().await.unwrap();
    assert_eq!(
        inner.describe_calls(),
        2,
        "inner version bump must refresh describe()"
    );
    assert!(catalog.version() > catalog_ver_before);
    assert!(catalog.contains("mcp_github_gamma"));
}

#[test]
fn activated_tools_state_syncs_from_context_current_tools_skipping_builtins() {
    let added = vec![
        make_def("read_file", "builtin", json!({})),
        make_def("tool_search", "builtin", json!({})),
        make_def("mcp_github_list_issues", "github issues", json!({})),
        make_def("mcp_slack_postMessage", "slack", json!({})),
    ];
    let blocks = vec![ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::ToolChange(causa::kernel::ToolChange::between(&[], &added)),
        BlockMeta::default(),
    )];

    let state = ActivatedToolsState::new();
    let added = state.sync_from_context(&blocks);
    assert_eq!(added, 2);
    assert_eq!(
        state.ordered_names(),
        vec!["mcp_github_list_issues", "mcp_slack_postMessage"]
    );
    assert!(!state.is_active("read_file"));
    assert!(!state.is_active("tool_search"));

    // Idempotent second sync does not bump version.
    let ver = state.version();
    assert_eq!(state.sync_from_context(&blocks), 0);
    assert_eq!(state.version(), ver);
}

#[test]
fn deferred_index_contributor_is_delta_only_reemits_on_change_and_compaction_and_truncates() {
    use tars_context::reminder::{ReminderContributor, ReminderPriority, ReminderRoundContext};

    let catalog = Arc::new(DeferredToolCatalog::new());
    let activated = Arc::new(ActivatedToolsState::new());
    let contributor = DeferredToolIndexContributor::new(catalog.clone(), activated.clone());

    // Empty catalog emits nothing.
    let mut items = Vec::new();
    contributor.collect(
        &ReminderRoundContext {
            round_index: 0,
            window_epoch: 0,
            post_compaction: false,
            context_window: Some(128_000),
        },
        &mut items,
    );
    assert!(items.is_empty());

    // Populating catalog triggers delta emission.
    catalog.replace_source(
        "github",
        vec![DeferredToolEntry::from_definition(
            "github",
            &make_def("mcp_github_list_issues", "List issues", json!({})),
        )],
    );
    contributor.collect(
        &ReminderRoundContext {
            round_index: 0,
            window_epoch: 0,
            post_compaction: false,
            context_window: Some(128_000),
        },
        &mut items,
    );
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, DEFERRED_TOOLS_REMINDER_KIND);
    assert_eq!(items[0].priority, ReminderPriority::High);
    assert!(items[0].body.contains("<deferred-tools>"));
    assert!(items[0].body.contains("mcp_github_list_issues"));
    assert!(items[0].body.contains("tool_search"));

    // Unchanged round emits nothing.
    items.clear();
    contributor.collect(
        &ReminderRoundContext {
            round_index: 1,
            window_epoch: 0,
            post_compaction: false,
            context_window: Some(128_000),
        },
        &mut items,
    );
    assert!(items.is_empty());

    // Full compaction re-emits even if catalog version is unchanged.
    contributor.collect(
        &ReminderRoundContext {
            round_index: 0,
            window_epoch: 1,
            post_compaction: true,
            context_window: Some(128_000),
        },
        &mut items,
    );
    assert_eq!(items.len(), 1);

    // Budget truncation under small context window adds (+N more) deterministically.
    items.clear();
    let many: Vec<DeferredToolEntry> = (0..40)
        .map(|i| {
            DeferredToolEntry::from_definition(
                "bigsrv",
                &make_def(
                    &format!("mcp_bigsrv_operation_number_{i:02}"),
                    "desc",
                    json!({}),
                ),
            )
        })
        .collect();
    catalog.replace_source("bigsrv", many);
    contributor.collect(
        &ReminderRoundContext {
            round_index: 0,
            window_epoch: 1,
            post_compaction: false,
            context_window: Some(16_000),
        },
        &mut items,
    );
    assert_eq!(items.len(), 1);
    assert!(items[0].body.len() <= 600);
    assert!(items[0].body.contains("(+"));
    assert!(items[0].body.contains("more)"));
}

#[test]
fn budget_preserves_used_tools_and_does_not_reseed_evictions() {
    use crate::mcp::ClientToolBudget;
    let state = ActivatedToolsState::new();
    let names = ["mcp_s_core", "mcp_s_a", "mcp_s_b", "mcp_s_c"];
    let budget = ClientToolBudget {
        pinned: vec!["core".into()],
        max_dynamic: 2,
    };
    state.seed_from_tool_names(["mcp_s_a", "mcp_s_b", "mcp_s_c", "mcp_other_x"]);
    state.configure_budget("s", &budget, names.into_iter());
    assert!(!state.is_active("mcp_s_a"));
    assert!(state.record_use("mcp_s_b"));
    let result = state.activate_batch(["mcp_s_a"]);
    assert_eq!(result.evicted, ["mcp_s_c"]);
    state.seed_from_tool_names(names);
    state.configure_budget("s", &budget, names.into_iter());
    assert!(!state.record_use("mcp_s_c"));
    assert!(state.is_active("mcp_s_core"));
    assert!(state.is_active("mcp_other_x"));
    let result = state.activate_batch(["mcp_s_c", "mcp_s_b", "mcp_s_a"]);
    assert_eq!(result.skipped, ["mcp_s_a"]);
    assert_eq!(result.evicted, ["mcp_s_a"]);
    assert_eq!(result.active, ["mcp_s_b"]);
    assert!(state.is_active("mcp_s_c"));
    assert!(state.is_active("mcp_s_b"));
    assert_eq!(state.len(), 4);
    state.configure_budget("s", &budget, ["mcp_s_c"].into_iter());
    assert!(!state.is_active("mcp_s_core"));
    assert_eq!(state.len(), 2);
    for invalid in [
        ClientToolBudget {
            pinned: vec![],
            max_dynamic: 0,
        },
        ClientToolBudget {
            pinned: vec!["x".into(), "x".into()],
            max_dynamic: 1,
        },
    ] {
        assert!(invalid.validate().is_err());
    }
}
