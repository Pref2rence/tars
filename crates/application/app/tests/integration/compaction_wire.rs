//! Partial compaction on the wire: protocol-specific system prompt / brief cut
//! rendering across all 3 protocols (`BE25`–`BE26`), plus compaction lifecycle
//! rounds (`BE12`, `BE13`, `BE27`, round-0 large input, `MC09`) on a single
//! representative protocol (`OpenAiChat`).
use crate::workspace_http::{Fixture, Reply};
use causa::kernel::{BlockContent, BlockId, BlockMeta, Context, ContextBlock, Role};
use serde_json::Value;
use std::time::Duration;
use tars_app::application::{PreparedCreate, SessionHost, text_input};
use tars_context::compact::{HistoryRecord, RewriteKind, SUMMARY_SOURCE};
use tars_execution::session::{SubmitRequest, WorkState};
use tars_kernel::definition::{CredentialRef, Provider, SessionDefinition, WorkspaceTool};

const PROTOCOLS: [(&str, Provider); 3] = [
    ("openai-chat", Provider::OpenAiChat),
    ("openai-responses", Provider::OpenAiResponses),
    ("anthropic", Provider::Anthropic),
];

const BRIEF: &str = "Goal: finish the wire fixture. Progress: the marker was read once.";
const MERGED: &str = "Goal: finish the wire fixture. Progress: merged from three briefs.";
const REQUEST: &str = "Read the marker twice, then answer.";

fn definition(provider: Provider, endpoint: &str, root: &std::path::Path) -> SessionDefinition {
    SessionDefinition {
        provider,
        model: "compaction-wire-fixture".into(),
        endpoint: Some(endpoint.into()),
        credential: CredentialRef::Environment("PATH".into()),
        work_timeout_secs: Some(20),
        retained_work_capacity: 8,
        max_model_rounds: Some(16),
        max_tool_calls: Some(16),
        max_output_tokens: (provider == Provider::Anthropic).then_some(1024),
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: Some(root.canonicalize().unwrap()),
        tools: vec![WorkspaceTool::ReadFile],
        tool_limits: Default::default(),
        write_limits: None,
        permission_mode: None,
        command: None,
        mcp_servers: Vec::new(),
        context_window: Some(12_000),
        auto_compact: true,
        compact_threshold: 50,
        prompt_cache: true,
        prelude: tars_context::prelude::PreludeDefinition {
            agents_enabled: false,
            ..Default::default()
        },
        code_execution: None,
        tool_search: Default::default(),
    }
}

fn block(role: Role, text: String) -> ContextBlock {
    ContextBlock::text(causa::runtime::new_block_id(), role, text)
}

struct Run {
    bodies: Vec<Value>,
    system: Vec<ContextBlock>,
    earlier: Vec<ContextBlock>,
    seeded: Vec<ContextBlock>,
    request: BlockId,
    context: Context,
    removed: Vec<BlockId>,
    ranges: usize,
    records: Vec<HistoryRecord>,
}

fn seeded_brief(index: usize) -> ContextBlock {
    ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            format!("Seeded brief {index}. {}", "earlier work ".repeat(310)),
        ),
        BlockMeta::from_source(SUMMARY_SOURCE),
    )
}

async fn run(name: &str, provider: Provider, with_system: bool) -> Run {
    run_with(name, provider, with_system, false).await
}

