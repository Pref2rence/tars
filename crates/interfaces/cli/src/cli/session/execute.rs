mod run;

use super::options::{ExportMaterialsTarget, SessionCommand};
use crate::cli::execute::{application_error_message, early_failure};
use crate::cli::io::{failure, output};
use crate::cli::managed_execution::{self};
pub(crate) use run::run_saved_with_format;
pub(in crate::cli::session) use run::{
    close_value, report_confirmation, resolve_selector, revision,
};
use run::{create, run_saved};
use serde_json::json;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use tars_app::application::SessionHost;

pub(crate) fn run(command: SessionCommand) -> ExitCode {
    if let SessionCommand::ExportMaterials {
        target: ExportMaterialsTarget::Record(record),
        output: path,
        json: json_output,
    } = command
    {
        let context = match tars_app::material::load_session_materials(&record) {
            Ok(context) => context,
            Err(error) => return early_failure(json_output, &error.to_string()),
        };
        return match tars_app::material::save_new(&path, &context) {
            Ok(saved) => {
                if !saved.importable {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "TARS: exported materials: {}{}",
                        path.display(),
                        managed_execution::recovery_limit_warning(false)
                    );
                }
                if json_output {
                    output(&format!(
                        "{}\n",
                        json!({
                            "status": "exported",
                            "path": path,
                            "media_dir": null,
                            "media_count": 0,
                            "importable": saved.importable,
                        })
                    ))
                } else {
                    output(&format!("{}\n", path.display()))
                }
            }
            Err(error) => early_failure(json_output, &error.to_string()),
        };
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return failure(error),
    };
    let (code, abandoned) = runtime.block_on(async {
        match command {
            SessionCommand::Create {
                store,
                definition,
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
                load,
                recovery_dir,
                json,
            } => (
                create(
                    store,
                    *definition,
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
                    load,
                    recovery_dir,
                    json,
                )
                .await,
                false,
            ),
            SessionCommand::Run {
                store,
                id,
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
                stdin,
                images,
                permission_mode,
                recovery_dir,
                output_format,
            } => {
                run_saved(
                    store,
                    id,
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
                    stdin,
                    images,
                    permission_mode,
                    recovery_dir,
                    output_format,
                )
                .await
            }
            SessionCommand::List { store, json } => (list(store, json).await, false),
            SessionCommand::Compact {
                store,
                id,
                credentials_path,
                session_id_header,
                recovery_dir,
                json,
            } => (
                super::compaction::compact(
                    store,
                    id,
                    credentials_path,
                    session_id_header,
                    recovery_dir,
                    json,
                )
                .await,
                false,
            ),
            SessionCommand::History {
                store,
                id,
                agent,
                last,
                json,
            } => (
                super::compaction::history(store, id, agent, last, json).await,
                false,
            ),
            SessionCommand::Show {
                store,
                id,
                agent,
                json,
            } => (super::show::show(store, id, agent, json).await, false),
            SessionCommand::Repair {
                store,
                id,
                credentials_path,
                apply,
                expected_revision,
                recovery_dir,
                json,
            } => (
                super::repair::run(
                    store,
                    id,
                    credentials_path,
                    apply,
                    expected_revision,
                    recovery_dir,
                    json,
                )
                .await,
                false,
            ),
            SessionCommand::Rename {
                store,
                id,
                title,
                json,
            } => (rename(store, id, title, json).await, false),
            SessionCommand::Delete { store, id, json } => (delete(store, id, json).await, false),
            SessionCommand::Fork {
                store,
                id,
                title,
                json,
            } => (fork(store, id, title, json).await, false),
            SessionCommand::Rewind {
                store,
                id,
                credentials_path,
                list,
                checkpoint,
                turn,
                mode,
                force,
                json,
            } => (
                super::rewind::run(
                    store,
                    id,
                    credentials_path,
                    list,
                    checkpoint,
                    turn,
                    mode,
                    force,
                    json,
                )
                .await,
                false,
            ),
            SessionCommand::ImportLegacy {
                record,
                store,
                json,
            } => (import_legacy(record, store, json).await, false),
            SessionCommand::ExportMaterials {
                target: ExportMaterialsTarget::Session { store, id },
                output: path,
                json,
            } => (export_session_materials(store, id, path, json).await, false),
            SessionCommand::ExportMarkdown {
                store,
                id,
                agent,
                last,
                output,
                json,
            } => (
                export_markdown(store, id, agent, last, output, json).await,
                false,
            ),
            SessionCommand::ExportMaterials {
                target: ExportMaterialsTarget::Record(_),
                ..
            } => {
                unreachable!("offline export handled before runtime")
            }
        }
    });
    if abandoned {
        // A save that was abandoned may still be blocked in blocking I/O.
        runtime.shutdown_background();
    }
    code
}

