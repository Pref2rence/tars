use super::{CoordinatorError, SessionCoordinator};
use crate::application::{
    ApplicationError, PreparedCreate, RepairMode, SessionHost,
    agent::{AgentMaterialVersion, AgentUnit},
    tests::support::{definition, normal_fixture},
};
use causa::kernel::{
    BlockContent, BlockMeta, ContentPart, Context, ContextBlock, MediaRef, Role, ToolCallPayload,
};
use causa::runtime::new_block_id;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};
use tars_context::ports::{ContextStoreError, MediaBlobRepository};

struct RacingRead {
    fail_once: AtomicBool,
    coordinator: Weak<SessionCoordinator>,
    base: AgentMaterialVersion,
}

impl MediaBlobRepository for RacingRead {
    fn read_managed_blob(&self, _: &str) -> Result<Option<Vec<u8>>, ContextStoreError> {
        let coord = self.coordinator.upgrade().unwrap();
        let entry = coord.entry.upgrade().unwrap();
        if entry.state.try_lock().is_err() || coord.state.try_lock().is_err() {
            return Err(ContextStoreError::Io(
                "session locks held during media read".into(),
            ));
        }
        if self.fail_once.swap(false, Ordering::Relaxed) {
            return Ok(None);
        }
        // A second edit wins while the first candidate is still loading.
        coord
            .edit_agent_materials(self.base.clone(), vec![])
            .unwrap();
        Ok(Some(b"GIF89a".to_vec()))
    }

    fn write_managed_blob(&self, _: &str, _: &[u8]) -> Result<(), ContextStoreError> {
        unreachable!()
    }
}

async fn race_child_media_read(repair: bool) {
    let host = SessionHost::new(None);
    normal_fixture(&host);
    let session = host
        .create(PreparedCreate::transient(definition(), Context::new()))
        .await
        .unwrap();
    let coord = session.coordinator().unwrap();
    let child = uuid::Uuid::now_v7().to_string();
    let mut descriptor = coord
        .with_entry_unit(|unit| unit.descriptor.clone())
        .unwrap();
    descriptor.agent_id.clone_from(&child);
    let key = format!(
        "media:sha256:{}",
        tars_context::media::sha256_hex(b"GIF89a")
    );
    let context = Context::from_blocks(vec![
        ContextBlock::new(
            new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![ContentPart::Media(MediaRef::new("image/gif", key.clone()))],
            },
            BlockMeta::default(),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path":"x"}),
            )),
            BlockMeta::default(),
        ),
    ])
    .unwrap();
    let unit = AgentUnit::new(
        &coord.session_id,
        descriptor,
        1,
        0,
        context,
        vec![],
        Default::default(),
        vec![],
        0,
        None,
    );
    let vault = unit.media_vault.clone();
    coord
        .state
        .lock()
        .unwrap()
        .agents
        .insert(child.clone(), unit);
    let snap = session.read_agent_materials(&child).unwrap();
    vault
        .register_archived(
            &key,
            6,
            Arc::new(RacingRead {
                coordinator: Arc::downgrade(coord),
                fail_once: AtomicBool::new(true),
                base: snap.version.clone(),
            }),
        )
        .unwrap();
    if repair {
        // Reject stale evidence without consuming the repository's first read.
        let mut stale = session
            .prepare_agent_repair(&child, RepairMode::RemoveUnpaired)
            .unwrap();
        stale.claims_revision += 1;
        assert!(matches!(
            session.apply_agent_repair(stale),
            Err(CoordinatorError::Application(ApplicationError::Repair(
                crate::application::RepairError::StaleEvidence
            )))
        ));
    }
    let apply = || {
        if repair {
            let plan = session
                .prepare_agent_repair(&child, RepairMode::RemoveUnpaired)
                .unwrap();
            session.apply_agent_repair(plan)
        } else {
            session.edit_agent_materials(snap.version.clone(), snap.context.blocks().to_vec())
        }
    };
    let first = apply();
    assert!(
        matches!(
            first,
            Err(CoordinatorError::Application(ApplicationError::Media(
                tars_context::media::MediaError::MissingMedia { .. }
            )))
        ),
        "{first:?}"
    );
    let unchanged = session.read_agent_materials(&child).unwrap();
    assert_eq!(unchanged.version, snap.version);
    assert_eq!(unchanged.context.blocks(), snap.context.blocks());
    let result = apply();
    assert!(
        matches!(
            result,
            Err(CoordinatorError::Application(
                ApplicationError::StaleMaterial
            ))
        ),
        "{result:?}"
    );
    let winner = session.read_agent_materials(&child).unwrap();
    assert_eq!(winner.version.generation, snap.version.generation + 1);
    assert!(winner.context.blocks().is_empty());
}

