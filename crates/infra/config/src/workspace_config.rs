//! Strict, handle-relative loader and validator for `<workspace_root>/.tars/workspace.toml`.
//!
//! `.tars/workspace.toml` is a bounded outer selector file that picks a workspace
//! `default_profile` from the unified Agent Profile pool (built-in, user
//! `~/.tars/agents/`, and trusted workspace `.tars/agents/*.md`) plus safe,
//! bounded workspace defaults. Provider connections, endpoints, credentials,
//! permission modes, command network settings, and path-based prompt/skill/agent
//! overrides are strictly forbidden here.

use serde::Deserialize;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use tars_kernel::definition::{MAX_COMPACT_THRESHOLD, MIN_COMPACT_THRESHOLD};

/// Maximum accepted byte length of `<workspace_root>/.tars/workspace.toml` (64 KiB).
pub const MAX_WORKSPACE_CONFIG_BYTES: usize = 64 * 1024;

/// Supported `schema_version` for `.tars/workspace.toml`.
pub const WORKSPACE_CONFIG_SCHEMA_VERSION: u32 = 1;

const MAX_PROFILE_NAME_LEN: usize = 64;

/// Fields explicitly disallowed in `.tars/workspace.toml` (also rejected by `deny_unknown_fields`).
pub const FORBIDDEN_WORKSPACE_CONFIG_FIELDS: &[&str] = &[
    "provider",
    "endpoint",
    "credential",
    "api_key_env",
    "model",
    "models",
    "model_limits",
    "tools",
    "mcp",
    "system_prompt",
    "system_prompt_file",
    "dynamic_context",
    "dynamic_context_file",
    "skill_dirs",
    "agent_dirs",
    "permission_mode",
    "workspace_root",
    "command",
    "extra_tools",
    "extra_body",
    "render_options",
    "hooks",
];

/// Errors produced while safely reading or validating `.tars/workspace.toml`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceConfigError {
    /// `<workspace_root>/.tars` or `workspace.toml` is a symlink.
    #[error("workspace config path {0:?} must not be a symlink")]
    SymlinkNotAllowed(PathBuf),
    /// `<workspace_root>/.tars` or `workspace.toml` is not the expected file type (e.g. FIFO/dir/device).
    #[error("workspace config path {0:?} is not a regular file")]
    NotRegularFile(PathBuf),
    /// `<workspace_root>/.tars` exists but is not a directory.
    #[error("workspace .tars path {0:?} is not a directory")]
    DotTarsNotDirectory(PathBuf),
    /// File exceeded [`MAX_WORKSPACE_CONFIG_BYTES`].
    #[error("workspace config exceeds {MAX_WORKSPACE_CONFIG_BYTES} bytes")]
    TooLarge,
    /// File contents were not valid UTF-8.
    #[error("workspace config is not valid UTF-8")]
    InvalidUtf8,
    /// TOML syntax error, forbidden key, or unknown field.
    #[error("{0}")]
    InvalidToml(String),
    /// Unsupported `schema_version`.
    #[error(
        "unsupported workspace.toml schema_version {0}; expected {WORKSPACE_CONFIG_SCHEMA_VERSION}"
    )]
    UnsupportedVersion(u32),
    /// Invalid `default_profile` name.
    #[error(
        "invalid default_profile {0:?}; expected 1..=64 [a-z0-9-] without leading/trailing '-' or '--'"
    )]
    InvalidProfileName(String),
    /// Out-of-range `compact_threshold`.
    #[error("compact_threshold must be in {MIN_COMPACT_THRESHOLD}..={MAX_COMPACT_THRESHOLD}")]
    InvalidCompactThreshold(u8),
    /// Underlying filesystem error without leaking file contents.
    #[error("workspace config {path:?}: {kind:?}")]
    Io {
        /// Affected path.
        path: PathBuf,
        /// I/O error category.
        kind: io::ErrorKind,
    },
}

