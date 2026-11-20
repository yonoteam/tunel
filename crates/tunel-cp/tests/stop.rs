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
        // The shipped ceilings. A test that means to drive one names it for
        // itself; nothing here is about what a resident may take.
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    }
}

/// Launches through `ChildLauncher` like every other test in this file, but
/// also records the `resume` field of the last `LaunchSpec` it was handed.
/// The launcher is the thing an interrupt's relaunch actually asks, so a test
/// that wants to see what it asked for reads it back here instead of `Cp`
/// exposing that intent itself.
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

/// Launches nothing and accepts whoever connects, so a test can drive the
/// adapter socket by hand. `stop` reports `NotFound`, which is a confirmed
/// kill: nothing was ever started, so nothing is alive.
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
    // Holding every store used by retirement turns an accidental one-shot
    // open into observable contention rather than merely checking file names.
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

/// A shim connection bound to `model_id`, driven by hand.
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

/// Returns once a message sent to `model_id` lands on this connection, which
/// is how a test can tell the daemon has finished binding it.
fn receives_a_message(cp: &Cp, sock: &std::os::unix::net::UnixStream, model_id: &str) {
    // A send is written before it returns, so a message bound for this
    // connection is already readable; one that is not went to another.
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

/// The stop the operator actually types when the phone is out of reach, and
/// the only one that runs in a process of its own.
///
/// A `tunel-cp stop` in a second terminal shares nothing with the daemon but
/// the registry file — no mutex spans two processes, and the daemon's table of
/// live shim connections is not something the CLI can reach into. So the rule
/// that a connection older than the record's current state cannot promote it
/// has to be readable from that file alone, which is what this drives: the
/// stop is written by another process, and the daemon's own reader is what
/// must decline to undo it.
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

    // The same paths, read by the real binary in a process of its own.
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

    // What the killed process had already buffered, arriving on a connection
    // the stopping process could not see and could not close.
    writeln!(
        w,
        "{}",
        serde_json::json!({ "op": "session_started", "model_id": id, "session_id": "sess" })
    )
    .unwrap();
    w.flush().unwrap();
    // Nothing observable follows a line the daemon declines, so the claim is
    // that nothing changed across an interval.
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

    // A second stop is reported as not-found, never as success.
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
    // Interrupt relaunches, so the resident is not left down.
    assert_ne!(cp.registry_state(&id).unwrap(), ResidentState::Stopped);
    assert_eq!(
        *launcher.last_resume.lock().expect("last_resume"),
        Some("sess-9".to_string())
    );
    // Evidence that something is actually running again, not just that the
    // record says so: a stop finds a live process to kill. It answers
    // `not-found` when there is nothing there, so an interrupt that acked
    // `interrupted` and brought nothing back fails here.
    assert_eq!(
        cp.stop_resident(&id, StopMode::Stop).unwrap(),
        "stopped",
        "the interrupt acked success without leaving a resident running"
    );
}

/// A session that was never reported cannot be resumed. Relaunching anyway
/// would start a fresh, contextless session nobody asked for and call it the
/// interrupted one; the honest answer is that the resident was stopped.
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
    // No `set_session`: the harness has not reported an init record.
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    assert_eq!(
        cp.stop_resident(&id, StopMode::Interrupt).unwrap(),
        "stopped"
    );
    assert_eq!(cp.registry_state(&id).unwrap(), ResidentState::Stopped);
    assert_eq!(*launcher.last_resume.lock().expect("last_resume"), None);
    // Nothing was launched: a stop finds no process at all.
    assert_eq!(
        cp.stop_resident(&id, StopMode::Stop).unwrap(),
        "not-found",
        "the interrupt started a resident with no session to resume"
    );
}

