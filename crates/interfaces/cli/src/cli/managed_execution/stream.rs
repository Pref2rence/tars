use super::super::output_format::OutputFormat;
use causa::kernel::{BlockId, InvocationId, ToolResultStatus};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::time::SystemTime;
use tars_execution::session::{ProgressUpdate, ToolPhase, ToolProgress, WorkProgress};
use tars_execution::usage::unix_millis;
use tars_governance::escape_untrusted_text;

pub(super) struct StreamEmitter {
    format: OutputFormat,
    root_agent_id: String,
    agent_names: HashMap<String, String>,
    round_attempts: HashMap<(String, u32), u32>,
    pub(super) emitted_any_text: bool,
    round_emitted_text: bool,
    round_completed: bool,
    need_round_separator: bool,
    pub(super) last_char_was_newline: bool,
    stdout_broken_pipe: bool,
    pub(super) stdout_failed: bool,
    reported_rule_calls: HashSet<(InvocationId, BlockId)>,
    reported_tool_phases: HashSet<(InvocationId, BlockId, &'static str, Option<&'static str>)>,
    reported_server_tool_statuses: HashSet<(InvocationId, usize, &'static str, Option<String>)>,
}

impl StreamEmitter {
    pub(super) fn new(format: OutputFormat, root_agent_id: &str) -> Self {
        Self {
            format,
            root_agent_id: root_agent_id.to_owned(),
            agent_names: HashMap::new(),
            round_attempts: HashMap::new(),
            emitted_any_text: false,
            round_emitted_text: false,
            round_completed: false,
            need_round_separator: false,
            last_char_was_newline: false,
            stdout_broken_pipe: false,
            stdout_failed: false,
            reported_rule_calls: HashSet::new(),
            reported_tool_phases: HashSet::new(),
            reported_server_tool_statuses: HashSet::new(),
        }
    }

    pub(super) fn on_progress_stdio(&mut self, event: &WorkProgress) {
        let mut out = io::stdout().lock();
        let mut err = io::stderr().lock();
        self.on_progress(event, &mut out, &mut err);
    }

    pub(super) fn on_session_event_stdio(&mut self, event: &tars_execution::events::SessionEvent) {
        let mut out = io::stdout().lock();
        let mut err = io::stderr().lock();
        self.on_session_event(event, &mut out, &mut err);
    }

    pub(super) fn reconcile_tool_provenance_stdio(&mut self, calls: &[ToolProgress]) {
        let mut err = io::stderr().lock();
        for call in calls {
            report_tool_rule_provenance(call, &mut self.reported_rule_calls, &mut err);
        }
    }

    fn write_stdout(&mut self, out: &mut dyn Write, bytes: &[u8]) {
        if self.stdout_broken_pipe || self.stdout_failed {
            return;
        }
        match out.write_all(bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                self.stdout_broken_pipe = true;
            }
            Err(_) => {
                self.stdout_failed = true;
            }
        }
    }

