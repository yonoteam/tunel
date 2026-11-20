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

/// Registers a resident without starting anything, so a test can drive the
/// shim socket itself and decide exactly what a resident says.
struct NoLaunch;

impl ResidentLauncher for NoLaunch {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    /// This double launches nothing, so it has no process to recognise: it
    /// accepts whoever connects, which is what lets the test below drive the
    /// shim socket by hand and exercise the *binding* rules on a connection
    /// that has already been accepted. The identity rule itself is covered by
    /// `a_connection_that_is_not_the_residents_own_cannot_speak_for_it`,
    /// which launches through a real `ChildLauncher`.
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    /// Nothing was launched, so nothing can be said about what became of it.
    /// The tests here drive the shim socket by hand; none of them restart a
    /// control plane, which is the only thing that asks.
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

/// Starts nothing and remembers what it was asked to start, for a test about
/// the spec a launch would carry rather than about launching.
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
    /// Nothing was launched, so there is no process to recognise. No test using
    /// this double drives the adapter socket.
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    /// Nothing was launched, so nothing can be said about what became of it.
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

/// Stands in for tunneld: accepts one connection on the socket the control
/// plane dials, exactly as `crates/tunneld/src/cplink.rs` does in production.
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

    /// Starts collecting what `cp` writes here, the same way
    /// `tunel_cp::testing::TestCp::collect_link` does for a control plane
    /// built through `CpBuilder`. The tests here build `cp` through `Cp::new`
    /// instead, for the real adapter socket a shim connection needs, which
    /// `CpBuilder::open` does not bind — so this reuses the same collector
    /// over this struct's own already-bound listener rather than going
    /// through `TestCp`.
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
        // The shipped ceilings. A test that means to drive one names it for
        // itself; nothing here is about what a resident may take.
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
        // Any version is admitted; a binary whose first line does not name
        // Codex is not.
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

    // Store before deliver: the exact frame the tunnel was handed is already
    // in the resident's own channel file, so the phone's scrollback survives
    // a restart. The store maps `trace/<id>` to a percent-encoded name, so
    // the file is found by the channel its frames declare rather than by
    // guessing that mapping here.
    let mut found = false;
    for entry in store_dir.read_dir().unwrap() {
        let path = entry.unwrap().path();
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap();
        // The daemon is still appending as this runs, so a torn final line is
        // possible and is not what is being asserted.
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

    // History is served from the store, not from memory.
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
    // Two daemons on one config would write the same registry and the same
    // channel files with independent sequence caches, so the second is
    // refused rather than allowed to unlink the first's socket.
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
    // The first daemon's socket is still the one on disk, so its residents
    // are still talking to it.
    std::os::unix::net::UnixStream::connect(&adapter).expect("the live socket survived");
}

/// Answers `liveness` from a script the test sets, so a record can be put in
/// front of a starting control plane with each of the three verdicts.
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

/// `Cp::new` for a control plane taking over from one that has just gone,
/// retried briefly.
///
/// The singleton guard is an `flock`, and this test binary runs many threads
/// that fork. A child that has forked but not yet exec'd still holds a
/// duplicate of every descriptor, and `FD_CLOEXEC` only fires at the exec — so
/// for as long as that gap lasts, a lock the previous `Cp` has already closed
/// is still held by somebody. Measured here at 200 refusals in 200 attempts
/// with a fork deliberately in flight. Production never sees it: a daemon
/// holds its guard for its whole life, so nothing re-takes one while that
/// daemon is still forking. Retrying is the test's business, not the
/// singleton's — a control plane that finds the socket owned should still say
/// so at once rather than pause and hope.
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

/// Registers a resident, then abandons the control plane that started it —
/// which is what a restart looks like from the registry's side.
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
    // A control plane's own restart ends every resident it started, because a
    // shim is its unit's main process. Records that outlive it therefore
    // describe processes nothing in the new process ever saw, and left alone
    // they put a model on the activity map as running with nothing behind it.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cfg, id) = abandoned_record(dir.path(), &tunnel, Liveness::Gone);
    // As old as an inherited record really is. Reconciliation leaves a record
    // still inside its startup deadline alone, because a launch that is coming
    // up is not yet a claim about a process that has been seen.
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
    // The counterpart, and the one that matters more: a launcher that could
    // not determine the state has said nothing about whether the resident is
    // running. Writing `stopped` on that would be the same lie in the other
    // direction — the phone told a working model had stopped, and its stop
    // button pointed at a record the control plane had already given up on,
    // with resume free to open a second writer on a transcript something may
    // still be appending to and `forget` free to delete it.
    //
    // The record inherited here never had a harness speak for it, so nothing
    // has ever established that its launch arrived. `unreachable` says exactly
    // that, and the phone offers a stop from it; what it must never be is
    // `stopped`.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let unknown = Liveness::Unknown("the bus was busy".into());
    let (cfg, id) = abandoned_record(dir.path(), &tunnel, unknown.clone());
    // Aged, so the record is one reconciliation examines rather than one it
    // steps over for being too fresh to have concluded anything about.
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

/// Reports every unit gone, and answers the journal question a sweep asks
/// about a unit it has just found gone.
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

/// Puts a record in `Running` — the state a resident that has spoken sits in,
/// and the one a sweep finds when the control plane was not watching it die.
fn make_running(registry_path: &std::path::Path, model_id: &str) {
    let mut registry = tunel_cp::registry::Registry::load_or_create(registry_path).unwrap();
    registry
        .apply(model_id, &tunel_cp::lifecycle::Event::HarnessSpoke)
        .unwrap()
        .expect("a harness speaking moves a starting record");
}

/// The obligations a record is holding, read through its own short-lived
/// `Registry`: one holds the file lock for its whole lifetime.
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

/// A resident the machine stopped at its memory ceiling says so, in the one
/// sentence the operator gets for it.
///
/// The account has to come from the control plane: the shim is *inside* the
/// ceiling and is killed with the rest of the unit, so nothing the resident
/// writes can be the record of its own death.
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
    // And the trace says it too, in the same words: the activity map is a
    // moment and the trace is the account, so an explanation that exists and
    // is left out of the account is the hole the obligation queue was built to
    // close.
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

/// The other half, and the one that keeps the sentence honest: a resident that
/// is simply gone is not reported as having been stopped at a limit. Without
/// this, matching the wrong journal line — or matching nothing at all — would
/// pass the test above and caption every dead resident with a ceiling.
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
    // A second, distinct directory: this test is about shim identity, not
    // about two residents sharing one project, and a live resident already
    // owns `proj` by the time `liar` would start.
    let proj2 = dir.path().join("proj2");
    std::fs::create_dir_all(&proj2).unwrap();
    let mandate2 = proj2.join("mandate.md");
    std::fs::write(&mandate2, "x").unwrap();
    let liar = cp.start_resident(&proj2, &mandate2, Some("x")).unwrap();
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = tunnel.listener.accept().unwrap();
    let mut reader = BufReader::new(stream);

    // The connection binds to `liar` on its first message, and its attempt to
    // speak for `victim` afterwards is refused.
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
    // The state on the activity map is the display the user reads to decide
    // whether a stop worked; nothing but the model itself may move it.
    assert_eq!(
        victim_state, "starting",
        "the forged exit reached the activity map"
    );
}

/// The adapter socket is reachable by every resident: they run as the same
/// account the socket is owned by, and a resident with a shell can open it.
/// So the connection itself proves nothing — only what the kernel says about
/// the process on the other end does. A connection that is not the resident's
/// own must not be able to say anything in its name.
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
    // Nothing drives a heartbeat here (`run_link` serves the link and
    // nothing else), so reads are bounded rather than left to block on a
    // stream that has simply gone quiet.
    stream
        .set_read_timeout(Some(std::time::Duration::from_millis(500)))
        .unwrap();
    let mut reader = BufReader::new(stream);

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let victim = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    // The victim's own shim has connected and reported its session by the
    // time the registry says `running`.
    wait_past(PROCESS_START, "the victim's own shim to register", || {
        Ok((cp.registry_state(&victim) == Some(ResidentState::Running)).then_some(()))
    });

    // Anything on this host running as the operator can do exactly this.
    let mut liar = std::os::unix::net::UnixStream::connect(&adapter).unwrap();
    writeln!(
        liar,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": victim, "code": 0 })
    )
    .unwrap();
    liar.flush().unwrap();
    // A refused connection is closed, so this returns as soon as the daemon
    // has looked at the message; where it is *not* refused, the timeout is
    // what bounds the wait. Either way the daemon has had its chance by the
    // time the observations below are taken.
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
            Ok(CpToTun::Notify { kind, .. }) => exit_push |= kind == "resident_exited",
            _ => {}
        }
    }
    let state = cp.registry_state(&victim);
    let still_reachable = tunel_cp::testing::send_to_resident(&cp, &victim, "still there");
    let stopped = cp.stop_resident(&victim, StopMode::Stop);

    assert!(!exit_frame, "a forged exit reached the phone");
    assert!(!exit_push, "a forged exit woke the phone with a push");
    // The state on the activity map is what the user reads to decide whether
    // a model is still working; only the model itself may move it.
    assert_eq!(
        state,
        Some(tunel_cp::registry::ResidentState::Running),
        "the forged exit reached the activity map"
    );
    // And the victim's own shim socket is still registered: an exit
    // unregisters it, so a forged one would leave the model unreachable and
    // every later chat message silently undeliverable.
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

