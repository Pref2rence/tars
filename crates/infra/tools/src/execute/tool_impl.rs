//! Per-work `Tool` and `ManagedTool` implementations bound to [`WorkspaceTools`].

#![cfg_attr(not(unix), allow(dead_code, unused_imports, unused_variables))]

use super::command_ops::{
    AttachedCommand, StagedCommand, decode_tool_params, execute_command, execute_search,
    prepare_command,
};
use super::definitions::workspace_tool_definition;
use super::shared::{CancelOnDrop, WorkspaceTools, stopped_content};
use crate::control::{OperationControl, OperationError};
use crate::lifecycle::{
    ApprovalPreview, BatchPrepareState, CommandPreviewTarget, ExecutionGrant, ManagedTool,
    PrepareRejection, PreparedCall, ToolCallIntent, managed_tool_metadata, result,
    result_with_media,
};
use crate::operations::{execute_prepared_write, precheck_edit, precheck_write, run};
use crate::parameters::{Params, requests_outside_sandbox};
use crate::protected::PreparedWrite;
use crate::resources::OperationGuard;
use crate::workspace::Workspace;
use async_trait::async_trait;
use causa::kernel::{
    CallAttachments, CallControl, ControlError, Tool, ToolCallContext, ToolDefinition,
    ToolMetadata, ToolOutput, ToolResultPayload, ToolResultStatus,
};
use std::sync::Arc;
use std::time::Duration;
use tars_execution::session::ToolReporter;
use tars_kernel::definition::WorkspaceTool;
use tars_kernel::policy::ToolPermissionClass;
use tokio_util::sync::CancellationToken;

/// Non-persisted call attachment carrying a prechecked write into `Tool::execute`.
struct AttachedWrite(Arc<PreparedWrite>);

#[derive(Clone)]
struct WorkspaceToolImpl {
    shared: Arc<WorkspaceTools>,
    kind: WorkspaceTool,
    reporter: ToolReporter,
}

fn stopped(call: &ToolCallContext, control: &CallControl) -> ToolResultPayload {
    let (status, content) = stopped_content(control);
    result(call, status, content)
}

impl WorkspaceTools {
    /// Instantiate enabled built-in workspace tools for a single turn's reporter.
    pub fn bind_work(
        self: &Arc<Self>,
        selected: &[WorkspaceTool],
        reporter: ToolReporter,
    ) -> Vec<Arc<dyn Tool>> {
        selected
            .iter()
            .map(|kind| {
                Arc::new(WorkspaceToolImpl {
                    shared: self.clone(),
                    kind: *kind,
                    reporter: reporter.clone(),
                }) as Arc<dyn Tool>
            })
            .collect()
    }

    /// Alias for [`Self::bind_work`] used by integration test suites.
    #[cfg(any(test, feature = "test-support"))]
    pub fn bind_for_test(
        self: &Arc<Self>,
        selected: &[WorkspaceTool],
        reporter: ToolReporter,
    ) -> Vec<Arc<dyn Tool>> {
        self.bind_work(selected, reporter)
    }

    /// Instantiate tools paired with their [`ManagedTool`] policy handles (tests only).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn bind_managed_for_test(
        self: &Arc<Self>,
        selected: &[WorkspaceTool],
        reporter: ToolReporter,
    ) -> Vec<(Arc<dyn Tool>, Arc<dyn ManagedTool>)> {
        self.bind_work(selected, reporter)
            .into_iter()
            .map(|tool| {
                let managed = tool
                    .metadata()
                    .get::<Arc<dyn ManagedTool>>()
                    .cloned()
                    .expect("workspace tool must declare ManagedTool metadata");
                (tool, managed)
            })
            .collect()
    }
}

