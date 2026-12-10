use super::super::entry::WorkspaceRulesSnapshot;
use super::super::host::HostInner;
use super::super::saving;
use super::super::types::*;
use crate::events::InboxDrainHandle;
use crate::permission::ApprovalsHub;
use std::sync::Arc;

pub(super) struct LoadedCommandRules {
    pub(super) rule_set: crate::permission::CommandRuleSet,
    pub(super) report: WorkspaceRulesReport,
    pub(super) snapshot: Option<WorkspaceRulesSnapshot>,
    pub(super) backend: Option<crate::permission::WorkspaceRulesBackend>,
}

pub(super) async fn load_command_rules(
    host: &Arc<HostInner>,
    definition: &crate::definition::SessionDefinition,
) -> Result<LoadedCommandRules, ApplicationError> {
    let user_rules = match host.user_rules_path() {
        Some(path) => saving::io_semaphore(&host.io, move || {
            crate::permission::rules::load_rules_file(&path)
        })
        .await?
        .map(|loaded| loaded.rules)
        .unwrap_or_default(),
        None => Vec::new(),
    };

    let Some(root) = definition.workspace_root.clone() else {
        return Ok(LoadedCommandRules {
            rule_set: crate::permission::CommandRuleSet::with_layers(
                user_rules,
                Vec::new(),
                Vec::new(),
            ),
            report: WorkspaceRulesReport {
                can_trust: host.store.is_some(),
                trusted: true,
                ..WorkspaceRulesReport::default()
            },
            snapshot: None,
            backend: None,
        });
    };

    let store = host.store.clone();
    let ws_loaded = saving::io_semaphore(&host.io, move || {
        let canonical_root = match std::fs::canonicalize(&root) {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok::<_, ApplicationError>(None);
            }
            Err(error) => {
                return Err(ApplicationError::PermissionRules(
                    crate::permission::rules::RulesFileError::Io {
                        path: root.join(".tars").join("permissions.toml"),
                        kind: error.kind(),
                    },
                ));
            }
        };
        let rules_path = canonical_root.join(".tars").join("permissions.toml");
        let loaded = crate::permission::rules::load_rules_file(&rules_path)?;
        let trusted_copy = match (&loaded, &store) {
            (Some(_), Some(store)) => store.read_workspace_rules_trust(&canonical_root)?,
            _ => None,
        };
        Ok(Some((canonical_root, rules_path, loaded, trusted_copy)))
    })
    .await?;

    let (canonical_root, rules_path, loaded, trusted_copy) = match ws_loaded {
        Some((canonical_root, rules_path, Some(loaded), trusted_copy)) => {
            (canonical_root, rules_path, loaded, trusted_copy)
        }
        Some((canonical_root, rules_path, None, _)) => {
            let backend =
                host.store
                    .as_ref()
                    .map(|store| crate::permission::WorkspaceRulesBackend {
                        workspace_root: canonical_root,
                        appender: Arc::new(
                            tars_config::rules_file::TrustBackedWorkspaceRulesAppender::new(
                                Arc::new(store.clone()),
                            ),
                        ),
                        trusted: true,
                        trusted_raw_text: None,
                    });
            return Ok(LoadedCommandRules {
                rule_set: crate::permission::CommandRuleSet::with_layers(
                    user_rules,
                    Vec::new(),
                    Vec::new(),
                ),
                report: WorkspaceRulesReport {
                    file_path: Some(rules_path),
                    can_trust: host.store.is_some(),
                    trusted: true,
                    ..WorkspaceRulesReport::default()
                },
                snapshot: None,
                backend,
            });
        }
        None => {
            let file_path = definition
                .workspace_root
                .as_ref()
                .expect("root")
                .join(".tars")
                .join("permissions.toml");
            return Ok(LoadedCommandRules {
                rule_set: crate::permission::CommandRuleSet::with_layers(
                    user_rules,
                    Vec::new(),
                    Vec::new(),
                ),
                report: WorkspaceRulesReport {
                    file_path: Some(file_path),
                    can_trust: host.store.is_some(),
                    trusted: true,
                    ..WorkspaceRulesReport::default()
                },
                snapshot: None,
                backend: None,
            });
        }
    };

    let is_trusted = trusted_copy
        .as_ref()
        .is_some_and(|previous| previous.as_bytes() == loaded.raw_text.as_bytes());
    let (active_ws_rules, report) = if is_trusted {
        (
            loaded.rules.clone(),
            WorkspaceRulesReport {
                allow_rules: Vec::new(),
                file_path: Some(rules_path),
                previous_trusted_text: None,
                diff: None,
                can_trust: true,
                trusted: true,
            },
        )
    } else {
        let active = loaded
            .rules
            .iter()
            .filter(|rule| rule.decision != crate::permission::RuleDecision::Allow)
            .cloned()
            .collect();
        let allow_rules = loaded
            .rules
            .iter()
            .filter(|rule| rule.decision == crate::permission::RuleDecision::Allow)
            .cloned()
            .collect();
        let diff = trusted_copy.as_deref().map(|previous| {
            crate::permission::rules::workspace_rules_diff(previous, &loaded.raw_text)
        });
        (
            active,
            WorkspaceRulesReport {
                allow_rules,
                file_path: Some(rules_path),
                previous_trusted_text: trusted_copy,
                diff,
                can_trust: host.store.is_some(),
                trusted: false,
            },
        )
    };

    let backend = host
        .store
        .as_ref()
        .map(|store| crate::permission::WorkspaceRulesBackend {
            workspace_root: canonical_root.clone(),
            appender: Arc::new(
                tars_config::rules_file::TrustBackedWorkspaceRulesAppender::new(Arc::new(
                    store.clone(),
                )),
            ),
            trusted: is_trusted,
            trusted_raw_text: is_trusted.then(|| loaded.raw_text.clone()),
        });

    let snapshot = Some(WorkspaceRulesSnapshot {
        workspace_root: canonical_root,
        raw_text: loaded.raw_text,
        rules: loaded.rules,
    });

    Ok(LoadedCommandRules {
        rule_set: crate::permission::CommandRuleSet::with_layers(
            user_rules,
            active_ws_rules,
            Vec::new(),
        ),
        report,
        snapshot,
        backend,
    })
}