/// Connects to the adapter socket and speaks for `model_id`, the way a shim
/// does.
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

/// Ok once a message sent to `model_id` lands on this connection, which is
/// how a test can tell the daemon has finished binding it.
fn receives_a_message(
    cp: &Cp,
    sock: &std::os::unix::net::UnixStream,
    model_id: &str,
) -> Result<(), String> {
    // A send is written before it returns, so a message bound for this
    // connection is already readable; one that is not went to another.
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

/// Waits for `sock` to stop being the connection `model_id` is bound to, which
/// is what any path that believes a resident has ended does first.
///
/// Drains what it sends. A socket nobody is reading fills, and a write into a
/// full one fails for a reason that has nothing to do with the binding — which
/// would answer this question `true` whatever the daemon did.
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
    // A resident that has been interrupted is killed and relaunched under the
    // same model id, so the exit of the connection that died can arrive after
    // its replacement has already registered. Acting on it would retract the
    // *live* resident's socket, and everything the user then sent to that
    // model would be written into a dead connection: lost, while looking
    // delivered.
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

    // The replacement, as a relaunched resident's shim would.
    let second = shim_connection(&adapter, &id);
    receives_a_message(&cp, &second, &id).expect("the replacement connection never took over");

    // Now the old connection reports the exit that killed it.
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
    // Nothing observable follows a notice the daemon declines.
    window(
        std::time::Duration::from_millis(200),
        "the stale exit is read and declined",
    );

    receives_a_message(&cp, &second, &id)
        .expect("a stale exit retracted the live resident's connection");
}

#[test]
fn an_exit_notice_from_a_replaced_connection_does_not_stop_the_live_resident() {
    // The other half of the defect above. The old connection's `Exited`
    // leaves the *new* resident's socket alone, but until this fix it still
    // wrote `Stopped` over the registry unconditionally — so a resident that
    // is running was marked dead on a stale notice, with nothing afterwards
    // to correct it: the row goes cold while the process keeps working.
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

    // Promote the replacement to `running`, the way an established resident's
    // own trace does, so this exercises a resident that is genuinely live —
    // not merely one still sitting at `starting`.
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

    // Now the old connection reports the exit that killed it, arriving late.
    let mut w = first.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": id, "code": 0 })
    )
    .unwrap();
    // A marker right behind it on the same connection. That connection's
    // thread reads its messages one at a time, so the marker landing is proof
    // the reader got past the exit notice rather than still sitting on it. A
    // trace is what serves: it is the one message that records something
    // without touching the state this test is about.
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

    // The same notice, byte for byte, on the connection that *is* this
    // resident's. Everything above turns on a message being ignored, and a
    // stale one leaves nothing of its own behind to show it was even
    // understood — a mistyped op or a renamed field is skipped by the reader
    // as unparseable, and every assertion above then passes on a message the
    // daemon never acted on. This is what says the shape is one it acts on:
    // sent on the live connection it has to be believed.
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
    // One end, one announcement. A stop performed by a one-shot `tunel-cp`
    // writes `stopped` through the registry file — the only ordering the
    // daemon shares with that process — and the harness's own exit notice can
    // still arrive afterwards on a connection that is current. The record is
    // already where the exit would put it and the operator has already been
    // told, so restamping it and pushing a second banner for one finish is
    // wrong twice: the fresh stamp also restarts the window reconciliation
    // measures.
    //
    // What makes the two agree is that the announcement rides what the
    // lifecycle machine wrote, rather than a guard the handler keeps of its
    // own. Before that, the handler's guard listed the states an exit may not
    // move and `stopped` was not among them, so this published.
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
    // Established, the way a working resident is: an exit against a record
    // still at `starting` is a different cell of the table entirely.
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

    // The stop, from the other process: its kill confirmed, written where the
    // daemon will read it.
    {
        let mut registry = tunel_cp::registry::Registry::load_or_create(&registry_path).unwrap();
        registry
            .apply(&id, &tunel_cp::lifecycle::Event::KillConfirmed)
            .unwrap();
    }
    assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));
    let stamped = cp.record(&id).unwrap().state_since;

    // And now the harness reports the exit that kill caused.
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": id, "code": 0 })
    )
    .unwrap();
    // A marker right behind it on the same connection. That connection's
    // thread reads its messages one at a time, so the marker landing is proof
    // the reader got past the exit notice rather than still sitting on it —
    // without which every assertion below would pass against a notice that had
    // simply not arrived yet.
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
    // The stop's own `stopped` mark carries the one push this end gets; the
    // exit notice that follows it must not add a second. A drain first, so the
    // stop's mark has certainly been written and this counts its push too.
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

/// Signals each time the daemon finishes deciding about a closed connection —
/// after its wait for the unit, and before the drain that follows.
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
    // A stop freezes the unit's cgroup and SIGKILLs everything in it, so the
    // resident is gone before it can report anything and the socket simply
    // closes — no `Exited` is ever sent, on the one path every stop takes.
    // Everything the clean-exit path does has to come from the close as well,
    // or a stop is silent twice over: no notification for a device that asked
    // about the session, and a record still claiming `running` for a process
    // that is gone — which the phone offers to chat with and `forget`
    // correctly refuses to remove, so no control in the app can reach it.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    // `SaysLiveness(Gone)`, not `NoLaunch`: the record is only corrected on
    // the launcher's word that the unit is really gone, since `stopped` is
    // what makes a session's trace deletable and its transcript resumable.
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
    // One record, so the resident is `running` the way a working one is,
    // rather than still `starting`: the state this has to correct is the one
    // an established resident leaves behind.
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

    // The kill: the connection just ends, with nothing said on it.
    drop(w);
    drop(sock);

    wait("a killed resident to be recorded stopped", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Stopped)).then_some(()))
    });
    // The push rides the `stopped` mark, written by the drain that follows the
    // close handler; driving the pass here means it has been written, by one
    // drain or the other, before anything is counted.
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

    // A later pass confirms the same end again; it must not push again.
    tunel_cp::testing::reconcile_once(&cp);
    tunel_cp::testing::drain_marks_once(&cp);
    assert_eq!(
        link.notifications(),
        vec![("resident_exited".to_string(), Some(id.clone()))],
        "a later pass pushed an end already pushed at the close"
    );
}

/// Moves a record through `events` the way another process would: through the
/// registry file both share.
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

/// Pushes are queued by the drain that raises them and `notifications` waits
/// for everything queued to cross the link, so a count read after a drain has
/// returned is complete.
fn exit_pushes(link: &tunel_cp::testing::CollectedLink) -> usize {
    link.notifications()
        .iter()
        .filter(|(kind, _)| kind == "resident_exited")
        .count()
}

#[test]
fn a_reconfiguring_parent_confirmed_gone_pushes_once() {
    // A write-grant reconfiguration that ends with no generation of the
    // resident left running is the parent ending, confirmed by the grant
    // store's own evidence. It pushes once, like every other confirmed end.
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
    // The push for an end goes out only once the mark that records it is both
    // written and struck off. If the strike-off fails the mark is written again
    // on the next pass, and pushing before it would push that end twice — the
    // repeated banner is the failure the operator complained of, so a strike-off
    // that fails pushes nothing and the pass that completes pushes once.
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

    // The registry's directory refuses the rename every save makes, so the
    // strike-off fails after the marker has been written.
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

/// A launcher whose answer the test changes, for a unit that outlives its
/// shim's connection and only later goes.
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
    // A connection closing under a unit the launcher can still see — or cannot
    // read at all — is not the parent ending, so it pushes nothing. When the
    // unit then goes and a later pass confirms it, that is the parent ending,
    // and the operator is told then: once, and never again for the same end.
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
        // Past the settle window, so the sweep looks at this record at all.
        age_record(&registry_path, &id);
        tunel_cp::testing::reconcile_once(&cp);
        tunel_cp::testing::drain_marks_once(&cp);
        assert!(
            link.notifications().is_empty(),
            "{at_close:?}: pushed before the end was confirmed: {:?}",
            link.notifications()
        );

        // The unit goes; the next pass confirms it.
        *launcher.0.lock().unwrap() = Liveness::Gone;
        age_record(&registry_path, &id);
        tunel_cp::testing::reconcile_once(&cp);
        tunel_cp::testing::drain_marks_once(&cp);
        assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));

        // And again: a further pass confirms nothing new.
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
    // The shim is not the whole resident. It is the unit's main process, but
    // the harness it started is a separate process that can outlive it, so a
    // closed connection is first-hand evidence about the shim and no evidence
    // at all about the harness. The end is still published on the control
    // channel, but nothing is pushed to the phone: a shim redialling under a
    // live unit is not the session ending, and a push for every redial is a
    // banner the operator learns to ignore. `stopped` is withheld for the same
    // reason, because that state is what offers the session's trace to
    // `forget`, whose only other guard is the shim connection that just went
    // away, and what lets `resume` open a second writer onto a transcript
    // something may still be appending to.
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

    // Past the deadline the daemon waits for the unit, not merely past the
    // announcement: the state is written after that wait, so asserting a
    // moment after the close would pass just as well against code that gave
    // up waiting and wrote `stopped` at the end of it.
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
    // The third reading, and the one the record had no word for. A shim that
    // is gone while the launcher cannot say what became of the unit is neither
    // a resident that is still there nor one that is proven dead — and leaving
    // it `running` is a fail-open: every control on the phone that could reach
    // the row refuses a running record, so the session becomes unreachable
    // from the app while a harness may or may not still be writing to it.
    // `unreachable` says exactly what is known, and the phone offers a stop
    // from it. It must still not be `stopped`, which is what authorizes resume
    // onto a live transcript and an irreversible removal of it.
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
    // Established and running, the way a working resident is: the state this
    // has to correct is the one a live session leaves behind, not `starting`.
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

    // The reading is only settled once the daemon has stopped waiting for the
    // unit to become positively gone, which is the whole point of the wait:
    // asserting before it would pass against code that never waited at all.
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

