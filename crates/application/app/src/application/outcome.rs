use crate::assembly::{AssemblyError, CredentialUnavailableReason};
use causa::kernel::ControlError;
use causa::runtime::{TurnInterruption, TurnResult};
use tars_execution::session::{ModelFailure, WorkResult, WorkerFault};
use tars_extensions::mcp::McpStartError;

/// Unified, presentation-ready description of one finished work result.
///
/// Defined once in `tars-app` so entry points share a single vocabulary for
/// machine-readable kinds, user-facing summaries, actionable hints and raw
/// diagnostic details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkOutcome {
    /// Stable lower-case outcome kind for machine output and exit-code mapping.
    pub kind: &'static str,
    /// One-line user-facing summary of what happened.
    pub summary: String,
    /// Optional actionable suggestion for resolving or following up on the outcome.
    pub hint: Option<String>,
    /// Underlying model failure or unrecognized stop details, when applicable.
    pub model_failure: Option<ModelFailure>,
    /// Optional raw underlying error detail; entry points escape before display.
    pub detail: Option<String>,
}

impl WorkOutcome {
    /// Describe any terminal [`WorkResult`] using the shared core vocabulary.
    pub fn of(result: &WorkResult) -> Self {
        match result {
            WorkResult::Run(TurnResult::Completed { .. }) => Self::simple("completed", "Completed"),
            WorkResult::StoppedBeforeRun(ControlError::Cancelled)
            | WorkResult::Run(TurnResult::Interrupted {
                cause: TurnInterruption::Cancelled { .. },
            }) => Self::simple("cancelled", "Cancelled"),
            WorkResult::StoppedBeforeRun(ControlError::TimedOut)
            | WorkResult::Run(TurnResult::Interrupted {
                cause: TurnInterruption::DeadlineExceeded { .. },
            }) => Self {
                kind: "timed_out",
                summary: "Timed out".to_owned(),
                hint: Some("work deadline exceeded".to_owned()),
                model_failure: None,
                detail: None,
            },
            WorkResult::Run(TurnResult::Interrupted { cause }) => Self::from_interruption(cause),
            WorkResult::AssemblyFailed(error) => {
                if let Some(assembly_error) = error.downcast_ref::<AssemblyError>() {
                    Self::from_assembly_error(assembly_error)
                } else if let Some(mcp_error) = error.downcast_ref::<McpStartError>() {
                    Self::from_mcp_start_error(mcp_error)
                } else {
                    Self {
                        kind: "assembly_failed",
                        summary: "Session assembly failed".to_owned(),
                        hint: Some(
                            "check session configuration, tools and runtime resources".to_owned(),
                        ),
                        model_failure: None,
                        detail: Some(error.to_string()),
                    }
                }
            }
            WorkResult::Faulted(fault) => Self::from_fault(fault),
        }
    }

    /// Describe a typed [`AssemblyError`] without string flattening.
    pub fn from_assembly_error(error: &AssemblyError) -> Self {
        match error {
            AssemblyError::Definition(definition_error) => Self {
                kind: "assembly_failed",
                summary: "Invalid session definition".to_owned(),
                hint: Some("check the session definition or profile settings".to_owned()),
                model_failure: None,
                detail: Some(definition_error.to_string()),
            },
            AssemblyError::CredentialUnavailable(reason) => match reason {
                CredentialUnavailableReason::Environment { variable } => Self {
                    kind: "assembly_failed",
                    summary: "API key environment variable is missing, non-Unicode or blank"
                        .to_owned(),
                    hint: Some(format!(
                        "set {variable} in the environment (export {variable}=...) or pass --api-key-env"
                    )),
                    model_failure: None,
                    detail: None,
                },
                CredentialUnavailableReason::StoreDisabled { name } => Self {
                    kind: "assembly_failed",
                    summary: format!(
                        "API key credential '{name}' is unavailable because credentials store is disabled"
                    ),
                    hint: Some(format!(
                        "omit --no-config and run `tars auth set {name}`, or pass --api-key-env <VAR>"
                    )),
                    model_failure: None,
                    detail: None,
                },
                CredentialUnavailableReason::StoreMissing { name } => Self {
                    kind: "assembly_failed",
                    summary: format!(
                        "API key credential '{name}' was not found in credentials store"
                    ),
                    hint: Some(format!(
                        "run `tars auth set {name}` or pass --api-key-env <VAR>"
                    )),
                    model_failure: None,
                    detail: None,
                },
                CredentialUnavailableReason::StoreInsecurePermissions { path } => Self {
                    kind: "assembly_failed",
                    summary: "API key credentials file has insecure permissions".to_owned(),
                    hint: Some(format!("run: chmod 600 {}", path.display())),
                    model_failure: None,
                    detail: None,
                },
                CredentialUnavailableReason::StoreInvalid { name, reason } => Self {
                    kind: "assembly_failed",
                    summary: format!(
                        "API key credential '{name}' cannot be loaded from credentials store"
                    ),
                    hint: Some(format!(
                        "fix or recreate credentials.toml with `tars auth set {name}`, or pass --api-key-env <VAR>"
                    )),
                    model_failure: None,
                    detail: Some(reason.clone()),
                },
            },
            AssemblyError::Workspace(workspace_error) => Self {
                kind: "assembly_failed",
                summary: "Workspace resource unavailable".to_owned(),
                hint: Some(
                    "check that the workspace root directory exists and is accessible".to_owned(),
                ),
                model_failure: None,
                detail: Some(workspace_error.to_string()),
            },
            AssemblyError::CommandUnavailable(reason) => Self {
                kind: "assembly_failed",
                summary: "Command tool unavailable".to_owned(),
                hint: Some("check platform sandbox support or disable run_command".to_owned()),
                model_failure: None,
                detail: Some(reason.clone()),
            },
            AssemblyError::SearchUnavailable(reason) => Self {
                kind: "assembly_failed",
                summary: "Search tool unavailable".to_owned(),
                hint: Some(
                    "check external ripgrep installation (tars tools status) or workspace access"
                        .to_owned(),
                ),
                model_failure: None,
                detail: Some(reason.clone()),
            },
            AssemblyError::McpStart(mcp_error) => Self::from_mcp_start_error(mcp_error),
        }
    }

