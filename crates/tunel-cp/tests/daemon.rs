#[path = "support/residents.rs"]
mod owned_residents;
use owned_residents::Residents;
use proto::link::{CpToTun, TunToCp};
use proto::testing::{wait, wait_past, window, PROCESS_START, WAIT};
use sha2::Digest as _;
use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;
use tunel_cp::adapter::{McpRequest, ShimToCp};
use tunel_cp::daemon::{Cp, CpConfig, StopMode, MAX_HISTORY_BYTES};
use tunel_cp::launcher::{
    ChildLauncher, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome,
};
use tunel_cp::registry::ResidentState;
use tunel_cp::store::{joined_body, TraceStore, MAX_CHUNKED_BYTES, MAX_DELIVER_BYTES};
use tunneld::hub::Hub;

/// Start no processes so tests can send shim messages directly and control their order.
struct NoLaunch;

impl ResidentLauncher for NoLaunch {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    /// The fixture accepts test connections without peer verification to isolate binding rules. The real
    /// `ChildLauncher` test `a_connection_that_is_not_the_residents_own_cannot_speak_for_it`
    /// checks process identity.
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    /// Return unknown liveness because this fixture launches no process. Socket tests supply
    /// their own shim connections.
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

/// The launcher records launch specs without starting a process so tests can inspect launch parameters.
#[derive(Default)]
struct RecordingLaunch {
    specs: std::sync::Mutex<Vec<LaunchSpec>>,
}

impl RecordingLaunch {
    fn last_spec(&self) -> Option<LaunchSpec> {
        self.specs.lock().expect("specs").last().cloned()
    }
}

impl ResidentLauncher for RecordingLaunch {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.specs.lock().expect("specs").push(spec.clone());
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    /// Peer identity is irrelevant here because this fixture launches no process and its tests
    /// do not drive the adapter socket.
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    /// Return unknown liveness because no process was launched.
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

fn fixture(name: &str) -> String {
    std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
        .join(name)
        .display()
        .to_string()
}

/// The fake tunnel accepts the control-plane connection on the socket normally bound by `tunneld`.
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

    fn bind_in(base: &std::path::Path) -> Self {
        let dir = tempfile::tempdir_in(base).unwrap();
        // The test's workspace scratch path may exceed sockaddr_un when
        // absolute; this relative spelling names the same in-scope socket.
        let path = current_dir_relative(&dir.path().join("cp.sock"));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        Self {
            _dir: dir,
            path,
            listener,
        }
    }

    /// The helper reuses the shared collector on this listener. These tests construct `Cp::new` to bind a
    /// real adapter socket instead of using a one-shot handle.
    fn collect(&self, cp: Arc<Cp>) -> tunel_cp::testing::CollectedLink {
        tunel_cp::testing::collect(cp, self.listener.try_clone().expect("clone the listener"))
    }
}

fn config(t: &FakeTunnel, dir: &std::path::Path) -> CpConfig {
    config_for_tunnel_socket(&t.path, dir)
}

fn config_for_tunnel_socket(tunnel_socket: &std::path::Path, dir: &std::path::Path) -> CpConfig {
    let adapter_socket = current_dir_relative(&dir.join("adapter.sock"));
    CpConfig {
        registry_path: dir.join("registry.json"),
        store_dir: dir.join("store"),
        adapter_socket,
        tunnel_socket: tunnel_socket.to_path_buf(),
        resident_bin: std::path::PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
        claude_bin: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh").into(),
        codex_bin: "codex".to_string(),
        allowed_tools: Some("Bash".into()),
        heartbeat_ms: 50,
        browse_root: None,
        preview_socket: None,
        // Use default ceilings. Resource-limit cases supply their own values.
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    }
}

fn current_dir_relative(path: &std::path::Path) -> std::path::PathBuf {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| {
            path.strip_prefix(cwd)
                .ok()
                .map(std::path::Path::to_path_buf)
        })
        .unwrap_or_else(|| path.to_path_buf())
}

fn coordinator_launch_frame(
    path: &std::path::Path,
    harness: proto::harness::Harness,
    nonce: &str,
) -> proto::frame::Frame {
    proto::frame::Frame {
        v: 1,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: "launch".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({
            "payload": serde_json::json!({
                "action": "launch",
                "path": path,
                "create": true,
                "harness": harness,
                "coordinator": true,
                "nonce": nonce,
                "issued_at": proto::frame::now_ms(),
            }).to_string(),
            "sig": "checked-by-tunneld",
        })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn dispatch_and_settle_launch(cp: &Arc<Cp>, frame: proto::frame::Frame) {
    tunel_cp::testing::deliver(
        cp,
        TunToCp::Inbound {
            device_id: "d1".into(),
            frame,
        },
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(cp));
}

fn fake_codex_version_bin(path: &std::path::Path, version: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(
        path,
        format!(
            "#!/bin/sh\n[ \"$1\" = --version ] || exit 19\nprintf '%s\\n' '{}'\n",
            version
        ),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn coordinator_launch_requires_enabled_harness_mcp() {
    use tunel_cp::registry::Registry;

    for (label, harness, codex_version) in [
        ("claude", proto::harness::Harness::ClaudeCode, None),
        // Codex admission checks the first version line's harness name rather than enforcing a
        // version range.
        (
            "unsupported-codex",
            proto::harness::Harness::Codex,
            Some("2.1.296 (Claude Code)"),
        ),
    ] {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspaces");
        std::fs::create_dir_all(&root).unwrap();
        let target = root.join(format!("new-{label}"));
        let launcher = Arc::new(RecordingLaunch::default());
        let mut cfg = config(&tunnel, dir.path());
        cfg.browse_root = Some(root);
        if let Some(version) = codex_version {
            let binary = dir.path().join("fake-codex");
            fake_codex_version_bin(&binary, version);
            cfg.codex_bin = binary.display().to_string();
        }
        let cp = Arc::new(Cp::open(cfg.clone(), launcher.clone()).unwrap());
        let link = tunnel.collect(cp.clone());

        dispatch_and_settle_launch(
            &cp,
            coordinator_launch_frame(&target, harness, &format!("n-{label}")),
        );

        let acks = link.bodies("launch_ack");
        assert_eq!(acks.len(), 1, "{label}: {acks:?}");
        assert_eq!(acks[0]["result"], "refused", "{label}: {acks:?}");
        assert!(!target.exists(), "{label} created an unsupported target");
        assert!(
            Registry::load_or_create(&cfg.registry_path)
                .unwrap()
                .list()
                .is_empty(),
            "{label} wrote a coordinator registry row"
        );
        assert!(
            launcher.specs.lock().unwrap().is_empty(),
            "{label} entered the launcher"
        );
    }

    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspaces");
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("new-codex");
    let binary = dir.path().join("fake-codex");
    fake_codex_version_bin(&binary, "codex-cli 0.157.0");
    let launcher = Arc::new(RecordingLaunch::default());
    let mut cfg = config(&tunnel, dir.path());
    cfg.browse_root = Some(root);
    cfg.codex_bin = binary.display().to_string();
    let cp = Arc::new(Cp::open(cfg.clone(), launcher.clone()).unwrap());
    let link = tunnel.collect(cp.clone());

    dispatch_and_settle_launch(
        &cp,
        coordinator_launch_frame(&target, proto::harness::Harness::Codex, "n-codex"),
    );

    let ack = link.bodies("launch_ack").pop().unwrap();
    assert_eq!(ack["result"], "started", "{ack}");
    let model_id = ack["model_id"].as_str().expect("started launch id");
    let record = cp.record(model_id).expect("supported coordinator row");
    assert!(record.capabilities.coordinator);
    assert_eq!(record.harness, proto::harness::Harness::Codex);
    assert!(target.is_dir());
    assert_eq!(launcher.specs.lock().unwrap().len(), 1);

    let shim = tunel_cp::testing::connect_shim(&cp, model_id);
    tunel_cp::testing::deliver_registered_shim_message(
        &cp,
        ShimToCp::McpRequest {
            model_id: model_id.into(),
            request_id: "coordinator-tools".into(),
            request: McpRequest::ListTools,
        },
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    let tools = response["response"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "list_residents"));
    assert!(tools.iter().any(|tool| tool["name"] == "send_message"));
}

#[test]
fn measured_claude_coordinator_launch_creates_a_named_resident() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspaces");
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("claude-coordinator");
    let binary = dir.path().join("claude-version");
    fake_codex_version_bin(&binary, "2.1.296 (Claude Code)");
    let launcher = Arc::new(RecordingLaunch::default());
    let mut cfg = config(&tunnel, dir.path());
    cfg.browse_root = Some(root);
    cfg.claude_bin = binary.display().to_string();
    let cp = Arc::new(Cp::open(cfg, launcher.clone()).unwrap());
    let link = tunnel.collect(cp.clone());
    dispatch_and_settle_launch(
        &cp,
        coordinator_launch_frame(
            &target,
            proto::harness::Harness::ClaudeCode,
            "claude-coordinator",
        ),
    );
    let ack = link.bodies("launch_ack").pop().unwrap();
    assert_eq!(ack["result"], "started", "{ack}");
    let row = cp.record(ack["model_id"].as_str().unwrap()).unwrap();
    assert!(row.capabilities.coordinator);
    assert_eq!(row.harness, proto::harness::Harness::ClaudeCode);
    assert_eq!(launcher.specs.lock().unwrap().len(), 1);
}

#[test]
fn the_daemon_streams_heartbeat_models_and_resident_traces_to_the_tunnel() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let store_dir = cfg.store_dir.clone();

    let launcher = Arc::new(ChildLauncher::default());
    let _residents = Residents::new(launcher.clone(), cfg.registry_path.clone());
    let cp = Cp::new(cfg, launcher).unwrap();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "be useful").unwrap();
    let model_id = cp
        .start_resident(&proj, &mandate, Some("be useful"))
        .unwrap();
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    let mut saw_heartbeat = false;
    let mut saw_models = false;
    let mut delivered_trace: Option<(String, u64)> = None;
    let mut line = String::new();
    for _ in 0..40 {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let CpToTun::Deliver { frame, .. } = serde_json::from_str::<CpToTun>(&line).unwrap() else {
            continue;
        };
        match frame.kind.as_str() {
            "heartbeat" => saw_heartbeat = true,
            "models" => {
                let models = frame.body.as_ref().unwrap()["models"]
                    .as_array()
                    .unwrap()
                    .clone();
                if models.iter().any(|m| m["id"] == model_id.as_str()) {
                    saw_models = true;
                }
            }
            "trace" => delivered_trace = Some((frame.channel.clone(), frame.seq)),
            _ => {}
        }
        if saw_heartbeat && saw_models && delivered_trace.is_some() {
            break;
        }
    }
    assert!(
        saw_heartbeat,
        "no heartbeat — the phone's kill-switch alarm depends on it"
    );
    assert!(
        saw_models,
        "the resident never appeared on the activity map"
    );
    let (channel, seq) = delivered_trace.expect("the resident's trace never reached the tunnel");
    assert_eq!(channel, format!("trace/{model_id}"));

    // Store before delivery so scrollback is durable across restarts. Find the file by its
    // frames' channel rather than duplicating the percent-encoding mapping.
    let mut found = false;
    for entry in store_dir.read_dir().unwrap() {
        let path = entry.unwrap().path();
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap();
        // Ignore an incomplete final line because the daemon can still be appending it.
        for f in text
            .lines()
            .filter_map(|l| serde_json::from_str::<proto::frame::Frame>(l).ok())
        {
            if f.channel == channel && f.seq == seq {
                assert_eq!(f.kind, "trace");
                found = true;
            }
        }
    }
    assert!(
        found,
        "seq {seq} was delivered to the tunnel but is not in {channel} on disk"
    );

    // Read history through the link to check the persisted records can be replayed.
    let req = TunToCp::RangeRequest {
        device_id: "d1".into(),
        channel: format!("trace/{model_id}"),
        from_seq: 1,
        to_seq: 2,
        from_part: 0,
        ask: 0,
    };
    writeln!(writer, "{}", serde_json::to_string(&req).unwrap()).unwrap();
    writer.flush().unwrap();
    for _ in 0..40 {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        if let Ok(CpToTun::History { frames, .. }) = serde_json::from_str::<CpToTun>(&line) {
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].seq, 1);
            return;
        }
    }
    panic!("no History reply to the range request");
}

#[test]
fn a_second_daemon_does_not_take_over_a_live_ones_socket() {
    // Independent sequence caches in two daemons would corrupt their shared registry and
    // channels. Refuse the second daemon before it can unlink the first socket.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();

    let _first = Cp::new(cfg.clone(), Arc::new(NoLaunch)).unwrap();
    let err = match Cp::new(cfg, Arc::new(NoLaunch)) {
        Ok(_) => panic!("a second daemon must be refused"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("already owns"),
        "unhelpful error: {err}"
    );
    // The original socket must remain connectable after the second daemon is refused.
    std::os::unix::net::UnixStream::connect(&adapter).expect("the live socket survived");
}

/// Supply each liveness verdict deterministically during daemon startup.
struct SaysLiveness(Liveness);

impl ResidentLauncher for SaysLiveness {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        self.0.clone()
    }
}

/// Retry only singleton-lock refusals in this test. A forked child inherits the old lock
/// descriptor until exec closes it, so dropping the previous `Cp` may not release the flock
/// immediately. A deliberate in-flight fork produced 200 refusals in 200 attempts. Production
/// admission still refuses an owned socket immediately. The daemon normally retains its guard
/// for its entire lifetime.
fn restarted_cp(cfg: CpConfig, launcher: Arc<dyn ResidentLauncher>) -> Cp {
    wait(
        "the restarted control plane to get the socket",
        || match Cp::new(cfg.clone(), launcher.clone()) {
            Ok(cp) => Ok(Some(cp)),
            Err(err) if format!("{err:#}").contains("already owns") => Ok(None),
            Err(err) => Err(format!("{err:#}")),
        },
    )
}

/// The helper leaves a registry record after dropping the control plane to model restart recovery.
fn abandoned_record(
    dir: &std::path::Path,
    tunnel: &FakeTunnel,
    verdict: Liveness,
) -> (CpConfig, String) {
    let cfg = config(tunnel, dir);
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "be useful").unwrap();
    let first = Cp::new(cfg.clone(), Arc::new(SaysLiveness(verdict))).unwrap();
    let id = first
        .start_resident(&proj, &mandate, Some("be useful"))
        .unwrap();
    drop(first);
    (cfg, id)
}

#[test]
fn a_restarted_control_plane_does_not_keep_claiming_a_resident_that_is_gone() {
    // A restart can inherit records whose units have already ended. Reconcile them rather than
    // displaying a running resident without a process.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cfg, id) = abandoned_record(dir.path(), &tunnel, Liveness::Gone);
    // Age beyond the startup deadline so reconciliation examines this inherited record.
    age_record(&cfg.registry_path, &id);

    let restarted = restarted_cp(cfg, Arc::new(SaysLiveness(Liveness::Gone)));
    restarted.reconcile();

    let rec = restarted
        .record(&id)
        .expect("the record survived the restart");
    assert_eq!(
        rec.state,
        ResidentState::Stopped,
        "a resident the launcher reports gone is still claimed as {}",
        rec.state.as_wire()
    );
    assert!(
        rec.reason.is_some(),
        "a resident stopped by something the user did not choose must say why"
    );
}

#[test]
fn a_restarted_control_plane_does_not_write_off_a_resident_it_cannot_read() {
    // Unknown liveness must not produce `Stopped`, which permits resume and irreversible
    // removal while a harness may still be writing. This record never received a harness
    // message, so `Unreachable` retains a stop action without claiming termination.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let unknown = Liveness::Unknown("the bus was busy".into());
    let (cfg, id) = abandoned_record(dir.path(), &tunnel, unknown.clone());
    // Age beyond the deadline so reconciliation actually examines the record.
    age_record(&cfg.registry_path, &id);

    let restarted = restarted_cp(cfg, Arc::new(SaysLiveness(unknown)));
    restarted.reconcile();

    let rec = restarted.record(&id).expect("the record survived");
    assert_eq!(
        rec.state,
        ResidentState::Unreachable,
        "an unreadable state was read as something it does not say"
    );
    assert!(
        rec.reason.is_some(),
        "a resident the user cannot act on must say why"
    );
}

/// Supply both confirmed absence and the memory-limit journal result queried by
/// reconciliation.
struct SweptGone {
    at_a_limit: bool,
}

impl ResidentLauncher for SweptGone {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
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
    fn oom_killed(&self, _unit: &str, _since_ms: u64) -> bool {
        self.at_a_limit
    }
}

/// The helper models an established resident whose death was not observed through its shim.
fn make_running(registry_path: &std::path::Path, model_id: &str) {
    let mut registry = tunel_cp::registry::Registry::load_or_create(registry_path).unwrap();
    registry
        .apply(model_id, &tunel_cp::lifecycle::Event::HarnessSpoke)
        .unwrap()
        .expect("a harness speaking moves a starting record");
}

/// Release the registry file lock as soon as the queued trace marks have been copied.
fn marks_owed(
    registry_path: &std::path::Path,
    model_id: &str,
) -> Vec<tunel_cp::registry::Obligation> {
    tunel_cp::registry::Registry::load_or_create(registry_path)
        .unwrap()
        .get(model_id)
        .expect("the record is registered")
        .marks_owed
        .clone()
}

/// The control plane must record a memory-limit explanation because the shim is killed with
/// the unit and cannot report its own termination.
#[test]
fn a_resident_stopped_at_a_ceiling_says_so_rather_than_merely_being_gone() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cfg, id) = abandoned_record(dir.path(), &tunnel, Liveness::Gone);
    let registry_path = cfg.registry_path.clone();
    make_running(&registry_path, &id);
    age_record(&registry_path, &id);

    let restarted = restarted_cp(cfg, Arc::new(SweptGone { at_a_limit: true }));
    restarted.reconcile();

    let rec = restarted.record(&id).expect("the record survived");
    assert_eq!(rec.state, ResidentState::Stopped, "{:?}", rec.state);
    assert_eq!(
        rec.reason.as_deref(),
        Some("stopped at a memory limit"),
        "a resident the machine stopped must say what stopped it"
    );
    // Queue the stopped trace mark with the same explanation so it remains available after the
    // activity map changes.
    let owed = marks_owed(&registry_path, &id);
    assert_eq!(owed.len(), 1, "a ceiling kill owed no mark: {owed:?}");
    assert_eq!(
        serde_json::to_value(owed[0].mark).unwrap(),
        serde_json::json!("stopped")
    );
    assert!(
        owed[0]
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("memory limit")),
        "the trace record does not say why: {:?}",
        owed[0].reason
    );
}