/// Both declarations the kill path writes, each with the state it leaves. A
/// test that covered only one would miss the arm that suppresses on the other,
/// and the two are suppressed by different match arms throughout the daemon.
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

/// Writes a record the way a one-shot `tunel-cp` does just before it kills:
/// `handoff` declares its handover and `stop --interrupt` declares its
/// restart, so that the control plane watching the connection reads what the
/// death meant. That process can then die — Ctrl-C, a dropped ssh session, the
/// OOM killer — and never deliver the kill it declared.
///
/// Driven through the same events the kill path raises, because those are what
/// stamp the record, and reconciliation reads that stamp. Both declarations are
/// only defined over a record that is up, so the record is raised first — which
/// is also how it really stands when a declaration is written over it.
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

/// A control plane serving its adapter socket, with a resident registered and
/// one shim connection bound to it — the state a declaration is written over.
///
/// Returns the connection too: it has to stay open, because a connected shim is
/// the whole evidence this rule turns on.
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
    // Nothing else can take it back: the connection's own close path
    // suppresses on exactly these two states, and no kill is coming from the
    // process that declared one — so without this, the record would sit at the
    // wrong state for as long as the connection holds, offering the phone a
    // chat with a resident it mislabels. A connected shim settles it at once: a
    // live connection is a live resident, whatever the record says, and it
    // outranks any launcher probe.
    for (declaration, declared) in declarations() {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let (cp, id, registry_path, sock, _link) = a_bound_shim(dir.path(), &tunnel);

        declared_but_never_killed(&registry_path, &id, &declaration);
        // Nobody has touched the record since, which is what says the process
        // that wrote it is not coming back: a declaration refreshes this
        // timestamp as it is written, so one that is old is one that has been
        // sitting there.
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
    // The other side of the same rule, and the reason it needs a window at
    // all. A declaration is written and *then* the kill runs — a probe, a
    // freeze, a signal, a confirmation — and for those seconds the record
    // honestly says the session is going down while the shim is still
    // connected, because the resident is not dead yet. Correcting it there
    // would put `running` back under a handoff about to complete, and the
    // death moments later would reach the phone as "your session ended" for a
    // session that was deliberately handed to a terminal: the exact push this
    // state exists to suppress, on essentially every handoff a heartbeat
    // happens to land in.
    for (declaration, declared) in declarations() {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let (cp, id, registry_path, sock, _link) = a_bound_shim(dir.path(), &tunnel);

        // Deliberately not aged: this is a declaration a moment old, with the
        // kill it describes still in flight.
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

/// A launcher that reports every unit gone, and whose `stop` can be held open
/// for as long as a test wants.
///
/// Both halves are the point. `liveness` is what reconciliation asks before it
/// settles anything — a harness can outlive the shim that started it, and
/// `Stopped` is what offers a trace to `forget` and a session to `resume`. And a `stop` that never returns is how the declaring process
/// is made to die inside its own kill: the declaration is on disk, the outcome
/// never arrives.
struct GoneLauncher {
    /// While set, `stop` does not return. Cleared by the test at the end so no
    /// thread is left parked; bounded anyway, because a test that hangs the
    /// harness is a far worse way to find out than one that fails.
    hold_stop: Arc<std::sync::atomic::AtomicBool>,
}

/// A one-shot child-process launcher that announces entry into `stop` and
/// then stays there until the parent kills the process. This lets the daemon
/// regression model a real CLI crash: the child's lifecycle flock is released
/// by process exit, rather than pretending a live thread is a dead process.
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

/// Lets a test model a CLI that vanished inside `stop` without leaving its
/// helper thread parked when an assertion fails.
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

/// A control plane over `launcher` with one registered resident that carries a
/// session id, which is what `handoff` needs to have anything to hand over.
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
    // The subprocess re-enters this exact test with an environment marker.
    // Keeping the seam here ensures the test binary and lifecycle code are
    // identical across the parent/one-shot process boundary.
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

    // `handing-off` is written *before* the kill, so the process watching the
    // resident's connection reads what the death meant. The process doing the
    // writing is a one-shot CLI, and it can die inside the second or two its
    // kill takes — Ctrl-C, a dropped ssh session, the OOM killer — leaving a
    // declaration nothing will ever settle.
    //
    // Nothing else reaches that record: both the close path and the `Exited`
    // arm suppress on the handoff states by design, and `forget` and resume
    // each refuse a kill in flight outright — so absent reconciliation, the row
    // would sit on the activity map indefinitely, settled only by `tunel-cp
    // stop` at the server.
    // Keep store and socket scratch in the repository's designated directory.
    // A relative path also stays below Unix's sockaddr_un path limit.
    let scratch = std::path::Path::new("../../tmp/multi-resident-workspaces");
    std::fs::create_dir_all(scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tunnel = FakeTunnel::bind_in(dir.path());
    let launcher = Arc::new(GoneLauncher {
        hold_stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    let (cp, id, registry_path) = a_resident_with_a_session(dir.path(), &tunnel, launcher);

    // The declaring one-shot CLI dies inside its own kill: the declaration
    // lands, the outcome never does, and its OS lock is freed by process exit.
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

    // Nobody has touched the record since, which is what says nothing is
    // coming back for it. Aged after the declaration, because the declaration
    // is what sets this timestamp.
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

/// The row this control plane would publish for `model_id` right now, read
/// back off the link through the publish funnel itself.
///
/// Through `publish_models_if_changed` and never composed a second way: the
/// whole hazard of a field folded on the way to the wire is a helper that
/// builds the map its own way and passes while the real path leaves the field
/// off. `forget_published_models` first, so a map identical to the last one
/// still goes out — otherwise a second reading in one test sees nothing.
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
    // The kill freezes, signals, thaws and then polls until the unit is
    // positively gone, so the phone can be looking at the row for the whole of
    // it — and a row that goes on saying `Running` through a kill that has
    // already been accepted is the kill switch appearing not to have worked.
    // Derived on the way to the wire and never written down: the record on
    // disk must not claim a resident is on its way down, because nothing could
    // take that claim back if the process holding it died mid-kill.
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

/// A launcher whose unit is stuck part-way through dying, until a test says
/// it is not.
///
/// `deactivating` and `liveness` move together on purpose: a unit systemd is
/// still stopping is a unit whose processes are still there, which is exactly
/// `Alive`. Reporting one without the other would be a state no manager
/// produces, and a test written against it would prove nothing about the pass.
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
    // A stop that freezes and signals still waits on the manager, and a unit
    // that sits `deactivating` is one whose processes are still there — a
    // child the harness spawned that has not taken the signal. The operator
    // watching a row that will not move is owed the reason; without it, a kill
    // that is working and a kill switch that is broken look identical from the
    // phone, which is this system's most feared shape of failure.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let deactivating = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let launcher = Arc::new(SettlingLauncher {
        deactivating: deactivating.clone(),
    });
    let (cp, id, registry_path) = a_resident_with_a_session(dir.path(), &tunnel, launcher);
    let link = tunnel.collect(cp.clone());

    // Only the sweep looks, and it only answers for a record that has sat
    // untouched past the settle window — every ordinary stop is over long
    // before that, and a sentence on every one of them is a sentence nobody
    // reads.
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

    // The child took the signal in the end.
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
    // A handoff that *completed* leaves `handed-off` behind for good, and
    // legitimately: the operator has the session open in a terminal. `forget`
    // and the phone's resume each run the same process scan before acting on
    // such a record, and refuse it as `in-use` exactly when that scan finds
    // the terminal — but the scan is best-effort and cannot prove a negative,
    // so the record staying at `handed-off` rather than being reclaimed as
    // `stopped` is what a missed scan still has to fall back on. Settling it
    // after a minute would hand a live terminal's session to whoever taps
    // resume first, on the strength of state alone, and delete the account of
    // the work on the next tap after that.
    //
    // That reconciliation leaves it alone is a `lifecycle.rs` table cell,
    // pinned exhaustively there. What this test holds is the rest of the
    // heartbeat: everything set up below is what the pass looks for — no shim
    // connected, the unit reported gone, and a record long past the
    // deadline — and it still may not reach a completed handoff.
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
    // The window above is measured from `state_since`, which the declaration's
    // own write stamps. Measured from when the resident last spoke it would be
    // zero for exactly the case it exists to cover: a resident that has been
    // waiting on its user is already long past every deadline the moment a
    // handoff is declared over it. Driven through the real declaration rather
    // than a hand-written record, because that is the code the property lives
    // in.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let (cp, id, registry_path, sock, _link) = a_bound_shim(dir.path(), &tunnel);
    tunel_cp::testing::set_session(&cp, &id, "sess-idle").unwrap();
    // A resident that has been waiting on its user rather than working.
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
    // A stop or handoff declares its outcome in the registry before it
    // kills — `stop_resident_locked` writes `starting` (an interrupt with a
    // session) or `handing-off` (a handoff), then probes, freezes, signals
    // and confirms, which runs on the order of a hundred milliseconds. A
    // harness that happens to finish on its own inside that window — not
    // killed, just done — sends a perfectly genuine `Exited` on the
    // connection that is still current: the epoch check alone believes it.
    // Believing it in full would write `Stopped` over a session that is
    // mid-handoff or mid-interrupt, publish the frame, and push the phone a
    // notice that it ended — before the declaring process's own confirmed
    // outcome ever lands.
    for (declaration, declared) in declarations() {
        let tunnel = FakeTunnel::bind();
        let dir = tempfile::tempdir().unwrap();
        let (cp, id, registry_path, sock, link) = a_bound_shim(dir.path(), &tunnel);

        // Promoted to `running` first, the way an established resident's own
        // trace does. Without this, the connection's own promotion-on-connect
        // logic (which fires on the first non-`hello` message it sees) would
        // read the declared `starting` written below and lift it straight
        // back to `running` before the `Exited` arm ever ran, defeating the
        // setup rather than testing it.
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

        // The declaration a concurrent stop or handoff writes just before its
        // kill — the window this test lands inside.
        declared_but_never_killed(&registry_path, &id, &declaration);

        writeln!(
            w,
            "{}",
            serde_json::json!({ "op": "exited", "model_id": id, "code": 0 })
        )
        .unwrap();
        w.flush().unwrap();
        // That the notice was read and acted on, before anything is asserted
        // about what it did *not* do. The arm retracts this connection's
        // socket before it decides whether to suppress, so a model that can
        // no longer be reached through it is proof the message was parsed and
        // dispatched — without which a mistyped op or a renamed field would be
        // skipped by the reader as unparseable and every assertion below would
        // pass on a message the daemon never acted on. Asked through
        // `receives_a_message` rather than a bare write, because a write alone
        // also fails once nothing is draining the socket, which would answer
        // the same either way.
        stops_being_the_residents_connection(&cp, &sock, &id).expect(
            "the exit notice was never handled: this connection is still the \
             resident's, so nothing below is being asserted about it",
        );
        // And a moment for the rest of the arm — the state, the frame, the
        // notification — which is what would follow the retraction if the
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
    // The other half of the rule above. An interrupt relaunches under the same
    // model id, so the connection of the process that was killed can close
    // after its replacement has registered — and treating that as the
    // resident's end would record a live resident as stopped and push a
    // notification saying its session was over while it worked on.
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
    // A stale close is declined, and nothing observable follows that.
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

/// Ages a record so the startup deadline has passed for it, the way a
/// resident that never connected would look after a minute.
///
/// Reconciliation ages by `state_since`. `last_trace_ts` is pushed back with
/// it so the record cannot read as one that has spoken since its state was
/// written, which is a different situation with a different outcome.
///
/// Dated rather than zeroed: an unset `state_since` is how a registry written
/// before that field existed is recognised, and every load would then take the
/// record for one of those and re-derive the stamp from `last_trace_ts`.
fn age_record(registry_path: &std::path::Path, model_id: &str) {
    age_record_by(registry_path, model_id, 120_000);
}

/// `age_record` by a chosen amount, for the tests that sit a record between the
/// two windows reconciliation measures.
fn age_record_by(registry_path: &std::path::Path, model_id: &str, ms: u64) {
    let then = proto::frame::now_ms() - ms;
    let mut registry = tunel_cp::registry::Registry::load_or_create(registry_path).unwrap();
    registry.touch_state(model_id, then).unwrap();
    registry.touch_trace(model_id, then).unwrap();
}

#[test]
fn a_resident_that_never_connects_stops_saying_it_is_starting() {
    // `systemd-run` succeeds as soon as the unit is accepted, which says
    // nothing about whether the harness inside could be executed. A
    // `claude_bin` that does not resolve produces a perfectly successful
    // launch of a shim that dies at once — and nothing then contradicted the
    // record, so the model sat on the map as `starting` for the rest of the
    // daemon's life with no account of why.
    //
    // `SaysLiveness(Gone)` because `stopped` is written on the launcher's word
    // and nothing else: that state authorizes resume and an irreversible
    // removal, so silence from a resident that never connected is not enough
    // on its own. A unit that cannot be read is the separate case covered by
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

    // Still inside the deadline: nothing is concluded yet.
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

/// A launcher whose stop takes a while, so the number of stops the daemon runs
/// at once is observable from inside it.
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

/// Every inbound stop used to get a thread of its own, created on the spot. A
/// stop can block for the launcher's whole deadline, so a phone — or a device
/// that has been taken over — sending stops faster than they complete would
/// have the daemon spawning threads without limit until the process died,
/// taking the kill switch with it.
///
/// The concurrency is bounded, and a frame that cannot be admitted is answered
/// rather than dropped: the phone reads a missing `stop_ack` as the kill switch
/// being down, so "I did not carry this out" has to arrive as an ack.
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

    // This is explicitly a concurrency fixture: seed distinct pre-existing
    // rows so the new admission ceiling does not shrink unrelated worker
    // coverage.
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
            // Stamped as the app stamps every command it signs: an unstamped
            // one is refused as stale before it reaches a worker.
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

/// The `stop` and `launch` arms both answer a request they cannot admit, so
/// the phone can tell "busy" from "broken" rather than reading an unanswered
/// request as the connection being down. The `browse` arm did not: it
/// returned without publishing anything when every worker slot was taken,
/// and the client sets no timeout on a browse, so the browser screen would
/// sit blank forever. This fills every slot with slow stops on distinct
/// models — so none of them serialise behind the same model's stop gate —
/// then sends a browse and expects a `listing` naming the server as busy,
/// not silence.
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

    // Fill all worker slots with distinct, already-running residents.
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
    // Sent right behind them, on the same reader loop: by the time this line
    // is read, all `cap` stops above have already claimed their slot
    // synchronously (before their worker thread is even spawned), so this
    // browse is guaranteed to find none free.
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
    // And it says which browse it refuses. The busy answer is built on the
    // reader loop rather than on the worker that never got a slot, which is
    // exactly the path where the token is easiest to drop — and a refusal
    // nothing can correlate is shown against whatever folder the screen is
    // on, blaming a directory that read perfectly well.
    assert_eq!(listing["nonce"], "b-1", "{listing:?}");
}

/// A resume that arrives with every worker slot taken used to be acked
/// `failed`, which the app renders as "The resident is down." — but nothing
/// was attempted, and the resident's own state (running, stopped, handed off,
/// whatever it actually is) was never read. This fills every slot with slow
/// stops on distinct models, exactly as the browse test above does, then
/// sends a resume and expects `busy` rather than a claim about a state nobody
/// checked.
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

    // Fill all worker slots with distinct, already-running residents.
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
    // Sent right behind them, on the same reader loop: by the time this line
    // is read, all `cap` stops above have already claimed their slot
    // synchronously (before their worker thread is even spawned), so this
    // resume is guaranteed to find none free. The model id it names does not
    // even need to be registered — a `busy` refusal never reaches the
    // registry at all.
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

/// A chat that arrives with every worker slot taken used to return without
/// publishing anything. The device sets no timer on a chat — nothing on the
/// phone ever gives up on one — so the message sat on screen over a still
/// session for as long as the app was open, indistinguishable from a model
/// thinking, and its outstanding entry was never released. That is the whole
/// defect the ack exists to remove, arriving through the one door that had no
/// ack on it. Filled exactly as the two tests above fill it, then a chat, and
/// the answer must name the send it belongs to.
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
    // Sent right behind them on the same reader loop, so by the time it is
    // read every slot above has already been claimed synchronously.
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

/// The compact and model sheets draw an ack's detail as a sentence of its own,
/// not after "Not delivered — " as the chat row does, so a capacity refusal
/// there must start with a capital. They shared the chat clause once, and the
/// sheet read "busy. Try again.".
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

/// The outbox cap exists for a link that has stopped draining. It was enforced
/// by evicting the oldest message that could be recovered by a range request —
/// and when every queued message is one that cannot (a push wake-up, a stop
/// ack), there was nothing to evict and the queue grew without limit, exactly
/// under the conditions the cap exists for.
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
                kind: format!("push-{n}"),
            },
        );
    }

    assert_eq!(queue.len(), cap, "the cap is not a bound");
    // The oldest go first: a wake-up the phone has already timed out on is
    // worth less than the one that just arrived, and a daemon that grows until
    // it is killed takes the stop path down with it.
    let kinds: Vec<String> = queue
        .iter()
        .map(|m| match m {
            CpToTun::Notify { kind, .. } => kind.clone(),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(kinds.first().unwrap(), "push-10");
    assert_eq!(kinds.last().unwrap(), &format!("push-{}", cap + 9));
}

/// The cap still prefers to discard what a range request can recover: a
/// deliverable trace goes before an ack does.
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

/// A launch ack is held the same way, and losing it is worse than losing a stop
/// ack: the resident is up and holding write access to a directory while the app
/// times out and tells the user nothing started.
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

/// The reply to a range request goes to the phone inside one encrypted
/// message, and that transport refuses anything over 64KiB — it fails the
/// session, which drops the WebSocket. Capping the reply by frame count alone
/// let a few hundred real harness records past that limit, so tapping the gap
/// marker on a busy model reset the connection every time and the gap could
/// never be expanded. The reply is now a page, and the phone walks the rest.
#[test]
fn a_long_history_is_answered_in_pages_the_phone_can_walk() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    // 200 records of about 1KiB each: no more than a working model produces in
    // a few minutes, and far past what one encrypted message can carry.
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
        // What the tunnel will hand to the phone's session, envelope included.
        let encoded = serde_json::to_string(&proto::wire::ServerMsg::History {
            channel: "trace/m1".into(),
            frames: frames.clone(),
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

/// Drives one `TailRequest` over a live link and returns the `Tail` that answers
/// it, skipping the heartbeats and activity maps the daemon is emitting all the
/// while.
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
    // `run_link` serves the link and nothing else — no heartbeat thread —
    // so a link with nothing more to say goes silent rather than closing, and
    // an unbounded read here would hang instead of failing.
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

/// The whole point of asking the store: a phone opening a session gets the end
/// of the conversation and an exact account of what it is not being shown.
/// `tunneld`'s ring answers this "complete, and empty" for any channel quiet
/// since the last restart, which every deploy performs.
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
    // Read the records, not just their sequence numbers: a reply carrying the
    // right seqs and somebody else's bodies would satisfy the line above.
    assert_eq!(frames[0].body.as_ref().unwrap()["n"], 31);
    assert_eq!(frames[9].body.as_ref().unwrap()["n"], 40);
    assert_eq!(
        (missing_from, missing_to),
        (1, 30),
        "the span the phone is not being shown was reported as {missing_from}..={missing_to}"
    );
}

/// A gap announced for records that were never written is a marker the phone
/// can never clear: the range request it invites comes back empty every time,
/// because there is nothing on disk to answer it with.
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

    // And a channel nothing has ever written to: no records and, again, no
    // marker for records that do not exist.
    let (frames, missing_from, missing_to) =
        ask_for_a_tail(&mut reader, &mut writer, "trace/never", 0, 100);
    assert!(frames.is_empty());
    assert_eq!((missing_from, missing_to), (0, 0));
}

/// The store spends a page's byte budget from the oldest record of the tail
/// forward, so a tail of large records runs out partway and stops short of the
/// newest one — the very records a phone opens a session to read. They would go
/// missing with nothing marking them, because the marker this reply carries
/// names what is *older* and the app draws one marker per channel.
#[test]
fn a_tail_of_large_records_still_reaches_the_end_of_the_channel() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());
    let link = tunnel.collect(cp.clone());

    // 100 records of ~64KiB: a tail of a hundred of these is megabytes, far
    // past any single page budget, and no larger than a session that has been
    // reading files all morning.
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
    // Whole records only at the far end too, or the newest thing the resident
    // said renders as a blank strip.
    assert!(
        matches!((last.part, last.parts), (None, None) | (Some(_), Some(_)))
            && !matches!((last.part, last.parts), (Some(p), Some(n)) if p + 1 < n),
        "the tail ended inside record {}: {:?}/{:?}",
        last.seq,
        last.part,
        last.parts
    );
    // Whatever it could not carry is announced, and the two accounts meet
    // exactly: no record falls between the marker and the first record shown.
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

/// A trace record over the transport's per-frame limit used to be dropped by
/// the tunnel's size guard *before* the replay log, so it consumed no
/// sequence number, left no gap for the phone's `replay_gap` machinery to
/// report, and told the user nothing — while the full record sat in the store
/// on disk. One `Read` of a large file produces a record this big in ordinary
/// use, so the trace the user was shown was quietly, routinely incomplete.
///
/// A record this size (well under the chunking ceiling) now arrives in pieces
/// built where the record is already on disk, each small enough on its own
/// that the guard has nothing legitimate left to drop.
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

    // The tunnel's guard is the last line of defence and still drops anything
    // oversized. Each piece that arrives here must get past it on its own, or
    // the phone is shown nothing at all at this position. Checked one piece
    // at a time, against a fresh log per piece, because the replay log's own
    // redelivery dedup is keyed on sequence alone and is a separate concern
    // from the size guard this test is about.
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

    // And the record itself is on disk, whole and unedited.
    let stored = tunel_cp::store::TraceStore::open(&store_dir, u64::MAX)
        .unwrap()
        .range("trace/m1", 1, 2)
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].body.as_ref().unwrap()["text"], huge);
}

