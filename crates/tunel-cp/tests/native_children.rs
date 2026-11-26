//! Native-child rows and conversations remain associated with their authenticated execution
//! owner.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use proto::testing::{wait, window};
use tunel_cp::daemon::{Cp, CpConfig, StopMode};
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{
    NativeAdmission, NativeKey, NativeObservation, Registry, ResidentRecord, ResidentState,
};
use tunel_cp::store::TraceStore;

struct FakeTunnel {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    listener: std::os::unix::net::UnixListener,
}

impl FakeTunnel {
    fn bind() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cp.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        Self {
            _dir: dir,
            path,
            listener,
        }
    }

    /// Collects tunnel output, including queued push notifications.
    fn collect(&self, cp: Arc<Cp>) -> tunel_cp::testing::CollectedLink {
        tunel_cp::testing::collect(cp, self.listener.try_clone().expect("clone the listener"))
    }
}

fn config(tunnel: &FakeTunnel, dir: &Path) -> CpConfig {
    CpConfig {
        registry_path: dir.join("registry.json"),
        store_dir: dir.join("store"),
        adapter_socket: dir.join("adapter.sock"),
        tunnel_socket: tunnel.path.clone(),
        resident_bin: std::path::PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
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

#[derive(Default)]
struct CountingLauncher {
    launches: std::sync::atomic::AtomicUsize,
    stops: std::sync::atomic::AtomicUsize,
    probes: std::sync::atomic::AtomicUsize,
}

impl ResidentLauncher for CountingLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        self.launches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        self.probes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Liveness::Gone
    }
}

fn reserve_owner(registry_path: &Path, dir: &Path) -> String {
    reserve_owner_on(
        registry_path,
        dir,
        proto::harness::Harness::ClaudeCode,
        None,
    )
}

