use tars_kernel::definition::Provider;

/// Built-in model provider preset for quick onboarding and `/provider` selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderPreset {
    /// Stable preset identifier and default profile/credential name.
    pub id: &'static str,
    /// Human-readable display label.
    pub label: &'static str,
    /// Wire protocol used by Causa.
    pub provider: Provider,
    /// Custom HTTP(S) endpoint URL, or `None` to use Causa's protocol default.
    pub endpoint: Option<&'static str>,
    /// Suggested default model identifier for this preset.
    pub suggested_model: &'static str,
    /// Optional default `max_output_tokens` limit (always `None` so presets do not prefill).
    pub default_max_output_tokens: Option<u32>,
    /// Whether a remote API key is expected (`false` for local endpoints such as Ollama).
    pub requires_api_key: bool,
    /// Optional official Search API base associated with this preset's credential/origin.
    pub search_api_base: Option<&'static str>,
}

/// Built-in catalog of supported model provider presets.
pub const PROVIDER_PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        id: "openai",
        label: "OpenAI",
        provider: Provider::OpenAiResponses,
        endpoint: None,
        suggested_model: "gpt-5.4",
        default_max_output_tokens: None,
        requires_api_key: true,
        search_api_base: None,
    },
    ProviderPreset {
        id: "anthropic",
        label: "Anthropic",
        provider: Provider::Anthropic,
        endpoint: None,
        suggested_model: "claude-sonnet-4-6",
        default_max_output_tokens: None,
        requires_api_key: true,
        search_api_base: None,
    },
    ProviderPreset {
        id: "openrouter",
        label: "OpenRouter",
        provider: Provider::OpenAiChat,
        endpoint: Some("https://openrouter.ai/api/v1/chat/completions"),
        suggested_model: "anthropic/claude-sonnet-4.6",
        default_max_output_tokens: None,
        requires_api_key: true,
        search_api_base: None,
    },
    ProviderPreset {
        id: "deepseek",
        label: "DeepSeek",
        provider: Provider::OpenAiChat,
        endpoint: Some("https://api.deepseek.com/v1/chat/completions"),
        suggested_model: "deepseek-chat",
        default_max_output_tokens: None,
        requires_api_key: true,
        search_api_base: Some("https://api.deepseek.com/v1/tools"),
    },
    ProviderPreset {
        id: "xai",
        label: "xAI (Grok)",
        provider: Provider::OpenAiChat,
        endpoint: Some("https://api.x.ai/v1/chat/completions"),
        suggested_model: "grok-3",
        default_max_output_tokens: None,
        requires_api_key: true,
        search_api_base: None,
    },
    ProviderPreset {
        id: "gemini",
        label: "Google Gemini",
        provider: Provider::OpenAiChat,
        endpoint: Some("https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"),
        suggested_model: "gemini-2.5-pro",
        default_max_output_tokens: None,
        requires_api_key: true,
        search_api_base: None,
    },
    ProviderPreset {
        id: "ollama",
        label: "Ollama (Local)",
        provider: Provider::OpenAiChat,
        endpoint: Some("http://127.0.0.1:11434/v1/chat/completions"),
        suggested_model: "qwen3:8b",
        default_max_output_tokens: None,
        requires_api_key: false,
        search_api_base: None,
    },
];

/// Look up a built-in [`ProviderPreset`] by its stable `id`.
pub fn find_provider_preset(id: &str) -> Option<&'static ProviderPreset> {
    PROVIDER_PRESETS.iter().find(|preset| preset.id == id)
}
