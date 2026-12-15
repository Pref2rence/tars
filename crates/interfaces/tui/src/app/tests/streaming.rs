//! UI-only injected progress tests; real provider integration has a separate suite.
use super::support::app;
use crate::{
    app::{jobs::Message, state::Entry},
    preview::MAX_PREVIEW_BYTES,
    render,
    transcript::{Rows, Transcript},
};
use causa::kernel::{InvocationId, RoundId, TurnId};
use crossterm::event::Event;
use ratatui::{Terminal, backend::TestBackend};
use std::sync::Arc;
use tars_execution::session::{ProgressUpdate, WorkProgress, WorkRef};
use tokio::sync::broadcast;

type Sender = broadcast::Sender<Arc<WorkProgress>>;
fn work(turn: &str) -> WorkRef {
    WorkRef {
        conversation_id: "ui-fixture".into(),
        turn_id: TurnId::new(turn),
    }
}
fn event(work: &WorkRef, round: u32, update: ProgressUpdate) -> Arc<WorkProgress> {
    Arc::new(WorkProgress {
        work: work.clone(),
        invocation_id: InvocationId {
            turn_id: work.turn_id.clone(),
            round_id: RoundId(round),
        },
        update,
    })
}
fn text(value: &str) -> ProgressUpdate {
    ProgressUpdate::Text {
        delta: value.into(),
        truncated: false,
    }
}
fn entry(turn: &str, width: u16, capacity: usize) -> (Entry, Sender) {
    let mut entry = Entry::new("ui-fixture".into(), "fixture-model".into());
    entry.work = Some(work(turn));
    entry.execution = "Running".into();
    entry.transcript = Arc::new(Transcript {
        text: "❯ You\ncommitted history\n\n".into(),
        ..Transcript::default()
    });
    entry.rows = Some(Rows::wrap(
        entry.transcript.clone(),
        width,
        &crate::theme::Theme::dark(),
    ));
    let (sender, receiver) = broadcast::channel(capacity);
    entry.bind_progress(receiver);
    (entry, sender)
}
fn screen(app: &crate::app::App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn provisional_unicode_is_visible_before_completion_without_mutating_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(80);
    let (entry, sender) = entry("a", app.view_width, 128);
    let history = entry.transcript.clone();
    app.entries.push(entry);
    sender
        .send(event(&work("a"), 0, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(
            &work("a"),
            0,
            text("你好 👩‍💻 e\u{301}\nstream\u{1b}\u{7}\r\ttext"),
        ))
        .unwrap();
    app.poll_progress();
    let rendered = screen(&app, 80, 24);
    assert!(rendered.contains("Streaming…"), "{rendered}");
    assert!(
        rendered.contains("你") && rendered.contains("👩‍💻"),
        "{rendered}"
    );
    assert!(
        !app.entries[0]
            .preview
            .text
            .chars()
            .any(|c| c.is_control() && c != '\n')
    );
    assert!(Arc::ptr_eq(&history, &app.entries[0].transcript));
    assert!(!history.text.contains("stream"));
    assert_eq!(app.entries[0].material_reads, 0);
    assert_eq!(app.jobs.len(), 0);
}

#[test]
fn stale_work_instance_and_completion_never_touch_current_preview() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (entry, sender) = entry("new-work", app.view_width, 128);
    app.entries.push(entry);
    let old_key = app.entries[0].key.clone();
    sender
        .send(event(&work("old-work"), 9, text("old")))
        .unwrap();
    sender
        .send(event(&work("new-work"), 0, text("current")))
        .unwrap();
    app.poll_progress();
    assert_eq!(app.entries[0].preview.text, "current");
    app.complete(Message::Finished(
        old_key.clone(),
        work("old-work"),
        Err("old failure".into()),
    ));
    assert_eq!(app.entries[0].preview.text, "current");
    app.entries[0].key.generation += 1;
    sender
        .send(event(&work("new-work"), 0, text("old instance")))
        .unwrap();
    app.poll_progress();
    assert!(!app.entries[0].preview.is_active());
    assert!(app.entries[0].progress.is_none());
    let (new_sender, receiver) = broadcast::channel(128);
    app.entries[0].bind_progress(receiver);
    new_sender
        .send(event(&work("new-work"), 1, text("new instance")))
        .unwrap();
    app.poll_progress();
    app.complete(Message::Finished(
        old_key,
        work("new-work"),
        Err("old observation".into()),
    ));
    assert_eq!(app.entries[0].preview.text, "new instance");
}

