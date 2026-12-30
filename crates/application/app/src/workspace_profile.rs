//! Read-only resolution of trusted `.tars/workspace.toml` and unified Agent Profiles
//! for new sessions.
//!
//! Precedence (highest to lowest):
//! 1. Explicit CLI flags
//! 2. Trusted `<workspace_root>/.tars/workspace.toml` + resolved `default_profile`
//!    (skipping `model.profile` under `--no-config`)
//! 3. Global `config.toml` (`--profile <name>` or global `default_profile`)
//! 4. Built-in defaults
//!
//! This module never creates `<store_root>/tars.db`, never migrates an older
//! SQLite schema, never mutates `~/.tars/config.toml`, and fails closed whenever
//! `workspace_config` (or, for workspace-defined profiles, `workspace_agents`) is
//! untrusted or modified.

mod trust;

pub use trust::{
    ArtifactDigestStatus, WorkspaceAgentsSummary, WorkspaceArtifactKind, WorkspaceConfigSummary,
    WorkspaceTrustError, WorkspaceTrustSummary, confirm_workspace_artifact_trust,
    inspect_workspace_trust_summary, pre_trust_workspace_artifacts,
};

use std::path::{Path, PathBuf};
use tars_catalog::agents::{AgentDiscovery, AgentPreset, AgentPresetSource, scan_workspace_agents};
use tars_config::workspace_config::{
    WorkspaceConfig, apply_workspace_config_defaults, load_workspace_config,
};
use tars_config::{DefinitionOverrides, StaticCustomOverride};
use tars_kernel::definition::{BuiltinTool, SessionDefinition, SystemPromptMode, WorkspaceTool};
use tars_store_sqlite::{SessionStore, sha256_hex};

/// Read-only trust state of a content-pinned `.tars/` artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactTrustState {
    /// File or directory is absent (no trust required).
    Absent,
    /// Snapshot matches the persisted SHA-256 content-pinned row in SQLite.
    Trusted,
    /// File is present with no matching trust record in SQLite.
    Untrusted,
    /// File differs from the previously trusted snapshot in SQLite.
    Modified,
    /// Existing SQLite DB uses schema `< 10` so `workspace_config` cannot be verified.
    UnavailableSchemaV9,
    /// File failed strict parsing or symlink/safety checks.
    Invalid,
}

impl ArtifactTrustState {
    /// Stable lowercase status string for text and JSON diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
            Self::Modified => "modified",
            Self::UnavailableSchemaV9 => "unavailable (schema v9)",
            Self::Invalid => "invalid",
        }
    }
}

/// Inputs for read-only workspace profile resolution.
pub struct WorkspaceProfileInput<'a> {
    /// Candidate workspace root directory, if any.
    pub workspace_root: Option<&'a Path>,
    /// Store root used solely for read-only trust checks (never created or migrated).
    pub store_dir: Option<&'a Path>,
    /// Global user configuration directory (for `<config_dir>/agents/*.md`).
    pub config_dir: Option<&'a Path>,
    /// Configured `agent_dirs` override from global config / CLI.
    pub agent_dirs: &'a [PathBuf],
    /// Whether `--no-config` was specified (skips resolving `model.profile` against `config.toml`).
    pub config_disabled: bool,
    /// Whether CLI explicitly specified `--profile`.
    pub explicit_cli_profile: bool,
    /// Whether CLI explicitly specified `--system` or `--system-file`.
    pub explicit_cli_system: bool,
    /// Whether `<workspace_root>/.tars/agents` scanning is enabled.
    pub include_workspace_agents: bool,
}

/// Outcome of resolving `.tars/workspace.toml` and its selected `default_profile`.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceProfileResolution {
    /// Loaded `.tars/workspace.toml`, when present and syntactically valid.
    pub workspace_config: Option<WorkspaceConfig>,
    /// Trust state of `.tars/workspace.toml`.
    pub config_trust: Option<ArtifactTrustState>,
    /// Trust state of `.tars/agents/*.md` when scanned.
    pub agents_trust: Option<ArtifactTrustState>,
    /// Active resolved Agent Profile (only `Some` when dual trust gate passes).
    pub active_agent_profile: Option<AgentPreset>,
    /// Effective `model.profile` name to select from global `config.toml`, when applicable.
    pub model_profile_override: Option<String>,
    /// Effective `system_prompt_mode` to apply to the new session's [`SessionDefinition`].
    pub system_prompt_mode: SystemPromptMode,
    /// Non-fatal informational or fail-closed diagnostic messages.
    pub diagnostics: Vec<String>,
    /// Whether `.tars/workspace.toml` passed trust (and, if needed, `workspace_agents` trust).
    pub active: bool,
}