impl WorkspaceToolImpl {
    async fn prepare_write_or_edit(
        &self,
        call: &ToolCallContext,
        batch_state: &mut BatchPrepareState,
        control: &CallControl,
    ) -> Result<PreparedCall, PrepareRejection> {
        let params = decode_tool_params(&self.shared, self.kind, call)
            .map_err(PrepareRejection::rejected)?;

        let (raw_path, tool_label) = match &params {
            Params::Write(p) => (&p.path, WorkspaceTool::WriteFile.name()),
            Params::Edit(p) => (&p.path, WorkspaceTool::EditFile.name()),
            _ => return Err(PrepareRejection::rejected("invalid write tool parameters")),
        };

        match Workspace::components(raw_path) {
            Ok(components) if !components.is_empty() => {}
            Ok(_) => {
                return Err(PrepareRejection::rejected(format!(
                    "{tool_label} requires a file path"
                )));
            }
            Err(err) => return Err(PrepareRejection::rejected(err.to_string())),
        }

        let seen_write_targets = batch_state.seen_write_targets();

        // Inspect under the same operation permits that execution uses.
        let acquire = async {
            let local = self.shared.local.clone().acquire_owned().await.ok()?;
            let host = self.shared.host.slots.clone().acquire_owned().await.ok()?;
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
            let status = if control.is_cancelled() {
                ToolResultStatus::Cancelled
            } else {
                ToolResultStatus::TimedOut
            };
            return Err(PrepareRejection::with_output(
                status,
                ToolOutput::new(
                    serde_json::json!({"error":"operation stopped before obtaining a result"}),
                ),
            ));
        };
        if control.check().is_err() {
            let status = if control.is_cancelled() {
                ToolResultStatus::Cancelled
            } else {
                ToolResultStatus::TimedOut
            };
            return Err(PrepareRejection::with_output(
                status,
                ToolOutput::new(
                    serde_json::json!({"error":"operation stopped before obtaining a result"}),
                ),
            ));
        }

        let dropstop = CancellationToken::new();
        let _cancel = CancelOnDrop(dropstop.clone());
        let worker_control = OperationControl {
            call: control.clone(),
            dropstop,
            counters: self.shared.counters.clone(),
            host_counters: self.shared.host.counters.clone(),
        };
        let shared = self.shared.clone();
        let worker = self.reporter.spawn_blocking(move || {
            if worker_control.check().is_err() {
                return Err(OperationError::Control(ControlError::Cancelled));
            }
            let guard = OperationGuard {
                counters: shared.counters.clone(),
                host_counters: shared.host.counters.clone(),
                _local: local,
                _host: host,
            };
            guard.start();
            match &params {
                Params::Write(p) => precheck_write(
                    shared.workspace(),
                    p,
                    shared.limits(),
                    shared.write_limits(),
                    shared.observations(),
                    &seen_write_targets,
                    shared.protected_storage(),
                    &worker_control,
                ),
                Params::Edit(p) => precheck_edit(
                    shared.workspace(),
                    p,
                    shared.limits(),
                    shared.write_limits(),
                    shared.observations(),
                    &seen_write_targets,
                    shared.protected_storage(),
                    &worker_control,
                ),
                _ => unreachable!(),
            }
        });

        match worker.await {
            Ok(Ok(prepared)) => {
                let _ = batch_state.record_write_target(prepared.target_key.clone());
                Ok(PreparedCall::new(prepared))
            }
            Ok(Err(err)) => {
                let mut payload = result(
                    call,
                    err.status(),
                    serde_json::json!({ "error": err.to_string() }),
                );
                if serde_json::to_vec(&payload).map_or(true, |bytes| {
                    bytes.len() > self.shared.limits.max_output_bytes
                }) {
                    payload.output.content = serde_json::json!({
                        "truncated": true,
                        "complete": false,
                        "limit_reason": "output_bytes"
                    });
                }
                Err(PrepareRejection::with_output(
                    payload.status,
                    payload.output,
                ))
            }
            Err(_) => Err(PrepareRejection::with_output(
                ToolResultStatus::Failed,
                ToolOutput::new(serde_json::json!({ "error": "filesystem worker failed" })),
            )),
        }
    }
}

#[async_trait]
impl ManagedTool for WorkspaceToolImpl {
    fn classify(&self, arguments: &serde_json::Value) -> ToolCallIntent {
        match self.kind {
            WorkspaceTool::ListDirectory
            | WorkspaceTool::ReadFile
            | WorkspaceTool::SearchText
            | WorkspaceTool::FindFiles => ToolCallIntent {
                class: ToolPermissionClass::KnownReadOnly,
                command_subject: None,
            },
            WorkspaceTool::WriteFile | WorkspaceTool::EditFile => ToolCallIntent {
                class: ToolPermissionClass::BuiltinWrite,
                command_subject: None,
            },
            WorkspaceTool::RunCommand => {
                let class = if requests_outside_sandbox(arguments) {
                    ToolPermissionClass::CommandOutsideSandbox
                } else {
                    ToolPermissionClass::BuiltinCommand
                };
                let command_subject = arguments
                    .as_object()
                    .and_then(|obj| obj.get("command"))
                    .and_then(|value| value.as_str())
                    .map(str::to_owned);
                ToolCallIntent {
                    class,
                    command_subject,
                }
            }
        }
    }