#[tokio::test]
async fn child_edit_rechecks_after_media_read() {
    race_child_media_read(false).await;
}

#[tokio::test]
async fn child_repair_rechecks_after_media_read() {
    race_child_media_read(true).await;
}

struct LockCheckingArchive {
    entry: Weak<crate::application::entry::Entry>,
    coordinator: Weak<SessionCoordinator>,
    present: AtomicBool,
    calls: std::sync::atomic::AtomicUsize,
}

impl tars_context::ports::HistoryArchiveRepository for LockCheckingArchive {
    fn entries(&self) -> Vec<tars_context::compact::HistoryRecordEntry> {
        Vec::new()
    }
    fn has_record(&self, _: &str) -> bool {
        false
    }
    fn written_records(&self) -> Vec<Arc<tars_kernel::history::HistoryRecord>> {
        Vec::new()
    }
    fn get_written_record(&self, _: &str) -> Option<Arc<tars_kernel::history::HistoryRecord>> {
        None
    }
    fn read_record(
        &self,
        id: &str,
    ) -> Result<tars_kernel::history::HistoryRecord, ContextStoreError> {
        Err(ContextStoreError::NotFound(id.to_owned()))
    }
    fn read_original_block(
        &self,
        id: &str,
        _: causa::kernel::BlockId,
    ) -> Result<ContextBlock, ContextStoreError> {
        Err(ContextStoreError::NotFound(id.to_owned()))
    }
    fn read_original_block_text(
        &self,
        id: &str,
        _: causa::kernel::BlockId,
    ) -> Result<String, ContextStoreError> {
        Err(ContextStoreError::NotFound(id.to_owned()))
    }
    fn verify_artifact_reference(
        &self,
        id: &str,
        _: causa::kernel::BlockId,
    ) -> Result<(), ContextStoreError> {
        Err(ContextStoreError::NotFound(id.to_owned()))
    }
    fn persist_spilled_artifact(&self, _: &[u8]) -> Result<String, ContextStoreError> {
        unreachable!()
    }
    fn read_spilled_artifact(
        &self,
        id: &str,
        _: Option<std::ops::Range<u64>>,
    ) -> Result<Vec<u8>, ContextStoreError> {
        Err(ContextStoreError::NotFound(id.to_owned()))
    }
    fn read_artifact_bytes(&self, _: &str, _: usize) -> Result<Option<Vec<u8>>, ContextStoreError> {
        Ok(None)
    }
    fn verify_spilled_artifact(&self, id: &str) -> Result<(), ContextStoreError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let entry = self.entry.upgrade().expect("entry alive");
        let coord = self.coordinator.upgrade().expect("coordinator alive");
        assert!(
            entry.state.try_lock().is_ok(),
            "Entry::state mutex held during verify_spilled_artifact({id})"
        );
        assert!(
            coord.state.try_lock().is_ok(),
            "SessionCoordinator::state mutex held during verify_spilled_artifact({id})"
        );
        if self.present.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(ContextStoreError::NotFound(id.to_owned()))
        }
    }
    fn commit_rewrite(
        &self,
        _: &mut Context,
        _: tars_context::ports::Rewrite,
    ) -> Result<tars_context::compact::HistoryRecordEntry, tars_context::ports::RewriteError> {
        unreachable!()
    }
    fn rollback_record(&self, _: &str) {}
}

