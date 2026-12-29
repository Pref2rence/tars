mod build;

use crate::cli::configuration::{self, CliError};
use crate::cli::output_format::{OutputFormat, OutputFormatBuilder};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use tars_app::application::RewindMode;
use tars_governance::escape_untrusted_text;
use tars_kernel::definition::SessionDefinition;
use tars_tools::external_tools::ExternalTools;

pub(crate) enum ExportMaterialsTarget {
    Record(PathBuf),
    Session { store: PathBuf, id: String },
}

pub(crate) enum SessionCommand {
    ExportMaterials {
        target: ExportMaterialsTarget,
        output: PathBuf,
        json: bool,
    },
    ExportMarkdown {
        store: PathBuf,
        id: String,
        agent: Option<String>,
        last: Option<usize>,
        output: Option<PathBuf>,
        json: bool,
    },
    ImportLegacy {
        record: PathBuf,
        store: PathBuf,
        json: bool,
    },
    Create {
        store: PathBuf,
        // Boxed: the definition is far larger than the other variants.
        definition: Box<SessionDefinition>,
        /// Resolved once from the loaded configuration and handed to the host.
        external_tools: ExternalTools,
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
        json: bool,
    },
    Run {
        store: PathBuf,
        id: String,
        /// Resolved once from the loaded configuration and handed to the host.
        external_tools: ExternalTools,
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
    },
    List {
        store: PathBuf,
        json: bool,
    },
    Compact {
        store: PathBuf,
        id: String,
        credentials_path: Option<PathBuf>,
        session_id_header: Option<String>,
        recovery_dir: PathBuf,
        json: bool,
    },
    History {
        store: PathBuf,
        id: String,
        agent: Option<String>,
        last: Option<usize>,
        json: bool,
    },
    Show {
        store: PathBuf,
        id: String,
        agent: Option<String>,
        json: bool,
    },
    Repair {
        store: PathBuf,
        id: String,
        credentials_path: Option<PathBuf>,
        apply: bool,
        expected_revision: Option<u64>,
        recovery_dir: PathBuf,
        json: bool,
    },
    Rename {
        store: PathBuf,
        id: String,
        title: Option<String>,
        json: bool,
    },
    Delete {
        store: PathBuf,
        id: String,
        json: bool,
    },
    Fork {
        store: PathBuf,
        id: String,
        title: Option<String>,
        json: bool,
    },
    Rewind {
        store: PathBuf,
        id: String,
        credentials_path: Option<PathBuf>,
        list: bool,
        checkpoint: Option<String>,
        turn: Option<u64>,
        mode: RewindMode,
        force: bool,
        json: bool,
    },
}

pub(super) fn is_known_session_option(flag: &str) -> bool {
    matches!(
        flag,
        "--json"
            | "--stream"
            | "--stream-json"
            | "--output-format"
            | "--no-config"
            | "--clear"
            | "--trust-workspace-rules"
            | "--trust-workspace-agents"
            | "--trust-workspace-mcp"
            | "--trust-workspace-config"
            | "--no-skills"
            | "--no-agents"
            | "--code-execution"
            | "--no-code-execution"
            | "--web-search"
            | "--no-web-search"
            | "--stdin"
            | "--apply"
            | "--dry-run"
            | "--store"
            | "--config"
            | "--skill-dir"
            | "--provider"
            | "--model"
            | "--credential"
            | "--api-key-env"
            | "--endpoint"
            | "--timeout-secs"
            | "--capacity"
            | "--max-model-rounds"
            | "--max-tool-calls"
            | "--load"
            | "--max-output-tokens"
            | "--max-tokens"
            | "--reasoning-effort"
            | "--effort"
            | "--extra-body"
            | "--extra-tools"
            | "--render-options"
            | "--max-model-attempts"
            | "--profile"
            | "--workspace"
            | "--tools"
            | "--command-network"
            | "--mcp"
            | "--context-window"
            | "--auto-compact"
            | "--prompt-cache"
            | "--tool-search"
            | "--system"
            | "--system-file"
            | "--dynamic-context"
            | "--dynamic-context-file"
            | "--input"
            | "--image"
            | "--last"
            | "--agent"
            | "--title"
            | "--permission-mode"
            | "--expected-revision"
            | "--record"
            | "--recovery-dir"
            | "--output"
            | "--list"
            | "--checkpoint"
            | "--turn"
            | "--mode"
            | "--force"
    )
}

