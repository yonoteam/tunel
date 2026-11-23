#[path = "support/residents.rs"]
mod owned_residents;
use owned_residents::Residents;
use proto::testing::{wait, wait_past, PROCESS_START};
use std::sync::{Arc, Mutex};
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{
    unit_for, ChildLauncher, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome,
};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::testing::CpBuilder;

/// Pre-binds and leaks a listener at the config's own tunnel socket path, so
/// the path exists on disk without anything needing to hold the listener open
/// to accept on it — none of the tests using this build call `Cp::run` or
/// `run_link`, so nothing ever does.
fn leak_tunnel_socket(builder: &CpBuilder) {
    std::mem::forget(
        std::os::unix::net::UnixListener::bind(&builder.config().tunnel_socket).unwrap(),
    );
}

#[path = "support/group.rs"]
mod owned_group;

/// A child process killed and reaped when the test ends, passing or not, so a
/// failed wait does not leave it running.
struct Reap(std::process::Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn cp(dir: &std::path::Path) -> (Arc<Cp>, std::path::PathBuf, Residents) {
    let launcher = Arc::new(ChildLauncher::default());
    let builder = CpBuilder::new(dir).launcher(launcher.clone());
    leak_tunnel_socket(&builder);
    let registry_path = builder.config().registry_path;
    let residents = Residents::new(launcher, registry_path.clone());
    (builder.bind(), registry_path, residents)
}

/// Launches through `ChildLauncher` like every other test here, but its
/// `stop` always reports `Failed`, standing in for `SystemdLauncher`
/// returning `Failed` when a unit is still alive at its stop deadline: the
/// kill was delivered but never confirmed. `ChildLauncher`'s own `stop`
/// reliably confirms the kill, so it cannot exercise this path on its own.
/// Reused from the same pattern in `tests/alerts.rs`.
#[derive(Default)]
struct UnconfirmedStopLauncher {
    inner: Arc<ChildLauncher>,
}

impl ResidentLauncher for UnconfirmedStopLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.inner.launch(spec)
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Failed("unconfirmed".into()))
    }

    /// Only the stop is a stand-in; the resident really was launched as a
    /// child, so the identity of a connection is the inner launcher's to
    /// answer.
    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()> {
        self.inner.verify_peer(model_id, peer)
    }

    /// Likewise: the resident is a real child, so whether it is still there is
    /// the inner launcher's to answer.
    fn liveness(&self, unit: &str) -> Liveness {
        self.inner.liveness(unit)
    }
}

/// Launches through `ChildLauncher` like every other test here, but also
/// records the `resume` field of the last `LaunchSpec` it was handed. The
/// launcher is the thing a resume actually asks, so a test that wants to see
/// what it asked for reads it back here instead of `Cp` exposing that intent
/// itself.
#[derive(Default)]
struct RecordingLauncher {
    inner: Arc<ChildLauncher>,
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

/// The config is read by the daemon *and* by every one-shot operator command,
/// and both build a `Cp` from it. A validation that only ran in `serve` would
/// leave `start`, `stop`, `handoff`, `resume` and `tail` on the decode that
/// accepted a spinning heartbeat and a wrong-typed harness path — so this drives
/// the real binary rather than the library, once per subcommand, and asks each
/// one to refuse the same file.
///
/// The fault is a zero heartbeat rather than a negative one deliberately: a
/// negative value is refused by the decode itself, so it would pass here with
/// the validation deleted. Zero is a well-typed `u64` that only the validation
/// rejects.
///
/// The subcommands are given arguments that would be valid against a good
/// config, so nothing here can pass by being rejected as a malformed command
/// line. `stop` in particular would really stop something.
#[test]
fn every_subcommand_refuses_a_config_the_daemon_would_refuse() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("cp.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "registry_path = {0:?}\nstore_dir = {1:?}\nadapter_socket = {2:?}\n\
             tunnel_socket = {3:?}\nresident_bin = {4:?}\nheartbeat_ms = 0\n",
            dir.path().join("registry.json"),
            dir.path().join("traces"),
            dir.path().join("adapter.sock"),
            dir.path().join("cp.sock"),
            dir.path().join("tunel-resident"),
        ),
    )
    .unwrap();

    let cases: [&[&str]; 6] = [
        &["serve"],
        &["start", "--dir", "/nonexistent-project"],
        &["stop", "some-model"],
        &["handoff", "some-model"],
        &["resume", "some-model"],
        &["tail", "some-model"],
    ];
    for args in cases {
        // Bounded rather than a plain `output()`: `serve` on a config it
        // accepts does not return, so a regression that stopped refusing this
        // file would hang the suite instead of failing it.
        let mut child = Reap(
            std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
                .arg("--config")
                .arg(&cfg_path)
                .args(args)
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let what = format!("`{}` to refuse a config with a zero heartbeat", args[0]);
        let status = wait_past(PROCESS_START, &what, || {
            child.0.try_wait().map_err(|e| e.to_string())
        });
        let mut stderr = String::new();
        std::io::Read::read_to_string(&mut child.0.stderr.take().unwrap(), &mut stderr).unwrap();
        assert!(
            !status.success(),
            "`{}` ran on a config with a zero heartbeat: {stderr}",
            args[0]
        );
        assert!(
            stderr.contains("heartbeat_ms"),
            "`{}` failed without naming the field that was wrong: {stderr}",
            args[0]
        );
    }
}

