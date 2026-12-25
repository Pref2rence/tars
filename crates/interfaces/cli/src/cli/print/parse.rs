use super::super::configuration::{self, CliError, PreludeCliOptions};
use super::super::output_format::{OutputFormat, OutputFormatBuilder};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use tars_governance::{PermissionMode, escape_untrusted_text};
use tars_kernel::definition::SessionDefinition;
use tars_tools::external_tools::ExternalTools;

/// Returns whether top-level `args` contain `-p` or `--print` before `--`,
/// skipping values consumed by value-taking flags.
pub(in crate::cli) fn is_print_invocation(args: &[OsString]) -> bool {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let Some(token) = arg.to_str() else {
            continue;
        };
        if token == "--" {
            return false;
        }
        if matches!(token, "-p" | "--print") {
            return true;
        }
        if takes_value(token) {
            let _ = iter.next();
        }
    }
    false
}

fn has_help_flag(args: &[OsString]) -> bool {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let Some(token) = arg.to_str() else {
            continue;
        };
        if token == "--" {
            return false;
        }
        if matches!(token, "-h" | "--help") {
            return true;
        }
        if takes_value(token) {
            let _ = iter.next();
        }
    }
    false
}

fn takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--config"
            | "--profile"
            | "--store"
            | "--recovery-dir"
            | "--provider"
            | "--model"
            | "--credential"
            | "--api-key-env"
            | "--endpoint"
            | "--input"
            | "--workspace"
            | "--tools"
            | "--command-network"
            | "--mcp"
            | "--load"
            | "--save"
            | "--timeout-secs"
            | "--max-output-tokens"
            | "--max-tokens"
            | "--reasoning-effort"
            | "--effort"
            | "--extra-body"
            | "--extra-tools"
            | "--render-options"
            | "--max-model-attempts"
            | "--context-window"
            | "--auto-compact"
            | "--prompt-cache"
            | "--tool-search"
            | "--permission-mode"
            | "--system"
            | "--system-file"
            | "--dynamic-context"
            | "--dynamic-context-file"
            | "--skill-dir"
            | "--image"
            | "--resume"
            | "--output-format"
    )
}

pub(in crate::cli) enum PrintCommand {
    Help,
    Transient(Box<TransientPrintOptions>),
    Resume(Box<ResumePrintOptions>),
}

pub(in crate::cli) struct TransientPrintOptions {
    pub definition: SessionDefinition,
    pub external_tools: ExternalTools,
    pub model_profiles: std::collections::BTreeMap<String, tars_catalog::agents::ModelProfile>,
    pub web_search: Option<tars_kernel::definition::WebSearchConfig>,
    pub session_id_header: Option<String>,
    pub coordinator: tars_kernel::definition::CoordinatorSettings,
    pub user_rules_path: Option<PathBuf>,
    pub credentials_path: Option<PathBuf>,
    pub positional: Option<String>,
    pub input: Option<String>,
    pub stdin: bool,
    pub images: Vec<PathBuf>,
    pub load: Option<PathBuf>,
    pub save: Option<PathBuf>,
    pub output_format: OutputFormat,
}

pub(in crate::cli) struct ResumePrintOptions {
    pub store: PathBuf,
    pub selector: String,
    pub external_tools: ExternalTools,
    pub model_profiles: std::collections::BTreeMap<String, tars_catalog::agents::ModelProfile>,
    pub web_search: Option<tars_kernel::definition::WebSearchConfig>,
    pub session_id_header: Option<String>,
    pub coordinator: tars_kernel::definition::CoordinatorSettings,
    pub user_rules_path: Option<PathBuf>,
    pub credentials_path: Option<PathBuf>,
    pub trust_workspace_rules: bool,
    pub trust_workspace_agents: bool,
    pub trust_workspace_mcp: bool,
    pub trust_workspace_config: bool,
    pub positional: Option<String>,
    pub input: Option<String>,
    pub stdin: bool,
    pub images: Vec<PathBuf>,
    pub permission_mode: Option<PermissionMode>,
    pub reasoning_effort: Option<String>,
    pub recovery_dir: PathBuf,
    pub output_format: OutputFormat,
}

