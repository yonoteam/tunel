use std::sync::Arc;

use proto::frame::{now_ms, Frame, PROTO_V};
use proto::payload::{NativeCapabilities, NativeExecutionScope, NativeState};
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::native::{NativeEventEnvelope, NativeEventKind, NativeKey, NativeStore};
use tunel_cp::registry::{
    NativeAdmission, NativeObservation, Registry, ResidentRecord, ResidentState,
};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::scratch_dir;

#[derive(Default)]
struct NoProcessOperations;

impl ResidentLauncher for NoProcessOperations {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        panic!("native retirement cannot launch a process")
    }

    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        panic!("native retirement cannot stop owner unit {unit}")
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }

    fn liveness(&self, unit: &str) -> Liveness {
        panic!("native retirement cannot probe owner unit {unit}")
    }
}

struct Fixture {
    _scratch: tempfile::TempDir,
    cfg: CpConfig,
    cp: Arc<Cp>,
    owner_id: String,
    child_id: String,
    key: NativeKey,
}

fn config(scratch: &tempfile::TempDir) -> CpConfig {
    let builder =
        tunel_cp::testing::CpBuilder::new(scratch.path()).launcher(Arc::new(NoProcessOperations));
    let mut cfg = builder.config();
    cfg.adapter_socket = scratch
        .path()
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .join("adapter.sock");
    cfg
}

fn singleton_is_contended(cfg: &CpConfig, error: &anyhow::Error) -> bool {
    // The lock and singleton wrappers flatten the I/O error into text. Match
    // the entire socket/pidfile-specific EWOULDBLOCK refusal, not its shared
    // prefix, which also wraps permission and malformed-path failures.
    error.to_string() == format!(
        "another tunel-cp daemon already owns {} (could not lock {}: {}); refusing to start a second one",
        cfg.adapter_socket.display(),
        proto::lockfile::sibling(&cfg.adapter_socket, ".pid").display(),
        std::io::Error::from_raw_os_error(libc::EWOULDBLOCK),
    )
}

fn restart_probe(cfg: &CpConfig) -> Result<Option<Cp>, String> {
    match Cp::new(cfg.clone(), Arc::new(NoProcessOperations)) {
        Ok(cp) => Ok(Some(cp)),
        Err(error) if singleton_is_contended(cfg, &error) => Ok(None),
        Err(error) => Err(format!("{error:#}")),
    }
}

#[test]
fn restart_probe_propagates_non_contention_singleton_errors() {
    let invalid = scratch_dir("native-retirement-");
    let invalid_cfg = config(&invalid);
    // A directory at the pidfile is a real singleton-open error, wrapped by
    // exactly the same "already owns" prefix as a contended flock.
    std::fs::create_dir_all(proto::lockfile::sibling(
        &invalid_cfg.adapter_socket,
        ".pid",
    ))
    .unwrap();
    assert!(
        restart_probe(&invalid_cfg).is_err(),
        "a non-contention singleton-open error must fail immediately, never retry"
    );

    let held = scratch_dir("native-retirement-");
    let held_cfg = config(&held);
    let _claim = proto::lockfile::exclusive(
        &proto::lockfile::sibling(&held_cfg.adapter_socket, ".pid"),
        false,
    )
    .unwrap();
    let error = match Cp::new(held_cfg.clone(), Arc::new(NoProcessOperations)) {
        Ok(_) => panic!("a held singleton must refuse startup"),
        Err(error) => error,
    };
    assert!(singleton_is_contended(&held_cfg, &error));
    assert!(
        !singleton_is_contended(&invalid_cfg, &error),
        "another socket's contention is not the expected fixture restart"
    );
    assert!(matches!(restart_probe(&held_cfg), Ok(None)));
}

