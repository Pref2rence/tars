//! Stateful per-session runtime for evaluating delta-only v1 system reminders
//! (S1–S5), draining [`CoalescedReminderQueue`], invoking custom contributors,
//! and safely appending assembled `<system-reminder>` blocks into `Context`.

use super::assembler::ReminderAssembler;
use super::escape::{escape_reminder_text, wrap_untrusted_data};
use super::queue::CoalescedReminderQueue;
use super::types::{
    ReminderBudget, ReminderContributor, ReminderItem, ReminderPriority, ReminderRoundContext,
    SYSTEM_REMINDER_SOURCE,
};
use crate::assembly::RuntimeModelSlot;
use crate::definition::{Provider, SessionDefinition};
use crate::events::{BackgroundTaskKind, BackgroundTaskRegistry, truncate_utf8_boundary};
use crate::permission::PermissionHub;
use crate::policy::PermissionMode;
use crate::tools::{BackgroundShellRegistry, BackgroundShellStatus};
use causa::kernel::{
    BlockContent, BlockId, BlockMeta, Context, ContextBlock, EditError, PrepareError,
    ProcessorContext, ProcessorError, Role, ToolBatch, ToolBatchProcessor,
};
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// Maximum UTF-8 bytes kept for a background shell command snippet inside a
/// post-compaction reconstruction reminder.
const MAX_POST_COMPACT_COMMAND_BYTES: usize = 120;

/// Snapshot of the active model configuration used by S3 delta detection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelFingerprint {
    /// Active wire protocol / provider family.
    pub provider: Provider,
    /// Active model identifier string.
    pub model: String,
    /// Known context window in tokens, if configured.
    pub context_window: Option<u64>,
    /// Effective reasoning effort (`runtime override` falling back to
    /// `definition.reasoning_effort`).
    pub reasoning_effort: Option<String>,
}

impl ModelFingerprint {
    /// Derive a [`ModelFingerprint`] from an effective [`SessionDefinition`]
    /// and an optional runtime `reasoning_effort` override.
    pub fn from_definition(
        definition: &SessionDefinition,
        runtime_reasoning_effort: Option<String>,
    ) -> Self {
        Self {
            provider: definition.provider,
            model: definition.model.clone(),
            context_window: definition.context_window,
            reasoning_effort: runtime_reasoning_effort
                .or_else(|| definition.reasoning_effort.clone()),
        }
    }
}

/// Returns `true` if `blocks` contains any `ToolCall` whose [`BlockId`] has
/// not been matched by a subsequent `ToolResult`.
///
/// Used as a hard protocol-safety guard before appending `<system-reminder>`
/// blocks so a `Role::User` reminder is never inserted between an open
/// `ToolCall` and its paired `ToolResult`.
pub fn has_open_tool_calls(blocks: &[ContextBlock]) -> bool {
    let mut open = HashSet::new();
    for block in blocks {
        match block.content() {
            BlockContent::ToolCall(_) => {
                open.insert(block.id());
            }
            BlockContent::ToolResult(result) => {
                open.remove(&result.call_block_id);
            }
            _ => {}
        }
    }
    !open.is_empty()
}

/// Lightweight `ToolBatchProcessor` (`after` chain) that counts executed tool
/// calls per work for S4 budget-limit reminders.
pub(crate) struct ToolCallCounterProcessor {
    counter: Arc<AtomicU32>,
}

impl ToolCallCounterProcessor {
    /// Construct a counter processor backed by `counter`.
    pub(crate) fn new(counter: Arc<AtomicU32>) -> Self {
        Self { counter }
    }
}

#[async_trait::async_trait]
impl ToolBatchProcessor for ToolCallCounterProcessor {
    async fn process(
        &self,
        batch: &mut ToolBatch,
        _ctx: &ProcessorContext<'_>,
    ) -> Result<(), ProcessorError> {
        let count = u32::try_from(batch.completed_len()).unwrap_or(u32::MAX);
        if count > 0 {
            let _ = self
                .counter
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_add(count))
                });
        }
        Ok(())
    }
}