/// Validated contents of `<workspace_root>/.tars/workspace.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    /// Optional schema version (`1` when specified).
    #[serde(default)]
    pub schema_version: Option<u32>,
    /// Optional default Agent Profile name from the unified pool.
    #[serde(default)]
    pub default_profile: Option<String>,
    /// Optional default for scanning `<workspace_root>/.tars/skills`.
    #[serde(default)]
    pub include_workspace_skills: Option<bool>,
    /// Optional default for scanning `<workspace_root>/.tars/agents`.
    #[serde(default)]
    pub include_workspace_agents: Option<bool>,
    /// Optional bounded default for automatic compaction.
    #[serde(default)]
    pub auto_compact: Option<bool>,
    /// Optional bounded default compaction trigger percentage (`10..=95`).
    #[serde(default)]
    pub compact_threshold: Option<u8>,
    /// Workspace defaults for deferred MCP tools.
    pub tool_search: Option<tars_kernel::definition::ToolSearchOverrides>,
}

/// Successfully loaded and validated `.tars/workspace.toml` along with raw source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedWorkspaceConfig {
    /// Canonicalized workspace root that owned this file.
    pub workspace_root: PathBuf,
    /// Full path to `<canonical_workspace_root>/.tars/workspace.toml`.
    pub file_path: PathBuf,
    /// Exact raw UTF-8 text used for SHA-256 content-pinned trust.
    pub raw_text: String,
    /// Validated selector configuration.
    pub config: WorkspaceConfig,
}

/// Parse and strictly validate raw `.tars/workspace.toml` text.
pub fn parse_workspace_config(raw_text: &str) -> Result<WorkspaceConfig, WorkspaceConfigError> {
    if raw_text.len() > MAX_WORKSPACE_CONFIG_BYTES {
        return Err(WorkspaceConfigError::TooLarge);
    }
    let config: WorkspaceConfig = toml::from_str(raw_text).map_err(|err| {
        if let Some(span) = err.span() {
            let prefix = &raw_text[..span.start.min(raw_text.len())];
            let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
            let col = prefix
                .rsplit('\n')
                .next()
                .map_or(1, |s| s.chars().count() + 1);
            let msg = err.message();
            // Highlight forbidden keys clearly without echoing arbitrary values.
            for forbidden in FORBIDDEN_WORKSPACE_CONFIG_FIELDS {
                if msg.contains(&format!("unknown field `{forbidden}`")) {
                    return WorkspaceConfigError::InvalidToml(format!(
                        "forbidden field '{forbidden}' is not allowed in .tars/workspace.toml (line {line}, column {col})"
                    ));
                }
            }
            WorkspaceConfigError::InvalidToml(format!(
                "invalid workspace.toml at line {line}, column {col}: {}",
                msg
            ))
        } else {
            WorkspaceConfigError::InvalidToml(format!("invalid workspace.toml: {}", err.message()))
        }
    })?;

    if let Some(version) = config.schema_version
        && version != WORKSPACE_CONFIG_SCHEMA_VERSION
    {
        return Err(WorkspaceConfigError::UnsupportedVersion(version));
    }
    if let Some(name) = &config.default_profile {
        validate_agent_profile_name(name)?;
    }
    if let Some(policy) = &config.tool_search {
        policy
            .validate()
            .map_err(|e| WorkspaceConfigError::InvalidToml(e.to_string()))?;
    }
    if let Some(threshold) = config.compact_threshold
        && !(MIN_COMPACT_THRESHOLD..=MAX_COMPACT_THRESHOLD).contains(&threshold)
    {
        return Err(WorkspaceConfigError::InvalidCompactThreshold(threshold));
    }
    Ok(config)
}

/// Validate an Agent Profile name (`1..=64` `[a-z0-9-]`, no leading/trailing `-` or `--`).
pub fn validate_agent_profile_name(name: &str) -> Result<(), WorkspaceConfigError> {
    if name.is_empty()
        || name.len() > MAX_PROFILE_NAME_LEN
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(WorkspaceConfigError::InvalidProfileName(name.to_owned()));
    }
    Ok(())
}

