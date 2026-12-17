//! Named credential-free model profile and per-model limit specifications.

use super::{CredentialRef, Provider, Temperature, canonical_reasoning_efforts};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Optional per-model output limit, context window, and enabled reasoning efforts
/// configured under `[profiles.<name>.model_limits.<model>]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelLimits {
    /// Optional per-call output token cap for this model.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "max_tokens")]
    pub max_output_tokens: Option<u32>,
    /// Optional model context window in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Optional enabled thinking/reasoning effort levels for this model.
    /// `None` means all standard levels (`low`, `medium`, `high`, `xhigh`, `max`) are enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_efforts: Option<Vec<String>>,
    /// Optional default thinking/reasoning effort for this model when not
    /// overridden by CLI flags or an interactive runtime choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<String>,
}

/// Credential-free authorized model profile exposed to agent preset and call resolution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelProfile {
    /// Profile identifier from `[profiles.<name>]`.
    pub name: String,
    /// Wire protocol provider.
    pub provider: Provider,
    /// Provider model identifier.
    pub model: String,
    /// Optional list of selectable model identifiers configured on this profile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// Optional explicit per-model `max_output_tokens`, `context_window`, and `reasoning_efforts` overrides.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_limits: BTreeMap<String, ModelLimits>,
    /// Optional explicit HTTP(S) endpoint URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Credential environment reference (never a plaintext secret).
    pub credential: CredentialRef,
    /// Optional per-call output token cap.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "max_tokens")]
    pub max_output_tokens: Option<u32>,
    /// Optional reasoning effort string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Optional validated sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<Temperature>,
    /// Optional top-level request extra fields.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    /// Optional provider-native non-function tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_tools: Vec<serde_json::Value>,
    /// Optional explicit web-search toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search: Option<bool>,
    /// Optional model context window in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Optional total attempts on transient/rate-limit failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_model_attempts: Option<u32>,
    /// Optional protocol render options.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub render_options: serde_json::Map<String, serde_json::Value>,
}

impl ModelProfile {
    /// Returns all selectable model identifiers for this profile, starting with
    /// [`Self::model`] followed by any additional non-blank entries in
    /// [`Self::models`] in their configured order without duplicates.
    pub fn available_models(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(1 + self.models.len());
        let mut seen = HashSet::with_capacity(1 + self.models.len());
        let primary = self.model.trim();
        if !primary.is_empty() && seen.insert(primary.to_owned()) {
            out.push(primary.to_owned());
        }
        for entry in &self.models {
            let trimmed = entry.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                out.push(trimmed.to_owned());
            }
        }
        out
    }

    /// Returns any explicit per-model limits configured for `model`.
    pub fn limits_for(&self, model: &str) -> Option<&ModelLimits> {
        self.model_limits.get(model.trim())
    }

    /// Resolves the effective output token cap for `model` (per-model first, then profile default).
    pub fn effective_max_output_tokens(&self, model: &str) -> Option<u32> {
        self.limits_for(model)
            .and_then(|limits| limits.max_output_tokens)
            .or(self.max_output_tokens)
    }

    /// Resolves the effective context window in tokens for `model` (per-model first, then profile default).
    pub fn effective_context_window(&self, model: &str) -> Option<u64> {
        self.limits_for(model)
            .and_then(|limits| limits.context_window)
            .or(self.context_window)
    }

    /// Resolves the enabled thinking/reasoning effort levels for `model`.
    /// Returns all standard efforts (`["low", "medium", "high", "xhigh", "max"]`) when unset.
    pub fn effective_reasoning_efforts(&self, model: &str) -> Vec<String> {
        let configured = self
            .limits_for(model)
            .and_then(|limits| limits.reasoning_efforts.as_deref());
        canonical_reasoning_efforts(configured)
    }

    /// Resolves the configured default reasoning effort for `model`
    /// (per-model `default_reasoning_effort` first, then profile `reasoning_effort`).
    pub fn effective_default_reasoning_effort(&self, model: &str) -> Option<String> {
        self.limits_for(model)
            .and_then(|limits| limits.default_reasoning_effort.clone())
            .or_else(|| self.reasoning_effort.clone())
    }
}
