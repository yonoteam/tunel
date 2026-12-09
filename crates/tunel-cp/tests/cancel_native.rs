#[path = "support/rebind.rs"]
mod rebind;

use std::io::{BufRead, BufReader, Read};
use std::sync::Arc;
use std::time::Duration;

use proto::frame::{now_ms, Frame, PROTO_V};
use proto::payload::{NativeCapabilities, NativeExecutionScope, NativeState};
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::native::{NativeKey, NativeStore};
use tunel_cp::registry::{
    NativeAdmission, NativeObservation, Registry, ResidentRecord, ResidentState,
};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::scratch_dir;

#[derive(Default)]
struct NoProcessOperations;

impl ResidentLauncher for NoProcessOperations {
    fn launch(&self, _spec: &tunel_cp::launcher::LaunchSpec) -> anyhow::Result<()> {
        panic!("native cancellation cannot launch a process")
    }

    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        panic!("native cancellation cannot stop owner unit {unit}")
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
}

struct Harness {
    _scratch: tempfile::TempDir,
    cfg: CpConfig,
    cp: Arc<Cp>,
    adapter_thread: Option<std::thread::JoinHandle<()>>,
    owner_id: String,
    child_id: String,
    child_key: NativeKey,
}

fn harness(
    store_state: NativeState,
    registry_state: NativeState,
    capabilities: NativeCapabilities,
) -> Harness {
    let scratch = scratch_dir("cancel-native-");
    let builder =
        tunel_cp::testing::CpBuilder::new(scratch.path()).launcher(Arc::new(NoProcessOperations));
    let mut cfg = builder.config();
    cfg.adapter_socket = scratch
        .path()
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .join("adapter.sock");
    std::fs::create_dir_all(scratch.path().join("workspace")).unwrap();

    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let workspace = scratch.path().join("workspace");
    let owner_id = registry
        .reserve(&workspace, |id| ResidentRecord {
            model_id: id.into(),
            unit: tunel_cp::launcher::unit_for(id),
            dir: workspace.clone(),
            mandate_path: workspace.join("mandate.md"),
            session_id: Some("session-a".into()),
            state: ResidentState::Running,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: now_ms(),
            state_since: now_ms(),
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::ClaudeCode,
            last_seen_turn_id: None,
            harness_model: None,
            provider: None,
            name: "owner".into(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
    let child_key = NativeKey {
        execution_owner_id: owner_id.clone(),
        harness_session_id: "session-a".into(),
        native_agent_id: "agent-a".into(),
    };
    NativeStore::open(&cfg.store_dir)
        .unwrap()
        .bind(
            child_key.clone(),
            1,
            NativeExecutionScope::OwnerUnit,
            store_state,
            capabilities,
            now_ms(),
        )
        .unwrap();
    let child_id = registry
        .adopt_native(
            child_key.clone(),
            NativeObservation {
                scope: NativeExecutionScope::OwnerUnit,
                state: registry_state,
                capabilities,
                display_name_hint: Some("child".into()),
                reported_cwd: None,
                new_activation: false,
            },
            |_| NativeAdmission::Allowed,
        )
        .unwrap()
        .0;
    drop(registry);

    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(NoProcessOperations)).unwrap());
    let serving = cp.clone();
    let adapter_thread =
        std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    Harness {
        _scratch: scratch,
        cfg,
        cp,
        adapter_thread: Some(adapter_thread),
        owner_id,
        child_id,
        child_key,
    }
}

fn signed_control(model_id: &str, kind: &str, payload: serde_json::Value) -> proto::link::TunToCp {
    let mut payload = payload;
    payload["action"] = serde_json::Value::String(kind.to_string());
    payload["model_id"] = serde_json::Value::String(model_id.to_string());
    payload["issued_at"] = serde_json::json!(now_ms());
    proto::link::TunToCp::Inbound {
        device_id: "phone-a".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: Some(model_id.into()),
            seq: 0,
            ts: now_ms(),
            kind: kind.into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({
                "payload": payload.to_string(),
                "sig": "verified-upstream"
            })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

fn ack_frames(harness: &Harness, kind: &str) -> Vec<Frame> {
    TraceStore::open(&harness.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter(|frame| frame.kind == kind)
        .collect()
}

fn persisted_native_record(harness: &Harness) -> tunel_cp::native::NativeBindingRecord {
    serde_json::from_value(raw_persisted_native_record(harness)).unwrap()
}

fn raw_persisted_native_record(harness: &Harness) -> serde_json::Value {
    let path = harness.cfg.store_dir.join("control/native.json");
    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).expect("read native store snapshot")).unwrap();
    let id = harness.child_key.stable_id();
    file.get("records")
        .and_then(|records| records.get(id.as_str()))
        .expect("native binding is persisted")
        .clone()
}

fn restart_harness(harness: Harness) -> Harness {
    let Harness {
        _scratch,
        cfg,
        cp,
        mut adapter_thread,
        owner_id,
        child_id,
        child_key,
    } = harness;
    tunel_cp::testing::shutdown(&cp);
    adapter_thread.take().unwrap().join().unwrap();
    drop(cp);

    let cp = rebind::wait(|| {
        rebind::probe(
            &cfg,
            Cp::new(cfg.clone(), Arc::new(NoProcessOperations)).map(Arc::new),
        )
    });
    let serving = cp.clone();
    let adapter_thread =
        std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    Harness {
        _scratch,
        cfg,
        cp,
        adapter_thread: Some(adapter_thread),
        owner_id,
        child_id,
        child_key,
    }
}

fn connect_owner(harness: &Harness) -> BufReader<std::os::unix::net::UnixStream> {
    let stream = tunel_cp::testing::connect_shim(&harness.cp, &harness.owner_id);
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    BufReader::new(stream)
}

fn send_cancel(harness: &Harness, nonce: &str, generation: u64) {
    tunel_cp::testing::deliver(
        &harness.cp,
        signed_control(
            &harness.child_id,
            "cancel_native",
            serde_json::json!({"native_generation":generation,"nonce":nonce}),
        ),
    )
    .unwrap();
}

fn cancel_message(harness: &Harness, nonce: &str, generation: u64) -> proto::link::TunToCp {
    signed_control(
        &harness.child_id,
        "cancel_native",
        serde_json::json!({"native_generation":generation,"nonce":nonce}),
    )
}

#[test]
fn cancellation_dispatches_only_to_the_measured_native_identity_and_acks_pending() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);

    send_cancel(&harness, "cancel-one", 1);
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));

    let mut line = String::new();
    owner.read_line(&mut line).unwrap();
    let command: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(command["op"], "native_command");
    assert_eq!(command["target_model_id"], harness.child_id);
    assert_eq!(
        command["key"]["native_agent_id"],
        harness.child_key.native_agent_id
    );
    assert_eq!(command["generation"], 1);
    assert_eq!(command["command"]["type"], "cancel");
    assert_eq!(command["command"]["nonce"], "cancel-one");

    let acks = ack_frames(&harness, proto::payload::CANCEL_NATIVE_ACK);
    assert_eq!(acks.len(), 1);
    assert_eq!(
        acks[0].body.as_ref().unwrap(),
        &serde_json::json!({
            "model_id": harness.child_id,
            "native_generation": 1,
            "nonce": "cancel-one",
            "result": "pending"
        })
    );
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn fast_terminal_cancellation_ack_is_finalized_once_without_another_shim_command() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);
    send_cancel(&harness, "cancel-fast-terminal", 1);

    let mut line = String::new();
    owner.read_line(&mut line).unwrap();
    let command: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(command["command"]["type"], "cancel");
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));

    assert_eq!(
        ack_frames(&harness, proto::payload::CANCEL_NATIVE_ACK)[0]
            .body
            .as_ref()
            .unwrap()["result"],
        "pending"
    );
    tunel_cp::testing::mark_native_terminal(&harness.cp, &harness.child_id, NativeState::Cancelled)
        .unwrap();
    tunel_cp::testing::reconcile_native_owner_effects(&harness.cp).unwrap();

    let acks = ack_frames(&harness, proto::payload::CANCEL_NATIVE_ACK);
    assert_eq!(
        acks.len(),
        2,
        "the terminal receipt is acknowledged exactly once"
    );
    assert_eq!(
        acks.iter()
            .map(|frame| frame.body.as_ref().unwrap()["result"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["pending", "cancelled"]
    );
    assert!(raw_persisted_native_record(&harness)["cancel_settlement"].is_null());
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    line.clear();
    assert!(owner.read_line(&mut line).is_err() || line.is_empty());
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn duplicate_cancellation_joins_the_pending_generation_without_a_second_command() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);

    send_cancel(&harness, "cancel-first", 1);
    send_cancel(&harness, "cancel-duplicate", 1);
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));

    let mut line = String::new();
    owner.read_line(&mut line).unwrap();
    let command: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(command["command"]["type"], "cancel");
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    line.clear();
    assert!(
        owner.read_line(&mut line).is_err() || line.is_empty(),
        "a duplicate cancellation reached the owner shim: {line}"
    );

    let acks = ack_frames(&harness, proto::payload::CANCEL_NATIVE_ACK);
    assert_eq!(acks.len(), 2);
    let mut results = acks
        .iter()
        .map(|frame| frame.body.as_ref().unwrap().clone())
        .collect::<Vec<_>>();
    results.sort_by(|left, right| left["nonce"].as_str().cmp(&right["nonce"].as_str()));
    assert_eq!(results[0]["nonce"], "cancel-duplicate");
    assert_eq!(results[0]["result"], "pending");
    assert_eq!(results[1]["nonce"], "cancel-first");
    assert_eq!(results[1]["result"], "pending");
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn a_replayed_control_plane_nonce_cannot_dispatch_cancellation_twice() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);

    send_cancel(&harness, "cancel-replay", 1);
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));
    let mut line = String::new();
    owner.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["command"]["type"],
        "cancel"
    );

    send_cancel(&harness, "cancel-replay", 1);
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    line.clear();
    assert!(owner.read_line(&mut line).is_err() || line.is_empty());
    assert_eq!(
        ack_frames(&harness, proto::payload::CANCEL_NATIVE_ACK).len(),
        1,
        "replaying a spent nonce must not create another correlated ack"
    );
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn cancellation_refuses_unmeasured_stale_and_nonrunning_generations_without_dispatch() {
    let cases = [
        (
            NativeState::Running,
            NativeState::Running,
            false,
            1,
            "unsupported",
        ),
        (NativeState::Running, NativeState::Running, true, 2, "stale"),
        (
            NativeState::Discovered,
            NativeState::Discovered,
            false,
            1,
            "unsupported",
        ),
        (
            NativeState::Cancelling,
            NativeState::Cancelling,
            true,
            1,
            "unknown",
        ),
        (
            NativeState::Completed,
            NativeState::Completed,
            true,
            1,
            "completed",
        ),
        (
            NativeState::Cancelled,
            NativeState::Cancelled,
            true,
            1,
            "cancelled",
        ),
        (NativeState::Failed, NativeState::Failed, true, 1, "failed"),
        (
            NativeState::Unknown,
            NativeState::Unknown,
            true,
            1,
            "unknown",
        ),
        (
            NativeState::Detached,
            NativeState::Detached,
            true,
            1,
            "detached",
        ),
    ];

    for (store_state, registry_state, cooperative_cancel, generation, expected) in cases {
        let capabilities = NativeCapabilities {
            cooperative_cancel,
            ..NativeCapabilities::default()
        };
        let harness = harness(store_state, registry_state, capabilities);
        let mut owner = connect_owner(&harness);
        owner
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(75)))
            .unwrap();
        send_cancel(&harness, "cancel-refused", generation);
        assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));

        assert!(
            ack_frames(&harness, proto::payload::CANCEL_NATIVE_ACK)
                .iter()
                .any(|frame| frame.body.as_ref().unwrap()["result"] == expected),
            "expected {expected} for registry={registry_state:?}, store={store_state:?}"
        );
        let mut line = String::new();
        assert!(
            owner.read_line(&mut line).is_err() || line.is_empty(),
            "a refused cancellation reached the owner shim: {line}"
        );
        assert!(raw_persisted_native_record(&harness)["cancel_operation"].is_null());
        tunel_cp::testing::shutdown(&harness.cp);
    }
}