/// Safely read and validate `<workspace_root>/.tars/workspace.toml`.
///
/// Returns `Ok(None)` when `<workspace_root>/.tars` or `workspace.toml` does not exist.
/// On Unix, opens `.tars` with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` and then opens
/// `workspace.toml` relative to that directory descriptor with `O_NOFOLLOW | O_CLOEXEC`,
/// verifying via `fstat` that it is a regular file within [`MAX_WORKSPACE_CONFIG_BYTES`].
pub fn load_workspace_config(
    workspace_root: &Path,
) -> Result<Option<LoadedWorkspaceConfig>, WorkspaceConfigError> {
    let canonical_root = match std::fs::canonicalize(workspace_root) {
        Ok(path) => path,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(WorkspaceConfigError::Io {
                path: workspace_root.join(".tars").join("workspace.toml"),
                kind: err.kind(),
            });
        }
    };
    let file_path = canonical_root.join(".tars").join("workspace.toml");
    let Some(raw_text) = read_workspace_config_nofollow(&canonical_root, &file_path)? else {
        return Ok(None);
    };
    let config = parse_workspace_config(&raw_text)?;
    Ok(Some(LoadedWorkspaceConfig {
        workspace_root: canonical_root,
        file_path,
        raw_text,
        config,
    }))
}

#[cfg(unix)]
fn read_workspace_config_nofollow(
    canonical_root: &Path,
    file_path: &Path,
) -> Result<Option<String>, WorkspaceConfigError> {
    use rustix::fs::{FileType, Mode, OFlags, fstat, open, openat};
    use rustix::io::Errno;

    let dot_tars_path = canonical_root.join(".tars");
    let root_fd = open(
        canonical_root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|errno| map_open_err(errno, canonical_root, false))?;

    let dot_tars_fd = match openat(
        &root_fd,
        ".tars",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err(WorkspaceConfigError::SymlinkNotAllowed(dot_tars_path)),
        Err(Errno::NOTDIR) => {
            // Could be a symlink on some platforms or a regular file.
            if std::fs::symlink_metadata(&dot_tars_path)
                .is_ok_and(|meta| meta.file_type().is_symlink())
            {
                return Err(WorkspaceConfigError::SymlinkNotAllowed(dot_tars_path));
            }
            return Err(WorkspaceConfigError::DotTarsNotDirectory(dot_tars_path));
        }
        Err(errno) => return Err(map_open_err(errno, &dot_tars_path, true)),
    };

    let cfg_fd = match openat(
        &dot_tars_fd,
        "workspace.toml",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err(WorkspaceConfigError::SymlinkNotAllowed(file_path.into())),
        Err(errno) => return Err(map_open_err(errno, file_path, false)),
    };

    let stat = fstat(&cfg_fd).map_err(|errno| {
        let io_err = io::Error::from_raw_os_error(errno.raw_os_error());
        WorkspaceConfigError::Io {
            path: file_path.into(),
            kind: io_err.kind(),
        }
    })?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(WorkspaceConfigError::NotRegularFile(file_path.into()));
    }
    if stat.st_size > MAX_WORKSPACE_CONFIG_BYTES as i64 {
        return Err(WorkspaceConfigError::TooLarge);
    }

    let file = std::fs::File::from(cfg_fd);
    let mut bytes = Vec::new();
    file.take(MAX_WORKSPACE_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| WorkspaceConfigError::Io {
            path: file_path.into(),
            kind: err.kind(),
        })?;
    if bytes.len() > MAX_WORKSPACE_CONFIG_BYTES {
        return Err(WorkspaceConfigError::TooLarge);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| WorkspaceConfigError::InvalidUtf8)
}

