use super::{ExportMaterialsTarget, SessionCommand, is_known_session_option};
use crate::cli::configuration::{self, CliError, PreludeCliOptions};
use crate::cli::output_format::OutputFormatBuilder;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use tars_app::application::RewindMode;
use tars_governance::escape_untrusted_text;

pub(super) struct ParsedSessionArgs<'a> {
    pub command: &'a str,
    pub id: Option<String>,
    pub values: HashMap<&'static str, &'a OsString>,
    pub skill_dirs: Vec<PathBuf>,
    pub images: Vec<PathBuf>,
    pub no_skills: bool,
    pub no_agents: bool,
    pub code_execution: bool,
    pub no_code_execution: bool,
    pub web_search: bool,
    pub no_web_search: bool,
    pub stdin: bool,
    pub json: bool,
    pub format_builder: OutputFormatBuilder,
    pub no_config: bool,
    pub trust_workspace_rules: bool,
    pub trust_workspace_agents: bool,
    pub trust_workspace_mcp: bool,
    pub trust_workspace_config: bool,
    pub apply: bool,
    pub dry_run: bool,
    pub clear: bool,
    pub list: bool,
    pub force: bool,
}

pub(super) fn build_session_command(
    parsed: ParsedSessionArgs<'_>,
) -> Result<SessionCommand, CliError> {
    let ParsedSessionArgs {
        command,
        id,
        values,
        skill_dirs,
        images,
        no_skills,
        no_agents,
        code_execution,
        no_code_execution,
        web_search,
        no_web_search,
        stdin,
        json,
        format_builder,
        no_config,
        trust_workspace_rules,
        trust_workspace_agents,
        trust_workspace_mcp,
        trust_workspace_config,
        apply,
        dry_run,
        clear,
        list,
        force,
    } = parsed;
    let resolved = configuration::ResolvedCliConfig::load(&values, no_config)?;
    let store = resolved.store_dir(&values, false)?;
    let recovery_dir = resolved.recovery_dir(&values);
    match command {
        "repair" => {
            if apply && dry_run {
                return Err("--apply conflicts with --dry-run".into());
            }
            let expected_revision = configuration::string(&values, "--expected-revision")?
                .map(|value| {
                    value
                        .parse::<u64>()
                        .ok()
                        .filter(|revision| *revision > 0)
                        .ok_or("--expected-revision must be a positive integer")
                })
                .transpose()?;
            if apply != expected_revision.is_some() {
                return Err(
                    "--apply requires --expected-revision; preview does not accept a revision"
                        .into(),
                );
            }
            Ok(SessionCommand::Repair {
                store,
                id: id.expect("repair ID parsed"),
                credentials_path: resolved.credentials_path,
                apply,
                expected_revision,
                recovery_dir,
                json,
            })
        }
        "create" => {
            let code_execution_enabled =
                configuration::resolve_code_execution(code_execution, no_code_execution)?;
            let web_search_enabled = configuration::resolve_web_search(web_search, no_web_search)?;
            let definition = resolved.build_definition(
                &values,
                PreludeCliOptions {
                    skill_dirs,
                    no_skills,
                    no_agents,
                },
                code_execution_enabled,
                web_search_enabled,
                true,
            )?;
            let external_tools = resolved.external_tools();
            Ok(SessionCommand::Create {
                store,
                definition: Box::new(definition),
                external_tools,
                model_profiles: resolved.model_profiles,
                web_search: resolved.web_search,
                session_id_header: resolved.session_id_header,
                coordinator: resolved.coordinator,
                user_rules_path: resolved.user_rules_path,
                credentials_path: resolved.credentials_path,
                trust_workspace_rules,
                trust_workspace_agents,
                trust_workspace_mcp,
                trust_workspace_config,
                load: values.get("--load").map(PathBuf::from),
                recovery_dir,
                json,
            })
        }
        "run" => {
            let input = configuration::string(&values, "--input")?;
            crate::cli::managed_execution::validate_prompt_options(
                input.as_deref(),
                stdin,
                !images.is_empty(),
            )?;
            let permission_mode = configuration::parse_permission_mode_override(&values)?;
            let external_tools = resolved.external_tools();
            Ok(SessionCommand::Run {
                store,
                id: id.expect("run ID parsed"),
                external_tools,
                model_profiles: resolved.model_profiles,
                web_search: resolved.web_search,
                session_id_header: resolved.session_id_header,
                coordinator: resolved.coordinator,
                user_rules_path: resolved.user_rules_path,
                credentials_path: resolved.credentials_path,
                trust_workspace_rules,
                trust_workspace_agents,
                trust_workspace_mcp,
                trust_workspace_config,
                input,
                stdin,
                images,
                permission_mode,
                recovery_dir,
                output_format: format_builder.build(),
            })
        }
        "compact" => Ok(SessionCommand::Compact {
            store,
            id: id.expect("compact ID parsed"),
            credentials_path: resolved.credentials_path,
            session_id_header: resolved.session_id_header,
            recovery_dir,
            json,
        }),
        "history" => {
            let last = configuration::string(&values, "--last")?
                .map(|value| {
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|count| *count > 0)
                        .ok_or("--last must be a positive integer")
                })
                .transpose()?;
            Ok(SessionCommand::History {
                store,
                id: id.expect("history ID parsed"),
                agent: configuration::string(&values, "--agent")?,
                last,
                json,
            })
        }
        "export-markdown" => {
            let last = configuration::string(&values, "--last")?
                .map(|value| {
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|count| *count > 0)
                        .ok_or("--last must be a positive integer")
                })
                .transpose()?;
            Ok(SessionCommand::ExportMarkdown {
                store,
                id: id.expect("export-markdown ID parsed"),
                agent: configuration::string(&values, "--agent")?,
                last,
                output: values.get("--output").map(PathBuf::from),
                json,
            })
        }
        "show" => Ok(SessionCommand::Show {
            store,
            id: id.expect("show ID parsed"),
            agent: configuration::string(&values, "--agent")?,
            json,
        }),
        "rename" => {
            let title = configuration::string(&values, "--title")?;
            if clear == title.is_some() {
                return Err("choose exactly one of --title or --clear".into());
            }
            Ok(SessionCommand::Rename {
                store,
                id: id.expect("rename ID parsed"),
                title,
                json,
            })
        }
        "delete" => Ok(SessionCommand::Delete {
            store,
            id: id.expect("delete ID parsed"),
            json,
        }),
        "fork" => Ok(SessionCommand::Fork {
            store,
            id: id.expect("fork ID parsed"),
            title: configuration::string(&values, "--title")?,
            json,
        }),
        "rewind" => {
            let checkpoint = configuration::string(&values, "--checkpoint")?;
            let turn_raw = configuration::string(&values, "--turn")?;
            let mode_raw = configuration::string(&values, "--mode")?;
            if list && (checkpoint.is_some() || turn_raw.is_some() || mode_raw.is_some() || force) {
                return Err(
                    "--list conflicts with --checkpoint, --turn, --mode, and --force".into(),
                );
            }
            if checkpoint.is_some() && turn_raw.is_some() {
                return Err("--checkpoint conflicts with --turn".into());
            }
            if !list && checkpoint.is_none() && turn_raw.is_none() {
                return Err("choose one of --list, --checkpoint <id>, or --turn <n>".into());
            }
            let turn = turn_raw
                .map(|value| {
                    value
                        .parse::<u64>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--turn must be a positive integer")
                })
                .transpose()?;
            let mode = match mode_raw.as_deref() {
                None | Some("both") => RewindMode::Both,
                Some("conversation") => RewindMode::ConversationOnly,
                Some("files") => RewindMode::FilesOnly,
                Some(_) => {
                    return Err("--mode must be conversation, files, or both".into());
                }
            };
            Ok(SessionCommand::Rewind {
                store,
                id: id.expect("rewind ID parsed"),
                credentials_path: resolved.credentials_path,
                list,
                checkpoint,
                turn,
                mode,
                force,
                json,
            })
        }
        "import-legacy" => Ok(SessionCommand::ImportLegacy {
            record: values
                .get("--record")
                .map(PathBuf::from)
                .ok_or("--record is required")?,
            store,
            json,
        }),
        _ => Ok(SessionCommand::List { store, json }),
    }
}

