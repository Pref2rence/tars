//! Assemble frozen [`SessionDefinition`] and [`SessionResources`] into an [`AssembledSession`].

use super::agent_resources::{AgentLifecycleSlots, AssembledAgentResources};
pub(super) use super::gateway::AssemblyError;
use super::gateway::build_protocol_gateways;
#[cfg(test)]
pub(super) use super::gateway::{CredentialUnavailableReason, assemble_with_runner};
use super::model_slot::RuntimeModelSlot;
use super::preparer::{CompactionPreparer, ReminderPreparer, TransientTrimPreparer};
pub(super) use super::resources::SessionResources;
use super::workspace_binding::{BoundWorkspaceTools, bind_workspace_tools};
use crate::assembly::SessionDefinitionRuntimeExt;
use causa::kernel::{Context, ToolBatchProcessor};
use causa::runtime::{ToolExecutor, ToolExecutorOptions, TurnRunner};
use std::sync::Arc;
use tars_context::compact::estimate::UsageTracker;
use tars_context::compact::{CompactionRuntime, ProtectedInputs};
use tars_execution::session::TurnEngine;
use tars_kernel::definition::SessionDefinition;
use tars_kernel::ids::ConversationId;

/// Assembled single-agent turn engine paired with its runtime resources, permission hub, and model slot.
pub(crate) struct AssembledSession {
    pub(crate) engine: TurnEngine,
    pub(crate) resources: AssembledAgentResources,
    pub(crate) permissions: Arc<tars_governance::PermissionHub>,
    pub(crate) runtime_model_slot: Arc<RuntimeModelSlot>,
}