impl SessionCommand {
    pub(crate) fn parse(args: &[OsString]) -> Result<Self, CliError> {
        let (command, mut args) = args.split_first().ok_or("session command is required")?;
        let command = command.to_str().ok_or("session command must be UTF-8")?;
        if command == "export-materials" {
            return build::parse_export_materials(args);
        }
        let id = if matches!(
            command,
            "run"
                | "repair"
                | "compact"
                | "history"
                | "show"
                | "rename"
                | "delete"
                | "fork"
                | "rewind"
                | "export-markdown"
        ) {
            let (id, rest) = args.split_first().ok_or("conversation ID is required")?;
            args = rest;
            Some(
                id.to_str()
                    .ok_or("conversation ID must be UTF-8")?
                    .to_owned(),
            )
        } else {
            None
        };
        if !matches!(
            command,
            "create"
                | "run"
                | "list"
                | "repair"
                | "compact"
                | "history"
                | "show"
                | "rename"
                | "delete"
                | "fork"
                | "rewind"
                | "export-markdown"
                | "import-legacy"
        ) {
            return Err(CliError::argument(format!(
                "unknown session command: {}",
                escape_untrusted_text(command)
            )));
        }
        let mut values: HashMap<&'static str, &OsString> = HashMap::new();
        let mut seen_flags: HashMap<&'static str, &'static str> = HashMap::new();
        let mut skill_dirs = Vec::new();
        let mut images = Vec::new();
        let mut no_skills = false;
        let mut no_agents = false;
        let mut code_execution = false;
        let mut no_code_execution = false;
        let mut web_search = false;
        let mut no_web_search = false;
        let mut stdin = false;
        let mut json = false;
        let mut format_builder = OutputFormatBuilder::default();
        let mut no_config = false;
        let mut trust_workspace_rules = false;
        let mut trust_workspace_agents = false;
        let mut trust_workspace_mcp = false;
        let mut trust_workspace_config = false;
        let mut apply = false;
        let mut dry_run = false;
        let mut clear = false;
        let mut list = false;
        let mut force = false;
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let flag = flag.to_str().ok_or("option must be UTF-8")?;
            match flag {
                "--json" if command == "run" => format_builder.set_flag("--json")?,
                "--stream" if command == "run" => format_builder.set_flag("--stream")?,
                "--stream-json" if command == "run" => format_builder.set_flag("--stream-json")?,
                "--output-format" if command == "run" => {
                    format_builder.set_output_format(&mut args)?;
                }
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
                "--clear" if command == "rename" => {
                    if clear {
                        return Err(CliError::argument("duplicate option: --clear"));
                    }
                    clear = true;
                }
                "--trust-workspace-rules" if matches!(command, "create" | "run") => {
                    if trust_workspace_rules {
                        return Err(CliError::argument(
                            "duplicate option: --trust-workspace-rules",
                        ));
                    }
                    trust_workspace_rules = true;
                }
                "--trust-workspace-agents" if matches!(command, "create" | "run") => {
                    if trust_workspace_agents {
                        return Err(CliError::argument(
                            "duplicate option: --trust-workspace-agents",
                        ));
                    }
                    trust_workspace_agents = true;
                }
                "--trust-workspace-mcp" if matches!(command, "create" | "run") => {
                    if trust_workspace_mcp {
                        return Err(CliError::argument(
                            "duplicate option: --trust-workspace-mcp",
                        ));
                    }
                    trust_workspace_mcp = true;
                }
                "--trust-workspace-config" if matches!(command, "create" | "run") => {
                    if trust_workspace_config {
                        return Err(CliError::argument(
                            "duplicate option: --trust-workspace-config",
                        ));
                    }
                    trust_workspace_config = true;
                }
                "--no-skills" if command == "create" => {
                    if no_skills {
                        return Err(CliError::argument("duplicate option: --no-skills"));
                    }
                    no_skills = true;
                }
                "--no-agents" if command == "create" => {
                    if no_agents {
                        return Err(CliError::argument("duplicate option: --no-agents"));
                    }
                    no_agents = true;
                }
                "--code-execution" if command == "create" => {
                    if code_execution {
                        return Err(CliError::argument("duplicate option: --code-execution"));
                    }
                    code_execution = true;
                }
                "--no-code-execution" if command == "create" => {
                    if no_code_execution {
                        return Err(CliError::argument("duplicate option: --no-code-execution"));
                    }
                    no_code_execution = true;
                }
                "--web-search" if command == "create" => {
                    if web_search {
                        return Err(CliError::argument("duplicate option: --web-search"));
                    }
                    web_search = true;
                }
                "--no-web-search" if command == "create" => {
                    if no_web_search {
                        return Err(CliError::argument("duplicate option: --no-web-search"));
                    }
                    no_web_search = true;
                }
                "--stdin" if command == "run" => {
                    if stdin {
                        return Err(CliError::argument("duplicate option: --stdin"));
                    }
                    stdin = true;
                }
                "--apply" if command == "repair" => {
                    if apply {
                        return Err(CliError::argument("duplicate option: --apply"));
                    }
                    apply = true;
                }
                "--dry-run" if command == "repair" => {
                    if dry_run {
                        return Err(CliError::argument("duplicate option: --dry-run"));
                    }
                    dry_run = true;
                }
                "--list" if command == "rewind" => {
                    if list {
                        return Err(CliError::argument("duplicate option: --list"));
                    }
                    list = true;
                }
                "--force" if command == "rewind" => {
                    if force {
                        return Err(CliError::argument("duplicate option: --force"));
                    }
                    force = true;
                }
                "--store" | "--config" => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--skill-dir" if command == "create" => {
                    let value = args
                        .next()
                        .ok_or_else(|| CliError::argument("option --skill-dir requires a value"))?;
                    if value.is_empty() {
                        return Err(CliError::argument("option --skill-dir must not be empty"));
                    }
                    skill_dirs.push(PathBuf::from(value));
                }
                "--provider"
                | "--model"
                | "--credential"
                | "--api-key-env"
                | "--endpoint"
                | "--timeout-secs"
                | "--capacity"
                | "--max-model-rounds"
                | "--max-tool-calls"
                | "--load"
                | "--max-output-tokens"
                | "--max-tokens"
                | "--reasoning-effort"
                | "--effort"
                | "--extra-body"
                | "--extra-tools"
                | "--render-options"
                | "--max-model-attempts"
                | "--profile"
                | "--workspace"
                | "--tools"
                | "--command-network"
                | "--mcp"
                | "--context-window"
                | "--auto-compact"
                | "--prompt-cache"
                | "--tool-search"
                | "--system"
                | "--system-file"
                | "--dynamic-context"
                | "--dynamic-context-file"
                    if command == "create" =>
                {
                    let (canonical, raw_flag) = configuration::canonical_and_raw_flag(flag)
                        .expect("matched session create flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--profile" | "--input" if command == "run" => {
                    let (canonical, raw_flag) = configuration::canonical_and_raw_flag(flag)
                        .expect("matched session run flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--image" if command == "run" => {
                    let value = args
                        .next()
                        .ok_or_else(|| CliError::argument("option --image requires a value"))?;
                    if value.is_empty() {
                        return Err(CliError::argument("option --image must not be empty"));
                    }
                    images.push(PathBuf::from(value));
                }
                "--last" if matches!(command, "history" | "export-markdown") => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--agent" if matches!(command, "show" | "history" | "export-markdown") => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--output" if command == "export-markdown" => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--title" if matches!(command, "rename" | "fork") => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--permission-mode" if matches!(command, "create" | "run") => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--expected-revision" if command == "repair" => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--record" if command == "import-legacy" => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--recovery-dir" if matches!(command, "create" | "run" | "repair" | "compact") => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                "--checkpoint" | "--turn" | "--mode" if command == "rewind" => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched session flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                other if is_known_session_option(other) => {
                    return Err(CliError::argument(format!(
                        "option {other} is not applicable to session {command}"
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
        build::build_session_command(build::ParsedSessionArgs {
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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::SessionCommand;
    use std::ffi::OsString;

    fn parse_err(args: &[&str]) -> String {
        let owned: Vec<OsString> = args.iter().map(OsString::from).collect();
        let err = SessionCommand::parse(&owned)
            .err()
            .expect("session parse must fail");
        assert!(err.is_argument(), "args={args:?}: {}", err.message());
        err.message().to_owned()
    }

    #[test]
    fn session_command_rejects_invalid_repair_mcp_export_and_list_options_in_memory() {
        for args in [
            &[
                "repair",
                "not-opened",
                "--no-config",
                "--store",
                "/tmp/s",
                "--apply",
            ][..],
            &[
                "repair",
                "not-opened",
                "--no-config",
                "--store",
                "/tmp/s",
                "--expected-revision",
                "1",
            ],
            &[
                "repair",
                "not-opened",
                "--no-config",
                "--store",
                "/tmp/s",
                "--apply",
                "--expected-revision",
                "0",
            ],
            &[
                "repair",
                "not-opened",
                "--no-config",
                "--store",
                "/tmp/s",
                "--apply",
                "--expected-revision",
                "1",
                "--dry-run",
            ],
            &[
                "repair",
                "not-opened",
                "--no-config",
                "--store",
                "/tmp/s",
                "--apply",
                "--apply",
                "--expected-revision",
                "1",
            ],
            &[
                "repair",
                "not-opened",
                "--no-config",
                "--store",
                "/tmp/s",
                "--provider",
                "anthropic",
            ],
            &["create", "--mcp"],
            &[
                "run",
                "00000000-0000-0000-0000-000000000000",
                "--mcp",
                "git",
            ],
            &[
                "export-markdown",
                "01940000",
                "--last",
                "0",
                "--no-config",
                "--store",
                "/tmp/s",
            ],
            &["list", "--bogus"],
            &["list", "--store"],
        ] {
            let msg = parse_err(args);
            assert!(!msg.is_empty(), "{args:?}");
        }
    }
}
