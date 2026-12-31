//! Sandboxed command execution runtime (`run_command`) and background handoff.

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;

use crate::background_shell::{
    BackgroundShellRegistry, BackgroundShellStatus, DEFAULT_BACKGROUND_BUFFER_BYTES,
    LiveOutputCapture,
};
use crate::lifecycle::ExecutionGrant;
use crate::parameters::CommandParams;
use crate::protected::project_storage_path;
use crate::workspace::Workspace;
use causa::kernel::{CallControl, CancellationToken, ToolResultStatus};
use serde_json::{Value, json};
#[cfg(not(windows))]
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tars_kernel::definition::{CommandNetwork, CommandSettings};
use tars_kernel::time::current_time_ms;
use tars_sandbox::{
    BackendId, Launch, LazySandbox, NetworkAccess, ProcessTree, ReadScope, SandboxPolicy,
    SandboxStatus, exit_status_code,
};
#[cfg(any(test, feature = "test-support"))]
use tars_sandbox::{Sandbox, SandboxUnavailable};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant as TokioInstant;

const STOP_GRACE: Duration = Duration::from_secs(1);
const READER_WAIT: Duration = Duration::from_secs(2);
const CLEANUP_RESERVE: Duration = Duration::from_secs(4);

/// Keep the command's own timeout earlier than the session's work deadline so
/// its TERM/KILL and reader cleanup finish before the executor drops it.
pub fn bounded_timeout(deadline: Option<std::time::Instant>, requested: Duration) -> Duration {
    let Some(deadline) = deadline else {
        return requested.max(Duration::from_millis(100));
    };
    let remaining = deadline
        .saturating_duration_since(std::time::Instant::now())
        .saturating_sub(CLEANUP_RESERVE);
    requested.min(remaining).max(Duration::from_millis(100))
}

/// Why binding the command tool failed before a session could open.
#[derive(Debug, thiserror::Error)]
pub enum CommandBindError {
    /// The workspace root could not be resolved.
    #[error("could not resolve the command workspace: {0}")]
    Workspace(std::io::Error),
    /// The per-session temporary directory could not be created.
    #[error("could not create the command temporary directory: {0}")]
    Temporary(std::io::Error),
}

/// A validated command ready for execution.
#[derive(Debug)]
pub struct PreparedCommand {
    /// Raw shell script/command line passed to `/bin/bash -c` (Unix) or PowerShell `-Command` (Windows).
    pub command: String,
    /// Canonical working directory within the workspace.
    pub workdir: PathBuf,
    /// Effective timeout in seconds after applying defaults.
    pub timeout_secs: u64,
    /// Explicit timeout override requested by the caller, if any.
    pub explicit_timeout_secs: Option<u64>,
    /// Computed sandbox policy when running inside the sandbox.
    pub policy: Option<SandboxPolicy>,
    /// Whether this call requested unconfined execution outside the sandbox.
    pub outside_sandbox: bool,
    /// Whether the command should immediately start detached in the background.
    pub background: bool,
}

/// Optional handoff target allowing an in-flight foreground command to be moved to background via `Ctrl-B`.
#[derive(Clone)]
pub struct CommandHandoffContext {
    /// Session registry tracking backgrounded commands.
    pub registry: Arc<BackgroundShellRegistry>,
    /// Owning agent identifier within the session.
    pub owner_agent_id: String,
    /// Whether the command was launched directly via user shell input.
    pub is_user_shell: bool,
}

struct ActiveForegroundCommand {
    command: String,
    workdir: PathBuf,
    sandboxed: bool,
    outside_sandbox: bool,
    started_at_ms: u64,
    capture: Arc<Mutex<LiveOutputCapture>>,
    owner_agent_id: String,
    is_user_shell: bool,
    trigger: oneshot::Sender<(String, CancellationToken)>,
}

/// The result of one command attempt, including bounded output.
#[derive(Debug)]
pub struct CommandExecution {
    /// Terminal execution status mapped to the model tool result.
    pub status: ToolResultStatus,
    /// Structured JSON payload serialized into the tool result.
    pub content: Value,
}