fn report_unreadable_history_records(records: &[tars_context::compact::UnreadableRecord]) {
    for unreadable in records {
        let _ = writeln!(
            io::stderr().lock(),
            "TARS: history record {} cannot be read: {}",
            unreadable.record_id,
            unreadable.error
        );
    }
}

async fn export_markdown(
    store: PathBuf,
    id: String,
    agent: Option<String>,
    last: Option<usize>,
    output_path: Option<PathBuf>,
    json_output: bool,
) -> ExitCode {
    let host = managed_execution::definition_host(store);
    let resolved_id = match resolve_selector(&host, &id, json_output).await {
        Ok(id) => id,
        Err(code) => return code,
    };
    let inspection = match host.inspect(&resolved_id).await {
        Ok(inspection) => inspection,
        Err(error) => return early_failure(json_output, &application_error_message(&error)),
    };
    let (model, agent_label, json_agent) = if let Some(selector) = agent.as_deref() {
        let agent_insp = match host.inspect_agent(&resolved_id, selector).await {
            Ok(agent_insp) => agent_insp,
            Err(error) => return early_failure(json_output, &application_error_message(&error)),
        };
        (
            Some(agent_insp.definition.model),
            Some(agent_insp.name.clone()),
            Some(agent_insp.name),
        )
    } else {
        (Some(inspection.effective_definition().model), None, None)
    };
    let expansion = match host
        .read_saved_history(&resolved_id, agent.as_deref(), last)
        .await
    {
        Ok(exp) => exp,
        Err(error) => return early_failure(json_output, &application_error_message(&error)),
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .ok();
    let markdown = tars_app::export::render_conversation_markdown(
        &resolved_id,
        &expansion,
        &tars_app::export::MarkdownExportOptions {
            title: inspection.title,
            model,
            agent_label,
            exported_at_ms: now_ms,
            include_prelude: false,
        },
    );
    let unreadable_count = expansion.unreadable_records.len();
    if let Some(path) = output_path {
        let write_path = path.clone();
        let write_md = markdown.clone();
        let saved = tokio::task::spawn_blocking(move || {
            tars_app::export::save_markdown_new(&write_path, &write_md)
        })
        .await;
        match saved {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return early_failure(json_output, &error.to_string()),
            Err(join_err) => return early_failure(json_output, &join_err.to_string()),
        }
        let rendered = if json_output {
            format!(
                "{}\n",
                json!({
                    "status": "exported",
                    "conversation_id": resolved_id.as_str(),
                    "agent": json_agent,
                    "unreadable_records": unreadable_count,
                    "path": path,
                })
            )
        } else {
            format!("{}\n", path.display())
        };
        report_unreadable_history_records(&expansion.unreadable_records);
        if output(&rendered) != ExitCode::SUCCESS || unreadable_count > 0 {
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }

    let rendered = if json_output {
        format!(
            "{}\n",
            json!({
                "status": "exported",
                "conversation_id": resolved_id.as_str(),
                "agent": json_agent,
                "unreadable_records": unreadable_count,
                "markdown": markdown,
            })
        )
    } else {
        markdown
    };
    report_unreadable_history_records(&expansion.unreadable_records);
    if output(&rendered) != ExitCode::SUCCESS || unreadable_count > 0 {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn export_session_materials(
    store: PathBuf,
    id: String,
    output_path: PathBuf,
    json_output: bool,
) -> ExitCode {
    let host = managed_execution::definition_host(store);
    let resolved_id = match resolve_selector(&host, &id, json_output).await {
        Ok(id) => id,
        Err(code) => return code,
    };
    match host
        .export_session_materials(&resolved_id, &output_path)
        .await
    {
        Ok(exported) => {
            if json_output {
                output(&format!(
                    "{}\n",
                    json!({
                        "status": "exported",
                        "conversation_id": resolved_id.as_str(),
                        "path": exported.path,
                        "media_dir": exported.media_dir,
                        "media_count": exported.media_count,
                    })
                ))
            } else if let Some(media_dir) = &exported.media_dir {
                output(&format!(
                    "{}\nExported {} media file(s) to {}\n",
                    exported.path.display(),
                    exported.media_count,
                    media_dir.display()
                ))
            } else {
                output(&format!("{}\n", exported.path.display()))
            }
        }
        Err(error) => early_failure(json_output, &application_error_message(&error)),
    }
}

async fn import_legacy(record: PathBuf, store: PathBuf, json_output: bool) -> ExitCode {
    let host = SessionHost::new(Some(store));
    match host.import_legacy_record(&record).await {
        Ok(summary) => {
            if json_output {
                output(&format!(
                    "{}\n",
                    json!({
                        "status": "imported",
                        "conversation_id": summary.conversation_id,
                        "revision": summary.revision,
                        "block_count": summary.block_count,
                        "history_records": summary.history_records,
                        "artifacts": summary.artifacts,
                    })
                ))
            } else {
                output(&format!("{}\n", summary.conversation_id))
            }
        }
        Err(error) => early_failure(json_output, &application_error_message(&error)),
    }
}

async fn rename(store: PathBuf, id: String, title: Option<String>, json_output: bool) -> ExitCode {
    let host = managed_execution::definition_host(store);
    let conv_id = match resolve_selector(&host, &id, json_output).await {
        Ok(id) => id,
        Err(code) => return code,
    };
    let updated_title = match host.rename(conv_id.clone(), title).await {
        Ok(title) => title,
        Err(error) => return early_failure(json_output, &application_error_message(&error)),
    };
    let inspection = match host.inspect(&conv_id).await {
        Ok(inspection) => inspection,
        Err(error) => return early_failure(json_output, &application_error_message(&error)),
    };
    if json_output {
        output(&format!(
            "{}\n",
            json!({
                "conversation_id": conv_id.as_str(),
                "title": updated_title,
                "revision": inspection.revision,
            })
        ))
    } else {
        let label = updated_title.as_deref().unwrap_or("(cleared)");
        output(&format!(
            "Renamed session {}: {label} (revision {})\n",
            conv_id.as_str(),
            inspection.revision
        ))
    }
}

async fn delete(store: PathBuf, id: String, json_output: bool) -> ExitCode {
    let host = managed_execution::definition_host(store);
    let conv_id = match resolve_selector(&host, &id, json_output).await {
        Ok(id) => id,
        Err(code) => return code,
    };
    match host.delete(conv_id.clone()).await {
        Ok(()) => {
            if json_output {
                output(&format!(
                    "{}\n",
                    json!({
                        "conversation_id": conv_id.as_str(),
                        "deleted": true,
                    })
                ))
            } else {
                output(&format!("Deleted session {}\n", conv_id.as_str()))
            }
        }
        Err(error) => early_failure(json_output, &application_error_message(&error)),
    }
}

async fn fork(store: PathBuf, id: String, title: Option<String>, json_output: bool) -> ExitCode {
    let host = managed_execution::definition_host(store);
    let source_id = match resolve_selector(&host, &id, json_output).await {
        Ok(id) => id,
        Err(code) => return code,
    };
    let new_id = match host.fork(source_id.clone(), title).await {
        Ok(new_id) => new_id,
        Err(error) => return early_failure(json_output, &application_error_message(&error)),
    };
    let inspection = match host.inspect(&new_id).await {
        Ok(inspection) => inspection,
        Err(error) => return early_failure(json_output, &application_error_message(&error)),
    };
    if json_output {
        output(&format!(
            "{}\n",
            json!({
                "source_conversation_id": source_id.as_str(),
                "conversation_id": new_id.as_str(),
                "title": inspection.title,
                "revision": inspection.revision,
            })
        ))
    } else {
        let title_suffix = inspection
            .title
            .as_deref()
            .map(|t| format!(" · title: {t}"))
            .unwrap_or_default();
        output(&format!(
            "Forked session {} -> {}{title_suffix} (revision {})\n",
            source_id.as_str(),
            new_id.as_str(),
            inspection.revision
        ))
    }
}

async fn list(store: PathBuf, json_output: bool) -> ExitCode {
    let host = SessionHost::new(Some(store));
    let entries = match host.list().await {
        Ok(entries) => entries,
        Err(error) => return early_failure(json_output, &error.to_string()),
    };
    let mut valid = Vec::new();
    let mut invalid = Vec::new();
    for entry in entries {
        if entry.record.is_ok() {
            valid.push(entry);
        } else {
            invalid.push(entry);
        }
    }
    valid.sort_by(|a, b| {
        let b_time = b.record.as_ref().unwrap().updated_at_ms;
        let a_time = a.record.as_ref().unwrap().updated_at_ms;
        b_time
            .cmp(&a_time)
            .then_with(|| a.conversation_id.as_str().cmp(b.conversation_id.as_str()))
    });
    invalid.sort_by(|a, b| a.conversation_id.as_str().cmp(b.conversation_id.as_str()));
    let entries: Vec<_> = valid.into_iter().chain(invalid).collect();

    let mut errors = false;
    let values: Vec<_> = entries
        .iter()
        .map(|entry| {
            let record_error = entry.record.as_ref().err().map(ToString::to_string);
            let active_error = entry.active.as_ref().err().map(ToString::to_string);
            errors |= record_error.is_some() || active_error.is_some();
            let summary = entry.record.as_ref().ok();
            let effective = summary.map(|r| r.effective_definition());
            json!({
                "conversation_id": entry.conversation_id.as_str(),
                "revision": summary.map(|r| r.revision),
                "definition": summary.map(|r| &r.definition),
                "model_override": summary.and_then(|r| r.model_override.as_ref()),
                "active_provider": effective.as_ref().map(|d| d.provider.as_str()),
                "active_model": effective.as_ref().map(|d| d.model.as_str()),
                "active_profile": summary.and_then(|r| r.model_override.as_ref().and_then(|o| o.profile.as_deref())),
                "block_count": summary.map(|r| r.block_count),
                "title": summary.and_then(|r| r.title.clone()),
                "created_at_ms": summary.and_then(|r| r.created_at_ms),
                "updated_at_ms": summary.map(|r| r.updated_at_ms),
                "active": entry.active.as_ref().ok().copied(),
                "record_error": record_error,
                "active_error": active_error,
            })
        })
        .collect();
    let rendered = if json_output {
        format!("{}\n", json!({"sessions": values}))
    } else {
        entries
            .iter()
            .map(|entry| {
                let id = entry.conversation_id.as_str();
                match &entry.record {
                    Ok(summary) => {
                        let last_activity =
                            tars_kernel::time::format_timestamp_utc(summary.updated_at_ms);
                        let status = if entry.active.as_ref().ok() == Some(&true) {
                            "active"
                        } else {
                            "saved"
                        };
                        let effective = summary.effective_definition();
                        let title = summary.title.as_deref().unwrap_or("");
                        format!(
                            "{id}\t{last_activity}\t{status}\t{} {}\t{title}\n",
                            effective.provider.as_str(),
                            effective.model,
                        )
                    }
                    Err(err) => {
                        format!("{id}\t-\tinvalid\t{err}\n")
                    }
                }
            })
            .collect::<String>()
    };
    if output(&rendered) != ExitCode::SUCCESS || errors {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::run::export_initial_recovery;
    use causa::kernel::Context;

    #[test]
    fn initial_recovery_uses_the_selected_directory() {
        let directory = tempfile::tempdir().unwrap();
        let file = export_initial_recovery(&Context::new(), directory.path()).unwrap();
        assert_eq!(file.path.parent(), Some(directory.path()));
        assert!(file.importable);
        assert!(tars_app::material::load(&file.path).is_ok());
    }
}
