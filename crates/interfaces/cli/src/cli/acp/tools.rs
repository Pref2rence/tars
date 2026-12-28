mod results;

use super::{Connection, Result, s};
use causa::kernel::{BlockId, ToolResultStatus};
use s::{ToolCallStatus as Status, ToolKind};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use tars_execution::session::{ToolPhase, ToolProgress, WorkRef};
use tars_governance::approval::{ApprovalDecision, ApprovalRequest, ApprovalSubject, command_body};
use tars_governance::escape_untrusted_text;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub(super) struct Updates {
    cx: Connection,
    id: s::SessionId,
    calls: HashMap<(String, BlockId), (s::ToolCallId, Status)>,
    blocks: HashSet<BlockId>,
    previews: HashMap<s::ToolCallId, String>,
    // A permission reply can never outlive the prompt that requested it.
    replies: JoinSet<()>,
}

pub(super) fn kind(name: &str) -> ToolKind {
    match name {
        "read_file" | "list_directory" | "load_skill" | "read_command_output" => ToolKind::Read,
        "search_text" | "find_files" | "recall" | "tool_search" => ToolKind::Search,
        "write_file" | "edit_file" => ToolKind::Edit,
        "run_command" | "run_code" | "stop_command" => ToolKind::Execute,
        "web_search" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

impl Updates {
    pub fn new(cx: Connection, id: s::SessionId) -> Self {
        Self {
            cx,
            id,
            calls: HashMap::new(),
            blocks: HashSet::new(),
            previews: HashMap::new(),
            replies: JoinSet::new(),
        }
    }

    pub fn send(&self, update: s::SessionUpdate) -> Result<()> {
        self.cx
            .send_notification(s::SessionNotification::new(self.id.clone(), update))
    }

    // Progress and approvals arrive through independent channels.
    fn declare(&mut self, work: &WorkRef, block: BlockId, name: &str) -> Result<s::ToolCallId> {
        let key = (work.turn_id.0.clone(), block);
        if let Some((id, _)) = self.calls.get(&key) {
            return Ok(id.clone());
        }
        // Match replay IDs, qualifying only a collision across concurrent works.
        let id = s::ToolCallId::new(if self.blocks.insert(block) {
            block.0.to_string()
        } else {
            format!("{}:{}", key.0, block.0)
        });
        self.send(s::SessionUpdate::ToolCall(
            s::ToolCall::new(id.clone(), name)
                .name(name.to_owned())
                .kind(kind(name))
                .status(Status::Pending),
        ))?;
        self.calls.insert(key, (id.clone(), Status::Pending));
        Ok(id)
    }

    pub fn progress(&mut self, work: &WorkRef, call: &ToolProgress) -> Result<()> {
        let id = self.declare(work, call.call_block_id, &call.tool_name)?;
        let status = match call.phase {
            ToolPhase::Waiting => Status::Pending,
            ToolPhase::Running => Status::InProgress,
            ToolPhase::Returned | ToolPhase::Committed
                if call.status == Some(ToolResultStatus::Succeeded) =>
            {
                Status::Completed
            }
            _ => Status::Failed,
        };
        let (_, prev) = self
            .calls
            .get_mut(&(work.turn_id.0.clone(), call.call_block_id))
            .unwrap();
        if *prev == status || matches!(prev, Status::Completed | Status::Failed) {
            return Ok(());
        }
        *prev = status;
        let mut fields = s::ToolCallUpdateFields::new().status(status);
        if status == Status::Failed {
            fields = fields.title(format!(
                "{}: {:?}",
                call.tool_name,
                call.status
                    .clone()
                    .unwrap_or(ToolResultStatus::UnknownOutcome)
            ));
        }
        self.send(s::SessionUpdate::ToolCallUpdate(s::ToolCallUpdate::new(
            id, fields,
        )))
    }

    pub fn finish(&mut self) -> Result<()> {
        self.replies.abort_all();
        for (id, status) in self.calls.values() {
            if matches!(status, Status::Pending | Status::InProgress) {
                self.send(s::SessionUpdate::ToolCallUpdate(s::ToolCallUpdate::new(
                    id.clone(),
                    s::ToolCallUpdateFields::new()
                        .status(Status::Failed)
                        .title("No confirmed result".to_owned()),
                )))?;
            }
        }
        Ok(())
    }

    pub fn approve(
        &mut self,
        request: ApprovalRequest,
        root: &Path,
        token: CancellationToken,
    ) -> Result<()> {
        use s::PermissionOptionKind::{AllowAlways, AllowOnce, RejectOnce};
        let id = self.declare(&request.work, request.call_block_id, &request.tool_name)?;
        let mut choices = vec![(
            "once",
            "Allow once".to_owned(),
            AllowOnce,
            ApprovalDecision::Allow,
        )];
        let mut fields = s::ToolCallUpdateFields::new()
            .kind(kind(&request.tool_name))
            .name(request.tool_name);
        let (title, body) = match &request.subject {
            ApprovalSubject::FileWrite { path, action, diff } => {
                fields = fields.locations(vec![s::ToolCallLocation::new(root.join(path))]);
                if diff.len() <= results::MAX_BYTES && self.previews.len() < 16 {
                    self.previews.insert(id.clone(), diff.clone());
                }
                let verb = match action {
                    tars_kernel::policy::WriteAction::Created => "Create",
                    tars_kernel::policy::WriteAction::Updated => "Update",
                };
                (
                    format!("{verb} {}", escape_untrusted_text(path)),
                    diff.clone(),
                )
            }
            ApprovalSubject::Command {
                command,
                workdir,
                timeout_secs,
                suggested_prefixes,
                can_save_workspace_rule,
                target,
                ..
            } => {
                let outside = matches!(
                    target,
                    tars_governance::approval::CommandTarget::Outside { .. }
                );
                fields = fields.raw_input(serde_json::json!({
                    "command": command, "workdir": workdir, "timeout_secs": timeout_secs,
                    "outside_sandbox": outside
                }));
                if !suggested_prefixes.is_empty() {
                    let prefixes = escape_untrusted_text(
                        &serde_json::to_string(suggested_prefixes).unwrap_or_default(),
                    );
                    let scope = if outside { " outside sandbox" } else { "" };
                    choices.push((
                        "session",
                        format!("Allow prefixes{scope} for this session: {prefixes}"),
                        AllowAlways,
                        ApprovalDecision::AllowForSession,
                    ));
                    if *can_save_workspace_rule {
                        choices.push((
                            "workspace",
                            format!("Save prefixes{scope} in .tars/permissions.toml: {prefixes}"),
                            AllowAlways,
                            ApprovalDecision::AllowInWorkspace,
                        ));
                    }
                }
                let label = if outside {
                    "Run outside sandbox"
                } else {
                    "Run"
                };
                (
                    format!("{label}: {}", escape_untrusted_text(command)),
                    command_body(&request.subject)
                        .unwrap_or_default()
                        .join("\n"),
                )
            }
            ApprovalSubject::McpCall {
                server,
                tool,
                arguments,
            } => {
                // Bind permissions to the original object, independent of the display preview.
                if let Some(input @ serde_json::Value::Object(_)) = request.mcp_input {
                    fields = fields.raw_input(input);
                }
                (format!("MCP {server}/{tool}"), arguments.clone())
            }
        };
        choices.push((
            "deny",
            "Reject once".to_owned(),
            RejectOnce,
            ApprovalDecision::Deny { reason: None },
        ));
        let options = choices
            .iter()
            .map(|(id, label, kind, _)| s::PermissionOption::new(*id, label, *kind))
            .collect();
        let title = if request.agent_id != self.id.0.as_ref() {
            format!("[{}] {title}", escape_untrusted_text(&request.agent_name))
        } else {
            title
        };
        fields = fields
            .title(title)
            .content(vec![s::ToolCallContent::Content(s::Content::new(body))]);
        let pending = self.cx.send_request(s::RequestPermissionRequest::new(
            self.id.clone(),
            s::ToolCallUpdate::new(id, fields),
            options,
        ));
        while self.replies.try_join_next().is_some() {}
        self.replies.spawn(async move {
            let response = tokio::select! {
                biased;
                _ = token.cancelled() => None,
                res = pending.block_task() => res.ok(),
            };
            let decision = match response.map(|r| r.outcome) {
                Some(s::RequestPermissionOutcome::Selected(selected)) if !token.is_cancelled() => {
                    choices
                        .into_iter()
                        .find(|(key, ..)| *key == &*selected.option_id.0)
                        .map(|(_, _, _, d)| d)
                }
                _ => None,
            };
            let _ = request
                .reply
                .send(decision.unwrap_or(ApprovalDecision::Deny { reason: None }));
        });
        Ok(())
    }

    pub fn clarify(
        &mut self,
        request: tars_governance::ClarificationRequest,
        token: CancellationToken,
    ) -> Result<()> {
        let id = self.declare(&request.work, request.call_block_id, "ask_user")?;
        let form = super::elicitation::form(&request, self.id.clone(), id);
        let pending = self.cx.send_request(form);
        while self.replies.try_join_next().is_some() {}
        self.replies.spawn(async move {
            let answers = tokio::select! {
                biased;
                _ = token.cancelled() => None,
                result = pending.block_task() => result.ok().and_then(|r| super::elicitation::answers(&request.questions, r.action)),
            };
            use tars_governance::ClarificationDecision;
            let decision = match answers {
                Some(answers) if !token.is_cancelled() => ClarificationDecision::Answered { answers },
                _ => ClarificationDecision::Cancelled { reason: None },
            };
            let _ = request.reply.send(decision);
        });
        Ok(())
    }

    /// Repair only on rejected admission, before the new prompt has been appended.
    /// The approval covers this immutable plan, never a replay of a tool.
    pub async fn repair(
        &self,
        session: &super::ManagedSession,
        last: Option<&WorkRef>,
        token: &CancellationToken,
    ) -> Result<bool> {
        use super::failed;
        let plan = session
            .plan_auto_repair(last, false)
            .map_err(|_| failed("cannot inspect interrupted session"))?;
        let (plan, confirm) = match plan {
            Some(plan) => (plan, false),
            None => {
                let plan = session
                    .plan_auto_repair(last, true)
                    .map_err(|_| failed("cannot plan repair"))?
                    .ok_or_else(|| failed("session needs manual repair after disconnect"))?;
                (plan, true)
            }
        };
        let id = s::ToolCallId::new(causa::runtime::new_block_id().0.to_string());
        let summary = plan.summary();
        let title = format!(
            "Repair interrupted turn: adopt {} results and remove {} unmatched calls",
            summary.adopted_count, summary.removed_count
        );
        self.send(s::SessionUpdate::ToolCall(
            s::ToolCall::new(id.clone(), title.clone())
                .kind(ToolKind::Other)
                .status(Status::Pending),
        ))?;
        let finish = |status| {
            self.send(s::SessionUpdate::ToolCallUpdate(s::ToolCallUpdate::new(
                id.clone(),
                s::ToolCallUpdateFields::new().status(status),
            )))
        };
        if confirm {
            let warning = concat!(
                "Files or external state may already have changed. ",
                "Repair updates conversation history only. ",
                "It does not repeat or undo tools. Continue with the new prompt?"
            );
            let fields = s::ToolCallUpdateFields::new()
                .title(title)
                .content(vec![s::ToolCallContent::Content(s::Content::new(warning))]);
            let pending = self.cx.send_request(s::RequestPermissionRequest::new(
                self.id.clone(),
                s::ToolCallUpdate::new(id.clone(), fields),
                vec![
                    s::PermissionOption::new(
                        "repair",
                        "Repair and continue",
                        s::PermissionOptionKind::AllowOnce,
                    ),
                    s::PermissionOption::new(
                        "keep",
                        "Keep history and cancel",
                        s::PermissionOptionKind::RejectOnce,
                    ),
                ],
            ));
            let response = tokio::select! {
                biased;
                _ = token.cancelled() => None,
                res = pending.block_task() => res.ok(),
            };
            let approved = matches!(
                response.map(|r| r.outcome),
                Some(s::RequestPermissionOutcome::Selected(choice)) if &*choice.option_id.0 == "repair"
            );
            if !approved {
                finish(Status::Failed)?;
                return Ok(false);
            }
        }
        if token.is_cancelled() {
            finish(Status::Failed)?;
            return Ok(false);
        }
        if session.apply_repair(&plan).is_err() || session.wait_saved().await.is_err() {
            finish(Status::Failed)?;
            return Err(failed("session repair or save failed"));
        }
        finish(Status::Completed)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_search_maps_to_search_kind() {
        assert_eq!(kind("tool_search"), ToolKind::Search);
    }
}
