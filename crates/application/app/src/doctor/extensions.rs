//! User permissions, MCP server availability, AGENTS.md, skills, and agent presets checks.

use super::runtime::command_exists_without_spawning;
use super::types::{DoctorInput, DoctorItem, DoctorStatus, effective_workspace_root, push_item};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use tars_catalog::agents::{AgentDiscovery, scan_workspace_agents};
use tars_catalog::skills::SkillDiscovery;
use tars_config::rules_file::load_rules_file;
use tars_kernel::definition::SessionDefinition;

pub(super) fn check_permissions_mcp_prelude(
    input: &DoctorInput<'_>,
    resolved_profile: Option<&SessionDefinition>,
    items: &mut Vec<DoctorItem>,
) {
    if let Some(rules_path) = input.user_rules_path {
        match load_rules_file(rules_path) {
            Ok(Some(loaded)) => {
                push_item(
                    items,
                    "permissions",
                    "User permissions",
                    DoctorStatus::Ok,
                    format!("{} ({} rule(s))", rules_path.display(), loaded.rules.len()),
                    None,
                );
            }
            Ok(None) => {}
            Err(err) => {
                push_item(
                    items,
                    "permissions",
                    "User permissions",
                    DoctorStatus::Fail,
                    err.to_string(),
                    Some("fix invalid syntax or forbidden rules in permissions.toml".into()),
                );
            }
        }
    }

    if let Some(mcp_path) = input.config.mcp_source() {
        let mode_note = resolved_profile
            .map(|def| format!(", tool_search={}", def.tool_search.mode.as_str()))
            .unwrap_or_default();
        push_item(
            items,
            "mcp",
            "MCP config",
            DoctorStatus::Ok,
            format!(
                "loaded {} ({} server(s){mode_note})",
                mcp_path.display(),
                input.config.mcp_servers().len()
            ),
            None,
        );
    }
    let path_env = std::env::var_os("PATH");
    for (id, server) in input.config.mcp_servers() {
        let defer_note = match server.defer {
            Some(true) => ", defer=true",
            Some(false) => ", defer=false",
            None => "",
        };
        if let Some(cmd) = &server.command {
            if command_exists_without_spawning(cmd, path_env.as_deref()) {
                push_item(
                    items,
                    "mcp",
                    format!("MCP stdio '{id}'"),
                    DoctorStatus::Ok,
                    format!("command available ({cmd}{defer_note})"),
                    None,
                );
            } else {
                push_item(
                    items,
                    "mcp",
                    format!("MCP stdio '{id}'"),
                    DoctorStatus::Warn,
                    format!("command not found: {cmd}{defer_note}"),
                    Some(format!("install `{cmd}` or update `command` in mcp.json")),
                );
            }
        } else if let Some(defer) = server.defer {
            push_item(
                items,
                "mcp",
                format!("MCP http '{id}'"),
                DoctorStatus::Ok,
                format!("defer={defer}"),
                None,
            );
        }
    }

    let ws_root = effective_workspace_root(input, resolved_profile);

    if let Some(cfg_dir) = input.config.config_dir() {
        check_agents_md_file("User AGENTS.md", &cfg_dir.join("AGENTS.md"), false, items);
    }
    if let Some(root) = ws_root {
        check_agents_md_file("Workspace AGENTS.md", &root.join("AGENTS.md"), true, items);
    }

    let (skill_dirs, include_ws_skills) = if let Some(def) = resolved_profile {
        (
            def.prelude.skill_dirs.clone(),
            def.prelude.include_workspace_skills,
        )
    } else if let Some(dirs) = input.config.prelude_skill_dirs() {
        (
            dirs.to_vec(),
            input
                .config
                .prelude_include_workspace_skills()
                .unwrap_or(true),
        )
    } else {
        (
            default_existing_subdir(input.config.config_dir(), "skills"),
            input
                .config
                .prelude_include_workspace_skills()
                .unwrap_or(true),
        )
    };

    let skill_discovery = SkillDiscovery::discover(&skill_dirs, ws_root, include_ws_skills);
    push_item(
        items,
        "prelude",
        "Skills",
        DoctorStatus::Ok,
        format!("{} skill(s) discovered", skill_discovery.registry.len()),
        None,
    );
    if !skill_discovery.diagnostics.is_empty() {
        push_item(
            items,
            "prelude",
            "Skill diagnostics",
            DoctorStatus::Warn,
            format!("{} diagnostic(s)", skill_discovery.diagnostics.len()),
            skill_discovery
                .diagnostics
                .first()
                .map(|diag| diag.message.clone()),
        );
    }

    let (agent_dirs, include_ws_agents) = if let Some(def) = resolved_profile {
        (
            def.prelude.agent_dirs.clone(),
            def.prelude.include_workspace_agents,
        )
    } else if let Some(dirs) = input.config.prelude_agent_dirs() {
        (
            dirs.to_vec(),
            input
                .config
                .prelude_include_workspace_agents()
                .unwrap_or(true),
        )
    } else {
        (
            Vec::new(),
            input
                .config
                .prelude_include_workspace_agents()
                .unwrap_or(true),
        )
    };

    let non_ws_agents =
        AgentDiscovery::discover_non_workspace(input.config.config_dir(), &agent_dirs);
    let ws_snap = if include_ws_agents {
        ws_root.map(scan_workspace_agents)
    } else {
        None
    };
    let ws_count = ws_snap.as_ref().map_or(0, |snap| snap.presets.len());
    push_item(
        items,
        "prelude",
        "Agents",
        DoctorStatus::Ok,
        format!(
            "{} preset(s) (non-workspace), {ws_count} workspace preset(s)",
            non_ws_agents.registry.len()
        ),
        None,
    );
    let total_agent_diags =
        non_ws_agents.diagnostics.len() + ws_snap.as_ref().map_or(0, |snap| snap.diagnostics.len());
    if total_agent_diags > 0 {
        let hint = non_ws_agents
            .diagnostics
            .first()
            .or_else(|| ws_snap.as_ref().and_then(|snap| snap.diagnostics.first()))
            .map(|diag| diag.message.clone());
        push_item(
            items,
            "prelude",
            "Agent diagnostics",
            DoctorStatus::Warn,
            format!("{total_agent_diags} diagnostic(s)"),
            hint,
        );
    }

    if let Some(root) = ws_root {
        super::workspace_tars::check_workspace_dot_tars(
            input,
            root,
            include_ws_skills,
            include_ws_agents,
            &agent_dirs,
            items,
        );
    }
}