pub(super) struct LoadedWorkspaceAgents {
    pub(super) report: crate::agents::WorkspaceAgentsReport,
    pub(super) snapshot: Option<crate::agents::WorkspaceAgentsSnapshot>,
    pub(super) trusted_presets: Vec<crate::agents::AgentPreset>,
}

pub(super) async fn load_workspace_agents(
    host: &Arc<HostInner>,
    definition: &crate::definition::SessionDefinition,
) -> Result<LoadedWorkspaceAgents, ApplicationError> {
    let Some(root) = definition.workspace_root.clone() else {
        return Ok(LoadedWorkspaceAgents {
            report: crate::agents::WorkspaceAgentsReport {
                can_trust: host.store.is_some(),
                trusted: true,
                ..Default::default()
            },
            snapshot: None,
            trusted_presets: Vec::new(),
        });
    };

    if !definition.prelude.agents_enabled || !definition.prelude.include_workspace_agents {
        let agents_dir = std::fs::canonicalize(&root)
            .unwrap_or(root)
            .join(".tars")
            .join("agents");
        return Ok(LoadedWorkspaceAgents {
            report: crate::agents::WorkspaceAgentsReport {
                agents_dir: Some(agents_dir),
                can_trust: host.store.is_some(),
                trusted: true,
                ..Default::default()
            },
            snapshot: None,
            trusted_presets: Vec::new(),
        });
    }

    let store = host.store.clone();
    let can_trust = store.is_some();
    let loaded = saving::io_semaphore(&host.io, move || {
        let snapshot = crate::agents::scan_workspace_agents(&root);
        let trusted_copy = match (&store, snapshot.manifest_text.is_empty()) {
            (Some(store), false) => store.read_workspace_agents_trust(&snapshot.workspace_root)?,
            _ => None,
        };
        Ok::<_, ApplicationError>((snapshot, trusted_copy))
    })
    .await?;

    let (snapshot, trusted_copy) = loaded;
    if snapshot.manifest_text.is_empty() {
        return Ok(LoadedWorkspaceAgents {
            report: crate::agents::WorkspaceAgentsReport {
                agents_dir: Some(snapshot.agents_dir),
                untrusted_agents: Vec::new(),
                trusted: true,
                can_trust,
                diagnostics: snapshot.diagnostics,
            },
            snapshot: None,
            trusted_presets: Vec::new(),
        });
    }

    let is_trusted = trusted_copy
        .as_deref()
        .is_some_and(|prev| prev == snapshot.manifest_text);
    if is_trusted {
        Ok(LoadedWorkspaceAgents {
            report: crate::agents::WorkspaceAgentsReport {
                agents_dir: Some(snapshot.agents_dir),
                untrusted_agents: Vec::new(),
                trusted: true,
                can_trust,
                diagnostics: snapshot.diagnostics,
            },
            snapshot: None,
            trusted_presets: snapshot.presets,
        })
    } else {
        let mut untrusted_agents: Vec<String> =
            snapshot.presets.iter().map(|p| p.name.clone()).collect();
        untrusted_agents.sort();
        Ok(LoadedWorkspaceAgents {
            report: crate::agents::WorkspaceAgentsReport {
                agents_dir: Some(snapshot.agents_dir.clone()),
                untrusted_agents,
                trusted: false,
                can_trust,
                diagnostics: snapshot.diagnostics.clone(),
            },
            snapshot: Some(snapshot),
            trusted_presets: Vec::new(),
        })
    }
}

