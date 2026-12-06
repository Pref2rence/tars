use super::*;
use std::fs;

#[test]
fn prompt_history_ignores_whitespace_and_sanitizes_control_chars_and_clamps_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    // Whitespace-only (and control-chars-only) inputs are ignored without creating tars.db.
    for empty in ["", "   ", "\n\t  ", "\x00\x1b[31m   \r"] {
        let input = if empty == "\x00\x1b[31m   \r" {
            "\x00\x1b\x07  \r\n\t"
        } else {
            empty
        };
        store.record_prompt_history(Some(&ws), input).unwrap();
    }
    assert!(!store.db_path().exists());

    // Disallowed control chars are stripped while \n and \t are preserved.
    store
        .record_prompt_history(Some(&ws), "hello\x00\x1b\r\n\tworld\x7f!")
        .unwrap();
    let items = store.list_prompt_history(Some(&ws), true, 10).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].prompt_text, "hello\n\tworld!");
    assert!(items[0].matches_workspace);
    assert!(items[0].created_at_ms > 0);

    // Multi-byte UTF-8 input exceeding MAX_PROMPT_HISTORY_BYTES is clamped cleanly on char boundary.
    let long_prompt = "é".repeat(MAX_PROMPT_HISTORY_BYTES); // 2 bytes per char -> 32 KiB
    store
        .record_prompt_history(Some(&ws), &long_prompt)
        .unwrap();
    let items = store.list_prompt_history(Some(&ws), true, 10).unwrap();
    assert!(items[0].prompt_text.len() <= MAX_PROMPT_HISTORY_BYTES);
    assert_eq!(items[0].prompt_text.len(), MAX_PROMPT_HISTORY_BYTES);
    assert!(items[0].prompt_text.chars().all(|c| c == 'é'));

    // Odd byte offset boundary with 3-byte char ('中') must floor below MAX_PROMPT_HISTORY_BYTES.
    let prefix = "a";
    let repeated_cjk = "中".repeat(MAX_PROMPT_HISTORY_BYTES);
    let odd_boundary_prompt = format!("{prefix}{repeated_cjk}");
    store
        .record_prompt_history(Some(&ws), &odd_boundary_prompt)
        .unwrap();
    let items = store.list_prompt_history(Some(&ws), true, 10).unwrap();
    assert!(items[0].prompt_text.len() <= MAX_PROMPT_HISTORY_BYTES);
    assert_eq!(
        items[0].prompt_text.len(),
        1 + ((MAX_PROMPT_HISTORY_BYTES - 1) / 3) * 3
    );
}

#[test]
fn prompt_history_deduplicates_within_workspace_and_filters_across_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let ws_a = dir.path().join("ws-a");
    let ws_b = dir.path().join("ws-b");
    let missing_ws = dir.path().join("missing-ws");
    fs::create_dir_all(&ws_a).unwrap();
    fs::create_dir_all(&ws_b).unwrap();

    store.record_prompt_history(Some(&ws_a), "first").unwrap();
    store.record_prompt_history(Some(&ws_a), "second").unwrap();
    // Duplicate in same workspace promotes "first" to newest without keeping old row.
    store.record_prompt_history(Some(&ws_a), "first").unwrap();
    // Same text in a different workspace remains distinct.
    store.record_prompt_history(Some(&ws_b), "first").unwrap();
    // Global (no workspace) and missing workspace directory both work without crashing.
    store.record_prompt_history(None, "global prompt").unwrap();
    store
        .record_prompt_history(Some(&missing_ws), "missing dir prompt")
        .unwrap();

    let a_only = store.list_prompt_history(Some(&ws_a), true, 20).unwrap();
    assert_eq!(
        a_only
            .iter()
            .map(|i| (i.prompt_text.as_str(), i.matches_workspace))
            .collect::<Vec<_>>(),
        vec![("first", true), ("second", true)]
    );

    let all_from_a = store.list_prompt_history(Some(&ws_a), false, 20).unwrap();
    assert_eq!(
        all_from_a
            .iter()
            .map(|i| (i.prompt_text.as_str(), i.matches_workspace))
            .collect::<Vec<_>>(),
        vec![
            ("missing dir prompt", false),
            ("global prompt", false),
            ("first", false),
            ("first", true),
            ("second", true),
        ]
    );

    let missing_only = store
        .list_prompt_history(Some(&missing_ws), true, 20)
        .unwrap();
    assert_eq!(missing_only.len(), 1);
    assert_eq!(missing_only[0].prompt_text, "missing dir prompt");
    assert!(missing_only[0].matches_workspace);

    let global_only = store.list_prompt_history(None, true, 20).unwrap();
    assert_eq!(global_only.len(), 1);
    assert_eq!(global_only[0].prompt_text, "global prompt");
    assert!(global_only[0].matches_workspace);
}

#[test]
fn prompt_history_prunes_oldest_rows_beyond_cap() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    for i in 1..=5 {
        store
            .record_prompt_history_with_max(Some(&ws), &format!("prompt-{i}"), 3)
            .unwrap();
    }

    let items = store.list_prompt_history(Some(&ws), false, 10).unwrap();
    assert_eq!(
        items
            .iter()
            .map(|i| i.prompt_text.as_str())
            .collect::<Vec<_>>(),
        vec!["prompt-5", "prompt-4", "prompt-3"]
    );
}
