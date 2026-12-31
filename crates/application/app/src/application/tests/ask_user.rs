use super::support::*;
use crate::application::{ClosePolicy, PreparedCreate, SessionHost};
use causa::kernel::{
    BlockContent, CallControl, ModelGateway, ModelInvokeError, ModelInvokeErrorKind, ModelItem,
    ModelOutput, ModelRequest, ModelResponse, ModelStopReason, ToolCallDraft, ToolResultStatus,
    current_tools,
};
use serde_json::json;
use std::collections::VecDeque;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_execution::session::SubmitRequest;
use tars_execution::session::{WorkResult, WorkState};
use tars_governance::{
    ClarificationAnswer, ClarificationDecision, ClarificationRequest, PermissionMode,
};
use tars_kernel::definition::{WorkspaceTool, WorkspaceToolLimits};

#[derive(Clone)]
enum ScriptAction {
    ToolCall {
        name: String,
        args: serde_json::Value,
    },
    Text(String),
}

struct AskUserGateway {
    main_steps: Mutex<VecDeque<ScriptAction>>,
    child_steps: Mutex<VecDeque<ScriptAction>>,
    main_tool_names: Arc<Mutex<Vec<Vec<String>>>>,
    child_tool_names: Arc<Mutex<Vec<Vec<String>>>>,
    main_results: Arc<Mutex<Vec<(String, ToolResultStatus, serde_json::Value)>>>,
    child_results: Arc<Mutex<Vec<(String, ToolResultStatus, serde_json::Value)>>>,
}

impl AskUserGateway {
    fn new(main_steps: Vec<ScriptAction>, child_steps: Vec<ScriptAction>) -> Arc<Self> {
        Arc::new(Self {
            main_steps: Mutex::new(main_steps.into()),
            child_steps: Mutex::new(child_steps.into()),
            main_tool_names: Arc::new(Mutex::new(Vec::new())),
            child_tool_names: Arc::new(Mutex::new(Vec::new())),
            main_results: Arc::new(Mutex::new(Vec::new())),
            child_results: Arc::new(Mutex::new(Vec::new())),
        })
    }
}

fn collect_results(request: &ModelRequest) -> Vec<(String, ToolResultStatus, serde_json::Value)> {
    let mut call_names = std::collections::HashMap::new();
    let mut results = Vec::new();
    for block in &request.frame.blocks {
        match block.content() {
            BlockContent::ToolCall(call) => {
                call_names.insert(block.id(), call.tool_name.clone());
            }
            BlockContent::ToolResult(res) => {
                let name = call_names
                    .get(&res.call_block_id)
                    .cloned()
                    .unwrap_or_default();
                results.push((name, res.status.clone(), res.output.content.clone()));
            }
            _ => {}
        }
    }
    results
}

#[async_trait::async_trait]
impl ModelGateway for AskUserGateway {
    async fn invoke(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        if control.is_cancelled() {
            return Err(ModelInvokeError::new(
                ModelInvokeErrorKind::Cancelled,
                "cancelled",
            ));
        }

        let is_child = request.frame.blocks.iter().any(|block| {
            if let BlockContent::Message { parts, .. } = block.content() {
                parts.iter().any(|part| match part {
                    causa::kernel::ContentPart::Text(text) => text.0.contains("CHILD_TASK:"),
                    _ => false,
                })
            } else {
                false
            }
        });

        let tools: Vec<String> = current_tools(&request.frame.blocks)
            .into_iter()
            .map(|t| t.name)
            .collect();
        let results = collect_results(request);

        let action = if is_child {
            self.child_tool_names.lock().unwrap().push(tools);
            *self.child_results.lock().unwrap() = results;
            self.child_steps
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| ScriptAction::Text("child done".into()))
        } else {
            self.main_tool_names.lock().unwrap().push(tools);
            *self.main_results.lock().unwrap() = results;
            self.main_steps
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| ScriptAction::Text("main done".into()))
        };

        match action {
            ScriptAction::ToolCall { name, args } => Ok(ModelOutput::new(
                ModelResponse {
                    items: vec![ModelItem::tool_call(ToolCallDraft::new(name, args))],
                },
                ModelStopReason::ToolUse,
            )),
            ScriptAction::Text(text) => Ok(ModelOutput::new(
                ModelResponse {
                    items: vec![ModelItem::text(text)],
                },
                ModelStopReason::EndTurn,
            )),
        }
    }
}