/// The marker's size must not follow the record's. A record whose own content
/// is megabytes — a `Read` of a whole source tree, a command that printed
/// forever — still has to be represented by something the link can carry.
#[test]
fn a_pathological_record_still_produces_a_marker_under_the_limit() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    // Every field a marker might be tempted to echo, each far over the limit.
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

    // And it survives the guard, which is the only thing that matters.
    let mut hub = Hub::new(16);
    hub.ingest(delivered);
    match hub.replay("trace/m1", 0, 0) {
        proto::replay::Replay::Complete(frames) => assert_eq!(frames.len(), 1),
        other => panic!("unexpected {other:?}"),
    }
}

/// Above the frame ceiling but within the chunking ceiling, live delivery no
/// longer replaces a record with a marker: it now sends the record in pieces
/// at its own sequence, the same thing a history replay would produce for the
/// same record — that agreement is the whole point of chunking both paths.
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
        // The last piece of a split record names its own index one below the
        // total; an unsplit "trace" frame (parts absent) is complete on its own.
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

/// Past the chunking ceiling a record is still too much to reassemble on a
/// phone even in pieces, so live delivery falls back to the marker — the same
/// substitute `Cp::publish` has always used for a record the link cannot
/// carry.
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

/// One reply to a range request is one encrypted message, capped well below a
/// chunked record's own ceiling — so a record cut into pieces cannot fit one
/// reply, and a page can end partway through it. `from_part` is the resume
/// point that makes that recoverable: advance past the last part it saw
/// without one, and the rest of the record is lost forever; re-ask for the
/// same `from_seq` without one, and the walk spins on the piece it already
/// has. This test never advances `seq` while parts remain, and asserts the
/// pieces collected are exactly `0..n` once each, in order.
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

    // No gap and no repeat: the pieces are 0..n exactly once, in order.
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

