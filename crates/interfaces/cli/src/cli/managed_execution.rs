mod stream;
#[cfg(test)]
mod tests;

use super::output_format::OutputFormat;
use causa::runtime::new_block_id;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use stream::StreamEmitter;
use tars_app::application::{
    ApplicationError, HostOptions, ManagedSession, SaveStatus, SessionHost, text_input,
};
use tars_context::media::{
    MAX_IMAGES_PER_MESSAGE, MediaError, PreparedImage, prepare_image_from_path,
};
#[cfg(test)]
use tars_execution::session::{ProgressUpdate, ToolPhase, ToolProgress, WorkProgress};
use tars_execution::session::{SubmitRequest, WorkRef, WorkResult, WorkState};
use tars_extensions::mcp::McpServerStatus;
use tars_governance::escape_untrusted_text;

pub(super) struct WorkReport {
    pub work: WorkRef,
    pub result: Arc<WorkResult>,
    pub save: SaveWait,
    pub signal_failed: bool,
    pub usage: Option<tars_execution::usage::WorkUsage>,
    pub streamed_text: bool,
    pub streamed_ends_with_newline: bool,
    pub stream_write_failed: bool,
}

/// The independent save barrier either settled, was abandoned on a second Ctrl-C,
/// or timed out waiting for cancelled execution to settle.
pub(super) enum SaveWait {
    Finished(Result<SaveStatus, ApplicationError>),
    Abandoned,
    CancelWaitTimedOut,
}

/// A new recovery material file.
pub(super) struct RecoveryFile {
    pub path: PathBuf,
    pub importable: bool,
}

/// The stderr/notice suffix for a recovery export that exceeds the import limit.
pub(super) fn recovery_limit_warning(importable: bool) -> &'static str {
    if importable {
        ""
    } else {
        " (exceeds the 64 MiB import limit; this version cannot import it directly)"
    }
}

/// Report a saved-mode downgrade that opening applied, once.
pub(super) fn report_open_notices(session: &ManagedSession) {
    if session.open_report().permission_downgraded {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: reopened permission mode was downgraded from full-access to ask; the saved definition was not created with full-access"
        );
    }
}

/// Warn on `stderr` when untrusted workspace `allow` rules were ignored on open.
pub(super) fn report_workspace_rules_notice(session: &ManagedSession) {
    let report = session.open_report();
    let count = report.workspace_rules.allow_rules.len();
    if count == 0 {
        return;
    }
    if report.workspace_rules.can_trust {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace rules are untrusted; ignored {count} allow rule(s) (use --trust-workspace-rules to trust)"
        );
    } else {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace rules are untrusted; ignored {count} allow rule(s) (transient tars run cannot trust workspace allow rules; use a persistent session with --trust-workspace-rules)"
        );
    }
}

/// Warn on `stderr` when untrusted workspace `.tars/agents/*.md` presets were ignored on open.
pub(super) fn report_workspace_agents_notice(session: &ManagedSession) {
    let report = session.open_report();
    if report.workspace_agents.trusted || report.workspace_agents.untrusted_agents.is_empty() {
        return;
    }
    let count = report.workspace_agents.untrusted_agents.len();
    if report.workspace_agents.can_trust {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace agents are untrusted; ignored {count} preset(s) (use --trust-workspace-agents to trust)"
        );
    } else {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace agents are untrusted; ignored {count} preset(s) (transient tars run cannot trust workspace agents; use a persistent session with --trust-workspace-agents)"
        );
    }
}

/// Warn on `stderr` when untrusted or malformed workspace `.tars/mcp.json` was ignored on open.
pub(super) fn report_workspace_mcp_notice(session: &ManagedSession) {
    let report = session.open_report();
    if report.workspace_mcp.trusted {
        return;
    }
    if let Some(reason) = &report.workspace_mcp.malformed_reason {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace .tars/mcp.json is malformed and was ignored: {}",
            escape_untrusted_text(reason)
        );
        return;
    }
    let count = session
        .pending_workspace_mcp_trust()
        .map_or(0, |prompt| prompt.servers.len());
    if report.workspace_mcp.can_trust {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace MCP config is untrusted; ignored {count} server(s) (use --trust-workspace-mcp to trust)"
        );
    } else {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace MCP config is untrusted; ignored {count} server(s) (transient tars run cannot trust workspace MCP servers; use a persistent session with --trust-workspace-mcp)"
        );
    }
}

