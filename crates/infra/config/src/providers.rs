//! Built-in model provider presets and safe `config.toml` profile updates.
//!
//! `upsert_profile_in_config` is invoked only on explicit user confirmation,
//! never silently on startup, and writes only `credential = "<name>"` references
//! (never plaintext API keys).

mod merge;
mod presets;
#[cfg(test)]
mod tests;

pub use presets::{PROVIDER_PRESETS, ProviderPreset, find_provider_preset};

use self::merge::{merge_existing_config, merge_web_search_config, rendered_web_search_fields};
use crate::error::ConfigError;
use crate::file::{Config, ConfigSource};
use crate::fs_atomic::{ReplaceMode, atomic_write_bytes};
use crate::paths::toml_string;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::Path;
use tars_kernel::definition::{
    DefinitionError, ModelLimits, Provider, WebSearchConfig, is_all_standard_efforts,
    normalize_input_modalities, normalize_reasoning_efforts, valid_credential_name,
    valid_http_endpoint, validate_effort_for_model,
};

const MAX_CONFIG_FILE_BYTES: usize = 1024 * 1024;

/// Explicit user-confirmed profile parameters for [`upsert_profile_in_config`].
///
/// Carries only a credential store reference name (`credential`), never a
/// plaintext API key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileUpsertInput {
    /// Profile table name (`[profiles.<profile_name>]`).
    pub profile_name: String,
    /// Model wire protocol.
    pub provider: Provider,
    /// Non-empty model identifier without control characters.
    pub model: String,
    /// Optional list of selectable model identifiers for this profile.
    pub models: Vec<String>,
    /// Credential store entry name (`credential = "<name>"`).
    pub credential: String,
    /// Optional custom HTTP(S) endpoint URL; empty/whitespace-only is treated as `None`.
    pub endpoint: Option<String>,
    /// Optional maximum output tokens per model call (required and positive for Anthropic).
    pub max_output_tokens: Option<u32>,
    /// Optional model context window in tokens (`Some(0)` is rejected; `None` preserves existing manual config unless `clear_profile_limits` is set).
    pub context_window: Option<u64>,
    /// Optional explicit per-model output limit, context window, reasoning efforts, and input modalities map (`[profiles.<name>.model_limits.<model>]`).
    pub model_limits: BTreeMap<String, ModelLimits>,
    /// When true, remove profile-level `max_output_tokens` (or legacy `max_tokens`) / `context_window`
    /// and replace any existing `[profiles.<name>.model_limits.*]` subtables with `model_limits`.
    pub clear_profile_limits: bool,
}

struct NormalizedUpsert<'a> {
    profile_name: &'a str,
    provider: Provider,
    model: &'a str,
    models: Vec<&'a str>,
    credential: &'a str,
    endpoint: Option<&'a str>,
    max_output_tokens: Option<u32>,
    context_window: Option<u64>,
    model_limits: BTreeMap<&'a str, ModelLimits>,
    clear_profile_limits: bool,
}

/// Insert or update `[profiles.<profile_name>]` in `config_path` using only a
/// `credential = "<name>"` reference, validating the full resulting config
/// (including sibling `mcp.json` or `TARS_MCP_CONFIG`) before atomic write.
pub fn upsert_profile_in_config(
    config_path: &Path,
    input: &ProfileUpsertInput,
) -> Result<Config, ConfigError> {
    let normalized = validate_upsert_input(input)?;
    atomic_update_config(config_path, |existing| match existing {
        None => Ok(render_new_config(&normalized)),
        Some(text) => merge_existing_config(text, &normalized),
    })
}

/// Insert or update top-level `[web_search]` in `config_path`, storing at most
/// a `credential = "<name>"` or `api_key_env` reference (never plaintext API keys)
/// and validating the full resulting configuration before atomic write.
pub fn upsert_web_search_in_config(
    config_path: &Path,
    input: &WebSearchConfig,
) -> Result<Config, ConfigError> {
    input.validate().map_err(ConfigError::Definition)?;
    atomic_update_config(config_path, |existing| match existing {
        None => Ok(render_new_web_search_config(input)),
        Some(text) => merge_web_search_config(text, input),
    })
}

