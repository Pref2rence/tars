//! Terminal approval interaction and request handling.

use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tars_app::permission::{
    ApprovalDecision, ApprovalRequest, ApprovalSubject, ClarificationAnswer, ClarificationDecision,
    ClarificationQuestion, ClarificationRequest, CommandTarget, PermissionMode, WriteAction,
    command_body, escape_untrusted_text,
};

pub(crate) fn should_connect_approvals(
    stdin_is_terminal: bool,
    stderr_is_terminal: bool,
    used_stdin_input: bool,
) -> bool {
    stdin_is_terminal && stderr_is_terminal && !used_stdin_input
}

pub(crate) fn should_connect_stdio(used_stdin_input: bool) -> bool {
    use std::io::IsTerminal;
    should_connect_approvals(
        std::io::stdin().is_terminal(),
        std::io::stderr().is_terminal(),
        used_stdin_input,
    )
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn ask_approval<R: BufRead, W: Write>(
    tool_name: &str,
    mode: PermissionMode,
    subject: &ApprovalSubject,
    reader: &mut R,
    writer: &mut W,
    prompt_open: &AtomicBool,
    cancelled: &AtomicBool,
) -> std::io::Result<ApprovalDecision> {
    ask_approval_with_agent(
        tool_name,
        mode,
        subject,
        None,
        reader,
        writer,
        prompt_open,
        cancelled,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_approval_with_agent<R: BufRead, W: Write>(
    tool_name: &str,
    mode: PermissionMode,
    subject: &ApprovalSubject,
    agent_label: Option<&str>,
    reader: &mut R,
    writer: &mut W,
    prompt_open: &AtomicBool,
    cancelled: &AtomicBool,
) -> std::io::Result<ApprovalDecision> {
    if cancelled.load(Ordering::SeqCst) {
        return Ok(ApprovalDecision::Deny { reason: None });
    }
    let agent_prefix = agent_label
        .map(|name| format!("[agent: {}] ", escape_untrusted_text(name)))
        .unwrap_or_default();

    match subject {
        ApprovalSubject::FileWrite { path, action, diff } => {
            let action_str = match action {
                WriteAction::Created => "create",
                WriteAction::Updated => "update",
            };
            writeln!(
                writer,
                "TARS: {agent_prefix}{} wants to {} {} (permission mode: {})",
                escape_untrusted_text(tool_name),
                action_str,
                escape_untrusted_text(path),
                mode,
            )?;
            let escaped_diff = escape_untrusted_text(diff);
            write!(writer, "{escaped_diff}")?;
            if !escaped_diff.ends_with('\n') {
                writeln!(writer)?;
            }
            writer.flush()?;
        }
        ApprovalSubject::Command {
            target,
            suggested_prefixes,
            can_save_workspace_rule,
            ..
        } => {
            writeln!(
                writer,
                "TARS: {agent_prefix}{} wants to run a command{} (permission mode: {})",
                escape_untrusted_text(tool_name),
                if matches!(target, CommandTarget::Outside { .. }) {
                    " outside the sandbox"
                } else {
                    ""
                },
                mode,
            )?;
            for line in command_body(subject).expect("command subject") {
                writeln!(writer, "{line}")?;
            }
            if !suggested_prefixes.is_empty() {
                writeln!(writer, "Options:")?;
                writeln!(writer, "  [1/y] Allow once")?;
                let outside_note = if matches!(target, CommandTarget::Outside { .. }) {
                    "; includes outside_sandbox = true"
                } else {
                    ""
                };
                writeln!(
                    writer,
                    "  [2/s] Allow for this session (in-memory only{outside_note})"
                )?;
                if *can_save_workspace_rule {
                    writeln!(
                        writer,
                        "  [3/w] Always allow in this workspace (.tars/permissions.toml{outside_note})"
                    )?;
                    writeln!(writer, "  [4/n] Deny")?;
                } else {
                    writeln!(writer, "  [3/n] Deny")?;
                }
            }
            writer.flush()?;
        }
        ApprovalSubject::McpCall {
            server,
            tool,
            arguments,
        } => {
            writeln!(
                writer,
                "TARS: {agent_prefix}{} wants to call MCP tool {}/{} (permission mode: {})",
                escape_untrusted_text(tool_name),
                escape_untrusted_text(server),
                escape_untrusted_text(tool),
                mode,
            )?;
            let escaped_args = escape_untrusted_text(arguments);
            writeln!(writer, "{escaped_args}")?;
            writer.flush()?;
        }
    }

    let (has_rules, can_save_workspace) = match subject {
        ApprovalSubject::Command {
            suggested_prefixes,
            can_save_workspace_rule,
            ..
        } => (!suggested_prefixes.is_empty(), *can_save_workspace_rule),
        _ => (false, false),
    };

    let prompt_text = match subject {
        ApprovalSubject::FileWrite { .. } => "Allow this write? [y/n] ",
        ApprovalSubject::Command {
            target: CommandTarget::Outside { .. },
            ..
        } if !has_rules => "Allow this command outside the sandbox? [y/n] ",
        ApprovalSubject::Command {
            target: CommandTarget::Outside { .. },
            ..
        } if can_save_workspace => "Allow this command outside the sandbox? [1/y, 2/s, 3/w, 4/n] ",
        ApprovalSubject::Command {
            target: CommandTarget::Outside { .. },
            ..
        } => "Allow this command outside the sandbox? [1/y, 2/s, 3/n] ",
        ApprovalSubject::Command { .. } if !has_rules => "Allow this command? [y/n] ",
        ApprovalSubject::Command { .. } if can_save_workspace => {
            "Allow this command? [1/y, 2/s, 3/w, 4/n] "
        }
        ApprovalSubject::Command { .. } => "Allow this command? [1/y, 2/s, 3/n] ",
        ApprovalSubject::McpCall { .. } => "Allow this tool call? [y/n] ",
    };

    loop {
        if cancelled.load(Ordering::SeqCst) {
            return Ok(ApprovalDecision::Deny { reason: None });
        }

        write!(writer, "{prompt_text}")?;
        writer.flush()?;
        prompt_open.store(true, Ordering::SeqCst);

        let mut line = String::new();
        let bytes = reader.read_line(&mut line)?;
        prompt_open.store(false, Ordering::SeqCst);

        if cancelled.load(Ordering::SeqCst) {
            return Ok(ApprovalDecision::Deny { reason: None });
        }

        if bytes == 0 {
            let _ = writeln!(writer);
            return Ok(ApprovalDecision::Deny { reason: None });
        }

        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("y")
            || trimmed.eq_ignore_ascii_case("yes")
            || (has_rules && trimmed == "1")
        {
            return Ok(ApprovalDecision::Allow);
        }
        if has_rules
            && (trimmed == "2"
                || trimmed.eq_ignore_ascii_case("s")
                || trimmed.eq_ignore_ascii_case("session"))
        {
            return Ok(ApprovalDecision::AllowForSession);
        }
        if has_rules
            && can_save_workspace
            && (trimmed == "3"
                || trimmed.eq_ignore_ascii_case("w")
                || trimmed.eq_ignore_ascii_case("workspace"))
        {
            return Ok(ApprovalDecision::AllowInWorkspace);
        }
        let is_deny = trimmed.eq_ignore_ascii_case("n")
            || trimmed.eq_ignore_ascii_case("no")
            || (has_rules && !can_save_workspace && trimmed == "3")
            || (has_rules && can_save_workspace && trimmed == "4");
        if is_deny {
            write!(writer, "Reason for the model (optional, Enter to skip): ")?;
            writer.flush()?;
            prompt_open.store(true, Ordering::SeqCst);

            line.clear();
            let reason_bytes = reader.read_line(&mut line)?;
            prompt_open.store(false, Ordering::SeqCst);

            if cancelled.load(Ordering::SeqCst) {
                return Ok(ApprovalDecision::Deny { reason: None });
            }

            let reason = if reason_bytes == 0 || line.trim().is_empty() {
                None
            } else {
                Some(line.trim().to_owned())
            };
            return Ok(ApprovalDecision::Deny { reason });
        }
    }
}

pub(crate) fn ask_clarification_with_agent<R: BufRead, W: Write>(
    questions: &[ClarificationQuestion],
    agent_label: Option<&str>,
    reader: &mut R,
    writer: &mut W,
    prompt_open: &AtomicBool,
    cancelled: &AtomicBool,
) -> std::io::Result<ClarificationDecision> {
    if cancelled.load(Ordering::SeqCst) {
        return Ok(ClarificationDecision::Cancelled {
            reason: Some("cancelled".into()),
        });
    }
    let agent_prefix = agent_label
        .map(|name| format!("[agent: {}] ", escape_untrusted_text(name)))
        .unwrap_or_default();

    writeln!(
        writer,
        "TARS: {agent_prefix}clarification needed ({} question(s)):",
        questions.len()
    )?;

    let mut answers = Vec::with_capacity(questions.len());
    for (q_idx, question) in questions.iter().enumerate() {
        if cancelled.load(Ordering::SeqCst) {
            return Ok(ClarificationDecision::Cancelled {
                reason: Some("cancelled".into()),
            });
        }
        if questions.len() > 1 {
            writeln!(
                writer,
                "\n[{}/{}] {}",
                q_idx + 1,
                questions.len(),
                escape_untrusted_text(&question.question)
            )?;
        } else {
            writeln!(writer, "{}", escape_untrusted_text(&question.question))?;
        }
        for (opt_idx, opt) in question.options.iter().enumerate() {
            if let Some(desc) = &opt.description {
                writeln!(
                    writer,
                    "  [{}] {} — {}",
                    opt_idx + 1,
                    escape_untrusted_text(&opt.label),
                    escape_untrusted_text(desc)
                )?;
            } else {
                writeln!(
                    writer,
                    "  [{}] {}",
                    opt_idx + 1,
                    escape_untrusted_text(&opt.label)
                )?;
            }
        }
        if question.allow_custom {
            writeln!(writer, "  [c] Custom text")?;
        }
        writeln!(writer, "  [q] Cancel")?;
        writer.flush()?;

        let prompt_text = if question.multi_select {
            if question.allow_custom {
                "Select option(s) (comma-separated, e.g. 1,2), [c] custom, or [q] cancel: "
                    .to_owned()
            } else {
                "Select option(s) (comma-separated, e.g. 1,2) or [q] cancel: ".to_owned()
            }
        } else if question.allow_custom {
            format!(
                "Select option [1-{}], [c] custom, or [q] cancel: ",
                question.options.len()
            )
        } else {
            format!(
                "Select option [1-{}] or [q] cancel: ",
                question.options.len()
            )
        };

        let answer = loop {
            if cancelled.load(Ordering::SeqCst) {
                return Ok(ClarificationDecision::Cancelled {
                    reason: Some("cancelled".into()),
                });
            }
            write!(writer, "{prompt_text}")?;
            writer.flush()?;
            prompt_open.store(true, Ordering::SeqCst);

            let mut line = String::new();
            let bytes = reader.read_line(&mut line)?;
            prompt_open.store(false, Ordering::SeqCst);

            if cancelled.load(Ordering::SeqCst) {
                return Ok(ClarificationDecision::Cancelled {
                    reason: Some("cancelled".into()),
                });
            }
            if bytes == 0 {
                let _ = writeln!(writer);
                return Ok(ClarificationDecision::Cancelled {
                    reason: Some("cancelled".into()),
                });
            }

            let trimmed = line.trim();
            if trimmed.eq_ignore_ascii_case("q") || trimmed.eq_ignore_ascii_case("cancel") {
                return Ok(ClarificationDecision::Cancelled {
                    reason: Some("cancelled by user".into()),
                });
            }

            if question.multi_select {
                let mut valid = !trimmed.is_empty();
                let mut selected_indices = Vec::new();
                let mut wants_custom = false;
                for raw_token in trimmed.split(',') {
                    let token = raw_token.trim();
                    if token.is_empty() {
                        valid = false;
                        break;
                    }
                    if question.allow_custom
                        && (token.eq_ignore_ascii_case("c") || token.eq_ignore_ascii_case("custom"))
                    {
                        wants_custom = true;
                    } else if let Ok(num) = token.parse::<usize>()
                        && (1..=question.options.len()).contains(&num)
                    {
                        let idx = num - 1;
                        if !selected_indices.contains(&idx) {
                            selected_indices.push(idx);
                        }
                    } else {
                        valid = false;
                        break;
                    }
                }
                if !valid {
                    writeln!(writer, "Invalid selection; please try again.")?;
                    continue;
                }
                let custom_text = if wants_custom {
                    let Some(text) =
                        read_custom_clarification_text(reader, writer, prompt_open, cancelled)?
                    else {
                        if cancelled.load(Ordering::SeqCst) {
                            return Ok(ClarificationDecision::Cancelled {
                                reason: Some("cancelled".into()),
                            });
                        }
                        continue;
                    };
                    Some(text)
                } else {
                    None
                };
                if selected_indices.is_empty() && custom_text.is_none() {
                    writeln!(writer, "Select at least one option or enter custom text.")?;
                    continue;
                }
                let selected_labels = selected_indices
                    .iter()
                    .map(|&idx| question.options[idx].label.clone())
                    .collect();
                break ClarificationAnswer {
                    question_id: question.id.clone(),
                    question_index: q_idx,
                    selected_indices,
                    selected_labels,
                    custom_text,
                };
            }

            if question.allow_custom
                && (trimmed.eq_ignore_ascii_case("c") || trimmed.eq_ignore_ascii_case("custom"))
            {
                let Some(text) =
                    read_custom_clarification_text(reader, writer, prompt_open, cancelled)?
                else {
                    if cancelled.load(Ordering::SeqCst) {
                        return Ok(ClarificationDecision::Cancelled {
                            reason: Some("cancelled".into()),
                        });
                    }
                    continue;
                };
                break ClarificationAnswer {
                    question_id: question.id.clone(),
                    question_index: q_idx,
                    selected_indices: Vec::new(),
                    selected_labels: Vec::new(),
                    custom_text: Some(text),
                };
            }

            if let Ok(num) = trimmed.parse::<usize>()
                && (1..=question.options.len()).contains(&num)
            {
                let idx = num - 1;
                break ClarificationAnswer {
                    question_id: question.id.clone(),
                    question_index: q_idx,
                    selected_indices: vec![idx],
                    selected_labels: vec![question.options[idx].label.clone()],
                    custom_text: None,
                };
            }
            writeln!(writer, "Invalid selection; please try again.")?;
        };
        answers.push(answer);
    }

    Ok(ClarificationDecision::Answered { answers })
}

fn read_custom_clarification_text<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt_open: &AtomicBool,
    cancelled: &AtomicBool,
) -> std::io::Result<Option<String>> {
    write!(writer, "Enter custom response (empty to go back): ")?;
    writer.flush()?;
    prompt_open.store(true, Ordering::SeqCst);
    let mut custom_line = String::new();
    let bytes = reader.read_line(&mut custom_line)?;
    prompt_open.store(false, Ordering::SeqCst);
    if cancelled.load(Ordering::SeqCst) || bytes == 0 {
        if bytes == 0 {
            let _ = writeln!(writer);
        }
        return Ok(None);
    }
    let trimmed = custom_line.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_owned()))
    }
}

