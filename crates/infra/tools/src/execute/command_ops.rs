//! Command (`run_command`) and search (`search_text`) execution helpers on [`WorkspaceTools`].

#![cfg_attr(not(unix), allow(dead_code, unused_imports, unused_variables))]

use super::shared::WorkspaceTools;
use crate::command::{CommandHandoffContext, CommandRuntime, PreparedCommand, bounded_timeout};
use crate::lifecycle::{ExecutionGrant, PrepareRejection, PreparedCall, result};
use crate::parameters::Params;
use causa::kernel::{CallControl, ToolCallContext, ToolResultPayload, ToolResultStatus};
use std::time::Duration;
use tars_execution::session::ToolReporter;
use tars_kernel::definition::{CommandNetwork, WorkspaceTool};

pub(super) struct StagedCommand {
    pub(super) prepared: PreparedCommand,
    pub(super) display_workdir: String,
    pub(super) network: CommandNetwork,
    pub(super) justification: Option<String>,
}

/// Non-persisted call attachment carrying a prechecked command and grant into `Tool::execute`.
pub(super) struct AttachedCommand {
    pub(super) prepared: PreparedCommand,
    pub(super) grant: ExecutionGrant,
}

/// A command stopped while queued never started a process, so it is rejected
/// rather than reported as timed out or cancelled: the model cannot read it as
/// a command that hung, and repair warnings treat those statuses as executed.
fn not_started(call: &ToolCallContext, control: &CallControl) -> ToolResultPayload {
    let cause = if control.is_cancelled() {
        "the work was stopped while this command was waiting for the previous command"
    } else {
        "the deadline expired while this command was waiting for the previous command"
    };
    result(
        call,
        ToolResultStatus::Rejected,
        serde_json::json!({
            "error": "the command was not started",
            "reason": format!(
                "commands in one session run one at a time; {cause}, so no process was started"
            ),
        }),
    )
}

#[allow(clippy::result_large_err)]
pub(super) fn prepare_command(
    shared: &WorkspaceTools,
    _call: &ToolCallContext,
    params: Params,
) -> Result<PreparedCall, PrepareRejection> {
    let Params::Command(params) = params else {
        return Err(PrepareRejection::rejected("invalid command parameters"));
    };
    let Some(runtime) = shared.command.as_ref() else {
        return Err(PrepareRejection::rejected(
            "command runtime is not available",
        ));
    };
    let prepared = runtime.check(&params).map_err(PrepareRejection::rejected)?;
    let display_workdir = params.workdir.unwrap_or_else(|| ".".into());
    Ok(PreparedCall::new(StagedCommand {
        prepared,
        display_workdir,
        network: shared.command_settings.network,
        justification: params.justification,
    }))
}

async fn execute_prepared_command(
    shared: &WorkspaceTools,
    reporter: &ToolReporter,
    runtime: &CommandRuntime,
    prepared: &PreparedCommand,
    grant: ExecutionGrant,
    call: &ToolCallContext,
    control: &CallControl,
) -> ToolResultPayload {
    if prepared.outside_sandbox && !grant.allow_outside_sandbox {
        let output = result(
            call,
            ToolResultStatus::Rejected,
            serde_json::json!({
                "error": "outside-sandbox execution was not granted"
            }),
        );
        reporter.returned(call, output.status.clone());
        return output;
    }
    if prepared.background {
        reporter.waiting(call);
        reporter.running(call);
        let owner_agent_id = shared.owner_agent_id.as_deref().unwrap_or("main");
        let execution =
            runtime.spawn_background(prepared, grant, &shared.background_shells, owner_agent_id);
        let mut output = result(call, execution.status, execution.content);
        if serde_json::to_vec(&output)
            .map_or(true, |bytes| bytes.len() > shared.limits.max_output_bytes)
        {
            output.output.content = serde_json::json!({
                "truncated": true,
                "complete": false,
                "limit_reason": "output_bytes"
            });
        }
        reporter.returned(call, output.status.clone());
        return output;
    }
    let command_control = control.with_timeout(bounded_timeout(
        control.deadline(),
        Duration::from_secs(prepared.timeout_secs),
    ));
    reporter.waiting(call);
    let Some(permit) = runtime.acquire(&command_control).await else {
        let output = not_started(call, &command_control);
        reporter.returned(call, output.status.clone());
        return output;
    };
    reporter.running(call);
    let handoff = CommandHandoffContext {
        registry: shared.background_shells.clone(),
        owner_agent_id: shared
            .owner_agent_id
            .clone()
            .unwrap_or_else(|| "main".to_owned()),
        is_user_shell: false,
    };
    let execution = runtime
        .run(
            prepared,
            grant,
            permit,
            &command_control,
            shared.limits.max_output_bytes,
            Some(handoff),
        )
        .await;
    let mut output = result(call, execution.status, execution.content);
    if serde_json::to_vec(&output)
        .map_or(true, |bytes| bytes.len() > shared.limits.max_output_bytes)
    {
        output.output.content = serde_json::json!({
            "truncated": true,
            "complete": false,
            "limit_reason": "output_bytes"
        });
    }
    reporter.returned(call, output.status.clone());
    output
}

