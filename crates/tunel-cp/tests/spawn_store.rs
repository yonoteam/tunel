use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use proto::harness::Harness;
use tunel_cp::lifecycle::ResidentState;
use tunel_cp::spawn::{
    BoundKind, BoundRefusalEvent, BoundRefusalKey, LaunchPhase, LifecycleGeneration,
    OutcomeNoticeDelivery, SpawnKeyV2, SpawnRequest, SpawnResult, SpawnState, SpawnStore,
};

fn scratch(test_name: &str) -> PathBuf {
    tunel_cp::testing::scratch_dir(&format!("spawn-store-{test_name}-")).keep()
}

fn run_id(label: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{label}-{}-{nanos}", std::process::id())
}

fn request_for(
    parent_id: &str,
    state_since: u64,
    name: &str,
    harness: Harness,
    canonical_directory: PathBuf,
    prompt: &str,
    authority_revision: &str,
) -> SpawnRequest {
    SpawnRequest::new(
        parent_id,
        LifecycleGeneration {
            state: ResidentState::Running,
            state_since,
        },
        authority_revision,
        name,
        harness,
        canonical_directory,
        prompt,
    )
    .unwrap()
}

fn request(name: &str, prompt: &str, authority_revision: &str) -> SpawnRequest {
    request_for(
        "tunel-parent",
        1_700_000_000_123,
        name,
        Harness::Codex,
        PathBuf::from("/srv/work/project/subdir"),
        prompt,
        authority_revision,
    )
}

fn ephemeral_request(label: &str) -> SpawnRequest {
    request_for(
        &run_id(label),
        1_700_000_000_123,
        "Protocol review",
        Harness::Codex,
        PathBuf::from("/srv/work/project/subdir"),
        "Review the API",
        "authority-7",
    )
}

fn persisted_store(dir: &Path) -> serde_json::Value {
    let (path, _) = SpawnStore::paths_below(dir);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn refusal_fact_summary(event: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "event_id": event["event_id"],
        "kind": event["kind"],
        "opened_at_ms": event["opened_at_ms"],
        "closed_at_ms": event["closed_at_ms"],
        "count": event["count"],
        "final_count": event["final_count"],
    })
}

fn refusal_fact_summaries(events: &[BoundRefusalEvent]) -> Vec<serde_json::Value> {
    events
        .iter()
        .map(|event| refusal_fact_summary(&serde_json::to_value(event).unwrap()))
        .collect()
}

fn persisted_refusal_fact_summaries(dir: &Path) -> Option<Vec<serde_json::Value>> {
    let store = persisted_store(dir);
    let facts = store.get("pending_bound_refusal_events")?.as_array()?;
    Some(facts.iter().map(refusal_fact_summary).collect())
}

#[test]
fn separate_fixture_allocations_start_fresh_and_preserve_the_first_store() {
    let label = run_id("fixture-isolation");
    let first = scratch(&label);
    let operation = {
        let mut store = SpawnStore::open(&first).unwrap();
        store
            .insert_or_get(request("Protocol review", "Review the API", "authority-7"))
            .unwrap()
    };

    let second = scratch(&label);
    assert_ne!(
        first, second,
        "separate fixtures must not reuse a directory"
    );
    let fresh = SpawnStore::open(&second).unwrap();
    assert!(
        fresh.all().is_empty(),
        "a new fixture inherited stored state"
    );

    let reopened = SpawnStore::open(&first).unwrap();
    assert_eq!(reopened.all().len(), 1);
    assert_eq!(
        reopened.get(&operation.operation_id).unwrap().key,
        operation.key
    );
}

#[test]
fn exact_retry_reuses_normalized_request_and_v2_key_bytes() {
    let dir = scratch("exact-retry");
    let first = {
        let mut store = SpawnStore::open(&dir).unwrap();
        store
            .insert_or_get(request(
                "  Protocol review  ",
                "Review the API",
                "authority-7",
            ))
            .unwrap()
    };

    assert_eq!(
        first.key.as_str(),
        "tunel.spawn-key.v2:5c93ce8d74d692c1f82f779bcada5d2425319598a08245d7f6168870181abd51"
    );
    let mut reopened = SpawnStore::open(&dir).unwrap();
    let retry = reopened
        .insert_or_get(request("Protocol review", "Review the API", "authority-7"))
        .unwrap();
    assert_eq!(retry.key.as_str(), first.key.as_str());
    assert_eq!(retry.operation_id, first.operation_id);
    assert_eq!(retry.name, "Protocol review");
    assert_eq!(retry.state, SpawnState::Queued);
    assert_eq!(
        reopened
            .all()
            .iter()
            .filter(|operation| operation.key == first.key)
            .count(),
        1
    );
}

