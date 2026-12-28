use super::{CredentialStoreCache, MODEL_CONFIG_SLOT_COUNT, ModelLimitsDraft, ProviderWizardState};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use tars_config::{Config, CredentialsStore, ModelLimits, derive_models_url};
use tars_kernel::definition::{CredentialRef, Provider, valid_credential_name};

pub(crate) fn clear_secret(secret: &mut String) {
    let cap = secret.capacity();
    secret.clear();
    if cap > 0 {
        secret.extend(std::iter::repeat_n('\0', cap));
        secret.clear();
        secret.shrink_to_fit();
    }
}

/// Wrapper ensuring a moved secret string is wiped on drop even on error or panic.
pub(crate) struct SecretBox(pub(crate) String);

impl std::fmt::Debug for SecretBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretBox([REDACTED])")
    }
}

impl Drop for SecretBox {
    fn drop(&mut self) {
        clear_secret(&mut self.0);
    }
}

pub(super) enum FetchSecretSource {
    Inline(SecretBox),
    Store {
        credentials_path: PathBuf,
        credential_name: String,
    },
    Env(String),
    None,
}

pub(super) struct ValidatedConnection {
    pub(super) config_path: PathBuf,
    pub(super) credentials_path: PathBuf,
    pub(super) profile_name: String,
    pub(super) provider: Provider,
    pub(super) endpoint: Option<String>,
    pub(super) trimmed_key: String,
    pub(super) has_store_cred: bool,
    pub(super) store_cred_name: String,
    pub(super) env_var_name: Option<String>,
}

/// Result delivered by [`JobKind::SaveProvider`] to [`App::complete`].
pub(crate) struct ProviderSavedState {
    pub(crate) config_path: PathBuf,
    pub(crate) credentials_path: PathBuf,
    pub(crate) profile_name: String,
    pub(crate) config: Config,
    pub(crate) credential_cache: CredentialStoreCache,
}

pub(crate) fn load_credential_cache(path: &Path) -> CredentialStoreCache {
    match CredentialsStore::load_optional(path) {
        Ok(Some(store)) => CredentialStoreCache::Loaded(store.list_names()),
        Ok(None) => CredentialStoreCache::Loaded(Vec::new()),
        Err(_) => CredentialStoreCache::Error,
    }
}

pub(super) fn validate_step_2_fields(
    wizard: &mut ProviderWizardState,
    config: &Config,
    existing_names: &CredentialStoreCache,
    target_config_path: Option<PathBuf>,
) -> Option<ValidatedConnection> {
    let Some(config_path) = target_config_path else {
        wizard.error = "Cannot resolve config.toml path; pass --config FILE".into();
        return None;
    };
    let Some(credentials_path) = tars_config::credentials_path_for_config(Some(&config_path))
    else {
        wizard.error = "Cannot resolve credentials.toml path".into();
        return None;
    };

    let profile_name = wizard.profile_name.trim().to_owned();
    if !valid_credential_name(&profile_name) {
        wizard.error =
            "Profile name must be 1–64 ASCII letters/digits/'_'/'-' starting with letter/digit"
                .into();
        return None;
    }

    let endpoint_trimmed = wizard.endpoint.trim();
    let endpoint = if endpoint_trimmed.is_empty() {
        None
    } else {
        if endpoint_trimmed.chars().any(char::is_whitespace)
            || endpoint_trimmed.chars().any(char::is_control)
            || (!endpoint_trimmed.starts_with("http://")
                && !endpoint_trimmed.starts_with("https://"))
            || derive_models_url(wizard.provider, Some(endpoint_trimmed)).is_err()
        {
            wizard.error = "Endpoint must be a valid http:// or https:// URL".into();
            return None;
        }
        Some(endpoint_trimmed.to_owned())
    };

    let trimmed_key = wizard.api_key.trim().to_owned();
    if trimmed_key.chars().any(char::is_control) {
        wizard.error = "API key must not contain control characters".into();
        return None;
    }

    let existing_cred = wizard.effective_existing_credential(config);
    let check_store = |name: &str| {
        if matches!(existing_names, CredentialStoreCache::Unknown) {
            load_credential_cache(&credentials_path).contains(name)
        } else {
            existing_names.contains(name)
        }
    };
    let (has_store_cred, store_cred_name, env_var_name) = match &existing_cred {
        Some(CredentialRef::Store(name)) => (check_store(name), name.clone(), None),
        Some(CredentialRef::Environment(var)) => (false, profile_name.clone(), Some(var.clone())),
        None => (check_store(&profile_name), profile_name.clone(), None),
    };

    let needs_key = wizard.is_custom || wizard.editing_existing || wizard.preset_requires_api_key;
    if trimmed_key.is_empty() && needs_key && !has_store_cred && env_var_name.is_none() {
        wizard.error = "API key is required".into();
        return None;
    }

    Some(ValidatedConnection {
        config_path,
        credentials_path,
        profile_name,
        provider: wizard.provider,
        endpoint,
        trimmed_key,
        has_store_cred,
        store_cred_name,
        env_var_name,
    })
}

