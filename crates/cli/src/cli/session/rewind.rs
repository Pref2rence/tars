use crate::cli::{
    command::output,
    execute::{application_error_message, early_failure},
    managed_execution,
};
use serde_json::json;
use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};
use tars_core::application::{ApplicationError, ClosePolicy, RewindMode, RewindPoint};
use tars_core::permission::escape_untrusted_text;

#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    store: PathBuf,
    id: String,
    credentials_path: Option<PathBuf>,
    list: bool,
    checkpoint: Option<String>,
    turn: Option<u64>,
    mode: RewindMode,
    force: bool,
    json_output: bool,
) -> ExitCode {
    let host = managed_execution::definition_host_with_credentials(store, credentials_path);
    let resolved_id = match super::execute::resolve_selector(&host, &id, json_output).await {
        Ok(id) => id,
        Err(code) => return code,
    };
    let session = match host.open(resolved_id.clone()).await {
        Ok(session) => session,
        Err(error) => return early_failure(json_output, &application_error_message(&error)),
    };
    managed_execution::report_open_notices(&session);

    if list {
        let points_res = session.list_rewind_points();
        let close_res = host
            .close(&session.target(), ClosePolicy::DiscardLocal)
            .await;
        if let Err(error) = close_res {
            return early_failure(json_output, &application_error_message(&error));
        }
        let points = match points_res {
            Ok(points) => points,
            Err(error) => return early_failure(json_output, &application_error_message(&error)),
        };
        return emit_list(resolved_id.as_str(), &points, json_output);
    }

    let points = match session.list_rewind_points() {
        Ok(points) => points,
        Err(error) => {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            return early_failure(json_output, &application_error_message(&error));
        }
    };

    let target_id = match resolve_target_checkpoint(&points, checkpoint.as_deref(), turn) {
        Ok(cid) => cid,
        Err(reason) => {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            return emit_rewind_error(
                resolved_id.as_str(),
                None,
                mode,
                "blocked",
                &format!("rewind blocked: {reason}"),
                None,
                json_output,
            );
        }
    };

    match session.rewind(&target_id, mode, force).await {
        Ok(outcome) => {
            if let Err(error) = host.close(&session.target(), ClosePolicy::Save).await {
                return early_failure(json_output, &application_error_message(&error));
            }
            let mode_str = mode_name(outcome.mode);
            let rendered = if json_output {
                format!(
                    "{}\n",
                    json!({
                        "status": "rewound",
                        "conversation_id": resolved_id.as_str(),
                        "checkpoint_id": outcome.checkpoint_id,
                        "mode": mode_str,
                        "restored_files": outcome.restored_files,
                        "removed_files": outcome.removed_files,
                        "blocks_removed": outcome.blocks_removed,
                    })
                )
            } else {
                format_human_outcome(resolved_id.as_str(), &outcome)
            };
            output(&rendered)
        }
        Err(err) => {
            let _ = host
                .close(&session.target(), ClosePolicy::DiscardLocal)
                .await;
            match err {
                ApplicationError::RewindConflict(paths) => {
                    let msg = format!(
                        "rewind conflict on externally modified files: {} (pass --force to overwrite)",
                        escape_untrusted_text(&paths.join(", "))
                    );
                    emit_rewind_error(
                        resolved_id.as_str(),
                        Some(&target_id),
                        mode,
                        "conflict",
                        &msg,
                        Some(&paths),
                        json_output,
                    )
                }
                ApplicationError::RewindBlocked(reason) => {
                    let msg = format!("rewind blocked: {}", escape_untrusted_text(&reason));
                    emit_rewind_error(
                        resolved_id.as_str(),
                        Some(&target_id),
                        mode,
                        "blocked",
                        &msg,
                        None,
                        json_output,
                    )
                }
                other => early_failure(json_output, &application_error_message(&other)),
            }
        }
    }
}