#[test]
fn authority_revision_difference_reserves_a_distinct_operation() {
    let dir = scratch("authority-revision");
    let mut store = SpawnStore::open(&dir).unwrap();
    let first = store
        .insert_or_get(request("Protocol review", "Review the API", "authority-7"))
        .unwrap();
    let changed = store
        .insert_or_get(request("Protocol review", "Review the API", "authority-8"))
        .unwrap();

    assert_ne!(first.key.as_str(), changed.key.as_str());
    assert_ne!(first.operation_id, changed.operation_id);
    assert_eq!(store.all().len(), 2);
}

#[test]
fn exact_prompt_bytes_are_part_of_the_operation_key() {
    let first = request("Protocol review", "Review the API", "authority-7");
    let reworded = request("Protocol review", "Review the API ", "authority-7");

    assert_ne!(first.key.as_str(), reworded.key.as_str());
}

#[test]
fn queued_executing_and_terminal_states_reload_with_literal_values() {
    let dir = scratch("state-reload");
    let operation_id = {
        let mut store = SpawnStore::open(&dir).unwrap();
        store
            .insert_or_get(ephemeral_request("state-reload"))
            .unwrap()
            .operation_id
    };

    let mut store = SpawnStore::open(&dir).unwrap();
    let queued = store.get(&operation_id).unwrap();
    assert_eq!(
        serde_json::to_value(&queued.state).unwrap(),
        serde_json::json!({"kind": "queued"})
    );

    let reserved = SpawnState::Executing {
        child_id: "resident-child-17".to_owned(),
        launch_phase: LaunchPhase::Reserved,
    };
    assert!(store
        .compare_and_set_state(&operation_id, &SpawnState::Queued, reserved.clone())
        .unwrap());
    drop(store);

    let mut store = SpawnStore::open(&dir).unwrap();
    let executing = store.get(&operation_id).unwrap();
    assert_eq!(
        serde_json::to_value(&executing.state).unwrap(),
        serde_json::json!({
            "kind": "executing",
            "child_id": "resident-child-17",
            "launch_phase": "reserved"
        })
    );

    let may_have_started = SpawnState::Executing {
        child_id: "resident-child-17".to_owned(),
        launch_phase: LaunchPhase::MayHaveStarted,
    };
    assert!(store
        .compare_and_set_state(&operation_id, &reserved, may_have_started.clone())
        .unwrap());
    let terminal = SpawnState::Terminal {
        result: SpawnResult::Launched {
            child_id: "resident-child-17".to_owned(),
        },
    };
    assert!(store
        .compare_and_set_state(&operation_id, &may_have_started, terminal)
        .unwrap());
    drop(store);

    let store = SpawnStore::open(&dir).unwrap();
    let finished = store.get(&operation_id).unwrap();
    assert_eq!(
        serde_json::to_value(&finished.state).unwrap(),
        serde_json::json!({
            "kind": "terminal",
            "result": {
                "kind": "launched",
                "child_id": "resident-child-17"
            }
        })
    );
}

#[test]
fn a_reserved_child_can_be_refused_before_the_launcher_may_have_started() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tmp/t/spawn-store-bound")
        .join(run_id("reserved-refusal"));
    std::fs::create_dir_all(&dir).unwrap();
    let mut store = SpawnStore::open(&dir).unwrap();
    let operation = store
        .insert_or_get(ephemeral_request("reserved-refusal"))
        .unwrap();
    let reserved = SpawnState::Executing {
        child_id: "spawn-0123456789012345678901234567890123456789".into(),
        launch_phase: LaunchPhase::Reserved,
    };
    assert!(store
        .compare_and_set_state(
            &operation.operation_id,
            &SpawnState::Queued,
            reserved.clone()
        )
        .unwrap());
    let refused = SpawnState::Terminal {
        result: SpawnResult::Refused {
            reason: "parent generation changed before launch".into(),
        },
    };
    assert!(store
        .compare_and_set_state(&operation.operation_id, &reserved, refused.clone())
        .unwrap());
    assert_eq!(store.get(&operation.operation_id).unwrap().state, refused);
}

