use crate::cli::execute::{
    application_error_message, early_failure, early_failure_with_format, format_terminal_output,
    present_outcome, report_detail,
};
use crate::cli::io::output;
use crate::cli::managed_execution::{self, RecoveryFile, SaveWait};
use crate::cli::output_format::OutputFormat;
use causa::kernel::Context;
use causa::runtime::new_block_id;
use serde_json::json;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use tars_app::application::{
    ApplicationError, CloseOutcome, ClosePolicy, CommitDisposition, Lifecycle, PreparedCreate,
    SaveStatus, SessionHost, SessionSelectorError,
};
use tars_execution::session::ConversationId;
use tars_kernel::definition::SessionDefinition;

pub(in crate::cli::session) async fn resolve_selector(
    host: &SessionHost,
    selector: &str,
    json_output: bool,
) -> Result<ConversationId, ExitCode> {
    let format = if json_output {
        OutputFormat::Json
    } else {
        OutputFormat::Text
    };
    resolve_selector_with_format(host, selector, format).await
}

pub(in crate::cli::session) async fn resolve_selector_with_format(
    host: &SessionHost,
    selector: &str,
    output_format: OutputFormat,
) -> Result<ConversationId, ExitCode> {
    match host.resolve_session_selector(selector).await {
        Ok(id) => Ok(id),
        Err(SessionSelectorError::EmptySelector) => {
            let _ = writeln!(
                io::stderr().lock(),
                "TARS: session selector must not be empty. Use tars session --help."
            );
            Err(ExitCode::from(2))
        }
        Err(error) => Err(early_failure_with_format(output_format, &error.to_string())),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn create(
    store: PathBuf,
    definition: SessionDefinition,
    external_tools: tars_tools::external_tools::ExternalTools,
    model_profiles: std::collections::BTreeMap<String, tars_catalog::agents::ModelProfile>,
    web_search: Option<tars_kernel::definition::WebSearchConfig>,
    session_id_header: Option<String>,
    coordinator: tars_kernel::definition::CoordinatorSettings,
    user_rules_path: Option<PathBuf>,
    credentials_path: Option<PathBuf>,
    trust_workspace_rules: bool,
    trust_workspace_agents: bool,
    trust_workspace_mcp: bool,
    trust_workspace_config: bool,
    load: Option<PathBuf>,
    recovery_dir: PathBuf,
    json_output: bool,
) -> ExitCode {
    let imported_context = match load {
        Some(path) => match tars_app::material::load(path) {
            Ok(context) => Some(context),
            Err(error) => {
                return early_failure(
                    json_output,
                    &format!("initial material load failed: {error}"),
                );
            }
        },
        None => None,
    };
    let prepared = match PreparedCreate::prepare_persistent(definition, imported_context) {
        Ok(prepared) => prepared,
        Err(error) => return early_failure(json_output, &error.to_string()),
    };
    managed_execution::report_prelude_diagnostics(prepared.prelude_diagnostics());
    let recovery_context = prepared.context().clone();
    let id = prepared.conversation_id().clone();
    // Creating saves the definition and closes; it starts no MCP server.
    let host = SessionHost::with_options(
        Some(store),
        tars_app::application::HostOptions {
            connect_mcp_servers: false,
            trust_workspace_mcp,
            trust_workspace_config,
            coordinator,
            web_search,
            session_id_header,
            ..Default::default()
        },
    )
    .expect("default bounds are positive")
    .with_external_tools(external_tools)
    .with_user_rules_path(user_rules_path)
    .with_credentials_path(credentials_path)
    .with_model_profiles(model_profiles);
    let session = match host.create(prepared).await {
        Ok(session) => session,
        Err(error) => {
            let status = host.lookup(&id);
            if let Some(status) = status
                && status.lifecycle == Lifecycle::InitializationBlocked
            {
                let recovered = export_initial_recovery(&recovery_context, &recovery_dir);
                let close = host.close(&status.target, ClosePolicy::DiscardLocal).await;
                let saved_revision = close
                    .as_ref()
                    .ok()
                    .and_then(|outcome| revision(&outcome.save));
                if let Ok(outcome) = &close {
                    report_confirmation(outcome);
                }
                if json_output {
                    let _ = output(&format!(
                        "{}\n",
                        json!({
                            "status":"not_started", "conversation_id":id.as_str(),
                            "work_id":null,"text":"","saved":saved_revision.is_some(),"revision":saved_revision,"error":"initial session save failed",
                            "save_error":error.to_string(),
                            "recovery_file":recovered.as_ref().ok().map(|file| &file.path),
                            "recovery_importable":recovered.as_ref().ok().map(|file| file.importable),
                            "recovery_error":recovered.as_ref().err(),
                            "close_error":close.as_ref().err().map(|e|e.to_string()),
                            "close_outcome":close.as_ref().ok().map(close_value),
                        })
                    ));
                }
                match recovered {
                    Ok(file) => {
                        let _ = writeln!(
                            io::stderr().lock(),
                            "TARS: initial save failed; recovery materials: {}{}",
                            file.path.display(),
                            managed_execution::recovery_limit_warning(file.importable)
                        );
                    }
                    Err(error) => {
                        let _ = writeln!(io::stderr().lock(), "TARS: initial save failed; {error}");
                    }
                }
                return ExitCode::FAILURE;
            }
            return early_failure(json_output, &error.to_string());
        }
    };
    let revision = revision(&session.status().save);
    if trust_workspace_rules {
        if !session.workspace_rules_trusted()
            && let Err(error) = session.trust_workspace_rules().await
        {
            let _ = host.close(&session.target(), ClosePolicy::Save).await;
            return early_failure(json_output, &error.to_string());
        }
    } else {
        managed_execution::report_workspace_rules_notice(&session);
    }
    if trust_workspace_agents {
        if !session.workspace_agents_trusted()
            && let Err(error) = session.trust_workspace_agents().await
        {
            let _ = host.close(&session.target(), ClosePolicy::Save).await;
            return early_failure(json_output, &error.to_string());
        }
    } else {
        managed_execution::report_workspace_agents_notice(&session);
    }
    if trust_workspace_mcp {
        if !session.workspace_mcp_trusted()
            && let Err(error) = session.trust_workspace_mcp(true).await
        {
            let _ = host.close(&session.target(), ClosePolicy::Save).await;
            return early_failure(json_output, &error.to_string());
        }
    } else {
        managed_execution::report_workspace_mcp_notice(&session);
    }
    if trust_workspace_config {
        if !session.workspace_config_trusted()
            && let Err(error) = session.trust_workspace_config().await
        {
            let _ = host.close(&session.target(), ClosePolicy::Save).await;
            return early_failure(json_output, &error.to_string());
        }
    } else {
        managed_execution::report_workspace_config_notice(&session);
    }
    managed_execution::report_command_details(&session);
    if let Err(error) = host.close(&session.target(), ClosePolicy::Save).await {
        return early_failure(json_output, &error.to_string());
    }
    if json_output {
        output(&format!(
            "{}\n",
            json!({"status":"created","conversation_id":id.as_str(),"saved":true,"revision":revision})
        ))
    } else {
        output(&format!("{}\n", id.as_str()))
    }
}

pub(super) fn export_initial_recovery(
    context: &Context,
    directory: &Path,
) -> Result<RecoveryFile, &'static str> {
    let path = directory.join(format!("tars-recovery-{}.json", new_block_id().0));
    let saved = tars_app::material::save_new(&path, context)
        .map_err(|_| "recovery material export failed")?;
    Ok(RecoveryFile {
        path,
        importable: saved.importable,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_saved(
    store: PathBuf,
    id: String,
    external_tools: tars_tools::external_tools::ExternalTools,
    model_profiles: std::collections::BTreeMap<String, tars_catalog::agents::ModelProfile>,
    web_search: Option<tars_kernel::definition::WebSearchConfig>,
    session_id_header: Option<String>,
    coordinator: tars_kernel::definition::CoordinatorSettings,
    user_rules_path: Option<PathBuf>,
    credentials_path: Option<PathBuf>,
    trust_workspace_rules: bool,
    trust_workspace_agents: bool,
    trust_workspace_mcp: bool,
    trust_workspace_config: bool,
    input: Option<String>,
    stdin: bool,
    images: Vec<PathBuf>,
    permission_mode: Option<tars_governance::PermissionMode>,
    recovery_dir: PathBuf,
    output_format: OutputFormat,
) -> (ExitCode, bool) {
    let resolver_host = SessionHost::new(Some(store.clone()));
    let resolved_id = match resolve_selector_with_format(&resolver_host, &id, output_format).await {
        Ok(id) => id,
        Err(code) => return (code, false),
    };
    let prepared_images = match managed_execution::prepare_images(&images) {
        Ok(images) => images,
        Err(error) => return (early_failure_with_format(output_format, &error), false),
    };
    let used_stdin_input = stdin;
    let input =
        match managed_execution::prepare_prompt_input(input, stdin, !prepared_images.is_empty()) {
            Ok(input) => input,
            Err(error) => return (early_failure_with_format(output_format, error), false),
        };
    run_saved_with_format(
        store,
        resolved_id.as_str().to_owned(),
        external_tools,
        model_profiles,
        web_search,
        session_id_header,
        coordinator,
        user_rules_path,
        credentials_path,
        trust_workspace_rules,
        trust_workspace_agents,
        trust_workspace_mcp,
        trust_workspace_config,
        input,
        used_stdin_input,
        prepared_images,
        permission_mode,
        None,
        recovery_dir,
        output_format,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_saved_with_format(
    store: PathBuf,
    id: String,
    external_tools: tars_tools::external_tools::ExternalTools,
    model_profiles: std::collections::BTreeMap<String, tars_catalog::agents::ModelProfile>,
    web_search: Option<tars_kernel::definition::WebSearchConfig>,
    session_id_header: Option<String>,
    coordinator: tars_kernel::definition::CoordinatorSettings,
    user_rules_path: Option<PathBuf>,
    credentials_path: Option<PathBuf>,
    trust_workspace_rules: bool,
    trust_workspace_agents: bool,
    trust_workspace_mcp: bool,
    trust_workspace_config: bool,
    input: Option<String>,
    used_stdin_input: bool,
    prepared_images: Vec<tars_context::media::PreparedImage>,
    permission_mode: Option<tars_governance::PermissionMode>,
    reasoning_effort: Option<String>,
    recovery_dir: PathBuf,
    output_format: OutputFormat,
) -> (ExitCode, bool) {
    let connect_approvals = crate::cli::approval::should_connect_stdio(used_stdin_input);
    let host = SessionHost::with_options(
        Some(store),
        tars_app::application::HostOptions {
            trust_workspace_mcp,
            trust_workspace_config,
            ask_user_enabled: connect_approvals,
            coordinator,
            web_search,
            session_id_header,
            ..Default::default()
        },
    )
    .expect("default bounds are positive")
    .with_external_tools(external_tools)
    .with_user_rules_path(user_rules_path)
    .with_credentials_path(credentials_path)
    .with_model_profiles(model_profiles);
    let session = match host.open(id.into()).await {
        Ok(session) => session,
        Err(error) => {
            return (
                early_failure_with_format(output_format, &application_error_message(&error)),
                false,
            );
        }
    };
    if trust_workspace_rules {
        if !session.workspace_rules_trusted()
            && let Err(error) = session.trust_workspace_rules().await
        {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            return (
                early_failure_with_format(output_format, &error.to_string()),
                false,
            );
        }
    } else {
        managed_execution::report_workspace_rules_notice(&session);
    }
    if trust_workspace_agents {
        if !session.workspace_agents_trusted()
            && let Err(error) = session.trust_workspace_agents().await
        {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            return (
                early_failure_with_format(output_format, &error.to_string()),
                false,
            );
        }
    } else {
        managed_execution::report_workspace_agents_notice(&session);
    }
    if trust_workspace_mcp {
        if !session.workspace_mcp_trusted()
            && let Err(error) = session.trust_workspace_mcp(true).await
        {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            return (
                early_failure_with_format(output_format, &error.to_string()),
                false,
            );
        }
    } else {
        managed_execution::report_workspace_mcp_notice(&session);
    }
    if trust_workspace_config {
        if !session.workspace_config_trusted()
            && let Err(error) = session.trust_workspace_config().await
        {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            return (
                early_failure_with_format(output_format, &error.to_string()),
                false,
            );
        }
    } else {
        managed_execution::report_workspace_config_notice(&session);
    }
    managed_execution::report_mcp_status(&session);
    managed_execution::report_command_brief(&session);
    if let Some(mode) = permission_mode {
        if let Err(error) = session.set_permission_mode(mode) {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            return (
                early_failure_with_format(output_format, &error.to_string()),
                false,
            );
        }
        if let Err(error) = session.wait_saved().await {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            return (
                early_failure_with_format(output_format, &error.to_string()),
                false,
            );
        }
    }
    if let Some(raw) = reasoning_effort {
        let next = if raw.eq_ignore_ascii_case("default") {
            None
        } else {
            Some(raw)
        };
        if let Err(error) = session.set_reasoning_effort(next) {
            let is_arg_error = matches!(
                error,
                tars_app::application::ApplicationError::Definition(
                    tars_kernel::definition::DefinitionError::InvalidReasoningEffort
                        | tars_kernel::definition::DefinitionError::UnsupportedReasoningEffort { .. }
                )
            );
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            let _ = early_failure_with_format(output_format, &application_error_message(&error));
            return (ExitCode::from(if is_arg_error { 2 } else { 1 }), false);
        }
        if let Err(error) = session.wait_saved().await {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            return (
                early_failure_with_format(output_format, &application_error_message(&error)),
                false,
            );
        }
    }
    // An explicit mode supersedes the saved mode for this invocation, so the
    // reopen fact is no longer actionable for the user.
    if permission_mode.is_none() {
        managed_execution::report_open_notices(&session);
    }
    let report = match managed_execution::work(
        &session,
        input,
        &prepared_images,
        connect_approvals,
        output_format,
    )
    .await
    {
        Ok(report) => report,
        Err(error) => {
            let _ = host.close(&session.target(), ClosePolicy::Save).await;
            return (early_failure_with_format(output_format, &error), false);
        }
    };
    managed_execution::report_prelude_diagnostics(&session.prelude_diagnostics());
    let presented = present_outcome(&report.result);
    let status = presented.status;
    let kind = presented.kind;
    let text = presented.text;
    let citations = presented.citations;
    let execution_error = presented.error;
    let mut code = presented.code;
    let model_error = presented.model_failure;
    let detail = presented.detail;
    let save_abandoned = matches!(report.save, SaveWait::Abandoned);
    let cancel_timed_out = matches!(report.save, SaveWait::CancelWaitTimedOut);
    let abandoned = save_abandoned || cancel_timed_out;
    let save_result = match &report.save {
        SaveWait::Finished(result) => Some(result),
        SaveWait::Abandoned | SaveWait::CancelWaitTimedOut => None,
    };
    let mut saved_revision = save_result
        .and_then(|result| result.as_ref().ok())
        .and_then(revision);
    let save_error = save_result
        .and_then(|result| result.as_ref().err())
        .map(ToString::to_string);
    let mut recovery_file = None;
    let mut recovery_importable = None;
    let mut recovery_error = None;
    if save_error.is_some() || abandoned {
        code = 1;
        match managed_execution::recovery(&session, &recovery_dir) {
            Ok(file) => {
                recovery_importable = Some(file.importable);
                recovery_file = Some(file.path);
            }
            Err(error) => recovery_error = Some(error),
        }
    }
    let policy = if save_error.is_some() || abandoned {
        ClosePolicy::DiscardLocal
    } else {
        ClosePolicy::Save
    };
    // An abandoned wait may leave the supervisor blocked in a save. Give close
    // a short bound, then leave the runtime without waiting for that I/O.
    let close = if abandoned {
        match tokio::time::timeout(
            Duration::from_secs(2),
            host.close(&session.target(), policy),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(ApplicationError::Faulted(
                "session close is still blocked after interruption".into(),
            )),
        }
    } else {
        host.close(&session.target(), policy).await
    };
    let close_error = close.as_ref().err().map(|error| error.to_string());
    if let Ok(outcome) = &close {
        saved_revision = revision(&outcome.save).or(saved_revision);
        report_confirmation(outcome);
    }
    if close_error.is_some() || report.signal_failed {
        code = 1;
    }
    let error = if save_abandoned {
        Some("stopped waiting for saving after a second interrupt".to_owned())
    } else if cancel_timed_out {
        Some("timed out waiting for cancelled execution to settle".to_owned())
    } else if save_error.is_some() {
        Some("session save failed".to_owned())
    } else if close_error.is_some() {
        Some("session close failed".to_owned())
    } else if report.signal_failed {
        Some("signal listener failed".to_owned())
    } else {
        execution_error.clone()
    };
    if let Some(path) = &recovery_file {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: recovery materials: {}{}",
            path.display(),
            managed_execution::recovery_limit_warning(recovery_importable.unwrap_or(true))
        );
    }
    if let Some(error) = recovery_error {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: {error}; no recovery file was created"
        );
    }
    if let Some(error) = &error {
        let _ = writeln!(io::stderr().lock(), "TARS: {error}");
    }
    report_detail(detail.as_deref());
    let mut json_value = json!({
        "status":status,"kind":kind,"text":text,"conversation_id":report.work.conversation_id.as_str(),
        "work_id":report.work.turn_id.0,"saved":saved_revision.is_some(),"revision":saved_revision,
        "error":error,"execution_error":execution_error,"save_error":save_error,
        "save_wait_abandoned":abandoned,
        "error_kind":model_error.as_ref().map(|failure| failure.kind),
        "error_detail":model_error.as_ref().map(|failure| failure.detail.as_str()),
        "recovery_file":recovery_file,"recovery_importable":recovery_importable,
        "recovery_error":recovery_error,"close_error":close_error,
        "close_outcome":close.as_ref().ok().map(close_value),
        "usage": report.usage.as_ref().map(crate::cli::usage_json::work_usage_value),
    });
    if !citations.is_empty()
        && let Some(obj) = json_value.as_object_mut()
    {
        obj.insert("citations".to_owned(), json!(&citations));
    }
    let text_with_citations = crate::cli::execute::append_citations_footer(&text, &citations);
    let rendered = format_terminal_output(
        output_format,
        status,
        &text_with_citations,
        &report,
        json_value,
    );
    if report.stream_write_failed || output(&rendered) != ExitCode::SUCCESS {
        return (ExitCode::FAILURE, abandoned);
    }
    (ExitCode::from(code), abandoned)
}

pub(in crate::cli::session) fn revision(save: &SaveStatus) -> Option<u64> {
    match save {
        SaveStatus::Saved { revision, .. } => Some(*revision),
        _ => None,
    }
}

pub(in crate::cli::session) fn close_value(outcome: &CloseOutcome) -> serde_json::Value {
    let (pending, pending_revision, confirmation_error) = match &outcome.pending_commit {
        None => (None, None, None),
        Some(CommitDisposition::Applied { revision }) => (Some("applied"), Some(*revision), None),
        Some(CommitDisposition::NotApplied) => (Some("not_applied"), None, None),
        Some(CommitDisposition::NotSubmitted) => (Some("not_submitted"), None, None),
        Some(CommitDisposition::Unresolved { error }) => {
            (Some("unresolved"), None, Some(error.to_string()))
        }
    };
    json!({
        "policy": match outcome.policy { ClosePolicy::Save => "save", ClosePolicy::DiscardLocal => "discard_local" },
        "saved_revision": revision(&outcome.save), "pending_commit": pending,
        "pending_revision": pending_revision, "confirmation_error": confirmation_error,
        "discarded_unconfirmed": outcome.discarded_unconfirmed,
    })
}

pub(in crate::cli::session) fn report_confirmation(outcome: &CloseOutcome) {
    if let Some(pending) = &outcome.pending_commit {
        let message = match pending {
            CommitDisposition::Applied { .. } => {
                "the original pending save was confirmed while closing"
            }
            CommitDisposition::NotApplied => "the original pending save was confirmed not applied",
            CommitDisposition::NotSubmitted => "the pending save had not been submitted",
            CommitDisposition::Unresolved { .. } => {
                "session closed, but the original save outcome remains unconfirmed"
            }
        };
        let _ = writeln!(io::stderr().lock(), "TARS: {message}");
    }
}