/// The live path and the history path must not just each be internally
/// consistent — they must cut the *same* record into the *same* pieces:
/// identical count, identical `part` numbering, identical bytes. A phone that
/// sees some pieces live and asks for the rest as history (or the reverse,
/// after a reconnect) must see one trace, not two different slicings of it
/// stitched together. This is what a shared `MAX_DELIVER_BYTES` — rather than
/// each path reaching for its own byte budget — is for; a regression here
/// means the two ceilings drifted apart again.
#[test]
fn the_live_path_and_the_history_path_split_a_record_identically() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let store_dir = cfg.store_dir.clone();
    let cp = Arc::new(Cp::new(cfg, Arc::new(NoLaunch)).unwrap());

    let big = "v".repeat(200_000);
    tunel_cp::testing::record_trace(&cp, "m1", serde_json::json!({ "text": big.clone() })).unwrap();

    // The live pieces, exactly as a connected phone would receive them.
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

    // The same record, walked as history instead — same store, same seq,
    // reached the other way, with a page budget (`MAX_HISTORY_BYTES`) that
    // has nothing to do with `MAX_DELIVER_BYTES` on purpose.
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
    // A short task is a normal thing to ask for: the harness emits its records
    // and exits within milliseconds. Everything it said is already written and
    // buffered in the socket by then, so nothing about its speed justifies
    // losing it.
    //
    // READ THIS BEFORE TRUSTING IT. This passes only because `ChildLauncher`
    // recognises a peer from what it recorded when it spawned it, which
    // outlives the process. `SystemdLauncher` reads `/proc/<pid>` instead —
    // see `a_peer_that_has_already_exited_cannot_be_identified` — and the
    // identity is established when the connection's *first message* is read,
    // which can be after the sender has exited. So the production path has a
    // race this test cannot reach: the only seam the hermetic suite has is the
    // launcher, and this launcher is the one that tolerates a dead peer.
    // Covering it needs a live user manager.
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

    // A resident that finished at once still registers its session, or its
    // whole trace was refused because it had already exited.
    let session = wait_past(PROCESS_START, "the quick resident's session", || {
        Ok(cp.record(&id).and_then(|rec| rec.session_id))
    });
    assert_eq!(session, "quick-1");

    // The daemon handles SessionStarted and Trace as separate adapter events,
    // so observing the session id does not mean the following trace is stored.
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

