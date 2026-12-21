//! Read-only diagnostics for `<workspace_root>/.tars/` assets and their distinct trust models.
//!
//! Never creates `<store_root>/tars.db`, never migrates an older database, and never
//! echoes credential values.

use super::types::{DoctorInput, DoctorItem, DoctorStatus, push_item};
use crate::workspace_profile::{
    ArtifactTrustState, inspect_workspace_agents_trust, inspect_workspace_config_trust,
};
use std::fs;
use std::path::Path;
use tars_catalog::agents::AgentDiscovery;
use tars_config::CredentialsStore;
use tars_config::mcp::{MAX_MCP_FILE_BYTES, read_mcp_file_nofollow};
use tars_config::rules_file::load_rules_file;
use tars_store_sqlite::{SessionStore, sha256_hex};

pub(super) fn check_workspace_dot_tars(
    input: &DoctorInput<'_>,
    ws_root: &Path,
    include_ws_skills: bool,
    include_ws_agents: bool,
    agent_dirs: &[std::path::PathBuf],
    items: &mut Vec<DoctorItem>,
) {
    let store = SessionStore::new(input.store_dir.to_path_buf());

    // 1. Content-pinned: .tars/workspace.toml (workspace_trust / workspace_config)
    let (cfg_trust, cfg, cfg_err) = inspect_workspace_config_trust(Some(input.store_dir), ws_root);
    match cfg_trust {
        ArtifactTrustState::Absent => {}
        ArtifactTrustState::Invalid => {
            push_item(
                items,
                "workspace_trust",
                "Workspace config (.tars/workspace.toml)",
                DoctorStatus::Fail,
                format!(
                    "content-pinned invalid: {}",
                    cfg_err.as_deref().unwrap_or("parse/safety error")
                ),
                Some("fix invalid or forbidden fields in .tars/workspace.toml".into()),
            );
        }
        ArtifactTrustState::UnavailableSchemaV9 => {
            push_item(
                items,
                "workspace_trust",
                "Workspace config (.tars/workspace.toml)",
                DoctorStatus::Warn,
                "content-pinned (workspace_trust): unavailable (schema v9)".to_owned(),
                Some("run a persistent session with --trust-workspace-config to upgrade SQLite to v10 and trust".into()),
            );
        }
        ArtifactTrustState::Trusted => {
            let profile_detail = cfg
                .as_ref()
                .and_then(|c| c.default_profile.as_deref())
                .map_or_else(String::new, |p| format!(", default_profile={p}"));
            push_item(
                items,
                "workspace_trust",
                "Workspace config (.tars/workspace.toml)",
                DoctorStatus::Ok,
                format!("content-pinned (workspace_trust): trusted{profile_detail}"),
                None,
            );
        }
        ArtifactTrustState::Untrusted | ArtifactTrustState::Modified => {
            let hint = if cfg_trust == ArtifactTrustState::Modified {
                "file changed since last trust; re-confirm with --trust-workspace-config"
            } else {
                "pass --trust-workspace-config on a persistent session to activate"
            };
            push_item(
                items,
                "workspace_trust",
                "Workspace config (.tars/workspace.toml)",
                DoctorStatus::Warn,
                format!("content-pinned (workspace_trust): {}", cfg_trust.as_str()),
                Some(hint.into()),
            );
        }
    }

    // 2. Content-pinned: .tars/agents/*.md (workspace_trust / workspace_agents)
    let (agents_trust, ws_presets, _) =
        inspect_workspace_agents_trust(Some(input.store_dir), ws_root);
    if agents_trust != ArtifactTrustState::Absent {
        let (status, hint) = match agents_trust {
            ArtifactTrustState::Trusted => (DoctorStatus::Ok, None),
            ArtifactTrustState::Modified => (
                DoctorStatus::Warn,
                Some("workspace agents changed since last trust; re-confirm with --trust-workspace-agents".into()),
            ),
            _ => (
                DoctorStatus::Warn,
                Some("pass --trust-workspace-agents on a persistent session to activate".into()),
            ),
        };
        push_item(
            items,
            "workspace_trust",
            "Workspace agents (.tars/agents/*.md)",
            status,
            format!(
                "content-pinned (workspace_trust): {} ({} preset(s))",
                agents_trust.as_str(),
                ws_presets.len()
            ),
            hint,
        );
    }

    // 3. Validate workspace default_profile target & its model.profile + credential (no secrets leaked)
    if let Some(ref ws_cfg) = cfg
        && let Some(profile_name) = ws_cfg.default_profile.as_deref()
    {
        let targets_ws = ws_presets.iter().any(|p| p.name == profile_name);
        let trusted_ws_slice = if include_ws_agents && agents_trust == ArtifactTrustState::Trusted {
            ws_presets.as_slice()
        } else {
            &[]
        };
        let discovery =
            AgentDiscovery::discover(input.config.config_dir(), agent_dirs, trusted_ws_slice);
        match discovery.registry.get(profile_name) {
            Some(preset) => {
                if let Some(model_cfg) = &preset.model
                    && let Some(mp_name) = &model_cfg.profile
                {
                    let model_profiles = input.config.model_profiles();
                    match model_profiles.get(mp_name) {
                        None => {
                            push_item(
                                items,
                                "workspace_trust",
                                format!("Agent Profile '{profile_name}' model.profile"),
                                DoctorStatus::Warn,
                                format!("missing global model profile '{mp_name}' in config.toml"),
                                Some(format!(
                                    "add [profiles.{mp_name}] to ~/.tars/config.toml or run `tars auth`"
                                )),
                            );
                        }
                        Some(mp) => {
                            if let tars_kernel::definition::CredentialRef::Store(cred_name) =
                                &mp.credential
                                && let Some(cred_path) = input.credentials_path
                            {
                                let has_cred = CredentialsStore::load_optional(cred_path)
                                    .ok()
                                    .flatten()
                                    .is_some_and(|s| s.get(cred_name).is_some());
                                if !has_cred {
                                    push_item(
                                        items,
                                        "workspace_trust",
                                        format!("Agent Profile '{profile_name}' credential"),
                                        DoctorStatus::Warn,
                                        format!(
                                            "credential '{cred_name}' not found in credentials.toml"
                                        ),
                                        Some(format!("run `tars auth set {cred_name} --stdin`")),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            None if targets_ws && agents_trust != ArtifactTrustState::Trusted => {
                push_item(
                    items,
                    "workspace_trust",
                    format!("Agent Profile '{profile_name}'"),
                    DoctorStatus::Warn,
                    format!(
                        "defined in .tars/agents/ which is {}; requires both workspace_config and workspace_agents trust",
                        agents_trust.as_str()
                    ),
                    Some("trust both .tars/workspace.toml (--trust-workspace-config) and .tars/agents/ (--trust-workspace-agents)".into()),
                );
            }
            None => {
                push_item(
                    items,
                    "workspace_trust",
                    format!("Agent Profile '{profile_name}'"),
                    DoctorStatus::Warn,
                    format!("default_profile '{profile_name}' not found in built-in, user, or trusted workspace Agent Profiles"),
                    Some("create the profile under ~/.tars/agents/ or .tars/agents/, or update default_profile in .tars/workspace.toml".into()),
                );
            }
        }
    }

    // 4. Content-pinned: .tars/permissions.toml (workspace_trust / permissions_toml)
    let rules_path = ws_root.join(".tars").join("permissions.toml");
    if let Ok(Some(loaded)) = load_rules_file(&rules_path) {
        let canon = fs::canonicalize(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
        let state = match store.read_workspace_rules_trust(&canon) {
            Ok(Some(prev)) if prev.as_bytes() == loaded.raw_text.as_bytes() => {
                ArtifactTrustState::Trusted
            }
            Ok(Some(_)) => ArtifactTrustState::Modified,
            Ok(None) | Err(_) => ArtifactTrustState::Untrusted,
        };
        let (status, hint) = match state {
            ArtifactTrustState::Trusted => (DoctorStatus::Ok, None),
            ArtifactTrustState::Modified => (
                DoctorStatus::Warn,
                Some("permissions.toml changed since last trust; re-confirm with --trust-workspace-rules".into()),
            ),
            _ => (
                DoctorStatus::Warn,
                Some("pass --trust-workspace-rules on a persistent session to activate allow rules".into()),
            ),
        };
        push_item(
            items,
            "workspace_trust",
            "Workspace permissions (.tars/permissions.toml)",
            status,
            format!(
                "content-pinned (workspace_trust): {} ({} rule(s))",
                state.as_str(),
                loaded.rules.len()
            ),
            hint,
        );
    }

    // 5. Content-pinned: .tars/mcp.json (workspace_trust / workspace_mcp)
    let mcp_path = ws_root.join(".tars").join("mcp.json");
    match read_mcp_file_nofollow(&mcp_path, MAX_MCP_FILE_BYTES) {
        Ok(Some(raw_text)) => {
            let canon = fs::canonicalize(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
            let state = match store.read_workspace_mcp_trust(&canon) {
                Ok(Some(prev))
                    if sha256_hex(prev.as_bytes()) == sha256_hex(raw_text.as_bytes()) =>
                {
                    ArtifactTrustState::Trusted
                }
                Ok(Some(_)) => ArtifactTrustState::Modified,
                Ok(None) | Err(_) => ArtifactTrustState::Untrusted,
            };
            let (status, hint) = match state {
                ArtifactTrustState::Trusted => (DoctorStatus::Ok, None),
                ArtifactTrustState::Modified => (
                    DoctorStatus::Warn,
                    Some("mcp.json changed since last trust; re-confirm with --trust-workspace-mcp".into()),
                ),
                _ => (
                    DoctorStatus::Warn,
                    Some("pass --trust-workspace-mcp on a persistent session to start workspace MCP servers".into()),
                ),
            };
            push_item(
                items,
                "workspace_trust",
                "Workspace MCP (.tars/mcp.json)",
                status,
                format!("content-pinned (workspace_trust): {}", state.as_str()),
                hint,
            );
        }
        Ok(None) => {}
        Err(err) => {
            push_item(
                items,
                "workspace_trust",
                "Workspace MCP (.tars/mcp.json)",
                DoctorStatus::Fail,
                format!("content-pinned invalid: {err}"),
                Some("fix invalid syntax or symlink in .tars/mcp.json".into()),
            );
        }
    }

    // 6. Folder-trusted: .tars/commands/*.md (trusted_workspaces)
    let commands_dir = ws_root.join(".tars").join("commands");
    if commands_dir.is_dir() {
        let count = fs::read_dir(&commands_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| !n.starts_with('.') && n.ends_with(".md"))
            })
            .count();
        if count > 0 {
            let folder_trusted = store.is_workspace_folder_trusted(ws_root).unwrap_or(false);
            let label_state = if folder_trusted {
                "folder-trusted"
            } else {
                "folder-untrusted"
            };
            push_item(
                items,
                "workspace_trust",
                "Workspace commands (.tars/commands/*.md)",
                if folder_trusted {
                    DoctorStatus::Ok
                } else {
                    DoctorStatus::Warn
                },
                format!("folder-trusted (trusted_workspaces): {label_state} ({count} command(s))"),
                (!folder_trusted).then(|| "open this workspace interactively and approve folder trust to enable custom commands".into()),
            );
        }
    }

    // 7. Discovery-toggle (not trust-gated): .tars/skills/
    let skills_dir = ws_root.join(".tars").join("skills");
    if skills_dir.is_dir() {
        let effective_enabled = cfg
            .as_ref()
            .filter(|_| cfg_trust == ArtifactTrustState::Trusted)
            .and_then(|c| c.include_workspace_skills)
            .unwrap_or(include_ws_skills);
        push_item(
            items,
            "workspace_trust",
            "Workspace skills (.tars/skills/)",
            DoctorStatus::Ok,
            format!(
                "discovery-toggle (not trust-gated): {}",
                if effective_enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            ),
            None,
        );
    }

    // 8. Resolution precedence summary
    let precedence = if cfg_trust == ArtifactTrustState::Trusted {
        let profile_note = cfg
            .as_ref()
            .and_then(|c| c.default_profile.as_deref())
            .map_or_else(
                || "workspace.toml".to_owned(),
                |p| format!("workspace.toml + default_profile '{p}'"),
            );
        format!("CLI > {profile_note} > global config.toml > defaults")
    } else {
        "CLI > global config.toml > defaults (workspace.toml inactive)".to_owned()
    };
    push_item(
        items,
        "workspace_trust",
        "Resolution order",
        DoctorStatus::Ok,
        precedence,
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use tars_config::{Config, ConfigSource};

    #[test]
    fn doctor_distinguishes_trust_mechanisms_and_never_creates_or_migrates_db() {
        let ws = tempfile::tempdir().unwrap();
        let store_dir = tempfile::tempdir().unwrap();
        let recovery_dir = tempfile::tempdir().unwrap();
        let dot_tars = ws.path().join(".tars");
        fs::create_dir_all(dot_tars.join("agents")).unwrap();
        fs::create_dir_all(dot_tars.join("commands")).unwrap();
        fs::create_dir_all(dot_tars.join("skills/demo")).unwrap();
        fs::write(
            dot_tars.join("workspace.toml"),
            "schema_version = 1\ndefault_profile = \"helper\"\n",
        )
        .unwrap();
        fs::write(
            dot_tars.join("agents/helper.md"),
            "---\nname: helper\ndescription: Helper\nmodel:\n  profile: missing-prof\n---\nHelp.\n",
        )
        .unwrap();
        fs::write(dot_tars.join("commands/hello.md"), "Say hello.\n").unwrap();
        fs::write(
            dot_tars.join("skills/demo/SKILL.md"),
            "---\nname: demo\ndescription: Demo\n---\nBody\n",
        )
        .unwrap();

        let config = Config::load(ConfigSource::Disabled).unwrap();
        let input = DoctorInput {
            version: "test",
            config: &config,
            config_path: None,
            config_disabled: true,
            profile: None,
            store_dir: store_dir.path(),
            recovery_dir: recovery_dir.path(),
            workspace_root: Some(ws.path()),
            active_tools: None,
            sandbox: None,
            external_tools: None,
            user_rules_path: None,
            credentials_path: None,
        };
        let mut items = Vec::new();
        check_workspace_dot_tars(&input, ws.path(), true, true, &[], &mut items);

        // Must never create tars.db
        assert!(!store_dir.path().join("tars.db").exists());

        let find = |needle: &str| {
            items
                .iter()
                .find(|i| i.label.contains(needle))
                .unwrap_or_else(|| panic!("missing item containing {needle:?}: {items:?}"))
        };
        assert!(find("workspace.toml").detail.contains("content-pinned"));
        assert!(find("workspace.toml").detail.contains("untrusted"));
        assert!(find("agents/*.md").detail.contains("content-pinned"));
        assert!(find("commands/*.md").detail.contains("folder-trusted"));
        assert!(find("commands/*.md").detail.contains("folder-untrusted"));
        assert!(find("skills/").detail.contains("discovery-toggle"));
        assert!(find("skills/").detail.contains("enabled"));
        assert!(find("Resolution order").detail.contains("CLI >"));
    }
}
