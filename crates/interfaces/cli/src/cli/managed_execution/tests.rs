use super::mcp_notices;
use tars_app::{McpServerStatus, McpSkippedTool, McpTransport};

#[test]
fn notices_name_unavailable_servers_and_skipped_tools() {
    let status = [
        McpServerStatus {
            id: "git".into(),
            transport: McpTransport::Stdio,
            enabled: true,
            ready: false,
            reason: Some("startup timed out after 1s".into()),
            ready_tools: Vec::new(),
            skipped_tools: Vec::new(),
        },
        McpServerStatus {
            id: "docs".into(),
            transport: McpTransport::Stdio,
            enabled: true,
            ready: true,
            reason: None,
            ready_tools: Vec::new(),
            skipped_tools: vec![McpSkippedTool {
                name: "mcp_docs_bad.name".into(),
                reason: "invalid name".into(),
            }],
        },
    ];
    assert_eq!(
        mcp_notices(&status),
        [
            "TARS: MCP server 'git' is unavailable: startup timed out after 1s",
            "TARS: MCP tool skipped: mcp_docs_bad.name (invalid name)",
        ]
    );
    assert!(mcp_notices(&[]).is_empty());
}

#[test]
fn recovery_limit_warning_names_the_import_boundary() {
    assert_eq!(super::recovery_limit_warning(true), "");
    let warning = super::recovery_limit_warning(false);
    assert!(warning.contains("64 MiB"));
    assert!(warning.contains("cannot import"));
}

fn work_progress(round: u32, update: super::ProgressUpdate) -> super::WorkProgress {
    let turn_id = causa::kernel::TurnId::new("work-1");
    super::WorkProgress {
        work: super::WorkRef {
            conversation_id: "conv-1".into(),
            turn_id: turn_id.clone(),
        },
        invocation_id: causa::kernel::InvocationId {
            turn_id,
            round_id: causa::kernel::RoundId(round),
        },
        update,
    }
}

#[test]
fn stream_emitter_inserts_paragraph_break_between_rounds_and_reports_retry() {
    use super::{OutputFormat, ProgressUpdate, StreamEmitter, ToolPhase, ToolProgress};
    use causa::kernel::ToolResultStatus;

    let mut emitter = StreamEmitter::new(OutputFormat::Stream, "conv-1");
    let mut out = Vec::new();
    let mut err = Vec::new();

    // Round 0: emits text, completes, then tool runs.
    emitter.on_progress(
        &work_progress(0, ProgressUpdate::ModelStarted),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(
            0,
            ProgressUpdate::Text {
                delta: "Checking".into(),
                truncated: false,
            },
        ),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(0, ProgressUpdate::ModelOutputReady),
        &mut out,
        &mut err,
    );

    let call_id = super::new_block_id();
    let tool_running = ToolProgress {
        invocation_id: causa::kernel::InvocationId {
            turn_id: causa::kernel::TurnId::new("work-1"),
            round_id: causa::kernel::RoundId(0),
        },
        call_block_id: call_id,
        tool_name: "read\x1b[31m_file".into(),
        arguments_summary: "{}".into(),
        phase: ToolPhase::Running,
        status: None,
        operation_not_started: false,
        permission_decision: None,
    };
    emitter.on_progress(
        &work_progress(0, ProgressUpdate::Tool(tool_running.clone())),
        &mut out,
        &mut err,
    );
    // Duplicate phase update should be deduplicated.
    emitter.on_progress(
        &work_progress(0, ProgressUpdate::Tool(tool_running)),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(
            0,
            ProgressUpdate::Tool(ToolProgress {
                invocation_id: causa::kernel::InvocationId {
                    turn_id: causa::kernel::TurnId::new("work-1"),
                    round_id: causa::kernel::RoundId(0),
                },
                call_block_id: call_id,
                tool_name: "read\x1b[31m_file".into(),
                arguments_summary: "{}".into(),
                phase: ToolPhase::Committed,
                status: Some(ToolResultStatus::Failed),
                operation_not_started: false,
                permission_decision: None,
            }),
        ),
        &mut out,
        &mut err,
    );

    // Round 1: emits partial text then retries before ModelOutputReady!
    emitter.on_progress(
        &work_progress(1, ProgressUpdate::ModelStarted),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(
            1,
            ProgressUpdate::Text {
                delta: "Partial".into(),
                truncated: false,
            },
        ),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(1, ProgressUpdate::ModelStarted),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(
            1,
            ProgressUpdate::Text {
                delta: "Final".into(),
                truncated: false,
            },
        ),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(1, ProgressUpdate::ModelOutputReady),
        &mut out,
        &mut err,
    );

    let stdout = String::from_utf8(out).unwrap();
    let stderr = String::from_utf8(err).unwrap();
    assert_eq!(stdout, "Checking\n\nPartial\n\nFinal");
    assert!(emitter.emitted_any_text);
    assert!(!emitter.last_char_was_newline);
    assert!(!stderr.contains('\x1b'));
    assert_eq!(
        stderr
            .matches("TARS: tool read\\x1b[31m_file: running")
            .count(),
        1
    );
    assert!(stderr.contains("TARS: tool read\\x1b[31m_file: committed (failed)"));
    assert!(stderr.contains("TARS: model stream retrying; resetting current round preview"));
}

