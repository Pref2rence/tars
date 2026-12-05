//! UI-only injected progress tests; real provider integration has a separate suite.
use super::support::{app, ctrl, key};
use crate::{
    app::{jobs::Message, state::Entry},
    preview::MAX_PREVIEW_BYTES,
    render,
    transcript::{Rows, Transcript},
};
use causa::kernel::{InvocationId, RoundId, TurnId};
use crossterm::event::{Event, KeyCode};
use ratatui::{Terminal, backend::TestBackend};
use std::sync::Arc;
use tars_core::session::{ProgressUpdate, WorkProgress, WorkRef};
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
        &crate::render::theme::Theme::dark(),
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
fn multiple_rounds_reset_preview_and_ready_does_not_claim_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (entry, sender) = entry("a", app.view_width, 128);
    app.entries.push(entry);
    sender
        .send(event(&work("a"), 0, text("round zero")))
        .unwrap();
    sender
        .send(event(&work("a"), 0, ProgressUpdate::ModelOutputReady))
        .unwrap();
    app.poll_progress();
    assert!(app.entries[0].preview.ready);
    let rendered = screen(&app, 100, 24);
    assert!(rendered.contains("Finalizing…"), "{rendered}");
    assert_eq!(app.entries[0].execution, "Running");
    sender
        .send(event(&work("a"), 1, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(&work("a"), 1, text("round one")))
        .unwrap();
    sender
        .send(event(&work("a"), 0, text("stale prior round")))
        .unwrap();
    app.poll_progress();
    assert_eq!(app.entries[0].preview.text, "round one");
    assert_eq!(
        app.entries[0].preview.invocation.as_ref().unwrap().round_id,
        RoundId(1)
    );
    assert!(!app.entries[0].preview.ready);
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
fn one_tick_has_a_global_128_item_budget_and_rotates_between_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (first, first_sender) = entry("a", app.view_width, 256);
    let (second, second_sender) = entry("b", app.view_width, 256);
    app.entries.extend([first, second]);
    for _ in 0..200 {
        first_sender.send(event(&work("a"), 0, text("a"))).unwrap();
        second_sender.send(event(&work("b"), 0, text("b"))).unwrap();
    }
    for expected in [128, 256, 384, 400] {
        app.poll_progress();
        assert_eq!(
            app.entries
                .iter()
                .map(|e| e.preview.text.len())
                .sum::<usize>(),
            expected
        );
    }
    assert_eq!(app.entries[1].preview.text.len(), 200);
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
        &crate::render::theme::Theme::dark(),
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
fn resize_scroll_and_switch_keep_draft_progress_and_do_not_submit() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(80);
    let (entry, sender) = entry("a", app.view_width, 128);
    app.entries.push(entry);
    app.entries
        .push(Entry::new("second".into(), "second-model".into()));
    app.entries[0].editor.insert_str("unsubmitted draft");
    sender
        .send(event(
            &work("a"),
            0,
            text(&"中国🙂 long streamed line ".repeat(200)),
        ))
        .unwrap();
    app.poll_progress();
    app.event(Event::Resize(40, 18));
    app.poll_progress();
    let before = app.entries[0].preview.text.clone();
    let narrow_rows = app.entries[0].conversation_len();
    app.event(key(KeyCode::PageUp));
    assert!(app.entries[0].scroll.is_some());
    assert!(!screen(&app, 40, 18).is_empty());
    app.event(key(KeyCode::F(4)));
    sender
        .send(event(&work("a"), 0, text("while hidden")))
        .unwrap();
    app.poll_progress();
    app.event(key(KeyCode::F(4)));
    app.event(Event::Resize(120, 40));
    app.poll_progress();
    assert!(app.entries[0].conversation_len() < narrow_rows);
    assert_eq!(app.entries[0].preview.text, before + "while hidden");
    assert_eq!(app.entries[0].editor.lines(), &["unsubmitted draft"]);
    assert_eq!(app.jobs.len(), 0);
    assert_eq!(app.entries[0].work.as_ref(), Some(&work("a")));
    app.event(ctrl('c'));
    assert_eq!(app.entries[0].work.as_ref(), Some(&work("a")));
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
    let theme = crate::render::theme::Theme::dark();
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_submit_keeps_the_existing_progress_receiver_and_draft() {
    use super::support::{Server, create, until};
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let server = Server::new().await;
    create(&mut app, &server.endpoint).await;
    app.event(Event::Paste("first accepted work".into()));
    app.event(ctrl('s'));
    until(&mut app, |_| server.requests.lock().unwrap().len() == 1).await;
    let work = app.entries[0].work.clone().unwrap();
    let (sender, receiver) = broadcast::channel(128);
    app.entries[0].bind_progress(receiver);
    sender
        .send(event(&work, 0, text("existing observation")))
        .unwrap();
    app.poll_progress();
    app.event(Event::Paste("second retained input".into()));
    let _ = app.submit_text_at(0, "second retained input".into(), true);
    assert!(app.entries[0].notice.starts_with("Input retained"));
    sender
        .send(event(&work, 0, text(" still subscribed")))
        .unwrap();
    app.poll_progress();
    assert_eq!(
        app.entries[0].preview.text,
        "existing observation still subscribed"
    );
    assert_eq!(app.entries[0].editor.lines(), &["second retained input"]);
    assert_eq!(app.entries[0].work.as_ref(), Some(&work));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    server.release.add_permits(1);
    until(&mut app, |a| a.entries[0].execution == "Completed").await;
    assert!(app.entries[0].preview.text.is_empty());
    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

#[test]
fn long_combining_sequence_has_bounded_incremental_lookback() {
    let mut preview = crate::preview::Preview::default();
    preview.start(
        InvocationId {
            turn_id: TurnId::new("combining"),
            round_id: RoundId(0),
        },
        false,
    );
    preview.append("e", false);
    for _ in 0..100 {
        preview.append(&"\u{301}".repeat(128), false);
        let before = preview.reflow_bytes;
        preview.layout(80);
        assert!(preview.reflow_bytes - before <= 4096 + 256 + 2);
    }
    assert_eq!(preview.text.len(), 25_601);
}

#[tokio::test]
#[ignore = "explicit isolated local streaming resource measurement"]
async fn streaming_resource_probe() {
    use std::time::Instant;
    let bytes: usize = std::env::var("TARS_STREAMING_PROBE_BYTES")
        .unwrap()
        .parse()
        .unwrap();
    let dense = std::env::var("TARS_STREAMING_PROBE_DENSE").is_ok_and(|v| v == "1");
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(100);
    let (mut entry, sender) = entry("probe", app.view_width, 128);
    // A large committed history should not be cloned, reread or rewrapped for
    // any preview token. Its initial layout is outside the streaming sample.
    entry.transcript = Arc::new(Transcript {
        text: "recorded history\n".repeat(1_048_576 / 17),
        ..Transcript::default()
    });
    entry.rows = Some(Rows::wrap(
        entry.transcript.clone(),
        app.view_width,
        &crate::render::theme::Theme::dark(),
    ));
    let history = entry.transcript.clone();
    app.entries.push(entry);
    let mut terminal = Terminal::new(TestBackend::new(100, 32)).unwrap();
    let content = if dense {
        "x".repeat(bytes)
    } else {
        let seed = "中文🙂 e\u{301} 👩‍💻 stream sample.\n";
        let mut text = seed.repeat(bytes.div_ceil(seed.len()));
        let mut end = bytes.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text
    };
    let mut offset = 0;
    let fragment = if dense { 1 } else { 64 };
    let mut drain_ms = Vec::new();
    let mut draw_ms = Vec::new();
    let mut events = 0;
    while offset < content.len() {
        for _ in 0..128 {
            if offset == content.len() {
                break;
            }
            let mut end = (offset + fragment).min(content.len());
            while !content.is_char_boundary(end) {
                end += 1;
            }
            sender
                .send(event(&work("probe"), 0, text(&content[offset..end])))
                .unwrap();
            offset = end;
            events += 1;
        }
        let start = Instant::now();
        app.poll_progress();
        drain_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        let start = Instant::now();
        terminal.draw(|frame| render::draw(frame, &app)).unwrap();
        draw_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    assert_eq!(app.entries[0].preview.text, content);
    assert!(Arc::ptr_eq(&history, &app.entries[0].transcript));
    assert_eq!(app.entries[0].material_reads, 0);
    assert!(app.jobs.is_empty());
    drain_ms.sort_by(f64::total_cmp);
    draw_ms.sort_by(f64::total_cmp);
    let p95 = (drain_ms.len() * 95 / 100).min(drain_ms.len() - 1);
    let start = Instant::now();
    app.event(Event::Resize(70, 24));
    app.poll_progress();
    let resize_ms = start.elapsed().as_secs_f64() * 1000.0;
    println!(
        "STREAMING_UI_PROBE {}",
        serde_json::json!({
            "requested_bytes": bytes, "preview_bytes": content.len(), "dense_one_byte": dense,
            "events": events, "batches":drain_ms.len(), "history_bytes":history.text.len(),
            "drain_layout_p95_ms":drain_ms[p95], "draw_p95_ms":draw_ms[p95],
            "drain_layout_max_ms":drain_ms.last(), "draw_max_ms":draw_ms.last(),
            "resize_ms":resize_ms, "cumulative_reflow_bytes":app.entries[0].preview.reflow_bytes,
            "text_capacity":app.entries[0].preview.text.capacity(), "row_index_bytes":app.entries[0].preview.index_bytes(),
            "history_additional_reads":app.entries[0].material_reads, "history_pointer_preserved": true,
        })
    );
}

#[test]
fn minimum_height_keeps_temporary_label_and_latest_preview_text_visible() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(30);
    let (entry, sender) = entry("a", app.view_width, 128);
    app.entries.push(entry);
    sender
        .send(event(
            &work("a"),
            0,
            text("a long provisional answer ending 你好🙂"),
        ))
        .unwrap();
    app.poll_progress();
    let rendered = screen(&app, 30, 12);
    assert!(rendered.contains("Generating"), "{rendered}");
    assert!(
        rendered.contains("你") || rendered.contains("🙂"),
        "{rendered}"
    );
}

#[test]
fn one_row_viewport_warns_about_loss_and_truncation_and_scrolls_earlier_text() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(30);
    let (entry, sender) = entry("a", app.view_width, 128);
    app.entries.push(entry);
    sender
        .send(event(
            &work("a"),
            0,
            ProgressUpdate::Text {
                delta: "aaaaaaaaaaaaa earlier你好 latest🙂".into(),
                truncated: true,
            },
        ))
        .unwrap();
    app.poll_progress();
    app.entries[0].preview.lost = 1;
    app.entries[0].editor.insert_str("d1\nd2\nd3\nd4\nd5");
    app.event(Event::Resize(30, 12));
    assert_eq!(render::conversation_height(12, 30, &app), 1);
    let rendered = screen(&app, 30, 12);
    assert!(rendered.contains("Live lost/cut"), "{rendered}");
    assert!(rendered.contains("🙂"), "{rendered}");
    app.event(key(KeyCode::PageUp));
    let rendered = screen(&app, 30, 12);
    assert!(rendered.contains("Live lost/cut"), "{rendered}");
    assert!(
        rendered.contains("你") || rendered.contains("好"),
        "{rendered}"
    );
    assert!(!rendered.contains("🙂"), "{rendered}");
    app.event(key(KeyCode::PageDown));
    assert!(screen(&app, 30, 12).contains("🙂"));
}

#[test]
fn warning_headers_share_scroll_geometry_and_pages_never_skip_body_rows() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (entry, sender) = entry("a", app.view_width, 128);
    app.entries.push(entry);
    sender
        .send(event(
            &work("a"),
            0,
            ProgressUpdate::Text {
                delta: (0..50).map(|i| format!("row-{i:02}\n\n")).collect(),
                truncated: true,
            },
        ))
        .unwrap();
    app.poll_progress();
    app.entries[0].preview.lost = 2;
    app.viewport_height = 12;
    let history = app.entries[0].rows.as_ref().unwrap().len();
    let auto = app.entries[0].viewport(12);
    assert!(auto.sticky);
    assert_eq!(auto.reserved, 2);
    assert_eq!(auto.start, app.entries[0].conversation_len() - 10);
    app.event(key(KeyCode::PageUp));
    assert_eq!(app.entries[0].scroll, Some(auto.start - 9));
    // Start at a known preview body row and walk pages to the actual bottom.
    app.entries[0].scroll = Some(history + 2);
    let mut last_end = history + 2;
    loop {
        let view = app.entries[0].viewport(12);
        assert!(
            view.start <= last_end,
            "a body row was skipped between pages"
        );
        assert_eq!(view.page, 9);
        last_end = view.start + 12 - view.reserved;
        if app.entries[0].scroll.is_none() {
            break;
        }
        app.event(key(KeyCode::PageDown));
    }
    assert!(last_end >= app.entries[0].conversation_len());
}

