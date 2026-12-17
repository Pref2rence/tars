//! Client-side web search backend configuration and endpoint normalization.

use super::{
    CredentialRef, DefinitionError, valid_credential_name, valid_environment_name,
    valid_http_endpoint,
};
use serde::{Deserialize, Serialize};

/// Official DeepSeek Search API endpoint (`POST /v1/tools/search`).
pub const DEEPSEEK_SEARCH_API_ENDPOINT: &str = "https://api.deepseek.com/v1/tools/search";
/// Default result count requested per DeepSeek search query.
pub const DEFAULT_WEB_SEARCH_MAX_RESULTS: usize = 10;
/// Maximum result count supported per DeepSeek search query.
pub const MAX_WEB_SEARCH_RESULTS: usize = 50;
/// Default timeout in seconds for a single client `web_search` query.
pub const DEFAULT_WEB_SEARCH_TIMEOUT_SECS: u64 = 30;
/// Maximum allowed timeout in seconds for a client `web_search` call.
pub const MAX_WEB_SEARCH_TIMEOUT_SECS: u64 = 120;
/// Default character cap applied to returned source summaries.
pub const DEFAULT_WEB_SEARCH_SUMMARY_CHARS: usize = 800;
/// Minimum allowed summary cap in characters.
pub const MIN_WEB_SEARCH_SUMMARY_CHARS: usize = 100;
/// Maximum allowed summary cap in characters.
pub const MAX_WEB_SEARCH_SUMMARY_CHARS: usize = 4_000;

/// Supported client-side web search providers configured under `[web_search]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebSearchProviderKind {
    /// DeepSeek Search API (`POST /v1/tools/search`).
    #[default]
    Deepseek,
}

impl WebSearchProviderKind {
    /// Canonical TOML/config identifier for all supported search backends.
    pub const ALL: [Self; 1] = [Self::Deepseek];

    /// Canonical identifier written under `[web_search].provider`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deepseek => "deepseek",
        }
    }

    /// Human-friendly label shown in interactive selectors.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Deepseek => "DeepSeek Search API",
        }
    }
}

impl std::fmt::Display for WebSearchProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validated startup configuration for the client-side `web_search` tool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSearchConfig {
    /// Explicit host-level switch (`Some(false)` disables client `web_search`; `None` auto-enables when ready).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Selected search backend implementation.
    #[serde(default)]
    pub provider: WebSearchProviderKind,
    /// Optional API base or full search endpoint URL (for DeepSeek, `/search` is appended unless already present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Optional explicit credential reference; when omitted, DeepSeek official presets reuse their profile key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialRef>,
    /// Maximum results requested per query (`1..=50`, default `10`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_results: Option<usize>,
    /// Per-query HTTP timeout in seconds (`1..=120`, default `30`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Maximum characters retained from each returned summary (`100..=4000`, default `800`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_max_chars: Option<usize>,
}

impl WebSearchConfig {
    /// Effective result count cap per query.
    pub fn effective_max_results(&self) -> usize {
        self.max_results.unwrap_or(DEFAULT_WEB_SEARCH_MAX_RESULTS)
    }

    /// Effective timeout per query in seconds.
    pub fn effective_timeout_secs(&self) -> u64 {
        self.timeout_secs.unwrap_or(DEFAULT_WEB_SEARCH_TIMEOUT_SECS)
    }

    /// Effective summary character cap.
    pub fn effective_summary_max_chars(&self) -> usize {
        self.summary_max_chars
            .unwrap_or(DEFAULT_WEB_SEARCH_SUMMARY_CHARS)
    }

    /// Effective normalized DeepSeek search endpoint URL.
    pub fn effective_deepseek_endpoint(&self) -> String {
        match self.endpoint.as_deref() {
            Some(url) => normalize_deepseek_search_endpoint(url),
            None => DEEPSEEK_SEARCH_API_ENDPOINT.to_owned(),
        }
    }

    /// Validate all bounds, endpoint URL syntax, and credential reference names.
    pub fn validate(&self) -> Result<(), DefinitionError> {
        if let Some(endpoint) = &self.endpoint
            && !valid_http_endpoint(endpoint)
        {
            return Err(DefinitionError::InvalidEndpoint);
        }
        if let Some(credential) = &self.credential {
            let valid = match credential {
                CredentialRef::Environment(name) => valid_environment_name(name),
                CredentialRef::Store(name) => valid_credential_name(name),
            };
            if !valid {
                return Err(DefinitionError::InvalidCredentialReference);
            }
        }
        if self
            .max_results
            .is_some_and(|n| !(1..=MAX_WEB_SEARCH_RESULTS).contains(&n))
        {
            return Err(DefinitionError::InvalidWebSearchSettings);
        }
        if self
            .timeout_secs
            .is_some_and(|secs| !(1..=MAX_WEB_SEARCH_TIMEOUT_SECS).contains(&secs))
        {
            return Err(DefinitionError::InvalidWebSearchSettings);
        }
        if self.summary_max_chars.is_some_and(|chars| {
            !(MIN_WEB_SEARCH_SUMMARY_CHARS..=MAX_WEB_SEARCH_SUMMARY_CHARS).contains(&chars)
        }) {
            return Err(DefinitionError::InvalidWebSearchSettings);
        }
        Ok(())
    }
}

/// Normalize a DeepSeek Search API base URL or full `/search` endpoint URL.
pub fn normalize_deepseek_search_endpoint(base_or_full: &str) -> String {
    let trimmed = base_or_full.trim().trim_end_matches('/');
    if trimmed.ends_with("/search") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/search")
    }
}
