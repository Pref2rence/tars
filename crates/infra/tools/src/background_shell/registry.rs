//! Session-scoped background shell process registry and watcher tasks.

use super::capture::{DEFAULT_BACKGROUND_BUFFER_BYTES, LiveOutputCapture, OutputSlice};
use async_trait::async_trait;
use causa::kernel::{CallControl, CancellationToken};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tars_execution::events::OperationStatus;
use tars_kernel::time::current_time_ms;
use tars_sandbox::{ProcessTree, exit_status_code};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant as TokioInstant;

/// Maximum number of active or retained background shell commands tracked per session.
pub const MAX_BACKGROUND_SHELLS: usize = 8;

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
pub struct BackgroundShellCompletion {
    /// Stable background command identifier.
    pub command_id: String,
    /// Shell command string.
    pub command: String,
    /// Owning agent identifier within the session.
    pub owner_agent_id: String,
    /// Terminal lifecycle status.
    pub status: BackgroundShellStatus,
    /// Operation status mapped for session progress events.
    pub op_status: OperationStatus,
    /// Process exit code when available.
    pub exit_code: Option<i32>,
    /// Sanitized tail snippet rendered for completion notifications.
    pub summary_text: String,
    /// Total bytes emitted across stdout and stderr.
    pub total_bytes: usize,
    /// Whether older bytes were evicted from the bounded buffer.
    pub truncated: bool,
    /// Whether notification delivery should occur on the next turn.
    pub deliver_on_next_turn: bool,
}

/// Coordinator integration hooks attached to [`BackgroundShellRegistry`].
#[async_trait]
pub trait BackgroundShellHooks: Send + Sync {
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
pub struct BackgroundReadOutcome {
    /// Command metadata snapshot at the time of read.
    pub info: BackgroundShellInfo,
    /// Bounded UTF-8 output slice read from the capture ring.
    pub slice: OutputSlice,
}

/// Errors produced when stopping a background shell command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopShellError {
    /// Requested command identifier is not tracked by this registry.
    Unknown(String),
    /// Caller's cancellation token or deadline elapsed before termination completed.
    StoppedBeforeCompletion(CancellationToken, bool),
}

/// Thread-safe per-session registry tracking active and recent background shell commands.
pub struct BackgroundShellRegistry {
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
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(0),
            state: Mutex::new(RegistryState::default()),
            hooks: Mutex::new(None),
        }
    }

    /// Attach session coordinator hooks after coordinator construction.
    pub fn attach_hooks(&self, hooks: Arc<dyn BackgroundShellHooks>) {
        *self.hooks.lock().expect("background shell hooks lock") = Some(hooks);
    }

    fn current_hooks(&self) -> Option<Arc<dyn BackgroundShellHooks>> {
        self.hooks
            .lock()
            .expect("background shell hooks lock")
            .clone()
    }

    /// Return `true` when attached coordinator hooks signal session shutdown.
    pub fn is_shutting_down(&self) -> bool {
        self.current_hooks()
            .is_some_and(|hooks| hooks.is_shutting_down())
    }

    fn allocate_id(&self) -> String {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        format!("cmd-{n}")
    }

    /// Reserve a background shell slot before spawning or handing off a foreground process.
    #[allow(clippy::too_many_arguments)]
    pub fn reserve_slot(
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
    pub fn rollback_reservation(&self, command_id: &str) {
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
    pub fn start_watcher(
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
    /// in the narrow race window between handoff trigger and foreground wait.
    pub async fn finalize_immediate(
        &self,
        command_id: &str,
        status: BackgroundShellStatus,
        exit_code: Option<i32>,
    ) {
        let finished_at_ms = current_time_ms();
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
        let finished_at_ms = current_time_ms();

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
    pub fn list(&self) -> Vec<BackgroundShellInfo> {
        self.list_for_owner(None)
    }

    /// Snapshot tracked background shell entries in creation order, optionally
    /// filtered to a single owning agent.
    pub fn list_for_owner(&self, owner_agent_id: Option<&str>) -> Vec<BackgroundShellInfo> {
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
    pub fn read_output(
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
    pub async fn stop(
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

impl tars_context::ports::RunningShellsReader for BackgroundShellRegistry {
    fn running_shells_for_owner(&self, owner_agent_id: Option<&str>) -> Vec<(String, String)> {
        self.list_for_owner(owner_agent_id)
            .into_iter()
            .filter(|info| info.status == BackgroundShellStatus::Running)
            .map(|info| (info.id, info.command))
            .collect()
    }
}