#[test]
fn handoff_stops_the_resident_and_prints_the_resume_line() {
    let dir = tempfile::tempdir().unwrap();
    let (cp, _, _residents) = cp(dir.path());
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-7").unwrap();

    let line = cp.handoff(&id).unwrap();
    assert!(line.contains("claude --resume sess-7"), "got: {line}");
    // Down on purpose, so the activity map can say so rather than look crashed.
    assert_eq!(cp.registry_state(&id).unwrap(), ResidentState::HandedOff);
}

// The trace marker for a handoff's opening (and its close, on pick-up) is
// tested in `tests/alerts.rs`, alongside `a_handed_off_session_is_not_announced
// _as_ended` — both need the two-process shape this file's `cp()` helper does
// not build (a bound adapter socket with nothing accepting on it), and
// `alerts.rs` already carries the harness that does: a real daemon serving its
// adapter socket plus a second, `Cp::open`-built handle standing in for the
// one-shot CLI, exactly as `handoff` and `resume` run in production.

// The structural claim that a one-shot `Cp::open` handle — the shape every
// subcommand in `bin/tunel-cp.rs` builds — never appends to any trace channel
// is tested in `tests/import_on_resume.rs`, as
// `a_one_shot_handle_never_appends_to_any_trace_channel`. It used to live here
// and was **vacuous**: it drove `resume` with no transcript under the handle's
// home, so the import found nothing to carry and the empty store proved only
// that the file was missing. Arranging a transcript means arranging `HOME`,
// which is process state — and this file's tests spawn real children that
// inherit the environment, so it cannot be the file that moves it. The one file
// that does holds a mutex across every construction in it.

#[test]
fn handoff_refuses_a_resident_with_no_session_yet() {
    let dir = tempfile::tempdir().unwrap();
    let (cp, _, _residents) = cp(dir.path());
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    assert!(
        cp.handoff(&id).is_err(),
        "there is no session id to hand over yet"
    );
}

#[test]
fn resume_brings_a_handed_off_resident_back_on_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
    let _residents = Residents::new(launcher.inner.clone(), builder.config().registry_path);
    leak_tunnel_socket(&builder);
    let cp = builder.bind();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-8").unwrap();
    cp.handoff(&id).unwrap();

    cp.resume(&id).unwrap();
    assert_eq!(
        *launcher.last_resume.lock().expect("last_resume"),
        Some("sess-8".to_string())
    );
    assert_ne!(cp.registry_state(&id).unwrap(), ResidentState::HandedOff);
}

/// Ages a record so the startup deadline has already passed for it — the way
/// a resident that was stopped some time ago genuinely looks, unlike a record
/// created moments ago in this same test process, which is too fresh to ever
/// cross the deadline within the test's own runtime regardless of whether the
/// fix under test runs at all. Mirrors the identically named helper in
/// `tests/daemon.rs`, duplicated rather than shared because the two files
/// are separate compiled test binaries.
///
/// Reconciliation ages by `state_since`, so that is what moves; `last_trace_ts`
/// follows it so the record cannot read as one that has spoken since. Dated
/// rather than zeroed, because an unset `state_since` is how a registry written
/// before that field existed is recognised, and every load would re-derive the
/// stamp.
fn age_record(registry_path: &std::path::Path, model_id: &str) {
    let long_ago = proto::frame::now_ms() - 120_000;
    let mut registry = tunel_cp::registry::Registry::load_or_create(registry_path).unwrap();
    registry.touch_state(model_id, long_ago).unwrap();
    registry.touch_trace(model_id, long_ago).unwrap();
}