#[test]
fn reasoning_streams_up_to_six_rows_and_collapses_when_body_or_ready_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(80);
    let (entry, sender) = entry("r1", app.view_width, 128);
    app.entries.push(entry);

    sender
        .send(event(&work("r1"), 0, ProgressUpdate::ModelStarted))
        .unwrap();
    let lines: String = (0..10).map(|i| format!("thought line {i}\n")).collect();
    sender
        .send(event(
            &work("r1"),
            0,
            ProgressUpdate::Reasoning {
                delta: lines,
                truncated: false,
            },
        ))
        .unwrap();
    app.poll_progress();

    let rendered = screen(&app, 80, 24);
    assert!(
        rendered.contains("◇") && rendered.contains("Thinking…"),
        "{rendered}"
    );
    // Default (`show_thinking == false`) stays folded on 1 row so body arrival causes zero height jump.
    assert!(!rendered.contains("thought line 9"), "{rendered}");
    let rows_before_body = app.entries[0].conversation_len();

    // Body arrival switches label to timed Thought/Thinking without collapsing any body rows.
    sender
        .send(event(&work("r1"), 0, text("final body")))
        .unwrap();
    app.poll_progress();
    let rendered = screen(&app, 80, 24);
    assert!(
        rendered.contains("◇") && rendered.contains("Thinking for ") && rendered.contains("token"),
        "{rendered}"
    );
    assert!(!rendered.contains("thought line 9"), "{rendered}");
    assert!(rendered.contains("final body"), "{rendered}");
    assert!(app.entries[0].conversation_len() >= rows_before_body);

    // Explicit `/thinking on` expands buffered reasoning lines cleanly.
    app.event(Event::Paste("/thinking on".into()));
    app.event(key(KeyCode::Enter));
    let expanded_rendered = screen(&app, 80, 24);
    assert!(
        expanded_rendered.contains("thought line 0"),
        "{expanded_rendered}"
    );
    assert!(
        expanded_rendered.contains("thought line 9"),
        "{expanded_rendered}"
    );
    app.event(Event::Paste("/thinking off".into()));
    app.event(key(KeyCode::Enter));

    // ModelOutputReady switches label to Thought for Xs, ~Y tokens.
    sender
        .send(event(&work("r1"), 0, ProgressUpdate::ModelOutputReady))
        .unwrap();
    app.poll_progress();
    let rendered = screen(&app, 80, 24);
    assert!(
        rendered.contains("◇") && rendered.contains("Thought for ") && rendered.contains("token"),
        "{rendered}"
    );
}