#[cfg(unix)]
fn map_open_err(errno: rustix::io::Errno, path: &Path, is_dot_tars: bool) -> WorkspaceConfigError {
    if errno == rustix::io::Errno::LOOP {
        return WorkspaceConfigError::SymlinkNotAllowed(path.to_path_buf());
    }
    if is_dot_tars && errno == rustix::io::Errno::NOTDIR {
        return WorkspaceConfigError::DotTarsNotDirectory(path.to_path_buf());
    }
    let io_err = io::Error::from_raw_os_error(errno.raw_os_error());
    WorkspaceConfigError::Io {
        path: path.to_path_buf(),
        kind: io_err.kind(),
    }
}

#[cfg(windows)]
fn read_workspace_config_nofollow(
    canonical_root: &Path,
    file_path: &Path,
) -> Result<Option<String>, WorkspaceConfigError> {
    use crate::fs_atomic::{
        WindowsNoFollowError, open_dir_windows_nofollow, open_regular_windows_nofollow,
    };

    let dot_tars_path = canonical_root.join(".tars");
    let _dot_tars = match open_dir_windows_nofollow(&dot_tars_path) {
        Ok(dir) => dir,
        Err(WindowsNoFollowError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(WindowsNoFollowError::ReparsePoint) => {
            return Err(WorkspaceConfigError::SymlinkNotAllowed(dot_tars_path));
        }
        Err(WindowsNoFollowError::NotExpectedType) => {
            return Err(WorkspaceConfigError::DotTarsNotDirectory(dot_tars_path));
        }
        Err(WindowsNoFollowError::TooLarge) => {
            return Err(WorkspaceConfigError::DotTarsNotDirectory(dot_tars_path));
        }
        Err(WindowsNoFollowError::Io(err)) => {
            return Err(WorkspaceConfigError::Io {
                path: dot_tars_path,
                kind: err.kind(),
            });
        }
    };

    let file = match open_regular_windows_nofollow(file_path, MAX_WORKSPACE_CONFIG_BYTES) {
        Ok(file) => file,
        Err(WindowsNoFollowError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(WindowsNoFollowError::ReparsePoint) => {
            return Err(WorkspaceConfigError::SymlinkNotAllowed(file_path.into()));
        }
        Err(WindowsNoFollowError::NotExpectedType) => {
            return Err(WorkspaceConfigError::NotRegularFile(file_path.into()));
        }
        Err(WindowsNoFollowError::TooLarge) => {
            return Err(WorkspaceConfigError::TooLarge);
        }
        Err(WindowsNoFollowError::Io(err)) => {
            return Err(WorkspaceConfigError::Io {
                path: file_path.into(),
                kind: err.kind(),
            });
        }
    };

    let mut bytes = Vec::new();
    file.take(MAX_WORKSPACE_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| WorkspaceConfigError::Io {
            path: file_path.into(),
            kind: err.kind(),
        })?;
    if bytes.len() > MAX_WORKSPACE_CONFIG_BYTES {
        return Err(WorkspaceConfigError::TooLarge);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| WorkspaceConfigError::InvalidUtf8)
}

#[cfg(not(any(unix, windows)))]
fn read_workspace_config_nofollow(
    canonical_root: &Path,
    file_path: &Path,
) -> Result<Option<String>, WorkspaceConfigError> {
    let dot_tars_path = canonical_root.join(".tars");
    match std::fs::symlink_metadata(&dot_tars_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(WorkspaceConfigError::SymlinkNotAllowed(dot_tars_path));
        }
        Ok(meta) if !meta.file_type().is_dir() => {
            return Err(WorkspaceConfigError::DotTarsNotDirectory(dot_tars_path));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(WorkspaceConfigError::Io {
                path: dot_tars_path,
                kind: err.kind(),
            });
        }
    }
    match std::fs::symlink_metadata(file_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(WorkspaceConfigError::SymlinkNotAllowed(file_path.into()));
        }
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(WorkspaceConfigError::NotRegularFile(file_path.into()));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(WorkspaceConfigError::Io {
                path: file_path.into(),
                kind: err.kind(),
            });
        }
    }
    let file = std::fs::File::open(file_path).map_err(|err| WorkspaceConfigError::Io {
        path: file_path.into(),
        kind: err.kind(),
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_WORKSPACE_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| WorkspaceConfigError::Io {
            path: file_path.into(),
            kind: err.kind(),
        })?;
    if bytes.len() > MAX_WORKSPACE_CONFIG_BYTES {
        return Err(WorkspaceConfigError::TooLarge);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| WorkspaceConfigError::InvalidUtf8)
}

