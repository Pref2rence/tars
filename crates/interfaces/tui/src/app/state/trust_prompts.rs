use super::prompts::Key;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceTrustLineKind {
    Plain,
    Rule,
    RuleOutsideSandbox,
    Heading,
    DiffAdd,
    DiffRemove,
    DiffHunk,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceTrustLine {
    pub(crate) kind: WorkspaceTrustLineKind,
    pub(crate) text: String,
}

/// Untrusted workspace `.tars/permissions.toml` allow-rules prompt shown on open.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceRulesTrustPrompt {
    pub(crate) file_path: std::path::PathBuf,
    pub(crate) has_outside_sandbox: bool,
    pub(crate) body_lines: Vec<WorkspaceTrustLine>,
    pub(crate) scroll: usize,
}

impl WorkspaceRulesTrustPrompt {
    pub(crate) fn from_report(
        report: &tars_app::application::WorkspaceRulesReport,
    ) -> Option<Self> {
        if report.allow_rules.is_empty() || !report.can_trust {
            return None;
        }
        let file_path = report
            .file_path
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from(".tars/permissions.toml"));
        let mut has_outside_sandbox = false;
        let mut body_lines = Vec::new();
        for rule in &report.allow_rules {
            let prefix = tars_governance::escape_untrusted_text(&rule.prefix.join(" "));
            if rule.outside_sandbox {
                has_outside_sandbox = true;
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::RuleOutsideSandbox,
                    text: format!("  allow: {prefix}  [OUTSIDE SANDBOX]"),
                });
            } else {
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::Rule,
                    text: format!("  allow: {prefix}"),
                });
            }
        }
        if let Some(diff) = &report.diff {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: String::new(),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Heading,
                text: "Changes since last trusted version:".into(),
            });
            for line in diff.lines() {
                let escaped = tars_governance::escape_untrusted_text(line);
                let kind = if escaped.starts_with('+') && !escaped.starts_with("+++") {
                    WorkspaceTrustLineKind::DiffAdd
                } else if escaped.starts_with('-') && !escaped.starts_with("---") {
                    WorkspaceTrustLineKind::DiffRemove
                } else if escaped.starts_with("@@") {
                    WorkspaceTrustLineKind::DiffHunk
                } else {
                    WorkspaceTrustLineKind::Plain
                };
                body_lines.push(WorkspaceTrustLine {
                    kind,
                    text: escaped,
                });
            }
        }
        Some(Self {
            file_path,
            has_outside_sandbox,
            body_lines,
            scroll: 0,
        })
    }
}

/// Untrusted workspace `.tars/agents/*.md` preset trust prompt shown on open.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceAgentsTrustPrompt {
    pub(crate) agents_dir: std::path::PathBuf,
    pub(crate) has_replace_all: bool,
    pub(crate) body_lines: Vec<WorkspaceTrustLine>,
    pub(crate) scroll: usize,
}

