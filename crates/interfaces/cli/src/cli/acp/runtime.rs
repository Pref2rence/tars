//! Optional, read-only diagnostics for an open TARS session.
use super::{Error, ManagedSession, Result, invalid, s};
use agent_client_protocol::{JsonRpcMessage, JsonRpcRequest, UntypedMessage};
use serde_json::{Value, json};

pub(super) const KEY: &str = "tars.dev/sessionRuntime";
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

pub(super) fn snapshot(id: &s::SessionId, session: &ManagedSession) -> Value {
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
    json!({
        "sessionId":id, "availableSkills":session.available_skills().len(),
        "loadedSkills":loaded.iter().take(128).collect::<Vec<_>>(),
        "mcp":mcp, "truncated":loaded.len()>128 || servers.len()>128,
        "backgroundTasks":session.active_background_tasks(), "context":context
    })
}
