//! Runtime extension constructing Causa [`TurnRunOptions`] from a [`SessionDefinition`].

use causa::kernel::ModelRef;
use causa::runtime::{TurnLimits, TurnRunOptions};
use tars_kernel::definition::SessionDefinition;

/// Runtime extension constructing Causa [`TurnRunOptions`] from a [`SessionDefinition`].
pub(crate) trait SessionDefinitionRuntimeExt {
    /// Construct per-work options with the saved model and explicit execution limits.
    fn run_options(&self) -> TurnRunOptions;
}

impl SessionDefinitionRuntimeExt for SessionDefinition {
    fn run_options(&self) -> TurnRunOptions {
        let mut options = TurnRunOptions::new(ModelRef::new(self.model.clone()));
        if self.prompt_cache {
            options = options.with_cache(causa::kernel::CacheDirective::StablePrefix);
        }
        options.limits = TurnLimits::new(
            self.max_model_rounds.unwrap_or(u32::MAX),
            self.max_tool_calls.unwrap_or(u32::MAX),
        );
        options.generation = self.generation_options();
        options
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tars_kernel::definition::{CredentialRef, Provider};

    fn sample_definition() -> SessionDefinition {
        SessionDefinition {
            provider: Provider::OpenAiResponses,
            model: "explicit-model".into(),
            endpoint: Some("https://example.test/v1/responses".into()),
            credential: CredentialRef::Environment("MODEL_API_KEY".into()),
            work_timeout_secs: Some(0),
            retained_work_capacity: 0,
            max_model_rounds: Some(0),
            max_tool_calls: Some(0),
            max_output_tokens: None,
            reasoning_effort: None,
            enabled_reasoning_efforts: None,
            input_modalities: None,
            temperature: None,
            extra_body: Default::default(),
            extra_tools: Default::default(),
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

    #[test]
    fn run_options_maps_limits_cache_and_generation() {
        let mut def = sample_definition();
        assert_eq!(def.run_options().limits.max_model_rounds, 0);
        assert_eq!(def.run_options().limits.max_tool_calls, 0);
        assert_eq!(
            def.run_options().cache,
            causa::kernel::CacheDirective::StablePrefix
        );

        def.max_model_rounds = None;
        def.max_tool_calls = None;
        def.prompt_cache = false;
        let opts = def.run_options();
        assert_eq!(opts.limits.max_model_rounds, u32::MAX);
        assert_eq!(opts.limits.max_tool_calls, u32::MAX);
        assert_eq!(opts.cache, causa::kernel::CacheDirective::None);
    }
}