/// The control case prevents an unconditional memory-limit explanation from passing the
/// positive case.
#[test]
fn a_resident_that_is_merely_gone_is_not_captioned_with_a_ceiling() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cfg, id) = abandoned_record(dir.path(), &tunnel, Liveness::Gone);
    let registry_path = cfg.registry_path.clone();
    make_running(&registry_path, &id);
    age_record(&registry_path, &id);

    let restarted = restarted_cp(cfg, Arc::new(SweptGone { at_a_limit: false }));
    restarted.reconcile();

    let rec = restarted.record(&id).expect("the record survived");
    assert_eq!(rec.state, ResidentState::Stopped, "{:?}", rec.state);
    let reason = rec.reason.unwrap_or_default();
    assert!(
        !reason.contains("memory limit"),
        "a resident nothing killed at a ceiling was captioned with one: {reason}"
    );
    assert!(
        !reason.is_empty(),
        "a resident stopped by something the user did not choose must still say why"
    );
}

#[test]
fn a_resident_cannot_report_another_residents_exit() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();

    let cp = Cp::new(cfg, Arc::new(NoLaunch)).unwrap();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let victim = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    // Use distinct workspaces to isolate shim identity. Independent residents may also share a
    // workspace.
    let proj2 = dir.path().join("proj2");
    std::fs::create_dir_all(&proj2).unwrap();
    let mandate2 = proj2.join("mandate.md");
    std::fs::write(&mandate2, "x").unwrap();
    let liar = cp.start_resident(&proj2, &mandate2, Some("x")).unwrap();
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream);

    // Bind the connection to `liar` before attempting to report an exit for `victim`.
    let mut shim = std::os::unix::net::UnixStream::connect(&adapter).unwrap();
    for msg in [
        serde_json::json!({ "op": "trace", "model_id": liar, "record": { "type": "assistant" } }),
        serde_json::json!({ "op": "exited", "model_id": victim, "code": 0 }),
    ] {
        writeln!(shim, "{msg}").unwrap();
    }
    shim.flush().unwrap();

    let mut line = String::new();
    let mut victim_state = String::new();
    for _ in 0..80 {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        assert_ne!(
            frame.kind, "resident_exited",
            "a resident forged another's exit"
        );
        if frame.kind == "models" {
            for m in frame.body.as_ref().unwrap()["models"].as_array().unwrap() {
                if m["id"] == victim.as_str() {
                    victim_state = m["state"].as_str().unwrap().to_string();
                }
            }
        }
    }
    // An exit from another resident must not change the victim's published state.
    assert_eq!(
        victim_state, "starting",
        "the forged exit reached the activity map"
    );
}

/// Residents share the socket owner's account and can open the adapter socket. Verify the
/// kernel peer identity before accepting any claim to speak for a resident.
#[test]
fn a_connection_that_is_not_the_residents_own_cannot_speak_for_it() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&tunnel, dir.path());
    // Keep a live connected victim while another process forges its exit.
    cfg.claude_bin = fixture("idle-claude.sh");
    let adapter = cfg.adapter_socket.clone();
    let launcher = Arc::new(ChildLauncher::default());
    let _residents = Residents::new(launcher.clone(), cfg.registry_path.clone());
    let cp = Arc::new(Cp::new(cfg, launcher).unwrap());

    let accepter = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(accepter);
    });
    let feeder = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&feeder));
    let (stream, _) = tunnel.listener.accept().unwrap();
    // Bound reads because this link loop emits no heartbeat and can remain open without
    // sending data.
    stream
        .set_read_timeout(Some(std::time::Duration::from_millis(500)))
        .unwrap();
    let mut reader = BufReader::new(stream);

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let victim = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    // Wait for the real victim shim to register before attempting the forged exit.
    wait_past(PROCESS_START, "the victim's own shim to register", || {
        Ok((cp.registry_state(&victim) == Some(ResidentState::Running)).then_some(()))
    });

    // Any process under the operator's account can open this socket.
    let mut liar = std::os::unix::net::UnixStream::connect(&adapter).unwrap();
    writeln!(
        liar,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": victim, "code": 0 })
    )
    .unwrap();
    liar.flush().unwrap();
    // A refused connection closes after the daemon reads the message. Bound the read too so an
    // incorrectly accepted connection cannot hang the test.
    liar.set_read_timeout(Some(WAIT)).unwrap();
    let _ = std::io::Read::read(&mut liar, &mut [0u8; 1]);

    // Observe before stopping so cleanup cannot manufacture the expected state.
    let mut exit_frame = false;
    let mut exit_push = false;
    let mut line = String::new();
    for _ in 0..40 {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        match serde_json::from_str::<CpToTun>(&line) {
            Ok(CpToTun::Deliver { frame, .. }) => exit_frame |= frame.kind == "resident_exited",
            Ok(CpToTun::Notify { kind, .. }) => exit_push |= kind.as_wire() == "resident_exited",
            _ => {}
        }
    }
    let state = cp.registry_state(&victim);
    let still_reachable = tunel_cp::testing::send_to_resident(&cp, &victim, "still there");
    let stopped = cp.stop_resident(&victim, StopMode::Stop);

    assert!(!exit_frame, "a forged exit reached the phone");
    assert!(!exit_push, "a forged exit woke the phone with a push");
    // The unverified exit must leave the victim's activity state unchanged.
    assert_eq!(
        state,
        Some(tunel_cp::registry::ResidentState::Running),
        "the forged exit reached the activity map"
    );
    // An exit also unregisters the shim. Check chat still reaches it, or a forged exit could
    // leave a running resident undeliverable.
    still_reachable.expect("the victim's shim socket was unregistered by another connection");
    assert_eq!(stopped.unwrap(), "stopped");
}

#[test]
fn the_registry_entry_exists_before_the_process_starts() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let registry_path = cfg.registry_path.clone();

    let launcher = Arc::new(ChildLauncher::default());
    let _residents = Residents::new(launcher.clone(), cfg.registry_path.clone());
    let cp = Cp::new(cfg, launcher).unwrap();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let model_id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let text = std::fs::read_to_string(&registry_path).unwrap();
    assert!(
        text.contains(&model_id),
        "a running resident must be registered: {text}"
    );
}

fn shim_connection(socket: &std::path::Path, model_id: &str) -> std::os::unix::net::UnixStream {
    let sock = std::os::unix::net::UnixStream::connect(socket).unwrap();
    sock.set_read_timeout(Some(WAIT)).unwrap();
    let mut w = sock.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "hello", "model_id": model_id })
    )
    .unwrap();
    w.flush().unwrap();
    sock
}

/// A delivered probe establishes that this socket is registered for the resident.
fn receives_a_message(
    cp: &Cp,
    sock: &std::os::unix::net::UnixStream,
    model_id: &str,
) -> Result<(), String> {
    // Sending completes the write before returning. Read the probe here to distinguish this
    // socket from a different registered connection.
    let mut reader = BufReader::new(sock.try_clone().unwrap());
    sock.set_nonblocking(true).unwrap();
    let bound =
        proto::testing::try_wait("a message sent to the resident on this connection", || {
            if tunel_cp::testing::send_to_resident(cp, model_id, "ping").is_err() {
                return Ok(None);
            }
            match reader.read_line(&mut String::new()) {
                Ok(0) => Err("the daemon closed the connection".into()),
                Ok(_) => Ok(Some(())),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        });
    sock.set_nonblocking(false).unwrap();
    bound
}

/// Drain probes while checking for unregistration. Otherwise a full socket can cause a send
/// failure that falsely appears to prove the binding was removed.
fn stops_being_the_residents_connection(
    cp: &Cp,
    sock: &std::os::unix::net::UnixStream,
    model_id: &str,
) -> Result<(), String> {
    let mut reader = BufReader::new(sock.try_clone().unwrap());
    sock.set_nonblocking(true).unwrap();
    let gone = proto::testing::try_wait("this connection to stop being the resident's", || {
        if tunel_cp::testing::send_to_resident(cp, model_id, "ping").is_err() {
            return Ok(Some(()));
        }
        let _ = reader.read_line(&mut String::new());
        Ok(None)
    });
    sock.set_nonblocking(false).unwrap();
    gone
}

#[test]
fn an_exit_from_a_replaced_connection_does_not_silence_the_live_resident() {
    // Interrupt relaunches reuse the resident id. An old connection's delayed exit must not
    // unregister its replacement and discard subsequent chat.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let first = shim_connection(&adapter, &id);
    receives_a_message(&cp, &first, &id).expect("the first connection never became the resident's");

    let second = shim_connection(&adapter, &id);
    receives_a_message(&cp, &second, &id).expect("the replacement connection never took over");

    let mut w = first.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": id, "code": 0 })
    )
    .unwrap();
    w.flush().unwrap();
    drop(w);
    drop(first);
    // Ignoring a stale exit emits no completion signal to wait on.
    window(
        std::time::Duration::from_millis(200),
        "the stale exit is read and declined",
    );

    receives_a_message(&cp, &second, &id)
        .expect("a stale exit retracted the live resident's connection");
}

#[test]
fn an_exit_notice_from_a_replaced_connection_does_not_stop_the_live_resident() {
    // Reject stale exits for registry changes as well as socket removal, or a live replacement
    // can remain marked `Stopped` indefinitely.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let first = shim_connection(&adapter, &id);
    receives_a_message(&cp, &first, &id).expect("the first connection never became the resident's");
    let second = shim_connection(&adapter, &id);
    receives_a_message(&cp, &second, &id).expect("the replacement connection never took over");

    // Promote the replacement to `Running` so this exercises an established resident rather
    // than a pending launch.
    let mut w2 = second.try_clone().unwrap();
    writeln!(
        w2,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w2.flush().unwrap();
    wait("the replacement to come up as running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });

    let mut w = first.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": id, "code": 0 })
    )
    .unwrap();
    // The marker follows the exit on one sequential reader. Its trace proves the exit was
    // processed without changing the replacement's state.
    writeln!(
        w,
        "{}",
        serde_json::json!({
            "op": "trace",
            "model_id": id,
            "record": { "type": "handled-marker" },
        })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the stale exit notice to be read", || {
        Ok((link
            .bodies("trace")
            .iter()
            .any(|b| b["type"] == "handled-marker"))
        .then_some(()))
    });

    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Running),
        "a stale exit notice marked the live resident stopped"
    );
    assert!(
        link.bodies("resident_exited").is_empty(),
        "a stale exit notice was published as the live resident's end"
    );
    assert!(
        link.notifications().is_empty(),
        "a stale exit notice notified the phone about a resident that is \
         still running: {:?}",
        link.notifications()
    );

    // Send the same exit on the current connection as a positive control. Otherwise an
    // unparseable message could satisfy every stale-exit assertion without exercising the
    // handler.
    writeln!(
        w2,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": id, "code": 0 })
    )
    .unwrap();
    w2.flush().unwrap();
    wait(
        "the live connection's own exit notice was ignored too, so nothing above \
         was asserted about a message this daemon understands",
        || Ok((cp.registry_state(&id) == Some(ResidentState::Stopped)).then_some(())),
    );
    drop(second);
}

#[test]
fn an_exit_notice_for_a_record_already_stopped_announces_nothing_a_second_time() {
    // A one-shot stop can write `Stopped` before the current shim reports its exit. Derive
    // announcements from the lifecycle transition so the delayed exit neither pushes a second
    // banner nor refreshes the reconciliation timestamp.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let registry_path = cfg.registry_path.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let sock = shim_connection(&adapter, &id);
    receives_a_message(&cp, &sock, &id).expect("the connection never became the resident's");
    // Establish `Running` first because an exit during `Starting` exercises a different
    // transition.
    let mut w = sock.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the resident to come up as running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });

    // Model the confirmed kill written by the one-shot process to the shared registry.
    {
        let mut registry = tunel_cp::registry::Registry::load_or_create(&registry_path).unwrap();
        registry
            .apply(&id, &tunel_cp::lifecycle::Event::KillConfirmed)
            .unwrap();
    }
    assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));
    let stamped = cp.record(&id).unwrap().state_since;

    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": id, "code": 0 })
    )
    .unwrap();
    // Wait for a following trace on this sequential connection so the assertions cannot pass
    // before the exit is processed.
    writeln!(
        w,
        "{}",
        serde_json::json!({
            "op": "trace",
            "model_id": id,
            "record": { "type": "handled-marker" },
        })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the exit notice to be read", || {
        Ok((link
            .bodies("trace")
            .iter()
            .any(|b| b["type"] == "handled-marker"))
        .then_some(()))
    });

    assert!(
        link.bodies("resident_exited").is_empty(),
        "one finish was published twice: {:?}",
        link.bodies("resident_exited")
    );
    // Drain the queued stopped mark before counting notifications. That mark sends the only
    // push for this termination.
    tunel_cp::testing::drain_marks_once(&cp);
    assert_eq!(
        link.notifications()
            .iter()
            .filter(|(kind, _)| kind == "resident_exited")
            .count(),
        1,
        "one finish pushed two banners: {:?}",
        link.notifications()
    );
    assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));
    assert_eq!(
        cp.record(&id).unwrap().state_since,
        stamped,
        "a second exit notice restarted the window reconciliation measures"
    );
    drop(w);
    drop(sock);
}

/// Signal after the closed-connection liveness decision and before the subsequent trace-mark
/// drain.
fn closes_decided(cp: &Cp) -> std::sync::mpsc::Receiver<String> {
    let (decided, closes) = std::sync::mpsc::channel();
    tunel_cp::testing::after_lost_resident_complete(
        cp,
        Arc::new(move |id: &str| drop(decided.send(id.to_string()))),
    );
    closes
}

fn close_decided(closes: &std::sync::mpsc::Receiver<String>) {
    closes
        .recv_timeout(tunel_cp::daemon::LOST_RESIDENT_DEADLINE + WAIT)
        .expect("the daemon never finished deciding about the closed connection");
}

#[test]
fn a_resident_killed_without_warning_is_recorded_stopped_and_announced() {
    // A systemd stop freezes the resident's cgroup, SIGKILLs every process in it and thaws it
    // to deliver the signal. The shim cannot send `Exited` on this stop path. Socket closure
    // must update the record and notify subscribers, or the map offers chat to a dead process
    // while removal refuses it as running.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    // Require `Liveness::Gone` before recording `Stopped`, since that state permits resume and
    // irreversible trace removal.
    let cp = Arc::new(Cp::new(cfg, Arc::new(SaysLiveness(Liveness::Gone))).unwrap());
    let link = tunnel.collect(cp.clone());

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let sock = shim_connection(&adapter, &id);
    receives_a_message(&cp, &sock, &id).expect("the connection never became the resident's");
    // Start from `Running` to reproduce an established resident killed without an exit notice.
    let mut w = sock.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the resident to come up as running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });

    // Model a kill by closing without an `Exited` message.
    drop(w);
    drop(sock);

    wait("a killed resident to be recorded stopped", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Stopped)).then_some(()))
    });
    // The stopped trace mark sends the push. Drain explicitly so either this drain or the
    // close handler has completed before counting.
    tunel_cp::testing::drain_marks_once(&cp);
    let exits: Vec<serde_json::Value> = link.bodies("resident_exited");
    assert_eq!(
        exits.len(),
        1,
        "the phone was never told the resident ended: {exits:?}"
    );
    assert_eq!(exits[0]["model_id"], id.as_str());
    assert_eq!(
        link.notifications(),
        vec![("resident_exited".to_string(), Some(id.clone()))],
        "a resident that was killed must push exactly one notification, and it \
         must carry the model id or it reaches every subscribed device instead \
         of the ones that opted into this session"
    );

    // A repeated confirmation of the same end must not send another push.
    tunel_cp::testing::reconcile_once(&cp);
    tunel_cp::testing::drain_marks_once(&cp);
    assert_eq!(
        link.notifications(),
        vec![("resident_exited".to_string(), Some(id.clone()))],
        "a later pass pushed an end already pushed at the close"
    );
}

/// The helper uses the registry file shared with a one-shot process to apply lifecycle events.
fn apply_events(
    registry_path: &std::path::Path,
    model_id: &str,
    events: &[tunel_cp::lifecycle::Event],
) {
    let mut registry = tunel_cp::registry::Registry::load_or_create(registry_path).unwrap();
    for event in events {
        registry.apply(model_id, event).unwrap();
    }
}

/// The drain queues notifications before returning, and `notifications` waits until the
/// collector has received the queued messages.
fn exit_pushes(link: &tunel_cp::testing::CollectedLink) -> usize {
    link.notifications()
        .iter()
        .filter(|(kind, _)| kind == "resident_exited")
        .count()
}

#[test]
fn a_reconfiguring_parent_confirmed_gone_pushes_once() {
    // A grant reconfiguration confirmed to leave no generation running is a resident
    // termination and must send one push.
    use tunel_cp::lifecycle::Event;
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let registry_path = cfg.registry_path.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    apply_events(
        &registry_path,
        &id,
        &[
            Event::HarnessSpoke,
            Event::ReconfigurationDeclared,
            Event::ReconfigurationGone,
        ],
    );
    assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));
    tunel_cp::testing::drain_marks_once(&cp);
    tunel_cp::testing::drain_marks_once(&cp);
    assert_eq!(
        link.notifications(),
        vec![("resident_exited".to_string(), Some(id.clone()))],
        "a reconfiguring parent's end must push exactly once"
    );
}

#[test]
fn a_banner_waits_until_its_mark_is_struck_off() {
    // Send the push only after appending the trace mark and removing it from `marks_owed`. A
    // failed registry save retries the append next pass, so pushing before that save would
    // send duplicate banners.
    use std::os::unix::fs::PermissionsExt as _;
    use tunel_cp::lifecycle::Event;
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let registry_path = cfg.registry_path.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    apply_events(
        &registry_path,
        &id,
        &[Event::HarnessSpoke, Event::KillConfirmed],
    );
    assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));

    // Deny the directory write needed by atomic registry replacement so clearing `marks_owed`
    // fails after the trace append succeeds.
    let registry_dir = registry_path.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&registry_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    tunel_cp::testing::drain_marks_once(&cp);
    let owed_after_failed_strike = tunel_cp::registry::Registry::load_or_create(&registry_path)
        .map(|registry| registry.get(&id).unwrap().marks_owed.len());
    std::fs::set_permissions(&registry_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        owed_after_failed_strike.unwrap(),
        1,
        "the strike-off did not fail, so this tests nothing"
    );
    assert_eq!(
        exit_pushes(&link),
        0,
        "pushed an end whose mark was never struck off"
    );

    tunel_cp::testing::drain_marks_once(&cp);
    assert_eq!(
        exit_pushes(&link),
        1,
        "never pushed once its mark was struck off"
    );
    tunel_cp::testing::drain_marks_once(&cp);
    assert_eq!(
        exit_pushes(&link),
        1,
        "one end, pushed once, across a strike-off that failed"
    );
}

/// The launcher models a unit that remains alive after its shim disconnects, then terminates before a later
/// sweep.
struct LivenessThatChanges(std::sync::Mutex<Liveness>);

impl ResidentLauncher for LivenessThatChanges {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        self.0.lock().unwrap().clone()
    }
}

