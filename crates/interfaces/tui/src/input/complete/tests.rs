use super::*;

fn editor_with(text: &str) -> TextArea<'static> {
    let mut ed = crate::input::editor();
    ed.insert_str(text);
    ed
}

#[test]
fn complete_mode_auto_compact_and_rules_args() {
    let ctx = CompletionContext::default();

    let mut ed = editor_with("/mode wo");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/mode workspace-access"]);

    let mut ed = editor_with("/mode ");
    match complete_editor(&mut ed, &ctx) {
        CompleteResult::Notice(n) => {
            assert!(n.starts_with("Mode: ") && n.contains("full-access"), "{n}");
        }
        _ => panic!("expected Mode notice"),
    }

    let mut ed = editor_with("/auto_compact st");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/auto_compact status"]);

    let mut ed = editor_with("/auto_compact o");
    match complete_editor(&mut ed, &ctx) {
        CompleteResult::Notice(n) => assert!(n.contains("on") && n.contains("off"), "{n}"),
        _ => panic!("expected Auto-compact choices"),
    }

    let mut ed = editor_with("/rules r");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/rules remove"]);

    let mut ed = editor_with("/rules remove ");
    match complete_editor(&mut ed, &ctx) {
        CompleteResult::Notice(n) => assert!(n.contains("Usage: /rules remove"), "{n}"),
        _ => panic!("expected usage notice"),
    }
}

#[test]
fn complete_agents_and_resume_candidates() {
    let agents = vec![
        "main".to_owned(),
        "explore".to_owned(),
        "a1b2c3d4".to_owned(),
    ];
    let resume_ids = vec![
        "019abc12-1111-7000-8000-000000000001".to_owned(),
        "019abc12-2222-7000-8000-000000000002".to_owned(),
        "deadbeef-3333-7000-8000-000000000003".to_owned(),
    ];
    let ctx = CompletionContext {
        agent_candidates: &agents,
        resume_ids: &resume_ids,
        ..Default::default()
    };

    let mut ed = editor_with("/agents ex");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/agents explore"]);

    let mut ed = editor_with("/agents ma");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/agents main"]);

    let mut ed = editor_with("/agents a1");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/agents a1b2c3d4"]);

    // Unique 8-char prefix completes to short prefix.
    let mut ed = editor_with("/resume dead");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/resume deadbeef"]);

    // Colliding 8-char prefix completes via unique full IDs.
    let mut ed = editor_with("/resume 019abc12-2");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(
        ed.lines(),
        &["/resume 019abc12-2222-7000-8000-000000000002"]
    );

    // Extending past 8 chars of a unique prefix completes to full ID.
    let mut ed = editor_with("/resume deadbeef-3");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(
        ed.lines(),
        &["/resume deadbeef-3333-7000-8000-000000000003"]
    );
}

#[test]
fn complete_export_md_paths_without_image_extension_filter() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("docs")).unwrap();
    std::fs::write(dir.path().join("docs/notes.md"), "hi").unwrap();
    std::fs::write(dir.path().join("docs/report.txt"), "hi").unwrap();

    let ctx = CompletionContext {
        workspace_root: Some(dir.path()),
        ..Default::default()
    };

    let mut ed = editor_with("/export-md do");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/export-md docs/"]);

    let mut ed = editor_with("/export-md docs/no");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/export-md docs/notes.md"]);

    let mut ed = editor_with("/export-md docs/re");
    assert!(matches!(
        complete_editor(&mut ed, &ctx),
        CompleteResult::Modified { notice: None }
    ));
    assert_eq!(ed.lines(), &["/export-md docs/report.txt"]);

    let mut ed = editor_with("/export-md docs/");
    match complete_editor(&mut ed, &ctx) {
        CompleteResult::Notice(n) => {
            assert!(n.contains("notes.md") && n.contains("report.txt"), "{n}");
        }
        _ => panic!("expected Paths notice"),
    }
}