/// Read-only inspection of `workspace.toml` trust state against `<store_dir>/tars.db`.
pub fn inspect_workspace_config_trust(
    store_dir: Option<&Path>,
    workspace_root: &Path,
) -> (ArtifactTrustState, Option<WorkspaceConfig>, Option<String>) {
    let loaded = match load_workspace_config(workspace_root) {
        Ok(Some(loaded)) => loaded,
        Ok(None) => return (ArtifactTrustState::Absent, None, None),
        Err(err) => return (ArtifactTrustState::Invalid, None, Some(err.to_string())),
    };
    let Some(store_dir) = store_dir else {
        return (ArtifactTrustState::Untrusted, Some(loaded.config), None);
    };
    let store = SessionStore::new(store_dir.to_path_buf());
    let version = match store.read_schema_version() {
        Ok(v) => v,
        Err(err) => {
            return (
                ArtifactTrustState::Untrusted,
                Some(loaded.config),
                Some(format!("failed to inspect SQLite store: {err}")),
            );
        }
    };
    if version.is_some_and(|v| v < 10) {
        return (
            ArtifactTrustState::UnavailableSchemaV9,
            Some(loaded.config),
            None,
        );
    }
    match store.read_workspace_config_trust(&loaded.workspace_root) {
        Ok(Some(prev)) => {
            if sha256_hex(prev.as_bytes()) == sha256_hex(loaded.raw_text.as_bytes()) {
                (ArtifactTrustState::Trusted, Some(loaded.config), None)
            } else {
                (ArtifactTrustState::Modified, Some(loaded.config), None)
            }
        }
        Ok(None) => (ArtifactTrustState::Untrusted, Some(loaded.config), None),
        Err(err) => (
            ArtifactTrustState::Untrusted,
            Some(loaded.config),
            Some(format!("failed to read workspace_config trust: {err}")),
        ),
    }
}

/// Read-only inspection of `.tars/agents/*.md` trust state against `<store_dir>/tars.db`.
pub fn inspect_workspace_agents_trust(
    store_dir: Option<&Path>,
    workspace_root: &Path,
) -> (ArtifactTrustState, Vec<AgentPreset>, Vec<String>) {
    let snap = scan_workspace_agents(workspace_root);
    let diag_msgs: Vec<String> = snap.diagnostics.iter().map(|d| d.message.clone()).collect();
    if snap.manifest_text.is_empty() {
        return (ArtifactTrustState::Absent, Vec::new(), diag_msgs);
    }
    let Some(store_dir) = store_dir else {
        return (ArtifactTrustState::Untrusted, snap.presets, diag_msgs);
    };
    let store = SessionStore::new(store_dir.to_path_buf());
    match store.read_workspace_agents_trust(&snap.workspace_root) {
        Ok(Some(prev)) => {
            if prev == snap.manifest_text {
                (ArtifactTrustState::Trusted, snap.presets, diag_msgs)
            } else {
                (ArtifactTrustState::Modified, snap.presets, diag_msgs)
            }
        }
        Ok(None) => (ArtifactTrustState::Untrusted, snap.presets, diag_msgs),
        Err(_) => (ArtifactTrustState::Untrusted, snap.presets, diag_msgs),
    }
}

