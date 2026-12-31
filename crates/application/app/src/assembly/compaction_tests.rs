//! Assembly-level compaction wiring tests (`CompactionPreparer`, `resolve_persisted_anchor`, and tool-spill integration).

use crate::assembly::{AgentLifecycleSlots, preparer::CompactionPreparer};
use causa::kernel::{
    BlockContent, BlockId, CallControl, CancellationToken, ContentPart, Context, ContextBlock,
    ModelGateway, ModelInvokeError, ModelItem, ModelOutput, ModelRequest, ModelResponse,
    ModelStopReason, Role, ToolCallContext, ToolCallDraft, ToolDefinition, ToolOutput,
    ToolResultPayload, ToolResultStatus, TurnId,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use causa::kernel::{
    ProcessorContext, RoundId, Tool, ToolBatch, ToolBatchProcessor, ToolCallPayload, Truncation,
};
use causa::runtime::{ToolExecutor, ToolExecutorOptions, TurnLimits, TurnRunOptions, TurnRunner};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_context::compact::artifacts::HistoryArtifacts;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_context::compact::estimate;
use tars_context::compact::estimate::{UsageTracker, UsageTrackingGateway};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tars_context::compact::spill::{
    OutputSpillProcessor, SPILL_PREVIEW_HEAD_LINES, SPILL_PREVIEW_MAX_TOKENS,
    SPILL_PREVIEW_TAIL_LINES,
};
use tars_context::compact::{CompactionRuntime, HistoryRecordEntry, SUMMARY_SOURCE};
use tars_execution::session::{
    SessionConfig, SubmitRequest, ToolReporter, TurnEngine, WorkRef, WorkState,
};
use tars_kernel::definition::{CredentialRef, Provider, SessionDefinition};
use tars_store_sqlite::history::HistoryStore;

mod inbox_injection;

#[allow(clippy::too_many_arguments)]
pub(super) fn new_test_compaction_runtime(
    definition: &SessionDefinition,
    conversation_id: &tars_execution::session::ConversationId,
    store_root: Option<&std::path::Path>,
    history: Vec<HistoryRecordEntry>,
    current_auto_compact: Option<bool>,
    current_threshold: Option<u8>,
    gateway: Arc<dyn ModelGateway>,
    usage: Arc<UsageTracker>,
) -> Option<Arc<CompactionRuntime>> {
    let store_root = store_root?;
    let store: Arc<dyn tars_context::ports::CompactionHistoryStore> = Arc::new(HistoryStore::new(
        store_root,
        conversation_id.as_str(),
        history,
    ));
    Some(CompactionRuntime::with_history(
        definition,
        store,
        current_auto_compact,
        current_threshold,
        gateway,
        usage,
    ))
}

fn definition(context_window: Option<u64>, max_output_tokens: Option<u32>) -> SessionDefinition {
    SessionDefinition {
        provider: Provider::OpenAiChat,
        model: "fixture".into(),
        endpoint: None,
        credential: CredentialRef::Environment("TARS_FIXTURE_KEY".into()),
        work_timeout_secs: None,
        retained_work_capacity: 8,
        max_model_rounds: Some(3),
        max_tool_calls: Some(8),
        max_output_tokens,
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: None,
        tools: vec![],
        tool_limits: Default::default(),
        write_limits: None,
        permission_mode: None,
        command: None,
        mcp_servers: Vec::new(),
        context_window,
        auto_compact: true,
        compact_threshold: 70,
        prompt_cache: true,
        prelude: Default::default(),
        code_execution: None,
        tool_search: Default::default(),
    }
}

fn big_block(bytes: usize) -> ContextBlock {
    ContextBlock::text(
        BlockId::new(uuid::Uuid::now_v7()),
        Role::User,
        "y".repeat(bytes),
    )
}

fn tool_change(tool: &str) -> ContextBlock {
    ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::ToolChange(causa::kernel::ToolChange::new(
            vec![ToolDefinition::new(
                tool,
                "fixture tool",
                serde_json::json!({"type": "object"}),
            )],
            Vec::new(),
        )),
        Default::default(),
    )
}

fn is_summary(request: &ModelRequest) -> bool {
    request.frame.blocks.iter().any(|block| {
        let BlockContent::Message { parts, .. } = block.content() else {
            return false;
        };
        parts.iter().any(|part| {
            let ContentPart::Text(text) = part else {
                return false;
            };
            text.0.contains("Prepare a continuation brief")
        })
    })
}