fn fixture(state: NativeState, scope: NativeExecutionScope) -> Fixture {
    let scratch = scratch_dir("native-retirement-");
    let cfg = config(&scratch);
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("sentinel.txt"), "owner work survives").unwrap();

    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let owner_id = registry
        .reserve(&workspace, |id| ResidentRecord {
            model_id: id.into(),
            unit: tunel_cp::launcher::unit_for(id),
            dir: workspace.clone(),
            mandate_path: workspace.join("mandate.md"),
            session_id: Some("owner-session".into()),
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
                coordinator: true,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
    let key = NativeKey {
        execution_owner_id: owner_id.clone(),
        harness_session_id: "owner-session".into(),
        native_agent_id: "native-agent".into(),
    };
    let capabilities = NativeCapabilities::default();
    NativeStore::open(&cfg.store_dir)
        .unwrap()
        .bind(key.clone(), 1, scope, state, capabilities, now_ms())
        .unwrap();
    let child_id = registry
        .adopt_native(
            key.clone(),
            NativeObservation {
                scope,
                state,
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
    Fixture {
        _scratch: scratch,
        cfg,
        cp,
        owner_id,
        child_id,
        key,
    }
}

fn terminal_retirement_table() -> [(NativeState, &'static str); 8] {
    [
        (NativeState::Discovered, "discovered"),
        (NativeState::Running, "running"),
        (NativeState::Cancelling, "cancelling"),
        (NativeState::Completed, "forgotten"),
        (NativeState::Cancelled, "forgotten"),
        (NativeState::Failed, "forgotten"),
        (NativeState::Unknown, "unknown"),
        (NativeState::Detached, "forgotten"),
    ]
}

fn signed_forget_many(model_ids: &[&str], nonce: &str) -> proto::link::TunToCp {
    let payload = serde_json::json!({
        "action":"forget_many",
        "model_ids":model_ids,
        "nonce":nonce,
        "issued_at":now_ms()
    });
    proto::link::TunToCp::Inbound {
        device_id: "phone".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: None,
            seq: 0,
            ts: now_ms(),
            kind: "forget_many".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({
                "payload":payload.to_string(),
                "sig":"verified-upstream"
            })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

#[test]
fn native_retirement_uses_the_exact_state_table_and_never_touches_owner_or_workspace() {
    for scope in [
        NativeExecutionScope::OwnerUnit,
        NativeExecutionScope::Remote,
        NativeExecutionScope::Unknown,
    ] {
        for (state, expected) in terminal_retirement_table() {
            let fixture = fixture(state, scope);
            tunel_cp::testing::record_trace(
                &fixture.cp,
                &fixture.child_id,
                serde_json::json!({"type":"assistant","text":"native result"}),
            )
            .unwrap();
            let result =
                tunel_cp::testing::forget_resident(&fixture.cp, &fixture.child_id).unwrap();
            assert_eq!(result, expected, "state {state:?}, scope {scope:?}");

            let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
            assert!(registry.get(&fixture.owner_id).is_some(), "owner removed");
            assert_eq!(
                std::fs::read_to_string(fixture._scratch.path().join("workspace/sentinel.txt"))
                    .unwrap(),
                "owner work survives"
            );
            if expected == "forgotten" {
                assert!(registry.get(&fixture.child_id).is_none());
                assert!(!TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
                    .unwrap()
                    .channel_path(&format!("trace/{}", fixture.child_id))
                    .exists());
            } else {
                assert!(registry.get(&fixture.child_id).is_some());
                assert!(TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
                    .unwrap()
                    .channel_path(&format!("trace/{}", fixture.child_id))
                    .exists());
            }
            tunel_cp::testing::shutdown(&fixture.cp);
        }
    }
}

#[test]
fn native_tombstone_blocks_late_events_and_duplicate_retirement_is_idempotent() {
    let fixture = fixture(NativeState::Completed, NativeExecutionScope::Remote);
    let _owner = tunel_cp::testing::connect_shim(&fixture.cp, &fixture.owner_id);
    assert_eq!(
        tunel_cp::testing::forget_resident(&fixture.cp, &fixture.child_id).unwrap(),
        "forgotten"
    );
    assert_eq!(
        tunel_cp::testing::forget_resident(&fixture.cp, &fixture.child_id).unwrap(),
        "forgotten"
    );

    let late = NativeEventEnvelope {
        harness_session_id: fixture.key.harness_session_id.clone(),
        native_agent_id: fixture.key.native_agent_id.clone(),
        native_generation: Some(1),
        source_cursor: 2,
        event: NativeEventKind::Child {
            parent: None,
            label: None,
            name: None,
            state: NativeState::Running,
        },
    };
    assert!(tunel_cp::testing::validate_current_native_envelope(
        &fixture.cp,
        &fixture.owner_id,
        &late
    )
    .is_err());
    assert!(Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get(&fixture.owner_id)
        .is_some());
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn native_retirement_revalidates_generation_store_agreement_and_children_after_admission() {
    use std::sync::{mpsc, Barrier};

    for expected in ["stale", "unknown", "has-children"] {
        let fixture = fixture(NativeState::Completed, NativeExecutionScope::Remote);
        let (selected_tx, selected_rx) = mpsc::channel();
        let release = Arc::new(Barrier::new(2));
        let hook_release = release.clone();
        tunel_cp::testing::pause_before_retirement_admission_for_test(
            &fixture.cp,
            Arc::new(move |_| {
                selected_tx.send(()).unwrap();
                hook_release.wait();
            }),
        );
        let forgetting_cp = fixture.cp.clone();
        let child_id = fixture.child_id.clone();
        let forgetting = std::thread::spawn(move || {
            tunel_cp::testing::forget_resident(&forgetting_cp, &child_id)
        });
        proto::testing::wait(
            "native forget before admission and revalidation",
            || match selected_rx.try_recv() {
                Ok(()) => Ok(Some(())),
                Err(mpsc::TryRecvError::Empty) => Ok(None),
                Err(error) => Err(error.to_string()),
            },
        );
        let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
        let mut changed = registry.get(&fixture.child_id).unwrap().clone();
        match expected {
            "stale" => changed.execution.native_generation += 1,
            "unknown" => changed.execution.native_state = Some(NativeState::Unknown),
            "has-children" => {
                changed.model_id = "new-grandchild".into();
                changed.parent_id = Some(fixture.child_id.clone());
                changed.execution = Default::default();
            }
            _ => unreachable!(),
        }
        registry.insert(changed).unwrap();
        drop(registry);
        release.wait();
        assert_eq!(forgetting.join().unwrap().unwrap(), expected);
        assert!(Registry::load_or_create(&fixture.cfg.registry_path)
            .unwrap()
            .get(&fixture.child_id)
            .is_some());
        assert!(
            !tunel_cp::retirement::RetirementStore::path_under_store(&fixture.cfg.store_dir)
                .exists(),
            "{expected} must refuse before writing a retirement tombstone"
        );
        tunel_cp::testing::shutdown(&fixture.cp);
    }
}

#[test]
fn a_native_child_with_its_own_descendant_is_not_retireable() {
    let fixture = fixture(NativeState::Completed, NativeExecutionScope::OwnerUnit);
    let grandchild_dir = fixture._scratch.path().join("workspace/grandchild");
    std::fs::create_dir_all(&grandchild_dir).unwrap();
    let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: "grandchild".into(),
            unit: tunel_cp::launcher::unit_for("grandchild"),
            dir: grandchild_dir.clone(),
            mandate_path: grandchild_dir.join("mandate.md"),
            session_id: None,
            state: ResidentState::Stopped,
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
            name: "grandchild".into(),
            parent_id: Some(fixture.child_id.clone()),
            origin: proto::payload::ResidentOrigin::TunelSpawned,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
    drop(registry);

    assert_eq!(
        tunel_cp::testing::forget_resident(&fixture.cp, &fixture.child_id).unwrap(),
        "has-children"
    );
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    assert!(registry.get(&fixture.child_id).is_some());
    assert!(registry.get("grandchild").is_some());
    tunel_cp::testing::shutdown(&fixture.cp);
}

fn stop_owner(fixture: &Fixture) {
    let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let mut owner = registry.get(&fixture.owner_id).unwrap().clone();
    owner.state = ResidentState::Stopped;
    owner.state_since = now_ms();
    registry.insert(owner).unwrap();
}

fn forget_many_results(fixture: &Fixture, ids: &[&str], nonce: &str) -> serde_json::Value {
    tunel_cp::testing::deliver(&fixture.cp, signed_forget_many(ids, nonce)).unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&fixture.cp));
    TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .find(|frame| frame.kind == proto::payload::FORGET_MANY_ACK)
        .unwrap()
        .body
        .unwrap()["results"]
        .clone()
}

#[test]
fn a_wide_native_sibling_batch_persists_one_tombstone_snapshot() {
    let scratch = scratch_dir("native-retirement-batch-");
    let cfg = config(&scratch);
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let owner_id = registry
        .reserve(&workspace, |id| ResidentRecord {
            model_id: id.into(),
            unit: tunel_cp::launcher::unit_for(id),
            dir: workspace.clone(),
            mandate_path: workspace.join("mandate.md"),
            session_id: Some("owner-session".into()),
            state: ResidentState::Stopped,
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
                coordinator: true,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
    let store = NativeStore::open(&cfg.store_dir).unwrap();
    let capabilities = NativeCapabilities::default();
    let mut child_ids = Vec::new();
    for native_agent_id in ["native-a", "native-b", "native-c"] {
        let key = NativeKey {
            execution_owner_id: owner_id.clone(),
            harness_session_id: "owner-session".into(),
            native_agent_id: native_agent_id.into(),
        };
        store
            .bind(
                key.clone(),
                1,
                NativeExecutionScope::OwnerUnit,
                NativeState::Completed,
                capabilities,
                now_ms(),
            )
            .unwrap();
        child_ids.push(
            registry
                .adopt_native(
                    key,
                    NativeObservation {
                        scope: NativeExecutionScope::OwnerUnit,
                        state: NativeState::Completed,
                        capabilities,
                        display_name_hint: None,
                        reported_cwd: None,
                        new_activation: false,
                    },
                    |_| NativeAdmission::Allowed,
                )
                .unwrap()
                .0,
        );
    }
    drop(store);
    drop(registry);
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(NoProcessOperations)).unwrap());
    let ids = child_ids.iter().map(String::as_str).collect::<Vec<_>>();

    assert_eq!(tunel_cp::testing::native_store_save_count(&cp), 0);
    let results = {
        tunel_cp::testing::deliver(&cp, signed_forget_many(&ids, "wide-native-batch")).unwrap();
        assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
        TraceStore::open(&cfg.store_dir, u64::MAX)
            .unwrap()
            .range("control", 0, u64::MAX)
            .unwrap()
            .into_iter()
            .find(|frame| frame.kind == proto::payload::FORGET_MANY_ACK)
            .unwrap()
            .body
            .unwrap()["results"]
            .as_array()
            .unwrap()
            .clone()
    };

    assert_eq!(results.len(), child_ids.len());
    assert!(results.iter().all(|result| result["result"] == "forgotten"));
    assert_eq!(
        tunel_cp::testing::native_store_save_count(&cp),
        1,
        "one signed sibling batch must replace native.json once, not once per id"
    );
    tunel_cp::testing::shutdown(&cp);
}

/// The shape the operator could not clear: a stopped owner whose native
/// children read `detached` with an unknown scope, sent owner first.
#[test]
fn one_request_retires_a_stopped_owner_named_before_its_detached_native_child() {
    let fixture = fixture(NativeState::Detached, NativeExecutionScope::Unknown);
    stop_owner(&fixture);
    for id in [fixture.owner_id.as_str(), fixture.child_id.as_str()] {
        tunel_cp::testing::record_trace(&fixture.cp, id, serde_json::json!({"type":"assistant"}))
            .unwrap();
    }

    let results = forget_many_results(
        &fixture,
        &[fixture.owner_id.as_str(), fixture.child_id.as_str()],
        "stopped-tree",
    );

    assert_eq!(
        results,
        serde_json::json!([
            {"model_id":fixture.owner_id,"result":"forgotten"},
            {"model_id":fixture.child_id,"result":"forgotten"}
        ])
    );
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    assert!(registry.get(&fixture.owner_id).is_none());
    assert!(registry.get(&fixture.child_id).is_none());
    assert_eq!(
        std::fs::read_to_string(fixture._scratch.path().join("workspace/sentinel.txt")).unwrap(),
        "owner work survives"
    );
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn a_non_retireable_native_child_keeps_its_stopped_owner() {
    let fixture = fixture(NativeState::Unknown, NativeExecutionScope::Unknown);
    stop_owner(&fixture);

    let results = forget_many_results(
        &fixture,
        &[fixture.owner_id.as_str(), fixture.child_id.as_str()],
        "unknown-child",
    );

    assert_eq!(
        results,
        serde_json::json!([
            {"model_id":fixture.owner_id,"result":"has-children"},
            {"model_id":fixture.child_id,"result":"unknown"}
        ])
    );
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    assert!(registry.get(&fixture.owner_id).is_some());
    assert!(registry.get(&fixture.child_id).is_some());
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn bulk_retirement_preserves_request_order_across_native_and_independent_results() {
    let fixture = fixture(NativeState::Completed, NativeExecutionScope::OwnerUnit);
    let top_dir = fixture._scratch.path().join("top-level");
    std::fs::create_dir_all(&top_dir).unwrap();
    let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: "top-level".into(),
            unit: tunel_cp::launcher::unit_for("top-level"),
            dir: top_dir.clone(),
            mandate_path: top_dir.join("mandate.md"),
            session_id: None,
            state: ResidentState::Stopped,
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
            name: "top-level".into(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
    drop(registry);
    for id in [
        fixture.owner_id.as_str(),
        fixture.child_id.as_str(),
        "top-level",
    ] {
        tunel_cp::testing::record_trace(&fixture.cp, id, serde_json::json!({"type":"assistant"}))
            .unwrap();
    }
    let ids = [
        fixture.child_id.as_str(),
        fixture.owner_id.as_str(),
        "top-level",
        fixture.child_id.as_str(),
    ];
    tunel_cp::testing::deliver(&fixture.cp, signed_forget_many(&ids, "mixed-bulk")).unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&fixture.cp));
    let ack = TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .find(|frame| frame.kind == proto::payload::FORGET_MANY_ACK)
        .unwrap();
    assert_eq!(
        ack.body.as_ref().unwrap(),
        &serde_json::json!({
            "nonce":"mixed-bulk",
            "results":[
                {"model_id":fixture.child_id,"result":"forgotten"},
                {"model_id":fixture.owner_id,"result":"running"},
                {"model_id":"top-level","result":"forgotten"}
            ]
        })
    );
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    assert!(registry.get(&fixture.owner_id).is_some());
    assert!(registry.get(&fixture.child_id).is_none());
    assert!(registry.get("top-level").is_none());
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn native_retirement_recovers_pending_phase_with_connected_owner_without_redispatch() {
    use std::io::Read as _;
    let scratch = scratch_dir("native-retirement-");
    let cfg = config(&scratch);
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let owner_id = registry
        .reserve(&workspace, |id| ResidentRecord {
            model_id: id.into(),
            unit: tunel_cp::launcher::unit_for(id),
            dir: workspace.clone(),
            mandate_path: workspace.join("mandate.md"),
            session_id: Some("owner-session".into()),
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
                coordinator: true,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
    let key = NativeKey {
        execution_owner_id: owner_id.clone(),
        harness_session_id: "owner-session".into(),
        native_agent_id: "message-recipient".into(),
    };
    let scope = NativeExecutionScope::OwnerUnit;
    let state = NativeState::Completed;
    let capabilities = NativeCapabilities::default();
    NativeStore::open(&cfg.store_dir)
        .unwrap()
        .bind(key.clone(), 1, scope, state, capabilities, now_ms())
        .unwrap();
    let child_id = registry
        .adopt_native(
            key,
            NativeObservation {
                scope,
                state,
                capabilities,
                display_name_hint: Some("recipient".into()),
                reported_cwd: None,
                new_activation: false,
            },
            |_| NativeAdmission::Allowed,
        )
        .unwrap()
        .0;
    drop(registry);

    let mut journal = tunel_cp::message_journal::MessageJournal::open(&cfg.store_dir).unwrap();
    let message = journal
        .append_pending(tunel_cp::message_journal::MessageDraft {
            exchange_id: "native-retirement-exchange".into(),
            sender_id: owner_id.clone(),
            sender_name: "owner".into(),
            recipient_id: child_id.clone(),
            recipient_name: "recipient".into(),
            direction: tunel_cp::message_journal::MessageDirection::CoordinatorToResident,
            created_at_ms: now_ms(),
            text: "message awaiting child".into(),
            native_context: None,
        })
        .unwrap();
    drop(journal);

    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(NoProcessOperations)).unwrap());
    tunel_cp::testing::record_trace(&cp, &owner_id, serde_json::json!({"type":"assistant"}))
        .unwrap();
    tunel_cp::testing::record_trace(&cp, &child_id, serde_json::json!({"type":"assistant"}))
        .unwrap();
    let mut owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    tunel_cp::testing::inject_coordinator_fault(
        &cp,
        tunel_cp::testing::CoordinatorFault::AfterRetirementControlRetired,
    );
    assert!(tunel_cp::testing::forget_resident(&cp, &child_id).is_err());
    let phase: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tunel_cp::retirement::RetirementStore::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(phase["retirements"][0]["phase"], "ControlRetired");
    assert!(Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .get(&child_id)
        .is_some());
    let trace = TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    assert!(trace.channel_path(&format!("trace/{child_id}")).exists());
    assert!(!trace
        .range(&format!("trace/{owner_id}"), 0, u64::MAX)
        .unwrap()
        .iter()
        .any(
            |frame| frame.body.as_ref().is_some_and(|body| body["message_id"]
                == message.message_id
                && body["stage"] == "unknown")
        ));

    // Keep the surviving route connected across the actual pending-phase
    // recovery. A replay here is observable on this socket, not only in the
    // journal after a constructor has already finished recovering.
    for _ in 0..2 {
        tunel_cp::testing::reconcile_retirements(&cp).unwrap();
        tunel_cp::testing::reconcile_coordinator_messages(&cp).unwrap();
        owner_shim.set_nonblocking(true).unwrap();
        assert!(
            matches!(owner_shim.read(&mut [0; 1024]), Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock),
            "pending retirement recovery redispatched message text to the surviving owner"
        );
    }
    let completed: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tunel_cp::retirement::RetirementStore::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(completed["retirements"][0]["phase"], "Forgotten");
    assert!(Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .get(&child_id)
        .is_none());
    let trace = TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    assert!(!trace.channel_path(&format!("trace/{child_id}")).exists());
    let owner_trace = trace
        .range(&format!("trace/{owner_id}"), 0, u64::MAX)
        .unwrap();
    assert_eq!(
        owner_trace
            .iter()
            .filter(|frame| frame.body.as_ref().is_some_and(|body| {
                body["subtype"] == "coordinator_message"
                    && body["message_id"] == message.message_id
                    && body["stage"] == "unknown"
            }))
            .count(),
        1
    );
    let exchange = serde_json::from_slice::<serde_json::Value>(
        &std::fs::read(tunel_cp::exchange::ExchangeRegistry::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(exchange["forgotten_participants"]
        .as_array()
        .unwrap()
        .iter()
        .any(|participant| participant == &child_id));
    let journal = serde_json::from_slice::<serde_json::Value>(
        &std::fs::read(tunel_cp::message_journal::MessageJournal::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(journal["messages"][0]["outcome"], "unknown");
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn native_retirement_recovers_after_each_existing_control_and_trace_crash_hook() {
    for fault in [
        tunel_cp::testing::CoordinatorFault::AfterRetirementControlRetired,
        tunel_cp::testing::CoordinatorFault::AfterRetirementTraceDeletion,
    ] {
        let fixture = fixture(NativeState::Completed, NativeExecutionScope::Unknown);
        tunel_cp::testing::record_trace(
            &fixture.cp,
            &fixture.child_id,
            serde_json::json!({"type":"assistant"}),
        )
        .unwrap();
        tunel_cp::testing::inject_coordinator_fault(&fixture.cp, fault);
        assert!(tunel_cp::testing::forget_resident(&fixture.cp, &fixture.child_id).is_err());
        assert!(Registry::load_or_create(&fixture.cfg.registry_path)
            .unwrap()
            .get(&fixture.owner_id)
            .is_some());
        tunel_cp::testing::shutdown(&fixture.cp);
        drop(fixture.cp);

        let recovered =
            Arc::new(Cp::new(fixture.cfg.clone(), Arc::new(NoProcessOperations)).unwrap());
        assert!(Registry::load_or_create(&fixture.cfg.registry_path)
            .unwrap()
            .get(&fixture.owner_id)
            .is_some());
        assert!(Registry::load_or_create(&fixture.cfg.registry_path)
            .unwrap()
            .get(&fixture.child_id)
            .is_none());
        let retirements = serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(tunel_cp::retirement::RetirementStore::path_under_store(
                &fixture.cfg.store_dir,
            ))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(retirements["retirements"][0]["phase"], "Forgotten");
        tunel_cp::testing::shutdown(&recovered);
    }
}

#[test]
fn startup_finishes_every_persisted_retirement_phase_without_redispatch_or_owner_changes() {
    use std::io::Read as _;
    use tunel_cp::message_journal::{
        MessageDirection, MessageDraft, MessageJournal, MessageOutcome, PROJECTION_RECEIPT_VERSION,
    };
    use tunel_cp::retirement::{RetirementPhase, RetirementStore};

    for native in [false, true] {
        for target_phase in [
            RetirementPhase::Retiring,
            RetirementPhase::ControlRetired,
            RetirementPhase::TraceDeleted,
            RetirementPhase::RegistryRemoved,
            RetirementPhase::Forgotten,
        ] {
            let fixture = fixture(NativeState::Completed, NativeExecutionScope::Remote);
            tunel_cp::testing::record_trace(
                &fixture.cp,
                &fixture.child_id,
                serde_json::json!({"type":"assistant"}),
            )
            .unwrap();
            tunel_cp::testing::shutdown(&fixture.cp);
            drop(fixture.cp);

            if !native {
                let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
                let mut independent = registry.get(&fixture.child_id).unwrap().clone();
                independent.execution = Default::default();
                independent.state = ResidentState::Stopped;
                independent.session_id = None;
                registry.insert(independent).unwrap();
            }
            let owner_before = Registry::load_or_create(&fixture.cfg.registry_path)
                .unwrap()
                .get(&fixture.owner_id)
                .unwrap()
                .clone();
            let mut journal = MessageJournal::open(&fixture.cfg.store_dir).unwrap();
            let message = journal
                .append_pending(MessageDraft {
                    exchange_id: "phase-recovery".into(),
                    sender_id: fixture.child_id.clone(),
                    sender_name: "retiring".into(),
                    recipient_id: fixture.owner_id.clone(),
                    recipient_name: "owner".into(),
                    direction: MessageDirection::ResidentToCoordinator,
                    created_at_ms: now_ms(),
                    text: "never redispatch this message during recovery".into(),
                    native_context: None,
                })
                .unwrap();

            let mut retirements = RetirementStore::open(&fixture.cfg.store_dir).unwrap();
            retirements
                .begin_retirement(&fixture.child_id, now_ms())
                .unwrap();
            if target_phase != RetirementPhase::Retiring {
                if native {
                    NativeStore::open(&fixture.cfg.store_dir)
                        .unwrap()
                        .apply(
                            &fixture.key,
                            1,
                            tunel_cp::native::NativeLifecycleEvent::Retire,
                            now_ms(),
                        )
                        .unwrap();
                }
                journal
                    .retire_participant(&fixture.child_id, now_ms())
                    .unwrap();
                tunel_cp::exchange::ExchangeRegistry::open(&fixture.cfg.store_dir)
                    .unwrap()
                    .forget_participant(&fixture.child_id)
                    .unwrap();
                retirements
                    .advance(&fixture.child_id, RetirementPhase::ControlRetired, now_ms())
                    .unwrap();
            }
            if matches!(
                target_phase,
                RetirementPhase::TraceDeleted
                    | RetirementPhase::RegistryRemoved
                    | RetirementPhase::Forgotten
            ) {
                // Later phases already carry the surviving participant's durable
                // projection receipts. Seed the corresponding trace writes too.
                let trace = TraceStore::open(&fixture.cfg.store_dir, u64::MAX).unwrap();
                for projection in journal.projection_work().unwrap() {
                    trace
                        .append(Frame {
                            v: PROTO_V,
                            channel: format!("trace/{}", projection.participant_id),
                            model_id: Some(projection.participant_id.clone()),
                            seq: 0,
                            ts: projection.timestamp_ms,
                            kind: "trace".into(),
                            content_type: "application/json".into(),
                            body: Some(serde_json::json!({
                                "type":"tunel", "subtype":"coordinator_message",
                                "message_id":projection.message_id,
                                "projection_id":projection.projection_id,
                                "participant_id":projection.participant_id,
                                "stage":projection.stage, "text":projection.text,
                            })),
                            blob_ref: None,
                            part: None,
                            parts: None,
                        })
                        .unwrap();
                    journal
                        .record_projection_receipt(
                            &message.message_id,
                            &projection.participant_id,
                            projection.stage,
                            PROJECTION_RECEIPT_VERSION,
                        )
                        .unwrap();
                }
                let ready = journal
                    .trace_deletion_ready(&fixture.child_id)
                    .unwrap()
                    .unwrap();
                TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
                    .unwrap()
                    .remove_channel(&format!("trace/{}", fixture.child_id))
                    .unwrap();
                retirements
                    .advance_trace_deleted(&fixture.child_id, &ready, now_ms())
                    .unwrap();
            }
            if matches!(
                target_phase,
                RetirementPhase::RegistryRemoved | RetirementPhase::Forgotten
            ) {
                Registry::load_or_create(&fixture.cfg.registry_path)
                    .unwrap()
                    .remove(&fixture.child_id)
                    .unwrap();
                retirements
                    .advance(
                        &fixture.child_id,
                        RetirementPhase::RegistryRemoved,
                        now_ms(),
                    )
                    .unwrap();
            }
            if target_phase == RetirementPhase::Forgotten {
                retirements
                    .advance(&fixture.child_id, RetirementPhase::Forgotten, now_ms())
                    .unwrap();
            }
            assert_eq!(
                retirements.get(&fixture.child_id).unwrap().unwrap().phase,
                target_phase
            );
            drop(retirements);
            drop(journal);

            // The startup app sweep can retain ResidentSafety's singleton
            // claim after Cp drops. Await that actual release on restart;
            // every error other than singleton contention fails immediately.
            let reopen = || {
                proto::testing::wait(
                    "the prior fixture's startup sweep to release its singleton",
                    || restart_probe(&fixture.cfg),
                )
            };
            let recovered = Arc::new(reopen());
            let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
            assert_eq!(
                serde_json::to_value(registry.get(&fixture.owner_id).unwrap()).unwrap(),
                serde_json::to_value(&owner_before).unwrap()
            );
            assert!(registry.get(&fixture.child_id).is_none());
            drop(registry);
            assert_eq!(
                std::fs::read_to_string(fixture._scratch.path().join("workspace/sentinel.txt"))
                    .unwrap(),
                "owner work survives"
            );
            let mut owner_shim = tunel_cp::testing::connect_shim(&recovered, &fixture.owner_id);
            tunel_cp::testing::reconcile_retirements(&recovered).unwrap();
            tunel_cp::testing::reconcile_coordinator_messages(&recovered).unwrap();
            owner_shim.set_nonblocking(true).unwrap();
            assert_eq!(
                owner_shim.read(&mut [0; 1]).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock,
                "recovery must never redispatch message text"
            );
            let trace = TraceStore::open(&fixture.cfg.store_dir, u64::MAX).unwrap();
            assert!(!trace
                .channel_path(&format!("trace/{}", fixture.child_id))
                .exists());
            let owner_trace =
                std::fs::read(trace.channel_path(&format!("trace/{}", fixture.owner_id))).unwrap();
            let frames = trace
                .range(&format!("trace/{}", fixture.owner_id), 0, u64::MAX)
                .unwrap();
            for stage in ["pending", "unknown"] {
                let count = frames
                    .iter()
                    .filter(|frame| {
                        frame.body.as_ref().is_some_and(|body| {
                            body["message_id"] == message.message_id && body["stage"] == stage
                        })
                    })
                    .count();
                assert_eq!(count, 1,
                    "exactly one surviving {stage} projection from {target_phase:?}, native={native}");
            }
            tunel_cp::testing::shutdown(&recovered);
            drop(recovered);
            drop(owner_shim);
            let retirement = RetirementStore::open(&fixture.cfg.store_dir).unwrap();
            let record = retirement.get(&fixture.child_id).unwrap().unwrap();
            assert_eq!(
                record.phase,
                RetirementPhase::Forgotten,
                "recovery from {target_phase:?}, native={native}"
            );
            assert_eq!(
                record
                    .history
                    .iter()
                    .map(|step| step.phase)
                    .collect::<Vec<_>>(),
                vec![
                    RetirementPhase::Retiring,
                    RetirementPhase::ControlRetired,
                    RetirementPhase::TraceDeleted,
                    RetirementPhase::RegistryRemoved,
                    RetirementPhase::Forgotten
                ]
            );
            assert!(record.trace_deletion_revision.is_some());
            drop(retirement);
            let journal = MessageJournal::open(&fixture.cfg.store_dir).unwrap();
            assert_eq!(
                journal.get(&message.message_id).unwrap().unwrap().outcome,
                MessageOutcome::Unknown
            );
            drop(journal);
            let retirement_bytes =
                std::fs::read(RetirementStore::path_under_store(&fixture.cfg.store_dir)).unwrap();
            let journal_bytes =
                std::fs::read(MessageJournal::path_under_store(&fixture.cfg.store_dir)).unwrap();
            let second = reopen();
            tunel_cp::testing::reconcile_retirements(&second).unwrap();
            assert_eq!(
                std::fs::read(RetirementStore::path_under_store(&fixture.cfg.store_dir)).unwrap(),
                retirement_bytes
            );
            assert_eq!(
                std::fs::read(MessageJournal::path_under_store(&fixture.cfg.store_dir)).unwrap(),
                journal_bytes
            );
            assert_eq!(
                std::fs::read(trace.channel_path(&format!("trace/{}", fixture.owner_id))).unwrap(),
                owner_trace
            );
            tunel_cp::testing::shutdown(&second);
        }
    }
}