pub(super) struct LoadedWorkspaceMcpOutcome {
    pub(super) report: crate::mcp::WorkspaceMcpReport,
    pub(super) prompt: Option<crate::mcp::WorkspaceMcpTrustPrompt>,
    pub(super) snapshot: Option<crate::mcp::WorkspaceMcpSnapshot>,
    pub(super) trusted_servers: Vec<crate::definition::McpServerConfig>,
}

pub(super) async fn load_workspace_mcp(
    host: &Arc<HostInner>,
    definition: &crate::definition::SessionDefinition,
) -> Result<LoadedWorkspaceMcpOutcome, ApplicationError> {
    let Some(root) = definition.workspace_root.clone() else {
        return Ok(LoadedWorkspaceMcpOutcome {
            report: crate::mcp::WorkspaceMcpReport {
                can_trust: host.store.is_some(),
                trusted: true,
                ..Default::default()
            },
            prompt: None,
            snapshot: None,
            trusted_servers: Vec::new(),
        });
    };

    let store = host.store.clone();
    let can_trust = store.is_some();
    let trust_on_open = host.options.trust_workspace_mcp;
    saving::io_semaphore(
        &host.io,
        move || -> Result<LoadedWorkspaceMcpOutcome, ApplicationError> {
            let Some(loaded) = crate::mcp::load_workspace_mcp_snapshot(&root) else {
                return Ok(LoadedWorkspaceMcpOutcome {
                    report: crate::mcp::WorkspaceMcpReport {
                        file_path: Some(
                            std::fs::canonicalize(&root)
                                .unwrap_or(root)
                                .join(".tars")
                                .join("mcp.json"),
                        ),
                        can_trust,
                        trusted: true,
                        malformed_reason: None,
                    },
                    prompt: None,
                    snapshot: None,
                    trusted_servers: Vec::new(),
                });
            };

            match loaded {
                crate::mcp::LoadedWorkspaceMcp::Malformed {
                    workspace_root,
                    file_path,
                    reason,
                } => Ok(LoadedWorkspaceMcpOutcome {
                    report: crate::mcp::WorkspaceMcpReport {
                        file_path: Some(file_path),
                        can_trust,
                        trusted: false,
                        malformed_reason: Some(reason.clone()),
                    },
                    prompt: Some(crate::mcp::WorkspaceMcpTrustPrompt {
                        workspace_root: workspace_root.clone(),
                        servers: Vec::new(),
                        diff: None,
                        malformed_reason: Some(reason.clone()),
                    }),
                    snapshot: Some(crate::mcp::WorkspaceMcpSnapshot {
                        workspace_root,
                        raw_text: String::new(),
                        servers: Vec::new(),
                        malformed_reason: Some(reason),
                    }),
                    trusted_servers: Vec::new(),
                }),
                crate::mcp::LoadedWorkspaceMcp::Valid {
                    workspace_root,
                    file_path,
                    raw_text,
                    servers,
                } => {
                    if servers.is_empty() {
                        return Ok(LoadedWorkspaceMcpOutcome {
                            report: crate::mcp::WorkspaceMcpReport {
                                file_path: Some(file_path),
                                can_trust,
                                trusted: true,
                                malformed_reason: None,
                            },
                            prompt: None,
                            snapshot: None,
                            trusted_servers: Vec::new(),
                        });
                    }

                    let previous = match &store {
                        Some(store) => store.read_workspace_mcp_trust(&workspace_root)?,
                        None => None,
                    };
                    let current_sha = crate::store::sha256_hex(raw_text.as_bytes());
                    let mut is_trusted = previous.as_ref().is_some_and(|prev| {
                        crate::store::sha256_hex(prev.as_bytes()) == current_sha
                    });

                    if !is_trusted
                        && trust_on_open
                        && let Some(store) = &store
                    {
                        store.write_workspace_mcp_trust(&workspace_root, &raw_text)?;
                        is_trusted = true;
                    }

                    if is_trusted {
                        Ok(LoadedWorkspaceMcpOutcome {
                            report: crate::mcp::WorkspaceMcpReport {
                                file_path: Some(file_path),
                                can_trust,
                                trusted: true,
                                malformed_reason: None,
                            },
                            prompt: None,
                            snapshot: None,
                            trusted_servers: servers,
                        })
                    } else {
                        let diff = previous
                            .as_deref()
                            .map(|prev| crate::mcp::workspace_mcp_diff(prev, &raw_text));
                        Ok(LoadedWorkspaceMcpOutcome {
                            report: crate::mcp::WorkspaceMcpReport {
                                file_path: Some(file_path),
                                can_trust,
                                trusted: false,
                                malformed_reason: None,
                            },
                            prompt: Some(crate::mcp::WorkspaceMcpTrustPrompt {
                                workspace_root: workspace_root.clone(),
                                servers: servers.clone(),
                                diff,
                                malformed_reason: None,
                            }),
                            snapshot: Some(crate::mcp::WorkspaceMcpSnapshot {
                                workspace_root,
                                raw_text,
                                servers,
                                malformed_reason: None,
                            }),
                            trusted_servers: Vec::new(),
                        })
                    }
                }
            }
        },
    )
    .await
}