fn summary_output(text: &str) -> ModelOutput {
    let mut output = ModelOutput::new(
        ModelResponse {
            items: vec![causa::kernel::ModelItem::text(text)],
        },
        ModelStopReason::EndTurn,
    );
    output.usage = Some(causa::kernel::ModelUsage::new(200, 20));
    output
}

/// Round 0 answers with a tool call, later rounds finish; summaries answer text.
struct ToolThenDone {
    main_calls: AtomicUsize,
    summary_calls: Arc<AtomicUsize>,
    summary_inputs: Arc<std::sync::Mutex<Vec<Vec<ContextBlock>>>>,
    /// Whether the first ordinary round asks for the fixture tool.
    tool_call_first: bool,
    /// Cache read tokens reported with every ordinary round.
    cache_read_tokens: Option<usize>,
}

#[async_trait::async_trait]
impl ModelGateway for ToolThenDone {
    async fn invoke(
        &self,
        request: &ModelRequest,
        _: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        if is_summary(request) {
            self.summary_calls.fetch_add(1, Ordering::SeqCst);
            self.summary_inputs
                .lock()
                .unwrap()
                .push(request.frame.blocks.clone());
            return Ok(summary_output("Goal: continue with the fixture tool."));
        }
        let call = self.main_calls.fetch_add(1, Ordering::SeqCst);
        let mut output = if call == 0 && self.tool_call_first {
            ModelOutput::new(
                ModelResponse {
                    items: vec![causa::kernel::ModelItem::tool_call(
                        causa::kernel::ToolCallDraft::new(
                            "alpha",
                            serde_json::json!({"input": "fixture"}),
                        ),
                    )],
                },
                ModelStopReason::ToolUse,
            )
        } else {
            ModelOutput::new(
                ModelResponse {
                    items: vec![causa::kernel::ModelItem::text("done")],
                },
                ModelStopReason::EndTurn,
            )
        };
        let mut usage = causa::kernel::ModelUsage::new(100, 10);
        usage.cache_read_tokens = self.cache_read_tokens;
        output.usage = Some(usage);
        Ok(output)
    }
}

/// Round 0 asks for the fixture tool and waits for release; later rounds finish.
struct ControlledRoundGateway {
    main_calls: AtomicUsize,
    summary_calls: Arc<AtomicUsize>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl ModelGateway for ControlledRoundGateway {
    async fn invoke(
        &self,
        request: &ModelRequest,
        _: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        if is_summary(request) {
            self.summary_calls.fetch_add(1, Ordering::SeqCst);
            return Ok(summary_output("Goal: continue with the fixture tool."));
        }
        let call = self.main_calls.fetch_add(1, Ordering::SeqCst);
        let mut output = if call == 0 {
            self.entered.notify_one();
            self.release.notified().await;
            ModelOutput::new(
                ModelResponse {
                    items: vec![causa::kernel::ModelItem::tool_call(
                        causa::kernel::ToolCallDraft::new(
                            "alpha",
                            serde_json::json!({"input": "fixture"}),
                        ),
                    )],
                },
                ModelStopReason::ToolUse,
            )
        } else {
            ModelOutput::new(
                ModelResponse {
                    items: vec![causa::kernel::ModelItem::text("done")],
                },
                ModelStopReason::EndTurn,
            )
        };
        output.usage = Some(causa::kernel::ModelUsage::new(100, 10));
        Ok(output)
    }
}

/// Same fixture call with a smaller result so round 1 lands between 50% and 70%.
struct SmallAlphaTool;

#[async_trait::async_trait]
impl causa::kernel::Tool for SmallAlphaTool {
    fn definition(&self) -> ToolDefinition {
        AlphaTool.definition()
    }

    async fn execute(
        &self,
        ctx: &ToolCallContext,
        _: &CallControl,
        _: Option<&dyn causa::kernel::ArtifactStore>,
    ) -> ToolResultPayload {
        ToolResultPayload::new(
            ctx.call_block_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!("z".repeat(1_500))),
        )
    }
}

struct AlphaTool;

#[async_trait::async_trait]
impl causa::kernel::Tool for AlphaTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(
            "alpha",
            "fixture tool",
            serde_json::json!({"type": "object"}),
        )
    }

    async fn execute(
        &self,
        ctx: &ToolCallContext,
        _: &CallControl,
        _: Option<&dyn causa::kernel::ArtifactStore>,
    ) -> ToolResultPayload {
        ToolResultPayload::new(
            ctx.call_block_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!("z".repeat(6_000))),
        )
    }
}

fn build_session(
    directory: &std::path::Path,
    definition: SessionDefinition,
    context: Context,
    gateway: Arc<dyn ModelGateway>,
    tracker: Arc<UsageTracker>,
) -> (TurnEngine, Arc<CompactionRuntime>) {
    build_session_with_tool(
        directory,
        definition,
        context,
        gateway,
        tracker,
        Arc::new(AlphaTool),
    )
}