fn atomic_update_config(
    config_path: &Path,
    render: impl FnOnce(Option<&str>) -> Result<String, ConfigError>,
) -> Result<Config, ConfigError> {
    if config_path.as_os_str().is_empty() {
        return Err(ConfigError::EmptyPath);
    }
    let abs_path = std::path::absolute(config_path).map_err(|error| ConfigError::Io {
        path: config_path.to_path_buf(),
        kind: error.kind(),
    })?;

    // Check symlink_metadata BEFORE exists() so dangling symlinks fail closed.
    let lstat_meta = match std::fs::symlink_metadata(&abs_path) {
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(ConfigError::Io {
                path: config_path.to_path_buf(),
                kind: error.kind(),
            });
        }
    };

    let (rendered, replace_mode) = match lstat_meta {
        None => (render(None)?, ReplaceMode::CreateNew),
        Some(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ConfigError::SymlinkNotAllowed(config_path.to_path_buf()));
            }
            if !meta.file_type().is_file() {
                return Err(ConfigError::Io {
                    path: config_path.to_path_buf(),
                    kind: io::ErrorKind::InvalidInput,
                });
            }
            let existing = read_existing_config(&abs_path, config_path, &meta)?;
            (render(Some(&existing))?, ReplaceMode::Overwrite)
        }
    };

    let mut candidate = Config::parse_toml(&rendered, &abs_path)?;
    candidate.load_mcp_for_base_dir(abs_path.parent())?;
    candidate.validate_profiles()?;

    if let Some(parent) = abs_path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|error| ConfigError::Io {
            path: parent.to_path_buf(),
            kind: error.kind(),
        })?;
    }

    // Re-check symlink immediately before atomic rename when overwriting.
    if replace_mode == ReplaceMode::Overwrite
        && let Ok(meta) = std::fs::symlink_metadata(&abs_path)
        && meta.file_type().is_symlink()
    {
        return Err(ConfigError::SymlinkNotAllowed(config_path.to_path_buf()));
    }

    atomic_write_bytes(
        &abs_path,
        Some(".config.toml.pending-"),
        rendered.as_bytes(),
        replace_mode,
    )
    .map_err(|error| ConfigError::Io {
        path: config_path.to_path_buf(),
        kind: error.kind(),
    })?;

    Config::load(ConfigSource::File(abs_path))
}

fn render_new_web_search_config(input: &WebSearchConfig) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "version = 1");
    let _ = writeln!(out, "store = \"data\"");
    let _ = writeln!(out, "recovery_dir = \".\"");
    out.push('\n');
    let _ = writeln!(out, "[web_search]");
    for line in rendered_web_search_fields(input) {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn validate_upsert_input(input: &ProfileUpsertInput) -> Result<NormalizedUpsert<'_>, ConfigError> {
    let profile_name = input.profile_name.trim();
    if profile_name.is_empty() {
        return Err(ConfigError::EmptyProfile);
    }
    if !valid_credential_name(profile_name) {
        return Err(ConfigError::InvalidProfileName);
    }

    let credential = input.credential.trim();
    if !valid_credential_name(credential) {
        return Err(ConfigError::Definition(
            DefinitionError::InvalidCredentialReference,
        ));
    }

    let model = input.model.trim();
    if model.is_empty() || model.chars().any(char::is_control) {
        return Err(ConfigError::Definition(DefinitionError::BlankModel));
    }

    let mut unique_models = Vec::with_capacity(1 + input.models.len());
    let mut seen_models = HashSet::with_capacity(1 + input.models.len());
    unique_models.push(model);
    seen_models.insert(model);
    for entry in &input.models {
        let trimmed = entry.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            return Err(ConfigError::InvalidProfileModels(profile_name.to_owned()));
        }
        if seen_models.insert(trimmed) {
            unique_models.push(trimmed);
        }
    }

    let endpoint = input
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(ep) = endpoint
        && (ep.chars().any(char::is_control) || !valid_http_endpoint(ep))
    {
        return Err(ConfigError::Definition(DefinitionError::InvalidEndpoint));
    }

    if input.max_output_tokens == Some(0) {
        return Err(ConfigError::Definition(
            DefinitionError::InvalidMaxOutputTokens,
        ));
    }
    if input.context_window == Some(0) {
        return Err(ConfigError::Definition(
            DefinitionError::InvalidContextWindow,
        ));
    }
    let mut normalized_limits = BTreeMap::new();
    let mut seen_limit_keys = HashSet::with_capacity(input.model_limits.len());
    for (raw_id, limits) in &input.model_limits {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty()
            || trimmed_id.chars().any(char::is_control)
            || !seen_limit_keys.insert(trimmed_id)
        {
            return Err(ConfigError::InvalidProfileModels(profile_name.to_owned()));
        }
        if limits.max_output_tokens == Some(0) {
            return Err(ConfigError::Definition(
                DefinitionError::InvalidMaxOutputTokens,
            ));
        }
        if limits.context_window == Some(0) {
            return Err(ConfigError::Definition(
                DefinitionError::InvalidContextWindow,
            ));
        }
        let normalized_efforts = if let Some(raw_efforts) = &limits.reasoning_efforts {
            let canon =
                normalize_reasoning_efforts(raw_efforts).map_err(ConfigError::Definition)?;
            (!is_all_standard_efforts(&canon)).then_some(canon)
        } else {
            None
        };
        let normalized_default_effort = if let Some(raw_default) = &limits.default_reasoning_effort
        {
            Some(
                validate_effort_for_model(raw_default, normalized_efforts.as_deref())
                    .map_err(ConfigError::Definition)?,
            )
        } else {
            None
        };
        let normalized_modalities = limits
            .input_modalities
            .as_deref()
            .map(normalize_input_modalities)
            .transpose()
            .map_err(ConfigError::Definition)?;
        if limits.max_output_tokens.is_some()
            || limits.context_window.is_some()
            || normalized_efforts.is_some()
            || normalized_default_effort.is_some()
            || normalized_modalities.is_some()
        {
            normalized_limits.insert(
                trimmed_id,
                ModelLimits {
                    max_output_tokens: limits.max_output_tokens,
                    context_window: limits.context_window,
                    reasoning_efforts: normalized_efforts,
                    default_reasoning_effort: normalized_default_effort,
                    input_modalities: normalized_modalities,
                },
            );
        }
    }
    if input.provider == Provider::Anthropic {
        for candidate in &unique_models {
            let effective = normalized_limits
                .get(candidate)
                .and_then(|limits| limits.max_output_tokens)
                .or(input.max_output_tokens);
            if effective.is_none() {
                return Err(ConfigError::AnthropicRequiresMaxOutputTokens);
            }
        }
    }

    Ok(NormalizedUpsert {
        profile_name,
        provider: input.provider,
        model,
        models: unique_models,
        credential,
        endpoint,
        max_output_tokens: input.max_output_tokens,
        context_window: input.context_window,
        model_limits: normalized_limits,
        clear_profile_limits: input.clear_profile_limits,
    })
}

