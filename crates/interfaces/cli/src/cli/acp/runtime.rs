//! Optional, read-only diagnostics for an open TARS session.
use super::{Error, ManagedSession, Result, invalid, s};
use agent_client_protocol::{JsonRpcMessage, JsonRpcRequest, UntypedMessage};
use serde_json::{Value, json};

pub(super) const KEY: &str = "tars.dev/sessionRuntime";
pub(super) const CLIENT_IMAGES: &str = "tars.dev/clientMcpImages";
const METHOD: &str = "_tars/session/runtime";

#[derive(Debug, Clone)]
pub(super) struct Request(pub s::SessionId);

impl JsonRpcRequest for Request {
    type Response = Value;
}

impl JsonRpcMessage for Request {
    fn matches_method(method: &str) -> bool {
        method == METHOD
    }
    fn method(&self) -> &'static str {
        METHOD
    }
    fn to_untyped_message(&self) -> Result<UntypedMessage> {
        UntypedMessage::new(METHOD, json!({"sessionId":self.0}))
    }
    fn parse_message(method: &str, params: &Value) -> Result<Self> {
        if method != METHOD {
            return Err(Error::method_not_found());
        }
        let id = params["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or_else(|| invalid("expected sessionId"))?;
        Ok(Self(s::SessionId::new(id)))
    }
}

pub(super) fn snapshot(
    id: &s::SessionId,
    session: &ManagedSession,
    workspace_trust: Option<&std::path::Path>,
) -> Value {
    let mut loaded: Vec<_> = session.loaded_skill_digests().into_keys().collect();
    loaded.sort_unstable();
    let servers = session.mcp_status();
    let mcp: Vec<_> = servers
        .iter()
        .take(128)
        .map(|s| {
            json!({
                "id":s.id, "enabled":s.enabled, "ready":s.ready, "tools":s.ready_tools.len()
            })
        })
        .collect();
    let context = session.context_breakdown().ok().map(|c| {
        json!({
            "system":c.system_prelude_tokens, "instructions":c.instructions_tokens,
            "skillsAgents":c.skills_agents_tokens, "environment":c.env_tokens,
            "summaries":c.briefs_tokens, "conversation":c.conversation_tokens,
            "tools":c.tool_tokens, "media":c.media_tokens, "autoCompact":c.auto_compact
        })
    });
    let mut body = json!({
        "sessionId":id, "availableSkills":session.available_skills().len(),
        "loadedSkills":loaded.iter().take(128).collect::<Vec<_>>(),
        "mcp":mcp, "truncated":loaded.len()>128 || servers.len()>128,
        "backgroundTasks":session.active_background_tasks(), "context":context,
        "inputModalities":session.input_modalities()
    });
    if let Some(store_dir) = workspace_trust {
        body["workspace"] = super::workspace::snapshot_field(store_dir, session);
    }
    body
}

pub(super) const ACTIVITY: &str = "tars.dev/sessionActivity";

pub(super) fn metadata(caps: super::context::Capabilities) -> Option<s::Meta> {
    let mut meta = s::Meta::new();
    for (key, enabled) in [
        (KEY, caps.runtime),
        (CLIENT_IMAGES, caps.client_images),
        (ACTIVITY, caps.activity),
        (super::agents::KEY, caps.agents),
        (super::workspace::KEY, caps.workspace_trust),
    ] {
        if enabled {
            meta.insert(key.to_owned(), json!(1));
        }
    }
    (!meta.is_empty()).then_some(meta)
}

/// Sample only while the prompt is alive. Never cancel the turn on a
/// diagnostics transport error or leave a detached sampler behind.
pub(super) async fn report<T>(
    id: &s::SessionId,
    session: &ManagedSession,
    cx: super::Connection,
    run: impl Future<Output = T>,
) -> T {
    tokio::pin!(run);
    let mut last = None;
    loop {
        let count = session.active_background_tasks();
        if last != Some(count) {
            let sent = UntypedMessage::new(
                "_tars/session/activity",
                json!({"sessionId":id,"backgroundTasks":count}),
            )
            .and_then(|msg| cx.send_notification(msg));
            if sent.is_err() {
                return run.await;
            }
            last = Some(count);
        }
        tokio::select! {
            result = &mut run => return result,
            _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
        }
    }
}