fn spilled_tool_turn(artifact_uuid: &str, with_unpaired_tail: bool) -> Vec<ContextBlock> {
    use causa::kernel::{
        ArtifactKind, ArtifactRef, ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    let call_id = new_block_id();
    let mut output = ToolOutput::new(serde_json::json!("preview"));
    output.artifact = Some(ArtifactRef::new(
        format!("artifact:{artifact_uuid}"),
        128,
        ArtifactKind::FullOutput,
        true,
    ));
    let mut blocks = vec![
        ContextBlock::new(
            new_block_id(),
            BlockContent::text(Role::User, "run tool"),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            call_id,
            BlockContent::ToolCall(ToolCallPayload::new("read_file", serde_json::json!({}))),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_id,
                ToolResultStatus::Succeeded,
                output,
            )),
            BlockMeta::default(),
        ),
    ];
    if with_unpaired_tail {
        blocks.push(ContextBlock::new(
            new_block_id(),
            BlockContent::ToolCall(ToolCallPayload::new("read_file", serde_json::json!({}))),
            BlockMeta::default(),
        ));
    } else {
        blocks.push(ContextBlock::new(
            new_block_id(),
            BlockContent::text(Role::Assistant, "done"),
            BlockMeta::default(),
        ));
    }
    blocks
}