fn reserve_owner_on(
    registry_path: &Path,
    dir: &Path,
    harness: proto::harness::Harness,
    provider: Option<proto::harness::Provider>,
) -> String {
    let mut registry = Registry::load_or_create(registry_path).unwrap();
    registry
        .reserve(dir, |id| ResidentRecord {
            model_id: id.into(),
            unit: tunel_cp::launcher::unit_for(id),
            dir: dir.into(),
            mandate_path: dir.join("mandate.md"),
            session_id: Some("session-a".into()),
            state: ResidentState::Starting,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 1,
            state_since: 1,
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness,
            last_seen_turn_id: None,
            harness_model: None,
            provider,
            name: String::new(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap()
}

/// Native children inherit the Codex owner's Ollama provider on adoption and subsequent
/// observation.
///
/// Mutation: leave `provider: None` on the new native record. Run: the
/// first assertion fails. Second mutation: do not copy the provider when an
/// existing native record is updated. Run: the last assertion fails.
#[test]
fn a_native_child_of_an_ollama_owner_carries_its_provider() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let owner = reserve_owner_on(
        &path,
        dir.path(),
        proto::harness::Harness::Codex,
        Some(proto::harness::Provider::Ollama),
    );
    let mut registry = Registry::load_or_create(&path).unwrap();
    let key = NativeKey {
        execution_owner_id: owner.clone(),
        harness_session_id: "session-a".into(),
        native_agent_id: "child".into(),
    };
    let observation = || NativeObservation {
        scope: proto::payload::NativeExecutionScope::Unknown,
        state: proto::payload::NativeState::Unknown,
        capabilities: Default::default(),
        display_name_hint: None,
        reported_cwd: None,
        new_activation: false,
    };
    let (child, _) = registry
        .adopt_native_below(key.clone(), observation(), "session-a", |_| {
            NativeAdmission::Allowed
        })
        .unwrap();
    let row = registry.get(&child).unwrap();
    assert_eq!(row.provider, Some(proto::harness::Provider::Ollama));
    assert_eq!(row.harness, proto::harness::Harness::Codex);

    // Remove the persisted provider to simulate a record written before provider inheritance.
    drop(registry);
    let mut on_disk: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut cleared = 0;
    clear_provider(&mut on_disk, &child, &mut cleared);
    assert_eq!(cleared, 1, "the child's row was found on disk");
    std::fs::write(&path, serde_json::to_vec(&on_disk).unwrap()).unwrap();
    let mut registry = Registry::load_or_create(&path).unwrap();
    assert_eq!(registry.get(&child).unwrap().provider, None);
    registry
        .adopt_native_below(key, observation(), "session-a", |_| {
            NativeAdmission::Allowed
        })
        .unwrap();
    assert_eq!(
        registry.get(&child).unwrap().provider,
        Some(proto::harness::Provider::Ollama)
    );
}

/// Removes `provider` from the record whose `model_id` is `id`, wherever the
/// registry file keeps it.
fn clear_provider(value: &mut serde_json::Value, id: &str, cleared: &mut usize) {
    match value {
        serde_json::Value::Object(map) => {
            if map.get("model_id").and_then(|v| v.as_str()) == Some(id)
                && map.remove("provider").is_some()
            {
                *cleared += 1;
            }
            for v in map.values_mut() {
                clear_provider(v, id, cleared);
            }
        }
        serde_json::Value::Array(items) => {
            for v in items {
                clear_provider(v, id, cleared);
            }
        }
        _ => {}
    }
}

#[test]
fn native_registry_preserves_immediate_parent_and_rejects_cross_tree() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let owner = reserve_owner(&path, dir.path());
    let mut registry = Registry::load_or_create(&path).unwrap();
    let key = |thread: &str| NativeKey {
        execution_owner_id: owner.clone(),
        harness_session_id: "session-a".into(),
        native_agent_id: thread.into(),
    };
    let observation = || NativeObservation {
        scope: proto::payload::NativeExecutionScope::Unknown,
        state: proto::payload::NativeState::Unknown,
        capabilities: Default::default(),
        display_name_hint: None,
        reported_cwd: None,
        new_activation: false,
    };
    let (child, _) = registry
        .adopt_native_below(key("child"), observation(), "session-a", |_| {
            NativeAdmission::Allowed
        })
        .unwrap();
    let (grandchild, _) = registry
        .adopt_native_below(key("grandchild"), observation(), "child", |_| {
            NativeAdmission::Allowed
        })
        .unwrap();
    assert_eq!(
        registry.get(&child).unwrap().parent_id.as_deref(),
        Some(owner.as_str())
    );
    assert_eq!(
        registry.get(&grandchild).unwrap().parent_id.as_deref(),
        Some(child.as_str())
    );
    assert_eq!(
        serde_json::to_value(registry.get(&grandchild).unwrap()).unwrap()["execution"]
            ["execution_owner_id"],
        owner
    );
    for (thread, parent) in [
        ("unknown-child", "missing"),
        ("cycle", "cycle"),
        ("grandchild", "session-a"),
    ] {
        assert!(registry
            .adopt_native_below(key(thread), observation(), parent, |_| {
                NativeAdmission::Allowed
            })
            .is_err());
    }
}

#[test]
fn a_binding_committed_before_its_row_is_projected_on_startup() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let key = |id: &str| NativeKey {
        execution_owner_id: owner.clone(),
        harness_session_id: "session-a".into(),
        native_agent_id: id.into(),
    };
    let store = tunel_cp::native::NativeStore::open(&cfg.store_dir).unwrap();
    let child = store
        .bind_metadata(
            key("child"),
            "session-a",
            Some("Hume".into()),
            Some("astra_pwa_correction".into()),
            1,
        )
        .unwrap();
    let grandchild = store
        .bind_metadata(key("grandchild"), "child", None, None, 2)
        .unwrap();
    drop(store);
    let cp = Cp::new(cfg.clone(), Arc::new(CountingLauncher::default())).unwrap();
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert_eq!(
        registry
            .get(&child.model_id)
            .unwrap()
            .execution
            .native_task_label
            .as_deref(),
        Some("astra_pwa_correction")
    );
    assert_eq!(
        registry
            .get(&child.model_id)
            .expect("committed metadata projected")
            .parent_id
            .as_deref(),
        Some(owner.as_str())
    );
    assert_eq!(
        registry
            .get(&grandchild.model_id)
            .unwrap()
            .parent_id
            .as_deref(),
        Some(child.model_id.as_str())
    );
    drop(registry);
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn startup_native_projection_persists_the_158_rows_once() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let store = tunel_cp::native::NativeStore::open(&cfg.store_dir).unwrap();
    for index in 0..158 {
        store
            .bind_metadata(
                NativeKey {
                    execution_owner_id: owner.clone(),
                    harness_session_id: "session-a".into(),
                    native_agent_id: format!("finished-{index:03}"),
                },
                "session-a",
                Some(format!("Finished child {index:03}")),
                None,
                index + 1,
            )
            .unwrap();
    }
    drop(store);

    tunel_cp::testing::reset_registry_save_count(&cfg.registry_path);
    let cp = Cp::new(cfg.clone(), Arc::new(CountingLauncher::default())).unwrap();
    assert_eq!(
        Registry::load_or_create(&cfg.registry_path)
            .unwrap()
            .list()
            .len(),
        159,
        "the owner and all 158 durable bindings are projected"
    );
    assert_eq!(
        tunel_cp::testing::registry_save_count(&cfg.registry_path),
        1,
        "startup publishes the whole native projection in one registry replacement"
    );
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn native_orphan_registry_binding_refuses_startup_before_listener() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .adopt_native(
            NativeKey {
                execution_owner_id: owner,
                harness_session_id: "session-a".into(),
                native_agent_id: "orphan".into(),
            },
            NativeObservation {
                scope: proto::payload::NativeExecutionScope::Unknown,
                state: proto::payload::NativeState::Unknown,
                capabilities: Default::default(),
                display_name_hint: None,
                reported_cwd: None,
                new_activation: false,
            },
            |_| NativeAdmission::Allowed,
        )
        .unwrap();
    let result = Cp::new(cfg.clone(), Arc::new(CountingLauncher::default()));
    assert!(
        result.is_err(),
        "orphan registry identity is not binding authority"
    );
    assert!(!cfg.adapter_socket.exists());
}

fn seed_native_binding(
    cfg: &CpConfig,
    owner: &str,
    native_agent_id: &str,
    state: proto::payload::NativeState,
    tombstone: bool,
) -> NativeKey {
    let key = NativeKey {
        execution_owner_id: owner.into(),
        harness_session_id: "session-a".into(),
        native_agent_id: native_agent_id.into(),
    };
    let store = tunel_cp::native::NativeStore::open(&cfg.store_dir).unwrap();
    store
        .bind(
            key.clone(),
            1,
            proto::payload::NativeExecutionScope::OwnerUnit,
            state,
            proto::payload::NativeCapabilities::default(),
            1,
        )
        .unwrap();
    if tombstone {
        store
            .apply(&key, 1, tunel_cp::native::NativeLifecycleEvent::Retire, 2)
            .unwrap();
    }
    drop(store);

    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .adopt_native(
            key.clone(),
            NativeObservation {
                scope: proto::payload::NativeExecutionScope::OwnerUnit,
                state,
                capabilities: proto::payload::NativeCapabilities::default(),
                display_name_hint: None,
                reported_cwd: None,
                new_activation: false,
            },
            |_| NativeAdmission::Allowed,
        )
        .unwrap();
    key
}

