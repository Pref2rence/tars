//! Session-scoped [`WorkspaceTools`] resource bundle and read-only subcall executors.

#![cfg_attr(
    not(any(unix, windows)),
    allow(dead_code, unused_imports, unused_variables)
)]

use crate::background_shell::{BackgroundShellRegistry, ReadCommandOutputTool, StopCommandTool};
use crate::command::{CommandRuntime, bounded_timeout};
use crate::control::OperationControl;
use crate::lifecycle::{result, result_with_media};
use crate::operations::run_readonly;
use crate::parameters::{Params, SearchParams};
#[cfg(any(test, feature = "test-support"))]
use crate::protected::TestGate;
use crate::protected::{ProtectedStorage, StagedCheckpointFile};
#[cfg(any(test, feature = "test-support"))]
use crate::resources::ToolMetrics;
use crate::resources::{Counters, OperationGuard, ToolResources};
use crate::search::{SearchCheckError, SearchRuntime};
use crate::workspace::{FileIdentity, FileVersion, Workspace};
use causa::kernel::{CallControl, Tool, ToolCallContext, ToolResultStatus};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tars_context::media::MediaVault;
use tars_execution::session::ToolReporter;
use tars_kernel::definition::{
    CommandSettings, WorkspaceTool, WorkspaceToolLimits, WriteToolLimits,
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// Fixed workspace resources reused by independently bound work wrappers.
pub struct WorkspaceTools {
    pub(super) workspace: Arc<Workspace>,
    pub(super) limits: WorkspaceToolLimits,
    pub(super) write_limits: WriteToolLimits,
    pub(super) command_settings: CommandSettings,
    pub(super) command: Option<Arc<CommandRuntime>>,
    pub(super) search: Option<Arc<SearchRuntime>>,
    pub(super) background_shells: Arc<BackgroundShellRegistry>,
    pub(super) owner_agent_id: Option<String>,
    pub(super) protected_storage: Option<ProtectedStorage>,
    pub(super) media_vault: Option<Arc<MediaVault>>,
    /// Per-session workspace concurrency semaphore.
    pub local: Arc<Semaphore>,
    pub(super) host: Arc<ToolResources>,
    pub(super) counters: Arc<Counters>,
    pub(super) observations: Mutex<HashMap<FileIdentity, FileVersion>>,
    pub(super) staged_checkpoint_files: Mutex<Vec<StagedCheckpointFile>>,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) command_decode_count: std::sync::atomic::AtomicUsize,
    /// Optional blocking test gate for filesystem operations (`test-support` only).
    #[cfg(any(test, feature = "test-support"))]
    pub gate: Mutex<Option<Arc<TestGate>>>,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) write_gate: Mutex<Option<Arc<TestGate>>>,
}

impl WorkspaceTools {
    /// Return the configured workspace read/search limits.
    pub fn limits(&self) -> &WorkspaceToolLimits {
        &self.limits
    }

    /// Return the configured write/edit size limits.
    pub fn write_limits(&self) -> &WriteToolLimits {
        &self.write_limits
    }

    /// Return the configured shell command settings.
    pub fn command_settings(&self) -> CommandSettings {
        self.command_settings
    }

    /// Return the bound [`CommandRuntime`], if present.
    pub fn command_runtime(&self) -> Option<Arc<CommandRuntime>> {
        self.command.clone()
    }