pub(super) fn parse_export_materials(args: &[OsString]) -> Result<SessionCommand, CliError> {
    let is_session_mode = args
        .first()
        .and_then(|value| value.to_str())
        .is_some_and(|value| !value.starts_with('-'));
    if !is_session_mode {
        let mut values: HashMap<&'static str, &OsString> = HashMap::new();
        let mut seen_flags: HashMap<&'static str, &'static str> = HashMap::new();
        let mut json = false;
        let mut options = args.iter();
        while let Some(flag) = options.next() {
            let flag = flag.to_str().ok_or("option must be UTF-8")?;
            match flag {
                "--json" => {
                    if json {
                        return Err(CliError::argument("duplicate option: --json"));
                    }
                    json = true;
                }
                "--record" | "--output" => {
                    let (canonical, raw_flag) = configuration::canonical_and_raw_flag(flag)
                        .expect("matched export-materials flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut options,
                    )?;
                }
                other if is_known_session_option(other) => {
                    return Err(CliError::argument(format!(
                        "option {other} is not applicable to session export-materials"
                    )));
                }
                other => {
                    return Err(CliError::argument(format!(
                        "unknown session option: {}",
                        escape_untrusted_text(other)
                    )));
                }
            }
        }
        return Ok(SessionCommand::ExportMaterials {
            target: ExportMaterialsTarget::Record(
                values
                    .get("--record")
                    .map(PathBuf::from)
                    .ok_or("--record is required")?,
            ),
            output: values
                .get("--output")
                .map(PathBuf::from)
                .ok_or("--output is required")?,
            json,
        });
    }

    let (id, rest) = args.split_first().expect("checked first arg");
    let id = id
        .to_str()
        .filter(|value| !value.is_empty())
        .ok_or("conversation ID must be non-empty UTF-8")?
        .to_owned();
    let mut values: HashMap<&'static str, &OsString> = HashMap::new();
    let mut seen_flags: HashMap<&'static str, &'static str> = HashMap::new();
    let mut json = false;
    let mut no_config = false;
    let mut positional_output: Option<PathBuf> = None;
    let mut options = rest.iter();
    while let Some(arg) = options.next() {
        let token = arg.to_str().ok_or("option must be UTF-8")?;
        match token {
            "--json" => {
                if json {
                    return Err(CliError::argument("duplicate option: --json"));
                }
                json = true;
            }
            "--no-config" => {
                if no_config {
                    return Err(CliError::argument("duplicate option: --no-config"));
                }
                no_config = true;
            }
            "--store" | "--config" | "--output" => {
                let (canonical, raw_flag) = configuration::canonical_and_raw_flag(token)
                    .expect("matched export-materials flag");
                configuration::insert_option_value(
                    &mut values,
                    &mut seen_flags,
                    canonical,
                    raw_flag,
                    &mut options,
                )?;
            }
            "--record" => return Err("--record cannot be combined with a conversation ID".into()),
            other if !other.starts_with('-') => {
                if positional_output.is_some() {
                    return Err(CliError::argument(format!(
                        "unexpected positional argument: {}",
                        escape_untrusted_text(other)
                    )));
                }
                if other.is_empty() {
                    return Err(CliError::argument("output path must not be empty"));
                }
                positional_output = Some(PathBuf::from(arg));
            }
            other if is_known_session_option(other) => {
                return Err(CliError::argument(format!(
                    "option {other} is not applicable to session export-materials"
                )));
            }
            other => {
                return Err(CliError::argument(format!(
                    "unknown session option: {}",
                    escape_untrusted_text(other)
                )));
            }
        }
    }
    let output = match (values.get("--output").map(PathBuf::from), positional_output) {
        (Some(_), Some(_)) => return Err("choose either positional output or --output".into()),
        (Some(path), None) | (None, Some(path)) => path,
        (None, None) => return Err("--output or output path is required".into()),
    };
    let resolved = configuration::ResolvedCliConfig::load(&values, no_config)?;
    let store = resolved.store_dir(&values, false)?;
    Ok(SessionCommand::ExportMaterials {
        target: ExportMaterialsTarget::Session { store, id },
        output,
        json,
    })
}
