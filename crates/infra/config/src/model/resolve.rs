use super::{
    DefinitionOverrides, DynamicCustomOverride, PreludeOverrides, Profile, ProfileCodeExecution,
    ProfileCommand, ProfileToolLimits, ProfileWriteLimits, ResolvedPreludeDefaults,
    StaticCustomOverride,
};
use crate::error::ConfigError;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};
use tars_kernel::definition::{
    CodeExecutionSettings, CoordinatorSettings, CredentialRef, DEFAULT_OPERATION_TIMEOUT_SECS,
    DefinitionError, DynamicCustomSlot, McpServerConfig, PreludeDefinition, SessionDefinition,
    StaticCustomSlot, Temperature, ToolSearchConfig, WorkspaceTool,
    apply_web_search_to_extra_tools, is_all_standard_efforts, normalize_input_modalities,
    normalize_reasoning_efforts, validate_effort_for_model,
};
use tars_kernel::policy::PermissionMode;

const MAX_PRELUDE_FILE_BYTES: usize = 1024 * 1024;

pub(crate) fn resolve(
    selected_profile: Option<(&str, &Profile)>,
    options: DefinitionOverrides,
    servers: &BTreeMap<String, McpServerConfig>,
    prelude_defaults: &ResolvedPreludeDefaults,
    code_execution_defaults: Option<&ProfileCodeExecution>,
    coordinator: CoordinatorSettings,
) -> Result<SessionDefinition, ConfigError> {
    let (profile_name, profile) = match selected_profile {
        Some((name, profile)) => (Some(name), Some(profile)),
        None => (None, None),
    };
    let provider = options
        .provider
        .or(profile.map(|p| p.provider))
        .ok_or(ConfigError::ProviderRequired)?;
    let model = options
        .model
        .or_else(|| profile.map(|p| p.model.clone()))
        .ok_or(ConfigError::ModelRequired)?;
    if options.credential.is_some() && options.api_key_env.is_some() {
        return Err(ConfigError::ConflictingCredential);
    }
    if let Some(p) = profile
        && p.credential.is_some()
        && p.api_key_env.is_some()
    {
        return Err(ConfigError::ConflictingCredential);
    }
    let timeout = options
        .timeout_secs
        .or(profile.and_then(|p| p.timeout_secs))
        .unwrap_or(DEFAULT_OPERATION_TIMEOUT_SECS);
    if !(1..=86400).contains(&timeout) {
        return Err(ConfigError::InvalidTimeout);
    }
    let workspace_root = match options.workspace_root {
        Some(path) => Some(absolute_root(path, None)?),
        None => profile.and_then(|p| p.workspace_root.clone()),
    };
    let selected = options
        .mcp
        .or_else(|| profile.and_then(|p| p.mcp.clone()))
        .unwrap_or_default();
    let mut mcp_servers = Vec::with_capacity(selected.len());
    for id in selected {
        if id.is_empty()
            || mcp_servers
                .iter()
                .any(|server: &McpServerConfig| server.id == id)
        {
            return Err(ConfigError::InvalidMcpServer(id));
        }
        let server = servers
            .get(&id)
            .ok_or_else(|| ConfigError::UnknownMcpServer(id.clone()))?;
        mcp_servers.push(server.clone());
    }
    let tools = options
        .tools
        .or_else(|| profile.and_then(|p| p.tools.clone()))
        .unwrap_or_default();
    let uses_command = tools.contains(&WorkspaceTool::RunCommand);
    if profile.and_then(|p| p.command.as_ref()).is_some() && !uses_command {
        return Err(ConfigError::Definition(
            DefinitionError::CommandSettingsWithoutTool,
        ));
    }
    if options.command_network.is_some() && !uses_command {
        return Err(ConfigError::Definition(
            DefinitionError::CommandSettingsWithoutTool,
        ));
    }
    let command = if uses_command {
        let mut settings = profile
            .and_then(|p| p.command.as_ref())
            .map(ProfileCommand::effective)
            .unwrap_or_default();
        if let Some(network) = options.command_network {
            settings.network = network;
        }
        settings.validate().map_err(ConfigError::Definition)?;
        Some(settings)
    } else {
        None
    };
    let code_execution_settings = match options.code_execution {
        Some(settings) => settings,
        None => {
            let mut settings = CodeExecutionSettings::default();
            if let Some(top) = code_execution_defaults {
                settings = top.effective_over(settings);
            }
            if let Some(profile_ce) = profile.and_then(|p| p.code_execution.as_ref()) {
                settings = profile_ce.effective_over(settings);
            }
            settings
        }
    };
    code_execution_settings
        .validate()
        .map_err(ConfigError::Definition)?;
    let code_execution_enabled = options
        .code_execution_enabled
        .or_else(|| profile.and_then(|p| p.code_execution.as_ref()?.enabled))
        .or_else(|| code_execution_defaults.and_then(|c| c.enabled))
        .unwrap_or(false);
    let code_execution = code_execution_enabled.then_some(code_execution_settings);
    let mut tool_search = ToolSearchConfig::default();
    if let Some(profile_ts) = profile.and_then(|p| p.tool_search.as_ref()) {
        tool_search = profile_ts.effective_over(tool_search);
    }
    tool_search.validate().map_err(ConfigError::Definition)?;
    for layer in [
        options.workspace_search.as_ref(),
        options.agent_search.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        layer.apply(&mut tool_search);
    }
    if let Some(mode) = options.tool_search {
        tool_search.mode = mode;
    }
    tool_search.validate().map_err(ConfigError::Definition)?;
    let temperature = options
        .temperature
        .or(profile.and_then(|p| p.temperature))
        .map(Temperature::new)
        .transpose()
        .map_err(ConfigError::Definition)?;
    let per_model_limits = profile.and_then(|p| p.limits_for(&model));
    let context_window = options
        .context_window
        .or_else(|| per_model_limits.and_then(|limits| limits.context_window))
        .or(profile.and_then(|p| p.context_window));
    let max_output_tokens = options
        .max_output_tokens
        .or_else(|| per_model_limits.and_then(|limits| limits.max_output_tokens))
        .or(profile.and_then(|p| p.max_output_tokens));
    let enabled_reasoning_efforts = per_model_limits
        .and_then(|limits| limits.reasoning_efforts.as_deref())
        .map(normalize_reasoning_efforts)
        .transpose()
        .map_err(ConfigError::Definition)?
        .filter(|efforts| !is_all_standard_efforts(efforts));
    let per_model_default_effort = per_model_limits
        .and_then(|limits| limits.default_reasoning_effort.as_deref())
        .map(|effort| validate_effort_for_model(effort, enabled_reasoning_efforts.as_deref()))
        .transpose()
        .map_err(ConfigError::Definition)?;
    let input_modalities = per_model_limits
        .and_then(|limits| limits.input_modalities.as_deref())
        .map(normalize_input_modalities)
        .transpose()
        .map_err(ConfigError::Definition)?;
    let reasoning_effort = if options.clear_reasoning_effort {
        None
    } else {
        options
            .reasoning_effort
            .or(per_model_default_effort)
            .or_else(|| profile.and_then(|p| p.reasoning_effort.clone()))
    };
    let endpoint = options
        .endpoint
        .or_else(|| profile.and_then(|p| p.endpoint.clone()));
    let web_search = options.web_search.or(profile.and_then(|p| p.web_search));
    let mut extra_tools = options
        .extra_tools
        .or_else(|| profile.and_then(|p| p.extra_tools.clone()))
        .unwrap_or_default();
    apply_web_search_to_extra_tools(provider, endpoint.as_deref(), web_search, &mut extra_tools);
    let definition = SessionDefinition {
        provider,
        model,
        endpoint,
        credential: if let Some(store_name) = options.credential {
            CredentialRef::Store(store_name)
        } else if let Some(env_var) = options.api_key_env {
            CredentialRef::Environment(env_var)
        } else if let Some(store_name) = profile.and_then(|p| p.credential.clone()) {
            CredentialRef::Store(store_name)
        } else if let Some(env_var) = profile.and_then(|p| p.api_key_env.clone()) {
            CredentialRef::Environment(env_var)
        } else if let Some(name) = profile_name {
            CredentialRef::Store(name.to_owned())
        } else {
            CredentialRef::Store(provider.as_str().to_owned())
        },
        work_timeout_secs: Some(timeout),
        retained_work_capacity: options
            .capacity
            .or(profile.and_then(|p| p.capacity))
            .unwrap_or_else(|| coordinator.default_retained_work_capacity(true)),
        max_model_rounds: options
            .max_model_rounds
            .or(profile.and_then(|p| p.max_model_rounds)),
        max_tool_calls: options
            .max_tool_calls
            .or(profile.and_then(|p| p.max_tool_calls)),
        // No default: an unset limit stays unset, and the Anthropic protocol
        // then rejects the request before it is sent.
        max_output_tokens,
        // Explicit override, per-model config, or profile config wins; unset stays None
        // (never inferred from model names), leaving automatic compaction inactive.
        context_window,
        auto_compact: options
            .auto_compact
            .or(profile.and_then(|p| p.auto_compact))
            .unwrap_or(true),
        compact_threshold: options
            .compact_threshold
            .or(profile.and_then(|p| p.compact_threshold))
            .unwrap_or(70),
        prompt_cache: options
            .prompt_cache
            .or(profile.and_then(|p| p.prompt_cache))
            .unwrap_or(true),
        reasoning_effort,
        enabled_reasoning_efforts,
        input_modalities,
        temperature,
        extra_body: options
            .extra_body
            .or_else(|| profile.and_then(|p| p.extra_body.clone()))
            .unwrap_or_default(),
        extra_tools,
        web_search,
        // No default: retry cost is the user's choice, so unset means one call.
        max_model_attempts: options
            .max_model_attempts
            .or(profile.and_then(|p| p.max_model_attempts)),
        render_options: options
            .render_options
            .or_else(|| profile.and_then(|p| p.render_options.clone()))
            .unwrap_or_default(),
        workspace_root,
        tools,
        tool_limits: options
            .tool_limits
            .or_else(|| {
                profile.and_then(|p| p.tool_limits.as_ref().map(ProfileToolLimits::effective))
            })
            .unwrap_or_default(),
        write_limits: options.write_limits.or_else(|| {
            profile.and_then(|p| p.write_limits.as_ref().map(ProfileWriteLimits::effective))
        }),
        command,
        permission_mode: match options
            .permission_mode
            .or(profile.and_then(|p| p.permission_mode))
        {
            Some(PermissionMode::Ask) | None => None,
            Some(mode) => Some(mode),
        },
        mcp_servers,
        prelude: resolve_prelude(profile, options.prelude, prelude_defaults)?,
        code_execution,
        tool_search,
    };
    definition.validate().map_err(ConfigError::Definition)?;
    Ok(definition)
}