#[test]
fn lag_event_and_preview_limits_are_visible_and_utf8_safe() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(80);
    let (entry, sender) = entry("a", app.view_width, 128);
    app.entries.push(entry);
    for _ in 0..200 {
        sender.send(event(&work("a"), 0, text("🙂"))).unwrap();
    }
    app.poll_progress();
    assert_eq!(app.entries[0].preview.lost, 72);
    assert_eq!(app.entries[0].preview.text.len(), 127 * 4);
    app.poll_progress();
    assert_eq!(app.entries[0].preview.text.len(), 128 * 4);
    for _ in 0..20 {
        sender
            .send(event(
                &work("a"),
                0,
                ProgressUpdate::Text {
                    delta: "🙂".repeat(4096),
                    truncated: true,
                },
            ))
            .unwrap();
    }
    app.poll_progress();
    let preview = &app.entries[0].preview;
    assert!(preview.truncated);
    assert!(preview.text.len() <= MAX_PREVIEW_BYTES);
    assert!(preview.text.is_char_boundary(preview.text.len()));
    let rendered = screen(&app, 80, 24);
    assert!(rendered.contains("Streaming…"), "{rendered}");
    assert!(rendered.contains("Preview incomplete"), "{rendered}");
    assert!(
        rendered.contains("lost") && rendered.contains("truncated"),
        "{rendered}"
    );
}

#[test]
fn finished_or_closed_observation_clears_temporary_content_and_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (entry, sender) = entry("a", app.view_width, 128);
    app.entries.push(entry);
    sender
        .send(event(&work("a"), 0, text("must disappear")))
        .unwrap();
    app.poll_progress();
    app.complete(Message::Finished(
        app.entries[0].key.clone(),
        work("a"),
        Err("cancelled fixture".into()),
    ));
    assert!(app.entries[0].preview.text.is_empty());
    assert!(app.entries[0].progress.is_none());
    assert!(!screen(&app, 80, 24).contains("must disappear"));
    // Final materials are independent of the provisional event text.
    app.entries[0].transcript = Arc::new(Transcript {
        text: "●\nactual final response\n".into(),
        ..Transcript::default()
    });
    app.entries[0].rows = Some(Rows::wrap(
        app.entries[0].transcript.clone(),
        app.view_width,
        &crate::theme::Theme::dark(),
    ));
    assert!(screen(&app, 80, 24).contains("actual final response"));
    let (sender, receiver) = broadcast::channel(128);
    app.entries[0].bind_progress(receiver);
    sender
        .send(event(&work("a"), 1, text("later preview")))
        .unwrap();
    app.poll_progress();
    drop(sender);
    app.poll_progress();
    assert!(app.entries[0].preview.text.is_empty());
    assert!(app.entries[0].progress.is_none());
}

#[test]
fn incremental_markdown_preview_matches_committed_layout_across_split_unicode() {
    let mut preview = crate::preview::Preview::default();
    preview.start(
        InvocationId {
            turn_id: TurnId::new("unicode"),
            round_id: RoundId(0),
        },
        false,
    );
    let theme = crate::theme::Theme::dark();
    for delta in [
        "你",
        "好 ",
        "👩",
        "\u{200d}",
        "💻 ",
        "e",
        "\u{301}",
        "\n\n",
        "## ",
        "Head",
        "ing\n\n",
        "🙂xyz verified",
    ] {
        preview.append(delta, false);
        preview.layout_with_theme(12, &theme);
        let expected = crate::markdown::render_markdown(&preview.text, 12, &theme);
        for (index, expected_line) in expected.iter().enumerate() {
            let expected_text: String = expected_line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect();
            assert_eq!(preview.plain_line_text(index + 1), expected_text);
        }
        assert_eq!(preview.line_count(), expected.len() + 1);
    }
}