#[test]
fn a_parent_whose_end_the_sweep_confirms_later_pushes_exactly_once() {
    // Do not push at connection close for `Alive` or `Unknown`. Push once when a later sweep
    // confirms `Gone`.
    for at_close in [
        Liveness::Alive,
        Liveness::Unknown("systemctl said nothing".into()),
    ] {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&tunnel, dir.path());
        let adapter = cfg.adapter_socket.clone();
        let registry_path = cfg.registry_path.clone();
        let launcher = Arc::new(LivenessThatChanges(std::sync::Mutex::new(at_close.clone())));
        let cp = Arc::new(Cp::new(cfg, launcher.clone()).unwrap());
        let link = tunnel.collect(cp.clone());
        let closes = closes_decided(&cp);
        let runner = cp.clone();
        std::thread::spawn(move || {
            let _ = tunel_cp::testing::serve_adapter(runner);
        });

        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let mandate = proj.join("mandate.md");
        std::fs::write(&mandate, "x").unwrap();
        let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

        let sock = shim_connection(&adapter, &id);
        receives_a_message(&cp, &sock, &id).expect("the connection never became the resident's");
        let mut w = sock.try_clone().unwrap();
        writeln!(
            w,
            "{}",
            serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
        )
        .unwrap();
        w.flush().unwrap();
        wait("the resident to come up as running", || {
            Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
        });

        drop(w);
        drop(sock);
        close_decided(&closes);
        assert!(
            cp.registry_state(&id) != Some(ResidentState::Stopped),
            "{at_close:?}: written off at the close"
        );
        // Age beyond the settle window so the sweep actually probes the record.
        age_record(&registry_path, &id);
        tunel_cp::testing::reconcile_once(&cp);
        tunel_cp::testing::drain_marks_once(&cp);
        assert!(
            link.notifications().is_empty(),
            "{at_close:?}: pushed before the end was confirmed: {:?}",
            link.notifications()
        );

        *launcher.0.lock().unwrap() = Liveness::Gone;
        age_record(&registry_path, &id);
        tunel_cp::testing::reconcile_once(&cp);
        tunel_cp::testing::drain_marks_once(&cp);
        assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));

        tunel_cp::testing::reconcile_once(&cp);
        tunel_cp::testing::drain_marks_once(&cp);
        assert_eq!(
            link.notifications(),
            vec![("resident_exited".to_string(), Some(id.clone()))],
            "{at_close:?}: a parent confirmed gone later must push exactly once"
        );
        tunel_cp::testing::shutdown(&cp);
    }
}

#[test]
fn a_lost_connection_whose_unit_is_still_alive_neither_pushes_nor_writes_it_off() {
    // A closed shim connection does not prove the whole unit ended: its harness can outlive
    // the shim. Publish the connection-end frame without a push and retain the running state
    // while the unit is alive. Recording `Stopped` would permit resume or irreversible removal
    // while the harness still writes.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(SaysLiveness(Liveness::Alive))).unwrap());
    let link = tunnel.collect(cp.clone());
    let closes = closes_decided(&cp);

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let sock = shim_connection(&adapter, &id);
    receives_a_message(&cp, &sock, &id).expect("the connection never became the resident's");
    let mut w = sock.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the resident to come up as running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });

    drop(w);
    drop(sock);

    // Wait for the full lost-unit decision, or the assertion could pass before a defective
    // handler eventually writes `Stopped`.
    close_decided(&closes);
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Running),
        "a resident whose unit the launcher can still see was written off as \
         stopped on the strength of its shim dying"
    );
    assert_eq!(
        link.bodies("resident_exited").len(),
        1,
        "the end of the connection is still the connection's to publish, \
         whatever is true of the unit"
    );
    assert!(
        link.notifications().is_empty(),
        "a connection closing under a unit that is still alive pushed a \
         notification: {:?}",
        link.notifications()
    );
}

#[test]
fn a_lost_connection_whose_unit_cannot_be_read_stops_claiming_the_resident_runs() {
    // A lost connection with unknown unit liveness becomes `Unreachable`, which offers Stop
    // without permitting resume or removal. Retaining `Running` misrepresents reachability,
    // while `Stopped` would allow a second transcript writer or irreversible removal.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let cp = Arc::new(
        Cp::new(
            cfg,
            Arc::new(SaysLiveness(Liveness::Unknown(
                "systemctl said nothing".into(),
            ))),
        )
        .unwrap(),
    );
    let link = tunnel.collect(cp.clone());
    let closes = closes_decided(&cp);

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let sock = shim_connection(&adapter, &id);
    receives_a_message(&cp, &sock, &id).expect("the connection never became the resident's");
    // Start from an established `Running` resident so this checks the lost-connection
    // transition.
    let mut w = sock.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the resident to come up as running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });

    drop(w);
    drop(sock);

    // Wait for the entire lost-unit decision before checking the resulting state.
    close_decided(&closes);
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Unreachable),
        "a resident whose unit could not be read is still recorded running"
    );
    assert!(
        cp.record(&id)
            .and_then(|r| r.reason)
            .is_some_and(|r| r == "Lost contact — may still be running"),
        "the row says a resident is unreachable with no account of why"
    );
    assert_eq!(
        link.bodies("resident_exited").len(),
        1,
        "the end of the connection is still the connection's to publish"
    );
    assert!(
        link.notifications().is_empty(),
        "a connection closing under a unit nobody could read pushed a \
         notification: {:?}",
        link.notifications()
    );
}

/// The tests exercise both kill declarations because `HandingOff` and `Starting` suppress exit handling
/// through different match arms.
fn declarations() -> [(tunel_cp::lifecycle::Event, ResidentState); 2] {
    [
        (
            tunel_cp::lifecycle::Event::HandoffDeclared,
            ResidentState::HandingOff,
        ),
        (
            tunel_cp::lifecycle::Event::RestartDeclared,
            ResidentState::Starting,
        ),
    ]
}

/// The helper models a one-shot process that writes a kill declaration and then exits before delivering
/// the kill. Apply `HarnessSpoke` first because declarations apply to an established resident,
/// and use real events so `state_since` is stamped by production code.
fn declared_but_never_killed(
    registry_path: &std::path::Path,
    model_id: &str,
    declaration: &tunel_cp::lifecycle::Event,
) {
    let mut registry = tunel_cp::registry::Registry::load_or_create(registry_path).unwrap();
    registry
        .apply(model_id, &tunel_cp::lifecycle::Event::HarnessSpoke)
        .unwrap();
    registry.apply(model_id, declaration).unwrap();
}

/// Keep the returned shim socket open. Reconciliation uses its continued registration as
/// evidence when resolving an abandoned declaration.
fn a_bound_shim(
    dir: &std::path::Path,
    tunnel: &FakeTunnel,
) -> (
    Arc<Cp>,
    String,
    std::path::PathBuf,
    std::os::unix::net::UnixStream,
    tunel_cp::testing::CollectedLink,
) {
    let cfg = config(tunnel, dir);
    let adapter = cfg.adapter_socket.clone();
    let registry_path = cfg.registry_path.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let sock = shim_connection(&adapter, &id);
    receives_a_message(&cp, &sock, &id).expect("the connection never became the resident's");
    (cp, id, registry_path, sock, link)
}

#[test]
fn a_declaration_whose_process_died_is_taken_back_by_the_resident_still_being_there() {
    // An aged `HandingOff` or `Starting` declaration can remain after its CLI process dies
    // without killing. The close and exit handlers suppress these states. Reconciliation must
    // restore `Running` from the still-connected shim rather than leave the declaration
    // indefinitely or rely on a weaker launcher probe.
    for (declaration, declared) in declarations() {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let (cp, id, registry_path, sock, _link) = a_bound_shim(dir.path(), &tunnel);

        declared_but_never_killed(&registry_path, &id, &declaration);
        // Age after the declaration so its fresh timestamp does not exclude it from
        // reconciliation.
        age_record(&registry_path, &id);
        tunel_cp::testing::reconcile_once(&cp);

        assert_eq!(
            cp.registry_state(&id),
            Some(ResidentState::Running),
            "a record left saying {} was not put back by the resident's own \
             connection still being there",
            declared.as_wire()
        );
        drop(sock);
    }
}

#[test]
fn a_declaration_that_was_just_written_is_left_to_the_kill_it_declared() {
    // A declaration precedes probing, freezing, signalling and confirmation. During that
    // interval the shim is still connected. Do not restore `Running` yet, or a successful
    // handoff would generate an ordinary session-end notification.
    for (declaration, declared) in declarations() {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let (cp, id, registry_path, sock, _link) = a_bound_shim(dir.path(), &tunnel);

        // Leave this declaration fresh to model a kill still in flight.
        declared_but_never_killed(&registry_path, &id, &declaration);
        tunel_cp::testing::reconcile_once(&cp);

        assert_eq!(
            cp.registry_state(&id),
            Some(declared),
            "a {} declared a moment ago was taken back while the kill it \
             declared was still in flight",
            declared.as_wire()
        );
        drop(sock);
    }
}

/// The launcher reports `Gone` so reconciliation has evidence permitting resume and removal. Hold `stop`
/// open to model a kill whose result has not arrived.
struct GoneLauncher {
    /// The flag lets the test guard release the bounded stop even when assertions panic.
    hold_stop: Arc<std::sync::atomic::AtomicBool>,
}

/// The launcher blocks a real subprocess inside `stop` until its parent kills it. Process exit releases the
/// lifecycle flock, unlike a live blocked helper thread.
struct ProcessHeldStop {
    entered_socket: std::path::PathBuf,
}

impl ResidentLauncher for ProcessHeldStop {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        let mut stream = std::os::unix::net::UnixStream::connect(&self.entered_socket)?;
        stream.write_all(b"entered\n")?;
        loop {
            std::thread::park();
        }
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Release the held stop during unwinding so a failed assertion cannot leave the helper thread
/// parked.
struct ReleaseHeldStop(Arc<std::sync::atomic::AtomicBool>);

impl Drop for ReleaseHeldStop {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl ResidentLauncher for GoneLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        wait_past(PROCESS_START, "the test to release the held stop", || {
            Ok((!self.hold_stop.load(std::sync::atomic::Ordering::SeqCst)).then_some(()))
        });
        Ok(StopOutcome::NotFound)
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Supply a session id because handoff refuses residents without a resumable session.
fn a_resident_with_a_session(
    dir: &std::path::Path,
    tunnel: &FakeTunnel,
    launcher: Arc<dyn ResidentLauncher>,
) -> (Arc<Cp>, String, std::path::PathBuf) {
    let cfg = config(tunnel, dir);
    let registry_path = cfg.registry_path.clone();
    let cp = Arc::new(Cp::new(cfg, launcher).unwrap());
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-1").unwrap();
    (cp, id, registry_path)
}

#[test]
fn a_handoff_whose_process_died_mid_kill_does_not_strand_the_record_forever() {
    // Re-enter this test in a subprocess so the parent and one-shot child run the same
    // lifecycle code.
    if std::env::var_os("TUNEL_TEST_HANDOFF_CRASH_CHILD").is_some() {
        let dir = std::path::PathBuf::from(
            std::env::var_os("TUNEL_TEST_HANDOFF_CRASH_DIR").expect("child config dir"),
        );
        let tunnel_socket = std::path::PathBuf::from(
            std::env::var_os("TUNEL_TEST_HANDOFF_CRASH_TUNNEL").expect("child tunnel socket"),
        );
        let entered_socket = std::path::PathBuf::from(
            std::env::var_os("TUNEL_TEST_HANDOFF_CRASH_ENTERED").expect("child stop-entry socket"),
        );
        let id = std::env::var("TUNEL_TEST_HANDOFF_CRASH_ID").expect("child resident id");
        let cp = Cp::open(
            config_for_tunnel_socket(&tunnel_socket, &dir),
            Arc::new(ProcessHeldStop { entered_socket }),
        )
        .unwrap();
        let _ = cp.handoff(&id).expect("child handoff entered stop");
        panic!("the test subprocess must remain in stop until killed by its parent");
    }

    // A one-shot CLI can die after writing `HandingOff` but before confirming its kill. Exit
    // and close handlers suppress handoff states, and phone resume and forget refuse a kill in
    // flight. Reconciliation must resolve the abandoned declaration. Keep scratch inside the
    // checkout and use a relative socket path to stay within `sockaddr_un` limits.
    let scratch = std::path::Path::new("../../tmp/t/multi-resident-workspaces");
    std::fs::create_dir_all(scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tunnel = FakeTunnel::bind_in(dir.path());
    let launcher = Arc::new(GoneLauncher {
        hold_stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    let (cp, id, registry_path) = a_resident_with_a_session(dir.path(), &tunnel, launcher);

    // Kill the CLI after its declaration is durable but before a stop outcome, releasing the
    // real lifecycle flock through process exit.
    let entered_socket = current_dir_relative(&dir.path().join("stop-entered.sock"));
    let entered_listener = std::os::unix::net::UnixListener::bind(&entered_socket).unwrap();
    let cfg = config(&tunnel, dir.path());
    let digest = sha2::Sha256::digest(id.as_bytes());
    let lifecycle_lock = cfg
        .store_dir
        .join("control")
        .join(format!("lifecycle-{}.lock", hex::encode(digest)));
    let mut child = Reap(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_handoff_whose_process_died_mid_kill_does_not_strand_the_record_forever",
                "--nocapture",
            ])
            .env("TUNEL_TEST_HANDOFF_CRASH_CHILD", "1")
            .env("TUNEL_TEST_HANDOFF_CRASH_DIR", dir.path())
            .env("TUNEL_TEST_HANDOFF_CRASH_TUNNEL", &tunnel.path)
            .env("TUNEL_TEST_HANDOFF_CRASH_ENTERED", &entered_socket)
            .env("TUNEL_TEST_HANDOFF_CRASH_ID", &id)
            .spawn()
            .unwrap(),
    );
    let (mut entered, _) = entered_listener.accept().unwrap();
    let mut marker = String::new();
    BufReader::new(&mut entered).read_line(&mut marker).unwrap();
    assert_eq!(marker, "entered\n", "one-shot child did not enter stop");
    wait("the handoff to declare itself", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::HandingOff)).then_some(()))
    });
    assert!(
        proto::lockfile::exclusive(&lifecycle_lock, false).is_err(),
        "the child must hold the cross-process resident lifecycle flock while its stop is blocked"
    );

    child.0.kill().unwrap();
    let status = child.0.wait().unwrap();
    assert!(!status.success(), "the crash subprocess should be killed");
    let released = proto::lockfile::exclusive(&lifecycle_lock, false)
        .expect("the OS must release the lifecycle flock when its process exits");
    drop(released);

    // Age after the declaration because that event sets `state_since`.
    age_record(&registry_path, &id);
    wait("a pass to settle the abandoned handoff", || {
        tunel_cp::testing::reconcile_once(&cp);
        Ok((cp.registry_state(&id) == Some(ResidentState::Stopped)).then_some(()))
    });

    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Stopped),
        "a handoff nothing ever confirmed left the record stranded mid-kill, \
         where every control the phone has refuses it"
    );
    assert!(
        cp.record(&id)
            .and_then(|r| r.reason)
            .unwrap_or_default()
            .contains("confirm"),
        "the record was settled with no account of why"
    );
}

/// Read through `publish_models_if_changed` so the helper cannot hide missing wire-projection
/// fields by composing its own map. Clear publication deduplication first so repeated reads
/// still produce a frame.
fn published_row(
    cp: &Cp,
    link: &tunel_cp::testing::CollectedLink,
    registry_path: &std::path::Path,
    model_id: &str,
) -> proto::payload::ModelRow {
    let registry = tunel_cp::registry::Registry::load_or_create(registry_path).expect("registry");
    tunel_cp::testing::forget_published_models(cp);
    tunel_cp::testing::publish_models_if_changed(cp, registry.models_body()).expect("publish");
    let last = link
        .bodies(proto::payload::MODELS)
        .last()
        .cloned()
        .expect("an activity map was published");
    let map: proto::payload::Activity = serde_json::from_value(last).expect("an activity map");
    map.models
        .into_iter()
        .find(|r| r.id == model_id)
        .unwrap_or_else(|| panic!("no row for {model_id} on the activity map"))
}

#[test]
fn a_row_says_a_stop_is_in_flight_for_exactly_as_long_as_one_is() {
    // Publish an in-memory stopping flag while the kill freezes, signals, thaws and confirms.
    // A persisted flag could remain after the stopping process dies, while omitting it makes
    // an accepted kill appear ineffective on the phone.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let _release_held_stop = ReleaseHeldStop(hold.clone());
    let launcher = Arc::new(GoneLauncher {
        hold_stop: hold.clone(),
    });
    let (cp, id, registry_path) = a_resident_with_a_session(dir.path(), &tunnel, launcher);
    let link = tunnel.collect(cp.clone());

    assert!(
        !published_row(&cp, &link, &registry_path, &id).stopping,
        "a resident nobody has asked to stop was published as stopping"
    );

    let stopping = cp.clone();
    let stopping_id = id.clone();
    let kill = std::thread::spawn(move || stopping.stop_resident(&stopping_id, StopMode::Stop));

    wait("the stop in flight to reach the row", || {
        Ok((published_row(&cp, &link, &registry_path, &id).stopping).then_some(()))
    });

    hold.store(false, std::sync::atomic::Ordering::SeqCst);
    kill.join().expect("the kill thread").expect("the stop");

    wait(
        "the row to stop saying a stop is in flight once the kill is over",
        || Ok((!published_row(&cp, &link, &registry_path, &id).stopping).then_some(())),
    );
}

/// The launcher keeps `is_deactivating` and `Liveness::Alive` consistent while the test holds a stopping
/// unit. When released, report `Gone`.
struct SettlingLauncher {
    deactivating: Arc<std::sync::atomic::AtomicBool>,
}

impl SettlingLauncher {
    fn is_settling(&self) -> bool {
        self.deactivating.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl ResidentLauncher for SettlingLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        if self.is_settling() {
            Liveness::Alive
        } else {
            Liveness::Gone
        }
    }
    fn is_deactivating(&self, _unit: &str) -> bool {
        self.is_settling()
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

#[test]
fn a_unit_that_will_not_finish_dying_says_so_on_its_row() {
    // A deactivating unit still has processes awaiting termination. Explain that wait on the
    // row so the operator can distinguish it from an unresponsive kill switch.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let deactivating = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let launcher = Arc::new(SettlingLauncher {
        deactivating: deactivating.clone(),
    });
    let (cp, id, registry_path) = a_resident_with_a_session(dir.path(), &tunnel, launcher);
    let link = tunnel.collect(cp.clone());

    // Age beyond the settle window before probing for deactivation. Ordinary short stops
    // should not display this explanation.
    age_record(&registry_path, &id);
    tunel_cp::testing::reconcile_once(&cp);

    let row = published_row(&cp, &link, &registry_path, &id);
    assert_eq!(
        row.stopping_note.as_deref(),
        Some("waiting for a child process to exit"),
        "a unit stuck mid-death said nothing about why on the row the \
         operator is watching"
    );
    assert!(
        row.stopping,
        "a row carrying a sentence about a stop was drawn under a label \
         saying there is not one"
    );

    deactivating.store(false, std::sync::atomic::Ordering::SeqCst);
    tunel_cp::testing::reconcile_once(&cp);

    let row = published_row(&cp, &link, &registry_path, &id);
    assert_eq!(
        row.stopping_note, None,
        "the account of a stop that is over was left on the row"
    );
    assert!(
        !row.stopping,
        "a resident the launcher reports gone was still published as stopping"
    );
}

