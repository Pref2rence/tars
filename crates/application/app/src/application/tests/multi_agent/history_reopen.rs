use super::*;

#[tokio::test]
async fn reopen_loads_only_requested_lineages_and_scopes_replay_to_the_parent() {
    let root = tempfile::tempdir().unwrap();
    let host = SessionHost::new(Some(root.path().into()));
    let gateway = ScriptedGateway::simple("stored");
    host.set_test_gateway(Some(gateway.clone()));
    host.set_test_agent_gateway(Some(Arc::new({
        let gw = gateway.clone();
        move |_, _| Some(gw.clone())
    })));
    let session = host
        .create(PreparedCreate::persistent(definition(), Context::new()))
        .await
        .unwrap();
    session.wait_saved().await.unwrap();
    session.set_coordinator_config(CoordinatorConfig {
        max_delegation_depth: 4,
        ..Default::default()
    });
    let target = session.target();
    let mut first = spawn_req(&entry_id(&session), "first", "a");
    first.execution_mode = OperationExecutionMode::Sync;
    first.source_block_id = Some("same".into());
    let SpawnAgentOutcome::Completed(a) = session.spawn_agent(first.clone()).await.unwrap() else {
        panic!()
    };
    assert_eq!(a.status, OperationStatus::Completed);
    let mut nested = spawn_req(&a.agent_id, "second", "b");
    nested.caller_operation_id = Some(a.operation_id.clone());
    nested.execution_mode = OperationExecutionMode::Sync;
    nested.source_block_id = Some("same".into());
    let SpawnAgentOutcome::Completed(b) = session.spawn_agent(nested.clone()).await.unwrap() else {
        panic!()
    };
    assert_eq!(b.status, OperationStatus::Completed);
    let mut sibling = nested.clone();
    sibling.name = "sibling".into();
    sibling.source_block_id = Some("other".into());
    let SpawnAgentOutcome::Completed(c) = session.spawn_agent(sibling).await.unwrap() else {
        panic!()
    };
    assert_eq!(c.status, OperationStatus::Completed);
    host.close(&target, ClosePolicy::Save).await.unwrap();
    let calls = gateway.calls.load(Ordering::SeqCst);
    let entered = Arc::new(Notify::new());
    let held = ScriptedGateway::new(
        vec![ScriptedStep {
            entered: Some(entered.clone()),
            wait_for_cancel: true,
            ..ScriptedStep::text("held")
        }],
        "held",
    );
    host.set_test_agent_gateway(Some(Arc::new({
        let gw = gateway.clone();
        move |name, _| {
            if name == "live" {
                Some(held.clone())
            } else {
                Some(gw.clone())
            }
        }
    })));
    let reopened = host.open(target.conversation_id().clone()).await.unwrap();
    reopened.set_coordinator_config(CoordinatorConfig {
        max_delegation_depth: 4,
        ..Default::default()
    });
    let coord = reopened.entry.coordinator.get().unwrap();
    assert_eq!(coord.resident_operation_count(), 0);
    let mut cycle = msg_req(&b.agent_id, &a.agent_id, "cycle");
    cycle.caller_operation_id = Some(b.operation_id.clone());
    assert!(matches!(
        reopened.message_agent(cycle).await,
        Err(CoordinatorError::DelegationCycle)
    ));
    assert_eq!(coord.resident_operation_count(), 2);
    for (request, expected) in [(nested.clone(), &b), (first, &a)] {
        let SpawnAgentOutcome::Completed(replay) = reopened.spawn_agent(request).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(replay.operation_id, expected.operation_id);
        assert_eq!(replay.result_text, expected.result_text);
    }
    nested.prompt = "different".into();
    assert!(matches!(reopened.spawn_agent(nested).await,
        Err(CoordinatorError::DedupConflict{existing_operation_id}) if existing_operation_id == b.operation_id));
    assert_eq!(coord.resident_operation_count(), 2);
    // A new live grandchild must remain reachable through the restored parent.
    let mut live = spawn_req(&b.agent_id, "live", "hold");
    live.caller_operation_id = Some(b.operation_id.clone());
    let SpawnAgentOutcome::Background(receipt) = reopened.spawn_agent(live).await.unwrap() else {
        panic!()
    };
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    assert_eq!(
        reopened.cancel_agent(&a.operation_id).await.unwrap().status,
        OperationStatus::Completed
    );
    assert_eq!(coord.resident_operation_count(), 4);
    assert_eq!(
        reopened
            .read_agent(&receipt.operation_id, 0, 1024)
            .await
            .unwrap()
            .status,
        OperationStatus::Cancelled
    );
    assert_eq!(gateway.calls.load(Ordering::SeqCst), calls);
    host.close(&reopened.target(), ClosePolicy::Save)
        .await
        .unwrap();
}
