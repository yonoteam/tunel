use proto::payload::{NativeCapabilities, NativeExecutionScope, NativeState};
use tunel_cp::native::{NativeKey, NativeLifecycleEvent, NativeStore, NativeStoreOutcome};

fn key() -> NativeKey {
    NativeKey {
        execution_owner_id: "owner-a".into(),
        harness_session_id: "session-a".into(),
        native_agent_id: "agent-a".into(),
    }
}

#[test]
fn native_binding_generation_cursor_capabilities_scope_and_tombstone_survive_reload() {
    let dir = tempfile::tempdir().unwrap();
    let first = NativeStore::open(dir.path()).unwrap();
    let model_id = key().stable_id();
    let id = first
        .bind(
            key(),
            3,
            NativeExecutionScope::Unknown,
            NativeState::Running,
            NativeCapabilities::default(),
            10,
        )
        .unwrap();
    assert_eq!(id, model_id);
    first.advance_cursor(&key(), 3, 19).unwrap();
    first
        .apply(&key(), 3, NativeLifecycleEvent::Completed, 20)
        .unwrap();
    first
        .apply(&key(), 3, NativeLifecycleEvent::Retire, 21)
        .unwrap();
    drop(first);

    let reopened = NativeStore::open(dir.path()).unwrap();
    let record = reopened.get(&key()).unwrap();
    assert_eq!(record.model_id, model_id);
    assert_eq!(record.generation, 3);
    assert_eq!(record.source_cursor, 19);
    assert_eq!(record.scope, NativeExecutionScope::Unknown);
    assert_eq!(record.state, NativeState::Completed);
    assert!(record.tombstoned);
    assert_eq!(reopened.admission(&key()), NativeStoreOutcome::Tombstoned);
}

#[test]
fn owner_stop_failure_handoff_and_pickup_snapshots_have_distinct_transitions() {
    let dir = tempfile::tempdir().unwrap();
    let store = NativeStore::open(dir.path()).unwrap();
    store
        .bind(
            key(),
            1,
            NativeExecutionScope::OwnerUnit,
            NativeState::Running,
            NativeCapabilities::default(),
            1,
        )
        .unwrap();
    assert_eq!(
        store
            .apply(&key(), 1, NativeLifecycleEvent::OperatorStoppedOwner, 2)
            .unwrap(),
        Some(NativeState::Cancelled)
    );
    assert_eq!(
        store
            .apply(&key(), 1, NativeLifecycleEvent::SnapshotActive, 3)
            .unwrap(),
        Some(NativeState::Running)
    );
    assert_eq!(store.get(&key()).unwrap().generation, 2);
    assert_eq!(
        store
            .apply(&key(), 1, NativeLifecycleEvent::Completed, 4)
            .unwrap_err()
            .to_string(),
        "stale native generation"
    );
    assert_eq!(
        store
            .apply(&key(), 2, NativeLifecycleEvent::OwnerFailed, 5)
            .unwrap(),
        Some(NativeState::Failed)
    );
    assert_eq!(
        store
            .apply(&key(), 2, NativeLifecycleEvent::SnapshotActive, 6)
            .unwrap(),
        Some(NativeState::Running)
    );
    assert_eq!(
        store
            .apply(&key(), 3, NativeLifecycleEvent::OwnerHandedOff, 7)
            .unwrap(),
        Some(NativeState::Detached)
    );
    assert_eq!(
        store
            .apply(&key(), 3, NativeLifecycleEvent::Completed, 8)
            .unwrap(),
        None,
        "late events from the handed-off generation must not revive it"
    );
    assert_eq!(store.get(&key()).unwrap().state, NativeState::Detached);
}

#[test]
fn remote_children_detach_on_owner_stop_and_completed_snapshot_uses_a_new_generation() {
    let dir = tempfile::tempdir().unwrap();
    let store = NativeStore::open(dir.path()).unwrap();
    store
        .bind(
            key(),
            1,
            NativeExecutionScope::Remote,
            NativeState::Running,
            NativeCapabilities::default(),
            1,
        )
        .unwrap();
    assert_eq!(
        store
            .apply(&key(), 1, NativeLifecycleEvent::OwnerStopped, 2)
            .unwrap(),
        Some(NativeState::Detached)
    );
    assert_eq!(
        store
            .apply(&key(), 1, NativeLifecycleEvent::SnapshotCompleted, 3)
            .unwrap(),
        Some(NativeState::Completed)
    );
    assert_eq!(store.get(&key()).unwrap().generation, 2);
}

