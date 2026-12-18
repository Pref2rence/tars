use super::{
    ClientStdio, ClosePolicy, Connection, MODES, ManagedSession, Result, Server, Session, Settings,
    failed, invalid, s, tools,
};
use causa::kernel::{BlockContent, ContentPart, Role, ToolResultStatus};
use std::{path::PathBuf, sync::Arc};
use tars_app::application::ApplicationError;
use tars_kernel::{ids::is_canonical_uuid, time::format_timestamp_utc};

pub(super) fn modes(current: &'static str) -> s::SessionModeState {
    s::SessionModeState::new(
        current,
        MODES
            .iter()
            .map(|&(id, label)| s::SessionMode::new(id, label))
            .collect(),
    )
}

fn check_id(id: &s::SessionId) -> Result<()> {
    if !is_canonical_uuid(&id.0) {
        return Err(s::Error::session_not_found(id.clone()).into());
    }
    Ok(())
}

impl Server {
    pub(super) async fn list(
        &self,
        req: s::ListSessionsRequest,
    ) -> Result<s::ListSessionsResponse> {
        if req.cursor.is_some() {
            return Err(invalid("unknown cursor"));
        }
        let filter = match req.cwd {
            Some(path) if !path.is_absolute() => return Err(invalid("absolute cwd required")),
            Some(path) => Some(path.canonicalize().unwrap_or(path)),
            None => None,
        };
        let mut rows = self
            .host()?
            .list()
            .await
            .map_err(|_| failed("cannot list sessions"))?;
        rows.sort_by_key(|row| {
            std::cmp::Reverse(row.record.as_ref().map_or(0, |rec| rec.updated_at_ms))
        });
        let sessions = rows
            .into_iter()
            .filter_map(|row| {
                let rec = row.record.ok()?;
                let root = rec.definition.workspace_root?;
                if filter.as_ref().is_some_and(|path| path != &root) {
                    return None;
                }
                let timestamp = format_timestamp_utc(rec.updated_at_ms)
                    .replace(" UTC", "Z")
                    .replace(' ', "T");
                Some(
                    s::SessionInfo::new(s::SessionId::new(row.conversation_id.as_str()), root)
                        .title(rec.title)
                        .updated_at(timestamp),
                )
            })
            .collect();
        Ok(s::ListSessionsResponse::new(sessions))
    }

    pub(super) async fn rename(
        &self,
        req: s::SetSessionTitleRequest,
    ) -> Result<s::SetSessionTitleResponse> {
        check_id(&req.session_id)?;
        let title = self
            .host()?
            .rename(req.session_id.0.as_ref().into(), Some(req.title))
            .await
            .map_err(|err| match err {
                ApplicationError::NotFound => s::Error::session_not_found(req.session_id).into(),
                ApplicationError::InvalidTitle(_) => invalid("invalid session title"),
                _ => failed("cannot rename session"),
            })?
            .ok_or_else(|| invalid("empty title"))?;
        Ok(s::SetSessionTitleResponse::new(title))
    }

    pub(super) async fn restore(
        &self,
        id: s::SessionId,
        cwd: PathBuf,
        servers: Vec<s::McpServer>,
        replay: Option<Connection>,
    ) -> Result<(&'static str, Vec<s::SessionConfigOption>)> {
        check_id(&id)?;
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err(invalid("cwd must be an absolute directory"));
        }
        let root = cwd
            .canonicalize()
            .map_err(|_| invalid("inaccessible cwd"))?;
        let clients = self.clients(servers)?;
        ClientStdio::preflight(&clients, &[], &[]).map_err(invalid)?;
        if let Ok(session) = self.session(&id) {
            if session.managed.definition().workspace_root.as_ref() != Some(&root)
                || session.clients != clients
            {
                return Err(invalid("active session workspace or MCP servers differ"));
            }
            let (session, _) = self.reserve(&id)?;
            let result = project(&session.settings, &session.managed, &id, replay).await;
            *session.active.lock().unwrap() = None;
            return result;
        }
        let managed = self
            .host()?
            .open_in_workspace(id.0.as_ref().into(), root, clients.clone())
            .await
            .map_err(|e| match e {
                ApplicationError::NotFound => s::Error::session_not_found(id.clone()).into(),
                _ => failed("cannot open saved session"),
            })?;
        let settings = Settings::new(&self.config, &managed);
        let result = project(&settings, &managed, &id, replay).await;
        if result.is_err() {
            self.host()?
                .close(&managed.target(), ClosePolicy::Save)
                .await
                .map_err(|_| failed("session close failed"))?;
        } else {
            self.sessions.lock().unwrap().insert(
                id,
                Arc::new(Session {
                    managed,
                    settings,
                    clients,
                    active: Default::default(),
                    last_work: Default::default(),
                }),
            );
        }
        result
    }
}

