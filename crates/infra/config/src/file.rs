//! Validated `config.toml` parser and immutable startup defaults.

use crate::error::ConfigError;
use crate::mcp::parse_mcp_json;
use crate::model::{
    self, DefinitionOverrides, Profile, ProfileCodeExecution, ResolvedPreludeDefaults,
    read_explicit_prelude_file, resolve_and_validate_dynamic_file, resolve_explicit_agent_dir,
    resolve_explicit_skill_dir,
};
use crate::paths::default_path;
use crate::tool_source::ToolSource;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::{Path, PathBuf},
};
use tars_kernel::definition::{
    CodeExecutionSettings, CoordinatorSettings, CredentialRef, DEFAULT_AGENT_CONCURRENCY,
    DEFAULT_SESSION_AGENT_CONCURRENCY, DynamicCustomSlot, McpServerConfig, ModelProfile,
    SessionDefinition, WebSearchConfig, WebSearchProviderKind,
};

/// How an application invocation selects shared configuration.
pub enum ConfigSource {
    /// Use TARS_CONFIG, then the user TARS directory's `config.toml`; no project-local search.
    Discover,
    /// Read this exact file; absence is an error.
    File(PathBuf),
    /// Ignore files and TARS_CONFIG for an isolated invocation.
    Disabled,
}

/// Preferred TUI color theme configured under `[tui]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TuiTheme {
    /// Follow terminal defaults or auto-detected theme.
    #[default]
    Auto,
    /// Built-in dark color palette.
    Dark,
    /// Built-in light color palette.
    Light,
    /// Built-in high-contrast color palette.
    HighContrast,
}

impl TuiTheme {
    /// Parse a TUI theme identifier (`"auto"`, `"dark"`, `"light"`, or `"high-contrast"`),
    /// ignoring leading/trailing whitespace and ASCII case.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "high-contrast" => Some(Self::HighContrast),
            _ => None,
        }
    }

    /// Return the canonical kebab-case identifier for this theme.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrast => "high-contrast",
        }
    }
}

impl std::fmt::Display for TuiTheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for TuiTheme {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            format!(
                "unknown tui theme: '{s}' (expected 'auto', 'dark', 'light', or 'high-contrast')"
            )
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    version: u32,
    store: Option<PathBuf>,
    recovery_dir: Option<PathBuf>,
    default_profile: Option<String>,
    session_id_header: Option<String>,
    #[serde(default)]
    profiles: BTreeMap<String, Profile>,
    #[serde(default)]
    mcp_servers: Option<toml::Value>,
    external_tools: Option<FileExternalTools>,
    tui: Option<FileTui>,
    prelude: Option<FilePrelude>,
    skills: Option<FileSkills>,
    agents: Option<FileAgents>,
    code_execution: Option<ProfileCodeExecution>,
    web_search: Option<FileWebSearch>,
}

/// The `[web_search]` table of the shared configuration.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileWebSearch {
    enabled: Option<bool>,
    provider: Option<WebSearchProviderKind>,
    #[serde(alias = "base_url")]
    endpoint: Option<String>,
    credential: Option<String>,
    api_key_env: Option<String>,
    max_results: Option<usize>,
    timeout_secs: Option<u64>,
    summary_max_chars: Option<usize>,
}

impl FileWebSearch {
    fn resolve(self) -> Result<WebSearchConfig, ConfigError> {
        let credential = match (self.credential, self.api_key_env) {
            (Some(_), Some(_)) => return Err(ConfigError::ConflictingCredential),
            (Some(store), None) => Some(CredentialRef::Store(store)),
            (None, Some(env)) => Some(CredentialRef::Environment(env)),
            (None, None) => None,
        };
        let cfg = WebSearchConfig {
            enabled: self.enabled,
            provider: self.provider.unwrap_or_default(),
            endpoint: self.endpoint,
            credential,
            max_results: self.max_results,
            timeout_secs: self.timeout_secs,
            summary_max_chars: self.summary_max_chars,
        };
        cfg.validate().map_err(ConfigError::Definition)?;
        Ok(cfg)
    }
}

/// The `[tui]` table of the shared configuration.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileTui {
    theme: Option<TuiTheme>,
}