fn connect_and_route_owner(
    cp: &Arc<Cp>,
    cfg: &CpConfig,
    owner: &str,
) -> std::os::unix::net::UnixStream {
    let mut shim = std::os::unix::net::UnixStream::connect(&cfg.adapter_socket).unwrap();
    writeln!(
        shim,
        "{{\"op\":\"hello\",\"model_id\":{}}}",
        serde_json::to_string(owner).unwrap()
    )
    .unwrap();
    shim.flush().unwrap();
    shim.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    wait("the owner's adapter connection to register", || {
        Ok(tunel_cp::testing::send_to_resident(cp, owner, "registration-probe").ok())
    });
    let mut reader = std::io::BufReader::new(shim.try_clone().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["text"],
        "registration-probe"
    );
    shim
}

fn running_daemon(cfg: &CpConfig) -> Arc<Cp> {
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(CountingLauncher::default())).unwrap());
    let serving = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(serving);
    });
    cp
}

fn send(
    shim: &mut std::os::unix::net::UnixStream,
    owner: &str,
    agent: &str,
    event: serde_json::Value,
) {
    writeln!(
        shim,
        "{}",
        serde_json::json!({"op":"native_event","model_id":owner,"envelope":{
            "harness_session_id":"session-a","native_agent_id":agent,
            "native_generation":null,"source_cursor":1,"event":event}})
    )
    .unwrap();
    shim.flush().unwrap();
}

fn child(state: &str, parent: Option<&str>, label: Option<&str>) -> serde_json::Value {
    serde_json::json!({"type":"child","parent":parent,"label":label,"name":label,"state":state})
}

fn record(text: &str) -> serde_json::Value {
    serde_json::json!({"type":"record","record":{"type":"assistant","agent_id":"x",
        "message":{"role":"assistant","content":[{"type":"text","text":text}]}}})
}

/// Open and drop the registry and store on every probe. Retaining the registry file lock would
/// block the handler whose result is being awaited.
#[track_caller]
fn eventually(cfg: &CpConfig, what: &str, check: impl Fn(&Registry, &TraceStore) -> bool) {
    wait(what, || {
        let registry = Registry::load_or_create(&cfg.registry_path).map_err(|e| e.to_string())?;
        let store = TraceStore::open(&cfg.store_dir, u64::MAX).map_err(|e| e.to_string())?;
        Ok(check(&registry, &store).then_some(()))
    })
}