    fn from_mcp_start_error(error: &McpStartError) -> Self {
        Self {
            kind: "assembly_failed",
            summary: format!(
                "Required MCP server '{}' failed to start",
                error.server_id()
            ),
            hint: Some(format!(
                "check server '{}' in mcp.json or mark it non-required",
                error.server_id()
            )),
            model_failure: None,
            detail: Some(error.reason().to_owned()),
        }
    }

    fn from_interruption(cause: &TurnInterruption) -> Self {
        match cause {
            TurnInterruption::Cancelled { .. } => Self::simple("cancelled", "Cancelled"),
            TurnInterruption::DeadlineExceeded { .. } => Self {
                kind: "timed_out",
                summary: "Timed out".to_owned(),
                hint: Some("work deadline exceeded".to_owned()),
                model_failure: None,
                detail: None,
            },
            TurnInterruption::ModelMaxTokens { .. } => Self {
                kind: "max_tokens",
                summary: "Output reached max_tokens".to_owned(),
                hint: Some("raise max_tokens and submit new work".to_owned()),
                model_failure: None,
                detail: None,
            },
            TurnInterruption::ModelContextWindowExceeded { .. } => Self {
                kind: "context_window_exceeded",
                summary: "Conversation no longer fits the model's context window".to_owned(),
                hint: Some("compact the session before submitting new work".to_owned()),
                model_failure: None,
                detail: None,
            },
            TurnInterruption::ModelRefusal { .. } => Self {
                kind: "refused",
                summary: "The model refused the request".to_owned(),
                hint: None,
                model_failure: None,
                detail: None,
            },
            TurnInterruption::ModelStopUnrecognized { output, .. } => {
                let failure = ModelFailure::unrecognized_stop(output);
                Self {
                    kind: "stop_unrecognized",
                    summary: "Provider stopped for an unrecognized reason".to_owned(),
                    hint: Some(failure.hint.to_owned()),
                    detail: Some(failure.detail.clone()),
                    model_failure: Some(failure),
                }
            }
            TurnInterruption::MaxModelRounds { limit, .. } => Self {
                kind: "max_model_rounds",
                summary: "Model round limit reached".to_owned(),
                hint: Some(format!(
                    "limit of {limit} model rounds reached; submit new work to continue"
                )),
                model_failure: None,
                detail: None,
            },
            TurnInterruption::MaxToolCalls { limit, .. } => Self {
                kind: "max_tool_calls",
                summary: "Tool call limit reached".to_owned(),
                hint: Some(format!(
                    "limit of {limit} tool calls exceeded; submit new work to continue"
                )),
                model_failure: None,
                detail: None,
            },
            TurnInterruption::ModelCallFailed { error, .. } => {
                let failure = ModelFailure::of(error);
                let summary = model_failure_summary(failure.kind).to_owned();
                Self {
                    kind: "model_failed",
                    summary,
                    hint: Some(failure.hint.to_owned()),
                    detail: Some(failure.detail.clone()),
                    model_failure: Some(failure),
                }
            }
            TurnInterruption::PrepareFailed { error, .. } => Self {
                kind: "prepare_failed",
                summary: "Context preparation failed".to_owned(),
                hint: Some("check context materials and compaction settings".to_owned()),
                model_failure: None,
                detail: Some(error.to_string()),
            },
            TurnInterruption::ToolCatalogFailed { error, .. } => Self {
                kind: "tool_catalog_failed",
                summary: "Tool binding failed".to_owned(),
                hint: Some("check enabled workspace tools and MCP tool definitions".to_owned()),
                model_failure: None,
                detail: Some(error.to_string()),
            },
            TurnInterruption::ToolProcessingFailed { error, .. } => Self {
                kind: "tool_processing_failed",
                summary: "Tool processing failed".to_owned(),
                hint: Some("inspect pending tool calls or repair interrupted materials".to_owned()),
                model_failure: None,
                detail: Some(error.to_string()),
            },
            TurnInterruption::UnknownToolOutcome { .. } => Self {
                kind: "unknown_tool_outcome",
                summary: "A tool call ended with an unknown outcome".to_owned(),
                hint: Some("verify any external side effects before retrying".to_owned()),
                model_failure: None,
                detail: None,
            },
            TurnInterruption::ToolChangeCommitFailed { error, .. } => Self {
                kind: "context_commit_failed",
                summary: "Tool change could not be committed".to_owned(),
                hint: Some("inspect or repair session materials before continuing".to_owned()),
                model_failure: None,
                detail: Some(error.to_string()),
            },
            TurnInterruption::ModelConversionFailed { error, .. } => Self {
                kind: "context_commit_failed",
                summary: "Model output could not be converted to context blocks".to_owned(),
                hint: Some("inspect or repair session materials before continuing".to_owned()),
                model_failure: None,
                detail: Some(error.to_string()),
            },
            TurnInterruption::ModelBatchFailed { error, .. } => Self {
                kind: "context_commit_failed",
                summary: "Model tool calls could not form a batch".to_owned(),
                hint: Some("inspect or repair session materials before continuing".to_owned()),
                model_failure: None,
                detail: Some(error.to_string()),
            },
            TurnInterruption::ModelCommitFailed { error, .. } => Self {
                kind: "context_commit_failed",
                summary: "Model output could not be committed".to_owned(),
                hint: Some("inspect or repair session materials before continuing".to_owned()),
                model_failure: None,
                detail: Some(error.to_string()),
            },
            TurnInterruption::ToolResultValidationFailed { error, .. } => Self {
                kind: "context_commit_failed",
                summary: "Tool results failed validation".to_owned(),
                hint: Some("inspect or repair session materials before continuing".to_owned()),
                model_failure: None,
                detail: Some(error.to_string()),
            },
            TurnInterruption::ToolCommitFailed { error, .. } => Self {
                kind: "context_commit_failed",
                summary: "Tool results could not be committed".to_owned(),
                hint: Some("inspect or repair session materials before continuing".to_owned()),
                model_failure: None,
                detail: Some(error.to_string()),
            },
            // Future Causa TurnInterruption variants fall back to a generic failure.
            _ => Self {
                kind: "failed",
                summary: "Work interrupted for an unrecognized reason".to_owned(),
                hint: None,
                model_failure: None,
                detail: Some(cause.to_string()),
            },
        }
    }

