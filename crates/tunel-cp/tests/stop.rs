use proto::frame::{now_ms, Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::link::{CpToTun, TunToCp};
use proto::testing::{wait, window, WAIT};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tunel_cp::daemon::{Cp, CpConfig, StopMode};
use tunel_cp::launcher::{
    unit_for, ChildLauncher, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome,
};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};

fn setup(dir: &std::path::Path, tunnel_socket: std::path::PathBuf) -> CpConfig {
    CpConfig {
        registry_path: dir.join("registry.json"),
        store_dir: dir.join("store"),
        adapter_socket: dir.join("adapter.sock"),
        tunnel_socket,
        resident_bin: std::path::PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
        claude_bin: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh").into(),
        codex_bin: "codex".to_string(),
        allowed_tools: None,
        heartbeat_ms: 10_000,
        browse_root: None,
        preview_socket: None,
        // Use standard ceilings. These tests do not exercise resource limits.
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    }
}

/// The launcher records resume requests at the launcher boundary while
/// delegating real process creation and termination to `ChildLauncher`.
#[derive(Default)]
struct RecordingLauncher {
    inner: ChildLauncher,
    last_resume: Mutex<Option<String>>,
}

impl ResidentLauncher for RecordingLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        *self.last_resume.lock().expect("last_resume") = spec.resume.clone();
        self.inner.launch(spec)
    }
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        self.inner.stop(unit)
    }
    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()> {
        self.inner.verify_peer(model_id, peer)
    }
    fn liveness(&self, unit: &str) -> Liveness {
        self.inner.liveness(unit)
    }
}

/// Permit manually driven shim sockets without launching processes.
/// The `NotFound` stop result confirms absence, not that a kill occurred.
struct NoLaunch;

impl ResidentLauncher for NoLaunch {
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
        Liveness::Unknown("this double launches nothing".into())
    }
}

#[test]
fn missing_stop_record_with_forgotten_tombstone_returns_forgotten_idempotently() {
    use tunel_cp::message_journal::MessageJournal;
    use tunel_cp::retirement::{RetirementPhase, RetirementStore};

    let fixture =
        tunel_cp::testing::CpBuilder::new_temp_with(|builder| builder.launcher(Arc::new(NoLaunch)));
    let cfg = fixture.config();
    let id = "already-forgotten";
    register(&fixture, id, ResidentState::Stopped, None);
    let mut retirements = RetirementStore::open(&cfg.store_dir).unwrap();
    retirements.begin_retirement(id, 1).unwrap();
    let mut journal = MessageJournal::open(&cfg.store_dir).unwrap();
    journal.retire_participant(id, 2).unwrap();
    tunel_cp::exchange::ExchangeRegistry::open(&cfg.store_dir)
        .unwrap()
        .forget_participant(id)
        .unwrap();
    retirements
        .advance(id, RetirementPhase::ControlRetired, 2)
        .unwrap();
    let evidence = journal.trace_deletion_ready(id).unwrap().unwrap();
    retirements.advance_trace_deleted(id, &evidence, 3).unwrap();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert!(registry.get(id).is_some());
    registry.remove(id).unwrap();
    drop(registry);
    retirements
        .advance(id, RetirementPhase::RegistryRemoved, 4)
        .unwrap();
    retirements
        .advance(id, RetirementPhase::Forgotten, 5)
        .unwrap();
    drop(retirements);
    drop(journal);
    let before = std::fs::read(RetirementStore::path_under_store(&cfg.store_dir)).unwrap();

    let cp = Cp::new(cfg.clone(), Arc::new(NoLaunch)).unwrap();
    assert!(tunel_cp::testing::resident_record(&cp, id)
        .unwrap()
        .is_none());
    for _ in 0..2 {
        assert_eq!(cp.stop_resident(id, StopMode::Stop).unwrap(), "forgotten");
    }
    assert_eq!(
        std::fs::read(RetirementStore::path_under_store(&cfg.store_dir)).unwrap(),
        before
    );
    assert!(tunel_cp::testing::resident_record(&cp, id)
        .unwrap()
        .is_none());
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn one_shot_open_does_not_acquire_daemon_retirement_stores() {
    use std::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let cfg = tunel_cp::testing::CpBuilder::new(dir.path()).config();
    // Hold retirement stores so an accidental one-shot acquisition causes
    // observable contention rather than only a filename change.
    let _retirements = tunel_cp::retirement::RetirementStore::open(&cfg.store_dir).unwrap();
    let _native = tunel_cp::native::NativeStore::open(&cfg.store_dir).unwrap();
    let _journal = tunel_cp::message_journal::MessageJournal::open(&cfg.store_dir).unwrap();
    let _exchanges = tunel_cp::exchange::ExchangeRegistry::open(&cfg.store_dir).unwrap();
    let opening_cfg = cfg.clone();
    let (opened_tx, opened_rx) = mpsc::channel();
    let opening = std::thread::spawn(move || {
        opened_tx
            .send(Cp::open(opening_cfg, Arc::new(NoLaunch)))
            .unwrap();
    });
    let cp = wait(
        "one-shot open while daemon retirement stores remain held",
        || match opened_rx.try_recv() {
            Ok(result) => result.map(Some).map_err(|error| error.to_string()),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(error) => Err(error.to_string()),
        },
    );
    opening.join().unwrap();
    tunel_cp::testing::reconcile_retirements(&cp).unwrap();
    assert_eq!(
        cp.stop_resident("absent", StopMode::Stop).unwrap(),
        "not-found"
    );
    assert!(!tunel_cp::retirement::RetirementStore::path_under_store(&cfg.store_dir).exists());
    tunel_cp::testing::shutdown(&cp);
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

/// Wait for message delivery to establish that the daemon bound this
/// connection to the resident.
fn receives_a_message(cp: &Cp, sock: &std::os::unix::net::UnixStream, model_id: &str) {
    // A successful send completes its write before returning. Reading this
    // connection then distinguishes it from another connection to the resident.
    let mut reader = BufReader::new(sock.try_clone().unwrap());
    sock.set_nonblocking(true).unwrap();
    wait("the connection to become the resident's", || {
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
}

/// A one-shot CLI stop cannot access the daemon's in-memory shim table
/// or mutexes. Persist the state stamp in the shared registry so the daemon
/// can reject promotion by a connection registered before the stop. Exercise
/// that check with a real second process and the daemon's existing connection.
#[test]
fn a_stop_from_another_process_is_not_undone_by_the_daemons_own_connection() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let cfg = setup(dir.path(), sock);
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

    let shim = shim_connection(&adapter, &id);
    receives_a_message(&cp, &shim, &id);
    let mut w = shim.try_clone().unwrap();
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "trace", "model_id": id, "record": { "type": "assistant" } })
    )
    .unwrap();
    w.flush().unwrap();
    wait("the resident to read as running", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(()))
    });

    let cfg_path = dir.path().join("cp.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "registry_path = {0:?}\nstore_dir = {1:?}\nadapter_socket = {2:?}\n\
             tunnel_socket = {3:?}\nresident_bin = {4:?}\nheartbeat_ms = 1000\n",
            dir.path().join("registry.json"),
            dir.path().join("store"),
            dir.path().join("adapter.sock"),
            dir.path().join("cp.sock"),
            std::path::PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
        ),
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
        .arg("--config")
        .arg(&cfg_path)
        .arg("--no-systemd")
        .arg("stop")
        .arg(&id)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "`tunel-cp stop` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Stopped),
        "the stop typed in another terminal never reached the shared registry, \
         so nothing below is about a stop at all"
    );

    // The test sends buffered output on a daemon connection that the CLI
    // cannot close.
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "session_started", "model_id": id, "session_id": "sess" })
    )
    .unwrap();
    w.flush().unwrap();
    // A rejected line emits no signal. The test checks that state remains
    // unchanged while the daemon has time to read and reject the line.
    window(Duration::from_millis(300), "the line is read and declined");
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Stopped),
        "a stop typed in another terminal was undone by the daemon's own connection"
    );

    drop(w);
    drop(shim);
}

