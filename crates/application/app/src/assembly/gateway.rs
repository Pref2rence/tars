//! Protocol gateway construction, credential resolution, and assembly errors.

use super::retry::StreamRetryGateway;
use causa::kernel::ModelGateway;
use causa::providers::{
    AnthropicMessagesGateway, MediaKind, MediaResolver, OpenAiChatCompletionsGateway,
    OpenAiResponsesGateway,
};
use causa::runtime::RetryPolicy;
#[cfg(test)]
use causa::runtime::TurnRunner;
use std::sync::Arc;
use tars_context::compact::estimate::{UsageTracker, UsageTrackingGateway};
use tars_kernel::definition::CredentialRef;
use tars_kernel::definition::RenderOptions;
use tars_kernel::definition::SessionDefinition;

/// Sanitized reason a configured credential reference could not be resolved.
///
/// Never includes secret values or raw TOML snippets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialUnavailableReason {
    /// Configured environment variable is missing, non-Unicode, or blank.
    Environment {
        /// Environment variable name referenced by the definition.
        variable: String,
    },
    /// Credentials store is disabled (for example under `--no-config`).
    StoreDisabled {
        /// Credential entry name referenced by the definition.
        name: String,
    },
    /// Credential entry or `credentials.toml` file is missing or blank.
    StoreMissing {
        /// Credential entry name referenced by the definition.
        name: String,
    },
    /// Credentials store file has insecure Unix permissions (`mode & 0o077 != 0`).
    StoreInsecurePermissions {
        /// Path to the credentials file with overly permissive mode.
        path: std::path::PathBuf,
    },
    /// Credentials store file is a symlink, unreadable, or invalid.
    StoreInvalid {
        /// Credential entry name referenced by the definition.
        name: String,
        /// Sanitized failure summary without secret values or raw TOML.
        reason: String,
    },
}

impl std::fmt::Display for CredentialUnavailableReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Environment { .. } => {
                f.write_str("API key environment variable is missing, non-Unicode or blank")
            }
            Self::StoreDisabled { name } => write!(
                f,
                "API key credential '{name}' is unavailable because credentials store is disabled"
            ),
            Self::StoreMissing { name } => write!(
                f,
                "API key credential '{name}' was not found in credentials store"
            ),
            Self::StoreInsecurePermissions { path } => write!(
                f,
                "API key credentials file {:?} has insecure permissions; run: chmod 600 {}",
                path,
                path.display()
            ),
            Self::StoreInvalid { name, reason } => write!(
                f,
                "API key credential '{name}' cannot be loaded from credentials store: {reason}"
            ),
        }
    }
}