fn build_session_with_tool(
    directory: &std::path::Path,
    definition: SessionDefinition,
    context: Context,
    gateway: Arc<dyn ModelGateway>,
    tracker: Arc<UsageTracker>,
    tool: Arc<dyn causa::kernel::Tool>,
) -> (TurnEngine, Arc<CompactionRuntime>) {
    let tracked: Arc<dyn ModelGateway> =
        Arc::new(UsageTrackingGateway::new(gateway, tracker.clone()));
    let runtime = new_test_compaction_runtime(
        &definition,
        &"conversation".into(),
        Some(directory),
        Vec::new(),
        None,
        None,
        tracked.clone(),
        tracker,
    )
    .unwrap();
    let executor = Arc::new(ToolExecutor::new(vec![tool], ToolExecutorOptions::default()).unwrap());
    let runner = Arc::new(TurnRunner::new(tracked, executor));
    let runtime_for_work = runtime.clone();
    let session = TurnEngine::new_with_tools(
        "conversation".into(),
        context,
        move |_work, _control, reporter| {
            let runner = runner.clone();
            let runtime = runtime_for_work.clone();
            async move {
                let options = TurnRunOptions::new(causa::kernel::ModelRef::new("fixture"))
                    .with_limits(TurnLimits::new(3, 8))
                    .with_preparer(Arc::new(CompactionPreparer::new(runtime, reporter)));
                Ok((runner, options))
            }
        },
        SessionConfig {
            retained_work_capacity: 8,
            work_timeout: None,
        },
    )
    .with_lifecycle_hook(AgentLifecycleSlots::for_compaction(runtime.clone()));
    (session, runtime)
}

#[tokio::test]
async fn compaction_keeps_the_bound_tool_declaration_and_causa_accepts_the_frame() {
    let directory = tempfile::tempdir().unwrap();
    let summary_calls = Arc::new(AtomicUsize::new(0));
    let gateway = Arc::new(ToolThenDone {
        main_calls: AtomicUsize::new(0),
        summary_calls: summary_calls.clone(),
        summary_inputs: Arc::new(std::sync::Mutex::new(Vec::new())),
        tool_call_first: false,
        cache_read_tokens: None,
    });
    let tracker = Arc::new(UsageTracker::default());
    let mut context = Context::new();
    context
        .edit()
        .append([tool_change("alpha"), big_block(3_000)])
        .commit()
        .unwrap();
    let (mut session, runtime) = build_session(
        directory.path(),
        definition(Some(1_000), None),
        context,
        gateway,
        tracker,
    );
    let handle = session.handle();
    let receipt = handle
        .submit(SubmitRequest {
            request_key: "compact".into(),
            blocks: Vec::new(),
        })
        .unwrap();
    let observation = handle
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    let WorkState::Finished(result) = &observation.state else {
        panic!("work unfinished")
    };
    assert!(matches!(
        &**result,
        tars_execution::session::WorkResult::Run(causa::runtime::TurnResult::Completed { .. })
    ));
    assert_eq!(summary_calls.load(Ordering::SeqCst), 1);
    let blocks = session
        .with_context(|context| context.blocks().to_vec())
        .unwrap();
    assert_eq!(blocks.len(), 3, "{blocks:?}");
    assert!(matches!(blocks[0].content(), BlockContent::ToolChange(_)));
    assert_eq!(blocks[1].meta().source.as_deref(), Some(SUMMARY_SOURCE));
    let BlockContent::Message { role, .. } = blocks[2].content() else {
        panic!("final answer is a message")
    };
    assert_eq!(*role, Role::Assistant);
    let tools = causa::kernel::current_tools(&blocks);
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "alpha");
    assert_eq!(runtime.entries().len(), 1);
    session.shutdown().await;
}

