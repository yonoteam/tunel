use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use proto::frame::{now_ms, Frame, PROTO_V};
use proto::link::TunToCp;
use proto::payload::{NativeCapabilities, NativeExecutionScope, NativeState};
use proto::testing::WAIT;
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::native::{NativeKey, NativeStore};
use tunel_cp::registry::{
    NativeAdmission, NativeObservation, Registry, ResidentRecord, ResidentState,
};

struct FakeTunnel {
    path: PathBuf,
    _listener: std::os::unix::net::UnixListener,
}

impl FakeTunnel {
    fn bind(scratch: &Path) -> Self {
        let path = scratch.join("cp.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        Self {
            path,
            _listener: listener,
        }
    }
}

#[derive(Default)]
struct CountingLauncher;

impl ResidentLauncher for CountingLauncher {
    fn launch(&self, _spec: &tunel_cp::launcher::LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
}

fn scratch() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = PathBuf::from("../../tmp/native-commands");
    std::fs::create_dir_all(&path).unwrap();
    let path = path.join(format!(
        "t{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn config(tunnel: &FakeTunnel, dir: &Path) -> CpConfig {
    CpConfig {
        registry_path: dir.join("registry.json"),
        store_dir: dir.join("store"),
        adapter_socket: dir.join("adapter.sock"),
        tunnel_socket: tunnel.path.clone(),
        resident_bin: PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
        claude_bin: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh").into(),
        codex_bin: "codex".into(),
        allowed_tools: None,
        heartbeat_ms: 50,
        browse_root: None,
        preview_socket: None,
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    }
}

fn seed_owner_and_native(
    cfg: &CpConfig,
    workspace: &Path,
    capabilities: NativeCapabilities,
    scope: NativeExecutionScope,
) -> (String, String, NativeKey) {
    seed_owner_and_native_projections(
        cfg,
        workspace,
        NativeState::Running,
        capabilities,
        NativeState::Running,
        capabilities,
        scope,
    )
}

fn seed_owner_and_native_projections(
    cfg: &CpConfig,
    workspace: &Path,
    store_state: NativeState,
    store_capabilities: NativeCapabilities,
    registry_state: NativeState,
    registry_capabilities: NativeCapabilities,
    scope: NativeExecutionScope,
) -> (String, String, NativeKey) {
    std::fs::create_dir_all(workspace).unwrap();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let owner_id = registry
        .reserve(workspace, |id| ResidentRecord {
            model_id: id.into(),
            unit: tunel_cp::launcher::unit_for(id),
            dir: workspace.into(),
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
    let key = NativeKey {
        execution_owner_id: owner_id.clone(),
        harness_session_id: "session-a".into(),
        native_agent_id: "agent-a".into(),
    };
    NativeStore::open(&cfg.store_dir)
        .unwrap()
        .bind(
            key.clone(),
            1,
            scope,
            store_state,
            store_capabilities,
            now_ms(),
        )
        .unwrap();
    let child_id = registry
        .adopt_native(
            key.clone(),
            NativeObservation {
                scope,
                state: registry_state,
                capabilities: registry_capabilities,
                display_name_hint: Some("child".into()),
                reported_cwd: None,
                new_activation: false,
            },
            |_| NativeAdmission::Allowed,
        )
        .unwrap()
        .0;
    (owner_id, child_id, key)
}

fn production_chat_frame(model_id: &str, text: &str, nonce: &str) -> TunToCp {
    production_chat_frame_with_generation_value(model_id, text, nonce, None)
}

fn production_chat_frame_with_generation(
    model_id: &str,
    text: &str,
    nonce: &str,
    generation: u64,
) -> TunToCp {
    production_chat_frame_with_generation_value(
        model_id,
        text,
        nonce,
        Some(serde_json::json!(generation)),
    )
}

fn production_chat_frame_with_generation_value(
    model_id: &str,
    text: &str,
    nonce: &str,
    generation: Option<serde_json::Value>,
) -> TunToCp {
    let mut body = serde_json::json!({ "text": text, "nonce": nonce });
    if let Some(generation) = generation {
        body["native_generation"] = generation;
    }
    TunToCp::Inbound {
        device_id: "phone-a".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: Some(model_id.into()),
            seq: 0,
            ts: now_ms(),
            kind: "chat".into(),
            content_type: "application/json".into(),
            body: Some(body),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

fn production_signed_control(model_id: &str, kind: &str, payload: serde_json::Value) -> TunToCp {
    let mut payload = payload;
    payload["action"] = serde_json::Value::String(kind.to_string());
    payload["model_id"] = serde_json::Value::String(model_id.to_string());
    payload["issued_at"] = serde_json::json!(now_ms());
    TunToCp::Inbound {
        device_id: "phone-a".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: Some(model_id.into()),
            seq: 0,
            ts: now_ms(),
            kind: kind.into(),
            content_type: "application/json".into(),
            body: Some(
                serde_json::json!({ "payload": payload.to_string(), "sig": "verified-upstream" }),
            ),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

fn advance_native_generation_to(cfg: &CpConfig, child_id: &str, key: &NativeKey, target: u64) {
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let child = registry.get(child_id).cloned().unwrap();
    let scope = child.execution.scope.unwrap();
    let capabilities = child.execution.native_capabilities.unwrap();
    let mut generation = child.execution.native_generation;
    let native = NativeStore::open(&cfg.store_dir).unwrap();

    while generation < target {
        native
            .bind(
                key.clone(),
                generation,
                scope,
                NativeState::Completed,
                capabilities,
                now_ms(),
            )
            .unwrap();
        let (adopted_id, next_generation) = registry
            .adopt_native(
                key.clone(),
                NativeObservation {
                    scope,
                    state: NativeState::Running,
                    capabilities,
                    display_name_hint: None,
                    reported_cwd: None,
                    new_activation: true,
                },
                |_| NativeAdmission::Allowed,
            )
            .unwrap();
        assert_eq!(adopted_id, child_id);
        assert_eq!(next_generation, generation + 1);
        native
            .bind(
                key.clone(),
                next_generation,
                scope,
                NativeState::Running,
                capabilities,
                now_ms(),
            )
            .unwrap();
        generation = next_generation;
    }
    assert_eq!(generation, target);
}

fn production_read_frame(model_id: &str, path: &str, nonce: &str) -> TunToCp {
    TunToCp::Inbound {
        device_id: "phone-a".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: Some(model_id.into()),
            seq: 0,
            ts: now_ms(),
            kind: "read".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({"model_id":model_id,"path":path,"nonce":nonce})),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

fn authorize_owner(cfg: &CpConfig, owner_id: &str, workspace: &Path) {
    let policy = tunel_cp::grant::AuthorityPolicy::compile(tunel_cp::grant::PolicyInput {
        writable_roots: vec![workspace.to_path_buf()],
        readonly_pins: Vec::new(),
        permanent_exclusions: Vec::new(),
        sandbox: tunel_cp::grant::ResolvedSandbox::Unrestricted,
    })
    .unwrap();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .set_launch_authority(owner_id, "generation-a", policy.clone())
        .unwrap();
    assert!(registry
        .register_authority(
            owner_id,
            "generation-a",
            &policy.revision,
            tunel_cp::grant::ResolvedSandbox::Unrestricted,
        )
        .unwrap());
}

#[test]
fn chat_to_direct_input_native_id_routes_child_command_over_authenticated_owner_shim() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, key) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut phone_reader = BufReader::new(phone);
    let mut owner_reader = BufReader::new(owner_shim);

    tunel_cp::testing::deliver(
        &cp,
        production_chat_frame_with_generation(&child_id, "child words", "chat-1", 1),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    owner_shim_message(&mut owner_reader, &child_id, &key, 1, "child words");
    assert_chat_ack(&mut phone_reader, &child_id, "chat-1", true);
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn chat_to_unmeasured_native_id_is_explicitly_refused_without_parent_fallback() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        NativeCapabilities::default(),
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut phone_reader = BufReader::new(phone);
    let mut owner_reader = BufReader::new(owner_shim);

    tunel_cp::testing::deliver(
        &cp,
        production_chat_frame_with_generation(&child_id, "must not go to parent", "chat-no-cap", 1),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    let mut line = String::new();
    assert!(
        owner_reader.read_line(&mut line).is_err(),
        "unsupported child chat reached owner shim: {line}"
    );
    assert_chat_ack(&mut phone_reader, &child_id, "chat-no-cap", false);
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn chat_to_native_id_with_disconnected_owner_is_refused_without_fallback() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (_owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut phone_reader = BufReader::new(phone);

    tunel_cp::testing::deliver(
        &cp,
        production_chat_frame_with_generation(
            &child_id,
            "must not go to parent",
            "chat-offline",
            1,
        ),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    assert_chat_ack(&mut phone_reader, &child_id, "chat-offline", false);
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn chat_to_native_id_with_stale_requested_generation_is_refused() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, key) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    advance_native_generation_to(&cfg, &child_id, &key, 8);

    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut phone_reader = BufReader::new(phone);
    let mut owner_reader = BufReader::new(owner_shim);

    tunel_cp::testing::deliver(
        &cp,
        production_chat_frame_with_generation(&child_id, "old activation text", "chat-stale", 7),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    assert_owner_received_no_command(&mut owner_reader, "stale requested generation");
    assert_chat_ack(&mut phone_reader, &child_id, "chat-stale", false);
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn chat_to_native_id_without_requested_generation_is_refused() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut phone_reader = BufReader::new(phone);
    let mut owner_reader = BufReader::new(owner_shim);

    tunel_cp::testing::deliver(
        &cp,
        production_chat_frame(&child_id, "generation-less text", "chat-missing-generation"),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    assert_owner_received_no_command(&mut owner_reader, "missing requested generation");
    assert_chat_ack(
        &mut phone_reader,
        &child_id,
        "chat-missing-generation",
        false,
    );
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn malformed_native_chat_generation_is_refused_before_worker_delivery() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let store_dir = cfg.store_dir.clone();
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut phone_reader = BufReader::new(phone);
    let mut owner_reader = BufReader::new(owner_shim);

    tunel_cp::testing::deliver(
        &cp,
        production_chat_frame_with_generation_value(
            &child_id,
            "malformed generation text",
            "chat-bad-generation",
            Some(serde_json::json!("7")),
        ),
    )
    .unwrap();
    assert_owner_received_no_command(&mut owner_reader, "wrong-type requested generation");

    let trace = tunel_cp::store::TraceStore::open(&store_dir, u64::MAX).unwrap();
    let refusal = trace
        .range(&format!("trace/{child_id}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .find(|frame| {
            frame.kind == "trace"
                && frame
                    .body
                    .as_ref()
                    .is_some_and(|body| body["subtype"] == "refused")
        })
        .expect("wrong-type refusal should remain in the resident trace");
    assert_eq!(refusal.body.as_ref().unwrap()["command"], "chat");
    assert_eq!(refusal.body.as_ref().unwrap()["because"], "wrong_type");

    let ack = read_chat_ack(&mut phone_reader, &child_id, "chat-bad-generation");
    assert_eq!(ack["delivered"], false);
    assert_eq!(
        ack["reason"],
        "native_generation must be a non-negative integer"
    );
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn removed_execution_owner_after_snapshot_refuses_before_owner_write() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut owner_reader = BufReader::new(owner_shim);

    let result =
        tunel_cp::testing::send_native_before_final_check(&cp, &child_id, "owner removed", || {
            Registry::load_or_create(&cfg.registry_path)
                .unwrap()
                .remove(&owner_id)
                .unwrap();
        });
    assert!(result.is_err(), "dispatch survived execution owner removal");
    assert_owner_received_no_command(&mut owner_reader, "removed owner");
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn replaced_execution_owner_session_after_snapshot_refuses_before_owner_write() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut owner_reader = BufReader::new(owner_shim);

    let result = tunel_cp::testing::send_native_before_final_check(
        &cp,
        &child_id,
        "owner session replaced",
        || {
            Registry::load_or_create(&cfg.registry_path)
                .unwrap()
                .set_session_id(&owner_id, "session-b")
                .unwrap();
        },
    );
    assert!(
        result.is_err(),
        "dispatch survived owner session replacement"
    );
    assert_owner_received_no_command(&mut owner_reader, "replaced owner session");
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn changed_execution_owner_kind_after_snapshot_refuses_before_owner_write() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut owner_reader = BufReader::new(owner_shim);

    let result = tunel_cp::testing::send_native_before_final_check(
        &cp,
        &child_id,
        "owner is no longer independent",
        || {
            let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
            let mut owner = registry.get(&owner_id).unwrap().clone();
            owner.execution.kind = proto::payload::ExecutionKind::Native;
            registry.insert(owner).unwrap();
        },
    );
    assert!(
        result.is_err(),
        "dispatch survived owner execution-kind change"
    );
    assert_owner_received_no_command(&mut owner_reader, "changed owner kind");
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn native_dispatch_requires_registry_and_store_capability_agreement() {
    let cases = [
        (
            "registry-denies-store-allows",
            NativeCapabilities::default(),
            NativeCapabilities {
                direct_input: true,
                ..NativeCapabilities::default()
            },
        ),
        (
            "registry-allows-store-denies",
            NativeCapabilities {
                direct_input: true,
                ..NativeCapabilities::default()
            },
            NativeCapabilities::default(),
        ),
        (
            "capability-sets-differ-outside-command",
            NativeCapabilities {
                direct_input: true,
                compaction: true,
                ..NativeCapabilities::default()
            },
            NativeCapabilities {
                direct_input: true,
                ..NativeCapabilities::default()
            },
        ),
    ];

    for (case, registry_capabilities, store_capabilities) in cases {
        let scratch = scratch();
        let tunnel = FakeTunnel::bind(&scratch);
        let cfg = config(&tunnel, &scratch);
        let workspace = scratch.join("w");
        let (owner_id, child_id, _) = seed_owner_and_native_projections(
            &cfg,
            &workspace,
            NativeState::Running,
            store_capabilities,
            NativeState::Running,
            registry_capabilities,
            NativeExecutionScope::OwnerUnit,
        );
        let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
        let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
        owner_shim
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let mut owner_reader = BufReader::new(owner_shim);

        let result = tunel_cp::testing::send_native_before_final_check(&cp, &child_id, case, || {});
        assert!(
            result.is_err(),
            "capability disagreement dispatched: {case}"
        );
        assert_owner_received_no_command(&mut owner_reader, case);
        tunel_cp::testing::shutdown(&cp);
    }
}

#[test]
fn native_dispatch_refuses_every_terminal_native_state() {
    let terminal_states = [
        NativeState::Completed,
        NativeState::Cancelled,
        NativeState::Failed,
        NativeState::Unknown,
        NativeState::Detached,
    ];
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };

    for state in terminal_states {
        let scratch = scratch();
        let tunnel = FakeTunnel::bind(&scratch);
        let cfg = config(&tunnel, &scratch);
        let workspace = scratch.join("w");
        let (owner_id, child_id, _) = seed_owner_and_native_projections(
            &cfg,
            &workspace,
            state,
            capabilities,
            state,
            capabilities,
            NativeExecutionScope::OwnerUnit,
        );
        let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
        let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
        owner_shim
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let mut owner_reader = BufReader::new(owner_shim);

        let result = tunel_cp::testing::send_native_before_final_check(
            &cp,
            &child_id,
            "terminal state",
            || {},
        );
        assert!(
            result.is_err(),
            "terminal native state dispatched: {state:?}"
        );
        assert_owner_received_no_command(&mut owner_reader, &format!("{state:?}"));
        tunel_cp::testing::shutdown(&cp);
    }
}

#[test]
fn native_dispatch_requires_both_projections_to_be_running() {
    let cases = [
        (NativeState::Discovered, NativeState::Discovered),
        (NativeState::Cancelling, NativeState::Cancelling),
        (NativeState::Running, NativeState::Cancelling),
        (NativeState::Cancelling, NativeState::Running),
    ];
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };

    for (registry_state, store_state) in cases {
        let scratch = scratch();
        let tunnel = FakeTunnel::bind(&scratch);
        let cfg = config(&tunnel, &scratch);
        let workspace = scratch.join("w");
        let (owner_id, child_id, _) = seed_owner_and_native_projections(
            &cfg,
            &workspace,
            store_state,
            capabilities,
            registry_state,
            capabilities,
            NativeExecutionScope::OwnerUnit,
        );
        let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
        let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
        owner_shim
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let mut owner_reader = BufReader::new(owner_shim);

        let result = tunel_cp::testing::send_native_before_final_check(
            &cp,
            &child_id,
            "inactive state",
            || {},
        );
        assert!(
            result.is_err(),
            "non-running native projections dispatched: registry={registry_state:?}, store={store_state:?}"
        );
        assert_owner_received_no_command(
            &mut owner_reader,
            &format!("{registry_state:?}/{store_state:?}"),
        );
        tunel_cp::testing::shutdown(&cp);
    }
}

#[test]
fn held_native_write_does_not_block_stop_intent_or_unrelated_shim_drop() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let release = Arc::new(std::sync::Barrier::new(2));
    let write_release = Arc::clone(&release);
    let sender_cp = Arc::clone(&cp);
    let sender = std::thread::spawn(move || {
        tunel_cp::testing::send_native_with_write_held(
            &sender_cp,
            &child_id,
            "blocked while unrelated control-plane work proceeds",
            || {
                entered_tx.send(()).unwrap();
                write_release.wait();
            },
        )
    });

    entered_rx
        .recv_timeout(WAIT)
        .expect("native sender never reached its held write");

    let (intent_tx, intent_rx) = std::sync::mpsc::channel();
    let intent_path = cfg.registry_path.clone();
    let intent_owner = owner_id.clone();
    std::thread::spawn(move || {
        let result = Registry::load_or_create(&intent_path).and_then(|mut registry| {
            registry.apply(&intent_owner, &tunel_cp::lifecycle::Event::HandoffDeclared)?;
            Ok(())
        });
        intent_tx.send(result).unwrap();
    });
    let intent_result = intent_rx.recv_timeout(WAIT);

    let (shim_tx, shim_rx) = std::sync::mpsc::channel();
    let unrelated_cp = Arc::clone(&cp);
    std::thread::spawn(move || {
        let unrelated = tunel_cp::testing::connect_shim(&unrelated_cp, "unrelated-resident");
        let dropped = tunel_cp::testing::drop_shim(&unrelated_cp, "unrelated-resident");
        shim_tx.send(dropped).unwrap();
        drop(unrelated);
    });
    let shim_result = shim_rx.recv_timeout(WAIT);

    release.wait();
    sender
        .join()
        .unwrap()
        .expect("native write did not finish after release");
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert_eq!(
        registry.get(&owner_id).unwrap().state,
        ResidentState::HandingOff,
        "the stop intent was not persisted"
    );
    assert!(
        intent_result.as_ref().is_ok_and(|result| result.is_ok()),
        "registry stop intent could not complete while the shim write was held: {intent_result:?}"
    );
    assert!(
        shim_result.as_ref().is_ok_and(|dropped| *dropped),
        "unrelated shim registration/drop waited behind native socket write or was not current: {shim_result:?}"
    );
    drop(owner_shim);
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn generation_change_after_snapshot_refuses_before_owner_write() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut owner_reader = BufReader::new(owner_shim);

    let result = tunel_cp::testing::send_native_before_final_check(
        &cp,
        &child_id,
        "stale generation text",
        || tunel_cp::testing::advance_native_generation(&cp, &child_id).unwrap(),
    );
    assert!(result.is_err(), "stale generation was dispatched");
    let mut line = String::new();
    assert!(
        owner_reader.read_line(&mut line).is_err(),
        "stale generation reached owner shim: {line}"
    );
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn owner_shim_epoch_change_after_snapshot_refuses_before_write() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        direct_input: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let old_owner = tunel_cp::testing::connect_shim(&cp, &owner_id);
    old_owner
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut old_reader = BufReader::new(old_owner);

    let result = tunel_cp::testing::send_native_before_final_check(
        &cp,
        &child_id,
        "stale owner epoch text",
        || {
            let replacement = tunel_cp::testing::connect_shim(&cp, &owner_id);
            replacement
                .set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            drop(replacement);
        },
    );
    assert!(result.is_err(), "stale owner epoch was dispatched");
    let mut line = String::new();
    let result = old_reader.read_line(&mut line);
    assert!(
        result.as_ref().is_err() || result.as_ref().is_ok_and(|count| *count == 0),
        "stale owner epoch reached old shim: {line}"
    );
    tunel_cp::testing::shutdown(&cp);
}

fn owner_shim_message(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    child_id: &str,
    key: &NativeKey,
    generation: u64,
    text: &str,
) {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap_or_else(|error| {
        panic!("expected child-addressed NativeCommand over owner shim, received no route: {error}")
    });
    let message: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(message["op"], "native_command");
    assert_eq!(message["target_model_id"], child_id);
    assert_eq!(message["key"]["execution_owner_id"], key.execution_owner_id);
    assert_eq!(message["key"]["harness_session_id"], key.harness_session_id);
    assert_eq!(message["key"]["native_agent_id"], key.native_agent_id);
    assert_eq!(message["generation"], generation);
    assert_eq!(message["command"]["type"], "input");
    assert_eq!(message["command"]["text"], text);
}

fn assert_owner_received_no_command(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    case: &str,
) {
    let mut line = String::new();
    let result = reader.read_line(&mut line);
    assert!(
        result.as_ref().is_err() || result.as_ref().is_ok_and(|count| *count == 0),
        "native dispatch reached owner shim for {case}: {line}"
    );
}

fn assert_chat_ack(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    child_id: &str,
    nonce: &str,
    delivered: bool,
) {
    let ack = read_chat_ack(reader, child_id, nonce);
    assert_eq!(ack["delivered"], delivered);
}

fn read_chat_ack(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    child_id: &str,
    nonce: &str,
) -> serde_json::Value {
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            continue;
        }
        if let Ok(proto::link::CpToTun::Deliver { frame, .. }) =
            serde_json::from_str::<proto::link::CpToTun>(&line)
        {
            if frame.kind == proto::payload::CHAT_ACK {
                let body = frame.body.expect("chat ack has a body");
                if body["model_id"] == child_id && body["nonce"] == nonce {
                    return body;
                }
            }
        }
    }
}

fn read_control_result(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    kind: &str,
    nonce: &str,
) -> serde_json::Value {
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            continue;
        }
        if let Ok(proto::link::CpToTun::Deliver { frame, .. }) =
            serde_json::from_str::<proto::link::CpToTun>(&line)
        {
            if frame.kind == kind
                && frame
                    .body
                    .as_ref()
                    .is_some_and(|body| body["nonce"] == nonce)
            {
                return frame.body.unwrap();
            }
        }
    }
}

fn read_file_response(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    nonce: &str,
) -> Frame {
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            continue;
        }
        if let Ok(proto::link::CpToTun::Direct { frame, .. }) =
            serde_json::from_str::<proto::link::CpToTun>(&line)
        {
            if frame
                .body
                .as_ref()
                .is_some_and(|body| body["nonce"] == nonce)
            {
                return frame;
            }
        }
    }
}

#[test]
fn owner_unit_native_read_uses_verified_owner_root_and_returns_typed_provenance() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("owner.txt"), "owner-root bytes").unwrap();
    let workspace = std::fs::canonicalize(&workspace).unwrap();
    let capabilities = NativeCapabilities {
        file_root: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    authorize_owner(&cfg, &owner_id, &workspace);
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut phone_reader = BufReader::new(phone);

    tunel_cp::testing::deliver(
        &cp,
        production_read_frame(&child_id, "owner.txt", "read-owner"),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    let frame = read_file_response(&mut phone_reader, "read-owner");
    assert_eq!(frame.kind, proto::payload::FILE_WINDOW);
    assert_eq!(frame.body.as_ref().unwrap()["text"], "owner-root bytes");
    assert_eq!(
        frame.body.as_ref().unwrap()["native"]["execution_owner_id"],
        owner_id
    );
    assert_eq!(
        frame.body.as_ref().unwrap()["native"]["scope"],
        "owner-unit"
    );
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn remote_and_unknown_native_file_scopes_refuse_without_local_fallback() {
    for scope in [NativeExecutionScope::Remote, NativeExecutionScope::Unknown] {
        let scratch = scratch();
        let tunnel = FakeTunnel::bind(&scratch);
        let cfg = config(&tunnel, &scratch);
        let workspace = scratch.join("w");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("owner.txt"), "must not leak").unwrap();
        let workspace = std::fs::canonicalize(&workspace).unwrap();
        let capabilities = NativeCapabilities {
            file_root: true,
            ..NativeCapabilities::default()
        };
        let (owner_id, child_id, _) = seed_owner_and_native(&cfg, &workspace, capabilities, scope);
        authorize_owner(&cfg, &owner_id, &workspace);
        let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
        let serving = cp.clone();
        std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
        let (phone, _) = tunnel._listener.accept().unwrap();
        let serving = cp.clone();
        std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
        let mut phone_reader = BufReader::new(phone);

        let scope_wire = serde_json::to_value(scope)
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();
        let nonce = format!("read-{scope_wire}");
        tunel_cp::testing::deliver(&cp, production_read_frame(&child_id, "owner.txt", &nonce))
            .unwrap();
        assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
        let frame = read_file_response(&mut phone_reader, &nonce);
        assert_eq!(frame.kind, proto::payload::FILE_LISTING);
        assert!(frame.body.as_ref().unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("native file access"));
        assert_eq!(frame.body.as_ref().unwrap()["native"]["scope"], scope_wire);
        tunel_cp::testing::shutdown(&cp);
    }
}

#[test]
fn unsupported_native_compact_returns_typed_result_without_owner_command() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        NativeCapabilities::default(),
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut phone_reader = BufReader::new(phone);
    let mut owner_reader = BufReader::new(owner_shim);

    tunel_cp::testing::deliver(
        &cp,
        production_signed_control(
            &child_id,
            "compact",
            serde_json::json!({"nonce":"compact-1"}),
        ),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    let ack = read_control_result(&mut phone_reader, proto::payload::COMPACT_ACK, "compact-1");
    assert_eq!(ack["result"], "unsupported");
    assert_eq!(ack["detail"], "This harness can’t compact here yet.");
    let mut line = String::new();
    assert!(
        owner_reader.read_line(&mut line).is_err(),
        "unsupported compact reached owner shim: {line}"
    );
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn unsupported_native_model_switch_returns_typed_result_without_owner_command() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let (owner_id, child_id, _) = seed_owner_and_native(
        &cfg,
        &workspace,
        NativeCapabilities::default(),
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut phone_reader = BufReader::new(phone);
    let mut owner_reader = BufReader::new(owner_shim);

    tunel_cp::testing::deliver(
        &cp,
        production_signed_control(
            &child_id,
            "set_harness_model",
            serde_json::json!({"nonce":"model-1", "harness_model":"model-x"}),
        ),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    let ack = read_control_result(
        &mut phone_reader,
        proto::payload::HARNESS_MODEL_ACK,
        "model-1",
    );
    assert_eq!(ack["result"], "unsupported");
    assert_eq!(ack["detail"], "This harness can’t switch models here yet.");
    let mut line = String::new();
    assert!(
        owner_reader.read_line(&mut line).is_err(),
        "unsupported model switch reached owner shim: {line}"
    );
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn capability_positive_native_controls_route_typed_child_commands_only_in_hermetic_test() {
    let scratch = scratch();
    let tunnel = FakeTunnel::bind(&scratch);
    let cfg = config(&tunnel, &scratch);
    let workspace = scratch.join("w");
    let capabilities = NativeCapabilities {
        compaction: true,
        model_selection: true,
        ..NativeCapabilities::default()
    };
    let (owner_id, child_id, key) = seed_owner_and_native(
        &cfg,
        &workspace,
        capabilities,
        NativeExecutionScope::OwnerUnit,
    );
    let cp = Arc::new(Cp::new(cfg, Arc::new(CountingLauncher)).unwrap());
    let owner_shim = tunel_cp::testing::connect_shim(&cp, &owner_id);
    owner_shim
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&serving));
    let (_phone, _) = tunnel._listener.accept().unwrap();
    let serving = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::serve_adapter(serving).unwrap());
    let mut owner_reader = BufReader::new(owner_shim);

    tunel_cp::testing::deliver(
        &cp,
        production_signed_control(
            &child_id,
            "compact",
            serde_json::json!({"nonce":"compact-positive"}),
        ),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    let mut line = String::new();
    owner_reader.read_line(&mut line).unwrap();
    let compact: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(compact["op"], "native_command");
    assert_eq!(compact["target_model_id"], child_id);
    assert_eq!(compact["key"]["native_agent_id"], key.native_agent_id);
    assert_eq!(compact["command"]["type"], "compact");
    assert_eq!(compact["command"]["nonce"], "compact-positive");

    tunel_cp::testing::deliver(
        &cp,
        production_signed_control(
            &child_id,
            "set_harness_model",
            serde_json::json!({"nonce":"model-positive", "harness_model":"model-x"}),
        ),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    line.clear();
    owner_reader.read_line(&mut line).unwrap();
    let model: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(model["target_model_id"], child_id);
    assert_eq!(model["command"]["type"], "select_model");
    assert_eq!(model["command"]["harness_model"], "model-x");
    assert_eq!(model["command"]["nonce"], "model-positive");
    tunel_cp::testing::shutdown(&cp);
}
