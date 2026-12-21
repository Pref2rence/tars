//! Frozen prelude and skill-discovery settings persisted inside [`super::SessionDefinition`].

use super::DefinitionError;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

fn default_true() -> bool {
    true
}

/// How an entry agent's static custom prompt combines with `BASE_HOST_CONTRACT`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemPromptMode {
    /// Keep `BASE_HOST_CONTRACT` and append `static_custom` after it (default).
    #[default]
    Append,
    /// Replace `BASE_HOST_CONTRACT` with `static_custom` for the entry agent only.
    ReplaceAll,
}

impl SystemPromptMode {
    /// Returns `true` when this mode is the default [`Self::Append`].
    pub const fn is_append(&self) -> bool {
        matches!(self, Self::Append)
    }

    /// Stable lowercase string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Append => "append",
            Self::ReplaceAll => "replace_all",
        }
    }
}

/// Static custom prompt appended to the `Role::System` prelude region after `base`.
///
/// Frozen at session creation and never re-read or mutated across the session lifetime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StaticCustomSlot(pub String);

impl StaticCustomSlot {
    /// Creates a static custom slot from text.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// Returns the inner text slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns `true` when the text is empty or whitespace-only.
    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl From<String> for StaticCustomSlot {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for StaticCustomSlot {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Dynamic custom context slot injected at the end of the `Role::User` dynamic region.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum DynamicCustomSlot {
    /// Fixed inline text frozen at session creation.
    Inline(String),
    /// Canonicalized file path watched on each turn and reopen.
    File(PathBuf),
}

/// Frozen prelude and skill-discovery settings persisted inside [`super::SessionDefinition`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreludeDefinition {
    /// Optional static custom text appended after `tars:prelude:base` (or replacing it when
    /// `system_prompt_mode` is [`SystemPromptMode::ReplaceAll`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_custom: Option<StaticCustomSlot>,
    /// How `static_custom` combines with `BASE_HOST_CONTRACT` for the entry agent.
    #[serde(default, skip_serializing_if = "SystemPromptMode::is_append")]
    pub system_prompt_mode: SystemPromptMode,
    /// Optional dynamic custom context (inline text or frozen file path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_custom: Option<DynamicCustomSlot>,
    /// Frozen configuration directory used to discover `<config_dir>/AGENTS.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<PathBuf>,
    /// Ordered, canonicalized skill directories (later entries override earlier ones).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_dirs: Vec<PathBuf>,
    /// Whether `<workspace_root>/.tars/skills` is included with highest precedence.
    #[serde(default = "default_true")]
    pub include_workspace_skills: bool,
    /// Whether skills discovery, `<available_skills>`, and `load_skill` are enabled.
    #[serde(default = "default_true")]
    pub skills_enabled: bool,
    /// Skill names excluded from model discovery and loading in this session.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub disabled_skills: std::collections::BTreeSet<String>,
    /// Read the retired preference from older saved sessions without writing it back.
    #[serde(default, rename = "skill_suggestions_off", skip_serializing)]
    pub legacy_skill_suggestions_off: bool,
    /// Ordered, canonicalized agent preset directories (later entries override earlier ones).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_dirs: Vec<PathBuf>,
    /// Whether trusted `<workspace_root>/.tars/agents` is included with highest precedence.
    #[serde(default = "default_true")]
    pub include_workspace_agents: bool,
    /// Whether agent discovery, `<available_agents>`, and the 4 collaboration tools are enabled.
    #[serde(default = "default_true")]
    pub agents_enabled: bool,
}

impl Default for PreludeDefinition {
    fn default() -> Self {
        Self {
            static_custom: None,
            system_prompt_mode: SystemPromptMode::Append,
            dynamic_custom: None,
            config_dir: None,
            skill_dirs: Vec::new(),
            include_workspace_skills: true,
            skills_enabled: true,
            disabled_skills: Default::default(),
            legacy_skill_suggestions_off: false,
            agent_dirs: Vec::new(),
            include_workspace_agents: true,
            agents_enabled: true,
        }
    }
}

impl PreludeDefinition {
    /// Validates that every persisted path is non-empty and absolute.
    pub fn validate(&self) -> Result<(), DefinitionError> {
        if let Some(DynamicCustomSlot::File(path)) = &self.dynamic_custom
            && (path.as_os_str().is_empty() || !path.is_absolute())
        {
            return Err(DefinitionError::InvalidPreludeConfig);
        }
        if let Some(dir) = &self.config_dir
            && (dir.as_os_str().is_empty() || !dir.is_absolute())
        {
            return Err(DefinitionError::InvalidPreludeConfig);
        }
        for dir in &self.skill_dirs {
            if dir.as_os_str().is_empty() || !dir.is_absolute() {
                return Err(DefinitionError::InvalidPreludeConfig);
            }
        }
        for dir in &self.agent_dirs {
            if dir.as_os_str().is_empty() || !dir.is_absolute() {
                return Err(DefinitionError::InvalidPreludeConfig);
            }
        }
        Ok(())
    }
}
