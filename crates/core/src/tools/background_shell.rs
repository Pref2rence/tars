//! Session-scoped background shell process registry, bounded output ring buffer,
//! and model-facing `read_command_output` / `stop_command` tools.

use super::lifecycle::{ReadOnlyManagedTool, managed_tool_metadata};
use crate::definition::BuiltinTool;
use crate::events::OperationStatus;
use crate::sandbox::{ProcessTree, exit_status_code};
use crate::session::ToolReporter;
use async_trait::async_trait;
use causa::kernel::{
    CallControl, CancellationToken, Tool, ToolCallContext, ToolDefinition, ToolResultPayload,
    ToolResultStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant as TokioInstant;

/// Maximum number of active or retained background shell commands tracked per session.
pub(crate) const MAX_BACKGROUND_SHELLS: usize = 8;

/// Default per-command output ring buffer capacity (`256 KiB`).
pub(crate) const DEFAULT_BACKGROUND_BUFFER_BYTES: usize = 256 * 1024;

const FOREGROUND_RESULT_RESERVE: usize = 4096;
const STOP_GRACE: Duration = Duration::from_secs(1);
const READER_WAIT: Duration = Duration::from_secs(2);
const SUMMARY_TAIL_BYTES: usize = 8 * 1024;

/// Lifecycle status of a backgrounded shell command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundShellStatus {
    /// Child process is still running.
    Running,
    /// Child process exited on its own.
    Exited,
    /// Child process tree was stopped by user, tool, or session close.
    Killed,
    /// Child process tree exceeded its configured timeout and was terminated.
    TimedOut,
}

impl BackgroundShellStatus {
    /// Canonical `snake_case` wire representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Killed => "killed",
            Self::TimedOut => "timed_out",
        }
    }

    /// Returns `true` when the command has not yet reached a terminal state.
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Running)
    }
}

impl fmt::Display for BackgroundShellStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Read-only inspection snapshot for one background shell command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundShellInfo {
    /// Stable background command identifier (for example, `cmd-1`).
    pub id: String,
    /// Shell command string.
    pub command: String,
    /// Resolved working directory where the command was started.
    pub workdir: PathBuf,
    /// Whether the command ran inside the platform sandbox.
    pub sandboxed: bool,
    /// Whether the command was explicitly launched outside the sandbox.
    pub outside_sandbox: bool,
    /// Current lifecycle status.
    pub status: BackgroundShellStatus,
    /// Process exit code once terminal, when available.
    pub exit_code: Option<i32>,
    /// Start timestamp in Unix epoch milliseconds.
    pub started_at_ms: u64,
    /// Completion timestamp in Unix epoch milliseconds, when terminal.
    pub finished_at_ms: Option<u64>,
    /// Total output bytes emitted across stdout and stderr so far.
    pub bytes_captured: usize,
    /// Whether older bytes have been evicted from the bounded buffer.
    pub truncated: bool,
}

/// Terminal completion event reported by a background shell watcher to the session coordinator.
#[derive(Clone, Debug)]
pub(crate) struct BackgroundShellCompletion {
    pub(crate) command_id: String,
    pub(crate) command: String,
    pub(crate) owner_agent_id: String,
    pub(crate) status: BackgroundShellStatus,
    pub(crate) op_status: OperationStatus,
    pub(crate) exit_code: Option<i32>,
    pub(crate) summary_text: String,
    pub(crate) total_bytes: usize,
    pub(crate) truncated: bool,
    pub(crate) deliver_on_next_turn: bool,
}

/// Coordinator integration hooks attached to [`BackgroundShellRegistry`].
#[async_trait]
pub(crate) trait BackgroundShellHooks: Send + Sync {
    /// Returns `true` when the owning session has begun shutdown.
    fn is_shutting_down(&self) -> bool;

    /// Register a newly started background shell in the coordinator's task registry.
    fn on_registered(
        &self,
        task_id: &str,
        owner_agent_id: &str,
        created_at_ms: u64,
        cancel_token: CancellationToken,
    );

    /// Track the background shell watcher handle so session close awaits full tree termination.
    fn on_spawned_watcher(&self, handle: JoinHandle<()>);

    /// Roll back a reserved background shell registration if process spawn or handoff failed.
    fn on_rollback(&self, task_id: &str);

    /// Report terminal completion, transition task status, and emit inbox/bus notifications.
    async fn on_finished(&self, completion: BackgroundShellCompletion);
}

/// Bounded output slice read from a background shell ring buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutputSlice {
    pub(crate) output: String,
    pub(crate) offset: usize,
    pub(crate) next_offset: usize,
    pub(crate) has_more: bool,
    pub(crate) truncated: bool,
}

enum CaptureMode {
    Foreground {
        head: Vec<u8>,
        tail: VecDeque<u8>,
        head_limit: usize,
        tail_limit: usize,
    },
    Background {
        ring: VecDeque<u8>,
        ring_limit: usize,
        read_cursor: usize,
    },
}

/// Unified stdout+stderr byte capture supporting both foreground head+tail bounding
/// and background ring-buffer streaming across `Ctrl-B` handoff.
pub(crate) struct LiveOutputCapture {
    total: usize,
    mode: CaptureMode,
}

