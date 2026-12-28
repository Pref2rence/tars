use super::support::*;
use crate::application::{
    AssemblyError, CredentialUnavailableReason, SaveStatus, SessionHost, SpawnAgentRequest,
};
use causa::kernel::{
    CacheDirective, CallControl, ContentPart, ModelGateway, ModelInvokeError, ModelItem,
    ModelOutput, ModelRequest, ModelResponse, ModelStopReason, ModelUsage, Role, SealedPart,
};
use std::sync::{Arc, Mutex};
use tars_execution::events::AgentInteraction;
use tars_kernel::definition::{
    ChildNarrowingRequest, DefinitionError, ModelSwitchTarget, Provider, SessionModelOverride,
    Temperature,
};

#[derive(Clone, Debug)]
struct RecordedCall {
    agent: String,
    model: String,
    max_tokens: Option<u32>,
    cache: CacheDirective,
    frame_blocks: usize,
}

struct RecordingSwitchGateway {
    agent: String,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    prompt_tokens: usize,
    entered: Option<Arc<Notify>>,
    release: Option<Arc<Notify>>,
    gate_armed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl ModelGateway for RecordingSwitchGateway {
    async fn invoke(
        &self,
        request: &ModelRequest,
        _: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        self.calls.lock().unwrap().push(RecordedCall {
            agent: self.agent.clone(),
            model: request.model.0.clone(),
            max_tokens: request.generation.max_tokens,
            cache: request.cache,
            frame_blocks: request.frame.blocks.len(),
        });
        if self
            .gate_armed
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            if let Some(entered) = &self.entered {
                entered.notify_one();
            }
            if let Some(release) = &self.release {
                release.notified().await;
            }
        }
        let mut output = ModelOutput::new(
            ModelResponse {
                items: vec![ModelItem::text(format!("reply from {}", request.model.0))],
            },
            ModelStopReason::EndTurn,
        );
        output.usage = Some(ModelUsage::new(self.prompt_tokens, 25));
        Ok(output)
    }
}

fn sealed_part(thought: &str) -> ContentPart {
    ContentPart::Sealed(SealedPart::new(
        "anthropic_messages",
        serde_json::json!({"type": "thinking", "thinking": thought, "signature": "sig"}),
    ))
}