/// Produce a simple line-by-line diff between previously trusted and current `workspace.toml`.
pub fn workspace_config_diff(previous: &str, current: &str) -> String {
    let prev_lines: Vec<&str> = previous.lines().collect();
    let curr_lines: Vec<&str> = current.lines().collect();
    let mut out = String::new();
    let max_len = prev_lines.len().max(curr_lines.len());
    for i in 0..max_len {
        match (prev_lines.get(i), curr_lines.get(i)) {
            (Some(a), Some(b)) if a == b => {
                out.push(' ');
                out.push_str(a);
                out.push('\n');
            }
            (Some(a), Some(b)) => {
                out.push('-');
                out.push_str(a);
                out.push('\n');
                out.push('+');
                out.push_str(b);
                out.push('\n');
            }
            (Some(a), None) => {
                out.push('-');
                out.push_str(a);
                out.push('\n');
            }
            (None, Some(b)) => {
                out.push('+');
                out.push_str(b);
                out.push('\n');
            }
            (None, None) => break,
        }
    }
    out
}

/// Explicit bounded defaults from a trusted `.tars/workspace.toml` applied when
/// neither CLI flags nor higher-precedence overrides specified them.
pub fn apply_workspace_config_defaults(
    cfg: &WorkspaceConfig,
    overrides: &mut crate::DefinitionOverrides,
) {
    if overrides.prelude.include_workspace_skills.is_none()
        && let Some(val) = cfg.include_workspace_skills
    {
        overrides.prelude.include_workspace_skills = Some(val);
    }
    if overrides.prelude.include_workspace_agents.is_none()
        && let Some(val) = cfg.include_workspace_agents
    {
        overrides.prelude.include_workspace_agents = Some(val);
    }
    if overrides.auto_compact.is_none()
        && let Some(val) = cfg.auto_compact
    {
        overrides.auto_compact = Some(val);
    }
    overrides.workspace_search.clone_from(&cfg.tool_search);
    if overrides.compact_threshold.is_none()
        && let Some(val) = cfg.compact_threshold
    {
        overrides.compact_threshold = Some(val);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_bounded_workspace_config() {
        let raw = r#"
schema_version = 1
default_profile = "rust-reviewer"
include_workspace_skills = false
include_workspace_agents = true
auto_compact = true
compact_threshold = 75
"#;
        let cfg = parse_workspace_config(raw).expect("valid config");
        assert_eq!(cfg.schema_version, Some(1));
        assert_eq!(cfg.default_profile.as_deref(), Some("rust-reviewer"));
        assert_eq!(cfg.include_workspace_skills, Some(false));
        assert_eq!(cfg.include_workspace_agents, Some(true));
        assert_eq!(cfg.auto_compact, Some(true));
        assert_eq!(cfg.compact_threshold, Some(75));
    }

    #[test]
    fn rejects_all_forbidden_and_unknown_fields() {
        for forbidden in [
            "provider = \"openai\"",
            "endpoint = \"https://example.com\"",
            "credential = \"foo\"",
            "api_key_env = \"OPENAI_API_KEY\"",
            "model = \"gpt-4\"",
            "models = [\"gpt-4\"]",
            "tools = [\"read_file\"]",
            "mcp = [\"fs\"]",
            "system_prompt = \"hi\"",
            "system_prompt_file = \"prompt.md\"",
            "dynamic_context_file = \"ctx.md\"",
            "skill_dirs = [\"skills\"]",
            "agent_dirs = [\"agents\"]",
            "permission_mode = \"full-access\"",
            "workspace_root = \"/tmp\"",
            "extra_tools = []",
            "render_options = {}",
            "hooks = []",
            "totally_unknown_key = true",
        ] {
            let err =
                parse_workspace_config(forbidden).expect_err(&format!("must reject: {forbidden}"));
            assert!(
                matches!(err, WorkspaceConfigError::InvalidToml(_)),
                "{forbidden}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_invalid_version_profile_and_threshold() {
        assert!(matches!(
            parse_workspace_config("schema_version = 2"),
            Err(WorkspaceConfigError::UnsupportedVersion(2))
        ));
        assert!(matches!(
            parse_workspace_config("default_profile = \"Bad_Name\""),
            Err(WorkspaceConfigError::InvalidProfileName(_))
        ));
        assert!(matches!(
            parse_workspace_config("compact_threshold = 5"),
            Err(WorkspaceConfigError::InvalidCompactThreshold(5))
        ));
    }

    #[test]
    fn applies_workspace_defaults_only_when_override_absent() {
        let cfg = WorkspaceConfig {
            schema_version: Some(1),
            default_profile: Some("dev".into()),
            include_workspace_skills: Some(false),
            include_workspace_agents: Some(false),
            auto_compact: Some(false),
            compact_threshold: Some(55),
            tool_search: None,
        };
        let mut overrides = crate::DefinitionOverrides {
            auto_compact: Some(true),
            ..Default::default()
        };
        apply_workspace_config_defaults(&cfg, &mut overrides);
        assert_eq!(overrides.auto_compact, Some(true));
        assert_eq!(overrides.compact_threshold, Some(55));
        assert_eq!(overrides.prelude.include_workspace_skills, Some(false));
        assert_eq!(overrides.prelude.include_workspace_agents, Some(false));
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_symlinks_on_dot_tars_and_workspace_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target_dir = tempfile::tempdir().expect("target");
        std::fs::write(
            target_dir.path().join("workspace.toml"),
            "schema_version = 1\n",
        )
        .unwrap();

        // Symlink .tars itself
        std::os::unix::fs::symlink(target_dir.path(), dir.path().join(".tars")).unwrap();
        assert!(matches!(
            load_workspace_config(dir.path()),
            Err(WorkspaceConfigError::SymlinkNotAllowed(_))
        ));

        // Real .tars, symlink workspace.toml
        std::fs::remove_file(dir.path().join(".tars")).unwrap();
        std::fs::create_dir(dir.path().join(".tars")).unwrap();
        std::os::unix::fs::symlink(
            target_dir.path().join("workspace.toml"),
            dir.path().join(".tars").join("workspace.toml"),
        )
        .unwrap();
        assert!(matches!(
            load_workspace_config(dir.path()),
            Err(WorkspaceConfigError::SymlinkNotAllowed(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_non_regular_file_and_oversized_and_invalid_utf8() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dot_tars = dir.path().join(".tars");
        std::fs::create_dir(&dot_tars).unwrap();

        // Directory named workspace.toml
        std::fs::create_dir(dot_tars.join("workspace.toml")).unwrap();
        assert!(matches!(
            load_workspace_config(dir.path()),
            Err(WorkspaceConfigError::NotRegularFile(_))
        ));
        std::fs::remove_dir(dot_tars.join("workspace.toml")).unwrap();

        // Invalid UTF-8
        std::fs::write(dot_tars.join("workspace.toml"), [0xff, 0xfe]).unwrap();
        assert!(matches!(
            load_workspace_config(dir.path()),
            Err(WorkspaceConfigError::InvalidUtf8)
        ));

        // Oversized
        let big = " ".repeat(MAX_WORKSPACE_CONFIG_BYTES + 1);
        std::fs::write(dot_tars.join("workspace.toml"), big).unwrap();
        assert!(matches!(
            load_workspace_config(dir.path()),
            Err(WorkspaceConfigError::TooLarge)
        ));
    }
}