/// The `[prelude]` table of the shared configuration.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePrelude {
    system_prompt: Option<String>,
    system_prompt_file: Option<PathBuf>,
    dynamic_context: Option<String>,
    dynamic_context_file: Option<PathBuf>,
}

/// The `[skills]` table of the shared configuration.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileSkills {
    dirs: Option<Vec<PathBuf>>,
    include_workspace: Option<bool>,
}

/// The `[agents]` table of the shared configuration.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileAgents {
    dirs: Option<Vec<PathBuf>>,
    include_workspace: Option<bool>,
    max_depth: Option<u32>,
    max_concurrent_per_agent: Option<usize>,
    max_concurrent_per_session: Option<usize>,
    max_auto_wakeups: Option<usize>,
    sibling_debounce_ms: Option<u64>,
    default_timeout_secs: Option<u64>,
}

/// The `[external_tools]` table of the shared configuration.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileExternalTools {
    /// `auto` (default), `managed`, `system`, or an absolute executable path.
    rg: Option<String>,
}

/// Validated, immutable defaults shared by all application entry points.
#[derive(Debug, Default)]
pub struct Config {
    source: Option<PathBuf>,
    config_dir: Option<PathBuf>,
    mcp_source: Option<PathBuf>,
    store: Option<PathBuf>,
    recovery_dir: Option<PathBuf>,
    default_profile: Option<String>,
    session_id_header: Option<String>,
    profiles: BTreeMap<String, Profile>,
    mcp_servers: BTreeMap<String, McpServerConfig>,
    ripgrep: ToolSource,
    tui_theme: TuiTheme,
    prelude_defaults: ResolvedPreludeDefaults,
    code_execution_defaults: Option<ProfileCodeExecution>,
    web_search: Option<WebSearchConfig>,
    coordinator: CoordinatorSettings,
    warnings: Vec<String>,
}

impl Config {
    /// Load and validate startup configuration. TOML supplies profile defaults;
    /// MCP servers are loaded from mcp.json.
    pub fn load(source: ConfigSource) -> Result<Self, ConfigError> {
        let (toml_path, toml_required) = match source {
            ConfigSource::Disabled => return Ok(Self::default()),
            ConfigSource::File(path) => (Some(path), true),
            ConfigSource::Discover => {
                if let Some(path) = std::env::var_os("TARS_CONFIG") {
                    (Some(PathBuf::from(path)), true)
                } else if let Some(path) = default_path() {
                    (Some(path), false)
                } else {
                    (None, false)
                }
            }
        };

        let toml_path = match toml_path {
            Some(path) => {
                let resolved = if path.is_absolute() {
                    path
                } else {
                    std::env::current_dir()
                        .map_err(|error| ConfigError::Io {
                            path: path.clone(),
                            kind: error.kind(),
                        })?
                        .join(path)
                };
                Some(resolved)
            }
            None => None,
        };

        let (mut config, toml_base_dir) = if let Some(ref path) = toml_path {
            match std::fs::File::open(path) {
                Ok(file) => {
                    let mut text = String::new();
                    file.take(1024 * 1024 + 1)
                        .read_to_string(&mut text)
                        .map_err(|error| ConfigError::Io {
                            path: path.clone(),
                            kind: error.kind(),
                        })?;
                    if text.len() > 1024 * 1024 {
                        return Err(ConfigError::TooLarge);
                    }
                    let parsed = Self::parse_toml(&text, path)?;
                    let base = path.parent().unwrap_or(Path::new(".")).to_owned();
                    (parsed, Some(base))
                }
                Err(error) if !toml_required && error.kind() == io::ErrorKind::NotFound => {
                    let base = path.parent().unwrap_or(Path::new(".")).to_owned();
                    let mut empty = Self::default();
                    let canonical_base =
                        std::fs::canonicalize(&base).unwrap_or_else(|_| base.clone());
                    empty.config_dir = Some(canonical_base.clone());
                    empty.prelude_defaults.config_dir = Some(canonical_base);
                    (empty, Some(base))
                }
                Err(error) => {
                    return Err(ConfigError::Io {
                        path: path.clone(),
                        kind: error.kind(),
                    });
                }
            }
        } else {
            (Self::default(), None)
        };

        config.load_mcp_for_base_dir(toml_base_dir.as_deref())?;

        config.validate_profiles()?;
        Ok(config)
    }

