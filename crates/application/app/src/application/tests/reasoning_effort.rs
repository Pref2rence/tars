use super::support::*;
use causa::kernel::{
    CallControl, ModelGateway, ModelInvokeError, ModelItem, ModelOutput, ModelRequest,
    ModelResponse, ModelStopReason,
};
use std::sync::{Arc, Mutex};
use tars_kernel::definition::DefinitionError;

#[derive(Clone, Debug)]
struct CapturedRequest {
    reasoning_effort: Option<String>,
    thinking: Option<serde_json::Value>,
}

struct RecordingGateway {
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    entered: Option<Arc<Notify>>,
    release: Option<Arc<Notify>>,
    gate_armed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl ModelGateway for RecordingGateway {
    async fn invoke(
        &self,
        request: &ModelRequest,
        _: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        self.captured.lock().unwrap().push(CapturedRequest {
            reasoning_effort: request.generation.reasoning_effort.clone(),
            thinking: request.generation.extra_body.get("thinking").cloned(),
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
        Ok(ModelOutput::new(
            ModelResponse {
                items: vec![ModelItem::text("Summary text")],
            },
            ModelStopReason::EndTurn,
        ))
    }
}

fn anthropic_definition(default_effort: Option<&str>) -> SessionDefinition {
    let mut def = definition();
    def.provider = Provider::Anthropic;
    def.max_output_tokens = Some(4096);
    def.reasoning_effort = default_effort.map(str::to_owned);
    def.context_window = Some(200_000);
    def
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn du07_runtime_reasoning_effort_persists_survives_compact_and_blocks_unsaved_fork() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let captured = Arc::new(Mutex::new(Vec::new()));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let gw = Arc::new(RecordingGateway {
        captured: captured.clone(),
        entered: Some(entered.clone()),
        release: Some(release.clone()),
        gate_armed: std::sync::atomic::AtomicBool::new(false),
    });
    host.set_test_gateway(Some(gw.clone()));

    let session = host
        .create(PreparedCreate::persistent(
            anthropic_definition(Some("medium")),
            Context::from_blocks(vec![
                text_input("turn 1 ".to_owned() + &"a".repeat(250)),
                ContextBlock::text(
                    BlockId::new(uuid::Uuid::now_v7()),
                    causa::kernel::Role::Assistant,
                    "reply 1 ".to_owned() + &"b".repeat(250),
                ),
            ])
            .unwrap(),
        ))
        .await
        .unwrap();
    let id = session.target().conversation_id().clone();
    assert_eq!(session.reasoning_effort().as_deref(), Some("medium"));
    assert_eq!(
        session.definition().reasoning_effort.as_deref(),
        Some("medium")
    );

    // Invalid blank or control-character effort values are rejected.
    for bad in ["", "   ", "high\n", "low\x07"] {
        assert!(matches!(
            session.set_reasoning_effort(Some(bad.into())),
            Err(ApplicationError::Definition(
                DefinitionError::InvalidReasoningEffort
            ))
        ));
    }
    assert_eq!(session.reasoning_effort().as_deref(), Some("medium"));

    // Update effort while idle -> saves & persists; SessionDefinition stays immutable.
    assert_eq!(
        session
            .set_reasoning_effort(Some("high".into()))
            .unwrap()
            .as_deref(),
        Some("high")
    );
    session.wait_saved().await.unwrap();
    assert_eq!(
        session.definition().reasoning_effort.as_deref(),
        Some("medium")
    );

    // Run compact() -> commit_materials MUST preserve runtime reasoning_effort!
    session.compact().await.unwrap();
    session.wait_saved().await.unwrap();
    assert_eq!(session.reasoning_effort().as_deref(), Some("high"));

    // Close & reopen -> runtime override retained, SessionDefinition unchanged.
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    assert_eq!(session.reasoning_effort(), None);
    assert!(matches!(
        session.set_reasoning_effort(Some("low".into())),
        Err(ApplicationError::Closed)
    ));

    let reopened = host.open(id.clone()).await.unwrap();
    assert_eq!(reopened.reasoning_effort().as_deref(), Some("high"));
    assert_eq!(
        reopened.definition().reasoning_effort.as_deref(),
        Some("medium")
    );

    // Setting effort during an active turn marks state uncommitted (blocks fork until saved)
    // and flushes automatically once the turn save completes.
    gw.gate_armed
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let receipt = reopened.submit(request("busy-turn")).unwrap();
    entered.notified().await;
    assert_eq!(
        reopened
            .set_reasoning_effort(Some("xhigh".into()))
            .unwrap()
            .as_deref(),
        Some("xhigh")
    );
    // While turn is active, fork is rejected.
    assert!(matches!(
        host.fork(id.clone(), None).await,
        Err(ApplicationError::ForkNotReady(_))
    ));
    release.notify_one();
    finished(&reopened, &receipt.work).await;
    reopened.wait_saved().await.unwrap();

    // Resetting to None restores definition default ("medium").
    assert_eq!(
        reopened.set_reasoning_effort(None).unwrap().as_deref(),
        Some("medium")
    );
    reopened.wait_saved().await.unwrap();
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let reopened2 = host.open(id).await.unwrap();
    assert_eq!(reopened2.reasoning_effort().as_deref(), Some("medium"));
    host.close(&reopened2.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn du08_per_work_anthropic_thinking_and_compaction_brief_stripping() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let captured = Arc::new(Mutex::new(Vec::new()));
    let gw = Arc::new(RecordingGateway {
        captured: captured.clone(),
        entered: None,
        release: None,
        gate_armed: std::sync::atomic::AtomicBool::new(false),
    });
    host.set_test_gateway(Some(gw));

    // 1. Auto-mapping without explicit extra_body.thinking
    let session = host
        .create(PreparedCreate::persistent(
            anthropic_definition(None),
            Context::default(),
        ))
        .await
        .unwrap();

    // Default None: no thinking field
    let long_input = |tag: &str| SubmitRequest {
        request_key: tag.into(),
        blocks: vec![text_input(format!("{tag}: {}", "z".repeat(200)))],
    };
    let r1 = session.submit(long_input("k1")).unwrap();
    finished(&session, &r1.work).await;
    session.wait_saved().await.unwrap();

    // Set "high" -> {"type": "adaptive"}, reasoning_effort = Some("high")
    session.set_reasoning_effort(Some("high".into())).unwrap();
    session.wait_saved().await.unwrap();
    let r2 = session.submit(long_input("k2")).unwrap();
    finished(&session, &r2.work).await;
    session.wait_saved().await.unwrap();

    // Set "off" -> {"type": "disabled"}, reasoning_effort = None
    session.set_reasoning_effort(Some("off".into())).unwrap();
    session.wait_saved().await.unwrap();
    let r3 = session.submit(long_input("k3")).unwrap();
    finished(&session, &r3.work).await;
    session.wait_saved().await.unwrap();

    // Reset to default (None) -> no thinking field again!
    session.set_reasoning_effort(None).unwrap();
    session.wait_saved().await.unwrap();
    let r4 = session.submit(long_input("k4")).unwrap();
    finished(&session, &r4.work).await;
    session.wait_saved().await.unwrap();

    // Compaction brief strips reasoning_effort and extra_body["thinking"] even if effort is "high"
    session.set_reasoning_effort(Some("high".into())).unwrap();
    session.wait_saved().await.unwrap();
    session.compact().await.unwrap();

    {
        let log = captured.lock().unwrap();
        assert_eq!(log[0].reasoning_effort, None);
        assert_eq!(log[0].thinking, None);

        assert_eq!(log[1].reasoning_effort.as_deref(), Some("high"));
        assert_eq!(
            log[1].thinking,
            Some(serde_json::json!({"type": "adaptive"}))
        );

        assert_eq!(log[2].reasoning_effort, None);
        assert_eq!(
            log[2].thinking,
            Some(serde_json::json!({"type": "disabled"}))
        );

        assert_eq!(log[3].reasoning_effort, None);
        assert_eq!(log[3].thinking, None);

        // Compaction summary call (log[4]) must have both stripped.
        assert_eq!(log[4].reasoning_effort, None);
        assert_eq!(log[4].thinking, None);
    }
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // 2. Explicit extra_body.thinking is preserved across runtime /effort changes.
    let explicit = serde_json::json!({"type": "enabled", "budget_tokens": 2048});
    let mut def = anthropic_definition(None);
    def.extra_body.insert("thinking".into(), explicit.clone());
    captured.lock().unwrap().clear();
    let s2 = host
        .create(PreparedCreate::persistent(def, Context::default()))
        .await
        .unwrap();
    s2.set_reasoning_effort(Some("off".into())).unwrap();
    s2.wait_saved().await.unwrap();
    let r5 = s2.submit(request("k5")).unwrap();
    finished(&s2, &r5.work).await;
    {
        let log = captured.lock().unwrap();
        assert_eq!(log[0].thinking, Some(explicit));
        assert_eq!(log[0].reasoning_effort.as_deref(), Some("off"));
    }
    host.close(&s2.target(), ClosePolicy::Save).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn du06_available_skills_returns_sorted_snapshot_and_empty_after_close() {
    let ws = tempfile::tempdir().unwrap();
    let skills_dir = ws.path().join(".tars").join("skills");
    for (name, desc) in [("zeta", "Zeta skill"), ("alpha", "Alpha skill")] {
        let dir = skills_dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\nFollow {name}.\n"),
        )
        .unwrap();
    }

    let mut def = definition();
    def.credential = CredentialRef::Environment("PATH".into());
    def.workspace_root = Some(ws.path().to_path_buf());
    def.prelude.skills_enabled = true;
    def.prelude.include_workspace_skills = true;

    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let prepared = PreparedCreate::prepare_persistent(def, None).unwrap();
    let session = host.create(prepared).await.unwrap();

    let skills = session.available_skills();
    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "zeta"]);

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    assert!(session.available_skills().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pe03_managed_session_enforces_enabled_reasoning_efforts_and_supports_max() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let captured = Arc::new(Mutex::new(Vec::new()));
    let gw = Arc::new(RecordingGateway {
        captured: captured.clone(),
        entered: None,
        release: None,
        gate_armed: std::sync::atomic::AtomicBool::new(false),
    });
    host.set_test_gateway(Some(gw));

    let mut def = anthropic_definition(Some("low"));
    def.enabled_reasoning_efforts = Some(vec!["low".into(), "max".into()]);
    let session = host
        .create(PreparedCreate::persistent(def, Context::default()))
        .await
        .unwrap();

    assert_eq!(
        session.enabled_reasoning_efforts(),
        vec!["low".to_owned(), "max".to_owned()]
    );
    assert_eq!(
        session.restricted_reasoning_efforts(),
        Some(vec!["low".to_owned(), "max".to_owned()])
    );

    // Selecting "max" succeeds and sends adaptive thinking + effort "max".
    assert_eq!(
        session
            .set_reasoning_effort(Some("MAX".into()))
            .unwrap()
            .as_deref(),
        Some("max")
    );
    session.wait_saved().await.unwrap();
    let w1 = session.submit(request("k_max")).unwrap();
    finished(&session, &w1.work).await;
    assert_eq!(
        captured.lock().unwrap()[0].thinking,
        Some(serde_json::json!({"type": "adaptive"}))
    );
    assert_eq!(
        captured.lock().unwrap()[0].reasoning_effort.as_deref(),
        Some("max")
    );

    // Selecting an unenabled level fails cleanly with UnsupportedReasoningEffort without changing state.
    let err = session
        .set_reasoning_effort(Some("medium".into()))
        .unwrap_err();
    assert!(
        matches!(
            err,
            ApplicationError::Definition(
                tars_kernel::definition::DefinitionError::UnsupportedReasoningEffort { .. }
            )
        ),
        "unexpected error: {err:?}"
    );
    assert_eq!(session.reasoning_effort().as_deref(), Some("max"));

    // "off" and None ("default") always remain allowed.
    assert_eq!(
        session
            .set_reasoning_effort(Some("off".into()))
            .unwrap()
            .as_deref(),
        Some("off")
    );
    assert_eq!(
        session.set_reasoning_effort(None).unwrap().as_deref(),
        Some("low")
    );
    session.wait_saved().await.unwrap();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}