#[test]
fn a_handoff_that_completed_is_left_alone_however_long_it_sits() {
    // Keep `HandedOff` after completion even with no shim, an absent unit and an old
    // timestamp. The terminal may still own the session. Resume and forget perform a
    // best-effort holder scan, and reconciliation must not erase the handoff state or its
    // explanation when that scan could miss a terminal.
    // The transition table in `lifecycle/tests/transitions.rs` covers every liveness verdict.
    // This test also exercises daemon reconciliation with no shim and an aged record.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let launcher = Arc::new(GoneLauncher {
        hold_stop: hold.clone(),
    });
    let (cp, id, registry_path) = a_resident_with_a_session(dir.path(), &tunnel, launcher);

    let line = cp.handoff(&id).unwrap();
    assert!(line.contains("claude --resume sess-1"), "got: {line}");
    age_record(&registry_path, &id);
    tunel_cp::testing::reconcile_once(&cp);

    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::HandedOff),
        "a completed handoff was settled as stopped, which offers a session \
         someone is working in to the phone's resume and its trace to forget"
    );
}

#[test]
fn a_declaration_dates_itself_so_an_idle_residents_record_is_not_read_as_abandoned() {
    // Stamp the declaration itself. Using `last_trace_ts` would classify a fresh handoff of an
    // idle resident as abandoned immediately. Exercise the real declaration rather than
    // supplying a pre-stamped record.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cp, id, registry_path, sock, _link) = a_bound_shim(dir.path(), &tunnel);
    tunel_cp::testing::set_session(&cp, &id, "sess-idle").unwrap();
    // Age the idle resident before declaring the handoff.
    age_record(&registry_path, &id);

    cp.handoff(&id).unwrap();
    tunel_cp::testing::reconcile_once(&cp);

    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::HandedOff),
        "an idle resident's handoff was read as an abandoned declaration and \
         taken back"
    );
    drop(sock);
}

#[test]
fn an_exit_that_arrives_during_a_declared_stop_is_not_announced() {
    // An interrupt or handoff writes `Starting` or `HandingOff` before killing. A genuine exit
    // on the current connection can race that kill. The epoch check alone cannot suppress it:
    // writing `Stopped` and sending an end notification would overwrite the intentional
    // operation before its confirmation.
    for (declaration, declared) in declarations() {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let (cp, id, registry_path, sock, link) = a_bound_shim(dir.path(), &tunnel);

        // Promote before declaring. Otherwise the first non-hello message could promote the
        // declared `Starting` record before the exit handler runs, invalidating the scenario.
        let mut w = sock.try_clone().unwrap();
        writeln!(
            w,
            "{}",
            serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
        )
        .unwrap();
        w.flush().unwrap();
        wait("the resident to come up as running", || {
            Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
        });

        // Apply the declaration while its kill would still be in flight.
        declared_but_never_killed(&registry_path, &id, &declaration);

        writeln!(
            w,
            "{}",
            serde_json::json!({ "op": "exited", "model_id": id, "code": 0 })
        )
        .unwrap();
        w.flush().unwrap();
        // Verify the exit was parsed by waiting for unregistration, which precedes
        // suppression. Drain probes so a send failure from a full socket cannot be mistaken
        // for unregistration.
        // Without this check, an unparseable exit could pass every negative assertion.
        stops_being_the_residents_connection(&cp, &sock, &id).expect(
            "the exit notice was never handled: this connection is still the \
             resident's, so nothing below is being asserted about it",
        );
        // Allow the state update, frame and notification that would follow unregistration if
        // suppression were missing.
        window(
            std::time::Duration::from_millis(300),
            "the rest of the exit arm",
        );

        assert_eq!(
            cp.registry_state(&id),
            Some(declared),
            "a genuine exit notice during a {} declaration overwrote it",
            declared.as_wire()
        );
        assert!(
            link.bodies("resident_exited").is_empty(),
            "a natural exit racing a {} declaration was announced as the \
             session ending",
            declared.as_wire()
        );
        assert!(
            link.notifications().is_empty(),
            "a natural exit racing a {} declaration notified the phone: {:?}",
            declared.as_wire(),
            link.notifications()
        );
        drop(sock);
    }
}

#[test]
fn a_replaced_connection_closing_does_not_bury_the_live_resident() {
    // An interrupt reuses the id, so the old connection can close after its replacement
    // registers. That close must neither mark the replacement stopped nor notify the phone
    // that it ended.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let first = shim_connection(&adapter, &id);
    receives_a_message(&cp, &first, &id).expect("the first connection never became the resident's");
    let second = shim_connection(&adapter, &id);
    receives_a_message(&cp, &second, &id).expect("the replacement connection never took over");

    drop(first);
    // Ignoring a stale close emits no completion signal to wait on.
    window(
        std::time::Duration::from_millis(300),
        "the stale close is declined",
    );

    assert!(
        link.bodies("resident_exited").is_empty(),
        "a stale connection's close was published as the live resident's end"
    );
    assert!(
        link.notifications().is_empty(),
        "a stale connection's close notified the phone about a resident that \
         is still running: {:?}",
        link.notifications()
    );
    receives_a_message(&cp, &second, &id)
        .expect("a stale close retracted the live resident's connection");
}

/// Age both `state_since` and `last_trace_ts` so reconciliation examines the record without a
/// later trace changing the scenario. Keep `state_since` nonzero: zero triggers legacy
/// migration and re-derives it from `last_trace_ts`.
fn age_record(registry_path: &std::path::Path, model_id: &str) {
    age_record_by(registry_path, model_id, 120_000);
}

/// Choose the age explicitly for cases between the startup and settle windows.
fn age_record_by(registry_path: &std::path::Path, model_id: &str, ms: u64) {
    let then = proto::frame::now_ms() - ms;
    let mut registry = tunel_cp::registry::Registry::load_or_create(registry_path).unwrap();
    registry.touch_state(model_id, then).unwrap();
    registry.touch_trace(model_id, then).unwrap();
}

#[test]
fn a_resident_that_never_connects_stops_saying_it_is_starting() {
    // A successful `systemd-run` waits for shim readiness, not harness execution. The shim can
    // then fail to execute the harness without registering a connection. Without reconciliation
    // the row would remain `Starting` indefinitely. Confirm `Gone` before writing `Stopped`,
    // which permits resume and removal. Unknown liveness is checked separately by
    // `a_start_that_never_arrived_and_cannot_be_read_is_unreachable`.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let registry_path = cfg.registry_path.clone();
    let cp = Cp::new(cfg, Arc::new(SaysLiveness(Liveness::Gone))).unwrap();

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    assert_eq!(cp.registry_state(&id).unwrap(), ResidentState::Starting);

    tunel_cp::testing::reconcile_once(&cp);
    assert_eq!(
        cp.registry_state(&id).unwrap(),
        ResidentState::Starting,
        "a resident still within its startup deadline was written off"
    );

    age_record(&registry_path, &id);
    tunel_cp::testing::reconcile_once(&cp);

    let rec = cp.record(&id).unwrap();
    assert_eq!(
        rec.state,
        ResidentState::Stopped,
        "a resident that never connected is still shown as starting"
    );
    assert!(
        rec.reason.is_some(),
        "a resident written off must say why, or the user has nothing to act on"
    );
}

/// The launcher holds stops long enough to observe their peak concurrency inside the launcher.
struct SlowStop {
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
    peak: Arc<std::sync::atomic::AtomicUsize>,
    hold: std::time::Duration,
}

impl ResidentLauncher for SlowStop {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        use std::sync::atomic::Ordering;
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        window(self.hold, "long enough for stops to overlap");
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(StopOutcome::Stopped)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

/// The daemon bounds concurrent stop workers so a burst cannot exhaust daemon threads while stops await
/// launcher deadlines. A request denied capacity must still receive `stop_ack`, or the phone
/// interprets silence as kill-switch failure.
#[test]
fn a_burst_of_stops_is_bounded_and_every_one_of_them_is_answered() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let peak = Arc::new(AtomicUsize::new(0));
    let launcher = Arc::new(SlowStop {
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: peak.clone(),
        hold: std::time::Duration::from_millis(300),
    });
    let registry_path = cfg.registry_path.clone();
    let cp = Cp::new(cfg, launcher).unwrap();

    // Seed distinct existing rows so launch admission limits do not reduce the concurrency
    // exercised by the worker test.
    let resident_cap = tunel_cp::daemon::MAX_INBOUND_WORKERS;
    let worker_cap = tunel_cp::daemon::MAX_INBOUND_WORKERS;
    let burst = worker_cap;
    let mut ids = Vec::new();
    for n in 0..resident_cap {
        let id = format!("legacy-{n}");
        tunel_cp::testing::register_resident_at(&registry_path, &id, ResidentState::Running);
        ids.push(id);
    }
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    let keys = proto::identity::Keys::generate();
    for n in 0..burst {
        let id = &ids[n % ids.len()];
        let payload =
            // Include `issued_at` so freshness validation admits the request to a worker.
            serde_json::json!({
                "action": "stop", "model_id": id, "nonce": format!("n-{n}"),
                "issued_at": proto::frame::now_ms(),
            });
        let msg = TunToCp::Inbound {
            device_id: "d1".into(),
            frame: proto::frame::Frame {
                v: proto::frame::PROTO_V,
                channel: "control".into(),
                model_id: Some(id.clone()),
                seq: 0,
                ts: proto::frame::now_ms(),
                kind: "stop".into(),
                content_type: "application/json".into(),
                body: Some(proto::identity::signed_body(&keys, &payload)),
                blob_ref: None,
                part: None,
                parts: None,
            },
        };
        writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    }
    writer.flush().unwrap();

    let mut acked = std::collections::HashSet::new();
    let mut line = String::new();
    while acked.len() < burst {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        if frame.kind != "stop_ack" {
            continue;
        }
        let body = frame.body.as_ref().unwrap();
        acked.insert(body["nonce"].as_str().unwrap().to_string());
    }

    assert_eq!(
        acked.len(),
        burst,
        "a stop the daemon would not run was left with no answer, which the phone reads as the kill switch being down"
    );
    let observed = peak.load(Ordering::SeqCst);
    assert!(observed <= resident_cap);
    assert!(observed <= worker_cap);
    assert!(
        observed > 1,
        "nothing ran concurrently, so this test proved nothing about the bound"
    );
}

/// Fill worker slots with stops on distinct residents so they do not serialise on one resident
/// gate. Browse must answer with a busy listing when no slot is free, rather than leave the
/// screen waiting without a result.
#[test]
fn a_browse_that_arrives_with_every_worker_slot_taken_is_still_answered() {
    use std::sync::atomic::AtomicUsize;

    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let launcher = Arc::new(SlowStop {
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: Arc::new(AtomicUsize::new(0)),
        hold: std::time::Duration::from_millis(500),
    });
    let cap = tunel_cp::daemon::MAX_INBOUND_WORKERS;
    let registry_path = cfg.registry_path.clone();
    let cp = Cp::new(cfg, launcher).unwrap();
    let mut ids = Vec::new();
    for n in 0..cap {
        let id = format!("legacy-{n}");
        tunel_cp::testing::register_resident_at(&registry_path, &id, ResidentState::Running);
        ids.push(id);
    }
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    for n in 0..tunel_cp::daemon::MAX_INBOUND_WORKERS {
        let id = &ids[n % ids.len()];
        let payload = serde_json::json!({
            "action": "stop", "model_id": id, "nonce": format!("s-{n}"),
            "issued_at": proto::frame::now_ms(),
        });
        let msg = TunToCp::Inbound {
            device_id: "d1".into(),
            frame: proto::frame::Frame {
                v: proto::frame::PROTO_V,
                channel: "control".into(),
                model_id: Some(id.clone()),
                seq: 0,
                ts: proto::frame::now_ms(),
                kind: "stop".into(),
                content_type: "application/json".into(),
                body: Some(
                    serde_json::json!({ "payload": payload.to_string(), "sig": "unchecked-here" }),
                ),
                blob_ref: None,
                part: None,
                parts: None,
            },
        };
        writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    }
    // The reader claims slots synchronously before spawning each stop worker. Sending browse
    // next on that reader tests refusal while those slots remain occupied.
    let browse_msg = TunToCp::Inbound {
        device_id: "d1".into(),
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "control".into(),
            model_id: None,
            seq: 0,
            ts: proto::frame::now_ms(),
            kind: "browse".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({ "path": "/wherever", "nonce": "b-1" })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    };
    writeln!(writer, "{}", serde_json::to_string(&browse_msg).unwrap()).unwrap();
    writer.flush().unwrap();

    let mut line = String::new();
    let mut listing = None;
    for _ in 0..(cap + 5) {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        if frame.kind == "listing" {
            listing = Some(frame.body.unwrap());
            break;
        }
    }
    let listing = listing
        .expect("a browse that arrived while every worker slot was taken got no answer at all");
    assert_eq!(listing["path"], "/wherever");
    assert_eq!(listing["entries"], serde_json::json!([]));
    assert!(
        listing["error"]
            .as_str()
            .unwrap_or_default()
            .contains("busy"),
        "{listing:?}"
    );
    // The busy response is built on the reader, which must retain the browse nonce so the
    // phone correlates it with the requested folder.
    assert_eq!(listing["nonce"], "b-1", "{listing:?}");
}

/// Capacity refusal must return `busy`. Returning `failed` would tell the app the resident is
/// down even though neither its state nor a resume attempt was checked.
#[test]
fn a_resume_that_arrives_with_every_worker_slot_taken_is_acked_busy_not_failed() {
    use std::sync::atomic::AtomicUsize;

    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let launcher = Arc::new(SlowStop {
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: Arc::new(AtomicUsize::new(0)),
        hold: std::time::Duration::from_millis(500),
    });
    let cap = tunel_cp::daemon::MAX_INBOUND_WORKERS;
    let registry_path = cfg.registry_path.clone();
    let cp = Cp::new(cfg, launcher).unwrap();
    let mut ids = Vec::new();
    for n in 0..cap {
        let id = format!("legacy-{n}");
        tunel_cp::testing::register_resident_at(&registry_path, &id, ResidentState::Running);
        ids.push(id);
    }
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    for n in 0..tunel_cp::daemon::MAX_INBOUND_WORKERS {
        let id = &ids[n % ids.len()];
        let payload = serde_json::json!({
            "action": "stop", "model_id": id, "nonce": format!("s-{n}"),
            "issued_at": proto::frame::now_ms(),
        });
        let msg = TunToCp::Inbound {
            device_id: "d1".into(),
            frame: proto::frame::Frame {
                v: proto::frame::PROTO_V,
                channel: "control".into(),
                model_id: Some(id.clone()),
                seq: 0,
                ts: proto::frame::now_ms(),
                kind: "stop".into(),
                content_type: "application/json".into(),
                body: Some(
                    serde_json::json!({ "payload": payload.to_string(), "sig": "unchecked-here" }),
                ),
                blob_ref: None,
                part: None,
                parts: None,
            },
        };
        writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    }
    // The reader claims slots before starting stop workers. Send resume next to test capacity
    // refusal before any registry lookup, even for an unregistered id.
    let resume_payload = serde_json::json!({
        "action": "resume", "model_id": "nonexistent-model", "nonce": "r1",
        "issued_at": proto::frame::now_ms(),
    });
    let resume_msg = TunToCp::Inbound {
        device_id: "d1".into(),
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "control".into(),
            model_id: None,
            seq: 0,
            ts: proto::frame::now_ms(),
            kind: "resume".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({
                "payload": resume_payload.to_string(),
                "sig": "unchecked-here",
            })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    };
    writeln!(writer, "{}", serde_json::to_string(&resume_msg).unwrap()).unwrap();
    writer.flush().unwrap();

    let mut line = String::new();
    let mut ack = None;
    for _ in 0..(cap + 5) {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        if frame.kind == "resume_ack" {
            ack = Some(frame.body.unwrap());
            break;
        }
    }
    let ack =
        ack.expect("a resume that arrived while every worker slot was taken got no answer at all");
    assert_eq!(ack["nonce"], "r1");
    assert_eq!(
        ack["result"], "busy",
        "a refusal for want of capacity must not read as a state that was actually checked: {ack:?}"
    );
}

/// A capacity refusal still needs a `chat_ack` carrying the send nonce. Without it the phone
/// reaches its receipt deadline and reports unknown delivery instead of rejection.
#[test]
fn a_chat_that_arrives_with_every_worker_slot_taken_is_still_answered() {
    use std::sync::atomic::AtomicUsize;

    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let launcher = Arc::new(SlowStop {
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: Arc::new(AtomicUsize::new(0)),
        hold: std::time::Duration::from_millis(500),
    });
    let cap = tunel_cp::daemon::MAX_INBOUND_WORKERS;
    let registry_path = cfg.registry_path.clone();
    let cp = Cp::new(cfg, launcher).unwrap();
    let mut ids = Vec::new();
    for n in 0..cap {
        let id = format!("legacy-{n}");
        tunel_cp::testing::register_resident_at(&registry_path, &id, ResidentState::Running);
        ids.push(id);
    }
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    for n in 0..tunel_cp::daemon::MAX_INBOUND_WORKERS {
        let id = &ids[n % ids.len()];
        let payload = serde_json::json!({
            "action": "stop", "model_id": id, "nonce": format!("s-{n}"),
            "issued_at": proto::frame::now_ms(),
        });
        let msg = TunToCp::Inbound {
            device_id: "d1".into(),
            frame: proto::frame::Frame {
                v: proto::frame::PROTO_V,
                channel: "control".into(),
                model_id: Some(id.clone()),
                seq: 0,
                ts: proto::frame::now_ms(),
                kind: "stop".into(),
                content_type: "application/json".into(),
                body: Some(
                    serde_json::json!({ "payload": payload.to_string(), "sig": "unchecked-here" }),
                ),
                blob_ref: None,
                part: None,
                parts: None,
            },
        };
        writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    }
    // Send chat after the stop frames on the same reader, which claims worker slots
    // synchronously.
    let chat_msg = TunToCp::Inbound {
        device_id: "d1".into(),
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "control".into(),
            model_id: Some(ids[0].clone()),
            seq: 0,
            ts: proto::frame::now_ms(),
            kind: "chat".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({ "text": "are you there", "nonce": "c1" })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    };
    writeln!(writer, "{}", serde_json::to_string(&chat_msg).unwrap()).unwrap();
    writer.flush().unwrap();

    let mut line = String::new();
    let mut ack = None;
    for _ in 0..(cap + 5) {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        if frame.kind == "chat_ack" {
            ack = Some(frame.body.unwrap());
            break;
        }
    }
    let ack =
        ack.expect("a chat that arrived while every worker slot was taken got no answer at all");
    assert_eq!(ack["nonce"], "c1");
    assert_eq!(ack["model_id"], ids[0]);
    assert_eq!(
        ack["delivered"], false,
        "a chat that was never handed to a resident was acked as delivered: {ack:?}"
    );
    assert!(
        ack["reason"] == "busy. Try again.",
        "a refusal for want of capacity said nothing about why: {ack:?}"
    );
}

