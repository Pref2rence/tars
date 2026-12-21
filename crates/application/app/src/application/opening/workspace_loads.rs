use super::super::entry::WorkspaceRulesSnapshot;
use super::super::host::HostInner;
use super::super::saving;
use super::super::types::*;
use std::sync::Arc;

pub(super) struct LoadedCommandRules {
    pub(super) rule_set: tars_governance::CommandRuleSet,
    pub(super) report: WorkspaceRulesReport,
    pub(super) snapshot: Option<WorkspaceRulesSnapshot>,
    pub(super) backend: Option<tars_governance::WorkspaceRulesBackend>,
}

pub(super) async fn load_command_rules(
    host: &Arc<HostInner>,
    definition: &tars_kernel::definition::SessionDefinition,
) -> Result<LoadedCommandRules, ApplicationError> {
    let user_rules = match host.user_rules_path() {
        Some(path) => saving::io_semaphore(&host.io, move || {
            tars_config::rules_file::load_rules_file(&path)
        })
        .await?
        .map(|loaded| loaded.rules)
        .unwrap_or_default(),
        None => Vec::new(),
    };

    let Some(root) = definition.workspace_root.clone() else {
        return Ok(LoadedCommandRules {
            rule_set: tars_governance::CommandRuleSet::with_layers(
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
                    tars_config::rules_file::RulesFileError::Io {
                        path: root.join(".tars").join("permissions.toml"),
                        kind: error.kind(),
                    },
                ));
            }
        };
        let rules_path = canonical_root.join(".tars").join("permissions.toml");
        let loaded = tars_config::rules_file::load_rules_file(&rules_path)?;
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
            let backend = host
                .store
                .as_ref()
                .map(|store| tars_governance::WorkspaceRulesBackend {
                    workspace_root: canonical_root,
                    appender: Arc::new(
                        tars_config::rules_file::TrustBackedWorkspaceRulesAppender::new(Arc::new(
                            store.clone(),
                        )),
                    ),
                    trusted: true,
                    trusted_raw_text: None,
                });
            return Ok(LoadedCommandRules {
                rule_set: tars_governance::CommandRuleSet::with_layers(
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
                rule_set: tars_governance::CommandRuleSet::with_layers(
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
            .filter(|rule| rule.decision != tars_governance::RuleDecision::Allow)
            .cloned()
            .collect();
        let allow_rules = loaded
            .rules
            .iter()
            .filter(|rule| rule.decision == tars_governance::RuleDecision::Allow)
            .cloned()
            .collect();
        let diff = trusted_copy.as_deref().map(|previous| {
            tars_governance::rules::workspace_rules_diff(previous, &loaded.raw_text)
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
        .map(|store| tars_governance::WorkspaceRulesBackend {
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
        rule_set: tars_governance::CommandRuleSet::with_layers(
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
    pub(super) report: tars_catalog::agents::WorkspaceAgentsReport,
    pub(super) snapshot: Option<tars_catalog::agents::WorkspaceAgentsSnapshot>,
    pub(super) trusted_presets: Vec<tars_catalog::agents::AgentPreset>,
}

pub(super) async fn load_workspace_agents(
    host: &Arc<HostInner>,
    definition: &tars_kernel::definition::SessionDefinition,
) -> Result<LoadedWorkspaceAgents, ApplicationError> {
    let Some(root) = definition.workspace_root.clone() else {
        return Ok(LoadedWorkspaceAgents {
            report: tars_catalog::agents::WorkspaceAgentsReport {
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
            report: tars_catalog::agents::WorkspaceAgentsReport {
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
        let snapshot = tars_catalog::agents::scan_workspace_agents(&root);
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
            report: tars_catalog::agents::WorkspaceAgentsReport {
                agents_dir: Some(snapshot.agents_dir),
                untrusted_agents: Vec::new(),
                untrusted_agent_details: Vec::new(),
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
            report: tars_catalog::agents::WorkspaceAgentsReport {
                agents_dir: Some(snapshot.agents_dir),
                untrusted_agents: Vec::new(),
                untrusted_agent_details: Vec::new(),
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
        let mut untrusted_agent_details: Vec<tars_catalog::agents::WorkspaceAgentTrustDetail> =
            snapshot
                .presets
                .iter()
                .map(|p| tars_catalog::agents::WorkspaceAgentTrustDetail {
                    name: p.name.clone(),
                    system_prompt_mode: p.system_prompt_mode,
                    tools: p.tools.clone(),
                    mcp: p.mcp.clone(),
                    model_profile: p.model.as_ref().and_then(|m| m.profile.clone()),
                })
                .collect();
        untrusted_agent_details.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(LoadedWorkspaceAgents {
            report: tars_catalog::agents::WorkspaceAgentsReport {
                agents_dir: Some(snapshot.agents_dir.clone()),
                untrusted_agents,
                untrusted_agent_details,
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
    pub(super) report: tars_extensions::mcp::WorkspaceMcpReport,
    pub(super) prompt: Option<tars_extensions::mcp::WorkspaceMcpTrustPrompt>,
    pub(super) snapshot: Option<tars_extensions::mcp::WorkspaceMcpSnapshot>,
    pub(super) trusted_servers: Vec<tars_kernel::definition::McpServerConfig>,
}

pub(super) async fn load_workspace_mcp(
    host: &Arc<HostInner>,
    definition: &tars_kernel::definition::SessionDefinition,
) -> Result<LoadedWorkspaceMcpOutcome, ApplicationError> {
    let Some(root) = definition.workspace_root.clone() else {
        return Ok(LoadedWorkspaceMcpOutcome {
            report: tars_extensions::mcp::WorkspaceMcpReport {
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
            let Some(loaded) = tars_extensions::mcp::load_workspace_mcp_snapshot(&root) else {
                return Ok(LoadedWorkspaceMcpOutcome {
                    report: tars_extensions::mcp::WorkspaceMcpReport {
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
                tars_extensions::mcp::LoadedWorkspaceMcp::Malformed {
                    workspace_root,
                    file_path,
                    reason,
                } => Ok(LoadedWorkspaceMcpOutcome {
                    report: tars_extensions::mcp::WorkspaceMcpReport {
                        file_path: Some(file_path),
                        can_trust,
                        trusted: false,
                        malformed_reason: Some(reason.clone()),
                    },
                    prompt: Some(tars_extensions::mcp::WorkspaceMcpTrustPrompt {
                        workspace_root: workspace_root.clone(),
                        servers: Vec::new(),
                        diff: None,
                        malformed_reason: Some(reason.clone()),
                    }),
                    snapshot: Some(tars_extensions::mcp::WorkspaceMcpSnapshot {
                        workspace_root,
                        raw_text: String::new(),
                        servers: Vec::new(),
                        malformed_reason: Some(reason),
                    }),
                    trusted_servers: Vec::new(),
                }),
                tars_extensions::mcp::LoadedWorkspaceMcp::Valid {
                    workspace_root,
                    file_path,
                    raw_text,
                    servers,
                } => {
                    if servers.is_empty() {
                        return Ok(LoadedWorkspaceMcpOutcome {
                            report: tars_extensions::mcp::WorkspaceMcpReport {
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
                    let current_sha = tars_store_sqlite::sha256_hex(raw_text.as_bytes());
                    let mut is_trusted = previous.as_ref().is_some_and(|prev| {
                        tars_store_sqlite::sha256_hex(prev.as_bytes()) == current_sha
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
                            report: tars_extensions::mcp::WorkspaceMcpReport {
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
                            .map(|prev| tars_extensions::mcp::workspace_mcp_diff(prev, &raw_text));
                        Ok(LoadedWorkspaceMcpOutcome {
                            report: tars_extensions::mcp::WorkspaceMcpReport {
                                file_path: Some(file_path),
                                can_trust,
                                trusted: false,
                                malformed_reason: None,
                            },
                            prompt: Some(tars_extensions::mcp::WorkspaceMcpTrustPrompt {
                                workspace_root: workspace_root.clone(),
                                servers: servers.clone(),
                                diff,
                                malformed_reason: None,
                            }),
                            snapshot: Some(tars_extensions::mcp::WorkspaceMcpSnapshot {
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

pub(super) struct LoadedWorkspaceConfigOutcome {
    pub(super) report: WorkspaceConfigReport,
    pub(super) snapshot: Option<tars_config::workspace_config::LoadedWorkspaceConfig>,
}

pub(super) async fn load_workspace_config(
    host: &Arc<HostInner>,
    definition: &tars_kernel::definition::SessionDefinition,
    workspace_agents_trusted: bool,
    workspace_agent_names: Vec<String>,
) -> Result<LoadedWorkspaceConfigOutcome, ApplicationError> {
    let Some(root) = definition.workspace_root.clone() else {
        return Ok(LoadedWorkspaceConfigOutcome {
            report: WorkspaceConfigReport {
                can_trust: host.store.is_some(),
                trusted: true,
                ..Default::default()
            },
            snapshot: None,
        });
    };

    let store = host.store.clone();
    let can_trust = store.is_some();
    let trust_on_open = host.options.trust_workspace_config;
    saving::io_semaphore(
        &host.io,
        move || -> Result<LoadedWorkspaceConfigOutcome, ApplicationError> {
            let file_path = std::fs::canonicalize(&root)
                .unwrap_or_else(|_| root.clone())
                .join(".tars")
                .join("workspace.toml");
            let loaded = match tars_config::workspace_config::load_workspace_config(&root) {
                Ok(Some(loaded)) => loaded,
                Ok(None) => {
                    return Ok(LoadedWorkspaceConfigOutcome {
                        report: WorkspaceConfigReport {
                            file_path: Some(file_path),
                            can_trust,
                            trusted: true,
                            ..Default::default()
                        },
                        snapshot: None,
                    });
                }
                Err(err) => {
                    return Ok(LoadedWorkspaceConfigOutcome {
                        report: WorkspaceConfigReport {
                            file_path: Some(file_path),
                            can_trust: false,
                            trusted: false,
                            error_reason: Some(err.to_string()),
                            ..Default::default()
                        },
                        snapshot: None,
                    });
                }
            };

            let default_profile = loaded.config.default_profile.clone();
            let requires_workspace_agents_trust = default_profile
                .as_deref()
                .is_some_and(|name| workspace_agent_names.iter().any(|ws_name| ws_name == name));

            let (schema_v9_unavailable, previous) = match &store {
                Some(store) => {
                    let version = store.read_schema_version()?;
                    if version.is_some_and(|v| v < 10) {
                        (true, None)
                    } else {
                        (
                            false,
                            store.read_workspace_config_trust(&loaded.workspace_root)?,
                        )
                    }
                }
                None => (false, None),
            };
            let current_sha = tars_store_sqlite::sha256_hex(loaded.raw_text.as_bytes());
            let mut is_trusted = previous
                .as_ref()
                .is_some_and(|prev| tars_store_sqlite::sha256_hex(prev.as_bytes()) == current_sha);

            if !is_trusted
                && trust_on_open
                && let Some(store) = &store
            {
                store.write_workspace_config_trust(&loaded.workspace_root, &loaded.raw_text)?;
                is_trusted = true;
            }

            let active =
                is_trusted && (!requires_workspace_agents_trust || workspace_agents_trusted);
            if is_trusted {
                Ok(LoadedWorkspaceConfigOutcome {
                    report: WorkspaceConfigReport {
                        file_path: Some(loaded.file_path),
                        default_profile,
                        previous_trusted_text: None,
                        diff: None,
                        can_trust,
                        trusted: true,
                        schema_v9_unavailable: false,
                        error_reason: None,
                        requires_workspace_agents_trust,
                        active,
                    },
                    snapshot: None,
                })
            } else {
                let diff = previous.as_deref().map(|prev| {
                    tars_config::workspace_config::workspace_config_diff(prev, &loaded.raw_text)
                });
                Ok(LoadedWorkspaceConfigOutcome {
                    report: WorkspaceConfigReport {
                        file_path: Some(loaded.file_path.clone()),
                        default_profile,
                        previous_trusted_text: previous,
                        diff,
                        can_trust,
                        trusted: false,
                        schema_v9_unavailable,
                        error_reason: None,
                        requires_workspace_agents_trust,
                        active: false,
                    },
                    snapshot: Some(loaded),
                })
            }
        },
    )
    .await
}

pub(super) async fn start_mcp(
    definition: &tars_kernel::definition::SessionDefinition,
    trusted_workspace_servers: Vec<tars_kernel::definition::McpServerConfig>,
    clients: &[tars_extensions::mcp::ClientMcp],
) -> Result<Option<Arc<tars_extensions::mcp::McpRuntime>>, ApplicationError> {
    let runtime = tars_extensions::mcp::McpRuntime::start_with_clients(
        definition,
        &trusted_workspace_servers,
        clients,
    )
    .await
    .map_err(|error| ApplicationError::Assembly(error.into()))?;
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
