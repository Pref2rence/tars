//! Dynamic binding of the client-side `web_search` tool with native-search deduplication
//! and automatic DeepSeek official preset credential reuse.

use super::gateway::read_credential;
use causa::kernel::Tool;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tars_execution::session::ToolReporter;
use tars_kernel::definition::{
    CredentialRef, DEEPSEEK_SEARCH_API_ENDPOINT, ModelProfile, SessionDefinition, WebSearchConfig,
    is_deepseek_official_endpoint,
};
#[cfg(test)]
use tars_tools::WebSearchBackend;
use tars_tools::{DeepSeekSearchBackend, WebSearchTool};

/// Bind the built-in client `web_search` tool for a turn unless native server search
/// is already active on `effective_def` or web search is disabled / unconfigured.
pub(crate) fn bind_web_search_tool(
    effective_def: &SessionDefinition,
    web_search_config: Option<&WebSearchConfig>,
    model_profiles: &BTreeMap<String, ModelProfile>,
    credentials_path: Option<&Path>,
    reporter: &ToolReporter,
    #[cfg(test)] backend_override: Option<&Arc<dyn WebSearchBackend>>,
) -> Option<Arc<dyn Tool>> {
    if effective_def.web_search == Some(false) {
        return None;
    }
    // Never duplicate search when the active model definition already carries
    // a provider-native web search tool (OpenAI / Anthropic).
    if effective_def.has_native_web_search() {
        return None;
    }
    if web_search_config.is_some_and(|cfg| cfg.enabled == Some(false)) {
        return None;
    }

    let defaults = WebSearchConfig::default();
    let cfg = web_search_config.unwrap_or(&defaults);
    let max_results = cfg.effective_max_results();
    let summary_max_chars = cfg.effective_summary_max_chars();
    let timeout = Duration::from_secs(cfg.effective_timeout_secs());

    #[cfg(test)]
    if let Some(backend) = backend_override {
        return Some(Arc::new(WebSearchTool::new(
            reporter.clone(),
            backend.clone(),
            max_results,
            summary_max_chars,
        )));
    }

    let api_key = resolve_deepseek_search_api_key(
        effective_def,
        web_search_config,
        model_profiles,
        credentials_path,
    )?;
    let endpoint = web_search_config
        .map(WebSearchConfig::effective_deepseek_endpoint)
        .unwrap_or_else(|| DEEPSEEK_SEARCH_API_ENDPOINT.to_owned());

    let backend = DeepSeekSearchBackend::new(endpoint, api_key, timeout).ok()?;
    Some(Arc::new(WebSearchTool::new(
        reporter.clone(),
        Arc::new(backend),
        max_results,
        summary_max_chars,
    )))
}