/// Compact and model sheets display the detail as a standalone sentence. Chat places it after
/// "Not delivered — ", so its lowercase clause cannot be reused here.
#[test]
fn a_compact_and_a_model_switch_refused_for_capacity_read_as_sentences() {
    use std::sync::atomic::AtomicUsize;

    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let launcher = Arc::new(SlowStop {
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: Arc::new(AtomicUsize::new(0)),
        hold: std::time::Duration::from_millis(500),
    });
    let cap = tunel_cp::daemon::MAX_INBOUND_WORKERS;
    let registry_path = cfg.registry_path.clone();
    let cp = Cp::new(cfg, launcher).unwrap();
    let mut ids = Vec::new();
    for n in 0..cap {
        let id = format!("legacy-{n}");
        tunel_cp::testing::register_resident_at(&registry_path, &id, ResidentState::Running);
        ids.push(id);
    }
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    let signed = |kind: &str, id: &str, payload: serde_json::Value| TunToCp::Inbound {
        device_id: "d1".into(),
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "control".into(),
            model_id: Some(id.to_string()),
            seq: 0,
            ts: proto::frame::now_ms(),
            kind: kind.into(),
            content_type: "application/json".into(),
            body: Some(
                serde_json::json!({ "payload": payload.to_string(), "sig": "unchecked-here" }),
            ),
            blob_ref: None,
            part: None,
            parts: None,
        },
    };
    for n in 0..cap {
        let id = &ids[n % ids.len()];
        let msg = signed(
            "stop",
            id,
            serde_json::json!({
                "action": "stop", "model_id": id, "nonce": format!("s-{n}"),
                "issued_at": proto::frame::now_ms(),
            }),
        );
        writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    }
    let compact = signed(
        "compact",
        &ids[0],
        serde_json::json!({
            "action": "compact", "model_id": ids[0], "nonce": "k1",
            "issued_at": proto::frame::now_ms(),
        }),
    );
    let switch = signed(
        "set_harness_model",
        &ids[0],
        serde_json::json!({
            "action": "set_harness_model", "model_id": ids[0], "harness_model": "sonnet",
            "nonce": "m1", "issued_at": proto::frame::now_ms(),
        }),
    );
    writeln!(writer, "{}", serde_json::to_string(&compact).unwrap()).unwrap();
    writeln!(writer, "{}", serde_json::to_string(&switch).unwrap()).unwrap();
    writer.flush().unwrap();

    let mut compact_ack = None;
    let mut switch_ack = None;
    let mut line = String::new();
    for _ in 0..(cap + 10) {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        match frame.kind.as_str() {
            "compact_ack" => compact_ack = frame.body,
            "harness_model_ack" => switch_ack = frame.body,
            _ => {}
        }
        if compact_ack.is_some() && switch_ack.is_some() {
            break;
        }
    }
    let compact_ack = compact_ack.expect("a compact refused for capacity got no answer");
    let switch_ack = switch_ack.expect("a model switch refused for capacity got no answer");
    assert_eq!(compact_ack["nonce"], "k1");
    assert_eq!(compact_ack["detail"], "Busy. Try again.", "{compact_ack:?}");
    assert_eq!(switch_ack["nonce"], "m1");
    assert_eq!(switch_ack["detail"], "Busy. Try again.", "{switch_ack:?}");
}

/// The daemon keeps the outbox bounded even when it contains only messages unavailable through range
/// replay, such as pushes and acknowledgements. Preferring recoverable frames for eviction
/// must not disable the cap when none remain.
#[test]
fn an_outbox_full_of_unevictable_messages_still_stops_growing() {
    use proto::link::CpToTun;
    let cap = tunel_cp::daemon::OUTBOX_CAP;
    let mut queue = std::collections::VecDeque::new();
    for n in 0..cap + 10 {
        tunel_cp::testing::enqueue(
            &mut queue,
            CpToTun::Notify {
                device_id: None,
                model_id: None,
                kind: proto::push::NotifyKind::from_word(&format!("push-{n}")),
                name: None,
            },
        );
    }

    assert_eq!(queue.len(), cap, "the cap is not a bound");
    // Discard the oldest messages first when no recoverable frame remains. Keeping recent
    // wake-ups is preferable to allowing memory growth that could terminate the daemon and its
    // stop path.
    let kinds: Vec<String> = queue
        .iter()
        .map(|m| match m {
            CpToTun::Notify { kind, .. } => kind.as_wire().to_string(),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(kinds.first().unwrap(), "push-10");
    assert_eq!(kinds.last().unwrap(), &format!("push-{}", cap + 9));
}

/// The daemon prefers range-recoverable trace frames over acknowledgements when evicting from the outbox.
#[test]
fn the_outbox_discards_a_recoverable_frame_before_an_acknowledgement() {
    use proto::link::CpToTun;
    let cap = tunel_cp::daemon::OUTBOX_CAP;
    let mut queue = std::collections::VecDeque::new();
    tunel_cp::testing::enqueue(
        &mut queue,
        CpToTun::Deliver {
            channel: "control".into(),
            frame: tunel_cp::daemon::frame(
                "control",
                Some("m1"),
                "stop_ack",
                serde_json::json!({ "result": "stopped" }),
            ),
        },
    );
    for n in 0..cap {
        tunel_cp::testing::enqueue(
            &mut queue,
            CpToTun::Deliver {
                channel: "trace/m1".into(),
                frame: tunel_cp::daemon::frame(
                    "trace/m1",
                    Some("m1"),
                    "trace",
                    serde_json::json!({ "n": n }),
                ),
            },
        );
    }

    assert_eq!(queue.len(), cap);
    let acks = queue
        .iter()
        .filter(|m| matches!(m, CpToTun::Deliver { frame, .. } if frame.kind == "stop_ack"))
        .count();
    assert_eq!(
        acks, 1,
        "the ack was evicted while recoverable traces were still queued"
    );
}

/// The daemon preserves launch acknowledgements ahead of recoverable traces. Otherwise the app can time out while
/// a resident already has write access to the directory.
#[test]
fn the_outbox_discards_a_recoverable_frame_before_a_launch_acknowledgement() {
    use proto::link::CpToTun;
    let cap = tunel_cp::daemon::OUTBOX_CAP;
    let mut queue = std::collections::VecDeque::new();
    tunel_cp::testing::enqueue(
        &mut queue,
        CpToTun::Deliver {
            channel: "control".into(),
            frame: tunel_cp::daemon::frame(
                "control",
                None,
                "launch_ack",
                serde_json::json!({ "nonce": "n1", "result": "started", "model_id": "m1" }),
            ),
        },
    );
    for n in 0..cap {
        tunel_cp::testing::enqueue(
            &mut queue,
            CpToTun::Deliver {
                channel: "trace/m1".into(),
                frame: tunel_cp::daemon::frame(
                    "trace/m1",
                    Some("m1"),
                    "trace",
                    serde_json::json!({ "n": n }),
                ),
            },
        );
    }

    assert_eq!(queue.len(), cap);
    let acks = queue
        .iter()
        .filter(|m| matches!(m, CpToTun::Deliver { frame, .. } if frame.kind == "launch_ack"))
        .count();
    assert_eq!(
        acks, 1,
        "the launch ack was evicted while recoverable traces were still queued"
    );
}

/// Page by serialized bytes as well as frame count. A few hundred harness records can exceed
/// Noise's 65,535-byte message limit, which includes its 16-byte authentication tag. An
/// oversized history envelope fails the session and drops the WebSocket, preventing the phone
/// from loading the same gap on retry.
#[test]
fn a_long_history_is_answered_in_pages_the_phone_can_walk() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    // Seed about 200 KiB so the history cannot fit in one encrypted reply.
    let total = 200;
    let big = "y".repeat(1024);
    for n in 0..total {
        tunel_cp::testing::record_trace(&cp, "m1", serde_json::json!({ "text": big, "n": n }))
            .unwrap();
    }
    let runner = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&runner));

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    let mut seen: Vec<u64> = Vec::new();
    let mut from = 1;
    let mut pages = 0;
    let mut line = String::new();
    while (seen.len() as u64) < total {
        let req = TunToCp::RangeRequest {
            device_id: "d1".into(),
            channel: "trace/m1".into(),
            from_seq: from,
            to_seq: total + 1,
            from_part: 0,
            ask: 0,
        };
        writeln!(writer, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        writer.flush().unwrap();

        let frames = loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0, "the link closed");
            if let Ok(CpToTun::History { frames, .. }) = serde_json::from_str::<CpToTun>(&line) {
                break frames;
            }
        };
        assert!(!frames.is_empty(), "a page of a non-empty range was empty");
        // Include the server-message envelope in the transport-size check.
        let encoded = serde_json::to_string(&proto::wire::ServerMsg::History {
            channel: "trace/m1".into(),
            frames: frames.clone(),
            rid: Some(u64::MAX),
        })
        .unwrap();
        assert!(
            encoded.len() < 65_535 - 16,
            "a {} byte reply fails the phone's session and drops the WebSocket",
            encoded.len()
        );
        pages += 1;
        from = frames.last().unwrap().seq + 1;
        seen.extend(frames.iter().map(|f| f.seq));
    }

    assert!(
        pages > 1,
        "the whole history fit in one reply; nothing paged"
    );
    assert_eq!(
        seen,
        (1..=total).collect::<Vec<u64>>(),
        "the pages did not tile the range: the phone's scrollback would show a hole or a repeat"
    );
}

/// The helper skips unrelated link messages while waiting for the Tail answer.
fn ask_for_a_tail(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    writer: &mut std::os::unix::net::UnixStream,
    channel: &str,
    after_seq: u64,
    tail: u64,
) -> (Vec<proto::frame::Frame>, u64, u64) {
    let req = TunToCp::TailRequest {
        device_id: "d1".into(),
        channel: channel.into(),
        after_seq,
        tail,
        ask: 0,
    };
    writeln!(writer, "{}", serde_json::to_string(&req).unwrap()).unwrap();
    writer.flush().unwrap();
    // Bound the read because `run_link` emits no heartbeat and an unanswered request leaves
    // the connection open and silent.
    writer
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => panic!("the link closed with no Tail reply"),
            Ok(_) => {}
            Err(e) => panic!("no Tail reply to the tail request: {e}"),
        }
        if let Ok(CpToTun::Tail {
            device_id,
            frames,
            missing_from,
            missing_to,
            ..
        }) = serde_json::from_str::<CpToTun>(&line)
        {
            assert_eq!(device_id, "d1", "the reply went to the wrong device");
            return (frames, missing_from, missing_to);
        }
    }
}

/// Read the stored tail and omitted range. After a tunnel restart, its empty in-memory ring
/// alone cannot provide history for channels that have remained quiet.
#[test]
fn a_tail_request_is_answered_with_the_newest_records_and_the_span_it_leaves_out() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    for n in 1..=40u64 {
        tunel_cp::testing::record_trace(&cp, "m1", serde_json::json!({ "n": n })).unwrap();
    }
    let runner = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&runner));

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    let (frames, missing_from, missing_to) =
        ask_for_a_tail(&mut reader, &mut writer, "trace/m1", 0, 10);

    let seqs: Vec<u64> = frames.iter().map(|f| f.seq).collect();
    assert_eq!(
        seqs,
        (31..=40).collect::<Vec<u64>>(),
        "a tail of 10 over 40 records must be the newest ten, oldest-first"
    );
    // Check bodies as well as sequence numbers to exclude records from a different
    // conversation.
    assert_eq!(frames[0].body.as_ref().unwrap()["n"], 31);
    assert_eq!(frames[9].body.as_ref().unwrap()["n"], 40);
    assert_eq!(
        (missing_from, missing_to),
        (1, 30),
        "the span the phone is not being shown was reported as {missing_from}..={missing_to}"
    );
}

/// The daemon does not report gaps for records never written: range requests would return empty forever and
/// the phone could not settle where its history starts.
#[test]
fn a_channel_shorter_than_the_tail_says_nothing_is_missing() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    for n in 1..=3u64 {
        tunel_cp::testing::record_trace(&cp, "m1", serde_json::json!({ "n": n })).unwrap();
    }
    let runner = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&runner));

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    let (frames, missing_from, missing_to) =
        ask_for_a_tail(&mut reader, &mut writer, "trace/m1", 0, 100);
    assert_eq!(
        frames.iter().map(|f| f.seq).collect::<Vec<u64>>(),
        vec![1, 2, 3]
    );
    assert_eq!(
        (missing_from, missing_to),
        (0, 0),
        "a channel of three records claimed {missing_from}..={missing_to} was being held back"
    );

    let (frames, missing_from, missing_to) =
        ask_for_a_tail(&mut reader, &mut writer, "trace/never", 0, 100);
    assert!(frames.is_empty());
    assert_eq!((missing_from, missing_to), (0, 0));
}

/// Choose the newest records within the byte budget. Cutting an oldest-first tail page can
/// omit the channel end without saying so, since the reply marks only the older omitted
/// range.
#[test]
fn a_tail_of_large_records_still_reaches_the_end_of_the_channel() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());

    // Seed roughly 6 MiB so a requested tail exceeds the page budget.
    let total = 100u64;
    let big = "y".repeat(64 * 1024);
    for n in 1..=total {
        tunel_cp::testing::record_trace_silently(
            &cp,
            "m1",
            serde_json::json!({ "text": big, "n": n }),
        )
        .unwrap();
    }
    tunel_cp::testing::deliver(
        &cp,
        TunToCp::TailRequest {
            device_id: "d1".into(),
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: total,
            ask: 0,
        },
    )
    .unwrap();
    let (frames, missing_from, missing_to) = link
        .sent()
        .into_iter()
        .find_map(|message| match message {
            CpToTun::Tail {
                frames,
                missing_from,
                missing_to,
                ..
            } => Some((frames, missing_from, missing_to)),
            _ => None,
        })
        .expect("the tail request produced no Tail reply");

    let last = frames.last().expect("a tail of a full channel was empty");
    assert_eq!(
        last.seq, total,
        "the tail stopped at {} of {total}: the end of the conversation is what was asked for and \
         it is the part that did not arrive",
        last.seq
    );
    // Include the last part of the newest record, or the phone cannot render it.
    assert!(
        matches!((last.part, last.parts), (None, None) | (Some(_), Some(_)))
            && !matches!((last.part, last.parts), (Some(p), Some(n)) if p + 1 < n),
        "the tail ended inside record {}: {:?}/{:?}",
        last.seq,
        last.part,
        last.parts
    );
    // The omitted range must end immediately before the first returned record so no sequence
    // is both unshown and unmarked.
    let first = frames.first().unwrap().seq;
    if first > 1 {
        assert_eq!(
            (missing_from, missing_to),
            (1, first - 1),
            "records {}..={} are neither shown nor marked",
            missing_to + 1,
            first - 1
        );
    } else {
        assert_eq!((missing_from, missing_to), (0, 0));
    }
}

/// Split oversized records before the tunnel size guard. A dropped whole record never enters
/// the replay log, so the phone receives neither its content nor a detectable sequence gap
/// even though it is stored on disk. Records below the chunking ceiling must arrive in
/// accepted parts.
#[test]
fn a_record_too_large_to_deliver_arrives_in_pieces_the_tunnel_accepts() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let store_dir = cfg.store_dir.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    let huge = "z".repeat(200 * 1024);
    tunel_cp::testing::record_trace(
        &cp,
        "m1",
        serde_json::json!({ "type": "user", "text": huge.clone() }),
    )
    .unwrap();

    let runner = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&runner));
    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream);

    let mut delivered: Vec<proto::frame::Frame> = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "the link closed");
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        if frame.kind != "trace" {
            continue;
        }
        let done = match (frame.part, frame.parts) {
            (Some(p), Some(n)) => p + 1 == n,
            _ => true,
        };
        delivered.push(frame);
        if done {
            break;
        }
    }
    assert!(delivered.len() > 1, "a 200KB record must not travel whole");
    assert!(
        delivered
            .iter()
            .all(|f| f.channel == "trace/m1" && f.seq == 1),
        "every piece stands at the record's own position"
    );

    // Check each part against a fresh hub to isolate the size guard from replay handling of
    // shared sequence numbers and distinct parts.
    for f in &delivered {
        let mut hub = Hub::new(16);
        hub.ingest(f.clone());
        let replayed = match hub.replay("trace/m1", 0, 0) {
            proto::replay::Replay::Complete(frames) => frames,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            replayed.len(),
            1,
            "the tunnel's size guard dropped a piece that was cut to fit under it"
        );
    }

    let joined = tunel_cp::store::joined_body(&delivered).expect("the pieces rejoin");
    assert_eq!(joined["text"], serde_json::json!(huge));

    // Keep the original record whole in storage while delivery splits it.
    let stored = tunel_cp::store::TraceStore::open(&store_dir, u64::MAX)
        .unwrap()
        .range("trace/m1", 1, 2)
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].body.as_ref().unwrap()["text"], huge);
}

/// The daemon bounds omission-marker size independently of record size so even multi-megabyte tool output
/// can be represented on the link.
#[test]
fn a_pathological_record_still_produces_a_marker_under_the_limit() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    // Oversize every field the marker might copy so no unbounded echo can pass.
    let vast = "q".repeat(2 * 1024 * 1024);
    tunel_cp::testing::record_trace(
        &cp,
        "m1",
        serde_json::json!({
            "type": vast.clone(),
            "text": vast.clone(),
            "tool_use": { "input": vast.clone() },
        }),
    )
    .unwrap();

    let runner = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&runner));
    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream);

    let mut line = String::new();
    let delivered = loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "the link closed");
        if let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) {
            if frame.kind == "trace" {
                break frame;
            }
        }
    };

    let encoded = serde_json::to_string(&delivered).unwrap();
    assert!(
        encoded.len() < 2048,
        "a marker of {} bytes is a function of the record it replaced",
        encoded.len()
    );

    // Check the tunnel accepts the marker in addition to measuring its size.
    let mut hub = Hub::new(16);
    hub.ingest(delivered);
    match hub.replay("trace/m1", 0, 0) {
        proto::replay::Replay::Complete(frames) => assert_eq!(frames.len(), 1),
        other => panic!("unexpected {other:?}"),
    }
}

/// Live and history delivery must split records below the chunking ceiling into identical
/// parts at the record's sequence.
#[test]
fn a_large_record_is_delivered_in_pieces_that_rejoin() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    let big = "y".repeat(200_000);
    tunel_cp::testing::record_trace(&cp, "m1", serde_json::json!({ "text": big.clone() })).unwrap();

    let runner = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&runner));
    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream);

    let mut delivered: Vec<proto::frame::Frame> = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "the link closed");
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        if frame.kind != "trace" {
            continue;
        }
        let done = match (frame.part, frame.parts) {
            (Some(p), Some(n)) => p + 1 == n,
            _ => true,
        };
        delivered.push(frame);
        if done {
            break;
        }
    }

    assert!(delivered.len() > 1, "a 200KB record must not travel whole");
    assert!(
        delivered.iter().all(|f| f.seq == delivered[0].seq),
        "pieces share a sequence"
    );
    for f in &delivered {
        let size = serde_json::to_string(f).unwrap().len();
        assert!(size <= MAX_DELIVER_BYTES, "a piece is {size} bytes");
    }
    let joined = joined_body(&delivered).expect("the pieces rejoin");
    assert_eq!(joined["text"], serde_json::json!(big));
}

