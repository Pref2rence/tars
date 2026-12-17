//! Compaction commands, the status bar estimate and the summary panel.

use super::support::*;
use crate::{app::Panel, render};
use crossterm::event::{Event, KeyCode};
use ratatui::{Terminal, backend::TestBackend};
use tars_app::application::SaveStatus;

fn screen(app: &crate::app::App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 50)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn command(app: &mut crate::app::App, text: &str) {
    app.event(key(KeyCode::F(1)));
    for character in text.chars() {
        app.event(key(KeyCode::Char(character)));
    }
    app.event(key(KeyCode::Enter));
}

fn info_lines(app: &crate::app::App) -> Vec<String> {
    match &app.panel {
        Some(Panel::Info { lines, .. }) => lines.clone(),
        other => panic!(
            "expected an information panel, present: {}",
            other.is_some()
        ),
    }
}

fn settings(app: &crate::app::App) -> tars_app::application::CompactionSettings {
    app.entries[0]
        .session
        .as_ref()
        .unwrap()
        .compaction_settings()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_command_reports_changes_and_rejects_invalid_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.host = tars_app::application::SessionHost::new(Some(dir.path().join("store")));
    let server = Server::new().await;
    create(&mut app, &server.endpoint).await;
    command(&mut app, "context auto off");
    assert!(!settings(&app).auto_compact);
    command(&mut app, "context auto on");
    let initial = settings(&app);
    assert!(initial.auto_compact);
    assert_eq!(initial.compact_threshold, 70);
    assert_eq!(initial.context_window, None);

    command(&mut app, "auto_compact off");
    assert!(!settings(&app).auto_compact);
    assert!(app.notice.contains("off"), "{}", app.notice);
    // An unknown window is named together with how to set it.
    assert!(app.notice.contains("context_window"), "{}", app.notice);
    let view = screen(&app);
    assert!(view.contains("auto off"), "{view}");

    command(&mut app, "auto_compact 50");
    let current = settings(&app);
    assert!(current.auto_compact);
    assert_eq!(current.compact_threshold, 50);
    assert!(app.notice.contains("50%"), "{}", app.notice);

    command(&mut app, "auto_compact 5");
    let unchanged = settings(&app);
    assert!(unchanged.auto_compact);
    assert_eq!(unchanged.compact_threshold, 50);
    assert!(app.notice.contains("10 and 95"), "{}", app.notice);

    command(&mut app, "auto_compact");
    let lines = info_lines(&app);
    let joined = lines.join("\n");
    assert!(joined.contains("Switch: on"), "{joined}");
    assert!(joined.contains("Threshold: 50%"), "{joined}");
    assert!(joined.contains("Context window: unknown"), "{joined}");
    assert!(joined.contains("`context_window`"), "{joined}");
    app.event(key(KeyCode::Esc));
    assert!(app.panel.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_job_keeps_the_replaced_conversation_and_summary_panel() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.host = tars_app::application::SessionHost::new(Some(dir.path().join("store")));
    app.viewport_height = 60;
    let server = Server::new().await;
    create(&mut app, &server.endpoint).await;
    app.event(Event::Paste("recorded before compaction ".repeat(200)));
    app.event(ctrl('s'));
    until(&mut app, |_| server.requests.lock().unwrap().len() == 1).await;
    server.release.add_permits(1);
    until(&mut app, |app| {
        app.entries[0].execution == "Completed" && app.entries[0].transcript.text.contains("你好")
    })
    .await;
    until(&mut app, |app| {
        matches!(
            app.entries[0].session.as_ref().unwrap().status().save,
            SaveStatus::Saved { .. }
        )
    })
    .await;

    let session = app.entries[0].session.as_ref().unwrap().clone();
    let usage_before = session.context_usage().unwrap().estimate_tokens;
    assert!(usage_before > 1_000, "{usage_before}");
    assert_eq!(app.entries[0].record_reads, 0);

    command(&mut app, "compact");
    assert_eq!(app.entries[0].busy, Some("compacting"));
    until(&mut app, |_| server.requests.lock().unwrap().len() == 2).await;
    // The history view settles in steps; wait until it has reached the start.
    until(&mut app, |app| {
        app.entries[0].busy.is_none()
            && app.entries[0].rows.is_some()
            && app.entries[0].history_rows.is_some()
            && !app.entries[0].history.loading()
            && !app.entries[0].history.has_earlier()
            && !app.entries[0].wrapping
    })
    .await;

    let session = app.entries[0].session.as_ref().unwrap().clone();
    assert_eq!(session.history().len(), 1);
    // The replaced conversation was already on screen, so its file is not read.
    assert_eq!(app.entries[0].record_reads, 0);
    let transcript = &app.entries[0].transcript;
    assert!(
        transcript
            .summary
            .as_deref()
            .is_some_and(|summary| summary.contains("fixture summary: continue the task")),
        "summary text should be captured for /summary"
    );
    assert!(transcript.text.contains("Context summary · collapsed"));
    assert!(
        !transcript
            .text
            .contains("fixture summary: continue the task")
    );
    let usage_after = session.context_usage().unwrap().estimate_tokens;
    assert!(usage_after < usage_before, "{usage_after} < {usage_before}");

    // The head of the conversation keeps the replaced user request and the
    // divider that uses the record's estimates.
    app.entries[0].scroll = Some(0);
    let view = screen(&app);
    assert!(view.contains("recorded before compaction"), "{view}");
    assert!(view.contains("start of conversation"), "{view}");
    let history_rows = app.entries[0].history_rows.as_ref().unwrap();
    assert!(
        history_rows
            .transcript
            .text
            .contains("── Compacted (manual"),
        "the divider uses the record's estimates"
    );
    // Following the bottom shows the folded summary instead of its body.
    app.entries[0].scroll = None;
    let view = screen(&app);
    assert!(view.contains("Context summary · collapsed"), "{view}");

    command(&mut app, "summary");
    let joined = info_lines(&app).join("\n");
    assert!(
        joined.contains("fixture summary: continue the task"),
        "{joined}"
    );
    assert!(
        joined.contains("The conversation before this point was compacted"),
        "{joined}"
    );
    app.event(key(KeyCode::Esc));
    assert!(app.panel.is_none());

    // Reopening reads the record once and shows the same history the live
    // view adopted from the rows on screen.
    let live = app.entries[0]
        .history_rows
        .as_ref()
        .unwrap()
        .transcript
        .text
        .clone();
    assert!(live.starts_with("start of conversation"), "{live}");
    let id = app.entries[0].id().to_owned();
    app.event(ctrl('w'));
    until(&mut app, |app| app.entries[0].session.is_none()).await;
    let mut reopened = crate::app::tests::support::app(dir.path());
    open_in_view(&mut reopened, &id).await;
    reopened.viewport_height = 60;
    until(&mut reopened, |app| {
        app.entries[0].record_reads == 1
            && !app.entries[0].history.loading()
            && !app.entries[0].wrapping
            && app.entries[0]
                .history_rows
                .as_ref()
                .is_some_and(|rows| rows.transcript.text.starts_with("start of conversation"))
    })
    .await;
    let again = &reopened.entries[0]
        .history_rows
        .as_ref()
        .unwrap()
        .transcript
        .text;
    assert_eq!(again, &live);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_compaction_inside_a_work_keeps_the_old_conversation_visible() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.host = tars_app::application::SessionHost::new(Some(dir.path().join("store")));
    let server = Server::new().await;
    // A 2,000-token trigger line, above twice the `recall` declaration every
    // persistent session carries. The earlier conversation (about 1,000
    // tokens) and the request (about 850) cross it together; the request is
    // protected, so the earlier conversation is what gets summarized.
    let mut definition = history_definition(Some(4_000));
    definition.endpoint = Some(server.endpoint.clone());
    definition.auto_compact = true;
    definition.compact_threshold = 50;
    create_in_view(
        &mut app,
        definition,
        text_context(&"existing conversation before the work ".repeat(80)),
    )
    .await;

    app.event(Event::Paste(
        "this request is long enough to trigger compaction ".repeat(50),
    ));
    app.event(ctrl('s'));
    // The summary call is a non-streaming request and answers immediately; the
    // streaming main request follows it. Waiting for the exact intermediate
    // count would race with the second request, so wait until both were read.
    until(&mut app, |_| server.requests.lock().unwrap().len() >= 2).await;
    server.release.add_permits(1);
    until(&mut app, |app| app.entries[0].execution == "Completed").await;

    // The material reload after the work commits the new record; the rows
    // that were already on screen are adopted instead of being read again.
    until(&mut app, |app| {
        app.entries[0].session.as_ref().unwrap().history().len() == 1
            && app.entries[0].rows.is_some()
            && app.entries[0].history_rows.is_some()
            && !app.entries[0].wrapping
    })
    .await;
    assert_eq!(app.entries[0].record_reads, 0);
    let history_rows = app.entries[0].history_rows.as_ref().unwrap();
    assert!(
        history_rows
            .transcript
            .text
            .contains("existing conversation before the work"),
        "old content must stay visible after an automatic compaction"
    );
    assert!(
        history_rows.transcript.text.contains("── Compacted (auto"),
        "the separator uses the progress estimate"
    );
    assert!(
        app.entries[0]
            .transcript
            .summary
            .as_deref()
            .is_some_and(|summary| summary.contains("fixture summary")),
        "the new current Context is the folded summary"
    );
    // The status bar reports the estimate against the frozen 4k window.
    let usage = app.entries[0]
        .session
        .as_ref()
        .unwrap()
        .context_usage()
        .unwrap();
    assert!(usage.estimate_tokens < 2_000, "{usage:?}");
    let view = screen(&app);
    assert!(view.contains("ctx "), "{view}");
    assert!(view.contains("/ 4k"), "{view}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_command_opens_breakdown_panel_handles_unknown_window_and_busy_notice() {
    assert!(
        crate::app::COMMANDS
            .iter()
            .any(|(name, _)| *name == "context")
    );

    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.host = tars_app::application::SessionHost::new(Some(dir.path().join("store")));

    // 1. Unknown context_window -> /context reports unknown window & inactive auto-compaction
    let server = Server::new().await;
    create(&mut app, &server.endpoint).await;
    command(&mut app, "context");
    let unknown_joined = info_lines(&app).join("\n");
    assert!(
        unknown_joined.contains("Context window: unknown (auto-compaction inactive)"),
        "{unknown_joined}"
    );
    assert!(
        unknown_joined.contains("System prelude"),
        "{unknown_joined}"
    );
    assert!(unknown_joined.contains("Conversation"), "{unknown_joined}");
    app.event(key(KeyCode::Esc));

    // 2. While a turn is running -> /context sets friendly non-error notice without panic
    app.event(Event::Paste("hold turn".into()));
    app.event(ctrl('s'));
    until(&mut app, |_| !server.requests.lock().unwrap().is_empty()).await;
    command(&mut app, "context");
    assert!(app.panel.is_none());
    assert_eq!(
        app.notice,
        "Context breakdown is unavailable while a turn is running."
    );
    server.release.add_permits(1);
    until(&mut app, |a| a.entries[a.selected].execution == "Completed").await;

    // 3. Known window -> /context renders bar chart (█/░) and category breakdown,
    //    and footer uses WARN/ERR thresholds cleanly.
    let dir_known = tempfile::tempdir().unwrap();
    let mut app_known = super::support::app(dir_known.path());
    let mut def = history_definition(Some(100_000));
    def.endpoint = Some(server.endpoint.clone());
    create_in_view(
        &mut app_known,
        def,
        text_context(&"context breakdown payload ".repeat(10)),
    )
    .await;
    command(&mut app_known, "context");
    let known_joined = info_lines(&app_known).join("\n");
    assert!(known_joined.contains("Window: ["), "{known_joined}");
    assert!(
        known_joined.contains('█') || known_joined.contains('░'),
        "{known_joined}"
    );
    for cat in [
        "System prelude",
        "Instructions",
        "Skills & agents",
        "Environment",
        "Briefs",
        "Conversation",
        "Tools",
        "Media",
    ] {
        assert!(known_joined.contains(cat), "missing {cat}: {known_joined}");
    }
    app_known.event(key(KeyCode::Esc));

    // Verify rendered footer cell color for >= 80% (WARN) and >= 95% (ERR)
    let dir_warn = tempfile::tempdir().unwrap();
    let mut app_warn = super::support::app(dir_warn.path());
    let mut warn_def = history_definition(Some(1_000));
    warn_def.endpoint = Some(server.endpoint.clone());
    create_in_view(
        &mut app_warn,
        warn_def,
        text_context(&"x".repeat(2_400)), // ~800+ tokens on 1_000 window -> >= 80%
    )
    .await;
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal
        .draw(|frame| render::draw(frame, &app_warn))
        .unwrap();
    let warn_cells: Vec<_> = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|c| c.fg == crate::theme::Theme::dark().warn)
        .collect();
    assert!(
        !warn_cells.is_empty(),
        "expected WARN-colored ctx cells in footer"
    );

    let dir_err = tempfile::tempdir().unwrap();
    let mut app_err = super::support::app(dir_err.path());
    let mut err_def = history_definition(Some(1_000));
    err_def.endpoint = Some(server.endpoint.clone());
    create_in_view(
        &mut app_err,
        err_def,
        text_context(&"x".repeat(3_000)), // ~1000+ tokens on 1_000 window -> >= 95%
    )
    .await;
    terminal
        .draw(|frame| render::draw(frame, &app_err))
        .unwrap();
    let err_cells: Vec<_> = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|c| c.fg == crate::theme::Theme::dark().err)
        .collect();
    assert!(
        !err_cells.is_empty(),
        "expected ERR-colored ctx cells in footer"
    );

    app.event(ctrl('q'));
    until(&mut app, |a| a.done).await;
    app_known.event(ctrl('q'));
    until(&mut app_known, |a| a.done).await;
    app_warn.event(ctrl('q'));
    until(&mut app_warn, |a| a.done).await;
    app_err.event(ctrl('q'));
    until(&mut app_err, |a| a.done).await;
}