/// The same property `resume_resident` (the phone's path onto this operation)
/// holds, 130 lines away in the same file: a resident just brought back is
/// stale by construction, so the write that records the relaunch has to stamp
/// the record. Without that stamp it is already past the startup deadline the
/// instant it is set, and the next reconciliation examines a resident that is
/// coming up with no shim connected yet to say otherwise.
#[test]
fn a_cli_resumed_resident_survives_the_startup_sweep_before_its_shim_reconnects() {
    let dir = tempfile::tempdir().unwrap();
    let (cp, registry_path, _residents) = cp(dir.path());
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-sweep-cli-1").unwrap();
    cp.handoff(&id).unwrap();
    // Simulates the record's actual age: by the time an operator hands a
    // session off and picks it back up, the handoff was however long ago, not
    // "just now" the way a record created moments ago in this same test
    // process would otherwise read regardless of the fix.
    age_record(&registry_path, &id);

    cp.resume(&id).unwrap();
    tunel_cp::testing::reconcile_once(&cp);

    assert_eq!(
        cp.registry_state(&id).unwrap(),
        ResidentState::Starting,
        "a CLI-resumed resident was written off as never having arrived"
    );
}

#[test]
fn a_session_with_no_live_process_is_not_reported_in_use() {
    let harness_bin = std::path::PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/fake-claude.sh"
    ));
    assert!(!tunel_cp::daemon::session_in_use(
        "no-such-session-id-9d2f",
        &harness_bin,
        tunel_cp::daemon::HolderRule::IdNamed
    ));
}

/// Shared workspaces are intentional: each launch retains an independent
/// registry identity and unit while the operator owns coordination of files.
#[test]
fn start_allows_a_second_resident_in_the_same_directory() {
    let dir = tempfile::tempdir().unwrap();
    let (cp, _, _residents) = cp(dir.path());
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();

    let second = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    assert_ne!(id, second);
    let first_record = cp.record(&id).unwrap();
    let second_record = cp.record(&second).unwrap();
    assert_eq!(first_record.dir, second_record.dir);
    assert_ne!(first_record.unit, second_record.unit);
}

/// Both spellings group to the same canonical workspace while retaining
/// separate independent identities.
#[test]
fn a_second_start_through_the_canonical_spelling_shares_the_same_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let (cp, _, _residents) = cp(dir.path());
    let real = dir.path().join("real");
    std::fs::create_dir_all(&real).unwrap();
    let linked = dir.path().join("linked");
    std::os::unix::fs::symlink(&real, &linked).unwrap();

    // Reached through the symlinked ancestor, exactly as a typed
    // `--dir` would spell it.
    let proj_via_link = linked.join("proj");
    std::fs::create_dir_all(&proj_via_link).unwrap();
    let mandate = proj_via_link.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp
        .start_resident(&proj_via_link, &mandate, Some("x"))
        .unwrap();

    // The same directory, spelled canonically — what a device's canonicalised
    // browse-and-launch path would send.
    let proj_canonical = real.join("proj").canonicalize().unwrap();
    let second = cp
        .start_resident(&proj_canonical, &mandate, Some("x"))
        .unwrap();
    assert_ne!(id, second);
    assert_eq!(cp.record(&id).unwrap().dir, cp.record(&second).unwrap().dir);
}

/// Once the resident in a directory is stopped, that directory is free
/// again: the guard is about a *live* resident, not about the directory's
/// history.
#[test]
fn start_is_allowed_again_once_the_previous_resident_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let (cp, _, _residents) = cp(dir.path());
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    assert_eq!(
        cp.stop_resident(&id, tunel_cp::daemon::StopMode::Stop)
            .unwrap(),
        "stopped"
    );

    let second = cp.start_resident(&proj, &mandate, Some("x"));
    assert!(
        second.is_ok(),
        "a stopped directory should be free to start again: {second:?}"
    );
}