/// Above `MAX_CHUNKED_BYTES`, send an omission marker to bound phone reassembly memory.
#[test]
fn a_record_beyond_the_chunking_ceiling_is_still_a_marker() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    let huge = "z".repeat(MAX_CHUNKED_BYTES + 1);
    tunel_cp::testing::record_trace(&cp, "m1", serde_json::json!({ "text": huge })).unwrap();

    let runner = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&runner));
    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream);

    let mut line = String::new();
    let delivered = loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "the link closed");
        if let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) {
            if frame.kind == "trace" {
                break frame;
            }
        }
    };
    assert!(
        delivered
            .body
            .as_ref()
            .unwrap()
            .get("omitted_bytes")
            .is_some(),
        "past the chunking ceiling delivery must still fall back to a marker: {:?}",
        delivered.body
    );
    assert_eq!(
        delivered.part, None,
        "a marker is not one piece among several"
    );
    assert_eq!(delivered.parts, None);
}

/// A history page can end inside a split record. Resume with both sequence and `from_part`:
/// advancing the sequence loses remaining parts, while repeating the sequence without a part
/// cursor loops over the first page.
#[test]
fn a_history_walk_resumes_inside_a_record_it_could_not_finish() {
    let dir = tempfile::tempdir().unwrap();
    let store = TraceStore::open(dir.path(), u64::MAX).unwrap();

    let big = "w".repeat(200_000);
    store
        .append(tunel_cp::daemon::frame(
            "trace/m1",
            Some("m1"),
            "trace",
            serde_json::json!({ "text": big.clone() }),
        ))
        .unwrap();

    let mut collected: Vec<proto::frame::Frame> = Vec::new();
    let (mut seq, mut part) = (1u64, 0u32);
    for _ in 0..64 {
        let page = store
            .range_page("trace/m1", seq, u64::MAX, part, 512, MAX_HISTORY_BYTES)
            .unwrap();
        if page.is_empty() {
            break;
        }
        let last = page.last().unwrap().clone();
        collected.extend(page);
        match (last.part, last.parts) {
            (Some(p), Some(n)) if p + 1 < n => {
                seq = last.seq;
                part = p + 1;
            }
            _ => {
                seq = last.seq + 1;
                part = 0;
            }
        }
    }

    let n = collected[0]
        .parts
        .expect("a piece names how many there are");
    assert_eq!(collected.len(), n as usize);
    assert!(collected
        .iter()
        .enumerate()
        .all(|(i, f)| f.part == Some(i as u32)));
    assert_eq!(
        joined_body(&collected).unwrap()["text"],
        serde_json::json!(big)
    );
}

/// Live delivery and history use identical part counts, numbering and bytes. The phone can
/// receive one record through both paths after reconnecting, so independent split budgets
/// would prevent correct reassembly. Both use `MAX_DELIVER_BYTES`.
#[test]
fn the_live_path_and_the_history_path_split_a_record_identically() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let store_dir = cfg.store_dir.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    let big = "v".repeat(200_000);
    tunel_cp::testing::record_trace(&cp, "m1", serde_json::json!({ "text": big.clone() })).unwrap();

    let runner = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&runner));
    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream);

    let mut live: Vec<proto::frame::Frame> = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "the link closed");
        let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) else {
            continue;
        };
        if frame.kind != "trace" {
            continue;
        }
        let done = match (frame.part, frame.parts) {
            (Some(p), Some(n)) => p + 1 == n,
            _ => true,
        };
        live.push(frame);
        if done {
            break;
        }
    }

    // Read the same stored record through history with a page budget separate from the
    // part-size budget.
    let store = TraceStore::open(&store_dir, u64::MAX).unwrap();
    let mut history: Vec<proto::frame::Frame> = Vec::new();
    let (mut seq, mut part) = (1u64, 0u32);
    for _ in 0..64 {
        let page = store
            .range_page("trace/m1", seq, u64::MAX, part, 512, MAX_HISTORY_BYTES)
            .unwrap();
        if page.is_empty() {
            break;
        }
        let last = page.last().unwrap().clone();
        history.extend(page);
        match (last.part, last.parts) {
            (Some(p), Some(n)) if p + 1 < n => {
                seq = last.seq;
                part = p + 1;
            }
            _ => {
                seq = last.seq + 1;
                part = 0;
            }
        }
    }

    assert_eq!(
        live.len(),
        history.len(),
        "the two paths cut a different number of pieces out of the same record"
    );
    assert!(
        live.len() > 1,
        "a 200KB record must actually be split for this to test anything"
    );
    for (l, h) in live.iter().zip(history.iter()) {
        assert_eq!(l.part, h.part, "the two paths numbered a piece differently");
        assert_eq!(l.parts, h.parts);
        assert_eq!(
            l.body, h.body,
            "the two paths cut the record at different byte offsets"
        );
    }
}

#[test]
fn a_resident_that_finishes_at_once_still_has_its_trace() {
    // A short-lived harness can exit after buffering its entire trace in the socket. This case
    // uses `ChildLauncher`, whose recorded peer identity remains after exit. Production
    // `SystemdLauncher` verifies `/proc/<pid>` when reading the first message and can refuse
    // an already-exited peer. The live-manager race is outside this fixture's coverage. See
    // `a_peer_that_has_already_exited_cannot_be_identified`.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&tunnel, dir.path());
    cfg.claude_bin = fixture("quick-resident.sh");
    let store_dir = cfg.store_dir.clone();
    let launcher = Arc::new(ChildLauncher::default());
    let _residents = Residents::new(launcher.clone(), cfg.registry_path.clone());
    let cp = Arc::new(Cp::new(cfg, launcher.clone()).unwrap());

    let runner = cp.clone();
    let adapter = std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    // Check session registration so refusal of the already-exited peer cannot pass unnoticed.
    let session = wait_past(PROCESS_START, "the quick resident's session", || {
        Ok(cp.record(&id).and_then(|rec| rec.session_id))
    });
    assert_eq!(session, "quick-1");

    // The `SessionStarted` and `Trace` adapter events are separate, so wait for the trace
    // independently of session registration.
    wait("the resident's records to reach the store", || {
        let stored = store_dir.read_dir().unwrap().any(|entry| {
            let path = entry.unwrap().path();
            path.is_file()
                && std::fs::read_to_string(path)
                    .unwrap()
                    .contains("done already")
        });
        Ok(stored.then_some(()))
    });
    wait("the quick resident to exit naturally", || {
        Ok(matches!(
            launcher.liveness(&tunel_cp::launcher::unit_for(&id)),
            Liveness::Gone
        )
        .then_some(()))
    });
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap();
}

/// Control peer refusal and liveness independently to exercise `note_refused_connection`.
struct RefusesEveryone(Liveness);

impl ResidentLauncher for RefusesEveryone {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        anyhow::bail!("could not read /proc/1/cgroup: No such file or directory")
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        self.0.clone()
    }
}

fn registered(dir: &std::path::Path, tunnel: &FakeTunnel, verdict: Liveness) -> (Arc<Cp>, String) {
    // Use the socket already bound by `FakeTunnel` and retain this file's config layout and
    // heartbeat settings.
    let cp = tunel_cp::testing::CpBuilder::new(dir)
        .tunnel_socket(tunnel.path.clone())
        .allowed_tools(Some("Bash".into()))
        .heartbeat_ms(50)
        .launcher(Arc::new(RefusesEveryone(verdict)))
        .bind();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    (cp, id)
}

#[test]
fn a_refused_connection_from_a_resident_that_has_ended_says_so_on_the_map() {
    // Explain a refused connection whose unit is gone instead of leaving its row at `Starting`
    // with only a journal diagnostic.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cp, id) = registered(dir.path(), &tunnel, Liveness::Gone);
    let adapter = dir.path().join("adapter.sock");

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let sock = std::os::unix::net::UnixStream::connect(&adapter).unwrap();
    let mut w = sock.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "hello", "model_id": id })
    )
    .unwrap();
    w.flush().unwrap();

    let rec = wait(
        "the refused connection to move the row off `starting`",
        || {
            let got = cp.record(&id).expect("the record survived");
            Ok((got.state != ResidentState::Starting).then_some(got))
        },
    );
    assert_eq!(rec.state, ResidentState::Stopped);
    assert!(
        rec.reason.as_deref() == Some("Ended before it could be verified"),
        "the row does not say what happened to it"
    );
}

#[test]
fn a_refusal_cannot_be_used_to_write_off_a_working_resident() {
    // The refused connection's resident id is unverified. Require independent liveness
    // evidence before changing that record, or a same-account process could mark a healthy
    // resident stopped.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cp, id) = registered(dir.path(), &tunnel, Liveness::Alive);

    tunel_cp::testing::note_refused_connection(&cp, &id);
    assert_eq!(
        cp.record(&id).unwrap().state,
        ResidentState::Starting,
        "a resident whose unit is still alive was written off on an unverified claim"
    );
}

#[test]
fn a_refusal_writes_nothing_when_the_units_state_cannot_be_read() {
    // Unknown liveness does not prove termination.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cp, id) = registered(
        dir.path(),
        &tunnel,
        Liveness::Unknown("bus was busy".into()),
    );

    tunel_cp::testing::note_refused_connection(&cp, &id);
    assert_eq!(
        cp.record(&id).unwrap().state,
        ResidentState::Starting,
        "an unreadable unit state was treated as evidence the resident had ended"
    );
}

#[test]
fn a_resident_started_without_a_prompt_gets_no_opening_message() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let cfg = CpConfig {
        registry_path: dir.path().join("registry.json"),
        store_dir: dir.path().join("store"),
        adapter_socket: dir.path().join("adapter.sock"),
        tunnel_socket: sock,
        resident_bin: std::path::PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
        claude_bin: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh").into(),
        codex_bin: "codex".to_string(),
        allowed_tools: None,
        heartbeat_ms: 10_000,
        browse_root: None,
        preview_socket: None,
        // Use default ceilings. Resource-limit cases supply their own values.
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    };
    let launcher = std::sync::Arc::new(RecordingLaunch::default());
    let registry_path = cfg.registry_path.clone();
    let cp = std::sync::Arc::new(Cp::new(cfg, launcher.clone()).unwrap());

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("agents/mandate.md");

    let model_id = cp.start_resident(&proj, &mandate, None).unwrap();
    let launch = launcher.last_spec().unwrap();
    assert_eq!(launch.prompt, None);
    assert!(launch.authority_generation.is_none());
    assert!(launch.authority_policy.is_none());
    let registry = tunel_cp::registry::Registry::load_or_create(&registry_path).unwrap();
    assert!(!registry
        .get(&model_id)
        .unwrap()
        .execution
        .authority
        .can_delegate());
}

/// The helper keeps all row fields equal except the id so publication comparisons vary only the intended
/// field.
fn a_row(model_id: &str) -> proto::payload::ModelRow {
    proto::payload::ModelRow {
        id: model_id.to_string(),
        state: "running".into(),
        last_activity: 1,
        dir: "/nonexistent/proj".into(),
        created_at: 1,
        name: None,
        workspace_id: None,
        workspace_label: None,
        parent_id: None,
        origin: None,
        capabilities: None,
        execution_kind: None,
        execution_owner_id: None,
        authority_owner_id: None,
        execution_scope: None,
        native_state: None,
        native_task_label: None,
        native_generation: None,
        native_capabilities: None,
        reason: None,
        pending_approvals: None,
        harness: proto::harness::Harness::ClaudeCode,
        context_pct: None,
        context_used: None,
        context_window: None,
        context_threshold_pct: None,
        harness_model: None,
        harness_models: None,
        harness_model_entries: None,
        provider: None,
        stopping: false,
        stopping_note: None,
        finished_children: 0,
        failed_children: 0,
        finished_generation: None,
    }
}

/// Suppress unchanged heartbeat maps to avoid unnecessary redraws on the phone.
#[test]
fn the_activity_map_is_published_only_when_it_changes() {
    let cp = tunel_cp::testing::CpBuilder::new_temp_with(|b| b.launcher(Arc::new(NoLaunch)));
    cp.collect_link();

    let quiet = proto::payload::Activity {
        models: Vec::new(),
        warnings: vec![],
    };
    let busy = proto::payload::Activity {
        warnings: vec![],
        models: vec![a_row("m1")],
    };

    assert!(cp.publish_models_if_changed(quiet.clone()).unwrap());
    assert!(!cp.publish_models_if_changed(quiet.clone()).unwrap());
    assert!(!cp.publish_models_if_changed(quiet.clone()).unwrap());
    assert!(cp.publish_models_if_changed(busy).unwrap());
    // Publishing an earlier map after a change must still send a new frame.
    assert!(cp.publish_models_if_changed(quiet).unwrap());

    assert_eq!(cp.bodies("models").len(), 3);
}

/// Republish after reconnecting because a restarted tunnel no longer holds the last map for
/// devices, even when the control plane's map is unchanged.
#[test]
fn a_fresh_link_to_the_tunnel_re_publishes_the_activity_map() {
    let cp = tunel_cp::testing::CpBuilder::new_temp_with(|b| b.launcher(Arc::new(NoLaunch)));
    cp.collect_link();

    let map = proto::payload::Activity {
        warnings: vec![],
        models: vec![a_row("m1")],
    };
    assert!(cp.publish_models_if_changed(map.clone()).unwrap());
    assert!(!cp.publish_models_if_changed(map.clone()).unwrap());

    cp.forget_published_models();
    assert!(
        cp.publish_models_if_changed(map).unwrap(),
        "a reconnected control plane never told the tunnel what is running"
    );
    assert_eq!(cp.bodies("models").len(), 2);
}

/// Register without connecting a shim to model a known resident with no chat delivery path.
fn register_without_shim(cp: &Arc<Cp>, dir: &std::path::Path, name: &str) -> String {
    let proj = dir.join(name);
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    cp.start_resident(&proj, &mandate, Some("x")).unwrap()
}

/// Wait for the inbound worker so assertions inspect completed chat delivery.
fn deliver_chat(cp: &Arc<Cp>, model_id: &str, text: &str, nonce: &str) {
    tunel_cp::testing::deliver(
        cp,
        TunToCp::Inbound {
            device_id: "d1".into(),
            frame: tunel_cp::daemon::frame(
                "control",
                Some(model_id),
                "chat",
                serde_json::json!({ "text": text, "nonce": nonce }),
            ),
        },
    )
    .unwrap();
    assert!(
        tunel_cp::testing::wait_for_inbound_workers(cp),
        "an inbound worker was still running after ten seconds"
    );
}

/// Read through a fresh store handle so assertions inspect persisted bodies.
fn stored_records(store_dir: &std::path::Path, model_id: &str) -> Vec<serde_json::Value> {
    tunel_cp::store::TraceStore::open(store_dir, u64::MAX)
        .unwrap()
        .range(&format!("trace/{model_id}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body)
        .collect()
}

/// Persist delivered chat beside the model's reply so the conversation includes the operator's
/// question.
#[test]
fn a_delivered_chat_is_recorded_in_the_trace() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let store_dir = cfg.store_dir.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let model_id = "alpha".to_string();
    let _shim = tunel_cp::testing::connect_shim(&cp, &model_id);

    deliver_chat(&cp, &model_id, "please read the mandate", "nonce-1");

    let records = stored_records(&store_dir, &model_id);
    let user: Vec<_> = records.iter().filter(|r| r["type"] == "user").collect();
    assert_eq!(user.len(), 1, "the message the user sent is in the trace");
    assert_eq!(
        user[0]["message"]["content"][0]["text"],
        "please read the mandate"
    );
}

/// The daemon does not persist undelivered text as a user message because the trace would contradict its
/// acknowledgement.
#[test]
fn a_chat_that_could_not_be_delivered_is_not_recorded() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let store_dir = cfg.store_dir.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let model_id = register_without_shim(&cp, dir.path(), "alpha");

    deliver_chat(&cp, &model_id, "into the void", "nonce-2");

    let records = stored_records(&store_dir, &model_id);
    assert!(
        records.iter().all(|r| r["type"] != "user"),
        "a message that never reached the resident is not written as though it had"
    );
}

#[test]
fn a_fresh_connection_speaking_during_a_handoff_leaves_the_handoff_standing() {
    // Keep `HandingOff` when a fresh connection speaks during its kill. Promoting to `Running`
    // would make `KillConfirmed` settle as `Stopped` and send an ordinary end notification
    // despite successful handoff. Remaining in `HandingOff` is recoverable through kill
    // confirmation, kill failure or reconciliation evidence.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let store_dir = cfg.store_dir.clone();
    // Hold the kill until after the new connection speaks. The guard releases it on test
    // failure.
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let _release_held_stop = ReleaseHeldStop(hold.clone());
    let cp = Arc::new(
        Cp::new(
            cfg,
            Arc::new(GoneLauncher {
                hold_stop: hold.clone(),
            }),
        )
        .unwrap(),
    );
    let link = tunnel.collect(cp.clone());
    let closes = closes_decided(&cp);
    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-reconnect").unwrap();
    let first = shim_connection(&adapter, &id);
    receives_a_message(&cp, &first, &id).expect("the connection never became the resident's");

    let handing_off = cp.clone();
    let handoff_id = id.clone();
    let handoff = std::thread::spawn(move || handing_off.handoff(&handoff_id));
    wait("the handoff to declare itself", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::HandingOff)).then_some(()))
    });

    // Connect a replacement while the declared kill remains in flight.
    let second = shim_connection(&adapter, &id);
    receives_a_message(&cp, &second, &id).expect("the replacement connection never took over");
    let mut w = second.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();
    // No write signals a declined promotion, so observe that `HandingOff` remains unchanged
    // during this window.
    window(std::time::Duration::from_secs(1), "a promotion would land");
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::HandingOff),
        "a live harness spoke inside a declared handoff and took the record back"
    );

    // Successful confirmation must settle as `HandedOff` rather than `Stopped`.
    hold.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        handoff.join().unwrap().is_ok(),
        "the handoff reported failure, so what follows is not what a successful \
         one leaves behind"
    );
    wait("the confirmed kill to settle the record", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::HandedOff)).then_some(()))
    });
    // Wait for the trace after releasing the kill's gate. The adapter drain blocks on that
    // gate, so the earlier state assertion alone cannot prove this message was read.
    wait("the replacement's words to reach the trace", || {
        Ok((stored_records(&store_dir, &id)
            .iter()
            .any(|r| r["type"] == "assistant"))
        .then_some(()))
    });
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::HandedOff),
        "the message was read after the handover completed and took the record back"
    );

    drop(w);
    drop(second);
    drop(first);
    // A completed handoff must not be announced as the session ending.
    close_decided(&closes);
    assert!(
        link.bodies("resident_exited").is_empty(),
        "the close of a handed-over session was announced as the session ending: {:?}",
        link.bodies("resident_exited")
    );
}