fn sample_ask_user_args() -> serde_json::Value {
    json!({
        "questions": [{
            "id": "framework",
            "question": "Which test runner?",
            "options": [
                { "label": "nextest", "description": "Fast runner" },
                { "label": "cargo test" }
            ]
        }]
    })
}

fn answer_first_option(req: ClarificationRequest) {
    let answers = req
        .questions
        .iter()
        .enumerate()
        .map(|(idx, q)| ClarificationAnswer {
            question_id: q.id.clone(),
            question_index: idx,
            selected_indices: vec![0],
            selected_labels: vec![q.options[0].label.clone()],
            custom_text: None,
        })
        .collect();
    req.reply
        .send(ClarificationDecision::Answered { answers })
        .unwrap();
}

fn ask_definition(
    ws: Option<&Path>,
    mode: PermissionMode,
    agents_enabled: bool,
) -> SessionDefinition {
    let mut def = definition();
    def.max_model_rounds = Some(8);
    def.max_tool_calls = Some(16);
    def.work_timeout_secs = Some(15);
    def.permission_mode = Some(mode);
    def.prelude.agents_enabled = agents_enabled;
    if let Some(root) = ws {
        def.workspace_root = Some(root.to_path_buf());
        def.tools = vec![WorkspaceTool::ReadFile];
    }
    def
}