/// Refuses every connection, and reports whatever liveness the test sets — the
/// two inputs `note_refused_connection` weighs.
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
    // `config(tunnel, dir)`'s fields, pointed at through `CpBuilder` instead of
    // a `Cp::new` literal: same registry/store/adapter layout, the same
    // `allowed_tools`/`heartbeat_ms` this file's tests need, and the tunnel
    // socket handed in rather than the builder's own default, since it must
    // be the one `FakeTunnel` already bound.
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
    // A resident that exits before it can be identified is refused, correctly.
    // Left there, the row sits at `starting` with nothing to explain it and
    // the only account is in a journal the user is not holding.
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
    // The model id on a refused connection is unverified by definition — that
    // is why it was refused. So it must not be enough, on its own, to move a
    // record. Anything running as the operator could otherwise name a healthy
    // model and have it written off.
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
    // Unknown is not gone, here as everywhere else.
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
        // The shipped ceilings. A test that means to drive one names it for
        // itself; nothing here is about what a resident may take.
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

/// One resident on the activity map, in the state a running one is published
/// in. The rows here exist to be compared against each other, so every field
/// but the id is the same for all of them.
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
        provider: None,
        stopping: false,
        stopping_note: None,
        finished_children: 0,
        failed_children: 0,
        finished_generation: None,
    }
}

/// The tick runs every few seconds whether or not anything changed, and every
/// published frame redraws the phone's interface. An unchanged activity map is
/// not news.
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
    // The same map again says nothing new, so nothing goes out.
    assert!(!cp.publish_models_if_changed(quiet.clone()).unwrap());
    assert!(!cp.publish_models_if_changed(quiet.clone()).unwrap());
    // A real change does.
    assert!(cp.publish_models_if_changed(busy).unwrap());
    // And changing back is a change too — suppression must not latch.
    assert!(cp.publish_models_if_changed(quiet).unwrap());

    assert_eq!(cp.bodies("models").len(), 3);
}

/// Suppressing an unchanged map assumes the last one sent is still somewhere a
/// device can be given it. A tunnel that has restarted holds nothing, so the
/// map has to go out again even though, from this side, nothing changed.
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

/// Registers a resident through `start_resident`, the ordinary way, so it has
/// a real registry entry — but never connects a shim for it. Models the gap
/// `send_to_resident` reports: a model the daemon knows about with no live
/// connection to deliver a chat to.
fn register_without_shim(cp: &Arc<Cp>, dir: &std::path::Path, name: &str) -> String {
    let proj = dir.join(name);
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    cp.start_resident(&proj, &mandate, Some("x")).unwrap()
}

/// Delivers a chat the way the tunnel reader does — an `Inbound` frame of
/// kind `chat` — and waits for the worker it spawns to finish, the same
/// pattern `tests/forget.rs`'s `deliver_and_settle` uses for `forget`.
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

/// Every record stored for a model's trace channel, read back from disk
/// through a fresh store handle — the same way
/// `a_record_too_large_to_deliver_arrives_as_a_marker_the_tunnel_accepts`
/// confirms what actually landed there.
fn stored_records(store_dir: &std::path::Path, model_id: &str) -> Vec<serde_json::Value> {
    tunel_cp::store::TraceStore::open(store_dir, u64::MAX)
        .unwrap()
        .range(&format!("trace/{model_id}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body)
        .collect()
}

/// A chat that reached the resident's shim belongs in the trace beside the
/// model's reply — otherwise the screen shows an answer to a question nobody
/// can see, and a send looks identical to nothing having happened.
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

/// The other half of the same rule: a message that never reached the
/// resident must not be written as though it had. A trace that contradicts
/// the ack is worse than a trace that omits the message.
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
    // A harness message promotes a record out of most states, and deliberately
    // so — a connection that was accepted and then spoke is a live process, and
    // positive liveness has to outrank a record claiming otherwise. `handing-off`
    // is the exception, and this is what the exception buys.
    //
    // A handoff writes its declaration and *then* kills. A shim that redials
    // inside that window registers a connection that is genuinely current, and
    // the harness behind it is genuinely alive — it just has moments to live,
    // because a kill was declared for it. Promoting on that lifted the record to
    // `running`, the kill then confirmed from there, and a handoff that reported
    // success left `stopped` behind: the operator was told their session ended
    // when it had been handed to their terminal, and the close of the connection
    // was announced instead of suppressed.
    //
    // Holding cannot strand the record, which is the whole reason this arm is
    // safe where the same `Stay` from `stopped` would not be: every exit from
    // `handing-off` carries its own evidence — the kill confirming, the kill
    // failing, or a sweep that reads a resident still there.
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let store_dir = cfg.store_dir.clone();
    // Held open so the declaration is on disk with its kill genuinely still in
    // flight — the window this is about — and released by the guard.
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

    // A replacement connection that speaks, while the kill it is about to be
    // part of has not come back.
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
    // Asserted as a record that *stays* put, because there is nothing else to
    // watch: the promotion site declining is a write that does not happen. A
    // second covers the promotion, which under the defect landed in
    // milliseconds.
    window(std::time::Duration::from_secs(1), "a promotion would land");
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::HandingOff),
        "a live harness spoke inside a declared handoff and took the record back"
    );

    // And the handover completes as one, which is the thing that was being
    // lost: `handed-off`, not `stopped`.
    hold.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        handoff.join().unwrap().is_ok(),
        "the handoff reported failure, so what follows is not what a successful \
         one leaves behind"
    );
    wait("the confirmed kill to settle the record", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::HandedOff)).then_some(()))
    });
    // The words themselves, once the gate the declaring kill held is released
    // — the connection's thread is parked in the drain until then. Without
    // this the loop above could have been asserting against a message that had
    // not been read at all, which would make it a test of nothing.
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
    // A session handed to a terminal did not end, so nothing announces one.
    close_decided(&closes);
    assert!(
        link.bodies("resident_exited").is_empty(),
        "the close of a handed-over session was announced as the session ending: {:?}",
        link.bodies("resident_exited")
    );
}

/// A control plane over a launcher with one fixed liveness answer, opened
/// rather than run: these tests drive the reconciliation pass by hand, and
/// none of them needs the adapter socket or the tunnel link.
///
/// The tunnel is held only because a `CpConfig` names its socket; nothing
/// connects to it here.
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

/// Like `harness_with_liveness`, but through `Cp::new` rather than `Cp::open`.
///
/// `save_pending`'s disk mirror is written only by a control plane holding the
/// singleton — `Cp::open` deliberately never touches it, which is exactly right
/// for the reconciliation tests above that never look at the pending set. A
/// test that asserts through the mirror needs the other constructor.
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

/// Inserts a record directly, bypassing `start_resident`: reconciliation is
/// about what a pass does with a record already on disk, and `start_resident`
/// can only ever produce `Starting`.
fn register(cp: &SweptCp, model_id: &str, state: ResidentState, session_id: Option<&str>) {
    register_at(&cp.registry_path, model_id, state, session_id);
}

/// The same insert, against a registry path directly — for the tests that
/// stock a registry before any control plane is opened on it.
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

/// `age_record` against the registry a `SweptCp` was opened on.
fn age_state(cp: &SweptCp, model_id: &str) {
    age_record(&cp.registry_path, model_id);
}

/// A resident can die in a way nothing observes — an unconfirmed kill that
/// really landed, a harness that outlived its shim — and no close, no exit and
/// no operator command ever reaches the record. Reconciliation is the only
/// thing that does, so without it the row claims a running resident until the
/// control plane is next restarted.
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

/// A probe that could not read the unit is not evidence of death, and `Stopped`
/// is what authorizes resume and irreversible removal.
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

