//! Running compaction settings, planning and the history hand-off.
//!
//! A plan is built in this order: find the head, the retained tail and the
//! protected blocks, ask the model for a brief of the interval between them,
//! build the replacements around the protected blocks, remove sealed items
//! from the replies after the change and estimate the result. After a
//! summary the brief chain may be merged, which is a second plan and a
//! second record. A plan is a [`Rewrite`]; the shared commit path writes and
//! fsyncs its record, edits the Context and only then appends the index
//! entry.

use super::artifacts::HistoryArtifacts;
use super::estimate::{self, UsageTracker};
use super::micro::{self, COLD_CACHE_IDLE_MS, MicroCompactGate, MicroCompactPlan};
use super::planning::{SummaryInterval, build_summary_replacements, compute_interval_bounds};
use super::rewrite::{WrittenRecordCache, commit_rewrite_record};
use super::summary::{self, SUMMARY_MAX_TOKENS};
use super::trim::{self, ProtectedInputs, TrimResult, trim_frame};
use super::{sealed, segment};
use crate::ports::{
    ArtifactArchiveReader, CompactionHistoryStore, LastCallClock, PlannedReplacement, Rewrite,
    RewriteError,
};
use causa::kernel::{
    BlockContent, BlockId, CallControl, Context, ContextBlock, GenerationOptions, InvocationId,
    ModelGateway, ModelRef, ModelRequest, RoundId, TurnId,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tars_kernel::definition::SessionDefinition;
use tars_kernel::history::{
    CompactionAbandon, HistoryRecord, HistoryRecordEntry, HistoryTrigger, RewriteKind,
};

/// Share of the window a brief request is trimmed to when its material is
/// over the whole window.
const TRIM_TARGET_PERCENT: u64 = 70;

type ClockFn = Arc<dyn Fn() -> u64 + Send + Sync>;

#[derive(Clone, Copy, Debug)]
struct Settings {
    auto_compact: bool,
    threshold: u8,
}

#[derive(Clone)]
struct CompactionModelConfig {
    window: Option<u64>,
    max_tokens: Option<u32>,
    prompt_cache: bool,
    gateway: Arc<dyn ModelGateway>,
    model: ModelRef,
    generation: GenerationOptions,
}

/// Session-wide compaction state: settings, estimator, history and force flag.
pub struct CompactionRuntime {
    settings: Mutex<Settings>,
    model_config: std::sync::RwLock<CompactionModelConfig>,
    history: Option<Arc<dyn CompactionHistoryStore>>,
    written_records: WrittenRecordCache,
    usage: Arc<UsageTracker>,
    last_call_clock: OnceLock<Arc<dyn LastCallClock>>,
    clock: Mutex<ClockFn>,
    force: AtomicBool,
    current_work_inputs: ProtectedInputs,
    prefix_too_large_reported: AtomicBool,
    rejected_brief_bytes: Mutex<Option<u64>>,
}

impl CompactionRuntime {
    /// Construct a [`CompactionRuntime`] backed by `history`.
    pub fn with_history(
        definition: &SessionDefinition,
        history: Arc<dyn CompactionHistoryStore>,
        current_auto_compact: Option<bool>,
        current_threshold: Option<u8>,
        gateway: Arc<dyn ModelGateway>,
        usage: Arc<UsageTracker>,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings: Mutex::new(Settings {
                auto_compact: current_auto_compact.unwrap_or(definition.auto_compact),
                threshold: current_threshold.unwrap_or(definition.compact_threshold),
            }),
            model_config: std::sync::RwLock::new(CompactionModelConfig {
                window: definition.context_window,
                max_tokens: definition.max_output_tokens,
                prompt_cache: definition.prompt_cache,
                gateway,
                model: ModelRef::new(definition.model.clone()),
                generation: definition.generation_options(),
            }),
            history: Some(history),
            written_records: WrittenRecordCache::default(),
            usage,
            last_call_clock: OnceLock::new(),
            clock: Mutex::new(Arc::new(tars_kernel::time::current_time_ms)),
            force: AtomicBool::new(false),
            current_work_inputs: ProtectedInputs::default(),
            prefix_too_large_reported: AtomicBool::new(false),
            rejected_brief_bytes: Mutex::new(None),
        })
    }

    fn model_config(&self) -> CompactionModelConfig {
        self.model_config
            .read()
            .expect("compaction model config lock")
            .clone()
    }

    /// Atomically refresh model, window, generation options, and summary gateway after a session model switch.
    pub fn update_model_config(
        &self,
        effective_def: &SessionDefinition,
        summary_gateway: Arc<dyn ModelGateway>,
    ) {
        {
            let mut cfg = self
                .model_config
                .write()
                .expect("compaction model config lock");
            cfg.window = effective_def.context_window;
            cfg.max_tokens = effective_def.max_output_tokens;
            cfg.prompt_cache = effective_def.prompt_cache;
            cfg.gateway = summary_gateway;
            cfg.model = ModelRef::new(effective_def.model.clone());
            cfg.generation = effective_def.generation_options();
        }
        self.force.store(false, Ordering::SeqCst);
        self.prefix_too_large_reported
            .store(false, Ordering::SeqCst);
        *self
            .rejected_brief_bytes
            .lock()
            .expect("rejected brief size has no callbacks") = None;
    }

    /// Attach a [`LastCallClock`] so micro-compaction can inspect prompt-cache idleness.
    pub fn attach_last_call_clock(&self, clock: Arc<dyn LastCallClock>) {
        let _ = self.last_call_clock.set(clock);
    }

    /// Timestamp in Unix milliseconds of the most recent successful model call, if any.
    pub fn last_call_at_unix_ms(&self) -> Option<u64> {
        self.last_call_clock
            .get()
            .and_then(|clock| clock.last_call_at_unix_ms())
    }

    fn now_ms(&self) -> u64 {
        let clock = self.clock.lock().expect("clock lock poisoned").clone();
        clock()
    }

    fn is_cache_cold(&self) -> bool {
        let Some(last_call_ms) = self.last_call_at_unix_ms() else {
            return false;
        };
        self.now_ms().saturating_sub(last_call_ms) >= COLD_CACHE_IDLE_MS
    }

    /// Override the wall-clock source for deterministic tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_clock(&self, clock: ClockFn) {
        *self.clock.lock().expect("clock lock poisoned") = clock;
    }

    /// Builder-style clock override for unit tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_clock(self: Arc<Self>, clock: ClockFn) -> Arc<Self> {
        self.set_clock(clock);
        self
    }

    /// Current automatic switch and trigger percentage.
    pub fn settings(&self) -> (bool, u8) {
        let settings = self.settings.lock().expect("settings have no callbacks");
        (settings.auto_compact, settings.threshold)
    }

    /// Replace the automatic switch; the caller persists the record.
    pub fn set_auto_compact(&self, enabled: bool) {
        self.settings
            .lock()
            .expect("settings have no callbacks")
            .auto_compact = enabled;
    }

    /// Replace the trigger percentage; the caller persists the record.
    pub fn set_threshold(&self, threshold: u8) {
        self.settings
            .lock()
            .expect("settings have no callbacks")
            .threshold = threshold;
    }

    /// Running values that differ from the frozen definition's initial ones.
    pub fn record_overrides(&self, definition: &SessionDefinition) -> (Option<bool>, Option<u8>) {
        let (auto, threshold) = self.settings();
        (
            (auto != definition.auto_compact).then_some(auto),
            (threshold != definition.compact_threshold).then_some(threshold),
        )
    }

    /// Configured model context window, or none when it is unknown.
    pub fn window(&self) -> Option<u64> {
        self.model_config
            .read()
            .expect("compaction model config lock")
            .window
    }

    /// Current history index, possibly empty.
    pub fn entries(&self) -> Vec<HistoryRecordEntry> {
        self.history
            .as_ref()
            .map(|history| history.entries())
            .unwrap_or_default()
    }

    /// Compaction history store handle.
    pub fn history(&self) -> Option<Arc<dyn CompactionHistoryStore>> {
        self.history.clone()
    }

    /// Read-only artifact and archived-block reader handle.
    pub fn artifact_reader(&self) -> Option<Arc<dyn ArtifactArchiveReader>> {
        self.history
            .as_ref()
            .map(|history| Arc::clone(history) as Arc<dyn ArtifactArchiveReader>)
    }

    /// Snapshot of rewrite records committed by this runtime instance in memory.
    pub fn written_records(&self) -> Vec<Arc<HistoryRecord>> {
        self.written_records.list()
    }

    /// Look up a cached written rewrite record by `record_id`, if committed by this runtime.
    pub fn get_written_record(&self, record_id: &str) -> Option<Arc<HistoryRecord>> {
        self.written_records.get(record_id)
    }

    /// Artifact store backed by this session's rewrite records and spilled artifacts.
    pub fn artifacts(&self) -> Option<HistoryArtifacts> {
        self.history
            .as_ref()
            .map(|history| HistoryArtifacts::new(history.clone()))
    }

    /// Reader for the current estimator state.
    pub fn usage(&self) -> Arc<UsageTracker> {
        self.usage.clone()
    }

    /// Protect the input blocks of the work that was just accepted.
    ///
    /// They keep their ids and stay in place whenever a summary in this work
    /// covers them, so the request being answered is never paraphrased away.
    pub fn set_current_work_inputs(&self, blocks: &[ContextBlock]) {
        self.current_work_inputs.set(blocks);
    }

    /// Stop protecting the finished work's input blocks.
    pub fn clear_current_work_inputs(&self) {
        self.current_work_inputs.clear();
    }

    fn current_work_inputs(&self) -> HashSet<BlockId> {
        self.current_work_inputs.snapshot()
    }

    /// Temporarily trim a copy of the frame when `estimate_before + max_tokens > window`.
    pub fn trim_frame_if_needed(
        &self,
        context: &Context,
        estimate_before: u64,
    ) -> Option<TrimResult> {
        let cfg = self.model_config();
        let window = cfg.window?;
        let protected = self.current_work_inputs();
        trim_frame(
            context.blocks(),
            window,
            cfg.max_tokens,
            estimate_before,
            &protected,
        )
    }

    /// Whether automatic compaction already reported a too-large fixed prefix.
    pub fn prefix_too_large_reported(&self) -> bool {
        self.prefix_too_large_reported.load(Ordering::SeqCst)
    }

    /// Note that a too-large fixed prefix was reported; later rounds skip
    /// compaction quietly, since the prefix never changes.
    pub fn note_prefix_too_large_reported(&self) {
        self.prefix_too_large_reported.store(true, Ordering::SeqCst);
    }

    /// Whether an automatic summary would not shrink the Context.
    ///
    /// True when an earlier automatic summary was rejected as `no_shrink`
    /// after its model call and a brief of that size would still not make
    /// the planned edit smaller. The check needs no model call; once the
    /// interval grows past the rejected brief, summaries are tried again. A
    /// summary that cannot be planned at all is left to [`Self::plan`].
    pub fn summary_cannot_shrink(&self, context: &Context) -> bool {
        let Some(rejected) = *self
            .rejected_brief_bytes
            .lock()
            .expect("rejected brief size has no callbacks")
        else {
            return false;
        };
        let window = self.window();
        let blocks = context.blocks();
        let Ok(interval) = self.summary_interval(blocks) else {
            return false;
        };
        // Size the edit with an empty brief, then count the rejected brief
        // in its place.
        let empty = summary::summary_block(summary::new_block_id(), "");
        let empty_bytes = segment::block_bytes(&empty);
        let (_, threshold) = self.settings();
        let (removed, inserted) = sealed::replaced_bytes(
            blocks,
            &build_summary_replacements(blocks, &interval, empty, window, threshold),
        );
        inserted
            .saturating_sub(empty_bytes)
            .saturating_add(rejected)
            >= removed
    }

    /// Ask for one forced compaction after the provider reported an overflow.
    pub fn request_force(&self) {
        if self.window().is_some() {
            self.force.store(true, Ordering::SeqCst);
        }
    }

    /// Decide whether this round compacts, consuming the force flag once.
    pub fn trigger_for(&self, estimate: u64) -> Option<HistoryTrigger> {
        let cfg = self.model_config();
        let window = cfg.window?;
        if self.force.swap(false, Ordering::SeqCst) {
            return Some(HistoryTrigger::Passive);
        }
        let (auto_compact, threshold_percent) = self.settings();
        if !auto_compact {
            return None;
        }
        let threshold = u128::from(window) * u128::from(threshold_percent) / 100;
        let over_threshold = u128::from(estimate) >= threshold;
        let leaves_no_output = trim::exceeds_window(estimate, window, cfg.max_tokens);
        (over_threshold || leaves_no_output).then_some(HistoryTrigger::Auto)
    }

    /// Record the size seen by a preparation round; the next estimate starts here.
    pub fn note_prepare(&self, bytes: u64) {
        self.usage.note_prepare_bytes(bytes);
    }

    /// Plan a zero-LLM micro-compaction on Path A (`Auto` or `Passive` trigger).
    pub fn plan_micro_compact_hot(
        &self,
        context: &Context,
        trigger: HistoryTrigger,
    ) -> Option<MicroCompactPlan> {
        self.history.as_ref()?;
        let cfg = self.model_config();
        let window = cfg.window?;
        let (_, threshold) = self.settings();
        let trigger_line =
            u64::try_from(u128::from(window) * u128::from(threshold) / 100).unwrap_or(u64::MAX);
        let cache_is_cold = self.is_cache_cold();
        let estimate_before = self.usage.estimate(estimate::context_bytes(context));
        let current_inputs = self.current_work_inputs();
        micro::plan(
            context.blocks(),
            Some(window),
            threshold,
            &current_inputs,
            estimate_before,
            trigger,
            MicroCompactGate::Hot {
                trigger_line,
                window,
                max_tokens: cfg.max_tokens,
                cache_is_cold,
            },
        )
    }

    /// Plan an opportunistic cold-cache micro-compaction on Path B.
    pub fn plan_micro_compact_cold(&self, context: &Context) -> Option<MicroCompactPlan> {
        self.history.as_ref()?;
        let window = self.window()?;
        let (auto_compact, threshold) = self.settings();
        if !auto_compact || self.prefix_too_large_reported() {
            return None;
        }
        let estimate_before = self.usage.estimate(estimate::context_bytes(context));
        let current_inputs = self.current_work_inputs();
        micro::plan(
            context.blocks(),
            Some(window),
            threshold,
            &current_inputs,
            estimate_before,
            HistoryTrigger::Auto,
            MicroCompactGate::Cold {
                last_call_at_ms: self.last_call_at_unix_ms(),
                now_ms: self.now_ms(),
            },
        )
    }

    /// Plan one summary of the oldest material after the head.
    ///
    /// The interval runs from the end of the head (fixed prefix and brief
    /// chain) to the cut point `k` that keeps the newest material within the
    /// retained-tail budget; protected blocks inside it stay. Nothing is
    /// written and the Context is untouched; the caller hands the returned
    /// rewrite to [`Self::commit_rewrite`].
    pub async fn plan(
        &self,
        context: &Context,
        model: &ModelRef,
        generation: &GenerationOptions,
        trigger: HistoryTrigger,
        control: &CallControl,
    ) -> Result<Rewrite, CompactionAbandon> {
        if self.history.is_none() {
            return Err(CompactionAbandon::Unavailable);
        }
        let blocks = context.blocks();
        let interval = self.summary_interval(blocks)?;
        let SummaryInterval {
            head_end,
            k,
            ref protected,
            request_in_progress,
            promoted_skills: _,
        } = interval;

        let window = self.window();
        // Only material over the whole window would be refused; it is then
        // trimmed from its earliest interval blocks to 70% of the window,
        // which leaves room for the brief.
        let limit = window
            .filter(|&window| self.usage.estimate(segment::blocks_bytes(&blocks[..k])) > window)
            .map(|window| {
                u64::try_from(u128::from(window) * u128::from(TRIM_TARGET_PERCENT) / 100)
                    .unwrap_or(u64::MAX)
            });
        let mut request_blocks = summary::request_material(blocks, head_end, k, protected, limit);
        request_blocks.push(summary::instruction_block(summary::instruction(
            request_in_progress,
        )));
        let text = self
            .brief(request_blocks, model, generation, control)
            .await?;

        let record_id = uuid::Uuid::now_v7().hyphenated().to_string();
        let brief = summary::summary_block(
            summary::new_block_id(),
            &summary::summary_text(&text, &record_id),
        );
        let brief_bytes = segment::block_bytes(&brief);
        let (_, threshold) = self.settings();
        let replacements = build_summary_replacements(blocks, &interval, brief, window, threshold);
        let rewrite = self.rewrite(
            context,
            record_id,
            trigger,
            RewriteKind::Summarize,
            replacements,
        );
        // Later automatic rounds skip the call until the interval outgrows
        // this brief; see `summary_cannot_shrink`.
        if trigger == HistoryTrigger::Auto && matches!(rewrite, Err(CompactionAbandon::NoShrink)) {
            *self
                .rejected_brief_bytes
                .lock()
                .expect("rejected brief size has no callbacks") = Some(brief_bytes);
        }
        rewrite
    }

    /// The interval a summary would replace, or why there is none.
    ///
    /// It runs from the end of the head to the cut point `k` that keeps the
    /// newest material within the retained-tail budget, outside a tool round
    /// whose replies carry sealed items; the running work's inputs inside it
    /// are protected.
    fn summary_interval(
        &self,
        blocks: &[ContextBlock],
    ) -> Result<SummaryInterval, CompactionAbandon> {
        let (_, threshold) = self.settings();
        let current_inputs = self.current_work_inputs();
        let interval = compute_interval_bounds(blocks, self.window(), threshold, &current_inputs)?;
        // Protected blocks stay and declarations are only folded, so an
        // interval of nothing else has nothing to summarize.
        let summarizable = (interval.head_end..interval.k).any(|index| {
            !interval.protected.contains(&index)
                && !matches!(blocks[index].content(), BlockContent::ToolChange(_))
        });
        if !summarizable {
            return Err(CompactionAbandon::NoShrink);
        }
        Ok(interval)
    }

    /// Whether the brief chain is due to be merged after a summary.
    pub fn needs_merge(&self, context: &Context) -> bool {
        let (_, threshold) = self.settings();
        self.history.is_some()
            && segment::chain_needs_merge(context.blocks(), self.window(), threshold)
    }

    /// Plan the merge of the brief chain into one brief.
    ///
    /// The request is the head (fixed prefix and chain) followed by the merge
    /// instruction. The chain and the tool declarations between its briefs
    /// are replaced by one declaration of their changes and the merged brief,
    /// whose last line lists a recall id for each brief it replaces. The
    /// fixed prefix is untouched.
    pub async fn plan_merge(
        &self,
        context: &Context,
        model: &ModelRef,
        generation: &GenerationOptions,
        trigger: HistoryTrigger,
        control: &CallControl,
    ) -> Result<Rewrite, CompactionAbandon> {
        if self.history.is_none() {
            return Err(CompactionAbandon::Unavailable);
        }
        let blocks = context.blocks();
        let (start, end) = (segment::fixed_prefix_end(blocks), segment::head_end(blocks));
        let briefs: Vec<BlockId> = segment::chain_briefs(blocks)
            .into_iter()
            .map(ContextBlock::id)
            .collect();
        if briefs.len() < 2 {
            return Err(CompactionAbandon::NoShrink);
        }
        let mut request_blocks = blocks[..end].to_vec();
        request_blocks.push(summary::instruction_block(summary::merge_instruction()));
        let text = self
            .brief(request_blocks, model, generation, control)
            .await?;

        let record_id = uuid::Uuid::now_v7().hyphenated().to_string();
        let merged = summary::summary_block(
            summary::new_block_id(),
            &summary::merged_text(&text, &record_id, &briefs),
        );
        let mut new_blocks: Vec<ContextBlock> =
            segment::tool_delta(&blocks[..start], &blocks[..end])
                .into_iter()
                .collect();
        new_blocks.push(merged);
        let replacements = sealed::strip_after(
            blocks,
            start,
            vec![PlannedReplacement {
                range: start..end,
                with: new_blocks,
            }],
        );
        self.rewrite(
            context,
            record_id,
            trigger,
            RewriteKind::Merge,
            replacements,
        )
    }

    /// Ask the session's model for a brief and keep only its text.
    async fn brief(
        &self,
        blocks: Vec<ContextBlock>,
        model: &ModelRef,
        generation: &GenerationOptions,
        control: &CallControl,
    ) -> Result<String, CompactionAbandon> {
        let mut request = ModelRequest::new(
            InvocationId {
                turn_id: TurnId::new(format!("compaction-{}", uuid::Uuid::now_v7())),
                round_id: RoundId(0),
            },
            causa::kernel::ContextFrame { blocks },
            model.clone(),
        );
        let cfg = self.model_config();
        let mut generation = generation.clone();
        generation.reasoning_effort = None;
        generation.extra_body.remove("thinking");
        generation.extra_tools.clear();
        generation.max_tokens = Some(match cfg.max_tokens {
            Some(limit) => SUMMARY_MAX_TOKENS.min(limit),
            None => SUMMARY_MAX_TOKENS,
        });
        request.generation = generation;
        if cfg.prompt_cache {
            request.cache = causa::kernel::CacheDirective::StablePrefix;
        }
        let output = cfg
            .gateway
            .invoke(&request, control)
            .await
            .map_err(|_| CompactionAbandon::RequestFailed)?;
        // A reply that calls a tool did not finish a brief, even when some
        // text came before the call.
        if output.response.tool_calls().next().is_some() {
            return Err(CompactionAbandon::ToolCall);
        }
        let text = output.response.text();
        let text = text.trim();
        if text.is_empty() {
            return Err(CompactionAbandon::EmptySummary);
        }
        Ok(text.to_owned())
    }

    /// The rewrite of `replacements`, or `NoShrink` when it does not make the
    /// Context smaller.
    fn rewrite(
        &self,
        context: &Context,
        record_id: String,
        trigger: HistoryTrigger,
        kind: RewriteKind,
        replacements: Vec<PlannedReplacement>,
    ) -> Result<Rewrite, CompactionAbandon> {
        // Compare like with like: serialized sizes before and after the edit.
        let (removed, inserted) = sealed::replaced_bytes(context.blocks(), &replacements);
        if inserted >= removed {
            return Err(CompactionAbandon::NoShrink);
        }
        // The calibrated estimate minus what the edit saves, so both numbers
        // are on the same scale.
        let estimate_before = self.usage.estimate(estimate::context_bytes(context));
        let estimate_after =
            estimate_before.saturating_sub(estimate::estimate_bytes(removed - inserted));
        Ok(Rewrite {
            record_id,
            trigger,
            kind,
            estimate_before,
            estimate_after,
            replacements,
        })
    }

    /// Commit one rewrite through the shared commit path.
    pub fn commit_rewrite(
        &self,
        context: &mut Context,
        rewrite: Rewrite,
    ) -> Result<HistoryRecordEntry, CompactionAbandon> {
        let Some(history) = &self.history else {
            return Err(CompactionAbandon::Unavailable);
        };
        let (record, entry) = commit_rewrite_record(history.as_ref(), context, rewrite).map_err(
            |error| match error {
                RewriteError::Rejected(_) => CompactionAbandon::EditRejected,
                RewriteError::Store(_) => CompactionAbandon::UnwritableHistory,
            },
        )?;
        self.written_records.insert(record);
        self.usage.reset();
        // The Context changed shape, so the rejected brief no longer predicts
        // the next summary.
        *self
            .rejected_brief_bytes
            .lock()
            .expect("rejected brief size has no callbacks") = None;
        Ok(entry)
    }

    /// Plan one manual compaction with the session's active model settings.
    pub async fn manual_plan(
        &self,
        context: &Context,
        control: &CallControl,
    ) -> Result<Rewrite, CompactionAbandon> {
        let cfg = self.model_config();
        self.plan(
            context,
            &cfg.model,
            &cfg.generation,
            HistoryTrigger::Manual,
            control,
        )
        .await
    }

    /// Plan the merge that follows a manual summary, on the Context the
    /// summary would leave. None when no merge is due or it was abandoned:
    /// the summary still goes ahead.
    pub async fn manual_merge_plan(
        &self,
        summary: &Rewrite,
        context: &Context,
        control: &CallControl,
    ) -> Option<Rewrite> {
        let after = summary.preview(context)?;
        if !self.needs_merge(&after) {
            return None;
        }
        let cfg = self.model_config();
        self.plan_merge(
            &after,
            &cfg.model,
            &cfg.generation,
            HistoryTrigger::Manual,
            control,
        )
        .await
        .ok()
    }

    /// Undo a committed rewrite whose Context was then not saved.
    pub fn rollback_record(&self, record_id: &str) {
        self.written_records.remove(record_id);
        if let Some(history) = &self.history {
            history.rollback_record(record_id);
        }
    }
}

/// The public fact returned to a manual compaction caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactionOutcome {
    /// What triggered this attempt.
    pub trigger: HistoryTrigger,
    /// Estimated request size before the replacement.
    pub estimate_before: u64,
    /// Estimated request size after the replacement.
    pub estimate_after: u64,
    /// Index entry of the rewrite record that holds the replaced material.
    pub record: HistoryRecordEntry,
    /// Index entry of the merge that followed, when the brief chain was over
    /// its budget; `estimate_after` then describes the Context after it.
    pub merged: Option<HistoryRecordEntry>,
    /// The brief now standing for the replaced material: the new brief, or
    /// the merged one.
    pub brief: BlockId,
}