#[test]
fn tool_call_drafts_stream_in_activity_bar_without_scrolling_and_hide_after_ready() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(80);
    let (entry, sender) = entry("t1", app.view_width, 128);
    app.entries.push(entry);

    sender
        .send(event(&work("t1"), 0, ProgressUpdate::ModelStarted))
        .unwrap();
    app.poll_progress();
    let baseline_rows = app.entries[0].conversation_len();

    sender
        .send(event(
            &work("t1"),
            0,
            ProgressUpdate::ToolCallDelta {
                call_index: 0,
                name_delta: Some("read_file".into()),
                arguments_delta: None,
                truncated: false,
            },
        ))
        .unwrap();
    app.poll_progress();
    assert_eq!(app.entries[0].conversation_len(), baseline_rows);
    let rendered = screen(&app, 80, 24);
    assert!(rendered.contains("⠋ Preparing Read"), "{rendered}");

    sender
        .send(event(
            &work("t1"),
            0,
            ProgressUpdate::ToolCallDelta {
                call_index: 0,
                name_delta: None,
                arguments_delta: Some("{\"path\":\n\"src/lib.rs\"}".into()),
                truncated: false,
            },
        ))
        .unwrap();
    app.poll_progress();
    assert_eq!(app.entries[0].conversation_len(), baseline_rows);
    let rendered = screen(&app, 80, 24);
    assert!(
        rendered.contains("⠋ Preparing Read (src/lib.rs)"),
        "{rendered}"
    );

    sender
        .send(event(
            &work("t1"),
            0,
            ProgressUpdate::ToolCallDelta {
                call_index: 1,
                name_delta: Some("search_text".into()),
                arguments_delta: None,
                truncated: false,
            },
        ))
        .unwrap();
    app.poll_progress();
    assert_eq!(app.entries[0].conversation_len(), baseline_rows);
    let rendered = screen(&app, 80, 24);
    assert!(rendered.contains("⠋ Preparing 2 tools"), "{rendered}");

    // Ready hides Preparing indicator so formal ToolProgress takes over cleanly.
    sender
        .send(event(&work("t1"), 0, ProgressUpdate::ModelOutputReady))
        .unwrap();
    app.poll_progress();
    let rendered = screen(&app, 80, 24);
    assert!(!rendered.contains("Preparing "), "{rendered}");

    // Next round ModelStarted resets both reasoning and tool drafts cleanly.
    sender
        .send(event(&work("t1"), 1, ProgressUpdate::ModelStarted))
        .unwrap();
    app.poll_progress();
    assert!(app.entries[0].preview.reasoning.is_empty());
    assert!(app.entries[0].preview.tool_calls.is_empty());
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
    use tars_core::session::{ToolPhase, ToolProgress};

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
    let theme = crate::render::theme::Theme::dark();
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