    fn flush_stdout(&mut self, out: &mut dyn Write) {
        if self.stdout_broken_pipe || self.stdout_failed {
            return;
        }
        match out.flush() {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                self.stdout_broken_pipe = true;
            }
            Err(_) => {
                self.stdout_failed = true;
            }
        }
    }

    fn write_ndjson(&mut self, out: &mut dyn Write, mut value: serde_json::Value) {
        if self.stdout_broken_pipe || self.stdout_failed {
            return;
        }
        if let Some(obj) = value.as_object_mut()
            && !obj.contains_key("ts_ms")
        {
            obj.insert(
                "ts_ms".to_owned(),
                serde_json::json!(unix_millis(SystemTime::now())),
            );
        }
        if let Ok(line) = serde_json::to_string(&value) {
            self.write_stdout(out, line.as_bytes());
            self.write_stdout(out, b"\n");
            self.flush_stdout(out);
        }
    }

    pub(super) fn on_progress(
        &mut self,
        event: &WorkProgress,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) {
        match self.format {
            OutputFormat::Text | OutputFormat::Json => match &event.update {
                ProgressUpdate::Compaction(progress) => {
                    report_compaction_progress(progress, err, false);
                }
                ProgressUpdate::Tool(call) => {
                    report_tool_rule_provenance(call, &mut self.reported_rule_calls, err);
                }
                _ => {}
            },
            OutputFormat::Stream => match &event.update {
                ProgressUpdate::ModelStarted => {
                    if self.round_emitted_text && !self.round_completed {
                        let _ = writeln!(
                            err,
                            "TARS: model stream retrying; resetting current round preview"
                        );
                    }
                    if self.emitted_any_text {
                        self.need_round_separator = true;
                    }
                    self.round_emitted_text = false;
                    self.round_completed = false;
                }
                ProgressUpdate::Text { delta, .. } => {
                    if !delta.is_empty() {
                        if self.need_round_separator {
                            self.write_stdout(out, b"\n\n");
                            self.need_round_separator = false;
                        }
                        self.write_stdout(out, delta.as_bytes());
                        self.flush_stdout(out);
                        self.emitted_any_text = true;
                        self.round_emitted_text = true;
                        self.last_char_was_newline = delta.ends_with('\n');
                    }
                }
                ProgressUpdate::ModelOutputReady => {
                    self.round_completed = true;
                }
                ProgressUpdate::Tool(call) => {
                    report_tool_rule_provenance(call, &mut self.reported_rule_calls, err);
                    let phase = tool_phase_name(call.phase);
                    let status = call.status.as_ref().map(tool_status_name);
                    if self.reported_tool_phases.insert((
                        call.invocation_id.clone(),
                        call.call_block_id,
                        phase,
                        status,
                    )) {
                        let label = format_tool_status_label(call.phase, status);
                        let _ = writeln!(
                            err,
                            "TARS: tool {}: {label}",
                            escape_untrusted_text(&call.tool_name),
                        );
                    }
                }
                ProgressUpdate::Compaction(progress) => {
                    report_compaction_progress(progress, err, true);
                }
                ProgressUpdate::ServerToolDelta {
                    call_index,
                    tool_name,
                    status,
                    detail,
                    ..
                } => {
                    if self.reported_server_tool_statuses.insert((
                        event.invocation_id.clone(),
                        *call_index,
                        status,
                        detail.clone(),
                    )) {
                        match detail.as_deref().filter(|s| !s.is_empty()) {
                            Some(detail_text) => {
                                let _ = writeln!(
                                    err,
                                    "TARS: server tool {}: {status} ({})",
                                    escape_untrusted_text(tool_name),
                                    escape_untrusted_text(detail_text),
                                );
                            }
                            None => {
                                let _ = writeln!(
                                    err,
                                    "TARS: server tool {}: {status}",
                                    escape_untrusted_text(tool_name),
                                );
                            }
                        }
                    }
                }
                ProgressUpdate::Reasoning { .. }
                | ProgressUpdate::ToolCallDelta { .. }
                | ProgressUpdate::RoundCompleted(_) => {}
            },
            OutputFormat::StreamJson => match &event.update {
                ProgressUpdate::ModelStarted => {
                    let key = (
                        event.invocation_id.turn_id.0.clone(),
                        event.invocation_id.round_id.0,
                    );
                    let attempt = self.round_attempts.entry(key).or_insert(0);
                    *attempt += 1;
                    let attempt = *attempt;
                    if attempt > 1 {
                        self.write_ndjson(
                            out,
                            serde_json::json!({
                                "type": "model_retry",
                                "conversation_id": event.work.conversation_id.as_str(),
                                "work_id": event.work.turn_id.0,
                                "invocation_id": {
                                    "turn_id": event.invocation_id.turn_id.0,
                                    "round_id": event.invocation_id.round_id.0,
                                },
                                "attempt": attempt,
                                "reason": "mid_stream_reset",
                            }),
                        );
                    }
                    self.write_ndjson(
                        out,
                        serde_json::json!({
                            "type": "model_started",
                            "conversation_id": event.work.conversation_id.as_str(),
                            "work_id": event.work.turn_id.0,
                            "attempt": attempt,
                            "invocation_id": {
                                "turn_id": event.invocation_id.turn_id.0,
                                "round_id": event.invocation_id.round_id.0,
                            },
                        }),
                    );
                }
                ProgressUpdate::Text { delta, truncated } => {
                    self.write_ndjson(
                        out,
                        serde_json::json!({
                            "type": "text_delta",
                            "delta": delta,
                            "truncated": truncated,
                        }),
                    );
                }
                ProgressUpdate::Reasoning { delta, truncated } => {
                    self.write_ndjson(
                        out,
                        serde_json::json!({
                            "type": "reasoning_delta",
                            "delta": delta,
                            "truncated": truncated,
                        }),
                    );
                }
                ProgressUpdate::ToolCallDelta {
                    call_index,
                    name_delta,
                    arguments_delta,
                    truncated,
                } => {
                    self.write_ndjson(
                        out,
                        serde_json::json!({
                            "type": "tool_call_delta",
                            "call_index": call_index,
                            "name_delta": name_delta,
                            "arguments_delta": arguments_delta,
                            "truncated": truncated,
                        }),
                    );
                }
                ProgressUpdate::ServerToolDelta {
                    call_index,
                    provider_call_id,
                    tool_name,
                    status,
                    detail,
                    truncated,
                } => {
                    self.write_ndjson(
                        out,
                        serde_json::json!({
                            "type": "server_tool_delta",
                            "call_index": call_index,
                            "provider_call_id": provider_call_id,
                            "tool_name": tool_name,
                            "status": status,
                            "detail": detail,
                            "truncated": truncated,
                        }),
                    );
                }
                ProgressUpdate::ModelOutputReady => {}
                ProgressUpdate::RoundCompleted(round) => {
                    let mut payload = serde_json::json!({
                        "type": "round_usage",
                        "conversation_id": event.work.conversation_id.as_str(),
                        "work_id": event.work.turn_id.0,
                        "invocation_id": {
                            "turn_id": event.invocation_id.turn_id.0,
                            "round_id": event.invocation_id.round_id.0,
                        },
                        "stop_reason": round.stop_reason,
                        "raw_stop_reason": round.raw_stop_reason,
                        "usage": round.usage.as_ref().map(|u| {
                            crate::cli::usage_json::figures_value(&u.figures())
                        }),
                    });
                    if !round.citations.is_empty()
                        && let Some(obj) = payload.as_object_mut()
                    {
                        obj.insert("citations".to_owned(), serde_json::json!(&round.citations));
                    }
                    self.write_ndjson(out, payload);
                }
                ProgressUpdate::Tool(call) => {
                    report_tool_rule_provenance(call, &mut self.reported_rule_calls, err);
                    let phase = tool_phase_name(call.phase);
                    let status = call.status.as_ref().map(tool_status_name);
                    if self.reported_tool_phases.insert((
                        call.invocation_id.clone(),
                        call.call_block_id,
                        phase,
                        status,
                    )) {
                        self.write_ndjson(
                            out,
                            serde_json::json!({
                                "type": "tool_progress",
                                "invocation_id": {
                                    "turn_id": call.invocation_id.turn_id.0,
                                    "round_id": call.invocation_id.round_id.0,
                                },
                                "call_block_id": call.call_block_id.0.to_string(),
                                "tool_name": call.tool_name,
                                "phase": phase,
                                "status": status,
                                "arguments_summary": call.arguments_summary,
                                "operation_not_started": call.operation_not_started,
                                "permission_rule": call
                                    .permission_decision
                                    .as_ref()
                                    .and_then(|decision| decision.rule_summary()),
                            }),
                        );
                    }
                }
                ProgressUpdate::Compaction(progress) => {
                    report_compaction_progress(progress, err, false);
                    self.write_ndjson(out, compaction_progress_json(progress));
                }
            },
        }
    }

    pub(super) fn on_session_event(
        &mut self,
        event: &tars_execution::events::SessionEvent,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) {
        use tars_execution::events::{OperationStatus, SessionEvent};
        match event {
            SessionEvent::AgentRegistered { agent_id, name, .. } => {
                self.agent_names.insert(agent_id.clone(), name.clone());
            }
            SessionEvent::AutoWakeupLimitReached {
                agent_id,
                max_auto_wakeups,
                ..
            } => {
                let label = self
                    .agent_names
                    .get(agent_id)
                    .map(String::as_str)
                    .unwrap_or(agent_id.as_str());
                let _ = writeln!(
                    err,
                    "TARS: auto-wakeup limit ({max_auto_wakeups}) reached for agent {}",
                    escape_untrusted_text(label),
                );
                if self.format == OutputFormat::StreamJson {
                    self.write_ndjson(
                        out,
                        serde_json::json!({
                            "type": "agent_event",
                            "event": "auto_wakeup_limit_reached",
                            "agent_id": agent_id,
                            "agent_name": label,
                            "max_auto_wakeups": max_auto_wakeups,
                        }),
                    );
                }
            }
            SessionEvent::OperationStateChanged {
                operation_id,
                target_agent_id,
                parent_operation_id,
                status,
                ..
            } if target_agent_id != &self.root_agent_id
                && !matches!(status, OperationStatus::Creating) =>
            {
                let label = self
                    .agent_names
                    .get(target_agent_id)
                    .map(String::as_str)
                    .unwrap_or(target_agent_id.as_str());
                let _ = writeln!(
                    err,
                    "TARS: [agent: {}] {}",
                    escape_untrusted_text(label),
                    status.as_str(),
                );
                if self.format == OutputFormat::StreamJson {
                    self.write_ndjson(
                        out,
                        serde_json::json!({
                            "type": "agent_event",
                            "event": "operation_state_changed",
                            "agent_id": target_agent_id,
                            "agent_name": label,
                            "operation_id": operation_id,
                            "parent_operation_id": parent_operation_id,
                            "status": status.as_str(),
                        }),
                    );
                }
            }
            _ => {}
        }
    }
}