impl WorkspaceAgentsTrustPrompt {
    pub(crate) fn from_report(
        report: &tars_catalog::agents::WorkspaceAgentsReport,
    ) -> Option<Self> {
        if report.trusted || report.untrusted_agents.is_empty() || !report.can_trust {
            return None;
        }
        let agents_dir = report
            .agents_dir
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from(".tars/agents"));
        let mut has_replace_all = false;
        let mut body_lines = Vec::with_capacity(report.untrusted_agents.len() * 2);
        if !report.untrusted_agent_details.is_empty() {
            for detail in &report.untrusted_agent_details {
                let escaped = tars_governance::escape_untrusted_text(&detail.name);
                let is_replace =
                    detail.system_prompt_mode == tars_catalog::agents::SystemPromptMode::ReplaceAll;
                if is_replace {
                    has_replace_all = true;
                }
                body_lines.push(WorkspaceTrustLine {
                    kind: if is_replace {
                        WorkspaceTrustLineKind::RuleOutsideSandbox
                    } else {
                        WorkspaceTrustLineKind::Rule
                    },
                    text: if is_replace {
                        format!("  agent: {escaped}  [REPLACE ALL SYSTEM PROMPT]")
                    } else {
                        format!("  agent: {escaped}")
                    },
                });
                let mut meta_parts = Vec::new();
                if is_replace {
                    meta_parts.push("system_prompt_mode=replace_all".to_owned());
                }
                if let Some(tools) = &detail.tools {
                    let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
                    meta_parts.push(format!("tools=[{}]", names.join(", ")));
                }
                if let Some(mcp) = &detail.mcp {
                    let ids: Vec<String> = mcp
                        .iter()
                        .map(|id| tars_governance::escape_untrusted_text(id))
                        .collect();
                    meta_parts.push(format!("mcp=[{}]", ids.join(", ")));
                }
                if let Some(mp) = &detail.model_profile {
                    meta_parts.push(format!(
                        "model.profile={}",
                        tars_governance::escape_untrusted_text(mp)
                    ));
                }
                if !meta_parts.is_empty() {
                    body_lines.push(WorkspaceTrustLine {
                        kind: if is_replace {
                            WorkspaceTrustLineKind::Heading
                        } else {
                            WorkspaceTrustLineKind::Plain
                        },
                        text: format!("    {}", meta_parts.join(" · ")),
                    });
                }
            }
        } else {
            for name in &report.untrusted_agents {
                let escaped = tars_governance::escape_untrusted_text(name);
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::Rule,
                    text: format!("  agent: {escaped}"),
                });
            }
        }
        if !report.diagnostics.is_empty() {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: String::new(),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Heading,
                text: "Diagnostics while scanning .tars/agents/:".into(),
            });
            for diag in &report.diagnostics {
                let path = tars_governance::escape_untrusted_text(&diag.path.display().to_string());
                let msg = tars_governance::escape_untrusted_text(&diag.message);
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::Plain,
                    text: format!("  {path}: {msg}"),
                });
            }
        }
        Some(Self {
            agents_dir,
            has_replace_all,
            body_lines,
            scroll: 0,
        })
    }
}

/// Untrusted, modified, or invalid workspace `.tars/workspace.toml` trust prompt shown on open.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceConfigTrustPrompt {
    pub(crate) file_path: std::path::PathBuf,
    pub(crate) error_reason: Option<String>,
    pub(crate) body_lines: Vec<WorkspaceTrustLine>,
    pub(crate) scroll: usize,
}

impl WorkspaceConfigTrustPrompt {
    pub(crate) fn from_report(
        report: &tars_app::application::WorkspaceConfigReport,
    ) -> Option<Self> {
        if report.trusted {
            return None;
        }
        if !report.can_trust && report.error_reason.is_none() {
            return None;
        }
        let file_path = report
            .file_path
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from(".tars/workspace.toml"));
        let mut body_lines = Vec::new();
        if let Some(reason) = &report.error_reason {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::RuleOutsideSandbox,
                text: format!(
                    "  error: {}",
                    tars_governance::escape_untrusted_text(reason)
                ),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: "  Fix .tars/workspace.toml and reopen, or press n / Esc.".into(),
            });
        } else {
            if let Some(profile) = &report.default_profile {
                let escaped = tars_governance::escape_untrusted_text(profile);
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::Rule,
                    text: format!("  default_profile: {escaped}"),
                });
                if report.requires_workspace_agents_trust {
                    body_lines.push(WorkspaceTrustLine {
                        kind: WorkspaceTrustLineKind::Heading,
                        text: "  Note: targets .tars/agents/; also requires trusting workspace agents.".into(),
                    });
                }
            } else {
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::Plain,
                    text: "  (bounded workspace defaults only; no default_profile override)".into(),
                });
            }
            if report.schema_v9_unavailable {
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::Heading,
                    text: "  Note: SQLite store is schema v9; trusting upgrades it to v10.".into(),
                });
            }
        }
        if let Some(diff) = &report.diff {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: String::new(),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Heading,
                text: "Changes since last trusted version:".into(),
            });
            for line in diff.lines() {
                let escaped = tars_governance::escape_untrusted_text(line);
                let kind = if escaped.starts_with('+') && !escaped.starts_with("+++") {
                    WorkspaceTrustLineKind::DiffAdd
                } else if escaped.starts_with('-') && !escaped.starts_with("---") {
                    WorkspaceTrustLineKind::DiffRemove
                } else if escaped.starts_with("@@") {
                    WorkspaceTrustLineKind::DiffHunk
                } else {
                    WorkspaceTrustLineKind::Plain
                };
                body_lines.push(WorkspaceTrustLine {
                    kind,
                    text: escaped,
                });
            }
        }
        Some(Self {
            file_path,
            error_reason: report.error_reason.clone(),
            body_lines,
            scroll: 0,
        })
    }
}

