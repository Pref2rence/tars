mod workspace_loads;

use super::coordinator::{RestoredOperations, SessionCoordinator};
use super::entry::Entry;
use super::host::HostInner;
use super::saving;
use super::types::*;
use crate::application::agent::{AgentAssemblyParams, AgentDescriptor, AgentUnit, assemble_agent};
use std::collections::HashMap;
use std::sync::Arc;
use tars_execution::events::{
    AgentInteraction, BackgroundTaskRegistry, DEFAULT_NOTIFICATION_INLINE_MAX_BYTES,
    InboxDrainHandle,
};
use tars_governance::ApprovalsHub;
use tars_store_sqlite::{PreparedCommit, SavedSessionRecord};
use workspace_loads::{load_command_rules, load_workspace_agents, load_workspace_mcp, start_mcp};

pub(super) async fn initialize(
    host: &Arc<HostInner>,
    entry: &Arc<Entry>,
) -> Result<(), ApplicationError> {
    let (prepared, persistent) = {
        let state = entry.lock();
        if state.prepared.is_some() {
            entry.cloned_snapshot();
        }
        (state.prepared.clone(), state.persistent)
    };
    let (
        record,
        restored_agents,
        decoded_children,
        restored_operations,
        restored_pending_events,
        checkpoint_prefix_end,
        restored_child_vaults,
    ) = if persistent {
        let store = host
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let id = entry.target.conversation_id.as_str().to_owned();
        let store_root = store.root().to_owned();
        let writer = Arc::new(saving::io(host, move || store.acquire_writer(&id)).await?);
        entry.lock().writer = Some(writer.clone());
        let writer_for_read = writer.clone();
        let record = saving::io(host, move || writer_for_read.read_latest()).await?;
        let (restored_agents, restored_operations, restored_pending_events, checkpoint_prefix_end) =
            if record.is_some() {
                let now_ms = tars_kernel::time::current_time_ms();
                let writer_for_reconcile = writer.clone();
                #[cfg(all(test, unix))]
                let reconcile_start = std::time::Instant::now();
                let recovery = saving::io(host, move || {
                    writer_for_reconcile.reconcile_on_reopen(now_ms)
                })
                .await?;
                #[cfg(all(test, unix))]
                super::measurements::long_session::RECONCILE.store(
                    reconcile_start.elapsed().as_nanos() as u64,
                    std::sync::atomic::Ordering::Relaxed,
                );
                let store = host
                    .store
                    .clone()
                    .ok_or(ApplicationError::StoreUnavailable)?;
                let id = entry.target.conversation_id.as_str().to_owned();
                let writer_for_checkpoints = writer.clone();
                saving::io(host, move || {
                    #[cfg(all(test, unix))]
                    let timer = std::time::Instant::now();
                    let operations = if recovery.has_operations {
                        RestoredOperations::load(&writer_for_checkpoints)?
                    } else {
                        RestoredOperations::default()
                    };
                    #[cfg(all(test, unix))]
                    super::measurements::long_session::READ.store(
                        timer.elapsed().as_nanos() as u64,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    let pending = store.pending_inbox_by_agent(&id)?;
                    let agents =
                        writer_for_checkpoints.reopen_children(|id| pending.contains_key(id))?;
                    let checkpoints = writer_for_checkpoints.latest_checkpoint_turn(&id)?;
                    Ok((agents, operations, pending, checkpoints))
                })
                .await?
            } else {
                (
                    Vec::new(),
                    RestoredOperations::default(),
                    HashMap::new(),
                    None,
                )
            };
        let media_vault = entry.media_vault.clone();
        let writer_for_media = writer.clone();
        let eager_children: std::collections::HashSet<String> =
            restored_pending_events.keys().cloned().collect();
        let (record, restored_agents, decoded_children, restored_child_vaults) =
            saving::io(host, move || {
                let map_media_err = |err: tars_context::media::MediaError| {
                    tars_store_sqlite::StoreError::References(Arc::new(
                        crate::material::MaterialError::ReferenceUnavailable {
                            block_id: causa::kernel::BlockId::new(uuid::Uuid::nil()),
                            source: std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                err.to_string(),
                            ),
                        },
                    ))
                };
                let mut child_vaults = HashMap::new();
                let mut decoded_children = tars_store_sqlite::DecodedChildMap::new();
                if let Some(rec) = &record {
                    decoded_children = writer_for_media.restore_session_media_and_children(
                        rec,
                        &restored_agents,
                        |agent| eager_children.contains(agent),
                        |agent, blobs, archived| {
                            let vault = if agent == rec.conversation_id {
                                &media_vault
                            } else {
                                child_vaults.entry(agent.to_owned()).or_insert_with(|| {
                                    Arc::new(tars_context::media::MediaVault::new())
                                })
                            };
                            if !archived.is_empty() {
                                let repo =
                                    Arc::new(tars_store_sqlite::SqliteMediaBlobRepository::new(
                                        &store_root,
                                        &rec.conversation_id,
                                        agent,
                                    ));
                                for (key, size) in archived {
                                    vault
                                        .register_archived(&key, size, repo.clone())
                                        .map_err(map_media_err)?;
                                }
                            }
                            for (reference, bytes) in blobs {
                                vault
                                    .load_verified_blob(&reference, bytes)
                                    .map_err(map_media_err)?;
                            }
                            Ok(())
                        },
                    )?;
                }
                Ok((record, restored_agents, decoded_children, child_vaults))
            })
            .await?;
        (
            record,
            restored_agents,
            decoded_children,
            restored_operations,
            restored_pending_events,
            checkpoint_prefix_end,
            restored_child_vaults,
        )
    } else {
        (
            None,
            Vec::new(),
            tars_store_sqlite::DecodedChildMap::new(),
            RestoredOperations::default(),
            HashMap::new(),
            None,
            HashMap::new(),
        )
    };
    let (
        definition,
        context,
        revision,
        current_mode,
        mut open_report,
        history,
        auto_compact,
        compact_threshold,
        reasoning_effort,
        model_override,
        usage,
        prompt_anchor,
        saved,
    ) = match &prepared {
        Some(prepared) => {
            if record.is_some() {
                return Err(ApplicationError::CreationConflict);
            }
            entry.cloned_snapshot();
            let mut definition = prepared.definition.clone();
            if definition.permission_mode == Some(tars_governance::PermissionMode::Ask) {
                definition.permission_mode = None;
            }
            for (reference, bytes) in &prepared.media_blobs {
                entry
                    .media_vault
                    .load_verified_blob(reference, bytes.clone())?;
            }
            for reference in
                tars_context::media::collect_context_managed_media_refs(&prepared.context)
            {
                if !entry.media_vault.contains(&reference) {
                    return Err(tars_context::media::MediaError::MissingMedia { reference }.into());
                }
            }
            let initial = definition.initial_permission_mode();
            (
                definition,
                prepared.context.clone(),
                None,
                initial,
                OpenReport::default(),
                Vec::new(),
                None,
                None,
                None,
                None,
                None,
                None,
                tars_store_sqlite::RecordMetadata::unsaved(entry.target.conversation_id.as_str()),
            )
        }
        None => {
            let record = record.ok_or(ApplicationError::NotFound)?;
            let initial_mode = record.definition.initial_permission_mode();
            let mut mode = record.permission_mode.unwrap_or(initial_mode);
            let permission_downgraded = record.permission_mode
                == Some(tars_governance::PermissionMode::FullAccess)
                && initial_mode != tars_governance::PermissionMode::FullAccess;
            if permission_downgraded {
                mode = tars_governance::PermissionMode::Ask;
            }
            let usage = record.session_usage();
            let prompt_anchor = record.prompt_anchor();
            let saved = tars_store_sqlite::RecordMetadata::of(&record);
            (
                record.definition,
                record.context,
                Some(record.revision),
                mode,
                OpenReport {
                    permission_downgraded,
                    ..OpenReport::default()
                },
                record.history,
                record.auto_compact,
                record.compact_threshold,
                record.reasoning_effort,
                record.model_override,
                Some(usage),
                prompt_anchor,
                saved,
            )
        }
    };
    definition.validate()?;
    *entry
        .discovered_instruction_dirs
        .lock()
        .expect("discovered instruction dirs lock") =
        tars_context::prelude::extract_discovered_instruction_dirs_from_context(
            context.blocks(),
            definition.workspace_root.as_deref(),
        );
    let loaded_rules = load_command_rules(host, &definition).await?;
    open_report.workspace_rules = loaded_rules.report;
    let workspace_rules_snapshot = loaded_rules.snapshot;
    let command_rules = loaded_rules.rule_set;
    let workspace_rules_backend = loaded_rules.backend;
    let loaded_agents = load_workspace_agents(host, &definition).await?;
    open_report.workspace_agents = loaded_agents.report;
    let workspace_agents_snapshot = loaded_agents.snapshot;
    let trusted_workspace_agents = loaded_agents.trusted_presets;
    let loaded_workspace_mcp = load_workspace_mcp(host, &definition).await?;
    open_report.workspace_mcp = loaded_workspace_mcp.report;
    let pending_workspace_mcp_prompt = loaded_workspace_mcp.prompt;
    let workspace_mcp_snapshot = loaded_workspace_mcp.snapshot;
    let trusted_workspace_mcp_servers = loaded_workspace_mcp.trusted_servers;
    let initial_agent_registry = if definition.prelude.agents_enabled {
        let cfg_dir = definition.prelude.config_dir.clone();
        let agent_dirs = definition.prelude.agent_dirs.clone();
        let ws_presets = trusted_workspace_agents.clone();
        saving::io_semaphore(&host.io, move || {
            Ok::<_, ApplicationError>(
                tars_catalog::agents::AgentDiscovery::discover(
                    cfg_dir.as_deref(),
                    &agent_dirs,
                    &ws_presets,
                )
                .registry,
            )
        })
        .await?
    } else {
        tars_catalog::agents::AgentRegistry::new()
    };
    *entry.agent_registry.write().expect("agent registry lock") = initial_agent_registry;
    let pending = if persistent && let Some(prepared) = &prepared {
        entry.cloned_snapshot();
        let (title, updated_at_ms) = saved.next(&context, 0);
        let record = SavedSessionRecord::new(
            entry.target.conversation_id.as_str().to_owned(),
            prepared.commit_id.clone(),
            None,
            definition.clone(),
            context.clone(),
            definition.permission_mode,
            title,
            updated_at_ms,
        )?;
        Some(Arc::new(PreparedCommit::new(None, record)?))
    } else {
        None
    };
    #[cfg(test)]
    let fixture = host.assemble.lock().expect("test fixture").clone();
    // A test fixture injects its own Session and never starts servers.
    #[cfg(test)]
    let connect = fixture.is_none() && host.options.connect_mcp_servers;
    #[cfg(not(test))]
    let connect = host.options.connect_mcp_servers;
    let mcp = if connect {
        start_mcp(&definition, trusted_workspace_mcp_servers).await?
    } else {
        None
    };
    let entry_id = entry.target.conversation_id.as_str().to_owned();
    let entry_pending_events = restored_pending_events
        .get(&entry_id)
        .cloned()
        .unwrap_or_default();
    let entry_inbox = Arc::new(InboxDrainHandle::with_initial(
        entry_pending_events.clone(),
        DEFAULT_NOTIFICATION_INLINE_MAX_BYTES,
    ));
    let initial_skill_registry = match prepared.as_ref().and_then(|p| p.skill_registry.clone()) {
        Some(registry) => registry,
        None if definition.prelude.skills_enabled => {
            let dirs = definition.prelude.skill_dirs.clone();
            let ws = definition.workspace_root.clone();
            let include_ws = definition.prelude.include_workspace_skills;
            saving::io_semaphore(&host.io, move || {
                Ok::<_, ApplicationError>(
                    tars_catalog::skills::SkillDiscovery::discover(
                        &dirs,
                        ws.as_deref(),
                        include_ws,
                    )
                    .registry,
                )
            })
            .await?
        }
        None => tars_catalog::skills::SkillRegistry::new(),
    };
    *entry.skill_registry.write().expect("skill registry lock") = initial_skill_registry;
    let shared_approvals = Arc::new(ApprovalsHub::new());
    let extra_tools = if definition.prelude.agents_enabled {
        tars_execution::collaboration::collaboration_tools(
            tars_execution::collaboration::CollaborationContext::for_entry(
                Arc::new(
                    crate::application::coordinator::EntryCollaborationBackend::new(
                        Arc::downgrade(entry),
                    ),
                ),
                entry_id.clone(),
            ),
        )
    } else {
        Vec::new()
    };
    let background_tasks = Arc::new(BackgroundTaskRegistry::new());

    let created_at_ms =
        tars_kernel::time::created_at_from_id(&entry_id).unwrap_or(saved.updated_at_ms);
    let entry_descriptor = AgentDescriptor {
        agent_id: entry_id.clone(),
        name: "main".to_owned(),
        preset_name: None,
        interaction: AgentInteraction::Reusable,
        definition: definition.clone(),
        role_prompt: None,
        created_at_ms,
    };
    let store_root = persistent
        .then(|| host.store.as_ref().map(|s| s.root().to_path_buf()))
        .flatten();
    let mut entry_unit = AgentUnit::new(
        &entry_id,
        entry_descriptor,
        0,
        revision.unwrap_or(0),
        causa::kernel::Context::default(),
        Vec::new(),
        tars_execution::usage::SessionUsage::default(),
        entry_pending_events,
        0,
        store_root.as_deref(),
    );
    entry_unit.inbox = entry_inbox.clone();
    entry_unit.media_vault = entry.media_vault.clone();
    entry_unit.mcp_scope = tars_extensions::mcp::McpServerScope::unrestricted();

    #[cfg(test)]
    if let Some(assemble) = fixture {
        let engine = assemble(&definition, entry.target.conversation_id.clone(), context)?;
        entry_unit.attach_engine_only(engine);
    } else {
        let mcp_for_cleanup = mcp.clone();
        match assemble_agent(AgentAssemblyParams {
            host,
            definition: &definition,
            conversation_id: entry.target.conversation_id.clone(),
            agent_id: entry_id.clone(),
            agent_name: "main".to_owned(),
            context,
            current_mode,
            persistent,
            // Creating must fail closed without a backend; reopening may keep
            // the saved command tool and reject each call at runtime.
            allow_unavailable_command: prepared.is_none(),
            take_test_command_sandbox: true,
            use_agent_gateway_override: false,
            history,
            auto_compact,
            compact_threshold,
            usage,
            prompt_anchor,
            reasoning_effort: reasoning_effort.clone(),
            model_override: model_override.clone(),
            skill_registry: Some(entry.skill_registry.clone()),
            command_rules,
            workspace_rules_backend: workspace_rules_backend.clone(),
            permissions: None,
            approval_origin: None,
            inbox: entry_inbox,
            shared_approvals: shared_approvals.clone(),
            mcp,
            scoped_mcp: None,
            extra_tools,
            media_vault: entry.media_vault.clone(),
            discovered_instruction_dirs: entry.discovered_instruction_dirs.clone(),
            background_shells: entry.background_shells.clone(),
            background_tasks: background_tasks.clone(),
            ask_user_enabled: host.options.ask_user_enabled,
        }) {
            Ok(assembled) => entry_unit.attach_assembled(assembled),
            Err(error) => {
                if let Some(mcp) = mcp_for_cleanup {
                    mcp.close().await;
                }
                return Err(ApplicationError::Assembly(error));
            }
        }
    }
    #[cfg(not(test))]
    {
        let mcp_for_cleanup = mcp.clone();
        match assemble_agent(AgentAssemblyParams {
            host,
            definition: &definition,
            conversation_id: entry.target.conversation_id.clone(),
            agent_id: entry_id.clone(),
            agent_name: "main".to_owned(),
            context,
            current_mode,
            persistent,
            allow_unavailable_command: prepared.is_none(),
            take_test_command_sandbox: true,
            use_agent_gateway_override: false,
            history,
            auto_compact,
            compact_threshold,
            usage,
            prompt_anchor,
            reasoning_effort: reasoning_effort.clone(),
            model_override: model_override.clone(),
            skill_registry: Some(entry.skill_registry.clone()),
            command_rules,
            workspace_rules_backend: workspace_rules_backend.clone(),
            permissions: None,
            approval_origin: None,
            inbox: entry_inbox,
            shared_approvals: shared_approvals.clone(),
            mcp,
            scoped_mcp: None,
            extra_tools,
            media_vault: entry.media_vault.clone(),
            discovered_instruction_dirs: entry.discovered_instruction_dirs.clone(),
            background_shells: entry.background_shells.clone(),
            background_tasks: background_tasks.clone(),
            ask_user_enabled: host.options.ask_user_enabled,
        }) {
            Ok(assembled) => entry_unit.attach_assembled(assembled),
            Err(error) => {
                if let Some(mcp) = mcp_for_cleanup {
                    mcp.close().await;
                }
                return Err(ApplicationError::Assembly(error));
            }
        }
    }
    if let Some(reminder) = entry_unit
        .resources
        .as_ref()
        .and_then(|r| r.reminder_runtime())
    {
        reminder.attach_background_tasks(Arc::new(crate::assembly::ActiveTasksAdapter(
            background_tasks.clone(),
        )));
    }

    #[cfg(all(test, unix))]
    let timer = std::time::Instant::now();
    let coordinator = SessionCoordinator::new(
        entry_id,
        host.options.coordinator.clone(),
        persistent,
        host.clone(),
        Arc::downgrade(entry),
        shared_approvals,
        background_tasks,
        entry.writer_gate.clone(),
        entry.background_shells.clone(),
        entry_unit,
        restored_agents,
        decoded_children,
        restored_child_vaults,
        restored_operations,
        restored_pending_events,
    );
    #[cfg(all(test, unix))]
    super::measurements::long_session::BUILD.store(
        timer.elapsed().as_nanos() as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
    let _ = entry.coordinator.set(coordinator.clone());
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        coordinator.start_scheduler(&runtime);
    }

    let mut state = entry.lock();
    let effective_def = definition.with_model_override(model_override.as_ref());
    state.definition = Some(definition);
    state.revision = revision;
    state.pending = pending;
    state.open_report = open_report;
    state.workspace_rules_snapshot = workspace_rules_snapshot;
    state.workspace_agents_snapshot = workspace_agents_snapshot;
    state.trusted_workspace_agents = trusted_workspace_agents;
    state.pending_workspace_mcp_prompt = pending_workspace_mcp_prompt;
    state.workspace_mcp_snapshot = workspace_mcp_snapshot;
    state.saved = saved;
    state.checkpoint_prefix_end = checkpoint_prefix_end;
    state.saved_effective_mode = Some(current_mode);
    state.saved_compaction_settings = Some((
        auto_compact.unwrap_or(effective_def.auto_compact),
        compact_threshold.unwrap_or(effective_def.compact_threshold),
    ));
    state.saved_reasoning_effort = Some(reasoning_effort.or(effective_def.reasoning_effort));
    state.saved_model_override = Some(model_override);
    if state.closing.is_some() {
        if let Some(handle) = entry.root_handle() {
            handle.begin_shutdown();
        }
        coordinator.begin_session_shutdown();
    }
    if state.pending.is_some() {
        state.save_requested = state.closing != Some(ClosePolicy::DiscardLocal);
    } else {
        state.initialized = true;
        if state.closing.is_none() {
            state.lifecycle = Lifecycle::Open;
        }
        state.save = match revision {
            Some(revision) => SaveStatus::Saved {
                revision,
                material_version: entry.version(&state),
            },
            None => SaveStatus::NotTracked,
        };
    }
    let is_open = state.lifecycle == Lifecycle::Open;
    drop(state);
    if is_open {
        coordinator.publish_lifecycle(Lifecycle::Open);
    }
    entry.changed();
    Ok(())
}