#[test]
fn terminal_outcome_notice_is_owed_until_a_successful_delivery_ack() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tmp/t/spawn-store-bound")
        .join(run_id("notice-outbox"));
    std::fs::create_dir_all(&dir).unwrap();
    let operation_id = {
        let mut store = SpawnStore::open(&dir).unwrap();
        let request = store
            .insert_or_get(ephemeral_request("notice-outbox"))
            .unwrap();
        let reserved = SpawnState::Executing {
            child_id: "resident-child-17".to_owned(),
            launch_phase: LaunchPhase::Reserved,
        };
        assert!(store
            .compare_and_set_state(&request.operation_id, &SpawnState::Queued, reserved.clone())
            .unwrap());
        let may_have_started = SpawnState::Executing {
            child_id: "resident-child-17".to_owned(),
            launch_phase: LaunchPhase::MayHaveStarted,
        };
        assert!(store
            .compare_and_set_state(&request.operation_id, &reserved, may_have_started.clone())
            .unwrap());
        let terminal = SpawnState::Terminal {
            result: SpawnResult::Launched {
                child_id: "resident-child-17".to_owned(),
            },
        };
        assert!(store
            .compare_and_set_state(&request.operation_id, &may_have_started, terminal)
            .unwrap());
        request.operation_id
    };

    let mut store = SpawnStore::open(&dir).unwrap();
    assert!(store.pending_outcome_notices("tunel-parent").is_empty());
    let notices = store.pending_outcome_notices(&store.get(&operation_id).unwrap().parent_id);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].operation_id, operation_id);
    assert!(store.begin_outcome_notice_dispatch(&operation_id).unwrap());
    assert_eq!(
        store
            .pending_outcome_notices(&notices[0].parent_id)
            .iter()
            .map(|notice| notice.operation_id.as_str())
            .collect::<Vec<_>>(),
        [operation_id.as_str()]
    );
    assert!(store.acknowledge_outcome_notice(&operation_id).unwrap());
    assert!(!store.acknowledge_outcome_notice(&operation_id).unwrap());
    drop(store);

    let reopened = SpawnStore::open(&dir).unwrap();
    assert!(reopened.pending_outcome_notices("tunel-parent").is_empty());
    assert!(reopened
        .pending_outcome_notices(&reopened.get(&operation_id).unwrap().parent_id)
        .is_empty());
    assert_eq!(
        reopened.get(&operation_id).unwrap().outcome_notice_delivery,
        Some(OutcomeNoticeDelivery::Delivered)
    );
}

#[test]
fn dispatching_notice_replays_by_stable_operation_id_after_restart() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tmp/t/spawn-store-bound")
        .join(run_id("notice-dispatching"));
    std::fs::create_dir_all(&dir).unwrap();
    let operation_id = {
        let mut store = SpawnStore::open(&dir).unwrap();
        let request = store
            .insert_or_get(ephemeral_request("notice-dispatching"))
            .unwrap();
        let reserved = SpawnState::Executing {
            child_id: "resident-child-18".to_owned(),
            launch_phase: LaunchPhase::Reserved,
        };
        assert!(store
            .compare_and_set_state(&request.operation_id, &SpawnState::Queued, reserved.clone(),)
            .unwrap());
        assert!(store
            .compare_and_set_state(
                &request.operation_id,
                &reserved,
                SpawnState::Terminal {
                    result: SpawnResult::Cancelled,
                },
            )
            .unwrap());
        assert!(store
            .begin_outcome_notice_dispatch(&request.operation_id)
            .unwrap());
        request.operation_id
    };

    let reopened = SpawnStore::open(&dir).unwrap();
    let operation = reopened.get(&operation_id).unwrap();
    assert_eq!(
        operation.outcome_notice_delivery,
        Some(OutcomeNoticeDelivery::Dispatching)
    );
    let notices = reopened.pending_outcome_notices(&operation.parent_id);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].operation_id, operation_id);
}