#[test]
fn stop_leaves_the_resident_down_and_acks_honestly() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let cp = Cp::new(setup(dir.path(), sock), Arc::new(ChildLauncher::default())).unwrap();

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    assert_eq!(cp.stop_resident(&id, StopMode::Stop).unwrap(), "stopped");
    assert_eq!(cp.registry_state(&id).unwrap(), ResidentState::Stopped);

    assert_eq!(cp.stop_resident(&id, StopMode::Stop).unwrap(), "not-found");
}

#[test]
fn interrupt_stops_the_process_and_brings_the_session_back() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = Cp::new(setup(dir.path(), sock), launcher.clone()).unwrap();

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-9").unwrap();

    assert_eq!(
        cp.stop_resident(&id, StopMode::Interrupt).unwrap(),
        "interrupted"
    );
    assert_ne!(cp.registry_state(&id).unwrap(), ResidentState::Stopped);
    assert_eq!(
        *launcher.last_resume.lock().expect("last_resume"),
        Some("sess-9".to_string())
    );
    // A real second stop distinguishes a relaunched process from a record
    // that merely claims one exists. An absent process would return `not-found`.
    assert_eq!(
        cp.stop_resident(&id, StopMode::Stop).unwrap(),
        "stopped",
        "the interrupt acked success without leaving a resident running"
    );
}

/// Without a reported session id, relaunch would create an unrequested
/// conversation. Report `stopped` rather than `interrupted`.
#[test]
fn interrupt_without_a_session_id_stops_and_does_not_start_anything() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = Cp::new(setup(dir.path(), sock), launcher.clone()).unwrap();

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    // Do not seed a session id: the fixture has reported no init record.
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    assert_eq!(
        cp.stop_resident(&id, StopMode::Interrupt).unwrap(),
        "stopped"
    );
    assert_eq!(cp.registry_state(&id).unwrap(), ResidentState::Stopped);
    assert_eq!(*launcher.last_resume.lock().expect("last_resume"), None);
    // A second stop detects an unintended launch even if the record looks stopped.
    assert_eq!(
        cp.stop_resident(&id, StopMode::Stop).unwrap(),
        "not-found",
        "the interrupt started a resident with no session to resume"
    );
}

/// The stop mode comes from the signed payload. An unsigned outer `mode` must
/// not weaken Stop into Interrupt. The test verifies the resulting launcher
/// action through the acknowledgement.
#[test]
fn a_stop_frame_from_the_tunnel_stops_the_resident_and_acks_the_signed_mode() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let cp = Cp::new(setup(dir.path(), sock), Arc::new(ChildLauncher::default())).unwrap();

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    let mut body = signed_body(
        &Keys::generate(),
        &serde_json::json!({
            "action": "stop", "model_id": id, "nonce": "n-1",
            // A missing timestamp would produce `stale` before mode validation.
            "issued_at": now_ms(),
        }),
    );
    body["mode"] = serde_json::json!("interrupt");
    let msg = TunToCp::Inbound {
        device_id: "d1".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: Some(id.clone()),
            seq: 0,
            ts: now_ms(),
            kind: "stop".into(),
            content_type: "application/json".into(),
            body: Some(body),
            blob_ref: None,
            part: None,
            parts: None,
        },
    };
    writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    writer.flush().unwrap();

    let mut line = String::new();
    for _ in 0..40 {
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
        assert_eq!(body["nonce"], "n-1");
        assert_eq!(body["model_id"], id.as_str());
        assert_eq!(
            body["result"], "stopped",
            "the unsigned mode changed what the stop did"
        );
        return;
    }
    panic!("no stop_ack reached the tunnel");
}

