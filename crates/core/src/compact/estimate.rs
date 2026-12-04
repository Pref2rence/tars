//! Conservative request-size estimation and upstream usage capture.
//!
//! Causa does not report the previous round's prompt size through `RoundInfo`,
//! so a host that wants to budget the window wraps its model gateway. The
//! estimate itself stays a host policy: one token per three serialized bytes is
//! deliberately pessimistic for non-Latin scripts.
//!
//! Causa feedback candidate (not yet requested): `RoundInfo` carrying the last
//! round's usage would remove the wrapper, but the compaction policy remains
//! TARS's.

use super::SUMMARY_SOURCE;
use crate::prelude::{
    PRELUDE_AGENTS_SOURCE, PRELUDE_BASE_SOURCE, PRELUDE_DYNAMIC_CUSTOM_SOURCE, PRELUDE_ENV_SOURCE,
    PRELUDE_SKILLS_SOURCE, PRELUDE_STATIC_CUSTOM_SOURCE, PRELUDE_USER_INSTRUCTIONS_SOURCE,
    PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE,
};
use crate::skills::SKILL_SOURCE;
use causa::kernel::{
    BlockContent, CallControl, ContentPart, Context, ContextBlock, ModelGateway, ModelInvokeError,
    ModelOutput, ModelRequest, ModelStream, StreamDelta,
};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

/// Heuristic token estimate per image/media attachment before upstream usage is measured.
pub(crate) const ESTIMATED_MEDIA_TOKENS: u64 = 1_000;

/// Byte equivalent per media attachment aligned with [`estimate_bytes`].
pub(crate) const ESTIMATED_MEDIA_BYTES: u64 = ESTIMATED_MEDIA_TOKENS * 3;

/// Number of media attachments carried by `block` (`ContentPart::Media` or `ToolResult.media`).
pub(crate) fn block_media_count(block: &ContextBlock) -> u64 {
    match block.content() {
        BlockContent::ToolResult(result) => u64::try_from(result.media.len()).unwrap_or(u64::MAX),
        BlockContent::Message { parts, .. } => u64::try_from(
            parts
                .iter()
                .filter(|part| matches!(part, ContentPart::Media(_)))
                .count(),
        )
        .unwrap_or(u64::MAX),
        BlockContent::ToolCall(_) | BlockContent::ToolChange(_) => 0,
    }
}

/// Estimated byte equivalent contributed by media attachments across `context`.
pub(crate) fn context_media_bytes(context: &Context) -> u64 {
    context.blocks().iter().fold(0u64, |total, block| {
        total.saturating_add(block_media_count(block).saturating_mul(ESTIMATED_MEDIA_BYTES))
    })
}

/// Serialized size of the current material plus media heuristics, used as the estimator's base.
pub(crate) fn context_bytes(context: &Context) -> u64 {
    serde_json::to_vec(context)
        .map(|bytes| {
            u64::try_from(bytes.len())
                .unwrap_or(u64::MAX)
                .saturating_add(context_media_bytes(context))
        })
        .unwrap_or(u64::MAX)
}

/// Tokens estimated from serialized bytes; one token per three bytes, rounded up.
pub(crate) fn estimate_bytes(bytes: u64) -> u64 {
    bytes.div_ceil(3)
}

/// Persisted prompt-size anchor pairing an upstream-reported prompt token count
/// with the serialized Context byte size prepared for that round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PromptUsageAnchor {
    pub(crate) prompt_tokens: u64,
    pub(crate) prepared_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct UsageState {
    last_prompt_tokens: Option<u64>,
    /// Size prepared for the round whose usage is `last_prompt_tokens`.
    last_prepare_bytes: Option<u64>,
    /// Size prepared for the round in flight, paired once its usage arrives.
    pending_prepare_bytes: Option<u64>,
}

/// Upstream-reported prompt size plus the size noted by the last preparation.
#[derive(Debug, Default)]
pub(crate) struct UsageTracker {
    state: Mutex<UsageState>,
}

