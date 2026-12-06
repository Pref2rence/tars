//! Model-facing `read_command_output` and `stop_command` tool implementations.

use super::capture::{DEFAULT_BACKGROUND_BUFFER_BYTES, FOREGROUND_RESULT_RESERVE};
use super::registry::{BackgroundShellRegistry, StopShellError};
use crate::lifecycle::{ReadOnlyManagedTool, managed_tool_metadata, result as tool_result};
use async_trait::async_trait;
use causa::kernel::{
    CallControl, Tool, ToolCallContext, ToolDefinition, ToolResultPayload, ToolResultStatus,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tars_execution::session::ToolReporter;
use tars_kernel::definition::BuiltinTool;

/// Model-facing [`ToolDefinition`] for `read_command_output`.
pub fn read_command_output_tool_definition() -> ToolDefinition {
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
pub fn stop_command_tool_definition() -> ToolDefinition {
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
pub struct ReadCommandOutputTool {
    registry: Arc<BackgroundShellRegistry>,
    max_output_bytes: usize,
    reporter: ToolReporter,
}

impl ReadCommandOutputTool {
    /// Bind a `read_command_output` tool instance to a background shell registry.
    pub fn new(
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
pub struct StopCommandTool {
    registry: Arc<BackgroundShellRegistry>,
    reporter: ToolReporter,
}

impl StopCommandTool {
    /// Bind a `stop_command` tool instance to a background shell registry.
    pub fn new(registry: Arc<BackgroundShellRegistry>, reporter: ToolReporter) -> Self {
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