fn texts(store: &TraceStore, channel: &str) -> Vec<String> {
    store
        .range(channel, 0, u64::MAX)
        .unwrap()
        .iter()
        .filter_map(|f| {
            f.body.as_ref()?["message"]["content"][0]["text"]
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}

fn child_id(owner: &str, agent: &str) -> String {
    NativeKey {
        execution_owner_id: owner.into(),
        harness_session_id: "session-a".into(),
        native_agent_id: agent.into(),
    }
    .stable_id()
}

fn owner_trace(shim: &mut std::os::unix::net::UnixStream, owner: &str, text: &str) {
    writeln!(
        shim,
        "{}",
        serde_json::json!({
            "op": "trace",
            "model_id": owner,
            "record": {
                "type": "assistant",
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": text}]
                }
            }
        })
    )
    .unwrap();
    shim.flush().unwrap();
}

/// Exceeds the private `MAX_NATIVE_METADATA_BYTES` limit in daemon/shims.rs, which is twice
/// `MAX_FRAME_BYTES`.
fn oversized_agent_id() -> String {
    "x".repeat(2 * proto::frame::MAX_FRAME_BYTES + 1)
}

#[test]
fn an_oversized_native_record_is_refused_alone_and_the_connection_goes_on() {
    // A parsed event with oversized identifiers must not close an authenticated connection:
    // later lines remain framed, and closing it could publish a false resident exit.
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = running_daemon(&cfg);
    let link = tunnel.collect(cp.clone());
    let mut shim = connect_and_route_owner(&cp, &cfg, &owner);
    // Promote the owner to `ResidentState::Running`. Closing a `ResidentState::Starting`
    // connection emits no exit notification and would miss the regression.
    owner_trace(&mut shim, &owner, "before the oversized record");
    eventually(&cfg, "the owner came up as running", |registry, _| {
        registry
            .get(&owner)
            .is_some_and(|row| row.state == ResidentState::Running)
    });

    send(&mut shim, &owner, &oversized_agent_id(), record("small"));
    owner_trace(&mut shim, &owner, "after the oversized record");
    send(
        &mut shim,
        &owner,
        "a1",
        child("running", None, Some("still-heard")),
    );
    send(&mut shim, &owner, "a1", record("child after the refusal"));

    let child = child_id(&owner, "a1");
    eventually(
        &cfg,
        "the messages after the refusal were handled on the same connection",
        |_, store| {
            texts(store, &format!("trace/{owner}"))
                == ["before the oversized record", "after the oversized record"]
                && texts(store, &format!("trace/{child}")) == ["child after the refusal"]
        },
    );
    assert!(
        tunel_cp::testing::shim_is_connected(&cp, &owner),
        "an oversized native record took the owner's connection down"
    );
    shim.set_nonblocking(true).unwrap();
    let mut byte = [0u8; 1];
    let read = shim.read(&mut byte);
    assert!(
        matches!(&read, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "the owner's shim saw its connection close: {read:?}"
    );
    shim.set_nonblocking(false).unwrap();

    let trace = TraceStore::open(&cfg.store_dir, cfg.trace_cap_bytes).unwrap();
    assert!(
        trace
            .range(&format!("trace/{owner}"), 0, u64::MAX)
            .unwrap()
            .iter()
            .any(|frame| frame.body.as_ref().is_some_and(|body| {
                body["type"] == "native_adapter_refused"
                    && body["reason"] == "native event metadata exceeded the fixed byte limit"
            })),
        "the refused record left no mark in the owner's trace"
    );
    drop(trace);
    window(
        Duration::from_millis(300),
        "a close would have been handled and pushed",
    );
    assert!(
        link.bodies(proto::payload::RESIDENT_EXITED).is_empty(),
        "a refused record was published as the owner ending"
    );
    assert!(
        link.notifications().is_empty(),
        "a refused record pushed a notification: {:?}",
        link.notifications()
    );

    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn an_unbound_peer_opening_with_an_oversized_native_event_is_hung_up_on() {
    // Only authenticated connections may continue after a refused oversized event.
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = running_daemon(&cfg);
    let mut peer = std::os::unix::net::UnixStream::connect(&cfg.adapter_socket).unwrap();
    send(&mut peer, &owner, &oversized_agent_id(), record("small"));
    peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let mut byte = [0u8; 1];
    let read = peer.read(&mut byte);
    assert!(
        matches!(read, Ok(0)),
        "an unbound peer's oversized first line left the connection open: {read:?}"
    );
    assert!(!tunel_cp::testing::shim_is_connected(&cp, &owner));
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn an_unbound_peer_opening_with_a_large_record_body_is_authenticated_not_refused() {
    // The metadata limit covers identifiers, not record content. A large first record must
    // still authenticate the connection.
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = running_daemon(&cfg);
    let mut peer = std::os::unix::net::UnixStream::connect(&cfg.adapter_socket).unwrap();
    send(
        &mut peer,
        &owner,
        "a1",
        record(&"x".repeat(proto::frame::MAX_FRAME_BYTES * 3)),
    );
    wait("the peer opening with a large record to be bound", || {
        Ok(tunel_cp::testing::shim_is_connected(&cp, &owner).then_some(()))
    });
    tunel_cp::testing::shutdown(&cp);
}

/// Rejoins frames at `seq`, ordering chunks by part number.
fn joined_at(mut frames: Vec<proto::frame::Frame>, seq: u64) -> (usize, serde_json::Value) {
    frames.retain(|frame| frame.seq == seq);
    frames.sort_by_key(|frame| frame.part);
    let pieces = frames.len();
    let body = match frames.as_slice() {
        [single] if single.part.is_none() => single.body.clone().expect("a body"),
        _ => tunel_cp::store::joined_body(&frames).expect("the pieces rejoin"),
    };
    (pieces, body)
}

fn live_frames(link: &tunel_cp::testing::CollectedLink, channel: &str) -> Vec<proto::frame::Frame> {
    link.sent()
        .into_iter()
        .filter_map(|message| match message {
            proto::link::CpToTun::Deliver { channel: to, frame } if to == channel => Some(frame),
            _ => None,
        })
        .collect()
}

/// Replay the capture's file-change and command `params` through CP. Live delivery and history
/// must reconstruct each whole record.
///
/// Mutation: put the raw-record check back in `native_event_excess`. Run:
/// the 64 KB file change is refused and never stored.
#[test]
fn every_child_edit_and_command_of_the_capture_is_stored_whole_and_delivered() {
    let capture: Vec<serde_json::Value> = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/subagents/codex/large-child.jsonl"
    ))
    .lines()
    .map(|line| serde_json::from_str(line).unwrap())
    .collect();
    let inputs: Vec<serde_json::Value> = capture
        .iter()
        .filter(|line| {
            matches!(
                line["params"]["item"]["type"].as_str(),
                Some("fileChange" | "commandExecution")
            )
        })
        .map(|line| line["params"].clone())
        .collect();
    assert_eq!(inputs.len(), 4, "two file-change and two command records");

    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = running_daemon(&cfg);
    let link = tunnel.collect(cp.clone());
    let mut shim = connect_and_route_owner(&cp, &cfg, &owner);
    send(
        &mut shim,
        &owner,
        "a1",
        child("running", None, Some("large")),
    );
    let id = child_id(&owner, "a1");
    eventually(&cfg, "the child row exists", |registry, _| {
        registry.get(&id).is_some()
    });
    for params in &inputs {
        send(
            &mut shim,
            &owner,
            "a1",
            serde_json::json!({"type": "record", "record": params}),
        );
    }
    let channel = format!("trace/{id}");
    eventually(&cfg, "all four records stored", |_, store| {
        store.range(&channel, 0, u64::MAX).unwrap().len() >= inputs.len()
    });

    let store = TraceStore::open(&cfg.store_dir, cfg.trace_cap_bytes).unwrap();
    let stored = store.range(&channel, 0, u64::MAX).unwrap();
    assert_eq!(stored.len(), inputs.len());
    let live = live_frames(&link, &channel);
    for (index, (input, record)) in inputs.iter().zip(&stored).enumerate() {
        let size = serde_json::to_vec(input).unwrap().len();
        assert_eq!(
            record.body.as_ref(),
            Some(input),
            "record {index} ({size} bytes) was not stored whole"
        );
        let (live_pieces, live_body) = joined_at(live.clone(), record.seq);
        assert_eq!(&live_body, input, "record {index} did not rejoin live");
        let history = store
            .range_page(&channel, record.seq, record.seq + 1, 0, 512, usize::MAX)
            .unwrap();
        let (history_pieces, history_body) = joined_at(history, record.seq);
        assert_eq!(
            &history_body, input,
            "record {index} did not rejoin from history"
        );
        if size > proto::frame::MAX_FRAME_BYTES {
            assert!(
                live_pieces > 1 && history_pieces > 1,
                "record {index} ({size} bytes) travelled in {live_pieces} live and \
                 {history_pieces} history pieces"
            );
        }
    }
    let large = inputs
        .iter()
        .filter(|input| serde_json::to_vec(input).unwrap().len() > proto::frame::MAX_FRAME_BYTES)
        .count();
    assert_eq!(
        large, 3,
        "the two file changes and the command completion are large"
    );
    assert!(
        !store
            .range(&format!("trace/{owner}"), 0, u64::MAX)
            .unwrap()
            .iter()
            .any(|frame| frame
                .body
                .as_ref()
                .is_some_and(|body| body["type"] == "native_adapter_refused")),
        "a capture record was refused"
    );
    drop(store);
    tunel_cp::testing::shutdown(&cp);
}

/// Records above `MAX_CHUNKED_BYTES` remain whole in storage and use omission markers for live
/// delivery and history.
#[test]
fn a_child_record_over_the_chunk_ceiling_is_stored_whole_and_marked_live_and_in_history() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = running_daemon(&cfg);
    let link = tunnel.collect(cp.clone());
    let mut shim = connect_and_route_owner(&cp, &cfg, &owner);
    send(
        &mut shim,
        &owner,
        "a1",
        child("running", None, Some("huge")),
    );
    let id = child_id(&owner, "a1");
    eventually(&cfg, "the child row exists", |registry, _| {
        registry.get(&id).is_some()
    });
    let event = record(&"x".repeat(tunel_cp::store::MAX_CHUNKED_BYTES + 1024));
    send(&mut shim, &owner, "a1", event.clone());
    let channel = format!("trace/{id}");
    eventually(&cfg, "the huge record stored", |_, store| {
        !store.range(&channel, 0, u64::MAX).unwrap().is_empty()
    });

    let store = TraceStore::open(&cfg.store_dir, cfg.trace_cap_bytes).unwrap();
    let stored = store.range(&channel, 0, u64::MAX).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0].body.as_ref(),
        Some(&event["record"]),
        "not stored whole"
    );
    let seq = stored[0].seq;
    let live: Vec<_> = live_frames(&link, &channel)
        .into_iter()
        .filter(|frame| frame.seq == seq)
        .collect();
    assert_eq!(live.len(), 1, "one live marker, not pieces");
    assert!(
        live[0].body.as_ref().unwrap()["omitted_bytes"].is_u64(),
        "the live frame is not the marker: {:?}",
        live[0]
            .body
            .as_ref()
            .map(|b| b.to_string().chars().take(200).collect::<String>())
    );
    let history = store
        .range_page(&channel, seq, seq + 1, 0, 512, usize::MAX)
        .unwrap();
    assert_eq!(history.len(), 1);
    assert!(
        history[0].body.as_ref().unwrap()["omitted_bytes"].is_u64(),
        "the history frame is not the marker"
    );
    drop(store);
    tunel_cp::testing::shutdown(&cp);
}