#[test]
fn terminal_child_cleanup_metadata_survives_restart_until_acknowledged() {
    let dir = scratch(&run_id("terminal-cleanup"));
    let operation_id = {
        let mut store = SpawnStore::open(&dir).unwrap();
        let request = store
            .insert_or_get(ephemeral_request("terminal-cleanup"))
            .unwrap();
        let reserved = SpawnState::Executing {
            child_id: "resident-child-cleanup".into(),
            launch_phase: LaunchPhase::Reserved,
        };
        assert!(store
            .compare_and_set_state(&request.operation_id, &SpawnState::Queued, reserved.clone())
            .unwrap());
        assert!(store
            .finish_with_cleanup(
                &request.operation_id,
                &reserved,
                SpawnState::Terminal {
                    result: SpawnResult::Cancelled,
                },
                "resident-child-cleanup",
            )
            .unwrap());
        request.operation_id
    };

    let mut reopened = SpawnStore::open(&dir).unwrap();
    let operation = reopened.get(&operation_id).unwrap();
    assert!(matches!(
        operation.state,
        SpawnState::Terminal {
            result: SpawnResult::Cancelled
        }
    ));
    assert_eq!(
        operation.cleanup_child_id.as_deref(),
        Some("resident-child-cleanup")
    );
    assert!(reopened
        .acknowledge_child_cleanup(&operation_id, "resident-child-cleanup")
        .unwrap());
    assert_eq!(reopened.get(&operation_id).unwrap().cleanup_child_id, None);
}

#[test]
fn terminal_projection_claim_serializes_and_receipt_survives_restart() {
    let dir = scratch(&run_id("terminal-projection"));
    let operation_id = {
        let mut store = SpawnStore::open(&dir).unwrap();
        let request = store
            .insert_or_get(ephemeral_request("terminal-projection"))
            .unwrap();
        assert!(store
            .compare_and_set_state(
                &request.operation_id,
                &SpawnState::Queued,
                SpawnState::Terminal {
                    result: SpawnResult::Cancelled,
                },
            )
            .unwrap());
        assert!(store
            .claim_terminal_trace_projection(&request.operation_id)
            .unwrap());
        assert!(!store
            .claim_terminal_trace_projection(&request.operation_id)
            .unwrap());
        assert!(store
            .acknowledge_terminal_trace_projection(&request.operation_id)
            .unwrap());
        request.operation_id
    };
    let mut reopened = SpawnStore::open(&dir).unwrap();
    let operation = reopened.get(&operation_id).unwrap();
    assert!(operation.terminal_trace_projected);
    assert!(!operation.terminal_trace_projection_claimed);
    assert!(!reopened
        .claim_terminal_trace_projection(&operation_id)
        .unwrap());
}

#[test]
fn bound_refusal_projection_claim_recovers_and_ack_is_durable() {
    let dir = scratch(&run_id("bound-projection-claim"));
    let key = BoundRefusalKey {
        authority_owner: "parent-projection-claim".into(),
        lifecycle_generation: LifecycleGeneration {
            state: ResidentState::Running,
            state_since: 17,
        },
        bound_kind: BoundKind::QueuedSpawns,
    };
    let event_id = {
        let mut store = SpawnStore::open(&dir).unwrap();
        let event = store.record_bound_refusal(key, 25).unwrap().remove(0);
        let event_id = event.event_id().to_owned();
        assert!(store.claim_bound_refusal_event(&event_id).unwrap());
        assert!(!store.claim_bound_refusal_event(&event_id).unwrap());
        event_id
    };
    let mut recovered = SpawnStore::open(&dir).unwrap();
    assert!(recovered.claim_bound_refusal_event(&event_id).unwrap());
    assert!(recovered
        .acknowledge_bound_refusal_event(&event_id)
        .unwrap());
    drop(recovered);
    let reopened = SpawnStore::open(&dir).unwrap();
    assert!(reopened.pending_bound_refusal_events().is_empty());
}