fn tool_phase_name(phase: ToolPhase) -> &'static str {
    match phase {
        ToolPhase::Waiting => "waiting",
        ToolPhase::Running => "running",
        ToolPhase::Returned => "returned",
        ToolPhase::Committed => "committed",
        ToolPhase::NotStarted => "not_started",
        ToolPhase::Unknown => "unknown",
    }
}

fn tool_status_name(status: &ToolResultStatus) -> &'static str {
    match status {
        ToolResultStatus::Succeeded => "succeeded",
        ToolResultStatus::Failed => "failed",
        ToolResultStatus::Rejected => "rejected",
        ToolResultStatus::Cancelled => "cancelled",
        ToolResultStatus::TimedOut => "timed_out",
        ToolResultStatus::UnknownOutcome => "unknown_outcome",
    }
}

fn format_tool_status_label(phase: ToolPhase, status: Option<&'static str>) -> String {
    match phase {
        ToolPhase::Waiting => "waiting".to_owned(),
        ToolPhase::Running => "running".to_owned(),
        ToolPhase::Returned => match status {
            Some(s) if s != "succeeded" => format!("returned ({s})"),
            _ => "returned".to_owned(),
        },
        ToolPhase::Committed => match status {
            Some("succeeded") | None => "committed".to_owned(),
            Some(s) => format!("committed ({s})"),
        },
        ToolPhase::NotStarted => "not_started".to_owned(),
        ToolPhase::Unknown => "unknown".to_owned(),
    }
}

