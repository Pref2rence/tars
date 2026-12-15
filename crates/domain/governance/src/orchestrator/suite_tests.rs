use super::ToolPolicyProcessor;
use crate::view::PermissionHub;
use causa::kernel::{
    BlockId, CallControl, InvocationId, ProcessorContext, RoundId, ToolBatch, ToolBatchProcessor,
    ToolCallContext, ToolCallPayload, ToolDefinition, ToolDescription, ToolResultStatus, TurnId,
};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tars_kernel::ids::WorkRef;
use tars_kernel::policy::{
    PermissionDecision, PermissionDecisionKind, PermissionMode, PermissionVerdict,
    ToolPermissionClass, decide,
};
use tars_kernel::ports::{BoxedBlockingJob, BoxedBlockingJoin, ToolProgressPort};
use tars_kernel::tool::{ManagedTool, ToolCallIntent};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct RecordingProgressPort {
    decisions: Mutex<Vec<PermissionDecision>>,
}

impl ToolProgressPort for RecordingProgressPort {
    fn waiting(&self, _call: &ToolCallContext) {}

    fn running(&self, _call: &ToolCallContext) {}

    fn returned(&self, _call: &ToolCallContext, _status: ToolResultStatus) {}

    fn record_permission_decision(
        &self,
        _call: &ToolCallContext,
        _invocation: &InvocationId,
        decision: PermissionDecision,
    ) {
        self.decisions.lock().unwrap().push(decision);
    }

    fn spawn_blocking_erased(&self, operation: BoxedBlockingJob) -> BoxedBlockingJoin {
        Box::pin(async move {
            operation();
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unprepared_preview_in_ask_mode_records_unprepared_decision() {
    struct NoPreviewTool(ToolPermissionClass);
    #[async_trait::async_trait]
    impl ManagedTool for NoPreviewTool {
        fn classify(&self, _arguments: &serde_json::Value) -> ToolCallIntent {
            ToolCallIntent {
                class: self.0,
                command_subject: None,
            }
        }
    }

    for (class, expected_kind) in [
        (
            ToolPermissionClass::BuiltinWrite,
            PermissionDecisionKind::Unprepared,
        ),
        (
            ToolPermissionClass::CommandOutsideSandbox,
            PermissionDecisionKind::UnpreparedOutsideSandbox,
        ),
    ] {
        let call_id = BlockId::new(uuid::Uuid::now_v7());
        let call = ToolCallContext::new(call_id, ToolCallPayload::new("mock_tool", json!({})));
        let turn_id = TurnId::new(uuid::Uuid::now_v7().to_string());
        let work = WorkRef {
            conversation_id: "test".into(),
            turn_id: turn_id.clone(),
        };
        let reporter = Arc::new(RecordingProgressPort::default());

        let perm_hub = Arc::new(PermissionHub::new(PermissionMode::Ask));
        let _rx = perm_hub.connect_approvals();
        let processor = ToolPolicyProcessor::new(work, reporter.clone(), perm_hub);

        let mut batch = ToolBatch::new(vec![call.clone()]).unwrap();
        let declaration_order = [call.call_block_id];
        let control = CallControl::new(CancellationToken::new(), None);
        let managed: Arc<dyn ManagedTool> = Arc::new(NoPreviewTool(class));
        let bound_tools = [ToolDescription::new(ToolDefinition::new(
            "mock_tool",
            "mock",
            json!({"type": "object"}),
        ))
        .with_meta(managed)];
        let ctx = ProcessorContext::new(&turn_id, RoundId(0), &declaration_order, &control)
            .with_tools(&bound_tools);

        processor.process(&mut batch, &ctx).await.unwrap();

        let decisions = reporter.decisions.lock().unwrap();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].mode, PermissionMode::Ask);
        assert_eq!(decisions[0].kind, expected_kind);

        let (_, result) = batch.results().first().unwrap().result().unwrap();
        assert_eq!(result.status, ToolResultStatus::Rejected);
        assert_eq!(
            result.output.content["error"],
            "tool call could not produce an approval preview"
        );
    }
}

#[test]
fn wm17_decide_24_cells_exhaustive() {
    use PermissionMode::{Ask, FullAccess, ReadOnly, WorkspaceAccess};
    use PermissionVerdict::{Ask as AskUser, Execute, Reject};
    use ToolPermissionClass::{
        BuiltinCommand, BuiltinWrite, CommandOutsideSandbox, KnownReadOnly, McpApprove, McpPrompt,
    };

    let cells = [
        (ReadOnly, KnownReadOnly, Execute),
        (ReadOnly, BuiltinWrite, Reject),
        (ReadOnly, BuiltinCommand, Reject),
        (ReadOnly, CommandOutsideSandbox, Reject),
        (ReadOnly, McpPrompt, Reject),
        (ReadOnly, McpApprove, Reject),
        (Ask, KnownReadOnly, Execute),
        (Ask, BuiltinWrite, AskUser),
        (Ask, BuiltinCommand, AskUser),
        (Ask, CommandOutsideSandbox, AskUser),
        (Ask, McpPrompt, AskUser),
        (Ask, McpApprove, Execute),
        (WorkspaceAccess, KnownReadOnly, Execute),
        (WorkspaceAccess, BuiltinWrite, Execute),
        (WorkspaceAccess, BuiltinCommand, Execute),
        (WorkspaceAccess, CommandOutsideSandbox, AskUser),
        (WorkspaceAccess, McpPrompt, AskUser),
        (WorkspaceAccess, McpApprove, Execute),
        (FullAccess, KnownReadOnly, Execute),
        (FullAccess, BuiltinWrite, Execute),
        (FullAccess, BuiltinCommand, Execute),
        (FullAccess, CommandOutsideSandbox, Execute),
        (FullAccess, McpPrompt, Execute),
        (FullAccess, McpApprove, Execute),
    ];
    for (mode, class, expected) in cells {
        assert_eq!(
            decide(mode, class),
            expected,
            "mode {mode:?}, class {class:?}"
        );
    }
}
