use super::support::*;
use causa::kernel::{ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus};

fn call(wire: &str) -> ContextBlock {
    ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::ToolCall(ToolCallPayload::new(
            "read_file",
            serde_json::json!({"path":"example.txt"}),
        )),
        BlockMeta::default()
            .with_provider_call_id(wire)
            .with_source("assistant"),
    )
}
fn result(call: &ContextBlock, status: ToolResultStatus) -> ContextBlock {
    ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::ToolResult(
            ToolResultPayload::new(
                call.id(),
                status,
                ToolOutput::new(serde_json::json!({"actual":"kept"})),
            )
            .with_notes(vec![causa::kernel::TextPayload::new("original note")]),
        ),
        BlockMeta::default(),
    )
}
async fn session(
    host: &SessionHost,
    blocks: Vec<ContextBlock>,
    provider: Provider,
    persistent: bool,
) -> ManagedSession {
    normal_fixture(host);
    let mut def = definition();
    def.provider = provider;
    let context = Context::from_blocks(blocks).unwrap();
    host.create(if persistent {
        PreparedCreate::persistent(def, context)
    } else {
        PreparedCreate::transient(def, context)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn repair_remove_preserves_facts_and_protocol_readiness_for_all_providers() {
    for provider in [
        Provider::OpenAiChat,
        Provider::OpenAiResponses,
        Provider::Anthropic,
    ] {
        let host = SessionHost::new(None);
        let paired = call("kept-call");
        let unknown = result(&paired, ToolResultStatus::UnknownOutcome);
        let unpaired = call("removed-call");
        let originals = vec![
            text_input("original user"),
            paired,
            unknown,
            unpaired.clone(),
        ];
        let session = session(&host, originals.clone(), provider, false).await;
        let before = session.read_materials().unwrap();
        let inspection = session.inspect_repair(None).unwrap();
        assert_eq!(inspection.version, before.version);
        assert_eq!(inspection.diagnosis.unpaired_count, 1);
        assert_eq!(
            inspection.diagnosis.issues[0].kind,
            RepairIssueKind::UnpairedDeclaration
        );
        let input = request("blocked");
        let original_input = input.blocks.clone();
        let rejected = session.submit(input).unwrap_err();
        assert!(matches!(
            rejected.reason,
            ApplicationError::Repair(RepairError::Materials(_))
        ));
        assert_eq!(rejected.request.blocks, original_input);
        assert_eq!(
            session.read_materials().unwrap().context.blocks(),
            originals
        );
        assert!(session.status().active_work.is_none());

        let plan = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
        assert_eq!(plan.summary().removed, vec![unpaired.id()]);
        assert_eq!(plan.summary().adopted_count, 0);
        assert_eq!(&plan.candidate().blocks()[..3], &originals[..3]);
        // The note is application guidance to the model, not user input;
        // its source tag stays provenance only.
        let note = &plan.candidate().blocks()[3];
        assert_eq!(
            note.meta().source.as_deref(),
            Some("application:tars:material-repair")
        );
        assert!(matches!(
            note.content(),
            BlockContent::Message {
                role: causa::kernel::Role::System,
                ..
            }
        ));
        assert_eq!(session.read_materials().unwrap().version, before.version);
        session.apply_repair(&plan).unwrap();
        assert!(session.inspect_repair(None).unwrap().diagnosis.is_ready());
        assert!(matches!(
            session.apply_repair(&plan),
            Err(ApplicationError::StaleMaterial)
        ));
        assert!(matches!(
            session.plan_repair(RepairMode::RemoveUnpaired),
            Err(ApplicationError::Repair(RepairError::NotNeeded))
        ));
        let receipt = session.submit(rejected.request).unwrap();
        finished(&session, &receipt.work).await;
        session.wait_saved().await.unwrap();
        host.close(&session.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn repair_rejects_orphans_duplicate_results_wire_ambiguity_and_media_without_edits() {
    let declaration = call("wire");
    let orphan = result(&declaration, ToolResultStatus::Succeeded);
    // Shaped like a rewrite record reference, but this session has no records.
    let artifact_call = call("artifact");
    let mut artifact_result = result(&artifact_call, ToolResultStatus::Succeeded);
    if let BlockContent::ToolResult(payload) = artifact_result.content() {
        let mut payload = payload.clone();
        payload.output.artifact = Some(causa::kernel::ArtifactRef::new(
            format!("{}/{}", uuid::Uuid::now_v7(), uuid::Uuid::now_v7()),
            10,
            causa::kernel::ArtifactKind::FullOutput,
            true,
        ));
        artifact_result = ContextBlock::new(
            artifact_result.id(),
            BlockContent::ToolResult(payload),
            artifact_result.meta().clone(),
        );
    }
    let cases = [
        (vec![orphan.clone()], RepairIssueKind::OrphanResult),
        (
            vec![
                declaration.clone(),
                orphan.clone(),
                result(&declaration, ToolResultStatus::Failed),
            ],
            RepairIssueKind::DuplicateResult,
        ),
        (
            vec![declaration.clone(), call("wire")],
            RepairIssueKind::AmbiguousWireIdentity,
        ),
        (
            vec![
                ContextBlock::new(
                    BlockId::new(uuid::Uuid::now_v7()),
                    BlockContent::Message {
                        role: causa::kernel::Role::Assistant,
                        parts: vec![causa::kernel::ContentPart::Media(
                            causa::kernel::MediaRef::new("image/png", "not resolved"),
                        )],
                    },
                    BlockMeta::default(),
                ),
                declaration,
            ],
            RepairIssueKind::UnsupportedReference,
        ),
        (
            vec![artifact_call, artifact_result],
            RepairIssueKind::UnsupportedReference,
        ),
    ];
    for (blocks, kind) in cases {
        let host = SessionHost::new(None);
        let session = session(&host, blocks.clone(), Provider::OpenAiChat, false).await;
        let before = session.read_materials().unwrap();
        let inspection = session.inspect_repair(None).unwrap();
        assert!(
            inspection
                .diagnosis
                .issues
                .iter()
                .any(|issue| issue.kind == kind)
        );
        assert!(matches!(
            session.plan_repair(RepairMode::RemoveUnpaired),
            Err(ApplicationError::Repair(RepairError::Materials(_)))
        ));
        let after = session.read_materials().unwrap();
        assert_eq!(after.version, before.version);
        assert_eq!(after.context.blocks(), blocks);
        host.close(&session.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn repair_render_rejects_interleaved_history_and_diagnostics_are_bounded() {
    let host = SessionHost::new(None);
    let declaration = call("interleaved");
    let blocks = vec![
        declaration.clone(),
        text_input("interleaving input"),
        result(&declaration, ToolResultStatus::Succeeded),
        call("pending"),
    ];
    let session = session(&host, blocks.clone(), Provider::OpenAiChat, false).await;
    let error = session.plan_repair(RepairMode::RemoveUnpaired).unwrap_err();
    assert!(
        matches!(error, ApplicationError::Repair(RepairError::Materials(ref diagnosis)) if diagnosis.issues.iter().any(|issue|issue.kind == RepairIssueKind::ProtocolStructure))
    );
    assert_eq!(session.read_materials().unwrap().context.blocks(), blocks);
    let snapshot = session.read_materials().unwrap();
    let many: Vec<_> = (0..1000)
        .map(|index| call(&format!("call-{index}")))
        .collect();
    session.edit(snapshot.version, many).unwrap();
    let diagnosis = session.inspect_repair(None).unwrap().diagnosis;
    assert_eq!(diagnosis.unpaired_count, 1000);
    assert_eq!(diagnosis.issue_count, 1000);
    assert_eq!(diagnosis.issues.len(), 128);
    let plan = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    assert_eq!(plan.summary().removed_count, 1000);
    assert_eq!(plan.summary().removed.len(), 128);
    assert_eq!(plan.candidate().blocks().len(), 1);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test]
async fn repair_reopen_has_no_original_batch_and_rejects_old_instance_or_material_plan() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    // Materials open with user input, as every real session does: a candidate
    // holding only the system repair note renders no Anthropic message.
    let session = session(
        &host,
        vec![text_input("original user"), call("pending")],
        Provider::Anthropic,
        true,
    )
    .await;
    let old_plan = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    let id = session.target().conversation_id().clone();
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    let reopened = host.open(id).await.unwrap();
    assert!(matches!(
        reopened.apply_repair(&old_plan),
        Err(ApplicationError::StaleInstance)
    ));
    assert!(reopened.inspect_repair(None).unwrap().original.is_none());
    let plan = reopened.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    let snapshot = reopened.read_materials().unwrap();
    reopened
        .edit(snapshot.version, snapshot.context.into_blocks())
        .unwrap();
    reopened.wait_saved().await.unwrap();
    assert!(matches!(
        reopened.apply_repair(&plan),
        Err(ApplicationError::StaleMaterial)
    ));
    let plan = reopened.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    reopened.apply_repair(&plan).unwrap();
    assert!(matches!(
        reopened.wait_saved().await.unwrap(),
        SaveStatus::Saved { revision: 3, .. }
    ));
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test]
async fn repair_save_failure_retries_the_same_commit_and_retained_key_replay_wins() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let calls = normal_fixture(&host);
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    let first = request("retained");
    let blocks = first.blocks.clone();
    let receipt = session.submit(first).unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();
    let snapshot = session.read_materials().unwrap();
    let mut materials = snapshot.context.into_blocks();
    materials.push(call("pending"));
    session.edit(snapshot.version, materials).unwrap();
    session.wait_saved().await.unwrap();
    assert_eq!(
        session
            .submit(SubmitRequest {
                request_key: "retained".into(),
                blocks
            })
            .unwrap()
            .work,
        receipt.work
    );
    let plan = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    session
        .entry
        .lock()
        .writer
        .as_ref()
        .unwrap()
        .set_fault_hook(Some(Arc::new(|stage| {
            if stage == CommitStage::Write {
                FaultAction::Fail(std::io::Error::other("repair disk failure"))
            } else {
                FaultAction::Continue
            }
        })));
    session.apply_repair(&plan).unwrap();
    assert!(session.wait_saved().await.is_err());
    let commit = match session.status().save {
        SaveStatus::SaveBlocked { commit_id, .. } => commit_id,
        _ => panic!("blocked"),
    };
    assert!(matches!(
        session.submit(request("new")).unwrap_err().reason,
        ApplicationError::SaveBlocked(_)
    ));
    assert!(matches!(
        session.plan_repair(RepairMode::RemoveUnpaired),
        Err(ApplicationError::SaveBlocked(_))
    ));
    assert!(session.inspect_repair(None).unwrap().diagnosis.is_ready());
    session
        .entry
        .lock()
        .writer
        .as_ref()
        .unwrap()
        .set_fault_hook(None);
    session.retry_save().await.unwrap();
    let record = tars_store_sqlite::SessionStore::new(root.path().into())
        .read_saved(session.target().conversation_id().as_str())
        .unwrap()
        .unwrap();
    assert_eq!(record.last_commit_id, commit);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let next = session.submit(request("new")).unwrap();
    finished(&session, &next.work).await;
    session.wait_saved().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_busy_closing_and_lost_context_reject_without_manufacturing_materials() {
    let host = SessionHost::new(None);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    fixture(
        &host,
        Gateway {
            calls: Arc::new(AtomicUsize::new(0)),
            entered: Some(entered.clone()),
            release: Some(release.clone()),
            panic: false,
        },
    );
    let session = host
        .create(PreparedCreate::transient(
            definition(),
            Context::from_blocks(vec![call("pending")]).unwrap(),
        ))
        .await
        .unwrap();
    let old = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    session.apply_repair(&old).unwrap();
    let work = session.submit(request("running")).unwrap().work;
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    assert!(matches!(
        session.plan_repair(RepairMode::RemoveUnpaired),
        Err(ApplicationError::Session(
            tars_execution::session::SessionError::Busy { .. }
        ))
    ));
    assert!(session.inspect_repair(None).is_err());
    assert!(session.apply_repair(&old).is_err());
    release.notify_one();
    finished(&session, &work).await;
    session.wait_saved().await.unwrap();
    let snapshot = session.read_materials().unwrap();
    let mut blocks = snapshot.context.into_blocks();
    blocks.push(call("next-unpaired"));
    session.edit(snapshot.version, blocks).unwrap();
    let plan = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    let selected = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    *session.entry.before_close.lock().unwrap() = Some((selected.clone(), finish.clone()));
    let closing = {
        let host = host.clone();
        let target = session.target();
        tokio::spawn(async move { host.close(&target, ClosePolicy::Save).await })
    };
    tokio::time::timeout(Duration::from_secs(5), selected.notified())
        .await
        .unwrap();
    assert!(matches!(
        session.apply_repair(&plan),
        Err(ApplicationError::Closing)
    ));
    finish.notify_one();
    closing.await.unwrap().unwrap();

    let host = SessionHost::new(None);
    fixture(
        &host,
        Gateway {
            calls: Arc::new(AtomicUsize::new(0)),
            entered: None,
            release: None,
            panic: true,
        },
    );
    let session = host
        .create(PreparedCreate::transient(
            definition(),
            Context::from_blocks(vec![call("before-fault")]).unwrap(),
        ))
        .await
        .unwrap();
    let plan = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    session.apply_repair(&plan).unwrap();
    let work = session.submit(request("fault")).unwrap().work;
    finished(&session, &work).await;
    assert!(session.wait_saved().await.is_err());
    assert!(session.apply_repair(&plan).is_err());
    assert!(session.plan_repair(RepairMode::RemoveUnpaired).is_err());
    assert!(matches!(
        session.inspect_repair(None),
        Err(ApplicationError::Session(
            tars_execution::session::SessionError::ContextUnavailable
        ))
    ));
    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

fn sealed_assistant(protocol: Provider, label: &str, extra_text: Option<&str>) -> ContextBlock {
    use causa::kernel::{ContentPart, Role, SealedPart, TextPayload};
    let sealed = match protocol {
        Provider::Anthropic => SealedPart::new(
            "anthropic_messages",
            serde_json::json!({
                "type": "thinking",
                "thinking": format!("thought {label}"),
                "signature": format!("sig-{label}"),
            }),
        ),
        Provider::OpenAiResponses => SealedPart::new(
            "openai_responses",
            serde_json::json!({
                "type": "reasoning",
                "id": format!("rs_{label}"),
                "summary": [{"type": "summary_text", "text": format!("summary {label}")}],
            }),
        ),
        Provider::OpenAiChat => SealedPart::new(
            "openai_chat_completions",
            serde_json::json!({
                "reasoning_content": format!("chat thought {label}"),
            }),
        ),
    };
    let mut parts = vec![ContentPart::Sealed(sealed)];
    if let Some(text) = extra_text {
        parts.push(ContentPart::Text(TextPayload::new(text)));
    }
    ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::Message {
            role: Role::Assistant,
            parts,
        },
        BlockMeta::default().with_source("assistant"),
    )
}

#[tokio::test]
async fn er01_thinking_safety_preserves_valid_sealed_cleans_only_orphaned_tail_across_all_providers()
 {
    for provider in [
        Provider::OpenAiChat,
        Provider::OpenAiResponses,
        Provider::Anthropic,
    ] {
        // 1. Completed earlier round's thinking stays preserved while orphaned trailing thinking
        // (with no following text or kept tool call) is cleaned on RemoveUnpaired.
        let host = SessionHost::new(None);
        let completed_call = call("completed-call");
        let completed_result = result(&completed_call, ToolResultStatus::Succeeded);
        let orphan_tail_thinking = sealed_assistant(provider, "orphan", None);
        let unpaired_call = call("unpaired-tail");
        let blocks = vec![
            text_input("start"),
            sealed_assistant(provider, "kept-prior", None),
            completed_call,
            completed_result,
            orphan_tail_thinking.clone(),
            unpaired_call,
        ];
        let s = session(&host, blocks, provider, false).await;
        let insp = s.inspect_repair(None).unwrap();
        assert_eq!(insp.thinking_block_count, 2);
        let plan = s.plan_repair(RepairMode::RemoveUnpaired).unwrap();
        assert_eq!(plan.summary().preserved_thinking_count, 1);
        assert_eq!(plan.summary().cleaned_orphan_thinking_count, 1);
        assert!(
            !plan
                .candidate()
                .blocks()
                .iter()
                .any(|b| b.id() == orphan_tail_thinking.id())
        );
        s.apply_repair(&plan).unwrap();
        let receipt = s.submit(request("continue cleanly")).unwrap();
        finished(&s, &receipt.work).await;
        host.close(&s.target(), ClosePolicy::Save).await.unwrap();

        // 2. Trailing thinking followed by visible assistant text stays preserved.
        let host2 = SessionHost::new(None);
        let s2 = session(
            &host2,
            vec![
                text_input("start"),
                sealed_assistant(provider, "with-text", Some("Meanwhile...")),
                call("unpaired-tail-2"),
            ],
            provider,
            false,
        )
        .await;
        let plan2 = s2.plan_repair(RepairMode::RemoveUnpaired).unwrap();
        assert_eq!(plan2.summary().preserved_thinking_count, 1);
        assert_eq!(plan2.summary().cleaned_orphan_thinking_count, 0);
        s2.apply_repair(&plan2).unwrap();
        let receipt2 = s2.submit(request("continue cleanly")).unwrap();
        finished(&s2, &receipt2.work).await;
        host2.close(&s2.target(), ClosePolicy::Save).await.unwrap();
    }
}

#[tokio::test]
async fn er02_auto_repair_eligibility_handles_readonly_vs_side_effect_and_clears_observations() {
    use crate::application::AutoRepairEligibility;
    use tars_kernel::definition::WorkspaceTool;

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("doc.txt"), "hello\n").unwrap();

    let host = SessionHost::new(Some(dir.path().join("store")));
    let mut def = definition();
    def.credential = CredentialRef::Environment("PATH".into());
    def.endpoint = Some("http://127.0.0.1:1/unused".into());
    def.workspace_root = Some(std::fs::canonicalize(&workspace).unwrap());
    def.tools = vec![WorkspaceTool::ReadFile, WorkspaceTool::WriteFile];

    // 1. Read-only built-in calls qualify for Safe auto-repair without confirmation.
    let ro_calls = vec![
        text_input("read tools"),
        ContextBlock::new(
            BlockId::new(uuid::Uuid::now_v7()),
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path": "doc.txt"}),
            )),
            BlockMeta::default().with_provider_call_id("ro-1"),
        ),
        ContextBlock::new(
            BlockId::new(uuid::Uuid::now_v7()),
            BlockContent::ToolCall(ToolCallPayload::new(
                "recall",
                serde_json::json!({"record_id": "01a00000-0000-7000-8000-000000000001"}),
            )),
            BlockMeta::default().with_provider_call_id("ro-2"),
        ),
    ];
    let ro_session = host
        .create(PreparedCreate::persistent(
            def.clone(),
            Context::from_blocks(ro_calls).unwrap(),
        ))
        .await
        .unwrap();
    let ro_insp = ro_session.inspect_repair(None).unwrap();
    assert_eq!(
        ro_insp.auto_repair,
        AutoRepairEligibility::Safe {
            adopt_original: false
        }
    );
    let ro_plan = ro_session
        .plan_auto_repair(None, false)
        .unwrap()
        .expect("read-only must auto-plan");
    ro_session.apply_repair(&ro_plan).unwrap();
    ro_session.wait_saved().await.unwrap();
    host.close(&ro_session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // 2. Side-effecting write_file requires confirmation by default, runs with observation
    // clearing when workspace auto-repair is enabled, and blocked diagnoses never auto-repair.
    let write_calls = vec![
        text_input("write tool"),
        ContextBlock::new(
            BlockId::new(uuid::Uuid::now_v7()),
            BlockContent::ToolCall(ToolCallPayload::new(
                "write_file",
                serde_json::json!({"path": "doc.txt", "content": "updated\n"}),
            )),
            BlockMeta::default().with_provider_call_id("wr-1"),
        ),
    ];
    let wr_session = host
        .create(PreparedCreate::persistent(
            def.clone(),
            Context::from_blocks(write_calls).unwrap(),
        ))
        .await
        .unwrap();
    // Seed a file observation that must be cleared when side-effect auto-repair executes.
    let wt = wr_session.workspace_tools().unwrap();
    let version = tars_tools::workspace::FileVersion {
        dev: 1,
        ino: 1,
        size: 6,
        mtime_secs: 0,
        mtime_nanos: 0,
        hash: 42,
    };
    wt.observations()
        .lock()
        .unwrap()
        .insert(version.identity(), version);

    let wr_insp = wr_session.inspect_repair(None).unwrap();
    assert_eq!(
        wr_insp.auto_repair,
        AutoRepairEligibility::NeedsConfirmation {
            adopt_original: false,
            file_write_count: 1,
            command_count: 0,
            external_count: 0,
        }
    );
    assert!(wr_session.plan_auto_repair(None, false).unwrap().is_none());

    let wr_plan = wr_session
        .plan_auto_repair(None, true)
        .unwrap()
        .expect("authorized workspace should auto-plan");
    assert!(matches!(
        wr_plan.candidate().blocks().last().unwrap().content(),
        BlockContent::Message { parts, .. }
            if parts.iter().any(|p| matches!(p, causa::kernel::ContentPart::Text(t) if t.0.contains("side_effect_caution")))
    ));
    wr_session.apply_repair(&wr_plan).unwrap();
    wr_session.wait_saved().await.unwrap();
    assert!(
        wt.observations().lock().unwrap().is_empty(),
        "side-effect auto-repair must clear prior read observations"
    );
    host.close(&wr_session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // 3. Fatal orphan result stays Blocked even with allow_side_effects == true.
    let orphan_block = result(&call("missing"), ToolResultStatus::Succeeded);
    let bad_session = host
        .create(PreparedCreate::persistent(
            def,
            Context::from_blocks(vec![text_input("bad"), orphan_block]).unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(
        bad_session.inspect_repair(None).unwrap().auto_repair,
        AutoRepairEligibility::Blocked
    );
    assert!(bad_session.plan_auto_repair(None, true).unwrap().is_none());
    host.close(&bad_session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[test]
fn er02_definition_allows_non_workspace_builtin_tools_for_original_adoption() {
    use crate::application::repair::definition_allows_builtin_tool;
    use tars_kernel::definition::{CodeExecutionSettings, WorkspaceTool};

    let mut def = definition();
    def.tools = vec![WorkspaceTool::ReadFile];
    def.prelude.skills_enabled = false;
    def.code_execution = None;

    assert!(definition_allows_builtin_tool(&def, "read_file"));
    assert!(!definition_allows_builtin_tool(&def, "write_file"));
    assert!(!definition_allows_builtin_tool(&def, "read_command_output"));
    assert!(!definition_allows_builtin_tool(&def, "load_skill"));
    assert!(!definition_allows_builtin_tool(&def, "run_code"));
    assert!(definition_allows_builtin_tool(&def, "ask_user"));
    assert!(definition_allows_builtin_tool(&def, "recall"));
    assert!(!definition_allows_builtin_tool(&def, "spawn_agent"));

    def.tools.push(WorkspaceTool::RunCommand);
    def.prelude.skills_enabled = true;
    def.code_execution = Some(CodeExecutionSettings::default());
    assert!(definition_allows_builtin_tool(&def, "read_command_output"));
    assert!(definition_allows_builtin_tool(&def, "stop_command"));
    assert!(definition_allows_builtin_tool(&def, "load_skill"));
    assert!(definition_allows_builtin_tool(&def, "run_code"));
}