/// The whole point of the frame path: a stop that arrives from the tunnel
/// reaches the launcher, and the ack the phone reads reports what actually
/// happened. The mode is taken from the signed payload, so an outer field —
/// the part of the body no signature covers — cannot turn a stop into the
/// weaker action on the way through.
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

    // The envelope `tunneld` verified, with an unsigned `mode` bolted onto the
    // outside of it.
    let mut body = signed_body(
        &Keys::generate(),
        &serde_json::json!({
            "action": "stop", "model_id": id, "nonce": "n-1",
            // Stamped as the app stamps every command it signs; unstamped, it
            // would be refused as stale before the mode was ever read.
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

/// The frame's `kind` is outside the signature, so a payload signed for some
/// other action must not become a kill by arriving under it.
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

    // A properly signed payload for a different action, resubmitted under the
    // `stop` kind, followed by a real stop for the same model.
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
        // Still there to be killed, so the first frame killed nothing.
        assert_eq!(body["result"], "stopped");
        return;
    }
    panic!("no stop_ack reached the tunnel");
}

/// A launcher whose stop takes long enough for a second stop to overlap it,
/// so the ordering the gate imposes is observable. Everything else is the
/// real `ChildLauncher`: the resident is genuinely launched and genuinely
/// killed.
#[derive(Default)]
struct SlowStopLauncher {
    inner: ChildLauncher,
    concurrent: Arc<std::sync::atomic::AtomicUsize>,
    overlapped: Arc<std::sync::atomic::AtomicBool>,
    /// The one unit whose first stop is held — saying so on entry — until
    /// released, while every other unit's stop is immediate. `None` means
    /// every unit's stop drags instead.
    held: Mutex<Option<(String, Option<Gate>)>>,
}

type Gate = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

impl SlowStopLauncher {
    /// Returns the entry signal and the release; dropping the release opens it.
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
    // A stop reads the record, kills, and writes the result. Two of them
    // interleaving can settle on the wrong one — an interrupt's relaunch only
    // promotes a record it still finds `Starting`, so a stop writing
    // `Stopped` in between leaves a running resident recorded as down. A
    // double-tap on the phone is enough to reach it.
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
    // Whichever ran first confirmed the kill; the other found nothing left.
    // Neither is allowed to be a claim that was never confirmed.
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
    // The gate is per model precisely so that one resident sitting at its
    // stop deadline cannot make the phone's stop button dead for every other
    // model.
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

    // The slow stop stays inside the launcher until released, so another
    // model's stop finishing at all is the proof it did not wait.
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

/// Builds a signed stop frame for `id` carrying `nonce`.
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

/// The inbound worker slots are shared across every model, and a stop that is
/// waiting on its model's gate holds its slot the whole time it waits. Enough
/// repeats on one unresponsive model therefore take every slot, and the next
/// stop — for a completely different model — is refused for want of one.
///
/// That is the kill switch going down for every other resident because one is
/// wedged and someone pressed the button a few times. Repeats of a stop that
/// is already running now wait on its outcome instead of queueing behind it.
#[test]
fn repeat_stops_on_one_model_do_not_take_the_kill_switch_from_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let launcher = Arc::new(SlowStopLauncher::default());
    let cp = Cp::new(setup(dir.path(), sock), launcher.clone()).unwrap();

    let wedged = start_in(&cp, dir.path(), "wedged");
    let other = start_in(&cp, dir.path(), "other");
    // Held for the rest of the test: the release opens when it is dropped.
    let (_entered, _release) = launcher.hold(&unit_for(&wedged));

    tunel_cp::testing::use_healthy_disk(&cp);
    std::thread::spawn(move || cp.run().unwrap());
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    // Comfortably more repeats than there are slots, so the old behaviour
    // cannot get through by luck.
    let repeats = tunel_cp::daemon::MAX_INBOUND_WORKERS + 8;
    for i in 0..repeats {
        let msg = stop_frame(&wedged, &format!("w-{i}"));
        writeln!(writer, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    }
    // The one that matters: a different model entirely.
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

/// A launcher double whose `stop` answers with a fixed outcome, and which
/// records what the registry held when each of its two verbs was called.
///
/// `stop_delay` is what makes the recording mean anything. The kill path's
/// writes are all `now_ms()`, so without a gap the declaration's stamp and any
/// write made after the kill are indistinguishable. A stop that visibly takes
/// time puts the declaration measurably in the past, and `state_since` read at
/// the relaunch then says whether anything was written over it in between —
/// which no assertion after the call can establish, because by then the
/// relaunch's own write has closed the window either way.
struct StopsWith {
    outcome: StopOutcome,
    stop_delay: Duration,
    registry_path: PathBuf,
    /// What the launcher says about the unit afterwards. Fixed per instance,
    /// because a relaunch that reconciliation reaches mid-flight is answered on
    /// this and nothing else, and the three readings cost different things.
    liveness: Liveness,
    /// The record as it stood when the relaunch was asked for, and the clock
    /// reading at the moment `stop` handed its outcome back.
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
    // Nothing real was launched, so by default nothing can be read back about
    // it; the tests that turn on a definite reading name one.
    harness_with(
        outcome,
        stop_delay,
        Liveness::Unknown("this double launches nothing".into()),
    )
}

/// Built through `CpBuilder::open`, with `StopsWith` handed back separately:
/// `Cp` holds its launcher behind `Arc<dyn ResidentLauncher>`, so a test that
/// wants to ask the double anything has to keep its own handle on the
/// concrete type. `StopsWith` needs the registry path at construction, and
/// `CpBuilder::new_temp_with`'s closure is the only place that path is known
/// before the launcher has to exist — so the `Arc<StopsWith>` built inside it
/// is captured out through `launcher_slot` rather than recovered from `Cp`.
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

/// Inserts a record directly, bypassing `start_resident`: these tests are
/// about what the kill path does with a record already on disk, not about how
/// one gets there. `session_id` is a parameter because an interrupt and a
/// handoff both turn on whether there is a session to bring back.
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

/// A handed-off record is a session the phone can still stop, and a confirmed
/// kill settles it where both pick up and remove are open. Without this there
/// is no exit from the state at all.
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

/// A handoff whose kill was not confirmed must not leave the record claiming a
/// handover that never happened — the operator would be shown a session to
/// pick up in a terminal while the resident was still writing to it.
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

/// An interrupt writes its record once — the restart it declares before the
/// kill — and writes nothing at all between confirming that kill and bringing
/// the session back.
///
/// The omission is the point. `Stopped` is the state that authorizes an
/// irreversible `forget`; a phone-driven forget runs in the daemon process
/// while an interrupt runs in a one-shot CLI, and the model's stop gate does
/// not span the two. Anything settling the record down in between is therefore
/// a window in which the trace of a session that is coming straight back can
/// be deleted for good.
///
/// Established from the generation stamp rather than from the state, because
/// the state at the relaunch reads `starting` either way: the relaunch's own
/// write would put it back. A stop that visibly takes time is what separates
/// the declaration's stamp from anything written after the kill.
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

/// The declaration restarts the clock even when the machine writes no state —
/// the case with no coverage in either direction, and the one where it matters
/// most.
///
/// An interrupt of a record that is already `starting` declares a restart the
/// machine has nothing to do with, and the relaunch's own event is a no-op for
/// the same reason. So without a deliberate stamp the record goes through its
/// kill and into its relaunch carrying whenever its state was last written —
/// which for a resident that had been sitting there is already past every
/// deadline. Reconciliation then answers a resident that is mid-launch on the
/// launcher alone.
///
/// Driven over both readings that cost something, because they cost different
/// things and only one of them is the real risk. A unit reported gone — which
/// is exactly what a unit between its kill and its relaunch looks like — writes
/// `stopped`, and that is the state authorizing an irreversible `forget` asked
/// for from the phone, in the daemon process, which this model's gate does not
/// reach from the one-shot CLI running the interrupt. One that cannot be read
/// writes `unreachable`: a row the phone refuses to pick up, but one whose
/// trace survives.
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
        // Already `starting`, so both the declaration and the relaunch are
        // no-ops for the machine.
        register(
            &cp,
            "proj-aaaa",
            ResidentState::Starting,
            Some("sess-quiet-relaunch"),
        );
        // And sitting there long enough that reconciliation would examine it,
        // the way a resident waiting on its user genuinely looks.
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

/// Pushes a record's state stamp back past the startup deadline, which is what
/// reconciliation ages by. Dated rather than zeroed: an unset `state_since` is
/// how a registry written before that field existed is recognised, and every
/// load would then re-derive the stamp.
fn age_state(cp: &tunel_cp::testing::TestCp, model_id: &str) {
    let long_ago = now_ms() - 120_000;
    let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    registry.touch_state(model_id, long_ago).unwrap();
    registry.touch_trace(model_id, long_ago).unwrap();
}

// ---------------------------------------------------------------------------
// The strict parse of a signed command, and the record a refusal leaves.
//
// A signed command is read from the bytes the signature covers and from
// nothing else. What used to happen instead is the defect these tests
// describe: a payload missing its target was completed from the frame's own
// unsigned `model_id`, so a signature over "stop something" authorised a kill
// of whatever the envelope happened to name; and a payload missing anything
// else was completed with an empty string or a false flag and carried out
// anyway.
//
// Both processes parse. `tunneld` refuses at the trust boundary, and the
// control plane parses again, because the loopback link between them carries
// no authentication of its own and neither may be the only enforcer. These
// tests drive the control plane's half directly — what it does with a frame
// that reaches it is the only question a second enforcer answers.
//
// All five signed commands are read in one file (`daemon/commands.rs`), so the
// tests for all five are here rather than split by command name.
// ---------------------------------------------------------------------------

/// A launcher that carries nothing out and remembers what it was asked to do,
/// so a refused command can be measured by what the machine did and not only by
/// what it said. Reports every unit gone, so nothing here is undone by a
/// reconciliation pass deciding a record's resident is still alive.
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

/// A bound control plane with a collector on its link — the pair a refusal
/// needs. The record is written by the daemon (`CpBuilder::bind`, never
/// `open`), and read back off the link it was published on rather than out of
/// the outbox it was queued in.
struct Strict {
    cp: Arc<Cp>,
    link: tunel_cp::testing::CollectedLink,
    launcher: Arc<AsksRecorded>,
    registry_path: PathBuf,
    /// The browsable root, so a launch has a real directory to name.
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
    /// Files a running record directly: these tests are about what a command
    /// does when it arrives, not about how a resident comes to be registered.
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

    /// Hands the control plane one frame off the link and waits for whatever
    /// it spawned to finish. The wait is what makes a refusal distinguishable
    /// from a command that simply has not run yet: without it an assertion
    /// that nothing happened passes while the worker is still on its way to
    /// the registry.
    fn arrives(&self, kind: &str, outer_model_id: Option<&str>, payload: &str) {
        tunel_cp::testing::deliver(&self.cp, inbound(kind, outer_model_id, payload)).unwrap();
        assert!(
            tunel_cp::testing::wait_for_inbound_workers(&self.cp),
            "an inbound worker was still running when the assertions were about to be made"
        );
    }

    /// The single refusal this frame left, or a failure naming what did reach
    /// the trace instead.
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

/// The envelope `tunneld` verified, carrying `payload` as the exact bytes a
/// signature covered.
///
/// Written from text rather than built from a `serde_json::Value`, because
/// some of what belongs here is a shape a `Value` would quietly normalise
/// away — a field written twice, or a payload that is not an object at all.
///
/// No signature is reproduced, and the control plane never looks for one: it
/// is handed this envelope over an unauthenticated loopback link, which is
/// precisely why it must read the payload for itself rather than trust that
/// something upstream did.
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

/// The defect itself. A stop whose signed payload omits its target used to be
/// completed from the frame's unsigned outer field, so a signature that named
/// no resident killed whichever one the envelope did — and the envelope is the
/// part of the frame nobody signed.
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

/// The other half of the same property: the target inside the signature is the
/// one that dies, and a different session named on the outside of it is not
/// touched. Deleting the fallback must not leave the outer field winning
/// anywhere.
#[test]
fn a_stop_is_carried_out_against_the_target_inside_the_signature() {
    let s = strict();
    s.running("proj-aaaa");
    s.running("proj-bbbb");

    // Stamped, because this is the one case here that is carried out rather
    // than refused: a payload saying nothing about when it was signed is
    // refused as stale before its target is ever read.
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

/// A field the signer wrote and this server does not know changes the meaning
/// of what was signed: the operator authorised one thing and the server would
/// do another. A signed payload is closed, and the closure has to be reached
/// from here and not only from the type's own tests.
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

/// The frame's `kind` is outside the signature, so a payload signed for one
/// action must not become another by arriving under it. That check already
/// stood; what is new is that the refusal is now an account the operator can
/// read rather than a line in a server log.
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

/// An approval carries authority a resident does not otherwise have, and its
/// target decides which resident receives it. Absent from the signature, it
/// used to be taken from the frame.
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

/// `resume` and `forget` never had the outer fallback, and are the wrong
/// precedent for what an absent target does: they defaulted it to an empty
/// string and ran. The command then reports on a session nobody named, which
/// reads to the operator as an answer about the one they were looking at.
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

/// A flag whose type this server cannot read was read as `false` and the
/// launch went ahead — a process with write authority over a directory,
/// started from a payload nobody signed the meaning of. The same defaulting
/// that empties a target quietly clears a flag.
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

/// A word this server does not have for the stop mode is refused rather than
/// rounded up to the stronger stop. Rounding up sounds safe because both modes
/// kill the harness, and is not: a resident would die on a word nobody could
/// read, and the client that sent it asked for something this server cannot
/// honour.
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

/// An action word this server does not have is recorded as exactly that, and
/// not as a field being the wrong type — the two send whoever reads the trace
/// to different places. The word is put to the action type itself rather than
/// to a second list of the five kept here, which is how two lists come to
/// disagree.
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

/// Bytes that are not a command at all still leave an account. Silence is what
/// the operator got before, and a command that vanishes with nothing said about
/// it is the state the refusal record exists to end.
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

/// The boundary's own refusals arrive as a message rather than as a frame.
/// `tunneld` is a system unit in another trust domain and cannot take this
/// process's registry file lock, so it says what it refused and the control
/// plane writes the record; the refused frame itself is neither carried nor
/// forwarded, because the boundary whose job is stopping a malformed command
/// does not hand it one hop deeper.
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
    // A mark says what happened to a session, not who did it — so the device
    // the link message names does not travel into the record.
    assert!(
        !serde_json::to_string(&refusal).unwrap().contains("d1"),
        "the record named the device that sent the refused command: {refusal}"
    );
}
