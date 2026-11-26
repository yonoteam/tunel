//! Buffered messages from a stopped shim must not restore `Running`.
//! The lifecycle table receives only state and event, so promotion must also
//! compare connection registration time with `state_since`. A connection
//! registered before a `Stopped`, `HandedOff` or `Starting` stamp cannot
//! promote that record. Test both first-message and `session_started` promotion.
//!
//! Fresh connections must still promote records, including recovery after
//! a refused unverified connection set a live resident's record to `Stopped`.

use std::io::{BufRead, BufReader, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use proto::testing::{wait, window};

use tunel_cp::daemon::{Cp, CpConfig, StopMode};
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::ResidentState;

struct FakeTunnel {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    _listener: std::os::unix::net::UnixListener,
}

impl FakeTunnel {
    fn bind() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cp.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        Self {
            _dir: dir,
            path,
            _listener: listener,
        }
    }
}

fn config(t: &FakeTunnel, dir: &std::path::Path) -> CpConfig {
    CpConfig {
        registry_path: dir.join("registry.json"),
        store_dir: dir.join("store"),
        adapter_socket: dir.join("adapter.sock"),
        tunnel_socket: t.path.clone(),
        resident_bin: std::path::PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
        claude_bin: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh").into(),
        codex_bin: "codex".to_string(),
        allowed_tools: Some("Bash".into()),
        heartbeat_ms: 50,
        browse_root: None,
        preview_socket: None,
        // Use standard resident ceilings. These tests do not exercise resource limits.
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    }
}

/// Return fixed stop and liveness outcomes without launching processes.
/// An interrupt relaunches after `Stopped`, whereas `NotFound` confirms absence
/// and leaves the record stopped without relaunch.
struct FakeLauncher {
    liveness: Liveness,
    stop: StopOutcome,
}

impl ResidentLauncher for FakeLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(self.stop.clone())
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        self.liveness.clone()
    }
}

fn shim_connection(socket: &std::path::Path, model_id: &str) -> std::os::unix::net::UnixStream {
    let sock = std::os::unix::net::UnixStream::connect(socket).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_millis(500)))
        .unwrap();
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

/// Wait for routed message delivery to establish that the daemon bound
/// this connection to the resident.
#[track_caller]
fn becomes_the_residents(cp: &Cp, sock: &std::os::unix::net::UnixStream, model_id: &str) {
    let mut reader = BufReader::new(sock.try_clone().unwrap());
    wait(
        "a message to the resident to land on this connection",
        || {
            if tunel_cp::testing::send_to_resident(cp, model_id, "ping").is_err() {
                return Ok(None);
            }
            let mut line = String::new();
            Ok(matches!(reader.read_line(&mut line), Ok(n) if n > 0).then_some(()))
        },
    )
}

#[track_caller]
fn reaches(cp: &Cp, id: &str, state: ResidentState) {
    wait(&format!("the record to read {state:?}"), || {
        Ok((cp.registry_state(id) == Some(state)).then_some(()))
    })
}

/// Observe unchanged state after a stale message, since refusal emits
/// no signal for the test to await.
const REFUSAL_WINDOW: Duration = Duration::from_millis(300);
/// The time allowed for a contender to block on the held registry transaction.
const QUEUE_WINDOW: Duration = Duration::from_millis(200);

struct Stack {
    cp: Arc<Cp>,
    adapter: std::path::PathBuf,
    id: String,
    _tunnel: FakeTunnel,
    _dir: tempfile::TempDir,
}

fn a_served_resident() -> Stack {
    a_served_resident_stopping_with(StopOutcome::NotFound)
}

fn a_served_resident_stopping_with(stop: StopOutcome) -> Stack {
    let tunnel = FakeTunnel::bind();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&tunnel, dir.path());
    let adapter = cfg.adapter_socket.clone();
    let cp = Arc::new(
        Cp::new(
            cfg,
            Arc::new(FakeLauncher {
                liveness: Liveness::Gone,
                stop,
            }),
        )
        .unwrap(),
    );
    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    Stack {
        cp,
        adapter,
        id,
        _tunnel: tunnel,
        _dir: dir,
    }
}