/// A running daemon holds `Cp::new`'s singleton guard on the adapter socket
/// for its whole life. The operator CLI is a separate process constructing its
/// own `Cp` for a single command, and a `start`, `handoff`, `resume`, `tail`
/// or `stop` that only touches the registry and
/// the launcher has no business contending for that guard — doing so would
/// make every one-shot command fail outright next to a live daemon. `Cp::open`
/// is the constructor for that path: it skips the singleton guard and never
/// binds the adapter socket, so it cannot steal it out from under the daemon
/// either.
///
/// Built through raw `Cp::new`/`Cp::open` rather than `CpBuilder`: the whole
/// point here is observing the *second* construction come back `Err` with a
/// message naming the guard, and `CpBuilder::bind` panics on that failure
/// instead of handing it back — there is nothing for this test to assert on
/// through it.
#[test]
fn a_one_shot_cp_open_works_alongside_a_running_daemons_singleton_guard() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("cp.sock");
    std::mem::forget(std::os::unix::net::UnixListener::bind(&sock).unwrap());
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

    // Stands in for `tunel-cp serve`: holds the singleton guard for as long
    // as this `Cp` lives.
    let daemon = Cp::new(cfg.clone(), Arc::new(ChildLauncher::default())).unwrap();

    // A second full daemon construction on the same config is exactly the
    // collision the guard exists to prevent.
    assert!(
        Cp::new(cfg.clone(), Arc::new(ChildLauncher::default())).is_err(),
        "a second daemon must not be able to take the same adapter socket"
    );

    // But the CLI's one-shot path must not be turned away by the same guard:
    // it never touches the adapter socket at all.
    let launcher = Arc::new(ChildLauncher::default());
    let _residents = Residents::new(launcher.clone(), cfg.registry_path.clone());
    let cli = Cp::open(cfg, launcher)
        .expect("a one-shot CLI command must not collide with a running daemon's singleton guard");

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cli.start_resident(&proj, &mandate, Some("x")).unwrap();
    // The registry is shared on disk under its own flock, so the daemon
    // reads back exactly what the CLI process wrote.
    assert!(daemon.registry_state(&id).is_some());
}

/// `stop_resident` answers `Ok("failed")` when the launcher could not confirm
/// the kill — that is not a mechanical failure `?` catches, so `handoff` has
/// to check the result itself. Without that check, a stop that never landed
/// would still be followed by a printed `claude --resume` line and a record
/// saying the session had been handed over: the operator opens a second
/// writer onto a transcript the old process may still be appending to.
#[test]
fn handoff_refuses_when_the_stop_cannot_be_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = Arc::new(UnconfirmedStopLauncher::default());
    let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
    let _residents = Residents::new(launcher.inner.clone(), builder.config().registry_path);
    leak_tunnel_socket(&builder);
    let cp = builder.bind();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-unconfirmed").unwrap();

    let err = cp
        .handoff(&id)
        .expect_err("a stop that could not be confirmed must not be handed over");
    assert!(
        err.to_string().contains("could not be confirmed stopped"),
        "error should explain the stop was not confirmed: {err}"
    );
    assert_ne!(
        cp.registry_state(&id).unwrap(),
        ResidentState::HandedOff,
        "an unconfirmed stop must never be marked handed off"
    );
    // The declaration is taken back to a state that still refuses pick-up and
    // removal, which is the property that matters — not necessarily the exact
    // state the record held first. A kill in flight does not record what it
    // was declared over, so there is one put-back target for it, and it
    // carries the account the phone shows beside the row.
    assert_eq!(
        cp.registry_state(&id).unwrap(),
        ResidentState::Running,
        "an unconfirmed stop left the record somewhere the phone could pick up"
    );
    assert_eq!(
        cp.record(&id).and_then(|r| r.reason).as_deref(),
        Some("Handoff failed — may still be running"),
        "the record was put back with no account of why"
    );
}

/// Reports that the stop could not be confirmed, but records the resident as
/// stopped first — which is what a reconciliation pass in the *other* process
/// does when it finds the unit gone, well inside the stop's own confirmation
/// deadline. Everything else is the real `ChildLauncher`.
struct StopRecordedElsewhere {
    registry_path: std::path::PathBuf,
    inner: Arc<ChildLauncher>,
}

impl ResidentLauncher for StopRecordedElsewhere {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.inner.launch(spec)
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        let mut registry = Registry::load_or_create(&self.registry_path)?;
        let ids: Vec<String> = registry
            .list()
            .into_iter()
            .map(|r| r.model_id.clone())
            .collect();
        for id in ids {
            registry.apply(
                &id,
                &tunel_cp::lifecycle::Event::Swept {
                    liveness: Liveness::Gone,
                },
            )?;
        }
        Ok(StopOutcome::Failed("unconfirmed".into()))
    }

    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()> {
        self.inner.verify_peer(model_id, peer)
    }

    fn liveness(&self, unit: &str) -> Liveness {
        self.inner.liveness(unit)
    }
}