#[test]
fn discovered_native_task_with_measured_cancel_capability_dispatches() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(
        NativeState::Discovered,
        NativeState::Discovered,
        capabilities,
    );
    let mut owner = connect_owner(&harness);

    send_cancel(&harness, "cancel-discovered", 1);
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));

    let mut line = String::new();
    owner.read_line(&mut line).unwrap();
    let command: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(command["command"]["type"], "cancel");
    assert_eq!(command["target_model_id"], harness.child_id);
    assert_eq!(
        ack_frames(&harness, proto::payload::CANCEL_NATIVE_ACK)[0]
            .body
            .as_ref()
            .unwrap()["result"],
        "pending"
    );
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn prepared_cancellation_survives_registry_projection_failure_and_retries_once_after_restart() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);

    let first = tunel_cp::testing::cancel_native_with_fault(
        &harness.cp,
        &harness.child_id,
        1,
        "cancel-prepare-failed",
        tunel_cp::testing::CancelNativeTestFault::RegistryProjection,
    )
    .unwrap();
    assert_eq!(first, "unreachable");
    let prepared = raw_persisted_native_record(&harness);
    assert_eq!(prepared["state"], "running");
    assert_eq!(prepared["cancel_operation"]["phase"], "prepared");
    assert_eq!(
        prepared["cancel_operation"]["nonce"],
        "cancel-prepare-failed"
    );
    assert_eq!(
        Registry::load_or_create(&harness.cfg.registry_path)
            .unwrap()
            .get(&harness.child_id)
            .unwrap()
            .execution
            .native_state,
        Some(NativeState::Running)
    );
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    let mut line = String::new();
    assert!(owner.read_line(&mut line).is_err() || line.is_empty());

    drop(owner);
    let harness = restart_harness(harness);
    let mut owner = connect_owner(&harness);
    send_cancel(&harness, "cancel-recovered", 1);
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));
    line.clear();
    owner.read_line(&mut line).unwrap();
    let command: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(command["command"]["type"], "cancel");
    assert_eq!(command["command"]["nonce"], "cancel-recovered");
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    line.clear();
    assert!(owner.read_line(&mut line).is_err() || line.is_empty());
    let sent = raw_persisted_native_record(&harness);
    assert_eq!(sent["state"], "cancelling");
    assert_eq!(sent["cancel_operation"]["phase"], "sent");
    assert_eq!(sent["cancel_operation"]["nonce"], "cancel-recovered");
    assert_eq!(
        ack_frames(&harness, proto::payload::CANCEL_NATIVE_ACK)[0]
            .body
            .as_ref()
            .unwrap()["result"],
        "pending"
    );
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn write_boundary_failure_remains_explicitly_ambiguous_and_is_not_retried_after_restart() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);

    let result = tunel_cp::testing::cancel_native_with_fault(
        &harness.cp,
        &harness.child_id,
        1,
        "cancel-write-entered",
        tunel_cp::testing::CancelNativeTestFault::AfterWriteEntered,
    )
    .unwrap();
    assert_eq!(result, "pending");
    let ambiguous = raw_persisted_native_record(&harness);
    assert_eq!(ambiguous["state"], "cancelling");
    assert_eq!(
        ambiguous["cancel_operation"]["phase"],
        "write_may_have_started"
    );
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    let mut line = String::new();
    assert!(owner.read_line(&mut line).is_err() || line.is_empty());
    drop(owner);

    let harness = restart_harness(harness);
    let mut owner = connect_owner(&harness);
    send_cancel(&harness, "cancel-after-restart", 1);
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    line.clear();
    assert!(owner.read_line(&mut line).is_err() || line.is_empty());
    assert_eq!(
        ack_frames(&harness, proto::payload::CANCEL_NATIVE_ACK)[0]
            .body
            .as_ref()
            .unwrap()["result"],
        "pending"
    );
    let still_ambiguous = raw_persisted_native_record(&harness);
    assert_eq!(
        still_ambiguous["cancel_operation"]["phase"],
        "write_may_have_started"
    );
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn partial_cancel_write_is_not_retried_as_a_second_command() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);

    let result = tunel_cp::testing::cancel_native_with_fault(
        &harness.cp,
        &harness.child_id,
        1,
        "cancel-partial-write",
        tunel_cp::testing::CancelNativeTestFault::PartialWrite,
    )
    .unwrap();
    assert_eq!(result, "pending");
    let mut prefix = [0; 12];
    owner.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix[..7], b"{\"op\":\"");
    assert_eq!(
        raw_persisted_native_record(&harness)["cancel_operation"]["phase"],
        "write_may_have_started"
    );

    drop(owner);
    let harness = restart_harness(harness);
    let mut owner = connect_owner(&harness);
    send_cancel(&harness, "cancel-after-partial", 1);
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    let mut line = String::new();
    assert!(owner.read_line(&mut line).is_err() || line.is_empty());
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn immediate_terminal_cancel_outcome_is_not_regressed_by_sent_bookkeeping() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);

    let result = tunel_cp::testing::cancel_native_with_fault(
        &harness.cp,
        &harness.child_id,
        1,
        "cancel-fast-outcome",
        tunel_cp::testing::CancelNativeTestFault::CancelledImmediately,
    )
    .unwrap();
    assert_eq!(result, "cancelled");
    let mut line = String::new();
    owner.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["command"]["type"],
        "cancel"
    );
    assert_eq!(
        persisted_native_record(&harness).state,
        NativeState::Cancelled
    );
    assert_eq!(
        Registry::load_or_create(&harness.cfg.registry_path)
            .unwrap()
            .get(&harness.child_id)
            .unwrap()
            .execution
            .native_state,
        Some(NativeState::Cancelled)
    );
    assert!(raw_persisted_native_record(&harness)["cancel_operation"].is_null());
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn a_replaced_owner_lease_does_not_mark_the_native_generation_cancelling() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let _old_owner = connect_owner(&harness);
    let cp = harness.cp.clone();
    let owner_id = harness.owner_id.clone();
    let mut replacement = None;

    let outcome = tunel_cp::testing::cancel_native_before_final_check(
        &harness.cp,
        &harness.child_id,
        1,
        "cancel-replaced-owner",
        || {
            replacement = Some(tunel_cp::testing::connect_shim(&cp, &owner_id));
        },
    )
    .unwrap();
    assert_eq!(outcome, "unreachable");

    let registry = Registry::load_or_create(&harness.cfg.registry_path).unwrap();
    assert_eq!(
        registry
            .get(&harness.child_id)
            .unwrap()
            .execution
            .native_state,
        Some(NativeState::Running)
    );
    assert_eq!(
        persisted_native_record(&harness).state,
        NativeState::Running
    );
    assert!(raw_persisted_native_record(&harness)["cancel_operation"].is_null());
    let replacement = replacement.unwrap();
    replacement
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    let mut reader = BufReader::new(replacement);
    let mut line = String::new();
    assert!(reader.read_line(&mut line).is_err() || line.is_empty());
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn a_new_native_generation_before_dispatch_is_refused_as_stale() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    let cp = harness.cp.clone();
    let child_id = harness.child_id.clone();

    let outcome = tunel_cp::testing::cancel_native_before_final_check(
        &harness.cp,
        &harness.child_id,
        1,
        "cancel-stale-race",
        || tunel_cp::testing::advance_native_generation(&cp, &child_id).unwrap(),
    )
    .unwrap();
    assert_eq!(outcome, "stale");
    let current = persisted_native_record(&harness);
    assert_eq!(current.generation, 2);
    assert_eq!(current.state, NativeState::Running);
    assert!(raw_persisted_native_record(&harness)["cancel_operation"].is_null());
    let mut line = String::new();
    assert!(owner.read_line(&mut line).is_err() || line.is_empty());
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn a_hard_stop_sent_to_a_native_id_does_not_stop_its_owner() {
    let capabilities = NativeCapabilities::default();
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);
    owner
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(75)))
        .unwrap();
    let mut payload = serde_json::json!({"mode":"stop","nonce":"stop-native"});
    payload["action"] = serde_json::json!("stop");
    payload["model_id"] = serde_json::json!(harness.child_id);
    payload["issued_at"] = serde_json::json!(now_ms());
    tunel_cp::testing::deliver(
        &harness.cp,
        proto::link::TunToCp::Inbound {
            device_id: "phone-a".into(),
            frame: Frame {
                v: PROTO_V,
                channel: "control".into(),
                model_id: Some(harness.child_id.clone()),
                seq: 0,
                ts: now_ms(),
                kind: "stop".into(),
                content_type: "application/json".into(),
                body: Some(serde_json::json!({
                    "payload": payload.to_string(),
                    "sig": "verified-upstream"
                })),
                blob_ref: None,
                part: None,
                parts: None,
            },
        },
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));

    let mut line = String::new();
    assert!(
        owner.read_line(&mut line).is_err() || line.is_empty(),
        "hard stop for a native id was widened to its owner: {line}"
    );
    let ack = TraceStore::open(&harness.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .find(|frame| frame.kind == proto::payload::STOP_ACK)
        .unwrap();
    assert_eq!(ack.body.as_ref().unwrap()["result"], "failed");
    assert!(Registry::load_or_create(&harness.cfg.registry_path)
        .unwrap()
        .get(&harness.owner_id)
        .is_some());
    tunel_cp::testing::shutdown(&harness.cp);
}