/// Drive reconciliation manually without serving adapter or tunnel loops. Retain the fake
/// tunnel only to provide the configured socket path.
struct SweptCp {
    cp: Arc<Cp>,
    registry_path: std::path::PathBuf,
    _tunnel: FakeTunnel,
}

fn harness_with_liveness(liveness: Liveness) -> (SweptCp, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, tmp.path());
    let registry_path = cfg.registry_path.clone();
    let cp = Arc::new(Cp::open(cfg, Arc::new(SaysLiveness(liveness))).unwrap());
    (
        SweptCp {
            cp,
            registry_path,
            _tunnel: tunnel,
        },
        tmp,
    )
}

/// The helper uses `Cp::new` because only the singleton daemon writes the pending-approval disk mirror. A
/// one-shot `Cp::open` cannot support assertions through that mirror.
fn harness_with_liveness_persisting(liveness: Liveness) -> (SweptCp, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, tmp.path());
    let registry_path = cfg.registry_path.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(SaysLiveness(liveness))).unwrap());
    (
        SweptCp {
            cp,
            registry_path,
            _tunnel: tunnel,
        },
        tmp,
    )
}

/// Insert arbitrary persisted states directly because `start_resident` only creates `Starting`
/// records.
fn register(cp: &SweptCp, model_id: &str, state: ResidentState, session_id: Option<&str>) {
    register_at(&cp.registry_path, model_id, state, session_id);
}

/// Seed records before constructing the control plane for startup recovery cases.
fn register_at(
    registry_path: &std::path::Path,
    model_id: &str,
    state: ResidentState,
    session_id: Option<&str>,
) {
    tunel_cp::testing::register_resident_with(registry_path, model_id, state, |record| {
        record.mandate_path = record.dir.join("mandate.md");
        record.session_id = session_id.map(str::to_string);
    });
}

fn age_state(cp: &SweptCp, model_id: &str) {
    age_record(&cp.registry_path, model_id);
}

/// Reconciliation must detect deaths without a close or exit event, such as a harness
/// outliving its shim or a kill whose confirmation failed, rather than retain `Running` until
/// restart.
#[test]
fn a_sweep_settles_a_running_record_whose_unit_is_gone() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Gone);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Running,
        Some("sess-sweep-gone"),
    );
    age_state(&cp, "proj-aaaa");

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

/// Unknown liveness must not authorise resume or irreversible removal through `Stopped`.
#[test]
fn a_sweep_that_cannot_read_the_unit_changes_nothing() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Unknown("unreadable".into()));
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Running,
        Some("sess-sweep-unknown"),
    );
    age_state(&cp, "proj-aaaa");

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Running
    );
}

/// A completed handoff can still be active in a terminal. Reconciliation must preserve that
/// state and its explanation.
#[test]
fn a_completed_handoff_is_left_alone_by_the_sweep() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Gone);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::HandedOff,
        Some("sess-sweep-handed"),
    );
    age_state(&cp, "proj-aaaa");

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::HandedOff
    );
}

/// Reconcile an aged `HandingOff` declaration to `Stopped` when the unit is confirmed gone,
/// allowing phone controls again.
#[test]
fn an_abandoned_handoff_settles_stopped() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Gone);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::HandingOff,
        Some("sess-sweep-abandoned"),
    );
    age_state(&cp, "proj-aaaa");

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

/// Age by `state_since`, not `last_trace_ts`. Continuing trace activity must not indefinitely
/// postpone reconciliation of an abandoned declaration.
#[test]
fn a_busy_resident_does_not_keep_an_abandoned_handoff_looking_fresh() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Gone);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::HandingOff,
        Some("sess-sweep-busy"),
    );
    age_state(&cp, "proj-aaaa");
    // Refresh trace activity without refreshing the declared state timestamp.
    tunel_cp::testing::record_trace(
        &cp.cp,
        "proj-aaaa",
        serde_json::json!({ "t": "still here" }),
    )
    .unwrap();

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

/// Unknown liveness after the startup deadline does not permit `Stopped`, because the harness
/// may still be writing.
#[test]
fn a_start_that_never_arrived_and_cannot_be_read_is_unreachable() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Unknown("unreadable".into()));
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Starting,
        Some("sess-never-arrived"),
    );
    age_state(&cp, "proj-aaaa");

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Unreachable
    );
}

/// A failed start can result from a stale unit retaining the name. Supply liveness
/// independently so failure alone cannot be treated as evidence of termination.
struct FailsToLaunch(Liveness);

impl ResidentLauncher for FailsToLaunch {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        anyhow::bail!("this double never launches anything")
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        self.0.clone()
    }
}

fn a_failed_start(liveness: Liveness) -> Vec<tunel_cp::registry::ResidentRecord> {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let registry_path = cfg.registry_path.clone();
    let cp = Cp::open(cfg, Arc::new(FailsToLaunch(liveness))).unwrap();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();

    assert!(
        cp.start_resident(&proj, &mandate, Some("x")).is_err(),
        "this launcher refuses every launch"
    );
    tunel_cp::registry::Registry::load_or_create(&registry_path)
        .unwrap()
        .list()
        .into_iter()
        .cloned()
        .collect()
}

/// Remove a failed launch row only with confirmed absence, leaving no unusable row or reserved
/// name for a process that never started.
#[test]
fn a_start_whose_launch_failed_over_a_unit_confirmed_gone_leaves_no_row() {
    let records = a_failed_start(Liveness::Gone);

    assert!(records.is_empty(), "{records:?}");
}

/// A failed launch with unknown unit liveness can leave a stale process. Keep `Unreachable`
/// rather than permit resume or trace removal through `Stopped`.
#[test]
fn a_start_whose_launch_failed_over_a_unit_it_cannot_read_is_unreachable() {
    let records = a_failed_start(Liveness::Unknown("the bus was busy".into()));
    assert_eq!(records.len(), 1, "expected exactly one registered resident");
    let rec = &records[0];

    assert_eq!(rec.state, ResidentState::Unreachable);
    assert!(
        rec.reason.is_some(),
        "a row the user did not put down must say what put it there"
    );
}

/// Signal entry and bound the blocked probe so the test can write between candidate selection
/// and reconciliation's result application.
struct HoldsLiveness {
    entered: Arc<std::sync::atomic::AtomicBool>,
    hold: Arc<std::sync::atomic::AtomicBool>,
    answer: Liveness,
}

impl ResidentLauncher for HoldsLiveness {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        self.entered
            .store(true, std::sync::atomic::Ordering::SeqCst);
        wait_past(PROCESS_START, "the test to release the held probe", || {
            Ok((!self.hold.load(std::sync::atomic::Ordering::SeqCst)).then_some(()))
        });
        self.answer.clone()
    }
}

/// Probe without the registry lock to avoid blocking other writers for the launcher's entire
/// response time. Revalidate the state generation before applying the result. A handoff
/// declared during the probe must win, or a stale `Gone` reading can overwrite it and notify
/// an ordinary end before its kill confirms.
#[test]
fn a_declaration_that_lands_while_the_pass_is_probing_is_not_written_over() {
    let tmp = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, tmp.path());
    let registry_path = cfg.registry_path.clone();
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let _release = ReleaseHeldStop(hold.clone());
    let cp = Arc::new(
        Cp::open(
            cfg,
            Arc::new(HoldsLiveness {
                entered: entered.clone(),
                hold: hold.clone(),
                answer: Liveness::Gone,
            }),
        )
        .unwrap(),
    );
    let cp = SweptCp {
        cp,
        registry_path: registry_path.clone(),
        _tunnel: tunnel,
    };
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Running,
        Some("sess-generation"),
    );
    age_state(&cp, "proj-aaaa");

    let passing = cp.cp.clone();
    let pass = std::thread::spawn(move || tunel_cp::testing::reconcile_once(&passing));
    wait("the pass to probe the launcher", || {
        Ok((entered.load(std::sync::atomic::Ordering::SeqCst)).then_some(()))
    });

    // Declare the one-shot handoff while the sweep's probe is blocked.
    {
        let mut registry = tunel_cp::registry::Registry::load_or_create(&registry_path).unwrap();
        registry
            .apply("proj-aaaa", &tunel_cp::lifecycle::Event::HandoffDeclared)
            .unwrap();
    }
    hold.store(false, std::sync::atomic::Ordering::SeqCst);
    pass.join().unwrap();

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::HandingOff,
        "a reading of the launcher taken before the handoff was declared was \
         written over the declaration"
    );
}

/// The daemon stamps a clean exit with a fresh `state_since`. An old running timestamp would let the next
/// sweep apply `Alive` while the unit finishes stopping, briefly restore `Running`, lose the
/// exit explanation and refuse resume or removal.
#[test]
fn a_clean_exit_is_not_lifted_back_by_the_next_pass() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let registry_path = cfg.registry_path.clone();
    // Report `Alive` to model the transient unit still finishing after an exit.
    let cp = Arc::new(Cp::new(cfg, Arc::new(SaysLiveness(Liveness::Alive))).unwrap());

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let sock = shim_connection(&adapter, &id);
    receives_a_message(&cp, &sock, &id).expect("the connection never became the resident's");
    let mut w = sock.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the resident to come up as running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });
    // Age before exit so the exit handler must refresh the timestamp.
    age_record(&registry_path, &id);

    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": id, "code": 0 })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the clean exit to be recorded", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Stopped)).then_some(()))
    });

    tunel_cp::testing::reconcile_once(&cp);

    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Stopped),
        "a session that ended cleanly was put back on the map as running by the \
         pass that ran straight after it"
    );
    drop(w);
    drop(sock);
}

/// Reconcile inherited running records after the settle window rather than delaying them for a
/// full startup window.
#[test]
fn a_running_record_is_reconciled_without_waiting_out_a_launchs_window() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Gone);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Running,
        Some("sess-inherited"),
    );
    // Choose an age past settling but within the startup window.
    age_record_by(&cp.registry_path, "proj-aaaa", 20_000);

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

/// A one-shot start records `Starting` before launching. Keep the full startup window because
/// a probe can report `Gone` before the unit is created.
#[test]
fn a_starting_record_keeps_the_whole_launch_window() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Gone);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Starting,
        Some("sess-coming"),
    );
    age_record_by(&cp.registry_path, "proj-aaaa", 20_000);

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Starting,
        "a launch still inside its window was answered for on a probe of a unit \
         that may not exist yet"
    );
}

/// Delay and count liveness probes to model a slow user manager while measuring heartbeat
/// timing.
struct SlowLiveness {
    probes: Arc<std::sync::atomic::AtomicUsize>,
    delay: std::time::Duration,
}

impl ResidentLauncher for SlowLiveness {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        window(self.delay, "a slow unit answers");
        self.probes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Liveness::Gone
    }
}

/// Run reconciliation separately from heartbeats. Several slow unit probes would otherwise
/// pause heartbeats and produce a false kill-switch warning just when the user needs Stop.
/// Measure heartbeat gaps while probes are actually in flight.
#[test]
fn the_heartbeat_keeps_its_cadence_while_reconciliation_probes() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let registry_path = cfg.registry_path.clone();
    let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // Ten 400 ms probes exceed both the configured 50 ms heartbeat interval and the asserted
    // 1,500 ms maximum gap.
    let rows = 10;
    let delay = std::time::Duration::from_millis(400);
    let cp = Cp::new(
        cfg,
        Arc::new(SlowLiveness {
            probes: probes.clone(),
            delay,
        }),
    )
    .unwrap();
    for n in 0..rows {
        let id = format!("proj-{n:04}");
        register_at(&registry_path, &id, ResidentState::Running, None);
        age_record(&registry_path, &id);
    }

    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());
    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream);

    let mut beats: Vec<std::time::Instant> = Vec::new();
    let mut line = String::new();
    // Measure only while reconciliation has started and remains incomplete.
    while probes.load(std::sync::atomic::Ordering::SeqCst) < rows - 2 {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        if let Ok(CpToTun::Deliver { frame, .. }) = serde_json::from_str::<CpToTun>(&line) {
            if frame.kind == "heartbeat" {
                beats.push(std::time::Instant::now());
            }
        }
    }

    let probed = probes.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        probed >= rows - 2,
        "the pass never got going, so nothing below was measured against it: \
         {probed} probes"
    );
    // Require a pair of heartbeats to measure a gap. A shared-thread implementation can still
    // emit two, so the gap duration is the decisive assertion.
    assert!(
        beats.len() >= 2,
        "no pair of heartbeats to measure a gap between: {}",
        beats.len()
    );
    let worst = beats
        .windows(2)
        .map(|w| w[1].duration_since(w[0]))
        .max()
        .expect("at least two heartbeats");
    assert!(
        worst < std::time::Duration::from_millis(1_500),
        "the heartbeat waited {worst:?} for reconciliation; the pass it ran \
         beside costs {:?}, so the two are sharing a thread",
        delay * rows as u32
    );
}

/// Change the liveness answer between refusal and reconciliation to expose stale timestamp
/// handling.
struct SaysLivenessThen {
    first: Liveness,
    then: Liveness,
    probes: std::sync::atomic::AtomicUsize,
}

impl ResidentLauncher for SaysLivenessThen {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        if self
            .probes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            == 0
        {
            self.first.clone()
        } else {
            self.then.clone()
        }
    }
}

/// The daemon refreshes `state_since` when recording a refused connection as stopped. Otherwise the next
/// sweep can immediately apply a different liveness result, restore `Running` and erase the
/// refusal explanation.
#[test]
fn a_refusal_is_not_undone_by_the_next_pass() {
    let tmp = tempfile::tempdir().unwrap();
    let tunnel = FakeTunnel::bind();
    let cfg = config(&tunnel, tmp.path());
    let registry_path = cfg.registry_path.clone();
    let cp = SweptCp {
        cp: Arc::new(
            Cp::open(
                cfg,
                Arc::new(SaysLivenessThen {
                    first: Liveness::Gone,
                    then: Liveness::Alive,
                    probes: std::sync::atomic::AtomicUsize::new(0),
                }),
            )
            .unwrap(),
        ),
        registry_path,
        _tunnel: tunnel,
    };
    register(&cp, "proj-aaaa", ResidentState::Starting, None);
    age_state(&cp, "proj-aaaa");

    tunel_cp::testing::note_refused_connection(&cp.cp, "proj-aaaa");
    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped,
        "the refusal never recorded anything, so nothing below is being tested"
    );

    tunel_cp::testing::reconcile_once(&cp.cp);

    let rec = cp.cp.record("proj-aaaa").unwrap();
    assert_eq!(
        rec.state,
        ResidentState::Stopped,
        "a refused connection's record was put back to running by the pass that \
         ran straight after it"
    );
    assert!(
        rec.reason.as_deref() == Some("Ended before it could be verified"),
        "the row stopped saying what happened to it"
    );
}

/// Reconciliation must wait for the registry lock, unlike the heartbeat, whose timeliness
/// protects the kill-switch indicator. Abandoning a sweep because a one-shot kill holds the
/// lock delays recovery for an entire reconciliation interval, including at startup.
#[test]
fn a_pass_that_finds_the_registry_held_waits_for_it() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Gone);
    register(&cp, "proj-aaaa", ResidentState::Running, Some("sess-held"));
    age_state(&cp, "proj-aaaa");

    // Hold the same cross-process registry lock as a one-shot transaction.
    let held = tunel_cp::registry::Registry::load_or_create(&cp.registry_path).unwrap();

    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let passing = cp.cp.clone();
    let entered = started.clone();
    let pass = std::thread::spawn(move || {
        entered.store(true, std::sync::atomic::Ordering::SeqCst);
        passing.reconcile();
    });
    wait("the pass to start", || {
        Ok((started.load(std::sync::atomic::Ordering::SeqCst)).then_some(()))
    });
    // Allow a nonblocking sweep to return before releasing the registry lock.
    window(
        std::time::Duration::from_millis(300),
        "an impatient pass gives up",
    );
    drop(held);
    pass.join().unwrap();

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped,
        "the pass found the registry held and abandoned the whole interval's \
         work rather than waiting for it"
    );
}

fn a_blocking_question(request_id: &str) -> tunel_cp::approval::ApprovalRequest {
    tunel_cp::approval::ApprovalRequest {
        request_id: request_id.into(),
        tool_use_id: Some("t1".into()),
        tool_name: "Bash".into(),
        display_name: "Bash".into(),
        description: Some("Say hi".into()),
        reason: Some("rule".into()),
        card: tunel_cp::approval::ApprovalCard::Permission {
            input: serde_json::json!({ "command": "echo hi" }),
        },
        suggestions: vec![],
        input: serde_json::json!({ "command": "echo hi" }),
    }
}

/// Remove pending approvals when handoff kills their harness. The one-shot process has an
/// empty pending map, while the daemon's close handler suppresses handoff states. Failing to
/// clear its map would later record `expired` for a killed request that no model received.
#[test]
fn an_intentional_kill_takes_the_questions_its_resident_was_blocked_on_with_it() {
    for (declaration, state) in [
        (
            tunel_cp::lifecycle::Event::HandoffDeclared,
            ResidentState::HandingOff,
        ),
        (
            tunel_cp::lifecycle::Event::KillConfirmed,
            ResidentState::HandedOff,
        ),
    ] {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let (cp, id, registry_path, sock, link) = a_bound_shim(dir.path(), &tunnel);

        tunel_cp::testing::on_approval_requested(&cp, id.clone(), a_blocking_question("r1"))
            .expect("the resident asked something");
        assert_eq!(tunel_cp::testing::pending_on_disk(&registry_path).len(), 1);

        // Exercise both an in-flight handoff declaration and its confirmed `HandedOff` state.
        declared_but_never_killed(
            &registry_path,
            &id,
            &tunel_cp::lifecycle::Event::HandoffDeclared,
        );
        if declaration == tunel_cp::lifecycle::Event::KillConfirmed {
            let mut registry =
                tunel_cp::registry::Registry::load_or_create(&registry_path).unwrap();
            registry.apply(&id, &declaration).unwrap();
        }
        assert_eq!(cp.registry_state(&id), Some(state), "the setup is wrong");

        drop(sock);

        wait(
            "an intentional kill to release its resident's questions",
            || Ok((tunel_cp::testing::pending_on_disk(&registry_path).is_empty()).then_some(())),
        );

        // Advance approval expiry to ensure removal prevents any later expired outcome.
        tunel_cp::testing::age_pending_approvals(&cp, tunel_cp::daemon::APPROVAL_EXPIRY * 2);
        tunel_cp::testing::sweep_expired_approvals(&cp);
        assert!(
            link.records("approval_resolved").is_empty(),
            "a resident that was killed was recorded as one nobody answered"
        );
    }
}

/// When reconciliation confirms a unit gone, remove its pending approvals too. This includes
/// requests restored after restart whose residents never returned. Otherwise expiry records an
/// outcome that no harness could receive.
#[test]
fn a_record_the_sweep_confirms_dead_releases_what_it_was_waiting_on() {
    let (cp, _tmp) = harness_with_liveness_persisting(Liveness::Gone);
    register(&cp, "proj-aaaa", ResidentState::Running, Some("sess-swept"));
    age_state(&cp, "proj-aaaa");
    tunel_cp::testing::on_approval_requested(&cp.cp, "proj-aaaa".into(), a_blocking_question("r1"))
        .expect("the resident asked something");

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped,
        "the setup is wrong: the pass never confirmed this resident dead"
    );
    assert!(
        tunel_cp::testing::pending_on_disk(&cp.registry_path).is_empty(),
        "a resident the launcher confirmed gone kept the questions it was blocked on"
    );
}