/// The frame kind is unsigned. Require the signed action to authorize Stop.
#[test]
fn a_signed_payload_for_another_action_does_not_stop_anything() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let cp = Cp::new(setup(dir.path(), sock), Arc::new(ChildLauncher::default())).unwrap();

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());

    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    let keys = Keys::generate();

    // Follow the cross-action frame with an authorized stop to verify the
    // first frame left the process alive.
    for payload in [
        serde_json::json!({
            "action": "approval_response", "model_id": id, "nonce": "n-1",
            "issued_at": now_ms(),
        }),
        serde_json::json!({
            "action": "stop", "model_id": id, "nonce": "n-2", "issued_at": now_ms(),
        }),
    ] {
        let msg = TunToCp::Inbound {
            device_id: "d1".into(),
            frame: Frame {
                v: PROTO_V,
                channel: "control".into(),
                model_id: Some(id.clone()),
                seq: 0,
                ts: now_ms(),
                kind: "stop".into(),
                content_type: "application/json".into(),
                body: Some(signed_body(&keys, &payload)),
                blob_ref: None,
                part: None,
                parts: None,
            },
        };
        writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    }
    writer.flush().unwrap();

    let mut line = String::new();
    for _ in 0..40 {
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
        assert_ne!(
            body["nonce"], "n-1",
            "a payload for another action was acted on"
        );
        assert_eq!(body["nonce"], "n-2");
        // A `stopped` result proves the cross-action request did not kill it first.
        assert_eq!(body["result"], "stopped");
        return;
    }
    panic!("no stop_ack reached the tunnel");
}

/// Delay Stop so overlap is observable, while using `ChildLauncher` for
/// actual process creation and termination.
#[derive(Default)]
struct SlowStopLauncher {
    inner: ChildLauncher,
    concurrent: Arc<std::sync::atomic::AtomicUsize>,
    overlapped: Arc<std::sync::atomic::AtomicBool>,
    /// The unit whose first stop the launcher holds, signalling entry before
    /// release. With `None`, the launcher delays every unit's stop instead.
    held: Mutex<Option<(String, Option<Gate>)>>,
}

type Gate = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

impl SlowStopLauncher {
    /// Dropping the release sender also unblocks the held stop.
    fn hold(&self, unit: &str) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *self.held.lock().unwrap() = Some((unit.to_string(), Some((entered_tx, release_rx))));
        (entered_rx, release_tx)
    }
}

impl tunel_cp::launcher::ResidentLauncher for SlowStopLauncher {
    fn launch(&self, spec: &tunel_cp::launcher::LaunchSpec) -> anyhow::Result<()> {
        self.inner.launch(spec)
    }

    fn stop(&self, unit: &str) -> anyhow::Result<tunel_cp::launcher::StopOutcome> {
        use std::sync::atomic::Ordering;
        if self.concurrent.fetch_add(1, Ordering::SeqCst) > 0 {
            self.overlapped.store(true, Ordering::SeqCst);
        }
        let held = match &mut *self.held.lock().unwrap() {
            Some((only, gate)) if only == unit => Some(gate.take()),
            Some(_) => Some(None),
            None => None,
        };
        match held {
            None => window(Duration::from_millis(250), "lets a second stop overlap"),
            Some(Some((entered, release))) => {
                let _ = entered.send(());
                let _ = release.recv();
            }
            Some(None) => {}
        }
        let out = self.inner.stop(unit);
        self.concurrent.fetch_sub(1, Ordering::SeqCst);
        out
    }

    fn verify_peer(&self, model_id: &str, peer: tunel_cp::launcher::Peer) -> anyhow::Result<()> {
        self.inner.verify_peer(model_id, peer)
    }

    fn liveness(&self, unit: &str) -> tunel_cp::launcher::Liveness {
        self.inner.liveness(unit)
    }
}

fn start_in(cp: &Cp, root: &std::path::Path, name: &str) -> String {
    let proj = root.join(name);
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    cp.start_resident(&proj, &mandate, Some("x")).unwrap()
}

#[test]
fn two_stops_of_one_model_do_not_overlap() {
    // Serialize one resident's read, kill and result write. Otherwise a
    // concurrent stop could write `Stopped` between an interrupt's relaunch and
    // promotion, leaving a live resident recorded down after a double tap.
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let launcher = Arc::new(SlowStopLauncher::default());
    let overlapped = launcher.overlapped.clone();
    let cp = Arc::new(Cp::new(setup(dir.path(), sock), launcher).unwrap());
    let id = start_in(&cp, dir.path(), "proj");

    let a = {
        let (cp, id) = (cp.clone(), id.clone());
        std::thread::spawn(move || cp.stop_resident(&id, StopMode::Stop).unwrap())
    };
    let b = {
        let (cp, id) = (cp.clone(), id.clone());
        std::thread::spawn(move || cp.stop_resident(&id, StopMode::Stop).unwrap())
    };
    let (first, second) = (a.join().unwrap(), b.join().unwrap());

    assert!(
        !overlapped.load(std::sync::atomic::Ordering::SeqCst),
        "two stops of one model ran at the same time"
    );
    let mut acks = [first, second];
    acks.sort_unstable();
    assert_eq!(
        acks,
        ["not-found", "stopped"],
        "concurrent stops did not settle on a confirmed outcome"
    );
    assert_eq!(cp.registry_state(&id).unwrap(), ResidentState::Stopped);
}