/// Typed session assembly failure before any model call is made.
#[derive(Clone, Debug, thiserror::Error)]
pub enum AssemblyError {
    /// Session definition failed validation.
    #[error("invalid session definition: {0}")]
    Definition(#[from] tars_kernel::definition::DefinitionError),
    /// Configured credential reference could not be resolved from environment or store.
    #[error("{0}")]
    CredentialUnavailable(CredentialUnavailableReason),
    /// Workspace root could not be opened or validated.
    #[error("workspace resource unavailable: {0}")]
    Workspace(#[source] Arc<tars_tools::workspace::WorkspaceError>),
    /// Command tool or its platform sandbox is unavailable.
    #[error("command tool unavailable: {0}")]
    CommandUnavailable(String),
    /// Search tool could not be bound.
    #[error("search tool unavailable: {0}")]
    SearchUnavailable(String),
    /// Required MCP server failed to start.
    #[error("{0}")]
    McpStart(#[source] Arc<tars_extensions::mcp::McpStartError>),
}

impl From<tars_extensions::mcp::McpStartError> for AssemblyError {
    fn from(error: tars_extensions::mcp::McpStartError) -> Self {
        Self::McpStart(Arc::new(error))
    }
}

#[cfg(test)]
pub(crate) type TestGatewayResolver =
    dyn Fn(&SessionDefinition) -> Option<Arc<dyn ModelGateway>> + Send + Sync;

pub(crate) struct ProtocolGateways {
    pub(crate) main: Arc<dyn ModelGateway>,
    pub(crate) summary: Arc<dyn ModelGateway>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_protocol_gateways(
    definition: &SessionDefinition,
    credentials_path: Option<&std::path::Path>,
    media_vault: Option<Arc<tars_context::media::MediaVault>>,
    artifact_reader: Option<Arc<dyn tars_context::ports::ArtifactArchiveReader>>,
    usage_hub: &Arc<tars_execution::usage::UsageHub>,
    usage_tracker: &Arc<UsageTracker>,
    preview_reset_hook: &super::StreamRetryHook,
    session_header: Option<(&str, &str)>,
    #[cfg(test)] gateway_override: Option<&Arc<dyn ModelGateway>>,
    #[cfg(test)] test_gateway_resolver: Option<&Arc<TestGatewayResolver>>,
) -> Result<ProtocolGateways, AssemblyError> {
    #[cfg(test)]
    let (main_innermost_gateway, summary_innermost_gateway) =
        if let Some(gateway) = test_gateway_resolver.and_then(|resolver| resolver(definition)) {
            (gateway.clone(), gateway)
        } else if let Some(gateway) = gateway_override {
            (gateway.clone(), gateway.clone())
        } else {
            let resolver: Option<Arc<dyn MediaResolver>> = media_vault.map(|vault| {
                Arc::new(crate::assembly::MediaVaultResolver::with_archive(
                    (*vault).clone(),
                    artifact_reader,
                )) as Arc<dyn MediaResolver>
            });
            (
                definition_gateway(definition, credentials_path, resolver, session_header)?,
                definition_gateway(definition, credentials_path, None, session_header)?,
            )
        };
    #[cfg(not(test))]
    let (main_innermost_gateway, summary_innermost_gateway) = {
        let resolver: Option<Arc<dyn MediaResolver>> = media_vault.map(|vault| {
            Arc::new(crate::assembly::MediaVaultResolver::with_archive(
                (*vault).clone(),
                artifact_reader,
            )) as Arc<dyn MediaResolver>
        });
        (
            definition_gateway(definition, credentials_path, resolver, session_header)?,
            definition_gateway(definition, credentials_path, None, session_header)?,
        )
    };
    let conversation_retry = wrap_retry_and_count(
        main_innermost_gateway,
        tars_execution::usage::UsagePurpose::Conversation,
        usage_hub.clone(),
        definition.max_model_attempts,
        Some(preview_reset_hook.clone()),
    );
    let summary_gateway = wrap_retry_and_count(
        summary_innermost_gateway,
        tars_execution::usage::UsagePurpose::Compaction,
        usage_hub.clone(),
        definition.max_model_attempts,
        None,
    );
    let main_gateway: Arc<dyn ModelGateway> = Arc::new(UsageTrackingGateway::new(
        conversation_retry,
        usage_tracker.clone(),
    ));
    Ok(ProtocolGateways {
        main: main_gateway,
        summary: summary_gateway,
    })
}

/// Count every attempt, then retry around the counter so each retry is
/// counted too. The retry wrapper repeats the same request for transient,
/// rate-limit, and pre-`Done` mid-stream interruptions, never after `Done`.
fn wrap_retry_and_count(
    innermost: Arc<dyn ModelGateway>,
    purpose: tars_execution::usage::UsagePurpose,
    hub: Arc<tars_execution::usage::UsageHub>,
    max_attempts: Option<u32>,
    on_stream_retry: Option<super::StreamRetryHook>,
) -> Arc<dyn ModelGateway> {
    let counted: Arc<dyn ModelGateway> = Arc::new(tars_execution::usage::CountingGateway::new(
        innermost, purpose, hub,
    ));
    match max_attempts.filter(|attempts| *attempts > 1) {
        Some(attempts) => {
            let mut gateway = StreamRetryGateway::new(counted, RetryPolicy::new(attempts));
            if let Some(hook) = on_stream_retry {
                gateway = gateway.with_on_stream_retry(hook);
            }
            Arc::new(gateway)
        }
        None => counted,
    }
}

/// Resolve an API key from either an explicit environment variable or the
/// isolated `0600` `credentials.toml` store without echoing secret values.
pub(crate) fn read_credential(
    credential: &CredentialRef,
    credentials_path: Option<&std::path::Path>,
) -> Result<String, AssemblyError> {
    match credential {
        CredentialRef::Environment(name) => std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                AssemblyError::CredentialUnavailable(CredentialUnavailableReason::Environment {
                    variable: name.clone(),
                })
            }),
        CredentialRef::Store(name) => {
            let Some(path) = credentials_path else {
                return Err(AssemblyError::CredentialUnavailable(
                    CredentialUnavailableReason::StoreDisabled { name: name.clone() },
                ));
            };
            let store = match tars_config::CredentialsStore::load_optional(path) {
                Ok(Some(store)) => store,
                Ok(None) => {
                    return Err(AssemblyError::CredentialUnavailable(
                        CredentialUnavailableReason::StoreMissing { name: name.clone() },
                    ));
                }
                Err(tars_config::CredentialsError::InsecurePermissions { path, .. }) => {
                    return Err(AssemblyError::CredentialUnavailable(
                        CredentialUnavailableReason::StoreInsecurePermissions { path },
                    ));
                }
                Err(err) => {
                    return Err(AssemblyError::CredentialUnavailable(
                        CredentialUnavailableReason::StoreInvalid {
                            name: name.clone(),
                            reason: err.to_string(),
                        },
                    ));
                }
            };
            store.get(name).map(str::to_owned).ok_or_else(|| {
                AssemblyError::CredentialUnavailable(CredentialUnavailableReason::StoreMissing {
                    name: name.clone(),
                })
            })
        }
    }
}

/// Protocol gateway for the definition, using its resolved credential.
fn definition_gateway(
    definition: &SessionDefinition,
    credentials_path: Option<&std::path::Path>,
    media_resolver: Option<Arc<dyn MediaResolver>>,
    session_header: Option<(&str, &str)>,
) -> Result<Arc<dyn ModelGateway>, AssemblyError> {
    let api_key = read_credential(&definition.credential, credentials_path)?;
    Ok(protocol_gateway(
        definition.protocol_render_options()?,
        api_key,
        definition.endpoint.clone(),
        media_resolver,
        session_header,
    ))
}

pub(crate) fn protocol_gateway(
    render_options: RenderOptions,
    api_key: String,
    endpoint: Option<String>,
    media_resolver: Option<Arc<dyn MediaResolver>>,
    session_header: Option<(&str, &str)>,
) -> Arc<dyn ModelGateway> {
    macro_rules! protocol_gateway {
        ($kind:ty, $options:expr) => {{
            let gateway = <$kind>::new(api_key).with_render_options($options);
            let gateway = match endpoint {
                Some(endpoint) => gateway.with_endpoint(endpoint),
                None => gateway,
            };
            let gateway = match session_header {
                Some((name, value)) => gateway.with_header(name, value),
                None => gateway,
            };
            let gateway = match media_resolver {
                Some(resolver) => gateway
                    .with_media_resolver(resolver)
                    .with_max_inline_media_bytes(
                        MediaKind::Image,
                        tars_context::media::GATEWAY_INLINE_IMAGE_LIMIT_BYTES,
                    ),
                None => gateway,
            };
            Arc::new(gateway) as Arc<dyn ModelGateway>
        }};
    }
    match render_options {
        RenderOptions::Chat(options) => protocol_gateway!(OpenAiChatCompletionsGateway, options),
        RenderOptions::Responses(options) => protocol_gateway!(OpenAiResponsesGateway, options),
        RenderOptions::Anthropic(options) => protocol_gateway!(AnthropicMessagesGateway, options),
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn assemble_with_runner(
    definition: &SessionDefinition,
    conversation_id: tars_kernel::ids::ConversationId,
    context: causa::kernel::Context,
    runner: Arc<TurnRunner>,
) -> tars_execution::session::TurnEngine {
    use crate::assembly::SessionDefinitionRuntimeExt;

    let options = definition.run_options();
    tars_execution::session::TurnEngine::new(
        conversation_id,
        context,
        move |_, _| {
            let runner = runner.clone();
            let options = options.clone();
            async move { Ok((runner, options)) }
        },
        definition.session_config(),
    )
}