fn say(sock: &std::os::unix::net::UnixStream, line: serde_json::Value) {
    let mut w = sock.try_clone().unwrap();
    writeln!(w, "{line}").unwrap();
    w.flush().unwrap();
}

fn a_trace(model_id: &str) -> serde_json::Value {
    serde_json::json!({ "op": "trace", "model_id": model_id, "record": { "type": "assistant" } })
}

fn a_session_started(model_id: &str) -> serde_json::Value {
    serde_json::json!({ "op": "session_started", "model_id": model_id, "session_id": "sess" })
}

/// Register the resumable session and running state atomically. Otherwise
/// an interrupt between those writes could find no session and stop without
/// the requested relaunch.
#[test]
fn session_started_records_the_session_and_running_state_atomically() {
    let stack = a_served_resident();
    let (cp, id) = (&stack.cp, &stack.id);
    let shim = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &shim, id);

    let (events_tx, events_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    tunel_cp::testing::set_grant_gate_hook(
        cp,
        Arc::new(move |point| {
            if matches!(
                point,
                "session-started-before-atomic-registration" | "session-authority-registered"
            ) {
                events_tx.send(point).unwrap();
            }
            if point == "session-started-before-atomic-registration" {
                release_rx.lock().unwrap().recv().unwrap();
            }
        }),
    );

    say(&shim, a_session_started(id));
    assert_eq!(
        events_rx.recv().unwrap(),
        "session-started-before-atomic-registration"
    );
    let before = cp.record(id).expect("the record before registration");
    assert_eq!(before.state, ResidentState::Starting);
    assert_eq!(before.session_id, None);

    release_tx.send(()).unwrap();
    assert_eq!(events_rx.recv().unwrap(), "session-authority-registered");
    let after = cp.record(id).expect("the record after registration");
    assert_eq!(after.state, ResidentState::Running);
    assert_eq!(after.session_id.as_deref(), Some("sess"));
}

/// The initial harness message already exercised serve-loop promotion.
/// A later `session_started` isolates the remaining promotion path.
#[test]
fn a_message_from_a_connection_older_than_the_stop_is_not_believed() {
    let stack = a_served_resident();
    let (cp, id) = (&stack.cp, &stack.id);

    let first = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &first, id);
    say(&first, a_trace(id));
    reaches(cp, id, ResidentState::Running);

    cp.stop_resident(id, StopMode::Stop).unwrap();
    reaches(cp, id, ResidentState::Stopped);

    // Model a message buffered before the process was killed.
    say(&first, a_session_started(id));
    window(
        REFUSAL_WINDOW,
        "a stale message would have moved the record by now",
    );
    assert_eq!(
        cp.registry_state(id),
        Some(ResidentState::Stopped),
        "a message from the connection the stop killed undid the stop"
    );

    // A connection registered after the stop must still promote the record.
    // Otherwise blocking stale messages would also prevent live recovery.
    let second = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &second, id);
    say(&second, a_session_started(id));
    reaches(cp, id, ResidentState::Running);
}

/// After `hello` binds the connection, stop before its first harness
/// message. A trace then tests first-message promotion without entering
/// the `session_started` handler.
#[test]
fn a_first_message_from_a_connection_older_than_the_stop_does_not_promote_it() {
    let stack = a_served_resident();
    let (cp, id) = (&stack.cp, &stack.id);

    let first = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &first, id);
    assert_eq!(
        cp.registry_state(id),
        Some(ResidentState::Starting),
        "`hello` is not a harness speaking, so this test would prove nothing"
    );

    cp.stop_resident(id, StopMode::Stop).unwrap();
    reaches(cp, id, ResidentState::Stopped);

    say(&first, a_trace(id));
    window(
        REFUSAL_WINDOW,
        "a stale message would have moved the record by now",
    );
    assert_eq!(
        cp.registry_state(id),
        Some(ResidentState::Stopped),
        "a first message from the connection the stop killed undid the stop"
    );

    let second = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &second, id);
    say(&second, a_trace(id));
    reaches(cp, id, ResidentState::Running);
}