fn resolve_target_checkpoint(
    points: &[RewindPoint],
    checkpoint: Option<&str>,
    turn: Option<u64>,
) -> Result<String, String> {
    if let Some(turn_seq) = turn {
        return points
            .iter()
            .find(|p| p.turn_seq == turn_seq)
            .map(|p| p.checkpoint_id.clone())
            .ok_or_else(|| format!("turn #{turn_seq} has no recorded checkpoint"));
    }
    let selector = checkpoint.ok_or_else(|| "checkpoint or turn is required".to_owned())?;
    if let Some(exact) = points.iter().find(|p| p.checkpoint_id == selector) {
        return Ok(exact.checkpoint_id.clone());
    }
    let matches: Vec<&RewindPoint> = points
        .iter()
        .filter(|p| p.checkpoint_id.starts_with(selector))
        .collect();
    match matches.as_slice() {
        [single] => Ok(single.checkpoint_id.clone()),
        [] => Err(format!(
            "checkpoint '{}' not found",
            escape_untrusted_text(selector)
        )),
        many => Err(format!(
            "checkpoint prefix '{}' is ambiguous ({} matches)",
            escape_untrusted_text(selector),
            many.len()
        )),
    }
}

fn emit_list(conversation_id: &str, points: &[RewindPoint], json_output: bool) -> ExitCode {
    let rendered = if json_output {
        let items: Vec<_> = points
            .iter()
            .map(|p| {
                json!({
                    "checkpoint_id": p.checkpoint_id,
                    "turn_seq": p.turn_seq,
                    "prompt_preview": p.prompt_preview,
                    "files_changed": p.files_changed,
                    "can_rewind_conversation": p.can_rewind_conversation,
                    "conversation_block_reason": p.conversation_block_reason,
                    "created_at_ms": p.created_at_ms,
                })
            })
            .collect();
        format!(
            "{}\n",
            json!({
                "status": "listed",
                "conversation_id": conversation_id,
                "checkpoints": items,
            })
        )
    } else if points.is_empty() {
        format!("No turn checkpoints recorded for session {conversation_id}.\n")
    } else {
        let mut out = format!("Checkpoints for session {conversation_id} (newest first):\n");
        for point in points {
            let prompt = escape_untrusted_text(&point.prompt_preview);
            let files = if point.files_changed.is_empty() {
                "no files modified".to_owned()
            } else {
                point
                    .files_changed
                    .iter()
                    .map(|f| escape_untrusted_text(f))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let conv_tag = if point.can_rewind_conversation {
                String::new()
            } else {
                let reason = point
                    .conversation_block_reason
                    .as_deref()
                    .map(escape_untrusted_text)
                    .unwrap_or_else(|| "conversation rewind blocked".to_owned());
                format!(" [files-only: {reason}]")
            };
            out.push_str(&format!(
                "  turn #{}\t{}\t{}\tfiles: {}{}\n",
                point.turn_seq, point.checkpoint_id, prompt, files, conv_tag
            ));
        }
        out
    };
    output(&rendered)
}

fn format_human_outcome(
    conversation_id: &str,
    outcome: &tars_core::application::RewindOutcome,
) -> String {
    let mut out = format!(
        "Rewound session {} to before checkpoint {} (mode: {})\n",
        conversation_id,
        outcome.checkpoint_id,
        mode_name(outcome.mode)
    );
    out.push_str(&format!("  blocks removed: {}\n", outcome.blocks_removed));
    if outcome.restored_files.is_empty() {
        out.push_str("  restored files: none\n");
    } else {
        let escaped: Vec<String> = outcome
            .restored_files
            .iter()
            .map(|p| escape_untrusted_text(p))
            .collect();
        out.push_str(&format!("  restored files: {}\n", escaped.join(", ")));
    }
    if outcome.removed_files.is_empty() {
        out.push_str("  removed files: none\n");
    } else {
        let escaped: Vec<String> = outcome
            .removed_files
            .iter()
            .map(|p| escape_untrusted_text(p))
            .collect();
        out.push_str(&format!("  removed files: {}\n", escaped.join(", ")));
    }
    out
}

fn emit_rewind_error(
    conversation_id: &str,
    checkpoint_id: Option<&str>,
    mode: RewindMode,
    status: &str,
    error: &str,
    conflict_files: Option<&[String]>,
    json_output: bool,
) -> ExitCode {
    if json_output {
        let _ = output(&format!(
            "{}\n",
            json!({
                "status": status,
                "conversation_id": conversation_id,
                "checkpoint_id": checkpoint_id,
                "mode": mode_name(mode),
                "conflict_files": conflict_files,
                "error": error,
            })
        ));
    }
    let _ = writeln!(io::stderr().lock(), "TARS: {error}");
    ExitCode::FAILURE
}

fn mode_name(mode: RewindMode) -> &'static str {
    match mode {
        RewindMode::ConversationOnly => "conversation",
        RewindMode::FilesOnly => "files",
        RewindMode::Both => "both",
    }
}
