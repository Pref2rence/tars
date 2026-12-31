//! Sandboxed ripgrep search runtime.
//!
//! `search_text` runs the resolved `rg` executable inside the platform sandbox
//! instead of walking the workspace in-process. The runtime is bound once per
//! session: it probes the sandbox, records the external-tool check, and keeps
//! one private temporary directory and one search permit. A failed probe or an
//! unready `rg` leaves the runtime bound but rejects every call before a
//! process starts, so a saved session or preset stays open when the search
//! environment is missing.
//!
//! TARS assembles every argument. Model text reaches `rg` only after `--` in the
//! query and inside `--glob=` values. The sandbox policy reads the workspace,
//! the private temporary directory and the executable's own directories, and
//! writes only inside the private temporary directory; network access is
//! denied, so global and parent ignore files outside the workspace cannot be
//! read. Ignore behavior therefore depends only on the workspace contents.

mod capture;

#[cfg(test)]
mod tests;

use self::capture::{Capture, SearchLimit, matches_empty, stderr_message};
use crate::external_tools::ExternalTools;
use crate::parameters::SearchParams;
use crate::workspace::Workspace;
#[cfg(any(unix, windows))]
use crate::workspace::WorkspaceError;
use causa::kernel::{CallControl, ToolResultStatus};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tars_kernel::definition::WorkspaceToolLimits;
#[cfg(any(test, feature = "test-support"))]
use tars_sandbox::SandboxUnavailable;
use tars_sandbox::{
    BackendId, Launch, LazySandbox, NetworkAccess, ReadScope, Sandbox, SandboxPolicy,
    exit_status_code,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant as TokioInstant;

/// Grace period between the TERM and KILL of a stopped search process tree.
const STOP_GRACE: Duration = Duration::from_secs(1);

/// Arguments every search passes, in this order.
const FIXED_ARGS: &[&str] = &[
    "--no-config",
    "--json",
    "--stats",
    "--hidden",
    "--no-ignore-global",
    "--no-ignore-parent",
    "--no-require-git",
];

/// Exclusions kept for every search; they come last so a model glob cannot
/// re-include version-control metadata. They have no trailing slash because a
/// submodule or linked worktree has a `.git` file, and they are passed as
/// `--iglob` because the default macOS filesystem ignores case.
const VCS_EXCLUDES: &[&str] = &["!.git", "!.hg", "!.svn", "!.jj"];

/// Why binding the search runtime failed before a session could open.
#[derive(Debug, thiserror::Error)]
pub enum SearchBindError {
    /// The workspace root could not be resolved.
    #[error("could not resolve the search workspace: {0}")]
    Workspace(std::io::Error),
    /// The per-session temporary directory could not be created.
    #[error("could not create the search temporary directory: {0}")]
    Temporary(std::io::Error),
}

/// Why one search call was rejected before a process started.
#[derive(Debug)]
pub enum SearchCheckError {
    /// The call cannot be attempted as requested.
    Rejected(String),
    /// The requested path cannot be used because of an I/O failure.
    Failed(String),
}

/// A validated search ready for execution.
#[derive(Debug)]
pub struct PreparedSearch {
    path: String,
    context_lines: usize,
    match_limit: usize,
    args: Vec<OsString>,
    policy: SandboxPolicy,
}

/// The result of one search attempt.
pub struct SearchExecution {
    /// Terminal status of the search attempt.
    pub status: ToolResultStatus,
    /// Structured JSON payload rendered for the model.
    pub content: Value,
}

enum RgSource {
    #[cfg(any(test, feature = "test-support"))]
    Resolved(Result<PathBuf, String>),
    Deferred {
        tools: Option<ExternalTools>,
        resolved: OnceLock<Result<PathBuf, String>>,
    },
}

impl RgSource {
    fn deferred(tools: Option<&ExternalTools>) -> Self {
        Self::Deferred {
            tools: tools.cloned(),
            resolved: OnceLock::new(),
        }
    }

    fn is_resolved(&self) -> bool {
        match self {
            #[cfg(any(test, feature = "test-support"))]
            Self::Resolved(_) => true,
            Self::Deferred { resolved, .. } => resolved.get().is_some(),
        }
    }

    fn get(&self) -> Result<&Path, String> {
        let result = match self {
            #[cfg(any(test, feature = "test-support"))]
            Self::Resolved(result) => result,
            Self::Deferred { tools, resolved } => {
                resolved.get_or_init(|| resolve_rg(tools.as_ref()))
            }
        };
        result
            .as_deref()
            .map_err(|reason| format!("the search tool requires ripgrep: {reason}"))
    }
}

/// Session-owned search resources: one lazy probe, one external-tool source,
/// one private temporary directory and one search permit.
pub struct SearchRuntime {
    #[cfg_attr(not(unix), allow(dead_code))]
    workspace: Arc<Workspace>,
    rg: RgSource,
    sandbox: LazySandbox,
    root: PathBuf,
    temp: PathBuf,
    _temp_dir: tempfile::TempDir,
    gate: Arc<Semaphore>,
}

impl SearchRuntime {
    /// Bind the runtime for one session.
    ///
    /// `tools` is the process-wide external-tool check. A host that resolved no
    /// tools (the TUI until its startup check lands) binds the runtime with an
    /// unconfigured state, and every call is then rejected by name.
    pub fn bind(
        workspace: Arc<Workspace>,
        root: &Path,
        tools: Option<&ExternalTools>,
    ) -> Result<Arc<Self>, SearchBindError> {
        let root = std::fs::canonicalize(root).map_err(SearchBindError::Workspace)?;
        Self::build(
            workspace,
            root,
            RgSource::deferred(tools),
            LazySandbox::platform(),
        )
    }

    /// Bind the runtime reusing a sandbox handle from the sibling command runtime.
    pub fn bind_with_shared_sandbox(
        workspace: Arc<Workspace>,
        root: &Path,
        tools: Option<&ExternalTools>,
        sandbox: LazySandbox,
    ) -> Result<Arc<Self>, SearchBindError> {
        let root = std::fs::canonicalize(root).map_err(SearchBindError::Workspace)?;
        Self::build(workspace, root, RgSource::deferred(tools), sandbox)
    }

    /// Bind the runtime with an injected sandbox probe result.
    ///
    /// The executable still comes from the external-tool check, mirroring
    /// `CommandRuntime::bind_with_sandbox`; production code cannot choose a
    /// backend or a probe outcome.
    #[cfg(any(test, feature = "test-support"))]
    pub fn bind_with_sandbox(
        workspace: Arc<Workspace>,
        root: &Path,
        tools: Option<&ExternalTools>,
        sandbox: Result<Sandbox, SandboxUnavailable>,
    ) -> Result<Arc<Self>, SearchBindError> {
        let root = std::fs::canonicalize(root).map_err(SearchBindError::Workspace)?;
        Self::build(
            workspace,
            root,
            RgSource::deferred(tools),
            LazySandbox::from_result(sandbox.map(Arc::new)),
        )
    }

    /// Bind the runtime with an injected sandbox probe and tool path.
    ///
    /// This is the test seam of the recording backend; production
    /// code cannot choose a backend or a resolved executable.
    #[cfg(any(test, feature = "test-support"))]
    pub fn bind_with_parts(
        workspace: Arc<Workspace>,
        root: &Path,
        rg: Result<PathBuf, String>,
        sandbox: Result<Sandbox, SandboxUnavailable>,
    ) -> Result<Arc<Self>, SearchBindError> {
        let root = std::fs::canonicalize(root).map_err(SearchBindError::Workspace)?;
        Self::build(
            workspace,
            root,
            RgSource::Resolved(rg),
            LazySandbox::from_result(sandbox.map(Arc::new)),
        )
    }

    /// Return a clone of the session's lazy sandbox handle.
    pub fn shared_sandbox(&self) -> LazySandbox {
        self.sandbox.clone()
    }

    /// Return whether the `rg` executable has already been resolved.
    pub fn is_rg_resolved(&self) -> bool {
        self.rg.is_resolved()
    }

    /// Resolve and cache the `rg` executable path without running a search.
    pub fn warmup_rg(&self) {
        let _ = self.rg.get();
    }

    fn build(
        workspace: Arc<Workspace>,
        root: PathBuf,
        rg: RgSource,
        sandbox: LazySandbox,
    ) -> Result<Arc<Self>, SearchBindError> {
        let temp_dir = tempfile::tempdir().map_err(SearchBindError::Temporary)?;
        let temp = std::fs::canonicalize(temp_dir.path()).map_err(SearchBindError::Temporary)?;
        Ok(Arc::new(Self {
            workspace,
            rg,
            sandbox,
            root,
            temp,
            _temp_dir: temp_dir,
            gate: Arc::new(Semaphore::new(1)),
        }))
    }

    /// The session search permit. Searches run one at a time so a session's
    /// workspace access stays predictable.
    pub async fn acquire(&self, control: &CallControl) -> Option<OwnedSemaphorePermit> {
        let deadline = control.deadline().map(TokioInstant::from);
        tokio::select! {
            biased;
            _ = control.cancellation_token().cancelled() => None,
            _ = sleep_until(deadline) => None,
            permit = self.gate.clone().acquire_owned() => permit.ok(),
        }
    }

    fn available(&self) -> Result<(&Sandbox, &Path), String> {
        let sandbox = match self.sandbox.get_or_probe() {
            Ok(sandbox) => sandbox.as_ref(),
            Err(error) if error.backend == BackendId::UNAVAILABLE => {
                return Err(format!(
                    "the search tool requires a platform sandbox backend; {} has none: {error}",
                    std::env::consts::OS
                ));
            }
            Err(error) => {
                return Err(format!(
                    "the search tool requires a platform sandbox: {error}"
                ));
            }
        };
        let rg = self.rg.get()?;
        Ok((sandbox, rg))
    }

    /// Check one call and assemble its launch request.
    pub fn check(
        &self,
        params: &SearchParams,
        limits: &WorkspaceToolLimits,
    ) -> Result<PreparedSearch, SearchCheckError> {
        let (sandbox, rg) = self.available().map_err(SearchCheckError::Rejected)?;
        // Reject an unenforceable policy before touching the workspace; the
        // path check still runs before any process starts.
        let policy = self.policy(rg).map_err(SearchCheckError::Rejected)?;
        sandbox
            .report()
            .check(&policy)
            .map_err(|error| SearchCheckError::Rejected(error.to_string()))?;
        let path = self.validate_path(&params.path)?;
        let args = search_args(params, &path, limits);
        Ok(PreparedSearch {
            path,
            context_lines: params.context_lines.unwrap_or(0) as usize,
            match_limit: params.max_matches.unwrap_or(limits.max_search_matches),
            args,
            policy,
        })
    }

    /// Open `path` through the workspace handle and require a directory or a
    /// regular file. The checked path is not re-resolved here; a path replaced
    /// by a FIFO after the check is bounded by the call deadline instead.
    fn validate_path(&self, path: &str) -> Result<String, SearchCheckError> {
        let normalized = Workspace::components(path)
            .map_err(|error| SearchCheckError::Rejected(error.to_string()))?;
        // rg's exclusion globs do not apply to an explicit root, so the
        // version-control directories are refused here instead.
        if let Some(name) = Workspace::vcs_metadata_component(&normalized) {
            return Err(SearchCheckError::Rejected(format!(
                "search_text does not search version-control metadata ({name})"
            )));
        }
        let path = if normalized.is_empty() {
            ".".to_owned()
        } else {
            normalized.join("/")
        };
        #[cfg(any(unix, windows))]
        {
            match self.workspace.directory(&path) {
                Ok(_) => Ok(path),
                Err(directory_error) => match self.workspace.file(&path) {
                    Ok(_) => Ok(path),
                    Err(file_error) => Err(invalid_path_error(&path, directory_error, file_error)),
                },
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(SearchCheckError::Failed(
                "search paths require handle-relative filesystem access".into(),
            ))
        }
    }

    /// Build the read-only policy for one search.
    ///
    /// The workspace, the private temporary directory and the executable's own
    /// directories are readable; only the private temporary directory is
    /// writable; network access is denied and the backend's credential denials
    /// stay in place. The executable's parent is a policy read root rather than
    /// a sandbox toolchain baseline entry: where TARS installs external tools is
    /// an external-tools fact, and the sandbox package must not learn it.
    fn policy(&self, rg: &Path) -> Result<SandboxPolicy, String> {
        let mut roots = vec![self.root.clone(), self.temp.clone()];
        if let Some(parent) = rg.parent() {
            roots.push(parent.to_path_buf());
        }
        if let Ok(resolved) = std::fs::canonicalize(rg)
            && let Some(parent) = resolved.parent()
        {
            roots.push(parent.to_path_buf());
        }
        SandboxPolicy::new(roots, [self.temp.clone()])
            .map(|policy| {
                policy
                    .with_read_scope(ReadScope::Roots)
                    .with_network(NetworkAccess::None)
            })
            .map_err(|error| error.to_string())
    }

    /// Run one prepared search.
    pub async fn run(
        &self,
        prepared: PreparedSearch,
        _permit: OwnedSemaphorePermit,
        control: &CallControl,
        limits: &WorkspaceToolLimits,
    ) -> SearchExecution {
        let (sandbox, rg) = match self.available() {
            Ok(parts) => parts,
            Err(reason) => return rejected(reason),
        };
        let context_lines = prepared.context_lines;
        let match_limit = prepared.match_limit;
        let mut launch = Launch::new(rg).current_dir(&self.root).args(prepared.args);
        #[cfg(not(windows))]
        {
            for name in ["PATH", "HOME", "LANG"] {
                if let Some(value) = std::env::var_os(name) {
                    launch = launch.env(name, value);
                }
            }
        }
        #[cfg(windows)]
        {
            for name in ["PATH", "LANG", "SystemRoot", "WINDIR"] {
                if let Some(value) = std::env::var_os(name) {
                    launch = launch.env(name, value);
                }
            }
            launch = launch
                // MXC requires LOCALAPPDATA to be present when inheritDefaultEnv is false;
                // keep it inside the sandbox temp directory rather than the host profile.
                .env("LOCALAPPDATA", self.temp.as_os_str())
                .env("TEMP", self.temp.as_os_str())
                .env("TMP", self.temp.as_os_str());
        }
        launch = launch
            .env("TMPDIR", self.temp.as_os_str())
            .env("TERM", "dumb")
            .env("NO_COLOR", "1");
        let mut wrapped = match sandbox.wrap(&prepared.policy, launch) {
            Ok(command) => command,
            Err(error) => return rejected(error.to_string()),
        };
        wrapped
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut tree = match wrapped.spawn() {
            Ok(tree) => tree,
            Err(error) => return failed(format!("could not start ripgrep: {error}")),
        };
        let Some(stdout) = tree.take_stdout() else {
            return failed("ripgrep stdout is unavailable");
        };
        let Some(stderr) = tree.take_stderr() else {
            return failed("ripgrep stderr is unavailable");
        };
        let mut stdout_lines = BufReader::new(stdout).lines();
        let mut stderr_lines = BufReader::new(stderr).lines();
        let mut capture = Capture::new(prepared.path, context_lines, match_limit, limits);
        let deadline = control.deadline().map(TokioInstant::from);
        let mut stdout_done = false;
        let mut stderr_done = false;
        let mut exited: Option<std::io::Result<std::process::ExitStatus>> = None;
        let mut stopped: Option<SearchStop> = None;
        loop {
            if stdout_done && stderr_done && exited.is_some() {
                break;
            }
            tokio::select! {
                biased;
                _ = control.cancellation_token().cancelled() => {
                    stopped = Some(SearchStop::Cancelled);
                    break;
                }
                _ = sleep_until(deadline) => {
                    stopped = Some(SearchStop::TimedOut);
                    break;
                }
                line = stdout_lines.next_line(), if !stdout_done => {
                    match line {
                        Ok(Some(line)) => {
                            if let Some(limit) = capture.push(&line) {
                                stopped = Some(SearchStop::Limit(limit));
                                break;
                            }
                        }
                        _ => stdout_done = true,
                    }
                }
                line = stderr_lines.next_line(), if !stderr_done => {
                    match line {
                        Ok(Some(line)) => capture.push_stderr(&line),
                        _ => stderr_done = true,
                    }
                }
                result = tree.wait(), if exited.is_none() => {
                    exited = Some(result);
                }
            }
        }
        let terminated = stopped.is_some();
        if terminated {
            let _ = tree.terminate(STOP_GRACE).await;
        }
        let (exit_code, signal) = match exited {
            Some(Ok(status)) => exit_status_code(status),
            _ => (None, None),
        };
        let (mut content, stats, complete, issues) = capture.finish();
        let status = match stopped {
            Some(SearchStop::Limit(SearchLimit::MaxMatches | SearchLimit::OutputBytes)) => {
                ToolResultStatus::Succeeded
            }
            Some(SearchStop::TimedOut) => ToolResultStatus::TimedOut,
            Some(SearchStop::Cancelled) => ToolResultStatus::Cancelled,
            None => match exit_code {
                Some(0) | Some(1) => ToolResultStatus::Succeeded,
                Some(2) if matches_empty(&content) => {
                    content = json!({ "error": stderr_message(&content) });
                    ToolResultStatus::Rejected
                }
                Some(2) => ToolResultStatus::Succeeded,
                Some(code) => {
                    content = json!({
                        "error": match signal {
                            Some(signal) => format!("ripgrep was terminated by signal {signal}"),
                            None => format!("ripgrep exited with status {code}"),
                        }
                    });
                    ToolResultStatus::Failed
                }
                None => {
                    content = json!({ "error": "ripgrep did not report a status" });
                    ToolResultStatus::Failed
                }
            },
        };
        if matches!(
            status,
            ToolResultStatus::Succeeded | ToolResultStatus::TimedOut | ToolResultStatus::Cancelled
        ) {
            // A stopped run keeps what it collected but is not a complete scan.
            if stopped.is_some() {
                content["complete"] = json!(false);
            }
            let normal = !terminated && matches!(exit_code, Some(0) | Some(1)) && complete;
            content["scanned_files"] = match (normal, stats) {
                (true, Some(stats)) => json!(stats.files),
                _ => Value::Null,
            };
            content["scanned_bytes"] = match (normal, stats) {
                (true, Some(stats)) => json!(stats.bytes),
                _ => Value::Null,
            };
            // `scanned_entries` is always null: ripgrep never reports directory
            // entries. `skipped` counts the bounded `rg` stderr observations
            // that became issues (files it could not read), not every ignored
            // file, which ripgrep does not report at all.
            content["scanned_entries"] = Value::Null;
            content["skipped"] = json!(issues);
        }
        SearchExecution { status, content }
    }
}

fn resolve_rg(tools: Option<&ExternalTools>) -> Result<PathBuf, String> {
    let Some(tools) = tools else {
        return Err("this host did not resolve the external tools at startup".into());
    };
    let status = tools.rg();
    match status.ready_path() {
        Some(path) => Ok(path.to_path_buf()),
        None => Err(status
            .unavailable_reason()
            .unwrap_or("the startup check did not report a reason")
            .to_owned()),
    }
}

#[cfg(any(unix, windows))]
fn invalid_path_error(
    path: &str,
    directory_error: WorkspaceError,
    file_error: WorkspaceError,
) -> SearchCheckError {
    match (&directory_error, &file_error) {
        (WorkspaceError::Forbidden, _)
        | (_, WorkspaceError::Forbidden)
        | (WorkspaceError::InvalidPath, _)
        | (_, WorkspaceError::InvalidPath) => SearchCheckError::Rejected(format!(
            "search path '{path}' must be a regular file or directory inside the workspace"
        )),
        _ => SearchCheckError::Failed(format!("search path is unavailable: {directory_error}")),
    }
}

/// Assemble the complete argument list.
///
/// Model text appears only as `--glob=<value>` and as the query after `--`;
/// the search path follows the query because `rg` reads its positional
/// arguments as `PATTERN [PATH ...]`.
fn search_args(params: &SearchParams, path: &str, limits: &WorkspaceToolLimits) -> Vec<OsString> {
    let mut args: Vec<OsString> = FIXED_ARGS.iter().map(OsString::from).collect();
    if params.regex != Some(true) {
        args.push("--fixed-strings".into());
    }
    args.push(
        if params.ignore_case == Some(true) {
            "--ignore-case"
        } else {
            "--case-sensitive"
        }
        .into(),
    );
    if let Some(context) = params.context_lines.filter(|lines| *lines > 0) {
        args.push(format!("--context={context}").into());
    }
    if params.include_ignored == Some(true) {
        args.push("--no-ignore".into());
    }
    // `rg --max-depth=N` counts path components, so the stored depth (which
    // counted directory levels below the root) maps to `depth + 1`; a stored 0
    // still searches the root's own files only.
    args.push(format!("--max-depth={}", limits.max_search_depth.saturating_add(1)).into());
    args.push(format!("--max-filesize={}", limits.max_file_scan_bytes).into());
    args.push("--regex-size-limit=1M".into());
    args.push("--dfa-size-limit=1M".into());
    if let Some(glob) = &params.glob {
        args.push(format!("--glob={glob}").into());
    }
    for exclude in VCS_EXCLUDES {
        args.push(format!("--iglob={exclude}").into());
    }
    args.push("--".into());
    args.push(params.query.clone().into());
    // rg reads standard input for a bare `-`; `./-` names the file.
    if path.starts_with('-') {
        args.push(format!("./{path}").into());
    } else {
        args.push(path.into());
    }
    args
}

#[derive(Clone, Copy)]
enum SearchStop {
    TimedOut,
    Cancelled,
    Limit(SearchLimit),
}

fn rejected(message: impl Into<String>) -> SearchExecution {
    SearchExecution {
        status: ToolResultStatus::Rejected,
        content: json!({ "error": message.into() }),
    }
}

fn failed(message: impl Into<String>) -> SearchExecution {
    SearchExecution {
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
