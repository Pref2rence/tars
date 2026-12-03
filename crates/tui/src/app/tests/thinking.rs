use super::support::app;
use crate::render;
use crate::transcript::{
    RowHit, Rows, ThinkingKind, ThinkingSegment, Transcript, TranscriptSegment,
};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use std::sync::Arc;

fn draw(app: &mut crate::app::App, terminal: &mut Terminal<TestBackend>) {
    terminal
        .draw(|frame| render::draw(frame, app))
        .expect("test backend draw");
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn header_position(app: &crate::app::App) -> (u16, u16) {
    let rect = app.transcript_hit_rect.get();
    let index = app
        .transcript_hits
        .borrow()
        .iter()
        .position(|hit| hit.is_some_and(|hit: RowHit| hit.header))
        .expect("thinking header row must be drawn");
    (
        rect.x.saturating_add(1),
        rect.y.saturating_add(index as u16),
    )
}

fn body_position(app: &crate::app::App) -> (u16, u16) {
    let rect = app.transcript_hit_rect.get();
    let index = app
        .transcript_hits
        .borrow()
        .iter()
        .position(|hit| hit.is_some_and(|hit: RowHit| !hit.header))
        .expect("expanded thinking body row must be drawn");
    (
        rect.x.saturating_add(1),
        rect.y.saturating_add(index as u16),
    )
}

#[test]
fn pt04_mouse_click_toggles_thinking_and_wheel_scrolls_inside_the_block() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let block_id = causa::runtime::new_block_id();
    let body = (0..30)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let transcript = Arc::new(Transcript {
        text: "you asked\n\nanswer".into(),
        segments: vec![
            TranscriptSegment::Thinking(ThinkingSegment {
                block_id,
                body,
                kind: ThinkingKind::Text,
            }),
            TranscriptSegment::MarkdownBody("answer".into()),
        ],
        ..Default::default()
    });
    let mut entry = crate::app::Entry::new("test".into(), "fixture-model".into());
    entry.transcript = transcript;
    entry.rows = Some(Rows::wrap_with_thinking(
        entry.transcript.clone(),
        96,
        &app.theme(),
        &entry.thinking,
    ));
    entry.execution = "Completed".into();
    app.entries.push(entry);
    app.selected = 0;
    app.view_width = 96;
    app.view_height = 30;
    app.viewport_height = render::conversation_height(30, 100, &app);

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    draw(&mut app, &mut terminal);

    let collapsed_rows = app.entries[0].rows.as_ref().unwrap().len();
    let (column, row) = header_position(&app);
    app.event(mouse(MouseEventKind::Down(MouseButton::Left), column, row));
    assert!(app.entries[0].thinking.is_open(block_id));
    let expanded_rows = app.entries[0].rows.as_ref().unwrap().len();
    assert_eq!(expanded_rows, collapsed_rows + 12);

    draw(&mut app, &mut terminal);
    let (column, row) = body_position(&app);
    app.event(mouse(MouseEventKind::ScrollDown, column, row));
    assert_eq!(app.entries[0].thinking.scroll(block_id), 3);
    assert_eq!(
        app.entries[0].scroll, None,
        "wheel over an expanded thought must not scroll the conversation"
    );

    draw(&mut app, &mut terminal);
    let (column, row) = header_position(&app);
    app.event(mouse(MouseEventKind::Down(MouseButton::Left), column, row));
    assert!(!app.entries[0].thinking.is_open(block_id));
    assert_eq!(app.entries[0].rows.as_ref().unwrap().len(), collapsed_rows);
}