#[test]
fn a_wedged_models_stop_does_not_hold_up_another_models() {
    // The control plane uses per-resident gates so a stop at its deadline
    // cannot block other residents' kill switches.
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let launcher = Arc::new(SlowStopLauncher::default());
    let cp = Arc::new(Cp::new(setup(dir.path(), sock), launcher.clone()).unwrap());
    let slow = start_in(&cp, dir.path(), "slow");
    let other = start_in(&cp, dir.path(), "other");
    let (entered, release) = launcher.hold(&unit_for(&slow));

    let held = {
        let (cp, slow) = (cp.clone(), slow.clone());
        std::thread::spawn(move || cp.stop_resident(&slow, StopMode::Stop).unwrap())
    };
    entered
        .recv_timeout(WAIT)
        .expect("the slow stop never reached the launcher");

    // Keep the first stop blocked until the other finishes, proving the
    // other resident did not wait for its gate.
    let (done_tx, done) = std::sync::mpsc::channel();
    let quick = std::thread::spawn(move || {
        let _ = done_tx.send(cp.stop_resident(&other, StopMode::Stop).unwrap());
    });
    let outcome = done.recv_timeout(WAIT);
    drop(release);
    held.join().unwrap();
    quick.join().unwrap();
    assert_eq!(
        outcome.expect("stopping one model waited on another model's stop"),
        "stopped"
    );
}

fn stop_frame(id: &str, nonce: &str) -> TunToCp {
    let body = signed_body(
        &Keys::generate(),
        &serde_json::json!({
            "action": "stop", "model_id": id, "nonce": nonce, "issued_at": now_ms(),
        }),
    );
    TunToCp::Inbound {
        device_id: "d1".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: Some(id.to_string()),
            seq: 0,
            ts: now_ms(),
            kind: "stop".into(),
            content_type: "application/json".into(),
            body: Some(body),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

/// Repeated stops must join the existing outcome without taking worker
/// slots. If each queued behind the same resident gate while occupying a
/// slot, one wedged resident could exhaust the pool and block every other Stop.
#[test]
fn repeat_stops_on_one_model_do_not_take_the_kill_switch_from_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let launcher = Arc::new(SlowStopLauncher::default());
    let cp = Cp::new(setup(dir.path(), sock), launcher.clone()).unwrap();

    let wedged = start_in(&cp, dir.path(), "wedged");
    let other = start_in(&cp, dir.path(), "other");
    // Keep Stop blocked until this release sender drops at test exit.
    let (_entered, _release) = launcher.hold(&unit_for(&wedged));

    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    // Exceed the worker capacity so allocating one slot per repeated stop
    // would exhaust the pool.
    let repeats = tunel_cp::daemon::MAX_INBOUND_WORKERS + 8;
    for i in 0..repeats {
        let msg = stop_frame(&wedged, &format!("w-{i}"));
        writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    }
    let msg = stop_frame(&other, "other-1");
    writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    writer.flush().unwrap();

    let mut line = String::new();
    for _ in 0..(repeats * 4) {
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
        if body["nonce"] != "other-1" {
            continue;
        }
        assert_ne!(
            body["result"], "failed",
            "another model's stop was refused because repeats on a wedged model held every worker slot"
        );
        return;
    }
    panic!("the other model's stop was never acked at all");
}

/// The launcher records the registry state at relaunch and the stop-return
/// timestamp. A nonzero `stop_delay` separates millisecond stamps so the test
/// can detect a write between restart declaration and relaunch. Checking only
/// after the call would miss that interval because relaunch could overwrite it
/// again.
struct StopsWith {
    outcome: StopOutcome,
    stop_delay: Duration,
    registry_path: PathBuf,
    /// Fix liveness per case to test reconciliation during relaunch.
    liveness: Liveness,
    /// Capture the state and generation stamp at launcher entry.
    at_launch: Mutex<Option<(ResidentState, u64)>>,
    stop_returned_at: Mutex<Option<u64>>,
    launch_calls: AtomicUsize,
    stop_calls: AtomicUsize,
}

impl ResidentLauncher for StopsWith {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.launch_calls.fetch_add(1, Ordering::SeqCst);
        let registry = Registry::load_or_create(&self.registry_path)?;
        *self.at_launch.lock().expect("at launch") = registry
            .get(&spec.model_id)
            .map(|r| (r.state, r.state_since));
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        window(self.stop_delay, "the stamp falls into the past");
        *self.stop_returned_at.lock().expect("stop returned at") = Some(now_ms());
        Ok(self.outcome.clone())
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        self.liveness.clone()
    }
}

fn harness_with_stop_outcome(outcome: StopOutcome) -> (tunel_cp::testing::TestCp, Arc<StopsWith>) {
    harness_with_stop(outcome, Duration::ZERO)
}

fn harness_with_stop(
    outcome: StopOutcome,
    stop_delay: Duration,
) -> (tunel_cp::testing::TestCp, Arc<StopsWith>) {
    // Default to unknown liveness because the double starts no process.
    // Tests requiring confirmed presence or absence supply that answer.
    harness_with(
        outcome,
        stop_delay,
        Liveness::Unknown("this double launches nothing".into()),
    )
}

/// The helper keeps a concrete launcher handle because `Cp` stores a trait
/// object. It constructs the launcher inside the builder closure, where the
/// registry path is available, and returns the handle through `launcher_slot`.
fn harness_with(
    outcome: StopOutcome,
    stop_delay: Duration,
    liveness: Liveness,
) -> (tunel_cp::testing::TestCp, Arc<StopsWith>) {
    let launcher_slot: Arc<std::sync::OnceLock<Arc<StopsWith>>> =
        Arc::new(std::sync::OnceLock::new());
    let slot = launcher_slot.clone();
    let cp = tunel_cp::testing::CpBuilder::new_temp_with(move |b| {
        let registry_path = b.config().registry_path;
        let launcher = Arc::new(StopsWith {
            outcome,
            stop_delay,
            registry_path,
            liveness,
            at_launch: Mutex::new(None),
            stop_returned_at: Mutex::new(None),
            launch_calls: AtomicUsize::new(0),
            stop_calls: AtomicUsize::new(0),
        });
        slot.set(launcher.clone()).ok();
        b.launcher(launcher)
    });
    let launcher = launcher_slot
        .get()
        .cloned()
        .expect("the builder's closure always runs before new_temp_with returns");
    (cp, launcher)
}