/// A handoff declares `handing-off` before the kill, so that the process
/// watching the resident's connection reads why it died rather than
/// announcing the session as ended. When the kill is then not confirmed, that
/// declaration has to be taken back — but only from the state it wrote.
/// Seconds pass between the two, and anything that moved the record on in
/// that time knew something newer: here, the resident's death being recorded.
/// Writing back unconditionally puts `running` on a session that is over, and
/// nothing contradicts it for a minute — the close path has already had its
/// say, and reconciliation leaves a record inside its startup deadline alone.
/// The phone is meanwhile left offering to chat with a dead process, on a row
/// `forget` refuses to remove.
#[test]
fn an_unconfirmed_handoff_does_not_put_back_a_state_something_else_has_moved_on() {
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path());
    let registry_path = builder.config().registry_path;
    let launcher = Arc::new(StopRecordedElsewhere {
        registry_path,
        inner: Arc::new(ChildLauncher::default()),
    });
    let _residents = Residents::new(launcher.inner.clone(), builder.config().registry_path);
    let builder = builder.launcher(launcher);
    leak_tunnel_socket(&builder);
    let cp = builder.bind();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-raced").unwrap();

    cp.handoff(&id)
        .expect_err("a stop that could not be confirmed must not be handed over");

    assert_eq!(
        cp.registry_state(&id).unwrap(),
        ResidentState::Stopped,
        "the resident's death was recorded while the stop was still trying, and \
         putting the declaration back overwrote it"
    );
}

/// A resident that is still `Running` was launched with a `prompt`, not
/// `--resume`, so its command line never carries the session id and
/// `session_in_use`'s process scan cannot see it. The registry's own state is
/// what has to catch this case: `resume` must refuse anything other than
/// `HandedOff` or `Stopped`, or a plain operator mistake — resuming a model
/// that was never handed off — launches a second writer onto a transcript the
/// first process is still appending to.
#[test]
fn resume_refuses_a_still_running_resident() {
    let dir = tempfile::tempdir().unwrap();
    let (cp, registry_path, _residents) = cp(dir.path());
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-running").unwrap();

    // Stands in for the harness's own session-init report (see
    // `on_shim_message`), since this test drives no real shim connection.
    {
        let mut registry = Registry::load_or_create(&registry_path).unwrap();
        registry
            .apply(&id, &tunel_cp::lifecycle::Event::HarnessSpoke)
            .unwrap();
    }

    let err = cp
        .resume(&id)
        .expect_err("resuming a running resident would start a second writer on its transcript");
    assert!(
        err.to_string().contains("running"),
        "error should name the current state: {err}"
    );
    assert_eq!(
        cp.registry_state(&id).unwrap(),
        ResidentState::Running,
        "a refused resume must not change the recorded state"
    );
}