fn anthropic_target(profile: Option<&str>, model: &str) -> ModelSwitchTarget {
    ModelSwitchTarget {
        profile: profile.map(str::to_owned),
        provider: Provider::Anthropic,
        model: model.to_owned(),
        endpoint: None,
        credential: CredentialRef::Environment("TARS_UNUSED_FIXTURE".into()),
        max_output_tokens: Some(4096),
        reasoning_effort: Some("medium".into()),
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: Some(Temperature::new(0.4).unwrap()),
        extra_body: serde_json::Map::new(),
        extra_tools: Default::default(),
        web_search: None,
        context_window: Some(200_000),
        prompt_cache: false,
        max_model_attempts: Some(2),
        render_options: serde_json::Map::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w3_01_validation_credential_failure_and_lifecycle_gates_have_zero_side_effects() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let gw = Arc::new(RecordingSwitchGateway {
        agent: "main".into(),
        calls: calls.clone(),
        prompt_tokens: 100,
        entered: Some(entered.clone()),
        release: Some(release.clone()),
        gate_armed: std::sync::atomic::AtomicBool::new(false),
    });
    host.set_test_agent_gateway(Some(Arc::new(move |agent, def| {
        if agent == "main"
            && def.credential == CredentialRef::Environment("TARS_UNUSED_FIXTURE".into())
        {
            Some(gw.clone())
        } else {
            None
        }
    })));

    let base_def = definition();
    let session = host
        .create(PreparedCreate::persistent(base_def.clone(), Context::new()))
        .await
        .unwrap();
    let id = session.target().conversation_id().clone();
    assert_eq!(session.definition(), base_def);
    assert_eq!(session.effective_definition().as_ref(), Some(&base_def));
    assert_eq!(session.active_profile(), None);

    // 1. Validation failures leave state completely untouched.
    let mut bad_blank = anthropic_target(Some("claude"), "   ");
    assert!(matches!(
        session.switch_model(bad_blank.clone()),
        Err(ApplicationError::Definition(DefinitionError::BlankModel))
    ));
    bad_blank.model = "claude-sonnet".into();
    bad_blank.profile = Some("\n".into());
    assert!(matches!(
        session.switch_model(bad_blank),
        Err(ApplicationError::Definition(
            DefinitionError::InvalidProfile
        ))
    ));
    assert_eq!(session.effective_definition().as_ref(), Some(&base_def));
    assert_eq!(session.active_profile(), None);

    // 2. Credential resolution failure (missing store / env var) has zero side effects.
    let mut missing_cred = anthropic_target(Some("claude"), "claude-sonnet");
    missing_cred.credential = CredentialRef::Store("missing-key".into());
    assert!(matches!(
        session.switch_model(missing_cred),
        Err(ApplicationError::Assembly(
            AssemblyError::CredentialUnavailable(CredentialUnavailableReason::StoreDisabled { .. })
        ))
    ));
    assert_eq!(session.effective_definition().as_ref(), Some(&base_def));
    assert_eq!(session.active_profile(), None);
    assert!(matches!(
        session.status().save,
        SaveStatus::Saved { revision: 1, .. }
    ));

    // 3. Busy turn rejects switch_model without disrupting the turn.
    let gw_busy = Arc::new(RecordingSwitchGateway {
        agent: "main".into(),
        calls: calls.clone(),
        prompt_tokens: 100,
        entered: Some(entered.clone()),
        release: Some(release.clone()),
        gate_armed: std::sync::atomic::AtomicBool::new(true),
    });
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    assert_eq!(session.effective_definition(), None);
    assert_eq!(session.active_profile(), None);
    assert!(matches!(
        session.switch_model(anthropic_target(Some("claude"), "claude-sonnet")),
        Err(ApplicationError::Closed)
    ));

    // Reopen with gate-armed gateway and test Busy + Forking + SaveBlocked rejections.
    let host2 = SessionHost::new(Some(store.path().into()));
    let gw_busy_clone = gw_busy.clone();
    host2.set_test_agent_gateway(Some(Arc::new(move |agent, _| {
        (agent == "main").then(|| gw_busy_clone.clone() as Arc<dyn ModelGateway>)
    })));
    let reopened = host2.open(id.clone()).await.unwrap();

    let _receipt = reopened.submit(request("busy-turn")).unwrap();
    entered.notified().await;
    assert!(matches!(
        reopened.switch_model(anthropic_target(Some("claude"), "claude-sonnet")),
        Err(ApplicationError::Session(
            tars_execution::session::SessionError::Busy { .. }
        ))
    ));
    assert_eq!(reopened.effective_definition().as_ref(), Some(&base_def));
    release.notify_one();
    reopened.wait_saved().await.unwrap();

    // Active compaction/rewind/fork/save-blocked flags on Entry reject switch_model.
    {
        let mut st = reopened.entry.lock();
        st.compacting = true;
    }
    assert!(matches!(
        reopened.switch_model(anthropic_target(Some("claude"), "claude-sonnet")),
        Err(ApplicationError::Compacting)
    ));
    {
        let mut st = reopened.entry.lock();
        st.compacting = false;
        st.rewinding = true;
    }
    assert!(matches!(
        reopened.switch_model(anthropic_target(Some("claude"), "claude-sonnet")),
        Err(ApplicationError::RewindBlocked(_))
    ));
    {
        let mut st = reopened.entry.lock();
        st.rewinding = false;
        st.forking = 1;
    }
    assert!(matches!(
        reopened.switch_model(anthropic_target(Some("claude"), "claude-sonnet")),
        Err(ApplicationError::ForkNotReady(_))
    ));
    {
        let mut st = reopened.entry.lock();
        st.forking = 0;
        st.save = SaveStatus::SaveBlocked {
            error: tars_store_sqlite::StoreError::PendingCommit.into(),
            commit_id: "c".into(),
            material_version: reopened.entry.version(&st),
        };
    }
    assert!(matches!(
        reopened.switch_model(anthropic_target(Some("claude"), "claude-sonnet")),
        Err(ApplicationError::SaveBlocked(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w3_02_runtime_slot_compaction_transient_trim_usage_repair_and_spawn_agent() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = calls.clone();
    host.set_test_agent_gateway(Some(Arc::new(move |agent, def| {
        Some(Arc::new(RecordingSwitchGateway {
            agent: agent.to_owned(),
            calls: calls_ref.clone(),
            prompt_tokens: if def.model == "gpt-4o-mini" {
                5000
            } else {
                120
            },
            entered: None,
            release: None,
            gate_armed: std::sync::atomic::AtomicBool::new(false),
        }))
    })));

    let mut base_def = definition();
    base_def.model = "gpt-4o-mini".into();
    base_def.context_window = Some(100_000);
    base_def.max_output_tokens = Some(1024);

    let initial_ctx = Context::from_blocks(vec![
        text_input("turn 1 ".to_owned() + &"x".repeat(300)),
        ContextBlock::text(
            BlockId::new(uuid::Uuid::now_v7()),
            Role::Assistant,
            "reply 1 ".to_owned() + &"y".repeat(300),
        ),
    ])
    .unwrap();
    let session = host
        .create(PreparedCreate::persistent(base_def.clone(), initial_ctx))
        .await
        .unwrap();
    let id = session.target().conversation_id().clone();

    // Turn 1 uses initial model and records prompt tokens + 1 cumulative call.
    session.submit(request("turn-1")).unwrap();
    session.wait_saved().await.unwrap();
    assert_eq!(
        session.context_breakdown().unwrap().upstream_prompt_tokens,
        Some(5000)
    );
    assert_eq!(
        session
            .session_usage()
            .unwrap()
            .conversation
            .calls
            .succeeded,
        1
    );

    // Switch to Anthropic model with different window, max_tokens, and prompt_cache = false.
    let target = anthropic_target(Some("claude"), "claude-sonnet-4-5");
    let outcome = session.switch_model(target.clone()).unwrap();
    assert!(outcome.changed);
    assert_eq!(outcome.previous_model, "gpt-4o-mini");
    assert_eq!(outcome.previous_provider, Provider::OpenAiChat);
    assert_eq!(outcome.current_model, "claude-sonnet-4-5");
    assert_eq!(outcome.current_provider, Provider::Anthropic);
    session.wait_saved().await.unwrap();

    // Single-turn UsageTracker reset on cross-model switch; cumulative UsageHub preserved.
    let breakdown = session.context_breakdown().unwrap();
    assert_eq!(breakdown.upstream_prompt_tokens, None);
    assert_eq!(breakdown.context_window, Some(200_000));
    assert_eq!(
        session
            .session_usage()
            .unwrap()
            .conversation
            .calls
            .succeeded,
        1
    );
    assert_eq!(session.definition().model, "gpt-4o-mini");
    assert_eq!(
        session.effective_definition().unwrap().model,
        "claude-sonnet-4-5"
    );
    assert_eq!(session.active_profile().as_deref(), Some("claude"));

    // Turn 2 uses new gateway/model/generation/cache settings; cumulative calls = 2.
    session.submit(request("turn-2")).unwrap();
    session.wait_saved().await.unwrap();
    {
        let recorded = calls.lock().unwrap();
        let turn2 = recorded.last().unwrap();
        assert_eq!(turn2.model, "claude-sonnet-4-5");
        assert_eq!(turn2.max_tokens, Some(4096));
        assert_eq!(turn2.cache, CacheDirective::None);
    }
    assert_eq!(
        session
            .session_usage()
            .unwrap()
            .conversation
            .calls
            .succeeded,
        2
    );

    // Manual compaction uses updated CompactionRuntime model/max_tokens/cache.
    session.compact().await.unwrap();
    session.wait_saved().await.unwrap();
    {
        let recorded = calls.lock().unwrap();
        let compact_call = recorded.last().unwrap();
        assert_eq!(compact_call.model, "claude-sonnet-4-5");
        assert_eq!(compact_call.max_tokens, Some(4096));
        assert_eq!(compact_call.cache, CacheDirective::None);
    }

    // Repair inspection uses effective_definition() without error.
    let repair_insp = session.inspect_repair(None).unwrap();
    assert!(repair_insp.diagnosis.issues.is_empty());

    // spawn_agent inherits effective_definition() (switched model/provider).
    let child_rec = session
        .spawn_agent(SpawnAgentRequest {
            caller_agent_id: id.as_str().to_owned(),
            caller_operation_id: None,
            source_block_id: None,
            name: "child-worker".into(),
            preset_name: None,
            interaction: AgentInteraction::SingleWork,
            on_parent_complete: tars_execution::events::OnParentComplete::Cancel,
            role_prompt: None,
            prompt: "check inherited model".into(),
            narrowing: ChildNarrowingRequest::default(),
            max_rounds: None,
            timeout_secs: Some(10),
            coalesce_key: None,
        })
        .await
        .unwrap();
    let child_out = session
        .wait_agent_operation(&child_rec.operation_id)
        .await
        .unwrap();
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();
    assert_eq!(
        child_out.status,
        tars_execution::events::OperationStatus::Completed
    );
    {
        let recorded = calls.lock().unwrap();
        let child_call = recorded
            .iter()
            .rev()
            .find(|c| c.agent == "child-worker")
            .expect("child model call");
        assert_eq!(child_call.model, "claude-sonnet-4-5");
        assert_eq!(child_call.max_tokens, Some(4096));
    }

    // Transient session: switching from context_window=None to small window activates TransientTrimPreparer.
    let mut transient_def = definition();
    transient_def.model = "transient-initial".into();
    transient_def.context_window = None;
    let transient_ctx = Context::from_blocks(vec![
        text_input("block1 ".to_owned() + &"a".repeat(600)),
        ContextBlock::text(
            BlockId::new(uuid::Uuid::now_v7()),
            Role::Assistant,
            "block2 ".to_owned() + &"b".repeat(600),
        ),
        text_input("block3 ".to_owned() + &"c".repeat(600)),
        ContextBlock::text(
            BlockId::new(uuid::Uuid::now_v7()),
            Role::Assistant,
            "block4 ".to_owned() + &"d".repeat(600),
        ),
    ])
    .unwrap();
    let transient = host
        .create(PreparedCreate::transient(transient_def, transient_ctx))
        .await
        .unwrap();
    let mut small_window_target =
        SessionModelOverride::from_definition(None, &transient.definition());
    small_window_target.model = "transient-small".into();
    small_window_target.context_window = Some(400);
    small_window_target.max_output_tokens = Some(100);
    assert!(transient.switch_model(small_window_target).unwrap().changed);
    let receipt = transient.submit(request("trim-turn")).unwrap();
    let obs = transient
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(matches!(obs.state, WorkState::Finished(_)));
    transient.wait_settled().await.unwrap();
    let recorded = calls.lock().unwrap();
    let trim_call = recorded.last().unwrap();
    assert_eq!(trim_call.model, "transient-small");
    // Full pre-reply context has 4 history blocks + 1 submitted input + 1 ToolChange + 1 S3
    // `[model-change]` reminder (= 7 blocks); transient trim drops the oldest 2 blocks -> 5.
    let total_context_blocks = transient.read_materials().unwrap().context.blocks().len();
    assert!(
        trim_call.frame_blocks < total_context_blocks - 1,
        "expected transient trim to drop blocks from {} pre-reply blocks, got {}",
        total_context_blocks - 1,
        trim_call.frame_blocks
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w3_03_cross_model_strips_sealed_resets_effort_noop_and_normalizes_back() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    host.set_test_gateway(Some(Arc::new(RecordingSwitchGateway {
        agent: "main".into(),
        calls: Arc::new(Mutex::new(Vec::new())),
        prompt_tokens: 50,
        entered: None,
        release: None,
        gate_armed: std::sync::atomic::AtomicBool::new(false),
    })));

    let mut base_def = definition();
    base_def.provider = Provider::Anthropic;
    base_def.model = "claude-sonnet".into();
    base_def.max_output_tokens = Some(2048);
    base_def.reasoning_effort = Some("medium".into());

    let ctx = Context::from_blocks(vec![
        text_input("hello"),
        // Pure thinking block -> should be dropped on cross-model switch.
        ContextBlock::new(
            BlockId::new(uuid::Uuid::now_v7()),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![sealed_part("pure thought")],
            },
            BlockMeta::default(),
        ),
        // Mixed thinking + text block -> thinking stripped, text preserved.
        ContextBlock::new(
            BlockId::new(uuid::Uuid::now_v7()),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![
                    sealed_part("mixed thought"),
                    ContentPart::Text(causa::kernel::TextPayload("visible answer".into())),
                ],
            },
            BlockMeta::default(),
        ),
    ])
    .unwrap();
    let session = host
        .create(PreparedCreate::persistent(base_def.clone(), ctx))
        .await
        .unwrap();
    let id = session.target().conversation_id().clone();
    session.set_reasoning_effort(Some("high".into())).unwrap();
    session.wait_saved().await.unwrap();
    assert_eq!(session.reasoning_effort().as_deref(), Some("high"));

    // No-op switch returns changed=false, does not bump revision or clear reasoning_effort.
    let noop_target = ModelSwitchTarget::from_definition(None, &base_def);
    let noop = session.switch_model(noop_target).unwrap();
    assert!(!noop.changed);
    assert_eq!(noop.stripped_sealed_blocks, 0);
    assert_eq!(session.reasoning_effort().as_deref(), Some("high"));
    let rev_before = match session.status().save {
        SaveStatus::Saved { revision, .. } => revision,
        other => panic!("expected Saved, got {other:?}"),
    };

    // Cross-model switch to OpenAI strips 2 sealed blocks, drops pure thinking block, resets effort.
    let openai_target = ModelSwitchTarget {
        profile: Some("openai".into()),
        provider: Provider::OpenAiResponses,
        model: "gpt-5".into(),
        endpoint: None,
        credential: CredentialRef::Environment("TARS_UNUSED_FIXTURE".into()),
        max_output_tokens: Some(4096),
        reasoning_effort: Some("low".into()),
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: serde_json::Map::new(),
        extra_tools: Default::default(),
        web_search: None,
        context_window: Some(128_000),
        prompt_cache: true,
        max_model_attempts: None,
        render_options: serde_json::Map::new(),
    };
    let switched = session.switch_model(openai_target).unwrap();
    assert!(switched.changed);
    assert_eq!(switched.previous_provider, Provider::Anthropic);
    assert_eq!(switched.previous_model, "claude-sonnet");
    assert_eq!(switched.current_provider, Provider::OpenAiResponses);
    assert_eq!(switched.current_model, "gpt-5");
    assert_eq!(switched.stripped_sealed_blocks, 2);
    assert_eq!(session.reasoning_effort().as_deref(), Some("low"));
    session.wait_saved().await.unwrap();

    let rev_after = match session.status().save {
        SaveStatus::Saved { revision, .. } => revision,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert_eq!(rev_after, rev_before + 1, "single atomic commit");

    let materials = session.read_materials().unwrap();
    assert_eq!(materials.context.blocks().len(), 2);
    assert!(
        materials
            .context
            .blocks()
            .iter()
            .all(|b| !tars_context::compact::sealed::has_sealed(b))
    );
    assert!(matches!(
        materials.context.blocks()[1].content(),
        BlockContent::Message { parts, .. } if parts.len() == 1
    ));

    // Switch back to original SessionDefinition (profile=None) -> normalizes model_override to None!
    let back_target = ModelSwitchTarget::from_definition(None, &base_def);
    let back = session.switch_model(back_target).unwrap();
    assert!(back.changed);
    assert_eq!(session.reasoning_effort().as_deref(), Some("medium"));
    assert_eq!(session.active_profile(), None);
    session.wait_saved().await.unwrap();

    let insp = host.inspect(&id).await.unwrap();
    assert_eq!(insp.model_override, None);
    assert_eq!(insp.effective_definition(), base_def);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w3_04_reopen_fork_list_and_inspect_preserve_effective_model_without_credentials() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = calls.clone();
    host.set_test_agent_gateway(Some(Arc::new(move |agent, _| {
        Some(Arc::new(RecordingSwitchGateway {
            agent: agent.to_owned(),
            calls: calls_ref.clone(),
            prompt_tokens: 40,
            entered: None,
            release: None,
            gate_armed: std::sync::atomic::AtomicBool::new(false),
        }))
    })));

    let base_def = definition();
    let session = host
        .create(PreparedCreate::persistent(base_def.clone(), Context::new()))
        .await
        .unwrap();
    let id = session.target().conversation_id().clone();

    let mut target = anthropic_target(Some("claude-prod"), "claude-opus-4");
    target.credential = CredentialRef::Environment("TARS_MISSING_AT_INSPECT".into());
    assert!(session.switch_model(target.clone()).unwrap().changed);
    session.wait_saved().await.unwrap();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // Lock-free list() and inspect() work without credentials and expose effective_definition().
    let ro_host = SessionHost::new(Some(store.path().into()));
    let listed = ro_host.list().await.unwrap();
    assert_eq!(listed.len(), 1);
    let summary = listed[0].record.as_ref().unwrap();
    assert_eq!(summary.definition, base_def);
    assert_eq!(summary.model_override.as_ref(), Some(&target));
    assert_eq!(summary.effective_definition().model, "claude-opus-4");
    assert_eq!(summary.effective_definition().provider, Provider::Anthropic);

    let insp = ro_host.inspect(&id).await.unwrap();
    assert_eq!(insp.definition, base_def);
    assert_eq!(insp.model_override.as_ref(), Some(&target));
    assert_eq!(insp.effective_definition().model, "claude-opus-4");
    assert_eq!(insp.context_usage.context_window, Some(200_000));

    // Fork preserves model_override and active_profile.
    let forked_id = ro_host.fork(id.clone(), None).await.unwrap();
    let forked_insp = ro_host.inspect(&forked_id).await.unwrap();
    assert_eq!(forked_insp.model_override.as_ref(), Some(&target));
    assert_eq!(forked_insp.effective_definition().model, "claude-opus-4");

    // Reopen uses persisted model_override on subsequent turns.
    let host2 = SessionHost::new(Some(store.path().into()));
    let calls_ref2 = calls.clone();
    host2.set_test_agent_gateway(Some(Arc::new(move |agent, _| {
        Some(Arc::new(RecordingSwitchGateway {
            agent: agent.to_owned(),
            calls: calls_ref2.clone(),
            prompt_tokens: 40,
            entered: None,
            release: None,
            gate_armed: std::sync::atomic::AtomicBool::new(false),
        }))
    })));
    let reopened = host2.open(id).await.unwrap();
    assert_eq!(reopened.definition(), base_def);
    assert_eq!(reopened.active_profile().as_deref(), Some("claude-prod"));
    assert_eq!(
        reopened.effective_definition().unwrap().model,
        "claude-opus-4"
    );
    reopened.submit(request("after-reopen")).unwrap();
    reopened.wait_saved().await.unwrap();
    assert_eq!(calls.lock().unwrap().last().unwrap().model, "claude-opus-4");
}
