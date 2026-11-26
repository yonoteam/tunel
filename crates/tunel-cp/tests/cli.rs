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

/// The helper keeps the tunnel socket path present for tests that never run a link accept loop.
fn leak_tunnel_socket(builder: &CpBuilder) {
    std::mem::forget(
        std::os::unix::net::UnixListener::bind(&builder.config().tunnel_socket).unwrap(),
    );
}

#[path = "support/group.rs"]
mod owned_group;

/// Reap the child even after a failed wait so a test panic cannot leave it running.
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

/// Return `StopOutcome::Failed` to model a unit still alive at the stop deadline. Ordinary
/// `ChildLauncher::stop` confirms termination and cannot exercise an unconfirmed stop.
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

    /// The resident is a real child, so peer verification must still use the inner launcher.
    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()> {
        self.inner.verify_peer(model_id, peer)
    }

    /// The function uses the inner launcher's liveness for the real child.
    fn liveness(&self, unit: &str) -> Liveness {
        self.inner.liveness(unit)
    }
}

/// The launcher records resume intent at the launcher boundary rather than exposing internal `Cp` state.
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

/// Drive every real subcommand because validation restricted to `serve` would leave one-shot
/// commands accepting invalid config. Use zero heartbeat: it is a valid `u64` rejected only by
/// validation, while a negative value fails decoding. Supply otherwise valid arguments so
/// command-line rejection cannot satisfy the test. A valid `stop` could stop a resident.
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
        // Bound the wait because `serve` would run indefinitely if a regression accepted this
        // config.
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
    // The map must distinguish an intentional handoff from a crash.
    assert_eq!(cp.registry_state(&id).unwrap(), ResidentState::HandedOff);
}

// Handoff trace marks are tested in `tests/alerts.rs` with a serving daemon and a separate
// `Cp::open` handle. This file's `cp()` helper binds the adapter socket without accepting
// connections.

// The one-shot no-trace-write invariant is tested in `tests/import_on_resume.rs` with an
// actual transcript and a mutex around `HOME` changes. Without a transcript, an empty store
// proves only that import found no file. Do not change process-wide `HOME` here: these tests
// launch children that inherit it.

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

/// Set a nonzero old `state_since` so reconciliation tests actually cross the startup
/// deadline. Zero triggers legacy timestamp migration on load. Match `last_trace_ts` to avoid
/// a record that appears to have spoken after the state change. The equivalent helper in
/// `tests/daemon.rs` serves a separate test binary.
fn age_record(registry_path: &std::path::Path, model_id: &str) {
    let long_ago = proto::frame::now_ms() - 120_000;
    let mut registry = tunel_cp::registry::Registry::load_or_create(registry_path).unwrap();
    registry.touch_state(model_id, long_ago).unwrap();
    registry.touch_trace(model_id, long_ago).unwrap();
}

/// A resume must refresh `state_since` before reconciliation. Otherwise the old stopped
/// timestamp exceeds the startup deadline while the new shim is still connecting, allowing a
/// `StartupDeadlinePassed` event to stop the record.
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
    // Age the handed-off record so this test fails if resume does not refresh its startup
    // timestamp.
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

/// Canonicalise directory grouping while retaining independent resident identities.
#[test]
fn a_second_start_through_the_canonical_spelling_shares_the_same_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let (cp, _, _residents) = cp(dir.path());
    let real = dir.path().join("real");
    std::fs::create_dir_all(&real).unwrap();
    let linked = dir.path().join("linked");
    std::os::unix::fs::symlink(&real, &linked).unwrap();

    // Use the spelling a typed `--dir` can supply through a symlinked ancestor.
    let proj_via_link = linked.join("proj");
    std::fs::create_dir_all(&proj_via_link).unwrap();
    let mandate = proj_via_link.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cp
        .start_resident(&proj_via_link, &mandate, Some("x"))
        .unwrap();

    // Use the canonical spelling supplied by phone browse and launch.
    let proj_canonical = real.join("proj").canonicalize().unwrap();
    let second = cp
        .start_resident(&proj_canonical, &mandate, Some("x"))
        .unwrap();
    assert_ne!(id, second);
    assert_eq!(cp.record(&id).unwrap().dir, cp.record(&second).unwrap().dir);
}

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

/// One-shot commands must use `Cp::open` alongside the daemon's singleton guard without
/// binding its adapter socket. Construct `Cp` directly because `CpBuilder::bind` panics on a
/// second-daemon error, preventing inspection of that refusal.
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
        // Use default ceilings because this case tests singleton admission rather than
        // resource limits.
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    };

    // Hold the daemon singleton guard throughout the one-shot command.
    let daemon = Cp::new(cfg.clone(), Arc::new(ChildLauncher::default())).unwrap();

    assert!(
        Cp::new(cfg.clone(), Arc::new(ChildLauncher::default())).is_err(),
        "a second daemon must not be able to take the same adapter socket"
    );

    // The one-shot constructor must bypass the singleton guard without binding the adapter
    // socket.
    let launcher = Arc::new(ChildLauncher::default());
    let _residents = Residents::new(launcher.clone(), cfg.registry_path.clone());
    let cli = Cp::open(cfg, launcher)
        .expect("a one-shot CLI command must not collide with a running daemon's singleton guard");

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let id = cli.start_resident(&proj, &mandate, Some("x")).unwrap();
    // The daemon must read the CLI's registry update through the shared file and its flock.
    assert!(daemon.registry_state(&id).is_some());
}