/// A pick-up and a `forget` ask the second-writer check for deliberately
/// different rules, and this is the half that must stay narrow.
///
/// `forget` also treats an untargeted `codex resume` running in the resident's
/// directory as a holder, because it is about to delete a trace nothing can put
/// back and a wrong refusal only costs a retry. A pick-up is the common path
/// and cannot afford that trade: `codex resume --last` in that directory may be
/// sitting on an entirely different thread, and an open picker holds nothing at
/// all — so a pick-up refused on that evidence is friction with no cause the
/// operator can see. The assertion before the pick-up is what keeps this test
/// from passing vacuously: the process really is one the wider rule would call
/// a holder.
#[test]
fn a_pick_up_is_not_refused_for_an_untargeted_codex_resume_in_the_directory() {
    use std::os::unix::process::CommandExt as _;

    let dir = tempfile::tempdir().unwrap();
    // The check reads `argv[0]`'s file name, so the configured binary has to be
    // called `codex` for a Codex command line to be recognised at all. A copy
    // of the app-server fixture under that name is both: a real thing the
    // launcher can spawn, and the right name.
    let codex_bin = dir.path().join("codex");
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/fake-codex-app-server.sh"
        ),
        &codex_bin,
    )
    .unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let builder = CpBuilder::new(dir.path())
        .launcher(launcher.clone())
        .codex_bin(codex_bin.to_str().unwrap());
    let _residents = Residents::new(launcher.inner.clone(), builder.config().registry_path);
    leak_tunnel_socket(&builder);
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(proj.join("agents")).unwrap();
    std::fs::write(proj.join("agents/mandate.md"), "x").unwrap();
    // UUID-shaped, as the app-server mints them, and carrying this process's id
    // so a concurrently running test's stand-in cannot answer for it.
    let session_id = format!("01a030e8-0c10-7932-93a2-{:012x}", std::process::id());
    {
        let mut registry = Registry::load_or_create(&registry_path).unwrap();
        registry
            .insert(ResidentRecord {
                model_id: "m-codex".into(),
                unit: unit_for("m-codex"),
                dir: proj.clone(),
                mandate_path: proj.join("agents/mandate.md"),
                session_id: Some(session_id.clone()),
                state: ResidentState::HandedOff,
                last_trace_ts: 0,
                disk_bytes: 0,
                reason: None,
                created_at: 0,
                state_since: 0,
                legacy_declared_at: None,
                marks_owed: Vec::new(),
                imported_through: None,
                import_owed: None,
                harness: proto::harness::Harness::Codex,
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

    // `sh <name>` runs the script of that name from the process's own working
    // directory, so this is a process whose argv is exactly `codex resume
    // --last` and whose `cwd` is exactly the resident's worktree.
    std::fs::write(proj.join("resume"), "sleep 30\n").unwrap();
    let _keyboard = owned_group::Group::spawn(
        std::process::Command::new("sh")
            .arg0("codex")
            .arg("resume")
            .arg("--last")
            .current_dir(&proj),
    );
    // Until it does, this test would pass with the pick-up's narrow rule
    // widened.
    let wider_rule = tunel_cp::daemon::HolderRule::IdNamedOrUntargetedResume {
        harness: proto::harness::Harness::Codex,
        dir: &proj,
    };
    wait_past(
        PROCESS_START,
        "the stand-in to be one a forget is refused for",
        || Ok(tunel_cp::daemon::session_in_use(&session_id, &codex_bin, wider_rule).then_some(())),
    );

    cp.resume("m-codex")
        .expect("a pick-up must not be refused for a resume that names no thread");
    assert_eq!(
        *launcher.last_resume.lock().expect("last_resume"),
        Some(session_id),
        "the pick-up never reached the launcher"
    );
}

/// Writes the config a `start` run by the real binary reads.
///
/// `resident_bin` is the fixture that records its pid in the project directory
/// and exits, so a launch leaves behind a file proving it happened without
/// leaving a process behind that outlives the test.
fn start_config(dir: &std::path::Path) -> std::path::PathBuf {
    let cfg_path = dir.join("cp.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "registry_path = {0:?}\nstore_dir = {1:?}\nadapter_socket = {2:?}\n\
             tunnel_socket = {3:?}\nresident_bin = {4:?}\n",
            dir.join("registry.json"),
            dir.join("traces"),
            dir.join("adapter.sock"),
            dir.join("cp.sock"),
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/resident-exits-immediately.sh"
            ),
        ),
    )
    .unwrap();
    cfg_path
}

/// A project directory with the mandate `start` reads by default.
fn start_project(dir: &std::path::Path) -> std::path::PathBuf {
    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("agents")).unwrap();
    std::fs::write(proj.join("agents/mandate.md"), "x").unwrap();
    proj
}

/// Runs the real binary's `start`, the way an operator at a keyboard does, and
/// returns its status with what it wrote to each stream.
///
/// The streams are files rather than pipes on purpose: a resident inherits
/// `start`'s stdout, so reading a pipe to EOF would wait for the resident to
/// die rather than for the command to return.
fn run_start(
    cfg_path: &std::path::Path,
    out_dir: &std::path::Path,
    args: &[&str],
) -> (std::process::ExitStatus, String, String) {
    let out_path = out_dir.join("start.out");
    let err_path = out_dir.join("start.err");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
        .arg("--config")
        .arg(cfg_path)
        .arg("--no-systemd")
        .arg("start")
        .args(args)
        .stdout(std::fs::File::create(&out_path).unwrap())
        .stderr(std::fs::File::create(&err_path).unwrap())
        .status()
        .unwrap();
    (
        status,
        std::fs::read_to_string(&out_path).unwrap(),
        std::fs::read_to_string(&err_path).unwrap(),
    )
}

/// The harness a resident becomes is decided at launch and never again, so the
/// desk needs a way to say it. Asserted on the registry rather than on the
/// launcher, because the registry is what every later resume, handoff and
/// pick-up reads.
#[test]
fn start_records_the_harness_the_operator_named() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = start_config(dir.path());
    let proj = start_project(dir.path());

    let (status, stdout, stderr) = run_start(
        &cfg_path,
        dir.path(),
        &["--dir", proj.to_str().unwrap(), "--harness", "codex"],
    );
    assert!(status.success(), "`start --harness codex` failed: {stderr}");

    let registry = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    let rows = registry.list();
    assert_eq!(rows.len(), 1, "expected exactly one resident: {rows:?}");
    assert_eq!(
        rows[0].harness,
        proto::harness::Harness::Codex,
        "the operator named codex and the registry recorded {}",
        rows[0].harness.as_str()
    );
    assert_eq!(
        stdout.trim(),
        rows[0].model_id,
        "`start` prints the id it registered"
    );
    // Waited for: `start` returns when the spawn succeeds, so the resident is
    // still on its way to recording its pid when the command exits.
    wait_past(
        PROCESS_START,
        "the registered resident to be launched",
        || Ok(proj.join("shim.pid").exists().then_some(())),
    );
}

