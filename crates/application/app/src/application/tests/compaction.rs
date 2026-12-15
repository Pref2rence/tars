use super::support::*;
use causa::kernel::ModelGateway;
use std::sync::atomic::Ordering;

fn scripted(behavior: SummaryBehavior) -> Arc<CompactionGateway> {
    CompactionGateway::new(behavior)
}

fn as_gateway(gateway: &Arc<CompactionGateway>) -> Option<Arc<dyn ModelGateway>> {
    Some(gateway.clone() as Arc<dyn ModelGateway>)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_compaction_replaces_the_context_and_saves_one_record() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text(
        "Goal: finish the fixture task. Next steps: report the result.".into(),
    ));
    host.set_test_gateway(as_gateway(&gateway));
    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(Some(FIXTURE_WINDOW)),
            earlier_conversation(),
        ))
        .await
        .unwrap();
    let request = short_request();
    let receipt = session
        .submit(SubmitRequest {
            request_key: "first".into(),
            blocks: request.clone(),
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();
    assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 1);
    assert_eq!(gateway.main_calls.load(Ordering::SeqCst), 1);
    let usage = session.context_usage().unwrap();
    assert_eq!(usage.context_window, Some(FIXTURE_WINDOW));
    assert!(usage.auto_compact);
    assert_eq!(usage.compact_threshold, 70);
    assert!(
        usage.estimate_tokens < FIXTURE_WINDOW,
        "the compacted material is far below the window: {}",
        usage.estimate_tokens
    );

    let id = session.target().conversation_id().as_str().to_owned();
    let record = saved_record(store.path(), &id);
    let history = record["history"].as_array().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["trigger"], "auto");
    let blocks = record["context"]["blocks"].as_array().unwrap();
    // The brief, then the work's request and its trailing tool declaration
    // kept in the retained tail, and the model's final answer.
    assert_eq!(blocks.len(), 4, "{blocks:?}");
    assert_eq!(blocks[0]["meta"]["source"], "tars:compaction");
    assert_eq!(blocks[0]["content"]["value"]["role"], "user");
    assert_eq!(blocks[1]["id"], request[0].id().0.to_string());
    assert_eq!(blocks[2]["content"]["shape"], "tool_change");
    assert_eq!(blocks[3]["content"]["value"]["role"], "assistant");

    let record_id_value = history[0]["record_id"]
        .as_str()
        .or_else(|| history[0]["id"].as_str())
        .unwrap();
    assert!(history_record_exists(store.path(), &id, record_id_value));
    let document = session.read_history_record(record_id_value).unwrap();
    assert_eq!(
        document
            .replacements
            .iter()
            .flat_map(|r| &r.originals)
            .count(),
        4,
        "the earlier four blocks; round-0 request and declaration stay in the tail"
    );
    assert_eq!(history[0]["removed_block_count"], 4);
    assert_eq!(
        document.trigger,
        tars_context::compact::HistoryTrigger::Auto
    );
    assert_eq!(session.history().len(), 1);

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abandoned_summary_keeps_the_context_and_leaves_no_history() {
    for behavior in [SummaryBehavior::Fail, SummaryBehavior::Empty] {
        let store = tempfile::tempdir().unwrap();
        let host = SessionHost::new(Some(store.path().into()));
        let gateway = scripted(behavior);
        host.set_test_gateway(as_gateway(&gateway));
        let session = host
            .create(PreparedCreate::persistent(
                compacting_definition(Some(FIXTURE_WINDOW)),
                earlier_conversation(),
            ))
            .await
            .unwrap();
        let mut progress = session.subscribe_progress();
        let receipt = session
            .submit(SubmitRequest {
                request_key: "first".into(),
                blocks: short_request(),
            })
            .unwrap();
        finished(&session, &receipt.work).await;
        session.wait_saved().await.unwrap();
        assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 1);
        let id = session.target().conversation_id().as_str().to_owned();
        let record = saved_record(store.path(), &id);
        assert!(
            record
                .get("history")
                .and_then(|history| history.as_array())
                .is_none_or(|history| history.is_empty())
        );
        assert_eq!(
            record["context"]["blocks"].as_array().unwrap().len(),
            7,
            "the four earlier blocks, the request, its tool declaration and the final answer"
        );
        let mut abandoned = 0;
        while let Ok(event) = progress.try_recv() {
            if let tars_execution::session::ProgressUpdate::Compaction(
                tars_context::compact::CompactionProgress::Abandoned { .. },
            ) = &event.update
            {
                abandoned += 1;
            }
        }
        assert!(abandoned >= 1, "abandonment is reported through progress");
        assert_eq!(history_row_count(store.path(), &id), 0);
        host.close(&session.target(), ClosePolicy::Save)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overflow_refusal_forces_one_compaction_with_auto_off() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text(
        "Goal: continue. Next steps: finish the fixture work.".into(),
    ));
    gateway
        .main_overflow
        .store(true, std::sync::atomic::Ordering::SeqCst);
    host.set_test_gateway(as_gateway(&gateway));
    let session = host
        .create(PreparedCreate::persistent(
            // A window large enough that the estimate alone never triggers.
            compacting_definition(Some(1_000_000)),
            Context::new(),
        ))
        .await
        .unwrap();
    session.set_auto_compact(false).unwrap();
    session.wait_saved().await.unwrap();
    let first = session
        .submit(SubmitRequest {
            request_key: "overflow".into(),
            // Large enough that a brief in its place saves more than the
            // restated tool declaration costs.
            blocks: vec![text_block(3_000)],
        })
        .unwrap();
    finished(&session, &first.work).await;
    session.wait_saved().await.unwrap();
    assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 0);

    let second = session
        .submit(SubmitRequest {
            request_key: "after-overflow".into(),
            blocks: vec![text_block(200)],
        })
        .unwrap();
    finished(&session, &second.work).await;
    session.wait_saved().await.unwrap();
    assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 1);
    let id = session.target().conversation_id().as_str().to_owned();
    let record = saved_record(store.path(), &id);
    let history = record["history"].as_array().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["trigger"], "passive");
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be11_a_second_compaction_keeps_the_first_brief_and_summarizes_after_it() {
    use tars_context::compact::BlockStatus;
    use tars_context::compact::summary::SUMMARY_SOURCE;
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text(
        "Goal: continue the fixture work. Next steps: finish.".into(),
    ));
    // Byte-based estimates, so the sizes below decide each trigger.
    gateway.main_without_usage.store(true, Ordering::SeqCst);
    host.set_test_gateway(as_gateway(&gateway));
    // A 3,800-token trigger line, so the chain budget, min(4_000, (line − prefix) / 2),
    // holds two briefs and no merge follows. The first work compacts the
    // seeded conversation and keeps its own 2,200-token input; the second
    // work's 1,000-token input brings that input back over the line.
    let mut definition = compacting_definition(Some(4_000));
    definition.compact_threshold = 95;
    let session = host
        .create(PreparedCreate::persistent(
            definition,
            earlier_conversation(),
        ))
        .await
        .unwrap();
    let seeded: Vec<BlockId> = session
        .read_materials()
        .unwrap()
        .context
        .blocks()
        .iter()
        .map(ContextBlock::id)
        .collect();
    let first = vec![text_block(6_600)];
    let first_id = first[0].id();
    let receipt = session
        .submit(SubmitRequest {
            request_key: "one".into(),
            blocks: first,
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();
    assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 1);
    let after_first = session.read_materials().unwrap().context;
    let after_first = after_first.blocks();
    // [S1, first request, tool declaration, first answer]
    assert_eq!(after_first.len(), 4);
    let brief_one = after_first[0].clone();
    assert_eq!(brief_one.meta().source.as_deref(), Some(SUMMARY_SOURCE));
    assert_eq!(after_first[1].id(), first_id);
    let first_declaration = after_first[2].id();
    let first_answer = after_first[3].id();

    let second = vec![text_block(3_000)];
    let second_id = second[0].id();
    let receipt = session
        .submit(SubmitRequest {
            request_key: "two".into(),
            blocks: second,
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();
    assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 2);

    // The second request is the normal material up to `second` followed by
    // the instruction: the first brief comes along as background, unchanged.
    let request: Vec<BlockId> = {
        let inputs = gateway.summary_inputs.lock().unwrap();
        assert_eq!(inputs.len(), 2);
        assert!(
            inputs[1]
                .iter()
                .any(|block| block.id() == brief_one.id() && *block == brief_one)
        );
        inputs[1].iter().map(ContextBlock::id).collect()
    };
    assert_eq!(
        request[..request.len() - 1],
        [brief_one.id(), first_id, first_declaration, first_answer,]
    );

    let context = session.read_materials().unwrap().context;
    let blocks = context.blocks();
    assert_eq!(
        blocks.len(),
        5,
        "[S1, declaration, S2, second request, answer]"
    );
    assert_eq!(blocks[0], brief_one, "the first brief is never rewritten");
    assert!(matches!(blocks[1].content(), BlockContent::ToolChange(_)));
    assert_eq!(blocks[2].meta().source.as_deref(), Some(SUMMARY_SOURCE));
    assert_ne!(blocks[2].id(), brief_one.id());
    assert_eq!(blocks[3].id(), second_id);

    let history = session.history();
    assert_eq!(history.len(), 2);
    let second_record = session.read_history_record(&history[1].record_id).unwrap();
    let originals: Vec<BlockId> = second_record
        .replacements
        .iter()
        .flat_map(|r| &r.originals)
        .map(ContextBlock::id)
        .collect();
    assert_eq!(
        originals,
        [first_id, first_declaration, first_answer],
        "the first work and its declaration; never the head or round-0 second request"
    );
    assert_eq!(history[1].removed_block_count, 3);

    // Expansion puts every original back in order, each marked by the
    // record that removed it.
    let expanded = session.expanded_conversation(None).unwrap();
    assert!(expanded.unreadable_records.is_empty());
    let one = BlockStatus::Summarized(history[0].record_id.clone());
    let two = BlockStatus::Summarized(history[1].record_id.clone());
    let shown: Vec<(BlockId, BlockStatus)> = expanded
        .blocks
        .iter()
        .map(|block| (block.block.id(), block.status.clone()))
        .collect();
    let mut expected: Vec<(BlockId, BlockStatus)> =
        seeded.iter().map(|id| (*id, one.clone())).collect();
    expected.push((first_id, two.clone()));
    assert_eq!(&shown[..5], &expected[..]);
    // The first work's tool declaration sat after its request and was
    // summarized in the second compaction.
    assert_eq!(shown[5], (first_declaration, two.clone()));
    assert!(matches!(
        expanded.blocks[5].block.content(),
        causa::kernel::BlockContent::ToolChange(_)
    ));
    assert_eq!(shown[6], (first_answer, two));
    assert_eq!(shown[7], (second_id, BlockStatus::Original));
    assert_eq!(shown[8], (blocks[4].id(), BlockStatus::Original));
    assert_eq!(shown.len(), 9);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be13_an_automatic_summary_that_overfills_the_chain_is_followed_by_a_merge() {
    use tars_context::compact::{CompactionProgress, RewriteKind};
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text(format!(
        "Goal: continue the fixture work. Next steps: finish. {}",
        "detail ".repeat(80)
    )));
    gateway.main_without_usage.store(true, Ordering::SeqCst);
    host.set_test_gateway(as_gateway(&gateway));
    // A 1,200-token line gives the chain about 380 tokens (capped at available / 2),
    // so two ~260-token briefs exceed the budget and the second summary triggers a merge.
    let mut definition = compacting_definition(Some(3_000));
    definition.compact_threshold = 40;
    let session = host
        .create(PreparedCreate::persistent(
            definition,
            earlier_conversation(),
        ))
        .await
        .unwrap();
    let mut progress = session.subscribe_progress();
    let mut requests = Vec::new();
    for (key, bytes) in [("one", 1_500), ("two", 600)] {
        let input = vec![text_block(bytes)];
        requests.push(input[0].id());
        let receipt = session
            .submit(SubmitRequest {
                request_key: key.into(),
                blocks: input,
            })
            .unwrap();
        finished(&session, &receipt.work).await;
        session.wait_saved().await.unwrap();
    }
    // Two briefs and the merge.
    assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 3);
    let history = session.history();
    let kinds: Vec<RewriteKind> = history.iter().map(|entry| entry.kind).collect();
    assert_eq!(
        kinds,
        [
            RewriteKind::Summarize,
            RewriteKind::Summarize,
            RewriteKind::Merge
        ]
    );

    // [one declaration, the merged brief, second request, answer]
    let context = session.read_materials().unwrap().context;
    let blocks = context.blocks();
    assert_eq!(blocks.len(), 4, "{blocks:?}");
    assert!(matches!(
        blocks[0].content(),
        causa::kernel::BlockContent::ToolChange(_)
    ));
    assert_eq!(
        blocks[1].meta().source.as_deref(),
        Some(tars_context::compact::SUMMARY_SOURCE)
    );
    assert_eq!(blocks[2].id(), requests[1]);

    // The merge request is the chain and the instruction; the merge record
    // holds the chain it replaced.
    let merge_request = gateway.summary_inputs.lock().unwrap()[2].clone();
    let merge_record = session.read_history_record(&history[2].record_id).unwrap();
    let chain: Vec<BlockId> = merge_record.replacements[0]
        .originals
        .iter()
        .map(ContextBlock::id)
        .collect();
    assert_eq!(chain.len(), 3, "the declaration and two briefs");
    let sent: Vec<BlockId> = merge_request.iter().map(ContextBlock::id).collect();
    assert_eq!(sent[..3], chain[..]);
    assert_eq!(sent.len(), 4);
    assert_eq!(
        merge_record.replacements[0].inserted_ids,
        [blocks[0].id(), blocks[1].id()]
    );

    // Each step reported itself: three attempts, three records.
    let (mut started, mut records) = (0, Vec::new());
    while let Ok(event) = progress.try_recv() {
        if let tars_execution::session::ProgressUpdate::Compaction(update) = &event.update {
            match update {
                CompactionProgress::Started { .. } => started += 1,
                CompactionProgress::Finished { record, .. } => records.push(record.clone()),
                other => panic!("unexpected compaction progress {other:?}"),
            }
        }
    }
    assert_eq!(started, 3);
    let indexed: Vec<String> = history
        .iter()
        .map(|entry| entry.record_id.clone())
        .collect();
    assert_eq!(records, indexed);

    // Expanded, the whole conversation comes back once, in order.
    let expanded = session.expanded_conversation(None).unwrap();
    assert!(expanded.unreadable_records.is_empty());
    let shown: Vec<BlockId> = expanded
        .blocks
        .iter()
        .map(|block| block.block.id())
        .collect();
    assert_eq!(shown.iter().filter(|id| **id == requests[0]).count(), 1);
    assert_eq!(shown.iter().filter(|id| **id == requests[1]).count(), 1);
    assert!(
        expanded
            .blocks
            .iter()
            .all(|block| block.block.meta().source.as_deref()
                != Some(tars_context::compact::SUMMARY_SOURCE))
    );
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_the_summary_leaves_the_context_and_history_untouched() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Block);
    host.set_test_gateway(as_gateway(&gateway));
    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(Some(FIXTURE_WINDOW)),
            earlier_conversation(),
        ))
        .await
        .unwrap();
    let receipt = session
        .submit(SubmitRequest {
            request_key: "blocked".into(),
            blocks: short_request(),
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), gateway.entered.notified())
        .await
        .unwrap();
    session.cancel(&receipt.work).unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();
    assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 1);
    let id = session.target().conversation_id().as_str().to_owned();
    let record = saved_record(store.path(), &id);
    assert!(
        record
            .get("history")
            .and_then(|history| history.as_array())
            .is_none_or(|history| history.is_empty())
    );
    assert_eq!(
        record["context"]["blocks"].as_array().unwrap().len(),
        6,
        "cancellation returns the untouched material: the earlier blocks, the request and its tool declaration"
    );
    assert_eq!(history_row_count(store.path(), &id), 0);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unwritable_history_abandons_the_compaction_and_keeps_the_round() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text(
        "summary that cannot be stored".into(),
    ));
    host.set_test_gateway(as_gateway(&gateway));
    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(Some(FIXTURE_WINDOW)),
            earlier_conversation(),
        ))
        .await
        .unwrap();
    let id = session.target().conversation_id().as_str().to_owned();
    // Inject a SQLite trigger to block inserts into history_records.
    set_history_write_blocked(store.path(), true);
    let receipt = session
        .submit(SubmitRequest {
            request_key: "first".into(),
            blocks: short_request(),
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();
    let record = saved_record(store.path(), &id);
    assert!(
        record
            .get("history")
            .and_then(|history| history.as_array())
            .is_none_or(|history| history.is_empty())
    );
    assert_eq!(
        record["context"]["blocks"].as_array().unwrap().len(),
        7,
        "the round still went out with the original material and its final answer"
    );
    set_history_write_blocked(store.path(), false);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reopening_restores_settings_and_cleans_unreferenced_records() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text("first summary body".into()));
    host.set_test_gateway(as_gateway(&gateway));
    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(Some(FIXTURE_WINDOW)),
            earlier_conversation(),
        ))
        .await
        .unwrap();
    let request = short_request();
    let request_id = request[0].id();
    let receipt = session
        .submit(SubmitRequest {
            request_key: "first".into(),
            blocks: request,
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();
    let id = session.target().conversation_id().as_str().to_owned();
    let record = saved_record(store.path(), &id);
    let record_id_value = record["history"][0]["record_id"]
        .as_str()
        .or_else(|| record["history"][0]["id"].as_str())
        .unwrap()
        .to_owned();
    let stray_id = uuid::Uuid::now_v7().to_string();
    insert_stray_history_row(store.path(), &id, &stray_id);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let reopened = host
        .open(session.target().conversation_id().clone())
        .await
        .unwrap();
    assert!(
        !history_record_exists(store.path(), &id, &stray_id),
        "unreferenced records are removed on open"
    );
    assert!(history_record_exists(store.path(), &id, &record_id_value));
    let settings = reopened.compaction_settings().unwrap();
    assert!(settings.auto_compact);
    assert_eq!(settings.compact_threshold, 70);
    assert_eq!(settings.context_window, Some(FIXTURE_WINDOW));
    assert_eq!(reopened.history().len(), 1);
    // Opening and reading the current materials read no record file; the
    // expansion reads the one record it reaches.
    reopened.read_materials().unwrap();
    assert_eq!(reopened.record_reads(), 0);
    let expanded = reopened.expanded_conversation(None).unwrap();
    assert!(expanded.unreadable_records.is_empty());
    assert_eq!(reopened.record_reads(), 1);
    let summarized = expanded
        .blocks
        .iter()
        .filter(|block| {
            block.status == tars_context::compact::BlockStatus::Summarized(record_id_value.clone())
        })
        .count();
    // The four earlier blocks were summarized; the round-0 request and the
    // tool declaration after it stayed in the retained tail.
    assert_eq!(summarized, 4);
    let kept: Vec<_> = expanded
        .blocks
        .iter()
        .filter(|block| block.block.id() == request_id)
        .map(|block| block.status.clone())
        .collect();
    assert_eq!(kept, vec![tars_context::compact::BlockStatus::Original]);
    assert_eq!(
        reopened
            .read_history_record(&record_id_value)
            .unwrap()
            .replacements
            .iter()
            .flat_map(|r| &r.originals)
            .count(),
        4,
        "the four summarized earlier blocks"
    );
    // A deleted referenced record is reported on read, not at open.
    delete_history_record_row(store.path(), &id, &record_id_value);
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
    let reopened_again = host
        .open(session.target().conversation_id().clone())
        .await
        .unwrap();
    assert_eq!(reopened_again.history().len(), 1);
    assert!(
        reopened_again
            .read_history_record(&record_id_value)
            .is_err()
    );
    host.close(&reopened_again.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manual_compaction_refuses_unpaired_material() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text("unused".into()));
    host.set_test_gateway(as_gateway(&gateway));
    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(None),
            Context::new(),
        ))
        .await
        .unwrap();
    let call = ContextBlock::new(
        causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::BlockContent::ToolCall(causa::kernel::ToolCallPayload::new(
            "alpha",
            serde_json::json!({}),
        )),
        Default::default(),
    );
    let version = session.read_materials().unwrap().version;
    session.edit(version, vec![call]).unwrap();
    session.wait_saved().await.unwrap();
    let error = session.compact().await.unwrap_err();
    assert!(
        matches!(error, ApplicationError::Repair(_)),
        "unpaired material is refused: {error}"
    );
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be06_saved_context_tool_result_artifact_reference_roundtrip_reads_zero_records() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text("Summary brief text.".into()));
    host.set_test_gateway(as_gateway(&gateway));
    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(None),
            Context::new(),
        ))
        .await
        .unwrap();
    let receipt = session
        .submit(SubmitRequest {
            request_key: "k1".into(),
            blocks: vec![text_block(1_200), text_block(1_200)],
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();

    let outcome = session.compact().await.unwrap();
    session.wait_saved().await.unwrap();
    let record_id = outcome.record.record_id;

    let history_doc = session.read_history_record(&record_id).unwrap();
    let orig_block = &history_doc.replacements[0].originals[0];
    let orig_block_id = orig_block.id().0;
    let orig_text = tars_context::compact::block_to_text(orig_block);

    assert!(session.artifacts().is_some());
    use causa::kernel::ArtifactStore;
    let artifacts = session.artifacts().unwrap();
    let data = artifacts
        .read(&format!("{record_id}/{orig_block_id}"), None)
        .await
        .unwrap();
    assert_eq!(data, orig_text.as_bytes());

    let call_id = causa::kernel::BlockId::new(uuid::Uuid::now_v7());
    let call_block = ContextBlock::new(
        call_id,
        causa::kernel::BlockContent::ToolCall(causa::kernel::ToolCallPayload::new(
            "echo",
            serde_json::json!({}),
        )),
        Default::default(),
    );
    let mut output = causa::kernel::ToolOutput::new(serde_json::Value::String("short note".into()));
    output.artifact = Some(causa::kernel::ArtifactRef::new(
        format!("{record_id}/{orig_block_id}"),
        orig_text.len(),
        causa::kernel::ArtifactKind::FullOutput,
        true,
    ));
    let result_block = ContextBlock::new(
        causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::BlockContent::ToolResult(causa::kernel::ToolResultPayload::new(
            call_id,
            causa::kernel::ToolResultStatus::Succeeded,
            output,
        )),
        Default::default(),
    );

    let mut blocks = session.read_materials().unwrap().context.blocks().to_vec();
    blocks.push(call_block);
    blocks.push(result_block.clone());
    let version = session.read_materials().unwrap().version;
    session.edit(version, blocks).unwrap();
    session.wait_saved().await.unwrap();

    let target = session.target().clone();
    host.close(&target, ClosePolicy::Save).await.unwrap();

    // Reopen session: context still carries reference, reads ZERO record files
    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    assert_eq!(
        reopened.record_reads(),
        0,
        "reopening must read zero record files"
    );
    let materials = reopened.read_materials().unwrap();
    assert_eq!(
        reopened.record_reads(),
        0,
        "reading materials must read zero record files"
    );

    let found_result = materials
        .context
        .blocks()
        .iter()
        .find(|b| b.id() == result_block.id())
        .expect("result block must be present");
    let causa::kernel::BlockContent::ToolResult(res) = found_result.content() else {
        panic!("expected ToolResult");
    };
    let art_ref = res
        .output
        .artifact
        .as_ref()
        .expect("artifact must be preserved");
    assert_eq!(art_ref.id, format!("{record_id}/{orig_block_id}"));
    assert_eq!(art_ref.size_bytes, orig_text.len());
    assert_eq!(art_ref.kind, causa::kernel::ArtifactKind::FullOutput);
    assert!(art_ref.persisted);

    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be06_save_refused_for_unindexed_record_or_foreign_session() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text("Summary.".into()));
    host.set_test_gateway(as_gateway(&gateway));

    // Session 1: compacted, has history record
    let s1 = host
        .create(PreparedCreate::persistent(
            compacting_definition(None),
            Context::new(),
        ))
        .await
        .unwrap();
    let r1 = s1
        .submit(SubmitRequest {
            request_key: "s1-k1".into(),
            blocks: vec![text_block(1_200)],
        })
        .unwrap();
    finished(&s1, &r1.work).await;
    s1.wait_saved().await.unwrap();
    let outcome1 = s1.compact().await.unwrap();
    s1.wait_saved().await.unwrap();
    let s1_record_id = outcome1.record.record_id;
    let s1_orig_id = s1.read_history_record(&s1_record_id).unwrap().replacements[0].originals[0]
        .id()
        .0;

    // Session 2: uncompacted, tries to reference session 1's record
    let s2 = host
        .create(PreparedCreate::persistent(
            compacting_definition(None),
            Context::new(),
        ))
        .await
        .unwrap();
    let before_record = saved_record(store.path(), s2.target().conversation_id().as_str());

    let call_id = causa::kernel::BlockId::new(uuid::Uuid::now_v7());
    let call_block = ContextBlock::new(
        call_id,
        causa::kernel::BlockContent::ToolCall(causa::kernel::ToolCallPayload::new(
            "echo",
            serde_json::json!({}),
        )),
        Default::default(),
    );
    let mut output = causa::kernel::ToolOutput::new(serde_json::Value::String("val".into()));
    output.artifact = Some(causa::kernel::ArtifactRef::new(
        format!("{s1_record_id}/{s1_orig_id}"),
        10,
        causa::kernel::ArtifactKind::FullOutput,
        true,
    ));
    let result_block = ContextBlock::new(
        causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::BlockContent::ToolResult(causa::kernel::ToolResultPayload::new(
            call_id,
            causa::kernel::ToolResultStatus::Succeeded,
            output,
        )),
        Default::default(),
    );

    let version = s2.read_materials().unwrap().version;
    let edit_res = s2.edit(version, vec![call_block, result_block]);
    assert!(
        matches!(edit_res, Err(ApplicationError::Store(_))),
        "referencing another session's record must be refused"
    );

    // Stored record remains unchanged
    let after_record = saved_record(store.path(), s2.target().conversation_id().as_str());
    assert_eq!(before_record, after_record);

    host.close(&s1.target(), ClosePolicy::Save).await.unwrap();
    host.close(&s2.target(), ClosePolicy::Save).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be08_compaction_brief_ends_with_recall_pointer_and_recall_lists_originals() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));

    struct DynamicRecallGateway {
        target_record_id: std::sync::Mutex<Option<String>>,
        main_rounds: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl causa::kernel::ModelGateway for DynamicRecallGateway {
        async fn invoke(
            &self,
            request: &causa::kernel::ModelRequest,
            _: &causa::kernel::CallControl,
        ) -> Result<causa::kernel::ModelOutput, causa::kernel::ModelInvokeError> {
            if is_summary_request(request) {
                let mut out = causa::kernel::ModelOutput::new(
                    causa::kernel::ModelResponse {
                        items: vec![causa::kernel::ModelItem::text(
                            "Goal: test recall pointer in brief.",
                        )],
                    },
                    causa::kernel::ModelStopReason::EndTurn,
                );
                out.usage = Some(causa::kernel::ModelUsage::new(400, 30));
                return Ok(out);
            }
            let round = self.main_rounds.fetch_add(1, Ordering::SeqCst);
            let target = self.target_record_id.lock().unwrap().clone();
            if let Some(record_id) = target
                && round == 1
            {
                Ok(causa::kernel::ModelOutput::new(
                    causa::kernel::ModelResponse {
                        items: vec![causa::kernel::ModelItem::tool_call(
                            causa::kernel::ToolCallDraft::new(
                                "recall",
                                serde_json::json!({ "id": record_id }),
                            ),
                        )],
                    },
                    causa::kernel::ModelStopReason::ToolUse,
                ))
            } else {
                let mut out = causa::kernel::ModelOutput::new(
                    causa::kernel::ModelResponse {
                        items: vec![causa::kernel::ModelItem::text("done")],
                    },
                    causa::kernel::ModelStopReason::EndTurn,
                );
                out.usage = Some(causa::kernel::ModelUsage::new(MAIN_INPUT_TOKENS, 20));
                Ok(out)
            }
        }
    }

    let gateway = Arc::new(DynamicRecallGateway {
        target_record_id: std::sync::Mutex::new(None),
        main_rounds: std::sync::atomic::AtomicUsize::new(0),
    });
    host.set_test_gateway(Some(gateway.clone() as Arc<dyn ModelGateway>));

    let mut def = compacting_definition(None);
    def.max_tool_calls = Some(5);
    let session = host
        .create(PreparedCreate::persistent(def, Context::new()))
        .await
        .unwrap();

    let receipt = session
        .submit(SubmitRequest {
            request_key: "init".into(),
            blocks: vec![text_block(1_200), text_block(1_200)],
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();

    let outcome = session.compact().await.unwrap();
    session.wait_saved().await.unwrap();
    let record_id = outcome.record.record_id.clone();
    *gateway.target_record_id.lock().unwrap() = Some(record_id.clone());

    let snapshot = session.read_materials().unwrap();
    let brief_block = snapshot
        .context
        .blocks()
        .iter()
        .find(|b| b.meta().source.as_deref() == Some(tars_context::compact::SUMMARY_SOURCE))
        .expect("brief block must exist");
    let brief_text = match brief_block.content() {
        causa::kernel::BlockContent::Message { parts, .. } => parts
            .iter()
            .find_map(|p| match p {
                causa::kernel::ContentPart::Text(t) => Some(t.0.as_str()),
                _ => None,
            })
            .unwrap(),
        _ => panic!("expected message block"),
    };
    let expected_pointer = format!("Original messages: recall id={record_id}");
    assert_eq!(
        brief_text.lines().last().unwrap(),
        expected_pointer.as_str()
    );

    let receipt2 = session.submit(request("use recall")).unwrap();
    finished(&session, &receipt2.work).await;
    session.wait_saved().await.unwrap();

    let snapshot2 = session.read_materials().unwrap();
    let recall_result = snapshot2
        .context
        .blocks()
        .iter()
        .find_map(|b| match b.content() {
            causa::kernel::BlockContent::ToolResult(payload) => Some(payload),
            _ => None,
        })
        .expect("recall result must be present in context");
    assert_eq!(
        recall_result.status,
        causa::kernel::ToolResultStatus::Succeeded
    );
    let output_str = recall_result.output.content.as_str().unwrap();
    assert!(
        output_str.contains(&record_id),
        "recall output must contain record id: {output_str}"
    );

    host.close(&session.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be09_application_export_drops_own_artifact_references_and_imports() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text("Summary brief text.".into()));
    host.set_test_gateway(as_gateway(&gateway));

    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(None),
            Context::new(),
        ))
        .await
        .unwrap();

    let receipt = session
        .submit(SubmitRequest {
            request_key: "k1".into(),
            blocks: vec![text_block(1_200), text_block(1_200)],
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();

    let outcome = session.compact().await.unwrap();
    session.wait_saved().await.unwrap();
    let record_id = outcome.record.record_id;

    let history_doc = session.read_history_record(&record_id).unwrap();
    let orig_block = &history_doc.replacements[0].originals[0];
    let orig_block_id = orig_block.id().0;

    let call_id = causa::kernel::BlockId::new(uuid::Uuid::now_v7());
    let call_block = ContextBlock::new(
        call_id,
        causa::kernel::BlockContent::ToolCall(causa::kernel::ToolCallPayload::new(
            "echo",
            serde_json::json!({}),
        )),
        Default::default(),
    );
    let mut output = causa::kernel::ToolOutput::new(serde_json::Value::String("short note".into()));
    output.artifact = Some(causa::kernel::ArtifactRef::new(
        format!("{record_id}/{orig_block_id}"),
        10,
        causa::kernel::ArtifactKind::FullOutput,
        true,
    ));
    let result_block = ContextBlock::new(
        causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::BlockContent::ToolResult(causa::kernel::ToolResultPayload::new(
            call_id,
            causa::kernel::ToolResultStatus::Succeeded,
            output,
        )),
        Default::default(),
    );

    let mut blocks = session.read_materials().unwrap().context.blocks().to_vec();
    blocks.push(call_block);
    blocks.push(result_block);
    let version = session.read_materials().unwrap().version;
    session.edit(version, blocks).unwrap();
    session.wait_saved().await.unwrap();

    // A reference to this session's own record is supported material: repair
    // inspection is ready and new input is admitted.
    assert!(session.inspect_repair(None).unwrap().diagnosis.is_ready());
    let receipt = session
        .submit(SubmitRequest {
            request_key: "k2".into(),
            blocks: vec![text_block(10)],
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();

    let snapshot = session.read_materials().unwrap();
    let export_folder = tempfile::tempdir().unwrap();
    let export_path = export_folder.path().join("exported_materials.json");
    crate::material::save_new(&export_path, &snapshot.detached_context()).unwrap();

    let loaded_context = crate::material::load(&export_path).unwrap();
    let exported_result = loaded_context
        .blocks()
        .iter()
        .find_map(|b| match b.content() {
            causa::kernel::BlockContent::ToolResult(res) => Some(res),
            _ => None,
        })
        .expect("exported tool result present");
    assert!(exported_result.output.artifact.is_none());
    assert!(
        exported_result
            .notes
            .iter()
            .any(|n| n.0 == crate::material::DETACHED_HISTORY_NOTE)
    );

    let new_store = tempfile::tempdir().unwrap();
    let new_host = SessionHost::new(Some(new_store.path().into()));
    new_host.set_test_gateway(as_gateway(&gateway));
    let new_session = new_host
        .create(PreparedCreate::persistent(
            compacting_definition(None),
            loaded_context,
        ))
        .await
        .unwrap();
    new_session.wait_saved().await.unwrap();

    let target = session.target().clone();
    host.close(&target, ClosePolicy::Save).await.unwrap();
    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    let reopened_snapshot = reopened.read_materials().unwrap();
    let reopened_result = reopened_snapshot
        .context
        .blocks()
        .iter()
        .find_map(|b| match b.content() {
            causa::kernel::BlockContent::ToolResult(res) => Some(res),
            _ => None,
        })
        .expect("tool result present in reopened session");
    assert!(
        reopened_result.output.artifact.is_some(),
        "original session must keep its reference"
    );
    assert_eq!(
        reopened_result.output.artifact.as_ref().unwrap().id,
        format!("{record_id}/{orig_block_id}")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be16_save_and_repair_accept_own_artifact_and_refuse_missing_unreadable_and_foreign() {
    use causa::kernel::{ArtifactHint, ArtifactKind, ArtifactStore};

    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text("Summary.".into()));
    host.set_test_gateway(as_gateway(&gateway));

    let s1 = host
        .create(PreparedCreate::persistent(
            compacting_definition(None),
            Context::new(),
        ))
        .await
        .unwrap();

    let payload = b"spilled full output for save & repair test";
    let art_ref = s1
        .artifacts()
        .unwrap()
        .persist(
            payload,
            ArtifactHint::new(
                "read_file",
                causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
                ArtifactKind::FullOutput,
            ),
        )
        .await
        .unwrap();

    let call_id = causa::kernel::BlockId::new(uuid::Uuid::now_v7());
    let call_block = ContextBlock::new(
        call_id,
        causa::kernel::BlockContent::ToolCall(causa::kernel::ToolCallPayload::new(
            "read_file",
            serde_json::json!({}),
        )),
        Default::default(),
    );
    let mut output = causa::kernel::ToolOutput::new(serde_json::Value::String("preview".into()));
    output.truncation = causa::kernel::Truncation::Middle;
    output.artifact = Some(art_ref.clone());
    let result_block = ContextBlock::new(
        causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::BlockContent::ToolResult(causa::kernel::ToolResultPayload::new(
            call_id,
            causa::kernel::ToolResultStatus::Succeeded,
            output,
        )),
        Default::default(),
    );

    let v1 = s1.read_materials().unwrap().version;
    s1.edit(v1, vec![call_block.clone(), result_block.clone()])
        .unwrap();
    s1.wait_saved().await.unwrap();

    // Own existing readable artifact is accepted by repair inspection and admission.
    assert!(s1.inspect_repair(None).unwrap().diagnosis.is_ready());
    let r1 = s1
        .submit(SubmitRequest {
            request_key: "own-artifact-ok".into(),
            blocks: vec![text_block(10)],
        })
        .unwrap();
    finished(&s1, &r1.work).await;
    s1.wait_saved().await.unwrap();

    // Foreign session referencing s1's artifact:<id> is refused by repair and save.
    let s2 = host
        .create(PreparedCreate::persistent(
            compacting_definition(None),
            Context::new(),
        ))
        .await
        .unwrap();
    let v2 = s2.read_materials().unwrap().version;
    s2.edit(v2, vec![call_block, result_block]).unwrap();
    let s2_save_err = s2.wait_saved().await.unwrap_err();
    assert!(
        matches!(s2_save_err, ApplicationError::SaveBlocked(_)),
        "foreign spilled artifact must block save: {s2_save_err}"
    );
    assert!(
        !s2.inspect_repair(None).unwrap().diagnosis.is_ready(),
        "foreign spilled artifact must be reported by repair inspection"
    );
    host.close(&s2.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();

    // Missing artifact row on s1: repair flags UnsupportedReference, submit refuses, save blocks.
    let s1_id = s1.target().conversation_id().as_str().to_owned();
    let art_uuid = art_ref.id.strip_prefix("artifact:").unwrap();
    delete_artifact_row(store.path(), &s1_id, art_uuid);

    let diag = s1.inspect_repair(None).unwrap().diagnosis;
    assert!(!diag.is_ready());
    assert!(
        diag.issues
            .iter()
            .any(|i| i.kind == crate::application::RepairIssueKind::UnsupportedReference)
    );
    assert!(s1.submit(request("blocked-by-missing-artifact")).is_err());

    let mut blocks = s1.read_materials().unwrap().context.blocks().to_vec();
    blocks.push(text_block(10));
    let v_missing = s1.read_materials().unwrap().version;
    s1.edit(v_missing, blocks).unwrap();
    let missing_err = s1.wait_saved().await.unwrap_err();
    assert!(matches!(missing_err, ApplicationError::SaveBlocked(_)));

    // Oversized artifact (> 64 MiB) is also refused on repair and save.
    set_artifact_oversized(store.path(), &s1_id, art_uuid);
    assert!(!s1.inspect_repair(None).unwrap().diagnosis.is_ready());
    let retry_err = s1.retry_save().await.unwrap_err();
    assert!(matches!(retry_err, ApplicationError::SaveBlocked(_)));

    host.close(&s1.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_be16_reopen_under_write_lock_cleans_orphan_artifacts_and_keeps_context_and_history_refs()
 {
    use causa::kernel::{ArtifactHint, ArtifactKind, ArtifactStore};

    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text("Goal: summary.".into()));
    host.set_test_gateway(as_gateway(&gateway));

    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(None),
            Context::new(),
        ))
        .await
        .unwrap();
    let artifacts = session.artifacts().unwrap();

    // 1. Artifact that will be summarized into a history record
    let art_hist = artifacts
        .persist(
            b"history-referenced payload",
            ArtifactHint::new(
                "read_file",
                causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
                ArtifactKind::FullOutput,
            ),
        )
        .await
        .unwrap();
    let call_hist = causa::kernel::BlockId::new(uuid::Uuid::now_v7());
    let mut out_hist = causa::kernel::ToolOutput::new(serde_json::Value::String("p-hist".into()));
    out_hist.truncation = causa::kernel::Truncation::Middle;
    out_hist.artifact = Some(art_hist.clone());
    let v = session.read_materials().unwrap().version;
    session
        .edit(
            v,
            vec![
                text_block(1_200),
                ContextBlock::new(
                    call_hist,
                    causa::kernel::BlockContent::ToolCall(causa::kernel::ToolCallPayload::new(
                        "read_file",
                        serde_json::json!({}),
                    )),
                    Default::default(),
                ),
                ContextBlock::new(
                    causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
                    causa::kernel::BlockContent::ToolResult(causa::kernel::ToolResultPayload::new(
                        call_hist,
                        causa::kernel::ToolResultStatus::Succeeded,
                        out_hist,
                    )),
                    Default::default(),
                ),
            ],
        )
        .unwrap();
    session.wait_saved().await.unwrap();

    session.compact().await.unwrap();
    session.wait_saved().await.unwrap();
    assert!(!session.history().is_empty());

    // 2. Artifact that remains in current Context
    let art_ctx = artifacts
        .persist(
            b"context-referenced payload",
            ArtifactHint::new(
                "read_file",
                causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
                ArtifactKind::FullOutput,
            ),
        )
        .await
        .unwrap();
    let call_ctx = causa::kernel::BlockId::new(uuid::Uuid::now_v7());
    let mut out_ctx = causa::kernel::ToolOutput::new(serde_json::Value::String("p-ctx".into()));
    out_ctx.truncation = causa::kernel::Truncation::Middle;
    out_ctx.artifact = Some(art_ctx.clone());
    let mut blocks = session.read_materials().unwrap().context.blocks().to_vec();
    blocks.push(ContextBlock::new(
        call_ctx,
        causa::kernel::BlockContent::ToolCall(causa::kernel::ToolCallPayload::new(
            "read_file",
            serde_json::json!({}),
        )),
        Default::default(),
    ));
    blocks.push(ContextBlock::new(
        causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::BlockContent::ToolResult(causa::kernel::ToolResultPayload::new(
            call_ctx,
            causa::kernel::ToolResultStatus::Succeeded,
            out_ctx,
        )),
        Default::default(),
    ));
    let v2 = session.read_materials().unwrap().version;
    session.edit(v2, blocks).unwrap();
    session.wait_saved().await.unwrap();

    // 3. Orphan artifact persisted on disk but never referenced by Context or HistoryRecord
    let art_orphan = artifacts
        .persist(
            b"orphan payload",
            ArtifactHint::new(
                "read_file",
                causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
                ArtifactKind::FullOutput,
            ),
        )
        .await
        .unwrap();

    let id = session.target().conversation_id().clone();
    let hist_uuid = art_hist.id.strip_prefix("artifact:").unwrap();
    let ctx_uuid = art_ctx.id.strip_prefix("artifact:").unwrap();
    let orphan_uuid = art_orphan.id.strip_prefix("artifact:").unwrap();
    assert!(artifact_row_exists(store.path(), id.as_str(), hist_uuid));
    assert!(artifact_row_exists(store.path(), id.as_str(), ctx_uuid));
    assert!(artifact_row_exists(store.path(), id.as_str(), orphan_uuid));

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // Reopen under write lock: orphan removed, Context + History references kept, 0 artifact reads.
    let reopened = host.open(id.clone()).await.unwrap();
    assert_eq!(
        reopened.artifact_reads(),
        0,
        "reopening a session must not read .artifacts/ files"
    );
    assert!(
        artifact_row_exists(store.path(), id.as_str(), hist_uuid),
        "history-referenced artifact must stay"
    );
    assert!(
        artifact_row_exists(store.path(), id.as_str(), ctx_uuid),
        "context-referenced artifact must stay"
    );
    assert!(
        !artifact_row_exists(store.path(), id.as_str(), orphan_uuid),
        "orphan artifact must be removed"
    );
    host.close(&reopened.target(), ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

fn read_tool_pair(path: &str, body_bytes: usize) -> (ContextBlock, ContextBlock) {
    let call_id = BlockId::new(uuid::Uuid::now_v7());
    let call = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(causa::kernel::ToolCallPayload::new(
            "read_file",
            serde_json::json!({ "path": path, "start_line": 1, "max_lines": 100 }),
        )),
        BlockMeta::default(),
    );
    let result = ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::ToolResult(causa::kernel::ToolResultPayload::new(
            call_id,
            causa::kernel::ToolResultStatus::Succeeded,
            causa::kernel::ToolOutput::new(serde_json::json!({
                "path": path,
                "start_line": 1,
                "end_line": 100,
                "text": "r".repeat(body_bytes),
            })),
        )),
        BlockMeta::default(),
    );
    (call, result)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_mc06_path_a_hot_cache_micro_compacts_and_falls_back_when_gate_unmet() {
    use tars_context::compact::{CompactionProgress, HistoryTrigger, RewriteKind};

    // 1. Hot-cache Path A gate met: micro-compacts with 0 LLM summary calls.
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text("unused brief".into()));
    host.set_test_gateway(as_gateway(&gateway));

    let mut blocks = vec![ContextBlock::text(
        BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::Role::User,
        "initial request",
    )];
    for idx in 0..4 {
        let (call, result) = read_tool_pair(&format!("src/file_{idx}.rs"), 4_800);
        blocks.push(call);
        blocks.push(result);
    }
    blocks.push(ContextBlock::text(
        BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::Role::Assistant,
        "read all four files",
    ));
    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(Some(10_000)),
            Context::from_blocks(blocks).unwrap(),
        ))
        .await
        .unwrap();
    let mut progress = session.subscribe_progress();

    let receipt = session
        .submit(SubmitRequest {
            request_key: "mc06-hot-pass".into(),
            blocks: short_request(),
        })
        .unwrap();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();

    assert_eq!(
        gateway.summary_calls.load(Ordering::SeqCst),
        0,
        "Path A micro-compaction must make 0 LLM summary calls"
    );
    assert_eq!(gateway.main_calls.load(Ordering::SeqCst), 1);

    let history = session.history();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].kind, RewriteKind::MicroCompact);
    assert_eq!(history[0].trigger, HistoryTrigger::Auto);

    let mut micro_events = 0;
    let mut started_or_finished = 0;
    while let Ok(event) = progress.try_recv() {
        if let tars_execution::session::ProgressUpdate::Compaction(update) = &event.update {
            match update {
                CompactionProgress::MicroCompacted {
                    trigger: HistoryTrigger::Auto,
                    cleared_results,
                    estimate_before,
                    estimate_after,
                    record,
                } => {
                    micro_events += 1;
                    assert_eq!(*cleared_results, 4);
                    assert!(estimate_after < estimate_before);
                    assert_eq!(record, &history[0].record_id);
                }
                CompactionProgress::Started { .. } | CompactionProgress::Finished { .. } => {
                    started_or_finished += 1;
                }
                _ => {}
            }
        }
    }
    assert_eq!(micro_events, 1);
    assert_eq!(started_or_finished, 0);

    // Check stubs point to <record_id>/<orig_block_id> and read_artifact reads the original back.
    let saved_blocks = session.read_materials().unwrap().context;
    let stub_artifact_id = saved_blocks
        .blocks()
        .iter()
        .find_map(|b| match b.content() {
            BlockContent::ToolResult(r) => r.output.artifact.as_ref().map(|a| a.id.clone()),
            _ => None,
        })
        .expect("micro-compacted stub carries artifact reference");
    assert!(stub_artifact_id.starts_with(&format!("{}/", history[0].record_id)));
    let recalled = session.read_artifact(&stub_artifact_id).unwrap();
    assert!(recalled.contains(&"r".repeat(200)));

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // 2. Hot-cache Path A gate NOT met (small tool result followed by huge suffix):
    //    0 MicroCompact records; falls back cleanly to LLM Summarize.
    let store2 = tempfile::tempdir().unwrap();
    let host2 = SessionHost::new(Some(store2.path().into()));
    let gateway2 = scripted(SummaryBehavior::Text("Goal: fallback summary.".into()));
    host2.set_test_gateway(as_gateway(&gateway2));

    let (small_call, small_result) = read_tool_pair("src/small.rs", 2_800);
    let fallback_blocks = vec![
        ContextBlock::text(
            BlockId::new(uuid::Uuid::now_v7()),
            causa::kernel::Role::User,
            "initial request",
        ),
        small_call,
        small_result,
        text_block(18_000),
        ContextBlock::text(
            BlockId::new(uuid::Uuid::now_v7()),
            causa::kernel::Role::Assistant,
            "earlier big answer",
        ),
    ];
    let session2 = host2
        .create(PreparedCreate::persistent(
            compacting_definition(Some(10_000)),
            Context::from_blocks(fallback_blocks).unwrap(),
        ))
        .await
        .unwrap();
    let receipt2 = session2
        .submit(SubmitRequest {
            request_key: "mc06-hot-fallback".into(),
            blocks: short_request(),
        })
        .unwrap();
    finished(&session2, &receipt2.work).await;
    session2.wait_saved().await.unwrap();

    assert_eq!(gateway2.summary_calls.load(Ordering::SeqCst), 1);
    let history2 = session2.history();
    assert_eq!(history2.len(), 1);
    assert_eq!(history2[0].kind, RewriteKind::Summarize);
    host2
        .close(&session2.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_mc06_path_b_cold_cache_in_session_and_reopen_with_counterexamples() {
    use std::sync::atomic::AtomicU64;
    use tars_context::compact::{CompactionProgress, HistoryTrigger, RewriteKind};

    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let gateway = scripted(SummaryBehavior::Text("unused".into()));
    host.set_test_gateway(as_gateway(&gateway));

    // Total ~6,500 tokens, well below window=20,000 trigger_line=14,000.
    // Four tool results of ~1,500 tokens each (~6,000 total): the newest stays in
    // the ~3,390-token retained tail while the older three (~4,500 tokens) sit in
    // head_end..k, yielding >=4,000 tokens and >=25% savings once cache goes cold.
    let mut initial_blocks = vec![ContextBlock::text(
        BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::Role::User,
        "initial",
    )];
    for idx in 0..4 {
        let (call, res) = read_tool_pair(&format!("src/cold_{idx}.rs"), 4_500);
        initial_blocks.push(call);
        initial_blocks.push(res);
    }
    initial_blocks.push(ContextBlock::text(
        BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::Role::Assistant,
        "ack",
    ));

    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(Some(20_000)),
            Context::from_blocks(initial_blocks.clone()).unwrap(),
        ))
        .await
        .unwrap();

    // Warm-up turn establishes last_call timestamp in UsageHub.
    let warm = session
        .submit(SubmitRequest {
            request_key: "warm".into(),
            blocks: short_request(),
        })
        .unwrap();
    finished(&session, &warm.work).await;
    session.wait_saved().await.unwrap();
    assert!(session.history().is_empty());
    let last_call_ms = session
        .session_usage()
        .unwrap()
        .last_call
        .expect("warm turn recorded last_call")
        .at_unix_ms();

    let clock_ms = Arc::new(AtomicU64::new(last_call_ms + 4 * 60 * 1_000));
    let clock_clone = clock_ms.clone();
    session.set_compaction_clock_for_test(Arc::new(move || clock_clone.load(Ordering::SeqCst)));

    // Counterexample 1: < 5 minutes idle -> does NOT trigger cold micro-compaction.
    let under_5m = session
        .submit(SubmitRequest {
            request_key: "under-5m".into(),
            blocks: short_request(),
        })
        .unwrap();
    finished(&session, &under_5m.work).await;
    session.wait_saved().await.unwrap();
    assert!(
        session.history().is_empty(),
        "< 5 min idle must not micro-compact"
    );

    // Counterexample 2: >= 5 minutes idle with auto_compact=off -> does NOT trigger.
    let last_call_ms = session
        .session_usage()
        .unwrap()
        .last_call
        .unwrap()
        .at_unix_ms();
    session.set_auto_compact(false).unwrap();
    session.wait_saved().await.unwrap();
    clock_ms.store(last_call_ms + 6 * 60 * 1_000, Ordering::SeqCst);
    let auto_off = session
        .submit(SubmitRequest {
            request_key: "auto-off".into(),
            blocks: short_request(),
        })
        .unwrap();
    finished(&session, &auto_off.work).await;
    session.wait_saved().await.unwrap();
    assert!(
        session.history().is_empty(),
        "auto_compact=off must not cold micro-compact"
    );

    // Positive Path B in-session: auto_compact=on & >= 5 minutes idle -> triggers MicroCompact!
    let last_call_ms = session
        .session_usage()
        .unwrap()
        .last_call
        .unwrap()
        .at_unix_ms();
    session.set_auto_compact(true).unwrap();
    session.wait_saved().await.unwrap();
    clock_ms.store(last_call_ms + 6 * 60 * 1_000, Ordering::SeqCst);
    let mut progress = session.subscribe_progress();
    let cold_turn = session
        .submit(SubmitRequest {
            request_key: "cold-in-session".into(),
            blocks: short_request(),
        })
        .unwrap();
    finished(&session, &cold_turn.work).await;
    session.wait_saved().await.unwrap();

    assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 0);
    let history = session.history();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].kind, RewriteKind::MicroCompact);
    assert_eq!(history[0].trigger, HistoryTrigger::Auto);

    let mut saw_micro = false;
    while let Ok(event) = progress.try_recv() {
        if matches!(
            &event.update,
            tars_execution::session::ProgressUpdate::Compaction(CompactionProgress::MicroCompacted {
                trigger: HistoryTrigger::Auto,
                cleared_results,
                ..
            }) if *cleared_results >= 3
        ) {
            saw_micro = true;
        }
    }
    assert!(saw_micro);
    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();

    // Positive Path B after close & reopen: persisted last_call is restored and >= 5m triggers.
    let session_b = host
        .create(PreparedCreate::persistent(
            compacting_definition(Some(20_000)),
            Context::from_blocks(initial_blocks).unwrap(),
        ))
        .await
        .unwrap();
    let conv_id = session_b.target().conversation_id().clone();
    let warm_b = session_b
        .submit(SubmitRequest {
            request_key: "warm-reopen".into(),
            blocks: short_request(),
        })
        .unwrap();
    finished(&session_b, &warm_b.work).await;
    session_b.wait_saved().await.unwrap();
    let persisted_last_call = session_b
        .session_usage()
        .unwrap()
        .last_call
        .unwrap()
        .at_unix_ms();
    host.close(&session_b.target(), ClosePolicy::Save)
        .await
        .unwrap();

    let reopened = host.open(conv_id).await.unwrap();
    let reopen_clock = persisted_last_call + 6 * 60 * 1_000;
    reopened.set_compaction_clock_for_test(Arc::new(move || reopen_clock));
    let after_reopen = reopened
        .submit(SubmitRequest {
            request_key: "cold-after-reopen".into(),
            blocks: short_request(),
        })
        .unwrap();
    finished(&reopened, &after_reopen.work).await;
    reopened.wait_saved().await.unwrap();

    assert_eq!(gateway.summary_calls.load(Ordering::SeqCst), 0);
    let reopened_history = reopened.history();
    assert_eq!(reopened_history.len(), 1);
    assert_eq!(reopened_history[0].kind, RewriteKind::MicroCompact);
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn managed_session_context_breakdown_reports_categories_and_rejects_busy_or_closed() {
    let store = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(store.path().into()));
    let hold_gateway = Arc::new(HoldTurnGateway::new());
    host.set_test_gateway(Some(hold_gateway.clone() as Arc<dyn ModelGateway>));

    let session = host
        .create(PreparedCreate::persistent(
            compacting_definition(Some(128_000)),
            earlier_conversation(),
        ))
        .await
        .unwrap();

    let idle = session.context_breakdown().unwrap();
    assert_eq!(idle.context_window, Some(128_000));
    assert!(idle.auto_compact);
    assert_eq!(idle.compact_threshold, 70);
    assert!(idle.conversation_tokens > 0);
    assert_eq!(idle.upstream_prompt_tokens, None);

    // While a turn is running, context_breakdown returns Busy.
    let receipt = session
        .submit(SubmitRequest {
            request_key: "busy-check".into(),
            blocks: short_request(),
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), hold_gateway.entered.notified())
        .await
        .expect("gateway should enter invoke");
    let busy_err = session.context_breakdown().unwrap_err();
    assert!(
        matches!(
            busy_err,
            ApplicationError::Session(tars_execution::session::SessionError::Busy { .. })
        ),
        "expected Busy, got {busy_err:?}"
    );
    hold_gateway.release.notify_one();
    finished(&session, &receipt.work).await;
    session.wait_saved().await.unwrap();

    host.close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
    let closed_err = session.context_breakdown().unwrap_err();
    assert!(
        matches!(closed_err, ApplicationError::Closed),
        "expected Closed, got {closed_err:?}"
    );
}

struct HoldTurnGateway {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl HoldTurnGateway {
    fn new() -> Self {
        Self {
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }
}

#[async_trait::async_trait]
impl ModelGateway for HoldTurnGateway {
    async fn invoke(
        &self,
        _request: &causa::kernel::ModelRequest,
        _control: &causa::kernel::CallControl,
    ) -> Result<causa::kernel::ModelOutput, causa::kernel::ModelInvokeError> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(causa::kernel::ModelOutput::new(
            causa::kernel::ModelResponse {
                items: vec![causa::kernel::ModelItem::text("done")],
            },
            causa::kernel::ModelStopReason::EndTurn,
        ))
    }

    async fn stream(
        &self,
        request: &causa::kernel::ModelRequest,
        control: &causa::kernel::CallControl,
    ) -> Result<causa::kernel::ModelStream, causa::kernel::ModelInvokeError> {
        let out = self.invoke(request, control).await?;
        Ok(Box::pin(futures_util::stream::once(async move {
            causa::kernel::StreamDelta::Done { final_output: out }
        })))
    }
}
