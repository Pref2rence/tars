use std::sync::atomic::{AtomicU64, Ordering};
use tars_execution::session::WorkRef;
use tars_governance::{
    ApprovalDecision, ApprovalOrigin, ApprovalRequest, ApprovalSubject, ClarificationAnswer,
    ClarificationDecision, ClarificationQuestion, ClarificationRequest, PermissionMode,
};

pub(crate) const MAX_JOBS: usize = 64;
pub(crate) const MAX_INPUT_HISTORY: usize = 100;
pub(crate) const MAX_QUEUED_PROMPTS: usize = 8;
pub(crate) const MAX_USER_SHELL_CARDS: usize = 128;
pub(crate) const USER_SHELL_PREVIEW_LINES: usize = 12;

static NEXT_APPROVAL_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_PROMPT_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_approval_id() -> u64 {
    NEXT_APPROVAL_ID.fetch_add(1, Ordering::Relaxed)
}

fn next_prompt_seq() -> u64 {
    NEXT_PROMPT_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub(crate) const MAX_CLARIFICATION_CUSTOM_CHARS: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptKind {
    Approval,
    Clarification,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Key {
    pub id: String,
    pub generation: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct VisibleApproval {
    pub session_id: String,
    pub kind: PromptKind,
    pub request_id: u64,
}

/// Approval request held by the TUI until the reviewer answers.
pub(crate) struct PendingApproval {
    pub(crate) id: u64,
    pub(crate) seq: u64,
    pub(crate) origin: ApprovalOrigin,
    pub(crate) tool_name: String,
    pub(crate) mode: PermissionMode,
    pub(crate) subject: ApprovalSubject,
    reply: Box<dyn FnOnce(ApprovalDecision) + Send>,
    pub(super) notified: bool,
}

impl PendingApproval {
    pub(crate) fn from_request(request: ApprovalRequest) -> Self {
        Self {
            id: next_approval_id(),
            seq: next_prompt_seq(),
            origin: ApprovalOrigin::new(request.agent_id, request.agent_name, request.operation_id),
            tool_name: request.tool_name,
            mode: request.mode,
            subject: request.subject,
            reply: Box::new(move |decision| {
                let _ = request.reply.send(decision);
            }),
            notified: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn mock<F>(
        tool_name: String,
        mode: PermissionMode,
        subject: ApprovalSubject,
        on_reply: F,
    ) -> Self
    where
        F: FnOnce(ApprovalDecision) + Send + 'static,
    {
        Self::mock_with_origin(
            tool_name,
            mode,
            subject,
            ApprovalOrigin::new("", "main", ""),
            on_reply,
        )
    }

    #[cfg(test)]
    pub(crate) fn mock_with_origin<F>(
        tool_name: String,
        mode: PermissionMode,
        subject: ApprovalSubject,
        origin: ApprovalOrigin,
        on_reply: F,
    ) -> Self
    where
        F: FnOnce(ApprovalDecision) + Send + 'static,
    {
        Self {
            id: next_approval_id(),
            seq: next_prompt_seq(),
            origin,
            tool_name,
            mode,
            subject,
            reply: Box::new(on_reply),
            notified: false,
        }
    }

    pub(crate) fn respond(self, decision: ApprovalDecision) {
        (self.reply)(decision);
    }
}

/// Interactive `ask_user` clarification prompt held by the TUI until answered or cancelled.
pub(crate) struct PendingClarification {
    pub(crate) id: u64,
    pub(crate) seq: u64,
    pub(crate) origin: ApprovalOrigin,
    pub(crate) request_work: WorkRef,
    pub(crate) questions: Vec<ClarificationQuestion>,
    pub(crate) current_question: usize,
    pub(crate) cursor: usize,
    pub(crate) single_selections: Vec<Option<usize>>,
    pub(crate) multi_selections: Vec<Vec<bool>>,
    pub(crate) custom_texts: Vec<Option<String>>,
    pub(crate) custom_editing: bool,
    pub(crate) custom_draft: String,
    pub(crate) scroll: usize,
    pub(crate) follow_cursor: bool,
    reply: Box<dyn FnOnce(ClarificationDecision) + Send>,
    pub(super) notified: bool,
}

impl PendingClarification {
    pub(crate) fn from_request(request: ClarificationRequest) -> Self {
        let count = request.questions.len();
        let multi_selections = request
            .questions
            .iter()
            .map(|q| vec![false; q.options.len()])
            .collect();
        Self {
            id: next_approval_id(),
            seq: next_prompt_seq(),
            origin: ApprovalOrigin::new(request.agent_id, request.agent_name, request.operation_id),
            request_work: request.work,
            questions: request.questions,
            current_question: 0,
            cursor: 0,
            single_selections: vec![None; count],
            multi_selections,
            custom_texts: vec![None; count],
            custom_editing: false,
            custom_draft: String::new(),
            scroll: 0,
            follow_cursor: true,
            reply: Box::new(move |decision| {
                let _ = request.reply.send(decision);
            }),
            notified: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn mock_with_origin<F>(
        questions: Vec<ClarificationQuestion>,
        origin: ApprovalOrigin,
        request_work: WorkRef,
        on_reply: F,
    ) -> Self
    where
        F: FnOnce(ClarificationDecision) + Send + 'static,
    {
        let count = questions.len();
        let multi_selections = questions
            .iter()
            .map(|q| vec![false; q.options.len()])
            .collect();
        Self {
            id: next_approval_id(),
            seq: next_prompt_seq(),
            origin,
            request_work,
            questions,
            current_question: 0,
            cursor: 0,
            single_selections: vec![None; count],
            multi_selections,
            custom_texts: vec![None; count],
            custom_editing: false,
            custom_draft: String::new(),
            scroll: 0,
            follow_cursor: true,
            reply: Box::new(on_reply),
            notified: false,
        }
    }

    pub(crate) fn current(&self) -> Option<&ClarificationQuestion> {
        self.questions.get(self.current_question)
    }

    pub(crate) fn step_to(&mut self, next_idx: usize) {
        if next_idx >= self.questions.len() {
            return;
        }
        self.current_question = next_idx;
        self.custom_editing = false;
        self.custom_draft = self.custom_texts[next_idx].clone().unwrap_or_default();
        self.scroll = 0;
        self.follow_cursor = true;
        let q = &self.questions[next_idx];
        self.cursor = if !q.multi_select {
            if let Some(idx) = self.single_selections[next_idx] {
                idx.min(q.options.len().saturating_sub(1))
            } else if self.custom_texts[next_idx].is_some() && q.allow_custom {
                q.options.len()
            } else {
                0
            }
        } else if let Some(first_checked) = self.multi_selections[next_idx]
            .iter()
            .position(|checked| *checked)
        {
            first_checked
        } else if self.custom_texts[next_idx].is_some() && q.allow_custom {
            q.options.len()
        } else {
            0
        };
    }

    pub(crate) fn build_answers(&self) -> Vec<ClarificationAnswer> {
        self.questions
            .iter()
            .enumerate()
            .map(|(q_idx, question)| {
                let custom_text = self.custom_texts.get(q_idx).and_then(|c| c.clone());
                let (selected_indices, selected_labels) = if question.multi_select {
                    let flags = self.multi_selections.get(q_idx);
                    let mut indices = Vec::new();
                    let mut labels = Vec::new();
                    for (opt_idx, opt) in question.options.iter().enumerate() {
                        if flags.is_some_and(|f| f.get(opt_idx).copied().unwrap_or(false)) {
                            indices.push(opt_idx);
                            labels.push(opt.label.clone());
                        }
                    }
                    (indices, labels)
                } else if custom_text.is_some() {
                    (Vec::new(), Vec::new())
                } else if let Some(opt_idx) = self
                    .single_selections
                    .get(q_idx)
                    .copied()
                    .flatten()
                    .filter(|&idx| idx < question.options.len())
                {
                    (vec![opt_idx], vec![question.options[opt_idx].label.clone()])
                } else {
                    (Vec::new(), Vec::new())
                };
                ClarificationAnswer {
                    question_id: question.id.clone(),
                    question_index: q_idx,
                    selected_indices,
                    selected_labels,
                    custom_text,
                }
            })
            .collect()
    }

    pub(crate) fn respond(self, decision: ClarificationDecision) {
        (self.reply)(decision);
    }
}
