//! Tests for background shell capture, registry capacity eviction, and inspection tools.

use super::*;
use causa::kernel::{
    BlockId, CallControl, CancellationToken, InvocationId, RoundId, Tool, ToolBatch,
    ToolCallContext, ToolCallPayload, ToolResultStatus, TurnId,
};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tars_execution::session::{ToolReporter, WorkRef};

fn test_reporter(calls: &[ToolCallContext]) -> ToolReporter {
    let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
    let reporter = ToolReporter::new(
        WorkRef {
            conversation_id: "bg-shell-tests".into(),
            turn_id: turn_id.clone(),
        },
        tokio::sync::broadcast::channel(32).0,
    );
    reporter.batch_ready(
        &InvocationId {
            turn_id,
            round_id: RoundId(0),
        },
        &ToolBatch::new(calls.to_vec()).unwrap(),
    );
    reporter
}

#[test]
fn live_output_capture_switches_to_ring_buffer_and_slices_utf8_incrementally() {
    let mut capture = LiveOutputCapture::new_foreground(64 * 1024);
    capture.push(b"hello ");
    capture.push("世界🚀".as_bytes());
    capture.switch_to_background(128);

    let first = capture.read_incremental(8);
    assert_eq!(first.output, "hello ");
    assert_eq!(first.offset, 0);
    assert!(first.has_more);

    let second = capture.read_incremental(64);
    assert_eq!(second.output, "世界🚀");
    assert!(!second.has_more);

    let tail = capture.read_tail(4, 64);
    assert_eq!(tail.output, "🚀");

    // Overflow the 1024-byte minimum ring buffer and verify truncation flag + base offset alignment.
    capture.push(&vec![b'x'; 1200]);
    assert!(capture.is_truncated());
    let after_overflow = capture.read_incremental(2048);
    assert!(after_overflow.truncated);
    assert_eq!(after_overflow.output.len(), 1024);
}

#[test]
fn registry_enforces_capacity_and_evicts_oldest_terminal_entry() {
    let registry = BackgroundShellRegistry::new();
    let mut tokens = Vec::new();
    for i in 0..MAX_BACKGROUND_SHELLS {
        let capture = Arc::new(Mutex::new(LiveOutputCapture::new_background(4096)));
        let (id, tok) = registry
            .reserve_slot(
                format!("cmd {i}"),
                PathBuf::from("."),
                true,
                false,
                100 + i as u64,
                capture,
                "main".into(),
                false,
            )
            .unwrap();
        tokens.push((id, tok));
    }

    // 9th active shell is rejected when all 8 are Running.
    let capture = Arc::new(Mutex::new(LiveOutputCapture::new_background(4096)));
    let err = registry
        .reserve_slot(
            "overflow".into(),
            PathBuf::from("."),
            true,
            false,
            200,
            capture,
            "main".into(),
            false,
        )
        .unwrap_err();
    assert!(err.contains("maximum number"), "{err}");

    // Mark first entry terminal, then 9th succeeds and evicts the oldest terminal entry.
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(registry.finalize_immediate(&tokens[0].0, BackgroundShellStatus::Exited, Some(0)));
    let capture = Arc::new(Mutex::new(LiveOutputCapture::new_background(4096)));
    let (ninth_id, _) = registry
        .reserve_slot(
            "ninth".into(),
            PathBuf::from("."),
            true,
            false,
            201,
            capture,
            "main".into(),
            false,
        )
        .unwrap();
    let list = registry.list();
    assert_eq!(list.len(), MAX_BACKGROUND_SHELLS);
    assert!(!list.iter().any(|info| info.id == tokens[0].0));
    assert!(list.iter().any(|info| info.id == ninth_id));
}

#[tokio::test]
async fn read_and_stop_tools_validate_arguments_and_unknown_ids() {
    let registry = Arc::new(BackgroundShellRegistry::new());
    let c1 = ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new("read_command_output", json!({ "tail_bytes": 10 })),
    );
    let c2 = ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new("read_command_output", json!({ "command_id": "missing" })),
    );
    let c3 = ToolCallContext::new(
        BlockId::new(uuid::Uuid::now_v7()),
        ToolCallPayload::new("stop_command", json!({ "command_id": "missing" })),
    );
    let reporter = test_reporter(&[c1.clone(), c2.clone(), c3.clone()]);
    let read_tool = ReadCommandOutputTool::new(registry.clone(), 64 * 1024, reporter.clone());
    let stop_tool = StopCommandTool::new(registry, reporter);

    let control = CallControl::new(CancellationToken::new(), None);
    let r1 = read_tool.execute(&c1, &control, None).await;
    assert_eq!(r1.status, ToolResultStatus::Rejected);
    let r2 = read_tool.execute(&c2, &control, None).await;
    assert_eq!(r2.status, ToolResultStatus::Rejected);
    let r3 = stop_tool.execute(&c3, &control, None).await;
    assert_eq!(r3.status, ToolResultStatus::Rejected);
}