pub(super) async fn start_mcp(
    definition: &crate::definition::SessionDefinition,
    trusted_workspace_servers: Vec<crate::definition::McpServerConfig>,
) -> Result<Option<Arc<crate::mcp::McpRuntime>>, ApplicationError> {
    let runtime = crate::mcp::McpRuntime::start(definition)
        .await
        .map_err(|error| ApplicationError::Assembly(error.into()))?
        .unwrap_or_else(|| Arc::new(crate::mcp::McpRuntime::empty()));
    if !trusted_workspace_servers.is_empty()
        && let Err(err) = runtime
            .merge_trusted_workspace_servers(
                trusted_workspace_servers,
                definition.workspace_root.as_deref(),
            )
            .await
    {
        runtime.close().await;
        return Err(ApplicationError::Mcp(err));
    }
    Ok(Some(runtime))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn assembled(
    host: &Arc<HostInner>,
    definition: &crate::definition::SessionDefinition,
    conversation_id: crate::session::ConversationId,
    context: causa::kernel::Context,
    current_mode: crate::permission::PermissionMode,
    mcp: Option<Arc<crate::mcp::McpRuntime>>,
    allow_unavailable_command: bool,
    persistent: bool,
    history: Vec<crate::compact::HistoryRecordEntry>,
    auto_compact: Option<bool>,
    compact_threshold: Option<u8>,
    reasoning_effort: Option<String>,
    model_override: Option<crate::definition::SessionModelOverride>,
    usage: Option<crate::usage::SessionUsage>,
    prompt_anchor: Option<crate::compact::estimate::PromptUsageAnchor>,
    initial_skills: Option<crate::skills::SkillRegistry>,
    command_rules: crate::permission::CommandRuleSet,
    workspace_rules_backend: Option<crate::permission::WorkspaceRulesBackend>,
    inbox: Option<Arc<InboxDrainHandle>>,
    shared_approvals: Option<Arc<ApprovalsHub>>,
    extra_tools: Vec<Arc<dyn causa::kernel::Tool>>,
    media_vault: Option<Arc<crate::media::MediaVault>>,
    discovered_instruction_dirs: Option<
        Arc<std::sync::Mutex<std::collections::BTreeSet<std::path::PathBuf>>>,
    >,
    background_shells: Option<Arc<crate::tools::BackgroundShellRegistry>>,
) -> Result<crate::assembly::AssembledSession, ApplicationError> {
    let registry = match initial_skills {
        Some(registry) => registry,
        None if definition.prelude.skills_enabled => {
            crate::skills::SkillDiscovery::discover(
                &definition.prelude.skill_dirs,
                definition.workspace_root.as_deref(),
                definition.prelude.include_workspace_skills,
            )
            .registry
        }
        None => crate::skills::SkillRegistry::new(),
    };
    let mut base = crate::assembly::SessionResources::new(host.tool_resources.clone())
        .with_storage(host.store.as_ref().map(|store| store.root().to_path_buf()))
        .with_credentials_path(host.credentials_path())
        .with_compaction(history, auto_compact, compact_threshold)
        .with_usage(usage)
        .with_prompt_anchor(prompt_anchor)
        .with_skills(Arc::new(std::sync::RwLock::new(registry)))
        .with_command_rules(command_rules)
        .with_workspace_rules_backend(workspace_rules_backend)
        .with_ask_user_enabled(host.options.ask_user_enabled)
        .persistent(persistent);
    if let Some(inbox) = inbox {
        base = base.with_inbox(inbox);
    }
    if let Some(approvals) = shared_approvals {
        base = base.with_shared_approvals(approvals);
    }
    if !extra_tools.is_empty() {
        base = base.with_extra_tools(extra_tools);
    }
    if let Some(media_vault) = media_vault {
        base = base.with_media_vault(media_vault);
    }
    if let Some(dirs) = discovered_instruction_dirs {
        base = base.with_discovered_instruction_dirs(dirs);
    }
    if let Some(background_shells) = background_shells {
        base = base.with_background_shells(background_shells);
    }
    if let Some(effort) = reasoning_effort {
        base = base.with_reasoning_effort_override(Arc::new(std::sync::RwLock::new(Some(effort))));
    }
    base = base.with_model_override(model_override);
    let base = match host.external_tools.clone() {
        Some(tools) => base.with_external_tools(tools),
        None => base,
    };
    let base = match host.shared_sandbox.clone() {
        Some(sandbox) => base.with_shared_sandbox(sandbox),
        None => base,
    };
    #[cfg(test)]
    let base = if definition.effective_command_settings().is_some() {
        let sandbox = host
            .command_sandbox
            .lock()
            .expect("test command sandbox")
            .take();
        match sandbox {
            Some(sandbox) => base.with_test_command_sandbox(sandbox),
            None => base,
        }
    } else {
        base
    };
    #[cfg(test)]
    let resources = {
        let mut resources = base;
        if let Some(host_gw) = host.gateway_override.lock().expect("test gateway").clone() {
            resources = resources.with_test_gateway(host_gw);
        }
        if let Some(factory) = host
            .agent_gateway_override
            .lock()
            .expect("test agent gateway")
            .clone()
        {
            resources =
                resources.with_test_gateway_resolver(Arc::new(move |def| factory("main", def)));
        }
        resources
    };
    #[cfg(not(test))]
    let resources = base;
    match crate::assembly::assemble(
        definition,
        conversation_id,
        context,
        resources,
        current_mode,
        mcp.clone(),
        allow_unavailable_command,
    ) {
        Ok(assembled) => Ok(assembled),
        Err(error) => {
            // Assembly owns nothing yet, so close the connections it cannot use.
            if let Some(mcp) = mcp {
                mcp.close().await;
            }
            Err(ApplicationError::Assembly(error))
        }
    }
}