impl LiveOutputCapture {
    /// Create a foreground head+tail capture bounded by `max_output_bytes`.
    pub(crate) fn new_foreground(max_output_bytes: usize) -> Self {
        let budget = max_output_bytes
            .saturating_sub(FOREGROUND_RESULT_RESERVE)
            .max(1024);
        let head_limit = (16 * 1024).min(budget);
        let tail_limit = budget - head_limit;
        Self {
            total: 0,
            mode: CaptureMode::Foreground {
                head: Vec::with_capacity(head_limit),
                tail: VecDeque::with_capacity(tail_limit),
                head_limit,
                tail_limit,
            },
        }
    }

    /// Create a background ring-buffer capture with `ring_limit` byte capacity.
    pub(crate) fn new_background(ring_limit: usize) -> Self {
        let ring_limit = ring_limit.max(1024);
        Self {
            total: 0,
            mode: CaptureMode::Background {
                ring: VecDeque::with_capacity(ring_limit.min(64 * 1024)),
                ring_limit,
                read_cursor: 0,
            },
        }
    }

    /// Append bytes from the child stdout/stderr pipe.
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len());
        match &mut self.mode {
            CaptureMode::Foreground {
                head,
                tail,
                head_limit,
                tail_limit,
            } => {
                let mut rest = bytes;
                if head.len() < *head_limit {
                    let take = (*head_limit - head.len()).min(rest.len());
                    head.extend_from_slice(&rest[..take]);
                    rest = &rest[take..];
                }
                if !rest.is_empty() && *tail_limit > 0 {
                    tail.extend(rest);
                    while tail.len() > *tail_limit {
                        tail.pop_front();
                    }
                }
            }
            CaptureMode::Background {
                ring, ring_limit, ..
            } => {
                if bytes.len() >= *ring_limit {
                    ring.clear();
                    ring.extend(&bytes[bytes.len() - *ring_limit..]);
                } else {
                    ring.extend(bytes);
                    while ring.len() > *ring_limit {
                        ring.pop_front();
                    }
                }
            }
        }
    }

    /// Convert a live foreground capture into a background ring buffer without losing
    /// already-captured bytes or stopping the live pipe reader.
    pub(crate) fn switch_to_background(&mut self, ring_limit: usize) {
        let ring_limit = ring_limit.max(1024);
        let prev = std::mem::replace(
            &mut self.mode,
            CaptureMode::Background {
                ring: VecDeque::new(),
                ring_limit,
                read_cursor: 0,
            },
        );
        match prev {
            CaptureMode::Foreground { head, tail, .. } => {
                let combined_len = head.len() + tail.len();
                let mut ring = VecDeque::with_capacity(combined_len.min(ring_limit));
                let drop_from_head = combined_len.saturating_sub(ring_limit);
                if drop_from_head < head.len() {
                    ring.extend(&head[drop_from_head..]);
                    ring.extend(tail.iter().copied());
                } else {
                    let drop_from_tail = drop_from_head - head.len();
                    ring.extend(tail.iter().skip(drop_from_tail).copied());
                }
                self.mode = CaptureMode::Background {
                    ring,
                    ring_limit,
                    read_cursor: 0,
                };
            }
            bg @ CaptureMode::Background { .. } => {
                self.mode = bg;
            }
        }
    }

    /// Render the foreground `(output, truncated, omitted_bytes)` summary.
    pub(crate) fn finish_foreground(&self) -> (String, bool, usize) {
        let CaptureMode::Foreground {
            head,
            tail,
            head_limit,
            tail_limit,
        } = &self.mode
        else {
            return ("(moved to background)".to_owned(), false, 0);
        };
        let omitted = self.total.saturating_sub(head.len() + tail.len());
        let mut bytes = head.clone();
        bytes.extend(tail.iter().copied());
        let mut text = sanitize_output_bytes(&bytes);
        if text.is_empty() {
            return ("(no output)".to_owned(), omitted > 0, omitted);
        }
        let budget = head_limit.saturating_add(*tail_limit).max(1024);
        if text.len() > budget {
            let mut end = budget;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            return (text, true, omitted);
        }
        (text, omitted > 0, omitted)
    }

    pub(crate) fn total_bytes(&self) -> usize {
        self.total
    }

    pub(crate) fn is_truncated(&self) -> bool {
        match &self.mode {
            CaptureMode::Foreground { head, tail, .. } => {
                self.total > head.len().saturating_add(tail.len())
            }
            CaptureMode::Background { ring, .. } => self.total > ring.len(),
        }
    }

    pub(crate) fn read_incremental(&mut self, max_bytes: usize) -> OutputSlice {
        let total = self.total;
        let CaptureMode::Background {
            ring, read_cursor, ..
        } = &mut self.mode
        else {
            return OutputSlice {
                output: String::new(),
                offset: total,
                next_offset: total,
                has_more: false,
                truncated: false,
            };
        };
        let base_offset = total.saturating_sub(ring.len());
        let gap_truncated = *read_cursor < base_offset;
        let start = (*read_cursor).max(base_offset).min(total);
        let mut slice = slice_ring(ring, total, start, max_bytes);
        slice.truncated = slice.truncated || gap_truncated;
        *read_cursor = slice.next_offset;
        slice
    }

    pub(crate) fn read_tail(&self, tail_bytes: usize, max_bytes: usize) -> OutputSlice {
        let total = self.total;
        let CaptureMode::Background { ring, .. } = &self.mode else {
            return OutputSlice {
                output: String::new(),
                offset: total,
                next_offset: total,
                has_more: false,
                truncated: false,
            };
        };
        let want = tail_bytes.min(max_bytes).min(ring.len());
        let start = total.saturating_sub(want);
        slice_ring(ring, total, start, want)
    }

    pub(crate) fn summary_tail(&self, max_bytes: usize) -> (String, usize, bool) {
        let slice = self.read_tail(max_bytes, max_bytes);
        let text = if slice.output.is_empty() && self.total == 0 {
            "(no output)".to_owned()
        } else {
            slice.output
        };
        (text, self.total, slice.truncated)
    }
}