#[tokio::test]
async fn spilled_artifact_checks_never_hold_locks_across_repair_message_wakeup_and_submit() {
    use crate::application::MessageAgentRequest;
    use tars_execution::events::{
        EventDeliveryState, EventPriority, EventSourceKind, InboxEvent, OnParentComplete,
        WakePolicy,
    };
    use tars_execution::session::SubmitRequest;

    let host = SessionHost::new(None);
    normal_fixture(&host);
    let art_id = uuid::Uuid::now_v7().to_string();
    let root_ctx = Context::from_blocks(spilled_tool_turn(&art_id, true)).unwrap();
    let session = host
        .create(PreparedCreate::transient(definition(), root_ctx))
        .await
        .unwrap();
    let coord = session.coordinator().unwrap().clone();
    let archive = Arc::new(LockCheckingArchive {
        entry: Arc::downgrade(&session.entry),
        coordinator: Arc::downgrade(&coord),
        present: AtomicBool::new(true),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let archive_dyn: Arc<dyn tars_context::ports::HistoryArchiveRepository> = archive.clone();

    coord.with_entry_unit_mut(|unit| {
        unit.history_store = Some(archive_dyn.clone());
    });

    // 1. Root ManagedSession::plan_repair verifies spilled artifacts outside locks.
    let before = archive.calls.load(Ordering::SeqCst);
    let root_plan = session.plan_repair(RepairMode::RemoveUnpaired).unwrap();
    assert!(archive.calls.load(Ordering::SeqCst) > before);
    session.apply_repair(&root_plan).unwrap();

    // 2. Root ManagedSession::submit verifies both Context spilled artifacts and request
    //    spilled media outside locks without cloning Context.
    let clones_before = host.inner.snapshot_clones.load(Ordering::Relaxed);
    let before = archive.calls.load(Ordering::SeqCst);
    let receipt = session
        .submit(SubmitRequest {
            request_key: "req-1".into(),
            blocks: vec![ContextBlock::new(
                new_block_id(),
                BlockContent::Message {
                    role: Role::User,
                    parts: vec![ContentPart::Media(MediaRef::new(
                        "image/png",
                        format!("artifact:{art_id}"),
                    ))],
                },
                BlockMeta::default(),
            )],
        })
        .unwrap();
    assert!(archive.calls.load(Ordering::SeqCst) >= before + 2);
    assert_eq!(
        host.inner.snapshot_clones.load(Ordering::Relaxed),
        clones_before,
        "submit must not clone Context during unlocked admission checks"
    );
    let _ = session
        .wait(&receipt.work, std::time::Duration::from_secs(5))
        .await
        .unwrap();

    // 3. Child inspect_agent_repair & prepare_agent_repair verify spilled artifacts outside locks.
    let child = uuid::Uuid::now_v7().to_string();
    let mut descriptor = coord
        .with_entry_unit(|unit| unit.descriptor.clone())
        .unwrap();
    descriptor.agent_id.clone_from(&child);
    let mut unit = AgentUnit::new(
        &coord.session_id,
        descriptor,
        1,
        0,
        Context::from_blocks(spilled_tool_turn(&art_id, true)).unwrap(),
        vec![],
        Default::default(),
        vec![],
        0,
        None,
    );
    unit.history_store = Some(archive_dyn.clone());
    {
        let mut st = coord.state.lock().unwrap();
        st.agent_order.push(child.clone());
        st.agents.insert(child.clone(), unit);
    }

    let before = archive.calls.load(Ordering::SeqCst);
    let insp = session.inspect_agent_repair(&child, None).unwrap();
    assert_eq!(insp.diagnosis.unpaired_count, 1);
    assert!(archive.calls.load(Ordering::SeqCst) > before);

    let before = archive.calls.load(Ordering::SeqCst);
    let child_plan = session
        .prepare_agent_repair(&child, RepairMode::RemoveUnpaired)
        .unwrap();
    assert!(archive.calls.load(Ordering::SeqCst) > before);
    session.apply_agent_repair(child_plan).unwrap();

    // 4. message_agent verifies spilled artifacts outside locks and rejects missing ones cleanly.
    archive.present.store(false, Ordering::SeqCst);
    let before = archive.calls.load(Ordering::SeqCst);
    let msg_err = session
        .message_agent(MessageAgentRequest {
            caller_agent_id: coord.entry_agent_id.clone(),
            caller_operation_id: None,
            source_block_id: None,
            target_agent_id: child.clone(),
            prompt: "hello".into(),
            on_parent_complete: OnParentComplete::Cancel,
            timeout_secs: None,
            max_rounds: None,
            coalesce_key: None,
        })
        .await;
    assert!(
        matches!(msg_err, Err(CoordinatorError::AgentNeedsRepair(ref id)) if id == &child),
        "{msg_err:?}"
    );
    assert!(archive.calls.load(Ordering::SeqCst) > before);

    // 5. Reactive wakeup scheduler verifies spilled artifacts outside locks and caches
    //    `wakeup_repair_blocked_gen` so `has_active_execution` settles immediately without spinning.
    {
        let mut st = coord.state.lock().unwrap();
        let u = st.agents.get_mut(&child).unwrap();
        u.pending_events.push(InboxEvent {
            event_id: 1,
            session_id: coord.session_id.clone(),
            target_agent_id: child.clone(),
            priority: EventPriority::Normal,
            source_kind: EventSourceKind::AgentOperation,
            source_id: "op-source".into(),
            coalesce_key: None,
            wake_policy: WakePolicy::WakeIfIdle,
            payload_json: "{}".into(),
            state: EventDeliveryState::Pending,
            claimed_op_id: None,
            created_at_ms: 1,
            delivered_at_ms: None,
        });
    }
    let before = archive.calls.load(Ordering::SeqCst);
    coord.wakeup_notify.notify_one();
    crate::application::tests::support::until(|| !session.has_active_execution()).await;
    assert!(archive.calls.load(Ordering::SeqCst) > before);
    let blocked_gen = coord
        .state
        .lock()
        .unwrap()
        .agents
        .get(&child)
        .unwrap()
        .wakeup_repair_blocked_gen;
    assert!(blocked_gen.is_some());
}

struct OkGateway;

#[async_trait::async_trait]
impl causa::kernel::ModelGateway for OkGateway {
    async fn invoke(
        &self,
        _: &causa::kernel::ModelRequest,
        _: &causa::kernel::CallControl,
    ) -> Result<causa::kernel::ModelOutput, causa::kernel::ModelInvokeError> {
        Ok(causa::kernel::ModelOutput::new(
            causa::kernel::ModelResponse {
                items: vec![causa::kernel::ModelItem::text("child ok")],
            },
            causa::kernel::ModelStopReason::EndTurn,
        ))
    }
}

#[tokio::test]
async fn commit_child_materials_preflights_references_and_size_before_mutating_generation() {
    use crate::application::ClosePolicy;
    use tars_execution::events::{AgentInteraction, OnParentComplete, OperationStatus};

    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().into()));
    let gateway: Arc<dyn causa::kernel::ModelGateway> = Arc::new(OkGateway);
    host.set_test_gateway(Some(gateway.clone()));
    host.set_test_agent_gateway(Some(Arc::new(move |_, _| Some(gateway.clone()))));
    let mut def = definition();
    def.prelude.agents_enabled = true;
    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let root_id = session.target().conversation_id().as_str().to_owned();
    let receipt = session
        .spawn_agent(crate::application::SpawnAgentRequest {
            caller_agent_id: root_id,
            caller_operation_id: None,
            source_block_id: None,
            name: "worker".into(),
            preset_name: None,
            prompt: "init".into(),
            interaction: AgentInteraction::Reusable,
            on_parent_complete: OnParentComplete::Continue,
            narrowing: tars_kernel::definition::ChildNarrowingRequest::default(),
            role_prompt: None,
            timeout_secs: None,
            max_rounds: None,
            coalesce_key: None,
        })
        .await
        .unwrap();
    let child_out = session
        .wait_agent_operation(&receipt.operation_id)
        .await
        .unwrap();
    assert_eq!(child_out.status, OperationStatus::Completed);
    let child_id = child_out.agent_id;
    session.wait_settled().await.unwrap();
    session.wait_saved().await.unwrap();

    let initial = session.read_agent_materials(&child_id).unwrap();
    let base_gen = initial.version.generation;

    // (a) Missing spilled `artifact:<uuid>` fails synchronously without advancing generation or blocking save.
    let missing_uuid = uuid::Uuid::now_v7().to_string();
    let bad_blocks = spilled_tool_turn(&missing_uuid, false);
    let err = session
        .edit_agent_materials(initial.version.clone(), bad_blocks)
        .unwrap_err();
    assert!(
        matches!(err, CoordinatorError::Store(ref e) if matches!(**e, tars_store_sqlite::StoreError::References(_))),
        "{err:?}"
    );
    let after_bad_ref = session.read_agent_materials(&child_id).unwrap();
    assert_eq!(after_bad_ref.version.generation, base_gen);
    assert_eq!(after_bad_ref.context.blocks(), initial.context.blocks());
    session.wait_saved().await.unwrap();

    // (b) Oversized `> MAX_RECORD_BYTES` candidate fails synchronously before mutating `AgentUnit`.
    let huge_text = "x".repeat(tars_store_sqlite::MAX_RECORD_BYTES + 1024);
    let huge_blocks = vec![ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, huge_text),
        BlockMeta::default(),
    )];
    let err = session
        .edit_agent_materials(initial.version.clone(), huge_blocks)
        .unwrap_err();
    assert!(
        matches!(err, CoordinatorError::Store(ref e) if matches!(**e, tars_store_sqlite::StoreError::RecordTooLarge { .. })),
        "{err:?}"
    );
    let after_huge = session.read_agent_materials(&child_id).unwrap();
    assert_eq!(after_huge.version.generation, base_gen);
    assert_eq!(after_huge.context.blocks(), initial.context.blocks());
    session.wait_saved().await.unwrap();

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}
