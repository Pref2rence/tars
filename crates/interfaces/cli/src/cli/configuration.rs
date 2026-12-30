use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    path::PathBuf,
    process::ExitCode,
};
use tars_catalog::agents::ModelProfile;
use tars_config::{
    Config, ConfigSource, DefinitionOverrides, DynamicCustomOverride, PreludeOverrides,
    StaticCustomOverride, parse_mcp, parse_tools,
};
use tars_kernel::definition::{
    CommandNetwork, CoordinatorSettings, MAX_COMPACT_THRESHOLD, MIN_COMPACT_THRESHOLD, Provider,
    SessionDefinition, ToolSearchMode,
};
use tars_tools::external_tools::ExternalTools;

pub(super) type Values<'a> = HashMap<&'a str, &'a OsString>;

/// Map a known CLI value flag to `(canonical_key, static_raw_flag)` for duplicate/alias tracking.
pub(super) fn canonical_and_raw_flag(flag: &str) -> Option<(&'static str, &'static str)> {
    Some(match flag {
        "--config" => ("--config", "--config"),
        "--profile" => ("--profile", "--profile"),
        "--store" => ("--store", "--store"),
        "--recovery-dir" => ("--recovery-dir", "--recovery-dir"),
        "--provider" => ("--provider", "--provider"),
        "--model" => ("--model", "--model"),
        "--credential" => ("--credential", "--credential"),
        "--api-key-env" => ("--api-key-env", "--api-key-env"),
        "--endpoint" => ("--endpoint", "--endpoint"),
        "--input" => ("--input", "--input"),
        "--workspace" => ("--workspace", "--workspace"),
        "--tools" => ("--tools", "--tools"),
        "--command-network" => ("--command-network", "--command-network"),
        "--mcp" => ("--mcp", "--mcp"),
        "--load" => ("--load", "--load"),
        "--save" => ("--save", "--save"),
        "--timeout-secs" => ("--timeout-secs", "--timeout-secs"),
        "--capacity" => ("--capacity", "--capacity"),
        "--max-model-rounds" => ("--max-model-rounds", "--max-model-rounds"),
        "--max-tool-calls" => ("--max-tool-calls", "--max-tool-calls"),
        "--max-output-tokens" => ("--max-output-tokens", "--max-output-tokens"),
        "--max-tokens" => ("--max-output-tokens", "--max-tokens"),
        "--reasoning-effort" => ("--reasoning-effort", "--reasoning-effort"),
        "--effort" => ("--reasoning-effort", "--effort"),
        "--extra-body" => ("--extra-body", "--extra-body"),
        "--extra-tools" => ("--extra-tools", "--extra-tools"),
        "--render-options" => ("--render-options", "--render-options"),
        "--max-model-attempts" => ("--max-model-attempts", "--max-model-attempts"),
        "--context-window" => ("--context-window", "--context-window"),
        "--auto-compact" => ("--auto-compact", "--auto-compact"),
        "--prompt-cache" => ("--prompt-cache", "--prompt-cache"),
        "--tool-search" => ("--tool-search", "--tool-search"),
        "--permission-mode" => ("--permission-mode", "--permission-mode"),
        "--system" => ("--system", "--system"),
        "--system-file" => ("--system-file", "--system-file"),
        "--dynamic-context" => ("--dynamic-context", "--dynamic-context"),
        "--dynamic-context-file" => ("--dynamic-context-file", "--dynamic-context-file"),
        "--last" => ("--last", "--last"),
        "--agent" => ("--agent", "--agent"),
        "--output" => ("--output", "--output"),
        "--title" => ("--title", "--title"),
        "--expected-revision" => ("--expected-revision", "--expected-revision"),
        "--record" => ("--record", "--record"),
        "--checkpoint" => ("--checkpoint", "--checkpoint"),
        "--turn" => ("--turn", "--turn"),
        "--mode" => ("--mode", "--mode"),
        _ => return None,
    })
}

