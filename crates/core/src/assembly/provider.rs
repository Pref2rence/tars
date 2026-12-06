use super::preparer::{CompactionPreparer, ReminderPreparer, TransientTrimPreparer};
use crate::compact::estimate::{UsageTracker, UsageTrackingGateway};
use crate::compact::{CompactionRuntime, ProtectedInputs};
use crate::definition::{
    CredentialRef, DefinitionError, RenderOptions, SessionDefinition, SessionDefinitionRuntimeExt,
    SessionModelOverride,
};
use crate::external_tools::ExternalTools;
use crate::mcp::McpStartError;
use crate::session::Session;
use crate::tools::{ToolResources, WorkspaceTools};
use crate::workspace::{Workspace, WorkspaceError};
use causa::kernel::ToolBatchProcessor;
use causa::kernel::{Context, ModelGateway};
use causa::providers::{
    AnthropicMessagesGateway, MediaKind, MediaResolver, OpenAiChatCompletionsGateway,
    OpenAiResponsesGateway,
};
use causa::runtime::{RetryPolicy, ToolExecutor, ToolExecutorOptions, TurnRunner};
use std::sync::Arc;
use tars_kernel::ids::ConversationId;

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
    Definition(#[from] DefinitionError),
    /// Configured credential reference could not be resolved from environment or store.
    #[error("{0}")]
    CredentialUnavailable(CredentialUnavailableReason),
    /// Workspace root could not be opened or validated.
    #[error("workspace resource unavailable: {0}")]
    Workspace(#[source] Arc<WorkspaceError>),
    /// Command tool or its platform sandbox is unavailable.
    #[error("command tool unavailable: {0}")]
    CommandUnavailable(String),
    /// Search tool could not be bound.
    #[error("search tool unavailable: {0}")]
    SearchUnavailable(String),
    /// Required MCP server failed to start.
    #[error("{0}")]
    McpStart(#[source] Arc<McpStartError>),
}

impl From<McpStartError> for AssemblyError {
    fn from(error: McpStartError) -> Self {
        Self::McpStart(Arc::new(error))
    }
}

#[cfg(test)]
pub(crate) type TestGatewayResolver =
    dyn Fn(&SessionDefinition) -> Option<Arc<dyn ModelGateway>> + Send + Sync;

#[derive(Clone)]
pub(crate) struct RuntimeModelSnapshot {
    pub(crate) effective_definition: SessionDefinition,
    pub(crate) main_gateway: Arc<dyn ModelGateway>,
    pub(crate) transient_trim_window: Option<u64>,
    pub(crate) max_tokens: Option<u32>,
}

pub(crate) struct ProtocolGateways {
    pub(crate) main: Arc<dyn ModelGateway>,
    pub(crate) summary: Arc<dyn ModelGateway>,
}

struct RuntimeModelState {
    model_override: Option<SessionModelOverride>,
    effective_definition: SessionDefinition,
    main_gateway: Arc<dyn ModelGateway>,
    summary_gateway: Arc<dyn ModelGateway>,
    transient_trim_window: Option<u64>,
    max_tokens: Option<u32>,
}

/// Shared mutable model slot updated atomically by [`crate::application::ManagedSession::switch_model`].
pub(crate) struct RuntimeModelSlot {
    credentials_path: Option<std::path::PathBuf>,
    usage_hub: Arc<crate::usage::UsageHub>,
    usage_tracker: Arc<UsageTracker>,
    media_vault: Option<Arc<crate::media::MediaVault>>,
    preview_reset_hook: super::StreamRetryHook,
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
            &self.usage_hub,
            &self.usage_tracker,
            &self.preview_reset_hook,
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

/// Host resources an assembly uses, plus the store path a command must not read.
pub(crate) struct SessionResources {
    pub(crate) tools: Arc<ToolResources>,
    /// Sessions directory; the command tool must not read it and history lives
    /// beside the records.
    pub(crate) storage: Option<std::path::PathBuf>,
    /// Isolated `credentials.toml` store path, or `None` when disabled/unconfigured.
    pub(crate) credentials_path: Option<std::path::PathBuf>,
    /// Restored history index of a reopened session.
    pub(crate) history: Vec<crate::compact::HistoryRecordEntry>,
    /// Running automatic-compaction switch read from the record, if present.
    pub(crate) auto_compact: Option<bool>,
    /// Running trigger percentage read from the record, if present.
    pub(crate) compact_threshold: Option<u8>,
    /// Whether this instance is persistent; history needs a persisted record.
    pub(crate) persistent: bool,
    /// Test-only gateway injection so the real assembly path can be exercised
    /// with a scripted model.
    #[cfg(test)]
    pub(crate) gateway_override: Option<Arc<dyn ModelGateway>>,
    /// Test-only definition-aware gateway resolver for cross-model/provider switch tests.
    #[cfg(test)]
    pub(crate) test_gateway_resolver: Option<Arc<TestGatewayResolver>>,
    /// Initial persisted runtime model override restored when reopening a session.
    pub(crate) model_override: Option<SessionModelOverride>,
    /// Process-wide external-tool check used to bind the search runtime.
    pub(crate) external_tools: Option<ExternalTools>,
    /// Initial session-wide usage statistics restored from a saved record.
    pub(crate) initial_usage: Option<crate::usage::SessionUsage>,
    /// Shared session skill registry bound to `load_skill`.
    pub(crate) skill_registry: Option<Arc<std::sync::RwLock<crate::skills::SkillRegistry>>>,
    /// Initial layered command approval rules loaded for this session.
    pub(crate) command_rules: crate::permission::CommandRuleSet,
    /// Optional workspace rules persistence backend for safe `.tars/permissions.toml` appending.
    pub(crate) workspace_rules_backend: Option<crate::permission::WorkspaceRulesBackend>,
    /// Agent identity for per-agent compaction history & artifacts (defaults to `conversation_id`).
    pub(crate) agent_id: Option<String>,
    /// Per-agent causal mailbox drain handle injected into `ContextPreparer`.
    pub(crate) inbox: Option<Arc<crate::events::InboxDrainHandle>>,
    /// Explicit origin metadata attached to `ApprovalRequest`s.
    pub(crate) approval_origin: Option<crate::permission::ApprovalOrigin>,
    /// Session-shared interactive approval hub (`child <= parent`).
    pub(crate) shared_approvals: Option<Arc<crate::permission::ApprovalsHub>>,
    /// Additional tools registered on `ToolExecutor` (e.g. collaboration tools).
    pub(crate) extra_tools: Vec<Arc<dyn causa::kernel::Tool>>,
    /// Session-scoped media vault injected into the main conversation gateway.
    pub(crate) media_vault: Option<Arc<crate::media::MediaVault>>,
    /// Shared per-session set of discovered subdirectory instruction paths.
    pub(crate) discovered_instruction_dirs:
        Option<Arc<std::sync::Mutex<std::collections::BTreeSet<std::path::PathBuf>>>>,
    /// Shared per-session runtime `reasoning_effort` override (`None` = use definition default).
    pub(crate) reasoning_effort_override: Option<Arc<std::sync::RwLock<Option<String>>>>,
    /// Shared per-session background shell registry bound into `WorkspaceTools`.
    pub(crate) background_shells: Option<Arc<crate::tools::BackgroundShellRegistry>>,
    /// Shared per-session supervised background task registry for S5 reminders.
    pub(crate) background_tasks: Option<Arc<crate::events::BackgroundTaskRegistry>>,
    /// Whether the built-in `ask_user` interactive clarification tool is enabled.
    pub(crate) ask_user_enabled: bool,
    /// Test-only command sandbox probe result injected into the real assembly
    /// path. Mirrors `CommandRuntime::bind_with_sandbox`: no production code
    /// can choose a backend or a probe result.
    #[cfg(test)]
    pub(crate) command_sandbox:
        Option<Result<crate::sandbox::Sandbox, crate::sandbox::SandboxUnavailable>>,
    /// Test-only search sandbox probe injection, same seam as the command one.
    #[cfg(test)]
    pub(crate) search_sandbox:
        Option<Result<crate::sandbox::Sandbox, crate::sandbox::SandboxUnavailable>>,
}

impl SessionResources {
    pub(crate) fn new(tools: Arc<ToolResources>) -> Self {
        Self {
            tools,
            storage: None,
            credentials_path: None,
            history: Vec::new(),
            auto_compact: None,
            compact_threshold: None,
            persistent: false,
            external_tools: None,
            initial_usage: None,
            skill_registry: None,
            command_rules: crate::permission::CommandRuleSet::new(),
            workspace_rules_backend: None,
            agent_id: None,
            inbox: None,
            approval_origin: None,
            shared_approvals: None,
            extra_tools: Vec::new(),
            media_vault: None,
            discovered_instruction_dirs: None,
            reasoning_effort_override: None,
            background_shells: None,
            background_tasks: None,
            ask_user_enabled: false,
            #[cfg(test)]
            gateway_override: None,
            #[cfg(test)]
            test_gateway_resolver: None,
            model_override: None,
            #[cfg(test)]
            command_sandbox: None,
            #[cfg(test)]
            search_sandbox: None,
        }
    }

    /// Bind the search runtime with the process-wide external-tool check.
    pub(crate) fn with_external_tools(mut self, tools: ExternalTools) -> Self {
        self.external_tools = Some(tools);
        self
    }

    /// Restore the reopened session's cumulative usage statistics.
    pub(crate) fn with_usage(mut self, usage: Option<crate::usage::SessionUsage>) -> Self {
        self.initial_usage = usage;
        self
    }

    /// Attach the session-shared skill registry for `load_skill`.
    pub(crate) fn with_skills(
        mut self,
        skill_registry: Arc<std::sync::RwLock<crate::skills::SkillRegistry>>,
    ) -> Self {
        self.skill_registry = Some(skill_registry);
        self
    }

    /// Attach the initial command approval rule set loaded when opening the session.
    pub(crate) fn with_command_rules(
        mut self,
        command_rules: crate::permission::CommandRuleSet,
    ) -> Self {
        self.command_rules = command_rules;
        self
    }

    /// Attach the workspace rules persistence backend when a workspace and Store are active.
    pub(crate) fn with_workspace_rules_backend(
        mut self,
        backend: Option<crate::permission::WorkspaceRulesBackend>,
    ) -> Self {
        self.workspace_rules_backend = backend;
        self
    }

    /// Override the agent identity used for per-agent history and artifacts.
    pub(crate) fn with_agent_id(mut self, agent_id: String) -> Self {
        self.agent_id = Some(agent_id);
        self
    }

    /// Attach the per-agent causal inbox drain handle for `ContextPreparer`.
    pub(crate) fn with_inbox(mut self, inbox: Arc<crate::events::InboxDrainHandle>) -> Self {
        self.inbox = Some(inbox);
        self
    }

    /// Attach explicit approval origin metadata for `ToolPolicyProcessor`.
    pub(crate) fn with_approval_origin(
        mut self,
        origin: crate::permission::ApprovalOrigin,
    ) -> Self {
        self.approval_origin = Some(origin);
        self
    }

    /// Share the session's single `ApprovalsHub` across agents.
    pub(crate) fn with_shared_approvals(
        mut self,
        approvals: Arc<crate::permission::ApprovalsHub>,
    ) -> Self {
        self.shared_approvals = Some(approvals);
        self
    }

    /// Append extra tools (such as multi-agent collaboration tools) to the assembled `ToolExecutor`.
    #[allow(dead_code)]
    pub(crate) fn with_extra_tools(mut self, tools: Vec<Arc<dyn causa::kernel::Tool>>) -> Self {
        self.extra_tools = tools;
        self
    }

    /// Attach the session's [`crate::media::MediaVault`] for the main conversation gateway.
    pub(crate) fn with_media_vault(mut self, media_vault: Arc<crate::media::MediaVault>) -> Self {
        self.media_vault = Some(media_vault);
        self
    }

    /// Attach the shared discovered subdirectory instructions set for `SubdirInstructionsProcessor`.
    pub(crate) fn with_discovered_instruction_dirs(
        mut self,
        dirs: Arc<std::sync::Mutex<std::collections::BTreeSet<std::path::PathBuf>>>,
    ) -> Self {
        self.discovered_instruction_dirs = Some(dirs);
        self
    }

    /// Attach the shared runtime `reasoning_effort` override slot for per-work assembly.
    pub(crate) fn with_reasoning_effort_override(
        mut self,
        slot: Arc<std::sync::RwLock<Option<String>>>,
    ) -> Self {
        self.reasoning_effort_override = Some(slot);
        self
    }

    /// Attach the shared session background shell registry.
    pub(crate) fn with_background_shells(
        mut self,
        registry: Arc<crate::tools::BackgroundShellRegistry>,
    ) -> Self {
        self.background_shells = Some(registry);
        self
    }

    /// Attach the shared session supervised background task registry.
    pub(crate) fn with_background_tasks(
        mut self,
        registry: Arc<crate::events::BackgroundTaskRegistry>,
    ) -> Self {
        self.background_tasks = Some(registry);
        self
    }

    /// Enable or disable the built-in `ask_user` interactive clarification tool.
    pub(crate) fn with_ask_user_enabled(mut self, enabled: bool) -> Self {
        self.ask_user_enabled = enabled;
        self
    }

    pub(crate) fn with_storage(mut self, storage: Option<std::path::PathBuf>) -> Self {
        self.storage = storage;
        self
    }

    /// Attach the isolated `credentials.toml` path used to resolve `CredentialRef::Store`.
    pub(crate) fn with_credentials_path(
        mut self,
        credentials_path: Option<std::path::PathBuf>,
    ) -> Self {
        self.credentials_path = credentials_path;
        self
    }

    /// Restore the reopened session's history index and running values.
    pub(crate) fn with_compaction(
        mut self,
        history: Vec<crate::compact::HistoryRecordEntry>,
        auto_compact: Option<bool>,
        compact_threshold: Option<u8>,
    ) -> Self {
        self.history = history;
        self.auto_compact = auto_compact;
        self.compact_threshold = compact_threshold;
        self
    }

    /// Mark the instance as persistent so compaction may keep history.
    pub(crate) fn persistent(mut self, persistent: bool) -> Self {
        self.persistent = persistent;
        self
    }

    /// Attach an initial persisted runtime model override for assembly.
    pub(crate) fn with_model_override(
        mut self,
        model_override: Option<SessionModelOverride>,
    ) -> Self {
        self.model_override = model_override;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_test_gateway(mut self, gateway: Arc<dyn ModelGateway>) -> Self {
        self.gateway_override = Some(gateway);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_test_gateway_resolver(mut self, resolver: Arc<TestGatewayResolver>) -> Self {
        self.test_gateway_resolver = Some(resolver);
        self
    }

    /// Bind the command runtime with an injected probe result instead of
    /// probing the platform backend. Test-only: no production path can choose
    /// a backend or a probe outcome.
    #[cfg(test)]
    pub(crate) fn with_test_command_sandbox(
        mut self,
        sandbox: Result<crate::sandbox::Sandbox, crate::sandbox::SandboxUnavailable>,
    ) -> Self {
        self.command_sandbox = Some(sandbox);
        self
    }

    /// Bind the search runtime with an injected probe result instead of
    /// probing the platform backend.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn with_test_search_sandbox(
        mut self,
        sandbox: Result<crate::sandbox::Sandbox, crate::sandbox::SandboxUnavailable>,
    ) -> Self {
        self.search_sandbox = Some(sandbox);
        self
    }
}

/// Assembled session owner paired with its application-level permission hub.
pub(crate) struct AssembledSession {
    pub(crate) session: Session,
    pub(crate) permissions: Arc<crate::permission::PermissionHub>,
}

pub(crate) fn assemble(
    definition: &SessionDefinition,
    conversation_id: ConversationId,
    context: Context,
    resources: SessionResources,
    current_mode: crate::policy::PermissionMode,
    mcp: Option<Arc<crate::mcp::McpRuntime>>,
    allow_unavailable_command: bool,
) -> Result<AssembledSession, AssemblyError> {
    let SessionResources {
        tools,
        storage,
        credentials_path,
        history,
        auto_compact,
        compact_threshold,
        persistent,
        external_tools,
        initial_usage,
        skill_registry,
        command_rules,
        workspace_rules_backend,
        agent_id,
        inbox,
        approval_origin,
        shared_approvals,
        extra_tools,
        media_vault,
        discovered_instruction_dirs,
        reasoning_effort_override,
        background_shells,
        background_tasks,
        ask_user_enabled,
        model_override,
        #[cfg(test)]
        gateway_override,
        #[cfg(test)]
        test_gateway_resolver,
        #[cfg(test)]
        command_sandbox,
        #[cfg(test)]
        search_sandbox,
    } = resources;
    let storage_for_history = storage.clone();
    definition.validate()?;
    if let Some(override_cfg) = &model_override {
        override_cfg.validate()?;
    }
    let normalized_override = model_override.and_then(|cfg| cfg.normalized_against(definition));
    let effective_definition = definition.with_model_override(normalized_override.as_ref());
    let effective_agent_id = agent_id.unwrap_or_else(|| conversation_id.as_str().to_owned());
    let background_shells_for_reminder = background_shells.clone();
    let command_settings = definition.effective_command_settings();
    let mut command_status = None;
    let workspace_tools = if definition.tools.is_empty() {
        None
    } else {
        let root = definition
            .workspace_root
            .as_deref()
            .expect("validated root");
        // Bind the command runtime before opening the workspace: a platform
        // without a backend must fail creation with an error that names the
        // platform, not with a workspace error, and the workspace tools are
        // unavailable on those platforms anyway.
        #[cfg(test)]
        let command_injected = command_sandbox.is_some();
        let command = if let Some(settings) = command_settings {
            #[cfg(test)]
            let command = match command_sandbox {
                Some(sandbox) => crate::tools::CommandRuntime::bind_with_sandbox(
                    root,
                    settings,
                    sandbox,
                    storage.clone(),
                ),
                None => crate::tools::CommandRuntime::bind(root, settings, storage.clone()),
            };
            #[cfg(not(test))]
            let command = crate::tools::CommandRuntime::bind(root, settings, storage.clone());
            let command =
                command.map_err(|error| AssemblyError::CommandUnavailable(error.to_string()))?;
            // Creating a session fails closed without a backend; reopening may
            // keep the saved command tool and reject every call at runtime.
            if !allow_unavailable_command && let Some(reason) = command.unavailable_platform() {
                return Err(AssemblyError::CommandUnavailable(reason));
            }
            // The runtime is moved into the shared tool set; capture the probe
            // result first so the instance can report it without the tools.
            command_status = Some(command.sandbox_status());
            Some(command)
        } else {
            None
        };
        let workspace =
            Workspace::open(root).map_err(|error| AssemblyError::Workspace(Arc::new(error)))?;
        // The search runtime shares the session's workspace handle so its path
        // check uses handle-relative access; an unready sandbox or `rg` still
        // binds and rejects every call instead of failing creation.
        let search = if definition
            .tools
            .contains(&crate::definition::WorkspaceTool::SearchText)
        {
            #[cfg(test)]
            let bound = match (
                search_sandbox,
                command.as_ref().filter(|_| !command_injected),
            ) {
                (Some(sandbox), _) => crate::tools::SearchRuntime::bind_with_sandbox(
                    workspace.clone(),
                    root,
                    external_tools.as_ref(),
                    sandbox,
                ),
                (None, Some(cmd)) => crate::tools::SearchRuntime::bind_with_shared_sandbox(
                    workspace.clone(),
                    root,
                    external_tools.as_ref(),
                    cmd.shared_sandbox(),
                ),
                (None, None) => crate::tools::SearchRuntime::bind(
                    workspace.clone(),
                    root,
                    external_tools.as_ref(),
                ),
            };
            #[cfg(not(test))]
            let bound = match command.as_ref() {
                Some(cmd) => crate::tools::SearchRuntime::bind_with_shared_sandbox(
                    workspace.clone(),
                    root,
                    external_tools.as_ref(),
                    cmd.shared_sandbox(),
                ),
                None => crate::tools::SearchRuntime::bind(
                    workspace.clone(),
                    root,
                    external_tools.as_ref(),
                ),
            };
            Some(bound.map_err(|error| AssemblyError::SearchUnavailable(error.to_string()))?)
        } else {
            None
        };
        let tool_limits = definition.tool_limits.clone();
        let write_limits = definition.write_limits.unwrap_or_default();
        let settings = command_settings.unwrap_or_default();
        let mut workspace_tools = match (command, search) {
            (None, None) => {
                WorkspaceTools::with_write_limits(workspace, tool_limits, write_limits, tools)
            }
            (Some(command), None) => WorkspaceTools::with_command(
                workspace,
                tool_limits,
                write_limits,
                tools,
                settings,
                Some(command),
            ),
            (command, search) => WorkspaceTools::with_runtimes(
                workspace,
                tool_limits,
                write_limits,
                tools,
                settings,
                command,
                search,
            ),
        }
        .with_storage(root, storage.as_deref())
        .with_media_vault(media_vault.clone());
        if let Some(registry) = background_shells {
            workspace_tools =
                workspace_tools.with_background_shells(registry, effective_agent_id.clone());
        }
        Some(workspace_tools)
    };
    let command_runtime_for_session = workspace_tools.as_ref().and_then(|wt| wt.command_runtime());
    // Tests may substitute only the protocol gateway, so the retry and
    // counting layers still wrap the fixture.
    // Compaction summary gateway deliberately omits the MediaResolver so
    // images remain deterministic text placeholders and are never re-uploaded.
    let usage_hub = Arc::new(match initial_usage {
        Some(usage) => crate::usage::UsageHub::from_session_usage(usage),
        None => crate::usage::UsageHub::new(),
    });
    let preview_reset_slot: Arc<std::sync::Mutex<Option<super::StreamRetryHook>>> =
        Arc::new(std::sync::Mutex::new(None));
    let preview_reset_for_gateway = preview_reset_slot.clone();
    let preview_reset_hook: super::StreamRetryHook = Arc::new(move |invocation_id| {
        let hook = preview_reset_for_gateway
            .lock()
            .expect("preview reset slot lock")
            .clone();
        if let Some(hook) = hook {
            hook(invocation_id);
        }
    });
    let usage = Arc::new(UsageTracker::default());
    let gateways = build_protocol_gateways(
        &effective_definition,
        credentials_path.as_deref(),
        media_vault.clone(),
        &usage_hub,
        &usage,
        &preview_reset_hook,
        #[cfg(test)]
        gateway_override.as_ref(),
        #[cfg(test)]
        test_gateway_resolver.as_ref(),
    )?;
    let compaction = persistent
        .then_some(storage_for_history.as_deref())
        .flatten()
        .map(|store_root| {
            let history_store: Arc<dyn tars_context::ports::HistoryArchiveRepository> =
                Arc::new(crate::store::history::HistoryStore::new_strict_for_agent(
                    store_root,
                    conversation_id.as_str(),
                    &effective_agent_id,
                    history,
                ));
            CompactionRuntime::with_history(
                &effective_definition,
                history_store,
                auto_compact,
                compact_threshold,
                gateways.summary.clone(),
                usage.clone(),
            )
        });
    if let Some(runtime) = &compaction {
        runtime.attach_last_call_clock(Arc::new(crate::compact::UsageHubLastCallClock(
            usage_hub.clone(),
        )));
    }
    let transient_protected = compaction
        .is_none()
        .then(|| Arc::new(ProtectedInputs::default()));
    let runtime_model_slot = Arc::new(RuntimeModelSlot {
        credentials_path,
        usage_hub: usage_hub.clone(),
        usage_tracker: usage.clone(),
        media_vault,
        preview_reset_hook,
        has_compaction: compaction.is_some(),
        #[cfg(test)]
        gateway_override,
        #[cfg(test)]
        test_gateway_resolver,
        state: std::sync::RwLock::new(RuntimeModelState {
            model_override: normalized_override,
            transient_trim_window: compaction
                .is_none()
                .then_some(effective_definition.context_window)
                .flatten(),
            max_tokens: effective_definition.max_output_tokens,
            effective_definition,
            main_gateway: gateways.main,
            summary_gateway: gateways.summary,
        }),
    });
    let skill_registry = skill_registry
        .unwrap_or_else(|| Arc::new(std::sync::RwLock::new(crate::skills::SkillRegistry::new())));
    let loaded_skills = Arc::new(crate::skills::LoadedSkillsState::new());
    loaded_skills.sync_from_context(context.blocks());
    let skills_enabled = definition.prelude.skills_enabled;
    let selected = definition.tools.clone();
    let has_persistent_compaction = compaction.is_some();
    let readonly_workspace_tools: Vec<crate::definition::WorkspaceTool> = selected
        .iter()
        .copied()
        .filter(|tool| {
            matches!(
                tool,
                crate::definition::WorkspaceTool::ListDirectory
                    | crate::definition::WorkspaceTool::ReadFile
                    | crate::definition::WorkspaceTool::SearchText
                    | crate::definition::WorkspaceTool::FindFiles
            )
        })
        .collect();
    let code_execution_bindings = crate::tools::code_execution::BuiltinBindings::from_session(
        &readonly_workspace_tools,
        has_persistent_compaction,
    );
    let code_execution_settings = definition.code_execution;
    let call_timeout_secs = definition.tool_limits.call_timeout_secs;
    let has_extra_tools = !extra_tools.is_empty();
    let has_long_lived_builtin = has_extra_tools || ask_user_enabled;
    let builtin_timeout = (!selected.is_empty()
        || has_persistent_compaction
        || skills_enabled
        || has_long_lived_builtin)
        .then(|| std::time::Duration::from_secs(call_timeout_secs));
    let builtin_timeout = match (
        builtin_timeout,
        has_long_lived_builtin.then(|| {
            std::time::Duration::from_secs(
                definition
                    .work_timeout_secs
                    .unwrap_or(86_400)
                    .saturating_add(5),
            )
        }),
    ) {
        (Some(builtin), Some(long_lived)) => Some(builtin.max(long_lived)),
        (builtin, long_lived) => builtin.or(long_lived),
    };
    let base_builtin_timeout = match (
        builtin_timeout,
        command_settings
            .map(|settings| std::time::Duration::from_secs(settings.max_timeout_secs + 5)),
    ) {
        (Some(builtin), Some(command)) => Some(builtin.max(command)),
        (builtin, command) => builtin.or(command),
    };
    let permissions = Arc::new(match shared_approvals {
        Some(approvals) => crate::permission::PermissionHub::with_shared_approvals(
            current_mode,
            command_rules,
            workspace_rules_backend,
            approvals,
        ),
        None => crate::permission::PermissionHub::with_rules_and_backend(
            current_mode,
            command_rules,
            workspace_rules_backend,
        ),
    });
    let view = permissions.view();
    #[cfg(test)]
    let test_processors = Arc::new(std::sync::Mutex::new(
        Vec::<Arc<dyn ToolBatchProcessor>>::new(),
    ));
    #[cfg(test)]
    let test_processors_capture = test_processors.clone();
    #[cfg(test)]
    let test_after_prepare_hook =
        Arc::new(std::sync::Mutex::new(None::<Arc<dyn Fn() + Send + Sync>>));
    #[cfg(test)]
    let test_after_prepare_hook_capture = test_after_prepare_hook.clone();
    let tools_for_session = workspace_tools.clone();

    let compaction_for_work = compaction.clone();
    let transient_protected_for_work = transient_protected.clone();
    let usage_for_trim = usage.clone();
    let skill_registry_for_work = skill_registry.clone();
    let loaded_skills_for_work = loaded_skills.clone();
    let permissions_for_work = permissions.clone();
    let mcp_for_work = mcp.clone();
    let inbox_for_work = inbox;
    let approval_origin_slot = Arc::new(std::sync::Mutex::new(approval_origin));
    let approval_origin_for_work = approval_origin_slot.clone();
    let extra_tools_for_work = extra_tools;
    let discovered_instruction_dirs = discovered_instruction_dirs
        .unwrap_or_else(|| Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new())));
    let subdir_instructions_processor = definition
        .workspace_root
        .as_deref()
        .and_then(|root| {
            crate::prelude::SubdirInstructionsProcessor::new(
                root,
                discovered_instruction_dirs.clone(),
            )
        })
        .map(Arc::new);
    let reasoning_effort_slot =
        reasoning_effort_override.unwrap_or_else(|| Arc::new(std::sync::RwLock::new(None)));
    let reasoning_effort_for_work = reasoning_effort_slot.clone();
    let model_slot_for_work = runtime_model_slot.clone();
    let reminder_runtime = Arc::new(crate::reminder::ReminderRuntime::from_session_handles(
        current_mode,
        permissions.clone(),
        definition.workspace_root.clone(),
        discovered_instruction_dirs.clone(),
        runtime_model_slot.clone(),
        reasoning_effort_slot.clone(),
        background_shells_for_reminder
            .map(|shells| shells as Arc<dyn tars_context::ports::RunningShellsReader>),
        background_tasks.map(|tasks| {
            Arc::new(crate::reminder::ActiveTasksAdapter(tasks))
                as Arc<dyn tars_context::ports::ActiveTasksReader>
        }),
        Some(effective_agent_id.clone()),
    ));
    let reminder_for_work = reminder_runtime.clone();
    let session = Session::new_with_tools(
        conversation_id,
        context,
        move |work, _control, reporter| {
            let model_snapshot = model_slot_for_work.snapshot();
            let gateway = model_snapshot.main_gateway;
            let effective_def = model_snapshot.effective_definition;
            let transient_trim_window = model_snapshot.transient_trim_window;
            let max_tokens = model_snapshot.max_tokens;
            let compact_for_work = compaction_for_work.clone();
            let transient_protected_for_work = transient_protected_for_work.clone();
            let usage_for_trim = usage_for_trim.clone();
            let reporter_for_compaction = reporter.clone();
            let skill_registry_for_work = skill_registry_for_work.clone();
            let loaded_skills_for_work = loaded_skills_for_work.clone();
            let inbox_for_work = inbox_for_work.clone();
            let reminder_for_work = reminder_for_work.clone();
            let approval_origin_for_work = approval_origin_for_work.clone();
            let extra_tools_for_work = extra_tools_for_work.clone();
            let subdir_instructions_for_work = subdir_instructions_processor.clone();
            let mut options = effective_def
                .run_options()
                .with_processor_data(causa::kernel::ProcessorData::new(view.clone()));
            let runtime_effort = reasoning_effort_for_work
                .read()
                .expect("reasoning_effort lock")
                .clone();
            let work_model_fp = crate::reminder::ModelFingerprint::from_definition(
                &effective_def,
                runtime_effort.clone(),
            );
            reminder_for_work.set_work_model_fingerprint(Some(work_model_fp));
            let effective_effort =
                runtime_effort.or_else(|| effective_def.reasoning_effort.clone());
            options.generation.extra_body = effective_def.extra_body.clone();
            crate::definition::apply_reasoning_effort(
                effective_def.provider,
                effective_effort,
                &mut options.generation,
            );
            let has_enabled_mcp = mcp_for_work
                .as_ref()
                .is_some_and(|mcp| mcp.has_enabled_servers());
            let code_execution = code_execution_settings
                .filter(|_| code_execution_bindings.any() || has_enabled_mcp);
            let builtin_timeout = match (
                base_builtin_timeout,
                code_execution
                    .map(|settings| std::time::Duration::from_secs(settings.timeout_secs + 5)),
            ) {
                (Some(builtin), Some(ce)) => Some(builtin.max(ce)),
                (builtin, ce) => builtin.or(ce),
            };
            // The executor deadline applies to every call, built-in and MCP alike.
            // Each tool narrows it to its own frozen deadline (built-in limits or the
            // server's `tool_timeout_sec`), so the shared value is the largest.
            let mcp_timeout = mcp_for_work.as_ref().and_then(|mcp| mcp.max_tool_timeout());
            let call_timeout = match (builtin_timeout, mcp_timeout) {
                (Some(builtin), Some(mcp)) => Some(builtin.max(mcp)),
                (builtin, mcp) => builtin.or(mcp),
            };
            let mut tools: Vec<Arc<dyn causa::kernel::Tool>> = Vec::new();
            if let Some(wt) = &workspace_tools {
                tools.extend(wt.bind_work(&selected, reporter.clone()));
                if selected.contains(&crate::definition::WorkspaceTool::RunCommand) {
                    tools.extend(wt.bind_background_shell_tools(reporter.clone()));
                }
            }
            tools.extend(extra_tools_for_work);
            let recall_tool = compact_for_work.as_ref().map(|runtime| {
                let recall = Arc::new(crate::compact::RecallTool::new(
                    runtime.clone(),
                    Arc::new(reporter.clone()),
                    call_timeout_secs,
                ));
                tools.push(recall.clone());
                recall
            });
            if let Some(ce_settings) = code_execution {
                let mut host = crate::tools::code_execution::SubcallHost::new(
                    ce_settings,
                    code_execution_bindings,
                    workspace_tools.clone(),
                    recall_tool,
                );
                if let Some(mcp_runtime) = &mcp_for_work {
                    host = host.with_extra_provider(mcp_runtime.clone());
                }
                let run_code = Arc::new(crate::tools::code_execution::RunCodeTool::new(
                    host,
                    ce_settings,
                    reporter.clone(),
                ));
                tools.push(run_code);
            }
            let bind_load_skill = skills_enabled
                && !skill_registry_for_work
                    .read()
                    .expect("skill registry lock")
                    .is_empty();
            if bind_load_skill {
                let load_skill = Arc::new(crate::skills::LoadSkillTool::new(
                    skill_registry_for_work,
                    loaded_skills_for_work.clone(),
                    Arc::new(reporter.clone()),
                    call_timeout_secs,
                ));
                tools.push(load_skill);
            }
            if ask_user_enabled {
                tools.push(Arc::new(crate::tools::AskUserTool::new(
                    work.clone(),
                    approval_origin_for_work.clone(),
                    permissions_for_work.approvals(),
                    reporter.clone(),
                )));
            }
            let mut before: Vec<Arc<dyn ToolBatchProcessor>> = Vec::new();
            let orchestrator = crate::permission::ToolPolicyProcessor::new(
                work,
                Arc::new(reporter),
                permissions_for_work.clone(),
            );
            let orchestrator = match approval_origin_for_work
                .lock()
                .expect("approval origin slot lock")
                .clone()
            {
                Some(origin) => orchestrator.with_origin(origin),
                None => orchestrator,
            };
            #[cfg(test)]
            let orchestrator = match test_after_prepare_hook_capture
                .lock()
                .expect("test after prepare hook lock")
                .clone()
            {
                Some(hook) => orchestrator.with_after_prepare_hook(hook),
                None => orchestrator,
            };
            before.push(Arc::new(orchestrator));
            let mcp = mcp_for_work.clone();
            #[cfg(test)]
            {
                let extras = test_processors_capture
                    .lock()
                    .expect("test processors lock");
                before.extend(extras.iter().cloned());
            }
            let mut after: Vec<Arc<dyn ToolBatchProcessor>> = Vec::new();
            let mut artifact_store: Option<Arc<dyn causa::kernel::ArtifactStore>> = None;
            if let Some(runtime) = &compact_for_work
                && let Some(artifacts) = runtime.artifacts()
            {
                let store: Arc<dyn causa::kernel::ArtifactStore> = Arc::new(artifacts);
                after.push(Arc::new(crate::compact::OutputSpillProcessor::new(
                    store.clone(),
                )));
                artifact_store = Some(store);
            }
            if bind_load_skill {
                after.push(Arc::new(crate::skills::LoadedSkillTrackerProcessor::new(
                    loaded_skills_for_work.clone(),
                )));
            }
            if let Some(processor) = subdir_instructions_for_work {
                after.push(processor);
            }
            after.push(reminder_for_work.tool_call_counter_processor());
            async move {
                let executor = ToolExecutor::new(tools, {
                    let mut options = ToolExecutorOptions::default();
                    options.call_timeout = call_timeout;
                    options.before = before;
                    options.after = after;
                    options.artifact_store = artifact_store;
                    options
                })
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?;
                if let Some(mcp) = &mcp {
                    for source in mcp.sources() {
                        executor.register_dynamic(source).map_err(|error| {
                            Box::new(error) as Box<dyn std::error::Error + Send + Sync>
                        })?;
                    }
                }
                let mut options = options;
                if let Some(runtime) = compact_for_work {
                    let mut preparer = CompactionPreparer::new(runtime, reporter_for_compaction)
                        .with_loaded_skills(loaded_skills_for_work)
                        .with_reminder(reminder_for_work);
                    if let Some(inbox) = inbox_for_work {
                        preparer = preparer.with_inbox(inbox);
                    }
                    options = options.with_preparer(Arc::new(preparer));
                } else if let (Some(window), Some(protected)) =
                    (transient_trim_window, transient_protected_for_work)
                {
                    let mut preparer = TransientTrimPreparer::new(
                        window,
                        max_tokens,
                        usage_for_trim,
                        protected,
                        reporter_for_compaction,
                    )
                    .with_loaded_skills(loaded_skills_for_work)
                    .with_reminder(reminder_for_work);
                    if let Some(inbox) = inbox_for_work {
                        preparer = preparer.with_inbox(inbox);
                    }
                    options = options.with_preparer(Arc::new(preparer));
                } else {
                    let mut preparer = ReminderPreparer::new(reminder_for_work)
                        .with_loaded_skills(loaded_skills_for_work);
                    if let Some(inbox) = inbox_for_work {
                        preparer = preparer.with_inbox(inbox);
                    }
                    options = options.with_preparer(Arc::new(preparer));
                }
                Ok((
                    Arc::new(TurnRunner::new(gateway, Arc::new(executor))),
                    options,
                ))
            }
        },
        definition.session_config(),
    )
    .allow_builtin_repair()
    .with_approval_origin_slot(approval_origin_slot)
    .with_preview_reset_slot(preview_reset_slot)
    .with_skills(skill_registry, loaded_skills)
    .with_discovered_instruction_dirs(discovered_instruction_dirs)
    .with_reasoning_effort_override(reasoning_effort_slot)
    .with_runtime_model_slot(runtime_model_slot)
    .with_reminder_runtime(reminder_runtime)
    .with_usage_tracker(usage);
    let session = match mcp {
        Some(mcp) => session.with_mcp(mcp),
        None => session,
    };
    let session = match command_status {
        Some(status) => session.with_command_status(status),
        None => session,
    };
    let session = match command_runtime_for_session {
        Some(runtime) => session.with_command_runtime(runtime),
        None => session,
    };
    let session = match compaction {
        Some(runtime) => session.with_compaction(runtime),
        None => match transient_protected {
            Some(protected) => session.with_protected_inputs(protected),
            None => session,
        },
    };
    let session = session.with_usage(usage_hub);

    let mut session = session;
    session.workspace_tools = tools_for_session;
    #[cfg(test)]
    {
        session.test_before_processors = test_processors;
        session.test_after_prepare_hook = test_after_prepare_hook;
    }

    Ok(AssembledSession {
        session,
        permissions,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_protocol_gateways(
    definition: &SessionDefinition,
    credentials_path: Option<&std::path::Path>,
    media_vault: Option<Arc<crate::media::MediaVault>>,
    usage_hub: &Arc<crate::usage::UsageHub>,
    usage_tracker: &Arc<UsageTracker>,
    preview_reset_hook: &super::StreamRetryHook,
    #[cfg(test)] gateway_override: Option<&Arc<dyn ModelGateway>>,
    #[cfg(test)] test_gateway_resolver: Option<&Arc<TestGatewayResolver>>,
) -> Result<ProtocolGateways, AssemblyError> {
    #[cfg(test)]
    let (main_innermost_gateway, summary_innermost_gateway) = if let Some(gateway) =
        gateway_override
    {
        (gateway.clone(), gateway.clone())
    } else if let Some(gateway) = test_gateway_resolver.and_then(|resolver| resolver(definition)) {
        (gateway.clone(), gateway)
    } else {
        let resolver: Option<Arc<dyn MediaResolver>> = media_vault.map(|vault| {
            Arc::new(crate::media::MediaVaultResolver((*vault).clone())) as Arc<dyn MediaResolver>
        });
        (
            definition_gateway(definition, credentials_path, resolver)?,
            definition_gateway(definition, credentials_path, None)?,
        )
    };
    #[cfg(not(test))]
    let (main_innermost_gateway, summary_innermost_gateway) = {
        let resolver: Option<Arc<dyn MediaResolver>> = media_vault.map(|vault| {
            Arc::new(crate::media::MediaVaultResolver((*vault).clone())) as Arc<dyn MediaResolver>
        });
        (
            definition_gateway(definition, credentials_path, resolver)?,
            definition_gateway(definition, credentials_path, None)?,
        )
    };
    let conversation_retry = wrap_retry_and_count(
        main_innermost_gateway,
        crate::usage::UsagePurpose::Conversation,
        usage_hub.clone(),
        definition.max_model_attempts,
        Some(preview_reset_hook.clone()),
    );
    let summary_gateway = wrap_retry_and_count(
        summary_innermost_gateway,
        crate::usage::UsagePurpose::Compaction,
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
    purpose: crate::usage::UsagePurpose,
    hub: Arc<crate::usage::UsageHub>,
    max_attempts: Option<u32>,
    on_stream_retry: Option<super::StreamRetryHook>,
) -> Arc<dyn ModelGateway> {
    let counted: Arc<dyn ModelGateway> =
        Arc::new(crate::usage::CountingGateway::new(innermost, purpose, hub));
    match max_attempts.filter(|attempts| *attempts > 1) {
        Some(attempts) => {
            let mut gateway =
                super::retry::StreamRetryGateway::new(counted, RetryPolicy::new(attempts));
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
fn read_credential(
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
            let store = match crate::config::CredentialsStore::load_optional(path) {
                Ok(Some(store)) => store,
                Ok(None) => {
                    return Err(AssemblyError::CredentialUnavailable(
                        CredentialUnavailableReason::StoreMissing { name: name.clone() },
                    ));
                }
                Err(crate::config::CredentialsError::InsecurePermissions { path, .. }) => {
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
) -> Result<Arc<dyn ModelGateway>, AssemblyError> {
    let api_key = read_credential(&definition.credential, credentials_path)?;
    Ok(protocol_gateway(
        definition.protocol_render_options()?,
        api_key,
        definition.endpoint.clone(),
        media_resolver,
    ))
}

pub(crate) fn protocol_gateway(
    render_options: RenderOptions,
    api_key: String,
    endpoint: Option<String>,
    media_resolver: Option<Arc<dyn MediaResolver>>,
) -> Arc<dyn ModelGateway> {
    macro_rules! protocol_gateway {
        ($kind:ty, $options:expr) => {{
            let gateway = <$kind>::new(api_key).with_render_options($options);
            let gateway = match endpoint {
                Some(endpoint) => gateway.with_endpoint(endpoint),
                None => gateway,
            };
            let gateway = match media_resolver {
                Some(resolver) => gateway
                    .with_media_resolver(resolver)
                    .with_max_inline_media_bytes(
                        MediaKind::Image,
                        crate::media::GATEWAY_INLINE_IMAGE_LIMIT_BYTES,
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
pub(crate) fn assemble_with_runner(
    definition: &SessionDefinition,
    conversation_id: ConversationId,
    context: Context,
    runner: Arc<TurnRunner>,
) -> Session {
    let options = definition.run_options();
    Session::new(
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