/// Bypass launch to isolate the kill path for existing records. Parameterize
/// the session id because interrupt and handoff need it to resume the conversation.
fn register(
    cp: &tunel_cp::testing::TestCp,
    model_id: &str,
    state: ResidentState,
    session_id: Option<&str>,
) {
    let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.to_string(),
            unit: unit_for(model_id),
            dir: PathBuf::from(format!("/nonexistent/{model_id}")),
            mandate_path: PathBuf::from(format!("/nonexistent/{model_id}/agents/mandate.md")),
            session_id: session_id.map(str::to_string),
            state,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 0,
            state_since: now_ms(),
            legacy_declared_at: None,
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
        })
        .unwrap();
}

/// A confirmed Stop changes `HandedOff` to `Stopped`, retaining pick-up
/// and removal as available actions. Without this transition there is no exit
/// from `HandedOff` at all.
#[test]
fn stopping_a_handed_off_record_settles_it_stopped() {
    let (cp, _launcher) = harness_with_stop_outcome(StopOutcome::Stopped);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::HandedOff,
        Some("sess-stop-handoff-1"),
    );

    assert_eq!(
        cp.cp.stop_resident("proj-aaaa", StopMode::Stop).unwrap(),
        "stopped"
    );
    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

/// Restore the prior state after an unconfirmed handoff kill. Advertising
/// a completed handoff could invite a terminal writer while the resident lives.
#[test]
fn a_handoff_whose_kill_was_not_confirmed_puts_the_record_back() {
    let (cp, _launcher) = harness_with_stop_outcome(StopOutcome::Failed("no".into()));
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Running,
        Some("sess-stop-handoff-2"),
    );

    assert!(cp.cp.handoff("proj-aaaa").is_err());
    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Running
    );
}

#[test]
fn handoff_refuses_reconfiguring_before_stop() {
    let (cp, launcher) = harness_with_stop_outcome(StopOutcome::Stopped);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Reconfiguring,
        Some("sess-reconfig-handoff"),
    );
    let before = cp.cp.record("proj-aaaa").unwrap();

    let error = cp.cp.handoff("proj-aaaa").unwrap_err();

    assert!(error.to_string().contains("reconfiguring"));
    assert_eq!(launcher.stop_calls.load(Ordering::SeqCst), 0);
    assert_eq!(launcher.launch_calls.load(Ordering::SeqCst), 0);
    assert!(!error.to_string().contains("sess-reconfig-handoff"));
    let after = cp.cp.record("proj-aaaa").unwrap();
    assert_eq!(after.state, before.state);
    assert_eq!(after.state_since, before.state_since);
}

#[test]
fn interrupt_refuses_reconfiguring_before_stop_or_relaunch() {
    let (cp, launcher) = harness_with_stop_outcome(StopOutcome::Stopped);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Reconfiguring,
        Some("sess-reconfig-interrupt"),
    );
    let before = cp.cp.record("proj-aaaa").unwrap();

    assert_eq!(
        cp.cp
            .stop_resident("proj-aaaa", StopMode::Interrupt)
            .unwrap(),
        "reconfiguring"
    );

    assert_eq!(launcher.stop_calls.load(Ordering::SeqCst), 0);
    assert_eq!(launcher.launch_calls.load(Ordering::SeqCst), 0);
    let after = cp.cp.record("proj-aaaa").unwrap();
    assert_eq!(after.state, before.state);
    assert_eq!(after.state_since, before.state_since);
}

