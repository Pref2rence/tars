//! Optional, negotiated sub-agent lifecycle notifications and cancellation RPC.
use super::{Error, ManagedSession, Result, invalid, s};
use agent_client_protocol::{JsonRpcMessage, JsonRpcRequest, UntypedMessage};
use serde_json::{Value, json};
use tars_execution::events::SessionEvent;
use tars_execution::session::ProgressUpdate;

pub(super) const KEY: &str = "tars.dev/sessionAgents";
pub(super) const NOTIFICATION: &str = "_tars/session/agent";
const CANCEL_METHOD: &str = "_tars/session/agent/cancel";
const MAX_SUMMARY_BYTES: usize = 256;

#[derive(Debug, Clone)]
pub(super) struct CancelRequest {
    pub session_id: s::SessionId,
    pub operation_id: String,
}

impl JsonRpcRequest for CancelRequest {
    type Response = Value;
}

impl JsonRpcMessage for CancelRequest {
    fn matches_method(method: &str) -> bool {
        method == CANCEL_METHOD
    }
    fn method(&self) -> &'static str {
        CANCEL_METHOD
    }
    fn to_untyped_message(&self) -> Result<UntypedMessage> {
        UntypedMessage::new(
            CANCEL_METHOD,
            json!({
                "sessionId": self.session_id,
                "operationId": self.operation_id,
            }),
        )
    }
    fn parse_message(method: &str, params: &Value) -> Result<Self> {
        if method != CANCEL_METHOD {
            return Err(Error::method_not_found());
        }
        let session_id = params["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or_else(|| invalid("expected sessionId"))?;
        let operation_id = params["operationId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or_else(|| invalid("expected operationId"))?;
        Ok(Self {
            session_id: s::SessionId::new(session_id),
            operation_id: operation_id.to_owned(),
        })
    }
}

fn clean_text(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let end = trimmed.floor_char_boundary(max_bytes);
    format!("{}…", &trimmed[..end])
}

/// Emit a negotiated child-agent lifecycle or summary notification.
/// Root-agent events are omitted so clients can display delegated work distinctly.
pub(super) fn report_event(
    session_id: &s::SessionId,
    session: &ManagedSession,
    cx: &super::Connection,
    event: &SessionEvent,
) {
    let root = session_id.0.as_ref();
    let payload = match event {
        SessionEvent::AgentRegistered {
            agent_id,
            name,
            preset_name,
            ..
        } if agent_id != root => {
            let mut body = json!({
                "sessionId": session_id,
                "agentId": agent_id,
                "name": clean_text(name, 96),
                "status": "registered",
            });
            if let Some(preset) = preset_name.as_deref().filter(|s| !s.is_empty()) {
                body["preset"] = json!(clean_text(preset, 96));
            }
            body
        }
        SessionEvent::OperationStateChanged {
            operation_id,
            target_agent_id,
            parent_operation_id,
            status,
            ..
        } if target_agent_id != root => {
            let snapshot = session.agent_snapshot(target_agent_id);
            let name = snapshot
                .as_ref()
                .map(|snap| clean_text(&snap.name, 96))
                .unwrap_or_else(|| "agent".to_owned());
            let mut body = json!({
                "sessionId": session_id,
                "agentId": target_agent_id,
                "name": name,
                "operationId": operation_id,
                "status": status.as_str(),
            });
            if let Some(preset) = snapshot
                .as_ref()
                .and_then(|snap| snap.preset_name.as_deref())
                .filter(|s| !s.is_empty())
            {
                body["preset"] = json!(clean_text(preset, 96));
            }
            if let Some(parent) = parent_operation_id.as_deref().filter(|s| !s.is_empty()) {
                body["parentOperationId"] = json!(parent);
            }
            body
        }
        SessionEvent::AgentProgress {
            agent_id,
            operation_id,
            progress,
            ..
        } if agent_id != root => {
            let ProgressUpdate::Tool(call) = &progress.update else {
                return;
            };
            let snapshot = session.agent_snapshot(agent_id);
            let name = snapshot
                .as_ref()
                .map(|snap| clean_text(&snap.name, 96))
                .unwrap_or_else(|| "agent".to_owned());
            let summary = clean_text(&format!("tool: {}", call.tool_name), MAX_SUMMARY_BYTES);
            json!({
                "sessionId": session_id,
                "agentId": agent_id,
                "name": name,
                "operationId": operation_id,
                "status": "running",
                "summary": summary,
            })
        }
        _ => return,
    };
    if let Ok(msg) = UntypedMessage::new(NOTIFICATION, payload) {
        let _ = cx.send_notification(msg);
    }
}