/// Session-owned command resources: one probe, one private temp directory and
/// one command permit.
pub struct CommandRuntime {
    settings: CommandSettings,
    sandbox: LazySandbox,
    root: PathBuf,
    temp: PathBuf,
    storage: Option<PathBuf>,
    _temp_dir: tempfile::TempDir,
    gate: Arc<Semaphore>,
    active_foreground: Mutex<Option<ActiveForegroundCommand>>,
    #[cfg(any(test, feature = "test-support"))]
    check_count: std::sync::atomic::AtomicUsize,
}

impl CommandRuntime {
    /// Bind a command runtime for `workspace_root`, deferring the platform
    /// sandbox probe until the first command check or launch.
    pub fn bind(
        workspace_root: &Path,
        settings: CommandSettings,
        storage: Option<PathBuf>,
    ) -> Result<Arc<Self>, CommandBindError> {
        let root = std::fs::canonicalize(workspace_root).map_err(CommandBindError::Workspace)?;
        Self::build(root, settings, LazySandbox::platform(), storage)
    }

    /// Bind a command runtime reusing a shared [`LazySandbox`] handle.
    pub fn bind_with_shared_sandbox(
        workspace_root: &Path,
        settings: CommandSettings,
        sandbox: LazySandbox,
        storage: Option<PathBuf>,
    ) -> Result<Arc<Self>, CommandBindError> {
        let root = std::fs::canonicalize(workspace_root).map_err(CommandBindError::Workspace)?;
        Self::build(root, settings, sandbox, storage)
    }