#[test]
fn reasoning_and_tool_drafts_are_panic_free_at_min_height_and_escape_controls() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(30);
    let (entry, sender) = entry("h1", app.view_width, 128);
    app.entries.push(entry);

    sender
        .send(event(&work("h1"), 0, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(
            &work("h1"),
            0,
            ProgressUpdate::Reasoning {
                delta: "think\x1b[31m\u{202e}你好🙂".into(),
                truncated: false,
            },
        ))
        .unwrap();
    sender
        .send(event(
            &work("h1"),
            0,
            ProgressUpdate::ToolCallDelta {
                call_index: 0,
                name_delta: Some("search\x1b".into()),
                arguments_delta: Some("{\"q\":\"中文\n🙂\"}".into()),
                truncated: false,
            },
        ))
        .unwrap();
    app.poll_progress();
    assert!(!app.entries[0].preview.reasoning.contains('\x1b'));
    assert!(!app.entries[0].preview.reasoning.contains('\u{202e}'));
    assert!(!app.entries[0].preview.tool_calls[0].name.contains('\x1b'));
    app.event(Event::Resize(30, 12));
    let rendered = screen(&app, 30, 12);
    assert!(
        rendered.contains("Thought") && rendered.contains("Preparing search"),
        "{rendered}"
    );
}