    async fn prepare(
        &self,
        call: &ToolCallContext,
        batch_state: &mut BatchPrepareState,
        control: &CallControl,
    ) -> Result<PreparedCall, PrepareRejection> {
        match self.kind {
            WorkspaceTool::WriteFile | WorkspaceTool::EditFile => {
                self.prepare_write_or_edit(call, batch_state, control).await
            }
            WorkspaceTool::RunCommand => {
                let params = decode_tool_params(&self.shared, self.kind, call)
                    .map_err(PrepareRejection::rejected)?;
                prepare_command(&self.shared, call, params)
            }
            WorkspaceTool::ListDirectory
            | WorkspaceTool::ReadFile
            | WorkspaceTool::SearchText
            | WorkspaceTool::FindFiles => Ok(PreparedCall::empty()),
        }
    }

    fn approval_preview(
        &self,
        _call: &ToolCallContext,
        prepared: &PreparedCall,
    ) -> Option<ApprovalPreview> {
        match self.kind {
            WorkspaceTool::WriteFile | WorkspaceTool::EditFile => {
                let prepared = prepared.downcast_ref::<PreparedWrite>()?;
                Some(ApprovalPreview::FileWrite {
                    path: prepared.path.clone(),
                    action: prepared.action,
                    diff: prepared.diff.clone(),
                })
            }
            WorkspaceTool::RunCommand => {
                let staged = prepared.downcast_ref::<StagedCommand>()?;
                let target = if staged.prepared.outside_sandbox {
                    CommandPreviewTarget::Outside {
                        justification: staged.justification.clone().unwrap_or_default(),
                    }
                } else {
                    CommandPreviewTarget::Sandboxed {
                        network: staged.network,
                    }
                };
                Some(ApprovalPreview::Command {
                    command: staged.prepared.command.clone(),
                    workdir: staged.display_workdir.clone(),
                    timeout_secs: staged.prepared.timeout_secs,
                    target,
                })
            }
            WorkspaceTool::ListDirectory
            | WorkspaceTool::ReadFile
            | WorkspaceTool::SearchText
            | WorkspaceTool::FindFiles => None,
        }
    }

    fn attach_prepared(
        &self,
        attachments: &mut CallAttachments,
        prepared: PreparedCall,
        grant: ExecutionGrant,
    ) {
        match self.kind {
            WorkspaceTool::WriteFile | WorkspaceTool::EditFile => {
                if let Some(prepared) = prepared.downcast::<PreparedWrite>() {
                    attachments.insert(AttachedWrite(Arc::new(prepared)));
                }
            }
            WorkspaceTool::RunCommand => {
                if let Some(staged) = prepared.downcast::<StagedCommand>() {
                    attachments.insert(AttachedCommand {
                        prepared: staged.prepared,
                        grant,
                    });
                }
            }
            WorkspaceTool::ListDirectory
            | WorkspaceTool::ReadFile
            | WorkspaceTool::SearchText
            | WorkspaceTool::FindFiles => {}
        }
    }
}

#[async_trait]
impl Tool for WorkspaceToolImpl {
    fn definition(&self) -> ToolDefinition {
        workspace_tool_definition(
            self.kind,
            &self.shared.limits,
            &self.shared.write_limits,
            self.shared.command_settings(),
        )
    }

    fn metadata(&self) -> ToolMetadata {
        managed_tool_metadata(Arc::new(self.clone()))
    }

