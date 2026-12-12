use super::port_impl::EntryCollaborationBackend;
use super::state::*;
use crate::application::entry::Entry;
use crate::assembly::{SessionResources, assemble};
use crate::definition::permission_mode_rank;
use crate::permission::ApprovalOrigin;
use crate::policy::PermissionMode;
use crate::session::ConversationId;
use std::sync::Arc;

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
            let entry_state = entry.lock();
            let entry_permissions = entry_state.permissions.clone();
            let entry_mcp = entry_state.owner.as_ref().and_then(|owner| owner.mcp());
            let entry_mode = entry_permissions
                .as_ref()
                .map(|p| p.get().0)
                .unwrap_or(PermissionMode::Ask);
            let state = self.state.lock().expect("coord lock");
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
                    Arc::new(crate::mcp::ScopedMcpRuntime::new(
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

        let storage = self.host.store.as_ref().map(|s| s.root().to_path_buf());
        let mut resources = SessionResources::new(self.host.tool_resources.clone())
            .with_agent_id(agent_id.to_owned())
            .with_inbox(inbox)
            .with_approval_origin(ApprovalOrigin::new(agent_id, &agent_name, operation_id))
            .with_shared_approvals(self.approvals.clone())
            .with_background_shells(self.background_shells.clone())
            .with_background_tasks(self.background_tasks.clone())
            .with_storage(storage)
            .with_credentials_path(self.host.credentials_path())
            .with_compaction(history, None, None)
            .with_usage(Some(usage))
            .with_media_vault(media_vault.clone())
            .with_ask_user_enabled(self.agent_permits_ask_user(entry, agent_id))
            .persistent(self.persistent);
        if let Some(perms) = derived_permissions {
            resources = resources.with_permissions(perms);
        }
        if let Some(mcp_view) = scoped_mcp {
            resources = resources.with_scoped_mcp(mcp_view);
        }
        if let Some(tools) = self.host.external_tools.clone() {
            resources = resources.with_external_tools(tools);
        }
        if let Some(sandbox) = self.host.shared_sandbox.clone() {
            resources = resources.with_shared_sandbox(sandbox);
        }
        if can_delegate {
            let extra = crate::collaboration::collaboration_tools(
                crate::collaboration::CollaborationContext::for_child(
                    Arc::new(EntryCollaborationBackend::new(self.entry.clone())),
                    agent_id.to_owned(),
                    active_op_slot,
                ),
            );
            resources = resources.with_extra_tools(extra);
        }
        #[cfg(test)]
        {
            let per_agent_gw = self
                .host
                .agent_gateway_override
                .lock()
                .expect("test agent gateway")
                .as_ref()
                .and_then(|f| f(&agent_name, &definition));
            let gw = per_agent_gw.or_else(|| {
                self.host
                    .gateway_override
                    .lock()
                    .expect("test gateway")
                    .clone()
            });
            if let Some(gw) = gw {
                resources = resources.with_test_gateway(gw);
            }
        }

        let conv_id: ConversationId = self.session_id.clone().into();
        match assemble(
            &definition,
            conv_id,
            context,
            resources,
            effective_mode,
            None,
            true,
        ) {
            Ok(assembled) => {
                let history_store = assembled.session.compaction().and_then(|c| c.history());
                if let Some(ref hs) = history_store {
                    media_vault.bind_history_store(hs.clone());
                }
                let mut state = self.state.lock().expect("coord lock");
                if let Some(unit) = state.agents.get_mut(agent_id) {
                    if let Some(hs) = history_store {
                        unit.history_store = Some(hs);
                    }
                    unit.handle = Some(assembled.session.handle());
                    unit.owner = Some(assembled.session);
                    unit.permissions = Some(assembled.permissions);
                    unit.assembly_error = None;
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