/// Older shims may send aggregated `turn/diff/updated` records. CP must drop them from child and
/// unattributed channels while preserving ordinary records.
///
/// Mutation: remove the `turn/diff/updated` drop in `Cp::on_native_record`.
/// Run: the stored-records assertion fails with the diff in the list.
#[test]
fn a_child_turn_diff_sent_straight_to_the_control_plane_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner_on(
        &cfg.registry_path,
        dir.path(),
        proto::harness::Harness::Codex,
        None,
    );
    let cp = running_daemon(&cfg);
    let link = tunnel.collect(cp.clone());
    let mut shim = connect_and_route_owner(&cp, &cfg, &owner);
    send(
        &mut shim,
        &owner,
        "a1",
        child("running", None, Some("differ")),
    );
    let id = child_id(&owner, "a1");
    eventually(&cfg, "the child row exists", |registry, _| {
        registry.get(&id).is_some()
    });

    let diff = |turn: &str| {
        serde_json::json!({"type":"record","record":{
            "method":"turn/diff/updated",
            "params":{"threadId":"t-child","turnId":turn,"diff":"--- a\n+++ b\n"}}})
    };
    let child_channel = format!("trace/{id}");
    let unattributed = format!("native-unattributed/{owner}");
    send(&mut shim, &owner, "a1", diff("turn-1"));
    send(&mut shim, &owner, "a1", record("child after the diff"));
    send(&mut shim, &owner, "unidentified", diff("turn-2"));
    send(
        &mut shim,
        &owner,
        "unidentified",
        record("unattributed after the diff"),
    );
    // Connection input is handled in order, so storing the later records proves both preceding
    // diffs were processed.
    eventually(&cfg, "both ordinary records stored", |_, store| {
        texts(store, &child_channel) == ["child after the diff"]
            && texts(store, &unattributed) == ["unattributed after the diff"]
    });

    let store = TraceStore::open(&cfg.store_dir, cfg.trace_cap_bytes).unwrap();
    for channel in [&child_channel, &unattributed] {
        let stored: Vec<_> = store
            .range(channel, 0, u64::MAX)
            .unwrap()
            .into_iter()
            .filter_map(|frame| frame.body)
            .collect();
        assert_eq!(
            stored.len(),
            1,
            "{channel} stored a record other than the ordinary one: {stored:?}"
        );
        let live = live_frames(&link, channel);
        assert!(
            live.iter().all(|frame| frame
                .body
                .as_ref()
                .is_none_or(|body| body["method"] != "turn/diff/updated")),
            "{channel} delivered a turn diff: {live:?}"
        );
    }
    drop(store);
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn sub_agents_ending_never_push_a_notification() {
    // Only the independent resident's exit may trigger a notification. Native-child
    // completion, failure and cancellation must remain silent.
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = running_daemon(&cfg);
    let link = tunnel.collect(cp.clone());
    let mut shim = connect_and_route_owner(&cp, &cfg, &owner);
    owner_trace(&mut shim, &owner, "owner is working");
    eventually(&cfg, "the owner came up as running", |registry, _| {
        registry
            .get(&owner)
            .is_some_and(|row| row.state == ResidentState::Running)
    });

    let endings = ["completed", "failed", "cancelled"];
    for (index, ending) in endings.iter().enumerate() {
        let agent = format!("child-{index}");
        send(
            &mut shim,
            &owner,
            &agent,
            child("running", None, Some(ending)),
        );
        send(&mut shim, &owner, &agent, record(&format!("{ending} work")));
        send(&mut shim, &owner, &agent, child(ending, None, None));
    }
    eventually(&cfg, "every child reached its ending", |registry, _| {
        endings.iter().enumerate().all(|(index, ending)| {
            registry
                .get(&child_id(&owner, &format!("child-{index}")))
                .and_then(|row| row.execution.native_state)
                .is_some_and(|state| state.as_wire() == *ending)
        })
    });
    window(
        Duration::from_millis(300),
        "an ending's push would have been queued",
    );
    assert!(
        link.notifications().is_empty(),
        "a sub-agent ending pushed a notification: {:?}",
        link.notifications()
    );
    assert!(
        link.bodies(proto::payload::RESIDENT_EXITED).is_empty(),
        "a sub-agent ending was published as a resident ending"
    );
    assert!(tunel_cp::testing::shim_is_connected(&cp, &owner));

    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn a_child_the_harness_announces_gets_its_own_row_and_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = running_daemon(&cfg);
    let mut shim = connect_and_route_owner(&cp, &cfg, &owner);
    let id = child_id(&owner, "a1");

    send(
        &mut shim,
        &owner,
        "a1",
        child("running", None, Some("seq-a")),
    );
    send(&mut shim, &owner, "a1", record("child seq-a done"));
    send(&mut shim, &owner, "a1", child("completed", None, None));
    eventually(
        &cfg,
        "the child row completed with its line",
        |registry, store| {
            registry.get(&id).is_some_and(|row| {
                row.parent_id.as_deref() == Some(owner.as_str())
                    && row.execution.native_state == Some(proto::payload::NativeState::Completed)
                    && row.execution.native_task_label.as_deref() == Some("seq-a")
                    && row.execution.scope == Some(proto::payload::NativeExecutionScope::OwnerUnit)
            }) && texts(store, &format!("trace/{id}")) == ["child seq-a done"]
        },
    );

    // Reactivation increments the generation while preserving child identity.
    send(&mut shim, &owner, "a1", child("running", None, None));
    eventually(
        &cfg,
        "the follow-up reactivated the same row",
        |registry, _| {
            registry.get(&id).is_some_and(|row| {
                row.execution.native_state == Some(proto::payload::NativeState::Running)
                    && row.execution.native_generation == 2
            })
        },
    );
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert_eq!(registry.list().len(), 2, "one owner and one child");
    let store = TraceStore::open(&cfg.store_dir, cfg.trace_cap_bytes).unwrap();
    assert!(
        texts(&store, &format!("trace/{owner}")).is_empty(),
        "nothing reached the owner"
    );
    drop((registry, store));
    tunel_cp::testing::shutdown(&cp);
}

