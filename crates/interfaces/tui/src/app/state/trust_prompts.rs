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
            let prefix = tars_app::permission::escape_untrusted_text(&rule.prefix.join(" "));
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
                let escaped = tars_app::permission::escape_untrusted_text(line);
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
    pub(crate) body_lines: Vec<WorkspaceTrustLine>,
    pub(crate) scroll: usize,
}

impl WorkspaceAgentsTrustPrompt {
    pub(crate) fn from_report(report: &tars_app::agents::WorkspaceAgentsReport) -> Option<Self> {
        if report.trusted || report.untrusted_agents.is_empty() || !report.can_trust {
            return None;
        }
        let agents_dir = report
            .agents_dir
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from(".tars/agents"));
        let mut body_lines = Vec::with_capacity(report.untrusted_agents.len());
        for name in &report.untrusted_agents {
            let escaped = tars_app::permission::escape_untrusted_text(name);
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Rule,
                text: format!("  agent: {escaped}"),
            });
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
                let path =
                    tars_app::permission::escape_untrusted_text(&diag.path.display().to_string());
                let msg = tars_app::permission::escape_untrusted_text(&diag.message);
                body_lines.push(WorkspaceTrustLine {
                    kind: WorkspaceTrustLineKind::Plain,
                    text: format!("  {path}: {msg}"),
                });
            }
        }
        Some(Self {
            agents_dir,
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
        report: &tars_app::WorkspaceMcpReport,
        prompt: Option<&tars_app::WorkspaceMcpTrustPrompt>,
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
                    tars_app::permission::escape_untrusted_text(reason)
                ),
            });
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Plain,
                text: "  Zero workspace MCP servers were started. Fix .tars/mcp.json and reopen, or press n / Esc.".into(),
            });
        }
        for server in &prompt.servers {
            let id = tars_app::permission::escape_untrusted_text(&server.id);
            let (transport, target) = if let Some(cmd) = &server.command {
                let cmd_esc = tars_app::permission::escape_untrusted_text(cmd);
                let target = if server.args.is_empty() {
                    cmd_esc
                } else {
                    let args: Vec<String> = server
                        .args
                        .iter()
                        .map(|a| tars_app::permission::escape_untrusted_text(a))
                        .collect();
                    format!("{cmd_esc} {}", args.join(" "))
                };
                ("stdio", target)
            } else if let Some(url) = &server.url {
                ("http", tars_app::permission::escape_untrusted_text(url))
            } else {
                ("unknown", String::new())
            };
            body_lines.push(WorkspaceTrustLine {
                kind: WorkspaceTrustLineKind::Rule,
                text: format!("  server: {id} ({transport}) -> {target}"),
            });
            let approval = match server.approval {
                tars_app::definition::McpApproval::Prompt => "prompt",
                tars_app::definition::McpApproval::Writes => "writes",
                tars_app::definition::McpApproval::Approve => "approve",
            };
            let mut details = vec![format!("approval={approval}")];
            if !server.env.is_empty() {
                let keys: Vec<String> = server
                    .env
                    .keys()
                    .map(|k| tars_app::permission::escape_untrusted_text(k))
                    .collect();
                details.push(format!("env=[{}]", keys.join(", ")));
            }
            if !server.headers.is_empty() {
                let keys: Vec<String> = server
                    .headers
                    .keys()
                    .map(|k| tars_app::permission::escape_untrusted_text(k))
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
                let escaped = tars_app::permission::escape_untrusted_text(line);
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
}

#[derive(Clone, PartialEq, Eq)]
pub(in super::super) struct VisibleWorkspaceTrust {
    pub(in super::super) key: Key,
    pub(in super::super) kind: VisibleWorkspaceTrustKind,
}