#[test]
fn compare_and_set_rejects_stale_and_duplicate_transitions() {
    let dir = scratch("cas");
    let mut store = SpawnStore::open(&dir).unwrap();
    let operation = store.insert_or_get(ephemeral_request("cas")).unwrap();
    let operation_id = operation.operation_id.clone();
    let reserved = SpawnState::Executing {
        child_id: "resident-child-a".to_owned(),
        launch_phase: LaunchPhase::Reserved,
    };
    let stale = SpawnState::Executing {
        child_id: "resident-child-stale".to_owned(),
        launch_phase: LaunchPhase::Reserved,
    };

    assert!(!store
        .compare_and_set_state(&operation_id, &stale, SpawnState::Queued)
        .unwrap());
    assert_eq!(store.get(&operation_id).unwrap().state, SpawnState::Queued);
    assert!(store
        .compare_and_set_state(&operation_id, &SpawnState::Queued, reserved.clone())
        .unwrap());
    assert!(!store
        .compare_and_set_state(&operation_id, &SpawnState::Queued, stale)
        .unwrap());
    assert_eq!(store.get(&operation_id).unwrap().state, reserved);
}

#[test]
fn reserved_child_id_is_durable_before_launcher_entry() {
    let dir = scratch("child-before-launch");
    let operation_id = {
        let mut store = SpawnStore::open(&dir).unwrap();
        let operation = store
            .insert_or_get(ephemeral_request("child-before-launch"))
            .unwrap();
        let reserved = SpawnState::Executing {
            child_id: "resident-child-before-launch".to_owned(),
            launch_phase: LaunchPhase::Reserved,
        };
        assert!(store
            .compare_and_set_state(&operation.operation_id, &SpawnState::Queued, reserved)
            .unwrap());
        operation.operation_id
    };

    let store = SpawnStore::open(&dir).unwrap();
    let operation = store.get(&operation_id).unwrap();
    assert_eq!(
        serde_json::to_value(&operation.state).unwrap(),
        serde_json::json!({
            "kind": "executing",
            "child_id": "resident-child-before-launch",
            "launch_phase": "reserved"
        })
    );
}

#[test]
fn bound_refusals_coalesce_reload_and_close_once_at_the_window_boundary() {
    let dir = scratch(&run_id("bound-refusal"));
    let key = BoundRefusalKey {
        authority_owner: "operator-one".to_owned(),
        lifecycle_generation: LifecycleGeneration {
            state: ResidentState::Running,
            state_since: 55,
        },
        bound_kind: BoundKind::IndependentTreeResidents,
    };

    let mut store = SpawnStore::open(&dir).unwrap();
    assert_eq!(
        refusal_fact_summaries(&store.record_bound_refusal(key.clone(), 1_000).unwrap()),
        vec![serde_json::json!({
            "event_id": "tunel.bound-refusal-event.v1:1",
            "kind": "opened",
            "opened_at_ms": 1_000,
            "closed_at_ms": null,
            "count": 1,
            "final_count": null,
        })]
    );
    assert!(store
        .record_bound_refusal(key.clone(), 60_999)
        .unwrap()
        .is_empty());
    drop(store);

    let mut store = SpawnStore::open(&dir).unwrap();
    assert_eq!(
        store.bound_refusal_state(&key).unwrap(),
        Some(tunel_cp::spawn::BoundRefusalState {
            opened_at_ms: 1_000,
            latest_at_ms: 60_999,
            count: 2,
            closed_at_ms: None,
        })
    );
    assert_eq!(
        refusal_fact_summaries(&store.record_bound_refusal(key.clone(), 120_999).unwrap()),
        vec![
            serde_json::json!({
                "event_id": "tunel.bound-refusal-event.v1:2",
                "kind": "closed",
                "opened_at_ms": 1_000,
                "closed_at_ms": 120_999,
                "count": null,
                "final_count": 2,
            }),
            serde_json::json!({
                "event_id": "tunel.bound-refusal-event.v1:3",
                "kind": "opened",
                "opened_at_ms": 120_999,
                "closed_at_ms": null,
                "count": 1,
                "final_count": null,
            }),
        ]
    );
    drop(store);

    let mut store = SpawnStore::open(&dir).unwrap();
    assert_eq!(
        refusal_fact_summaries(&store.expire_bound_refusals(180_999).unwrap()),
        vec![serde_json::json!({
            "event_id": "tunel.bound-refusal-event.v1:4",
            "kind": "closed",
            "opened_at_ms": 120_999,
            "closed_at_ms": 180_999,
            "count": null,
            "final_count": 1,
        })]
    );
    drop(store);

    let mut reopened = SpawnStore::open(&dir).unwrap();
    assert!(reopened.expire_bound_refusals(240_999).unwrap().is_empty());
}

