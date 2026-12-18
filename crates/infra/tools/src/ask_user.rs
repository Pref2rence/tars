//! Built-in `ask_user` interactive clarification tool.

use crate::lifecycle::{ReadOnlyManagedTool, managed_tool_metadata, result};
use async_trait::async_trait;
use causa::kernel::{
    CallControl, Tool, ToolCallContext, ToolDefinition, ToolResultPayload, ToolResultStatus,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tars_execution::session::{ToolReporter, WorkRef};
use tars_governance::{
    ApprovalOrigin, ApprovalsHub, ClarificationAnswer, ClarificationDecision, ClarificationOption,
    ClarificationQuestion, ClarificationReply, ClarificationRequest, escape_untrusted_text,
    wait_for_control_stop,
};
use tars_kernel::definition::BuiltinTool;
use tokio::sync::oneshot;

/// Minimum number of questions allowed in a single `ask_user` call.
pub const MIN_QUESTIONS: usize = 1;
/// Maximum number of questions allowed in a single `ask_user` call.
pub const MAX_QUESTIONS: usize = 4;
/// Minimum number of options allowed per `ask_user` question.
pub const MIN_OPTIONS: usize = 2;
/// Maximum number of options allowed per `ask_user` question.
pub const MAX_OPTIONS: usize = 6;

const MAX_ID_CHARS: usize = 64;
const MAX_QUESTION_CHARS: usize = 1_000;
const MAX_OPTION_LABEL_CHARS: usize = 200;
const MAX_OPTION_DESCRIPTION_CHARS: usize = 400;
const NO_CLARIFICATION_ROUTE_CODE: &str = "NO_CLARIFICATION_ROUTE";

fn default_true() -> bool {
    true
}

/// Model-facing [`ToolDefinition`] for `ask_user`.
pub fn ask_user_tool_definition() -> ToolDefinition {
    ToolDefinition::new(
        BuiltinTool::AskUser.name(),
        "Ask the user 1 to 4 structured clarification questions with 2 to 6 selectable options each when requirements or preferences are ambiguous.",
        json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "minItems": MIN_QUESTIONS,
                    "maxItems": MAX_QUESTIONS,
                    "description": "Ordered list of 1 to 4 clarification questions.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": MAX_ID_CHARS,
                                "description": "Optional stable identifier for this question (defaults to q1, q2, ...)."
                            },
                            "question": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": MAX_QUESTION_CHARS,
                                "description": "Clear question text to present to the user."
                            },
                            "multi_select": {
                                "type": "boolean",
                                "default": false,
                                "description": "Whether the user may select multiple options."
                            },
                            "allow_custom": {
                                "type": "boolean",
                                "default": true,
                                "description": "Whether the user may enter a custom free-form answer."
                            },
                            "options": {
                                "type": "array",
                                "minItems": MIN_OPTIONS,
                                "maxItems": MAX_OPTIONS,
                                "description": "2 to 6 selectable options for this question.",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": {
                                            "type": "string",
                                            "minLength": 1,
                                            "maxLength": MAX_OPTION_LABEL_CHARS,
                                            "description": "Short unique option label."
                                        },
                                        "description": {
                                            "type": "string",
                                            "maxLength": MAX_OPTION_DESCRIPTION_CHARS,
                                            "description": "Optional brief explanation of this option."
                                        }
                                    },
                                    "required": ["label"],
                                    "additionalProperties": false
                                }
                            }
                        },
                        "required": ["question", "options"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["questions"],
            "additionalProperties": false
        }),
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskUserParams {
    questions: Vec<AskUserQuestionInput>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskUserQuestionInput {
    #[serde(default)]
    id: Option<String>,
    question: String,
    #[serde(default)]
    multi_select: bool,
    #[serde(default = "default_true")]
    allow_custom: bool,
    options: Vec<AskUserOptionInput>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskUserOptionInput {
    label: String,
    #[serde(default)]
    description: Option<String>,
}

/// Interactive clarification tool (`ask_user`) routed through [`ApprovalsHub`].
pub struct AskUserTool {
    work: WorkRef,
    origin_slot: Arc<Mutex<Option<ApprovalOrigin>>>,
    approvals: Arc<ApprovalsHub>,
    reporter: ToolReporter,
}

impl AskUserTool {
    /// Construct a new [`AskUserTool`] bound to `work`, `approvals`, and `reporter`.
    pub fn new(
        work: WorkRef,
        origin_slot: Arc<Mutex<Option<ApprovalOrigin>>>,
        approvals: Arc<ApprovalsHub>,
        reporter: ToolReporter,
    ) -> Self {
        Self {
            work,
            origin_slot,
            approvals,
            reporter,
        }
    }

    fn finish(&self, call: &ToolCallContext, output: ToolResultPayload) -> ToolResultPayload {
        self.reporter.returned(call, output.status.clone());
        output
    }

    fn current_origin(&self) -> ApprovalOrigin {
        self.origin_slot
            .lock()
            .expect("approval origin slot lock")
            .clone()
            .unwrap_or_else(|| ApprovalOrigin::for_work(&self.work))
    }
}

#[async_trait]
impl Tool for AskUserTool {
    fn definition(&self) -> ToolDefinition {
        ask_user_tool_definition()
    }

    fn metadata(&self) -> causa::kernel::ToolMetadata {
        managed_tool_metadata(Arc::new(ReadOnlyManagedTool))
    }

    async fn execute(
        &self,
        call: &ToolCallContext,
        control: &CallControl,
        _store: Option<&dyn causa::kernel::ArtifactStore>,
    ) -> ToolResultPayload {
        if call.input.tool_name != BuiltinTool::AskUser.name() {
            return self.finish(
                call,
                rejected_error(call, "tool name does not match bound capability"),
            );
        }
        if control.check().is_err() {
            return self.finish(call, stopped_result(call, control));
        }

        let questions = match parse_and_validate_questions(&call.input.arguments) {
            Ok(questions) => questions,
            Err(error) => return self.finish(call, rejected_error(call, error)),
        };

        let Some(sender) = self
            .approvals
            .get_clarification_sender()
            .filter(|sender| !sender.is_closed())
        else {
            return self.finish(call, unavailable_result(call));
        };

        let origin = self.current_origin();
        let (reply_tx, reply_rx) = oneshot::channel();
        let request = ClarificationRequest {
            work: self.work.clone(),
            agent_id: origin.agent_id,
            agent_name: origin.agent_name,
            operation_id: origin.operation_id,
            call_block_id: call.call_block_id,
            questions: questions.clone(),
            reply: ClarificationReply::new(reply_tx),
        };

        self.reporter.waiting(call);
        let send_res = tokio::select! {
            biased;
            _ = wait_for_control_stop(control) => {
                return self.finish(call, stopped_result(call, control));
            }
            res = sender.send(request) => res,
        };
        if send_res.is_err() {
            return self.finish(call, unavailable_result(call));
        }

        self.reporter.running(call);
        let decision = tokio::select! {
            biased;
            _ = wait_for_control_stop(control) => {
                return self.finish(call, stopped_result(call, control));
            }
            res = reply_rx => match res {
                Ok(decision) => decision,
                Err(_) => return self.finish(call, unavailable_result(call)),
            },
        };

        let payload = match decision {
            ClarificationDecision::Cancelled { reason } => result(
                call,
                ToolResultStatus::Rejected,
                json!({
                    "status": "cancelled",
                    "reason": reason,
                }),
            ),
            ClarificationDecision::Answered { answers } => {
                match validate_answers(&questions, &answers) {
                    Ok(()) => result(
                        call,
                        ToolResultStatus::Succeeded,
                        json!({
                            "status": "answered",
                            "answers": answers,
                        }),
                    ),
                    Err(error) => rejected_error(call, error),
                }
            }
        };
        self.finish(call, payload)
    }
}

fn parse_and_validate_questions(arguments: &Value) -> Result<Vec<ClarificationQuestion>, String> {
    let params: AskUserParams = serde_json::from_value(arguments.clone())
        .map_err(|err| format!("invalid ask_user parameters: {err}"))?;

    if !(MIN_QUESTIONS..=MAX_QUESTIONS).contains(&params.questions.len()) {
        return Err(format!(
            "questions must contain between {MIN_QUESTIONS} and {MAX_QUESTIONS} items"
        ));
    }

    let mut seen_ids = HashSet::with_capacity(params.questions.len());
    let mut questions = Vec::with_capacity(params.questions.len());

    for (idx, item) in params.questions.into_iter().enumerate() {
        let raw_id = match item.id {
            Some(id) => {
                let trimmed = id.trim();
                if trimmed.is_empty() || trimmed.chars().count() > MAX_ID_CHARS {
                    return Err(format!(
                        "question {} id must be non-empty and at most {MAX_ID_CHARS} characters",
                        idx + 1
                    ));
                }
                escape_untrusted_text(trimmed)
            }
            None => format!("q{}", idx + 1),
        };
        if !seen_ids.insert(raw_id.clone()) {
            return Err(format!("duplicate question id '{raw_id}'"));
        }

        let trimmed_question = item.question.trim();
        if trimmed_question.is_empty() || trimmed_question.chars().count() > MAX_QUESTION_CHARS {
            return Err(format!(
                "question '{raw_id}' text must be non-empty and at most {MAX_QUESTION_CHARS} characters"
            ));
        }

        if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&item.options.len()) {
            return Err(format!(
                "question '{raw_id}' must contain between {MIN_OPTIONS} and {MAX_OPTIONS} options"
            ));
        }

        let mut seen_labels = HashSet::with_capacity(item.options.len());
        let mut options = Vec::with_capacity(item.options.len());
        for opt in item.options {
            let trimmed_label = opt.label.trim();
            if trimmed_label.is_empty() || trimmed_label.chars().count() > MAX_OPTION_LABEL_CHARS {
                return Err(format!(
                    "question '{raw_id}' option label must be non-empty and at most {MAX_OPTION_LABEL_CHARS} characters"
                ));
            }
            // Replies identify options by their displayed labels.
            let label = escape_untrusted_text(trimmed_label);
            if !seen_labels.insert(label.clone()) {
                return Err(format!(
                    "question '{raw_id}' has duplicate option label '{label}'"
                ));
            }
            let description = match opt.description.as_deref() {
                Some(raw_desc) => {
                    let trimmed_desc = raw_desc.trim();
                    if trimmed_desc.chars().count() > MAX_OPTION_DESCRIPTION_CHARS {
                        return Err(format!(
                            "question '{raw_id}' option description must be at most {MAX_OPTION_DESCRIPTION_CHARS} characters"
                        ));
                    }
                    (!trimmed_desc.is_empty()).then(|| escape_untrusted_text(trimmed_desc))
                }
                None => None,
            };
            options.push(ClarificationOption { label, description });
        }

        questions.push(ClarificationQuestion {
            id: raw_id,
            question: escape_untrusted_text(trimmed_question),
            multi_select: item.multi_select,
            allow_custom: item.allow_custom,
            options,
        });
    }

    Ok(questions)
}

fn validate_answers(
    questions: &[ClarificationQuestion],
    answers: &[ClarificationAnswer],
) -> Result<(), String> {
    if answers.len() != questions.len() {
        return Err(format!(
            "clarification response answered {} of {} questions",
            answers.len(),
            questions.len()
        ));
    }

    let mut seen_indices = HashSet::with_capacity(questions.len());
    for answer in answers {
        let Some(question) = questions.get(answer.question_index) else {
            return Err(format!(
                "clarification answer question_index {} out of range",
                answer.question_index
            ));
        };
        if !seen_indices.insert(answer.question_index) {
            return Err(format!(
                "duplicate clarification answer for question_index {}",
                answer.question_index
            ));
        }
        if answer.question_id != question.id {
            return Err(format!(
                "clarification answer question_id '{}' does not match '{}'",
                answer.question_id, question.id
            ));
        }
        if !question.multi_select && answer.selected_indices.len() > 1 {
            return Err(format!(
                "question '{}' does not allow multiple selections",
                question.id
            ));
        }
        if !question.allow_custom && answer.custom_text.is_some() {
            return Err(format!(
                "question '{}' does not allow custom input",
                question.id
            ));
        }
        let mut seen_opts = HashSet::with_capacity(answer.selected_indices.len());
        for &opt_idx in &answer.selected_indices {
            if opt_idx >= question.options.len() {
                return Err(format!(
                    "question '{}' selected option index {} out of range",
                    question.id, opt_idx
                ));
            }
            if !seen_opts.insert(opt_idx) {
                return Err(format!(
                    "question '{}' contains duplicate selected option index {}",
                    question.id, opt_idx
                ));
            }
        }
    }
    Ok(())
}

fn rejected_error(call: &ToolCallContext, message: impl Into<String>) -> ToolResultPayload {
    result(
        call,
        ToolResultStatus::Rejected,
        json!({ "error": message.into() }),
    )
}

fn unavailable_result(call: &ToolCallContext) -> ToolResultPayload {
    result(
        call,
        ToolResultStatus::Rejected,
        json!({
            "status": "unavailable",
            "code": NO_CLARIFICATION_ROUTE_CODE,
            "error": "interactive user clarification is unavailable in this environment; proceed using reasonable defaults and state any assumptions"
        }),
    )
}

fn stopped_result(call: &ToolCallContext, control: &CallControl) -> ToolResultPayload {
    let status = if control.is_cancelled() {
        ToolResultStatus::Cancelled
    } else {
        ToolResultStatus::TimedOut
    };
    result(
        call,
        status,
        json!({ "error": "operation stopped before obtaining a clarification response" }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use causa::kernel::{BlockId, CancellationToken, ToolCallPayload, TurnId};
    use std::time::{Duration, Instant};

    fn test_work() -> WorkRef {
        WorkRef {
            conversation_id: "01900000-0000-7000-8000-000000000010".into(),
            turn_id: TurnId::new("01900000-0000-7000-8000-000000000011".to_owned()),
        }
    }

    fn test_tool(approvals: Arc<ApprovalsHub>) -> AskUserTool {
        let work = test_work();
        let reporter = ToolReporter::new(work.clone(), tokio::sync::broadcast::channel(16).0);
        AskUserTool::new(work, Arc::new(Mutex::new(None)), approvals, reporter)
    }

    fn valid_args() -> Value {
        json!({
            "questions": [
                {
                    "question": "Which database?",
                    "options": [
                        { "label": "SQLite", "description": "Embedded local DB" },
                        { "label": "Postgres" }
                    ]
                }
            ]
        })
    }

    fn call_with(args: Value) -> ToolCallContext {
        ToolCallContext::new(
            BlockId::new(uuid::Uuid::now_v7()),
            ToolCallPayload::new("ask_user", args),
        )
    }

    #[tokio::test]
    async fn validation_rejects_illegal_counts_and_duplicates_without_emitting_request() {
        let approvals = Arc::new(ApprovalsHub::new());
        let mut rx = approvals.connect_clarifications();
        let tool = test_tool(approvals);
        let control = CallControl::new(CancellationToken::new(), None);

        let five_questions: Vec<Value> = (1..=5)
            .map(|i| {
                json!({
                    "question": format!("Q{i}?"),
                    "options": [{ "label": "A" }, { "label": "B" }]
                })
            })
            .collect();
        let seven_options: Vec<Value> = (1..=7)
            .map(|i| json!({ "label": format!("O{i}") }))
            .collect();

        let invalid_cases = [
            json!({ "questions": [] }),
            json!({ "questions": five_questions }),
            json!({
                "questions": [{
                    "question": "Only one option?",
                    "options": [{ "label": "Only" }]
                }]
            }),
            json!({
                "questions": [{
                    "question": "Too many options?",
                    "options": seven_options
                }]
            }),
            json!({
                "questions": [{
                    "question": "Blank label?",
                    "options": [{ "label": "   " }, { "label": "Valid" }]
                }]
            }),
            json!({
                "questions": [{
                    "question": "Labels collide after escaping?",
                    "options": [{ "label": "x\ry" }, { "label": "x\\ry" }]
                }]
            }),
            json!({
                "questions": [{
                    "question": "Duplicate labels?",
                    "options": [{ "label": "Same" }, { "label": " Same " }]
                }]
            }),
            json!({
                "questions": [
                    {
                        "id": "dup",
                        "question": "First?",
                        "options": [{ "label": "A" }, { "label": "B" }]
                    },
                    {
                        "id": "dup",
                        "question": "Second?",
                        "options": [{ "label": "A" }, { "label": "B" }]
                    }
                ]
            }),
            json!({
                "questions": [{ "question": "Unknown field?", "options": [{ "label": "A" }, { "label": "B" }], "extra": true }]
            }),
        ];

        for args in invalid_cases {
            let res = tool.execute(&call_with(args), &control, None).await;
            assert_eq!(res.status, ToolResultStatus::Rejected);
            assert!(
                rx.try_recv().is_err(),
                "invalid params must not emit request"
            );
        }
    }

    #[tokio::test]
    async fn unrouted_or_dropped_receiver_fails_closed_immediately() {
        let approvals = Arc::new(ApprovalsHub::new());
        let tool = test_tool(approvals.clone());
        let control = CallControl::new(CancellationToken::new(), None);

        let started = Instant::now();
        let res = tool.execute(&call_with(valid_args()), &control, None).await;
        assert!(started.elapsed() < Duration::from_millis(200));
        assert_eq!(res.status, ToolResultStatus::Rejected);
        assert_eq!(res.output.content["code"], NO_CLARIFICATION_ROUTE_CODE);

        // Connected then dropped receiver also fails closed immediately.
        let rx = approvals.connect_clarifications();
        drop(rx);
        let started = Instant::now();
        let res = tool.execute(&call_with(valid_args()), &control, None).await;
        assert!(started.elapsed() < Duration::from_millis(200));
        assert_eq!(res.status, ToolResultStatus::Rejected);
        assert_eq!(res.output.content["code"], NO_CLARIFICATION_ROUTE_CODE);
    }

    #[tokio::test]
    async fn sanitizes_untrusted_text_and_handles_answered_cancelled_and_control_stops() {
        let approvals = Arc::new(ApprovalsHub::new());
        let mut rx = approvals.connect_clarifications();
        let tool = test_tool(approvals.clone());

        // 1. Answered + sanitized strings
        let control = CallControl::new(CancellationToken::new(), None);
        let responder = tokio::spawn(async move {
            let req = rx.recv().await.unwrap();
            assert_eq!(req.questions.len(), 1);
            assert_eq!(req.questions[0].id, "q1");
            assert_eq!(req.questions[0].question, "Pick\\x1b[31m?");
            assert_eq!(req.questions[0].options[0].label, "Opt\\x07");
            assert_eq!(
                req.questions[0].options[0].description.as_deref(),
                Some("Desc\\u{202e}bidi")
            );
            assert!(req.questions[0].allow_custom);
            assert!(!req.questions[0].multi_select);
            req.reply
                .send(ClarificationDecision::Answered {
                    answers: vec![ClarificationAnswer {
                        question_id: req.questions[0].id.clone(),
                        question_index: 0,
                        selected_indices: vec![0],
                        selected_labels: vec![req.questions[0].options[0].label.clone()],
                        custom_text: None,
                    }],
                })
                .unwrap();
            rx
        });
        let args = json!({
            "questions": [{
                "question": "Pick\x1b[31m?",
                "options": [
                    { "label": "Opt\x07", "description": "Desc\u{202e}bidi" },
                    { "label": "Other" }
                ]
            }]
        });
        let res = tool.execute(&call_with(args), &control, None).await;
        assert_eq!(res.status, ToolResultStatus::Succeeded);
        assert_eq!(res.output.content["status"], "answered");
        assert_eq!(
            res.output.content["answers"][0]["selected_indices"],
            json!([0])
        );
        let mut rx = responder.await.unwrap();

        // 2. Cancelled by user decision
        let responder = tokio::spawn(async move {
            let req = rx.recv().await.unwrap();
            req.reply
                .send(ClarificationDecision::Cancelled {
                    reason: Some("dismissed".into()),
                })
                .unwrap();
            rx
        });
        let res = tool.execute(&call_with(valid_args()), &control, None).await;
        assert_eq!(res.status, ToolResultStatus::Rejected);
        assert_eq!(res.output.content["status"], "cancelled");
        assert_eq!(res.output.content["reason"], "dismissed");
        let mut rx = responder.await.unwrap();

        // 3. CallControl cancellation while waiting for reply
        let token = CancellationToken::new();
        let control_cancel = CallControl::new(token.clone(), None);
        let cancel_task = tokio::spawn(async move {
            let _held = rx.recv().await.unwrap();
            token.cancel();
            rx
        });
        let res = tool
            .execute(&call_with(valid_args()), &control_cancel, None)
            .await;
        assert_eq!(res.status, ToolResultStatus::Cancelled);
        let mut rx = cancel_task.await.unwrap();

        // 4. CallControl deadline while waiting for reply
        let control_deadline = CallControl::new(
            CancellationToken::new(),
            Some(Instant::now() + Duration::from_millis(40)),
        );
        let deadline_task = tokio::spawn(async move {
            let _held = rx.recv().await.unwrap();
            tokio::time::sleep(Duration::from_millis(120)).await;
            rx
        });
        let res = tool
            .execute(&call_with(valid_args()), &control_deadline, None)
            .await;
        assert_eq!(res.status, ToolResultStatus::TimedOut);
        let _rx = deadline_task.await.unwrap();
    }
}
