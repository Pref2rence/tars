//! Unified assembly builder shared by the entry agent and lazy-assembled child agents.

use crate::application::host::HostInner;
use crate::assembly::{AssembledSession, AssemblyError, SessionResources, assemble};
use causa::kernel::{Context, Tool};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use tars_catalog::skills::SkillRegistry;
use tars_context::compact::HistoryRecordEntry;
use tars_context::compact::estimate::PromptUsageAnchor;
use tars_context::media::MediaVault;
use tars_execution::events::{BackgroundTaskRegistry, InboxDrainHandle};
use tars_execution::session::ConversationId;
use tars_execution::usage::SessionUsage;
use tars_extensions::mcp::{McpRuntime, ScopedMcpRuntime};
use tars_governance::{
    ApprovalOrigin, ApprovalsHub, CommandRuleSet, PermissionHub, WorkspaceRulesBackend,
};
use tars_kernel::definition::{SessionDefinition, SessionModelOverride};
use tars_kernel::policy::PermissionMode;
use tars_tools::BackgroundShellRegistry;

/// Unified parameter bundle for assembling either the root entry agent or a child agent.
pub(in crate::application) struct AgentAssemblyParams<'a> {
    pub host: &'a Arc<HostInner>,
    pub definition: &'a SessionDefinition,
    pub conversation_id: ConversationId,
    pub agent_id: String,
    pub agent_name: String,
    pub context: Context,
    pub current_mode: PermissionMode,
    pub persistent: bool,
    pub allow_unavailable_command: bool,
    pub take_test_command_sandbox: bool,
    pub use_agent_gateway_override: bool,
    pub history: Vec<HistoryRecordEntry>,
    pub auto_compact: Option<bool>,
    pub compact_threshold: Option<u8>,
    pub usage: Option<SessionUsage>,
    pub prompt_anchor: Option<PromptUsageAnchor>,
    pub reasoning_effort: Option<String>,
    pub model_override: Option<SessionModelOverride>,
    pub skill_registry: Option<Arc<RwLock<SkillRegistry>>>,
    pub command_rules: CommandRuleSet,
    pub workspace_rules_backend: Option<WorkspaceRulesBackend>,
    pub permissions: Option<Arc<PermissionHub>>,
    pub approval_origin: Option<ApprovalOrigin>,
    pub inbox: Arc<InboxDrainHandle>,
    pub shared_approvals: Arc<ApprovalsHub>,
    pub mcp: Option<Arc<McpRuntime>>,
    pub scoped_mcp: Option<Arc<ScopedMcpRuntime>>,
    pub extra_tools: Vec<Arc<dyn Tool>>,
    pub media_vault: Arc<MediaVault>,
    pub discovered_instruction_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
    pub background_shells: Arc<BackgroundShellRegistry>,
    pub background_tasks: Arc<BackgroundTaskRegistry>,
    pub ask_user_enabled: bool,
}

/// Assemble a root or child agent using one symmetric resource-construction pipeline.
pub(in crate::application) fn assemble_agent(
    params: AgentAssemblyParams<'_>,
) -> Result<AssembledSession, AssemblyError> {
    let AgentAssemblyParams {
        host,
        definition,
        conversation_id,
        agent_id,
        agent_name,
        context,
        current_mode,
        persistent,
        allow_unavailable_command,
        take_test_command_sandbox,
        use_agent_gateway_override,
        history,
        auto_compact,
        compact_threshold,
        usage,
        prompt_anchor,
        reasoning_effort,
        model_override,
        skill_registry,
        command_rules,
        workspace_rules_backend,
        permissions,
        approval_origin,
        inbox,
        shared_approvals,
        mcp,
        scoped_mcp,
        extra_tools,
        media_vault,
        discovered_instruction_dirs,
        background_shells,
        background_tasks,
        ask_user_enabled,
    } = params;

    let effective_skills = if definition.prelude.skills_enabled {
        skill_registry.unwrap_or_else(|| Arc::new(RwLock::new(SkillRegistry::new())))
    } else {
        Arc::new(RwLock::new(SkillRegistry::new()))
    };

    let mut resources = SessionResources::new(host.tool_resources.clone())
        .with_agent_id(agent_id)
        .with_storage(host.store.as_ref().map(|store| store.root().to_path_buf()))
        .with_credentials_path(host.credentials_path())
        .with_compaction(history, auto_compact, compact_threshold)
        .with_usage(usage)
        .with_prompt_anchor(prompt_anchor)
        .with_skills(effective_skills)
        .with_command_rules(command_rules)
        .with_workspace_rules_backend(workspace_rules_backend)
        .with_inbox(inbox)
        .with_shared_approvals(shared_approvals)
        .with_media_vault(media_vault)
        .with_discovered_instruction_dirs(discovered_instruction_dirs)
        .with_background_shells(background_shells)
        .with_background_tasks(background_tasks)
        .with_ask_user_enabled(ask_user_enabled)
        .with_web_search_config(host.web_search())
        .with_session_id_header(host.session_id_header())
        .with_model_profiles(host.model_profiles())
        .with_live_web_search(host.live_web_search.clone())
        .with_model_override(model_override)
        .persistent(persistent);

    if let Some(perms) = permissions {
        resources = resources.with_permissions(perms);
    }
    if let Some(origin) = approval_origin {
        resources = resources.with_approval_origin(origin);
    }
    if let Some(scoped) = scoped_mcp {
        resources = resources.with_scoped_mcp(scoped);
    }
    if !extra_tools.is_empty() {
        resources = resources.with_extra_tools(extra_tools);
    }
    if let Some(effort) = reasoning_effort {
        resources = resources.with_reasoning_effort_override(Arc::new(RwLock::new(Some(effort))));
    }
    if let Some(tools) = host.external_tools.clone() {
        resources = resources.with_external_tools(tools);
    }
    if let Some(sandbox) = host.shared_sandbox.clone() {
        resources = resources.with_shared_sandbox(sandbox);
    }

    #[cfg(test)]
    {
        if take_test_command_sandbox
            && definition.effective_command_settings().is_some()
            && let Some(sandbox) = host
                .command_sandbox
                .lock()
                .expect("test command sandbox")
                .take()
        {
            resources = resources.with_test_command_sandbox(sandbox);
        }
        let host_gw = host.gateway_override.lock().expect("test gateway").clone();
        if (use_agent_gateway_override || host_gw.is_none())
            && let Some(factory) = host
                .agent_gateway_override
                .lock()
                .expect("test agent gateway")
                .clone()
        {
            let name = agent_name;
            resources =
                resources.with_test_gateway_resolver(Arc::new(move |def| factory(&name, def)));
        }
        if let Some(host_gw) = host_gw {
            resources = resources.with_test_gateway(host_gw);
        }
        let (call_timeout, work_timeout) = *host.test_timeouts.lock().expect("test timeouts");
        resources = resources.with_test_timeouts(call_timeout, work_timeout);
    }
    #[cfg(not(test))]
    let _ = (
        agent_name,
        take_test_command_sandbox,
        use_agent_gateway_override,
    );

    assemble(
        definition,
        conversation_id,
        context,
        resources,
        current_mode,
        mcp,
        allow_unavailable_command,
    )
}