fn check_agents_md_file(label: &str, path: &Path, suggest_init: bool, items: &mut Vec<DoctorItem>) {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => push_item(
            items,
            "prelude",
            label,
            DoctorStatus::Ok,
            format!("present ({})", path.display()),
            None,
        ),
        Ok(_) => push_item(
            items,
            "prelude",
            label,
            DoctorStatus::Warn,
            format!("not a regular file ({})", path.display()),
            None,
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let detail = if suggest_init {
                format!("not present ({}; run /init to create)", path.display())
            } else {
                format!("not present ({})", path.display())
            };
            push_item(items, "prelude", label, DoctorStatus::Ok, detail, None);
        }
        Err(err) => push_item(
            items,
            "prelude",
            label,
            DoctorStatus::Warn,
            format!("unreadable ({}: {})", path.display(), err.kind()),
            None,
        ),
    }
}

fn default_existing_subdir(config_dir: Option<&Path>, subdir: &str) -> Vec<PathBuf> {
    let Some(dir) = config_dir else {
        return Vec::new();
    };
    let candidate = dir.join(subdir);
    match fs::canonicalize(&candidate) {
        Ok(canon) if fs::metadata(&canon).is_ok_and(|meta| meta.is_dir()) => vec![canon],
        _ => Vec::new(),
    }
}