impl PrintCommand {
    pub(in crate::cli) fn parse(args: &[OsString]) -> Result<Self, CliError> {
        if has_help_flag(args) {
            return Ok(Self::Help);
        }
        let mut saw_print: Option<&'static str> = None;
        let mut continue_flag: Option<&'static str> = None;
        let mut resume_selector: Option<String> = None;
        let mut positional_prompt: Option<String> = None;
        let mut after_double_dash = false;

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
        let mut no_config = false;
        let mut trust_workspace_rules = false;
        let mut trust_workspace_agents = false;
        let mut trust_workspace_mcp = false;
        let mut trust_workspace_config = false;
        let mut format_builder = OutputFormatBuilder::default();

        let mut transient_only_flags: Vec<&'static str> = Vec::new();
        let mut resume_only_flags: Vec<&'static str> = Vec::new();

        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let token = arg.to_str().ok_or("option must be UTF-8")?;
            if after_double_dash {
                record_positional(&mut positional_prompt, token)?;
                continue;
            }
            if token == "--" {
                after_double_dash = true;
                continue;
            }
            match token {
                "-p" | "--print" => {
                    let static_flag = if token == "-p" { "-p" } else { "--print" };
                    if let Some(prev) = saw_print {
                        if prev == static_flag {
                            return Err(CliError::argument(format!(
                                "duplicate option: {static_flag}"
                            )));
                        }
                        return Err(CliError::argument(format!(
                            "{prev} and {static_flag} are mutually exclusive"
                        )));
                    }
                    saw_print = Some(static_flag);
                }
                "-c" | "--continue" => {
                    let static_flag = if token == "-c" { "-c" } else { "--continue" };
                    if let Some(prev) = continue_flag {
                        if prev == static_flag {
                            return Err(CliError::argument(format!(
                                "duplicate option: {static_flag}"
                            )));
                        }
                        return Err(CliError::argument(format!(
                            "{prev} and {static_flag} are mutually exclusive"
                        )));
                    }
                    continue_flag = Some(static_flag);
                }
                "--resume" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| CliError::argument("option --resume requires a value"))?;
                    if resume_selector.is_some() {
                        return Err(CliError::argument("duplicate option: --resume"));
                    }
                    let text = value
                        .to_str()
                        .ok_or_else(|| CliError::argument("text option must be UTF-8"))?;
                    if text.is_empty() {
                        return Err(CliError::argument("option --resume must not be empty"));
                    }
                    resume_selector = Some(text.to_owned());
                }
                "--json" => format_builder.set_flag("--json")?,
                "--stream" => format_builder.set_flag("--stream")?,
                "--stream-json" => format_builder.set_flag("--stream-json")?,
                "--output-format" => format_builder.set_output_format(&mut iter)?,
                "--stdin" => {
                    if stdin {
                        return Err(CliError::argument("duplicate option: --stdin"));
                    }
                    stdin = true;
                }
                "--no-config" => {
                    if no_config {
                        return Err(CliError::argument("duplicate option: --no-config"));
                    }
                    no_config = true;
                }
                "--trust-workspace-rules" => {
                    if trust_workspace_rules {
                        return Err(CliError::argument(
                            "duplicate option: --trust-workspace-rules",
                        ));
                    }
                    trust_workspace_rules = true;
                    resume_only_flags.push("--trust-workspace-rules");
                }
                "--trust-workspace-agents" => {
                    if trust_workspace_agents {
                        return Err(CliError::argument(
                            "duplicate option: --trust-workspace-agents",
                        ));
                    }
                    trust_workspace_agents = true;
                    resume_only_flags.push("--trust-workspace-agents");
                }
                "--trust-workspace-mcp" => {
                    if trust_workspace_mcp {
                        return Err(CliError::argument(
                            "duplicate option: --trust-workspace-mcp",
                        ));
                    }
                    trust_workspace_mcp = true;
                    resume_only_flags.push("--trust-workspace-mcp");
                }
                "--trust-workspace-config" => {
                    if trust_workspace_config {
                        return Err(CliError::argument(
                            "duplicate option: --trust-workspace-config",
                        ));
                    }
                    trust_workspace_config = true;
                    resume_only_flags.push("--trust-workspace-config");
                }
                "--no-skills" => {
                    if no_skills {
                        return Err(CliError::argument("duplicate option: --no-skills"));
                    }
                    no_skills = true;
                    transient_only_flags.push("--no-skills");
                }
                "--no-agents" => {
                    if no_agents {
                        return Err(CliError::argument("duplicate option: --no-agents"));
                    }
                    no_agents = true;
                    transient_only_flags.push("--no-agents");
                }
                "--code-execution" => {
                    if code_execution {
                        return Err(CliError::argument("duplicate option: --code-execution"));
                    }
                    code_execution = true;
                    transient_only_flags.push("--code-execution");
                }
                "--no-code-execution" => {
                    if no_code_execution {
                        return Err(CliError::argument("duplicate option: --no-code-execution"));
                    }
                    no_code_execution = true;
                    transient_only_flags.push("--no-code-execution");
                }
                "--web-search" => {
                    if web_search {
                        return Err(CliError::argument("duplicate option: --web-search"));
                    }
                    web_search = true;
                    transient_only_flags.push("--web-search");
                }
                "--no-web-search" => {
                    if no_web_search {
                        return Err(CliError::argument("duplicate option: --no-web-search"));
                    }
                    no_web_search = true;
                    transient_only_flags.push("--no-web-search");
                }
                "--skill-dir" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| CliError::argument("option --skill-dir requires a value"))?;
                    if value.is_empty() {
                        return Err(CliError::argument("option --skill-dir must not be empty"));
                    }
                    skill_dirs.push(PathBuf::from(value));
                    transient_only_flags.push("--skill-dir");
                }
                "--image" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| CliError::argument("option --image requires a value"))?;
                    if value.is_empty() {
                        return Err(CliError::argument("option --image must not be empty"));
                    }
                    images.push(PathBuf::from(value));
                }
                "--config" | "--input" | "--permission-mode" | "--reasoning-effort"
                | "--effort" => {
                    let (canonical, raw_flag) = configuration::canonical_and_raw_flag(token)
                        .expect("matched common print flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut iter,
                    )?;
                }
                "--store" | "--recovery-dir" => {
                    let key = static_resume_only_flag(token);
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        key,
                        key,
                        &mut iter,
                    )?;
                    resume_only_flags.push(key);
                }
                "--provider"
                | "--model"
                | "--profile"
                | "--credential"
                | "--api-key-env"
                | "--endpoint"
                | "--timeout-secs"
                | "--max-output-tokens"
                | "--max-tokens"
                | "--extra-body"
                | "--extra-tools"
                | "--render-options"
                | "--max-model-attempts"
                | "--context-window"
                | "--auto-compact"
                | "--prompt-cache"
                | "--tool-search"
                | "--workspace"
                | "--tools"
                | "--command-network"
                | "--mcp"
                | "--system"
                | "--system-file"
                | "--dynamic-context"
                | "--dynamic-context-file"
                | "--load"
                | "--save" => {
                    let (canonical, raw_flag) = configuration::canonical_and_raw_flag(token)
                        .expect("matched transient print flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut iter,
                    )?;
                    transient_only_flags.push(raw_flag);
                }
                other if !other.starts_with('-') || other == "-" => {
                    record_positional(&mut positional_prompt, other)?;
                }
                other => {
                    return Err(CliError::argument(format!(
                        "unknown option: {}",
                        escape_untrusted_text(other)
                    )));
                }
            }
        }

        if let (Some(c_flag), Some(_)) = (continue_flag, &resume_selector) {
            return Err(CliError::argument(format!(
                "{c_flag} and --resume are mutually exclusive"
            )));
        }

        let is_resume = continue_flag.is_some() || resume_selector.is_some();
        if is_resume {
            if let Some(flag) = transient_only_flags.first() {
                return Err(CliError::argument(format!(
                    "option {flag} cannot be used with --continue/--resume"
                )));
            }
        } else if let Some(flag) = resume_only_flags.first() {
            return Err(CliError::argument(format!(
                "option {flag} can only be used with --continue or --resume"
            )));
        }

        let input = configuration::string(&values, "--input")?;
        if positional_prompt.is_some() && input.is_some() {
            return Err(CliError::argument(
                "positional prompt and --input are mutually exclusive",
            ));
        }
        if positional_prompt.is_some() && stdin {
            return Err(CliError::argument(
                "positional prompt and --stdin are mutually exclusive",
            ));
        }
        if input.is_some() && stdin {
            return Err(CliError::argument(
                "choose exactly one of --input or --stdin",
            ));
        }
        if images.is_empty() && input.as_deref().is_some_and(|v| v.trim().is_empty()) {
            return Err(CliError::argument("input must not be blank"));
        }

        let resolved = configuration::ResolvedCliConfig::load(&values, no_config)?;
        let external_tools = resolved.external_tools();
        let output_format = format_builder.build();

        if is_resume {
            let selector = match resume_selector {
                Some(selector) => selector,
                None => "latest".to_owned(),
            };
            let store = resolved.store_dir(&values, true)?;
            let permission_mode = configuration::parse_permission_mode_override(&values)?;
            let reasoning_effort = configuration::string(&values, "--reasoning-effort")?
                .map(|value| {
                    tars_kernel::definition::validate_reasoning_effort(&value)
                        .map_err(|err| CliError::argument(err.to_string()))
                })
                .transpose()?;
            let recovery_dir = resolved.recovery_dir(&values);

            return Ok(Self::Resume(Box::new(ResumePrintOptions {
                store,
                selector,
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
                positional: positional_prompt,
                input,
                stdin,
                images,
                permission_mode,
                reasoning_effort,
                recovery_dir,
                output_format,
            })));
        }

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
            false,
        )?;

        Ok(Self::Transient(Box::new(TransientPrintOptions {
            definition,
            external_tools,
            model_profiles: resolved.model_profiles,
            web_search: resolved.web_search,
            session_id_header: resolved.session_id_header,
            coordinator: resolved.coordinator,
            user_rules_path: resolved.user_rules_path,
            credentials_path: resolved.credentials_path,
            positional: positional_prompt,
            input,
            stdin,
            images,
            load: values.get("--load").map(PathBuf::from),
            save: values.get("--save").map(PathBuf::from),
            output_format,
        })))
    }
}

fn record_positional(slot: &mut Option<String>, token: &str) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(CliError::argument(format!(
            "unexpected positional argument: {}",
            escape_untrusted_text(token)
        )));
    }
    *slot = Some(token.to_owned());
    Ok(())
}

fn static_resume_only_flag(token: &str) -> &'static str {
    match token {
        "--store" => "--store",
        "--recovery-dir" => "--recovery-dir",
        _ => unreachable!("unexpected resume-only flag {token}"),
    }
}