/// The flag is an addition, not a change: a desk that says nothing still gets
/// what `start` has always started.
#[test]
fn start_with_no_harness_named_starts_the_one_it_always_has() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = start_config(dir.path());
    let proj = start_project(dir.path());

    let (status, _stdout, stderr) =
        run_start(&cfg_path, dir.path(), &["--dir", proj.to_str().unwrap()]);
    assert!(status.success(), "`start` failed: {stderr}");

    let registry = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    let rows = registry.list();
    assert_eq!(rows.len(), 1, "expected exactly one resident: {rows:?}");
    assert_eq!(
        rows[0].harness,
        proto::harness::Harness::ClaudeCode,
        "a start naming no harness must stay the Claude start it was"
    );
}

/// A launch gives a process write authority over a directory, so a word this
/// build does not know is refused by name before anything is started — not
/// quietly turned into the default, which would hand the directory to a
/// different harness than the operator asked for.
#[test]
fn start_refuses_a_harness_word_it_does_not_know_and_launches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = start_config(dir.path());
    let proj = start_project(dir.path());

    let (status, _stdout, stderr) = run_start(
        &cfg_path,
        dir.path(),
        &["--dir", proj.to_str().unwrap(), "--harness", "gpt-5-cli"],
    );
    assert!(
        !status.success(),
        "`start --harness gpt-5-cli` started something: {stderr}"
    );
    assert!(
        stderr.contains("gpt-5-cli"),
        "the refusal must name the word that was wrong: {stderr}"
    );
    // Looked at once, where the passing case waits: the spawn happens inside
    // the command, so a process that has already exited refusing the word can
    // no longer start one.
    assert!(
        !proj.join("shim.pid").exists(),
        "a refused start launched a resident anyway"
    );
    let registry = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    assert!(
        registry.list().is_empty(),
        "a refused start registered a resident: {:?}",
        registry.list()
    );
}

/// `tunel-cp tail` follows a channel by remembering how far into the file it
/// has read. The store now rewrites that file with its oldest records dropped
/// once the channel passes its cap — so the file gets *shorter*, and a
/// remembered offset past the new end reads nothing at all.
///
/// Without the reset this is silent and permanent: the command stays up, the
/// resident goes on talking, and nothing is ever printed again. Which is the
/// worst shape a defect can take on a diagnostic tool — the thing you reach
/// for when a resident has gone quiet is itself the thing that has gone quiet.
#[test]
fn tail_keeps_following_a_channel_the_store_has_evicted_from() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("traces");
    let cfg_path = dir.path().join("cp.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "registry_path = {0:?}\nstore_dir = {1:?}\nadapter_socket = {2:?}\n\
             tunnel_socket = {3:?}\nresident_bin = {4:?}\nheartbeat_ms = 5000\n",
            dir.path().join("registry.json"),
            store_dir,
            dir.path().join("adapter.sock"),
            dir.path().join("cp.sock"),
            dir.path().join("tunel-resident"),
        ),
    )
    .unwrap();

    let channel = "trace/m1";
    let record = |text: &str| proto::frame::Frame {
        v: proto::frame::PROTO_V,
        channel: channel.to_string(),
        model_id: Some("m1".to_string()),
        seq: 0,
        ts: 7,
        kind: "trace".to_string(),
        content_type: "application/json".to_string(),
        body: Some(serde_json::json!({ "text": text })),
        blob_ref: None,
        part: None,
        parts: None,
    };

    // Enough to put the follower's offset well past where the cap will later
    // cut the file. Written uncapped, because the point is a follower that has
    // already read a long file, not one watching it be trimmed.
    {
        let store = tunel_cp::store::TraceStore::open(&store_dir, u64::MAX).unwrap();
        for i in 0..200 {
            store.append(record(&format!("before-{i:03}"))).unwrap();
        }
    }

    let mut child = Reap(
        std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
            .arg("--config")
            .arg(&cfg_path)
            .args(["tail", "m1"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        let seen = seen.clone();
        let out = child.0.stdout.take().unwrap();
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                seen.lock().unwrap().push_str(&line);
                seen.lock().unwrap().push('\n');
            }
        });
    }
    let saw = |needle: &str| Ok(seen.lock().unwrap().contains(needle).then_some(()));
    wait_past(
        PROCESS_START,
        "`tail` to print the records already on disk",
        || saw("before-199"),
    );

    // Now the eviction. A cap far below the file's size takes it down to its
    // floor on the next append, which is exactly what a long-running resident
    // does to its own trace.
    let store = tunel_cp::store::TraceStore::open(&store_dir, 4_000).unwrap();
    store.append(record("trigger")).unwrap();
    wait(
        "the channel to be evicted, without which nothing is proved",
        || Ok((store.disk_bytes(channel) <= 4_000).then_some(())),
    );
    // Written after the shrink, so nothing but the reset can deliver it.
    store.append(record("after-the-eviction")).unwrap();
    wait(
        "`tail` to keep following the channel the store evicted from",
        || saw("after-the-eviction"),
    );
}

