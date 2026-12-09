use super::support::{app, create_with_definition, fixture_definition, key, until};
#[cfg(unix)]
use crate::app::RewindStep;
use crate::app::{COMMANDS, InfoKind, Panel, matching_commands};
#[cfg(unix)]
use crate::render;
use crossterm::event::{Event, KeyCode};
#[cfg(unix)]
use crossterm::event::{KeyEvent, KeyEventKind, KeyModifiers};
#[cfg(unix)]
use ratatui::{Terminal, backend::TestBackend};
use std::path::PathBuf;
#[cfg(unix)]
use tars_app::application::SaveStatus;
use tars_app::{application::ClosePolicy, definition::WorkspaceTool, permission::PermissionMode};

#[path = "../../../../../application/app/tests/common/workspace_http.rs"]
#[allow(dead_code, clippy::duplicate_mod)]
mod wire;

#[cfg(unix)]
fn screen(app: &crate::app::App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn command(app: &mut crate::app::App, raw: &str) {
    app.event(Event::Paste(format!("/{raw}")));
    app.event(key(KeyCode::Enter));
}

fn write_def(
    endpoint: &str,
    workspace: Option<PathBuf>,
) -> tars_app::definition::SessionDefinition {
    let mut def = fixture_definition("openai-chat", endpoint);
    def.tools = if workspace.is_some() {
        vec![
            WorkspaceTool::ReadFile,
            WorkspaceTool::WriteFile,
            WorkspaceTool::EditFile,
        ]
    } else {
        Vec::new()
    };
    def.workspace_root = workspace;
    def.permission_mode = Some(PermissionMode::FullAccess);
    def
}

#[cfg(unix)]
async fn submit_and_wait_saved(app: &mut crate::app::App, text: &str) {
    app.event(Event::Paste(text.to_owned()));
    app.event(key(KeyCode::Enter));
    until(app, |app| {
        let entry = &app.entries[0];
        entry.execution == "Completed"
            && entry.rows.is_some()
            && entry
                .session
                .as_ref()
                .is_some_and(|s| matches!(s.status().save, SaveStatus::Saved { .. }))
    })
    .await;
}

#[test]
fn commands_registry_includes_diff_and_rewind() {
    assert!(COMMANDS.iter().any(|(name, _)| *name == "diff"));
    assert!(COMMANDS.iter().any(|(name, _)| *name == "rewind"));
    assert_eq!(COMMANDS[matching_commands("diff")[0]].0, "diff");
    assert_eq!(COMMANDS[matching_commands("rew")[0]].0, "rewind");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_command_guards_open_root_session_and_renders_empty_and_checkpoint_diffs() {
    let dir = tempfile::tempdir().unwrap();
    let mut app_state = app(dir.path());

    // No open session -> clear notice.
    command(&mut app_state, "diff");
    assert!(app_state.panel.is_none());
    assert!(app_state.notice.contains("Open a session first"));

    // Session without workspace_root -> empty diff panel with friendly notice.
    create_with_definition(&mut app_state, write_def("http://127.0.0.1:1/unused", None)).await;
    command(&mut app_state, "diff");
    until(&mut app_state, |a| {
        matches!(a.panel, Some(Panel::Info { .. }))
    })
    .await;
    let Panel::Info {
        title, kind, lines, ..
    } = app_state.panel.as_ref().unwrap()
    else {
        panic!("expected Info panel");
    };
    assert_eq!(title, "Workspace diff · no changes");
    assert_eq!(*kind, InfoKind::Markdown);
    let joined = lines.join("\n");
    assert!(joined.contains("No workspace or checkpoint changes in this session"));
    assert!(joined.contains("No workspace_root"));
    app_state.event(key(KeyCode::Esc));
    assert!(app_state.panel.is_none());

    // Viewing child agent -> refuses with clear notice.
    app_state.entries[0].viewed_agent_id = Some("child-1".into());
    command(&mut app_state, "diff");
    assert!(app_state.panel.is_none());
    assert!(app_state.entries[0].notice.contains("Viewing child agent"));
    app_state.entries[0].viewed_agent_id = None;

    let session = app_state.entries[0].session.as_ref().unwrap().clone();
    app_state
        .host
        .close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_command_uses_safe_fence_and_renders_checkpoint_and_git_diffs() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    let special_content = "line 1\n```\nfenced\n```\n\x1b[31mred\n";
    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({
                    "path": "notes.md",
                    "content": special_content
                }),
            ),
            wire::Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let mut app_state = app(dir.path());
    create_with_definition(
        &mut app_state,
        write_def(&fixture.endpoint, Some(ws.clone())),
    )
    .await;
    submit_and_wait_saved(&mut app_state, "write notes").await;

    command(&mut app_state, "diff");
    until(&mut app_state, |a| {
        matches!(a.panel, Some(Panel::Info { .. }))
    })
    .await;
    let Panel::Info {
        title, kind, lines, ..
    } = app_state.panel.as_ref().unwrap()
    else {
        panic!("expected Info panel");
    };
    assert_eq!(title, "Workspace diff · session checkpoints");
    assert_eq!(*kind, InfoKind::Markdown);
    let body = lines.join("\n");
    assert!(body.contains("notes.md (added,"), "{body}");
    // Content has triple backticks, so safe_backtick_fence must escalate to 4+ backticks.
    assert!(body.contains("````diff"), "{body}");
    // Escape sequence must be escaped before Markdown rendering.
    assert!(!body.contains('\x1b'), "{body}");
    assert!(body.contains("\\x1b[31mred"), "{body}");

    // Render across themes without panic.
    let rendered = screen(&app_state);
    assert!(rendered.contains("Workspace diff"), "{rendered}");
    app_state.event(key(KeyCode::Esc));

    // Now initialize a Git repository inside ws and confirm `/diff` reports `git` source.
    let init = std::process::Command::new("git")
        .arg("init")
        .current_dir(&ws)
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    command(&mut app_state, "diff");
    until(&mut app_state, |a| {
        matches!(a.panel, Some(Panel::Info { .. }))
    })
    .await;
    let Panel::Info { title, lines, .. } = app_state.panel.as_ref().unwrap() else {
        panic!("expected Info panel");
    };
    assert_eq!(title, "Workspace diff · git");
    assert!(lines.join("\n").contains("notes.md"));

    let session = app_state.entries[0].session.as_ref().unwrap().clone();
    app_state
        .host
        .close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rewind_both_conversation_only_and_files_only_update_transcript_disk_and_notice() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    std::fs::write(ws.join("a.txt"), "initial\n").unwrap();

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Read("a.txt"),
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "a.txt", "content": "turn1\n"}),
            ),
            wire::Reply::Answer,
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "a.txt", "content": "turn2\n"}),
            ),
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "created.txt", "content": "new\n"}),
            ),
            wire::Reply::Answer,
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "b.txt", "content": "hello\n"}),
            ),
            wire::Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let mut app_state = app(dir.path());
    create_with_definition(
        &mut app_state,
        write_def(&fixture.endpoint, Some(ws.clone())),
    )
    .await;
    submit_and_wait_saved(&mut app_state, "first turn prompt").await;
    submit_and_wait_saved(&mut app_state, "second turn prompt").await;
    assert!(
        app_state.entries[0]
            .transcript
            .text
            .contains("second turn prompt")
    );

    // Seed a UI turn error to confirm rewind clears it.
    let theme = app_state.theme();
    app_state.entries[0].set_turn_error(Some("stale failure".into()), 80, &theme);
    assert!(app_state.entries[0].last_turn_error.is_some());

    // 1. FilesOnly rewind to turn #2 (restores a.txt to turn1 and removes created.txt; keeps Context).
    command(&mut app_state, "rewind");
    assert!(matches!(
        &app_state.panel,
        Some(Panel::Rewind(p)) if matches!(p.step, RewindStep::SelectPoint) && p.points.len() == 2 && p.points[0].turn_seq == 2
    ));
    let s = screen(&app_state);
    assert!(s.contains("turn #2"), "{s}");
    assert!(s.contains("second turn prompt"), "{s}");

    // Enter -> SelectMode, Down Down -> Files only, Enter -> execute.
    app_state.event(key(KeyCode::Enter));
    assert!(matches!(
        &app_state.panel,
        Some(Panel::Rewind(p)) if matches!(p.step, RewindStep::SelectMode { selected_mode: 0 })
    ));
    app_state.event(key(KeyCode::Down));
    app_state.event(key(KeyCode::Down));
    app_state.event(key(KeyCode::Enter));
    until(&mut app_state, |a| {
        a.panel.is_none() && a.entries[0].busy.is_none() && a.entries[0].rows.is_some()
    })
    .await;

    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "turn1\n"
    );
    assert!(!ws.join("created.txt").exists());
    assert!(
        app_state.entries[0]
            .transcript
            .text
            .contains("second turn prompt")
    );
    assert!(app_state.entries[0].notice.contains("files only"));
    assert!(app_state.entries[0].notice.contains("restored 1 file(s)"));
    assert!(app_state.entries[0].notice.contains("removed 1 file(s)"));

    // 2. ConversationOnly rewind to turn #2 (rolls back Context and clears last_turn_error, leaves files untouched).
    command(&mut app_state, "rewind");
    assert!(matches!(
        &app_state.panel,
        Some(Panel::Rewind(p)) if p.points.len() == 2 && p.points[0].turn_seq == 2
    ));
    app_state.event(key(KeyCode::Enter));
    app_state.event(key(KeyCode::Char('j')));
    app_state.event(key(KeyCode::Enter));
    until(&mut app_state, |a| {
        a.panel.is_none() && a.entries[0].busy.is_none() && a.entries[0].rows.is_some()
    })
    .await;

    assert!(app_state.entries[0].last_turn_error.is_none());
    assert!(app_state.entries[0].last_turn_error_lines.is_empty());
    assert!(
        !app_state.entries[0]
            .transcript
            .text
            .contains("second turn prompt")
    );
    assert!(
        app_state.entries[0]
            .transcript
            .text
            .contains("first turn prompt")
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "turn1\n"
    );
    assert!(app_state.entries[0].notice.contains("conversation only"));

    // 3. Run another turn creating b.txt, then Both rewind removes b.txt AND rolls back conversation.
    submit_and_wait_saved(&mut app_state, "third turn prompt").await;
    assert!(ws.join("b.txt").exists());
    assert!(
        app_state.entries[0]
            .transcript
            .text
            .contains("third turn prompt")
    );

    command(&mut app_state, "rewind");
    app_state.event(key(KeyCode::Enter));
    app_state.event(key(KeyCode::Enter));
    until(&mut app_state, |a| {
        a.panel.is_none() && a.entries[0].busy.is_none() && a.entries[0].rows.is_some()
    })
    .await;

    assert!(!ws.join("b.txt").exists());
    assert!(
        !app_state.entries[0]
            .transcript
            .text
            .contains("third turn prompt")
    );
    assert!(app_state.entries[0].notice.contains("conversation + files"));
    assert!(app_state.entries[0].notice.contains("removed 1 file(s)"));

    let session = app_state.entries[0].session.as_ref().unwrap().clone();
    app_state
        .host
        .close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rewind_conflict_transitions_to_confirm_force_and_handles_repeat_cancel_and_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    std::fs::write(ws.join("a.txt"), "v0\n").unwrap();

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Read("a.txt"),
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "a.txt", "content": "v1\n"}),
            ),
            wire::Reply::Answer,
        ],
        None,
    );
    fixture.release();

    let mut app_state = app(dir.path());
    create_with_definition(
        &mut app_state,
        write_def(&fixture.endpoint, Some(ws.clone())),
    )
    .await;
    submit_and_wait_saved(&mut app_state, "edit a.txt").await;

    // External manual edit creates conflict.
    std::fs::write(ws.join("a.txt"), "manual user edit\n").unwrap();

    command(&mut app_state, "rewind");
    app_state.event(key(KeyCode::Enter));
    app_state.event(key(KeyCode::Enter));
    until(&mut app_state, |a| {
        matches!(
            &a.panel,
            Some(Panel::Rewind(p))
                if !p.busy
                    && matches!(
                        &p.step,
                        RewindStep::ConfirmForce { conflict_paths, .. } if conflict_paths == &vec!["a.txt".to_owned()]
                    )
        )
    })
    .await;

    let rendered = screen(&app_state);
    assert!(rendered.contains("a.txt"), "{rendered}");
    assert!(
        rendered.contains("Force overwrite manually modified files?"),
        "{rendered}"
    );

    // Repeat event must be ignored by KeyEventKind::Press guard.
    let mut repeat_y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
    repeat_y.kind = KeyEventKind::Repeat;
    app_state.event(Event::Key(repeat_y));
    assert!(matches!(
        &app_state.panel,
        Some(Panel::Rewind(p)) if matches!(p.step, RewindStep::ConfirmForce { .. })
    ));

    // Cancel leaves manual edit untouched.
    app_state.event(key(KeyCode::Char('n')));
    assert!(app_state.panel.is_none());
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "manual user edit\n"
    );

    // Confirm force overwrites and rewinds conversation.
    command(&mut app_state, "rewind");
    app_state.event(key(KeyCode::Enter));
    app_state.event(key(KeyCode::Enter));
    until(&mut app_state, |a| {
        matches!(
            &a.panel,
            Some(Panel::Rewind(p)) if !p.busy && matches!(p.step, RewindStep::ConfirmForce { .. })
        )
    })
    .await;
    app_state.event(key(KeyCode::Char('y')));
    until(&mut app_state, |a| {
        a.panel.is_none() && a.entries[0].busy.is_none() && a.entries[0].rows.is_some()
    })
    .await;

    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "v0\n");
    assert!(!app_state.entries[0].transcript.text.contains("edit a.txt"));

    let session = app_state.entries[0].session.as_ref().unwrap().clone();
    app_state
        .host
        .close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rewind_compaction_boundary_blocks_both_and_allows_files_only() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    std::fs::write(ws.join("a.txt"), "before\n").unwrap();

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            wire::Reply::Read("a.txt"),
            wire::Reply::Call(
                "write_file".into(),
                serde_json::json!({"path": "a.txt", "content": "after t1\n"}),
            ),
            wire::Reply::Answer,
            wire::Reply::Summary("Compact summary brief."),
        ],
        None,
    );
    fixture.release();

    let mut app_state = app(dir.path());
    create_with_definition(
        &mut app_state,
        write_def(&fixture.endpoint, Some(ws.clone())),
    )
    .await;
    submit_and_wait_saved(&mut app_state, "modify a.txt before compact").await;

    command(&mut app_state, "compact");
    until(&mut app_state, |a| {
        a.entries[0].busy.is_none()
            && a.entries[0].rows.is_some()
            && a.entries[0].transcript.summary.is_some()
    })
    .await;

    command(&mut app_state, "rewind");
    let s = screen(&app_state);
    assert!(s.contains("[files-only: crossed compaction]"), "{s}");

    // Advance to SelectMode: defaults to index 2 (FilesOnly).
    app_state.event(key(KeyCode::Enter));
    assert!(matches!(
        &app_state.panel,
        Some(Panel::Rewind(p)) if matches!(p.step, RewindStep::SelectMode { selected_mode: 2 })
    ));

    // Trying Both (index 0) stays blocked and does not touch disk.
    app_state.event(key(KeyCode::Char('k')));
    app_state.event(key(KeyCode::Char('k')));
    app_state.event(key(KeyCode::Enter));
    assert!(matches!(
        &app_state.panel,
        Some(Panel::Rewind(p)) if !p.busy && p.error.is_some() && matches!(p.step, RewindStep::SelectMode { selected_mode: 0 })
    ));
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "after t1\n"
    );

    // Selecting FilesOnly (index 2) succeeds cleanly.
    app_state.event(key(KeyCode::Char('j')));
    app_state.event(key(KeyCode::Char('j')));
    app_state.event(key(KeyCode::Enter));
    until(&mut app_state, |a| {
        a.panel.is_none() && a.entries[0].busy.is_none() && a.entries[0].rows.is_some()
    })
    .await;

    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "before\n"
    );
    assert!(app_state.entries[0].notice.contains("files only"));

    let session = app_state.entries[0].session.as_ref().unwrap().clone();
    app_state
        .host
        .close(&session.target(), ClosePolicy::Save)
        .await
        .unwrap();
}