    fn from_fault(fault: &WorkerFault) -> Self {
        match fault {
            WorkerFault::Panicked { message } => Self {
                kind: "faulted",
                summary: "Worker fault; materials may be unavailable".to_owned(),
                hint: Some("reopen or inspect the session before submitting new work".to_owned()),
                model_failure: None,
                detail: Some(message.clone()),
            },
            WorkerFault::Cancelled => Self {
                kind: "faulted",
                summary: "Worker fault; materials may be unavailable".to_owned(),
                hint: Some(
                    "worker task was cancelled abnormally; reopen the session before submitting new work"
                        .to_owned(),
                ),
                model_failure: None,
                detail: None,
            },
        }
    }

    fn simple(kind: &'static str, summary: &str) -> Self {
        Self {
            kind,
            summary: summary.to_owned(),
            hint: None,
            model_failure: None,
            detail: None,
        }
    }
}

fn model_failure_summary(kind: &'static str) -> &'static str {
    match kind {
        "transient" => "Temporary provider failure",
        "timed_out" => "Model request timed out",
        "cancelled" => "Model request cancelled",
        "invalid_request" => "Model request rejected as invalid",
        "unknown_outcome" => "Response stream ended early; outcome unknown",
        "undecodable" => "Provider response could not be read",
        "credential_rejected" => "Credential rejected by provider",
        "not_found" => "Model or endpoint not found",
        "permanent" => "Model request refused by provider",
        _ => "Model request failed",
    }
}

#[cfg(test)]
mod tests;