/// Read the next value for `raw_flag` and insert it under its canonical key,
/// rejecting empty values (except allowlisted flags) and duplicate/conflicting aliases.
pub(super) fn insert_option_value<'a>(
    values: &mut HashMap<&'static str, &'a OsString>,
    seen_flags: &mut HashMap<&'static str, &'static str>,
    canonical: &'static str,
    raw_flag: &'static str,
    args: &mut std::slice::Iter<'a, OsString>,
) -> Result<(), CliError> {
    let value = args
        .next()
        .ok_or_else(|| CliError::argument(format!("option {raw_flag} requires a value")))?;
    if let Some(&prev_flag) = seen_flags.get(canonical) {
        if prev_flag == raw_flag {
            return Err(CliError::argument(format!("duplicate option: {raw_flag}")));
        }
        return Err(CliError::argument(format!(
            "conflicting options: {prev_flag} and {raw_flag}"
        )));
    }
    if value.is_empty()
        && !matches!(
            canonical,
            "--tools" | "--mcp" | "--system" | "--dynamic-context" | "--title"
        )
    {
        return Err(CliError::argument(format!(
            "option {raw_flag} must not be empty"
        )));
    }
    seen_flags.insert(canonical, raw_flag);
    values.insert(canonical, value);
    Ok(())
}

/// Repeatable and boolean prelude/skills options parsed separately from single-value `Values`.
#[derive(Default)]
pub(super) struct PreludeCliOptions {
    pub skill_dirs: Vec<PathBuf>,
    pub no_skills: bool,
    pub no_agents: bool,
}

/// Resolve mutually exclusive `--flag` / `--no-flag` boolean options.
pub(super) fn resolve_toggle_pair(
    enable: bool,
    disable: bool,
    enable_flag: &str,
    disable_flag: &str,
) -> Result<Option<bool>, CliError> {
    match (enable, disable) {
        (true, true) => Err(CliError::argument(format!(
            "{enable_flag} and {disable_flag} are mutually exclusive"
        ))),
        (true, false) => Ok(Some(true)),
        (false, true) => Ok(Some(false)),
        (false, false) => Ok(None),
    }
}

/// Resolve mutually exclusive `--code-execution` / `--no-code-execution` boolean flags.
pub(super) fn resolve_code_execution(
    enable: bool,
    disable: bool,
) -> Result<Option<bool>, CliError> {
    resolve_toggle_pair(enable, disable, "--code-execution", "--no-code-execution")
}

/// Resolve mutually exclusive `--web-search` / `--no-web-search` boolean flags.
pub(super) fn resolve_web_search(enable: bool, disable: bool) -> Result<Option<bool>, CliError> {
    resolve_toggle_pair(enable, disable, "--web-search", "--no-web-search")
}

/// An invocation failure carrying the exit class promised by `--help`.
#[derive(Debug)]
pub(super) struct CliError {
    kind: CliErrorKind,
    message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliErrorKind {
    Argument,
    Configuration,
}

impl CliError {
    pub(super) fn argument(message: impl Into<String>) -> Self {
        Self {
            kind: CliErrorKind::Argument,
            message: message.into(),
        }
    }

    pub(super) fn configuration(message: impl Into<String>) -> Self {
        Self {
            kind: CliErrorKind::Configuration,
            message: message.into(),
        }
    }

    pub(super) fn message(&self) -> &str {
        &self.message
    }

    pub(super) fn is_argument(&self) -> bool {
        self.kind == CliErrorKind::Argument
    }

    pub(super) fn exit_code(&self) -> ExitCode {
        match self.kind {
            CliErrorKind::Argument => ExitCode::from(2),
            CliErrorKind::Configuration => ExitCode::FAILURE,
        }
    }
}

impl From<&str> for CliError {
    fn from(message: &str) -> Self {
        Self::argument(message)
    }
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::argument(message)
    }
}

pub(super) fn string(values: &Values<'_>, key: &str) -> Result<Option<String>, CliError> {
    values
        .get(key)
        .map(|v| {
            v.to_str()
                .map(str::to_owned)
                .ok_or_else(|| CliError::argument("text option must be UTF-8"))
        })
        .transpose()
}

pub(super) fn credentials_path_for(config: &Config, no_config: bool) -> Option<PathBuf> {
    config
        .config_dir()
        .map(|dir| dir.join("credentials.toml"))
        .or_else(|| {
            (!no_config)
                .then(tars_config::default_credentials_path)
                .flatten()
        })
}

pub(super) fn parse_permission_mode_override(
    values: &Values<'_>,
) -> Result<Option<tars_governance::PermissionMode>, CliError> {
    string(values, "--permission-mode")?
        .map(|value| {
            value
                .parse::<tars_governance::PermissionMode>()
                .map_err(|_| {
                    CliError::argument(
                        "--permission-mode must be read-only, ask, workspace-access, or full-access",
                    )
                })
        })
        .transpose()
}