fn resolve_prelude(
    profile: Option<&Profile>,
    overrides: PreludeOverrides,
    defaults: &ResolvedPreludeDefaults,
) -> Result<PreludeDefinition, ConfigError> {
    let static_text = match overrides.static_custom {
        Some(StaticCustomOverride::Inline(text)) => Some(text),
        Some(StaticCustomOverride::File(path)) => Some(read_explicit_prelude_file(path, None)?),
        None => profile
            .and_then(|p| p.resolved_system_prompt.clone())
            .or_else(|| defaults.static_custom.clone()),
    };
    let static_custom = static_text
        .filter(|t| !t.trim().is_empty())
        .map(StaticCustomSlot::new);

    let dynamic_custom = match overrides.dynamic_custom {
        Some(DynamicCustomOverride::Inline(text)) => Some(DynamicCustomSlot::Inline(text)),
        Some(DynamicCustomOverride::File(path)) => {
            let canonical = resolve_and_validate_dynamic_file(path, None)?;
            Some(DynamicCustomSlot::File(canonical))
        }
        None => profile
            .and_then(|p| p.resolved_dynamic_custom.clone())
            .or_else(|| defaults.dynamic_custom.clone()),
    }
    .filter(|slot| !matches!(slot, DynamicCustomSlot::Inline(text) if text.trim().is_empty()));

    let mut skill_dirs = match overrides.skill_dirs {
        Some(dirs) => {
            let mut resolved = Vec::with_capacity(dirs.len());
            for dir in dirs {
                resolved.push(resolve_explicit_skill_dir(dir, None)?);
            }
            resolved
        }
        None => {
            if let Some(dirs) = profile.and_then(|p| p.resolved_skill_dirs.as_ref()) {
                dirs.clone()
            } else if let Some(dirs) = defaults.skill_dirs.as_ref() {
                dirs.clone()
            } else if let Some(config_dir) = defaults.config_dir.as_deref() {
                default_skill_dirs(config_dir, crate::process_home_dir().as_deref())
            } else {
                Vec::new()
            }
        }
    };

    for extra in overrides.extra_skill_dirs {
        skill_dirs.push(resolve_explicit_skill_dir(extra, None)?);
    }

    let include_workspace_skills = overrides
        .include_workspace_skills
        .or_else(|| profile.and_then(|p| p.include_workspace_skills))
        .or(defaults.include_workspace_skills)
        .unwrap_or(true);
    let skills_enabled = overrides.skills_enabled.unwrap_or(true);

    let mut agent_dirs = match overrides.agent_dirs {
        Some(dirs) => {
            let mut resolved = Vec::with_capacity(dirs.len());
            for dir in dirs {
                resolved.push(resolve_explicit_agent_dir(dir, None)?);
            }
            resolved
        }
        None => {
            if let Some(dirs) = profile.and_then(|p| p.resolved_agent_dirs.as_ref()) {
                dirs.clone()
            } else if let Some(dirs) = defaults.agent_dirs.as_ref() {
                dirs.clone()
            } else if let Some(config_dir) = defaults.config_dir.as_deref() {
                default_config_subdir(config_dir, "agents")
            } else {
                Vec::new()
            }
        }
    };

    for extra in overrides.extra_agent_dirs {
        agent_dirs.push(resolve_explicit_agent_dir(extra, None)?);
    }

    let include_workspace_agents = overrides
        .include_workspace_agents
        .or_else(|| profile.and_then(|p| p.include_workspace_agents))
        .or(defaults.include_workspace_agents)
        .unwrap_or(true);
    let agents_enabled = overrides.agents_enabled.unwrap_or(true);

    Ok(PreludeDefinition {
        static_custom,
        system_prompt_mode: tars_kernel::definition::SystemPromptMode::Append,
        dynamic_custom,
        config_dir: defaults.config_dir.clone(),
        skill_dirs,
        include_workspace_skills,
        skills_enabled,
        disabled_skills: Default::default(),
        legacy_skill_suggestions_off: false,
        agent_dirs,
        include_workspace_agents,
        agents_enabled,
    })
}