/// Applies `states` in order and waits for both `want` and `generation`.
fn child_ends_as(states: &[&str], want: proto::payload::NativeState, generation: u64) {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = running_daemon(&cfg);
    let mut shim = connect_and_route_owner(&cp, &cfg, &owner);
    let id = child_id(&owner, "a1");
    for state in states {
        send(&mut shim, &owner, "a1", child(state, None, Some("seq-a")));
    }
    // The final record confirms that every preceding state event was handled.
    send(&mut shim, &owner, "a1", record("end of sequence"));
    eventually(&cfg, "the sequence was handled", |registry, store| {
        texts(store, &format!("trace/{id}")) == ["end of sequence"]
            && registry.get(&id).is_some_and(|row| {
                row.execution.native_state == Some(want)
                    && row.execution.native_generation == generation
            })
    });
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn a_message_to_a_finished_child_leaves_it_completed() {
    child_ends_as(
        &["running", "completed", "discovered"],
        proto::payload::NativeState::Completed,
        1,
    );
}

#[test]
fn an_unloaded_running_child_becomes_unknown() {
    child_ends_as(
        &["running", "unknown"],
        proto::payload::NativeState::Unknown,
        1,
    );
}

#[test]
fn an_unloaded_notice_after_completion_leaves_it_completed() {
    child_ends_as(
        &["running", "completed", "unknown"],
        proto::payload::NativeState::Completed,
        1,
    );
}

#[test]
fn a_new_turn_after_completion_reopens_the_child() {
    child_ends_as(
        &["running", "completed", "running"],
        proto::payload::NativeState::Running,
        2,
    );
}

#[test]
fn a_grandchild_hangs_from_its_parent_and_an_unknown_parent_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = running_daemon(&cfg);
    let mut shim = connect_and_route_owner(&cp, &cfg, &owner);
    send(
        &mut shim,
        &owner,
        "outer",
        child("running", None, Some("outer")),
    );
    send(
        &mut shim,
        &owner,
        "stray",
        child("running", Some("nobody"), None),
    );
    send(
        &mut shim,
        &owner,
        "inner",
        child("running", Some("outer"), Some("inner")),
    );
    let (outer, inner) = (child_id(&owner, "outer"), child_id(&owner, "inner"));
    eventually(
        &cfg,
        "the grandchild row under the outer child",
        |registry, _| {
            registry
                .get(&inner)
                .is_some_and(|row| row.parent_id.as_deref() == Some(outer.as_str()))
        },
    );
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert!(
        registry.get(&child_id(&owner, "stray")).is_none(),
        "an unknown parent is not guessed"
    );
    drop(registry);
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn a_record_no_child_owns_goes_to_the_unidentified_channel_never_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let _retired = seed_native_binding(
        &cfg,
        &owner,
        "retired",
        proto::payload::NativeState::Completed,
        true,
    );
    let cp = running_daemon(&cfg);
    let mut shim = connect_and_route_owner(&cp, &cfg, &owner);
    send(
        &mut shim,
        &owner,
        tunel_cp::native::UNIDENTIFIED_AGENT,
        record("nobody keyed this"),
    );
    send(
        &mut shim,
        &owner,
        "never-announced",
        record("an unknown child"),
    );
    send(&mut shim, &owner, "retired", record("a retired child"));
    let channel = format!("native-unattributed/{owner}");
    eventually(&cfg, "all three on the unidentified channel", |_, store| {
        texts(store, &channel) == ["nobody keyed this", "an unknown child", "a retired child"]
    });
    let store = TraceStore::open(&cfg.store_dir, cfg.trace_cap_bytes).unwrap();
    assert!(texts(&store, &format!("trace/{owner}")).is_empty());
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert!(
        registry.get(&child_id(&owner, "never-announced")).is_none(),
        "a record creates no row"
    );
    drop((registry, store));
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn foreign_first_native_event_does_not_promote_or_mutate_parent_trace() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(CountingLauncher::default())).unwrap());
    let serving = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(serving);
    });

    let mut shim = std::os::unix::net::UnixStream::connect(&cfg.adapter_socket).unwrap();
    writeln!(
        shim,
        "{}",
        serde_json::json!({
            "op": "native_event",
            "model_id": owner,
            "envelope": {
                "harness_session_id": "foreign-session",
                "native_agent_id": "child-a",
                "native_generation": null,
                "source_cursor": 1,
                "event": { "type": "record", "record": { "type": "assistant", "text": "foreign" } }
            }
        })
    )
    .unwrap();
    shim.flush().unwrap();
    window(
        Duration::from_millis(100),
        "a foreign event would have been handled",
    );

    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let row = registry.get(&owner).unwrap();
    assert_eq!(row.state, ResidentState::Starting);
    assert_eq!(row.session_id.as_deref(), Some("session-a"));
    assert_eq!(registry.list().len(), 1);
    let trace = TraceStore::open(&cfg.store_dir, cfg.trace_cap_bytes).unwrap();
    assert!(trace
        .range(&format!("trace/{owner}"), 0, u64::MAX)
        .unwrap()
        .is_empty());
    drop(registry);
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn foreign_first_native_event_does_not_replace_owner_connection() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(CountingLauncher::default())).unwrap());
    let serving = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(serving);
    });

    let mut valid = std::os::unix::net::UnixStream::connect(&cfg.adapter_socket).unwrap();
    writeln!(
        valid,
        "{}",
        serde_json::json!({"op":"hello","model_id":owner})
    )
    .unwrap();
    valid.flush().unwrap();
    wait("the valid owner connection to register", || {
        Ok(tunel_cp::testing::send_to_resident(&cp, &owner, "ready").ok())
    });
    valid
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let mut reader = std::io::BufReader::new(valid.try_clone().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["text"],
        "ready"
    );

    let mut foreign = std::os::unix::net::UnixStream::connect(&cfg.adapter_socket).unwrap();
    writeln!(
        foreign,
        "{}",
        serde_json::json!({
            "op":"native_event",
            "model_id":owner,
            "envelope":{
                "harness_session_id":"foreign-session",
                "native_agent_id":"child-a",
                "native_generation":null,
                "source_cursor":1,
                "event":{"type":"record","record":{"type":"assistant","text":"foreign"}}
            }
        })
    )
    .unwrap();
    foreign.flush().unwrap();
    foreign
        .shutdown(std::net::Shutdown::Write)
        .expect("close rejected connection input after its first event");
    foreign
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let mut closed = [0u8; 1];
    assert_eq!(std::io::Read::read(&mut foreign, &mut closed).unwrap(), 0);

    tunel_cp::testing::send_to_resident(&cp, &owner, "still-routable").unwrap();
    line.clear();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["text"], "still-routable");

    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn a_retired_child_announced_again_is_refused_before_any_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let _key = seed_native_binding(
        &cfg,
        &owner,
        "child-tombstoned",
        proto::payload::NativeState::Completed,
        true,
    );
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(CountingLauncher::default())).unwrap());
    let serving = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(serving);
    });
    let owner_shim = connect_and_route_owner(&cp, &cfg, &owner);
    let before = std::fs::read(&cfg.registry_path).unwrap();
    let envelope = tunel_cp::native::NativeEventEnvelope {
        harness_session_id: "session-a".into(),
        native_agent_id: "child-tombstoned".into(),
        native_generation: None,
        source_cursor: 1,
        event: tunel_cp::native::NativeEventKind::Child {
            parent: None,
            label: None,
            name: None,
            state: proto::payload::NativeState::Running,
        },
    };

    let result = tunel_cp::testing::validate_current_native_envelope(&cp, &owner, &envelope);
    assert!(
        result.is_err(),
        "a durable tombstone refuses a child the harness announces again"
    );
    assert_eq!(std::fs::read(&cfg.registry_path).unwrap(), before);
    let trace = TraceStore::open(&cfg.store_dir, cfg.trace_cap_bytes).unwrap();
    assert!(trace
        .range(&format!("trace/{owner}"), 0, u64::MAX)
        .unwrap()
        .is_empty());
    assert!(trace
        .range(&format!("trace/{}", _key.stable_id()), 0, u64::MAX)
        .unwrap()
        .is_empty());
    tunel_cp::testing::send_to_resident(&cp, &owner, "still-routable").unwrap();
    let mut reader = std::io::BufReader::new(owner_shim.try_clone().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["text"],
        "still-routable"
    );
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn hard_stop_and_handoff_of_native_id_never_widen_to_owner_unit() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let key = NativeKey {
        execution_owner_id: owner.clone(),
        harness_session_id: "session-a".into(),
        native_agent_id: "child-a".into(),
    };
    let native_id;
    {
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        native_id = registry
            .adopt_native(
                key,
                NativeObservation {
                    scope: proto::payload::NativeExecutionScope::OwnerUnit,
                    state: proto::payload::NativeState::Running,
                    capabilities: proto::payload::NativeCapabilities::default(),
                    display_name_hint: None,
                    reported_cwd: None,
                    new_activation: false,
                },
                |_| NativeAdmission::Allowed,
            )
            .unwrap()
            .0;
    }
    let mut durable: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&cfg.registry_path).unwrap()).unwrap();
    durable[&native_id]["state_since"] = serde_json::json!(0);
    let owner_id = durable[&native_id]["execution"]["execution_owner_id"]
        .as_str()
        .unwrap()
        .to_owned();
    durable[&owner_id]["state_since"] = serde_json::json!(proto::frame::now_ms());
    std::fs::write(&cfg.registry_path, serde_json::to_vec(&durable).unwrap()).unwrap();
    let launcher = Arc::new(CountingLauncher::default());
    let cp = Cp::open(cfg.clone(), launcher.clone()).unwrap();

    tunel_cp::testing::reconcile_records(&cp);

    let stop = cp.stop_resident(&native_id, StopMode::Stop).unwrap_err();
    assert!(stop.to_string().contains("no independent unit"));
    let handoff = cp.handoff(&native_id).unwrap_err();
    assert!(handoff.to_string().contains("cannot be handed off"));
    assert_eq!(
        tunel_cp::testing::resume_resident(&cp, &native_id, None).unwrap(),
        "native"
    );
    assert_eq!(
        tunel_cp::testing::forget_resident(&cp, &native_id).unwrap(),
        "native"
    );
    assert_eq!(launcher.stops.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        launcher.launches.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(launcher.probes.load(std::sync::atomic::Ordering::SeqCst), 0);
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert_eq!(
        registry.get(&native_id).unwrap().state,
        ResidentState::Running
    );
}

/// The daemon ignores bindings from the owner's earlier session during startup. Refusing startup over
/// stale display data would take the control plane down after a deploy.
#[test]
fn a_binding_from_an_owners_earlier_session_does_not_stop_the_daemon_starting() {
    let dir = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, dir.path());
    let owner = reserve_owner(&cfg.registry_path, dir.path());
    let store = tunel_cp::native::NativeStore::open(&cfg.store_dir).unwrap();
    store
        .bind_child(
            NativeKey {
                execution_owner_id: owner.clone(),
                harness_session_id: "session-a".into(),
                native_agent_id: "from-before".into(),
            },
            "session-a",
            None,
            None,
            1,
        )
        .unwrap();
    drop(store);
    {
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        let mut row = registry.get(&owner).unwrap().clone();
        row.session_id = Some("session-b".into());
        registry.insert(row).unwrap();
    }
    let cp = Cp::new(cfg.clone(), Arc::new(CountingLauncher::default()));
    assert!(cp.is_ok(), "startup refused: {:?}", cp.err());
    tunel_cp::testing::shutdown(&cp.unwrap());
}