    /// Load sibling `mcp.json` (or explicit `TARS_MCP_CONFIG`) into `self` without
    /// altering `self.source` or `self.profiles`.
    pub(crate) fn load_mcp_for_base_dir(
        &mut self,
        base_dir: Option<&Path>,
    ) -> Result<(), ConfigError> {
        // Without TARS_MCP_CONFIG, mcp.json sits beside the TOML file. A missing
        // TOML path means no MCP file at all: never search the working directory.
        let (mcp_path, mcp_required) = if let Some(path) = std::env::var_os("TARS_MCP_CONFIG") {
            let path = PathBuf::from(path);
            let path = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()
                    .map_err(|error| ConfigError::Io {
                        path: path.clone(),
                        kind: error.kind(),
                    })?
                    .join(path)
            };
            (Some(path), true)
        } else if let Some(base_dir) = base_dir {
            (Some(base_dir.join("mcp.json")), false)
        } else {
            (None, false)
        };

        if let Some(mcp_path) = mcp_path {
            match std::fs::File::open(&mcp_path) {
                Ok(file) => {
                    let mut text = String::new();
                    file.take(1024 * 1024 + 1)
                        .read_to_string(&mut text)
                        .map_err(|error| ConfigError::Io {
                            path: mcp_path.clone(),
                            kind: error.kind(),
                        })?;
                    if text.len() > 1024 * 1024 {
                        return Err(ConfigError::TooLarge);
                    }
                    let (servers, warnings) = parse_mcp_json(&text)?;
                    self.mcp_servers = servers;
                    self.warnings = warnings;
                    self.mcp_source = Some(mcp_path);
                }
                Err(error) if !mcp_required && error.kind() == io::ErrorKind::NotFound => {
                    // Absence of a default mcp.json leaves the MCP catalog empty.
                }
                Err(error) => {
                    return Err(ConfigError::Io {
                        path: mcp_path,
                        kind: error.kind(),
                    });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate_profiles(&self) -> Result<(), ConfigError> {
        for (name, profile) in &self.profiles {
            if name.trim().is_empty() {
                return Err(ConfigError::EmptyProfile);
            }
            profile.validate_models(name)?;
            model::resolve(
                Some((name.as_str(), profile)),
                DefinitionOverrides::default(),
                &self.mcp_servers,
                &self.prelude_defaults,
                self.code_execution_defaults.as_ref(),
                self.coordinator,
            )?;
        }
        self.selected(None)?;
        Ok(())
    }

    pub(crate) fn parse_toml(text: &str, source: &Path) -> Result<Self, ConfigError> {
        let raw: FileConfig = toml::from_str(text).map_err(|error: toml::de::Error| {
            let offset = error.span().map_or(0, |span| span.start).min(text.len());
            let prefix = &text[..text.floor_char_boundary(offset)];
            ConfigError::Syntax {
                line: prefix.bytes().filter(|byte| *byte == b'\n').count() + 1,
                column: prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1,
            }
        })?;
        if raw.mcp_servers.is_some() {
            return Err(ConfigError::McpConfiguredInToml);
        }
        if raw.version != 1 {
            return Err(ConfigError::Version(raw.version));
        }
        let base = source.parent().unwrap_or(Path::new("."));
        let canonical_base = std::fs::canonicalize(base).unwrap_or_else(|_| base.to_owned());
        let resolve = |path: Option<PathBuf>| -> Result<Option<PathBuf>, ConfigError> {
            path.map(|path| {
                if path.as_os_str().is_empty() {
                    return Err(ConfigError::EmptyPath);
                }
                Ok(if path.is_absolute() {
                    path
                } else {
                    base.join(path)
                })
            })
            .transpose()
        };
        let ripgrep = match raw.external_tools.and_then(|tools| tools.rg) {
            Some(value) => {
                ToolSource::parse(&value).map_err(|_| ConfigError::InvalidExternalTool)?
            }
            None => ToolSource::Auto,
        };
        let session_id_header = parse_session_id_header(raw.session_id_header)?;
        let tui_theme = raw.tui.and_then(|tui| tui.theme).unwrap_or_default();
        let mut prelude_defaults = ResolvedPreludeDefaults {
            config_dir: Some(canonical_base),
            ..Default::default()
        };
        if let Some(prelude) = raw.prelude {
            if prelude.system_prompt.is_some() && prelude.system_prompt_file.is_some() {
                return Err(ConfigError::ConflictingSystemPrompt);
            }
            if prelude.dynamic_context.is_some() && prelude.dynamic_context_file.is_some() {
                return Err(ConfigError::ConflictingDynamicContext);
            }
            prelude_defaults.static_custom =
                match (prelude.system_prompt, prelude.system_prompt_file) {
                    (Some(text), None) => Some(text),
                    (None, Some(path)) => Some(read_explicit_prelude_file(path, Some(base))?),
                    (None, None) => None,
                    (Some(_), Some(_)) => unreachable!(),
                };
            prelude_defaults.dynamic_custom =
                match (prelude.dynamic_context, prelude.dynamic_context_file) {
                    (Some(text), None) => {
                        (!text.trim().is_empty()).then_some(DynamicCustomSlot::Inline(text))
                    }
                    (None, Some(path)) => Some(DynamicCustomSlot::File(
                        resolve_and_validate_dynamic_file(path, Some(base))?,
                    )),
                    (None, None) => None,
                    (Some(_), Some(_)) => unreachable!(),
                };
        }
        if let Some(skills) = raw.skills {
            if let Some(dirs) = skills.dirs {
                let mut resolved = Vec::with_capacity(dirs.len());
                for dir in dirs {
                    resolved.push(resolve_explicit_skill_dir(dir, Some(base))?);
                }
                prelude_defaults.skill_dirs = Some(resolved);
            }
            prelude_defaults.include_workspace_skills = skills.include_workspace;
        }
        let mut coordinator = CoordinatorSettings::default();
        if let Some(agents) = raw.agents {
            if let Some(dirs) = agents.dirs {
                let mut resolved = Vec::with_capacity(dirs.len());
                for dir in dirs {
                    resolved.push(resolve_explicit_agent_dir(dir, Some(base))?);
                }
                prelude_defaults.agent_dirs = Some(resolved);
            }
            prelude_defaults.include_workspace_agents = agents.include_workspace;
            if let Some(max_depth) = agents.max_depth {
                coordinator.max_depth = max_depth;
            }
            match (
                agents.max_concurrent_per_agent,
                agents.max_concurrent_per_session,
            ) {
                (Some(per_agent), Some(per_session)) => {
                    coordinator.max_concurrent_per_agent = per_agent;
                    coordinator.max_concurrent_per_session = per_session;
                }
                (Some(per_agent), None) => {
                    coordinator.max_concurrent_per_agent = per_agent;
                    coordinator.max_concurrent_per_session =
                        per_agent.max(DEFAULT_SESSION_AGENT_CONCURRENCY);
                }
                (None, Some(per_session)) => {
                    coordinator.max_concurrent_per_agent =
                        DEFAULT_AGENT_CONCURRENCY.min(per_session);
                    coordinator.max_concurrent_per_session = per_session;
                }
                (None, None) => {}
            }
            if let Some(max_auto_wakeups) = agents.max_auto_wakeups {
                coordinator.max_auto_wakeups = max_auto_wakeups;
            }
            if let Some(sibling_debounce_ms) = agents.sibling_debounce_ms {
                coordinator.sibling_debounce_ms = sibling_debounce_ms;
            }
            if let Some(default_timeout_secs) = agents.default_timeout_secs {
                coordinator.default_timeout_secs = default_timeout_secs;
            }
            coordinator.validate().map_err(ConfigError::Definition)?;
        }
        if let Some(code_execution) = &raw.code_execution {
            code_execution
                .effective_over(CodeExecutionSettings::default())
                .validate()
                .map_err(ConfigError::Definition)?;
        }
        let web_search = raw.web_search.map(FileWebSearch::resolve).transpose()?;
        let mut profiles = raw.profiles;
        for profile in profiles.values_mut() {
            profile.workspace_root = profile
                .workspace_root
                .take()
                .map(|path| model::absolute_root(path, Some(base)))
                .transpose()?;
            if profile.system_prompt.is_some() && profile.system_prompt_file.is_some() {
                return Err(ConfigError::ConflictingSystemPrompt);
            }
            if profile.dynamic_context.is_some() && profile.dynamic_context_file.is_some() {
                return Err(ConfigError::ConflictingDynamicContext);
            }
            profile.resolved_system_prompt = match (
                profile.system_prompt.clone(),
                profile.system_prompt_file.take(),
            ) {
                (Some(text), None) => Some(text),
                (None, Some(path)) => Some(read_explicit_prelude_file(path, Some(base))?),
                (None, None) => None,
                (Some(_), Some(_)) => unreachable!(),
            };
            profile.resolved_dynamic_custom = match (
                profile.dynamic_context.clone(),
                profile.dynamic_context_file.take(),
            ) {
                (Some(text), None) => Some(DynamicCustomSlot::Inline(text)),
                (None, Some(path)) => Some(DynamicCustomSlot::File(
                    resolve_and_validate_dynamic_file(path, Some(base))?,
                )),
                (None, None) => None,
                (Some(_), Some(_)) => unreachable!(),
            };
            if let Some(dirs) = profile.skill_dirs.take() {
                let mut resolved = Vec::with_capacity(dirs.len());
                for dir in dirs {
                    resolved.push(resolve_explicit_skill_dir(dir, Some(base))?);
                }
                profile.resolved_skill_dirs = Some(resolved);
            }
            if let Some(dirs) = profile.agent_dirs.take() {
                let mut resolved = Vec::with_capacity(dirs.len());
                for dir in dirs {
                    resolved.push(resolve_explicit_agent_dir(dir, Some(base))?);
                }
                profile.resolved_agent_dirs = Some(resolved);
            }
        }
        Ok(Self {
            source: Some(source.to_owned()),
            config_dir: prelude_defaults.config_dir.clone(),
            mcp_source: None,
            store: resolve(raw.store)?,
            recovery_dir: resolve(raw.recovery_dir)?,
            default_profile: raw.default_profile,
            session_id_header,
            profiles,
            mcp_servers: BTreeMap::new(),
            ripgrep,
            tui_theme,
            prelude_defaults,
            code_execution_defaults: raw.code_execution,
            web_search,
            coordinator,
            warnings: Vec::new(),
        })
    }

    fn selected(&self, name: Option<&str>) -> Result<Option<(&str, &Profile)>, ConfigError> {
        name.or(self.default_profile.as_deref())
            .map(|name| {
                self.profiles
                    .get_key_value(name)
                    .map(|(key, profile)| (key.as_str(), profile))
                    .ok_or_else(|| ConfigError::UnknownProfile(name.to_owned()))
            })
            .transpose()
    }

    /// Read a selected preset, or None when no default/explicit profile exists.
    pub fn preset(&self, name: Option<&str>) -> Result<Option<SessionDefinition>, ConfigError> {
        self.selected(name)?
            .map(|selected| {
                model::resolve(
                    Some(selected),
                    DefinitionOverrides::default(),
                    &self.mcp_servers,
                    &self.prelude_defaults,
                    self.code_execution_defaults.as_ref(),
                    self.coordinator,
                )
            })
            .transpose()
    }

    /// Resolve explicit per-field choices over the selected preset and documented
    /// defaults. This constructs a new definition and never alters an open session.
    pub fn definition(
        &self,
        name: Option<&str>,
        overrides: DefinitionOverrides,
    ) -> Result<SessionDefinition, ConfigError> {
        model::resolve(
            self.selected(name)?,
            overrides,
            &self.mcp_servers,
            &self.prelude_defaults,
            self.code_execution_defaults.as_ref(),
            self.coordinator,
        )
    }

    /// File actually read, or None when defaults are empty/disabled.
    pub fn source(&self) -> Option<&Path> {
        self.source.as_deref()
    }

    /// Configuration directory associated with this configuration source, if any.
    pub fn config_dir(&self) -> Option<&Path> {
        self.config_dir.as_deref()
    }

    /// mcp.json file actually read, or None when none was read.
    pub fn mcp_source(&self) -> Option<&Path> {
        self.mcp_source.as_deref()
    }

    /// Warnings generated when loading configuration (e.g. ignored foreign keys).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Configured store directory, resolved relative to the TOML file.
    pub fn store_dir(&self) -> Option<&Path> {
        self.store.as_deref()
    }

    /// Configured recovery directory, resolved relative to the TOML file.
    pub fn recovery_dir(&self) -> Option<&Path> {
        self.recovery_dir.as_deref()
    }

    /// Every configured MCP server by id, selected or not. Selection happens
    /// only when constructing a new session definition.
    pub fn mcp_servers(&self) -> &BTreeMap<String, McpServerConfig> {
        &self.mcp_servers
    }

    /// MCP server ids selected by `profile` (or `default_profile` when `None`).
    pub fn selected_mcp_ids(&self, profile: Option<&str>) -> Result<Vec<String>, ConfigError> {
        Ok(self
            .selected(profile)?
            .and_then(|(_, p)| p.mcp.clone())
            .unwrap_or_default())
    }

    /// Configured source of the `rg` executable; defaults to `auto`
    /// (`ToolSource::Auto`: verified managed copy, else `rg >= 14` on `PATH`).
    pub fn ripgrep_source(&self) -> &ToolSource {
        &self.ripgrep
    }

    /// Configured TUI theme preference; defaults to [`TuiTheme::Auto`].
    pub fn tui_theme(&self) -> TuiTheme {
        self.tui_theme
    }

    /// Credential-free view of all configured named model profiles for child agent delegation.
    pub fn model_profiles(&self) -> BTreeMap<String, ModelProfile> {
        self.profiles
            .iter()
            .map(|(name, profile)| (name.clone(), profile.to_model_profile(name)))
            .collect()
    }

    /// Name of the default model profile configured via `default_profile`, if any.
    pub fn default_profile(&self) -> Option<&str> {
        self.default_profile.as_deref()
    }

    /// Default model request header when no session header setting is supplied.
    pub const DEFAULT_SESSION_ID_HEADER: &'static str = "x-session-id";

    /// Effective header for the active session/agent ID. An explicit blank disables it.
    pub fn session_id_header(&self) -> Option<&str> {
        match self.session_id_header.as_deref() {
            None => Some(Self::DEFAULT_SESSION_ID_HEADER),
            Some("") => None,
            name => name,
        }
    }

    /// Top-level configured skill directories from `[skills].dirs`, if specified.
    pub fn prelude_skill_dirs(&self) -> Option<&[PathBuf]> {
        self.prelude_defaults.skill_dirs.as_deref()
    }

    /// Top-level `[skills].include_workspace` override, if specified.
    pub fn prelude_include_workspace_skills(&self) -> Option<bool> {
        self.prelude_defaults.include_workspace_skills
    }

    /// Top-level configured agent preset directories from `[agents].dirs`, if specified.
    pub fn prelude_agent_dirs(&self) -> Option<&[PathBuf]> {
        self.prelude_defaults.agent_dirs.as_deref()
    }

    /// Top-level `[agents].include_workspace` override, if specified.
    pub fn prelude_include_workspace_agents(&self) -> Option<bool> {
        self.prelude_defaults.include_workspace_agents
    }

    /// Validated multi-agent coordinator limits from `[agents]`.
    pub fn coordinator(&self) -> CoordinatorSettings {
        self.coordinator
    }

    /// Validated host-level client `[web_search]` settings, if configured.
    pub fn web_search(&self) -> Option<&WebSearchConfig> {
        self.web_search.as_ref()
    }
}

fn parse_session_id_header(raw: Option<String>) -> Result<Option<String>, ConfigError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    // Preserve an explicit blank so it remains distinct from an absent setting.
    if trimmed.len() > 128
        || !trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
    {
        return Err(ConfigError::InvalidSessionIdHeader);
    }
    Ok(Some(trimmed.to_owned()))
}