pub(super) fn decode_tool_params(
    shared: &WorkspaceTools,
    kind: WorkspaceTool,
    call: &ToolCallContext,
) -> Result<Params, String> {
    if call.input.tool_name != kind.name() {
        return Err("tool name does not match bound capability".to_owned());
    }
    #[cfg(any(test, feature = "test-support"))]
    if kind == WorkspaceTool::RunCommand {
        shared
            .command_decode_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    Params::decode(
        kind,
        &call.input.arguments,
        &shared.limits,
        &shared.write_limits,
        shared.command_settings(),
        shared.workspace.root_path(),
    )
    .map_err(|error| error.into_owned())
}

pub(super) async fn execute_command(
    shared: &WorkspaceTools,
    reporter: &ToolReporter,
    kind: WorkspaceTool,
    call: &ToolCallContext,
    control: &CallControl,
) -> ToolResultPayload {
    if call.input.tool_name != kind.name() {
        let output = result(
            call,
            ToolResultStatus::Rejected,
            serde_json::json!({ "error": "tool name does not match bound capability" }),
        );
        reporter.returned(call, output.status.clone());
        return output;
    }
    if let Some(attached) = call.attachment::<AttachedCommand>() {
        let Some(runtime) = shared.command.as_ref() else {
            let output = result(
                call,
                ToolResultStatus::Rejected,
                serde_json::json!({ "error": "command runtime is not available" }),
            );
            reporter.returned(call, output.status.clone());
            return output;
        };
        return execute_prepared_command(
            shared,
            reporter,
            runtime,
            &attached.prepared,
            attached.grant,
            call,
            control,
        )
        .await;
    }

    // Direct unit-test fallback when execute() is invoked without prepare/attach_prepared.
    let params = match decode_tool_params(shared, kind, call) {
        Ok(Params::Command(params)) => params,
        Ok(_) => {
            let output = result(
                call,
                ToolResultStatus::Rejected,
                serde_json::json!({ "error": "invalid command parameters" }),
            );
            reporter.returned(call, output.status.clone());
            return output;
        }
        Err(error) => {
            let output = result(
                call,
                ToolResultStatus::Rejected,
                serde_json::json!({ "error": error }),
            );
            reporter.returned(call, output.status.clone());
            return output;
        }
    };
    if params.outside_sandbox == Some(true) {
        let output = result(
            call,
            ToolResultStatus::Rejected,
            serde_json::json!({
                "error": "outside-sandbox execution was not granted"
            }),
        );
        reporter.returned(call, output.status.clone());
        return output;
    }
    let Some(runtime) = shared.command.as_ref() else {
        let output = result(
            call,
            ToolResultStatus::Rejected,
            serde_json::json!({ "error": "command runtime is not available" }),
        );
        reporter.returned(call, output.status.clone());
        return output;
    };
    let prepared = match runtime.check(&params) {
        Ok(prepared) => prepared,
        Err(error) => {
            let output = result(
                call,
                ToolResultStatus::Rejected,
                serde_json::json!({ "error": error }),
            );
            reporter.returned(call, output.status.clone());
            return output;
        }
    };
    execute_prepared_command(
        shared,
        reporter,
        runtime,
        &prepared,
        ExecutionGrant::default(),
        call,
        control,
    )
    .await
}

pub(super) async fn execute_search(
    shared: &WorkspaceTools,
    reporter: &ToolReporter,
    call: &ToolCallContext,
    control: &CallControl,
    params: Params,
) -> ToolResultPayload {
    let Params::Search(params) = params else {
        return result(
            call,
            ToolResultStatus::Rejected,
            serde_json::json!({ "error": "invalid search parameters" }),
        );
    };
    let (status, content) = shared
        .execute_search_inner(params, control, Some((reporter, call)))
        .await;
    result(call, status, content)
}
