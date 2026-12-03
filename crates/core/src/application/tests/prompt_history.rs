use super::support::*;
use crate::application::PromptHistoryItem;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_host_prompt_history_noops_when_transient() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();

    let host = SessionHost::new(None);
    host.record_prompt_history(Some(ws.clone()), "hello world".into())
        .await
        .unwrap();
    assert!(
        host.list_prompt_history(Some(ws), false, 50)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_host_prompt_history_sqlite_roundtrip_and_workspace_filtering() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let ws_a = dir.path().join("ws-a");
    let ws_b = dir.path().join("ws-b");
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();

    let host = SessionHost::new(Some(store_dir.clone()));

    // Listing before DB exists returns empty without creating tars.db.
    assert!(
        host.list_prompt_history(Some(ws_a.clone()), false, 50)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!store_dir.join("tars.db").exists());

    // Whitespace-only input is ignored without creating tars.db.
    host.record_prompt_history(Some(ws_a.clone()), "   \n\t ".into())
        .await
        .unwrap();
    assert!(!store_dir.join("tars.db").exists());

    host.record_prompt_history(Some(ws_a.clone()), "fix tests".into())
        .await
        .unwrap();
    host.record_prompt_history(Some(ws_b.clone()), "review pr".into())
        .await
        .unwrap();
    host.record_prompt_history(Some(ws_a.clone()), "ship release".into())
        .await
        .unwrap();

    // Workspace-filtered listing returns only ws_a prompts newest-first.
    let a_only: Vec<PromptHistoryItem> = host
        .list_prompt_history(Some(ws_a.clone()), true, 10)
        .await
        .unwrap();
    assert_eq!(
        a_only
            .iter()
            .map(|i| (i.prompt_text.as_str(), i.matches_workspace))
            .collect::<Vec<_>>(),
        vec![("ship release", true), ("fix tests", true)]
    );

    // Cross-workspace listing returns all prompts newest-first with matches_workspace set.
    let all_from_a: Vec<PromptHistoryItem> = host
        .list_prompt_history(Some(ws_a), false, 10)
        .await
        .unwrap();
    assert_eq!(
        all_from_a
            .iter()
            .map(|i| (i.prompt_text.as_str(), i.matches_workspace))
            .collect::<Vec<_>>(),
        vec![
            ("ship release", true),
            ("review pr", false),
            ("fix tests", true),
        ]
    );

    // Respects limit and preserves session listing emptiness.
    let limited = host
        .list_prompt_history(Some(ws_b), false, 2)
        .await
        .unwrap();
    assert_eq!(
        limited
            .iter()
            .map(|i| (i.prompt_text.as_str(), i.matches_workspace))
            .collect::<Vec<_>>(),
        vec![("ship release", false), ("review pr", true)]
    );
    assert!(host.list().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_host_model_reasoning_preferences_noop_when_transient_and_roundtrip_in_sqlite() {
    let transient = SessionHost::new(None);
    transient
        .record_model_reasoning_effort("gpt-5.4".into(), "high".into())
        .await
        .unwrap();
    assert_eq!(
        transient
            .preferred_reasoning_effort("gpt-5.4".into())
            .await
            .unwrap(),
        None
    );

    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().to_path_buf()));
    assert_eq!(
        host.preferred_reasoning_effort("gpt-5.4".into())
            .await
            .unwrap(),
        None
    );
    host.record_model_reasoning_effort("gpt-5.4".into(), "xhigh".into())
        .await
        .unwrap();
    assert_eq!(
        host.preferred_reasoning_effort("gpt-5.4".into())
            .await
            .unwrap()
            .as_deref(),
        Some("xhigh")
    );
    host.record_model_reasoning_effort("gpt-5.4".into(), "low".into())
        .await
        .unwrap();
    assert_eq!(
        host.preferred_reasoning_effort("gpt-5.4".into())
            .await
            .unwrap()
            .as_deref(),
        Some("low")
    );
}