/// Warn on `stderr` when untrusted, modified, or invalid workspace `.tars/workspace.toml`
/// was ignored on open.
pub(super) fn report_workspace_config_notice(session: &ManagedSession) {
    let report = session.open_report();
    if let Some(reason) = &report.workspace_config.error_reason {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace .tars/workspace.toml is invalid and was ignored: {}",
            escape_untrusted_text(reason)
        );
        return;
    }
    if report.workspace_config.trusted {
        if report.workspace_config.requires_workspace_agents_trust
            && !report.workspace_agents.trusted
        {
            let _ = writeln!(
                io::stderr().lock(),
                "TARS: workspace .tars/workspace.toml default_profile targets .tars/agents/ which is untrusted (use --trust-workspace-agents to activate)"
            );
        }
        return;
    }
    if report.workspace_config.schema_v9_unavailable {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace .tars/workspace.toml trust unavailable (SQLite schema v9; use --trust-workspace-config on a persistent session to upgrade and trust)"
        );
    } else if report.workspace_config.can_trust {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace .tars/workspace.toml is untrusted (use --trust-workspace-config to trust)"
        );
    } else {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: workspace .tars/workspace.toml is untrusted (transient tars run cannot trust workspace config; use a persistent session with --trust-workspace-config)"
        );
    }
}

/// A host for commands that save or repair a session and run no work: it
/// opens sessions without starting their MCP servers.
pub(super) fn definition_host(store: PathBuf) -> SessionHost {
    definition_host_with_credentials(store, None)
}

/// A host for commands that open a session without starting MCP servers,
/// optionally wired with `credentials.toml` for `CredentialRef::Store` resolution.
pub(super) fn definition_host_with_credentials(
    store: PathBuf,
    credentials_path: Option<PathBuf>,
) -> SessionHost {
    let options = HostOptions {
        connect_mcp_servers: false,
        credentials_path,
        ..HostOptions::default()
    };
    SessionHost::with_options(Some(store), options).expect("default bounds are positive")
}

/// Stderr lines for MCP servers that did not start and for tools left out of
/// the model's list. The status text is already bounded and escaped.
pub(super) fn mcp_notices(status: &[McpServerStatus]) -> Vec<String> {
    let mut lines = Vec::new();
    for server in status {
        if !server.ready {
            let reason = server.reason.as_deref().unwrap_or("unknown reason");
            lines.push(format!(
                "TARS: MCP server '{}' is unavailable: {reason}",
                server.id
            ));
        }
        for tool in &server.skipped_tools {
            lines.push(format!(
                "TARS: MCP tool skipped: {} ({})",
                tool.name, tool.reason
            ));
        }
    }
    lines
}

pub(super) fn report_mcp_status(session: &ManagedSession) {
    let mut stderr = io::stderr().lock();
    for line in mcp_notices(&session.mcp_status()) {
        let _ = writeln!(stderr, "{line}");
    }
}

/// Writes non-fatal prelude and skill discovery warnings to `stderr` only,
/// keeping `--json` output on `stdout` valid.
pub(super) fn report_prelude_diagnostics(diagnostics: &[tars_context::prelude::PreludeDiagnostic]) {
    if diagnostics.is_empty() {
        return;
    }
    let mut stderr = io::stderr().lock();
    for diag in diagnostics {
        let _ = writeln!(
            stderr,
            "TARS: prelude warning ({}): {}",
            diag.path.display(),
            diag.message
        );
    }
}

/// Report the probed command sandbox in full when a session is created.
pub(super) fn report_command_details(session: &ManagedSession) {
    if let Some(status) = session.command_status() {
        let _ = writeln!(io::stderr().lock(), "TARS: command sandbox: {status}");
    }
}