#[test]
fn preview_lost_without_text_does_not_show_streaming_banner_or_blank_gap_before_child() {
    use causa::kernel::ToolResultStatus;
    use tars_core::session::{ToolPhase, ToolProgress};

    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(100);
    let (entry, sender) = entry("c1", app.view_width, 128);
    app.entries.push(entry);

    sender
        .send(event(&work("c1"), 0, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(
            &work("c1"),
            0,
            ProgressUpdate::Reasoning {
                delta: "checking recall mechanism".into(),
                truncated: false,
            },
        ))
        .unwrap();
    sender
        .send(event(
            &work("c1"),
            0,
            ProgressUpdate::Tool(ToolProgress {
                invocation_id: InvocationId {
                    turn_id: work("c1").turn_id,
                    round_id: RoundId(0),
                },
                call_block_id: causa::runtime::new_block_id(),
                tool_name: "read_file".into(),
                arguments_summary: "{\"path\":\"src/lib.rs\"}".into(),
                phase: ToolPhase::Committed,
                status: Some(ToolResultStatus::Succeeded),
                operation_not_started: false,
                permission_decision: None,
            }),
        ))
        .unwrap();
    app.poll_progress();

    app.entries[0].preview.lost = 41;
    app.entries[0]
        .child_progress
        .push(crate::app::state::ChildAgentLiveState {
            agent_id: "child-1".into(),
            name: "explore".into(),
            operation_id: "op-1".into(),
            status_label: "Thinking".into(),
            started_at: app.clock.now(),
        });

    let terminal_rows = |app: &crate::app::App| -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|frame| render::draw(frame, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(100)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect()
    };

    let rows = terminal_rows(&app);
    let joined = rows.join("\n");
    assert!(!joined.contains("Streaming…"), "{joined}");
    assert!(!joined.contains("Preview incomplete"), "{joined}");
    let explore_idx = rows
        .iter()
        .position(|line| line.contains("[explore]"))
        .expect("[explore] child progress row must render");
    assert!(
        explore_idx > 0 && rows[explore_idx - 1].contains("Read"),
        "expected [explore] immediately below episode tool row without blank line:\n{joined}"
    );

    // Even once body text begins (even with trailing blank lines), no blank line precedes [explore].
    sender
        .send(event(&work("c1"), 0, text("Analysis heading\n\n")))
        .unwrap();
    app.poll_progress();
    let rows = terminal_rows(&app);
    let joined = rows.join("\n");
    assert!(joined.contains("Streaming…"), "{joined}");
    assert!(joined.contains("Preview incomplete"), "{joined}");
    let explore_idx = rows
        .iter()
        .position(|line| line.contains("[explore]"))
        .expect("[explore] child progress row must render");
    assert!(
        explore_idx > 0 && rows[explore_idx - 1].contains("Analysis heading"),
        "expected [explore] immediately below preview body without blank line:\n{joined}"
    );
}

#[test]
fn live_intermediate_commentary_separates_episodes_without_waiting_for_turn_finish() {
    use causa::kernel::{InvocationId, RoundId, ToolResultStatus};
    use tars_core::session::{ToolPhase, ToolProgress};

    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(100);
    let (entry, sender) = entry("split", app.view_width, 128);
    app.entries.push(entry);

    let call1 = causa::runtime::new_block_id();
    let call2 = causa::runtime::new_block_id();
    let call3 = causa::runtime::new_block_id();
    let call4 = causa::runtime::new_block_id();

    // Episode 1 (Round 0): Reasoning -> 2 Reads committed.
    sender
        .send(event(&work("split"), 0, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(
            &work("split"),
            0,
            ProgressUpdate::Reasoning {
                delta: "phase 1 thought".into(),
                truncated: false,
            },
        ))
        .unwrap();
    for (id, path) in [(call1, "src/a.rs"), (call2, "src/b.rs")] {
        sender
            .send(event(
                &work("split"),
                0,
                ProgressUpdate::Tool(ToolProgress {
                    invocation_id: InvocationId {
                        turn_id: work("split").turn_id,
                        round_id: RoundId(0),
                    },
                    call_block_id: id,
                    tool_name: "read_file".into(),
                    arguments_summary: format!("{{\"path\":\"{path}\"}}"),
                    phase: ToolPhase::Committed,
                    status: Some(ToolResultStatus::Succeeded),
                    operation_not_started: false,
                    permission_decision: None,
                }),
            ))
            .unwrap();
    }
    app.poll_progress();

    // Round 1: emits intermediate commentary AND a new tool call in the same round ->
    // Episode 1 seals with `Worked for ...` + commentary, and Episode 2 starts below it.
    sender
        .send(event(&work("split"), 1, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(
            &work("split"),
            1,
            text("Stage 1 summary before running command."),
        ))
        .unwrap();
    sender
        .send(event(
            &work("split"),
            1,
            ProgressUpdate::ToolCallDelta {
                call_index: 0,
                name_delta: Some("run_command".into()),
                arguments_delta: Some("{\"command\":\"cargo test\"}".into()),
                truncated: false,
            },
        ))
        .unwrap();
    sender
        .send(event(
            &work("split"),
            1,
            ProgressUpdate::Tool(ToolProgress {
                invocation_id: InvocationId {
                    turn_id: work("split").turn_id,
                    round_id: RoundId(1),
                },
                call_block_id: call3,
                tool_name: "run_command".into(),
                arguments_summary: "{\"command\":\"cargo test\"}".into(),
                phase: ToolPhase::Returned,
                status: Some(ToolResultStatus::Succeeded),
                operation_not_started: false,
                permission_decision: None,
            }),
        ))
        .unwrap();
    app.poll_progress();

    // Round 2: adds Search to Episode 2, leaving Episode 1 separated above commentary.
    sender
        .send(event(&work("split"), 2, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(
            &work("split"),
            2,
            ProgressUpdate::Reasoning {
                delta: "phase 2 thought".into(),
                truncated: false,
            },
        ))
        .unwrap();
    sender
        .send(event(
            &work("split"),
            2,
            ProgressUpdate::Tool(ToolProgress {
                invocation_id: InvocationId {
                    turn_id: work("split").turn_id,
                    round_id: RoundId(2),
                },
                call_block_id: call4,
                tool_name: "search_text".into(),
                arguments_summary: "{\"query\":\"recall\"}".into(),
                phase: ToolPhase::Committed,
                status: Some(ToolResultStatus::Succeeded),
                operation_not_started: false,
                permission_decision: None,
            }),
        ))
        .unwrap();
    app.poll_progress();

    let mid = screen(&app, 100, 30);
    let ep1_pos = mid.find("◆ Explored 2 files").expect(&mid);
    let worked_pos = mid.find("─ Worked for ").expect(&mid);
    let commentary_pos = mid
        .find("Stage 1 summary before running command.")
        .expect(&mid);
    let ep2_think_pos = mid
        .find("phase 2 thought")
        .or_else(|| mid.find("◇ Thought"));
    let ep2_tools_pos = mid.find("◆ Searched 1 search, 1 command").expect(&mid);
    assert!(
        ep1_pos < worked_pos && worked_pos < commentary_pos && commentary_pos < ep2_tools_pos,
        "{mid}"
    );
    assert!(
        ep2_think_pos.is_some() && !mid.contains("Streaming…"),
        "archived intermediate commentary must not show Streaming… banner:\n{mid}"
    );

    // Same-invocation stream retry must discard partial aborted text instead of archiving it.
    sender
        .send(event(&work("split"), 3, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(&work("split"), 3, text("aborted attempt")))
        .unwrap();
    app.poll_progress();
    sender
        .send(event(&work("split"), 3, ProgressUpdate::ModelStarted))
        .unwrap();
    sender
        .send(event(&work("split"), 3, text("Final reply.")))
        .unwrap();
    app.poll_progress();
    let final_live = screen(&app, 100, 30);
    assert!(!final_live.contains("aborted attempt"), "{final_live}");
    assert!(final_live.contains("Stage 1 summary"), "{final_live}");
    assert!(final_live.contains("Final reply."), "{final_live}");
}

#[test]
fn running_bash_shows_only_in_activity_bar_then_folds_into_commands_without_row_churn() {
    use causa::kernel::{InvocationId, RoundId, ToolResultStatus};
    use tars_core::session::{ToolPhase, ToolProgress};

    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.view_width = render::transcript_width(100);
    let (mut entry, sender) = entry("bash", app.view_width, 128);
    let now = app.clock.now();
    entry.turn_in_flight = true;
    entry.turn_started_at = Some(now);
    app.entries.push(entry);

    let call1 = causa::runtime::new_block_id();
    let call2 = causa::runtime::new_block_id();
    let call3 = causa::runtime::new_block_id();

    for (id, tool_name, args) in [
        (call1, "read_file", "{\"path\":\"src/a.rs\"}"),
        (
            call2,
            "run_command",
            "{\"command\":\"echo existing command\"}",
        ),
    ] {
        sender
            .send(event(
                &work("bash"),
                0,
                ProgressUpdate::Tool(ToolProgress {
                    invocation_id: InvocationId {
                        turn_id: work("bash").turn_id,
                        round_id: RoundId(0),
                    },
                    call_block_id: id,
                    tool_name: tool_name.into(),
                    arguments_summary: args.into(),
                    phase: ToolPhase::Committed,
                    status: Some(ToolResultStatus::Succeeded),
                    operation_not_started: false,
                    permission_decision: None,
                }),
            ))
            .unwrap();
    }
    sender
        .send(event(
            &work("bash"),
            0,
            ProgressUpdate::Tool(ToolProgress {
                invocation_id: InvocationId {
                    turn_id: work("bash").turn_id,
                    round_id: RoundId(0),
                },
                call_block_id: call3,
                tool_name: "run_command".into(),
                arguments_summary: "{\"command\":\"sleep 60; echo waited\"}".into(),
                phase: ToolPhase::Running,
                status: None,
                operation_not_started: false,
                permission_decision: None,
            }),
        ))
        .unwrap();
    app.poll_progress();

    let rows_before_len = app.entries[0].conversation_len();
    let running_screen = screen(&app, 100, 24);
    assert!(
        running_screen.contains("◆ Explored 1 file, 1 command"),
        "{running_screen}"
    );
    // Activity bar owns the active command; Episode content area does not duplicate it.
    assert!(
        running_screen.contains("Running Bash (sleep 60; echo waited)"),
        "{running_screen}"
    );
    assert_eq!(
        running_screen.matches("sleep 60; echo waited").count(),
        1,
        "running Bash must appear only in the activity bar, never duplicated in content:\n{running_screen}"
    );

    // Completing the Bash call counts straight into `2 commands` with zero row height change.
    sender
        .send(event(
            &work("bash"),
            0,
            ProgressUpdate::Tool(ToolProgress {
                invocation_id: InvocationId {
                    turn_id: work("bash").turn_id,
                    round_id: RoundId(0),
                },
                call_block_id: call3,
                tool_name: "run_command".into(),
                arguments_summary: "{\"command\":\"sleep 60; echo waited\"}".into(),
                phase: ToolPhase::Returned,
                status: Some(ToolResultStatus::Succeeded),
                operation_not_started: false,
                permission_decision: None,
            }),
        ))
        .unwrap();
    app.poll_progress();
    assert_eq!(app.entries[0].conversation_len(), rows_before_len);
    let done_screen = screen(&app, 100, 24);
    assert!(
        done_screen.contains("◆ Explored 1 file, 2 commands"),
        "{done_screen}"
    );
    assert!(!done_screen.contains("Running Bash"), "{done_screen}");

    // Once committed materials retire all remaining live calls, stale loss banners also clear
    // while retaining the reconciled `corrected` provenance flag.
    app.entries[0].tools.lost = 12;
    app.entries[0].tools.corrected = true;
    let all_ids: std::collections::HashSet<_> = [call1, call2, call3].into_iter().collect();
    app.entries[0].tools.retain_calls_not_in(&all_ids);
    assert!(app.entries[0].tools.calls.is_empty());
    assert_eq!(app.entries[0].tools.lost, 0);
    assert!(app.entries[0].tools.corrected);
    assert!(!screen(&app, 100, 24).contains("Tool observations incomplete"));
}
