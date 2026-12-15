//! Workspace root, workspace tools, sandbox backend, and external ripgrep diagnostics.

use super::types::{DoctorInput, DoctorItem, DoctorStatus, effective_workspace_root, push_item};
use std::fs;
use tars_kernel::definition::{SessionDefinition, WorkspaceTool};
use tars_sandbox::{BackendId, SandboxStatus};
use tars_tools::external_tools::{ExternalTools, ToolSource};

pub(super) fn check_workspace_and_tools(
    input: &DoctorInput<'_>,
    resolved_profile: Option<&SessionDefinition>,
    sandbox: &SandboxStatus,
    items: &mut Vec<DoctorItem>,
) {
    if let Some(root) = effective_workspace_root(input, resolved_profile) {
        match fs::metadata(root) {
            Ok(meta) if meta.is_dir() => match fs::read_dir(root) {
                Ok(_) => push_item(
                    items,
                    "workspace",
                    "Workspace root",
                    DoctorStatus::Ok,
                    format!("readable ({})", root.display()),
                    None,
                ),
                Err(err) => push_item(
                    items,
                    "workspace",
                    "Workspace root",
                    DoctorStatus::Fail,
                    format!("unreadable ({}: {})", root.display(), err.kind()),
                    Some("check directory permissions".into()),
                ),
            },
            Ok(_) => push_item(
                items,
                "workspace",
                "Workspace root",
                DoctorStatus::Fail,
                format!("not a directory ({})", root.display()),
                None,
            ),
            Err(err) => push_item(
                items,
                "workspace",
                "Workspace root",
                DoctorStatus::Fail,
                format!("unavailable ({}: {})", root.display(), err.kind()),
                None,
            ),
        }
    } else {
        push_item(
            items,
            "workspace",
            "Workspace root",
            DoctorStatus::Ok,
            "none selected",
            None,
        );
    }

    let tools = input
        .active_tools
        .or_else(|| resolved_profile.map(|def| def.tools.as_slice()));
    if let Some(tools) = tools
        && !tools.is_empty()
    {
        let names = tools
            .iter()
            .map(|tool| tool.name())
            .collect::<Vec<_>>()
            .join(", ");
        push_item(
            items,
            "workspace",
            "Workspace tools",
            DoctorStatus::Ok,
            names,
            None,
        );

        let needs_sandbox = tools
            .iter()
            .any(|tool| matches!(tool, WorkspaceTool::RunCommand | WorkspaceTool::SearchText));
        if needs_sandbox && !sandbox.is_available() {
            push_item(
                items,
                "workspace",
                "Sandboxed tools",
                DoctorStatus::Warn,
                "run_command and search_text fail closed without a sandbox; find_files works without sandbox",
                Some("remove run_command/search_text from tools or run on a platform with sandbox support".into()),
            );
        }
    }
}

fn sandbox_unavailable_hint(sandbox: &SandboxStatus) -> String {
    let SandboxStatus::Unavailable(err) = sandbox else {
        return String::new();
    };
    let reason = err.reason.as_str();
    let is_bwrap = err.backend == BackendId::BWRAP;
    let missing_bwrap = reason.contains("bwrap executable not found")
        || (reason.contains("bubblewrap") && reason.contains("not found"));
    if missing_bwrap {
        return "install bubblewrap (e.g. `sudo apt install bubblewrap`); command execution and ripgrep search fail closed until bwrap is available".to_owned();
    }
    let mentions_userns_or_apparmor = [
        "AppArmor",
        "userns",
        "uid map",
        "RTM_NEWADDR",
        "Operation not permitted",
        "Permission denied",
    ]
    .iter()
    .any(|needle| reason.contains(needle));
    if (is_bwrap || cfg!(target_os = "linux")) && mentions_userns_or_apparmor {
        return "unprivileged user namespaces appear restricted for bwrap; on Ubuntu 24.04+ load an AppArmor userns profile for /usr/bin/bwrap or verify kernel.apparmor_restrict_unprivileged_userns".to_owned();
    }
    if is_bwrap || cfg!(target_os = "linux") {
        return "ensure `bubblewrap` (`bwrap`) and unprivileged user namespaces are available; command execution and ripgrep search fail closed when sandbox is unavailable".to_owned();
    }
    "command execution and ripgrep search fail closed when sandbox is unavailable".to_owned()
}

pub(super) fn check_sandbox(sandbox: &SandboxStatus, items: &mut Vec<DoctorItem>) {
    if sandbox.is_available() {
        push_item(
            items,
            "sandbox",
            "Sandbox",
            DoctorStatus::Ok,
            sandbox.to_string(),
            None,
        );
    } else {
        push_item(
            items,
            "sandbox",
            "Sandbox",
            DoctorStatus::Warn,
            sandbox.to_string(),
            Some(sandbox_unavailable_hint(sandbox)),
        );
    }
}

pub(super) fn check_external_tools(input: &DoctorInput<'_>, items: &mut Vec<DoctorItem>) {
    let owned;
    let tools = match input.external_tools {
        Some(existing) => existing,
        None => {
            owned = ExternalTools::resolve(input.config);
            &owned
        }
    };
    let rg = tools.rg();
    if rg.is_ready() {
        let mut detail = format!(
            "ready (version {}, source={})",
            rg.version.as_deref().unwrap_or("unknown"),
            rg.source
        );
        if let Some(path) = &rg.path {
            detail.push_str(&format!(", {}", path.display()));
        }
        push_item(
            items,
            "external_tools",
            "ripgrep (rg)",
            DoctorStatus::Ok,
            detail,
            None,
        );
    } else {
        let hint = match rg.source {
            ToolSource::Auto => {
                Some("run `tars tools install rg` or install ripgrep >= 14 on PATH".to_owned())
            }
            ToolSource::Managed => Some("run `tars tools install rg`".to_owned()),
            ToolSource::System => Some(
                "install ripgrep >= 14 on PATH or switch [external_tools] rg = \"managed\""
                    .to_owned(),
            ),
            ToolSource::Path(_) => {
                Some("verify [external_tools] rg path in config.toml".to_owned())
            }
        };
        push_item(
            items,
            "external_tools",
            "ripgrep (rg)",
            DoctorStatus::Warn,
            rg.unavailable_reason().unwrap_or("unavailable"),
            hint,
        );
    }
}
