//! Optional, negotiated workspace `.tars/` trust state summary and TOCTOU-safe
//! per-artifact confirmation RPC (`_tars/workspace/trust`).
//!
//! Strictly excludes folder-level trust (`trusted_workspaces`), config CRUD,
//! secret values, absolute paths, and raw instruction bodies.

use super::{Error, ManagedSession, Result, invalid, s};
use agent_client_protocol::{JsonRpcMessage, JsonRpcRequest, UntypedMessage};
use serde_json::{Value, json};
use std::path::Path;
use tars_app::workspace_profile::{
    WorkspaceArtifactKind, WorkspaceTrustError, confirm_workspace_artifact_trust,
    inspect_workspace_trust_summary,
};

pub(super) const KEY: &str = "tars.dev/workspaceTrust";
const TRUST_METHOD: &str = "_tars/workspace/trust";
const MAX_PROFILES: usize = 128;

#[derive(Debug, Clone)]
pub(super) struct TrustRequest {
    pub session_id: s::SessionId,
    pub artifact: WorkspaceArtifactKind,
    pub sha256: String,
}

impl JsonRpcRequest for TrustRequest {
    type Response = Value;
}

impl JsonRpcMessage for TrustRequest {
    fn matches_method(method: &str) -> bool {
        method == TRUST_METHOD
    }
    fn method(&self) -> &'static str {
        TRUST_METHOD
    }
    fn to_untyped_message(&self) -> Result<UntypedMessage> {
        UntypedMessage::new(
            TRUST_METHOD,
            json!({
                "sessionId": self.session_id,
                "artifact": self.artifact.as_str(),
                "sha256": self.sha256,
            }),
        )
    }
    fn parse_message(method: &str, params: &Value) -> Result<Self> {
        if method != TRUST_METHOD {
            return Err(Error::method_not_found());
        }
        let session_id = params["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or_else(|| invalid("expected sessionId"))?;
        let artifact = params["artifact"]
            .as_str()
            .and_then(WorkspaceArtifactKind::parse)
            .ok_or_else(|| invalid("unsupported artifact kind"))?;
        let sha256 = params["sha256"]
            .as_str()
            .filter(|d| {
                d.len() == 64
                    && d.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or_else(|| invalid("expected 64-character lowercase hex sha256"))?;
        Ok(Self {
            session_id: s::SessionId::new(session_id),
            artifact,
            sha256: sha256.to_owned(),
        })
    }
}

/// Build the bounded `workspace` field attached to `_tars/session/runtime` when
/// `tars.dev/workspaceTrust` was negotiated.
pub(super) fn snapshot_field(store_dir: &Path, session: &ManagedSession) -> Value {
    let def = session.definition();
    let mut available_profiles: Vec<String> = session
        .agent_registry_snapshot()
        .iter()
        .map(|p| p.name.clone())
        .collect();
    available_profiles.sort_unstable();
    let profiles_truncated = available_profiles.len() > MAX_PROFILES;
    available_profiles.truncate(MAX_PROFILES);

    let mode = def.prelude.system_prompt_mode.as_str();
    let Some(ws_root) = def.workspace_root.as_deref() else {
        return json!({
            "systemPromptMode": mode,
            "availableProfiles": available_profiles,
            "truncated": profiles_truncated,
        });
    };

    let summary = inspect_workspace_trust_summary(Some(store_dir), ws_root);
    let ws_cfg = json!({
        "status": summary.workspace_config.status.as_str(),
        "sha256": summary.workspace_config.sha256,
        "defaultProfile": summary.workspace_config.default_profile,
        "requiresWorkspaceAgents": summary.workspace_config.requires_workspace_agents,
        "active": summary.workspace_config.active,
        "diff": summary.workspace_config.diff,
    });
    let agent_profiles: Vec<Value> = summary
        .workspace_agents
        .profiles
        .into_iter()
        .map(|p| {
            let tools = p.tools.map(|list| {
                list.into_iter()
                    .map(|t| t.name().to_owned())
                    .collect::<Vec<_>>()
            });
            json!({
                "name": p.name,
                "systemPromptMode": p.system_prompt_mode.as_str(),
                "tools": tools,
                "mcp": p.mcp,
                "modelProfile": p.model_profile,
            })
        })
        .collect();
    let ws_agents = json!({
        "status": summary.workspace_agents.status.as_str(),
        "sha256": summary.workspace_agents.sha256,
        "profiles": agent_profiles,
        "truncated": summary.workspace_agents.truncated,
    });
    let permissions = json!({
        "status": summary.permissions_toml.status.as_str(),
        "sha256": summary.permissions_toml.sha256,
    });
    let mcp = json!({
        "status": summary.workspace_mcp.status.as_str(),
        "sha256": summary.workspace_mcp.sha256,
    });
    let commands_status = if summary.commands_count == 0 {
        "absent"
    } else if summary.commands_folder_trusted {
        "folder-trusted"
    } else {
        "folder-untrusted"
    };
    let commands = json!({
        "status": commands_status,
        "count": summary.commands_count,
    });

    json!({
        "defaultProfile": summary.workspace_config.default_profile,
        "systemPromptMode": mode,
        "availableProfiles": available_profiles,
        "truncated": profiles_truncated || summary.workspace_agents.truncated,
        "artifacts": {
            "workspaceConfig": ws_cfg,
            "workspaceAgents": ws_agents,
            "permissionsToml": permissions,
            "workspaceMcp": mcp,
            "commands": commands,
        }
    })
}

/// Confirm trust for one content-pinned `.tars/` artifact with strict TOCTOU checking.
pub(super) fn confirm(
    store_dir: &Path,
    session: &ManagedSession,
    req: &TrustRequest,
) -> Result<Value> {
    let ws_root = session
        .definition()
        .workspace_root
        .ok_or_else(|| invalid("session has no workspace root"))?;
    let verified_sha =
        confirm_workspace_artifact_trust(store_dir, &ws_root, req.artifact, &req.sha256).map_err(
            |err| match err {
                WorkspaceTrustError::InvalidDigest
                | WorkspaceTrustError::Absent(_)
                | WorkspaceTrustError::SymlinkRejected(_)
                | WorkspaceTrustError::InvalidArtifact { .. }
                | WorkspaceTrustError::HashMismatch { .. } => invalid(&err.to_string()),
                WorkspaceTrustError::Store(_) => super::failed("failed to persist workspace trust"),
            },
        )?;
    Ok(json!({
        "sessionId": req.session_id,
        "artifact": req.artifact.as_str(),
        "status": "trusted",
        "sha256": verified_sha,
        "requiresRestart": matches!(
            req.artifact,
            WorkspaceArtifactKind::WorkspaceConfig | WorkspaceArtifactKind::WorkspaceAgents
        ),
    }))
}