#[test]
fn hard_stop_still_stops_reconfiguring() {
    let (cp, launcher) = harness_with_stop_outcome(StopOutcome::Stopped);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Reconfiguring,
        Some("sess-reconfig-stop"),
    );

    assert_eq!(
        cp.cp.stop_resident("proj-aaaa", StopMode::Stop).unwrap(),
        "stopped"
    );

    assert_eq!(launcher.stop_calls.load(Ordering::SeqCst), 1);
    assert_eq!(launcher.launch_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

#[test]
fn interrupt_with_a_session_does_not_relaunch_a_missing_unit() {
    let (cp, launcher) = harness_with_stop_outcome(StopOutcome::NotFound);
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Running,
        Some("sess-missing-unit"),
    );

    assert_eq!(
        cp.cp
            .stop_resident("proj-aaaa", StopMode::Interrupt)
            .unwrap(),
        "not-found"
    );
    assert_eq!(launcher.stop_calls.load(Ordering::SeqCst), 1);
    assert_eq!(launcher.launch_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        cp.cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

/// The control plane stamps the restart before killing and never writes
/// `Stopped` before relaunch. That state authorizes irreversible forget, which
/// a separate CLI/daemon process cannot serialize using the local gate alone.
/// The test inspects the stamp at launcher entry: state alone would be
/// `Starting` even if an intervening stop write occurred. The test delays the
/// kill to distinguish the original declaration stamp from any later write.
#[test]
fn an_interrupt_never_records_the_session_down_on_its_way_back() {
    let (cp, launcher) = harness_with_stop(StopOutcome::Stopped, Duration::from_millis(200));
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Running,
        Some("sess-interrupt-window"),
    );

    assert_eq!(
        cp.cp
            .stop_resident("proj-aaaa", StopMode::Interrupt)
            .unwrap(),
        "interrupted"
    );

    let (state, state_since) = launcher
        .at_launch
        .lock()
        .expect("at launch")
        .expect("the interrupt never asked for a relaunch");
    let killed_at = launcher
        .stop_returned_at
        .lock()
        .expect("stop returned at")
        .expect("the interrupt never called the launcher's stop");

    assert_eq!(
        state,
        ResidentState::Starting,
        "the session was not recorded as coming back while it was being relaunched"
    );
    assert!(
        state_since < killed_at,
        "the record was written again after the kill was confirmed ({state_since} \
         is not before {killed_at}) — that write is the window in which a forget \
         from the phone deletes the trace of a session that is coming back"
    );
}

/// The control plane refreshes the restart stamp even when `RestartDeclared`
/// and `Launched` leave an already `Starting` record unchanged. Otherwise
/// reconciliation could treat the replacement as overdue before it connects.
/// The test covers both `Gone`, which would write `Stopped` and permit
/// irreversible forget, and `Unknown`, which would write `Unreachable` and
/// block pick-up. The CLI's local gate alone cannot serialize a separate
/// daemon's operation.
/// A unit reported `Gone` is exactly what a unit between its kill and its
/// relaunch looks like.
#[test]
fn an_interrupt_that_moves_no_state_still_gives_its_relaunch_time_to_connect() {
    for (liveness, without_the_stamp) in [
        (Liveness::Gone, ResidentState::Stopped),
        (
            Liveness::Unknown("the bus was busy".into()),
            ResidentState::Unreachable,
        ),
    ] {
        let (cp, _launcher) = harness_with(StopOutcome::Stopped, Duration::ZERO, liveness);
        // Both restart events leave this existing `Starting` state unchanged.
        register(
            &cp,
            "proj-aaaa",
            ResidentState::Starting,
            Some("sess-quiet-relaunch"),
        );
        // Make the existing stamp old enough to trigger reconciliation if
        // restart fails to refresh it.
        age_state(&cp, "proj-aaaa");

        assert_eq!(
            cp.cp
                .stop_resident("proj-aaaa", StopMode::Interrupt)
                .unwrap(),
            "interrupted"
        );
        tunel_cp::testing::reconcile_once(&cp.cp);

        assert_eq!(
            cp.cp.registry_state("proj-aaaa").unwrap(),
            ResidentState::Starting,
            "a resident that was being relaunched was answered on a launcher \
             probe taken while it was between its kill and its launch, and \
             recorded {}",
            without_the_stamp.as_wire()
        );
    }
}

/// Age past the startup deadline using a nonzero stamp. Zero denotes a
/// legacy missing `state_since`, which reload would derive again.
fn age_state(cp: &tunel_cp::testing::TestCp, model_id: &str) {
    let long_ago = now_ms() - 120_000;
    let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    registry.touch_state(model_id, long_ago).unwrap();
    registry.touch_trace(model_id, long_ago).unwrap();
}

// Parse only the signed payload. Filling missing targets from unsigned
// envelope fields could authorize a kill of a resident the signer never named.
// Defaulting other missing fields could also execute a different command.
// Both daemons parse because the local link does not authenticate commands.
// These tests exercise the control-plane parser in `daemon/commands.rs`.

/// The launcher records calls to prove refused commands have no process
/// effects, not merely a refusal response. It reports gone so reconciliation
/// cannot restore a live state during the assertions.
#[derive(Default)]
struct AsksRecorded {
    stopped: Mutex<Vec<String>>,
    launched: Mutex<Vec<String>>,
}

impl ResidentLauncher for AsksRecorded {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.launched
            .lock()
            .expect("launched")
            .push(spec.model_id.clone());
        Ok(())
    }
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        self.stopped.lock().expect("stopped").push(unit.to_string());
        Ok(StopOutcome::Stopped)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
}

/// The fixture uses a bound daemon because one-shot control planes do not
/// append refusal marks. Tests read the published record through the link
/// collector rather than inspecting a queued outbox entry.
struct Strict {
    cp: Arc<Cp>,
    link: tunel_cp::testing::CollectedLink,
    launcher: Arc<AsksRecorded>,
    registry_path: PathBuf,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

fn strict() -> Strict {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let launcher = Arc::new(AsksRecorded::default());
    let builder = tunel_cp::testing::CpBuilder::new(dir.path())
        .launcher(launcher.clone())
        .browse_root(Some(root.clone()));
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    Strict {
        cp,
        link,
        launcher,
        registry_path,
        root,
        _dir: dir,
    }
}

impl Strict {
    /// Insert directly to isolate command dispatch from resident launch.
    fn running(&self, model_id: &str) {
        let mut registry = Registry::load_or_create(&self.registry_path).unwrap();
        registry
            .insert(ResidentRecord {
                model_id: model_id.to_string(),
                unit: unit_for(model_id),
                dir: PathBuf::from(format!("/nonexistent/{model_id}")),
                mandate_path: PathBuf::from(format!("/nonexistent/{model_id}/agents/mandate.md")),
                session_id: Some(format!("sess-{model_id}")),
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
                name: String::new(),
                parent_id: None,
                origin: proto::payload::ResidentOrigin::Operator,
                capabilities: proto::payload::ResidentCapabilities {
                    coordinator: false,
                    can_spawn: false,
                },
                execution: Default::default(),
            })
            .unwrap();
    }

    /// Wait for inbound workers so assertions of no effects cannot pass
    /// merely because a command has not executed yet.
    fn arrives(&self, kind: &str, outer_model_id: Option<&str>, payload: &str) {
        tunel_cp::testing::deliver(&self.cp, inbound(kind, outer_model_id, payload)).unwrap();
        assert!(
            tunel_cp::testing::wait_for_inbound_workers(&self.cp),
            "an inbound worker was still running when the assertions were about to be made"
        );
    }

