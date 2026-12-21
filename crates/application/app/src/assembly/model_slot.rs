//! Thread-safe mutable model slot swapped atomically on `/model` switches.

#[cfg(test)]
use super::gateway::TestGatewayResolver;
use super::gateway::{AssemblyError, ProtocolGateways, build_protocol_gateways};
use causa::kernel::ModelGateway;
use std::sync::Arc;
use tars_context::compact::estimate::UsageTracker;
use tars_kernel::definition::{SessionDefinition, SessionModelOverride};

#[derive(Clone)]
pub(crate) struct RuntimeModelSnapshot {
    pub(crate) effective_definition: SessionDefinition,
    pub(crate) main_gateway: Arc<dyn ModelGateway>,
    pub(crate) transient_trim_window: Option<u64>,
    pub(crate) max_tokens: Option<u32>,
}

struct RuntimeModelState {
    model_override: Option<SessionModelOverride>,
    effective_definition: SessionDefinition,
    main_gateway: Arc<dyn ModelGateway>,
    #[allow(dead_code)]
    summary_gateway: Arc<dyn ModelGateway>,
    transient_trim_window: Option<u64>,
    max_tokens: Option<u32>,
}

/// Shared mutable model slot updated atomically by [`crate::application::ManagedSession::switch_model`].
pub(crate) struct RuntimeModelSlot {
    credentials_path: Option<std::path::PathBuf>,
    usage_hub: Arc<tars_execution::usage::UsageHub>,
    usage_tracker: Arc<UsageTracker>,
    media_vault: Option<Arc<tars_context::media::MediaVault>>,
    artifact_reader: Option<Arc<dyn tars_context::ports::ArtifactArchiveReader>>,
    preview_reset_hook: super::StreamRetryHook,
    session_header: Option<(String, String)>,
    has_compaction: bool,
    #[cfg(test)]
    gateway_override: Option<Arc<dyn ModelGateway>>,
    #[cfg(test)]
    test_gateway_resolver: Option<Arc<TestGatewayResolver>>,
    state: std::sync::RwLock<RuntimeModelState>,
}

impl tars_kernel::ports::EffectiveModelReader for RuntimeModelSlot {
    fn effective_definition(&self) -> SessionDefinition {
        self.effective_definition()
    }

    fn model_override(&self) -> Option<SessionModelOverride> {
        self.model_override()
    }
}

impl RuntimeModelSlot {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        credentials_path: Option<std::path::PathBuf>,
        usage_hub: Arc<tars_execution::usage::UsageHub>,
        usage_tracker: Arc<UsageTracker>,
        media_vault: Option<Arc<tars_context::media::MediaVault>>,
        artifact_reader: Option<Arc<dyn tars_context::ports::ArtifactArchiveReader>>,
        preview_reset_hook: super::StreamRetryHook,
        session_header: Option<(String, String)>,
        has_compaction: bool,
        model_override: Option<SessionModelOverride>,
        effective_definition: SessionDefinition,
        gateways: ProtocolGateways,
        #[cfg(test)] gateway_override: Option<Arc<dyn ModelGateway>>,
        #[cfg(test)] test_gateway_resolver: Option<Arc<TestGatewayResolver>>,
    ) -> Self {
        let transient_trim_window = (!has_compaction)
            .then_some(effective_definition.context_window)
            .flatten();
        let max_tokens = effective_definition.max_output_tokens;
        Self {
            credentials_path,
            usage_hub,
            usage_tracker,
            media_vault,
            artifact_reader,
            preview_reset_hook,
            session_header,
            has_compaction,
            #[cfg(test)]
            gateway_override,
            #[cfg(test)]
            test_gateway_resolver,
            state: std::sync::RwLock::new(RuntimeModelState {
                model_override,
                effective_definition,
                main_gateway: gateways.main,
                summary_gateway: gateways.summary,
                transient_trim_window,
                max_tokens,
            }),
        }
    }

    pub(crate) fn snapshot(&self) -> RuntimeModelSnapshot {
        let guard = self.state.read().expect("runtime model slot lock");
        RuntimeModelSnapshot {
            effective_definition: guard.effective_definition.clone(),
            main_gateway: guard.main_gateway.clone(),
            transient_trim_window: guard.transient_trim_window,
            max_tokens: guard.max_tokens,
        }
    }

    pub(crate) fn effective_definition(&self) -> SessionDefinition {
        self.state
            .read()
            .expect("runtime model slot lock")
            .effective_definition
            .clone()
    }

    pub(crate) fn model_override(&self) -> Option<SessionModelOverride> {
        self.state
            .read()
            .expect("runtime model slot lock")
            .model_override
            .clone()
    }

    pub(crate) fn credentials_path(&self) -> Option<std::path::PathBuf> {
        self.credentials_path.clone()
    }

    pub(crate) fn build_gateways(
        &self,
        effective_def: &SessionDefinition,
        credentials_path: Option<&std::path::Path>,
    ) -> Result<ProtocolGateways, AssemblyError> {
        build_protocol_gateways(
            effective_def,
            credentials_path,
            self.media_vault.clone(),
            self.artifact_reader.clone(),
            &self.usage_hub,
            &self.usage_tracker,
            &self.preview_reset_hook,
            self.session_header
                .as_ref()
                .map(|(name, value)| (name.as_str(), value.as_str())),
            #[cfg(test)]
            self.gateway_override.as_ref(),
            #[cfg(test)]
            self.test_gateway_resolver.as_ref(),
        )
    }

    pub(crate) fn update(
        &self,
        model_override: Option<SessionModelOverride>,
        effective_definition: SessionDefinition,
        main_gateway: Arc<dyn ModelGateway>,
        summary_gateway: Arc<dyn ModelGateway>,
    ) {
        let transient_trim_window = (!self.has_compaction)
            .then_some(effective_definition.context_window)
            .flatten();
        let max_tokens = effective_definition.max_output_tokens;
        let mut guard = self.state.write().expect("runtime model slot lock");
        guard.model_override = model_override;
        guard.effective_definition = effective_definition;
        guard.main_gateway = main_gateway;
        guard.summary_gateway = summary_gateway;
        guard.transient_trim_window = transient_trim_window;
        guard.max_tokens = max_tokens;
    }
}