/// Resolve trusted `.tars/workspace.toml` and its selected unified Agent Profile without
/// mutating any file or database.
pub fn resolve_workspace_profile(input: &WorkspaceProfileInput<'_>) -> WorkspaceProfileResolution {
    let mut out = WorkspaceProfileResolution::default();
    let Some(ws_root) = input.workspace_root else {
        return out;
    };
    let (cfg_trust, cfg, err) = inspect_workspace_config_trust(input.store_dir, ws_root);
    out.config_trust = Some(cfg_trust);
    if let Some(msg) = err {
        out.diagnostics.push(msg);
    }
    let Some(cfg) = cfg else {
        return out;
    };
    out.workspace_config = Some(cfg.clone());

    if cfg_trust != ArtifactTrustState::Trusted {
        match cfg_trust {
            ArtifactTrustState::UnavailableSchemaV9 => out.diagnostics.push(
                ".tars/workspace.toml trust unavailable (SQLite schema v9); run a persistent session with --trust-workspace-config to upgrade and trust".into(),
            ),
            ArtifactTrustState::Untrusted => out.diagnostics.push(
                ".tars/workspace.toml is untrusted; ignored until confirmed with --trust-workspace-config".into(),
            ),
            ArtifactTrustState::Modified => out.diagnostics.push(
                ".tars/workspace.toml was modified since last trust; ignored until re-confirmed with --trust-workspace-config".into(),
            ),
            _ => {}
        }
        return out;
    }

    let include_ws_agents = cfg
        .include_workspace_agents
        .unwrap_or(input.include_workspace_agents);
    let (agents_trust, ws_presets, agent_diags) = if include_ws_agents {
        inspect_workspace_agents_trust(input.store_dir, ws_root)
    } else {
        (ArtifactTrustState::Absent, Vec::new(), Vec::new())
    };
    out.agents_trust = Some(agents_trust);
    out.diagnostics.extend(agent_diags);

    let Some(profile_name) = cfg.default_profile.as_deref() else {
        out.active = true;
        return out;
    };

    // Check if the requested profile name lives in workspace `.tars/agents/*.md`.
    let targets_workspace_preset = ws_presets.iter().any(|p| p.name == profile_name);
    if targets_workspace_preset && agents_trust != ArtifactTrustState::Trusted {
        out.diagnostics.push(format!(
            "workspace default_profile '{profile_name}' resolves to .tars/agents/ which is {}; both workspace_config and workspace_agents must be trusted",
            agents_trust.as_str()
        ));
        return out;
    }

    let trusted_ws_presets = if agents_trust == ArtifactTrustState::Trusted {
        ws_presets.as_slice()
    } else {
        &[]
    };
    let discovery =
        AgentDiscovery::discover(input.config_dir, input.agent_dirs, trusted_ws_presets);
    let Some(preset) = discovery.registry.get(profile_name).cloned() else {
        out.diagnostics.push(format!(
            "workspace default_profile '{profile_name}' not found in built-in, user, or trusted workspace Agent Profiles"
        ));
        return out;
    };

    // Enforce dual trust gate if resolved preset originated from workspace.
    if preset.source == AgentPresetSource::Workspace && agents_trust != ArtifactTrustState::Trusted
    {
        out.diagnostics.push(format!(
            "workspace default_profile '{profile_name}' requires trusted workspace_agents"
        ));
        return out;
    }

    if !input.explicit_cli_profile
        && !input.config_disabled
        && let Some(model) = &preset.model
        && let Some(mp) = &model.profile
    {
        out.model_profile_override = Some(mp.clone());
    }
    if !input.explicit_cli_system && preset.role_prompt.is_some() {
        out.system_prompt_mode = preset.system_prompt_mode;
    }
    out.active_agent_profile = Some(preset);
    out.active = true;
    out
}

/// Apply an active [`WorkspaceProfileResolution`] onto [`DefinitionOverrides`] without
/// overwriting any explicit CLI flag already present in `overrides`.
pub fn apply_resolution_to_overrides(
    resolution: &WorkspaceProfileResolution,
    overrides: &mut DefinitionOverrides,
) {
    if !resolution.active {
        return;
    }
    if let Some(cfg) = &resolution.workspace_config {
        apply_workspace_config_defaults(cfg, overrides);
    }
    let Some(preset) = &resolution.active_agent_profile else {
        return;
    };
    overrides.agent_search.clone_from(&preset.tool_search);
    if overrides.prelude.static_custom.is_none()
        && let Some(prompt) = &preset.role_prompt
    {
        overrides.prelude.static_custom = Some(StaticCustomOverride::Inline(prompt.clone()));
    }
    if overrides.tools.is_none()
        && let Some(tools) = &preset.tools
    {
        let ws_tools: Vec<WorkspaceTool> = tools
            .iter()
            .filter_map(|t| match t {
                BuiltinTool::Workspace(wt) => Some(*wt),
                _ => None,
            })
            .collect();
        overrides.tools = Some(ws_tools);
    }
    if overrides.mcp.is_none()
        && let Some(mcp_ids) = &preset.mcp
    {
        overrides.mcp = Some(mcp_ids.clone());
    }
    if overrides.max_model_rounds.is_none()
        && let Some(rounds) = preset.max_model_rounds
    {
        overrides.max_model_rounds = Some(rounds);
    }
    if overrides.timeout_secs.is_none()
        && let Some(secs) = preset.timeout_secs
    {
        overrides.timeout_secs = Some(secs);
    }
    if let Some(model) = &preset.model {
        if overrides.model.is_none()
            && let Some(id) = &model.id
        {
            overrides.model = Some(id.clone());
        }
        if overrides.reasoning_effort.is_none()
            && !overrides.clear_reasoning_effort
            && let Some(effort) = &model.reasoning_effort
        {
            overrides.reasoning_effort = Some(effort.clone());
        }
        if overrides.temperature.is_none()
            && let Some(temp) = model.temperature
        {
            overrides.temperature = Some(temp.as_f32());
        }
        if overrides.max_output_tokens.is_none()
            && let Some(tokens) = model.max_output_tokens
        {
            overrides.max_output_tokens = Some(tokens);
        }
    }
}