enum PromptRequest {
    Approval(ApprovalRequest),
    Clarification(ClarificationRequest),
}

/// Handle to the background thread that reads approval and clarification answers.
pub(crate) struct ApproverHandle {
    prompt_open: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

impl ApproverHandle {
    /// Signal cancellation and leave a clean line if a prompt is open.
    pub(crate) fn on_cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if self.prompt_open.swap(false, Ordering::SeqCst) {
            let _ = writeln!(std::io::stderr().lock());
        }
    }

    pub(crate) fn finish(self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

pub(crate) fn spawn_approver(session: &tars_app::application::ManagedSession) -> ApproverHandle {
    let mut approvals_rx = session.connect_approvals();
    let mut clarifications_rx = session.connect_clarifications();
    let (prompt_tx, mut prompt_rx) = tokio::sync::mpsc::channel::<PromptRequest>(32);
    tokio::runtime::Handle::current().spawn(async move {
        let mut approvals_open = true;
        let mut clarifications_open = true;
        while approvals_open || clarifications_open {
            tokio::select! {
                res = approvals_rx.recv(), if approvals_open => match res {
                    Some(req) => {
                        if prompt_tx.send(PromptRequest::Approval(req)).await.is_err() {
                            break;
                        }
                    }
                    None => approvals_open = false,
                },
                res = clarifications_rx.recv(), if clarifications_open => match res {
                    Some(req) => {
                        if prompt_tx.send(PromptRequest::Clarification(req)).await.is_err() {
                            break;
                        }
                    }
                    None => clarifications_open = false,
                },
            }
        }
    });

    let prompt_open = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicBool::new(false));
    let prompt_open_thread = prompt_open.clone();
    let cancelled_thread = cancelled.clone();

    std::thread::Builder::new()
        .name("tars-approval".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            let mut reader = stdin.lock();
            let mut writer = std::io::stderr();
            while let Some(item) = prompt_rx.blocking_recv() {
                match item {
                    PromptRequest::Approval(request) => {
                        if cancelled_thread.load(Ordering::SeqCst) {
                            let _ = request.reply.send(ApprovalDecision::Deny { reason: None });
                            continue;
                        }
                        let agent_label = if request.agent_id
                            != request.work.conversation_id.as_str()
                            || request.agent_name != "main"
                        {
                            Some(request.agent_name.as_str())
                        } else {
                            None
                        };
                        match ask_approval_with_agent(
                            &request.tool_name,
                            request.mode,
                            &request.subject,
                            agent_label,
                            &mut reader,
                            &mut writer,
                            &prompt_open_thread,
                            &cancelled_thread,
                        ) {
                            Ok(decision) => {
                                let _ = request.reply.send(decision);
                            }
                            Err(_) => {
                                let _ = request.reply.send(ApprovalDecision::Deny { reason: None });
                                break;
                            }
                        }
                    }
                    PromptRequest::Clarification(request) => {
                        if cancelled_thread.load(Ordering::SeqCst) {
                            let _ = request.reply.send(ClarificationDecision::Cancelled {
                                reason: Some("cancelled".into()),
                            });
                            continue;
                        }
                        let agent_label = if request.agent_id
                            != request.work.conversation_id.as_str()
                            || request.agent_name != "main"
                        {
                            Some(request.agent_name.as_str())
                        } else {
                            None
                        };
                        match ask_clarification_with_agent(
                            &request.questions,
                            agent_label,
                            &mut reader,
                            &mut writer,
                            &prompt_open_thread,
                            &cancelled_thread,
                        ) {
                            Ok(decision) => {
                                let _ = request.reply.send(decision);
                            }
                            Err(_) => {
                                let _ = request.reply.send(ClarificationDecision::Cancelled {
                                    reason: Some("input closed".into()),
                                });
                                break;
                            }
                        }
                    }
                }
            }
        })
        .expect("spawn approval thread");

    ApproverHandle {
        prompt_open,
        cancelled,
    }
}

#[cfg(test)]
mod tests;