#[tokio::test]
async fn default_host_does_not_bind_ask_user_preserving_minimal_fixtures() {
    let gw = AskUserGateway::new(vec![ScriptAction::Text("ok".into())], vec![]);
    let host = SessionHost::new(None);
    host.set_test_gateway(Some(gw.clone()));

    let mut def = definition();
    def.prelude.agents_enabled = false;
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();
    let work = session.submit(request("turn-default")).unwrap().work;
    let obs = session.wait(&work, Duration::from_secs(5)).await.unwrap();
    assert!(matches!(obs.state, WorkState::Finished(ref r) if matches!(&**r, WorkResult::Run(_))));

    {
        let tool_names = gw.main_tool_names.lock().unwrap();
        assert!(
            tool_names[0].is_empty(),
            "expected no tools, got {:?}",
            tool_names[0]
        );
    }

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test]
async fn ask_user_runs_to_completion_in_all_four_permission_modes() {
    let modes = [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::WorkspaceAccess,
        PermissionMode::FullAccess,
    ];

    for mode in modes {
        let gw = AskUserGateway::new(
            vec![
                ScriptAction::ToolCall {
                    name: "ask_user".into(),
                    args: sample_ask_user_args(),
                },
                ScriptAction::Text("answered ok".into()),
            ],
            vec![],
        );
        let host = SessionHost::new(None).with_ask_user_enabled(true);
        host.set_test_gateway(Some(gw.clone()));

        let def = ask_definition(None, mode, false);
        let session = host
            .create(PreparedCreate::transient(def, Context::new()))
            .await
            .unwrap();
        let mut clarifications = session.connect_clarifications();

        let responder = tokio::spawn(async move {
            let req = clarifications.recv().await.expect("clarification request");
            assert_eq!(req.agent_name, "main");
            answer_first_option(req);
            clarifications
        });

        let work = session
            .submit(request(&format!("turn-{mode}")))
            .unwrap()
            .work;
        let obs = session.wait(&work, Duration::from_secs(5)).await.unwrap();
        assert!(
            matches!(obs.state, WorkState::Finished(_)),
            "mode {mode} failed: {:?}",
            obs.state
        );
        let _rx = responder.await.unwrap();

        {
            let results = gw.main_results.lock().unwrap();
            assert_eq!(results.len(), 1, "mode {mode}");
            assert_eq!(results[0].0, "ask_user");
            assert_eq!(results[0].1, ToolResultStatus::Succeeded, "mode {mode}");
            assert_eq!(results[0].2["status"], "answered");
            assert_eq!(
                results[0].2["answers"][0]["selected_labels"],
                json!(["nextest"])
            );
        }

        host.close(&session.target(), ClosePolicy::DiscardLocal)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn ask_user_without_connected_clarifications_fails_closed_immediately() {
    let gw = AskUserGateway::new(
        vec![
            ScriptAction::ToolCall {
                name: "ask_user".into(),
                args: sample_ask_user_args(),
            },
            ScriptAction::Text("proceeded with defaults".into()),
        ],
        vec![],
    );
    let host = SessionHost::new(None).with_ask_user_enabled(true);
    host.set_test_gateway(Some(gw.clone()));

    let def = ask_definition(None, PermissionMode::Ask, false);
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();

    let started = Instant::now();
    let work = session.submit(request("turn-unrouted")).unwrap().work;
    let obs = session.wait(&work, Duration::from_secs(5)).await.unwrap();
    assert!(matches!(obs.state, WorkState::Finished(_)));
    assert!(started.elapsed() < Duration::from_millis(500));

    {
        let results = gw.main_results.lock().unwrap();
        assert_eq!(results[0].0, "ask_user");
        assert_eq!(results[0].1, ToolResultStatus::Rejected);
        assert_eq!(results[0].2["code"], "NO_CLARIFICATION_ROUTE");
    }

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test]
async fn ask_user_validation_errors_reject_without_emitting_request() {
    let gw = AskUserGateway::new(
        vec![
            ScriptAction::ToolCall {
                name: "ask_user".into(),
                args: json!({
                    "questions": [{
                        "question": "Too few options?",
                        "options": [{ "label": "OnlyOne" }]
                    }]
                }),
            },
            ScriptAction::Text("recovered".into()),
        ],
        vec![],
    );
    let host = SessionHost::new(None).with_ask_user_enabled(true);
    host.set_test_gateway(Some(gw.clone()));

    let def = ask_definition(None, PermissionMode::Ask, false);
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();
    let mut clarifications = session.connect_clarifications();

    let work = session.submit(request("turn-invalid")).unwrap().work;
    let obs = session.wait(&work, Duration::from_secs(5)).await.unwrap();
    assert!(matches!(obs.state, WorkState::Finished(_)));
    assert!(clarifications.try_recv().is_err());

    {
        let results = gw.main_results.lock().unwrap();
        assert_eq!(results[0].0, "ask_user");
        assert_eq!(results[0].1, ToolResultStatus::Rejected);
    }

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test]
async fn ask_user_survives_longer_than_call_timeout_secs_within_work_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let gw = AskUserGateway::new(
        vec![
            ScriptAction::ToolCall {
                name: "ask_user".into(),
                args: sample_ask_user_args(),
            },
            ScriptAction::Text("completed after 1.2s wait".into()),
        ],
        vec![],
    );
    let host = SessionHost::new(None).with_ask_user_enabled(true);
    host.set_test_gateway(Some(gw.clone()));
    host.set_test_timeouts(Some(Duration::from_millis(30)), None);

    let mut def = ask_definition(Some(&root), PermissionMode::Ask, false);
    def.tool_limits = WorkspaceToolLimits {
        call_timeout_secs: 1,
        ..WorkspaceToolLimits::default()
    };
    def.work_timeout_secs = Some(10);

    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();
    let mut clarifications = session.connect_clarifications();

    let delayed_responder = tokio::spawn(async move {
        let req = clarifications.recv().await.expect("clarification request");
        tokio::time::sleep(Duration::from_millis(75)).await;
        answer_first_option(req);
        clarifications
    });

    let work = session.submit(request("turn-long-wait")).unwrap().work;
    let obs = session.wait(&work, Duration::from_secs(5)).await.unwrap();
    assert!(
        matches!(obs.state, WorkState::Finished(_)),
        "{:?}",
        obs.state
    );
    let _rx = delayed_responder.await.unwrap();

    {
        let results = gw.main_results.lock().unwrap();
        assert_eq!(results[0].0, "ask_user");
        assert_eq!(results[0].1, ToolResultStatus::Succeeded);
    }

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test]
async fn ask_user_wakes_and_terminates_on_session_cancel() {
    let gw = AskUserGateway::new(
        vec![ScriptAction::ToolCall {
            name: "ask_user".into(),
            args: sample_ask_user_args(),
        }],
        vec![],
    );
    let host = SessionHost::new(None).with_ask_user_enabled(true);
    host.set_test_gateway(Some(gw));

    let def = ask_definition(None, PermissionMode::Ask, false);
    let session = host
        .create(PreparedCreate::transient(def, Context::new()))
        .await
        .unwrap();
    let mut clarifications = session.connect_clarifications();

    let work = session.submit(request("turn-cancel")).unwrap().work;
    let held_req = tokio::time::timeout(Duration::from_secs(3), clarifications.recv())
        .await
        .expect("timed out waiting for clarification")
        .expect("clarification request");

    session.cancel(&work).unwrap();
    let obs = session.wait(&work, Duration::from_secs(5)).await.unwrap();
    assert!(
        matches!(
            obs.state,
            WorkState::Finished(ref res)
                if matches!(
                    res.as_ref(),
                    WorkResult::Run(causa::runtime::TurnResult::Interrupted {
                        cause: causa::runtime::TurnInterruption::Cancelled { .. }
                    })
                )
        ),
        "{:?}",
        obs.state
    );
    drop(held_req);

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn child_agent_clarification_attaches_child_origin_and_respects_preset_tools() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let cfg_agents = dir.path().join("cfg/agents");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&cfg_agents).unwrap();
    let ws = ws.canonicalize().unwrap();

    fs::write(
        cfg_agents.join("asker.md"),
        "---\nname: asker\ndescription: asks clarifying questions\ntools: [read_file, ask_user]\n---\n",
    )
    .unwrap();
    fs::write(
        cfg_agents.join("quiet.md"),
        "---\nname: quiet\ndescription: never asks user\ntools: [read_file]\n---\n",
    )
    .unwrap();

    let gw = AskUserGateway::new(
        vec![
            ScriptAction::ToolCall {
                name: "spawn_agent".into(),
                args: json!({ "agent": "asker", "prompt": "CHILD_TASK: clarify and answer" }),
            },
            ScriptAction::ToolCall {
                name: "spawn_agent".into(),
                args: json!({ "agent": "general", "prompt": "CHILD_TASK: general clarify" }),
            },
            ScriptAction::ToolCall {
                name: "spawn_agent".into(),
                args: json!({ "agent": "explore", "prompt": "CHILD_TASK: inspect only" }),
            },
            ScriptAction::ToolCall {
                name: "spawn_agent".into(),
                args: json!({ "agent": "quiet", "prompt": "CHILD_TASK: quiet check" }),
            },
            ScriptAction::Text("all children finished".into()),
        ],
        vec![
            // asker calls ask_user then finishes
            ScriptAction::ToolCall {
                name: "ask_user".into(),
                args: sample_ask_user_args(),
            },
            ScriptAction::Text("asker done".into()),
            // general calls ask_user then finishes
            ScriptAction::ToolCall {
                name: "ask_user".into(),
                args: sample_ask_user_args(),
            },
            ScriptAction::Text("general done".into()),
            // explore finishes
            ScriptAction::Text("explore done".into()),
            // quiet finishes
            ScriptAction::Text("quiet done".into()),
        ],
    );

    let host = SessionHost::new(None).with_ask_user_enabled(true);
    host.set_test_gateway(Some(gw.clone()));

    let mut def = ask_definition(Some(&ws), PermissionMode::Ask, true);
    def.prelude.agent_dirs = vec![cfg_agents.canonicalize().unwrap()];

    let session = host
        .create(PreparedCreate::prepare_transient(def, None).unwrap())
        .await
        .unwrap();
    let root_id = session.target().conversation_id().as_str().to_owned();
    let mut clarifications = session.connect_clarifications();

    let responder = tokio::spawn(async move {
        let req1 = clarifications
            .recv()
            .await
            .expect("asker clarification request");
        assert_eq!(req1.agent_name, "asker");
        assert_ne!(req1.agent_id, root_id);
        assert!(!req1.operation_id.is_empty());
        answer_first_option(req1);

        let req2 = clarifications
            .recv()
            .await
            .expect("general clarification request");
        assert_eq!(req2.agent_name, "general");
        assert_ne!(req2.agent_id, root_id);
        assert!(!req2.operation_id.is_empty());
        answer_first_option(req2);
        clarifications
    });

    let work = session
        .submit(SubmitRequest {
            request_key: "turn-multi-agent".into(),
            blocks: vec![crate::application::text_input("delegate")],
        })
        .unwrap()
        .work;
    let obs = session.wait(&work, Duration::from_secs(10)).await.unwrap();
    assert!(
        matches!(obs.state, WorkState::Finished(_)),
        "{:?}",
        obs.state
    );
    let _rx = responder.await.unwrap();

    {
        let child_tools = gw.child_tool_names.lock().unwrap();
        // 0..2: asker; 2..4: general; 4: explore; 5: quiet.
        assert!(
            child_tools[0].contains(&"ask_user".to_owned()),
            "{:?}",
            child_tools[0]
        );
        assert!(
            child_tools[2].contains(&"ask_user".to_owned()),
            "{:?}",
            child_tools[2]
        );
        assert!(
            !child_tools[4].contains(&"ask_user".to_owned()),
            "{:?}",
            child_tools[4]
        );
        assert!(
            !child_tools[5].contains(&"ask_user".to_owned()),
            "{:?}",
            child_tools[5]
        );

        let child_results = gw.child_results.lock().unwrap();
        assert_eq!(child_results.len(), 0); // last child (`quiet`) made no tool calls
    }

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn preset_requesting_ask_user_is_rejected_when_host_disables_ask_user() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let cfg_agents = dir.path().join("cfg/agents");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&cfg_agents).unwrap();
    let ws = ws.canonicalize().unwrap();

    fs::write(
        cfg_agents.join("asker.md"),
        "---\nname: asker\ndescription: asks clarifying questions\ntools: [read_file, ask_user]\n---\n",
    )
    .unwrap();

    let gw = AskUserGateway::new(
        vec![
            ScriptAction::ToolCall {
                name: "spawn_agent".into(),
                args: json!({ "agent": "asker", "prompt": "CHILD_TASK: should reject" }),
            },
            ScriptAction::Text("handled rejection".into()),
        ],
        vec![],
    );

    let host = SessionHost::new(None); // ask_user_enabled = false
    host.set_test_gateway(Some(gw.clone()));

    let mut def = ask_definition(Some(&ws), PermissionMode::Ask, true);
    def.prelude.agent_dirs = vec![cfg_agents.canonicalize().unwrap()];

    let session = host
        .create(PreparedCreate::prepare_transient(def, None).unwrap())
        .await
        .unwrap();
    let work = session
        .submit(SubmitRequest {
            request_key: "turn-reject-asker".into(),
            blocks: vec![crate::application::text_input("spawn asker")],
        })
        .unwrap()
        .work;
    let obs = session.wait(&work, Duration::from_secs(5)).await.unwrap();
    assert!(matches!(obs.state, WorkState::Finished(_)));

    {
        let results = gw.main_results.lock().unwrap();
        assert_eq!(results[0].0, "spawn_agent");
        assert_eq!(results[0].1, ToolResultStatus::Rejected);
        assert!(
            results[0].2["error"]
                .as_str()
                .is_some_and(|e| e.contains("ask_user")),
            "{:?}",
            results[0].2
        );
    }

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}