fn default_skill_dirs(config_dir: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home
        && home.join(".tars").canonicalize().ok().as_deref() == Some(config_dir)
    {
        dirs.extend(default_config_subdir(&home.join(".agents"), "skills"));
    }
    for dir in default_config_subdir(config_dir, "skills") {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

#[test]
fn shared_skills_are_scoped_to_default_home_and_have_lower_priority() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let config = home.join(".tars");
    let shared = home.join(".agents/skills");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    assert_eq!(
        default_skill_dirs(&config, Some(&home)),
        vec![shared.clone()]
    );
    std::fs::create_dir_all(config.join("skills")).unwrap();
    assert_eq!(
        default_skill_dirs(&config, Some(&home)),
        vec![shared, config.join("skills")]
    );
    assert!(default_skill_dirs(&home.join("isolated"), Some(&home)).is_empty());
}

fn default_config_subdir(config_dir: &Path, subdir: &str) -> Vec<PathBuf> {
    let candidate = config_dir.join(subdir);
    match fs::canonicalize(&candidate) {
        Ok(canon) if fs::metadata(&canon).is_ok_and(|m| m.is_dir()) => vec![canon],
        _ => Vec::new(),
    }
}

pub(crate) fn resolve_relative_to_base(
    path: PathBuf,
    base: Option<&Path>,
) -> Result<PathBuf, ConfigError> {
    if path.as_os_str().is_empty() {
        return Err(ConfigError::EmptyPath);
    }
    if path.is_absolute() {
        return Ok(path);
    }
    let base = match base {
        Some(base) => base.to_owned(),
        None => std::env::current_dir().map_err(|error| ConfigError::Io {
            path: path.clone(),
            kind: error.kind(),
        })?,
    };
    Ok(base.join(path))
}

pub(crate) fn read_explicit_prelude_file(
    path: PathBuf,
    base: Option<&Path>,
) -> Result<String, ConfigError> {
    let resolved = resolve_relative_to_base(path, base)?;
    let canon = fs::canonicalize(&resolved).map_err(|error| ConfigError::PreludeFile {
        path: resolved.clone(),
        reason: error.to_string(),
    })?;
    let meta = fs::metadata(&canon).map_err(|error| ConfigError::PreludeFile {
        path: canon.clone(),
        reason: error.to_string(),
    })?;
    if !meta.is_file() {
        return Err(ConfigError::PreludeFile {
            path: canon,
            reason: "path is not a regular file".into(),
        });
    }
    let file = File::open(&canon).map_err(|error| ConfigError::PreludeFile {
        path: canon.clone(),
        reason: error.to_string(),
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_PRELUDE_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ConfigError::PreludeFile {
            path: canon.clone(),
            reason: error.to_string(),
        })?;
    if bytes.len() > MAX_PRELUDE_FILE_BYTES {
        return Err(ConfigError::PreludeFile {
            path: canon,
            reason: format!("file exceeds {MAX_PRELUDE_FILE_BYTES} bytes"),
        });
    }
    String::from_utf8(bytes).map_err(|_| ConfigError::PreludeFile {
        path: canon,
        reason: "file is not valid UTF-8".into(),
    })
}

pub(crate) fn resolve_and_validate_dynamic_file(
    path: PathBuf,
    base: Option<&Path>,
) -> Result<PathBuf, ConfigError> {
    let resolved = resolve_relative_to_base(path, base)?;
    let canon = fs::canonicalize(&resolved).map_err(|error| ConfigError::PreludeFile {
        path: resolved.clone(),
        reason: error.to_string(),
    })?;
    let meta = fs::metadata(&canon).map_err(|error| ConfigError::PreludeFile {
        path: canon.clone(),
        reason: error.to_string(),
    })?;
    if !meta.is_file() {
        return Err(ConfigError::PreludeFile {
            path: canon,
            reason: "path is not a regular file".into(),
        });
    }
    let file = File::open(&canon).map_err(|error| ConfigError::PreludeFile {
        path: canon.clone(),
        reason: error.to_string(),
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_PRELUDE_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ConfigError::PreludeFile {
            path: canon.clone(),
            reason: error.to_string(),
        })?;
    if bytes.len() > MAX_PRELUDE_FILE_BYTES {
        return Err(ConfigError::PreludeFile {
            path: canon,
            reason: format!("file exceeds {MAX_PRELUDE_FILE_BYTES} bytes"),
        });
    }
    if std::str::from_utf8(&bytes).is_err() {
        return Err(ConfigError::PreludeFile {
            path: canon,
            reason: "file is not valid UTF-8".into(),
        });
    }
    Ok(canon)
}

pub(crate) fn resolve_explicit_skill_dir(
    path: PathBuf,
    base: Option<&Path>,
) -> Result<PathBuf, ConfigError> {
    resolve_explicit_dir(path, base, |path, kind| ConfigError::SkillDirectory {
        path,
        kind,
    })
}

pub(crate) fn resolve_explicit_agent_dir(
    path: PathBuf,
    base: Option<&Path>,
) -> Result<PathBuf, ConfigError> {
    resolve_explicit_dir(path, base, |path, kind| ConfigError::AgentDirectory {
        path,
        kind,
    })
}

fn resolve_explicit_dir(
    path: PathBuf,
    base: Option<&Path>,
    make_err: impl Fn(PathBuf, io::ErrorKind) -> ConfigError,
) -> Result<PathBuf, ConfigError> {
    let resolved = resolve_relative_to_base(path, base)?;
    let canon =
        fs::canonicalize(&resolved).map_err(|error| make_err(resolved.clone(), error.kind()))?;
    match fs::metadata(&canon) {
        Ok(meta) if meta.is_dir() => Ok(canon),
        Ok(_) => Err(make_err(canon, io::ErrorKind::NotADirectory)),
        Err(error) => Err(make_err(canon, error.kind())),
    }
}

pub(crate) fn absolute_root(path: PathBuf, base: Option<&Path>) -> Result<PathBuf, ConfigError> {
    if path.as_os_str().is_empty() {
        return Err(ConfigError::EmptyPath);
    }
    let absolute = if path.is_absolute() {
        path
    } else {
        let base = match base {
            Some(base) => base.to_owned(),
            None => std::env::current_dir().map_err(|error| ConfigError::Io {
                path: path.clone(),
                kind: error.kind(),
            })?,
        };
        base.join(path)
    };
    let resolved = std::fs::canonicalize(&absolute)
        .map_err(|error| ConfigError::Workspace { kind: error.kind() })?;
    if !resolved.is_dir() {
        return Err(ConfigError::Workspace {
            kind: std::io::ErrorKind::NotADirectory,
        });
    }
    Ok(resolved)
}