fn slice_ring(
    ring: &VecDeque<u8>,
    total: usize,
    start_offset: usize,
    max_bytes: usize,
) -> OutputSlice {
    let base_offset = total.saturating_sub(ring.len());
    let truncated = base_offset > 0 || start_offset < base_offset;
    let effective_start = start_offset.max(base_offset).min(total);
    let mut rel_start = effective_start - base_offset;
    let len = ring.len();

    if effective_start > 0 {
        let mut skipped = 0usize;
        while rel_start < len && skipped < 3 && (ring[rel_start] & 0xC0) == 0x80 {
            rel_start += 1;
            skipped += 1;
        }
    }

    if rel_start >= len || max_bytes == 0 {
        let offset = base_offset + rel_start.min(len);
        return OutputSlice {
            output: String::new(),
            offset,
            next_offset: offset,
            has_more: offset < total,
            truncated,
        };
    }

    let mut rel_end = rel_start.saturating_add(max_bytes).min(len);
    if rel_end < len {
        let mut backed = 0usize;
        while rel_end > rel_start && backed < 3 && (ring[rel_end] & 0xC0) == 0x80 {
            rel_end -= 1;
            backed += 1;
        }
        if rel_end == rel_start {
            // Single multi-byte UTF-8 sequence wider than `max_bytes`: advance one codepoint.
            rel_end = (rel_start + 1).min(len);
            while rel_end < len && (ring[rel_end] & 0xC0) == 0x80 {
                rel_end += 1;
            }
        }
    }

    let raw: Vec<u8> = ring
        .iter()
        .skip(rel_start)
        .take(rel_end - rel_start)
        .copied()
        .collect();
    let output = sanitize_output_bytes(&raw);
    let offset = base_offset + rel_start;
    let next_offset = base_offset + rel_end;
    OutputSlice {
        output,
        offset,
        next_offset,
        has_more: next_offset < total,
        truncated,
    }
}

pub(crate) fn sanitize_output_bytes(bytes: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    text.retain(|character| matches!(character, '\n' | '\t') || !character.is_control());
    text
}

struct BackgroundShellRecord {
    info: BackgroundShellInfo,
    owner_agent_id: String,
    is_user_shell: bool,
    capture: Arc<Mutex<LiveOutputCapture>>,
    cancel_token: CancellationToken,
    done_notify: Arc<Notify>,
    stop_requested: bool,
}

#[derive(Default)]
struct RegistryState {
    entries: HashMap<String, BackgroundShellRecord>,
    order: VecDeque<String>,
}

/// Output read outcome returned by [`BackgroundShellRegistry::read_output`].
#[derive(Clone, Debug)]
pub(crate) struct BackgroundReadOutcome {
    pub(crate) info: BackgroundShellInfo,
    pub(crate) slice: OutputSlice,
}

/// Errors produced when stopping a background shell command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StopShellError {
    Unknown(String),
    StoppedBeforeCompletion(CancellationToken, bool),
}

/// Thread-safe per-session registry tracking active and recent background shell commands.
pub(crate) struct BackgroundShellRegistry {
    next_id: AtomicU64,
    state: Mutex<RegistryState>,
    hooks: Mutex<Option<Arc<dyn BackgroundShellHooks>>>,
}