/// Report the probed command sandbox in its short form when a session is
/// opened for work, suppressing noise when all dimensions are `Full`.
/// Sessions without the command tool print nothing.
pub(super) fn report_command_brief(session: &ManagedSession) {
    if let Some(status) = session.command_status()
        && !status.is_all_full()
    {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: command sandbox: {}",
            status.brief()
        );
    }
}

pub(super) fn validate_prompt_options(
    input: Option<&str>,
    stdin: bool,
    has_images: bool,
) -> Result<(), &'static str> {
    if stdin && input.is_some() {
        return Err("choose exactly one of --input or --stdin");
    }
    if !has_images {
        if !stdin && input.is_none() {
            return Err("choose exactly one of --input or --stdin");
        }
        if input.is_some_and(|value| value.trim().is_empty()) {
            return Err("input must not be blank");
        }
    }
    Ok(())
}

pub(super) fn prepare_images(paths: &[PathBuf]) -> Result<Vec<PreparedImage>, String> {
    if paths.len() > MAX_IMAGES_PER_MESSAGE {
        return Err(MediaError::TooManyImages {
            count: paths.len(),
            max_images: MAX_IMAGES_PER_MESSAGE,
        }
        .to_string());
    }
    let mut images = Vec::with_capacity(paths.len());
    for path in paths {
        let image = prepare_image_from_path(path).map_err(|error| {
            format!(
                "invalid image '{}': {error}",
                escape_untrusted_text(&path.display().to_string())
            )
        })?;
        images.push(image);
    }
    Ok(images)
}

pub(super) fn prepare_prompt_input(
    input: Option<String>,
    stdin: bool,
    has_images: bool,
) -> Result<Option<String>, &'static str> {
    let text = match (input, stdin) {
        (Some(text), false) => Some(text),
        (None, true) => {
            let mut text = String::new();
            io::stdin()
                .read_to_string(&mut text)
                .map_err(|_| "cannot read UTF-8 stdin")?;
            Some(text)
        }
        (None, false) => None,
        (Some(_), true) => return Err("choose exactly one of --input or --stdin"),
    };
    match text {
        Some(text) if text.trim().is_empty() => {
            if has_images {
                Ok(None)
            } else {
                Err("input must not be blank")
            }
        }
        Some(text) => Ok(Some(text)),
        None => {
            if has_images {
                Ok(None)
            } else {
                Err("choose exactly one of --input or --stdin")
            }
        }
    }
}