/// Apply the resolved `system_prompt_mode` to a newly built [`SessionDefinition`].
pub fn apply_system_prompt_mode(
    resolution: &WorkspaceProfileResolution,
    definition: &mut SessionDefinition,
) {
    if resolution.active {
        definition.prelude.system_prompt_mode = resolution.system_prompt_mode;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tars_catalog::agents::scan_workspace_agents;

    fn write_ws_profile(ws: &Path, profile_name: &str, body: &str) {
        let agents_dir = ws.join(".tars").join("agents");
        fs::create_dir_all(&agents_dir).unwrap();
        fs::write(agents_dir.join(format!("{profile_name}.md")), body).unwrap();
    }

    #[test]
    fn dual_trust_gate_requires_both_config_and_agents_and_invalidates_on_edit() {
        let ws = tempfile::tempdir().unwrap();
        let store_dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(store_dir.path().to_path_buf());
        let dot_tars = ws.path().join(".tars");
        fs::create_dir_all(&dot_tars).unwrap();
        let ws_cfg = "schema_version = 1\ndefault_profile = \"reviewer\"\n[tool_search]\nmax_dynamic_tools = 4\n";
        fs::write(dot_tars.join("workspace.toml"), ws_cfg).unwrap();
        let agent_doc = "---\nname: reviewer\ndescription: Code reviewer\nsystem_prompt_mode: replace_all\nmodel:\n  profile: fast-model\ntool_search:\n  pinned_tools:\n    - mcp_mera_board__read\n  mode: always\n---\nYou review carefully.\n";
        write_ws_profile(ws.path(), "reviewer", agent_doc);

        let base_input = WorkspaceProfileInput {
            workspace_root: Some(ws.path()),
            store_dir: Some(store_dir.path()),
            config_dir: None,
            agent_dirs: &[],
            config_disabled: false,
            explicit_cli_profile: false,
            explicit_cli_system: false,
            include_workspace_agents: true,
        };

        // Neither trusted -> inactive, does not create tars.db
        let r0 = resolve_workspace_profile(&base_input);
        assert!(!r0.active);
        assert!(!store.db_path().exists());

        // Only workspace_config trusted -> still inactive (dual gate)
        store
            .write_workspace_config_trust(ws.path(), ws_cfg)
            .unwrap();
        let r1 = resolve_workspace_profile(&base_input);
        assert!(!r1.active);
        assert!(r1.active_agent_profile.is_none());

        // Both trusted -> active!
        let snap = scan_workspace_agents(ws.path());
        store
            .write_workspace_agents_trust(ws.path(), &snap.manifest_text)
            .unwrap();
        let r2 = resolve_workspace_profile(&base_input);
        assert!(r2.active);
        let mut overrides = DefinitionOverrides::default();
        apply_resolution_to_overrides(&r1, &mut overrides);
        assert!(overrides.workspace_search.is_none() && overrides.agent_search.is_none());
        apply_resolution_to_overrides(&r2, &mut overrides);
        assert_eq!(
            overrides.workspace_search.unwrap().max_dynamic_tools,
            Some(4)
        );
        assert_eq!(
            overrides.agent_search.unwrap().pinned_tools.unwrap(),
            ["mcp_mera_board__read"]
        );
        assert_eq!(r2.model_profile_override.as_deref(), Some("fast-model"));
        assert_eq!(r2.system_prompt_mode, SystemPromptMode::ReplaceAll);

        // Explicit --profile overrides model.profile
        let r_cli = resolve_workspace_profile(&WorkspaceProfileInput {
            explicit_cli_profile: true,
            ..base_input
        });
        assert!(r_cli.active);
        assert_eq!(r_cli.model_profile_override, None);

        // --no-config skips resolving model.profile against global config.toml
        let r_nocfg = resolve_workspace_profile(&WorkspaceProfileInput {
            config_disabled: true,
            ..base_input
        });
        assert!(r_nocfg.active);
        assert_eq!(r_nocfg.model_profile_override, None);

        // Explicit --system keeps Append mode
        let r_sys = resolve_workspace_profile(&WorkspaceProfileInput {
            explicit_cli_system: true,
            ..base_input
        });
        assert_eq!(r_sys.system_prompt_mode, SystemPromptMode::Append);

        // Editing agent file invalidates activation
        write_ws_profile(ws.path(), "reviewer", &format!("{agent_doc}\nExtra line."));
        let r_edit_agent = resolve_workspace_profile(&base_input);
        assert!(!r_edit_agent.active);

        // Restoring agent and editing workspace.toml invalidates activation
        write_ws_profile(ws.path(), "reviewer", agent_doc);
        fs::write(
            dot_tars.join("workspace.toml"),
            format!("{ws_cfg}auto_compact = false\n"),
        )
        .unwrap();
        let r_edit_cfg = resolve_workspace_profile(&base_input);
        assert!(!r_edit_cfg.active);
    }
}