fn resolve_deepseek_search_api_key(
    effective_def: &SessionDefinition,
    web_search_config: Option<&WebSearchConfig>,
    model_profiles: &BTreeMap<String, ModelProfile>,
    credentials_path: Option<&Path>,
) -> Option<String> {
    if let Some(explicit_cred) = web_search_config.and_then(|cfg| cfg.credential.as_ref()) {
        return read_credential(explicit_cred, credentials_path).ok();
    }

    if is_deepseek_official_endpoint(effective_def.endpoint.as_deref())
        && let Ok(key) = read_credential(&effective_def.credential, credentials_path)
    {
        return Some(key);
    }

    if let Some(deepseek_profile) = model_profiles
        .get("deepseek")
        .filter(|profile| is_deepseek_official_endpoint(profile.endpoint.as_deref()))
        && let Ok(key) = read_credential(&deepseek_profile.credential, credentials_path)
    {
        return Some(key);
    }

    for profile in model_profiles.values() {
        if is_deepseek_official_endpoint(profile.endpoint.as_deref())
            && let Ok(key) = read_credential(&profile.credential, credentials_path)
        {
            return Some(key);
        }
    }

    if web_search_config.is_some() {
        for fallback in [
            CredentialRef::Store("deepseek".to_owned()),
            CredentialRef::Environment("DEEPSEEK_API_KEY".to_owned()),
        ] {
            if let Ok(key) = read_credential(&fallback, credentials_path) {
                return Some(key);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use causa::kernel::TurnId;
    use tars_execution::session::WorkRef;
    use tars_kernel::definition::Provider;

    fn base_def(
        provider: Provider,
        endpoint: Option<&str>,
        credential: CredentialRef,
    ) -> SessionDefinition {
        SessionDefinition {
            provider,
            model: "m".into(),
            endpoint: endpoint.map(str::to_owned),
            credential,
            work_timeout_secs: None,
            retained_work_capacity: 1,
            max_model_rounds: Some(1),
            max_tool_calls: Some(1),
            max_output_tokens: None,
            reasoning_effort: None,
            enabled_reasoning_efforts: None,
            input_modalities: None,
            temperature: None,
            extra_body: Default::default(),
            extra_tools: Vec::new(),
            web_search: None,
            max_model_attempts: None,
            render_options: Default::default(),
            workspace_root: None,
            tools: vec![],
            tool_limits: Default::default(),
            write_limits: None,
            permission_mode: None,
            command: None,
            mcp_servers: Vec::new(),
            context_window: None,
            auto_compact: true,
            compact_threshold: 70,
            prompt_cache: true,
            prelude: Default::default(),
            code_execution: None,
            tool_search: Default::default(),
        }
    }

    fn write_creds(dir: &std::path::Path, contents: &str) -> std::path::PathBuf {
        let path = dir.join("credentials.toml");
        std::fs::write(&path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        path
    }

    #[test]
    fn skips_client_web_search_when_native_extra_tools_present_or_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let creds = write_creds(
            dir.path(),
            "version = 1\n[credentials.deepseek]\napi_key = \"sk-ds-test\"\n",
        );
        let work = WorkRef {
            conversation_id: "01900000-0000-7000-8000-000000000010".into(),
            turn_id: TurnId::new("01900000-0000-7000-8000-000000000011"),
        };
        let reporter = ToolReporter::new(work, tokio::sync::broadcast::channel(8).0);

        let mut openai = base_def(
            Provider::OpenAiResponses,
            None,
            CredentialRef::Store("deepseek".into()),
        );
        openai.extra_tools = vec![serde_json::json!({ "type": "web_search" })];
        assert!(
            bind_web_search_tool(
                &openai,
                None,
                &BTreeMap::new(),
                Some(&creds),
                &reporter,
                None
            )
            .is_none(),
            "must never duplicate client web_search when native search is active"
        );

        let mut ds = base_def(
            Provider::OpenAiChat,
            Some("https://api.deepseek.com/v1/chat/completions"),
            CredentialRef::Store("deepseek".into()),
        );
        assert!(
            bind_web_search_tool(&ds, None, &BTreeMap::new(), Some(&creds), &reporter, None)
                .is_some(),
            "DeepSeek official preset must auto-bind client web_search"
        );

        ds.web_search = Some(false);
        assert!(
            bind_web_search_tool(&ds, None, &BTreeMap::new(), Some(&creds), &reporter, None)
                .is_none(),
            "explicit web_search = false must disable client web_search"
        );
    }

    #[test]
    fn refuses_proxy_credential_auto_binding_when_not_deepseek_official() {
        let dir = tempfile::tempdir().unwrap();
        let creds = write_creds(
            dir.path(),
            "version = 1\n[credentials.proxy]\napi_key = \"sk-proxy-secret\"\n",
        );
        let work = WorkRef {
            conversation_id: "01900000-0000-7000-8000-000000000010".into(),
            turn_id: TurnId::new("01900000-0000-7000-8000-000000000011"),
        };
        let reporter = ToolReporter::new(work, tokio::sync::broadcast::channel(8).0);

        let proxy_def = base_def(
            Provider::OpenAiChat,
            Some("https://proxy.example.com/v1/chat/completions"),
            CredentialRef::Store("proxy".into()),
        );
        assert!(
            bind_web_search_tool(
                &proxy_def,
                None,
                &BTreeMap::new(),
                Some(&creds),
                &reporter,
                None,
            )
            .is_none(),
            "proxy endpoint credential must never be sent to official api.deepseek.com"
        );
    }
}