#[test]
fn ep01_ep02_ep03_ep04_multi_round_episode_merges_thinking_folds_reads_and_closes_without_jump() {
    use causa::kernel::{
        BlockContent, BlockMeta, ContentPart, Role, SealedPart, TextPayload, ToolCallPayload,
        ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use tars_execution::session::{ToolPhase, ToolProgress};

    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(100);
    let (entry, sender) = entry("ep1", app.view_width, 128);
    app.entries.push(entry);

    let call1 = causa::runtime::new_block_id();
    let call2 = causa::runtime::new_block_id();

    // Round 0: Reasoning -> Read a.rs (Committed live)
    sender
        .send(event(&work("ep1"), 0, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(
            &work("ep1"),
            0,
            ProgressUpdate::Reasoning {
                delta: "think line 1\nthink line 2\nthink line 3\nthink line 4".into(),
                truncated: false,
            },
        ))
        .unwrap();
    app.poll_progress();
    let len_after_r0_reasoning = app.entries[0].conversation_len();

    sender
        .send(event(
            &work("ep1"),
            0,
            ProgressUpdate::Tool(ToolProgress {
                invocation_id: InvocationId {
                    turn_id: work("ep1").turn_id,
                    round_id: RoundId(0),
                },
                call_block_id: call1,
                tool_name: "read_file".into(),
                arguments_summary: "{\"path\":\"src/a.rs\"}".into(),
                phase: ToolPhase::Committed,
                status: Some(ToolResultStatus::Succeeded),
                operation_not_started: false,
                permission_decision: None,
            }),
        ))
        .unwrap();
    app.poll_progress();
    let len_after_r0_tool = app.entries[0].conversation_len();
    assert!(
        len_after_r0_tool >= len_after_r0_reasoning,
        "transition from reasoning to tools must never shrink conversation height"
    );

    // Simulate Round 0 committed into entry.transcript while Round 1 runs live.
    let committed_r0 = causa::kernel::Context::from_blocks(vec![
        causa::kernel::ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![ContentPart::Text(TextPayload::new("inspect"))],
            },
            BlockMeta::from_source("user"),
        ),
        causa::kernel::ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![ContentPart::Sealed(SealedPart::new(
                    "anthropic_messages",
                    serde_json::json!({"type": "thinking", "thinking": "think line 1\nthink line 2\nthink line 3\nthink line 4"}),
                ))],
            },
            BlockMeta::from_source("assistant"),
        ),
        causa::kernel::ContextBlock::new(
            call1,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path": "src/a.rs"}),
            )),
            BlockMeta::default(),
        ),
        causa::kernel::ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call1,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({"content": "ok"})),
            )),
            BlockMeta::default(),
        ),
    ])
    .unwrap();
    app.entries[0].transcript = Arc::new(Transcript::from_materials(&committed_r0, &[]));
    app.entries[0].sync_pending_thinking_durations();
    app.entries[0].rows = Some(Rows::wrap_with_thinking(
        app.entries[0].transcript.clone(),
        app.view_width,
        &app.theme(),
        &app.entries[0].thinking,
    ));
    let committed_tools = app.entries[0].transcript.committed_tool_calls.clone();
    app.entries[0].tools.retain_calls_not_in(&committed_tools);

    // Round 1: more thinking + second Read b.rs -> folds together with committed Read a.rs,
    // keeping ONE Thought header at top and `  ◆ Explored 2 files` indented underneath.
    sender
        .send(event(&work("ep1"), 1, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(
            &work("ep1"),
            1,
            ProgressUpdate::Reasoning {
                delta: "more reasoning".into(),
                truncated: false,
            },
        ))
        .unwrap();
    sender
        .send(event(
            &work("ep1"),
            1,
            ProgressUpdate::Tool(ToolProgress {
                invocation_id: InvocationId {
                    turn_id: work("ep1").turn_id,
                    round_id: RoundId(1),
                },
                call_block_id: call2,
                tool_name: "read_file".into(),
                arguments_summary: "{\"path\":\"src/b.rs\"}".into(),
                phase: ToolPhase::Committed,
                status: Some(ToolResultStatus::Succeeded),
                operation_not_started: false,
                permission_decision: None,
            }),
        ))
        .unwrap();
    app.poll_progress();

    let mid_screen = screen(&app, 100, 24);
    assert_eq!(
        mid_screen.matches("◇ Thinking… (~23 tokens)").count(),
        1,
        "{mid_screen}"
    );
    assert!(mid_screen.contains("  ◆ Explored 2 files"), "{mid_screen}");
    assert!(!mid_screen.contains("src/a.rs"), "{mid_screen}");
    assert!(!mid_screen.contains("src/b.rs"), "{mid_screen}");
    let thought_pos = mid_screen.find("◇ Thinking… (~23 tokens)").unwrap();
    let tools_pos = mid_screen.find("◆ Explored 2 files").unwrap();
    assert!(thought_pos < tools_pos, "{mid_screen}");

    // Spoken reply closes the episode with `─ Worked for Xs ─` without shrinking rows above.
    let len_before_reply = app.entries[0].conversation_len();
    sender
        .send(event(&work("ep1"), 1, text("All done.")))
        .unwrap();
    app.poll_progress();
    assert!(app.entries[0].conversation_len() > len_before_reply);
    let reply_screen = screen(&app, 100, 24);
    assert!(
        reply_screen.contains("◇ Thinking for ") || reply_screen.contains("◇ Thought"),
        "{reply_screen}"
    );
    let worked_pos = reply_screen
        .find("─ Worked for ")
        .expect("worked divider must render when episode closes before reply");
    let answer_pos = reply_screen.find("All done.").unwrap();
    assert!(
        thought_pos < tools_pos && tools_pos < worked_pos && worked_pos < answer_pos,
        "{reply_screen}"
    );
}

#[test]
fn long_multibyte_chinese_stream_without_blank_lines_never_panics() {
    let mut preview = crate::preview::Preview::default();
    preview.start(
        InvocationId {
            turn_id: TurnId::new("cn"),
            round_id: RoundId(0),
        },
        false,
    );
    let theme = crate::theme::Theme::dark();
    // Stream multi-byte 3-byte Chinese characters past MAX_REFLOW_TAIL (4096 bytes) so
    // `target + 256` traverses inside '全' across successive byte offsets.
    let chunk = "全";
    for i in 0..2100 {
        preview.append(chunk, false);
        if i >= 1350 {
            preview.layout_with_theme(80, &theme);
        }
    }
    assert!(preview.text.len() > 5000);
    assert!(preview.line_count() > 1);
}