#[derive(Debug)]
struct WorkBudgetState {
    max_model_rounds: u32,
    max_tool_calls: u32,
    rounds_warned: bool,
    rounds_final_warned: bool,
    tools_warned: bool,
    tools_exhausted_warned: bool,
}

impl Default for WorkBudgetState {
    fn default() -> Self {
        Self {
            max_model_rounds: u32::MAX,
            max_tool_calls: u32::MAX,
            rounds_warned: false,
            rounds_final_warned: false,
            tools_warned: false,
            tools_exhausted_warned: false,
        }
    }
}

#[derive(Debug)]
struct ReminderState {
    last_permission_mode: PermissionMode,
    announced_subdir_dirs: BTreeSet<PathBuf>,
    last_model_fingerprint: ModelFingerprint,
    active_work_model: Option<ModelFingerprint>,
    window_epoch: u64,
    post_compact_pending: bool,
    work_budget: WorkBudgetState,
}

enum ModelSource {
    Slot(Arc<RuntimeModelSlot>),
    #[cfg(test)]
    Dynamic(Arc<dyn Fn() -> ModelFingerprint + Send + Sync>),
}

/// Per-session runtime evaluating delta-only v1 signals (S1–S5), draining the
/// shared [`CoalescedReminderQueue`], and invoking pluggable
/// [`ReminderContributor`] implementations before each model round.
pub struct ReminderRuntime {
    state: Mutex<ReminderState>,
    permissions: Arc<PermissionHub>,
    workspace_root: Option<PathBuf>,
    discovered_instruction_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
    model_source: ModelSource,
    reasoning_effort_override: Arc<RwLock<Option<String>>>,
    background_shells: Option<Arc<BackgroundShellRegistry>>,
    background_tasks: Mutex<Option<Arc<BackgroundTaskRegistry>>>,
    agent_id: Option<String>,
    tool_calls_used: Arc<AtomicU32>,
    queue: Arc<CoalescedReminderQueue>,
    extra_contributors: RwLock<Vec<Arc<dyn ReminderContributor>>>,
}

impl fmt::Debug for ReminderRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReminderRuntime")
            .field("agent_id", &self.agent_id)
            .field("queue_pending", &self.queue.pending_len())
            .finish()
    }
}

