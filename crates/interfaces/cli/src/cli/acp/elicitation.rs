//! One flat ACP form per ask_user call. Model-provided identifiers are data,
//! never schema keys (a question ID could otherwise shadow a custom field).
use super::s;
use tars_governance::{
    ClarificationAnswer, ClarificationQuestion, ClarificationRequest, escape_untrusted_text,
};

pub(super) fn form(
    request: &ClarificationRequest,
    session: s::SessionId,
    call: s::ToolCallId,
) -> s::CreateElicitationRequest {
    let mut schema = s::ElicitationSchema::new();
    for (index, q) in request.questions.iter().enumerate() {
        let key = format!("q{}", index + 1);
        let labels = q.options.iter().map(|o| o.label.clone()).collect();
        let mut notes = Vec::new();
        if q.allow_custom {
            notes.push(
                if q.multi_select {
                    "Select options, enter your own answer, or both."
                } else {
                    "Choose one option or enter your own answer."
                }
                .to_owned(),
            );
        }
        for option in &q.options {
            if let Some(description) = &option.description {
                notes.push(format!("{}: {description}", option.label));
            }
        }
        let description = (!notes.is_empty()).then(|| notes.join("\n"));
        schema = if q.multi_select {
            schema.property(
                &key,
                s::MultiSelectPropertySchema::new(labels)
                    .title(q.question.clone())
                    .description(description)
                    .min_items(u64::from(!q.allow_custom))
                    .max_items(q.options.len() as u64),
                !q.allow_custom,
            )
        } else {
            schema.property(
                &key,
                s::StringPropertySchema::new()
                    .title(q.question.clone())
                    .description(description)
                    .enum_values(labels),
                !q.allow_custom,
            )
        };
        if q.allow_custom {
            schema = schema.property(
                format!("{key}_custom"),
                s::StringPropertySchema::new().title(format!("Other answer for {}", q.question)),
                false,
            );
        }
    }
    let scope = s::ElicitationSessionScope::new(session.clone()).tool_call_id(call);
    let mut message = String::from(
        "Answer each question. TARS saves answers and sends them to the model. Do not enter secrets.",
    );
    if request.agent_id != session.0.as_ref() {
        message = format!("[{}] {message}", escape_untrusted_text(&request.agent_name));
    }
    s::CreateElicitationRequest::new(s::ElicitationFormMode::new(scope, schema), message)
}

pub(super) fn answers(
    questions: &[ClarificationQuestion],
    action: s::ElicitationAction,
) -> Option<Vec<ClarificationAnswer>> {
    use s::ElicitationContentValue as Value;
    let s::ElicitationAction::Accept(accepted) = action else {
        return None;
    };
    let mut fields = accepted.content?;
    let mut answers = Vec::with_capacity(questions.len());
    for (question_index, q) in questions.iter().enumerate() {
        let key = format!("q{}", question_index + 1);
        let selected_labels = match fields.remove(&key) {
            Some(Value::String(label)) if !q.multi_select => vec![label],
            Some(Value::StringArray(labels))
                if q.multi_select && labels.len() <= q.options.len() =>
            {
                labels
            }
            None if q.allow_custom => Vec::new(),
            _ => return None,
        };
        let custom_text = match fields.remove(&format!("{key}_custom")) {
            Some(Value::String(text)) if q.allow_custom => {
                (!text.trim().is_empty()).then(|| text.trim().to_owned())
            }
            None => None,
            _ => return None,
        };
        if (selected_labels.is_empty() && custom_text.is_none())
            || (!q.multi_select && !selected_labels.is_empty() && custom_text.is_some())
        {
            return None;
        }
        let mut selected_indices = Vec::new();
        for label in &selected_labels {
            let index = q.options.iter().position(|o| o.label == *label)?;
            if selected_indices.contains(&index) {
                return None;
            }
            selected_indices.push(index);
        }
        answers.push(ClarificationAnswer {
            question_id: q.id.clone(),
            question_index,
            selected_indices,
            selected_labels,
            custom_text,
        });
    }
    fields.is_empty().then_some(answers)
}