impl Default for BackgroundShellRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundShellRegistry {
    /// Construct an empty background shell registry.
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(0),
            state: Mutex::new(RegistryState::default()),
            hooks: Mutex::new(None),
        }
    }

    /// Attach session coordinator hooks after `SessionCoordinator` construction.
    pub(crate) fn attach_hooks(&self, hooks: Arc<dyn BackgroundShellHooks>) {
        *self.hooks.lock().expect("background shell hooks lock") = Some(hooks);
    }

    fn current_hooks(&self) -> Option<Arc<dyn BackgroundShellHooks>> {
        self.hooks
            .lock()
            .expect("background shell hooks lock")
            .clone()
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        self.current_hooks()
            .is_some_and(|hooks| hooks.is_shutting_down())
    }

    fn allocate_id(&self) -> String {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        format!("cmd-{n}")
    }

    /// Reserve a background shell slot before spawning or handing off a foreground process.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reserve_slot(
        &self,
        command: String,
        workdir: PathBuf,
        sandboxed: bool,
        outside_sandbox: bool,
        started_at_ms: u64,
        capture: Arc<Mutex<LiveOutputCapture>>,
        owner_agent_id: String,
        is_user_shell: bool,
    ) -> Result<(String, CancellationToken), String> {
        if self.is_shutting_down() {
            return Err("session is closing; cannot start background command".to_owned());
        }
        let command_id = {
            let mut state = self.state.lock().expect("background shell registry lock");
            let active_count = state
                .entries
                .values()
                .filter(|record| record.info.status.is_active())
                .count();
            if active_count >= MAX_BACKGROUND_SHELLS {
                return Err(format!(
                    "maximum number of concurrent background commands ({MAX_BACKGROUND_SHELLS}) reached; stop an existing background command first"
                ));
            }
            while state.entries.len() >= MAX_BACKGROUND_SHELLS {
                let oldest_terminal = state.order.iter().position(|id| {
                    state
                        .entries
                        .get(id)
                        .is_some_and(|r| !r.info.status.is_active())
                });
                let Some(idx) = oldest_terminal else {
                    break;
                };
                if let Some(evict_id) = state.order.remove(idx) {
                    state.entries.remove(&evict_id);
                }
            }
            let command_id = self.allocate_id();
            let cancel_token = CancellationToken::new();
            let (bytes_captured, truncated) = {
                let guard = capture.lock().expect("capture lock");
                (guard.total_bytes(), guard.is_truncated())
            };
            let info = BackgroundShellInfo {
                id: command_id.clone(),
                command,
                workdir,
                sandboxed,
                outside_sandbox,
                status: BackgroundShellStatus::Running,
                exit_code: None,
                started_at_ms,
                finished_at_ms: None,
                bytes_captured,
                truncated,
            };
            state.order.push_back(command_id.clone());
            state.entries.insert(
                command_id.clone(),
                BackgroundShellRecord {
                    info,
                    owner_agent_id: owner_agent_id.clone(),
                    is_user_shell,
                    capture,
                    cancel_token: cancel_token.clone(),
                    done_notify: Arc::new(Notify::new()),
                    stop_requested: false,
                },
            );
            (command_id, cancel_token)
        };

        if let Some(hooks) = self.current_hooks() {
            hooks.on_registered(
                &command_id.0,
                &owner_agent_id,
                started_at_ms,
                command_id.1.clone(),
            );
        }
        Ok(command_id)
    }

    /// Roll back a reserved slot when process launch or handoff failed before spawning a watcher.
    pub(crate) fn rollback_reservation(&self, command_id: &str) {
        let notify = {
            let mut state = self.state.lock().expect("background shell registry lock");
            state.order.retain(|id| id != command_id);
            state
                .entries
                .remove(command_id)
                .map(|record| record.done_notify)
        };
        if let Some(notify) = notify {
            notify.notify_waiters();
        }
        if let Some(hooks) = self.current_hooks() {
            hooks.on_rollback(command_id);
        }
    }

    /// Attach a running [`ProcessTree`] and reader task to a reserved slot and start its daemon watcher.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_watcher(
        self: &Arc<Self>,
        command_id: String,
        tree: ProcessTree,
        reader_task: JoinHandle<()>,
        capture: Arc<Mutex<LiveOutputCapture>>,
        timeout: Option<Duration>,
        cancel_token: CancellationToken,
    ) {
        capture
            .lock()
            .expect("capture lock")
            .switch_to_background(DEFAULT_BACKGROUND_BUFFER_BYTES);
        let registry = self.clone();
        let hooks = self.current_hooks();
        let handle = tokio::spawn(async move {
            registry
                .watch_process(
                    command_id,
                    tree,
                    reader_task,
                    capture,
                    timeout,
                    cancel_token,
                )
                .await;
        });
        if let Some(hooks) = hooks {
            hooks.on_spawned_watcher(handle);
        }
    }

    /// Finalize a reserved handoff entry when the foreground process already exited or stopped
    /// in the narrow race window between `trigger_background_handoff` and `CommandRuntime::run`.
    pub(crate) async fn finalize_immediate(
        &self,
        command_id: &str,
        status: BackgroundShellStatus,
        exit_code: Option<i32>,
    ) {
        let finished_at_ms = crate::time::current_time_ms();
        let completion = {
            let mut state = self.state.lock().expect("background shell registry lock");
            let Some(record) = state.entries.get_mut(command_id) else {
                return;
            };
            record
                .capture
                .lock()
                .expect("capture lock")
                .switch_to_background(DEFAULT_BACKGROUND_BUFFER_BYTES);
            let (summary_text, total_bytes, truncated) = record
                .capture
                .lock()
                .expect("capture lock")
                .summary_tail(SUMMARY_TAIL_BYTES);
            record.info.status = status;
            record.info.exit_code = exit_code;
            record.info.finished_at_ms = Some(finished_at_ms);
            record.info.bytes_captured = total_bytes;
            record.info.truncated = truncated;
            record.done_notify.notify_waiters();
            BackgroundShellCompletion {
                command_id: command_id.to_owned(),
                command: record.info.command.clone(),
                owner_agent_id: record.owner_agent_id.clone(),
                status,
                op_status: map_shell_status(status),
                exit_code,
                summary_text,
                total_bytes,
                truncated,
                deliver_on_next_turn: record.stop_requested || record.is_user_shell,
            }
        };
        if let Some(hooks) = self.current_hooks() {
            hooks.on_finished(completion).await;
        }
    }

    async fn watch_process(
        self: Arc<Self>,
        command_id: String,
        mut tree: ProcessTree,
        mut reader_task: JoinHandle<()>,
        capture: Arc<Mutex<LiveOutputCapture>>,
        timeout: Option<Duration>,
        cancel_token: CancellationToken,
    ) {
        enum FinishReason {
            Exited(Option<std::process::ExitStatus>),
            Killed(Option<std::process::ExitStatus>),
            TimedOut(Option<std::process::ExitStatus>),
        }

        let deadline = timeout.map(|d| TokioInstant::now() + d);
        let reason = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                let status = tree.terminate(STOP_GRACE).await.ok();
                FinishReason::Killed(status)
            }
            _ = sleep_until(deadline) => {
                let status = tree.terminate(STOP_GRACE).await.ok();
                FinishReason::TimedOut(status)
            }
            res = tree.wait() => {
                FinishReason::Exited(res.ok())
            }
        };
        let _ = tokio::time::timeout(READER_WAIT, &mut reader_task).await;

        let (final_status, exit_status) = match reason {
            FinishReason::Exited(st) => (BackgroundShellStatus::Exited, st),
            FinishReason::Killed(st) => (BackgroundShellStatus::Killed, st),
            FinishReason::TimedOut(st) => (BackgroundShellStatus::TimedOut, st),
        };
        let (exit_code, _) = exit_status.map_or((None, None), exit_status_code);
        let finished_at_ms = crate::time::current_time_ms();

        let (summary_text, total_bytes, truncated) = capture
            .lock()
            .expect("capture lock")
            .summary_tail(SUMMARY_TAIL_BYTES);

        let completion = {
            let mut state = self.state.lock().expect("background shell registry lock");
            let Some(record) = state.entries.get_mut(&command_id) else {
                return;
            };
            record.info.status = final_status;
            record.info.exit_code = exit_code;
            record.info.finished_at_ms = Some(finished_at_ms);
            record.info.bytes_captured = total_bytes;
            record.info.truncated = truncated;
            record.done_notify.notify_waiters();
            BackgroundShellCompletion {
                command_id: command_id.clone(),
                command: record.info.command.clone(),
                owner_agent_id: record.owner_agent_id.clone(),
                status: final_status,
                op_status: map_shell_status(final_status),
                exit_code,
                summary_text,
                total_bytes,
                truncated,
                deliver_on_next_turn: record.stop_requested || record.is_user_shell,
            }
        };
        if let Some(hooks) = self.current_hooks() {
            hooks.on_finished(completion).await;
        }
    }

    /// Snapshot all tracked background shell entries in creation order.
    pub(crate) fn list(&self) -> Vec<BackgroundShellInfo> {
        self.list_for_owner(None)
    }

    /// Snapshot tracked background shell entries in creation order, optionally
    /// filtered to a single owning agent.
    pub(crate) fn list_for_owner(&self, owner_agent_id: Option<&str>) -> Vec<BackgroundShellInfo> {
        let state = self.state.lock().expect("background shell registry lock");
        state
            .order
            .iter()
            .filter_map(|id| state.entries.get(id))
            .filter(|record| owner_agent_id.is_none_or(|owner| record.owner_agent_id == owner))
            .map(snapshot_record)
            .collect()
    }

    /// Read incremental or tail output from one background shell entry.
    pub(crate) fn read_output(
        &self,
        command_id: &str,
        tail_bytes: Option<usize>,
        max_bytes: usize,
    ) -> Option<BackgroundReadOutcome> {
        let state = self.state.lock().expect("background shell registry lock");
        let record = state.entries.get(command_id)?;
        let slice = {
            let mut capture = record.capture.lock().expect("capture lock");
            match tail_bytes {
                Some(tail) => capture.read_tail(tail, max_bytes),
                None => capture.read_incremental(max_bytes),
            }
        };
        let info = snapshot_record(record);
        Some(BackgroundReadOutcome { info, slice })
    }

    /// Stop one running background shell command and await its terminal status.
    pub(crate) async fn stop(
        &self,
        command_id: &str,
        control: Option<&CallControl>,
    ) -> Result<BackgroundShellInfo, StopShellError> {
        let (cancel_token, done_notify) = {
            let mut state = self.state.lock().expect("background shell registry lock");
            let Some(record) = state.entries.get_mut(command_id) else {
                return Err(StopShellError::Unknown(command_id.to_owned()));
            };
            if !record.info.status.is_active() {
                return Ok(snapshot_record(record));
            }
            record.stop_requested = true;
            (record.cancel_token.clone(), record.done_notify.clone())
        };
        cancel_token.cancel();
        loop {
            let notified = done_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let state = self.state.lock().expect("background shell registry lock");
                let Some(record) = state.entries.get(command_id) else {
                    return Err(StopShellError::Unknown(command_id.to_owned()));
                };
                if !record.info.status.is_active() {
                    return Ok(snapshot_record(record));
                }
            }
            if let Some(ctrl) = control {
                let deadline = ctrl.deadline().map(TokioInstant::from);
                tokio::select! {
                    biased;
                    _ = ctrl.cancellation_token().cancelled() => {
                        return Err(StopShellError::StoppedBeforeCompletion(
                            ctrl.cancellation_token().clone(),
                            ctrl.is_cancelled(),
                        ));
                    }
                    _ = sleep_until(deadline) => {
                        return Err(StopShellError::StoppedBeforeCompletion(
                            ctrl.cancellation_token().clone(),
                            ctrl.is_cancelled(),
                        ));
                    }
                    _ = notified => {}
                }
            } else {
                notified.await;
            }
        }
    }
}