/// Shared loaded CLI configuration, host environment paths, and definition builder
/// reused across `tars run`, `tars -p`, and `tars session` subcommands.
pub(super) struct ResolvedCliConfig {
    pub config: Config,
    pub model_profiles: BTreeMap<String, ModelProfile>,
    pub web_search: Option<tars_kernel::definition::WebSearchConfig>,
    pub session_id_header: Option<String>,
    pub coordinator: CoordinatorSettings,
    pub user_rules_path: Option<PathBuf>,
    pub credentials_path: Option<PathBuf>,
    no_config: bool,
}

impl ResolvedCliConfig {
    pub(super) fn load(values: &Values<'_>, no_config: bool) -> Result<Self, CliError> {
        let config = load(values, no_config)?;
        let model_profiles = config.model_profiles();
        let web_search = config.web_search().cloned();
        let session_id_header = config.session_id_header().map(str::to_owned);
        let coordinator = config.coordinator();
        let user_rules_path = config.config_dir().map(|dir| dir.join("permissions.toml"));
        let credentials_path = credentials_path_for(&config, no_config);
        Ok(Self {
            config,
            model_profiles,
            web_search,
            session_id_header,
            coordinator,
            user_rules_path,
            credentials_path,
            no_config,
        })
    }

    pub(super) fn no_config(&self) -> bool {
        self.no_config
    }

    pub(super) fn external_tools(&self) -> ExternalTools {
        ExternalTools::deferred(&self.config)
    }

