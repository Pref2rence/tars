use super::mcp_notices;
use tars_extensions::mcp::McpServerStatus;
use tars_extensions::mcp::McpSkippedTool;
use tars_extensions::mcp::McpTransport;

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
    use tars_context::compact::{CompactionProgress, HistoryTrigger};
    use tars_execution::events::{AgentInteraction, OperationStatus, SessionEvent};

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

    for line in &lines {
        assert!(line["ts_ms"].is_u64(), "expected ts_ms on {line}");
    }
    assert_eq!(lines[0]["attempt"], 1);
    assert_eq!(lines[4]["invocation_id"]["round_id"], 0);
    assert!(lines[4]["call_block_id"].is_string());

    // Simulate round completion with usage and a mid-stream retry on round 1.
    let mut out_extra = Vec::new();
    let mut err_extra = Vec::new();
    emitter.on_progress(
        &work_progress(
            0,
            ProgressUpdate::RoundCompleted(tars_execution::session::RoundTelemetry {
                stop_reason: "tool_use",
                raw_stop_reason: Some("tool_calls".into()),
                usage: Some(tars_execution::usage::CallUsage {
                    input_tokens: 120,
                    cache_read_tokens: Some(80),
                    cache_write_tokens: None,
                    output_tokens: 45,
                    reasoning_tokens: Some(15),
                }),
                citations: Vec::new(),
            }),
        ),
        &mut out_extra,
        &mut err_extra,
    );
    emitter.on_progress(
        &work_progress(1, ProgressUpdate::ModelStarted),
        &mut out_extra,
        &mut err_extra,
    );
    emitter.on_progress(
        &work_progress(1, ProgressUpdate::ModelStarted),
        &mut out_extra,
        &mut err_extra,
    );
    let extra_lines: Vec<serde_json::Value> = String::from_utf8(out_extra)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(extra_lines.len(), 4);
    assert_eq!(extra_lines[0]["type"], "round_usage");
    assert_eq!(extra_lines[0]["stop_reason"], "tool_use");
    assert_eq!(extra_lines[0]["raw_stop_reason"], "tool_calls");
    assert_eq!(extra_lines[0]["usage"]["prompt_tokens"], 200);
    assert_eq!(extra_lines[0]["usage"]["reasoning_tokens"], 15);
    assert_eq!(extra_lines[1]["type"], "model_started");
    assert_eq!(extra_lines[1]["attempt"], 1);
    assert_eq!(extra_lines[2]["type"], "model_retry");
    assert_eq!(extra_lines[2]["attempt"], 2);
    assert_eq!(extra_lines[3]["type"], "model_started");
    assert_eq!(extra_lines[3]["attempt"], 2);

    // ServerToolDelta + citations on RoundCompleted emit clean stream-json events.
    let mut out_server = Vec::new();
    let mut err_server = Vec::new();
    emitter.on_progress(
        &work_progress(
            2,
            ProgressUpdate::ServerToolDelta {
                call_index: 0,
                provider_call_id: Some("srv_1".into()),
                tool_name: "web_search".into(),
                status: "searching",
                detail: Some("rust 1.100.1".into()),
                truncated: false,
            },
        ),
        &mut out_server,
        &mut err_server,
    );
    let mut cite = causa::kernel::Citation::default();
    cite.kind = Some("url_citation".into());
    cite.url = Some("https://blog.rust-lang.org/".into());
    cite.title = Some("Rust Blog".into());
    emitter.on_progress(
        &work_progress(
            2,
            ProgressUpdate::RoundCompleted(tars_execution::session::RoundTelemetry {
                stop_reason: "end_turn",
                raw_stop_reason: None,
                usage: None,
                citations: vec![cite],
            }),
        ),
        &mut out_server,
        &mut err_server,
    );
    let server_lines: Vec<serde_json::Value> = String::from_utf8(out_server)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(server_lines.len(), 2);
    assert_eq!(server_lines[0]["type"], "server_tool_delta");
    assert_eq!(server_lines[0]["status"], "searching");
    assert_eq!(server_lines[0]["detail"], "rust 1.100.1");
    assert_eq!(server_lines[1]["type"], "round_usage");
    assert_eq!(
        server_lines[1]["citations"][0]["url"],
        "https://blog.rust-lang.org/"
    );
}