#[test]
fn stale_activation_and_post_terminal_activity_cannot_rewind_a_native_generation() {
    let dir = tempfile::tempdir().unwrap();
    let store = NativeStore::open(dir.path()).unwrap();
    store
        .bind(
            key(),
            4,
            NativeExecutionScope::OwnerUnit,
            NativeState::Completed,
            NativeCapabilities::default(),
            10,
        )
        .unwrap();
    assert!(store
        .bind(
            key(),
            3,
            NativeExecutionScope::OwnerUnit,
            NativeState::Running,
            NativeCapabilities::default(),
            11,
        )
        .is_err());
    assert!(
        store
            .bind(
                key(),
                4,
                NativeExecutionScope::OwnerUnit,
                NativeState::Running,
                NativeCapabilities::default(),
                12,
            )
            .is_err(),
        "a completed generation cannot be revived in place"
    );
    assert!(
        store
            .bind(
                key(),
                5,
                NativeExecutionScope::OwnerUnit,
                NativeState::Running,
                NativeCapabilities::default(),
                13,
            )
            .is_ok(),
        "a new generation may follow a terminal snapshot"
    );
    assert_eq!(
        store
            .apply(&key(), 5, NativeLifecycleEvent::Activity, 14)
            .unwrap(),
        Some(NativeState::Running)
    );
    assert_eq!(store.get(&key()).unwrap().state, NativeState::Running);
    assert_eq!(store.get(&key()).unwrap().generation, 5);
}

#[test]
fn pending_cancel_settlement_is_exact_bounded_and_survives_a_new_generation() {
    use tunel_cp::native::{NativeCancelPhase, NativeCancelSettlementResult as Result};

    for (agent, scope, event, expected) in [
        (
            "owner-stop",
            NativeExecutionScope::OwnerUnit,
            NativeLifecycleEvent::OperatorStoppedOwner,
            Result::OwnerStopped,
        ),
        (
            "owner-failure",
            NativeExecutionScope::OwnerUnit,
            NativeLifecycleEvent::OwnerFailed,
            Result::OwnerFailed,
        ),
        (
            "owner-handoff",
            NativeExecutionScope::OwnerUnit,
            NativeLifecycleEvent::OwnerHandedOff,
            Result::OwnerHandedOff,
        ),
        (
            "remote-stop",
            NativeExecutionScope::Remote,
            NativeLifecycleEvent::OperatorStoppedOwner,
            Result::Unknown,
        ),
        (
            "unknown-failure",
            NativeExecutionScope::Unknown,
            NativeLifecycleEvent::OwnerFailed,
            Result::Unknown,
        ),
        (
            "harness-terminal",
            NativeExecutionScope::OwnerUnit,
            NativeLifecycleEvent::Cancelled,
            Result::Cancelled,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = NativeStore::open(dir.path()).unwrap();
        let current = NativeKey {
            execution_owner_id: "owner-a".into(),
            harness_session_id: "session-a".into(),
            native_agent_id: agent.into(),
        };
        let capabilities = NativeCapabilities {
            cooperative_cancel: true,
            ..NativeCapabilities::default()
        };
        store
            .bind(
                current.clone(),
                1,
                scope,
                NativeState::Running,
                capabilities,
                10,
            )
            .unwrap();
        store
            .prepare_cancellation(&current, 1, "cancel-nonce", 7, 11)
            .unwrap();
        store
            .mark_cancellation_write_entered(&current, 1, "cancel-nonce", 7, 12)
            .unwrap();
        assert_eq!(
            store.get(&current).unwrap().cancel_operation.unwrap().phase,
            NativeCancelPhase::WriteMayHaveStarted
        );
        store.apply(&current, 1, event, 13).unwrap();

        let receipt = store.get(&current).unwrap().cancel_settlement.unwrap();
        assert_eq!(receipt.generation, 1);
        assert_eq!(receipt.nonce, "cancel-nonce");
        assert_eq!(receipt.owner_epoch, 7);
        assert_eq!(receipt.result, expected, "{agent}");
        drop(store);

        let reopened = NativeStore::open(dir.path()).unwrap();
        assert_eq!(
            reopened.get(&current).unwrap().cancel_settlement,
            Some(receipt.clone()),
            "the exact settlement receipt must survive restart"
        );
        reopened
            .bind(
                current.clone(),
                2,
                scope,
                NativeState::Running,
                capabilities,
                14,
            )
            .unwrap();
        assert_eq!(
            reopened.get(&current).unwrap().cancel_settlement,
            Some(receipt.clone()),
            "activation must not overwrite an undurably acknowledged older generation"
        );
        assert_eq!(
            reopened
                .prepare_cancellation(&current, 2, "newer-nonce", 8, 15)
                .unwrap_err()
                .to_string(),
            "settlement-pending: previous cancellation acknowledgement is owed"
        );
        assert!(reopened
            .acknowledge_cancel_settlement(&current, &receipt)
            .unwrap());
        assert!(reopened.get(&current).unwrap().cancel_settlement.is_none());
    }
}