async fn project(
    settings: &Settings,
    managed: &ManagedSession,
    id: &s::SessionId,
    replay: Option<Connection>,
) -> Result<(&'static str, Vec<s::SessionConfigOption>)> {
    let mode = managed
        .permission_mode()
        .ok_or_else(|| failed("permission mode unavailable"))?
        .0;
    if let Some(cx) = replay {
        let session = managed.clone();
        // Resolve the entire expansion (including media) before emitting a single frame.
        let updates = tokio::task::spawn_blocking(move || history(&session))
            .await
            .map_err(|_| failed("history task failed"))??;
        for update in updates {
            cx.send_notification(s::SessionNotification::new(id.clone(), update))?;
        }
    }
    Ok((mode.as_str(), settings.options(managed, mode.as_str())))
}

fn history(session: &ManagedSession) -> Result<Vec<s::SessionUpdate>> {
    use s::SessionUpdate as Update;
    let expanded = session
        .expanded_conversation(None)
        .map_err(|_| failed("cannot read history"))?;
    if !expanded.unreadable_records.is_empty() {
        return Err(failed("incomplete session history"));
    }
    let mut updates = Vec::new();
    let vault = session.media_vault();
    let mut pending = std::collections::BTreeSet::new();
    for entry in expanded.blocks {
        let block = entry.block;
        match block.content() {
            BlockContent::Message { role, parts } => {
                let user = match (role, block.meta().source.as_deref()) {
                    (Role::User, Some("user")) => true,
                    (Role::Assistant, None | Some("assistant")) => false,
                    _ => continue,
                };
                for part in parts {
                    let content = match part {
                        ContentPart::Text(t) => t.0.clone().into(),
                        ContentPart::Media(m) => {
                            let (mime, data) = vault
                                .resolve_inline(&m.reference, &m.media_type)
                                .ok_or_else(|| failed("history image unavailable"))?;
                            s::ContentBlock::Image(s::ImageContent::new(data, mime))
                        }
                        ContentPart::Sealed(_) => continue,
                    };
                    let chunk = s::ContentChunk::new(content)
                        .message_id(s::MessageId::new(block.id().0.to_string()));
                    updates.push(if user {
                        Update::UserMessageChunk(chunk)
                    } else {
                        Update::AgentMessageChunk(chunk)
                    });
                }
            }
            BlockContent::ToolCall(call) => {
                pending.insert(block.id().0);
                updates.push(Update::ToolCall(
                    s::ToolCall::new(
                        s::ToolCallId::new(block.id().0.to_string()),
                        call.tool_name.clone(),
                    )
                    .name(call.tool_name.clone())
                    .kind(tools::kind(&call.tool_name))
                    .status(s::ToolCallStatus::Pending),
                ));
            }
            BlockContent::ToolResult(result) => {
                pending.remove(&result.call_block_id.0);
                let status = if result.status == ToolResultStatus::Succeeded {
                    s::ToolCallStatus::Completed
                } else {
                    s::ToolCallStatus::Failed
                };
                updates.push(Update::ToolCallUpdate(s::ToolCallUpdate::new(
                    s::ToolCallId::new(result.call_block_id.0.to_string()),
                    s::ToolCallUpdateFields::new().status(status),
                )));
            }
            BlockContent::ToolChange(_) => {}
        }
    }
    // An interrupted turn can leave a declaration without a result. As with
    // live progress, never leave a finished turn showing a running tool.
    for id in pending {
        updates.push(Update::ToolCallUpdate(s::ToolCallUpdate::new(
            s::ToolCallId::new(id.to_string()),
            s::ToolCallUpdateFields::new()
                .status(s::ToolCallStatus::Failed)
                .title("No confirmed result".to_owned()),
        )));
    }
    Ok(updates)
}
