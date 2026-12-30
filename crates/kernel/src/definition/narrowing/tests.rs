use super::*;
use crate::definition::{McpApproval, McpServerConfig};
use std::collections::BTreeMap;

fn full_parent_definition(root: &Path) -> SessionDefinition {
    SessionDefinition {
        provider: Provider::OpenAiChat,
        model: "parent-model".into(),
        endpoint: Some("https://api.example.com/v1".into()),
        credential: CredentialRef::Environment("TARS_PARENT_KEY".into()),
        work_timeout_secs: Some(120),
        retained_work_capacity: 16,
        max_model_rounds: Some(8),
        max_tool_calls: Some(16),
        max_output_tokens: Some(4096),
        reasoning_effort: Some("medium".into()),
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        context_window: Some(64_000),
        auto_compact: true,
        compact_threshold: 70,
        prompt_cache: true,
        max_model_attempts: Some(3),
        render_options: Default::default(),
        workspace_root: Some(root.to_path_buf()),
        tools: vec![
            WorkspaceTool::ListDirectory,
            WorkspaceTool::ReadFile,
            WorkspaceTool::SearchText,
            WorkspaceTool::WriteFile,
            WorkspaceTool::EditFile,
            WorkspaceTool::RunCommand,
        ],
        tool_limits: WorkspaceToolLimits::default(),
        write_limits: Some(WriteToolLimits::default()),
        permission_mode: Some(PermissionMode::WorkspaceAccess),
        command: Some(CommandSettings {
            network: CommandNetwork::None,
            default_timeout_secs: 60,
            max_timeout_secs: 300,
        }),
        mcp_servers: vec![
            McpServerConfig {
                id: "docs".into(),
                command: None,
                args: Vec::new(),
                url: Some("https://mcp.example.com/docs".into()),
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                startup_timeout_sec: 10,
                tool_timeout_sec: 30,
                enabled_tools: None,
                disabled_tools: None,
                approval: McpApproval::Writes,
                tools: BTreeMap::new(),
                required: false,
                defer: None,
            },
            McpServerConfig {
                id: "search".into(),
                command: None,
                args: Vec::new(),
                url: Some("https://mcp.example.com/search".into()),
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                startup_timeout_sec: 10,
                tool_timeout_sec: 30,
                enabled_tools: None,
                disabled_tools: None,
                approval: McpApproval::Prompt,
                tools: BTreeMap::new(),
                required: false,
                defer: None,
            },
        ],
        prelude: Default::default(),
        code_execution: Some(CodeExecutionSettings::default()),
        tool_search: Default::default(),
    }
}