fn compaction_progress_json(
    progress: &tars_context::compact::CompactionProgress,
) -> serde_json::Value {
    use tars_context::compact::CompactionProgress;
    match progress {
        CompactionProgress::Started {
            trigger,
            estimate_before,
        } => serde_json::json!({
            "type": "compaction",
            "stage": "started",
            "trigger": trigger.name(),
            "estimate_before": estimate_before,
        }),
        CompactionProgress::Finished {
            trigger,
            estimate_before,
            estimate_after,
            record,
        } => serde_json::json!({
            "type": "compaction",
            "stage": "finished",
            "trigger": trigger.name(),
            "estimate_before": estimate_before,
            "estimate_after": estimate_after,
            "record": record,
        }),
        CompactionProgress::MicroCompacted {
            trigger,
            estimate_before,
            estimate_after,
            cleared_results,
            record,
        } => serde_json::json!({
            "type": "compaction",
            "stage": "micro_compacted",
            "trigger": trigger.name(),
            "estimate_before": estimate_before,
            "estimate_after": estimate_after,
            "cleared_results": cleared_results,
            "record": record,
        }),
        CompactionProgress::Abandoned { trigger, reason } => serde_json::json!({
            "type": "compaction",
            "stage": "abandoned",
            "trigger": trigger.name(),
            "reason": reason.name(),
        }),
        CompactionProgress::Trimmed {
            before_tokens,
            after_tokens,
        } => serde_json::json!({
            "type": "compaction",
            "stage": "trimmed",
            "before_tokens": before_tokens,
            "after_tokens": after_tokens,
        }),
    }
}