    /// Bind a command runtime using an injected sandbox probe result (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn bind_with_sandbox(
        workspace_root: &Path,
        settings: CommandSettings,
        sandbox: Result<Sandbox, SandboxUnavailable>,
        storage: Option<PathBuf>,
    ) -> Result<Arc<Self>, CommandBindError> {
        let root = std::fs::canonicalize(workspace_root).map_err(CommandBindError::Workspace)?;
        Self::build(
            root,
            settings,
            LazySandbox::from_result(sandbox.map(Arc::new)),
            storage,
        )
    }

    /// Share the lazy sandbox handle with sibling runtimes in the same session.
    pub fn shared_sandbox(&self) -> LazySandbox {
        self.sandbox.clone()
    }

    fn build(
        root: PathBuf,
        settings: CommandSettings,
        sandbox: LazySandbox,
        storage: Option<PathBuf>,
    ) -> Result<Arc<Self>, CommandBindError> {
        let temp_dir = tempfile::tempdir().map_err(CommandBindError::Temporary)?;
        let temp = std::fs::canonicalize(temp_dir.path()).map_err(CommandBindError::Temporary)?;
        let storage = storage.map(|path| project_storage_path(&path));
        Ok(Arc::new(Self {
            settings,
            sandbox,
            root,
            temp,
            storage,
            _temp_dir: temp_dir,
            gate: Arc::new(Semaphore::new(1)),
            active_foreground: Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            check_count: std::sync::atomic::AtomicUsize::new(0),
        }))
    }

    /// Number of [`Self::check`] invocations observed on this runtime (tests only).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub fn check_count(&self) -> usize {
        self.check_count.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Why this platform cannot host a command runtime, if it has no backend.
    pub fn unavailable_platform(&self) -> Option<String> {
        match self.sandbox.status() {
            SandboxStatus::Unavailable(error) if error.backend == BackendId::UNAVAILABLE => {
                Some(format!(
                    "the command tool requires a platform sandbox backend; {} has none: {error}",
                    std::env::consts::OS
                ))
            }
            _ => None,
        }
    }

    /// The current or static platform sandbox status for this runtime.
    pub fn sandbox_status(&self) -> SandboxStatus {
        self.sandbox.status()
    }

    /// Build the default sandbox policy used when executing inside the sandbox.
    pub fn policy(&self) -> Result<SandboxPolicy, String> {
        let storage_wraps_root = self
            .storage
            .as_ref()
            .is_some_and(|storage| self.root.starts_with(storage));
        let read_roots = vec![self.root.clone(), self.temp.clone()];
        let write_roots = if storage_wraps_root {
            vec![self.temp.clone()]
        } else {
            vec![self.root.clone(), self.temp.clone()]
        };
        let network = match self.settings.network {
            CommandNetwork::None => NetworkAccess::None,
            CommandNetwork::Open => NetworkAccess::Open,
        };
        let mut policy = SandboxPolicy::new(read_roots, write_roots)
            .and_then(|policy| policy.with_git_metadata_protection(&self.root))
            .map_err(|error| error.to_string())?
            .with_read_scope(ReadScope::Host)
            .with_network(network);
        if !storage_wraps_root {
            policy = policy
                .with_protected_read_only_path(&self.root, self.root.join(".tars"))
                .map_err(|error| error.to_string())?;
        }
        // Records of other sessions may contain pasted secrets; an external
        // store stays unreadable unless it overlaps a writable root, while an
        // in-workspace store stays read-only so commands cannot forge records.
        if let Some(storage) = &self.storage {
            if storage.starts_with(&self.root) && storage != &self.root {
                policy = policy
                    .with_protected_read_only_path(&self.root, storage)
                    .map_err(|error| error.to_string())?;
            } else if !overlaps(storage, &self.root) && !overlaps(storage, &self.temp) {
                policy = policy
                    .with_denied_path(storage)
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(policy)
    }

    /// Validate parameters and assemble a [`PreparedCommand`] before execution.
    pub fn check(&self, params: &CommandParams) -> Result<PreparedCommand, String> {
        #[cfg(any(test, feature = "test-support"))]
        self.check_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let timeout_secs = params
            .timeout_secs
            .unwrap_or(self.settings.default_timeout_secs);
        if timeout_secs == 0 || timeout_secs > self.settings.max_timeout_secs {
            return Err(format!(
                "timeout_secs must be between 1 and {}",
                self.settings.max_timeout_secs
            ));
        }
        let outside_sandbox = params.outside_sandbox == Some(true);
        if outside_sandbox && params.outside_justification().is_none() {
            return Err(
                "outside_sandbox requires a nonempty justification of at most 1 KiB without NUL"
                    .into(),
            );
        }
        let workdir = self.resolve_workdir(params.workdir.as_deref())?;
        let sandbox = self
            .sandbox
            .get_or_probe()
            .map_err(|error| error.to_string())?;
        let policy = if outside_sandbox {
            None
        } else {
            let policy = self.policy()?;
            sandbox
                .report()
                .check(&policy)
                .map_err(|error| error.to_string())?;
            Some(policy)
        };
        Ok(PreparedCommand {
            command: params.command.clone(),
            workdir,
            timeout_secs,
            explicit_timeout_secs: params.timeout_secs,
            policy,
            outside_sandbox,
            background: params.background == Some(true),
        })
    }

    fn resolve_workdir(&self, workdir: Option<&str>) -> Result<PathBuf, String> {
        let components = match workdir {
            None | Some("") => Vec::new(),
            Some(path) => Workspace::components(path).map_err(|error| error.to_string())?,
        };
        let candidate = components
            .iter()
            .fold(self.root.clone(), |path, name| path.join(name));
        let canonical = std::fs::canonicalize(&candidate)
            .map_err(|error| format!("command working directory is unavailable: {error}"))?;
        if !canonical.starts_with(&self.root) || !canonical.is_dir() {
            return Err("command working directory escapes the workspace".into());
        }
        Ok(canonical)
    }

    /// Acquire the single-command execution permit, respecting cancellation and deadline.
    pub async fn acquire(&self, control: &CallControl) -> Option<OwnedSemaphorePermit> {
        let deadline = control.deadline().map(TokioInstant::from);
        tokio::select! {
            biased;
            _ = control.cancellation_token().cancelled() => None,
            _ = sleep_until(deadline) => None,
            permit = self.gate.clone().acquire_owned() => permit.ok(),
        }
    }

    /// Move an in-flight foreground command into the background shell registry.
    pub fn trigger_background_handoff(
        &self,
        registry: &Arc<BackgroundShellRegistry>,
    ) -> Result<Option<String>, String> {
        let active = {
            self.active_foreground
                .lock()
                .expect("active foreground command lock")
                .take()
        };
        let Some(active) = active else {
            return Ok(None);
        };
        let reserved = registry.reserve_slot(
            active.command.clone(),
            active.workdir.clone(),
            active.sandboxed,
            active.outside_sandbox,
            active.started_at_ms,
            active.capture.clone(),
            active.owner_agent_id.clone(),
            active.is_user_shell,
        );
        let (command_id, cancel_token) = match reserved {
            Ok(pair) => pair,
            Err(err) => {
                // Restore the foreground slot so the running command remains eligible for later retry.
                let mut slot = self
                    .active_foreground
                    .lock()
                    .expect("active foreground command lock");
                if slot.is_none() {
                    *slot = Some(active);
                }
                return Err(err);
            }
        };
        if active
            .trigger
            .send((command_id.clone(), cancel_token))
            .is_err()
        {
            registry.rollback_reservation(&command_id);
            return Ok(None);
        }
        Ok(Some(command_id))
    }

    fn spawn_process(
        &self,
        prepared: &PreparedCommand,
        grant: ExecutionGrant,
        capture: Arc<Mutex<LiveOutputCapture>>,
    ) -> Result<(ProcessTree, JoinHandle<()>), CommandExecution> {
        if prepared.outside_sandbox && !grant.allow_outside_sandbox {
            return Err(rejected("outside-sandbox execution was not granted"));
        }
        let sandbox = match self.sandbox.get_or_probe() {
            Ok(sandbox) => sandbox,
            Err(error) => return Err(rejected(error.to_string())),
        };
        #[cfg(not(windows))]
        let mut launch = Launch::new("/bin/bash")
            .arg("-c")
            .arg(&prepared.command)
            .current_dir(&prepared.workdir);
        #[cfg(not(windows))]
        {
            for name in ["PATH", "HOME", "LANG"] {
                if let Some(value) = std::env::var_os(name) {
                    launch = launch.env(name, value);
                }
            }
            launch = launch
                .env("TMPDIR", self.temp.as_os_str())
                .env("TERM", "dumb")
                .env("NO_COLOR", "1");
        }
        #[cfg(windows)]
        let mut launch = {
            let Some(powershell) = resolve_windows_powershell() else {
                return Err(rejected(
                    "could not locate PowerShell (pwsh.exe or powershell.exe)",
                ));
            };
            Launch::new(powershell)
                .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
                .arg(&prepared.command)
                .current_dir(&prepared.workdir)
        };
        #[cfg(windows)]
        {
            for name in ["PATH", "LANG", "SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"] {
                if let Some(value) = std::env::var_os(name) {
                    launch = launch.env(name, value);
                }
            }
            launch = launch
                .env("HOME", self.temp.as_os_str())
                .env("USERPROFILE", self.temp.as_os_str())
                // MXC requires LOCALAPPDATA to be present when inheritDefaultEnv is false;
                // keep it inside the sandbox temp directory rather than the host profile.
                .env("LOCALAPPDATA", self.temp.as_os_str())
                .env("TEMP", self.temp.as_os_str())
                .env("TMP", self.temp.as_os_str())
                .env("TMPDIR", self.temp.as_os_str())
                .env("TERM", "dumb")
                .env("NO_COLOR", "1");
        }
        let wrapped = if prepared.outside_sandbox {
            sandbox.unconfined(launch)
        } else {
            let Some(policy) = &prepared.policy else {
                return Err(rejected("command sandbox policy is missing"));
            };
            sandbox.wrap(policy, launch)
        };
        let mut wrapped = match wrapped {
            Ok(command) => command,
            Err(error) => return Err(rejected(error.to_string())),
        };
        #[cfg(not(windows))]
        {
            let (reader, writer) = match std::io::pipe() {
                Ok(pair) => pair,
                Err(error) => {
                    return Err(failed(format!(
                        "could not create command output pipe: {error}"
                    )));
                }
            };
            let stderr = match writer.try_clone() {
                Ok(writer) => writer,
                Err(error) => {
                    return Err(failed(format!(
                        "could not clone command output pipe: {error}"
                    )));
                }
            };
            wrapped
                .stdin(Stdio::null())
                .stdout(Stdio::from(writer))
                .stderr(Stdio::from(stderr));
            let tree = match wrapped.spawn() {
                Ok(tree) => tree,
                Err(error) => return Err(failed(format!("could not start command: {error}"))),
            };
            let reader_task = tokio::task::spawn_blocking(move || {
                let mut reader = reader;
                let mut buffer = [0_u8; 8192];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => capture.lock().unwrap().push(&buffer[..count]),
                        Err(_) => break,
                    }
                }
            });
            Ok((tree, reader_task))
        }
        #[cfg(windows)]
        {
            if !prepared.outside_sandbox {
                wrapped.merge_output();
            }
            wrapped
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut tree = match wrapped.spawn() {
                Ok(tree) => tree,
                Err(error) => return Err(failed(format!("could not start command: {error}"))),
            };
            let stdout = tree.take_stdout();
            let stderr = tree.take_stderr();
            let reader_task = tokio::spawn(async move {
                async fn drain_pipe<R>(mut pipe: R, capture: Arc<Mutex<LiveOutputCapture>>)
                where
                    R: tokio::io::AsyncRead + Unpin + Send + 'static,
                {
                    use tokio::io::AsyncReadExt;
                    let mut buffer = [0_u8; 8192];
                    loop {
                        match pipe.read(&mut buffer).await {
                            Ok(0) => break,
                            Ok(count) => capture.lock().unwrap().push(&buffer[..count]),
                            Err(_) => break,
                        }
                    }
                }
                let out_task = stdout.map(|pipe| tokio::spawn(drain_pipe(pipe, capture.clone())));
                let err_task = stderr.map(|pipe| tokio::spawn(drain_pipe(pipe, capture)));
                if let Some(task) = out_task {
                    let _ = task.await;
                }
                if let Some(task) = err_task {
                    let _ = task.await;
                }
            });
            Ok((tree, reader_task))
        }
    }

    /// Spawn a prepared command directly in the background shell registry.
    pub fn spawn_background(
        &self,
        prepared: &PreparedCommand,
        grant: ExecutionGrant,
        registry: &Arc<BackgroundShellRegistry>,
        owner_agent_id: &str,
    ) -> CommandExecution {
        if prepared.outside_sandbox && !grant.allow_outside_sandbox {
            return rejected("outside-sandbox execution was not granted");
        }
        if let Err(error) = self.sandbox.get_or_probe() {
            return rejected(error.to_string());
        }
        let capture = Arc::new(Mutex::new(LiveOutputCapture::new_background(
            DEFAULT_BACKGROUND_BUFFER_BYTES,
        )));
        let started_at_ms = current_time_ms();
        let (command_id, cancel_token) = match registry.reserve_slot(
            prepared.command.clone(),
            prepared.workdir.clone(),
            !prepared.outside_sandbox,
            prepared.outside_sandbox,
            started_at_ms,
            capture.clone(),
            owner_agent_id.to_owned(),
            false,
        ) {
            Ok(pair) => pair,
            Err(error) => return rejected(error),
        };
        let (tree, reader_task) = match self.spawn_process(prepared, grant, capture.clone()) {
            Ok(pair) => pair,
            Err(exec) => {
                registry.rollback_reservation(&command_id);
                return exec;
            }
        };
        let timeout = prepared.explicit_timeout_secs.map(Duration::from_secs);
        registry.start_watcher(
            command_id.clone(),
            tree,
            reader_task,
            capture,
            timeout,
            cancel_token,
        );
        let mut content = json!({
            "command_id": command_id,
            "status": "running",
            "command": prepared.command,
            "sandboxed": !prepared.outside_sandbox,
        });
        if prepared.outside_sandbox {
            content["outside_sandbox"] = json!(true);
        }
        CommandExecution {
            status: ToolResultStatus::Succeeded,
            content,
        }
    }

    /// Run a prepared command in the foreground with optional `Ctrl-B` background handoff.
    pub async fn run(
        &self,
        prepared: &PreparedCommand,
        grant: ExecutionGrant,
        permit: OwnedSemaphorePermit,
        control: &CallControl,
        max_output_bytes: usize,
        handoff: Option<CommandHandoffContext>,
    ) -> CommandExecution {
        let capture = Arc::new(Mutex::new(LiveOutputCapture::new_foreground(
            max_output_bytes,
        )));
        let (mut tree, mut reader_task) = match self.spawn_process(prepared, grant, capture.clone())
        {
            Ok(pair) => pair,
            Err(exec) => return exec,
        };
        let started = Instant::now();
        let started_at_ms = current_time_ms();
        let mut handoff_rx = handoff.as_ref().map(|ctx| {
            let (tx, rx) = oneshot::channel();
            *self
                .active_foreground
                .lock()
                .expect("active foreground command lock") = Some(ActiveForegroundCommand {
                command: prepared.command.clone(),
                workdir: prepared.workdir.clone(),
                sandboxed: !prepared.outside_sandbox,
                outside_sandbox: prepared.outside_sandbox,
                started_at_ms,
                capture: capture.clone(),
                owner_agent_id: ctx.owner_agent_id.clone(),
                is_user_shell: ctx.is_user_shell,
                trigger: tx,
            });
            rx
        });
        let _active_guard = ActiveForegroundGuard {
            slot: &self.active_foreground,
        };
        let deadline = control.deadline().map(TokioInstant::from);
        let mut stopped = None;
        let mut status = None;
        let mut wait_error = None;
        let mut handoff_triggered: Option<(String, CancellationToken)> = None;
        tokio::select! {
            biased;
            Ok(msg) = recv_handoff(&mut handoff_rx) => {
                handoff_triggered = Some(msg);
            }
            _ = control.cancellation_token().cancelled() => {
                stopped = Some(if control.is_cancelled() {
                    CommandStop::Cancelled
                } else {
                    CommandStop::TimedOut
                });
            }
            _ = sleep_until(deadline) => {
                stopped = Some(if control.is_cancelled() {
                    CommandStop::Cancelled
                } else {
                    CommandStop::TimedOut
                });
            }
            result = tree.wait() => {
                match result {
                    Ok(value) => status = Some(value),
                    Err(error) => wait_error = Some(error.to_string()),
                }
            }
        }
        let slot_still_held = self
            .active_foreground
            .lock()
            .expect("active foreground command lock")
            .take()
            .is_some();

        if let Some((command_id, cancel_token)) = handoff_triggered
            && let Some(ctx) = handoff
        {
            drop(permit);
            let timeout = prepared.explicit_timeout_secs.map(Duration::from_secs);
            ctx.registry.start_watcher(
                command_id.clone(),
                tree,
                reader_task,
                capture,
                timeout,
                cancel_token,
            );
            return backgrounded_execution(&command_id, prepared);
        }

        if !slot_still_held
            && let Some(rx) = handoff_rx.as_mut()
            && let Ok((command_id, _cancel_token)) = rx.try_recv()
            && let Some(ctx) = handoff
        {
            drop(permit);
            if stopped.is_some() {
                status = tree.terminate(STOP_GRACE).await.ok();
            }
            let _ = tokio::time::timeout(READER_WAIT, reader_task).await;
            let (exit_code, _) = status.map_or((None, None), exit_status_code);
            let final_status = match stopped {
                Some(CommandStop::TimedOut) => BackgroundShellStatus::TimedOut,
                Some(CommandStop::Cancelled) => BackgroundShellStatus::Killed,
                None => BackgroundShellStatus::Exited,
            };
            ctx.registry
                .finalize_immediate(&command_id, final_status, exit_code)
                .await;
            return backgrounded_execution(&command_id, prepared);
        }
        drop(handoff_rx);

        if stopped.is_some() {
            status = tree.terminate(STOP_GRACE).await.ok();
        }
        // The pipe closes only when the direct child and its group exit; an
        // escaped descendant can hold it open. The capture stays bounded and
        // the detached reader is a documented residual.
        let _ = tokio::time::timeout(READER_WAIT, &mut reader_task).await;
        if let Some(error) = wait_error {
            return failed(format!("command wait failed: {error}"));
        }
        let wall_time_ms = started.elapsed().as_millis() as u64;
        let (output, truncated, omitted_bytes) = capture.lock().unwrap().finish_foreground();
        let (exit_code, signal) = status.map_or((None, None), exit_status_code);
        let mut content = json!({
            "exit_code": exit_code,
            "output": output,
            "truncated": truncated,
            "omitted_bytes": omitted_bytes,
            "wall_time_ms": wall_time_ms,
        });
        if let Some(signal) = signal {
            content["signal"] = json!(signal);
        }
        if prepared.outside_sandbox {
            content["outside_sandbox"] = json!(true);
        }
        let status = match stopped {
            Some(stop) => {
                content["may_have_partially_executed"] = json!(true);
                match stop {
                    CommandStop::TimedOut => ToolResultStatus::TimedOut,
                    CommandStop::Cancelled => ToolResultStatus::Cancelled,
                }
            }
            None => ToolResultStatus::Succeeded,
        };
        fit_command_result(&mut content, max_output_bytes);
        CommandExecution { status, content }
    }
}