fn snapshot_record(record: &BackgroundShellRecord) -> BackgroundShellInfo {
    let mut info = record.info.clone();
    if info.status.is_active() {
        let capture = record.capture.lock().expect("capture lock");
        info.bytes_captured = capture.total_bytes();
        info.truncated = capture.is_truncated();
    }
    info
}

const fn map_shell_status(status: BackgroundShellStatus) -> OperationStatus {
    match status {
        BackgroundShellStatus::Running => OperationStatus::Running,
        BackgroundShellStatus::Exited => OperationStatus::Completed,
        BackgroundShellStatus::Killed => OperationStatus::Cancelled,
        BackgroundShellStatus::TimedOut => OperationStatus::Deadline,
    }
}

async fn sleep_until(deadline: Option<TokioInstant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// Model-facing [`ToolDefinition`] for `read_command_output`.
pub(crate) fn read_command_output_tool_definition() -> ToolDefinition {
    ToolDefinition::new(
        BuiltinTool::ReadCommandOutput.name(),
        "List tracked background shell commands or read bounded output and status for one command_id.",
        json!({
            "type": "object",
            "properties": {
                "command_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 128,
                    "description": "Background command identifier returned by run_command; omit to list all tracked background commands."
                },
                "tail_bytes": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": DEFAULT_BACKGROUND_BUFFER_BYTES,
                    "description": "Read up to the last N bytes of captured output instead of advancing the incremental read cursor."
                }
            },
            "required": [],
            "additionalProperties": false
        }),
    )
}

