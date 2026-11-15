use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use proto::frame::now_ms;
use proto::payload::{NativeCapabilities, NativeExecutionScope, NativeState};
use proto::testing::{wait, wait_past, PROCESS_START, WAIT};
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::native::{NativeBindingRecord, NativeKey, NativeStore};
use tunel_cp::registry::{
    NativeAdmission, NativeObservation, Registry, ResidentRecord, ResidentState,
};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::scratch_dir;

struct ConfirmsOwnerStop {
    stop_calls: AtomicUsize,
    liveness: Mutex<Liveness>,
}

impl Default for ConfirmsOwnerStop {
    fn default() -> Self {
        Self {
            stop_calls: AtomicUsize::new(0),
            liveness: Mutex::new(Liveness::Gone),
        }
    }
}

impl ConfirmsOwnerStop {
    fn set_liveness(&self, liveness: Liveness) {
        *self.liveness.lock().expect("launcher liveness") = liveness;
    }
}

impl ResidentLauncher for ConfirmsOwnerStop {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        panic!("owner-native lifecycle tests must not launch a process")
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        Ok(StopOutcome::Stopped)
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        self.liveness.lock().expect("launcher liveness").clone()
    }
}

struct Fixture {
    _scratch: tempfile::TempDir,
    cfg: CpConfig,
    launcher: Arc<ConfirmsOwnerStop>,
    cp: Arc<Cp>,
    owner_id: String,
    children: Vec<(String, NativeKey, NativeExecutionScope)>,
}

struct FixtureParts {
    _scratch: tempfile::TempDir,
    cfg: CpConfig,
    cp: Arc<Cp>,
    owner_id: String,
    children: Vec<(String, NativeKey, NativeExecutionScope)>,
}

fn fixture() -> Fixture {
    let launcher = Arc::new(ConfirmsOwnerStop::default());
    let parts = fixture_with_launcher(|_| launcher.clone());
    Fixture {
        _scratch: parts._scratch,
        cfg: parts.cfg,
        launcher,
        cp: parts.cp,
        owner_id: parts.owner_id,
        children: parts.children,
    }
}

fn fixture_with_launcher(
    make_launcher: impl FnOnce(&CpConfig) -> Arc<dyn ResidentLauncher>,
) -> FixtureParts {
    let scratch = scratch_dir("native-owner-lifecycle-");
    let mut cfg = tunel_cp::testing::CpBuilder::new(scratch.path()).config();
    cfg.adapter_socket = scratch
        .path()
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .join("adapter.sock");
    cfg.tunnel_socket = scratch
        .path()
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .join("tunnel.sock");
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("sentinel.txt"), "owner survives").unwrap();

    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let owner_id = registry
        .reserve(&workspace, |id| ResidentRecord {
            model_id: id.to_owned(),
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
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();

    let capabilities = NativeCapabilities {
        cooperative_cancel: true,
        ..NativeCapabilities::default()
    };
    let native = NativeStore::open(&cfg.store_dir).unwrap();
    let mut children = Vec::new();
    for (native_agent_id, scope, state) in [
        (
            "owner-unit-child",
            NativeExecutionScope::OwnerUnit,
            NativeState::Running,
        ),
        (
            "remote-child",
            NativeExecutionScope::Remote,
            NativeState::Running,
        ),
        (
            "unknown-child",
            NativeExecutionScope::Unknown,
            NativeState::Running,
        ),
        (
            "unknown-state-child",
            NativeExecutionScope::OwnerUnit,
            NativeState::Unknown,
        ),
    ] {
        let key = NativeKey {
            execution_owner_id: owner_id.clone(),
            harness_session_id: "owner-session".into(),
            native_agent_id: native_agent_id.into(),
        };
        native
            .bind(key.clone(), 1, scope, state, capabilities, now_ms())
            .unwrap();
        let (child_id, _) = registry
            .adopt_native(
                key.clone(),
                NativeObservation {
                    scope,
                    state,
                    capabilities,
                    display_name_hint: Some(native_agent_id.into()),
                    reported_cwd: None,
                    new_activation: false,
                },
                |_| NativeAdmission::Allowed,
            )
            .unwrap();
        children.push((child_id, key, scope));
    }
    drop(native);
    drop(registry);
    let launcher = make_launcher(&cfg);
    let cp = Arc::new(Cp::new(cfg.clone(), launcher).unwrap());

    FixtureParts {
        _scratch: scratch,
        cfg,
        cp,
        owner_id,
        children,
    }
}

fn persisted_native(fixture: &Fixture, key: &NativeKey) -> NativeBindingRecord {
    let raw: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.cfg.store_dir.join("control/native.json")).unwrap(),
    )
    .unwrap();
    serde_json::from_value(raw["records"][key.stable_id()].clone()).unwrap()
}

fn assert_child_states(fixture: &Fixture, expected: &[(NativeExecutionScope, NativeState)]) {
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    for ((child_id, key, scope), (wanted_scope, expected_state)) in
        fixture.children.iter().zip(expected.iter())
    {
        assert_eq!(scope, wanted_scope);
        assert_eq!(
            registry.get(child_id).unwrap().execution.native_state,
            Some(*expected_state),
            "Registry projection for {scope:?} child"
        );
        let native = persisted_native(fixture, key);
        assert_eq!(
            native.state, *expected_state,
            "NativeStore for {scope:?} child"
        );
        assert!(
            native.cancel_operation.is_none(),
            "owner outcome must clear pending cancellation for {scope:?} child"
        );
    }
}

fn start_live_adapter(cp: &Arc<Cp>) -> JoinHandle<()> {
    let cp = cp.clone();
    thread::spawn(move || tunel_cp::testing::serve_adapter(cp).unwrap())
}

fn connect_authenticated_shim(cp: &Arc<Cp>, cfg: &CpConfig, model_id: &str) -> UnixStream {
    let previous_epoch = tunel_cp::testing::shim_epoch(cp, model_id);
    let mut stream = UnixStream::connect(&cfg.adapter_socket).unwrap();
    let hello = tunel_cp::adapter::ShimToCp::Hello {
        model_id: model_id.to_owned(),
    };
    serde_json::to_writer(&mut stream, &hello).unwrap();
    stream.write_all(b"\n").unwrap();
    stream.flush().unwrap();
    wait("the authenticated shim to bind", || {
        let epoch = tunel_cp::testing::shim_epoch(cp, model_id);
        Ok(epoch
            .filter(|&epoch| Some(epoch) != previous_epoch)
            .map(drop))
    });
    stream
}

fn send_authenticated_shim_message(stream: &mut UnixStream, message: &tunel_cp::adapter::ShimToCp) {
    serde_json::to_writer(&mut *stream, message).unwrap();
    stream.write_all(b"\n").unwrap();
    stream.flush().unwrap();
}

/// What the daemon says when another holds the singleton lock.
const ALREADY_OWNS: &str = "another tunel-cp daemon already owns";

/// Builds the control plane that replaces one just dropped on the same state
/// directory. The old singleton lock can outlive its daemon for an instant —
/// a process forked while it was held keeps the descriptor until it execs — so
/// the refusal naming it means "not yet", and any other error is a failure.
#[track_caller]
fn rebind<T>(mut bind: impl FnMut() -> anyhow::Result<T>) -> T {
    wait(
        "the previous control plane to release its singleton",
        || match bind() {
            Ok(cp) => Ok(Some(cp)),
            Err(e) if e.to_string().contains(ALREADY_OWNS) => Ok(None),
            Err(e) => Err(format!("{e:#}")),
        },
    )
}

/// The owner's record as it is now, read without holding the registry.
fn owner_now(fixture: &Fixture) -> ResidentRecord {
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    registry.get(&fixture.owner_id).unwrap().clone()
}

fn stop_live_adapter(cp: &Cp, adapter: JoinHandle<()>) {
    tunel_cp::testing::shutdown(cp);
    adapter
        .join()
        .expect("adapter accept loop exits after shutdown");
}

fn set_owner_stamp_to_past(fixture: &Fixture) {
    let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let mut owner = registry.get(&fixture.owner_id).unwrap().clone();
    owner.state_since = 0;
    registry.insert(owner).unwrap();
}

