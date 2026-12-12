//! Host resource builder passed into session assembly.

#[cfg(test)]
use super::gateway::TestGatewayResolver;
use crate::definition::SessionModelOverride;
use crate::external_tools::ExternalTools;
use crate::tools::ToolResources;
#[cfg(test)]
use causa::kernel::ModelGateway;
use std::sync::Arc;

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
    /// Process-wide sandbox handle reused across sessions when pre-probed.
    pub(crate) shared_sandbox: Option<crate::sandbox::LazySandbox>,
    /// Initial session-wide usage statistics restored from a saved record.
    pub(crate) initial_usage: Option<crate::usage::SessionUsage>,
    /// Initial persisted prompt-size anchor restored when reopening a saved session.
    pub(crate) initial_prompt_anchor: Option<crate::compact::estimate::PromptUsageAnchor>,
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
    /// Pre-derived permission hub (e.g. `root_hub.derive_child(ceiling)` for child agents).
    pub(crate) permissions: Option<Arc<crate::permission::PermissionHub>>,
    /// Session-shared interactive approval hub (`child <= parent`).
    pub(crate) shared_approvals: Option<Arc<crate::permission::ApprovalsHub>>,
    /// Scoped, non-owning view over the session-shared `McpRuntime` for child agents.
    pub(crate) scoped_mcp: Option<Arc<crate::mcp::ScopedMcpRuntime>>,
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
            shared_sandbox: None,
            initial_usage: None,
            initial_prompt_anchor: None,
            skill_registry: None,
            command_rules: crate::permission::CommandRuleSet::new(),
            workspace_rules_backend: None,
            agent_id: None,
            inbox: None,
            approval_origin: None,
            permissions: None,
            shared_approvals: None,
            scoped_mcp: None,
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

    /// Reuse a process-wide lazy sandbox handle across command/search runtimes.
    pub(crate) fn with_shared_sandbox(mut self, sandbox: crate::sandbox::LazySandbox) -> Self {
        self.shared_sandbox = Some(sandbox);
        self
    }

    /// Restore the reopened session's cumulative usage statistics.
    pub(crate) fn with_usage(mut self, usage: Option<crate::usage::SessionUsage>) -> Self {
        self.initial_usage = usage;
        self
    }

    /// Restore the reopened session's calibrated prompt-size anchor.
    pub(crate) fn with_prompt_anchor(
        mut self,
        anchor: Option<crate::compact::estimate::PromptUsageAnchor>,
    ) -> Self {
        self.initial_prompt_anchor = anchor;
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

    /// Reuse an existing (or derived child) [`crate::permission::PermissionHub`] directly.
    pub(crate) fn with_permissions(
        mut self,
        permissions: Arc<crate::permission::PermissionHub>,
    ) -> Self {
        self.permissions = Some(permissions);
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

    /// Attach a non-owning, server-filtered view over the session-shared `McpRuntime`.
    pub(crate) fn with_scoped_mcp(mut self, mcp: Arc<crate::mcp::ScopedMcpRuntime>) -> Self {
        self.scoped_mcp = Some(mcp);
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