fn render_new_config(input: &NormalizedUpsert<'_>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "version = 1");
    let _ = writeln!(out, "store = \"data\"");
    let _ = writeln!(out, "recovery_dir = \".\"");
    let _ = writeln!(out, "default_profile = {}", toml_string(input.profile_name));
    out.push('\n');
    let _ = writeln!(out, "[profiles.{}]", input.profile_name);
    for line in rendered_profile_fields(input) {
        out.push_str(&line);
        out.push('\n');
    }
    let limits_sections = render_model_limits_sections(input, "\n");
    if !limits_sections.is_empty() {
        out.push('\n');
        out.push_str(&limits_sections);
    }
    out
}

fn format_models_line(models: &[&str]) -> Option<String> {
    if models.len() < 2 {
        return None;
    }
    let items: Vec<String> = models.iter().map(|model| toml_string(model)).collect();
    Some(format!("models = [{}]", items.join(", ")))
}

fn rendered_profile_fields(input: &NormalizedUpsert<'_>) -> Vec<String> {
    let mut lines = vec![
        format!("provider = {}", toml_string(input.provider.as_str())),
        format!("model = {}", toml_string(input.model)),
    ];
    if let Some(models_line) = format_models_line(&input.models) {
        lines.push(models_line);
    }
    lines.push(format!("credential = {}", toml_string(input.credential)));
    if let Some(ep) = input.endpoint {
        lines.push(format!("endpoint = {}", toml_string(ep)));
    }
    if !input.clear_profile_limits
        && let Some(max_output_tokens) = input.max_output_tokens
    {
        lines.push(format!("max_output_tokens = {max_output_tokens}"));
    }
    if !input.clear_profile_limits
        && let Some(context_window) = input.context_window
    {
        lines.push(format!("context_window = {context_window}"));
    }
    lines
}

fn render_model_limits_sections(input: &NormalizedUpsert<'_>, eol: &str) -> String {
    let mut out = String::new();
    let mut first = true;
    for (model_id, limits) in &input.model_limits {
        if limits.max_output_tokens.is_none()
            && limits.context_window.is_none()
            && limits.reasoning_efforts.is_none()
            && limits.default_reasoning_effort.is_none()
            && limits.input_modalities.is_none()
        {
            continue;
        }
        if !first {
            out.push_str(eol);
        }
        first = false;
        let _ = write!(
            out,
            "[profiles.{}.model_limits.{}]{eol}",
            input.profile_name,
            toml_string(model_id)
        );
        if let Some(max_output_tokens) = limits.max_output_tokens {
            let _ = write!(out, "max_output_tokens = {max_output_tokens}{eol}");
        }
        if let Some(context_window) = limits.context_window {
            let _ = write!(out, "context_window = {context_window}{eol}");
        }
        if let Some(efforts) = &limits.reasoning_efforts {
            let rendered: Vec<String> = efforts.iter().map(|e| toml_string(e)).collect();
            let _ = write!(out, "reasoning_efforts = [{}]{eol}", rendered.join(", "));
        }
        if let Some(default_effort) = &limits.default_reasoning_effort {
            let _ = write!(
                out,
                "default_reasoning_effort = {}{eol}",
                toml_string(default_effort)
            );
        }
        if let Some(modalities) = &limits.input_modalities {
            let rendered: Vec<String> = modalities.iter().map(|m| toml_string(m)).collect();
            let _ = write!(out, "input_modalities = [{}]{eol}", rendered.join(", "));
        }
    }
    out
}