/// The test blocks both stop and message processing on a held registry
/// transaction, starting the stop first. Mutex acquisition order is
/// unspecified, so the test asserts the invariant for either order: a confirmed
/// kill leaves `Stopped`.
#[test]
fn a_late_message_that_reaches_the_registry_behind_the_kill_is_still_not_believed() {
    let stack = a_served_resident();
    let (cp, id) = (&stack.cp, &stack.id);

    let first = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &first, id);
    say(&first, a_trace(id));
    reaches(cp, id, ResidentState::Running);

    let held = tunel_cp::testing::hold_registry_lock(cp);

    let stopper = {
        let cp = cp.clone();
        let id = id.clone();
        std::thread::spawn(move || cp.stop_resident(&id, StopMode::Stop))
    };
    window(QUEUE_WINDOW, "the stop parks on the held transaction");

    // Submit a session announcement while the stop is blocked and the
    // record still reports `Running`.
    say(&first, a_session_started(id));
    window(QUEUE_WINDOW, "the late message parks behind the stop");

    drop(held);
    stopper.join().unwrap().unwrap();
    window(
        REFUSAL_WINDOW,
        "a stale message would have moved the record by now",
    );
    assert_eq!(
        cp.registry_state(id),
        Some(ResidentState::Stopped),
        "a message that reached the registry behind the kill undid it"
    );
}

/// An interrupt stamps `Starting` before killing and relaunching. The old
/// connection predates that stamp and must not promote the replacement.
/// Neither `Starting` nor its cleared reason distinguishes a fresh launch
/// from a restart. Connection registration time supplies that distinction.
/// Fresh-launch promotion is already a prerequisite of
/// `a_message_from_a_connection_older_than_the_stop_is_not_believed`.
#[test]
fn a_message_from_the_connection_an_interrupt_killed_does_not_promote_the_relaunch() {
    // Use `Stopped` to trigger relaunch. The fixture's default `NotFound`
    // would settle stopped instead and never exercise `Starting` promotion.
    let stack = a_served_resident_stopping_with(StopOutcome::Stopped);
    let (cp, id) = (&stack.cp, &stack.id);

    let first = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &first, id);
    say(&first, a_session_started(id));
    wait(
        "the running resident to carry its resumable session",
        || {
            let record = cp.record(id);
            Ok(record
                .is_some_and(|record| {
                    record.state == ResidentState::Running
                        && record.session_id.as_deref() == Some("sess")
                })
                .then_some(()))
        },
    );

    cp.stop_resident(id, StopMode::Interrupt).unwrap();
    reaches(cp, id, ResidentState::Starting);

    let record = cp.record(id).expect("the record");
    assert_eq!(
        record.reason, None,
        "a restarted `starting` carries no reason, so nothing tells it from a \
         fresh launch's — the sentence this test's doc comment rests on"
    );

    // Use `session_started` because a later trace cannot repeat the first
    // message's promotion. Keep the old connection registered so the timestamp
    // check, rather than connection replacement, prevents its promotion.
    say(&first, a_session_started(id));
    window(
        REFUSAL_WINDOW,
        "a stale message would have moved the record by now",
    );
    assert_eq!(
        cp.registry_state(id),
        Some(ResidentState::Starting),
        "a message from the connection the interrupt killed promoted the relaunch"
    );

    // The replacement connection must promote `Starting` to `Running`
    // so the stale-message check does not prevent successful relaunch.
    let second = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &second, id);
    say(&second, a_session_started(id));
    reaches(cp, id, ResidentState::Running);
}