#[test]
fn bound_refusal_facts_persist_in_order_with_the_window_change() {
    let dir = scratch(&run_id("bound-refusal-outbox-order"));
    let key = BoundRefusalKey {
        authority_owner: "operator-one".to_owned(),
        lifecycle_generation: LifecycleGeneration {
            state: ResidentState::Running,
            state_since: 55,
        },
        bound_kind: BoundKind::IndependentTreeResidents,
    };

    let mut store = SpawnStore::open(&dir).unwrap();
    store.record_bound_refusal(key.clone(), 1_000).unwrap();
    store.record_bound_refusal(key, 61_000).unwrap();
    drop(store);

    let expected = Some(vec![
        serde_json::json!({
            "event_id": "tunel.bound-refusal-event.v1:1",
            "kind": "opened",
            "opened_at_ms": 1_000,
            "closed_at_ms": null,
            "count": 1,
            "final_count": null,
        }),
        serde_json::json!({
            "event_id": "tunel.bound-refusal-event.v1:2",
            "kind": "closed",
            "opened_at_ms": 1_000,
            "closed_at_ms": 61_000,
            "count": null,
            "final_count": 1,
        }),
        serde_json::json!({
            "event_id": "tunel.bound-refusal-event.v1:3",
            "kind": "opened",
            "opened_at_ms": 61_000,
            "closed_at_ms": null,
            "count": 1,
            "final_count": null,
        }),
    ]);
    assert_eq!(persisted_refusal_fact_summaries(&dir), expected);

    let reopened = SpawnStore::open(&dir).unwrap();
    drop(reopened);
    assert_eq!(persisted_refusal_fact_summaries(&dir), expected);
}

#[test]
fn pending_refusal_facts_replay_same_id_until_durably_acknowledged() {
    let dir = scratch(&run_id("bound-refusal-outbox-ack"));
    let key = BoundRefusalKey {
        authority_owner: "operator-one".to_owned(),
        lifecycle_generation: LifecycleGeneration {
            state: ResidentState::Running,
            state_since: 55,
        },
        bound_kind: BoundKind::IndependentTreeResidents,
    };
    let mut store = SpawnStore::open(&dir).unwrap();
    let opened = store.record_bound_refusal(key, 1_000).unwrap();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].event_id(), "tunel.bound-refusal-event.v1:1");

    let expected = opened.clone();
    assert_eq!(store.pending_bound_refusal_events(), expected);
    assert_eq!(store.pending_bound_refusal_events(), expected);
    drop(store);

    let store = SpawnStore::open(&dir).unwrap();
    assert_eq!(store.pending_bound_refusal_events(), expected);
    drop(store);

    // Simulate a crash after trace append of a bound-refusal event but
    // before its stable event id is acknowledged.
    let mut replayed = SpawnStore::open(&dir).unwrap();
    assert_eq!(replayed.pending_bound_refusal_events(), expected);
    assert!(replayed
        .acknowledge_bound_refusal_event("tunel.bound-refusal-event.v1:1")
        .unwrap());
    assert!(!replayed
        .acknowledge_bound_refusal_event("tunel.bound-refusal-event.v1:1")
        .unwrap());
    drop(replayed);

    let reopened = SpawnStore::open(&dir).unwrap();
    assert!(reopened.pending_bound_refusal_events().is_empty());
}