/// A completed handoff is a legitimate resting state: the operator holds the
/// session in a terminal, and settling it would offer that live transcript to
/// the phone's resume and its trace to `forget`.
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

/// A handoff nothing came back to settles down, so it stops being a state with
/// no exit.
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

/// A record is aged by when its *state* was written, never by when the resident
/// last spoke. The two come apart exactly here: a resident that goes on working
/// keeps refreshing the latter, so a declaration written over it and then
/// abandoned would read as freshly made for as long as the resident stayed
/// busy, and nothing would ever come back to it.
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
    // The resident goes on talking, exactly as a working one does.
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

/// A launch that never connected and whose unit cannot be read is not proven
/// dead, and `Stopped` would authorize resume and removal on a resident that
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

/// Fails every launch and reports a fixed liveness — a stale unit still
/// holding the name from an earlier attempt is exactly what makes a launch
/// fail, so the two are the inputs the registry write on a failed start
/// weighs.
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

/// Starts a resident under a launcher that refuses, and answers with the
/// records left behind.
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

/// A launch that never started anything, on a unit the launcher can confirm
/// gone, leaves no row: nothing ran, so there is nothing to stop, pick up or
/// read, and a row would only keep its name from being used again.
#[test]
fn a_start_whose_launch_failed_over_a_unit_confirmed_gone_leaves_no_row() {
    let records = a_failed_start(Liveness::Gone);

    assert!(records.is_empty(), "{records:?}");
}

/// The same failure over a unit the launcher cannot read is not evidence that
/// nothing is running: a stale unit holding the name is one of the ways a
/// launch fails in the first place. `Stopped` would authorize a resume onto
/// that session's transcript and an irreversible removal of its trace.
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

/// Blocks inside `liveness` until the test releases it, and says when it has
/// been entered — so a test can land a write in the exact window between the
/// candidate read and the write that follows the probe. Bounded, because a test
/// that hangs the harness is a far worse way to find out than one that fails.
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

/// The probe is taken with no registry lock held, on purpose — holding it would
/// block every other writer in this process and in any one-shot `tunel-cp` for
/// as long as the launcher took to answer. The cost is that by the time the
/// probe returns, its reading may describe a resident somebody else has since
/// decided something about, from evidence this pass never had. Whoever wrote
/// last wrote from something newer, and must win.
///
/// Here that is a handoff: a one-shot CLI declares its handover while the pass
/// is mid-probe. Written back over, the record would say a handover nothing
/// came back for, the operator would be told their session ended at the moment
/// it was handed to them, and the confirmed kill landing afterwards would find
/// nothing left to settle.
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

    // The one-shot CLI, writing its intent before its kill, while the probe
    // above is still in flight.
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

/// A record is examined once its state has stood for a while, so a state
/// written with a stale stamp is examined the moment it lands. That is what a
/// clean exit produces: the arm records `stopped` on a record whose state was
/// last written when the harness first spoke, hours earlier for anything
/// long-lived.
///
/// Left unstamped, the very next pass reads a record claiming down while the
/// launcher can still see the transient unit finishing, lifts it back to
/// `running` with a reason, and settles it again on the pass after — a row that
/// flaps on the phone after an ordinary exit, and a window in which pick-up and
/// removal are both refused.
#[test]
fn a_clean_exit_is_not_lifted_back_by_the_next_pass() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let registry_path = cfg.registry_path.clone();
    // The unit is still visible, the way one that has just been asked to stop
    // is: that reading is the whole hazard.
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
    // A resident that has been working for a while, which is what makes the
    // stamp it carries into its exit an old one.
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

/// An inherited row is the headline case, and it must not have to wait out a
/// launch's window to be corrected. A resident that had been running for a few
/// seconds when the control plane died carries a stamp that young, and left
/// under the startup deadline the row would go on claiming a running resident
/// for the rest of the minute.
#[test]
fn a_running_record_is_reconciled_without_waiting_out_a_launchs_window() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Gone);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Running,
        Some("sess-inherited"),
    );
    // Past what a kill or an exit takes to finish, and far short of what a
    // launch is given.
    age_record_by(&cp.registry_path, "proj-aaaa", 20_000);

    tunel_cp::testing::reconcile_once(&cp.cp);

    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

/// The other half: a launch really does need the long window. A one-shot
/// `tunel-cp start` in another process registers `Starting` and then launches,
/// and a harness can take a while to come up behind it — so a record at that
/// state is left alone for as long as a launch is allowed to take, whatever the
/// launcher says about a unit that may not exist yet.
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

/// A launcher whose every probe takes real time, and which counts them.
///
/// The delay is the whole point: it stands in for a user manager that is slow
/// to answer, which is both what makes a pass expensive and the moment an
/// operator is most likely to be reaching for the stop button.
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

/// The heartbeat is the phone's evidence that the kill switch is still there,
/// and it gives up on it after a few seconds. Reconciliation costs one launcher
/// probe per record it examines, each bounded by the launcher rather than by
/// anything here — so run in line with the heartbeat, a handful of slow units
/// stops the heartbeat for as long as they take to answer, and the phone tells
/// the operator the stop path may be down at exactly the wrong moment.
///
/// Measured rather than argued: heartbeats are timed off the link while probes
/// are demonstrably in flight, and the pass is made to cost far longer than the
/// gap being asserted.
#[test]
fn the_heartbeat_keeps_its_cadence_while_reconciliation_probes() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let registry_path = cfg.registry_path.clone();
    let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // Ten records at 400 ms a probe: four seconds of probing, against a 50 ms
    // heartbeat and the one-second gap asserted below.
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
    // Read until the pass is well under way but not finished, so the gaps below
    // are gaps observed *during* the probing.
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
    // Two is enough to have a gap, and under a shared thread two is what
    // arrives: the point of the bound below is the size of the gap, not how
    // many fit inside the pass.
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

/// Answers `first` once and `then` from the second probe on, so one test can
/// drive a write that turns on one reading and the pass that follows it on
/// another.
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

/// The other half of the rule that every write of a record's state stamps when
/// it was written. A refusal is the one write left that carries its own
/// explanation rather than the machine's, and it lands on a record that is
/// stale by construction: the launch it refuses may have been registered long
/// before the connection arrived.
///
/// Unstamped, the row is examined by the very next pass, and a probe that now
/// answers differently from the one the refusal acted on puts `running` back on
/// a resident that was refused and is down — with the account of the refusal
/// dropped, because a state carries its predecessor's reason nowhere.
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
                    // What the refusal acts on, and what the pass behind it
                    // reads a moment later.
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

/// A pass waits for the registry rather than giving up on it.
///
/// The heartbeat declines to wait, and must: a tick that queues behind another
/// writer arrives late, and a late heartbeat is the phone reporting that the
/// kill switch may be down. Reconciliation runs on its own thread and is
/// watched by nothing, so the same reflex only costs it a whole interval —
/// including the boot pass, which is what corrects the rows inherited from
/// whatever ran before. A one-shot `tunel-cp` holding the registry through a
/// kill is enough to trigger it.
#[test]
fn a_pass_that_finds_the_registry_held_waits_for_it() {
    let (cp, _tmp) = harness_with_liveness(Liveness::Gone);
    register(&cp, "proj-aaaa", ResidentState::Running, Some("sess-held"));
    age_state(&cp, "proj-aaaa");

    // A one-shot CLI in the middle of its own transaction. The lock is the
    // cross-process one, so this is what another process looks like from here.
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
    // Long enough that a pass unwilling to wait has certainly given up.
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

/// One question a resident is blocked on, as the shim projects it.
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

/// A handoff kills the resident, and a killed harness is not one that was left
/// waiting on a person.
///
/// Nothing else releases what it was holding. `handoff` and `stop --interrupt`
/// run in a one-shot CLI process, whose own pending map is empty, so the drop
/// beside their kill reaches nothing; and in the serving daemon the shim's EOF
/// lands on the two handoff states, which the close path returns early on —
/// before the liveness poll and before the drop that follows it. Left in place,
/// the sweep finds them fifteen minutes later and writes `expired` into the
/// transcript: the model told nobody was there to answer, when the truth is it
/// was killed and told nothing at all.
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

        // What a one-shot `tunel-cp handoff` writes before its kill. The
        // completed case is the same declaration plus its confirmation, which
        // is the state a handoff that returned successfully leaves behind.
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

        // The kill closes the resident's connection.
        drop(sock);

        wait(
            "an intentional kill to release its resident's questions",
            || Ok((tunel_cp::testing::pending_on_disk(&registry_path).is_empty()).then_some(())),
        );

        // And so the sweep has nothing to answer for, whatever it is told
        // about the clock.
        tunel_cp::testing::age_pending_approvals(&cp, tunel_cp::daemon::APPROVAL_EXPIRY * 2);
        tunel_cp::testing::sweep_expired_approvals(&cp);
        assert!(
            link.records("approval_resolved").is_empty(),
            "a resident that was killed was recorded as one nobody answered"
        );
    }
}