    pub(super) fn recovery_dir(&self, values: &Values<'_>) -> PathBuf {
        values
            .get("--recovery-dir")
            .map(PathBuf::from)
            .or_else(|| self.config.recovery_dir().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub(super) fn store_dir(
        &self,
        values: &Values<'_>,
        allow_default_fallback: bool,
    ) -> Result<PathBuf, CliError> {
        let store = values
            .get("--store")
            .map(PathBuf::from)
            .or_else(|| self.config.store_dir().map(PathBuf::from))
            .or_else(|| {
                (allow_default_fallback && !self.no_config)
                    .then(tars_config::default_store_dir)
                    .flatten()
            });
        match store {
            Some(dir) => Ok(dir),
            None if allow_default_fallback && self.no_config => {
                Err(CliError::argument("--store is required with --no-config"))
            }
            None => Err(CliError::argument(
                "--store or a configured store directory is required",
            )),
        }
    }

    pub(super) fn build_definition(
        &self,
        values: &Values<'_>,
        prelude_cli: PreludeCliOptions,
        code_execution_enabled: Option<bool>,
        web_search: Option<bool>,
        persistent: bool,
    ) -> Result<SessionDefinition, CliError> {
        let store_dir = if persistent {
            self.store_dir(values, true).ok()
        } else {
            None
        };
        let mut def = definition(
            &self.config,
            values,
            prelude_cli,
            code_execution_enabled,
            web_search,
            store_dir.as_deref(),
            self.no_config,
        )?;
        if !persistent && !values.contains_key("--capacity") {
            def.retained_work_capacity = self.coordinator.default_retained_work_capacity(false);
        }
        Ok(def)
    }
}

pub(super) fn load(values: &Values<'_>, disabled: bool) -> Result<Config, CliError> {
    let source = match (values.get("--config"), disabled) {
        (Some(_), true) => {
            return Err(CliError::argument(
                "--config and --no-config are mutually exclusive",
            ));
        }
        (Some(path), false) => ConfigSource::File((*path).into()),
        (None, true) => ConfigSource::Disabled,
        (None, false) => ConfigSource::Discover,
    };
    let config =
        Config::load(source).map_err(|error| CliError::configuration(error.to_string()))?;
    for warning in config.warnings() {
        eprintln!("{warning}");
    }
    Ok(config)
}

fn definition(
    config: &Config,
    values: &Values<'_>,
    prelude_cli: PreludeCliOptions,
    code_execution_enabled: Option<bool>,
    web_search: Option<bool>,
    store_dir: Option<&std::path::Path>,
    no_config: bool,
) -> Result<SessionDefinition, CliError> {
    let provider = string(values, "--provider")?
        .map(|value| match value.as_str() {
            "openai-chat" => Ok(Provider::OpenAiChat),
            "openai-responses" => Ok(Provider::OpenAiResponses),
            "anthropic" => Ok(Provider::Anthropic),
            _ => Err(CliError::argument(
                "--provider must be openai-chat, openai-responses or anthropic",
            )),
        })
        .transpose()?;
    let number = |flag: &str| -> Result<Option<u64>, CliError> {
        string(values, flag)?
            .map(|value| {
                value
                    .parse()
                    .map_err(|_| CliError::argument(format!("invalid numeric option: {flag}")))
            })
            .transpose()
    };
    let context_window = number("--context-window")?;
    if context_window == Some(0) {
        return Err(CliError::argument(
            "--context-window must be a positive token count",
        ));
    }
    // `on`/`off` set the switch alone; an integer sets the trigger percentage
    // and turns automatic compaction on.
    let (auto_compact, compact_threshold) = match string(values, "--auto-compact")?.as_deref() {
        None => (None, None),
        Some("on") => (Some(true), None),
        Some("off") => (Some(false), None),
        Some(value) => match value.parse::<u8>() {
            Ok(percent) if (MIN_COMPACT_THRESHOLD..=MAX_COMPACT_THRESHOLD).contains(&percent) => {
                (Some(true), Some(percent))
            }
            _ => {
                return Err(CliError::argument(
                    "--auto-compact must be on, off, or an integer percentage between 10 and 95",
                ));
            }
        },
    };
    let prompt_cache = match string(values, "--prompt-cache")?.as_deref() {
        None => None,
        Some("on") => Some(true),
        Some("off") => Some(false),
        Some(_) => {
            return Err(CliError::argument("--prompt-cache must be on or off"));
        }
    };
    let tool_search = string(values, "--tool-search")?
        .map(|value| {
            value
                .parse::<ToolSearchMode>()
                .map_err(|_| CliError::argument("--tool-search must be auto, always, or off"))
        })
        .transpose()?;
    let static_custom = match (string(values, "--system")?, values.get("--system-file")) {
        (Some(_), Some(_)) => {
            return Err(CliError::argument(
                "--system and --system-file are mutually exclusive",
            ));
        }
        (Some(text), None) => Some(StaticCustomOverride::Inline(text)),
        (None, Some(path)) => Some(StaticCustomOverride::File(PathBuf::from(path))),
        (None, None) => None,
    };
    let dynamic_custom = match (
        string(values, "--dynamic-context")?,
        values.get("--dynamic-context-file"),
    ) {
        (Some(_), Some(_)) => {
            return Err(CliError::argument(
                "--dynamic-context and --dynamic-context-file are mutually exclusive",
            ));
        }
        (Some(text), None) => Some(DynamicCustomOverride::Inline(text)),
        (None, Some(path)) => Some(DynamicCustomOverride::File(PathBuf::from(path))),
        (None, None) => None,
    };
    if prelude_cli.no_skills && !prelude_cli.skill_dirs.is_empty() {
        return Err(CliError::argument(
            "--no-skills and --skill-dir are mutually exclusive",
        ));
    }
    let has_skill_dirs = !prelude_cli.skill_dirs.is_empty();
    let prelude = PreludeOverrides {
        static_custom,
        dynamic_custom,
        skill_dirs: None,
        extra_skill_dirs: prelude_cli.skill_dirs,
        include_workspace_skills: None,
        skills_enabled: prelude_cli.no_skills.then_some(false),
        agents_enabled: prelude_cli.no_agents.then_some(false),
        ..Default::default()
    };
    let credential = string(values, "--credential")?;
    let api_key_env = string(values, "--api-key-env")?;
    if credential.is_some() && api_key_env.is_some() {
        return Err(CliError::argument(
            "--credential and --api-key-env are mutually exclusive",
        ));
    }
    if let Some(ref name) = credential
        && !tars_kernel::definition::valid_credential_name(name)
    {
        return Err(CliError::argument(
            "--credential must be 1..=64 ASCII alphanumeric, '_' or '-' characters starting with alphanumeric",
        ));
    }
    let mut overrides = DefinitionOverrides {
        provider,
        workspace_root: values.get("--workspace").map(|path| (*path).into()),
        tools: string(values, "--tools")?
            .map(|value| parse_tools(&value).map_err(|error| CliError::argument(error.to_string())))
            .transpose()?,
        mcp: string(values, "--mcp")?
            .map(|value| parse_mcp(&value).map_err(|error| CliError::argument(error.to_string())))
            .transpose()?,
        tool_limits: None,
        write_limits: None,
        command_network: string(values, "--command-network")?
            .map(|value| match value.as_str() {
                "none" => Ok(CommandNetwork::None),
                "open" => Ok(CommandNetwork::Open),
                _ => Err(CliError::argument(
                    "--command-network must be none or open",
                )),
            })
            .transpose()?,
        permission_mode: string(values, "--permission-mode")?
            .map(|value| {
                value
                    .parse::<tars_governance::PermissionMode>()
                    .map_err(|_| {
                        CliError::argument(
                            "--permission-mode must be read-only, ask, workspace-access, or full-access",
                        )
                    })
            })
            .transpose()?,
        model: string(values, "--model")?,
        endpoint: string(values, "--endpoint")?,
        credential,
        api_key_env,
        timeout_secs: number("--timeout-secs")?,
        capacity: number("--capacity")?
            .map(usize::try_from)
            .transpose()
            .map_err(|_| CliError::argument("capacity too large"))?,
        max_model_rounds: number("--max-model-rounds")?
            .map(u32::try_from)
            .transpose()
            .map_err(|_| CliError::argument("model round limit too large"))?,
        max_tool_calls: number("--max-tool-calls")?
            .map(u32::try_from)
            .transpose()
            .map_err(|_| CliError::argument("tool call limit too large"))?,
        context_window,
        auto_compact,
        compact_threshold,
        prompt_cache,
        max_output_tokens: number("--max-output-tokens")?
            .map(u32::try_from)
            .transpose()
            .map_err(|_| CliError::argument("output token limit too large"))?,
        max_model_attempts: number("--max-model-attempts")?
            .map(u32::try_from)
            .transpose()
            .map_err(|_| CliError::argument("model attempt limit too large"))?,
        // Sent as written (or cleared via `"default"`); accepted values differ by model/server.
        reasoning_effort: {
            let raw = string(values, "--reasoning-effort")?;
            match raw {
                Some(ref val) if val.eq_ignore_ascii_case("default") => None,
                other => other,
            }
        },
        clear_reasoning_effort: string(values, "--reasoning-effort")?
            .is_some_and(|val| val.eq_ignore_ascii_case("default")),
        temperature: None,
        extra_body: string(values, "--extra-body")?
            .map(|value| {
                serde_json::from_str(&value)
                    .map_err(|_| CliError::argument("--extra-body must be a JSON object"))
            })
            .transpose()?,
        extra_tools: string(values, "--extra-tools")?
            .map(|value| {
                serde_json::from_str(&value)
                    .map_err(|_| CliError::argument("--extra-tools must be a JSON array"))
            })
            .transpose()?,
        web_search,
        render_options: string(values, "--render-options")?
            .map(|value| {
                serde_json::from_str(&value)
                    .map_err(|_| CliError::argument("--render-options must be a JSON object"))
            })
            .transpose()?,
        prelude,
        code_execution_enabled,
        code_execution: None,
        tool_search, workspace_search:None, agent_search:None,
    };
    let cli_profile = string(values, "--profile")?;
    let ws_root_path = overrides.workspace_root.as_deref();
    let ws_agent_dirs = config.prelude_agent_dirs().map_or(&[][..], |dirs| dirs);
    let include_ws_agents = config.prelude_include_workspace_agents().unwrap_or(true);
    let explicit_cli_system = overrides.prelude.static_custom.is_some();
    let ws_resolution = tars_app::workspace_profile::resolve_workspace_profile(
        &tars_app::workspace_profile::WorkspaceProfileInput {
            workspace_root: ws_root_path,
            store_dir,
            config_dir: config.config_dir(),
            agent_dirs: ws_agent_dirs,
            config_disabled: no_config,
            explicit_cli_profile: cli_profile.is_some(),
            explicit_cli_system,
            include_workspace_agents: include_ws_agents,
        },
    );
    tars_app::workspace_profile::apply_resolution_to_overrides(&ws_resolution, &mut overrides);
    let effective_profile = cli_profile
        .as_deref()
        .or(ws_resolution.model_profile_override.as_deref());
    let mut def = config
        .definition(effective_profile, overrides)
        .map_err(|error| definition_error(error, values, has_skill_dirs))?;
    tars_app::workspace_profile::apply_system_prompt_mode(&ws_resolution, &mut def);
    Ok(def)
}

/// Config-file failures are configuration errors; an invalid value from this
/// command line stays an argument error. `Config::load` resolves every profile
/// first, so a definition error here can only come from an explicit override.
fn definition_error(
    error: tars_config::ConfigError,
    values: &Values<'_>,
    has_skill_dirs: bool,
) -> CliError {
    use tars_config::ConfigError;
    let explicit = match &error {
        ConfigError::UnknownMcpServer(_) | ConfigError::InvalidMcpServer(_) => {
            values.contains_key("--mcp")
        }
        ConfigError::InvalidTimeout => values.contains_key("--timeout-secs"),
        ConfigError::Workspace { .. } => values.contains_key("--workspace"),
        ConfigError::EmptyPath => {
            values.contains_key("--workspace")
                || values.contains_key("--system-file")
                || values.contains_key("--dynamic-context-file")
                || has_skill_dirs
        }
        ConfigError::PreludeFile { .. } => {
            values.contains_key("--system-file") || values.contains_key("--dynamic-context-file")
        }
        ConfigError::SkillDirectory { .. } => has_skill_dirs,
        ConfigError::InvalidTools(_) => values.contains_key("--tools"),
        ConfigError::ConflictingCredential => {
            values.contains_key("--credential") || values.contains_key("--api-key-env")
        }
        ConfigError::Definition(tars_kernel::definition::DefinitionError::InvalidExtraTools) => {
            values.contains_key("--extra-tools")
        }
        ConfigError::Definition(_) | ConfigError::ProviderRequired | ConfigError::ModelRequired => {
            true
        }
        _ => false,
    };
    let message = error.to_string();
    if explicit {
        CliError::argument(message)
    } else {
        CliError::configuration(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolved_cli_config_unifies_transient_and_persistent_capacity_invariants() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            r#"
version = 1
default_profile = "dev"

[agents]
max_auto_wakeups = 40

[profiles.dev]
provider = "openai-chat"
model = "gpt-test"
api_key_env = "TARS_TEST_KEY"
"#,
        )
        .unwrap();

        let cfg_os = cfg_path.into_os_string();
        let mut values: Values<'_> = HashMap::new();
        values.insert("--config", &cfg_os);

        let resolved = ResolvedCliConfig::load(&values, false).unwrap();
        assert_eq!(resolved.coordinator.max_auto_wakeups, 40);

        let transient = resolved
            .build_definition(&values, PreludeCliOptions::default(), None, None, false)
            .unwrap();
        assert_eq!(transient.retained_work_capacity, 41);

        let persistent = resolved
            .build_definition(&values, PreludeCliOptions::default(), None, None, true)
            .unwrap();
        assert_eq!(persistent.retained_work_capacity, 256);

        let cap_os = OsString::from("12");
        values.insert("--capacity", &cap_os);
        let explicit_cap = resolved
            .build_definition(&values, PreludeCliOptions::default(), None, None, true)
            .unwrap();
        assert_eq!(explicit_cap.retained_work_capacity, 12);
    }

    #[test]
    fn resolved_cli_config_preserves_store_error_exit_classes() {
        let values: Values<'_> = HashMap::new();
        let resolved = ResolvedCliConfig::load(&values, true).unwrap();

        let resume_err = resolved.store_dir(&values, true).unwrap_err();
        assert!(resume_err.is_argument());
        assert_eq!(resume_err.message(), "--store is required with --no-config");

        let session_err = resolved.store_dir(&values, false).unwrap_err();
        assert!(session_err.is_argument());
        assert_eq!(
            session_err.message(),
            "--store or a configured store directory is required"
        );
    }

    #[test]
    fn tool_search_cli_flag_overrides_profile_mode_and_rejects_invalid_values() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            r#"
version = 1
default_profile = "dev"

[profiles.dev]
provider = "openai-chat"
model = "gpt-test"
api_key_env = "TARS_TEST_KEY"

[profiles.dev.tool_search]
mode = "off"
"#,
        )
        .unwrap();
        let cfg_os = cfg_path.into_os_string();
        let always_os = OsString::from("always");
        let mut values: Values<'_> = HashMap::new();
        values.insert("--config", &cfg_os);
        values.insert("--tool-search", &always_os);

        let resolved = ResolvedCliConfig::load(&values, false).unwrap();
        let def = resolved
            .build_definition(&values, PreludeCliOptions::default(), None, None, false)
            .unwrap();
        assert_eq!(def.tool_search.mode, ToolSearchMode::Always);

        let bad_os = OsString::from("bogus");
        values.insert("--tool-search", &bad_os);
        let err = resolved
            .build_definition(&values, PreludeCliOptions::default(), None, None, false)
            .unwrap_err();
        assert!(err.is_argument());
        assert_eq!(err.message(), "--tool-search must be auto, always, or off");
    }
}