#[test]
fn queued_requests_can_be_refused_without_a_child_and_reload() {
    let dir = scratch(&run_id("queued-refusal"));
    let mut store = SpawnStore::open(&dir).unwrap();
    let operation = store
        .insert_or_get(ephemeral_request("queued-refusal"))
        .unwrap();
    let refused: Result<SpawnState, _> = serde_json::from_value(serde_json::json!({
        "kind": "terminal",
        "result": {
            "kind": "refused",
            "reason": "independent resident limit reached"
        }
    }));
    assert!(
        refused.is_ok(),
        "a queued pre-launch refusal must be a representable terminal result"
    );
    let refused = refused.unwrap();
    assert!(store
        .compare_and_set_state(&operation.operation_id, &SpawnState::Queued, refused)
        .unwrap());
    drop(store);

    let store = SpawnStore::open(&dir).unwrap();
    let terminal = store.get(&operation.operation_id).unwrap();
    assert_eq!(
        serde_json::to_value(&terminal.state).unwrap(),
        serde_json::json!({
            "kind": "terminal",
            "result": {
                "kind": "refused",
                "reason": "independent resident limit reached"
            }
        })
    );
}

#[test]
fn failed_results_require_the_exact_reserved_child_and_may_started_cannot_cancel() {
    let childless_failure: Result<SpawnState, _> = serde_json::from_value(serde_json::json!({
        "kind": "terminal",
        "result": {
            "kind": "failed",
            "child_id": null,
            "reason": "launch failed before child reservation"
        }
    }));
    assert!(
        childless_failure.is_err(),
        "childless pre-launch failures must use the distinct refused result"
    );

    let dir = scratch(&run_id("failed-child-binding"));
    let mut store = SpawnStore::open(&dir).unwrap();

    let reserved_operation = store
        .insert_or_get(ephemeral_request("failed-reserved"))
        .unwrap();
    let reserved = SpawnState::Executing {
        child_id: "resident-child-reserved".to_owned(),
        launch_phase: LaunchPhase::Reserved,
    };
    assert!(store
        .compare_and_set_state(
            &reserved_operation.operation_id,
            &SpawnState::Queued,
            reserved.clone(),
        )
        .unwrap());
    let reserved_failure: SpawnState = serde_json::from_value(serde_json::json!({
        "kind": "terminal",
        "result": {
            "kind": "failed",
            "child_id": "resident-child-reserved",
            "reason": "launcher rejected the reserved child"
        }
    }))
    .unwrap();
    assert!(store
        .compare_and_set_state(
            &reserved_operation.operation_id,
            &reserved,
            reserved_failure,
        )
        .unwrap());

    let started_operation = store
        .insert_or_get(ephemeral_request("failed-may-have-started"))
        .unwrap();
    let started_reserved = SpawnState::Executing {
        child_id: "resident-child-started".to_owned(),
        launch_phase: LaunchPhase::Reserved,
    };
    let may_have_started = SpawnState::Executing {
        child_id: "resident-child-started".to_owned(),
        launch_phase: LaunchPhase::MayHaveStarted,
    };
    assert!(store
        .compare_and_set_state(
            &started_operation.operation_id,
            &SpawnState::Queued,
            started_reserved.clone(),
        )
        .unwrap());
    assert!(store
        .compare_and_set_state(
            &started_operation.operation_id,
            &started_reserved,
            may_have_started.clone(),
        )
        .unwrap());

    let mismatched_failure: SpawnState = serde_json::from_value(serde_json::json!({
        "kind": "terminal",
        "result": {
            "kind": "failed",
            "child_id": "resident-child-other",
            "reason": "mismatched child id"
        }
    }))
    .unwrap();
    let cancelled = SpawnState::Terminal {
        result: SpawnResult::Cancelled,
    };
    assert!(!store
        .compare_and_set_state(
            &started_operation.operation_id,
            &may_have_started,
            mismatched_failure,
        )
        .unwrap());
    assert!(!store
        .compare_and_set_state(
            &started_operation.operation_id,
            &may_have_started,
            cancelled,
        )
        .unwrap());
    assert_eq!(
        store.get(&started_operation.operation_id).unwrap().state,
        may_have_started
    );

    let exact_failure: SpawnState = serde_json::from_value(serde_json::json!({
        "kind": "terminal",
        "result": {
            "kind": "failed",
            "child_id": "resident-child-started",
            "reason": "the child exited during launch"
        }
    }))
    .unwrap();
    assert!(store
        .compare_and_set_state(
            &started_operation.operation_id,
            &may_have_started,
            exact_failure,
        )
        .unwrap());
    drop(store);

    let store = SpawnStore::open(&dir).unwrap();
    assert_eq!(
        serde_json::to_value(&store.get(&reserved_operation.operation_id).unwrap().state).unwrap(),
        serde_json::json!({
            "kind": "terminal",
            "result": {
                "kind": "failed",
                "child_id": "resident-child-reserved",
                "reason": "launcher rejected the reserved child"
            }
        })
    );
    assert_eq!(
        serde_json::to_value(&store.get(&started_operation.operation_id).unwrap().state).unwrap(),
        serde_json::json!({
            "kind": "terminal",
            "result": {
                "kind": "failed",
                "child_id": "resident-child-started",
                "reason": "the child exited during launch"
            }
        })
    );
}