/// A resident that dies in a way nothing observed — a machine that rebooted
/// under it, a harness that outlived its shim — is answered for by the
/// reconciliation pass, and the questions it was blocked on die with it.
///
/// The pass writing `Stopped` has exactly the evidence a confirmed kill has:
/// the launcher says the unit is gone. Leaving the entries would have the sweep
/// write an `expired` outcome for a question nothing was ever told — and after
/// a restart, that includes every question carried across it whose resident did
/// not come back.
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

/// The opposite case, and the reason the drop above is not simply "on any
/// state the sweep writes": a unit the launcher cannot read is not a dead one.
/// A harness that is still there can still be answered, and dropping its
/// question would take the operator's only way to unblock it.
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

/// `tunel-cp stop --interrupt` kills the harness and starts a new one on the
/// same session. The new harness knows none of the old request ids, so every
/// question the old one was blocked on is dead — but nothing in the daemon
/// sees that kill.
///
/// The declaration is `RestartDeclared`, which writes `Starting`, not either
/// handoff state; the CLI's own drop mutates a map that dies with the CLI; and
/// the old connection's close either reads `Starting` — indistinguishable, by
/// state alone, from a launch in flight — or never reaches the close handler at
/// all, because the replacement can register first. Left alone, the sweep wrote
/// `expired` fifteen minutes later: the operator told the model had been left
/// unanswered, when it was killed and told nothing. Until then the record reads
/// `starting` or `running`, so the phone went on offering Allow and Decline for
/// a request the live harness has never heard of.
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
    // The question was asked before the operator reached for the interrupt,
    // which is the only order that can happen and the one the rule turns on.
    // Moved rather than slept for, so this does not depend on the test taking
    // longer than a millisecond to reach the line below.
    tunel_cp::testing::age_pending_approvals(&cp, std::time::Duration::from_millis(50));

    // What a one-shot `tunel-cp stop --interrupt` writes before its kill.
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

    // The kill closes the old connection and the relaunch opens a new one. In
    // that order, because that is the order the CLI does it in — and the
    // assertion must not depend on which the daemon processes first.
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

    // And nothing was recorded as answered, because nothing was answered: the
    // harness that asked was killed, not left waiting on a person.
    tunel_cp::testing::age_pending_approvals(&cp, tunel_cp::daemon::APPROVAL_EXPIRY * 2);
    tunel_cp::testing::sweep_expired_approvals(&cp);
    assert!(
        link.records("approval_resolved").is_empty(),
        "a harness that was killed was recorded as one nobody answered: {:?}",
        link.records("approval_resolved")
    );
}

/// The real first harness message is normally `SessionStarted`, not a trace.
/// Its session-id write and promotion share one registry transaction, so the
/// replacement-generation cleanup must run through that deferred path too.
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

/// The counterweight, and the reason the rule reads the generation stamp rather
/// than simply firing whenever a fresh connection speaks: a shim redials — that
/// is what makes a control-plane restart survivable — and the harness on the
/// other end of the new connection is the same one that asked. Throwing its
/// questions away there would leave it blocked with nothing to answer it, which
/// is the whole defect this round exists to remove.
///
/// Driven over a record that is still `starting`, which is the sharp case: the
/// redial's first message promotes it, so the rule really does run and really
/// does have to decline. A question asked *after* that `starting` was stamped
/// was asked under it, by the harness the record is about.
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

    // The same harness, on a new connection, speaking again — which promotes
    // the record. Held open beside the first so this is a redial and not a
    // resident going down.
    let second = speaks_on_a_new_connection(&cp, &adapter, &id);
    wait("the redial to promote the record", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&registry_path),
        [(id.clone(), "r1".to_string())],
        "a shim redialling took its own harness's question with it"
    );

    // And again over a record that is already running, where the promotion
    // writes nothing at all — the other half of what a redial can find.
    //
    // Waited on rather than asserted straight away: what follows is that
    // nothing changed, and a trace line the daemon has not read yet has not
    // had its chance to change anything. The record arriving in the transcript
    // is what says this connection's message was handled.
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

/// The counterweight for the `SessionStarted` path: a reconnecting shim can
/// start by repeating the same harness's session. A question asked after the
/// current `Starting` stamp belongs to that harness and must remain answerable.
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

/// Opens another adapter connection whose first harness message is the
/// session registration emitted by both supported harnesses.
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

/// Opens another adapter connection for `model_id` and says something on it, so
/// the control plane treats it as a harness that spoke.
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

/// How many `assistant` records this control plane has taken, which is what
/// says a connection's trace line has actually been handled.
fn assistant_records(link: &tunel_cp::testing::CollectedLink) -> usize {
    link.bodies("trace")
        .iter()
        .filter(|body| body["type"] == "assistant")
        .count()
}

/// `unreachable` is the one state written *because* a harness may still be
/// alive and blocked: a shim closed and the launcher would not confirm the unit
/// dead, so `announce_lost_resident` deliberately keeps the questions rather
/// than releasing them, on the grounds that the answer can still be delivered
/// once the shim comes back.
///
/// This is that coming back. The promotion out of `unreachable` restamps
/// nothing the question can be older than in any meaningful sense — the record
/// was restamped when it went unreachable, *after* the question was asked — so
/// a release keyed on the stamp alone would take it, and the reconnection those
/// questions were preserved for would be the thing that destroyed them. Nothing
/// would be recorded, no expiry could fire, and the harness would be blocked for
/// the rest of its life while the phone's replayed card still offered Allow and
/// Decline.
#[test]
fn a_resident_that_comes_back_from_unreachable_can_still_be_answered() {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    // `NoLaunch` launched nothing and says so: its liveness is `Unknown`, which
    // is exactly the reading — a `systemctl` that will not answer — that
    // `unreachable` exists for.
    let (cp, id, registry_path, first, _link) = a_bound_shim(dir.path(), &tunnel);
    let adapter = dir.path().join("adapter.sock");
    let running = speaks_on_a_new_connection(&cp, &adapter, &id);
    wait("the resident to come up running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });
    drop(first);

    tunel_cp::testing::on_approval_requested(&cp, id.clone(), a_blocking_question("r1"))
        .expect("the resident asked something");

    // The connection ends without the unit being confirmed gone.
    drop(running);
    // A lost connection asks the launcher about the unit for
    // `LOST_RESIDENT_DEADLINE` before it writes anything at all.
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

    // The shim comes back, and the harness — the same one, still blocked —
    // speaks.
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
    // And it is not merely present: it still answers, which is the whole point
    // of having kept it.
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

/// Reads from a shim connection until a message of `op` arrives, or fails. The
/// control plane also writes chat down this socket, so the message being waited
/// for is not necessarily the first.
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

/// `chat` is unsigned — authenticated by the Noise session and the enrolment,
/// not by a per-frame signature — but it is a *mutating* command: it injects
/// text into a live harness and writes a record into the operator's own
/// conversation.
///
/// It used to read its text with `unwrap_or_default()`, so a body with no
/// `text` at all became an empty message that was delivered to the model and
/// written to the trace as something the operator said. Nothing reported a
/// fault; the conversation simply grew a line nobody typed.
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
        // The refusal is filed against a session resolved through the
        // registry, never against a name a frame supplied — so the session has
        // to exist for there to be anywhere to file it.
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

/// Leniency where a field carries no authority. Only a *signed* payload
/// rejects unknown fields, because there a field the signer wrote and the
/// server ignored changes the meaning of what was signed. Rejecting them here
/// would make every additive change to this body a version bump, and a bump
/// wedges the operator's app until they force-close it.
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

// --- The adapter's withdrawal verb, wired to the store it clears -----------

/// A request the harness abandoned reaches the pending store *through
/// `on_shim_message`*, which is the only way a real one ever arrives.
///
/// `Cp::withdraw_approval` is tested on its own elsewhere. What is tested here
/// is the wiring: an arm that decodes the verb and then only logs it leaves
/// the whole feature dead — the card sits on the phone with its buttons for
/// fifteen minutes, asking about work that is over, and a tap on it reaches a
/// request that no longer exists. That defect is invisible to every test of
/// `withdraw_approval` itself, because they call it directly.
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
    // The card is drawn from the trace, so clearing it means a record and not
    // merely an empty pending set.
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

/// `tunneld` mints an ask id per request so it can send the answer to the one
/// connection that asked, rather than to whichever connection the device last
/// registered. The control plane does nothing with the id but give it back:
/// an answer carrying the wrong one, or `0`, reaches the device route instead
/// of the screen that is waiting for it.
///
/// "I cannot load the previous conversations from any of the residents that
/// were there before the deploy" … "It seems they were all taking some time to
/// load"
///
/// Quantity: the `ask` on the `Tail` and on the `History` the daemon writes.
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
    // `run_link` has no heartbeat thread, so a link with nothing more to say
    // goes silent rather than closing; bound the read so silence fails.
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
