use super::*;
use causa::kernel::{
    CallControl, CancellationToken, ToolCallContext, ToolCallPayload, ToolResultStatus,
};
use causa::runtime::new_block_id;
use serde_json::json;
use std::sync::Arc;
use tars_kernel::policy::ToolPermissionClass;
use tars_kernel::tool::ManagedTool;

struct NoopCollaborationBackend;

#[async_trait::async_trait]
impl CollaborationBackend for NoopCollaborationBackend {
    fn resolve_caller_spawn_context(
        &self,
        _caller_agent_id: &str,
        _preset_name: &str,
    ) -> Result<CallerSpawnContext, CollaborationError> {
        Err(CollaborationError::Rejected("noop".into()))
    }

    async fn spawn_agent(
        &self,
        _req: SpawnAgentRequest,
        _cancel: CancellationToken,
    ) -> Result<OperationReceipt, CollaborationError> {
        Err(CollaborationError::Rejected("noop".into()))
    }

    async fn message_agent(
        &self,
        _req: MessageAgentRequest,
        _cancel: CancellationToken,
    ) -> Result<OperationReceipt, CollaborationError> {
        Err(CollaborationError::Rejected("noop".into()))
    }

    async fn read_agent(
        &self,
        _operation_id: &str,
        _offset_bytes: usize,
        _limit_bytes: usize,
    ) -> Result<ReadAgentResult, CollaborationError> {
        Err(CollaborationError::Rejected("noop".into()))
    }

    async fn cancel_agent(
        &self,
        _operation_id: &str,
    ) -> Result<OperationOutcome, CollaborationError> {
        Err(CollaborationError::Rejected("noop".into()))
    }
}

#[test]
fn only_four_collaboration_tools_exist_and_schemas_forbid_unknown_fields() {
    let defs = collaboration_tool_definitions();
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            SPAWN_AGENT_TOOL_NAME,
            MESSAGE_AGENT_TOOL_NAME,
            READ_AGENT_TOOL_NAME,
            CANCEL_AGENT_TOOL_NAME,
        ]
    );
    assert!(!names.contains(&"wait_agent"));
    assert!(!names.contains(&"agent_catalog"));
    assert!(!names.contains(&"agent_list"));

    for def in &defs {
        assert_eq!(
            def.parameters["additionalProperties"],
            json!(false),
            "{} must forbid unknown fields",
            def.name
        );
    }
    assert_eq!(
        defs[0].parameters["properties"]["model"]["additionalProperties"],
        json!(false)
    );
}

#[test]
fn collaboration_tools_are_marked_read_only_managed_and_reject_spoofed_fields() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let tools = collaboration_tools(CollaborationContext::for_entry(
            Arc::new(NoopCollaborationBackend),
            "entry-id".into(),
        ));
        assert_eq!(tools.len(), 4);

        for tool in &tools {
            let meta = tool.metadata();
            let managed = meta
                .get::<Arc<dyn ManagedTool>>()
                .expect("managed tool metadata");
            assert_eq!(
                managed.classify(&json!({})).class,
                ToolPermissionClass::KnownReadOnly
            );
        }

        let control = CallControl::new(CancellationToken::new(), None);
        let dummy_ctx = |name: &str, args: serde_json::Value| {
            ToolCallContext::new(new_block_id(), ToolCallPayload::new(name, args))
        };

        let bad_spawn = tools[0]
            .execute(
                &dummy_ctx(
                    SPAWN_AGENT_TOOL_NAME,
                    json!({
                        "agent": "explore",
                        "prompt": "hi",
                        "caller_agent_id": "spoof",
                    }),
                ),
                &control,
                None,
            )
            .await;
        assert_eq!(bad_spawn.status, ToolResultStatus::Rejected);

        let bad_spawn_bg = tools[0]
            .execute(
                &dummy_ctx(
                    SPAWN_AGENT_TOOL_NAME,
                    json!({
                        "agent": "explore",
                        "prompt": "hi",
                        "background": false,
                    }),
                ),
                &control,
                None,
            )
            .await;
        assert_eq!(bad_spawn_bg.status, ToolResultStatus::Rejected);

        let bad_msg = tools[1]
            .execute(
                &dummy_ctx(
                    MESSAGE_AGENT_TOOL_NAME,
                    json!({
                        "agent_id": "a1",
                        "prompt": "hi",
                        "caller_operation_id": "spoof",
                    }),
                ),
                &control,
                None,
            )
            .await;
        assert_eq!(bad_msg.status, ToolResultStatus::Rejected);

        let bad_msg_bg = tools[1]
            .execute(
                &dummy_ctx(
                    MESSAGE_AGENT_TOOL_NAME,
                    json!({
                        "agent_id": "a1",
                        "prompt": "hi",
                        "background": true,
                    }),
                ),
                &control,
                None,
            )
            .await;
        assert_eq!(bad_msg_bg.status, ToolResultStatus::Rejected);

        let bad_read_limit = tools[2]
            .execute(
                &dummy_ctx(
                    READ_AGENT_TOOL_NAME,
                    json!({
                        "operation_id": "op1",
                        "limit_bytes": 0,
                    }),
                ),
                &control,
                None,
            )
            .await;
        assert_eq!(bad_read_limit.status, ToolResultStatus::Rejected);

        let bad_cancel = tools[3]
            .execute(
                &dummy_ctx(
                    CANCEL_AGENT_TOOL_NAME,
                    json!({
                        "operation_id": "op1",
                        "source_block_id": "spoof",
                    }),
                ),
                &control,
                None,
            )
            .await;
        assert_eq!(bad_cancel.status, ToolResultStatus::Rejected);
    });
}
