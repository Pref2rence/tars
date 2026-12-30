//! Frozen configuration for on-demand deferred MCP tool search (`tool_search`).

use super::types::DefinitionError;
use serde::{Deserialize, Serialize};

/// Default serialized MCP `ToolDefinition` byte threshold triggering `Auto` deferral (~4k tokens).
pub const DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_BYTES: usize = 16_384;
/// Default MCP tool count threshold triggering `Auto` deferral.
pub const DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_TOOLS: usize = 16;

/// Policy controlling whether eligible MCP tool schemas are deferred behind `tool_search`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolSearchMode {
    /// Defer when scoped MCP tools meet threshold (or per-server `defer = true`).
    #[default]
    Auto,
    /// Defer all eligible MCP tools (except servers with `defer = false`).
    Always,
    /// Disable deferral; bind all MCP tools eagerly and omit `tool_search`.
    Off,
}

impl ToolSearchMode {
    /// Canonical kebab-case identifier used in TOML, JSON, and CLI flags.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Off => "off",
        }
    }
}

impl std::fmt::Display for ToolSearchMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ToolSearchMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "always" => Ok(Self::Always),
            "off" => Ok(Self::Off),
            _ => Err("tool search mode must be auto, always, or off"),
        }
    }
}

const fn default_auto_threshold_bytes() -> usize {
    DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_BYTES
}

const fn default_auto_threshold_tools() -> usize {
    DEFAULT_TOOL_SEARCH_AUTO_THRESHOLD_TOOLS
}

/// Frozen settings governing on-demand MCP tool discovery and schema deferral.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSearchConfig {
    /// Activation policy (`auto` by default, `always`, or `off`).
    #[serde(default)]
    pub mode: ToolSearchMode,
    /// Serialized MCP `ToolDefinition` JSON byte threshold for `Auto` mode (must be > 0).
    #[serde(default = "default_auto_threshold_bytes")]
    pub auto_threshold_bytes: usize,
    /// MCP tool count threshold for `Auto` mode (must be > 0).
    #[serde(default = "default_auto_threshold_tools")]
    pub auto_threshold_tools: usize,
    /// Shared dynamic capacity across all deferred sources.
    #[serde(default = "default_limit")]
    pub max_dynamic_tools: u8,
    /// Fully qualified tools outside the dynamic window.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_tools: Vec<String>,
}

impl Default for ToolSearchConfig {
    fn default() -> Self {
        Self {
            mode: ToolSearchMode::default(),
            auto_threshold_bytes: default_auto_threshold_bytes(),
            auto_threshold_tools: default_auto_threshold_tools(),
            max_dynamic_tools: default_limit(),
            pinned_tools: Vec::new(),
        }
    }
}

impl ToolSearchConfig {
    /// Whether this configuration equals [`Self::default`].
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Reject zero thresholds so `Auto` mode cannot silently degenerate.
    pub fn validate(&self) -> Result<(), DefinitionError> {
        if !(1..=64).contains(&self.max_dynamic_tools)
            || self.pinned_tools.len() > 16
            || self.pinned_tools.iter().enumerate().any(|(i, n)| {
                self.pinned_tools[..i].contains(n)
                    || n.len() > 64
                    || !n
                        .strip_prefix("mcp_")
                        .and_then(|s| s.split_once('_'))
                        .is_some_and(|(id, tool)| {
                            super::valid_server_id(id)
                                && !tool.is_empty()
                                && tool
                                    .bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                        })
            })
            || self.auto_threshold_bytes == 0
            || self.auto_threshold_tools == 0
        {
            return Err(DefinitionError::InvalidToolSearchSettings);
        }
        Ok(())
    }

    /// Evaluate whether `Auto` deferral thresholds are met for an agent's scoped MCP catalog.
    ///
    /// Returns `true` when `total_tools > 0` and any of:
    /// - `total_bytes >= self.auto_threshold_bytes`
    /// - `total_tools >= self.auto_threshold_tools`
    /// - `context_window` is `Some(w)` and estimated schema tokens (`total_bytes.div_ceil(4)`)
    ///   are at least 10% of `w`.
    pub fn meets_auto_threshold(
        &self,
        total_tools: usize,
        total_bytes: usize,
        context_window: Option<u64>,
    ) -> bool {
        if total_tools == 0 {
            return false;
        }
        if total_bytes >= self.auto_threshold_bytes || total_tools >= self.auto_threshold_tools {
            return true;
        }
        if let Some(window) = context_window {
            let estimated_tokens = total_bytes.div_ceil(4) as u128;
            if estimated_tokens.saturating_mul(10) >= u128::from(window) {
                return true;
            }
        }
        false
    }
}

const fn default_limit() -> u8 {
    8
}

/// Partial policy. Empty pin lists clear inherited preferences.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSearchOverrides {
    /// Deferred loading mode.
    pub mode: Option<ToolSearchMode>,
    /// Dynamic slots shared by deferred servers.
    pub max_dynamic_tools: Option<u8>,
    /// Qualified tool names, subject to the agent's MCP scope.
    pub pinned_tools: Option<Vec<String>>,
}
impl ToolSearchOverrides {
    /// Apply only explicitly supplied fields.
    pub fn apply(&self, config: &mut ToolSearchConfig) {
        if let Some(mode) = self.mode {
            config.mode = mode;
        }
        if let Some(limit) = self.max_dynamic_tools {
            config.max_dynamic_tools = limit;
        }
        if let Some(pins) = &self.pinned_tools {
            config.pinned_tools.clone_from(pins);
        }
    }
    /// Validate a layer independently of inherited settings.
    pub fn validate(&self) -> Result<(), DefinitionError> {
        let mut config = ToolSearchConfig::default();
        self.apply(&mut config);
        config.validate()
    }
}
