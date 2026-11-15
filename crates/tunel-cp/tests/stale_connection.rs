//! A message read from a connection older than the record's current state.
//!
//! The defect these pin is a stop that comes undone. A resident is killed
//! mid-turn, the kill is confirmed, `stopped` is written — and then a message
//! the dead process had already buffered arrives on its socket, is read as
//! positive liveness, and lifts the record back to `running`. The operator
//! watched the stop land and the session is on the map as alive.
//!
//! The lifecycle table cannot answer this: it is handed an event and a state
//! and never learns which connection the event came from. The rule is
//! `Cp::promote_if_fresh` — a connection that registered before the record's
//! current state was written cannot promote a `stopped`, `handed-off` or
//! `starting` record — and these are its instrument. There are two promotion
//! sites, the serve loop's first-message promotion and the `session_started`
//! arm of `on_shim_message`, and each has its own test here because each could
//! be left behind on its own.
//!
//! The other half of the property is that the rule must not trade one lie for
//! another: a shim whose connection was refused before its model could be
//! verified writes `stopped` over a live resident, and its reconnect is the
//! only thing that rescues it. Every test below asserts the recovery too.

use std::io::{BufRead, BufReader, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use proto::testing::{wait, window};

use tunel_cp::daemon::{Cp, CpConfig, StopMode};
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::ResidentState;

// -- Copied from `tests/daemon.rs`, which owns the originals ---------------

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
        // The shipped ceilings. A test that means to drive one names it for
        // itself; nothing here is about what a resident may take.
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    }
}

/// Launches nothing, answers one fixed liveness, and reports one fixed stop
/// outcome.
///
/// The outcome matters more than it looks: `NotFound` is a confirmed kill with
/// nothing to bring back, so an interrupt through it settles the record
/// `stopped` and never relaunches. Only `Stopped` reaches the relaunch, which
/// is the arm one test below is about.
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

/// Waits until a message sent to `model_id` lands on this connection, which is
/// how a test can tell the daemon has finished binding it.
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

/// How long a stale message is given to (wrongly) move the record before the
/// test reads it: there is no signal for a message the daemon refused.
const REFUSAL_WINDOW: Duration = Duration::from_millis(300);
/// Long enough for a thread to park on the held registry transaction.
const QUEUE_WINDOW: Duration = Duration::from_millis(200);

// -- The fixture these tests share ----------------------------------------

/// A served control plane with one registered resident and nothing running.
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

// -- The tests -------------------------------------------------------------

/// A session announcement is one fact: the harness is running *and* the
/// session it can resume is known. Publishing those in separate registry
/// transactions lets an interrupt land between them and turn a requested
/// restart into a stop because it sees no session to relaunch.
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

/// The `session_started` arm of `on_shim_message`. The connection has already
/// promoted the record once, so the serve loop's first-message promotion is
/// spent and this is the only site left that can move the record.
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

    // What the killed process had already buffered.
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

    // And the other half: a connection that registered *after* the stop is a
    // live process, and is believed. Without this the rule would have traded a
    // stop that comes undone for a live resident recorded dead.
    let second = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &second, id);
    say(&second, a_session_started(id));
    reaches(cp, id, ResidentState::Running);
}

/// The serve loop's own promotion, which runs on a connection's first message
/// of any kind before `on_shim_message` sees it. Nothing here ever reaches the
/// `session_started` arm: the connection is stopped out from under it while it
/// has still said nothing but `hello`.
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

/// The interleaving that actually happens, rather than the tidy one above.
///
/// The reader is not late by 300 ms; it is parked on the registry lock the
/// stop is holding, and lands the instant the stop releases it. Both writers
/// are queued behind a transaction held open, the stop first, so the order
/// they arrive in is the one the defect needs. Rust's `Mutex` promises no
/// queueing order, so the assertion is the property rather than the
/// interleaving: whichever of the two lands first, a confirmed kill leaves the
/// record `stopped`.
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

    // Queued behind the stop, reading a record that still says `running`.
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

/// A restarted `starting`, which nothing on the record tells from a freshly
/// launched one.
///
/// `stop --interrupt` declares a restart, kills, and relaunches, leaving the
/// record `starting` for the new harness to promote. The old process's
/// buffered message is stale by exactly the same measure as a stop's — it
/// registered before `starting` was stamped — and the two cases cannot be told
/// apart by reading the record: `apply` clears `reason` on every state write
/// and `RestartDeclared` carries none, so a restarted `starting` and a freshly
/// launched one are byte-identical. The registration time is what separates
/// them, and it is not on the record at all.
///
/// The counterpart — a *fresh* launch's first message still promoting out of
/// `starting` — is not repeated here: it is what
/// `a_message_from_a_connection_older_than_the_stop_is_not_believed` opens
/// with, where a connection made after `start_resident` stamped the record
/// speaks once and the record goes `running`. If guarding `starting` had cost
/// the first promotion, that test could not reach its own subject.
#[test]
fn a_message_from_the_connection_an_interrupt_killed_does_not_promote_the_relaunch() {
    // A confirmed kill with something to bring back: only that outcome reaches
    // the relaunch, and the relaunch is what leaves the record `starting`.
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

    // A reported session is what makes this a restart rather than a stop.
    cp.stop_resident(id, StopMode::Interrupt).unwrap();
    reaches(cp, id, ResidentState::Starting);

    let record = cp.record(id).expect("the record");
    assert_eq!(
        record.reason, None,
        "a restarted `starting` carries no reason, so nothing tells it from a \
         fresh launch's — the sentence this test's doc comment rests on"
    );

    // `session_started`, not a trace: a trace record promotes nothing, and this
    // connection has already spent the serve loop's one first-message
    // promotion, so the `on_shim_message` arm is the only site left. It is
    // still the registered connection at this point, so what refuses it is the
    // stamp comparison and not a replacement having taken its place.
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

    // And the relaunched harness, whose connection registered after the restart
    // was declared, is believed — or the rule would have traded a stop that
    // comes undone for a resident that can never leave `starting`.
    let second = shim_connection(&stack.adapter, id);
    becomes_the_residents(cp, &second, id);
    say(&second, a_session_started(id));
    reaches(cp, id, ResidentState::Running);
}
