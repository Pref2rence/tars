use super::{
    CancellationToken, Connection, ManagedSession, Result, failed, invalid, s, tools::Updates,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use causa::runtime::{TurnInterruption, TurnResult};
use std::{sync::Arc, time::Duration};
use tars_app::application::{ApplicationError, RepairError, text_input};
use tars_context::media::{
    MAX_IMAGE_BYTES, MAX_IMAGES_PER_MESSAGE, PreparedImage, prepare_image_from_bytes,
};
use tars_execution::events::SessionEvent;
use tars_execution::session::{
    ProgressUpdate, SubmitRequest, WorkProgress, WorkRef, WorkResult, WorkState,
};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

fn is_pdf_blob(blob: &s::BlobResourceContents) -> bool {
    blob.mime_type
        .as_deref()
        .is_some_and(|mime| mime.eq_ignore_ascii_case("application/pdf"))
        || blob.uri.to_ascii_lowercase().ends_with(".pdf")
}

fn input(
    blocks: Vec<s::ContentBlock>,
    input_modalities: Option<&[String]>,
) -> Result<(String, Vec<PreparedImage>)> {
    let mut text = Vec::new();
    let mut images = Vec::new();
    for block in blocks {
        match block {
            s::ContentBlock::Text(t) => text.push(t.text),
            s::ContentBlock::ResourceLink(link) => {
                text.push(format!("{} ({})", link.name, link.uri))
            }
            s::ContentBlock::Resource(resource) => match resource.resource {
                s::EmbeddedResourceResource::TextResourceContents(r) => {
                    text.push(format!("{}\n{}", r.uri, r.text))
                }
                s::EmbeddedResourceResource::BlobResourceContents(blob) if is_pdf_blob(&blob) => {
                    if let Err(err) =
                        tars_kernel::definition::validate_input_modality(input_modalities, "pdf")
                    {
                        return Err(invalid(&err.to_string()));
                    }
                    return Err(invalid(
                        "PDF input is not yet supported by the current TARS runtime transport",
                    ));
                }
                _ => return Err(invalid("only text resources are supported")),
            },
            s::ContentBlock::Audio(_) => {
                if let Err(err) =
                    tars_kernel::definition::validate_input_modality(input_modalities, "audio")
                {
                    return Err(invalid(&err.to_string()));
                }
                return Err(invalid(
                    "audio input is not yet supported by the current TARS runtime transport",
                ));
            }
            s::ContentBlock::Image(image) => {
                if let Err(err) =
                    tars_kernel::definition::validate_input_modality(input_modalities, "image")
                {
                    return Err(invalid(&err.to_string()));
                }
                if images.len() >= MAX_IMAGES_PER_MESSAGE
                    || image.data.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4
                {
                    return Err(invalid("image limit exceeded"));
                }
                let bytes = STANDARD
                    .decode(image.data)
                    .map_err(|_| invalid("invalid image encoding"))?;
                let prepared =
                    prepare_image_from_bytes(bytes, None).map_err(|_| invalid("invalid image"))?;
                if prepared.media_type != image.mime_type {
                    return Err(invalid("image MIME mismatch"));
                }
                images.push(prepared)
            }
            _ => return Err(invalid("unsupported prompt content")),
        }
    }
    let text = text.join("\n");
    if text.trim().is_empty() && images.is_empty() {
        return Err(invalid("empty prompt"));
    }
    Ok((text, images))
}

struct Stream {
    updates: Updates,
    context: super::context::Progress,
    agents: Option<(Connection, s::SessionId)>,
    buffer_retries: bool,
    pending: Vec<(bool, String)>,
    message: String,
    emitted: String,
    incomplete: bool,
    truncated: bool,
}

impl Stream {
    fn chunk(&mut self, thought: bool, text: &str) -> Result<()> {
        if !thought {
            self.emitted.push_str(text);
        }
        let id = if thought {
            format!("{}:thought", self.message)
        } else {
            self.message.clone()
        };
        let chunk = s::ContentChunk::new(text.into()).message_id(s::MessageId::new(id));
        self.updates.send(if thought {
            s::SessionUpdate::AgentThoughtChunk(chunk)
        } else {
            s::SessionUpdate::AgentMessageChunk(chunk)
        })
    }

    fn finish_text(&mut self, text: &str) -> Result<()> {
        let suffix = text
            .strip_prefix(&self.emitted)
            .ok_or_else(|| failed("stream disagrees with final output"))?;
        if !suffix.is_empty() {
            self.chunk(false, suffix)?;
        }
        Ok(())
    }

    fn agent_event(&mut self, session: &ManagedSession, event: &SessionEvent) -> Result<()> {
        if let Some((cx, session_id)) = &self.agents {
            super::agents::report_event(session_id, session, cx, event);
        }
        if let SessionEvent::AgentProgress { progress, .. } = event
            && let ProgressUpdate::Tool(call) = &progress.update
        {
            self.updates.progress(&progress.work, call)?;
        }
        Ok(())
    }

    fn progress(&mut self, event: &WorkProgress) -> Result<()> {
        match &event.update {
            ProgressUpdate::ModelStarted => {
                self.incomplete |=
                    self.truncated && (!self.buffer_retries || self.pending.is_empty());
                self.truncated = false;
                self.pending.clear();
                self.emitted.clear();
                let inv = &event.invocation_id;
                self.message = format!("{}:{}", inv.turn_id.0, inv.round_id.0);
            }
            ProgressUpdate::Text { delta, truncated }
            | ProgressUpdate::Reasoning { delta, truncated } => {
                let thought = matches!(event.update, ProgressUpdate::Reasoning { .. });
                if thought && *truncated {
                    self.incomplete = true;
                }
                if !thought && self.truncated {
                    return Ok(());
                }
                self.truncated |= !thought && *truncated;
                if self.buffer_retries {
                    self.pending.push((thought, delta.clone()))
                } else {
                    self.chunk(thought, delta)?
                }
            }
            ProgressUpdate::ModelOutputReady | ProgressUpdate::RoundCompleted(_) => {
                for (thought, delta) in std::mem::take(&mut self.pending) {
                    self.chunk(thought, &delta)?
                }
            }
            ProgressUpdate::Compaction(event) => self.context.report(&self.updates, event)?,
            ProgressUpdate::Tool(call) => self.updates.progress(&event.work, call)?,
            _ => {}
        }
        Ok(())
    }
}

async fn settle(session: &ManagedSession, work: &WorkRef) -> Result<(WorkRef, Arc<WorkResult>)> {
    let result = loop {
        let observation = session
            .wait(work, Duration::from_secs(60))
            .await
            .map_err(|_| failed("work observation failed"))?;
        if let WorkState::Finished(result) = observation.state {
            break result;
        }
    };
    let last = session
        .wait_settled_after(work)
        .await
        .map_err(|_| failed("session did not settle"))?;
    if let Some(last) = last
        && let WorkState::Finished(result) = session
            .observe(&last)
            .map_err(|_| failed("missing follow-up"))?
            .state
    {
        return Ok((last, result));
    }
    Ok((work.clone(), result))
}

pub(super) async fn run(
    server: &super::Server,
    state: &super::Session,
    mut req: s::PromptRequest,
    cx: Connection,
    token: CancellationToken,
) -> Result<s::PromptResponse> {
    let (_, caps) = server
        .host
        .get()
        .ok_or_else(|| failed("missing session host"))?;
    let context = super::context::Progress::new(*caps);
    let session = &state.managed;
    let definition = session
        .effective_definition()
        .ok_or_else(|| failed("missing model"))?;
    server.expand(session, &mut req.prompt).await?;
    let (text, images) = input(req.prompt, definition.input_modalities.as_deref())?;
    let mut approvals = session.connect_approvals();
    let mut clarifications = session.connect_clarifications();
    let mut progress = session.subscribe_progress();
    let mut events = session.subscribe_events();
    let mut events_open = true;
    let root = definition
        .workspace_root
        .as_deref()
        .ok_or_else(|| failed("missing workspace"))?;
    let key = causa::runtime::new_block_id().0.to_string();
    let cancelled = || s::PromptResponse::new(s::StopReason::Cancelled);
    if token.is_cancelled() {
        return Ok(cancelled());
    }
    let agents = caps.agents.then(|| (cx.clone(), req.session_id.clone()));
    let updates = Updates::new(cx, req.session_id);
    let submit = || {
        if images.is_empty() {
            session
                .submit(SubmitRequest {
                    request_key: key.clone(),
                    blocks: vec![text_input(text.clone())],
                })
                .map_err(|e| e.reason)
        } else {
            session.submit_with_images(
                key.clone(),
                (!text.is_empty()).then_some(text.as_str()),
                &images,
            )
        }
    };
    let receipt = match submit() {
        Ok(receipt) => receipt,
        Err(ApplicationError::Repair(RepairError::Materials(_))) => {
            let last = state.last_work.lock().unwrap().clone();
            if !updates.repair(session, last.as_ref(), &token).await? || token.is_cancelled() {
                return Ok(cancelled());
            }
            submit().map_err(|_| failed("submission rejected after repair"))?
        }
        Err(ApplicationError::SaveBlocked(_)) => return Err(failed("session save blocked")),
        Err(_) => return Err(failed("submission rejected")),
    };
    *state.last_work.lock().unwrap() = Some(receipt.work.clone());
    let mut stream = Stream {
        updates,
        context,
        agents,
        buffer_retries: definition.max_model_attempts.unwrap_or(1) > 1,
        pending: Vec::new(),
        message: receipt.work.turn_id.0.clone(),
        emitted: String::new(),
        incomplete: false,
        truncated: false,
    };
    let settled = settle(session, &receipt.work);
    tokio::pin!(settled);
    let mut stopping = false;
    let mut disconnected = false;
    let outcome = loop {
        tokio::select! {
            biased;
            _ = token.cancelled(), if !stopping => {
                stopping = true;
                let _ = session.cancel(&receipt.work);
                session.cancel_all_active();
            }
            result = &mut settled => break result,
            Some(request) = approvals.recv() => {
                if stopping {
                    let _ = request.reply.send(tars_governance::ApprovalDecision::Deny { reason: None });
                } else if stream.updates.approve(request, root, token.clone()).is_err() {
                    token.cancel();
                    disconnected = true;
                }
            }
            Some(request) = clarifications.recv() => {
                if stopping {
                    let _ = request.reply.send(tars_governance::ClarificationDecision::Cancelled {reason:None});
                } else if stream.updates.clarify(request, token.clone()).is_err() {
                    token.cancel();
                    disconnected = true;
                }
            }
            event = progress.recv() => match event {
                Ok(event) => if !disconnected && stream.progress(&event).is_err() {
                    token.cancel();
                    disconnected = true;
                },
                Err(RecvError::Lagged(_)) => stream.incomplete = true,
                Err(RecvError::Closed) => break Err(failed("progress stream closed")),
            },
            event = events.recv(), if events_open => match event {
                Ok(event) => if !disconnected && stream.agent_event(session, &event).is_err() {
                    token.cancel();
                    disconnected = true;
                },
                Err(RecvError::Lagged(_)) => stream.incomplete = true,
                Err(RecvError::Closed) => events_open = false,
            }
        }
    };
    if let Ok((last, _)) = &outcome {
        *state.last_work.lock().unwrap() = Some(last.clone());
    }
    let saved = session.wait_saved().await;
    if saved.is_err() {
        eprintln!("TARS: ACP session save blocked");
    }
    loop {
        match progress.try_recv() {
            Ok(event) => stream.progress(&event)?,
            Err(TryRecvError::Lagged(_)) => stream.incomplete = true,
            Err(_) => break,
        }
    }
    loop {
        match events.try_recv() {
            Ok(event) => stream.agent_event(session, &event)?,
            Err(TryRecvError::Lagged(_)) => stream.incomplete = true,
            Err(_) => break,
        }
    }
    let mut root_calls = std::collections::HashMap::new();
    for work in std::iter::once(&receipt.work).chain(
        outcome
            .as_ref()
            .ok()
            .map(|(w, _)| w)
            .filter(|w| **w != receipt.work),
    ) {
        if let Ok(obs) = session.observe(work) {
            for call in &obs.tools.calls {
                stream.updates.progress(work, call)?;
                root_calls.insert(call.call_block_id, (work, call.clone()));
            }
        }
    }
    if !token.is_cancelled() && saved.is_ok() {
        stream.updates.results(session, root, &root_calls)?;
    }
    stream.updates.finish()?;
    stream
        .context
        .finish(&stream.updates, token.is_cancelled())?;
    if saved.is_err() {
        stream
            .context
            .warn(&stream.updates, "Session changes could not be saved")?;
    }
    if token.is_cancelled() {
        return Ok(cancelled());
    }
    saved.map_err(|_| failed("session save blocked"))?;
    let (_, result) = outcome?;
    let final_output = crate::cli::execute::present_outcome(&result);
    let reason = match final_output.kind {
        "completed" => {
            stream.finish_text(&final_output.text)?;
            s::StopReason::EndTurn
        }
        "cancelled" => s::StopReason::Cancelled,
        "max_tokens" => {
            // The provider's partial answer is live output only. Causa keeps
            // it on the interruption and does not commit it to history.
            if let WorkResult::Run(TurnResult::Interrupted {
                cause: TurnInterruption::ModelMaxTokens { output, .. },
            }) = result.as_ref()
            {
                stream.finish_text(&output.response.text())?;
            }
            s::StopReason::MaxTokens
        }
        "max_model_rounds" | "max_tool_calls" => s::StopReason::MaxTurnRequests,
        "refused" => s::StopReason::Refusal,
        kind => {
            // Only stable categories may enter the editor's persisted timeline.
            let warning = match (kind, final_output.model_failure.as_ref()) {
                ("model_failed", Some(failure)) => {
                    format!("Turn stopped: model_failed/{}", failure.kind)
                }
                _ => format!("Turn stopped: {kind}"),
            };
            stream.context.warn(&stream.updates, &warning)?;
            return Err(failed(kind));
        }
    };
    if stream.incomplete && reason != s::StopReason::Cancelled {
        return Err(failed("incomplete progress stream"));
    }
    if let Some(usage) = super::context::usage(session) {
        stream.updates.send(usage)?;
    }
    Ok(s::PromptResponse::new(reason))
}