async fn run_with(name: &str, provider: Provider, with_system: bool, chain: bool) -> Run {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("marker.txt"),
        format!("{}\n", "m".repeat(3_000)),
    )
    .unwrap();
    let mut replies = vec![
        Reply::Read("marker.txt"),
        Reply::Read("marker.txt"),
        Reply::Summary(BRIEF),
    ];
    if chain {
        replies.push(Reply::Summary(MERGED));
    }
    replies.push(Reply::Answer);
    let fixture = Fixture::new(name, replies, None);
    let system = if with_system {
        vec![
            block(Role::System, "You are the compaction wire fixture.".into()),
            block(Role::System, "Project rules: answer in one line.".into()),
        ]
    } else {
        Vec::new()
    };
    let seeded: Vec<ContextBlock> = if chain {
        (0..2).map(seeded_brief).collect()
    } else {
        Vec::new()
    };
    let earlier = vec![
        block(
            Role::User,
            "earlier question ".repeat(if chain { 120 } else { 620 }),
        ),
        block(Role::Assistant, "earlier answer".into()),
    ];
    let mut blocks = system.clone();
    blocks.extend(seeded.iter().cloned());
    blocks.extend(earlier.iter().cloned());
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().to_owned()));
    let session = host
        .create(PreparedCreate::persistent(
            definition(provider, &fixture.endpoint, root.path()),
            Context::from_blocks(blocks).unwrap(),
        ))
        .await
        .unwrap();
    let request = text_input(REQUEST);
    let request_id = request.id();
    let work = session
        .submit(SubmitRequest {
            request_key: "wire".into(),
            blocks: vec![request],
        })
        .unwrap()
        .work;
    let observation = session.wait(&work, Duration::from_secs(20)).await.unwrap();
    assert!(
        matches!(observation.state, WorkState::Finished(_)),
        "{name}: {:?} after {:?}",
        observation.state,
        fixture.requests.lock().unwrap()
    );
    session.wait_saved().await.unwrap();
    let bodies = fixture.bodies();
    let briefs = if chain { 2 } else { 1 };
    assert_eq!(bodies.len(), 3 + briefs, "{name}");
    let history = session.history();
    assert_eq!(history.len(), briefs, "{name}");
    let records: Vec<HistoryRecord> = history
        .iter()
        .map(|entry| session.read_history_record(&entry.record_id).unwrap())
        .collect();
    let record = &records[0];
    Run {
        bodies,
        system,
        earlier,
        seeded,
        request: request_id,
        context: session.read_materials().unwrap().context,
        removed: record
            .replacements
            .iter()
            .flat_map(|replacement| replacement.originals.iter().map(ContextBlock::id))
            .collect(),
        ranges: record.replacements.len(),
        records,
    }
}

fn without_cache_control(mut value: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.remove("cache_control");
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut value);
    value
}

fn system_prompt(provider: Provider, body: &Value) -> Value {
    let body = without_cache_control(body.clone());
    match provider {
        Provider::Anthropic => body.get("system").cloned().unwrap_or(Value::Null),
        Provider::OpenAiResponses => body.get("instructions").cloned().unwrap_or(Value::Null),
        _ => Value::Array(
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .take_while(|message| message["role"] == "system")
                .cloned()
                .collect(),
        ),
    }
}

fn items(provider: Provider, body: &Value) -> Vec<Value> {
    let body = without_cache_control(body.clone());
    let key = if provider == Provider::OpenAiResponses {
        "input"
    } else {
        "messages"
    };
    body[key].as_array().unwrap().clone()
}