#[test]
fn cancellation_and_retirement_racing_never_retires_an_active_generation() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);
    let barrier = Arc::new(std::sync::Barrier::new(3));

    let forget_cp = harness.cp.clone();
    let forget_id = harness.child_id.clone();
    let forget_barrier = barrier.clone();
    let forget = std::thread::spawn(move || {
        forget_barrier.wait();
        tunel_cp::testing::forget_resident(&forget_cp, &forget_id).unwrap()
    });

    let cancel_cp = harness.cp.clone();
    let cancel = cancel_message(&harness, "cancel-race", 1);
    let cancel_barrier = barrier.clone();
    let deliver = std::thread::spawn(move || {
        cancel_barrier.wait();
        tunel_cp::testing::deliver(&cancel_cp, cancel).unwrap();
    });
    barrier.wait();
    let forget_result = forget.join().unwrap();
    deliver.join().unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&harness.cp));

    assert!(matches!(forget_result, "running" | "cancelling"));
    assert!(Registry::load_or_create(&harness.cfg.registry_path)
        .unwrap()
        .get(&harness.child_id)
        .is_some());
    let registry_state = Registry::load_or_create(&harness.cfg.registry_path)
        .unwrap()
        .get(&harness.child_id)
        .unwrap()
        .execution
        .native_state;
    assert_eq!(registry_state, Some(NativeState::Cancelling));
    let mut line = String::new();
    owner.read_line(&mut line).unwrap();
    let command: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(command["command"]["type"], "cancel");
    tunel_cp::testing::shutdown(&harness.cp);
    drop(owner);
    drop(harness.cp);
    let native = NativeStore::open(&harness.cfg.store_dir).unwrap();
    let (_, record) = native.lookup(&harness.child_key);
    assert_eq!(record.unwrap().state, NativeState::Cancelling);
}