pub(crate) fn assemble(
    definition: &SessionDefinition,
    conversation_id: ConversationId,
    context: Context,
    resources: SessionResources,
    current_mode: tars_kernel::policy::PermissionMode,
    mcp: Option<Arc<tars_extensions::mcp::McpRuntime>>,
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
        shared_sandbox,
        initial_usage,
        initial_prompt_anchor,
        skill_registry,
        command_rules,
        workspace_rules_backend,
        agent_id,
        inbox,
        approval_origin,
        permissions: shared_permissions,
        shared_approvals,
        scoped_mcp,
        extra_tools,
        media_vault,
        discovered_instruction_dirs,
        reasoning_effort_override,
        background_shells,
        background_tasks,
        ask_user_enabled,
        web_search_config,
        session_id_header,
        model_profiles,
        live_web_search,
        #[cfg(test)]
        web_search_backend,
        model_override,
        #[cfg(test)]
        gateway_override,
        #[cfg(test)]
        test_gateway_resolver,
        #[cfg(test)]
        command_sandbox,
        #[cfg(test)]
        search_sandbox,
        #[cfg(test)]
        test_call_timeout,
        #[cfg(test)]
        test_work_timeout,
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
    let BoundWorkspaceTools {
        workspace_tools,
        command_status,
        lazy_sandbox,
        search_runtime,
    } = bind_workspace_tools(
        definition,
        command_settings,
        tools,
        storage.as_deref(),
        external_tools.as_ref(),
        shared_sandbox,
        media_vault.clone(),
        background_shells,
        &effective_agent_id,
        allow_unavailable_command,
        #[cfg(test)]
        command_sandbox,
        #[cfg(test)]
        search_sandbox,
    )?;
    let command_runtime_for_session = workspace_tools.as_ref().and_then(|wt| wt.command_runtime());
    // Tests may substitute only the protocol gateway, so the retry and
    // counting layers still wrap the fixture.
    // Compaction summary gateway deliberately omits the MediaResolver so
    // images remain deterministic text placeholders and are never re-uploaded.
    let initial_context_bytes = tars_context::compact::estimate::context_bytes(&context);
    let restored_anchor = crate::assembly::resolve_persisted_anchor(
        initial_context_bytes,
        initial_prompt_anchor,
        initial_usage.as_ref(),
        !history.is_empty(),
    );
    let usage_hub = Arc::new(match initial_usage {
        Some(usage) => tars_execution::usage::UsageHub::from_session_usage(usage),
        None => tars_execution::usage::UsageHub::new(),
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
    if let Some(anchor) = restored_anchor {
        usage.seed_anchor(anchor);
    }
    let history_store = persistent
        .then_some(storage_for_history.as_deref())
        .flatten()
        .map(|store_root| {
            Arc::new(
                tars_store_sqlite::history::HistoryStore::new_strict_for_agent(
                    store_root,
                    conversation_id.as_str(),
                    &effective_agent_id,
                    history,
                ),
            )
        });
    let artifact_reader: Option<Arc<dyn tars_context::ports::ArtifactArchiveReader>> =
        history_store
            .as_ref()
            .map(|store| store.clone() as Arc<dyn tars_context::ports::ArtifactArchiveReader>);
    let session_header = session_id_header
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .map(|name| (name, effective_agent_id.clone()));
    let mut gateways = build_protocol_gateways(
        &effective_definition,
        credentials_path.as_deref(),
        media_vault.clone(),
        artifact_reader.clone(),
        &usage_hub,
        &usage,
        &preview_reset_hook,
        session_header
            .as_ref()
            .map(|(name, value)| (name.as_str(), value.as_str())),
        #[cfg(test)]
        gateway_override.as_ref(),
        #[cfg(test)]
        test_gateway_resolver.as_ref(),
    )?;
    if let Some(sandbox) = lazy_sandbox {
        gateways.main = Arc::new(super::sandbox_warmup::SandboxWarmupGateway::new(
            gateways.main,
            sandbox,
            search_runtime,
        ));
    }
    let compaction = history_store.map(|store| {
        let store: Arc<dyn tars_context::ports::CompactionHistoryStore> = store;
        CompactionRuntime::with_history(
            &effective_definition,
            store,
            auto_compact,
            compact_threshold,
            gateways.summary.clone(),
            usage.clone(),
        )
    });
    if let Some(runtime) = &compaction {
        runtime.attach_last_call_clock(Arc::new(crate::assembly::UsageHubLastCallClock(
            usage_hub.clone(),
        )));
    }
    let transient_protected = compaction
        .is_none()
        .then(|| Arc::new(ProtectedInputs::default()));
    let runtime_model_slot = Arc::new(RuntimeModelSlot::new(
        credentials_path.clone(),
        usage_hub.clone(),
        usage.clone(),
        media_vault,
        artifact_reader,
        preview_reset_hook,
        session_header,
        compaction.is_some(),
        normalized_override,
        effective_definition,
        gateways,
        #[cfg(test)]
        gateway_override,
        #[cfg(test)]
        test_gateway_resolver,
    ));
    let skill_registry = skill_registry.unwrap_or_else(|| {
        Arc::new(std::sync::RwLock::new(
            tars_catalog::skills::SkillRegistry::new(),
        ))
    });
    let loaded_skills = Arc::new(tars_catalog::skills::LoadedSkillsState::new());
    loaded_skills.sync_from_context(context.blocks());
    let activated_tools = Arc::new(tars_extensions::ActivatedToolsState::new());
    activated_tools.sync_from_context(context.blocks());
    let deferred_catalog = Arc::new(tars_extensions::DeferredToolCatalog::new());
    let deferred_mcp_servers = Arc::new(std::sync::RwLock::new(Vec::<String>::new()));
    let tool_search_config = definition.tool_search.clone();
    let skills_enabled = definition.prelude.skills_enabled;
    let selected = definition.tools.clone();
    let has_persistent_compaction = compaction.is_some();
    let readonly_workspace_tools: Vec<tars_kernel::definition::WorkspaceTool> = selected
        .iter()
        .copied()
        .filter(|tool| {
            matches!(
                tool,
                tars_kernel::definition::WorkspaceTool::ListDirectory
                    | tars_kernel::definition::WorkspaceTool::ReadFile
                    | tars_kernel::definition::WorkspaceTool::SearchText
                    | tars_kernel::definition::WorkspaceTool::FindFiles
            )
        })
        .collect();
    let code_execution_bindings = tars_extensions::code_execution::BuiltinBindings::from_session(
        &readonly_workspace_tools,
        has_persistent_compaction,
    );
    let code_execution_settings = definition.code_execution;
    let call_timeout_secs = definition.tool_limits.call_timeout_secs;
    let has_extra_tools = !extra_tools.is_empty();
    let has_long_lived_builtin = has_extra_tools || ask_user_enabled;
    let call_timeout_duration = {
        #[cfg(test)]
        {
            test_call_timeout.unwrap_or_else(|| std::time::Duration::from_secs(call_timeout_secs))
        }
        #[cfg(not(test))]
        {
            std::time::Duration::from_secs(call_timeout_secs)
        }
    };
    let builtin_timeout = (!selected.is_empty()
        || has_persistent_compaction
        || skills_enabled
        || has_long_lived_builtin)
        .then_some(call_timeout_duration);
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
    let permissions = match shared_permissions {
        Some(existing) => existing,
        None => Arc::new(match shared_approvals {
            Some(approvals) => tars_governance::PermissionHub::with_shared_approvals(
                current_mode,
                command_rules,
                workspace_rules_backend,
                approvals,
            ),
            None => tars_governance::PermissionHub::with_rules_and_backend(
                current_mode,
                command_rules,
                workspace_rules_backend,
            ),
        }),
    };
    let effective_initial_mode = permissions.get().0;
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
    let activated_tools_for_work = activated_tools.clone();
    let deferred_catalog_for_work = deferred_catalog.clone();
    let deferred_servers_for_work = deferred_mcp_servers.clone();
    let permissions_for_work = permissions.clone();
    let mcp_for_work = scoped_mcp.or_else(|| {
        mcp.as_ref().map(|rt| {
            Arc::new(tars_extensions::mcp::ScopedMcpRuntime::unrestricted(
                rt.clone(),
            ))
        })
    });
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
            tars_context::prelude::SubdirInstructionsProcessor::new(
                root,
                discovered_instruction_dirs.clone(),
            )
        })
        .map(Arc::new);
    let reasoning_effort_slot =
        reasoning_effort_override.unwrap_or_else(|| Arc::new(std::sync::RwLock::new(None)));
    let reasoning_effort_for_work = reasoning_effort_slot.clone();
    let credentials_path_for_web_search = credentials_path;
    let web_search_config_for_work = web_search_config;
    let model_profiles_for_web_search = model_profiles;
    let live_web_search_for_work = live_web_search;
    #[cfg(test)]
    let web_search_backend_for_work = web_search_backend;
    let model_slot_for_work = runtime_model_slot.clone();
    let reminder_runtime = Arc::new(
        tars_context::reminder::ReminderRuntime::from_session_handles(
            effective_initial_mode,
            permissions.clone(),
            definition.workspace_root.clone(),
            discovered_instruction_dirs.clone(),
            runtime_model_slot.clone(),
            reasoning_effort_slot.clone(),
            background_shells_for_reminder
                .map(|shells| shells as Arc<dyn tars_context::ports::RunningShellsReader>),
            background_tasks.map(|tasks| {
                Arc::new(crate::assembly::ActiveTasksAdapter(tasks))
                    as Arc<dyn tars_context::ports::ActiveTasksReader>
            }),
            Some(effective_agent_id),
        ),
    );
    if tool_search_config.mode != tars_kernel::definition::ToolSearchMode::Off {
        reminder_runtime.register_contributor(Arc::new(
            tars_extensions::DeferredToolIndexContributor::new(
                deferred_catalog.clone(),
                activated_tools.clone(),
            ),
        ));
    }
    let reminder_for_work = reminder_runtime.clone();
    let lifecycle_slots = Arc::new(AgentLifecycleSlots::default());
    lifecycle_slots.set_reminder_runtime(reminder_runtime);
    if let Some(runtime) = &compaction {
        lifecycle_slots.set_compaction(runtime.clone());
    } else if let Some(protected) = transient_protected {
        lifecycle_slots.set_protected_inputs(protected);
    }
    let engine = TurnEngine::new_with_tools(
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
            let activated_tools_for_work = activated_tools_for_work.clone();
            let deferred_catalog_for_work = deferred_catalog_for_work.clone();
            let deferred_servers_for_work = deferred_servers_for_work.clone();
            let inbox_for_work = inbox_for_work.clone();
            let reminder_for_work = reminder_for_work.clone();
            let approval_origin_for_work = approval_origin_for_work.clone();
            let extra_tools_for_work = extra_tools_for_work.clone();
            let subdir_instructions_for_work = subdir_instructions_processor.clone();
            let credentials_path_for_work = credentials_path_for_web_search.clone();
            let web_search_config_for_work = web_search_config_for_work.clone();
            let model_profiles_for_work = model_profiles_for_web_search.clone();
            let live_web_search_for_work = live_web_search_for_work.clone();
            #[cfg(test)]
            let web_search_backend_for_work = web_search_backend_for_work.clone();
            let mut options = effective_def
                .run_options()
                .with_processor_data(causa::kernel::ProcessorData::new(view.clone()));
            let runtime_effort = reasoning_effort_for_work
                .read()
                .expect("reasoning_effort lock")
                .clone();
            let work_model_fp = tars_context::reminder::ModelFingerprint::from_definition(
                &effective_def,
                runtime_effort.clone(),
            );
            reminder_for_work.set_work_model_fingerprint(Some(work_model_fp));
            let effective_effort =
                runtime_effort.or_else(|| effective_def.reasoning_effort.clone());
            options.generation.extra_body = effective_def.extra_body.clone();
            tars_kernel::definition::apply_reasoning_effort(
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
                if selected.contains(&tars_kernel::definition::WorkspaceTool::RunCommand) {
                    tools.extend(wt.bind_background_shell_tools(reporter.clone()));
                }
            }
            tools.extend(extra_tools_for_work);
            let recall_tool = compact_for_work.as_ref().map(|runtime| {
                let recall = Arc::new(tars_context::compact::RecallTool::new(
                    runtime.clone(),
                    Arc::new(reporter.clone()),
                    call_timeout_secs,
                ));
                tools.push(recall.clone());
                recall
            });
            if let Some(ce_settings) = code_execution {
                let mut host = tars_extensions::code_execution::SubcallHost::new(
                    ce_settings,
                    code_execution_bindings,
                    workspace_tools.clone(),
                    recall_tool,
                );
                if let Some(mcp_runtime) = &mcp_for_work {
                    host = host.with_extra_provider(mcp_runtime.clone());
                }
                let run_code = Arc::new(tars_extensions::code_execution::RunCodeTool::new(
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
                let load_skill = Arc::new(tars_catalog::skills::LoadSkillTool::new(
                    skill_registry_for_work,
                    loaded_skills_for_work.clone(),
                    Arc::new(reporter.clone()),
                    call_timeout_secs,
                ));
                tools.push(load_skill);
            }
            if ask_user_enabled {
                tools.push(Arc::new(tars_tools::AskUserTool::new(
                    work.clone(),
                    approval_origin_for_work.clone(),
                    permissions_for_work.approvals(),
                    reporter.clone(),
                )));
            }
            let (live_ws_cfg, live_profiles, live_creds_path) = match &live_web_search_for_work {
                Some(slot) => {
                    let guard = slot.read().expect("live web_search lock");
                    (
                        guard.web_search.clone(),
                        guard.model_profiles.clone(),
                        guard.credentials_path.clone(),
                    )
                }
                None => (
                    web_search_config_for_work,
                    model_profiles_for_work,
                    credentials_path_for_work,
                ),
            };
            if let Some(web_search_tool) = super::web_search::bind_web_search_tool(
                &effective_def,
                live_ws_cfg.as_ref(),
                &live_profiles,
                live_creds_path.as_deref(),
                &reporter,
                #[cfg(test)]
                web_search_backend_for_work.as_ref(),
            ) {
                tools.push(web_search_tool);
            }
            let mcp_plan = mcp_for_work.as_ref().map(|mcp| {
                super::tool_search::plan_mcp_sources(
                    mcp,
                    &tool_search_config,
                    effective_def.context_window,
                    &activated_tools_for_work,
                    &deferred_catalog_for_work,
                    &deferred_servers_for_work,
                )
            });
            if mcp_plan.as_ref().is_some_and(|plan| plan.bind_tool_search) {
                tools.push(Arc::new(
                    tars_extensions::ToolSearchTool::new(
                        deferred_catalog_for_work,
                        activated_tools_for_work.clone(),
                    )
                    .with_reporter(Arc::new(reporter.clone())),
                ));
            }
            let mut before: Vec<Arc<dyn ToolBatchProcessor>> = Vec::new();
            let orchestrator = tars_governance::ToolPolicyProcessor::new(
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
                after.push(Arc::new(tars_context::compact::OutputSpillProcessor::new(
                    store.clone(),
                )));
                artifact_store = Some(store);
            }
            if bind_load_skill {
                after.push(Arc::new(
                    tars_catalog::skills::LoadedSkillTrackerProcessor::new(
                        loaded_skills_for_work.clone(),
                    ),
                ));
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
                if let Some(plan) = mcp_plan {
                    for source in plan.sources {
                        executor.register_dynamic(source).map_err(|error| {
                            Box::new(error) as Box<dyn std::error::Error + Send + Sync>
                        })?;
                    }
                }
                let mut options = options;
                if let Some(runtime) = compact_for_work {
                    let mut preparer = CompactionPreparer::new(runtime, reporter_for_compaction)
                        .with_loaded_skills(loaded_skills_for_work)
                        .with_activated_tools(activated_tools_for_work)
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
                    .with_activated_tools(activated_tools_for_work)
                    .with_reminder(reminder_for_work);
                    if let Some(inbox) = inbox_for_work {
                        preparer = preparer.with_inbox(inbox);
                    }
                    options = options.with_preparer(Arc::new(preparer));
                } else {
                    let mut preparer = ReminderPreparer::new(reminder_for_work)
                        .with_loaded_skills(loaded_skills_for_work)
                        .with_activated_tools(activated_tools_for_work);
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
        {
            #[cfg_attr(not(test), allow(unused_mut))]
            let mut cfg = definition.session_config();
            #[cfg(test)]
            if let Some(work_timeout) = test_work_timeout {
                cfg.work_timeout = Some(work_timeout);
            }
            cfg
        },
    )
    .allow_builtin_repair()
    .with_lifecycle_hook(lifecycle_slots.clone())
    .with_preview_reset_slot(preview_reset_slot)
    .with_usage(usage_hub);

    let resources = AssembledAgentResources {
        lifecycle_slots,
        mcp,
        command_status,
        command_runtime: command_runtime_for_session,
        loaded_skills,
        activated_tools,
        deferred_mcp_servers,
        reasoning_effort_override: reasoning_effort_slot,
        usage_tracker: Some(usage),
        approval_origin_slot: Some(approval_origin_slot),
        workspace_tools: tools_for_session,
        #[cfg(test)]
        test_before_processors: test_processors,
        #[cfg(test)]
        test_after_prepare_hook,
    };

    Ok(AssembledSession {
        engine,
        resources,
        permissions,
        runtime_model_slot,
    })
}