pub(super) async fn work(
    session: &ManagedSession,
    input: Option<String>,
    images: &[PreparedImage],
    connect_approvals: bool,
    output_format: OutputFormat,
) -> Result<WorkReport, String> {
    let approver = if connect_approvals {
        Some(crate::cli::approval::spawn_approver(session))
    } else {
        None
    };
    let mut progress = session.subscribe_progress();
    let mut events = session.subscribe_events();
    let request_key = new_block_id().0.to_string();
    let receipt = if images.is_empty() {
        let text = input.ok_or_else(|| "input must not be blank".to_owned())?;
        session
            .submit(SubmitRequest {
                request_key,
                blocks: vec![text_input(text)],
            })
            .map_err(|error| error.to_string())?
    } else {
        session
            .submit_with_images(request_key, input.as_deref(), images)
            .map_err(|error| error.to_string())?
    };
    let mut signal_failed = false;
    let mut stopping = false;
    let mut progress_open = true;
    let mut events_open = true;
    let mut emitter = StreamEmitter::new(output_format, receipt.work.conversation_id.as_str());
    let initial_result = loop {
        let observation = tokio::select! {
            biased;
            observation = session.wait(&receipt.work, Duration::from_secs(60)) => {
                observation.map_err(|error| error.to_string())?
            },
            // Cancellation remains cooperative and is bounded by the work
            // deadline; the independent save barrier below has no such bound
            // and gets the explicit second-interrupt escape hatch.
            signal = tokio::signal::ctrl_c(), if !stopping => {
                signal_failed = signal.is_err();
                if let Some(approver) = &approver {
                    approver.on_cancel();
                }
                session.cancel(&receipt.work).map_err(|error| error.to_string())?;
                stopping = true;
                continue;
            }
            event = progress.recv(), if progress_open => {
                match event {
                    Ok(event) if event.work == receipt.work => {
                        emitter.on_progress_stdio(&event);
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        progress_open = false;
                    }
                }
                continue;
            }
            event = events.recv(), if events_open => {
                match event {
                    Ok(ev) => emitter.on_session_event_stdio(&ev),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        events_open = false;
                    }
                }
                continue;
            }
        };
        if let WorkState::Finished(result) = observation.state {
            emitter.reconcile_tool_provenance_stdio(&observation.tools.calls);
            break result;
        }
    };
    loop {
        match progress.try_recv() {
            Ok(event) if event.work == receipt.work => {
                emitter.on_progress_stdio(&event);
            }
            Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(
                tokio::sync::broadcast::error::TryRecvError::Empty
                | tokio::sync::broadcast::error::TryRecvError::Closed,
            ) => break,
        }
    }

    // Converge background child tasks and any reactive root wakeups before
    // closing the interactive approver so sub-agent and wakeup approvals still work.
    let mut final_work = receipt.work.clone();
    let mut final_result = initial_result;
    let mut settle_error: Option<ApplicationError> = None;
    let mut settle_abandoned = false;
    let mut cancel_timed_out = false;
    let mut cancelled_during_settle = false;
    let mut save_prompted = false;
    let mut settled_work: Option<WorkRef> = None;

    if stopping {
        if session.has_active_execution() {
            cancelled_during_settle = true;
        }
        session.cancel_all_active();
        let settle = session.wait_settled_after(&receipt.work);
        tokio::pin!(settle);
        let timeout = tokio::time::sleep(Duration::from_secs(5));
        tokio::pin!(timeout);
        loop {
            tokio::select! {
                biased;
                res = &mut settle => {
                    match res {
                        Ok(w) => settled_work = w,
                        Err(err) => settle_error = Some(err),
                    }
                    break;
                }
                signal = tokio::signal::ctrl_c() => {
                    if signal.is_err() {
                        signal_failed = true;
                    }
                    if !session.has_active_execution() {
                        if save_prompted {
                            settle_abandoned = true;
                            break;
                        }
                        let _ = writeln!(
                            io::stderr().lock(),
                            "TARS: saving; press Ctrl-C again to stop waiting and export recovery materials"
                        );
                        save_prompted = true;
                    } else {
                        settle_abandoned = true;
                        break;
                    }
                }
                _ = &mut timeout => {
                    if session.has_active_execution() {
                        cancel_timed_out = true;
                    }
                    break;
                }
                event = events.recv(), if events_open => {
                    match event {
                        Ok(ev) => emitter.on_session_event_stdio(&ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            events_open = false;
                        }
                    }
                }
                event = progress.recv(), if progress_open => {
                    match event {
                        Ok(ev) => emitter.on_progress_stdio(&ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            progress_open = false;
                        }
                    }
                }
            }
        }
    } else {
        let settle = session.wait_settled_after(&receipt.work);
        tokio::pin!(settle);
        let mut cancel_timeout: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
        loop {
            tokio::select! {
                biased;
                res = &mut settle => {
                    match res {
                        Ok(w) => settled_work = w,
                        Err(err) => settle_error = Some(err),
                    }
                    break;
                }
                signal = tokio::signal::ctrl_c() => {
                    if signal.is_err() {
                        signal_failed = true;
                    }
                    if !session.has_active_execution() && !cancelled_during_settle {
                        // Execution is already finished and only persistence is waiting:
                        // preserve the two-step Ctrl-C escape hatch for blocked saves.
                        if save_prompted {
                            settle_abandoned = true;
                            break;
                        }
                        let _ = writeln!(
                            io::stderr().lock(),
                            "TARS: saving; press Ctrl-C again to stop waiting and export recovery materials"
                        );
                        save_prompted = true;
                    } else if !cancelled_during_settle {
                        cancelled_during_settle = true;
                        if let Some(approver) = &approver {
                            approver.on_cancel();
                        }
                        session.cancel_all_active();
                        cancel_timeout = Some(Box::pin(tokio::time::sleep(Duration::from_secs(5))));
                    } else {
                        settle_abandoned = true;
                        break;
                    }
                }
                _ = async {
                    if let Some(timer) = cancel_timeout.as_mut() {
                        timer.as_mut().await;
                    }
                }, if cancel_timeout.is_some() => {
                    cancel_timed_out = true;
                    break;
                }
                event = events.recv(), if events_open => {
                    match event {
                        Ok(ev) => emitter.on_session_event_stdio(&ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            events_open = false;
                        }
                    }
                }
                event = progress.recv(), if progress_open => {
                    match event {
                        Ok(ev) => emitter.on_progress_stdio(&ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            progress_open = false;
                        }
                    }
                }
            }
        }
    }

    loop {
        match events.try_recv() {
            Ok(ev) => emitter.on_session_event_stdio(&ev),
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(
                tokio::sync::broadcast::error::TryRecvError::Empty
                | tokio::sync::broadcast::error::TryRecvError::Closed,
            ) => break,
        }
    }
    loop {
        match progress.try_recv() {
            Ok(ev) => emitter.on_progress_stdio(&ev),
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(
                tokio::sync::broadcast::error::TryRecvError::Empty
                | tokio::sync::broadcast::error::TryRecvError::Closed,
            ) => break,
        }
    }

    if let Some(approver) = approver {
        approver.finish();
    }

    if let Some(wakeup_work) = settled_work
        && wakeup_work != receipt.work
        && let Ok(obs) = session.observe(&wakeup_work)
    {
        emitter.reconcile_tool_provenance_stdio(&obs.tools.calls);
        if let WorkState::Finished(res) = obs.state {
            final_work = wakeup_work;
            final_result = res;
        }
    }
    if cancelled_during_settle
        && tars_app::application::WorkOutcome::of(&final_result).kind != "cancelled"
    {
        final_result = Arc::new(WorkResult::StoppedBeforeRun(
            causa::kernel::ControlError::Cancelled,
        ));
    }

    // A raw Finished observation precedes persistence. Keep the runtime alive
    // through the independent host save barrier, including cancelled work.
    let (save, wait_signal_failed) = if settle_abandoned {
        (SaveWait::Abandoned, false)
    } else if cancel_timed_out {
        (SaveWait::CancelWaitTimedOut, false)
    } else {
        let (mut save, wait_sig) = wait_saved(session, save_prompted).await;
        if let Some(err) = settle_error
            && matches!(save, SaveWait::Finished(Ok(_)))
        {
            save = SaveWait::Finished(Err(err));
        }
        (save, wait_sig)
    };
    let usage = session.work_usage(&final_work);
    Ok(WorkReport {
        work: final_work,
        result: final_result,
        save,
        signal_failed: signal_failed || wait_signal_failed,
        usage,
        streamed_text: emitter.emitted_any_text,
        streamed_ends_with_newline: emitter.last_char_was_newline,
        stream_write_failed: emitter.stdout_failed,
    })
}