impl UsageTracker {
    /// Remember the provider's prompt size for the round that just finished.
    pub(crate) fn record_output(&self, output: &ModelOutput) {
        let Some(usage) = &output.usage else {
            return;
        };
        let mut state = self.state.lock().expect("usage tracker has no callbacks");
        let Some(prepared) = state.pending_prepare_bytes.take() else {
            // Usage without a noted preparation cannot be paired with a size.
            return;
        };
        let input = u64::try_from(usage.input_tokens).unwrap_or(u64::MAX);
        let cache_read = usage
            .cache_read_tokens
            .map(|tokens| u64::try_from(tokens).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let cache_write = usage
            .cache_write_tokens
            .map(|tokens| u64::try_from(tokens).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let prompt_tokens = input.saturating_add(cache_read).saturating_add(cache_write);
        state.last_prompt_tokens = Some(prompt_tokens);
        state.last_prepare_bytes = Some(prepared);
    }

    /// Note the serialized size observed when a request was prepared.
    ///
    /// The size becomes the estimate's base only together with that round's
    /// usage: a round without usage keeps the older pair, so the material it
    /// added is still counted from bytes.
    pub(crate) fn note_prepare_bytes(&self, bytes: u64) {
        let mut state = self.state.lock().expect("usage tracker has no callbacks");
        state.pending_prepare_bytes = Some(bytes);
    }

    /// Estimate the next request's prompt size.
    ///
    /// With upstream usage the estimate is that usage plus the material added
    /// since preparation; without usage (a reopened or just-compacted session)
    /// everything is estimated from bytes.
    pub(crate) fn estimate(&self, current_bytes: u64) -> u64 {
        let state = *self.state.lock().expect("usage tracker has no callbacks");
        match state.last_prompt_tokens {
            Some(tokens) => {
                let anchor = PromptUsageAnchor {
                    prompt_tokens: tokens,
                    prepared_bytes: state.last_prepare_bytes.unwrap_or(current_bytes),
                };
                estimate_with_anchor(current_bytes, Some(anchor))
            }
            None => estimate_bytes(current_bytes),
        }
    }

    /// Capture the current upstream prompt anchor for persistence across reopen.
    pub(crate) fn snapshot_anchor(&self) -> Option<PromptUsageAnchor> {
        let state = *self.state.lock().expect("usage tracker has no callbacks");
        Some(PromptUsageAnchor {
            prompt_tokens: state.last_prompt_tokens?,
            prepared_bytes: state.last_prepare_bytes?,
        })
    }

    /// Seed the tracker from a persisted anchor when reopening a saved session.
    pub(crate) fn seed_anchor(&self, anchor: PromptUsageAnchor) {
        let mut state = self.state.lock().expect("usage tracker has no callbacks");
        state.last_prompt_tokens = Some(anchor.prompt_tokens);
        state.last_prepare_bytes = Some(anchor.prepared_bytes);
        state.pending_prepare_bytes = None;
    }

    /// Forget both facts; the next estimate is purely byte-based.
    pub(crate) fn reset(&self) {
        *self.state.lock().expect("usage tracker has no callbacks") = UsageState::default();
    }

    /// Clear only the pending preparation size so a trimmed round's upstream
    /// usage is not paired with the untrimmed Context's byte size.
    pub(crate) fn clear_pending_prepare(&self) {
        self.state
            .lock()
            .expect("usage tracker has no callbacks")
            .pending_prepare_bytes = None;
    }

    /// Most recent upstream-reported prompt size in tokens, if recorded.
    pub(crate) fn last_prompt_tokens(&self) -> Option<u64> {
        self.state
            .lock()
            .expect("usage tracker has no callbacks")
            .last_prompt_tokens
    }
}

/// Estimate prompt size from `current_bytes` and an optional calibrated anchor.
///
/// When `current_bytes` grew since the anchor was recorded, only the newly added
/// bytes are estimated at one token per three bytes. If `current_bytes` shrank
/// below `prepared_bytes` (for example after external repair or truncation), the
/// byte-based upper bound caps the anchor so estimates never stay inflated.
pub(crate) fn estimate_with_anchor(current_bytes: u64, anchor: Option<PromptUsageAnchor>) -> u64 {
    match anchor {
        Some(anchor) if current_bytes >= anchor.prepared_bytes => anchor
            .prompt_tokens
            .saturating_add(estimate_bytes(current_bytes - anchor.prepared_bytes)),
        Some(anchor) => anchor.prompt_tokens.min(estimate_bytes(current_bytes)),
        None => estimate_bytes(current_bytes),
    }
}

/// Resolve the prompt-size anchor to apply to a persisted context.
///
/// Prefers an explicitly persisted [`PromptUsageAnchor`]. For legacy saved records
/// created before `prompt_anchor` existed, safely falls back to the last
/// conversation call's total (`prompt + output`) only when no compaction has
/// occurred and that total is strictly smaller than the conservative byte estimate.
pub(crate) fn resolve_persisted_anchor(
    current_bytes: u64,
    persisted_anchor: Option<PromptUsageAnchor>,
    usage: Option<&crate::usage::SessionUsage>,
    has_compaction_history: bool,
) -> Option<PromptUsageAnchor> {
    if let Some(anchor) = persisted_anchor {
        return Some(anchor);
    }
    if has_compaction_history {
        return None;
    }
    let usage = usage?;
    if usage.compaction.calls.succeeded > 0 {
        return None;
    }
    let last_call = usage.last_call?;
    if last_call.purpose != crate::usage::UsagePurpose::Conversation {
        return None;
    }
    let call_total = last_call.usage?.call_total();
    if call_total == 0 || call_total >= estimate_bytes(current_bytes) {
        return None;
    }
    Some(PromptUsageAnchor {
        prompt_tokens: call_total,
        prepared_bytes: current_bytes,
    })
}

/// Token estimate breakdown across prelude, instructions, tools, media, and conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextBreakdown {
    /// Tokens from static system prelude and dynamic custom context blocks.
    pub system_prelude_tokens: u64,
    /// Tokens from user and workspace instruction blocks (`AGENTS.md` / `CLAUDE.md`).
    pub instructions_tokens: u64,
    /// Tokens from skill/agent catalogs and standalone promoted skills.
    pub skills_agents_tokens: u64,
    /// Tokens from dynamic environment (`<env>`) prelude blocks and runtime
    /// `<system-reminder>` notices.
    pub env_tokens: u64,
    /// Tokens from compaction summary briefs.
    pub briefs_tokens: u64,
    /// Tokens from conversation messages (text and sealed provider reasoning items).
    pub conversation_tokens: u64,
    /// Tokens from tool calls, tool results (excluding media payloads), and tool change declarations.
    pub tool_tokens: u64,
    /// Tokens from media attachments (`ContentPart::Media` and `ToolResult.media`).
    pub media_tokens: u64,
    /// Sum of estimated tokens across all eight categories.
    pub total_estimated_tokens: u64,
    /// Most recent upstream-reported prompt tokens for the active session, if any.
    pub upstream_prompt_tokens: Option<u64>,
    /// Configured model context window in tokens, or `None` when unknown.
    pub context_window: Option<u64>,
    /// Whether automatic compaction is enabled.
    pub auto_compact: bool,
    /// Configured automatic compaction trigger percentage (`10..=95`).
    pub compact_threshold: u8,
}

fn serialized_bytes<T: serde::Serialize>(value: &T) -> u64 {
    serde_json::to_vec(value)
        .map(|bytes| u64::try_from(bytes.len()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn classify_block(block: &ContextBlock, bytes: &mut [u64; 8]) {
    // Category indices:
    // 0: system_prelude, 1: instructions, 2: skills_agents, 3: env,
    // 4: briefs, 5: conversation, 6: tool, 7: media
    let block_bytes = serialized_bytes(block);
    match block.content() {
        BlockContent::ToolCall(_) | BlockContent::ToolChange(_) => {
            bytes[6] = bytes[6].saturating_add(block_bytes);
        }
        BlockContent::ToolResult(result) => {
            if result.media.is_empty() {
                bytes[6] = bytes[6].saturating_add(block_bytes);
            } else {
                let ref_bytes = result
                    .media
                    .iter()
                    .map(serialized_bytes)
                    .fold(0u64, u64::saturating_add)
                    .min(block_bytes);
                let media_equiv = u64::try_from(result.media.len())
                    .unwrap_or(u64::MAX)
                    .saturating_mul(ESTIMATED_MEDIA_BYTES);
                bytes[7] = bytes[7].saturating_add(media_equiv);
                bytes[6] = bytes[6].saturating_add(block_bytes - ref_bytes);
            }
        }
        BlockContent::Message { parts, .. } => match block.meta().source.as_deref() {
            Some(
                PRELUDE_BASE_SOURCE
                | PRELUDE_STATIC_CUSTOM_SOURCE
                | PRELUDE_DYNAMIC_CUSTOM_SOURCE
                | "tars:prelude:update:dynamic-custom",
            ) => {
                bytes[0] = bytes[0].saturating_add(block_bytes);
            }
            Some(
                PRELUDE_USER_INSTRUCTIONS_SOURCE
                | PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE
                | "tars:prelude:update:user-instructions"
                | "tars:prelude:update:workspace-instructions",
            ) => {
                bytes[1] = bytes[1].saturating_add(block_bytes);
            }
            Some(
                PRELUDE_SKILLS_SOURCE
                | PRELUDE_AGENTS_SOURCE
                | "tars:prelude:update:skills"
                | "tars:prelude:update:agents"
                | SKILL_SOURCE,
            ) => {
                bytes[2] = bytes[2].saturating_add(block_bytes);
            }
            Some(PRELUDE_ENV_SOURCE | "tars:prelude:update:env") => {
                bytes[3] = bytes[3].saturating_add(block_bytes);
            }
            Some(source) if crate::is_system_reminder_source(source) => {
                bytes[3] = bytes[3].saturating_add(block_bytes);
            }
            Some(source) if source == SUMMARY_SOURCE => {
                bytes[4] = bytes[4].saturating_add(block_bytes);
            }
            _ => {
                let media_count = parts
                    .iter()
                    .filter(|p| matches!(p, ContentPart::Media(_)))
                    .count();
                let media_equiv = u64::try_from(media_count)
                    .unwrap_or(u64::MAX)
                    .saturating_mul(ESTIMATED_MEDIA_BYTES);
                if !parts.is_empty() && media_count == parts.len() {
                    bytes[7] = bytes[7].saturating_add(media_equiv);
                } else {
                    let ref_bytes = parts
                        .iter()
                        .filter(|p| matches!(p, ContentPart::Media(_)))
                        .map(serialized_bytes)
                        .fold(0u64, u64::saturating_add)
                        .min(block_bytes);
                    bytes[7] = bytes[7].saturating_add(media_equiv);
                    bytes[5] = bytes[5].saturating_add(block_bytes - ref_bytes);
                }
            }
        },
    }
}

/// Estimate a category-by-category token breakdown for `context`.
pub fn estimate_context_breakdown(
    context: &Context,
    upstream_prompt_tokens: Option<u64>,
    context_window: Option<u64>,
    auto_compact: bool,
    compact_threshold: u8,
) -> ContextBreakdown {
    let mut category_bytes = [0u64; 8];
    for block in context.blocks() {
        classify_block(block, &mut category_bytes);
    }
    let system_prelude_tokens = estimate_bytes(category_bytes[0]);
    let instructions_tokens = estimate_bytes(category_bytes[1]);
    let skills_agents_tokens = estimate_bytes(category_bytes[2]);
    let env_tokens = estimate_bytes(category_bytes[3]);
    let briefs_tokens = estimate_bytes(category_bytes[4]);
    let conversation_tokens = estimate_bytes(category_bytes[5]);
    let tool_tokens = estimate_bytes(category_bytes[6]);
    let media_tokens = estimate_bytes(category_bytes[7]);
    let total_estimated_tokens = system_prelude_tokens
        .saturating_add(instructions_tokens)
        .saturating_add(skills_agents_tokens)
        .saturating_add(env_tokens)
        .saturating_add(briefs_tokens)
        .saturating_add(conversation_tokens)
        .saturating_add(tool_tokens)
        .saturating_add(media_tokens);
    ContextBreakdown {
        system_prelude_tokens,
        instructions_tokens,
        skills_agents_tokens,
        env_tokens,
        briefs_tokens,
        conversation_tokens,
        tool_tokens,
        media_tokens,
        total_estimated_tokens,
        upstream_prompt_tokens,
        context_window,
        auto_compact,
        compact_threshold,
    }
}

/// Gateway wrapper recording each successful response's prompt usage.
pub(crate) struct UsageTrackingGateway {
    inner: Arc<dyn ModelGateway>,
    tracker: Arc<UsageTracker>,
}

impl UsageTrackingGateway {
    /// Wrap the actual gateway with usage capture.
    pub(crate) fn new(inner: Arc<dyn ModelGateway>, tracker: Arc<UsageTracker>) -> Self {
        Self { inner, tracker }
    }
}

#[async_trait::async_trait]
impl ModelGateway for UsageTrackingGateway {
    async fn invoke(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        let output = self.inner.invoke(request, control).await?;
        self.tracker.record_output(&output);
        Ok(output)
    }

    async fn stream(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelStream, ModelInvokeError> {
        let inner = self.inner.stream(request, control).await?;
        Ok(Box::pin(TrackedStream {
            inner,
            tracker: self.tracker.clone(),
        }))
    }
}

struct TrackedStream {
    inner: ModelStream,
    tracker: Arc<UsageTracker>,
}

impl futures_util::Stream for TrackedStream {
    type Item = StreamDelta;

    fn poll_next(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(StreamDelta::Done { final_output })) => {
                this.tracker.record_output(&final_output);
                Poll::Ready(Some(StreamDelta::Done { final_output }))
            }
            other => other,
        }
    }
}