/// Untrusted or malformed workspace `.tars/mcp.json` trust prompt shown on open.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceMcpTrustPrompt {
    pub(crate) file_path: std::path::PathBuf,
    pub(crate) malformed_reason: Option<String>,
    pub(crate) body_lines: Vec<WorkspaceTrustLine>,
    pub(crate) scroll: usize,
}

impl WorkspaceMcpTrustPrompt {
    pub(crate) fn from_open(
        report: &tars_extensions::mcp::WorkspaceMcpReport,
        prompt: Option<&tars_extensions::mcp::WorkspaceMcpTrustPrompt>,
    ) -> Option<Self> {
        let prompt = prompt?;
        if report.trusted {
            return None;
        }
        if !report.can_trust && prompt.malformed_reason.is_none() {
            return None;
        }
        let file_path = report
            .file_path
            .clone()
            .unwrap_or_else(|| prompt.workspace_root.join(".tars").join("mcp.json"));
        let mut body_lines = Vec::new();
        if let Some(reason) = &prompt.malformed_reason {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::RuleOutsideSandbox,
                text: format!(
                    "  error: {}",
                    tars_governance::escape_untrusted_text(reason)
                ),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: "  Zero workspace MCP servers were started. Fix .tars/mcp.json and reopen, or press n / Esc.".into(),
            });
        }
        for server in &prompt.servers {
            let id = tars_governance::escape_untrusted_text(&server.id);
            let (transport, target) = if let Some(cmd) = &server.command {
                let cmd_esc = tars_governance::escape_untrusted_text(cmd);
                let target = if server.args.is_empty() {
                    cmd_esc
                } else {
                    let args: Vec<String> = server
                        .args
                        .iter()
                        .map(|a| tars_governance::escape_untrusted_text(a))
                        .collect();
                    format!("{cmd_esc} {}", args.join(" "))
                };
                ("stdio", target)
            } else if let Some(url) = &server.url {
                ("http", tars_governance::escape_untrusted_text(url))
            } else {
                ("unknown", String::new())
            };
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Rule,
                text: format!("  server: {id} ({transport}) -> {target}"),
            });
            let approval = match server.approval {
                tars_kernel::definition::McpApproval::Prompt => "prompt",
                tars_kernel::definition::McpApproval::Writes => "writes",
                tars_kernel::definition::McpApproval::Approve => "approve",
            };
            let mut details = vec![format!("approval={approval}")];
            if !server.env.is_empty() {
                let keys: Vec<String> = server
                    .env
                    .keys()
                    .map(|k| tars_governance::escape_untrusted_text(k))
                    .collect();
                details.push(format!("env=[{}]", keys.join(", ")));
            }
            if !server.headers.is_empty() {
                let keys: Vec<String> = server
                    .headers
                    .keys()
                    .map(|k| tars_governance::escape_untrusted_text(k))
                    .collect();
                details.push(format!("headers=[{}]", keys.join(", ")));
            }
            if server.required {
                details.push("required".into());
            }
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: format!("    {}", details.join(" · ")),
            });
        }
        if let Some(diff) = &prompt.diff {
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: String::new(),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Heading,
                text: "Changes since last trusted version:".into(),
            });
            for line in diff.lines() {
                let escaped = tars_governance::escape_untrusted_text(line);
                let kind = if escaped.starts_with('+') && !escaped.starts_with("+++") {
                    WorkspaceTrustLineKind::DiffAdd
                } else if escaped.starts_with('-') && !escaped.starts_with("---") {
                    WorkspaceTrustLineKind::DiffRemove
                } else if escaped.starts_with("@@") {
                    WorkspaceTrustLineKind::DiffHunk
                } else {
                    WorkspaceTrustLineKind::Plain
                };
                body_lines.push(WorkspaceTrustLine {
                    kind,
                    text: escaped,
                });
            }
        }
        Some(Self {
            file_path,
            malformed_reason: prompt.malformed_reason.clone(),
            body_lines,
            scroll: 0,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(in super::super) enum VisibleWorkspaceTrustKind {
    Rules,
    Agents,
    Mcp,
    Config,
}

#[derive(Clone, PartialEq, Eq)]
pub(in super::super) struct VisibleWorkspaceTrust {
    pub(in super::super) key: Key,
    pub(in super::super) kind: VisibleWorkspaceTrustKind,
}