/// The desk's pick-up on a server whose sandbox cannot be used says what to
/// do about it, in the same sentence the phone shows, and never that the
/// resident "was not resumed" for a word the operator has to look up. The
/// development launcher runs no sandbox, so the debug-only switch stands in
/// for a missing one, as it does for the walkthrough.
#[test]
fn a_desk_pick_up_on_a_server_without_its_sandbox_prints_the_sentence() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/cli-sandbox");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(&root).unwrap();
    let cfg_path = start_config(dir.path());
    let proj = start_project(dir.path());
    tunel_cp::testing::register_resident_with(
        &dir.path().join("registry.json"),
        "proj-sbx1",
        ResidentState::Stopped,
        |record| {
            record.dir = proj.clone();
            record.mandate_path = proj.join("agents/mandate.md");
            record.session_id = Some("sess-desk-sandbox-1".into());
        },
    );
    let switch = dir.path().join("refuse-sandbox");
    std::fs::write(&switch, "").unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
        .arg("--config")
        .arg(&cfg_path)
        .arg("--no-systemd")
        .arg("resume")
        .arg("proj-sbx1")
        .env(
            tunel_cp::sandbox_policy::TEST_ONLY_SANDBOX_REFUSAL_ENV,
            &switch,
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "Error: The sandbox on the server is missing or out of date. \
             Run the installer again at the desk."
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("was not resumed"), "{stderr}");
}

/// The desk's start on a server without its sandbox prints the same sentence
/// the phone shows, first, and keeps the technical cause beneath it.
#[test]
fn a_desk_start_on_a_server_without_its_sandbox_prints_the_sentence() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/cli-sandbox");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(&root).unwrap();
    let cfg_path = start_config(dir.path());
    let proj = start_project(dir.path());
    let switch = dir.path().join("refuse-sandbox");
    std::fs::write(&switch, "").unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
        .arg("--config")
        .arg(&cfg_path)
        .arg("--no-systemd")
        .arg("start")
        .arg("--dir")
        .arg(&proj)
        .arg("--mandate")
        .arg(proj.join("agents/mandate.md"))
        .env(
            tunel_cp::sandbox_policy::TEST_ONLY_SANDBOX_REFUSAL_ENV,
            &switch,
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "Error: The sandbox on the server is missing or out of date. \
             Run the installer again at the desk."
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains(tunel_cp::sandbox_policy::TEST_ONLY_SANDBOX_REFUSAL_ENV),
        "the cause is kept beneath the sentence: {stderr}"
    );
}

/// `tunel-cp sandbox-interface` prints the version the sandbox crate declares
/// and needs no config, because the staging script runs it on a bare checkout.
///
/// Mutation: print a different number from the subcommand. Run: the equality
/// assertion fails.
#[test]
fn sandbox_interface_prints_the_sandbox_crates_version_without_a_config() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
        .args(["--config", "/nonexistent/cp.toml", "sandbox-interface"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        tunel_sandbox::policy::INTERFACE_VERSION.to_string()
    );
}

#[test]
fn private_tmp_prerequisite_is_available_without_a_config() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
        .args([
            "--config",
            "/nonexistent/cp.toml",
            "check-private-tmp",
            "--help",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "private tmp protection command absent: {out:?}"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("check-private-tmp"));

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
        .args(["--config", "/nonexistent/cp.toml", "check-private-tmp"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("reading the config at"),
        "private tmp prerequisite loaded the config: {stderr}"
    );
    assert!(
        out.status.success() || stderr.contains("the sandbox cannot be used:"),
        "expected protection success or SandboxUnavailable refusal: {out:?}"
    );
}