fn set_owner_starting(fixture: &Fixture) {
    let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let mut owner = registry.get(&fixture.owner_id).unwrap().clone();
    owner.state = ResidentState::Starting;
    owner.state_since = 0;
    owner.reason = None;
    registry.insert(owner).unwrap();
}

fn prepare_hard_stop_intent(fixture: &Fixture) -> tunel_cp::registry::OwnerHardStopIntent {
    let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let owner = registry.get(&fixture.owner_id).unwrap().clone();
    registry
        .prepare_owner_hard_stop_intent(&fixture.owner_id, owner.state, owner.state_since)
        .unwrap()
}

fn spawn_hard_stop_crash_worker(
    fixture: &Fixture,
    name: &str,
) -> (std::process::Child, UnixListener) {
    spawn_hard_stop_worker(fixture, name, "confirmed")
}

fn spawn_hard_stop_intent_worker(
    fixture: &Fixture,
    name: &str,
) -> (std::process::Child, UnixListener) {
    spawn_hard_stop_worker(fixture, name, "intent")
}

fn spawn_hard_stop_worker(
    fixture: &Fixture,
    name: &str,
    barrier_point: &str,
) -> (std::process::Child, UnixListener) {
    let root = fixture.cfg.store_dir.parent().unwrap();
    let short_root = root
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .to_path_buf();
    let ack_path = short_root.join(format!("hard-stop-{name}.sock"));
    let listener = UnixListener::bind(&ack_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("hard_stop_crash_child")
        .arg("--nocapture")
        .env("OWNER_STOP_ROOT", &short_root)
        .env("OWNER_STOP_ACK", &ack_path)
        .env("OWNER_STOP_ID", &fixture.owner_id)
        .env("OWNER_STOP_OPEN", "1")
        .env("OWNER_STOP_BARRIER", barrier_point)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    (child, listener)
}

fn release_and_wait_hard_stop_worker(child: std::process::Child, mut barrier: UnixStream) {
    barrier.write_all(b"x").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "hard-stop worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[track_caller]
fn wait_for_hard_stop_confirmation(
    child: &mut std::process::Child,
    listener: &UnixListener,
) -> UnixStream {
    let what = "the hard-stop worker to reach its launcher barrier";
    let mut barrier = wait_past(PROCESS_START, what, || match listener.accept() {
        Ok((barrier, _)) => Ok(Some(barrier)),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            let Some(status) = child.try_wait().map_err(|e| e.to_string())? else {
                return Ok(None);
            };
            let mut output = String::new();
            let _ = child.stderr.take().unwrap().read_to_string(&mut output);
            Err(format!("the worker exited first ({status}): {output}"))
        }
        Err(error) => Err(format!("accepting the barrier failed: {error}")),
    });
    barrier.set_read_timeout(Some(WAIT)).unwrap();
    let mut confirmed = [0; 9];
    barrier.read_exact(&mut confirmed).unwrap();
    assert_eq!(&confirmed, b"confirmed");
    barrier
}

fn write_crash_shim_cancellation_debts(fixture: &Fixture) -> UnixStream {
    let owner_socket = tunel_cp::testing::connect_shim(&fixture.cp, &fixture.owner_id);
    for (index, nonce) in [
        "eof-owner-cancel",
        "eof-remote-cancel",
        "eof-unknown-cancel",
    ]
    .into_iter()
    .enumerate()
    {
        let child_id = &fixture.children[index].0;
        assert_eq!(
            tunel_cp::testing::cancel_native_with_fault(
                &fixture.cp,
                child_id,
                1,
                nonce,
                tunel_cp::testing::CancelNativeTestFault::AfterWriteEntered,
            )
            .unwrap(),
            "pending"
        );
    }
    owner_socket
}

fn assert_cancel_ack_results(fixture: &Fixture, expected: &[(&str, &str)]) {
    let frames = TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter(|frame| frame.kind == proto::payload::CANCEL_NATIVE_ACK)
        .collect::<Vec<_>>();
    let mut results = frames
        .iter()
        .map(|frame| {
            let body = frame.body.as_ref().unwrap();
            (
                body["nonce"].as_str().unwrap().to_owned(),
                body["native_generation"].as_u64().unwrap(),
                body["result"].as_str().unwrap().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    let mut wanted = expected
        .iter()
        .map(|(nonce, result)| ((*nonce).to_owned(), 1, (*result).to_owned()))
        .collect::<Vec<_>>();
    results.sort();
    wanted.sort();
    assert_eq!(results, wanted);
}

fn write_pending_cancellation_debts(fixture: &Fixture, prefix: &str) -> UnixStream {
    let owner_socket = tunel_cp::testing::connect_shim(&fixture.cp, &fixture.owner_id);
    for (index, suffix) in ["owner", "remote", "unknown"].into_iter().enumerate() {
        assert_eq!(
            tunel_cp::testing::cancel_native_with_fault(
                &fixture.cp,
                &fixture.children[index].0,
                1,
                &format!("{prefix}-{suffix}"),
                tunel_cp::testing::CancelNativeTestFault::AfterWriteEntered,
            )
            .unwrap(),
            "pending"
        );
    }
    owner_socket
}

fn assert_owner_intent_and_cancel_debts_unchanged(
    fixture: &Fixture,
    expected_state: ResidentState,
    expected_state_since: u64,
    expected_intent: Option<&tunel_cp::registry::OwnerHardStopIntent>,
) {
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let owner = registry.get(&fixture.owner_id).unwrap();
    assert_eq!(owner.state, expected_state);
    assert_eq!(owner.state_since, expected_state_since);
    assert_eq!(
        owner.execution.owner_hard_stop_intent.as_ref(),
        expected_intent
    );
    for (index, (child_id, key, scope)) in fixture.children.iter().enumerate() {
        let child = registry.get(child_id).unwrap();
        assert_eq!(
            child.execution.native_state,
            Some(if index == 3 {
                NativeState::Unknown
            } else {
                NativeState::Cancelling
            }),
            "Unknown intent evidence must preserve {scope:?} child projection"
        );
        assert!(child.execution.owner_native_lifecycle_debt.is_none());
        let native = persisted_native(fixture, key);
        assert_eq!(
            native.state,
            if index == 3 {
                NativeState::Unknown
            } else {
                NativeState::Cancelling
            }
        );
        if index < 3 {
            assert_eq!(
                native
                    .cancel_operation
                    .as_ref()
                    .map(|operation| operation.phase),
                Some(tunel_cp::native::NativeCancelPhase::WriteMayHaveStarted),
                "a non-Gone decision must not settle {scope:?} cancellation"
            );
            assert!(native.cancel_settlement.is_none());
        }
    }
    assert_cancel_ack_results(fixture, &[]);
}

fn assert_operator_hard_stop_result(fixture: &Fixture, nonces: [&str; 3]) {
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let owner = registry.get(&fixture.owner_id).unwrap();
    assert_eq!(owner.state, ResidentState::Stopped);
    assert!(owner.execution.owner_hard_stop_intent.is_none());
    for (index, (child_id, _, scope)) in fixture.children.iter().enumerate() {
        assert_eq!(
            registry.get(child_id).unwrap().execution.native_state,
            Some(if *scope == NativeExecutionScope::OwnerUnit {
                NativeState::Cancelled
            } else {
                NativeState::Detached
            }),
            "Gone intent evidence must settle {scope:?} as an operator Stop"
        );
        assert!(registry
            .get(child_id)
            .unwrap()
            .execution
            .owner_native_lifecycle_debt
            .is_none());
        if index < 3 {
            assert!(persisted_native(fixture, &fixture.children[index].1)
                .cancel_operation
                .is_none());
        }
    }
    assert_cancel_ack_results(
        fixture,
        &[
            (nonces[0], "owner-stopped"),
            (nonces[1], "unknown"),
            (nonces[2], "unknown"),
        ],
    );
}

fn assert_ordinary_owner_failure_result(fixture: &Fixture, nonces: [&str; 3]) {
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let owner = registry.get(&fixture.owner_id).unwrap();
    assert_eq!(owner.state, ResidentState::Stopped);
    assert!(owner.execution.owner_hard_stop_intent.is_none());
    for (child_id, _, scope) in &fixture.children {
        assert_eq!(
            registry.get(child_id).unwrap().execution.native_state,
            Some(if *scope == NativeExecutionScope::OwnerUnit {
                NativeState::Failed
            } else {
                NativeState::Detached
            }),
            "ordinary owner death must not be upgraded to operator cancellation"
        );
        assert!(registry
            .get(child_id)
            .unwrap()
            .execution
            .owner_native_lifecycle_debt
            .is_none());
    }
    drop(registry);
    assert_cancel_ack_results(
        fixture,
        &[
            (nonces[0], "owner-failed"),
            (nonces[1], "unknown"),
            (nonces[2], "unknown"),
        ],
    );
}

fn eof_completion_receiver(cp: &Cp) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    tunel_cp::testing::after_lost_resident_complete(
        cp,
        Arc::new(move |model_id| {
            let _ = tx.send(model_id.to_owned());
        }),
    );
    rx
}

fn collect_eof_control_output(fixture: &Fixture) -> tunel_cp::testing::CollectedLink {
    let listener = UnixListener::bind(&fixture.cfg.tunnel_socket).unwrap();
    tunel_cp::testing::collect(fixture.cp.clone(), listener)
}

fn add_pending_eof_approval(fixture: &Fixture, request_id: &str) {
    tunel_cp::testing::on_approval_requested(
        &fixture.cp,
        fixture.owner_id.clone(),
        tunel_cp::approval::ApprovalRequest {
            request_id: request_id.to_owned(),
            tool_use_id: Some(format!("tool-{request_id}")),
            tool_name: "Bash".into(),
            display_name: "Bash".into(),
            description: Some("Waiting on the phone".into()),
            reason: Some("test fixture".into()),
            card: tunel_cp::approval::ApprovalCard::Permission {
                input: serde_json::json!({ "command": "echo waiting" }),
            },
            suggestions: Vec::new(),
            input: serde_json::json!({ "command": "echo waiting" }),
        },
    )
    .unwrap();
    assert_pending_eof_approval(fixture, request_id, true);
}

fn assert_pending_eof_approval(fixture: &Fixture, request_id: &str, expected: bool) {
    let in_memory = tunel_cp::testing::pending_approval_counts(&fixture.cp);
    assert_eq!(
        in_memory.get(&fixture.owner_id).copied().unwrap_or(0),
        usize::from(expected),
        "live daemon pending approval map"
    );
    let durable = tunel_cp::testing::pending_on_disk(&fixture.cfg.registry_path);
    assert_eq!(
        durable.contains(&(fixture.owner_id.clone(), request_id.to_owned())),
        expected,
        "durable pending approval mirror"
    );
}

fn assert_null_exit_published_once(
    cp: &Cp,
    link: &tunel_cp::testing::CollectedLink,
    owner_id: &str,
) {
    let body = serde_json::json!({ "model_id": owner_id, "code": serde_json::Value::Null });
    let exits = link
        .bodies(proto::payload::RESIDENT_EXITED)
        .into_iter()
        .filter(|published| published == &body)
        .count();
    assert_eq!(
        exits, 1,
        "eligible EOF must publish exactly one null-code exit"
    );
    let pushes = || {
        link.notifications()
            .into_iter()
            .filter(|(kind, model)| {
                kind == proto::payload::RESIDENT_EXITED && model.as_deref() == Some(owner_id)
            })
            .count()
    };
    // The push rides the `stopped` mark, which the daemon writes in the drain
    // that follows the close handler, so it can land a moment after the handler
    // reports itself finished. Wait for it, bounded.
    wait("the null-code exit push", || {
        Ok((pushes() > 0).then_some(()))
    });
    assert_eq!(
        pushes(),
        1,
        "eligible EOF must notify exactly once for the null-code exit"
    );
    // And it stays one: a further drain finds nothing owed to push again. The
    // drain runs here, and `notifications` waits for whatever it queued.
    tunel_cp::testing::drain_marks_once(cp);
    assert_eq!(
        pushes(),
        1,
        "a later drain pushed the null-code exit a second time"
    );
}

fn assert_null_exit_published_without_push(
    link: &tunel_cp::testing::CollectedLink,
    owner_id: &str,
) {
    let body = serde_json::json!({ "model_id": owner_id, "code": serde_json::Value::Null });
    assert_eq!(
        link.bodies(proto::payload::RESIDENT_EXITED)
            .into_iter()
            .filter(|published| published == &body)
            .count(),
        1,
        "EOF publishes its null-code exit before the unit is confirmed"
    );
    assert!(
        link.notifications()
            .iter()
            .all(|(kind, _)| kind != proto::payload::RESIDENT_EXITED),
        "EOF pushed an exit before the unit was confirmed gone: {:?}",
        link.notifications()
    );
}

fn assert_no_false_eof_approval_expiry(
    fixture: &Fixture,
    link: &tunel_cp::testing::CollectedLink,
    request_id: &str,
) {
    assert_pending_eof_approval(fixture, request_id, false);
    tunel_cp::testing::age_pending_approvals(
        &fixture.cp,
        tunel_cp::daemon::APPROVAL_EXPIRY + Duration::from_secs(1),
    );
    tunel_cp::testing::sweep_expired_approvals(&fixture.cp);
    assert_pending_eof_approval(fixture, request_id, false);
    assert!(
        !link.records("approval_resolved").iter().any(|record| {
            record.get("request_id").and_then(serde_json::Value::as_str) == Some(request_id)
                && record.get("outcome").and_then(serde_json::Value::as_str) == Some("expired")
        }),
        "an EOF-dropped card must not later produce a false expiry outcome"
    );
}

#[test]
fn hard_stop_crash_child() {
    let Ok(root) = std::env::var("OWNER_STOP_ROOT") else {
        return;
    };
    let ack_path = std::env::var("OWNER_STOP_ACK").unwrap();
    let owner_id = std::env::var("OWNER_STOP_ID").unwrap();
    let launcher = Arc::new(ConfirmsOwnerStop::default());
    let builder = tunel_cp::testing::CpBuilder::new(Path::new(&root)).launcher(launcher);
    let cp = if std::env::var_os("OWNER_STOP_OPEN").is_some() {
        builder.open()
    } else {
        // The parent dropped its control plane on this directory just before.
        rebind(|| builder.try_bind())
    };
    let barrier_hook: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |_| {
        let mut barrier = UnixStream::connect(&ack_path).unwrap();
        barrier.write_all(b"confirmed").unwrap();
        let mut release = [0; 1];
        let _ = barrier.read(&mut release);
    });
    if std::env::var("OWNER_STOP_BARRIER").as_deref() == Ok("intent") {
        tunel_cp::testing::after_hard_stop_intent_persisted(&cp, barrier_hook);
    } else {
        tunel_cp::testing::after_hard_stop_launcher_confirmed(&cp, barrier_hook);
    }
    cp.stop_resident(&owner_id, tunel_cp::daemon::StopMode::Stop)
        .unwrap();
}

#[test]
fn one_shot_hard_stop_intent_recovers_exact_owner_and_native_debts_after_process_death() {
    let fixture = fixture();
    let owner_id = fixture.owner_id.clone();
    let cfg = fixture.cfg.clone();
    {
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        let mut owner = registry.get(&owner_id).unwrap().clone();
        owner.state_since = 0;
        registry.insert(owner).unwrap();
    }
    let root = cfg.store_dir.parent().unwrap().to_path_buf();
    let short_root = root
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .to_path_buf();
    let ack_path = short_root.join("hard-stop-confirmed.sock");
    let listener = UnixListener::bind(&ack_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    drop(fixture.cp);

    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("hard_stop_crash_child")
        .arg("--nocapture")
        .env("OWNER_STOP_ROOT", &short_root)
        .env("OWNER_STOP_ACK", &ack_path)
        .env("OWNER_STOP_ID", &owner_id)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _barrier = wait_for_hard_stop_confirmation(&mut child, &listener);

    let pending_intent = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .get(&owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .clone();
    let _ = child.kill();
    let _output = child.wait_with_output().unwrap();
    let intent =
        pending_intent.expect("hard Stop intent is durable before confirmed launcher return");
    assert_eq!(intent.state, ResidentState::Running);
    assert_eq!(intent.state_since, 0);

    let launcher = Arc::new(ConfirmsOwnerStop::default());
    let recovery = Arc::new(rebind(|| Cp::new(cfg.clone(), launcher.clone())));
    let recovered = Registry::load_or_create(&cfg.registry_path).unwrap();
    let owner = recovered.get(&owner_id).unwrap();
    assert_eq!(owner.state, ResidentState::Stopped);
    assert!(owner.execution.owner_hard_stop_intent.is_none());
    for (child_id, _key, scope) in &fixture.children {
        let child = recovered.get(child_id).unwrap();
        let expected = if *scope == NativeExecutionScope::OwnerUnit {
            NativeState::Cancelled
        } else {
            NativeState::Detached
        };
        assert_eq!(child.execution.native_state, Some(expected));
        assert!(child.execution.owner_native_lifecycle_debt.is_none());
    }
    drop(recovered);
    tunel_cp::testing::reconcile_native_owner_effects(&recovery).unwrap();
    tunel_cp::testing::reconcile_native_owner_effects(&recovery).unwrap();
    let repeated = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert_eq!(
        repeated.get(&owner_id).unwrap().state,
        ResidentState::Stopped
    );
    for (child_id, _key, scope) in &fixture.children {
        assert_eq!(
            repeated.get(child_id).unwrap().execution.native_state,
            Some(if *scope == NativeExecutionScope::OwnerUnit {
                NativeState::Cancelled
            } else {
                NativeState::Detached
            })
        );
        assert!(repeated
            .get(child_id)
            .unwrap()
            .execution
            .owner_native_lifecycle_debt
            .is_none());
    }
}

struct FailedStopWithIntentCheck {
    registry_path: std::path::PathBuf,
    saw_intent: std::sync::atomic::AtomicBool,
}

impl ResidentLauncher for FailedStopWithIntentCheck {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        panic!("failed-stop test must not launch")
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        let registry = Registry::load_or_create(&self.registry_path)?;
        self.saw_intent.store(
            registry
                .list()
                .iter()
                .any(|record| record.execution.owner_hard_stop_intent.is_some()),
            Ordering::SeqCst,
        );
        Ok(StopOutcome::Failed("injected not confirmed".into()))
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Alive
    }
}

#[test]
fn failed_hard_stop_clears_intent_without_settling_children() {
    let mut failed_launcher = None;
    let fixture = fixture_with_launcher(|cfg| {
        let launcher = Arc::new(FailedStopWithIntentCheck {
            registry_path: cfg.registry_path.clone(),
            saw_intent: std::sync::atomic::AtomicBool::new(false),
        });
        failed_launcher = Some(launcher.clone());
        launcher
    });
    let launcher = failed_launcher.expect("the fixture creates its failed-stop launcher");
    let owner_id = fixture.owner_id.clone();
    let cfg = fixture.cfg.clone();
    assert_eq!(
        fixture
            .cp
            .stop_resident(&owner_id, tunel_cp::daemon::StopMode::Stop)
            .unwrap(),
        "failed"
    );
    assert!(launcher.saw_intent.load(Ordering::SeqCst));
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let owner = registry.get(&owner_id).unwrap();
    assert_eq!(owner.state, ResidentState::Running);
    assert!(owner.execution.owner_hard_stop_intent.is_none());
    for (index, (child_id, _, _)) in fixture.children.iter().enumerate() {
        assert_eq!(
            registry.get(child_id).unwrap().execution.native_state,
            Some(if index == 3 {
                NativeState::Unknown
            } else {
                NativeState::Running
            })
        );
        assert!(registry
            .get(child_id)
            .unwrap()
            .execution
            .owner_native_lifecycle_debt
            .is_none());
    }
}

struct IntentProbeLauncher(Liveness);

impl ResidentLauncher for IntentProbeLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        panic!("intent reconciliation must not launch")
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        panic!("intent reconciliation must not issue another stop")
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        self.0.clone()
    }
}

#[test]
fn hard_stop_intent_requires_positive_gone_evidence_and_alive_clears_it() {
    let fixture = fixture();
    let owner_id = fixture.owner_id.clone();
    let cfg = fixture.cfg.clone();
    {
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        let owner = registry.get(&owner_id).unwrap().clone();
        registry
            .prepare_owner_hard_stop_intent(&owner_id, owner.state, owner.state_since)
            .unwrap();
    }
    drop(fixture.cp);

    let unknown = rebind(|| {
        let launcher = IntentProbeLauncher(Liveness::Unknown("injected unreadable owner".into()));
        Cp::new(cfg.clone(), Arc::new(launcher))
    });
    {
        let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        let owner = registry.get(&owner_id).unwrap();
        assert_eq!(owner.state, ResidentState::Running);
        assert!(owner.execution.owner_hard_stop_intent.is_some());
        for (child_id, _, _) in &fixture.children {
            assert!(registry
                .get(child_id)
                .unwrap()
                .execution
                .owner_native_lifecycle_debt
                .is_none());
        }
    }
    drop(unknown);

    let alive = rebind(|| Cp::new(cfg.clone(), Arc::new(IntentProbeLauncher(Liveness::Alive))));
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let owner = registry.get(&owner_id).unwrap();
    assert_eq!(owner.state, ResidentState::Running);
    assert!(owner.execution.owner_hard_stop_intent.is_none());
    for (index, (child_id, _, _)) in fixture.children.iter().enumerate() {
        assert_eq!(
            registry.get(child_id).unwrap().execution.native_state,
            Some(if index == 3 {
                NativeState::Unknown
            } else {
                NativeState::Running
            })
        );
        assert!(registry
            .get(child_id)
            .unwrap()
            .execution
            .owner_native_lifecycle_debt
            .is_none());
    }
    drop(registry);
    drop(alive);
}

#[test]
fn matching_hard_stop_intent_precedes_confirmed_clean_exit() {
    let fixture = fixture();
    let owner_id = fixture.owner_id.clone();
    let intent = {
        let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
        let owner = registry.get(&owner_id).unwrap().clone();
        registry
            .prepare_owner_hard_stop_intent(&owner_id, owner.state, owner.state_since)
            .unwrap()
    };
    let _shim = tunel_cp::testing::connect_shim(&fixture.cp, &owner_id);

    tunel_cp::testing::deliver_registered_shim_message(
        &fixture.cp,
        tunel_cp::adapter::ShimToCp::Exited {
            model_id: owner_id.clone(),
            code: 0,
        },
    )
    .unwrap();

    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let owner = registry.get(&owner_id).unwrap();
    assert_eq!(owner.state, ResidentState::Stopped);
    assert!(owner.execution.owner_hard_stop_intent.is_none());
    assert_eq!(owner.reason, None);
    assert!(owner.state_since > intent.state_since);
    for (child_id, _, scope) in &fixture.children {
        let expected = if *scope == NativeExecutionScope::OwnerUnit {
            NativeState::Cancelled
        } else {
            NativeState::Detached
        };
        assert_eq!(
            registry.get(child_id).unwrap().execution.native_state,
            Some(expected),
            "the hard Stop intent must own the outcome for {scope:?} children"
        );
    }
}

#[test]
fn sweep_unknown_intent_is_retained_then_gone_cancels_exact_children() {
    let fixture = fixture();
    set_owner_starting(&fixture);
    let fake_owner_socket = write_pending_cancellation_debts(&fixture, "sweep");
    tunel_cp::testing::drop_shim(&fixture.cp, &fixture.owner_id);
    drop(fake_owner_socket);
    let intent = prepare_hard_stop_intent(&fixture);
    fixture
        .launcher
        .set_liveness(Liveness::Unknown("injected manager read failure".into()));

    tunel_cp::testing::reconcile_records(&fixture.cp);

    assert_owner_intent_and_cancel_debts_unchanged(
        &fixture,
        ResidentState::Starting,
        intent.state_since,
        Some(&intent),
    );
    fixture.launcher.set_liveness(Liveness::Gone);
    tunel_cp::testing::reconcile_records(&fixture.cp);
    assert_operator_hard_stop_result(&fixture, ["sweep-owner", "sweep-remote", "sweep-unknown"]);
}

#[test]
fn eof_unknown_intent_is_retained_then_gone_cancels_exact_children() {
    let fixture = fixture();
    set_owner_stamp_to_past(&fixture);
    let fake_owner_socket = write_pending_cancellation_debts(&fixture, "eofu");
    let intent = prepare_hard_stop_intent(&fixture);
    fixture
        .launcher
        .set_liveness(Liveness::Unknown("injected manager read failure".into()));
    let adapter = start_live_adapter(&fixture.cp);
    let shim = connect_authenticated_shim(&fixture.cp, &fixture.cfg, &fixture.owner_id);
    drop(fake_owner_socket);
    let completed = eof_completion_receiver(&fixture.cp);

    tunel_cp::testing::shutdown(&fixture.cp);
    drop(shim);
    assert_eq!(completed.recv_timeout(WAIT).unwrap(), fixture.owner_id);
    assert!(tunel_cp::testing::shim_epoch(&fixture.cp, &fixture.owner_id).is_none());
    assert_owner_intent_and_cancel_debts_unchanged(
        &fixture,
        ResidentState::Running,
        intent.state_since,
        Some(&intent),
    );

    fixture.launcher.set_liveness(Liveness::Gone);
    tunel_cp::testing::reconcile_records(&fixture.cp);
    assert_operator_hard_stop_result(&fixture, ["eofu-owner", "eofu-remote", "eofu-unknown"]);
    stop_live_adapter(&fixture.cp, adapter);
}

#[test]
fn fresh_alive_eof_clears_intent_without_death_then_gone_is_ordinary_failure() {
    let fixture = fixture();
    set_owner_stamp_to_past(&fixture);
    let fake_owner_socket = write_pending_cancellation_debts(&fixture, "alive");
    let intent = prepare_hard_stop_intent(&fixture);
    fixture.launcher.set_liveness(Liveness::Alive);
    let adapter = start_live_adapter(&fixture.cp);
    let shim = connect_authenticated_shim(&fixture.cp, &fixture.cfg, &fixture.owner_id);
    drop(fake_owner_socket);
    let completed = eof_completion_receiver(&fixture.cp);

    tunel_cp::testing::shutdown(&fixture.cp);
    drop(shim);
    assert_eq!(completed.recv_timeout(WAIT).unwrap(), fixture.owner_id);
    assert_owner_intent_and_cancel_debts_unchanged(
        &fixture,
        ResidentState::Running,
        intent.state_since,
        None,
    );

    fixture.launcher.set_liveness(Liveness::Gone);
    tunel_cp::testing::reconcile_records(&fixture.cp);
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    assert_eq!(
        registry.get(&fixture.owner_id).unwrap().state,
        ResidentState::Stopped
    );
    assert!(registry
        .get(&fixture.owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .is_none());
    for (child_id, _, scope) in &fixture.children {
        assert_eq!(
            registry.get(child_id).unwrap().execution.native_state,
            Some(if *scope == NativeExecutionScope::OwnerUnit {
                NativeState::Failed
            } else {
                NativeState::Detached
            })
        );
    }
    drop(registry);
    assert_cancel_ack_results(
        &fixture,
        &[
            ("alive-owner", "owner-failed"),
            ("alive-remote", "unknown"),
            ("alive-unknown", "unknown"),
        ],
    );
    stop_live_adapter(&fixture.cp, adapter);
}

#[test]
fn stale_hard_stop_intent_clears_exactly_and_skips_clean_exit_event() {
    let fixture = fixture();
    let _owner_socket = write_pending_cancellation_debts(&fixture, "stale");
    let intent = prepare_hard_stop_intent(&fixture);
    let replacement_stamp = 0;
    {
        let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
        let mut owner = registry.get(&fixture.owner_id).unwrap().clone();
        owner.state_since = replacement_stamp;
        registry.insert(owner).unwrap();
    }

    tunel_cp::testing::deliver_registered_shim_message(
        &fixture.cp,
        tunel_cp::adapter::ShimToCp::Exited {
            model_id: fixture.owner_id.clone(),
            code: 0,
        },
    )
    .unwrap();

    assert_owner_intent_and_cancel_debts_unchanged(
        &fixture,
        ResidentState::Running,
        replacement_stamp,
        None,
    );
    assert_ne!(intent.state_since, replacement_stamp);
    fixture.launcher.set_liveness(Liveness::Gone);
    tunel_cp::testing::reconcile_records(&fixture.cp);
    assert_ordinary_owner_failure_result(
        &fixture,
        ["stale-owner", "stale-remote", "stale-unknown"],
    );
}

#[test]
fn eof_resolves_intent_created_during_its_unlocked_liveness_poll() {
    let fixture = fixture();
    set_owner_stamp_to_past(&fixture);
    fixture.launcher.set_liveness(Liveness::Alive);
    let fake_owner_socket = write_pending_cancellation_debts(&fixture, "lateeof");
    let adapter = start_live_adapter(&fixture.cp);
    let shim = connect_authenticated_shim(&fixture.cp, &fixture.cfg, &fixture.owner_id);
    drop(fake_owner_socket);
    let selected = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    let selected_hook = selected.clone();
    let release_hook = release.clone();
    tunel_cp::testing::after_lost_resident_probe(
        &fixture.cp,
        Arc::new(move |_| {
            selected_hook.wait();
            release_hook.wait();
        }),
    );
    let completed = eof_completion_receiver(&fixture.cp);
    tunel_cp::testing::shutdown(&fixture.cp);
    drop(shim);
    selected.wait();

    let (mut worker, listener) = spawn_hard_stop_crash_worker(&fixture, "late-eof");
    let _barrier = wait_for_hard_stop_confirmation(&mut worker, &listener);
    let intent = Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get(&fixture.owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .clone()
        .expect("late one-shot Stop persisted its exact intent");
    worker.kill().unwrap();
    assert!(!worker.wait().unwrap().success());
    release.wait();
    assert_eq!(completed.recv_timeout(WAIT).unwrap(), fixture.owner_id);

    tunel_cp::testing::reconcile_native_owner_effects(&fixture.cp).unwrap();
    assert_owner_intent_and_cancel_debts_unchanged(
        &fixture,
        ResidentState::Running,
        intent.state_since,
        None,
    );
    assert_eq!(intent.state, ResidentState::Running);
    assert!(Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get(&fixture.owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .is_none());
    fixture.launcher.set_liveness(Liveness::Gone);
    tunel_cp::testing::reconcile_records(&fixture.cp);
    assert_ordinary_owner_failure_result(
        &fixture,
        ["lateeof-owner", "lateeof-remote", "lateeof-unknown"],
    );
    stop_live_adapter(&fixture.cp, adapter);
}

#[test]
fn live_eof_claim_consumes_a_crashed_oneshot_stop_before_generic_failure() {
    let fixture = fixture();
    set_owner_stamp_to_past(&fixture);
    let _owner_socket = write_crash_shim_cancellation_debts(&fixture);
    let link = collect_eof_control_output(&fixture);
    let adapter = start_live_adapter(&fixture.cp);
    let shim = connect_authenticated_shim(&fixture.cp, &fixture.cfg, &fixture.owner_id);
    add_pending_eof_approval(&fixture, "eof-hard-stop-approval");
    let (contention_tx, contention_rx) = mpsc::channel();
    tunel_cp::testing::on_lifecycle_flock_contention(
        &fixture.cp,
        Arc::new(move |model_id| {
            if model_id.is_empty() {
                unreachable!();
            }
            let _ = contention_tx.send(model_id.to_owned());
        }),
    );
    let (mut worker, listener) = spawn_hard_stop_crash_worker(&fixture, "eof");
    let _barrier = wait_for_hard_stop_confirmation(&mut worker, &listener);
    let intent = Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get(&fixture.owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .clone()
        .expect("one-shot Stop persists intent before launcher confirmation");

    drop(shim);
    assert_eq!(
        contention_rx.recv_timeout(WAIT).unwrap(),
        fixture.owner_id,
        "EOF must contend on the production owner lifecycle flock"
    );
    worker.kill().unwrap();
    let status = worker.wait().unwrap();
    assert!(
        !status.success(),
        "one-shot worker is crashed before outcome"
    );

    let owner = wait("EOF to finish after the flock is released", || {
        let owner = owner_now(&fixture);
        Ok((owner.state == ResidentState::Stopped).then_some(owner))
    });
    assert_eq!(
        owner.execution.owner_hard_stop_intent, None,
        "EOF must resolve the durable intent, not generic-fail past it"
    );

    tunel_cp::testing::reconcile_native_owner_effects(&fixture.cp).unwrap();
    assert_null_exit_published_once(&fixture.cp, &link, &fixture.owner_id);
    assert_no_false_eof_approval_expiry(&fixture, &link, "eof-hard-stop-approval");
    assert_child_states(
        &fixture,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
        ],
    );
    assert_cancel_ack_results(
        &fixture,
        &[
            ("eof-owner-cancel", "owner-stopped"),
            ("eof-remote-cancel", "unknown"),
            ("eof-unknown-cancel", "unknown"),
        ],
    );
    let acknowledgements_before_replay = TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter(|frame| frame.kind == proto::payload::CANCEL_NATIVE_ACK)
        .count();
    tunel_cp::testing::reconcile_native_owner_effects(&fixture.cp).unwrap();
    let acknowledgements_after_replay = TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter(|frame| frame.kind == proto::payload::CANCEL_NATIVE_ACK)
        .count();
    assert_eq!(
        acknowledgements_after_replay,
        acknowledgements_before_replay
    );
    assert_eq!(intent.state, ResidentState::Running);
    stop_live_adapter(&fixture.cp, adapter);
}

#[test]
fn eof_second_checkpoint_gone_releases_approval_without_duplicate_exit() {
    let fixture = fixture();
    set_owner_stamp_to_past(&fixture);
    fixture.launcher.set_liveness(Liveness::Alive);
    let _owner_socket = write_crash_shim_cancellation_debts(&fixture);
    let link = collect_eof_control_output(&fixture);
    let adapter = start_live_adapter(&fixture.cp);
    let shim = connect_authenticated_shim(&fixture.cp, &fixture.cfg, &fixture.owner_id);
    add_pending_eof_approval(&fixture, "eof-second-checkpoint-approval");
    link.drain();
    let selected = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    let selected_hook = selected.clone();
    let release_hook = release.clone();
    tunel_cp::testing::after_lost_resident_probe(
        &fixture.cp,
        Arc::new(move |_| {
            selected_hook.wait();
            release_hook.wait();
        }),
    );
    let completed = eof_completion_receiver(&fixture.cp);

    drop(shim);
    selected.wait();
    // The ordinary EOF checkpoint has already published, but its probe saw
    // the unit alive, so nothing has been pushed yet. Hold the handler after
    // its unlocked probe so the one-shot intent is created only before the
    // second resolver checkpoint, whose positive Gone is what pushes.
    assert_null_exit_published_without_push(&link, &fixture.owner_id);

    let (mut worker, listener) = spawn_hard_stop_crash_worker(&fixture, "second-eof");
    let _barrier = wait_for_hard_stop_confirmation(&mut worker, &listener);
    let intent = Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get(&fixture.owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .clone()
        .expect("late one-shot Stop persisted its exact intent");
    worker.kill().unwrap();
    assert!(!worker.wait().unwrap().success());
    fixture.launcher.set_liveness(Liveness::Gone);
    release.wait();
    assert_eq!(completed.recv_timeout(WAIT).unwrap(), fixture.owner_id);

    tunel_cp::testing::reconcile_native_owner_effects(&fixture.cp).unwrap();
    assert_null_exit_published_once(&fixture.cp, &link, &fixture.owner_id);
    assert_no_false_eof_approval_expiry(&fixture, &link, "eof-second-checkpoint-approval");
    assert_operator_hard_stop_result(
        &fixture,
        [
            "eof-owner-cancel",
            "eof-remote-cancel",
            "eof-unknown-cancel",
        ],
    );
    assert_child_states(
        &fixture,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
        ],
    );
    assert_eq!(intent.state, ResidentState::Running);
    stop_live_adapter(&fixture.cp, adapter);
}

#[test]
fn same_sweep_resolves_intent_created_after_its_recovery_pass() {
    let fixture = fixture();
    set_owner_stamp_to_past(&fixture);
    let selected = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    let selected_hook = selected.clone();
    let release_hook = release.clone();
    tunel_cp::testing::after_owner_intent_recovery(
        &fixture.cp,
        Arc::new(move |_| {
            selected_hook.wait();
            release_hook.wait();
        }),
    );
    let sweep_cp = fixture.cp.clone();
    let sweep = thread::spawn(move || tunel_cp::testing::reconcile_records(&sweep_cp));
    selected.wait();

    let (mut worker, listener) = spawn_hard_stop_crash_worker(&fixture, "late-sweep");
    let _barrier = wait_for_hard_stop_confirmation(&mut worker, &listener);
    let intent = Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get(&fixture.owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .clone()
        .expect("the one-shot Stop leaves an exact durable intent");
    worker.kill().unwrap();
    let status = worker.wait().unwrap();
    assert!(!status.success());
    release.wait();
    sweep.join().unwrap();

    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let owner = registry.get(&fixture.owner_id).unwrap();
    assert_eq!(owner.state, ResidentState::Stopped);
    assert!(
        owner.execution.owner_hard_stop_intent.is_none(),
        "the late intent must be recovered in this same sweep pass"
    );
    assert!(owner.state_since > intent.state_since);
    for (child_id, _, scope) in &fixture.children {
        assert_eq!(
            registry.get(child_id).unwrap().execution.native_state,
            Some(if *scope == NativeExecutionScope::OwnerUnit {
                NativeState::Cancelled
            } else {
                NativeState::Detached
            }),
            "same-pass hard Stop must persist the exact {scope:?} outcome"
        );
    }
}

#[test]
fn hard_stop_intent_fences_authenticated_promotion_and_captures_prior_promotion() {
    // Stop first: a fresh authenticated connection is allowed to write trace
    // and session metadata while the lifecycle generation remains fenced.
    let later = fixture();
    let fixture = fixture();
    set_owner_starting(&fixture);
    let adapter = start_live_adapter(&fixture.cp);
    let mut shim = connect_authenticated_shim(&fixture.cp, &fixture.cfg, &fixture.owner_id);
    let (mut worker, listener) = spawn_hard_stop_intent_worker(&fixture, "p1");
    let barrier = wait_for_hard_stop_confirmation(&mut worker, &listener);
    let intent = Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get(&fixture.owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .clone()
        .expect("Stop barrier runs only after intent persistence");
    assert_eq!(intent.state, ResidentState::Starting);

    send_authenticated_shim_message(
        &mut shim,
        &tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: fixture.owner_id.clone(),
            session_id: "session-during-stop".into(),
            authority_generation: None,
            authority_revision: None,
            resolved_sandbox: None,
        },
    );
    wait("session metadata during Stop", || {
        let session = owner_now(&fixture).session_id;
        Ok((session.as_deref() == Some("session-during-stop")).then_some(()))
    });
    send_authenticated_shim_message(
        &mut shim,
        &tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: fixture.owner_id.clone(),
            session_id: "shim-activity-during-stop".into(),
            authority_generation: None,
            authority_revision: None,
            resolved_sandbox: None,
        },
    );
    wait("later shim activity during Stop", || {
        let session = owner_now(&fixture).session_id;
        Ok((session.as_deref() == Some("shim-activity-during-stop")).then_some(()))
    });
    let during = Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get(&fixture.owner_id)
        .unwrap()
        .clone();
    assert_eq!(during.state, ResidentState::Starting);
    assert_eq!(during.state_since, intent.state_since);
    assert_eq!(
        during.execution.owner_hard_stop_intent,
        Some(intent.clone())
    );
    release_and_wait_hard_stop_worker(worker, barrier);
    tunel_cp::testing::reconcile_native_owner_effects(&fixture.cp).unwrap();
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    let owner = registry.get(&fixture.owner_id).unwrap();
    assert_eq!(owner.state, ResidentState::Stopped);
    assert!(owner.execution.owner_hard_stop_intent.is_none());
    drop(registry);
    assert_child_states(
        &fixture,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
        ],
    );
    drop(shim);
    stop_live_adapter(&fixture.cp, adapter);

    // Promotion first: Stop captures and consumes the newer Running epoch,
    // never the earlier Starting stamp.
    set_owner_starting(&later);
    let adapter = start_live_adapter(&later.cp);
    let mut shim = connect_authenticated_shim(&later.cp, &later.cfg, &later.owner_id);
    send_authenticated_shim_message(
        &mut shim,
        &tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: later.owner_id.clone(),
            session_id: "session-before-stop".into(),
            authority_generation: None,
            authority_revision: None,
            resolved_sandbox: None,
        },
    );
    wait("promotion before Stop", || {
        Ok((owner_now(&later).state == ResidentState::Running).then_some(()))
    });
    let promoted = Registry::load_or_create(&later.cfg.registry_path)
        .unwrap()
        .get(&later.owner_id)
        .unwrap()
        .clone();
    assert!(promoted.state_since > 0);
    let (mut worker, listener) = spawn_hard_stop_intent_worker(&later, "p2");
    let barrier = wait_for_hard_stop_confirmation(&mut worker, &listener);
    let intent = Registry::load_or_create(&later.cfg.registry_path)
        .unwrap()
        .get(&later.owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .clone()
        .expect("promotion-first Stop persists an intent");
    assert_eq!(intent.state, ResidentState::Running);
    assert_eq!(intent.state_since, promoted.state_since);
    release_and_wait_hard_stop_worker(worker, barrier);
    tunel_cp::testing::reconcile_native_owner_effects(&later.cp).unwrap();
    let registry = Registry::load_or_create(&later.cfg.registry_path).unwrap();
    assert_eq!(
        registry.get(&later.owner_id).unwrap().state,
        ResidentState::Stopped
    );
    assert!(registry
        .get(&later.owner_id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .is_none());
    drop(registry);
    assert_child_states(
        &later,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
        ],
    );
    drop(shim);
    stop_live_adapter(&later.cp, adapter);
}

#[test]
fn confirmed_hard_stop_settles_children_before_a_retained_lease_can_cancel() {
    let fixture = fixture();
    let mut owner_socket = tunel_cp::testing::connect_shim(&fixture.cp, &fixture.owner_id);
    for (index, nonce) in [
        "cancel-before-owner-stop",
        "cancel-before-remote-stop",
        "cancel-before-unknown-stop",
    ]
    .into_iter()
    .enumerate()
    {
        let (child_id, key, _) = &fixture.children[index];
        assert_eq!(
            tunel_cp::testing::cancel_native_with_fault(
                &fixture.cp,
                child_id,
                1,
                nonce,
                tunel_cp::testing::CancelNativeTestFault::AfterWriteEntered,
            )
            .unwrap(),
            "pending"
        );
        assert_eq!(
            persisted_native(&fixture, key)
                .cancel_operation
                .as_ref()
                .unwrap()
                .phase,
            tunel_cp::native::NativeCancelPhase::WriteMayHaveStarted
        );
    }

    assert_eq!(
        fixture
            .cp
            .stop_resident(&fixture.owner_id, tunel_cp::daemon::StopMode::Stop)
            .unwrap(),
        "stopped"
    );
    let ack_frames = TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter(|frame| frame.kind == proto::payload::CANCEL_NATIVE_ACK)
        .collect::<Vec<_>>();
    assert_eq!(
        ack_frames.len(),
        3,
        "every ambiguous cancellation is settled"
    );
    let settlements = ack_frames
        .iter()
        .map(|frame| {
            let body = frame.body.as_ref().unwrap();
            (
                body["nonce"].as_str().unwrap().to_owned(),
                (
                    body["native_generation"].as_u64().unwrap(),
                    body["result"].as_str().unwrap().to_owned(),
                ),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        settlements,
        [
            (
                "cancel-before-owner-stop".to_string(),
                1,
                "owner-stopped".to_string()
            ),
            (
                "cancel-before-remote-stop".to_string(),
                1,
                "unknown".to_string()
            ),
            (
                "cancel-before-unknown-stop".to_string(),
                1,
                "unknown".to_string()
            ),
        ]
        .into_iter()
        .map(|(nonce, generation, result)| (nonce, (generation, result)))
        .collect(),
        "correlation is generation-exact and remote scopes never claim owner death"
    );
    let child_id = &fixture.children[0].0;
    let result = tunel_cp::testing::cancel_native_before_final_check(
        &fixture.cp,
        child_id,
        1,
        "cancel-after-owner-stop",
        || {},
    )
    .unwrap();
    assert_eq!(result, "owner-not-live");

    assert_child_states(
        &fixture,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
            (NativeExecutionScope::OwnerUnit, NativeState::Cancelled),
        ],
    );
    owner_socket.set_nonblocking(true).unwrap();
    let mut bytes = [0; 2048];
    match owner_socket.read(&mut bytes) {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        Ok(count) => assert_eq!(count, 0, "owner received {count} command bytes"),
        Err(error) => panic!("could not inspect held owner lease: {error}"),
    }
    assert_eq!(fixture.launcher.stop_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn cancellation_ack_append_crash_replays_the_exact_receipt_without_redispatch() {
    let fixture = fixture();
    let mut owner_socket = tunel_cp::testing::connect_shim(&fixture.cp, &fixture.owner_id);
    let (child_id, key, _) = &fixture.children[0];
    assert_eq!(
        tunel_cp::testing::cancel_native_with_fault(
            &fixture.cp,
            child_id,
            1,
            "cancel-crash-boundary",
            tunel_cp::testing::CancelNativeTestFault::AfterWriteEntered,
        )
        .unwrap(),
        "pending"
    );
    tunel_cp::testing::fail_cancel_settlement_after_append(&fixture.cp);
    assert_eq!(
        fixture
            .cp
            .stop_resident(&fixture.owner_id, tunel_cp::daemon::StopMode::Stop)
            .unwrap(),
        "stopped"
    );
    let before_restart = TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter(|frame| frame.kind == proto::payload::CANCEL_NATIVE_ACK)
        .collect::<Vec<_>>();
    assert_eq!(before_restart.len(), 1);
    assert_eq!(
        persisted_native(&fixture, key)
            .cancel_settlement
            .as_ref()
            .unwrap()
            .nonce,
        "cancel-crash-boundary",
        "receipt stays durable when the process stops after append but before clear"
    );
    owner_socket.set_nonblocking(true).unwrap();
    let mut bytes = [0; 1024];
    assert!(matches!(
        owner_socket.read(&mut bytes),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));

    let cfg = fixture.cfg.clone();
    let launcher = fixture.launcher.clone();
    drop(fixture.cp);
    let restarted = rebind(|| Cp::new(cfg.clone(), launcher.clone()));
    let after_restart = TraceStore::open(&cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter(|frame| frame.kind == proto::payload::CANCEL_NATIVE_ACK)
        .collect::<Vec<_>>();
    assert_eq!(
        after_restart.len(),
        2,
        "one replay after the append/clear boundary is permitted"
    );
    let correlated = after_restart
        .iter()
        .map(|frame| {
            let body = frame.body.as_ref().unwrap();
            (
                body["nonce"].as_str().unwrap(),
                body["native_generation"].as_u64().unwrap(),
                body["result"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        correlated,
        vec![
            ("cancel-crash-boundary", 1, "owner-stopped"),
            ("cancel-crash-boundary", 1, "owner-stopped")
        ]
    );
    drop(restarted);
    assert!(NativeStore::open(&cfg.store_dir)
        .unwrap()
        .get(key)
        .unwrap()
        .cancel_settlement
        .is_none());
}

#[test]
fn pending_cancel_receipts_ack_owner_failure_and_handoff_without_a_second_shim_write() {
    for (outcome, declare, expected) in [
        (
            tunel_cp::native::NativeOwnerLifecycleOutcome::Failed,
            None,
            "owner-failed",
        ),
        (
            tunel_cp::native::NativeOwnerLifecycleOutcome::HandedOff,
            Some(tunel_cp::lifecycle::Event::HandoffDeclared),
            "owner-handed-off",
        ),
    ] {
        let fixture = fixture();
        let mut owner_socket = tunel_cp::testing::connect_shim(&fixture.cp, &fixture.owner_id);
        let (child_id, _, _) = &fixture.children[0];
        let nonce = format!("cancel-before-{expected}");
        assert_eq!(
            tunel_cp::testing::cancel_native_with_fault(
                &fixture.cp,
                child_id,
                1,
                &nonce,
                tunel_cp::testing::CancelNativeTestFault::AfterWriteEntered,
            )
            .unwrap(),
            "pending"
        );
        {
            let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
            if let Some(declare) = declare.as_ref() {
                registry.apply(&fixture.owner_id, declare).unwrap();
            }
            registry
                .apply_with_native_owner_outcome(
                    &fixture.owner_id,
                    &tunel_cp::lifecycle::Event::KillConfirmed,
                    outcome,
                )
                .unwrap();
        }
        tunel_cp::testing::reconcile_native_owner_effects(&fixture.cp).unwrap();
        let acks = TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
            .unwrap()
            .range("control", 0, u64::MAX)
            .unwrap()
            .into_iter()
            .filter(|frame| frame.kind == proto::payload::CANCEL_NATIVE_ACK)
            .collect::<Vec<_>>();
        assert_eq!(acks.len(), 1);
        let body = acks[0].body.as_ref().unwrap();
        assert_eq!(body["nonce"], nonce);
        assert_eq!(body["native_generation"], 1);
        assert_eq!(body["result"], expected);
        owner_socket.set_nonblocking(true).unwrap();
        let mut bytes = [0; 1024];
        assert!(matches!(
            owner_socket.read(&mut bytes),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    }
}

#[test]
fn cancellation_refuses_every_non_live_owner_state_before_any_socket_write() {
    let fixture = fixture();
    let mut owner_socket = tunel_cp::testing::connect_shim(&fixture.cp, &fixture.owner_id);
    owner_socket.set_nonblocking(true).unwrap();
    let child_id = &fixture.children[0].0;

    for state in [
        ResidentState::HandingOff,
        ResidentState::HandedOff,
        ResidentState::Stopped,
        ResidentState::Reconfiguring,
        ResidentState::Unreachable,
    ] {
        tunel_cp::testing::set_resident_state(&fixture.cp, &fixture.owner_id, state).unwrap();
        assert_eq!(
            tunel_cp::testing::cancel_native_before_final_check(
                &fixture.cp,
                child_id,
                1,
                &format!("cancel-owner-{state:?}"),
                || {},
            )
            .unwrap(),
            "owner-not-live",
            "cancellation must refuse owner state {state:?}"
        );
    }

    let mut bytes = [0; 2048];
    match owner_socket.read(&mut bytes) {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        Ok(count) => assert_eq!(count, 0, "owner received {count} command bytes"),
        Err(error) => panic!("could not inspect held owner lease: {error}"),
    }
    assert!(persisted_native(&fixture, &fixture.children[0].1)
        .cancel_operation
        .is_none());
}

#[test]
fn one_shot_handoff_debt_survives_daemon_restart_and_repeated_drain() {
    let fixture = fixture();
    let mut owner_socket = tunel_cp::testing::connect_shim(&fixture.cp, &fixture.owner_id);
    let (child_id, key, _) = &fixture.children[0];
    assert_eq!(
        tunel_cp::testing::cancel_native_with_fault(
            &fixture.cp,
            child_id,
            1,
            "one-shot-handoff-cancel",
            tunel_cp::testing::CancelNativeTestFault::AfterWriteEntered,
        )
        .unwrap(),
        "pending"
    );
    let one_shot = Cp::open(fixture.cfg.clone(), fixture.launcher.clone()).unwrap();
    one_shot.handoff(&fixture.owner_id).unwrap();
    drop(one_shot);

    owner_socket.set_nonblocking(true).unwrap();
    let mut command_bytes = [0; 1024];
    assert!(matches!(
        owner_socket.read(&mut command_bytes),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));

    let durable: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&fixture.cfg.registry_path).unwrap()).unwrap();
    for (child_id, _, _) in &fixture.children {
        let debt = &durable[child_id]["execution"]["owner_native_lifecycle_debt"];
        assert!(!debt.is_null(), "one-shot handoff must leave durable debt");
        assert_eq!(debt["owner_id"], fixture.owner_id);
        assert_eq!(debt["native_generation"], 1);
        assert_eq!(debt["outcome"], "handed_off");
        assert_eq!(
            debt["owner_state_since"],
            durable[&fixture.owner_id]["state_since"]
        );
        assert!(!debt["outcome_id"].as_str().unwrap().is_empty());
    }

    drop(fixture.cp);
    let restarted = rebind(|| Cp::new(fixture.cfg.clone(), fixture.launcher.clone()));
    let after_restart = Fixture {
        _scratch: fixture._scratch,
        cfg: fixture.cfg.clone(),
        launcher: fixture.launcher.clone(),
        cp: Arc::new(restarted),
        owner_id: fixture.owner_id.clone(),
        children: fixture.children.clone(),
    };
    let settlement = TraceStore::open(&after_restart.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .find(|frame| frame.kind == proto::payload::CANCEL_NATIVE_ACK)
        .expect("daemon startup settles the one-shot's durable native debt");
    assert_eq!(
        settlement.body.as_ref().unwrap()["nonce"],
        "one-shot-handoff-cancel"
    );
    assert_eq!(settlement.body.as_ref().unwrap()["native_generation"], 1);
    assert_eq!(
        settlement.body.as_ref().unwrap()["result"],
        "owner-handed-off"
    );
    let native_file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(after_restart.cfg.store_dir.join("control/native.json")).unwrap(),
    )
    .unwrap();
    assert!(native_file["records"][key.stable_id()]["cancel_settlement"].is_null());
    assert_child_states(
        &after_restart,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Detached),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
            (NativeExecutionScope::OwnerUnit, NativeState::Detached),
        ],
    );

    tunel_cp::testing::reconcile_records(&after_restart.cp);
    tunel_cp::testing::reconcile_records(&after_restart.cp);
    assert_child_states(
        &after_restart,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Detached),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
        ],
    );
    let registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&after_restart.cfg.registry_path).unwrap()).unwrap();
    for (child_id, _, _) in &after_restart.children {
        assert!(registry[child_id]["execution"]["owner_native_lifecycle_debt"].is_null());
    }
}

#[test]
fn daemon_replay_finishes_registry_projection_after_native_store_commit() {
    let fixture = fixture();
    let one_shot = Cp::open(fixture.cfg.clone(), fixture.launcher.clone()).unwrap();
    one_shot.handoff(&fixture.owner_id).unwrap();
    drop(one_shot);

    let Fixture {
        _scratch,
        cfg,
        launcher,
        cp,
        owner_id,
        children,
    } = fixture;
    drop(cp);

    // Model a crash after NativeStore's owner event was durable but before the
    // shared Registry projected the outcome and cleared each exact debt.
    let native = NativeStore::open(&cfg.store_dir).unwrap();
    for (_, key, _) in &children {
        native
            .apply(
                key,
                1,
                tunel_cp::native::NativeLifecycleEvent::OwnerHandedOff,
                now_ms(),
            )
            .unwrap();
    }
    drop(native);

    let restarted = rebind(|| Cp::new(cfg.clone(), launcher.clone()));
    let after_restart = Fixture {
        _scratch,
        cfg,
        launcher,
        cp: Arc::new(restarted),
        owner_id,
        children,
    };
    assert_child_states(
        &after_restart,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Detached),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
            (NativeExecutionScope::OwnerUnit, NativeState::Detached),
        ],
    );
    tunel_cp::testing::reconcile_records(&after_restart.cp);
    assert_child_states(
        &after_restart,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Detached),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
            (NativeExecutionScope::OwnerUnit, NativeState::Detached),
        ],
    );
}

#[test]
fn a_confirmed_non_operator_owner_death_fails_owner_unit_children_and_detaches_others() {
    let fixture = fixture();
    let stale_lease = tunel_cp::testing::connect_shim(&fixture.cp, &fixture.owner_id);
    assert!(tunel_cp::testing::drop_shim(&fixture.cp, &fixture.owner_id));
    drop(stale_lease);
    {
        let mut registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
        registry.touch_state(&fixture.owner_id, 0).unwrap();
    }

    tunel_cp::testing::reconcile_records(&fixture.cp);

    assert_eq!(
        Registry::load_or_create(&fixture.cfg.registry_path)
            .unwrap()
            .get(&fixture.owner_id)
            .unwrap()
            .state,
        ResidentState::Stopped
    );
    assert_child_states(
        &fixture,
        &[
            (NativeExecutionScope::OwnerUnit, NativeState::Failed),
            (NativeExecutionScope::Remote, NativeState::Detached),
            (NativeExecutionScope::Unknown, NativeState::Detached),
            (NativeExecutionScope::OwnerUnit, NativeState::Failed),
        ],
    );
}
