//! Integration and wire-level tests for deferred MCP `tool_search`.

use crate::application::tests::workspace_http::{Fixture, Reply};
use crate::application::{ClosePolicy, ManagedSession, PreparedCreate, SessionHost, text_input};
use causa::kernel::{BlockContent, Context, ToolResultStatus, current_tools};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tars_execution::collaboration::SpawnAgentRequest;
use tars_execution::events::{AgentInteraction, OnParentComplete, OperationStatus};
use tars_execution::session::{SubmitRequest, WorkObservation, WorkState};
use tars_governance::{ApprovalDecision, PermissionMode};
use tars_kernel::definition::{
    ChildModelOverride, ChildNarrowingRequest, CredentialRef, McpApproval, McpServerConfig,
    Provider, SessionDefinition, ToolSearchConfig, ToolSearchMode, WorkspaceToolLimits,
};

const ROLE: &str = "TARS_MCP_FIXTURE_ROLE";
const CALL_LOG: &str = "TARS_MCP_FIXTURE_CALL_LOG";

fn fixture_program() -> PathBuf {
    let exe = std::env::current_exe().expect("test binary path");
    let profile = exe
        .parent()
        .and_then(Path::parent)
        .expect("test binary under target/<profile>/deps");
    let program = profile.join("examples").join("mcp_stdio_fixture");
    assert!(
        program.is_file(),
        "MCP fixture not found at {}; run tests through `cargo test`",
        program.display()
    );
    program
}

fn server(id: &str, approval: McpApproval, defer: Option<bool>) -> McpServerConfig {
    McpServerConfig {
        id: id.into(),
        command: Some(fixture_program().display().to_string()),
        args: Vec::new(),
        url: None,
        env: BTreeMap::from([(ROLE.to_owned(), "serve".to_owned())]),
        headers: BTreeMap::new(),
        startup_timeout_sec: 10,
        tool_timeout_sec: 10,
        enabled_tools: None,
        disabled_tools: None,
        approval,
        tools: BTreeMap::new(),
        required: false,
        defer,
    }
}

fn definition(
    provider: Provider,
    endpoint: &str,
    root: &Path,
    servers: Vec<McpServerConfig>,
    tool_search: ToolSearchConfig,
) -> SessionDefinition {
    SessionDefinition {
        provider,
        model: "mcp-tool-search-fixture".into(),
        endpoint: Some(endpoint.into()),
        credential: CredentialRef::Environment("PATH".into()),
        work_timeout_secs: Some(30),
        retained_work_capacity: 16,
        max_model_rounds: Some(6),
        max_tool_calls: Some(8),
        max_output_tokens: if provider == Provider::Anthropic {
            Some(1024)
        } else {
            None
        },
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: Some(root.canonicalize().expect("canonical workspace root")),
        tools: Vec::new(),
        tool_limits: WorkspaceToolLimits::default(),
        write_limits: None,
        permission_mode: Some(PermissionMode::FullAccess),
        command: None,
        mcp_servers: servers,
        context_window: None,
        auto_compact: true,
        compact_threshold: 70,
        prompt_cache: true,
        prelude: Default::default(),
        code_execution: None,
        tool_search,
    }
}