    fn one_refusal(&self) -> serde_json::Value {
        let records = self.link.records("refused");
        assert_eq!(
            records.len(),
            1,
            "expected exactly one refusal record; the trace carried {:?}",
            self.link.bodies("trace")
        );
        records[0].clone()
    }
}

/// The helper keeps payloads as text to preserve duplicate fields and
/// non-object JSON that constructing a `Value` could normalize. The boundary
/// verifies signatures, so this fixture supplies none. The control plane must
/// still parse the payload on the local link rather than rely on upstream
/// validation.
fn envelope(payload: &str) -> serde_json::Value {
    serde_json::json!({ "payload": payload, "sig": "" })
}

fn inbound(kind: &str, outer_model_id: Option<&str>, payload: &str) -> TunToCp {
    TunToCp::Inbound {
        device_id: "d1".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: outer_model_id.map(str::to_string),
            seq: 0,
            ts: now_ms(),
            kind: kind.into(),
            content_type: "application/json".into(),
            body: Some(envelope(payload)),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

/// A missing signed target must not be filled from the unsigned envelope,
/// which could select a resident the signer never authorized stopping.
#[test]
fn a_stop_whose_signature_names_no_target_kills_nothing_and_leaves_a_record() {
    let s = strict();
    s.running("proj-aaaa");

    s.arrives(
        "stop",
        Some("proj-aaaa"),
        r#"{"action":"stop","nonce":"n-1"}"#,
    );

    assert!(
        s.launcher.stopped.lock().expect("stopped").is_empty(),
        "a stop whose signed payload named no target was completed from the frame's \
         unsigned outer field and carried out"
    );
    assert_eq!(
        s.cp.registry_state("proj-aaaa"),
        Some(ResidentState::Running)
    );
    let refusal = s.one_refusal();
    assert_eq!(refusal["command"].as_str(), Some("stop"));
    assert_eq!(refusal["because"].as_str(), Some("missing_field"));
}

/// The signed target takes precedence even when the unsigned envelope names
/// another resident.
#[test]
fn a_stop_is_carried_out_against_the_target_inside_the_signature() {
    let s = strict();
    s.running("proj-aaaa");
    s.running("proj-bbbb");

    // Include a fresh timestamp so the accepted request reaches target
    // selection instead of being refused as `stale`.
    s.arrives(
        "stop",
        Some("proj-aaaa"),
        &format!(
            r#"{{"action":"stop","model_id":"proj-bbbb","nonce":"n-1","issued_at":{}}}"#,
            now_ms()
        ),
    );

    assert_eq!(
        *s.launcher.stopped.lock().expect("stopped"),
        vec![unit_for("proj-bbbb")],
        "the stop was carried out against a target the signature did not name"
    );
    assert_eq!(
        s.cp.registry_state("proj-aaaa"),
        Some(ResidentState::Running)
    );
    assert_eq!(
        s.cp.registry_state("proj-bbbb"),
        Some(ResidentState::Stopped)
    );
    let acks = s.link.bodies("stop_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(acks[0]["model_id"].as_str(), Some("proj-bbbb"));
    assert_eq!(acks[0]["result"].as_str(), Some("stopped"));
    assert!(
        s.link.records("refused").is_empty(),
        "a command this server carried out was also recorded as refused"
    );
}

/// Ignoring an unknown signed field could execute an operation the
/// signer did not authorize unconditionally. Require strict parsing through
/// the handler as well as in payload type tests.
#[test]
fn a_signed_stop_carrying_a_field_this_server_does_not_know_is_refused() {
    let s = strict();
    s.running("proj-aaaa");

    s.arrives(
        "stop",
        Some("proj-aaaa"),
        r#"{"action":"stop","model_id":"proj-aaaa","nonce":"n-1","only_if_idle":true}"#,
    );

    assert!(
        s.launcher.stopped.lock().expect("stopped").is_empty(),
        "a stop carrying a condition this server cannot read was carried out unconditionally"
    );
    assert_eq!(s.one_refusal()["because"].as_str(), Some("unknown_field"));
}

/// An unsigned frame kind cannot replace the signed action. Preserve
/// the refusal in the operator's trace as well as rejecting execution.
#[test]
fn a_payload_signed_for_another_action_is_refused_with_a_record() {
    let s = strict();
    s.running("proj-aaaa");

    s.arrives(
        "stop",
        Some("proj-aaaa"),
        r#"{"action":"forget","model_id":"proj-aaaa","nonce":"n-1"}"#,
    );

    assert!(s.launcher.stopped.lock().expect("stopped").is_empty());
    assert!(
        Registry::load_or_create(&s.registry_path)
            .unwrap()
            .get("proj-aaaa")
            .is_some(),
        "a payload signed for a forget was carried out as one"
    );
    let refusal = s.one_refusal();
    assert_eq!(
        refusal["command"].as_str(),
        Some("stop"),
        "the record names the command the frame arrived as, not the one its payload asked for"
    );
    assert_eq!(refusal["because"].as_str(), Some("unknown_action"));
}

/// The signed target selects which resident receives approval authority.
/// An unsigned outer target must not supply it when absent.
#[test]
fn an_approval_response_whose_signature_names_no_target_answers_nothing() {
    let s = strict();
    s.running("proj-aaaa");

    s.arrives(
        "approval_response",
        Some("proj-aaaa"),
        r#"{"action":"approval_response","request_id":"r-1","decision":"allow","nonce":"n-1"}"#,
    );

    assert!(
        s.link.bodies("approval_ack").is_empty(),
        "an approval whose signed payload named no target was answered for a session \
         the frame named on the outside"
    );
    let refusal = s.one_refusal();
    assert_eq!(refusal["command"].as_str(), Some("approval_response"));
    assert_eq!(refusal["because"].as_str(), Some("missing_field"));
}

/// Refuse missing signed targets rather than defaulting to an empty id.
/// An acknowledgement about that id could be mistaken for the session on screen.
#[test]
fn a_forget_whose_signature_names_no_target_is_refused_rather_than_defaulted() {
    let s = strict();
    s.running("proj-aaaa");

    s.arrives(
        "forget",
        Some("proj-aaaa"),
        r#"{"action":"forget","nonce":"n-1"}"#,
    );

    assert!(
        s.link.bodies("forget_ack").is_empty(),
        "a forget with no target in its signature was answered about the empty session \
         it was defaulted to"
    );
    assert!(Registry::load_or_create(&s.registry_path)
        .unwrap()
        .get("proj-aaaa")
        .is_some());
    let refusal = s.one_refusal();
    assert_eq!(refusal["command"].as_str(), Some("forget"));
    assert_eq!(refusal["because"].as_str(), Some("missing_field"));
}

#[test]
fn a_resume_whose_signature_names_no_target_is_refused_rather_than_defaulted() {
    let s = strict();
    s.running("proj-aaaa");

    s.arrives(
        "resume",
        Some("proj-aaaa"),
        r#"{"action":"resume","nonce":"n-1"}"#,
    );

    assert!(
        s.link.bodies("resume_ack").is_empty(),
        "a resume with no target in its signature was answered about the empty session \
         it was defaulted to"
    );
    assert!(
        s.launcher.launched.lock().expect("launched").is_empty(),
        "a resume with no target in its signature started something"
    );
    let refusal = s.one_refusal();
    assert_eq!(refusal["command"].as_str(), Some("resume"));
    assert_eq!(refusal["because"].as_str(), Some("missing_field"));
}

/// Refuse a non-boolean `create` rather than treating it as false. Starting
/// a writable process with a substituted flag would change the signed operation.
#[test]
fn a_launch_whose_create_flag_is_not_a_boolean_starts_nothing() {
    let s = strict();
    let project = s.root.join("proj");
    std::fs::create_dir_all(&project).unwrap();

    s.arrives(
        "launch",
        None,
        &format!(
            r#"{{"action":"launch","path":"{}","create":"true","nonce":"n-1"}}"#,
            project.display()
        ),
    );

    assert!(
        s.launcher.launched.lock().expect("launched").is_empty(),
        "a launch whose create flag this server could not read was carried out with the \
         flag quietly cleared"
    );
    assert!(
        s.link.bodies("launch_ack").is_empty(),
        "a refused launch was acknowledged as though it had been considered"
    );
}

/// Refuse unknown stop modes. Defaulting to Stop would kill a resident
/// for an operation the server cannot interpret or honor.
#[test]
fn a_stop_asking_for_a_mode_this_server_does_not_have_is_refused() {
    let s = strict();
    s.running("proj-aaaa");

    s.arrives(
        "stop",
        Some("proj-aaaa"),
        r#"{"action":"stop","model_id":"proj-aaaa","mode":"pause","nonce":"n-1"}"#,
    );

    assert!(
        s.launcher.stopped.lock().expect("stopped").is_empty(),
        "a stop asking for a mode this server does not have was carried out as the \
         stronger one"
    );
    assert_eq!(
        s.cp.registry_state("proj-aaaa"),
        Some(ResidentState::Running)
    );
    assert_eq!(s.one_refusal()["because"].as_str(), Some("wrong_type"));
}

/// Classify an unknown action as `unknown_action`, not `wrong_type`, so
/// the trace distinguishes unsupported operations from invalid field types.
/// Use the action type rather than a second command list.
#[test]
fn a_payload_naming_an_action_this_server_does_not_have_says_so() {
    let s = strict();
    s.running("proj-aaaa");

    s.arrives(
        "stop",
        Some("proj-aaaa"),
        r#"{"action":"halt","model_id":"proj-aaaa","nonce":"n-1"}"#,
    );

    assert!(s.launcher.stopped.lock().expect("stopped").is_empty());
    assert_eq!(s.one_refusal()["because"].as_str(), Some("unknown_action"));
}

/// The daemon records malformed-command refusal so an uninterpretable signed
/// payload does not disappear without an operator-visible explanation.
#[test]
fn a_signed_payload_that_is_not_a_command_is_refused_as_malformed() {
    let s = strict();
    s.running("proj-aaaa");

    s.arrives("stop", Some("proj-aaaa"), r#"["stop","proj-aaaa"]"#);

    assert!(s.launcher.stopped.lock().expect("stopped").is_empty());
    let refusal = s.one_refusal();
    assert_eq!(refusal["command"].as_str(), Some("stop"));
    assert_eq!(refusal["because"].as_str(), Some("malformed"));
}

/// The system-unit boundary cannot acquire the user control plane's
/// registry lock. Report its refusal as `TunToCp::Refused` for local recording,
/// without forwarding the malformed command for execution.
#[test]
fn a_refusal_the_boundary_performed_becomes_a_record_here() {
    let s = strict();
    s.running("proj-aaaa");

    tunel_cp::testing::deliver(
        &s.cp,
        TunToCp::Refused {
            device_id: "d1".into(),
            command: proto::link::RefusedCommand::Notify,
            reason: proto::link::RefusalReason::WrongType,
            model_id: Some("proj-aaaa".into()),
            nonce: None,
        },
    )
    .unwrap();

    let refusal = s.one_refusal();
    assert_eq!(refusal["command"].as_str(), Some("notify"));
    assert_eq!(refusal["because"].as_str(), Some("wrong_type"));
    // Omit device identity from the trace mark, which describes the refused
    // operation rather than its sender.
    assert!(
        !serde_json::to_string(&refusal).unwrap().contains("d1"),
        "the record named the device that sent the refused command: {refusal}"
    );
}
