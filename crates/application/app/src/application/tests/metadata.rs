//! SessionHost persistence invariants for title immutability and last-activity timestamps.

use crate::application::{ManagedSession, PreparedCreate, SessionHost, text_input};
use causa::kernel::Context;
use tars_kernel::definition::{CredentialRef, Provider, SessionDefinition};

fn test_definition() -> SessionDefinition {
    SessionDefinition {
        provider: Provider::OpenAiChat,
        model: "fixture-model".into(),
        endpoint: None,
        credential: CredentialRef::Environment("PATH".into()),
        work_timeout_secs: Some(120),
        retained_work_capacity: 8,
        max_model_rounds: Some(1),
        max_tool_calls: Some(1),
        max_output_tokens: None,
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: None,
        tools: Vec::new(),
        tool_limits: Default::default(),
        write_limits: None,
        permission_mode: None,
        command: None,
        mcp_servers: Vec::new(),
        context_window: None,
        auto_compact: true,
        compact_threshold: 70,
        prompt_cache: true,
        prelude: Default::default(),
        code_execution: None,
        tool_search: Default::default(),
    }
}

async fn append_user(session: &ManagedSession, text: &str) {
    let snapshot = session.read_materials().unwrap();
    let mut blocks = snapshot.context.blocks().to_vec();
    blocks.push(text_input(text));
    session.edit(snapshot.version, blocks).unwrap();
    session.wait_saved().await.unwrap();
}

#[tokio::test]
async fn title_is_set_by_the_first_commit_with_a_user_block_and_never_changes() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().to_path_buf()));
    let session = host
        .create(PreparedCreate::persistent(
            test_definition(),
            Context::new(),
        ))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    assert_eq!(session.title(), None);

    append_user(&session, "First request\nmore detail").await;
    assert_eq!(session.title(), Some("First request".into()));

    // Replacing every block keeps the stored title.
    let snapshot = session.read_materials().unwrap();
    session
        .edit(snapshot.version, vec![text_input("Something else")])
        .unwrap();
    session.wait_saved().await.unwrap();
    assert_eq!(session.title(), Some("First request".into()));

    let id = session.target().conversation_id().clone();
    drop(session);
    let summary = host.list().await.unwrap().into_iter().next().unwrap();
    assert_eq!(summary.record.unwrap().title, Some("First request".into()));
    assert_eq!(
        host.open(id).await.unwrap().title(),
        Some("First request".into())
    );
}

#[tokio::test]
async fn whitespace_only_initial_commit_leaves_title_permanently_none() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().to_path_buf()));
    let context = Context::from_blocks(vec![text_input("   \t  \n  \r\n   ")]).unwrap();
    let session = host
        .create(PreparedCreate::persistent(test_definition(), context))
        .await
        .unwrap();
    assert_eq!(session.title(), None);

    let id = session.target().conversation_id().clone();
    drop(session);

    let reopened = host.open(id).await.unwrap();
    assert_eq!(reopened.title(), None);

    append_user(&reopened, "A real request").await;
    assert_eq!(reopened.title(), None);
    let id = reopened.target().conversation_id().clone();
    drop(reopened);
    assert_eq!(host.open(id).await.unwrap().title(), None);
    let summary = host.list().await.unwrap().into_iter().next().unwrap();
    assert_eq!(summary.record.unwrap().title, None);
}

#[tokio::test]
async fn every_commit_advances_last_activity_time_and_reopen_preserves_it() {
    let dir = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(dir.path().to_path_buf()));
    let session = host
        .create(PreparedCreate::persistent(
            test_definition(),
            Context::new(),
        ))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    let created = session.created_at_ms().unwrap();
    let mut previous = session.updated_at_ms();
    assert!(previous >= created);

    for index in 0..3 {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        append_user(&session, &format!("message {index}")).await;
        let current = session.updated_at_ms();
        assert!(current > previous, "{current} must be after {previous}");
        previous = current;
    }

    let id = session.target().conversation_id().clone();
    drop(session);
    let reopened = host.open(id).await.unwrap();
    assert_eq!(reopened.updated_at_ms(), previous);

    let summary = host.list().await.unwrap().into_iter().next().unwrap();
    assert_eq!(summary.record.unwrap().updated_at_ms, previous);
}