/// The stop returns `Ok("failed")` when termination is unconfirmed, so `?` alone cannot detect
/// failure. Handoff must inspect the word before printing a resume command, or the operator
/// could start a second writer while the original process still appends to the transcript.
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
    // An unconfirmed handoff returns to `Running` with an explanation, preserving the refusal
    // of pick-up and removal. The in-flight handoff does not retain its prior state.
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

/// The launcher models another process recording `Stopped` during the stop confirmation window, followed by
/// an unconfirmed launcher result. Other operations use the real `ChildLauncher`.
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

/// The control plane records `HandingOff` before killing so the daemon does not announce an ordinary session end.
/// If termination is unconfirmed, revert only that state. A concurrent sweep can already have
/// recorded `Stopped`. Overwriting it with `Running` offers chat to a dead process and blocks
/// removal until reconciliation corrects it.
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

/// A prompt-launched resident has no session id in its command line, so the process scan
/// cannot detect it as a session holder. Registry state must refuse resume outside `HandedOff`
/// or `Stopped` to prevent a second transcript writer.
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

    // Apply `HarnessSpoke` because no real shim sends the session-init report in this test.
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

/// Pick-up uses `HolderRule::IdNamed`. Forget also blocks on an untargeted Codex resume in the
/// directory because deletion is irreversible. That wider rule would incorrectly block
/// ordinary pick-up for another thread or an open picker. Verify the process matches the wider
/// rule first so a failed fixture cannot make the narrow-rule assertion pass.
#[test]
fn a_pick_up_is_not_refused_for_an_untargeted_codex_resume_in_the_directory() {
    use std::os::unix::process::CommandExt as _;

    let dir = tempfile::tempdir().unwrap();
    // The process check compares the file name of `argv[0]`, so copy the executable fixture
    // under the name `codex`.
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
    // Include the process id in a UUID-shaped session id so concurrent stand-ins cannot match
    // it.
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

    // Run the script through `sh` with argv `codex resume --last` and the resident directory
    // as cwd.
    std::fs::write(proj.join("resume"), "sleep 30\n").unwrap();
    let _keyboard = owned_group::Group::spawn(
        std::process::Command::new("sh")
            .arg0("codex")
            .arg("resume")
            .arg("--last")
            .current_dir(&proj),
    );
    // Verify the stand-in matches the wider forget rule before checking pick-up's narrower
    // rule.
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

/// The configuration uses a resident fixture that records its pid and exits, proving launch without leaving a
/// child running.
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

fn start_project(dir: &std::path::Path) -> std::path::PathBuf {
    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("agents")).unwrap();
    std::fs::write(proj.join("agents/mandate.md"), "x").unwrap();
    proj
}

/// Capture streams in files: a resident inherits `start`'s stdout, so reading a pipe to EOF
/// would wait for the resident to exit rather than for the CLI command.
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

/// Check the registry because later resume and handoff operations read the harness choice
/// there.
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
    // The command returns after spawning, before the child necessarily writes its pid.
    wait_past(
        PROCESS_START,
        "the registered resident to be launched",
        || Ok(proj.join("shim.pid").exists().then_some(())),
    );
}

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

/// The CLI rejects an unknown harness before granting a process write authority over the directory.
/// Defaulting would start a different harness than the operator requested.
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
    // No wait is needed after refusal: spawning occurs within the command, which has already
    // exited.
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

/// Eviction shortens the trace file. A follower must reset an offset beyond its new end, or
/// `tail` stays running while printing no subsequent records.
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

    // Seed without eviction so the follower first advances past the offset that the later cap
    // will retain.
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

    // Append under a low cap to trigger the same eviction a long-running resident causes.
    let store = tunel_cp::store::TraceStore::open(&store_dir, 4_000).unwrap();
    store.append(record("trigger")).unwrap();
    wait(
        "the channel to be evicted, without which nothing is proved",
        || Ok((store.disk_bytes(channel) <= 4_000).then_some(())),
    );
    // Append after the shrink so the follower must reset its offset to read this record.
    store.append(record("after-the-eviction")).unwrap();
    wait(
        "`tail` to keep following the channel the store evicted from",
        || saw("after-the-eviction"),
    );
}

/// The debug-only switch models an unavailable sandbox because the development launcher does
/// not use one. The desk pick-up must print the phone's repair guidance rather than only a
/// refusal code.
/// Saying the resident "was not resumed" leaves the operator with a code to look up.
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

/// The CLI shows the phone's sandbox repair guidance before the technical cause on a desk start.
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

/// The staging script runs `sandbox-interface` on a bare checkout, so it must print the
/// sandbox crate's version without loading config.
///
/// Mutation: printing a different version from the subcommand failed the equality assertion.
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