fn read_existing_config(
    abs_path: &Path,
    display_path: &Path,
    lstat_meta: &std::fs::Metadata,
) -> Result<String, ConfigError> {
    let file = open_config_nofollow(abs_path, display_path, lstat_meta)?;
    let mut text = String::new();
    file.take(MAX_CONFIG_FILE_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|error| ConfigError::Io {
            path: display_path.to_path_buf(),
            kind: error.kind(),
        })?;
    if text.len() > MAX_CONFIG_FILE_BYTES {
        return Err(ConfigError::TooLarge);
    }
    Ok(text)
}

#[cfg(unix)]
fn open_config_nofollow(
    abs_path: &Path,
    display_path: &Path,
    lstat_meta: &std::fs::Metadata,
) -> Result<std::fs::File, ConfigError> {
    use rustix::fs::{Mode, OFlags, open};
    use std::os::unix::fs::MetadataExt;

    let fd = open(abs_path, OFlags::RDONLY | OFlags::NOFOLLOW, Mode::empty()).map_err(|errno| {
        if errno == rustix::io::Errno::LOOP {
            ConfigError::SymlinkNotAllowed(display_path.to_path_buf())
        } else {
            let io_err = io::Error::from_raw_os_error(errno.raw_os_error());
            ConfigError::Io {
                path: display_path.to_path_buf(),
                kind: io_err.kind(),
            }
        }
    })?;
    let file = std::fs::File::from(fd);
    let fstat_meta = file.metadata().map_err(|error| ConfigError::Io {
        path: display_path.to_path_buf(),
        kind: error.kind(),
    })?;
    if !fstat_meta.file_type().is_file() {
        return Err(ConfigError::Io {
            path: display_path.to_path_buf(),
            kind: io::ErrorKind::InvalidInput,
        });
    }
    if fstat_meta.dev() != lstat_meta.dev() || fstat_meta.ino() != lstat_meta.ino() {
        return Err(ConfigError::Io {
            path: display_path.to_path_buf(),
            kind: io::ErrorKind::InvalidInput,
        });
    }
    if fstat_meta.len() > MAX_CONFIG_FILE_BYTES as u64 {
        return Err(ConfigError::TooLarge);
    }
    Ok(file)
}

#[cfg(windows)]
fn open_config_nofollow(
    abs_path: &Path,
    display_path: &Path,
    _lstat_meta: &std::fs::Metadata,
) -> Result<std::fs::File, ConfigError> {
    use crate::fs_atomic::{WindowsNoFollowError, open_regular_windows_nofollow};
    open_regular_windows_nofollow(abs_path, MAX_CONFIG_FILE_BYTES).map_err(|err| match err {
        WindowsNoFollowError::ReparsePoint => {
            ConfigError::SymlinkNotAllowed(display_path.to_path_buf())
        }
        WindowsNoFollowError::NotExpectedType => ConfigError::Io {
            path: display_path.to_path_buf(),
            kind: io::ErrorKind::InvalidInput,
        },
        WindowsNoFollowError::TooLarge => ConfigError::TooLarge,
        WindowsNoFollowError::Io(error) => ConfigError::Io {
            path: display_path.to_path_buf(),
            kind: error.kind(),
        },
    })
}

#[cfg(not(any(unix, windows)))]
fn open_config_nofollow(
    abs_path: &Path,
    display_path: &Path,
    _lstat_meta: &std::fs::Metadata,
) -> Result<std::fs::File, ConfigError> {
    let file = std::fs::File::open(abs_path).map_err(|error| ConfigError::Io {
        path: display_path.to_path_buf(),
        kind: error.kind(),
    })?;
    let meta = file.metadata().map_err(|error| ConfigError::Io {
        path: display_path.to_path_buf(),
        kind: error.kind(),
    })?;
    if !meta.file_type().is_file() {
        return Err(ConfigError::Io {
            path: display_path.to_path_buf(),
            kind: io::ErrorKind::InvalidInput,
        });
    }
    if meta.len() > MAX_CONFIG_FILE_BYTES as u64 {
        return Err(ConfigError::TooLarge);
    }
    Ok(file)
}