#[tokio::test]
async fn a_later_round_keeps_the_submitted_request_as_its_own_block_after_the_brief() {
    let directory = tempfile::tempdir().unwrap();
    let summary_calls = Arc::new(AtomicUsize::new(0));
    let summary_inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let gateway = Arc::new(ToolThenDone {
        main_calls: AtomicUsize::new(0),
        summary_calls: summary_calls.clone(),
        summary_inputs: summary_inputs.clone(),
        tool_call_first: true,
        cache_read_tokens: None,
    });
    let tracker = Arc::new(UsageTracker::default());
    let (mut session, _runtime) = build_session(
        directory.path(),
        definition(Some(1_000), None),
        Context::new(),
        gateway,
        tracker,
    );
    let handle = session.handle();
    let request_text = "please call the alpha fixture tool";
    let request = ContextBlock::text(BlockId::new(uuid::Uuid::now_v7()), Role::User, request_text);
    let receipt = handle
        .submit(SubmitRequest {
            request_key: "in-turn".into(),
            blocks: vec![request.clone()],
        })
        .unwrap();
    let observation = handle
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    let WorkState::Finished(result) = &observation.state else {
        panic!("work unfinished")
    };
    assert!(matches!(
        &**result,
        tars_execution::session::WorkResult::Run(causa::runtime::TurnResult::Completed { .. })
    ));
    // Round 1 compacts the large tool result.
    assert_eq!(summary_calls.load(Ordering::SeqCst), 1);
    let inputs = summary_inputs.lock().unwrap().clone();
    let last = inputs.last().expect("one summary request");
    // The brief request is the normal frame up to the cut point: the
    // declaration, then the request, then the round's tool material.
    assert!(matches!(last[0].content(), BlockContent::ToolChange(_)));
    assert_eq!(last[1], request, "the request stands where it stood");
    let text = message_text(last.last().expect("instruction block"));
    assert!(text.contains("request still in progress"), "{text}");
    assert!(!text.contains(request_text), "{text}");
    // The request stays as its own block, with its own id, right after the
    // brief; the brief does not copy it.
    let blocks = session
        .with_context(|context| context.blocks().to_vec())
        .unwrap();
    let brief = blocks
        .iter()
        .position(|block| block.meta().source.as_deref() == Some(SUMMARY_SOURCE))
        .expect("brief block");
    assert_eq!(blocks[brief + 1], request);
    let summary_text = message_text(&blocks[brief]);
    assert!(
        summary_text.contains("Goal: continue with the fixture tool."),
        "{summary_text}"
    );
    assert!(!summary_text.contains(request_text), "{summary_text}");
    let last_line = summary_text.lines().last().unwrap();
    assert!(
        last_line.starts_with("Original messages: recall id="),
        "{summary_text}"
    );
    session.shutdown().await;
}