    async fn execute(
        &self,
        call: &ToolCallContext,
        control: &CallControl,
        _store: Option<&dyn causa::kernel::ArtifactStore>,
    ) -> ToolResultPayload {
        if self.kind == WorkspaceTool::RunCommand {
            return execute_command(&self.shared, &self.reporter, self.kind, call, control).await;
        }
        let (prepared_write, params) = match self.kind {
            WorkspaceTool::WriteFile | WorkspaceTool::EditFile => {
                if call.input.tool_name != self.kind.name() {
                    let output = result(
                        call,
                        ToolResultStatus::Rejected,
                        serde_json::json!({"error": "tool name does not match bound capability"}),
                    );
                    self.reporter.returned(call, output.status.clone());
                    return output;
                }
                let prepared = call
                    .attachment::<AttachedWrite>()
                    .map(|attached| Arc::clone(&attached.0));
                let Some(prepared) = prepared else {
                    let output = result(
                        call,
                        ToolResultStatus::Rejected,
                        serde_json::json!({"error": "write operation was not prepared by precheck"}),
                    );
                    self.reporter.returned(call, output.status.clone());
                    return output;
                };
                (Some(prepared), None)
            }
            _ => {
                let params = match decode_tool_params(&self.shared, self.kind, call) {
                    Ok(params) => params,
                    Err(error) => {
                        let output = result(
                            call,
                            ToolResultStatus::Rejected,
                            serde_json::json!({"error": error}),
                        );
                        self.reporter.returned(call, output.status.clone());
                        return output;
                    }
                };
                if self.kind == WorkspaceTool::SearchText {
                    return execute_search(&self.shared, &self.reporter, call, control, params)
                        .await;
                }
                let (status, content, media) = self
                    .shared
                    .execute_fs_readonly_inner(params, true, control, Some((&self.reporter, call)))
                    .await;
                return result_with_media(call, status, content, media);
            }
        };

        let control =
            control.with_timeout(Duration::from_secs(self.shared.limits.call_timeout_secs));
        self.reporter.waiting(call);
        #[cfg(any(test, feature = "test-support"))]
        self.shared
            .host
            .counters
            .test_wrappers_entered
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let acquire = async {
            let local = self.shared.local.clone().acquire_owned().await.ok()?;
            let host = self.shared.host.slots.clone().acquire_owned().await.ok()?;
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
            return stopped(call, &control);
        };
        if control.check().is_err() {
            return stopped(call, &control);
        }
        let dropstop = CancellationToken::new();
        let _cancel = CancelOnDrop(dropstop.clone());
        let worker_control = OperationControl {
            call: control.clone(),
            dropstop,
            counters: self.shared.counters.clone(),
            host_counters: self.shared.host.counters.clone(),
        };
        let shared = self.shared.clone();
        let call_owned = call.clone();
        let reporter = self.reporter.clone();
        let worker = self.reporter.spawn_blocking(move || {
            if worker_control.check().is_err() {
                return stopped(&call_owned, &worker_control.call);
            }
            let guard = OperationGuard {
                counters: shared.counters.clone(),
                host_counters: shared.host.counters.clone(),
                _local: local,
                _host: host,
            };
            guard.start();
            reporter.running(&call_owned);
            #[cfg(any(test, feature = "test-support"))]
            if let Some(gate) = shared.gate.lock().expect("gate lock").clone() {
                gate.pause(false);
            }
            let output = if let Some(prepared) = &prepared_write {
                execute_prepared_write(
                    &shared.workspace,
                    prepared,
                    &shared.write_limits,
                    &shared.observations,
                    Some(&shared.staged_checkpoint_files),
                    &worker_control,
                    #[cfg(any(test, feature = "test-support"))]
                    &shared.write_gate,
                )
            } else {
                run(
                    &shared.workspace,
                    params
                        .as_ref()
                        .expect("non-write operations always decode params"),
                    &shared.limits,
                    &shared.write_limits,
                    &shared.observations,
                    &worker_control,
                    #[cfg(any(test, feature = "test-support"))]
                    &shared.write_gate,
                )
            };
            let mut output = match output {
                Ok(content) => result(&call_owned, ToolResultStatus::Succeeded, content),
                Err(error) => result(
                    &call_owned,
                    error.status(),
                    serde_json::json!({"error":error.to_string()}),
                ),
            };
            // Bound the entire serialized result, including identity and JSON escaping.
            if serde_json::to_vec(&output)
                .map_or(true, |bytes| bytes.len() > shared.limits.max_output_bytes)
            {
                output.output.content =
                    serde_json::json!({"truncated":true,"complete":false,"limit_reason":"output_bytes"});
            }
            #[cfg(any(test, feature = "test-support"))]
            if let Some(gate) = shared.gate.lock().expect("gate lock").clone() {
                gate.pause(true);
            }
            output
        });
        // Report `Returned` only after `worker.await` resolves on the caller's
        // async task so observers cannot race ahead of Causa's `tasks.next()`.
        let output = match worker.await {
            Ok(output) => output,
            Err(_) => result(
                call,
                ToolResultStatus::Failed,
                serde_json::json!({"error":"filesystem worker failed"}),
            ),
        };
        self.reporter.returned(call, output.status.clone());
        output
    }
}