pub(super) fn normalize_models_list(raw_models: &[String]) -> Result<Vec<String>, String> {
    let mut normalized = Vec::with_capacity(raw_models.len());
    let mut seen = HashSet::with_capacity(raw_models.len());
    for raw in raw_models {
        let trimmed = raw.trim().to_owned();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            return Err("Model identifier must not be blank".into());
        }
        if seen.insert(trimmed.clone()) {
            normalized.push(trimmed);
        }
    }
    if normalized.is_empty() {
        return Err("Select or enter at least one model".into());
    }
    Ok(normalized)
}

fn parse_optional_positive_u32(raw: &str) -> Result<Option<u32>, ()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        trimmed
            .parse::<u32>()
            .ok()
            .filter(|v| *v > 0)
            .map(Some)
            .ok_or(())
    }
}

fn parse_optional_positive_u64(raw: &str) -> Result<Option<u64>, ()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        trimmed
            .parse::<u64>()
            .ok()
            .filter(|v| *v > 0)
            .map(Some)
            .ok_or(())
    }
}

pub(super) fn validate_model_limit_drafts(
    wizard: &ProviderWizardState,
    models: &[String],
) -> Result<BTreeMap<String, ModelLimits>, (usize, String)> {
    let mut result = BTreeMap::new();
    for (idx, model_id) in models.iter().enumerate() {
        let draft = wizard.model_limit_drafts.get(model_id);
        let max_raw = draft.map_or("", |d| d.max_output_tokens.as_str());
        let ctx_raw = draft.map_or("", |d| d.context_window.as_str());
        let escaped = crate::transcript::display_single_line(model_id);

        let max_output_tokens = parse_optional_positive_u32(max_raw).map_err(|()| {
            (
                idx * MODEL_CONFIG_SLOT_COUNT,
                format!("Invalid max_output_tokens for '{escaped}': must be a positive integer"),
            )
        })?;
        if wizard.provider == Provider::Anthropic && max_output_tokens.is_none() {
            return Err((
                idx * MODEL_CONFIG_SLOT_COUNT,
                format!("Anthropic requires max_output_tokens for '{escaped}' (e.g. 8192)"),
            ));
        }

        let context_window = parse_optional_positive_u64(ctx_raw).map_err(|()| {
            (
                idx * MODEL_CONFIG_SLOT_COUNT + 1,
                format!("Invalid context_window for '{escaped}': must be a positive integer"),
            )
        })?;

        let reasoning_efforts = draft.and_then(ModelLimitsDraft::to_reasoning_efforts_option);
        let default_reasoning_effort = draft.and_then(|d| d.default_reasoning_effort.clone());
        let input_modalities = draft.and_then(|d| d.input_modalities.clone());

        if max_output_tokens.is_some()
            || context_window.is_some()
            || reasoning_efforts.is_some()
            || default_reasoning_effort.is_some()
            || input_modalities.is_some()
        {
            result.insert(
                model_id.clone(),
                ModelLimits {
                    max_output_tokens,
                    context_window,
                    reasoning_efforts,
                    default_reasoning_effort,
                    input_modalities,
                },
            );
        }
    }
    Ok(result)
}