/// Model-facing [`ToolDefinition`] for `stop_command`.
pub(crate) fn stop_command_tool_definition() -> ToolDefinition {
    ToolDefinition::new(
        BuiltinTool::StopCommand.name(),
        "Stop a running background shell command and its process tree, returning its final status.",
        json!({
            "type": "object",
            "properties": {
                "command_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 128,
                    "description": "Background command identifier to stop."
                }
            },
            "required": ["command_id"],
            "additionalProperties": false
        }),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadCommandOutputParams {
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    tail_bytes: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopCommandParams {
    command_id: String,
}

/// Read-only inspection tool for background shell commands (`read_command_output`).
pub(crate) struct ReadCommandOutputTool {
    registry: Arc<BackgroundShellRegistry>,
    max_output_bytes: usize,
    reporter: ToolReporter,
}

impl ReadCommandOutputTool {
    pub(crate) fn new(
        registry: Arc<BackgroundShellRegistry>,
        max_output_bytes: usize,
        reporter: ToolReporter,
    ) -> Self {
        Self {
            registry,
            max_output_bytes,
            reporter,
        }
    }
}

#[async_trait]
impl Tool for ReadCommandOutputTool {
    fn definition(&self) -> ToolDefinition {
        read_command_output_tool_definition()
    }

    fn metadata(&self) -> causa::kernel::ToolMetadata {
        managed_tool_metadata(Arc::new(ReadOnlyManagedTool))
    }

    async fn execute(
        &self,
        call: &ToolCallContext,
        control: &CallControl,
        _store: Option<&dyn causa::kernel::ArtifactStore>,
    ) -> ToolResultPayload {
        if call.input.tool_name != BuiltinTool::ReadCommandOutput.name() {
            let output = tool_result(
                call,
                ToolResultStatus::Rejected,
                json!({ "error": "tool name does not match bound capability" }),
            );
            self.reporter.returned(call, output.status.clone());
            return output;
        }
        if control.check().is_err() {
            let status = if control.is_cancelled() {
                ToolResultStatus::Cancelled
            } else {
                ToolResultStatus::TimedOut
            };
            let output = tool_result(
                call,
                status,
                json!({ "error": "operation stopped before obtaining a result" }),
            );
            self.reporter.returned(call, output.status.clone());
            return output;
        }
        let params: ReadCommandOutputParams =
            match serde_json::from_value(call.input.arguments.clone()) {
                Ok(params) => params,
                Err(_) => {
                    let output = tool_result(
                        call,
                        ToolResultStatus::Rejected,
                        json!({ "error": "invalid read_command_output parameters" }),
                    );
                    self.reporter.returned(call, output.status.clone());
                    return output;
                }
            };
        if let Some(id) = &params.command_id
            && (id.is_empty() || id.len() > 128 || id.contains('\0'))
        {
            let output = tool_result(
                call,
                ToolResultStatus::Rejected,
                json!({ "error": "command_id must be a nonempty string of at most 128 bytes without NUL" }),
            );
            self.reporter.returned(call, output.status.clone());
            return output;
        }
        if let Some(tail) = params.tail_bytes
            && (tail == 0 || tail > DEFAULT_BACKGROUND_BUFFER_BYTES)
        {
            let output = tool_result(
                call,
                ToolResultStatus::Rejected,
                json!({ "error": format!("tail_bytes must be between 1 and {DEFAULT_BACKGROUND_BUFFER_BYTES}") }),
            );
            self.reporter.returned(call, output.status.clone());
            return output;
        }
        if params.command_id.is_none() && params.tail_bytes.is_some() {
            let output = tool_result(
                call,
                ToolResultStatus::Rejected,
                json!({ "error": "tail_bytes requires command_id" }),
            );
            self.reporter.returned(call, output.status.clone());
            return output;
        }

        self.reporter.waiting(call);
        self.reporter.running(call);

        let (status, mut content) = match params.command_id {
            None => {
                let items = self.registry.list();
                let active_count = items.iter().filter(|i| i.status.is_active()).count();
                let commands: Vec<Value> = items
                    .into_iter()
                    .map(|info| {
                        json!({
                            "command_id": info.id,
                            "command": info.command,
                            "workdir": info.workdir.display().to_string(),
                            "status": info.status.as_str(),
                            "exit_code": info.exit_code,
                            "sandboxed": info.sandboxed,
                            "outside_sandbox": info.outside_sandbox,
                            "started_at_ms": info.started_at_ms,
                            "finished_at_ms": info.finished_at_ms,
                            "bytes_captured": info.bytes_captured,
                            "truncated": info.truncated,
                        })
                    })
                    .collect();
                (
                    ToolResultStatus::Succeeded,
                    json!({
                        "commands": commands,
                        "active_count": active_count,
                    }),
                )
            }
            Some(command_id) => {
                let budget = self
                    .max_output_bytes
                    .saturating_sub(FOREGROUND_RESULT_RESERVE)
                    .max(1024);
                match self
                    .registry
                    .read_output(&command_id, params.tail_bytes, budget)
                {
                    None => (
                        ToolResultStatus::Rejected,
                        json!({ "error": format!("unknown background command: {command_id}") }),
                    ),
                    Some(outcome) => {
                        let info = outcome.info;
                        let slice = outcome.slice;
                        let mut payload = json!({
                            "command_id": info.id,
                            "command": info.command,
                            "workdir": info.workdir.display().to_string(),
                            "status": info.status.as_str(),
                            "exit_code": info.exit_code,
                            "sandboxed": info.sandboxed,
                            "outside_sandbox": info.outside_sandbox,
                            "bytes_captured": info.bytes_captured,
                            "offset": slice.offset,
                            "next_offset": slice.next_offset,
                            "has_more": slice.has_more,
                            "truncated": info.truncated || slice.truncated,
                            "output": slice.output,
                        });
                        if info.outside_sandbox {
                            payload["outside_sandbox"] = json!(true);
                        }
                        (ToolResultStatus::Succeeded, payload)
                    }
                }
            }
        };

        fit_tool_result(&mut content, self.max_output_bytes);
        let payload = tool_result(call, status, content);
        self.reporter.returned(call, payload.status.clone());
        payload
    }
}

/// Control tool to terminate a running background shell command (`stop_command`).
pub(crate) struct StopCommandTool {
    registry: Arc<BackgroundShellRegistry>,
    reporter: ToolReporter,
}

impl StopCommandTool {
    pub(crate) fn new(registry: Arc<BackgroundShellRegistry>, reporter: ToolReporter) -> Self {
        Self { registry, reporter }
    }
}

#[async_trait]
impl Tool for StopCommandTool {
    fn definition(&self) -> ToolDefinition {
        stop_command_tool_definition()
    }

    fn metadata(&self) -> causa::kernel::ToolMetadata {
        managed_tool_metadata(Arc::new(ReadOnlyManagedTool))
    }

    async fn execute(
        &self,
        call: &ToolCallContext,
        control: &CallControl,
        _store: Option<&dyn causa::kernel::ArtifactStore>,
    ) -> ToolResultPayload {
        if call.input.tool_name != BuiltinTool::StopCommand.name() {
            let output = tool_result(
                call,
                ToolResultStatus::Rejected,
                json!({ "error": "tool name does not match bound capability" }),
            );
            self.reporter.returned(call, output.status.clone());
            return output;
        }
        if control.check().is_err() {
            let status = if control.is_cancelled() {
                ToolResultStatus::Cancelled
            } else {
                ToolResultStatus::TimedOut
            };
            let output = tool_result(
                call,
                status,
                json!({ "error": "operation stopped before obtaining a result" }),
            );
            self.reporter.returned(call, output.status.clone());
            return output;
        }
        let params: StopCommandParams = match serde_json::from_value(call.input.arguments.clone()) {
            Ok(params) => params,
            Err(_) => {
                let output = tool_result(
                    call,
                    ToolResultStatus::Rejected,
                    json!({ "error": "invalid stop_command parameters" }),
                );
                self.reporter.returned(call, output.status.clone());
                return output;
            }
        };
        if params.command_id.is_empty()
            || params.command_id.len() > 128
            || params.command_id.contains('\0')
        {
            let output = tool_result(
                call,
                ToolResultStatus::Rejected,
                json!({ "error": "command_id must be a nonempty string of at most 128 bytes without NUL" }),
            );
            self.reporter.returned(call, output.status.clone());
            return output;
        }

        self.reporter.waiting(call);
        self.reporter.running(call);

        let payload = match self.registry.stop(&params.command_id, Some(control)).await {
            Ok(info) => tool_result(
                call,
                ToolResultStatus::Succeeded,
                json!({
                    "command_id": info.id,
                    "command": info.command,
                    "status": info.status.as_str(),
                    "exit_code": info.exit_code,
                    "sandboxed": info.sandboxed,
                    "outside_sandbox": info.outside_sandbox,
                    "bytes_captured": info.bytes_captured,
                    "truncated": info.truncated,
                }),
            ),
            Err(StopShellError::Unknown(id)) => tool_result(
                call,
                ToolResultStatus::Rejected,
                json!({ "error": format!("unknown background command: {id}") }),
            ),
            Err(StopShellError::StoppedBeforeCompletion(_token, is_cancelled)) => tool_result(
                call,
                if is_cancelled {
                    ToolResultStatus::Cancelled
                } else {
                    ToolResultStatus::TimedOut
                },
                json!({ "error": "operation stopped while waiting for command termination" }),
            ),
        };
        self.reporter.returned(call, payload.status.clone());
        payload
    }
}

fn tool_result(
    call: &ToolCallContext,
    status: ToolResultStatus,
    content: Value,
) -> ToolResultPayload {
    super::execute::result(call, status, content)
}

fn fit_tool_result(content: &mut Value, max_output_bytes: usize) {
    if serde_json::to_vec(content).is_ok_and(|bytes| bytes.len() <= max_output_bytes) {
        return;
    }
    if let Some(original) = content
        .get("output")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
    {
        let mut end = original.len().min(max_output_bytes / 2);
        while !original.is_char_boundary(end) {
            end -= 1;
        }
        content["output"] = json!(&original[..end]);
        content["truncated"] = json!(true);
        if serde_json::to_vec(content).is_ok_and(|bytes| bytes.len() <= max_output_bytes) {
            return;
        }
        content["output"] = json!("(output omitted: result limit)");
    }
}

impl tars_context::ports::RunningShellsReader for BackgroundShellRegistry {
    fn running_shells_for_owner(&self, owner_agent_id: Option<&str>) -> Vec<(String, String)> {
        self.list_for_owner(owner_agent_id)
            .into_iter()
            .filter(|info| info.status == BackgroundShellStatus::Running)
            .map(|info| (info.id, info.command))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::WorkRef;
    use causa::kernel::{BlockId, InvocationId, RoundId, ToolBatch, ToolCallPayload, TurnId};

    fn test_reporter(calls: &[ToolCallContext]) -> ToolReporter {
        let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
        let reporter = ToolReporter::new(
            WorkRef {
                conversation_id: "bg-shell-tests".into(),
                turn_id: turn_id.clone(),
            },
            tokio::sync::broadcast::channel(32).0,
        );
        reporter.batch_ready(
            &InvocationId {
                turn_id,
                round_id: RoundId(0),
            },
            &ToolBatch::new(calls.to_vec()).unwrap(),
        );
        reporter
    }

    #[test]
    fn live_output_capture_switches_to_ring_buffer_and_slices_utf8_incrementally() {
        let mut capture = LiveOutputCapture::new_foreground(64 * 1024);
        capture.push(b"hello ");
        capture.push("世界🚀".as_bytes());
        capture.switch_to_background(128);

        let first = capture.read_incremental(8);
        assert_eq!(first.output, "hello ");
        assert_eq!(first.offset, 0);
        assert!(first.has_more);

        let second = capture.read_incremental(64);
        assert_eq!(second.output, "世界🚀");
        assert!(!second.has_more);

        let tail = capture.read_tail(4, 64);
        assert_eq!(tail.output, "🚀");

        // Overflow the 1024-byte minimum ring buffer and verify truncation flag + base offset alignment.
        capture.push(&vec![b'x'; 1200]);
        assert!(capture.is_truncated());
        let after_overflow = capture.read_incremental(2048);
        assert!(after_overflow.truncated);
        assert_eq!(after_overflow.output.len(), 1024);
    }

    #[test]
    fn registry_enforces_capacity_and_evicts_oldest_terminal_entry() {
        let registry = BackgroundShellRegistry::new();
        let mut tokens = Vec::new();
        for i in 0..MAX_BACKGROUND_SHELLS {
            let capture = Arc::new(Mutex::new(LiveOutputCapture::new_background(4096)));
            let (id, tok) = registry
                .reserve_slot(
                    format!("cmd {i}"),
                    PathBuf::from("."),
                    true,
                    false,
                    100 + i as u64,
                    capture,
                    "main".into(),
                    false,
                )
                .unwrap();
            tokens.push((id, tok));
        }

        // 9th active shell is rejected when all 8 are Running.
        let capture = Arc::new(Mutex::new(LiveOutputCapture::new_background(4096)));
        let err = registry
            .reserve_slot(
                "overflow".into(),
                PathBuf::from("."),
                true,
                false,
                200,
                capture,
                "main".into(),
                false,
            )
            .unwrap_err();
        assert!(err.contains("maximum number"), "{err}");

        // Mark first entry terminal, then 9th succeeds and evicts the oldest terminal entry.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(registry.finalize_immediate(
            &tokens[0].0,
            BackgroundShellStatus::Exited,
            Some(0),
        ));
        let capture = Arc::new(Mutex::new(LiveOutputCapture::new_background(4096)));
        let (ninth_id, _) = registry
            .reserve_slot(
                "ninth".into(),
                PathBuf::from("."),
                true,
                false,
                201,
                capture,
                "main".into(),
                false,
            )
            .unwrap();
        let list = registry.list();
        assert_eq!(list.len(), MAX_BACKGROUND_SHELLS);
        assert!(!list.iter().any(|info| info.id == tokens[0].0));
        assert!(list.iter().any(|info| info.id == ninth_id));
    }

    #[tokio::test]
    async fn read_and_stop_tools_validate_arguments_and_unknown_ids() {
        let registry = Arc::new(BackgroundShellRegistry::new());
        let c1 = ToolCallContext::new(
            BlockId::new(uuid::Uuid::now_v7()),
            ToolCallPayload::new("read_command_output", json!({ "tail_bytes": 10 })),
        );
        let c2 = ToolCallContext::new(
            BlockId::new(uuid::Uuid::now_v7()),
            ToolCallPayload::new("read_command_output", json!({ "command_id": "missing" })),
        );
        let c3 = ToolCallContext::new(
            BlockId::new(uuid::Uuid::now_v7()),
            ToolCallPayload::new("stop_command", json!({ "command_id": "missing" })),
        );
        let reporter = test_reporter(&[c1.clone(), c2.clone(), c3.clone()]);
        let read_tool = ReadCommandOutputTool::new(registry.clone(), 64 * 1024, reporter.clone());
        let stop_tool = StopCommandTool::new(registry, reporter);

        let control = CallControl::new(CancellationToken::new(), None);
        let r1 = read_tool.execute(&c1, &control, None).await;
        assert_eq!(r1.status, ToolResultStatus::Rejected);
        let r2 = read_tool.execute(&c2, &control, None).await;
        assert_eq!(r2.status, ToolResultStatus::Rejected);
        let r3 = stop_tool.execute(&c3, &control, None).await;
        assert_eq!(r3.status, ToolResultStatus::Rejected);
    }
}