fn without_instruction(mut items: Vec<Value>) -> Vec<Value> {
    let is_instruction = |value: &Value| value.to_string().contains("Prepare a continuation brief");
    let last = items.last_mut().expect("brief request items");
    if let Some(parts) = last.get_mut("content").and_then(Value::as_array_mut)
        && parts.len() > 1
        && parts.last().is_some_and(is_instruction)
        && !parts[..parts.len() - 1].iter().any(is_instruction)
    {
        parts.pop();
        return items;
    }
    assert!(is_instruction(last), "the instruction comes last: {last}");
    items.pop();
    items
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_be12_a_round_two_summary_keeps_the_request_and_the_next_round_renders() {
    let run = run("openai-chat", Provider::OpenAiChat, true).await;
    let blocks = run.context.blocks();
    assert_eq!(blocks.len(), 8, "{blocks:?}");
    assert!(matches!(blocks[2].content(), BlockContent::ToolChange(_)));
    assert_eq!(blocks[3].meta().source.as_deref(), Some(SUMMARY_SOURCE));
    assert_eq!(blocks[4].id(), run.request);
    assert!(matches!(blocks[5].content(), BlockContent::ToolCall(_)));
    assert!(matches!(blocks[6].content(), BlockContent::ToolResult(_)));
    let brief = serde_json::to_string(&blocks[3]).unwrap();
    assert!(brief.contains(BRIEF) && !brief.contains(REQUEST));
    assert_eq!(run.ranges, 2);
    assert_eq!(run.removed.len(), 6);
    assert_eq!(run.removed[..2], [run.earlier[0].id(), run.earlier[1].id()]);
    assert_eq!(run.removed[2], run.request);

    let round_two = run.bodies[3].to_string();
    assert!(
        round_two.find("Goal: finish the wire fixture").unwrap() < round_two.find(REQUEST).unwrap()
    );
    assert!(!round_two.contains("earlier question"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be25_and_be26_system_prompt_tools_and_brief_cut_render_across_three_protocols() {
    for (name, provider) in PROTOCOLS {
        let run = run(name, provider, true).await;
        assert_eq!(&run.context.blocks()[..2], &run.system[..], "{name}");
        for system in &run.system {
            assert!(!run.removed.contains(&system.id()), "{name}");
        }
        let (previous, brief, after) = (&run.bodies[1], &run.bodies[2], &run.bodies[3]);
        let prompt = system_prompt(provider, previous);
        assert!(
            prompt
                .to_string()
                .contains("You are the compaction wire fixture."),
            "{name}: {prompt}"
        );
        assert_eq!(prompt, system_prompt(provider, &run.bodies[0]), "{name}");
        assert_eq!(prompt, system_prompt(provider, brief), "{name}");
        assert_eq!(prompt, system_prompt(provider, after), "{name}");
        assert_eq!(
            without_cache_control(previous["tools"].clone()),
            without_cache_control(brief["tools"].clone()),
            "{name}"
        );
        assert_eq!(
            without_cache_control(previous["tools"].clone()),
            without_cache_control(after["tools"].clone()),
            "{name}"
        );
        assert_eq!(
            without_instruction(items(provider, brief)),
            items(provider, previous),
            "{name}"
        );
        assert_eq!(brief["model"], previous["model"], "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be25_a_context_without_system_blocks_renders_no_system_prompt_after_a_summary() {
    for (name, provider) in PROTOCOLS {
        let run = run(name, provider, false).await;
        for body in &run.bodies {
            match provider {
                Provider::Anthropic => assert!(body.get("system").is_none(), "{name}: {body}"),
                Provider::OpenAiResponses => {
                    assert!(body.get("instructions").is_none(), "{name}: {body}")
                }
                _ => assert!(
                    body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|message| message["role"] != "system"),
                    "{name}: {body}"
                ),
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_be13_a_chain_over_its_budget_is_merged_preserving_system_prompt_and_tools() {
    let provider = Provider::OpenAiChat;
    let run = run_with("openai-chat", provider, true, true).await;
    let kinds: Vec<RewriteKind> = run.records.iter().map(|record| record.kind).collect();
    assert_eq!(kinds, [RewriteKind::Summarize, RewriteKind::Merge]);

    let blocks = run.context.blocks();
    assert_eq!(blocks.len(), 8, "{blocks:?}");
    assert_eq!(&blocks[..2], &run.system[..]);
    assert!(matches!(blocks[2].content(), BlockContent::ToolChange(_)));
    assert_eq!(blocks[4].id(), run.request);
    let merged = serde_json::to_string(&blocks[3]).unwrap();
    assert!(merged.contains(MERGED));
    let merge = &run.records[1];
    for old in &run.seeded {
        assert!(merged.contains(&format!("recall id={}/{}", merge.record_id, old.id().0)));
    }
    for record in &run.records {
        for replacement in &record.replacements {
            for system in &run.system {
                assert!(!replacement.originals.iter().any(|b| b.id() == system.id()));
            }
        }
    }
    let originals = &merge.replacements[0].originals;
    assert_eq!(originals.len(), 4);
    assert_eq!(originals[..2], run.seeded[..]);

    let prompt = system_prompt(provider, &run.bodies[1]);
    for body in &run.bodies[3..] {
        assert_eq!(prompt, system_prompt(provider, body));
        assert_eq!(
            without_cache_control(run.bodies[1]["tools"].clone()),
            without_cache_control(body["tools"].clone()),
        );
    }

    let merge_request = run.bodies[3].to_string();
    assert!(merge_request.contains("merging the working briefs"));
    assert!(merge_request.contains("Seeded brief 1"));
    assert!(!merge_request.contains("earlier question"));
    let round_two = run.bodies[4].to_string();
    assert!(round_two.contains(MERGED));
    assert!(!round_two.contains("Seeded brief") && !round_two.contains(BRIEF));
    assert!(round_two.find(MERGED).unwrap() < round_two.find(REQUEST).unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_be27_transient_trimming_drops_middle_system_note_and_keeps_fixed_prefix_on_wire() {
    let (name, provider) = ("openai-chat", Provider::OpenAiChat);
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("marker.txt"), "marker-ok\n").unwrap();
    let fixture = Fixture::new(name, vec![Reply::Read("marker.txt"), Reply::Answer], None);
    let sys0 = block(Role::System, "You are the compaction wire fixture.".into());
    let sys1 = block(Role::System, "Project rules: answer in one line.".into());
    let earlier_user = block(Role::User, "earlier question ".repeat(600));
    let earlier_assistant = block(Role::Assistant, "earlier answer".into());
    let middle_note = block(
        Role::System,
        "repair note: earlier unpaired call removed".into(),
    );
    let blocks = vec![
        sys0.clone(),
        sys1.clone(),
        earlier_user.clone(),
        earlier_assistant,
        middle_note.clone(),
    ];

    let mut def = definition(provider, &fixture.endpoint, root.path());
    def.context_window = Some(2_000);
    def.max_output_tokens = Some(500);
    let host = SessionHost::new(None);
    let session = host
        .create(PreparedCreate::transient(
            def,
            Context::from_blocks(blocks).unwrap(),
        ))
        .await
        .unwrap();
    let request = text_input(REQUEST);
    let request_id = request.id();
    let work = session
        .submit(SubmitRequest {
            request_key: "be27-transient-wire".into(),
            blocks: vec![request],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&work, Duration::from_secs(20))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));

    let bodies = fixture.bodies();
    assert_eq!(bodies.len(), 2);
    for body in &bodies {
        let prompt_text = system_prompt(provider, body).to_string();
        assert!(
            prompt_text.contains("You are the compaction wire fixture.")
                && prompt_text.contains("Project rules: answer in one line.")
                && !prompt_text.contains("repair note")
        );
        let serialized = body.to_string();
        assert!(
            !serialized.contains("repair note")
                && !serialized.contains("earlier question")
                && serialized.contains(REQUEST)
                && serialized.contains("read_file")
                && !serialized.contains("\"recall\"")
        );
    }

    let baseline_fixture = Fixture::new(name, vec![Reply::Answer], None);
    let mut baseline_def = definition(provider, &baseline_fixture.endpoint, root.path());
    baseline_def.context_window = None;
    baseline_def.max_output_tokens = Some(500);
    let baseline_session = host
        .create(PreparedCreate::transient(
            baseline_def,
            Context::from_blocks(vec![sys0, sys1]).unwrap(),
        ))
        .await
        .unwrap();
    let baseline_work = baseline_session
        .submit(SubmitRequest {
            request_key: "be27-baseline".into(),
            blocks: vec![text_input(REQUEST)],
        })
        .unwrap()
        .work;
    assert!(matches!(
        baseline_session
            .wait(&baseline_work, Duration::from_secs(20))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    assert_eq!(
        system_prompt(provider, &bodies[0]),
        system_prompt(provider, &baseline_fixture.bodies()[0]),
    );

    let final_blocks = session.read_materials().unwrap().context;
    for id in [earlier_user.id(), middle_note.id(), request_id] {
        assert!(final_blocks.blocks().iter().any(|b| b.id() == id));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn round_zero_large_work_input_preserves_prior_turn_prefix_on_wire() {
    const LARGE_U2_MARKER: &str = "round-two-large-input-marker";
    let (name, provider) = ("openai-chat", Provider::OpenAiChat);
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        name,
        vec![Reply::Answer, Reply::Summary(BRIEF), Reply::Answer],
        None,
    );
    let sys0 = block(Role::System, "You are the compaction wire fixture.".into());
    let sys1 = block(Role::System, "Project rules: answer in one line.".into());
    let earlier_u = block(Role::User, "earlier question ".repeat(620));
    let earlier_a = block(Role::Assistant, "earlier answer".into());

    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().to_owned()));
    let session = host
        .create(PreparedCreate::persistent(
            definition(provider, &fixture.endpoint, root.path()),
            Context::from_blocks(vec![sys0.clone(), sys1.clone(), earlier_u, earlier_a]).unwrap(),
        ))
        .await
        .unwrap();

    let turn1 = session
        .submit(SubmitRequest {
            request_key: "turn-1".into(),
            blocks: vec![text_input("Turn 1 short question.")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&turn1, Duration::from_secs(20))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_saved().await.unwrap();
    assert!(session.history().is_empty());

    let u2 = text_input(format!("{LARGE_U2_MARKER} {}", "x".repeat(8_000)));
    let u2_id = u2.id();
    let turn2 = session
        .submit(SubmitRequest {
            request_key: "turn-2".into(),
            blocks: vec![u2],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&turn2, Duration::from_secs(20))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_saved().await.unwrap();

    let bodies = fixture.bodies();
    assert_eq!(bodies.len(), 3);
    let (turn1_body, brief_body, turn2_body) = (&bodies[0], &bodies[1], &bodies[2]);
    let brief_serialized = brief_body.to_string();
    assert!(
        !brief_serialized.contains(LARGE_U2_MARKER)
            && !brief_serialized.contains("request still in progress")
    );
    assert_eq!(
        system_prompt(provider, brief_body),
        system_prompt(provider, turn1_body),
    );
    assert_eq!(
        without_cache_control(brief_body["tools"].clone()),
        without_cache_control(turn1_body["tools"].clone()),
    );

    let turn1_items = items(provider, turn1_body);
    let brief_items = without_instruction(items(provider, brief_body));
    assert_eq!(brief_items.len(), turn1_items.len() + 1);
    assert_eq!(brief_items[..turn1_items.len()], turn1_items[..]);
    assert!(
        brief_items
            .last()
            .unwrap()
            .to_string()
            .contains("checked workspace")
    );

    let turn2_serialized = turn2_body.to_string();
    assert!(
        turn2_serialized.find(BRIEF).unwrap() < turn2_serialized.find(LARGE_U2_MARKER).unwrap()
    );
    assert!(!turn2_serialized.contains("earlier question"));

    let final_context = session.read_materials().unwrap().context;
    let final_blocks = final_context.blocks();
    assert_eq!(final_blocks.len(), 6);
    assert_eq!(&final_blocks[..2], &[sys0, sys1]);
    assert!(matches!(
        final_blocks[2].content(),
        BlockContent::ToolChange(_)
    ));
    assert_eq!(
        final_blocks[3].meta().source.as_deref(),
        Some(SUMMARY_SOURCE)
    );
    assert_eq!(final_blocks[4].id(), u2_id);
}

fn read_tool_pair(path: &str, body_bytes: usize, marker: &str) -> (ContextBlock, ContextBlock) {
    let call_id = causa::runtime::new_block_id();
    let call = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(causa::kernel::ToolCallPayload::new(
            "read_file",
            serde_json::json!({ "path": path, "start_line": 1, "max_lines": 100 }),
        )),
        BlockMeta::default(),
    );
    let result = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(causa::kernel::ToolResultPayload::new(
            call_id,
            causa::kernel::ToolResultStatus::Succeeded,
            causa::kernel::ToolOutput::new(serde_json::json!({
                "path": path,
                "start_line": 1,
                "end_line": 100,
                "text": format!("{marker} {}", "m".repeat(body_bytes)),
            })),
        )),
        BlockMeta::default(),
    );
    (call, result)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_mc09_hot_and_cold_micro_compaction_on_wire() {
    let (name, provider) = ("openai-chat", Provider::OpenAiChat);

    // 1. Hot-cache micro-compaction -> recall -> subsequent Summarize.
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(
        name,
        vec![
            Reply::RecallFirstCleared,
            Reply::Answer,
            Reply::Summary(BRIEF),
            Reply::Answer,
        ],
        None,
    );
    let mut def = definition(provider, &fixture.endpoint, root.path());
    def.context_window = Some(10_000);
    def.compact_threshold = 70;

    let mut blocks = vec![
        block(
            Role::System,
            "You are the micro-compaction wire fixture.".into(),
        ),
        block(Role::User, "read four files".into()),
    ];
    for idx in 0..4 {
        let (call, result) = read_tool_pair(
            &format!("src/wire_{idx}.rs"),
            4_800,
            &format!("MC09_HOT_ORIGINAL_{idx}"),
        );
        blocks.push(call);
        blocks.push(result);
    }
    blocks.push(block(Role::Assistant, "done reading".into()));

    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().to_owned()));
    let session = host
        .create(PreparedCreate::persistent(
            def,
            Context::from_blocks(blocks).unwrap(),
        ))
        .await
        .unwrap();

    let turn1 = session
        .submit(SubmitRequest {
            request_key: "mc09-hot-turn".into(),
            blocks: vec![text_input("Recall the first read output and answer.")],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&turn1, Duration::from_secs(20))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_saved().await.unwrap();
    assert_eq!(session.history().len(), 1);
    assert_eq!(session.history()[0].kind, RewriteKind::MicroCompact);

    let turn2 = session
        .submit(SubmitRequest {
            request_key: "mc09-hot-summarize-turn".into(),
            blocks: vec![text_input(format!("Summarize now {}", "s".repeat(22_000)))],
        })
        .unwrap()
        .work;
    assert!(matches!(
        session
            .wait(&turn2, Duration::from_secs(20))
            .await
            .unwrap()
            .state,
        WorkState::Finished(_)
    ));
    session.wait_saved().await.unwrap();

    let history = session.history();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].kind, RewriteKind::MicroCompact);
    assert_eq!(history[1].kind, RewriteKind::Summarize);

    let bodies = fixture.bodies();
    assert_eq!(bodies.len(), 4);
    let r0_str = bodies[0].to_string();
    assert!(
        r0_str.contains("[cleared tool_result:")
            && r0_str.contains("recall id=")
            && !r0_str.contains("MC09_HOT_ORIGINAL_0")
    );
    assert!(bodies[1].to_string().contains("MC09_HOT_ORIGINAL_0"));
    assert!(
        bodies[2]
            .to_string()
            .contains("Prepare a continuation brief")
    );
    assert!(bodies[3].to_string().contains(BRIEF));
    host.close(&session.target(), tars_app::application::ClosePolicy::Save)
        .await
        .unwrap();
}