/// Two owners share nothing but the native projection gate. One owner's
/// cancellation is held inside its socket write, as it would be behind an
/// owner that has stopped reading, and the other owner's new child must still
/// be projected before that write is released.
#[test]
fn a_cancellation_held_in_its_write_does_not_delay_another_owners_child() {
    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let harness = harness(NativeState::Running, NativeState::Running, capabilities);
    let mut owner = connect_owner(&harness);

    let workspace = harness.cfg.registry_path.parent().unwrap().join("other");
    std::fs::create_dir_all(&workspace).unwrap();
    let other_owner = {
        let mut registry = Registry::load_or_create(&harness.cfg.registry_path).unwrap();
        let template = registry.get(&harness.owner_id).unwrap().clone();
        registry
            .reserve(&workspace, |id| {
                let mut record = template.clone();
                record.model_id = id.into();
                record.unit = tunel_cp::launcher::unit_for(id);
                record.dir = workspace.clone();
                record.mandate_path = workspace.join("mandate.md");
                record.session_id = Some("session-b".into());
                record.name = "other owner".into();
                record.execution = Default::default();
                record
            })
            .unwrap()
    };
    let _other_shim = tunel_cp::testing::connect_shim(&harness.cp, &other_owner);
    let other_child = NativeKey {
        execution_owner_id: other_owner.clone(),
        harness_session_id: "session-b".into(),
        native_agent_id: "agent-b".into(),
    }
    .stable_id();

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let cancelling = {
        let cp = harness.cp.clone();
        let child_id = harness.child_id.clone();
        std::thread::spawn(move || {
            tunel_cp::testing::cancel_native_with_write_held(&cp, &child_id, 1, "held", move || {
                entered_tx.send(()).unwrap();
                // A closed channel ends the hold too, so a failing test
                // cannot leave this thread waiting.
                let _ = release_rx.recv();
            })
        })
    };
    proto::testing::wait("the cancellation to enter its socket write", || {
        Ok(entered_rx.try_recv().ok())
    });

    let projecting = {
        let cp = harness.cp.clone();
        let owner = other_owner.clone();
        std::thread::spawn(move || {
            tunel_cp::testing::deliver_registered_shim_message(
                &cp,
                tunel_cp::adapter::ShimToCp::NativeEvent {
                    model_id: owner,
                    envelope: tunel_cp::native::NativeEventEnvelope {
                        harness_session_id: "session-b".into(),
                        native_agent_id: "agent-b".into(),
                        native_generation: None,
                        source_cursor: 1,
                        event: tunel_cp::native::NativeEventKind::Child {
                            parent: None,
                            label: Some("other child".into()),
                            name: Some("other child".into()),
                            state: NativeState::Running,
                        },
                    },
                },
            )
        })
    };
    proto::testing::wait(
        "the other owner's child to be projected while the cancellation write is held",
        || {
            Ok(
                tunel_cp::testing::resident_record(&harness.cp, &other_child)
                    .map_err(|error| error.to_string())?
                    .map(|_| ()),
            )
        },
    );
    projecting.join().unwrap().unwrap();

    release_tx.send(()).unwrap();
    assert_eq!(cancelling.join().unwrap().unwrap(), "pending");
    let mut line = String::new();
    owner.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["command"]["nonce"],
        "held"
    );
    let operation = persisted_native_record(&harness).cancel_operation.unwrap();
    assert_eq!(operation.phase, tunel_cp::native::NativeCancelPhase::Sent);
    tunel_cp::testing::shutdown(&harness.cp);
}