#[test]
fn v1_key_and_store_bytes_are_not_parsed_or_migrated() {
    let dir = scratch("reject-v1");
    let (data, _) = SpawnStore::paths_below(&dir);
    std::fs::create_dir_all(data.parent().unwrap()).unwrap();
    let v1_bytes = br#"[{"key":"2932a700f1ad162af441a0ddf9bf2db59f01e9055a0fe8df8b8416ca633bb9f0","state":"awaiting-approval"}]"#;
    std::fs::write(&data, v1_bytes).unwrap();

    assert!(serde_json::from_str::<SpawnKeyV2>(
        "\"2932a700f1ad162af441a0ddf9bf2db59f01e9055a0fe8df8b8416ca633bb9f0\""
    )
    .is_err());
    assert!(SpawnStore::open(&dir).is_err());
    assert_eq!(std::fs::read(data).unwrap(), v1_bytes);
}

#[test]
fn spawn_store_files_remain_owner_only_beneath_control_directory() {
    let dir = scratch("file-modes");
    let (data, lock) = SpawnStore::paths_below(&dir);
    let mut store = SpawnStore::open(&dir).unwrap();
    store
        .insert_or_get(ephemeral_request("file-modes"))
        .unwrap();

    assert_eq!(data.parent(), Some(dir.join("control").as_path()));
    assert_eq!(lock.parent(), Some(dir.join("control").as_path()));
    assert_eq!(
        std::fs::metadata(data.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    for path in [data, lock] {
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "{} must be owner-only",
            path.display()
        );
    }
}

#[test]
fn a_separate_process_cannot_take_the_spawn_store_lock_while_it_is_open() {
    let dir = scratch("cross-process-lock");
    let (_data, lock) = SpawnStore::paths_below(&dir);
    let _store = SpawnStore::open(&dir).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "spawn_store_lock_helper_process", "--nocapture"])
        .env("TUNEL_SPAWN_LOCK_HELPER", &lock)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "lock helper failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn spawn_store_lock_helper_process() {
    let Ok(path) = std::env::var("TUNEL_SPAWN_LOCK_HELPER") else {
        return;
    };
    assert!(
        tunel_cp::lockfile::exclusive(&PathBuf::from(path), false).is_err(),
        "a second process took the held spawn lock"
    );
}

#[test]
fn trace_startup_pruning_does_not_remove_spawn_control_state() {
    let dir = scratch("trace-prune");
    let mut spawn = SpawnStore::open(&dir).unwrap();
    spawn
        .insert_or_get(ephemeral_request("trace-prune"))
        .unwrap();
    drop(spawn);
    let (data, _) = SpawnStore::paths_below(&dir);
    let original = std::fs::read(&data).unwrap();
    let unrelated = dir.join("control").join("unrelated.jsonl");
    std::fs::write(&unrelated, "this state is not a trace channel").unwrap();
    let unrelated_original = std::fs::read(&unrelated).unwrap();

    let trace_store = tunel_cp::store::TraceStore::open(&dir, 8).unwrap();
    trace_store.prune_oversized().unwrap();
    trace_store.close();

    assert_eq!(std::fs::read(data).unwrap(), original);
    assert_eq!(std::fs::read(unrelated).unwrap(), unrelated_original);
}