#[test]
fn valid_narrowing_tightens_bounds_and_disabling_run_command_clears_command_settings() {
    let parent_root = if cfg!(windows) {
        PathBuf::from(r"C:\workspace\repo")
    } else {
        PathBuf::from("/workspace/repo")
    };
    let child_subpath = parent_root.join("crates/core");
    let parent = full_parent_definition(&parent_root);

    let mut tighter_limits = parent.tool_limits.clone();
    tighter_limits.max_concurrent_operations = 2;
    tighter_limits.max_output_bytes = 4096;

    let req = ChildNarrowingRequest {
        model_override: Some(ChildModelOverride {
            provider: Some(Provider::Anthropic),
            model: Some("claude-sonnet".into()),
            reasoning_effort: Some(Some("high".into())),
            max_output_tokens: Some(Some(2048)),
            ..Default::default()
        }),
        workspace_root: Some(Some(child_subpath.clone())),
        tools: Some(vec![WorkspaceTool::ReadFile, WorkspaceTool::SearchText]),
        tool_limits: Some(tighter_limits.clone()),
        write_limits: Some(Some(WriteToolLimits {
            max_edit_file_bytes: 1024,
            max_write_bytes: 512,
            max_edit_segments: 4,
        })),
        command: None,
        code_execution: Some(Some(CodeExecutionSettings {
            timeout_secs: 10,
            ..CodeExecutionSettings::default()
        })),
        tool_search: None,
        mcp_server_ids: Some(vec!["docs".into()]),
        max_model_rounds: Some(4),
        max_tool_calls: Some(6),
        work_timeout_secs: Some(30),
        permission_mode: Some(PermissionMode::ReadOnly),
    };

    let child = narrow_child_definition(&parent, &req).expect("valid narrowing");
    assert_eq!(child.provider, Provider::Anthropic);
    assert_eq!(child.model, "claude-sonnet");
    assert_eq!(child.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(child.max_output_tokens, Some(2048));
    assert_eq!(child.workspace_root, Some(child_subpath));
    assert_eq!(
        child.tools,
        vec![WorkspaceTool::ReadFile, WorkspaceTool::SearchText]
    );
    assert_eq!(child.tool_limits, tighter_limits);
    assert!(child.command.is_none());
    assert_eq!(child.mcp_servers.len(), 1);
    assert_eq!(child.mcp_servers[0].id, "docs");
    assert_eq!(
        child.mcp_servers[0].approval,
        parent.mcp_servers[0].approval
    );
    assert_eq!(child.max_model_rounds, Some(4));
    assert_eq!(child.max_tool_calls, Some(6));
    assert_eq!(child.work_timeout_secs, Some(30));
    assert_eq!(child.permission_mode, Some(PermissionMode::ReadOnly));

    let mut unlimited_parent = full_parent_definition(&parent_root);
    unlimited_parent.max_model_rounds = None;
    unlimited_parent.max_tool_calls = None;
    let inherited_unlimited =
        narrow_child_definition(&unlimited_parent, &ChildNarrowingRequest::default())
            .expect("unlimited parent narrows cleanly with inherited unlimited bounds");
    assert_eq!(inherited_unlimited.max_model_rounds, None);
    assert_eq!(inherited_unlimited.max_tool_calls, None);
    let narrowed_from_unlimited = narrow_child_definition(
        &unlimited_parent,
        &ChildNarrowingRequest {
            max_model_rounds: Some(4),
            max_tool_calls: Some(12),
            ..Default::default()
        },
    )
    .expect("unlimited parent accepts finite child ceilings");
    assert_eq!(narrowed_from_unlimited.max_model_rounds, Some(4));
    assert_eq!(narrowed_from_unlimited.max_tool_calls, Some(12));
}

#[test]
fn switching_model_only_never_widens_tools_workspace_or_permissions() {
    let parent_root = if cfg!(windows) {
        PathBuf::from(r"C:\workspace\repo")
    } else {
        PathBuf::from("/workspace/repo")
    };
    let mut parent = full_parent_definition(&parent_root);
    parent.tools = vec![WorkspaceTool::ReadFile];
    parent.write_limits = None;
    parent.command = None;
    parent.permission_mode = Some(PermissionMode::ReadOnly);

    let child = narrow_child_definition(
        &parent,
        &ChildNarrowingRequest {
            model_override: Some(ChildModelOverride {
                provider: Some(Provider::OpenAiResponses),
                model: Some("gpt-5".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(child.tools, parent.tools);
    assert_eq!(child.workspace_root, parent.workspace_root);
    assert_eq!(child.tool_limits, parent.tool_limits);
    assert_eq!(child.write_limits, parent.write_limits);
    assert_eq!(child.permission_mode, parent.permission_mode);
    assert_eq!(child.work_timeout_secs, parent.work_timeout_secs);
}

#[test]
fn disabling_workspace_clears_tools_write_and_command_but_rejects_explicit_tools() {
    let parent_root = if cfg!(windows) {
        PathBuf::from(r"C:\workspace\repo")
    } else {
        PathBuf::from("/workspace/repo")
    };
    let parent = full_parent_definition(&parent_root);

    let child = narrow_child_definition(
        &parent,
        &ChildNarrowingRequest {
            workspace_root: Some(None),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(child.workspace_root.is_none());
    assert!(child.tools.is_empty());
    assert!(child.write_limits.is_none());
    assert!(child.command.is_none());

    let err = narrow_child_definition(
        &parent,
        &ChildNarrowingRequest {
            workspace_root: Some(None),
            tools: Some(vec![WorkspaceTool::ReadFile]),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err, NarrowingError::WorkspaceRequiredForTools);
}

#[test]
fn every_escalation_attempt_is_rejected() {
    let parent_root = if cfg!(windows) {
        PathBuf::from(r"C:\workspace\repo")
    } else {
        PathBuf::from("/workspace/repo")
    };
    let parent = full_parent_definition(&parent_root);

    // 1. Extra tool not in parent
    let mut restricted_parent = parent.clone();
    restricted_parent.tools = vec![WorkspaceTool::ReadFile];
    restricted_parent.command = None;
    assert_eq!(
        narrow_child_definition(
            &restricted_parent,
            &ChildNarrowingRequest {
                tools: Some(vec![WorkspaceTool::ReadFile, WorkspaceTool::WriteFile]),
                ..Default::default()
            },
        ),
        Err(NarrowingError::ToolEscalation(WorkspaceTool::WriteFile))
    );

    // 2. Workspace invention when parent has none
    let mut no_ws_parent = parent.clone();
    no_ws_parent.workspace_root = None;
    no_ws_parent.tools.clear();
    no_ws_parent.command = None;
    no_ws_parent.write_limits = None;
    assert_eq!(
        narrow_child_definition(
            &no_ws_parent,
            &ChildNarrowingRequest {
                workspace_root: Some(Some(parent_root.clone())),
                ..Default::default()
            },
        ),
        Err(NarrowingError::WorkspaceEscalation)
    );

    // 3. Workspace path traversal (`..`) and sibling directory escape
    let traversal = parent_root.join("sub/../other");
    assert_eq!(
        narrow_child_definition(
            &parent,
            &ChildNarrowingRequest {
                workspace_root: Some(Some(traversal)),
                ..Default::default()
            },
        ),
        Err(NarrowingError::WorkspaceEscalation)
    );
    let sibling = parent_root.parent().unwrap().join("repo-evil");
    assert_eq!(
        narrow_child_definition(
            &parent,
            &ChildNarrowingRequest {
                workspace_root: Some(Some(sibling)),
                ..Default::default()
            },
        ),
        Err(NarrowingError::WorkspaceEscalation)
    );

    // 4. tool_limits widening
    let mut wider_limits = parent.tool_limits.clone();
    wider_limits.max_output_bytes = 32 * 1024;
    let mut tighter_parent = parent.clone();
    tighter_parent.tool_limits.max_output_bytes = 16 * 1024;
    assert_eq!(
        narrow_child_definition(
            &tighter_parent,
            &ChildNarrowingRequest {
                tool_limits: Some(wider_limits),
                ..Default::default()
            },
        ),
        Err(NarrowingError::ToolLimitsEscalation)
    );

    // 5. write_limits widening & invention
    let mut no_wl_parent = parent.clone();
    no_wl_parent.tools = vec![WorkspaceTool::ReadFile];
    no_wl_parent.command = None;
    no_wl_parent.write_limits = None;
    assert_eq!(
        narrow_child_definition(
            &no_wl_parent,
            &ChildNarrowingRequest {
                write_limits: Some(Some(WriteToolLimits::default())),
                ..Default::default()
            },
        ),
        Err(NarrowingError::WriteLimitsEscalation)
    );
    let mut small_wl_parent = parent.clone();
    small_wl_parent.write_limits = Some(WriteToolLimits {
        max_edit_file_bytes: 1024,
        max_write_bytes: 1024,
        max_edit_segments: 2,
    });
    assert_eq!(
        narrow_child_definition(
            &small_wl_parent,
            &ChildNarrowingRequest {
                write_limits: Some(Some(WriteToolLimits {
                    max_edit_file_bytes: 2048,
                    max_write_bytes: 1024,
                    max_edit_segments: 2,
                })),
                ..Default::default()
            },
        ),
        Err(NarrowingError::WriteLimitsEscalation)
    );

    // 6. CommandNetwork::None -> Open and command timeout widening
    assert_eq!(
        narrow_child_definition(
            &parent,
            &ChildNarrowingRequest {
                command: Some(Some(CommandSettings {
                    network: CommandNetwork::Open,
                    default_timeout_secs: 60,
                    max_timeout_secs: 300,
                })),
                ..Default::default()
            },
        ),
        Err(NarrowingError::CommandSettingsEscalation)
    );
    assert_eq!(
        narrow_child_definition(
            &parent,
            &ChildNarrowingRequest {
                command: Some(Some(CommandSettings {
                    network: CommandNetwork::None,
                    default_timeout_secs: 61,
                    max_timeout_secs: 300,
                })),
                ..Default::default()
            },
        ),
        Err(NarrowingError::CommandSettingsEscalation)
    );

    // 7. code_execution invention & widening
    let mut no_ce_parent = parent.clone();
    no_ce_parent.code_execution = None;
    assert_eq!(
        narrow_child_definition(
            &no_ce_parent,
            &ChildNarrowingRequest {
                code_execution: Some(Some(CodeExecutionSettings::default())),
                ..Default::default()
            },
        ),
        Err(NarrowingError::CodeExecutionEscalation)
    );
    let mut small_ce_parent = parent.clone();
    small_ce_parent.code_execution = Some(CodeExecutionSettings {
        timeout_secs: 15,
        ..CodeExecutionSettings::default()
    });
    assert_eq!(
        narrow_child_definition(
            &small_ce_parent,
            &ChildNarrowingRequest {
                code_execution: Some(Some(CodeExecutionSettings {
                    timeout_secs: 20,
                    ..CodeExecutionSettings::default()
                })),
                ..Default::default()
            },
        ),
        Err(NarrowingError::CodeExecutionEscalation)
    );

    // 8. timeout extension
    assert_eq!(
        narrow_child_definition(
            &parent,
            &ChildNarrowingRequest {
                work_timeout_secs: Some(121),
                ..Default::default()
            },
        ),
        Err(NarrowingError::TimeoutEscalation {
            parent: 120,
            child: 121,
        })
    );

    // 9. max_model_rounds and max_tool_calls increase
    assert_eq!(
        narrow_child_definition(
            &parent,
            &ChildNarrowingRequest {
                max_model_rounds: Some(9),
                ..Default::default()
            },
        ),
        Err(NarrowingError::RoundLimitEscalation {
            parent: 8,
            child: 9,
        })
    );
    assert_eq!(
        narrow_child_definition(
            &parent,
            &ChildNarrowingRequest {
                max_tool_calls: Some(17),
                ..Default::default()
            },
        ),
        Err(NarrowingError::ToolCallLimitEscalation {
            parent: 16,
            child: 17,
        })
    );

    // 10. PermissionMode widening (ReadOnly -> Ask, Ask -> FullAccess)
    let mut readonly_parent = parent.clone();
    readonly_parent.permission_mode = Some(PermissionMode::ReadOnly);
    assert_eq!(
        narrow_child_definition(
            &readonly_parent,
            &ChildNarrowingRequest {
                permission_mode: Some(PermissionMode::Ask),
                ..Default::default()
            },
        ),
        Err(NarrowingError::PermissionModeEscalation {
            parent: PermissionMode::ReadOnly,
            child: PermissionMode::Ask,
        })
    );
    let mut ask_parent = parent.clone();
    ask_parent.permission_mode = None; // Ask
    assert_eq!(
        narrow_child_definition(
            &ask_parent,
            &ChildNarrowingRequest {
                permission_mode: Some(PermissionMode::FullAccess),
                ..Default::default()
            },
        ),
        Err(NarrowingError::PermissionModeEscalation {
            parent: PermissionMode::Ask,
            child: PermissionMode::FullAccess,
        })
    );

    // 11. Unknown MCP server ID
    assert_eq!(
        narrow_child_definition(
            &parent,
            &ChildNarrowingRequest {
                mcp_server_ids: Some(vec!["unknown-mcp".into()]),
                ..Default::default()
            },
        ),
        Err(NarrowingError::UnknownMcpServer("unknown-mcp".into()))
    );
}

#[test]
fn write_limits_and_command_default_effective_bounds_are_enforced_both_ways() {
    let parent_root = if cfg!(windows) {
        PathBuf::from(r"C:\workspace\repo")
    } else {
        PathBuf::from("/workspace/repo")
    };

    // Parent has WriteFile + RunCommand with None settings -> effective defaults apply,
    // so tightening in child succeeds!
    let mut default_parent = full_parent_definition(&parent_root);
    default_parent.write_limits = None;
    default_parent.command = None;

    let tightened = narrow_child_definition(
        &default_parent,
        &ChildNarrowingRequest {
            write_limits: Some(Some(WriteToolLimits {
                max_edit_file_bytes: 1024,
                max_write_bytes: 512,
                max_edit_segments: 4,
            })),
            command: Some(Some(CommandSettings {
                network: CommandNetwork::None,
                default_timeout_secs: 30,
                max_timeout_secs: 60,
            })),
            ..Default::default()
        },
    )
    .expect("tightening when parent uses default effective bounds must succeed");
    assert_eq!(tightened.write_limits.unwrap().max_write_bytes, 512);
    assert_eq!(tightened.command.unwrap().default_timeout_secs, 30);

    // Parent has tight write_limits and tight command settings -> child passing Some(None)
    // would revert to larger assembly defaults, so it MUST be rejected!
    let mut tight_parent = full_parent_definition(&parent_root);
    tight_parent.write_limits = Some(WriteToolLimits {
        max_edit_file_bytes: 1024,
        max_write_bytes: 1024,
        max_edit_segments: 2,
    });
    tight_parent.command = Some(CommandSettings {
        network: CommandNetwork::None,
        default_timeout_secs: 30,
        max_timeout_secs: 60,
    });

    assert_eq!(
        narrow_child_definition(
            &tight_parent,
            &ChildNarrowingRequest {
                write_limits: Some(None),
                ..Default::default()
            },
        ),
        Err(NarrowingError::WriteLimitsEscalation)
    );
    assert_eq!(
        narrow_child_definition(
            &tight_parent,
            &ChildNarrowingRequest {
                command: Some(None),
                ..Default::default()
            },
        ),
        Err(NarrowingError::CommandSettingsEscalation)
    );

    // Duplicate tool, duplicate MCP server ID, and work_timeout_secs = Some(0) vs None
    assert_eq!(
        narrow_child_definition(
            &tight_parent,
            &ChildNarrowingRequest {
                tools: Some(vec![WorkspaceTool::ReadFile, WorkspaceTool::ReadFile]),
                ..Default::default()
            },
        ),
        Err(NarrowingError::DuplicateTool)
    );
    assert_eq!(
        narrow_child_definition(
            &tight_parent,
            &ChildNarrowingRequest {
                mcp_server_ids: Some(vec!["docs".into(), "docs".into()]),
                ..Default::default()
            },
        ),
        Err(NarrowingError::DuplicateMcpServer("docs".into()))
    );

    let mut no_timeout_parent = full_parent_definition(&parent_root);
    no_timeout_parent.work_timeout_secs = None;
    let zero_timeout_child = narrow_child_definition(
        &no_timeout_parent,
        &ChildNarrowingRequest {
            work_timeout_secs: Some(0),
            ..Default::default()
        },
    )
    .expect("Some(0) narrows None timeout");
    assert_eq!(zero_timeout_child.work_timeout_secs, Some(0));
}

#[test]
fn narrowing_preserves_parent_tool_search_settings_and_server_defer_flags() {
    use crate::definition::{ToolSearchConfig, ToolSearchMode};

    let parent_root = if cfg!(windows) {
        PathBuf::from(r"C:\workspace\repo")
    } else {
        PathBuf::from("/workspace/repo")
    };
    let mut parent = full_parent_definition(&parent_root);
    parent.tool_search = ToolSearchConfig {
        mode: ToolSearchMode::Always,
        auto_threshold_bytes: 8_192,
        auto_threshold_tools: 8,
        ..Default::default()
    };
    parent.mcp_servers[0].defer = Some(false);
    let child = narrow_child_definition(
        &parent,
        &ChildNarrowingRequest {
            mcp_server_ids: Some(vec!["docs".into()]),
            ..Default::default()
        },
    )
    .expect("narrow child");
    assert_eq!(child.tool_search, parent.tool_search);
    for limit in [3, 9] {
        let result = narrow_child_definition(
            &parent,
            &ChildNarrowingRequest {
                tool_search: Some(crate::definition::ToolSearchOverrides {
                    max_dynamic_tools: Some(limit),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        if limit == 3 {
            assert_eq!(result.unwrap().tool_search.max_dynamic_tools, 3)
        } else {
            assert_eq!(result.unwrap_err(), NarrowingError::ToolBudgetEscalation)
        }
    }
    assert_eq!(child.mcp_servers[0].defer, Some(false));
}