fn tool_names_for_provider(provider: Provider, body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| match provider {
                    Provider::OpenAiChat => tool["function"]["name"].as_str(),
                    Provider::OpenAiResponses | Provider::Anthropic => tool["name"].as_str(),
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn request_contains_text(body: &Value, needle: &str) -> bool {
    serde_json::to_string(body)
        .map(|s| s.contains(needle))
        .unwrap_or(false)
}

fn entry_id(session: &ManagedSession) -> String {
    session.target().conversation_id().as_str().to_owned()
}

fn spawn_req(caller_agent_id: &str, name: &str, prompt: &str) -> SpawnAgentRequest {
    SpawnAgentRequest {
        caller_agent_id: caller_agent_id.to_owned(),
        caller_operation_id: None,
        source_block_id: None,
        name: name.to_owned(),
        preset_name: Some("general".to_owned()),
        role_prompt: Some(format!("role for {name}")),
        prompt: prompt.to_owned(),
        narrowing: ChildNarrowingRequest::default(),
        interaction: AgentInteraction::SingleWork,
        on_parent_complete: OnParentComplete::Continue,
        timeout_secs: None,
        max_rounds: None,
        coalesce_key: None,
    }
}

async fn run_turn(session: &ManagedSession, key: &str) -> WorkObservation {
    let work = session
        .submit(SubmitRequest {
            request_key: key.into(),
            blocks: vec![text_input(key)],
        })
        .expect("submit")
        .work;
    let obs = session
        .wait(&work, Duration::from_secs(20))
        .await
        .expect("work finishes");
    assert!(
        matches!(&obs.state, WorkState::Finished(_)),
        "expected Finished, got {:?}",
        obs.state
    );
    obs
}

#[tokio::test]
async fn auto_threshold_mode_off_and_per_server_defer_overrides() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Auto (default) with 1 server (10 valid tools < 16) -> eager, no tool_search.
    {
        let fx = Fixture::new("openai-chat", vec![Reply::Answer], None);
        let def = definition(
            Provider::OpenAiChat,
            &fx.endpoint,
            dir.path(),
            vec![server("fx", McpApproval::Approve, None)],
            ToolSearchConfig::default(),
        );
        let host = SessionHost::new(None);
        let session = host
            .create(PreparedCreate::transient(def, Context::default()))
            .await
            .unwrap();
        let _obs = run_turn(&session, "eager-single").await;
        let bodies = fx.bodies();
        let names = tool_names_for_provider(Provider::OpenAiChat, &bodies[0]);
        assert!(names.iter().any(|n| n == "mcp_fx_echo"));
        assert!(!names.iter().any(|n| n == "tool_search"));
        assert!(!request_contains_text(&bodies[0], "<deferred-tools>"));
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }

    // 2. Auto (default) with 2 servers (20 valid tools >= 16) -> deferred, tool_search + reminder index.
    {
        let fx = Fixture::new("openai-chat", vec![Reply::Answer], None);
        let def = definition(
            Provider::OpenAiChat,
            &fx.endpoint,
            dir.path(),
            vec![
                server("alpha", McpApproval::Approve, None),
                server("beta", McpApproval::Approve, None),
            ],
            ToolSearchConfig::default(),
        );
        let host = SessionHost::new(None);
        let session = host
            .create(PreparedCreate::transient(def, Context::default()))
            .await
            .unwrap();
        let _obs = run_turn(&session, "auto-deferred").await;
        let deferred_ids = session
            .entry
            .with_root_unit(|unit| unit.resources.as_ref().map(|r| r.deferred_mcp_servers()))
            .flatten()
            .unwrap_or_default();
        assert_eq!(deferred_ids, vec!["alpha".to_owned(), "beta".to_owned()]);
        let bodies = fx.bodies();
        let names = tool_names_for_provider(Provider::OpenAiChat, &bodies[0]);
        assert!(names.iter().any(|n| n == "tool_search"));
        assert!(!names.iter().any(|n| n == "mcp_alpha_echo"));
        assert!(!names.iter().any(|n| n == "mcp_beta_echo"));
        assert!(request_contains_text(&bodies[0], "<deferred-tools>"));
        assert!(request_contains_text(&bodies[0], "mcp_alpha_echo"));
        assert!(request_contains_text(&bodies[0], "mcp_beta_echo"));
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }

    // 3. Mode = Off with 2 servers -> all eager, no tool_search, no reminder index.
    {
        let fx = Fixture::new("openai-chat", vec![Reply::Answer], None);
        let def = definition(
            Provider::OpenAiChat,
            &fx.endpoint,
            dir.path(),
            vec![
                server("alpha", McpApproval::Approve, Some(true)),
                server("beta", McpApproval::Approve, None),
            ],
            ToolSearchConfig {
                mode: ToolSearchMode::Off,
                ..Default::default()
            },
        );
        let host = SessionHost::new(None);
        let session = host
            .create(PreparedCreate::transient(def, Context::default()))
            .await
            .unwrap();
        let _obs = run_turn(&session, "mode-off").await;
        let bodies = fx.bodies();
        let names = tool_names_for_provider(Provider::OpenAiChat, &bodies[0]);
        assert!(!names.iter().any(|n| n == "tool_search"));
        assert!(names.iter().any(|n| n == "mcp_alpha_echo"));
        assert!(names.iter().any(|n| n == "mcp_beta_echo"));
        assert!(!request_contains_text(&bodies[0], "<deferred-tools>"));
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }

    // 4. Auto with 1 server (defer = Some(true)) -> deferred even below threshold.
    {
        let fx = Fixture::new("openai-chat", vec![Reply::Answer], None);
        let def = definition(
            Provider::OpenAiChat,
            &fx.endpoint,
            dir.path(),
            vec![server("fx", McpApproval::Approve, Some(true))],
            ToolSearchConfig::default(),
        );
        let host = SessionHost::new(None);
        let session = host
            .create(PreparedCreate::transient(def, Context::default()))
            .await
            .unwrap();
        let _obs = run_turn(&session, "defer-true").await;
        let names = tool_names_for_provider(Provider::OpenAiChat, &fx.bodies()[0]);
        assert!(names.iter().any(|n| n == "tool_search"));
        assert!(!names.iter().any(|n| n == "mcp_fx_echo"));
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }

    // 5. Always with alpha.defer = Some(false) and beta.defer = None -> alpha eager, beta deferred.
    {
        let fx = Fixture::new("openai-chat", vec![Reply::Answer], None);
        let def = definition(
            Provider::OpenAiChat,
            &fx.endpoint,
            dir.path(),
            vec![
                server("alpha", McpApproval::Approve, Some(false)),
                server("beta", McpApproval::Approve, None),
            ],
            ToolSearchConfig {
                mode: ToolSearchMode::Always,
                ..Default::default()
            },
        );
        let host = SessionHost::new(None);
        let session = host
            .create(PreparedCreate::transient(def, Context::default()))
            .await
            .unwrap();
        let _obs = run_turn(&session, "mixed-defer").await;
        let names = tool_names_for_provider(Provider::OpenAiChat, &fx.bodies()[0]);
        assert!(names.iter().any(|n| n == "tool_search"));
        assert!(names.iter().any(|n| n == "mcp_alpha_echo"));
        assert!(!names.iter().any(|n| n == "mcp_beta_echo"));
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn same_turn_search_activate_and_invoke_records_tool_change_and_enforces_delta_reminder() {
    let dir = tempfile::tempdir().unwrap();
    let fx = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call("tool_search".into(), json!({ "query": "echo" })),
            Reply::Call("mcp_fx_echo".into(), json!({ "msg": "hi" })),
            Reply::Call(
                "tool_search".into(),
                json!({ "query": "select:mcp_fx_lookup" }),
            ),
            Reply::Call("tool_search".into(), json!({ "query": "regex:^mcp_fx_mu" })),
            Reply::Answer,
        ],
        None,
    );
    let def = definition(
        Provider::OpenAiChat,
        &fx.endpoint,
        dir.path(),
        vec![server("fx", McpApproval::Approve, None)],
        ToolSearchConfig {
            mode: ToolSearchMode::Always,
            ..Default::default()
        },
    );
    let host = SessionHost::new(None);
    let session = host
        .create(PreparedCreate::transient(def, Context::default()))
        .await
        .unwrap();

    let _obs = run_turn(&session, "search-and-call").await;
    let bodies = fx.bodies();
    assert_eq!(bodies.len(), 5);

    // Round 0: only tool_search (no mcp_fx_echo); emits <deferred-tools> once.
    let r0_tools = tool_names_for_provider(Provider::OpenAiChat, &bodies[0]);
    assert!(r0_tools.iter().any(|n| n == "tool_search"));
    assert!(!r0_tools.iter().any(|n| n == "mcp_fx_echo"));
    assert_eq!(
        serde_json::to_string(&bodies[0])
            .unwrap()
            .matches("<deferred-tools>")
            .count(),
        1
    );

    // Round 1 (same turn!): mcp_fx_echo is now bound and callable; <deferred-tools> not duplicated.
    let r1_tools = tool_names_for_provider(Provider::OpenAiChat, &bodies[1]);
    assert!(r1_tools.iter().any(|n| n == "mcp_fx_echo"));
    assert_eq!(
        serde_json::to_string(&bodies[1])
            .unwrap()
            .matches("<deferred-tools>")
            .count(),
        1,
        "reminder index must remain delta-only across unchanged rounds"
    );

    // Round 3 sees mcp_fx_lookup from select:; round 4 sees mcp_fx_mutate from regex:.
    let r3_tools = tool_names_for_provider(Provider::OpenAiChat, &bodies[3]);
    assert!(r3_tools.iter().any(|n| n == "mcp_fx_lookup"));
    let r4_tools = tool_names_for_provider(Provider::OpenAiChat, &bodies[4]);
    assert!(r4_tools.iter().any(|n| n == "mcp_fx_mutate"));

    // Context recorded ToolChange and succeeded echo result.
    let snap = session.read_materials().unwrap();
    let has_tool_change = snap
        .context
        .blocks()
        .iter()
        .any(|b| matches!(b.content(), BlockContent::ToolChange(_)));
    assert!(
        has_tool_change,
        "Context must record BlockContent::ToolChange"
    );
    let echo_ok = snap.context.blocks().iter().any(|b| match b.content() {
        BlockContent::ToolResult(r) => {
            r.status == ToolResultStatus::Succeeded
                && r.output.content.to_string().contains("echo-result")
        }
        _ => false,
    });
    assert!(echo_ok, "expected succeeded mcp_fx_echo result");

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test]
async fn unactivated_mcp_call_fails_closed_and_activated_mcp_enforces_approval() {
    let dir = tempfile::tempdir().unwrap();
    let call_log = dir.path().join("mcp_calls.log");
    let mut srv = server("fx", McpApproval::Prompt, None);
    srv.env
        .insert(CALL_LOG.to_owned(), call_log.display().to_string());

    let fx = Fixture::new(
        "openai-chat",
        vec![
            // Round 0: forge call to unactivated deferred tool -> fails closed.
            Reply::Call("mcp_fx_echo".into(), json!({ "msg": "forged" })),
            // Round 1: activate echo via tool_search.
            Reply::Call(
                "tool_search".into(),
                json!({ "query": "select:mcp_fx_echo" }),
            ),
            // Round 2: invoke activated echo -> must hit approval prompt (Ask + Prompt) and be denied.
            Reply::Call("mcp_fx_echo".into(), json!({ "msg": "after-activate" })),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(
        Provider::OpenAiChat,
        &fx.endpoint,
        dir.path(),
        vec![srv],
        ToolSearchConfig {
            mode: ToolSearchMode::Always,
            ..Default::default()
        },
    );
    def.permission_mode = Some(PermissionMode::Ask);

    let host = SessionHost::new(None);
    let session = host
        .create(PreparedCreate::transient(def, Context::default()))
        .await
        .unwrap();

    let mut rx = session.connect_approvals();
    let approver = tokio::spawn(async move {
        let req = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("approval prompt arrived")
            .expect("approval channel open");
        req.reply
            .send(ApprovalDecision::Deny {
                reason: Some("denied in test".into()),
            })
            .unwrap();
    });

    let _obs = run_turn(&session, "permission-check").await;
    approver.await.unwrap();

    // Server must never have executed the forged or rejected calls.
    assert!(
        std::fs::read_to_string(&call_log)
            .unwrap_or_default()
            .trim()
            .is_empty(),
        "neither unactivated nor denied MCP calls may reach the server"
    );

    let snap = session.read_materials().unwrap();
    let results: Vec<&causa::kernel::ToolResultPayload> = snap
        .context
        .blocks()
        .iter()
        .filter_map(|b| match b.content() {
            BlockContent::ToolResult(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 3);
    // Round 0: unactivated call fails closed.
    assert_ne!(results[0].status, ToolResultStatus::Succeeded);
    // Round 1: tool_search succeeded (ReadOnlyManagedTool, no prompt).
    assert_eq!(results[1].status, ToolResultStatus::Succeeded);
    // Round 2: activated MCP call rejected by ToolPolicyProcessor.
    assert_eq!(results[2].status, ToolResultStatus::Rejected);

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_agent_evaluates_auto_per_scope_and_isolates_activations() {
    let dir = tempfile::tempdir().unwrap();

    // Parent has alpha + beta (20 tools -> Auto defers both).
    let parent_fx = Fixture::new("openai-chat", vec![Reply::Answer], None);
    // Child narrowed to alpha only (10 tools < 16 -> Auto keeps alpha eager!).
    let child_eager_fx = Fixture::new("openai-chat", vec![Reply::Answer], None);
    let mut def = definition(
        Provider::OpenAiChat,
        &parent_fx.endpoint,
        dir.path(),
        vec![
            server("alpha", McpApproval::Approve, None),
            server("beta", McpApproval::Approve, None),
        ],
        ToolSearchConfig::default(),
    );
    def.max_model_rounds = Some(4);
    def.max_tool_calls = Some(4);

    let host = SessionHost::new(None);
    let session = host
        .create(PreparedCreate::transient(def, Context::default()))
        .await
        .unwrap();
    let root_id = entry_id(&session);

    let mut req = spawn_req(&root_id, "small-scope", "check tools");
    req.narrowing.mcp_server_ids = Some(vec!["alpha".to_owned()]);
    req.narrowing.model_override = Some(ChildModelOverride {
        endpoint: Some(Some(child_eager_fx.endpoint.clone())),
        ..Default::default()
    });
    let spawned = session.spawn_agent(req).await.unwrap();
    let done = session
        .wait_agent_operation(&spawned.operation_id)
        .await
        .unwrap();
    assert_eq!(done.status, OperationStatus::Completed);
    session.wait_settled().await.unwrap();

    let child_tools = tool_names_for_provider(Provider::OpenAiChat, &child_eager_fx.bodies()[0]);
    assert!(
        child_tools.iter().any(|n| n == "mcp_alpha_echo"),
        "child narrowed to 10-tool server should stay eager under Auto"
    );
    assert!(!child_tools.iter().any(|n| n == "tool_search"));
    assert!(!child_tools.iter().any(|n| n == "mcp_beta_echo"));

    // Parent remains deferred.
    let _obs = run_turn(&session, "parent-check").await;
    let parent_tools = tool_names_for_provider(Provider::OpenAiChat, &parent_fx.bodies()[0]);
    assert!(parent_tools.iter().any(|n| n == "tool_search"));
    assert!(!parent_tools.iter().any(|n| n == "mcp_alpha_echo"));
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    // Always mode: child activating mcp_alpha_echo cannot see beta AND does not mutate parent.
    let parent_always_fx = Fixture::new("openai-chat", vec![Reply::Answer], None);
    let child_always_fx = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call(
                "tool_search".into(),
                json!({ "query": "select:mcp_alpha_echo,mcp_beta_echo" }),
            ),
            Reply::Answer,
        ],
        None,
    );
    let def_always = definition(
        Provider::OpenAiChat,
        &parent_always_fx.endpoint,
        dir.path(),
        vec![
            server("alpha", McpApproval::Approve, None),
            server("beta", McpApproval::Approve, None),
        ],
        ToolSearchConfig {
            mode: ToolSearchMode::Always,
            ..Default::default()
        },
    );
    let host2 = SessionHost::new(None);
    let session2 = host2
        .create(PreparedCreate::transient(def_always, Context::default()))
        .await
        .unwrap();
    let root2 = entry_id(&session2);

    let mut req2 = spawn_req(&root2, "isolated-child", "search alpha and forged beta");
    req2.narrowing.mcp_server_ids = Some(vec!["alpha".to_owned()]);
    req2.narrowing.model_override = Some(ChildModelOverride {
        endpoint: Some(Some(child_always_fx.endpoint.clone())),
        ..Default::default()
    });
    let rec2 = session2.spawn_agent(req2).await.unwrap();
    let done2 = session2
        .wait_agent_operation(&rec2.operation_id)
        .await
        .unwrap();
    assert_eq!(done2.status, OperationStatus::Completed);
    session2.wait_settled().await.unwrap();

    // Child's tool_search activated alpha and reported beta as not_found.
    let child_snap = session2.read_agent_materials(&rec2.agent_id).unwrap();
    let search_result = child_snap
        .context
        .blocks()
        .iter()
        .find_map(|b| match b.content() {
            BlockContent::ToolResult(r) => Some(r),
            _ => None,
        })
        .expect("child tool_search result");
    assert_eq!(search_result.status, ToolResultStatus::Succeeded);
    assert_eq!(
        search_result.output.content["activated"][0]["name"],
        "mcp_alpha_echo"
    );
    assert_eq!(
        search_result.output.content["not_found"],
        json!(["mcp_beta_echo"])
    );

    // Parent must NOT have mcp_alpha_echo activated.
    let _parent_obs = run_turn(&session2, "parent-still-clean").await;
    let p_tools = tool_names_for_provider(Provider::OpenAiChat, &parent_always_fx.bodies()[0]);
    assert!(!p_tools.iter().any(|n| n == "mcp_alpha_echo"));
    assert!(p_tools.iter().any(|n| n == "tool_search"));

    host2
        .close(&session2.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test]
async fn reopen_and_compaction_restore_activated_tools_from_context() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    // Turn 1: activate mcp_fx_echo and call it.
    let fx1 = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call(
                "tool_search".into(),
                json!({ "query": "select:mcp_fx_echo" }),
            ),
            Reply::Call("mcp_fx_echo".into(), json!({ "turn": 1 })),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(
        Provider::OpenAiChat,
        &fx1.endpoint,
        &ws,
        vec![server("fx", McpApproval::Approve, None)],
        ToolSearchConfig {
            mode: ToolSearchMode::Always,
            ..Default::default()
        },
    );
    def.context_window = Some(64_000);

    let host1 = SessionHost::new(Some(store.clone()));
    let s1 = host1
        .create(PreparedCreate::persistent(def, Context::default()))
        .await
        .unwrap();
    let conv_id = s1.target().conversation_id().clone();
    let _obs1 = run_turn(&s1, "turn-1").await;
    s1.wait_saved().await.unwrap();
    host1
        .close(&s1.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    // Reopen session from SQLite and verify Context + ActivatedToolsState restored mcp_fx_echo.
    let host2 = SessionHost::new(Some(store));
    let s2 = host2.open(conv_id).await.unwrap();
    let restored_snap = s2.read_materials().unwrap();
    assert!(
        current_tools(restored_snap.context.blocks())
            .iter()
            .any(|t| t.name == "mcp_fx_echo"),
        "persisted Context must retain ToolChange for mcp_fx_echo across reopen"
    );
    let activated_on_reopen = s2
        .entry
        .with_root_unit(|unit| {
            unit.resources
                .as_ref()
                .map(|r| r.activated_tools.is_active("mcp_fx_echo"))
        })
        .flatten()
        .unwrap_or(false);
    assert!(
        activated_on_reopen,
        "ActivatedToolsState must be restored from Context on reopen"
    );
    host2
        .close(&s2.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    // Live compaction keeps activated tools callable without re-searching and re-emits <deferred-tools>.
    let fx_compact = Fixture::new(
        "openai-chat",
        vec![
            Reply::Call(
                "tool_search".into(),
                json!({ "query": "select:mcp_fx_echo" }),
            ),
            Reply::Call("mcp_fx_echo".into(), json!({ "step": "before" })),
            Reply::Answer,
            Reply::Summary("compacted summary"),
            Reply::Call("mcp_fx_echo".into(), json!({ "step": "after" })),
            Reply::Answer,
        ],
        None,
    );
    let mut def_c = definition(
        Provider::OpenAiChat,
        &fx_compact.endpoint,
        &ws,
        vec![server("fx", McpApproval::Approve, None)],
        ToolSearchConfig {
            mode: ToolSearchMode::Always,
            ..Default::default()
        },
    );
    def_c.context_window = Some(64_000);
    let store_c = dir.path().join("store_compact");
    let host_c = SessionHost::new(Some(store_c));
    let sc = host_c
        .create(PreparedCreate::persistent(def_c, Context::default()))
        .await
        .unwrap();
    let _o1 = run_turn(&sc, &format!("before-compact {}", "detail ".repeat(400))).await;
    sc.wait_saved().await.unwrap();
    let _compact = sc.compact().await.expect("manual compact succeeds");
    sc.wait_saved().await.unwrap();
    let _o2 = run_turn(&sc, "after-compact").await;

    let bodies = fx_compact.bodies();
    let after_req = bodies
        .iter()
        .rev()
        .nth(1)
        .expect("round calling mcp_fx_echo after compact");
    assert!(
        tool_names_for_provider(Provider::OpenAiChat, after_req)
            .iter()
            .any(|n| n == "mcp_fx_echo"),
        "mcp_fx_echo must remain bound after compaction without re-searching"
    );
    assert!(
        request_contains_text(after_req, "<deferred-tools>"),
        "post-compaction reminder should re-emit <deferred-tools>"
    );
    host_c
        .close(&sc.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test]
async fn wire_default_fold_all_providers_and_explicit_native_cache_preserving_modes() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Default Fold works across all 3 protocols without injecting inline-tools beta header.
    for (provider, name) in [
        (Provider::OpenAiChat, "openai-chat"),
        (Provider::OpenAiResponses, "openai-responses"),
        (Provider::Anthropic, "anthropic"),
    ] {
        let fx = Fixture::new(
            name,
            vec![
                Reply::Call(
                    "tool_search".into(),
                    json!({ "query": "select:mcp_fx_echo" }),
                ),
                Reply::Call("mcp_fx_echo".into(), json!({ "wire": name })),
                Reply::Answer,
            ],
            None,
        );
        let def = definition(
            provider,
            &fx.endpoint,
            dir.path(),
            vec![server("fx", McpApproval::Approve, None)],
            ToolSearchConfig {
                mode: ToolSearchMode::Always,
                ..Default::default()
            },
        );
        let host = SessionHost::new(None);
        let session = host
            .create(PreparedCreate::transient(def, Context::default()))
            .await
            .unwrap();
        let _obs = run_turn(&session, &format!("fold-{name}")).await;

        let bodies = fx.bodies();
        assert!(bodies.len() >= 3, "provider={name}");
        assert!(
            !tool_names_for_provider(provider, &bodies[0])
                .iter()
                .any(|t| t == "mcp_fx_echo")
        );
        assert!(
            tool_names_for_provider(provider, &bodies[1])
                .iter()
                .any(|t| t == "mcp_fx_echo")
        );

        if provider == Provider::Anthropic {
            let headers = fx.raw_headers.lock().unwrap();
            for req_headers in headers.iter() {
                for (k, v) in req_headers {
                    if k.eq_ignore_ascii_case("anthropic-beta") {
                        assert!(
                            !v.contains("inline-tools"),
                            "default Fold must not inject inline-tools beta header: {v}"
                        );
                    }
                }
            }
        }
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }

    // 2. Anthropic explicit render_options.native_tool_changes = true keeps top-level `tools` fixed.
    {
        let fx = Fixture::new(
            "anthropic",
            vec![
                Reply::Call(
                    "tool_search".into(),
                    json!({ "query": "select:mcp_fx_echo" }),
                ),
                Reply::Call("mcp_fx_echo".into(), json!({ "mode": "native" })),
                Reply::Answer,
            ],
            None,
        );
        let mut def = definition(
            Provider::Anthropic,
            &fx.endpoint,
            dir.path(),
            vec![server("fx", McpApproval::Approve, None)],
            ToolSearchConfig {
                mode: ToolSearchMode::Always,
                ..Default::default()
            },
        );
        def.render_options
            .insert("native_tool_changes".into(), json!(true));
        let host = SessionHost::new(None);
        let session = host
            .create(PreparedCreate::transient(def, Context::default()))
            .await
            .unwrap();
        let _obs = run_turn(&session, "anthropic-native").await;
        let bodies = fx.bodies();
        assert_eq!(
            bodies[0]["tools"], bodies[1]["tools"],
            "Anthropic native_tool_changes must preserve top-level tools array across activation"
        );
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }

    // 3. OpenAI Responses explicit render_options.additional_tools = true keeps top-level `tools` fixed.
    {
        let fx = Fixture::new(
            "openai-responses",
            vec![
                Reply::Call(
                    "tool_search".into(),
                    json!({ "query": "select:mcp_fx_echo" }),
                ),
                Reply::Call("mcp_fx_echo".into(), json!({ "mode": "additional" })),
                Reply::Answer,
            ],
            None,
        );
        let mut def = definition(
            Provider::OpenAiResponses,
            &fx.endpoint,
            dir.path(),
            vec![server("fx", McpApproval::Approve, None)],
            ToolSearchConfig {
                mode: ToolSearchMode::Always,
                ..Default::default()
            },
        );
        def.render_options
            .insert("additional_tools".into(), json!(true));
        let host = SessionHost::new(None);
        let session = host
            .create(PreparedCreate::transient(def, Context::default()))
            .await
            .unwrap();
        let _obs = run_turn(&session, "responses-additional").await;
        let bodies = fx.bodies();
        assert_eq!(
            bodies[0]["tools"], bodies[1]["tools"],
            "OpenAI Responses additional_tools must preserve top-level tools array across activation"
        );
        assert!(
            request_contains_text(&bodies[1], "mcp_fx_echo"),
            "round 1 must still deliver activated mcp_fx_echo schema via additional_tools"
        );
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn shared_budget_pins_filtered_tools_and_replaces_schemas_on_the_wire() {
    use tars_extensions::mcp::ClientMcp;
    let dir = tempfile::tempdir().unwrap();
    for (provider, protocol) in [
        (Provider::OpenAiChat, "openai-chat"),
        (Provider::OpenAiResponses, "openai-responses"),
        (Provider::Anthropic, "anthropic"),
    ] {
        let search = |name: &str| {
            Reply::Call(
                "tool_search".into(),
                json!({"query": format!("select:mcp_{name}")}),
            )
        };
        let fx = Fixture::new(
            protocol,
            vec![
                search("fx_lookup"),
                search("fy_mutate"),
                search("fx_lookup"),
                Reply::Answer,
            ],
            None,
        );
        let def = definition(
            provider,
            &fx.endpoint,
            dir.path(),
            vec![],
            ToolSearchConfig {
                mode: ToolSearchMode::Always,
                pinned_tools: vec!["mcp_fx_echo".into(), "mcp_fx_absent".into()],
                max_dynamic_tools: 1,
                ..Default::default()
            },
        );
        let client = |id: &str| ClientMcp::Stdio {
            id: id.into(),
            command: fixture_program(),
            args: vec![],
            env: BTreeMap::from([(ROLE.into(), "serve".into())]),
        };
        let host = SessionHost::new(None);
        let session = host
            .create(
                PreparedCreate::transient(def, Context::default())
                    .with_client_mcp(vec![client("fx"), client("fy")]),
            )
            .await
            .unwrap();
        run_turn(&session, "client-budget").await;
        let bodies = fx.bodies();
        assert_eq!(bodies.len(), 4);
        for (body, expected) in bodies.iter().zip([
            None,
            Some("fx_lookup"),
            Some("fy_mutate"),
            Some("fx_lookup"),
        ]) {
            let names = tool_names_for_provider(provider, body);
            assert!(names.iter().any(|n| n == "tool_search"));
            let actual: Vec<_> = names
                .iter()
                .filter_map(|n| n.strip_prefix("mcp_"))
                .collect();
            assert_eq!(
                actual,
                std::iter::once("fx_echo")
                    .chain(expected)
                    .collect::<Vec<_>>(),
                "{protocol}"
            );
        }
        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }
}
