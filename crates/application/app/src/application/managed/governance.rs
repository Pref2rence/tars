use super::super::saving;
use super::super::types::*;
use super::ManagedSession;
use tars_governance::PermissionMode;

impl ManagedSession {
    /// Snapshot of the instance's MCP servers, in definition order.
    ///
    /// Returns an empty list for instances without an MCP runtime and for an
    /// instance whose session is already closed.
    pub fn mcp_status(&self) -> Vec<tars_extensions::mcp::McpServerStatus> {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| {
                unit.resources
                    .as_ref()
                    .map_or_else(Vec::new, |r| r.mcp_status())
            })
            .unwrap_or_default()
    }

    /// Configured IDs of MCP servers currently deferred behind `tool_search` on the root agent.
    pub fn deferred_mcp_servers(&self) -> Vec<String> {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| {
                unit.resources
                    .as_ref()
                    .map_or_else(Vec::new, |r| r.deferred_mcp_servers())
            })
            .unwrap_or_default()
    }

    /// Reconnect one configured or trusted workspace MCP server in this open session
    /// without mutating the persisted [`tars_kernel::definition::SessionDefinition`].
    pub async fn reconnect_mcp(
        &self,
        server_id: &str,
    ) -> Result<tars_extensions::mcp::McpServerStatus, ApplicationError> {
        let (mcp, workspace_root) = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing {
                return Err(ApplicationError::Closing);
            }
            let mcp = self
                .entry
                .with_root_unit(|unit| {
                    if unit.engine.is_none() {
                        return Err(ApplicationError::InstanceGone);
                    }
                    unit.resources
                        .as_ref()
                        .and_then(|r| r.mcp())
                        .ok_or_else(|| {
                            ApplicationError::Mcp(
                                "MCP runtime is not available for this session".into(),
                            )
                        })
                })
                .ok_or(ApplicationError::InstanceGone)??;
            let workspace_root = state
                .definition
                .as_ref()
                .and_then(|def| def.workspace_root.clone());
            (mcp, workspace_root)
        };
        mcp.reconnect(server_id, workspace_root.as_deref())
            .await
            .map_err(ApplicationError::Mcp)
    }

    /// Enable or disable one MCP server for the remainder of this open session
    /// without mutating the persisted [`tars_kernel::definition::SessionDefinition`].
    pub async fn set_mcp_enabled(
        &self,
        server_id: &str,
        enabled: bool,
    ) -> Result<tars_extensions::mcp::McpServerStatus, ApplicationError> {
        let (mcp, workspace_root) = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing {
                return Err(ApplicationError::Closing);
            }
            let mcp = self
                .entry
                .with_root_unit(|unit| {
                    if unit.engine.is_none() {
                        return Err(ApplicationError::InstanceGone);
                    }
                    unit.resources
                        .as_ref()
                        .and_then(|r| r.mcp())
                        .ok_or_else(|| {
                            ApplicationError::Mcp(
                                "MCP runtime is not available for this session".into(),
                            )
                        })
                })
                .ok_or(ApplicationError::InstanceGone)??;
            let workspace_root = state
                .definition
                .as_ref()
                .and_then(|def| def.workspace_root.clone());
            (mcp, workspace_root)
        };
        mcp.set_enabled(server_id, enabled, workspace_root.as_deref())
            .await
            .map_err(ApplicationError::Mcp)
    }

    /// The probed command sandbox for this instance, captured when it opened.
    ///
    /// Returns `None` for instances without the command tool, for an instance
    /// whose session is already closed, and for test fixtures. The status is
    /// frozen at assembly; it does not change while the instance stays open.
    pub fn command_status(&self) -> Option<tars_sandbox::SandboxStatus> {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.command_status()))
            .flatten()
    }

    /// Change the instance's active permission mode, incrementing revision on actual change.
    ///
    /// If the session is closing, this returns `Err(ApplicationError::Closing)`.
    /// If the session is already closed, this returns `Err(ApplicationError::Closed)`.
    /// For instances assembled without permission state (such as test fixtures),
    /// this returns `Err(ApplicationError::PermissionUnavailable)`.
    ///
    /// When switching modes in an idle persistent session, a save operation is initiated.
    /// If active work or another save is in progress, the latest mode will be included in the
    /// subsequent save.
    pub fn set_permission_mode(
        &self,
        mode: PermissionMode,
    ) -> Result<(PermissionMode, u64), ApplicationError> {
        let mut state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        let (prev_mode, new_mode, rev, has_active_work) = self
            .entry
            .with_root_unit(|unit| {
                if unit.engine.is_none() {
                    return Err(ApplicationError::InstanceGone);
                }
                if state.forking > 0 {
                    return Err(ApplicationError::ForkNotReady(
                        "session is currently being forked".into(),
                    ));
                }
                let permissions = unit
                    .permissions
                    .as_ref()
                    .ok_or(ApplicationError::PermissionUnavailable)?;
                let prev_mode = permissions.get().0;
                let (new_mode, rev) = permissions.set(mode);
                Ok((prev_mode, new_mode, rev, unit.active_work.is_some()))
            })
            .ok_or(ApplicationError::InstanceGone)??;
        if prev_mode != new_mode
            && state.persistent
            && !has_active_work
            && !state.has_pending_root_snapshot()
            && !state.compacting
            && !matches!(state.save, SaveStatus::SaveBlocked { .. })
            && state.lifecycle == Lifecycle::Open
        {
            saving::prepare(&self.entry, &mut state)?;
            self.entry.notify();
        }
        Ok((new_mode, rev))
    }

    /// Connect the instance's approval channel receiver.
    ///
    /// At most one receiver is connected at any time; calling this again replaces
    /// any previously connected receiver. For instances assembled without permission
    /// state (such as test fixtures), this returns an immediately closed receiver.
    pub fn connect_approvals(&self) -> tars_governance::ApprovalReceiver {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| unit.permissions.as_ref().map(|p| p.connect_approvals()))
            .flatten()
            .unwrap_or_else(|| {
                let (_, rx) = tokio::sync::mpsc::channel(1);
                rx
            })
    }

    /// Connect the instance's clarification channel receiver for `ask_user` prompts.
    ///
    /// At most one receiver is connected at any time; calling this again replaces
    /// any previously connected receiver. For instances assembled without permission
    /// state (such as test fixtures), this returns an immediately closed receiver.
    pub fn connect_clarifications(&self) -> tars_governance::ClarificationReceiver {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| {
                unit.permissions
                    .as_ref()
                    .map(|p| p.connect_clarifications())
            })
            .flatten()
            .unwrap_or_else(|| {
                let (_, rx) = tokio::sync::mpsc::channel(1);
                rx
            })
    }

    /// Whether the workspace `.tars/permissions.toml` file is trusted (also `true`
    /// when no workspace or no workspace rules file is present).
    pub fn workspace_rules_trusted(&self) -> bool {
        self.entry.lock().open_report.workspace_rules.trusted
    }

    /// Whether workspace `.tars/agents/*.md` presets are trusted (also `true`
    /// when no workspace or no workspace agent files are present).
    pub fn workspace_agents_trusted(&self) -> bool {
        self.entry.lock().open_report.workspace_agents.trusted
    }

    /// Whether workspace `<workspace_root>/.tars/mcp.json` is trusted (also `true`
    /// when no workspace or no `.tars/mcp.json` is present).
    pub fn workspace_mcp_trusted(&self) -> bool {
        self.entry.lock().open_report.workspace_mcp.trusted
    }

    /// Whether workspace `<workspace_root>/.tars/workspace.toml` is trusted (also `true`
    /// when no workspace or no `.tars/workspace.toml` is present).
    pub fn workspace_config_trusted(&self) -> bool {
        self.entry.lock().open_report.workspace_config.trusted
    }

    /// Pending workspace `.tars/mcp.json` trust prompt captured when this session opened, if any.
    pub fn pending_workspace_mcp_trust(
        &self,
    ) -> Option<tars_extensions::mcp::WorkspaceMcpTrustPrompt> {
        self.entry.lock().pending_workspace_mcp_prompt.clone()
    }

    /// Point-in-time snapshot of the currently active trusted [`tars_catalog::agents::AgentRegistry`].
    pub fn agent_registry_snapshot(&self) -> tars_catalog::agents::AgentRegistry {
        self.entry
            .agent_registry
            .read()
            .expect("agent registry lock")
            .clone()
    }

    /// Snapshot of the currently active three-layer command permission rules.
    pub fn command_rules_snapshot(&self) -> tars_governance::CommandRuleSet {
        let _state = self.entry.lock();
        self.entry
            .with_root_unit(|unit| unit.permissions.as_ref().map(|p| p.command_rules()))
            .flatten()
            .unwrap_or_default()
    }

    /// Remove an in-memory session command rule by 0-based index.
    ///
    /// Returns `Ok(true)` if a rule at `index` existed and was removed, or
    /// `Ok(false)` when `index` is out of bounds.
    pub fn remove_session_rule(&self, index: usize) -> Result<bool, ApplicationError> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        self.entry
            .with_root_unit(|unit| {
                if unit.engine.is_none() {
                    return Err(ApplicationError::InstanceGone);
                }
                let permissions = unit
                    .permissions
                    .as_ref()
                    .ok_or(ApplicationError::PermissionUnavailable)?;
                Ok(permissions.remove_session_rule(index))
            })
            .ok_or(ApplicationError::InstanceGone)?
    }

    /// Clear all in-memory session command rules, returning the number of rules cleared.
    pub fn clear_session_rules(&self) -> Result<usize, ApplicationError> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        self.entry
            .with_root_unit(|unit| {
                if unit.engine.is_none() {
                    return Err(ApplicationError::InstanceGone);
                }
                let permissions = unit
                    .permissions
                    .as_ref()
                    .ok_or(ApplicationError::PermissionUnavailable)?;
                Ok(permissions.clear_session_rules())
            })
            .ok_or(ApplicationError::InstanceGone)?
    }

    /// Trust the workspace `.tars/permissions.toml` snapshot captured when this
    /// session opened, write it to the Store trust copy, and activate its
    /// `allow` rules in the live session.
    ///
    /// Never re-reads `.tars/permissions.toml` from disk, avoiding TOCTOU races.
    /// Returns the number of newly activated `allow` rules, or
    /// `Err(ApplicationError::StoreUnavailable)` when the host has no Store.
    pub async fn trust_workspace_rules(&self) -> Result<usize, ApplicationError> {
        let (store, io, snapshot) = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing {
                return Err(ApplicationError::Closing);
            }
            let store = self
                .entry
                .store
                .clone()
                .ok_or(ApplicationError::StoreUnavailable)?;
            if state.open_report.workspace_rules.trusted {
                return Ok(0);
            }
            let snapshot = state.workspace_rules_snapshot.clone();
            (store, self.entry.io.clone(), snapshot)
        };
        let Some(snapshot) = snapshot else {
            return Ok(0);
        };
        let workspace_root = snapshot.workspace_root.clone();
        let raw_text = snapshot.raw_text.clone();
        saving::io_semaphore(&io, move || {
            store.write_workspace_rules_trust(&workspace_root, &raw_text)
        })
        .await?;
        let mut state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        if state.open_report.workspace_rules.trusted {
            return Ok(0);
        }
        let activated = snapshot
            .rules
            .iter()
            .filter(|rule| rule.decision == tars_governance::RuleDecision::Allow)
            .count();
        self.entry
            .with_root_unit(|unit| {
                if unit.engine.is_none() {
                    return Err(ApplicationError::InstanceGone);
                }
                if let Some(permissions) = &unit.permissions {
                    permissions.trust_workspace_rules(snapshot.rules, snapshot.raw_text);
                }
                Ok(())
            })
            .ok_or(ApplicationError::InstanceGone)??;
        state.open_report.workspace_rules.allow_rules.clear();
        state.open_report.workspace_rules.previous_trusted_text = None;
        state.open_report.workspace_rules.diff = None;
        state.open_report.workspace_rules.trusted = true;
        Ok(activated)
    }

    /// Trust the workspace `.tars/agents/*.md` snapshot captured when this session opened,
    /// write its manifest to the Store trust copy, and activate its presets in the live
    /// [`tars_catalog::agents::AgentRegistry`].
    ///
    /// Never re-reads `.tars/agents/*.md` from disk, avoiding TOCTOU races.
    /// Returns the number of newly activated workspace agent presets, or
    /// `Err(ApplicationError::StoreUnavailable)` when the host has no Store.
    pub async fn trust_workspace_agents(&self) -> Result<usize, ApplicationError> {
        let (store, io, snapshot) = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing {
                return Err(ApplicationError::Closing);
            }
            let store = self
                .entry
                .store
                .clone()
                .ok_or(ApplicationError::StoreUnavailable)?;
            if state.open_report.workspace_agents.trusted {
                return Ok(0);
            }
            let snapshot = state.workspace_agents_snapshot.clone();
            (store, self.entry.io.clone(), snapshot)
        };
        let Some(snapshot) = snapshot else {
            return Ok(0);
        };
        let workspace_root = snapshot.workspace_root.clone();
        let manifest_text = snapshot.manifest_text.clone();
        saving::io_semaphore(&io, move || {
            store.write_workspace_agents_trust(&workspace_root, &manifest_text)
        })
        .await?;
        let mut state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        if state.open_report.workspace_agents.trusted {
            return Ok(0);
        }
        if !self
            .entry
            .with_root_unit(|unit| unit.engine.is_some())
            .unwrap_or(false)
        {
            return Err(ApplicationError::InstanceGone);
        }
        let activated = snapshot.presets.len();
        let def = state.definition.clone().expect("published definition");
        state.trusted_workspace_agents = snapshot.presets;
        let next_registry = if def.prelude.agents_enabled {
            tars_catalog::agents::AgentDiscovery::discover(
                def.prelude.config_dir.as_deref(),
                &def.prelude.agent_dirs,
                &state.trusted_workspace_agents,
            )
            .registry
        } else {
            tars_catalog::agents::AgentRegistry::new()
        };
        *self
            .entry
            .agent_registry
            .write()
            .expect("agent registry lock") = next_registry;
        state.open_report.workspace_agents.untrusted_agents.clear();
        state
            .open_report
            .workspace_agents
            .untrusted_agent_details
            .clear();
        state.open_report.workspace_agents.trusted = true;
        state.workspace_agents_snapshot = None;
        if state.open_report.workspace_config.trusted
            && state.open_report.workspace_config.file_path.is_some()
            && state.open_report.workspace_config.error_reason.is_none()
        {
            state.open_report.workspace_config.active = true;
        }
        Ok(activated)
    }

    /// Trust the workspace `<workspace_root>/.tars/workspace.toml` snapshot captured
    /// when this session opened and persist it in SQLite `workspace_trust`
    /// (`workspace_config`).
    ///
    /// Never re-reads `.tars/workspace.toml` from disk, avoiding TOCTOU races.
    /// Returns `Ok(true)` when a pending snapshot was newly trusted, `Ok(false)` when
    /// already trusted or absent, or `Err(ApplicationError::StoreUnavailable)` when no
    /// Store is attached.
    pub async fn trust_workspace_config(&self) -> Result<bool, ApplicationError> {
        let (store, io, snapshot) = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing {
                return Err(ApplicationError::Closing);
            }
            let store = self
                .entry
                .store
                .clone()
                .ok_or(ApplicationError::StoreUnavailable)?;
            if state.open_report.workspace_config.trusted {
                return Ok(false);
            }
            if state.open_report.workspace_config.error_reason.is_some() {
                return Ok(false);
            }
            let snapshot = state.workspace_config_snapshot.clone();
            (store, self.entry.io.clone(), snapshot)
        };
        let Some(snapshot) = snapshot else {
            return Ok(false);
        };
        let workspace_root = snapshot.workspace_root.clone();
        let raw_text = snapshot.raw_text.clone();
        saving::io_semaphore(&io, move || {
            store.write_workspace_config_trust(&workspace_root, &raw_text)
        })
        .await?;
        let mut state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        if state.open_report.workspace_config.trusted {
            return Ok(false);
        }
        state.open_report.workspace_config.trusted = true;
        state.open_report.workspace_config.schema_v9_unavailable = false;
        state.open_report.workspace_config.previous_trusted_text = None;
        state.open_report.workspace_config.diff = None;
        state.open_report.workspace_config.active = !state
            .open_report
            .workspace_config
            .requires_workspace_agents_trust
            || state.open_report.workspace_agents.trusted;
        state.workspace_config_snapshot = None;
        Ok(true)
    }

    /// Accept (`accept = true`) or decline (`accept = false`) the workspace
    /// `<workspace_root>/.tars/mcp.json` snapshot captured when this session opened.
    ///
    /// On `accept = true`, persists trust in SQLite `workspace_trust` (`workspace_mcp`)
    /// and merges/starts the workspace MCP servers in the live session MCP runtime.
    /// Never re-reads `.tars/mcp.json` from disk, avoiding TOCTOU races.
    pub async fn trust_workspace_mcp(
        &self,
        accept: bool,
    ) -> Result<Vec<tars_extensions::mcp::McpServerStatus>, ApplicationError> {
        let (store, io, snapshot, mcp) = {
            let mut state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing {
                return Err(ApplicationError::Closing);
            }
            if !self
                .entry
                .with_root_unit(|unit| unit.engine.is_some())
                .unwrap_or(false)
            {
                return Err(ApplicationError::InstanceGone);
            }
            if !accept {
                state.pending_workspace_mcp_prompt = None;
                state.workspace_mcp_snapshot = None;
                return Ok(Vec::new());
            }
            let store = self
                .entry
                .store
                .clone()
                .ok_or(ApplicationError::StoreUnavailable)?;
            if state.open_report.workspace_mcp.trusted {
                state.pending_workspace_mcp_prompt = None;
                state.workspace_mcp_snapshot = None;
                return Ok(Vec::new());
            }
            let snapshot = state.workspace_mcp_snapshot.clone();
            let mcp = self
                .entry
                .with_root_unit(|unit| unit.resources.as_ref().and_then(|r| r.mcp()))
                .flatten();
            (store, self.entry.io.clone(), snapshot, mcp)
        };
        let Some(snapshot) = snapshot else {
            return Ok(Vec::new());
        };
        if let Some(reason) = snapshot.malformed_reason {
            return Err(ApplicationError::Mcp(reason));
        }
        if let Some(mcp_rt) = &mcp {
            mcp_rt
                .preflight_merge_workspace_servers(&snapshot.servers)
                .map_err(ApplicationError::Mcp)?;
        }
        let workspace_root = snapshot.workspace_root.clone();
        let raw_text = snapshot.raw_text.clone();
        saving::io_semaphore(&io, move || {
            store.write_workspace_mcp_trust(&workspace_root, &raw_text)
        })
        .await?;
        let statuses = match mcp {
            Some(mcp_rt) => mcp_rt
                .merge_trusted_workspace_servers(
                    snapshot.servers,
                    Some(snapshot.workspace_root.as_path()),
                )
                .await
                .map_err(ApplicationError::Mcp)?,
            None => Vec::new(),
        };
        let mut state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if state.lifecycle == Lifecycle::Closing {
            return Err(ApplicationError::Closing);
        }
        if !self
            .entry
            .with_root_unit(|unit| unit.engine.is_some())
            .unwrap_or(false)
        {
            return Err(ApplicationError::InstanceGone);
        }
        state.open_report.workspace_mcp.trusted = true;
        state.pending_workspace_mcp_prompt = None;
        state.workspace_mcp_snapshot = None;
        Ok(statuses)
    }
}