impl ReminderRuntime {
    /// Construct a [`ReminderRuntime`] wired to a live assembled session's
    /// shared handles, initializing baselines so the first unchanged round
    /// emits zero reminders.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_session_handles(
        initial_mode: PermissionMode,
        permissions: Arc<PermissionHub>,
        workspace_root: Option<PathBuf>,
        discovered_instruction_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
        runtime_model_slot: Arc<RuntimeModelSlot>,
        reasoning_effort_override: Arc<RwLock<Option<String>>>,
        background_shells: Option<Arc<BackgroundShellRegistry>>,
        background_tasks: Option<Arc<BackgroundTaskRegistry>>,
        agent_id: Option<String>,
    ) -> Self {
        let initial_dirs = discovered_instruction_dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let initial_effort = reasoning_effort_override
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let initial_def = runtime_model_slot.effective_definition();
        let initial_fp = ModelFingerprint::from_definition(&initial_def, initial_effort);

        Self {
            state: Mutex::new(ReminderState {
                last_permission_mode: initial_mode,
                announced_subdir_dirs: initial_dirs,
                last_model_fingerprint: initial_fp,
                active_work_model: None,
                window_epoch: 0,
                post_compact_pending: false,
                work_budget: WorkBudgetState::default(),
            }),
            permissions,
            workspace_root,
            discovered_instruction_dirs,
            model_source: ModelSource::Slot(runtime_model_slot),
            reasoning_effort_override,
            background_shells,
            background_tasks: Mutex::new(background_tasks),
            agent_id,
            tool_calls_used: Arc::new(AtomicU32::new(0)),
            queue: Arc::new(CoalescedReminderQueue::new()),
            extra_contributors: RwLock::new(Vec::new()),
        }
    }

    /// Construct a test-only [`ReminderRuntime`] driven by an injectable model
    /// fingerprint closure.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_for_test(
        initial_mode: PermissionMode,
        permissions: Arc<PermissionHub>,
        workspace_root: Option<PathBuf>,
        discovered_instruction_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
        model_reader: Arc<dyn Fn() -> ModelFingerprint + Send + Sync>,
        reasoning_effort_override: Arc<RwLock<Option<String>>>,
        background_shells: Option<Arc<BackgroundShellRegistry>>,
        background_tasks: Option<Arc<BackgroundTaskRegistry>>,
        agent_id: Option<String>,
    ) -> Self {
        let initial_dirs = discovered_instruction_dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let initial_fp = model_reader();

        Self {
            state: Mutex::new(ReminderState {
                last_permission_mode: initial_mode,
                announced_subdir_dirs: initial_dirs,
                last_model_fingerprint: initial_fp,
                active_work_model: None,
                window_epoch: 0,
                post_compact_pending: false,
                work_budget: WorkBudgetState::default(),
            }),
            permissions,
            workspace_root,
            discovered_instruction_dirs,
            model_source: ModelSource::Dynamic(model_reader),
            reasoning_effort_override,
            background_shells,
            background_tasks: Mutex::new(background_tasks),
            agent_id,
            tool_calls_used: Arc::new(AtomicU32::new(0)),
            queue: Arc::new(CoalescedReminderQueue::new()),
            extra_contributors: RwLock::new(Vec::new()),
        }
    }

    /// Attach the session's shared [`BackgroundTaskRegistry`] once the
    /// coordinator has been constructed.
    pub(crate) fn attach_background_tasks(&self, registry: Arc<BackgroundTaskRegistry>) {
        *self
            .background_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(registry);
    }

    /// Return a `ToolBatchProcessor` that counts executed tool calls for S4
    /// budget-limit reminders.
    pub(crate) fn tool_call_counter_processor(&self) -> Arc<ToolCallCounterProcessor> {
        Arc::new(ToolCallCounterProcessor::new(self.tool_calls_used.clone()))
    }

    /// Return the shared coalescing queue for asynchronous or push-driven
    /// runtime signals (such as future LSP diagnostics).
    pub fn queue(&self) -> Arc<CoalescedReminderQueue> {
        self.queue.clone()
    }

    /// Register an additional [`ReminderContributor`] evaluated on every round.
    pub fn register_contributor(&self, contributor: Arc<dyn ReminderContributor>) {
        self.extra_contributors
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(contributor);
    }

    /// Reset per-work S4 budget counters and warning flags for a new work.
    pub fn begin_work(&self, max_model_rounds: u32, max_tool_calls: u32) {
        self.tool_calls_used.store(0, Ordering::Relaxed);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.work_budget = WorkBudgetState {
            max_model_rounds,
            max_tool_calls,
            rounds_warned: false,
            rounds_final_warned: false,
            tools_warned: false,
            tools_exhausted_warned: false,
        };
    }

    /// Pin the effective [`ModelFingerprint`] frozen for the active work's wire
    /// requests so S3 (`model-change`) stays truthful to the effort and model
    /// actually sent on the wire rather than announcing mid-turn overrides
    /// before they take effect on the next work.
    pub fn set_work_model_fingerprint(&self, fingerprint: Option<ModelFingerprint>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active_work_model = fingerprint;
    }

    /// Record that a full compaction summary committed, advancing
    /// `window_epoch` and arming one S5 post-compaction reconstruction pass.
    pub fn note_full_compaction(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.window_epoch = state.window_epoch.saturating_add(1);
        state.post_compact_pending = true;
    }

    /// Read the active model's effective context window, if known.
    pub(crate) fn live_context_window(&self) -> Option<u64> {
        let pinned = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_work_model
            .clone();
        pinned
            .unwrap_or_else(|| self.current_model_fingerprint())
            .context_window
    }

    fn current_model_fingerprint(&self) -> ModelFingerprint {
        match &self.model_source {
            ModelSource::Slot(slot) => {
                let runtime_effort = self
                    .reasoning_effort_override
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let effective_def = slot.effective_definition();
                ModelFingerprint::from_definition(&effective_def, runtime_effort)
            }
            #[cfg(test)]
            ModelSource::Dynamic(reader) => {
                let mut fp = reader();
                if let Some(override_effort) = self
                    .reasoning_effort_override
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    fp.reasoning_effort = Some(override_effort);
                }
                fp
            }
        }
    }

    /// Evaluate all built-in signals (S1–S5), drain [`Self::queue`], invoke
    /// registered contributors, and append at most one merged `Role::User`
    /// `<system-reminder>` block to `context`.
    ///
    /// Returns `Ok(true)` if a block was appended, or `Ok(false)` when no
    /// reminders fired or when `context` currently has open `ToolCall` blocks
    /// (preserving pending state/queue items untouched).
    pub fn evaluate_and_append(
        &self,
        context: &mut Context,
        round_index: u32,
        context_window: Option<u64>,
    ) -> Result<bool, PrepareError> {
        // Hard protocol-safety guard: never insert a Role::User block between
        // an open ToolCall and its missing ToolResult, and never lose pending
        // state or queued items when deferred.
        if has_open_tool_calls(context.blocks()) {
            return Ok(false);
        }

        let effective_window = context_window.or_else(|| self.live_context_window());
        let mut items = Vec::new();
        let round_ctx = self.collect_builtin_signals(round_index, effective_window, &mut items);

        self.queue.collect(&round_ctx, &mut items);

        let contributors: Vec<Arc<dyn ReminderContributor>> = self
            .extra_contributors
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for contributor in contributors {
            contributor.collect(&round_ctx, &mut items);
        }

        let budget = ReminderBudget::for_context_window(effective_window);
        let Some(assembled) = ReminderAssembler::assemble(items, budget) else {
            return Ok(false);
        };

        loop {
            let block = ContextBlock::new(
                BlockId::new(uuid::Uuid::now_v7()),
                BlockContent::text(Role::User, assembled.text.clone()),
                BlockMeta::from_source(SYSTEM_REMINDER_SOURCE),
            );
            match context.edit().append([block]).commit() {
                Ok(()) => return Ok(true),
                Err(failure) if matches!(failure.reason, EditError::DuplicateBlockId(_)) => {
                    continue;
                }
                Err(failure) => return Err(PrepareError::new(failure.reason.to_string())),
            }
        }
    }

    fn collect_builtin_signals(
        &self,
        round_index: u32,
        context_window: Option<u64>,
        items: &mut Vec<ReminderItem>,
    ) -> ReminderRoundContext {
        // Snapshot live external state before locking `self.state` to avoid
        // lock-ordering cycles.
        let live_mode = self.permissions.get().0;
        let live_model = self.current_model_fingerprint();
        let discovered_snapshot: Vec<PathBuf> = self
            .discovered_instruction_dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect();
        let tool_calls_used = self.tool_calls_used.load(Ordering::Relaxed);

        let (new_subdirs, round_ctx) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());

            // S1: Permission mode transitions & mandatory paired revocation.
            if live_mode != state.last_permission_mode {
                let previous = state.last_permission_mode;
                state.last_permission_mode = live_mode;
                items.push(build_permission_mode_item(previous, live_mode));
            }

            // S2: Identify newly discovered subdirectories not yet announced.
            let mut new_subdirs = Vec::new();
            for rel_dir in discovered_snapshot {
                if state.announced_subdir_dirs.insert(rel_dir.clone()) {
                    new_subdirs.push(rel_dir);
                }
            }

            // S3: Model / reasoning_effort hot-switch delta (prefers the
            // per-work pinned fingerprint when active so mid-turn effort
            // overrides are announced on the next work when sent on the wire).
            let effective_model = state.active_work_model.clone().unwrap_or(live_model);
            if effective_model != state.last_model_fingerprint {
                state.last_model_fingerprint = effective_model.clone();
                items.push(build_model_change_item(&effective_model));
            }

            // S4: Explicit finite model-round and tool-call budget thresholds.
            collect_budget_limit_items(&mut state.work_budget, round_index, tool_calls_used, items);

            // S5: Consume post-compaction flag once per full compaction commit.
            let post_compaction = std::mem::take(&mut state.post_compact_pending);
            let round_ctx = ReminderRoundContext {
                round_index,
                window_epoch: state.window_epoch,
                post_compaction,
                context_window,
            };

            (new_subdirs, round_ctx)
        };

        // S2 filesystem reads happen outside `self.state` lock using prelude's
        // canonical containment & symlink-escape checks.
        if let Some(root) = &self.workspace_root {
            for rel_dir in new_subdirs {
                if let Some((file_name, raw_text)) =
                    crate::prelude::read_subdir_instruction_file_raw(root, &rel_dir)
                {
                    let rel_display = rel_dir.to_string_lossy().replace('\\', "/");
                    let escaped_dir = escape_reminder_text(&rel_display);
                    let wrapped =
                        wrap_untrusted_data(&format!("{rel_display}/{file_name}"), &raw_text);
                    items.push(ReminderItem::new(
                        "subdir-instructions",
                        ReminderPriority::High,
                        format!(
                            "Subdirectory workspace instructions discovered for `{escaped_dir}` (effective immediately for this turn):\n{wrapped}"
                        ),
                    ));
                }
            }
        }

        // S5 post-compaction active runtime state reconstruction.
        if round_ctx.post_compaction
            && let Some(item) = self.build_post_compaction_item(live_mode)
        {
            items.push(item);
        }

        round_ctx
    }

    fn build_post_compaction_item(&self, live_mode: PermissionMode) -> Option<ReminderItem> {
        let running_shells: Vec<(String, String)> = self
            .background_shells
            .as_ref()
            .map(|registry| {
                registry
                    .list_for_owner(self.agent_id.as_deref())
                    .into_iter()
                    .filter(|info| info.status == BackgroundShellStatus::Running)
                    .map(|info| {
                        let (prefix, truncated) =
                            truncate_utf8_boundary(&info.command, MAX_POST_COMPACT_COMMAND_BYTES);
                        let cmd = if truncated {
                            format!("{prefix}...")
                        } else {
                            prefix.to_owned()
                        };
                        (info.id, cmd)
                    })
                    .collect()
            })
            .unwrap_or_default();

        let running_tasks: Vec<(String, String, String)> = self
            .background_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|registry| {
                registry
                    .snapshot()
                    .into_iter()
                    .filter(|snap| {
                        snap.kind != BackgroundTaskKind::ShellCommand
                            && !snap.status.is_terminal()
                            && self
                                .agent_id
                                .as_deref()
                                .is_none_or(|id| snap.owner_agent_id == id)
                    })
                    .map(|snap| {
                        (
                            snap.task_id,
                            snap.kind.as_str().to_owned(),
                            snap.status.as_str().to_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let non_default_mode = (live_mode != PermissionMode::Ask).then_some(live_mode);

        // Zero-noise invariant (SR06): emit nothing when idle and in default mode.
        if running_shells.is_empty() && running_tasks.is_empty() && non_default_mode.is_none() {
            return None;
        }

        let mut sections =
            vec!["Context was compacted. Active runtime state carried forward:".to_owned()];

        if let Some(mode) = non_default_mode {
            sections.push(format!("- Active permission mode: `{}`", mode.as_str()));
        }

        if !running_shells.is_empty() {
            let shell_lines = running_shells
                .iter()
                .map(|(id, cmd)| format!("- {id}: {cmd}"))
                .collect::<Vec<_>>()
                .join("\n");
            sections.push(format!(
                "- Running background shell commands:\n{}",
                wrap_untrusted_data("background-shells", &shell_lines)
            ));
        }

        if !running_tasks.is_empty() {
            let task_lines = running_tasks
                .iter()
                .map(|(id, kind, status)| {
                    format!(
                        "- {} (kind={}, status={})",
                        escape_reminder_text(id),
                        escape_reminder_text(kind),
                        escape_reminder_text(status)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            sections.push(format!("- Active background tasks:\n{task_lines}"));
        }

        Some(ReminderItem::new(
            "post-compaction",
            ReminderPriority::High,
            sections.join("\n"),
        ))
    }
}

fn build_permission_mode_item(previous: PermissionMode, current: PermissionMode) -> ReminderItem {
    let semantics = match current {
        PermissionMode::ReadOnly => {
            "Only read-only inspection is permitted; file edits and mutating commands are blocked."
        }
        PermissionMode::Ask => {
            "File edits and shell commands require user approval unless covered by allow rules."
        }
        PermissionMode::WorkspaceAccess => {
            "Workspace writes and sandboxed commands execute directly; outside-sandbox commands and prompted MCP calls require approval."
        }
        PermissionMode::FullAccess => {
            "Workspace file edits and commands run without interactive approval prompts."
        }
    };

    let body = if previous == PermissionMode::ReadOnly && current != PermissionMode::ReadOnly {
        format!(
            "Permission mode changed from `{}` to `{}`. The prior `read-only` restriction has been revoked: file edits and workspace actions are now permitted under `{}` mode. {}",
            previous.as_str(),
            current.as_str(),
            current.as_str(),
            semantics,
        )
    } else {
        format!(
            "Permission mode changed from `{}` to `{}`. {}",
            previous.as_str(),
            current.as_str(),
            semantics,
        )
    };

    ReminderItem::new("permission-mode", ReminderPriority::Critical, body)
}

fn build_model_change_item(fp: &ModelFingerprint) -> ReminderItem {
    let model = escape_reminder_text(&fp.model);
    let effort = fp
        .reasoning_effort
        .as_deref()
        .map(escape_reminder_text)
        .unwrap_or_else(|| "default".to_owned());
    let window_part = match fp.context_window {
        Some(window) => format!(", context_window: {window} tokens"),
        None => String::new(),
    };
    ReminderItem::new(
        "model-change",
        ReminderPriority::High,
        format!(
            "Active model configuration updated: model=`{model}` (provider: `{}`{window_part}, reasoning_effort: `{effort}`).",
            fp.provider.as_str(),
        ),
    )
}

fn collect_budget_limit_items(
    budget: &mut WorkBudgetState,
    round_index: u32,
    tool_calls_used: u32,
    items: &mut Vec<ReminderItem>,
) {
    if budget.max_model_rounds < u32::MAX && budget.max_model_rounds >= 3 {
        let current_round = round_index.saturating_add(1);
        let remaining_rounds = budget.max_model_rounds.saturating_sub(round_index);
        if remaining_rounds <= 1 && !budget.rounds_final_warned {
            budget.rounds_final_warned = true;
            budget.rounds_warned = true;
            items.push(ReminderItem::new(
                "budget-limit",
                ReminderPriority::Critical,
                format!(
                    "Final model round ({current_round}/{}) for this turn. Wrap up now: summarize completed work, key findings, and any remaining items instead of starting new exploration.",
                    budget.max_model_rounds,
                ),
            ));
        } else if !budget.rounds_warned
            && (u64::from(current_round) * 100 >= u64::from(budget.max_model_rounds) * 80
                || remaining_rounds <= 2)
        {
            budget.rounds_warned = true;
            items.push(ReminderItem::new(
                "budget-limit",
                ReminderPriority::High,
                format!(
                    "Approaching model round limit ({current_round}/{}, {remaining_rounds} round(s) remaining including this round). Begin converging on your final answer.",
                    budget.max_model_rounds,
                ),
            ));
        }
    }

    if budget.max_tool_calls < u32::MAX && budget.max_tool_calls >= 4 {
        if tool_calls_used >= budget.max_tool_calls && !budget.tools_exhausted_warned {
            budget.tools_exhausted_warned = true;
            budget.tools_warned = true;
            items.push(ReminderItem::new(
                "budget-limit",
                ReminderPriority::Critical,
                format!(
                    "Tool call limit reached ({tool_calls_used}/{}). Do not issue additional tool calls; summarize your completed work and remaining items.",
                    budget.max_tool_calls,
                ),
            ));
        } else if !budget.tools_warned
            && u64::from(tool_calls_used) * 100 >= u64::from(budget.max_tool_calls) * 80
        {
            budget.tools_warned = true;
            let remaining = budget.max_tool_calls.saturating_sub(tool_calls_used);
            items.push(ReminderItem::new(
                "budget-limit",
                ReminderPriority::High,
                format!(
                    "Approaching tool call limit ({tool_calls_used}/{} used, {remaining} remaining). Prioritize only essential final calls and prepare to conclude.",
                    budget.max_tool_calls,
                ),
            ));
        }
    }
}
