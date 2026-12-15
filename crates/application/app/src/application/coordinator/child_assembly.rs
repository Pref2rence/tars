use super::port_impl::EntryCollaborationBackend;
use super::state::*;
use crate::application::agent::{AgentAssemblyParams, assemble_agent};
use crate::application::entry::Entry;
use std::sync::Arc;
use tars_execution::session::ConversationId;
use tars_governance::{ApprovalOrigin, CommandRuleSet};
use tars_kernel::definition::permission_mode_rank;
use tars_kernel::policy::PermissionMode;

impl SessionCoordinator {
    pub(super) async fn lazy_assemble_child(
        &self,
        entry: &Arc<Entry>,
        agent_id: &str,
        operation_id: &str,
    ) -> Result<(), String> {
        let (
            definition,
            agent_name,
            context,
            history,
            usage,
            inbox,
            derived_permissions,
            effective_mode,
            scoped_mcp,
            can_delegate,
            active_op_slot,
            media_vault,
        ) = {
            let state = self.state.lock().expect("coord lock");
            let (entry_permissions, entry_mcp) = state
                .agents
                .get(&self.entry_agent_id)
                .map(|root| {
                    (
                        root.permissions.clone(),
                        root.resources.as_ref().and_then(|r| r.mcp()),
                    )
                })
                .unwrap_or((None, None));
            let entry_mode = entry_permissions
                .as_ref()
                .map(|p| p.get().0)
                .unwrap_or(PermissionMode::Ask);
            let unit = state
                .agents
                .get(agent_id)
                .ok_or_else(|| format!("unknown agent {agent_id}"))?;
            let def = unit.descriptor.definition.clone();
            let child_ceiling = def.initial_permission_mode();
            let derived_permissions = entry_permissions
                .as_ref()
                .map(|root_hub| Arc::new(root_hub.derive_child(child_ceiling)));
            let mode = match &derived_permissions {
                Some(perms) => perms.get().0,
                None if permission_mode_rank(child_ceiling) <= permission_mode_rank(entry_mode) => {
                    child_ceiling
                }
                None => entry_mode,
            };
            let scoped_mcp = if self.host.options.connect_mcp_servers {
                entry_mcp.map(|root_mcp| {
                    Arc::new(tars_extensions::mcp::ScopedMcpRuntime::new(
                        root_mcp,
                        unit.mcp_scope.clone(),
                    ))
                })
            } else {
                None
            };
            let can_delegate =
                unit.depth < state.config.max_delegation_depth && def.prelude.agents_enabled;
            (
                def,
                unit.descriptor.name.clone(),
                unit.context.clone(),
                unit.history.clone(),
                unit.usage,
                unit.inbox.clone(),
                derived_permissions,
                mode,
                scoped_mcp,
                can_delegate,
                unit.active_op_slot.clone(),
                unit.media_vault.clone(),
            )
        };

        let extra_tools = if can_delegate {
            tars_execution::collaboration::collaboration_tools(
                tars_execution::collaboration::CollaborationContext::for_child(
                    Arc::new(EntryCollaborationBackend::new(self.entry.clone())),
                    agent_id.to_owned(),
                    active_op_slot,
                ),
            )
        } else {
            Vec::new()
        };

        let conv_id: ConversationId = self.session_id.clone().into();
        let ask_user_enabled = self.agent_permits_ask_user(entry, agent_id);
        let approval_origin = ApprovalOrigin::new(agent_id, &agent_name, operation_id);
        match assemble_agent(AgentAssemblyParams {
            host: &self.host,
            definition: &definition,
            conversation_id: conv_id,
            agent_id: agent_id.to_owned(),
            agent_name,
            context,
            current_mode: effective_mode,
            persistent: self.persistent,
            allow_unavailable_command: true,
            take_test_command_sandbox: false,
            use_agent_gateway_override: true,
            history,
            auto_compact: None,
            compact_threshold: None,
            usage: Some(usage),
            prompt_anchor: None,
            reasoning_effort: None,
            model_override: None,
            skill_registry: Some(entry.skill_registry.clone()),
            command_rules: CommandRuleSet::new(),
            workspace_rules_backend: None,
            permissions: derived_permissions,
            approval_origin: Some(approval_origin),
            inbox,
            shared_approvals: self.approvals.clone(),
            mcp: None,
            scoped_mcp,
            extra_tools,
            media_vault,
            discovered_instruction_dirs: entry.discovered_instruction_dirs.clone(),
            background_shells: self.background_shells.clone(),
            background_tasks: self.background_tasks.clone(),
            ask_user_enabled,
        }) {
            Ok(assembled) => {
                let mut state = self.state.lock().expect("coord lock");
                if let Some(unit) = state.agents.get_mut(agent_id) {
                    unit.attach_assembled(assembled);
                }
                Ok(())
            }
            Err(err) => {
                let msg = err.to_string();
                let mut state = self.state.lock().expect("coord lock");
                if let Some(unit) = state.agents.get_mut(agent_id) {
                    unit.assembly_error = Some(msg.clone());
                }
                Err(msg)
            }
        }
    }
}