/// Wait for the save barrier, but let a second Ctrl-C abandon an unresponsive
/// wait. The first interrupt only explains the escape hatch; the save itself
/// keeps running until closing or process exit.
async fn wait_saved(session: &ManagedSession, mut prompted: bool) -> (SaveWait, bool) {
    loop {
        tokio::select! {
            biased;
            result = session.wait_saved() => return (SaveWait::Finished(result), false),
            signal = tokio::signal::ctrl_c() => {
                if signal.is_err() {
                    return (SaveWait::Finished(session.wait_saved().await), true);
                }
                if prompted {
                    return (SaveWait::Abandoned, false);
                }
                let _ = writeln!(
                    io::stderr().lock(),
                    "TARS: saving; press Ctrl-C again to stop waiting and export recovery materials"
                );
                prompted = true;
            }
        }
    }
}

pub(super) fn recovery(
    session: &ManagedSession,
    directory: &Path,
) -> Result<RecoveryFile, &'static str> {
    let snapshot = session
        .read_materials()
        .map_err(|_| "returned materials are unavailable for recovery")?;
    let path = directory.join(format!("tars-recovery-{}.json", new_block_id().0));
    let context = snapshot.detached_context();
    let saved = tars_app::material::save_new(&path, &context)
        .map_err(|_| "recovery material export failed")?;
    Ok(RecoveryFile {
        path,
        importable: saved.importable,
    })
}