struct ActiveForegroundGuard<'a> {
    slot: &'a Mutex<Option<ActiveForegroundCommand>>,
}

impl Drop for ActiveForegroundGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slot.lock() {
            let _ = guard.take();
        }
    }
}

async fn recv_handoff(
    rx: &mut Option<oneshot::Receiver<(String, CancellationToken)>>,
) -> Result<(String, CancellationToken), oneshot::error::RecvError> {
    match rx.as_mut() {
        Some(receiver) => receiver.await,
        None => std::future::pending().await,
    }
}

fn backgrounded_execution(command_id: &str, prepared: &PreparedCommand) -> CommandExecution {
    let mut content = json!({
        "command_id": command_id,
        "status": "backgrounded",
        "command": prepared.command,
        "sandboxed": !prepared.outside_sandbox,
        "note": "Command moved to background; use read_command_output or stop_command to inspect or stop it.",
    });
    if prepared.outside_sandbox {
        content["outside_sandbox"] = json!(true);
    }
    CommandExecution {
        status: ToolResultStatus::Succeeded,
        content,
    }
}

#[derive(Clone, Copy)]
enum CommandStop {
    TimedOut,
    Cancelled,
}

fn fit_command_result(content: &mut Value, max_output_bytes: usize) {
    if serde_json::to_vec(content).is_ok_and(|bytes| bytes.len() <= max_output_bytes) {
        return;
    }
    let original = content["output"].as_str().unwrap_or_default().to_owned();
    let mut end = original.len().min(max_output_bytes / 2);
    while !original.is_char_boundary(end) {
        end -= 1;
    }
    content["output"] = json!(&original[..end]);
    content["truncated"] = json!(true);
    let omitted = content["omitted_bytes"].as_u64().unwrap_or(0)
        + (original.len().saturating_sub(end)) as u64;
    content["omitted_bytes"] = json!(omitted);
    if serde_json::to_vec(content).is_ok_and(|bytes| bytes.len() > max_output_bytes) {
        content["output"] = json!("(output omitted: result limit)");
    }
}

fn rejected(message: impl Into<String>) -> CommandExecution {
    CommandExecution {
        status: ToolResultStatus::Rejected,
        content: json!({ "error": message.into() }),
    }
}

fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

#[cfg(windows)]
fn resolve_windows_powershell() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.is_absolute() {
                let candidate = dir.join("pwsh.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let system_root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)?;
    let fallback = system_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    fallback.is_file().then_some(fallback)
}

fn failed(message: impl Into<String>) -> CommandExecution {
    CommandExecution {
        status: ToolResultStatus::Failed,
        content: json!({ "error": message.into() }),
    }
}

async fn sleep_until(deadline: Option<TokioInstant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}