/// The daemon retains approvals when liveness is unknown because the harness may still need the operator's
/// answer.
#[test]
fn a_record_the_sweep_cannot_read_keeps_what_it_was_waiting_on() {
    let (cp, _tmp) = harness_with_liveness_persisting(Liveness::Unknown("the bus was busy".into()));
    register(&cp, "proj-aaaa", ResidentState::Starting, None);
    age_record_by(&cp.registry_path, "proj-aaaa", 120_000);
    tunel_cp::testing::on_approval_requested(&cp.cp, "proj-aaaa".into(), a_blocking_question("r1"))
        .expect("the resident asked something");

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Unreachable,
        "the setup is wrong: this pass was supposed to reach `unreachable`"
    );
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&cp.registry_path).len(),
        1,
        "a resident that might still be running lost the question it was blocked on"
    );
}

/// An interrupt restarts the harness on the same session with new request ids. The CLI cannot
/// clear the daemon's map, and the old close can read `Starting` or be superseded by a
/// replacement connection. Clear the predecessor's approvals on generation change so the phone
/// cannot offer actions for dead requests or later record a false expiry.
#[test]
fn an_interrupt_relaunch_takes_the_dead_harnesss_questions_with_it() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let registry_path = cfg.registry_path.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());
    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let first = shim_connection(&adapter, &id);
    receives_a_message(&cp, &first, &id).expect("the connection never became the resident's");
    tunel_cp::testing::on_approval_requested(&cp, id.clone(), a_blocking_question("r1"))
        .expect("the resident asked something");
    // Age the request explicitly before declaring restart so generation ordering does not
    // depend on a millisecond of test runtime.
    tunel_cp::testing::age_pending_approvals(&cp, std::time::Duration::from_millis(50));

    // Apply the one-shot interrupt's pre-kill declaration.
    declared_but_never_killed(
        &registry_path,
        &id,
        &tunel_cp::lifecycle::Event::RestartDeclared,
    );
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Starting),
        "the setup is wrong: an interrupt declares a restart, which writes `starting`"
    );

    // Close then reconnect in CLI order. Correctness must not depend on which event the daemon
    // processes first.
    drop(first);
    let second = shim_connection(&adapter, &id);
    receives_a_message(&cp, &second, &id).expect("the replacement connection never took over");
    let mut w = second.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();

    wait(
        "the relaunched resident to release its predecessor's questions",
        || Ok((tunel_cp::testing::pending_on_disk(&registry_path).is_empty()).then_some(())),
    );

    // The killed harness received no answer. Advancing expiry must not create an
    // `approval_resolved` record for it.
    tunel_cp::testing::age_pending_approvals(&cp, tunel_cp::daemon::APPROVAL_EXPIRY * 2);
    tunel_cp::testing::sweep_expired_approvals(&cp);
    assert!(
        link.records("approval_resolved").is_empty(),
        "a harness that was killed was recorded as one nobody answered: {:?}",
        link.records("approval_resolved")
    );
}

/// Session registration and promotion share one registry transaction. Clear predecessor
/// requests through that deferred path as well as through trace messages.
#[test]
fn an_interrupt_relaunch_whose_first_message_starts_a_session_takes_the_old_questions() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let registry_path = cfg.registry_path.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());
    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let first = shim_connection(&adapter, &id);
    receives_a_message(&cp, &first, &id).expect("the first connection never became the resident's");
    tunel_cp::testing::on_approval_requested(&cp, id.clone(), a_blocking_question("r1"))
        .expect("the resident asked something");
    tunel_cp::testing::age_pending_approvals(&cp, std::time::Duration::from_millis(50));
    declared_but_never_killed(
        &registry_path,
        &id,
        &tunel_cp::lifecycle::Event::RestartDeclared,
    );

    drop(first);
    let replacement =
        starts_session_on_a_new_connection(&cp, &link, &adapter, &id, "replacement-1");
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&registry_path),
        [],
        "SessionStarted registered the replacement but left the killed harness's question live"
    );
    drop(replacement);
}

/// A redial can reconnect the same harness, including while the record is `Starting`. Retain
/// questions asked after that generation's state timestamp. Clearing every request on a fresh
/// connection would leave the same harness blocked without an answerable card.
#[test]
fn a_shim_that_redials_keeps_the_questions_its_own_harness_is_blocked_on() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cp, id, registry_path, first, link) = a_bound_shim(dir.path(), &tunnel);
    let adapter = dir.path().join("adapter.sock");

    tunel_cp::testing::on_approval_requested(&cp, id.clone(), a_blocking_question("r1"))
        .expect("the resident asked something");
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Starting),
        "the setup is wrong: this test is about a promotion that actually happens"
    );

    // Keep both sockets open to model redial without resident death while the new connection
    // promotes the record.
    let second = speaks_on_a_new_connection(&cp, &adapter, &id);
    wait("the redial to promote the record", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&registry_path),
        [(id.clone(), "r1".to_string())],
        "a shim redialling took its own harness's question with it"
    );

    // Repeat at `Running`, where promotion changes no state. Wait for its trace before
    // asserting no approvals changed, or an unread message could make the assertion pass.
    let third = speaks_on_a_new_connection(&cp, &adapter, &id);
    wait("the redial's message to be handled", || {
        Ok((assistant_records(&link) == 2).then_some(()))
    });
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&registry_path),
        [(id, "r1".to_string())],
        "a redial onto a running record took its own harness's question with it"
    );
    drop(first);
    drop(second);
    drop(third);
}

/// A redial through `SessionStarted` must retain the current harness's answerable questions.
#[test]
fn a_session_started_redial_keeps_the_current_harnesss_questions() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cp, id, registry_path, first, link) = a_bound_shim(dir.path(), &tunnel);
    let adapter = dir.path().join("adapter.sock");

    tunel_cp::testing::on_approval_requested(&cp, id.clone(), a_blocking_question("r1"))
        .expect("the resident asked something");
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Starting),
        "the setup is wrong: this test needs SessionStarted to perform the promotion"
    );

    let redial = starts_session_on_a_new_connection(&cp, &link, &adapter, &id, "same-session");
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&registry_path),
        [(id.clone(), "r1".to_string())],
        "SessionStarted on a redial took the current harness's question"
    );
    assert_eq!(
        cp.record(&id).and_then(|record| record.session_id),
        Some("same-session".to_string()),
        "the assertion ran before SessionStarted was handled"
    );
    drop(first);
    drop(redial);
}

/// Send session registration first, matching both supported harnesses.
fn starts_session_on_a_new_connection(
    cp: &Cp,
    link: &tunel_cp::testing::CollectedLink,
    adapter: &std::path::Path,
    model_id: &str,
    session_id: &str,
) -> std::os::unix::net::UnixStream {
    let sock = shim_connection(adapter, model_id);
    let records_before = assistant_records(link);
    let mut w = sock.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({
            "op": "session_started",
            "model_id": model_id,
            "session_id": session_id,
        })
    )
    .unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({
            "op": "trace",
            "model_id": model_id,
            "record": { "type": "assistant" },
        })
    )
    .unwrap();
    w.flush().unwrap();
    wait(
        "the message after the session registration to be handled",
        || Ok((assistant_records(link) == records_before + 1).then_some(())),
    );
    assert_eq!(
        cp.record(model_id).and_then(|record| record.session_id),
        Some(session_id.to_string()),
        "the following trace was handled before its preceding SessionStarted"
    );
    sock
}

/// Send trace on a replacement connection to trigger harness-message promotion.
fn speaks_on_a_new_connection(
    cp: &Cp,
    adapter: &std::path::Path,
    model_id: &str,
) -> std::os::unix::net::UnixStream {
    let sock = shim_connection(adapter, model_id);
    let mut w = sock.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": model_id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();
    receives_a_message(cp, &sock, model_id).expect("the new connection never took over");
    sock
}

/// The trace count provides evidence that the connection's message was processed.
fn assistant_records(link: &tunel_cp::testing::CollectedLink) -> usize {
    link.bodies("trace")
        .iter()
        .filter(|body| body["type"] == "assistant")
        .count()
}

/// The daemon retains questions across `Unreachable` because unknown liveness can leave the same harness
/// blocked. That transition stamps the state after its question was asked, so comparing
/// timestamps alone on reconnection would wrongly clear it. Resume question delivery without
/// erasing the card or leaving the harness blocked forever.
#[test]
fn a_resident_that_comes_back_from_unreachable_can_still_be_answered() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    // Use the fixture's `Liveness::Unknown` to model a manager that cannot confirm
    // termination.
    let (cp, id, registry_path, first, _link) = a_bound_shim(dir.path(), &tunnel);
    let adapter = dir.path().join("adapter.sock");
    let running = speaks_on_a_new_connection(&cp, &adapter, &id);
    wait("the resident to come up running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });
    drop(first);

    tunel_cp::testing::on_approval_requested(&cp, id.clone(), a_blocking_question("r1"))
        .expect("the resident asked something");

    drop(running);
    // Allow the lost-connection handler's liveness deadline before it records `Unreachable`.
    wait_past(
        tunel_cp::daemon::LOST_RESIDENT_DEADLINE,
        "the lost connection to reach `unreachable`",
        || Ok((cp.registry_state(&id) == Some(ResidentState::Unreachable)).then_some(())),
    );
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&registry_path),
        [(id.clone(), "r1".to_string())],
        "a resident whose death was never confirmed lost its question when its \
         connection closed"
    );

    // Reconnect the same harness, which remains blocked on its question.
    let back = shim_connection(&adapter, &id);
    let mut reader = BufReader::new(back.try_clone().unwrap());
    let mut w = back.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the reconnection to take the record back", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });

    assert_eq!(
        tunel_cp::testing::pending_on_disk(&registry_path),
        [(id.clone(), "r1".to_string())],
        "the reconnection those questions were kept for is what destroyed them"
    );
    // Check resolution and delivery, since retaining the entry alone does not prove the
    // question remains answerable.
    assert_eq!(
        tunel_cp::testing::resolve_approval(
            &cp,
            &id,
            "r1",
            tunel_cp::approval::Decision::Declined,
            tunel_cp::daemon::Answered::ByDevice
        ),
        tunel_cp::daemon::Resolution::Resolved,
        "a question that survived the reconnection could not be answered over it"
    );
    let decided = within_a_few_lines(&mut reader, "approval_decided");
    assert_eq!(decided["request_id"], "r1");
    assert_eq!(decided["decision"]["decision"], "declined");
}

/// The helper skips other shim messages, including chat, until the requested operation arrives.
fn within_a_few_lines(
    reader: &mut BufReader<std::os::unix::net::UnixStream>,
    op: &str,
) -> serde_json::Value {
    wait(&format!("a {op} written to the resident"), || {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => Err("the connection closed".into()),
            Ok(_) => Ok(serde_json::from_str::<serde_json::Value>(&line)
                .ok()
                .filter(|msg| msg["op"] == op)),
            Err(e) => Err(format!("nothing more was written: {e}")),
        }
    })
}

/// Chat is unsigned but mutates the harness and trace. Refuse missing or non-string text
/// instead of defaulting it to an empty message the operator never wrote.
#[test]
fn a_chat_with_no_text_is_refused_and_never_delivered_as_an_empty_one() {
    for body in [
        serde_json::json!({ "nonce": "n1" }),
        serde_json::json!({ "text": 7, "nonce": "n1" }),
        serde_json::json!({ "text": null, "nonce": "n1" }),
    ] {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&tunnel, dir.path());
        let store_dir = cfg.store_dir.clone();
        let registry_path = cfg.registry_path.clone();
        let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
        let model_id = "alpha".to_string();
        let _shim = tunel_cp::testing::connect_shim(&cp, &model_id);
        // Register the session because refusals are attached through the registry rather than
        // to an unverified frame name.
        {
            let mut registry =
                tunel_cp::registry::Registry::load_or_create(&registry_path).unwrap();
            registry
                .insert(tunel_cp::registry::ResidentRecord {
                    model_id: model_id.clone(),
                    unit: tunel_cp::launcher::unit_for(&model_id),
                    dir: std::path::PathBuf::from("/nonexistent/alpha"),
                    mandate_path: std::path::PathBuf::from("/nonexistent/alpha/mandate.md"),
                    session_id: Some("sess-alpha".into()),
                    state: tunel_cp::lifecycle::ResidentState::Running,
                    last_trace_ts: 0,
                    disk_bytes: 0,
                    reason: None,
                    created_at: 0,
                    state_since: 0,
                    marks_owed: Vec::new(),
                    imported_through: None,
                    import_owed: None,
                    harness: proto::harness::Harness::ClaudeCode,
                    last_seen_turn_id: None,
                    harness_model: None,
                    provider: None,
                    name: String::new(),
                    parent_id: None,
                    origin: proto::payload::ResidentOrigin::Operator,
                    capabilities: proto::payload::ResidentCapabilities {
                        coordinator: false,
                        can_spawn: false,
                    },
                    execution: Default::default(),
                    legacy_declared_at: None,
                })
                .unwrap();
        }

        tunel_cp::testing::deliver(
            &cp,
            TunToCp::Inbound {
                device_id: "d1".into(),
                frame: tunel_cp::daemon::frame("control", Some(&model_id), "chat", body.clone()),
            },
        )
        .unwrap();
        assert!(
            tunel_cp::testing::wait_for_inbound_workers(&cp),
            "an inbound worker was still running after ten seconds"
        );

        let records = stored_records(&store_dir, &model_id);
        let user: Vec<_> = records.iter().filter(|r| r["type"] == "user").collect();
        assert!(
            user.is_empty(),
            "a chat body of {body} was written into the conversation as something the operator said: {user:?}"
        );
        let refused: Vec<_> = records
            .iter()
            .filter(|r| r["type"] == "tunel" && r["subtype"] == "refused")
            .collect();
        assert_eq!(
            refused.len(),
            1,
            "a chat body of {body} left no record of being refused: {records:?}"
        );
        assert_eq!(refused[0]["command"], "chat");
    }
}

/// The daemon allows unknown chat fields for additive protocol changes. Unlike signed payloads, these
/// fields carry no signed authority that the server would silently ignore. Rejecting each
/// addition would require a protocol-version change and force the operator to reopen the app.
#[test]
fn a_chat_carrying_a_field_this_server_does_not_know_is_still_delivered() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let store_dir = cfg.store_dir.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let model_id = "alpha".to_string();
    let _shim = tunel_cp::testing::connect_shim(&cp, &model_id);

    tunel_cp::testing::deliver(
        &cp,
        TunToCp::Inbound {
            device_id: "d1".into(),
            frame: tunel_cp::daemon::frame(
                "control",
                Some(&model_id),
                "chat",
                serde_json::json!({ "text": "hello", "nonce": "n1", "mood": "brisk" }),
            ),
        },
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));

    let records = stored_records(&store_dir, &model_id);
    let user: Vec<_> = records.iter().filter(|r| r["type"] == "user").collect();
    assert_eq!(user.len(), 1, "an unknown field was treated as a fault");
}

/// The test exercises withdrawal through shim dispatch. Direct `withdraw_approval` tests cannot catch a
/// handler that merely logs the verb and leaves the card actionable until expiry, after the
/// harness abandoned its request.
#[test]
fn a_withdrawal_from_the_shim_reaches_the_pending_store() {
    let cp = tunel_cp::testing::CpBuilder::new_temp();
    cp.collect_link();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), withdrawal_request_fixture())
        .expect("the request was put to the operator");
    assert_eq!(
        cp.pending_approval_counts().get("tunel-abcd").copied(),
        Some(1),
        "the arrangement failed: nothing was pending to withdraw"
    );

    cp.deliver_shim_message(tunel_cp::adapter::ShimToCp::ApprovalWithdrawn {
        model_id: "tunel-abcd".into(),
        request_id: "r1".into(),
    })
    .expect("the withdrawal was handled");

    assert_eq!(
        cp.pending_approval_counts().get("tunel-abcd").copied(),
        None,
        "the withdrawal was decoded and dropped: the card keeps its buttons"
    );
    // The phone draws cards from trace records, so clearing the pending set must also publish
    // a withdrawn outcome.
    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1, "{resolved:?}");
    assert_eq!(resolved[0]["request_id"], "r1");
    assert_eq!(resolved[0]["outcome"], "withdrawn");
}

fn withdrawal_request_fixture() -> tunel_cp::approval::ApprovalRequest {
    tunel_cp::approval::ApprovalRequest {
        request_id: "r1".into(),
        tool_use_id: Some("t1".into()),
        tool_name: "Bash".into(),
        display_name: "Bash".into(),
        description: Some("Say hi".into()),
        reason: Some("rule".into()),
        card: tunel_cp::approval::ApprovalCard::Permission {
            input: serde_json::json!({ "command": "echo hi" }),
        },
        suggestions: Vec::new(),
        input: serde_json::json!({ "command": "echo hi" }),
    }
}

/// Echo the per-request `ask` id so `tunneld` routes history to the exact connection that
/// asked. A wrong id or zero falls back to device routing and can leave the requesting screen
/// waiting.
#[test]
fn a_tail_and_a_range_answer_echo_the_ask_they_were_given() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    for n in 1..=3u64 {
        tunel_cp::testing::record_trace(&cp, "m1", serde_json::json!({ "n": n })).unwrap();
    }
    let runner = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&runner));

    let (stream, _) = tunnel.listener.accept().unwrap();
    // Bound reads because `run_link` has no heartbeat and can remain open without further
    // data.
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    let asks = [
        TunToCp::TailRequest {
            device_id: "d1".into(),
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: 2,
            ask: 41,
        },
        TunToCp::RangeRequest {
            device_id: "d1".into(),
            channel: "trace/m1".into(),
            from_seq: 1,
            to_seq: 2,
            from_part: 0,
            ask: 42,
        },
    ];
    for req in &asks {
        writeln!(writer, "{}", serde_json::to_string(req).unwrap()).unwrap();
    }
    writer.flush().unwrap();

    let (mut tail_ask, mut history_ask) = (None, None);
    let mut line = String::new();
    while tail_ask.is_none() || history_ask.is_none() {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => panic!("the link closed before both answers arrived"),
            Ok(_) => {}
            Err(e) => {
                panic!("no answer to both asks (tail {tail_ask:?}, history {history_ask:?}): {e}")
            }
        }
        match serde_json::from_str::<CpToTun>(&line) {
            Ok(CpToTun::Tail { ask, .. }) => tail_ask = Some(ask),
            Ok(CpToTun::History { ask, .. }) => history_ask = Some(ask),
            _ => {}
        }
    }
    assert_eq!(tail_ask, Some(41), "the tail answer did not echo its ask");
    assert_eq!(
        history_ask,
        Some(42),
        "the range answer did not echo its ask"
    );
}

/// Reap the crash subprocess even if an assertion before its deliberate kill fails.
struct Reap(std::process::Child);
impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