fn report_tool_rule_provenance(
    call: &ToolProgress,
    reported_rule_calls: &mut HashSet<(InvocationId, BlockId)>,
    err: &mut dyn Write,
) {
    let Some(summary) = call
        .permission_decision
        .as_ref()
        .and_then(|decision| decision.rule_summary())
    else {
        return;
    };
    if reported_rule_calls.insert((call.invocation_id.clone(), call.call_block_id)) {
        let _ = writeln!(
            err,
            "TARS: {}: {}",
            escape_untrusted_text(&call.tool_name),
            summary
        );
    }
}

pub(super) fn report_compaction_progress(
    progress: &tars_context::compact::CompactionProgress,
    err: &mut dyn Write,
    verbose: bool,
) {
    use tars_context::compact::{CompactionAbandon, CompactionProgress};
    match progress {
        CompactionProgress::Trimmed {
            before_tokens,
            after_tokens,
        } => {
            let _ = writeln!(
                err,
                "TARS: request frame temporarily trimmed (~{before_tokens} -> ~{after_tokens} tokens)"
            );
        }
        CompactionProgress::Abandoned {
            reason: CompactionAbandon::PrefixTooLarge,
            ..
        } => {
            let _ = writeln!(err, "TARS: fixed prefix too large; compaction skipped");
        }
        CompactionProgress::Started {
            trigger,
            estimate_before,
        } if verbose => {
            let _ = writeln!(
                err,
                "TARS: compacting ({}) ~{estimate_before} tokens",
                trigger.name()
            );
        }
        CompactionProgress::Finished {
            trigger,
            estimate_before,
            estimate_after,
            ..
        } if verbose => {
            let _ = writeln!(
                err,
                "TARS: compacted ({}) ~{estimate_before} -> ~{estimate_after} tokens",
                trigger.name()
            );
        }
        CompactionProgress::MicroCompacted {
            trigger,
            estimate_before,
            estimate_after,
            cleared_results,
            ..
        } if verbose => {
            let _ = writeln!(
                err,
                "TARS: micro-compacted ({}) {cleared_results} tool result(s), ~{estimate_before} -> ~{estimate_after} tokens",
                trigger.name()
            );
        }
        CompactionProgress::Abandoned { trigger, reason } if verbose => {
            let _ = writeln!(
                err,
                "TARS: compaction abandoned ({}): {}",
                trigger.name(),
                reason.name()
            );
        }
        CompactionProgress::Started { .. }
        | CompactionProgress::Finished { .. }
        | CompactionProgress::MicroCompacted { .. }
        | CompactionProgress::Abandoned { .. } => {}
    }
}