#[test]
fn stream_json_emitter_writes_valid_ndjson_lines() {
    use super::{OutputFormat, ProgressUpdate, StreamEmitter, ToolPhase, ToolProgress};
    use causa::kernel::ToolResultStatus;
    use tars_app::compact::{CompactionProgress, HistoryTrigger};
    use tars_app::events::{AgentInteraction, OperationStatus, SessionEvent};

    let mut emitter = StreamEmitter::new(OutputFormat::StreamJson, "conv-1");
    let mut out = Vec::new();
    let mut err = Vec::new();

    emitter.on_progress(
        &work_progress(0, ProgressUpdate::ModelStarted),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(
            0,
            ProgressUpdate::Text {
                delta: "hi".into(),
                truncated: false,
            },
        ),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(
            0,
            ProgressUpdate::Reasoning {
                delta: "think".into(),
                truncated: false,
            },
        ),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(
            0,
            ProgressUpdate::ToolCallDelta {
                call_index: 0,
                name_delta: Some("read_file".into()),
                arguments_delta: Some("{\"path\":\".\"}".into()),
                truncated: false,
            },
        ),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(
            0,
            ProgressUpdate::Tool(ToolProgress {
                invocation_id: causa::kernel::InvocationId {
                    turn_id: causa::kernel::TurnId::new("work-1"),
                    round_id: causa::kernel::RoundId(0),
                },
                call_block_id: super::new_block_id(),
                tool_name: "read_file".into(),
                arguments_summary: "{\"path\":\".\"}".into(),
                phase: ToolPhase::Committed,
                status: Some(ToolResultStatus::Succeeded),
                operation_not_started: false,
                permission_decision: None,
            }),
        ),
        &mut out,
        &mut err,
    );
    emitter.on_progress(
        &work_progress(
            0,
            ProgressUpdate::Compaction(CompactionProgress::Started {
                trigger: HistoryTrigger::Auto,
                estimate_before: 1200,
            }),
        ),
        &mut out,
        &mut err,
    );
    emitter.on_session_event(
        &SessionEvent::AgentRegistered {
            session_id: "conv-1".into(),
            agent_id: "agent-2".into(),
            name: "helper".into(),
            preset_name: None,
            interaction: AgentInteraction::Reusable,
        },
        &mut out,
        &mut err,
    );
    emitter.on_session_event(
        &SessionEvent::OperationStateChanged {
            session_id: "conv-1".into(),
            operation_id: "op-1".into(),
            target_agent_id: "agent-2".into(),
            parent_operation_id: None,
            status: OperationStatus::Running,
        },
        &mut out,
        &mut err,
    );

    let lines: Vec<serde_json::Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 7);
    assert_eq!(lines[0]["type"], "model_started");
    assert_eq!(lines[1]["type"], "text_delta");
    assert_eq!(lines[2]["type"], "reasoning_delta");
    assert_eq!(lines[3]["type"], "tool_call_delta");
    assert_eq!(lines[4]["type"], "tool_progress");
    assert_eq!(lines[4]["phase"], "committed");
    assert_eq!(lines[4]["status"], "succeeded");
    assert_eq!(lines[5]["type"], "compaction");
    assert_eq!(lines[5]["stage"], "started");
    assert_eq!(lines[6]["type"], "agent_event");
    assert_eq!(lines[6]["agent_name"], "helper");
}