    /// Borrow the bound [`CommandRuntime`] (Unix test helper).
    #[cfg(all(
        any(test, feature = "test-support"),
        any(target_os = "linux", target_os = "macos")
    ))]
    pub fn command(&self) -> Option<&Arc<CommandRuntime>> {
        self.command.as_ref()
    }

    /// Borrow the bound [`SearchRuntime`] (test helper).
    #[cfg(all(any(test, feature = "test-support"), any(unix, windows)))]
    pub fn search(&self) -> Option<&Arc<SearchRuntime>> {
        self.search.as_ref()
    }

    /// Borrow the underlying handle-relative [`Workspace`].
    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    /// Borrow resolved session-store write restrictions inside the workspace, if any.
    pub fn protected_storage(&self) -> Option<&ProtectedStorage> {
        self.protected_storage.as_ref()
    }

    /// Attach in-workspace protected-storage detection during session assembly.
    pub fn with_storage(
        mut self: Arc<Self>,
        workspace_root: &Path,
        storage: Option<&Path>,
    ) -> Arc<Self> {
        let protected = storage.and_then(|path| ProtectedStorage::resolve(workspace_root, path));
        Arc::get_mut(&mut self)
            .expect("WorkspaceTools is uniquely owned during construction")
            .protected_storage = protected;
        self
    }

    /// Attach the session background-shell registry and owning agent ID during assembly.
    pub fn with_background_shells(
        mut self: Arc<Self>,
        registry: Arc<BackgroundShellRegistry>,
        owner_agent_id: String,
    ) -> Arc<Self> {
        let inner =
            Arc::get_mut(&mut self).expect("WorkspaceTools is uniquely owned during construction");
        inner.background_shells = registry;
        inner.owner_agent_id = Some(owner_agent_id);
        self
    }

    /// Attach the session [`MediaVault`] for image-reading tools during assembly.
    pub fn with_media_vault(
        mut self: Arc<Self>,
        media_vault: Option<Arc<MediaVault>>,
    ) -> Arc<Self> {
        Arc::get_mut(&mut self)
            .expect("WorkspaceTools is uniquely owned during construction")
            .media_vault = media_vault;
        self
    }

    /// Access recorded read-before-write file observations.
    pub fn observations(&self) -> &Mutex<HashMap<FileIdentity, FileVersion>> {
        &self.observations
    }

    /// Clear all recorded read-before-write file observations.
    pub fn clear_observations(&self) {
        self.observations.lock().unwrap().clear();
    }

    /// Drain and return all deduplicated file write snapshots staged during the active work.
    pub fn take_staged_checkpoint_files(&self) -> Vec<StagedCheckpointFile> {
        let mut guard = self
            .staged_checkpoint_files
            .lock()
            .expect("checkpoint staging lock");
        std::mem::take(&mut *guard)
    }

    /// Bind a selected root to frozen limits, default write limits and host slots.
    #[cfg(all(
        any(test, feature = "test-support"),
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    pub fn new(
        workspace: Arc<Workspace>,
        limits: WorkspaceToolLimits,
        host: Arc<ToolResources>,
    ) -> Arc<Self> {
        Self::with_write_limits(workspace, limits, WriteToolLimits::default(), host)
    }

    /// Bind a workspace with explicit read and write limits and host slots.
    pub fn with_write_limits(
        workspace: Arc<Workspace>,
        limits: WorkspaceToolLimits,
        write_limits: WriteToolLimits,
        host: Arc<ToolResources>,
    ) -> Arc<Self> {
        Self::with_parts(
            workspace,
            limits,
            write_limits,
            host,
            CommandSettings::default(),
            None,
            None,
        )
    }

    /// Bind workspace resources along with a command runtime.
    pub fn with_command(
        workspace: Arc<Workspace>,
        limits: WorkspaceToolLimits,
        write_limits: WriteToolLimits,
        host: Arc<ToolResources>,
        command_settings: CommandSettings,
        command: Option<Arc<CommandRuntime>>,
    ) -> Arc<Self> {
        Self::with_parts(
            workspace,
            limits,
            write_limits,
            host,
            command_settings,
            command,
            None,
        )
    }

    /// Bind the sandboxed search runtime and the command runtime together.
    pub fn with_runtimes(
        workspace: Arc<Workspace>,
        limits: WorkspaceToolLimits,
        write_limits: WriteToolLimits,
        host: Arc<ToolResources>,
        command_settings: CommandSettings,
        command: Option<Arc<CommandRuntime>>,
        search: Option<Arc<SearchRuntime>>,
    ) -> Arc<Self> {
        Self::with_parts(
            workspace,
            limits,
            write_limits,
            host,
            command_settings,
            command,
            search,
        )
    }

    /// Bind workspace resources with an injected search runtime (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_search(
        workspace: Arc<Workspace>,
        limits: WorkspaceToolLimits,
        write_limits: WriteToolLimits,
        host: Arc<ToolResources>,
        search: Option<Arc<SearchRuntime>>,
    ) -> Arc<Self> {
        Self::with_parts(
            workspace,
            limits,
            write_limits,
            host,
            CommandSettings::default(),
            None,
            search,
        )
    }

    fn with_parts(
        workspace: Arc<Workspace>,
        limits: WorkspaceToolLimits,
        write_limits: WriteToolLimits,
        host: Arc<ToolResources>,
        command_settings: CommandSettings,
        command: Option<Arc<CommandRuntime>>,
        search: Option<Arc<SearchRuntime>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            workspace,
            local: Arc::new(Semaphore::new(limits.max_concurrent_operations)),
            limits,
            write_limits,
            command_settings,
            command,
            search,
            background_shells: Arc::new(BackgroundShellRegistry::new()),
            owner_agent_id: None,
            protected_storage: None,
            media_vault: None,
            host,
            counters: Arc::new(Counters::default()),
            observations: Mutex::new(HashMap::new()),
            staged_checkpoint_files: Mutex::new(Vec::new()),
            #[cfg(any(test, feature = "test-support"))]
            command_decode_count: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-support"))]
            gate: Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            write_gate: Mutex::new(None),
        })
    }

    /// Instantiate the `read_command_output` and `stop_command` background shell tools.
    pub fn bind_background_shell_tools(&self, reporter: ToolReporter) -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(ReadCommandOutputTool::new(
                self.background_shells.clone(),
                self.limits.max_output_bytes,
                reporter.clone(),
            )) as Arc<dyn Tool>,
            Arc::new(StopCommandTool::new(
                self.background_shells.clone(),
                reporter,
            )) as Arc<dyn Tool>,
        ]
    }

    /// Number of times `run_command` JSON parameters were decoded on this tool set (tests only).
    #[cfg(all(
        any(test, feature = "test-support"),
        any(target_os = "linux", target_os = "macos")
    ))]
    pub fn command_decode_count(&self) -> usize {
        self.command_decode_count
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Observe actual filesystem resource counters without reading tool materials (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn metrics(&self) -> ToolMetrics {
        self.counters.snapshot()
    }

    /// Install or clear a blocking gate inside atomic write execution (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_write_gate(&self, gate: Option<Arc<TestGate>>) {
        *self.write_gate.lock().expect("write gate lock") = gate;
    }

    /// Execute a read-only workspace tool (`list_directory`, `read_file`,
    /// `search_text`, or `find_files`) as an internal `run_code` subcall
    /// without emitting `ToolReporter` progress entries or passing through
    /// `ToolBatchProcessor`. When `subcall_read_budget_bytes` is provided,
    /// `read_file` bypasses LLM line/byte truncation caps up to that budget.
    pub async fn execute_readonly_subcall(
        self: &Arc<Self>,
        kind: WorkspaceTool,
        arguments: serde_json::Value,
        subcall_read_budget_bytes: Option<usize>,
        control: &CallControl,
    ) -> (ToolResultStatus, serde_json::Value) {
        if !kind.is_readonly() {
            return (
                ToolResultStatus::Rejected,
                serde_json::json!({
                    "error": "only read-only workspace tools may run as subcalls"
                }),
            );
        }
        let use_untruncated_read =
            kind == WorkspaceTool::ReadFile && subcall_read_budget_bytes.is_some();
        let params = match if use_untruncated_read {
            Params::decode_subcall(
                kind,
                &arguments,
                &self.limits,
                &self.write_limits,
                self.command_settings(),
                self.workspace.root_path(),
            )
        } else {
            Params::decode(
                kind,
                &arguments,
                &self.limits,
                &self.write_limits,
                self.command_settings(),
                self.workspace.root_path(),
            )
        } {
            Ok(params) => params,
            Err(error) => {
                return (
                    ToolResultStatus::Rejected,
                    serde_json::json!({ "error": error }),
                );
            }
        };
        match params {
            Params::Search(search_params) => {
                self.execute_search_inner(search_params, control, None)
                    .await
            }
            Params::Read(_) if use_untruncated_read => {
                let budget = subcall_read_budget_bytes.unwrap_or(self.limits.max_output_bytes);
                let mut subcall_limits = self.limits.clone();
                subcall_limits.max_output_bytes = self
                    .limits
                    .max_file_scan_bytes
                    .saturating_mul(2)
                    .min(budget)
                    .max(self.limits.max_output_bytes);
                let (status, content, _) = self
                    .execute_fs_readonly_with_limits(
                        params,
                        subcall_limits,
                        usize::MAX,
                        false,
                        control,
                        None,
                    )
                    .await;
                (status, content)
            }
            Params::List(_) | Params::Read(_) | Params::Find(_) => {
                let (status, content, _) = self
                    .execute_fs_readonly_inner(params, false, control, None)
                    .await;
                (status, content)
            }
            _ => (
                ToolResultStatus::Rejected,
                serde_json::json!({
                    "error": "only read-only workspace tools may run as subcalls"
                }),
            ),
        }
    }

    pub(super) async fn execute_search_inner(
        &self,
        params: SearchParams,
        control: &CallControl,
        reporter: Option<(&ToolReporter, &ToolCallContext)>,
    ) -> (ToolResultStatus, serde_json::Value) {
        let Some(runtime) = self.search.as_ref() else {
            let content = serde_json::json!({ "error": "search runtime is not available" });
            if let Some((reporter, call)) = reporter {
                reporter.returned(call, ToolResultStatus::Rejected);
            }
            return (ToolResultStatus::Rejected, content);
        };
        let prepared = match runtime.check(&params, self.limits()) {
            Ok(prepared) => prepared,
            Err(SearchCheckError::Rejected(error)) => {
                let content = serde_json::json!({ "error": error });
                if let Some((reporter, call)) = reporter {
                    reporter.returned(call, ToolResultStatus::Rejected);
                }
                return (ToolResultStatus::Rejected, content);
            }
            Err(SearchCheckError::Failed(error)) => {
                let content = serde_json::json!({ "error": error });
                if let Some((reporter, call)) = reporter {
                    reporter.returned(call, ToolResultStatus::Failed);
                }
                return (ToolResultStatus::Failed, content);
            }
        };
        let search_control = control.with_timeout(bounded_timeout(
            control.deadline(),
            Duration::from_secs(self.limits.call_timeout_secs),
        ));
        if let Some((reporter, call)) = reporter {
            reporter.waiting(call);
        }
        let Some(permit) = runtime.acquire(&search_control).await else {
            let (status, content) = search_not_started_content(&search_control);
            if let Some((reporter, call)) = reporter {
                reporter.returned(call, status.clone());
            }
            return (status, content);
        };
        if let Some((reporter, call)) = reporter {
            reporter.running(call);
        }
        let execution = runtime
            .run(prepared, permit, &search_control, self.limits())
            .await;
        let status = execution.status;
        let mut content = execution.content;
        if let Some((reporter, call)) = reporter {
            let mut probe = result(call, status.clone(), content);
            if serde_json::to_vec(&probe)
                .map_or(true, |bytes| bytes.len() > self.limits.max_output_bytes)
            {
                probe.output.content = serde_json::json!({
                    "truncated": true,
                    "complete": false,
                    "limit_reason": "output_bytes"
                });
            }
            content = probe.output.content;
            reporter.returned(call, status.clone());
        } else if serde_json::to_vec(&content)
            .map_or(true, |bytes| bytes.len() > self.limits.max_output_bytes)
        {
            content = serde_json::json!({
                "truncated": true,
                "complete": false,
                "limit_reason": "output_bytes"
            });
        }
        (status, content)
    }

    pub(super) async fn execute_fs_readonly_inner(
        self: &Arc<Self>,
        params: Params,
        allow_media: bool,
        control: &CallControl,
        reporter: Option<(&ToolReporter, &ToolCallContext)>,
    ) -> (
        ToolResultStatus,
        serde_json::Value,
        Vec<causa::kernel::MediaRef>,
    ) {
        self.execute_fs_readonly_with_limits(
            params,
            self.limits.clone(),
            1000,
            allow_media,
            control,
            reporter,
        )
        .await
    }

    async fn execute_fs_readonly_with_limits(
        self: &Arc<Self>,
        params: Params,
        effective_limits: WorkspaceToolLimits,
        default_read_lines: usize,
        allow_media: bool,
        control: &CallControl,
        reporter: Option<(&ToolReporter, &ToolCallContext)>,
    ) -> (
        ToolResultStatus,
        serde_json::Value,
        Vec<causa::kernel::MediaRef>,
    ) {
        let control = control.with_timeout(Duration::from_secs(effective_limits.call_timeout_secs));
        if let Some((reporter, call)) = reporter {
            reporter.waiting(call);
            #[cfg(any(test, feature = "test-support"))]
            self.host
                .counters
                .test_wrappers_entered
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let acquire = async {
            let local = self.local.clone().acquire_owned().await.ok()?;
            let host = self.host.slots.clone().acquire_owned().await.ok()?;
            Some((host, local))
        };
        let deadline = async {
            if let Some(deadline) = control.deadline() {
                tokio::time::sleep_until(deadline.into()).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let permits = tokio::select! {
            biased;
            _ = control.cancellation_token().cancelled() => None,
            _ = deadline => None,
            permits = acquire => permits,
        };
        let Some((host, local)) = permits else {
            let (status, content) = stopped_content(&control);
            return (status, content, Vec::new());
        };
        if control.check().is_err() {
            let (status, content) = stopped_content(&control);
            return (status, content, Vec::new());
        }
        let dropstop = CancellationToken::new();
        let _cancel = CancelOnDrop(dropstop.clone());
        let worker_control = OperationControl {
            call: control.clone(),
            dropstop,
            counters: self.counters.clone(),
            host_counters: self.host.counters.clone(),
        };
        let shared = self.clone();
        let reporter_owned = reporter.map(|(r, c)| (r.clone(), c.clone()));
        let max_output_bytes = effective_limits.max_output_bytes;
        let run_blocking = move || {
            if worker_control.check().is_err() {
                let (status, content) = stopped_content(&worker_control.call);
                return (status, content, Vec::new());
            }
            let guard = OperationGuard {
                counters: shared.counters.clone(),
                host_counters: shared.host.counters.clone(),
                _local: local,
                _host: host,
            };
            guard.start();
            if let Some((ref r, ref c)) = reporter_owned {
                r.running(c);
            }
            #[cfg(any(test, feature = "test-support"))]
            if let Some(gate) = shared.gate.lock().expect("gate lock").clone() {
                gate.pause(false);
            }
            let output = run_readonly(
                &shared.workspace,
                &params,
                &effective_limits,
                &shared.observations,
                default_read_lines,
                shared.media_vault.as_deref(),
                allow_media,
                &worker_control,
            );
            let (status, mut content, mut media) = match output {
                Ok((content, media)) => (ToolResultStatus::Succeeded, content, media),
                Err(error) => (
                    error.status(),
                    serde_json::json!({ "error": error.to_string() }),
                    Vec::new(),
                ),
            };
            if let Some((_, ref c)) = reporter_owned {
                let probe = result_with_media(c, status.clone(), content.clone(), media.clone());
                if serde_json::to_vec(&probe).map_or(true, |bytes| bytes.len() > max_output_bytes) {
                    content = serde_json::json!({
                        "truncated": true,
                        "complete": false,
                        "limit_reason": "output_bytes"
                    });
                    media.clear();
                }
            } else if serde_json::to_vec(&content)
                .map_or(true, |bytes| bytes.len() > max_output_bytes)
            {
                content = serde_json::json!({
                    "truncated": true,
                    "complete": false,
                    "limit_reason": "output_bytes"
                });
                media.clear();
            }
            #[cfg(any(test, feature = "test-support"))]
            if let Some(gate) = shared.gate.lock().expect("gate lock").clone() {
                gate.pause(true);
            }
            // Report `Returned` only after `worker.await` resolves on the caller's
            // async task so observers cannot race ahead of Causa's `tasks.next()`.
            (status, content, media)
        };
        let worker = match reporter {
            Some((r, _)) => r.spawn_blocking(run_blocking),
            None => tokio::task::spawn_blocking(run_blocking),
        };
        let outcome = match worker.await {
            Ok(outcome) => outcome,
            Err(_) => (
                ToolResultStatus::Failed,
                serde_json::json!({ "error": "filesystem worker failed" }),
                Vec::new(),
            ),
        };
        if let Some((r, c)) = reporter {
            r.returned(c, outcome.0.clone());
        }
        outcome
    }
}

pub(super) struct CancelOnDrop(pub(super) CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(super) fn stopped_content(control: &CallControl) -> (ToolResultStatus, serde_json::Value) {
    let status = if control.is_cancelled() {
        ToolResultStatus::Cancelled
    } else {
        ToolResultStatus::TimedOut
    };
    (
        status,
        serde_json::json!({"error":"operation stopped before obtaining a result"}),
    )
}

fn search_not_started_content(control: &CallControl) -> (ToolResultStatus, serde_json::Value) {
    let cause = if control.is_cancelled() {
        "the work was stopped while this search was waiting for the previous search"
    } else {
        "the deadline expired while this search was waiting for the previous search"
    };
    (
        ToolResultStatus::Rejected,
        serde_json::json!({
            "error": "the search was not started",
            "reason": format!(
                "searches in one session run one at a time; {cause}, so no process was started"
            ),
        }),
    )
}
