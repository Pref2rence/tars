use super::types::{ProgressUpdate, RoundTelemetry, WorkProgress, WorkRef};
use crate::usage::CallUsage;
use causa::kernel::{InvocationId, ModelStopReason, ServerToolStatus, StreamDelta};
use causa::runtime::{RunEvent, RunObserver};
use std::sync::Arc;
use tokio::sync::broadcast;

pub(super) const PROGRESS_CAPACITY: usize = 128;
const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_TOOL_NAME_BYTES: usize = 256;

fn bound_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), end < text.len())
}

fn stop_reason_name(reason: ModelStopReason) -> &'static str {
    match reason {
        ModelStopReason::EndTurn => "end_turn",
        ModelStopReason::ToolUse => "tool_use",
        ModelStopReason::MaxTokens => "max_tokens",
        ModelStopReason::PauseTurn => "pause_turn",
        ModelStopReason::Refusal => "refusal",
        ModelStopReason::ContextWindowExceeded => "context_window_exceeded",
        ModelStopReason::Unrecognized => "unrecognized",
    }
}

fn server_tool_status_name(status: ServerToolStatus) -> &'static str {
    match status {
        ServerToolStatus::Started => "started",
        ServerToolStatus::InProgress => "in_progress",
        ServerToolStatus::Searching => "searching",
        ServerToolStatus::Completed => "completed",
        _ => "unknown",
    }
}

fn emit(
    sender: &broadcast::Sender<Arc<WorkProgress>>,
    work: &WorkRef,
    invocation_id: &InvocationId,
    update: ProgressUpdate,
) {
    let _ = sender.send(Arc::new(WorkProgress {
        work: work.clone(),
        invocation_id: invocation_id.clone(),
        update,
    }));
}

pub(super) fn observer(
    sender: broadcast::Sender<Arc<WorkProgress>>,
    work: WorkRef,
    previous: Option<Arc<RunObserver>>,
    tools: super::ToolReporter,
) -> Arc<RunObserver> {
    Arc::new(move |event| {
        if let Some(previous) = &previous {
            previous(event);
        }
        tools.observe(event);
        // Broadcast is advisory. Without a subscriber, do not allocate or copy
        // an owned preview from the runner's borrowed observation.
        if sender.receiver_count() == 0 {
            return;
        }
        let (invocation_id, update) = match event {
            RunEvent::ModelRequestReady { request, .. } => {
                (&request.invocation_id, ProgressUpdate::ModelStarted)
            }
            RunEvent::ModelDelta {
                invocation_id,
                delta: StreamDelta::TextDelta { delta },
                ..
            } => {
                let (delta, truncated) = bound_utf8(delta, MAX_TEXT_BYTES);
                (*invocation_id, ProgressUpdate::Text { delta, truncated })
            }
            RunEvent::ModelDelta {
                invocation_id,
                delta: StreamDelta::ReasoningDelta { delta },
                ..
            } => {
                if delta.is_empty() {
                    return;
                }
                let (delta, truncated) = bound_utf8(delta, MAX_TEXT_BYTES);
                (
                    *invocation_id,
                    ProgressUpdate::Reasoning { delta, truncated },
                )
            }
            RunEvent::ModelDelta {
                invocation_id,
                delta:
                    StreamDelta::ToolCallDelta {
                        call_index,
                        name_delta,
                        arguments_delta,
                        ..
                    },
                ..
            } => {
                let name = name_delta.as_deref().filter(|s| !s.is_empty());
                let arguments = arguments_delta.as_deref().filter(|s| !s.is_empty());
                if name.is_none() && arguments.is_none() {
                    return;
                }
                let (name_delta, name_truncated) = match name {
                    Some(text) => {
                        let (bounded, truncated) = bound_utf8(text, MAX_TOOL_NAME_BYTES);
                        (Some(bounded), truncated)
                    }
                    None => (None, false),
                };
                let (arguments_delta, arguments_truncated) = match arguments {
                    Some(text) => {
                        let (bounded, truncated) = bound_utf8(text, MAX_TEXT_BYTES);
                        (Some(bounded), truncated)
                    }
                    None => (None, false),
                };
                (
                    *invocation_id,
                    ProgressUpdate::ToolCallDelta {
                        call_index: *call_index,
                        name_delta,
                        arguments_delta,
                        truncated: name_truncated || arguments_truncated,
                    },
                )
            }
            RunEvent::ModelDelta {
                invocation_id,
                delta:
                    StreamDelta::ServerToolDelta {
                        call_index,
                        provider_call_id,
                        tool_name,
                        status,
                        detail,
                        ..
                    },
                ..
            } => {
                let (tool_name, name_truncated) = bound_utf8(tool_name, MAX_TOOL_NAME_BYTES);
                let (detail, detail_truncated) = match detail {
                    Some(text) if !text.is_empty() => {
                        let (bounded, truncated) = bound_utf8(text, MAX_TEXT_BYTES);
                        (Some(bounded), truncated)
                    }
                    _ => (None, false),
                };
                (
                    *invocation_id,
                    ProgressUpdate::ServerToolDelta {
                        call_index: *call_index,
                        provider_call_id: provider_call_id.clone(),
                        tool_name,
                        status: server_tool_status_name(*status),
                        detail,
                        truncated: name_truncated || detail_truncated,
                    },
                )
            }
            RunEvent::ModelOutput {
                invocation_id,
                output,
                ..
            } => {
                // No await, task, history or admission coupling. Slow receivers detect
                // Lagged and still obtain the reliable result through wait/observe.
                emit(
                    &sender,
                    &work,
                    invocation_id,
                    ProgressUpdate::ModelOutputReady,
                );
                emit(
                    &sender,
                    &work,
                    invocation_id,
                    ProgressUpdate::RoundCompleted(RoundTelemetry {
                        stop_reason: stop_reason_name(output.stop_reason),
                        raw_stop_reason: output.raw_stop_reason.clone(),
                        usage: output.usage.as_ref().map(CallUsage::from_model_usage),
                        citations: output.citations.clone(),
                    }),
                );
                return;
            }
            _ => return,
        };
        // No await, task, history or admission coupling. Slow receivers detect
        // Lagged and still obtain the reliable result through wait/observe.
        emit(&sender, &work, invocation_id, update);
    })
}