/// The text of a message block.
fn message_text(block: &ContextBlock) -> String {
    let BlockContent::Message { parts, .. } = block.content() else {
        panic!("not a message: {block:?}")
    };
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text(payload) => Some(payload.0.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn prompt_anchor_round_trips_and_caps_when_context_shrinks() {
    use crate::assembly::resolve_persisted_anchor;
    use std::time::SystemTime;
    use tars_context::compact::estimate::{PromptUsageAnchor, estimate_with_anchor};
    use tars_execution::usage::{CallUsage, LastCall, PurposeUsage, SessionUsage, UsagePurpose};

    let tracker = UsageTracker::default();
    assert_eq!(tracker.snapshot_anchor(), None);

    tracker.note_prepare_bytes(30_000);
    let mut output = summary_output("x");
    let mut usage = causa::kernel::ModelUsage::new(100, 20);
    usage.cache_read_tokens = Some(2_900);
    output.usage = Some(usage);
    tracker.record_output(&output);

    let anchor = tracker.snapshot_anchor().expect("anchor recorded");
    assert_eq!(
        anchor,
        PromptUsageAnchor {
            prompt_tokens: 3_000,
            prepared_bytes: 30_000,
        }
    );

    // Restoring into a fresh tracker preserves exact estimates and growth deltas.
    let restored = UsageTracker::default();
    restored.seed_anchor(anchor);
    assert_eq!(restored.estimate(30_000), 3_000);
    assert_eq!(restored.estimate(30_600), 3_200);
    assert_eq!(restored.last_prompt_tokens(), Some(3_000));

    // If the context shrank below prepared_bytes, the byte upper bound caps the anchor.
    assert_eq!(estimate_with_anchor(3_000, Some(anchor)), 1_000);
    assert_eq!(estimate_with_anchor(15_000, Some(anchor)), 3_000);

    // Legacy fallback (no explicit anchor) calibrates from last conversation call
    // when no compaction occurred and the byte estimate is higher.
    let legacy_usage = SessionUsage {
        last_call: Some(LastCall {
            purpose: UsagePurpose::Conversation,
            usage: Some(CallUsage {
                input_tokens: 285,
                cache_read_tokens: Some(180_480),
                cache_write_tokens: None,
                output_tokens: 922,
                reasoning_tokens: Some(1),
            }),
            timestamp: SystemTime::UNIX_EPOCH,
        }),
        ..SessionUsage::default()
    };
    let legacy = resolve_persisted_anchor(1_465_468, None, Some(&legacy_usage), false)
        .expect("legacy conversation call should calibrate inflated byte estimate");
    assert_eq!(legacy.prompt_tokens, 181_687);
    assert_eq!(estimate_with_anchor(1_465_468, Some(legacy)), 181_687);

    // Legacy fallback is skipped after compaction, when history exists, or when
    // the context shrank below the recorded call total (e.g. after rewind).
    assert_eq!(
        resolve_persisted_anchor(1_465_468, None, Some(&legacy_usage), true),
        None
    );
    assert_eq!(
        resolve_persisted_anchor(30_000, None, Some(&legacy_usage), false),
        None
    );
    let mut after_compaction = legacy_usage;
    after_compaction.compaction = PurposeUsage {
        calls: tars_execution::usage::CallCounts {
            succeeded: 1,
            failed: 0,
            unreported: 0,
        },
        ..PurposeUsage::default()
    };
    assert_eq!(
        resolve_persisted_anchor(1_465_468, None, Some(&after_compaction), false),
        None
    );
    let compaction_last = SessionUsage {
        last_call: Some(LastCall {
            purpose: UsagePurpose::Compaction,
            usage: Some(CallUsage {
                input_tokens: 10_000,
                cache_read_tokens: None,
                cache_write_tokens: None,
                output_tokens: 500,
                reasoning_tokens: None,
            }),
            timestamp: SystemTime::UNIX_EPOCH,
        }),
        ..SessionUsage::default()
    };
    assert_eq!(
        resolve_persisted_anchor(1_465_468, None, Some(&compaction_last), false),
        None
    );
}

#[tokio::test]
async fn disabling_automatic_compaction_during_a_work_applies_to_the_next_round() {
    let directory = tempfile::tempdir().unwrap();
    let summary_calls = Arc::new(AtomicUsize::new(0));
    let gateway = Arc::new(ControlledRoundGateway {
        main_calls: AtomicUsize::new(0),
        summary_calls: summary_calls.clone(),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
    });
    let tracker = Arc::new(UsageTracker::default());
    let (mut session, runtime) = build_session(
        directory.path(),
        definition(Some(1_000), None),
        Context::new(),
        gateway.clone(),
        tracker,
    );
    let handle = session.handle();
    let receipt = handle
        .submit(SubmitRequest {
            request_key: "runtime-change".into(),
            blocks: vec![ContextBlock::text(
                BlockId::new(uuid::Uuid::now_v7()),
                Role::User,
                "run the fixture tool",
            )],
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), gateway.entered.notified())
        .await
        .unwrap();
    // The next round would otherwise cross the threshold because of the tool
    // result; the running switch changed while the work was active.
    runtime.set_auto_compact(false);
    gateway.release.notify_one();
    let observation = handle
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(matches!(observation.state, WorkState::Finished(_)));
    assert_eq!(summary_calls.load(Ordering::SeqCst), 0);
    assert!(
        session
            .with_context(|context| context.blocks().len())
            .unwrap()
            > 2
    );

    // Enabling it again and completing another round compacts as expected.
    runtime.set_auto_compact(true);
    let receipt = handle
        .submit(SubmitRequest {
            request_key: "after-change".into(),
            blocks: vec![big_block(1_200), big_block(1_200), big_block(1_200)],
        })
        .unwrap();
    let observation = handle
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(matches!(observation.state, WorkState::Finished(_)));
    assert_eq!(summary_calls.load(Ordering::SeqCst), 1);
    session.shutdown().await;
}

#[tokio::test]
async fn lowering_the_threshold_during_a_work_applies_to_the_next_round() {
    let directory = tempfile::tempdir().unwrap();
    let summary_calls = Arc::new(AtomicUsize::new(0));
    let gateway = Arc::new(ControlledRoundGateway {
        main_calls: AtomicUsize::new(0),
        summary_calls: summary_calls.clone(),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
    });
    let tracker = Arc::new(UsageTracker::default());
    let (mut session, runtime) = build_session_with_tool(
        directory.path(),
        definition(Some(1_000), None),
        Context::new(),
        gateway.clone(),
        tracker,
        Arc::new(SmallAlphaTool),
    );
    let handle = session.handle();
    let receipt = handle
        .submit(SubmitRequest {
            request_key: "threshold-change".into(),
            blocks: vec![ContextBlock::text(
                BlockId::new(uuid::Uuid::now_v7()),
                Role::User,
                "run the fixture tool",
            )],
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), gateway.entered.notified())
        .await
        .unwrap();
    // 50% of the window triggers on the next round; 70% would not.
    runtime.set_threshold(50);
    gateway.release.notify_one();
    let observation = handle
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(matches!(observation.state, WorkState::Finished(_)));
    assert_eq!(summary_calls.load(Ordering::SeqCst), 1);
    session.shutdown().await;
}

/// Same fixture call with a tiny result, so round 1 adds only a few tokens.
struct TinyAlphaTool;

#[async_trait::async_trait]
impl causa::kernel::Tool for TinyAlphaTool {
    fn definition(&self) -> ToolDefinition {
        AlphaTool.definition()
    }

    async fn execute(
        &self,
        ctx: &ToolCallContext,
        _: &CallControl,
        _: Option<&dyn causa::kernel::ArtifactStore>,
    ) -> ToolResultPayload {
        ToolResultPayload::new(
            ctx.call_block_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!("ok")),
        )
    }
}

/// Runs one tool round reporting 100 uncached input tokens plus `cache_read_tokens`
/// with a 1,200-token window and the default 70% threshold (840 tokens), and
/// returns how many summary requests were made.
async fn summary_calls_with_cache_read(cache_read_tokens: Option<usize>) -> usize {
    let directory = tempfile::tempdir().unwrap();
    let summary_calls = Arc::new(AtomicUsize::new(0));
    let gateway = Arc::new(ToolThenDone {
        main_calls: AtomicUsize::new(0),
        summary_calls: summary_calls.clone(),
        summary_inputs: Arc::new(std::sync::Mutex::new(Vec::new())),
        tool_call_first: true,
        cache_read_tokens,
    });
    let (mut session, _runtime) = build_session_with_tool(
        directory.path(),
        definition(Some(1_200), None),
        Context::new(),
        gateway,
        Arc::new(UsageTracker::default()),
        Arc::new(TinyAlphaTool),
    );
    let handle = session.handle();
    let receipt = handle
        .submit(SubmitRequest {
            request_key: "cache-compaction".into(),
            blocks: vec![ContextBlock::text(
                BlockId::new(uuid::Uuid::now_v7()),
                Role::User,
                "run the fixture tool",
            )],
        })
        .unwrap();
    let observation = handle
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(matches!(observation.state, WorkState::Finished(_)));
    session.shutdown().await;
    summary_calls.load(Ordering::SeqCst)
}

#[tokio::test]
async fn auto_compaction_triggers_when_cache_read_usage_crosses_threshold() {
    // 100 input + 900 cache read = 1,000 prompt tokens, above 840.
    assert_eq!(summary_calls_with_cache_read(Some(900)).await, 1);
}

#[tokio::test]
async fn auto_compaction_stays_below_threshold_on_uncached_input_alone() {
    // Same rounds with 100 prompt tokens stay below 840.
    assert_eq!(summary_calls_with_cache_read(None).await, 0);
}

fn history_files(directory: &std::path::Path, conversation: &str) -> Vec<String> {
    let db_path = directory.join("tars.db");
    let Ok(Some(conn)) = tars_store_sqlite::schema::open_read_only(&db_path) else {
        return Vec::new();
    };
    let mut stmt = conn
        .prepare(
            "SELECT record_id FROM history_records
             WHERE session_id = ?1 AND agent_id = ?1
             ORDER BY record_id ASC",
        )
        .unwrap();
    stmt.query_map(rusqlite::params![conversation], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap()
}

/// Ordinary rounds 0 and 1 call the fixture tool, later rounds finish; no
/// usage is reported, so the estimate stays on bytes. Brief requests answer
/// with a brief far larger than the unprotected material.
struct LargeBriefToolRounds {
    main_calls: AtomicUsize,
    briefs: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl ModelGateway for LargeBriefToolRounds {
    async fn invoke(
        &self,
        request: &ModelRequest,
        _: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        if is_summary(request) {
            self.briefs.fetch_add(1, Ordering::SeqCst);
            let mut output = summary_output(&"b".repeat(6_000));
            output.usage = None;
            return Ok(output);
        }
        if self.main_calls.fetch_add(1, Ordering::SeqCst) < 2 {
            return Ok(ModelOutput::new(
                ModelResponse {
                    items: vec![ModelItem::tool_call(ToolCallDraft::new(
                        "alpha",
                        serde_json::json!({"input": "fixture"}),
                    ))],
                },
                ModelStopReason::ToolUse,
            ));
        }
        Ok(ModelOutput::new(
            ModelResponse {
                items: vec![ModelItem::text("done")],
            },
            ModelStopReason::EndTurn,
        ))
    }
}

#[tokio::test]
async fn later_rounds_of_a_work_skip_a_brief_that_could_not_shrink() {
    let directory = tempfile::tempdir().unwrap();
    let briefs = Arc::new(AtomicUsize::new(0));
    let gateway = Arc::new(LargeBriefToolRounds {
        main_calls: AtomicUsize::new(0),
        briefs: briefs.clone(),
    });
    let (mut session, _runtime) = build_session_with_tool(
        directory.path(),
        definition(Some(1_000), None),
        Context::from_blocks(vec![
            ContextBlock::text(
                BlockId::new(uuid::Uuid::now_v7()),
                Role::User,
                "earlier question",
            ),
            ContextBlock::text(
                BlockId::new(uuid::Uuid::now_v7()),
                Role::Assistant,
                "earlier answer",
            ),
        ])
        .unwrap(),
        gateway.clone(),
        Arc::new(UsageTracker::default()),
        Arc::new(TinyAlphaTool),
    );
    let handle = session.handle();
    // The protected request alone is over the 700-token line; only the
    // earlier exchange and the small tool rounds can be summarized.
    let request: ContextBlock = big_block(2_400);
    let receipt = handle
        .submit(SubmitRequest {
            request_key: "large-request".into(),
            blocks: vec![request],
        })
        .unwrap();
    let observation = handle
        .wait(&receipt.work, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(matches!(observation.state, WorkState::Finished(_)));
    assert_eq!(gateway.main_calls.load(Ordering::SeqCst), 3);
    // Round 0 asked for a brief and rejected it; rounds 1 and 2 did not ask.
    assert_eq!(briefs.load(Ordering::SeqCst), 1);
    assert!(history_files(directory.path(), "conversation").is_empty());
    session.shutdown().await;
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(super) fn setup_recall_test(
    dir: &std::path::Path,
) -> (
    Arc<tars_store_sqlite::history::HistoryStore>,
    Arc<tars_context::compact::CompactionRuntime>,
    tars_context::compact::RecallTool,
) {
    let (history, runtime, tool, _reporter) = setup_recall_test_with_reporter(dir);
    (history, runtime, tool)
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn setup_recall_test_with_reporter(
    dir: &std::path::Path,
) -> (
    Arc<tars_store_sqlite::history::HistoryStore>,
    Arc<tars_context::compact::CompactionRuntime>,
    tars_context::compact::RecallTool,
    ToolReporter,
) {
    let definition = definition(Some(100), None);
    let tracker = Arc::new(UsageTracker::default());
    let gateway: Arc<dyn ModelGateway> = Arc::new(ToolThenDone {
        main_calls: AtomicUsize::new(0),
        summary_calls: Arc::new(AtomicUsize::new(0)),
        summary_inputs: Arc::new(std::sync::Mutex::new(Vec::new())),
        tool_call_first: false,
        cache_read_tokens: None,
    });
    let history = Arc::new(HistoryStore::new(dir, "conversation-recall", Vec::new()));
    let runtime = CompactionRuntime::with_history(
        &definition,
        history.clone() as Arc<dyn tars_context::ports::CompactionHistoryStore>,
        None,
        None,
        gateway,
        tracker,
    );
    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let reporter = ToolReporter::new(
        WorkRef {
            conversation_id: "conversation-recall".into(),
            turn_id,
        },
        tokio::sync::broadcast::channel(128).0,
    );
    let tool =
        tars_context::compact::RecallTool::new(runtime.clone(), Arc::new(reporter.clone()), 60);
    (history, runtime, tool, reporter)
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(super) fn recall_control() -> CallControl {
    CallControl::new(CancellationToken::new(), None)
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(super) fn recall_call(args: serde_json::Value) -> causa::kernel::ToolCallContext {
    causa::kernel::ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        causa::kernel::ToolCallPayload::new(tars_context::compact::recall::TOOL_NAME, args),
    )
}

#[cfg(unix)]
#[tokio::test]
async fn test_tb03_e2e_read_file_spill_and_recall_artifact() {
    use tars_execution::session::{ToolReporter, WorkRef};
    use tars_kernel::definition::{WorkspaceTool, WorkspaceToolLimits};
    use tars_tools::workspace::Workspace;
    use tars_tools::{ToolResources, WorkspaceTools};

    let work_dir = tempfile::tempdir().unwrap();
    let store_dir = tempfile::tempdir().unwrap();
    let file_body: String = (1..=200)
        .map(|i| format!("line-{i:03}: {}\n", "alpha-beta-gamma-".repeat(5)))
        .collect();
    assert!(file_body.len() > 16_000);
    std::fs::write(work_dir.path().join("big.txt"), &file_body).unwrap();

    let workspace = Workspace::open(&work_dir.path().canonicalize().unwrap()).unwrap();
    let shared = WorkspaceTools::new(
        workspace,
        WorkspaceToolLimits::default(),
        ToolResources::new(16),
    );

    let call = ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new(
            "read_file",
            serde_json::json!({ "path": "big.txt", "max_lines": 2000 }),
        ),
    );
    let turn_id = TurnId::new("t-e2e");
    let reporter = ToolReporter::new(
        WorkRef {
            conversation_id: "0190a000-0000-7000-8000-000000000020".into(),
            turn_id: turn_id.clone(),
        },
        tokio::sync::broadcast::channel(32).0,
    );
    let mut batch = ToolBatch::new(vec![call.clone()]).unwrap();
    reporter.batch_ready(
        &causa::kernel::InvocationId {
            turn_id: turn_id.clone(),
            round_id: RoundId(1),
        },
        &batch,
    );
    let read_tool = shared
        .bind_for_test(&[WorkspaceTool::ReadFile], reporter.clone())
        .pop()
        .unwrap();
    let read_payload = read_tool.execute(&call, &recall_control(), None).await;
    reporter.drain().await;
    assert_eq!(read_payload.status, ToolResultStatus::Succeeded);
    assert_eq!(read_payload.output.content["truncated"], false);
    assert_eq!(read_payload.output.content["end_line"], 200);

    let result_id = BlockId::new(uuid::Uuid::now_v7());
    batch.resolve_at(0, result_id, read_payload).unwrap();

    let (store, _runtime, recall_tool) = setup_recall_test(store_dir.path());
    let artifacts = Arc::new(HistoryArtifacts::new(store.clone()));
    let processor = OutputSpillProcessor::new(artifacts);
    let control = recall_control();
    let ids = [call.call_block_id];
    let ctx = ProcessorContext::new(&turn_id, RoundId(1), &ids, &control);
    processor.process(&mut batch, &ctx).await.unwrap();

    let (_, spilled) = batch.results()[0].result().unwrap();
    assert_eq!(spilled.output.truncation, Truncation::Middle);
    let art_ref = spilled
        .output
        .artifact
        .as_ref()
        .expect("read_file output must be spilled to .artifacts");
    let uuid_part = art_ref.id.strip_prefix("artifact:").unwrap();
    assert!(store.verify_spilled_artifact(uuid_part).is_ok());

    let obj = spilled
        .output
        .content
        .as_object()
        .expect("spilled read_file preserves object");
    assert_eq!(obj.get("path").and_then(|v| v.as_str()), Some("big.txt"));
    assert_eq!(obj.get("start_line").and_then(|v| v.as_u64()), Some(1));
    assert_eq!(obj.get("end_line").and_then(|v| v.as_u64()), Some(200));
    assert_eq!(obj.get("truncated").and_then(|v| v.as_bool()), Some(false));
    let preview = obj
        .get("text")
        .and_then(|v| v.as_str())
        .expect("preview text");
    assert!(preview.contains("line-001:"));
    assert!(preview.contains("line-200:"));
    assert!(!preview.contains("line-100:"));
    let (head_part, tail_part) = preview.split_once("[... output spilled:").unwrap();
    assert!(head_part.trim_end_matches('\n').lines().count() <= SPILL_PREVIEW_HEAD_LINES);
    let tail_after = tail_part.split_once("...]\n").unwrap().1;
    assert!(tail_after.lines().count() <= SPILL_PREVIEW_TAIL_LINES);
    let serialized = serde_json::to_vec(&spilled.output.content).unwrap();
    assert!(estimate::estimate_bytes(serialized.len() as u64) <= SPILL_PREVIEW_MAX_TOKENS);

    // Model reads back the full unescaped multiline text via recall id=artifact:<id>
    let mut reconstructed = String::new();
    let mut offset = 0usize;
    loop {
        let recall_res = recall_tool
            .execute(
                &recall_call(serde_json::json!({
                    "id": art_ref.id,
                    "offset": offset,
                    "limit": 12_000,
                })),
                &recall_control(),
                None,
            )
            .await;
        assert_eq!(recall_res.status, ToolResultStatus::Succeeded);
        let page = recall_res.output.content.as_str().unwrap();
        let (_header, rest) = page.split_once('\n').unwrap();
        if let Some((body, next_line)) = rest.rsplit_once("\nmore: recall id=") {
            reconstructed.push_str(body);
            let next_offset: usize = next_line
                .split("offset=")
                .nth(1)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            offset = next_offset;
        } else {
            reconstructed.push_str(rest);
            break;
        }
    }
    assert_eq!(reconstructed, file_body);
}
