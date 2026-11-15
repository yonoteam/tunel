use proto::testing::{wait, wait_past, PROCESS_START};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tunel_cp::launcher::{
    cgroup_names_unit, oom_journal_argv, parse_main_pid, parse_oom_kill, parse_start_ticks,
    parse_unit_processes, parse_unit_state, stop_plan, systemd_run_argv, validate_unit_name,
    verify_resident_peer, ChildLauncher, LaunchSpec, Liveness, Peer, PeerFacts, Ran,
    ResidentLauncher, ResidentLimits, StopOutcome, SystemdLauncher,
};

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures")).join(name)
}

fn spec(dir: &std::path::Path, sock: &std::path::Path) -> LaunchSpec {
    LaunchSpec {
        model_id: "m1".into(),
        unit: "resident-m1.service".into(),
        dir: dir.to_path_buf(),
        resident_bin: std::path::PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
        harness_bin: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh").into(),
        harness: proto::harness::Harness::ClaudeCode,
        adapter_socket: sock.to_path_buf(),
        tunnel_socket: dir.join("cp.sock"),
        registry_path: dir.join("registry.json"),
        store_dir: dir.join("traces"),
        user: "tester".into(),
        home: "/home/tester".into(),
        prompt: Some("go".into()),
        resume: None,
        allowed_tools: Some("Bash Edit".into()),
        harness_model: None,
        provider: None,
        authority_generation: None,
        authority_policy: None,
        limits: ResidentLimits::default(),
    }
}

fn has(argv: &[String], element: &str) -> bool {
    argv.iter().any(|a| a == element)
}

/// A `systemctl` command's verb: the first non-flag argument after the program
/// name. Found rather than indexed, so adding or removing a flag such as
/// `--user` cannot silently make an assertion read a different word.
fn verb(argv: &[String]) -> &str {
    argv[1..]
        .iter()
        .find(|a| !a.starts_with('-'))
        .unwrap_or_else(|| panic!("no verb in {argv:?}"))
}

/// The value that follows a flag. Asserting on argument *elements* rather than
/// on the joined command line is what makes a flag with a missing value fail.
fn value_after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let i = argv.iter().position(|a| a == flag)?;
    argv.get(i + 1).map(String::as_str)
}

/// The single argument beginning with `prefix`.
fn arg_with_prefix<'a>(argv: &'a [String], prefix: &str) -> &'a str {
    let mut found = argv.iter().filter(|a| a.starts_with(prefix));
    let first = found
        .next()
        .unwrap_or_else(|| panic!("no {prefix} in {argv:?}"));
    assert!(found.next().is_none(), "{prefix} appears twice in {argv:?}");
    first
}

/// A pid that exists and is not a reaped-but-unwaited zombie.
fn pid_is_alive(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // The comm field can contain anything, including ')', so the state field is
    // found from the last ')'.
    let Some((_, after)) = stat.rsplit_once(')') else {
        return false;
    };
    !after.trim_start().starts_with('Z')
}

/// The pid out of a launch record beside the adapter socket, which holds
/// `<pid> <start ticks>` rather than the bare number a fixture's pidfile does.
fn record_pid(path: &std::path::Path) -> i32 {
    let text = written(path);
    text.split_whitespace()
        .next()
        .expect("a pid in the launch record")
        .parse()
        .expect("a pid")
}

fn read_pid(path: &std::path::Path) -> i32 {
    written(path).trim().parse().expect("a pid")
}

/// A file the launched process writes once it is up.
#[track_caller]
fn written(path: &std::path::Path) -> String {
    wait_past(PROCESS_START, &path.display().to_string(), || {
        Ok(std::fs::read_to_string(path)
            .ok()
            .filter(|text| !text.is_empty()))
    })
}

/// The ceilings a resident runs under, each named rather than counted: a
/// property this systemd does not recognise is still accepted on the command
/// line, so a misspelling is a limit that silently does not exist.
#[test]
fn a_resident_is_launched_under_the_configured_ceilings() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("a.sock"));
    s.limits = ResidentLimits {
        memory_max: "5G".into(),
        tasks_max: 512,
        cpu_weight: 40,
    };
    let argv = systemd_run_argv(&s);
    assert!(has(&argv, "--slice=tunel-residents.slice"), "{argv:?}");
    // The wall, with swap denied behind it so that it is one: with swap the
    // kernel pages the cgroup out at the line and the kill waits for the
    // swapfile to fill.
    assert!(has(&argv, "--property=MemoryMax=5G"), "{argv:?}");
    assert!(has(&argv, "--property=MemorySwapMax=0"), "{argv:?}");
    // And no throttle below it. `MemoryHigh` was measured to stall a resident
    // in reclaim without killing it, and the stall got a neighbour killed by
    // `systemd-oomd` instead — `ResidentLimits` carries the measurement.
    assert!(
        !argv.iter().any(|a| a.contains("MemoryHigh")),
        "a throttle below the wall was configured: {argv:?}"
    );
    assert!(has(&argv, "--property=TasksMax=512"), "{argv:?}");
    assert!(has(&argv, "--property=CPUWeight=40"), "{argv:?}");
    // The property that protects the kill switch: a user unit may raise its
    // own OOM score and cannot lower the control plane's, so under pressure
    // the kernel prefers a resident to the process holding the stop.
    assert!(has(&argv, "--property=OOMScoreAdjust=1000"), "{argv:?}");
    // The `io` controller is not delegated to this user manager, so an
    // `IOWeight` here would be a ceiling that silently does nothing.
    assert!(
        !argv.iter().any(|a| a.contains("IOWeight")),
        "an undelegated controller was configured: {argv:?}"
    );
    // Nothing names `OOMPolicy`. Its default, `stop`, is what takes the whole
    // unit down when a *child* is the OOM victim — which is the usual shape,
    // the harness being the hungry process rather than the shim — and it is
    // what makes systemd report `oom-kill` for it at all.
    assert!(
        !argv.iter().any(|a| a.contains("OOMPolicy")),
        "the default OOM policy was overridden: {argv:?}"
    );
}

#[test]
fn approved_shared_slice_limits_cover_all_processors_without_a_throttle() {
    use std::num::NonZeroUsize;
    use tunel_cp::resident_slice::{ResidentSliceLimits, SLICE_NAME};
    assert_eq!(SLICE_NAME, "tunel-residents.slice");
    for (processors, quota) in [(1, "CPUQuota=75%"), (32, "CPUQuota=2400%")] {
        let argv = ResidentSliceLimits::approved(NonZeroUsize::new(processors).unwrap()).argv();
        assert_eq!(
            &argv[..5],
            [
                "systemctl",
                "--user",
                "set-property",
                "--runtime",
                SLICE_NAME
            ]
        );
        assert!(has(&argv, "MemoryMax=26G"));
        assert!(has(&argv, "MemorySwapMax=0"));
        assert!(has(&argv, quota));
        assert!(!argv
            .iter()
            .any(|a| a.contains("MemoryHigh") || a.contains("IOWeight")));
    }
}

#[test]
fn slice_configuration_uses_the_existing_runner_and_remembers_failure() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let launcher = SystemdLauncher::with_runner(move |argv, _| {
        recorded.lock().unwrap().push(argv.to_vec());
        Ok(Ran::exited(1, ""))
    });
    assert!(launcher.configure_resident_slice().is_err());
    assert!(launcher.configure_resident_slice().is_err());
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(verb(&calls.lock().unwrap()[0]), "set-property");
}

#[test]
fn a_failed_boundary_keeps_the_control_plane_available_and_refuses_launch_and_pickup() {
    use tunel_cp::testing::{launch_from_wire, resume_resident, CpBuilder};
    let dir = tempfile::tempdir().unwrap();
    let ready = CpBuilder::new(dir.path()).open();
    let id = ready
        .start_resident(dir.path(), &dir.path().join("mandate.md"), None)
        .unwrap();
    ready
        .stop_resident(&id, tunel_cp::daemon::StopMode::Stop)
        .unwrap();
    drop(ready);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let launcher = Arc::new(SystemdLauncher::with_runner(move |argv, _| {
        recorded.lock().unwrap().push(argv.to_vec());
        Ok(Ran::exited(1, ""))
    }));
    let cp = CpBuilder::new(dir.path())
        .browse_root(Some(dir.path().to_owned()))
        .launcher(launcher)
        .bind();
    let before = cp.record(&id).unwrap();
    let reason =
        "Tunel could not establish the shared resident safety boundary. No resident was started.";
    assert_eq!(
        launch_from_wire(&cp, ".", false).unwrap_err().to_string(),
        reason
    );
    assert_eq!(
        resume_resident(&cp, &id, None).unwrap(),
        "resource-safety-unavailable"
    );
    let after = cp.record(&id).unwrap();
    assert_eq!(
        (after.state, after.state_since),
        (before.state, before.state_since)
    );
    let link = tunel_cp::testing::collect(
        cp.clone(),
        UnixListener::bind(dir.path().join("cp.sock")).unwrap(),
    );
    let payload = serde_json::json!({ "action": "launch", "path": dir.path(), "create": false, "nonce": "safety-refused", "issued_at": proto::frame::now_ms() });
    tunel_cp::testing::deliver(
        &cp,
        proto::link::TunToCp::Inbound {
            device_id: "phone".into(),
            frame: tunel_cp::daemon::frame(
                "control",
                None,
                "launch",
                serde_json::json!({ "payload": payload.to_string(), "sig": "checked-by-tunneld" }),
            ),
        },
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    assert_eq!(
        link.bodies("launch_ack"),
        [serde_json::json!({ "nonce": "safety-refused", "result": "refused", "reason": reason })]
    );
    assert!(calls
        .lock()
        .unwrap()
        .iter()
        .all(|argv| argv[0] != "systemd-run"));
}

#[test]
fn apps_share_the_resident_slice_and_retain_their_individual_limits() {
    use tunel_cp::app::{
        launch::{app_run_argv, AppLaunch},
        manifest::{AppKind, AppSpec},
    };
    let launch = AppLaunch {
        unit: "tunel-app-8600.service".into(),
        spec: AppSpec {
            name: "test".into(),
            folder: "/workspace".into(),
            kind: AppKind::Static {
                entry: "index.html".into(),
            },
            from_manifest: false,
        },
        loopback_port: 18600,
        app_origin: "https://10.7.0.1:8600".into(),
        tunel_cp_bin: "/bin/true".into(),
        control_paths: vec![],
        limits: ResidentLimits {
            memory_max: "24G".into(),
            tasks_max: 1234,
            cpu_weight: 50,
        },
        home: "/home/tester".into(),
        reassigned: false,
    };
    let argv = app_run_argv(&launch).unwrap();
    for arg in [
        "--slice=tunel-residents.slice",
        "--property=MemoryMax=24G",
        "--property=MemorySwapMax=0",
        "--property=TasksMax=1234",
    ] {
        assert!(has(&argv, arg), "{argv:?}");
    }
    assert!(!argv
        .iter()
        .any(|a| a.contains("MemoryHigh") || a.contains("IOWeight")));
}

#[test]
fn explicit_child_mode_never_attests_or_configures_a_shared_slice() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = Arc::new(ChildLauncher::default());
    assert!(!launcher.configure_resident_slice().unwrap());
    let cp = tunel_cp::testing::CpBuilder::new(dir.path())
        .launcher(launcher)
        .bind();
    assert!(!cp.resident_slice_established());
}

#[test]
fn startup_does_not_run_the_retired_legacy_resident_migration() {
    use tunel_cp::testing::CpBuilder;
    let dir = tempfile::tempdir().unwrap();
    let seed = CpBuilder::new(dir.path())
        .launcher(Arc::new(RolloutLauncher::default()))
        .open();
    let id = seed
        .start_resident(dir.path(), &dir.path().join("mandate.md"), None)
        .unwrap();
    drop(seed);

    let launcher = Arc::new(RolloutLauncher {
        managed: true,
        ..Default::default()
    });
    let cp = CpBuilder::new(dir.path()).launcher(launcher.clone()).bind();
    wait("resource admission without the retired migration", || {
        Ok(cp.resident_slice_established().then_some(()))
    });

    assert!(launcher.stopped.lock().unwrap().is_empty());
    let record = cp.record(&id).unwrap();
    assert_eq!(record.state, tunel_cp::registry::ResidentState::Starting);
    assert_eq!(record.reason, None);
}

#[test]
fn startup_app_sweep_keeps_all_launches_closed_until_apps_are_stopped() {
    use tunel_cp::app::{
        launch::{AppLaunch, AppLauncher},
        supervisor::{AppConfig, AppSupervisor, AppUnits},
    };
    struct Apps {
        stopped: Mutex<Vec<String>>,
        entered: std::sync::mpsc::SyncSender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl AppLauncher for Apps {
        fn start(&self, _: &AppLaunch) -> anyhow::Result<()> {
            panic!("startup must not start an App")
        }
        fn stop(&self, unit: &str) -> anyhow::Result<()> {
            if unit == "tunel-app-8600.service" {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
            }
            self.stopped.lock().unwrap().push(unit.into());
            Ok(())
        }
        fn is_running(&self, _: &str) -> bool {
            true
        }
        fn running_units(&self) -> Vec<String> {
            vec![
                "tunel-app-8600.service".into(),
                "tunel-app-8601.service".into(),
            ]
        }
    }
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let launcher = Arc::new(Apps {
        stopped: Mutex::new(vec![]),
        entered: entered_tx,
        release: Mutex::new(release_rx),
    });
    let dir = tempfile::tempdir().unwrap();
    let notified = Arc::new(Mutex::new(vec![]));
    let notices = notified.clone();
    let apps = AppSupervisor::new(
        AppConfig::new(launcher.clone(), proto::app::APP_PORTS),
        AppUnits {
            tunel_cp_bin: "/bin/true".into(),
            control_paths: vec![],
            limits: ResidentLimits::default(),
            home: dir.path().into(),
            store_dir: dir.path().into(),
        },
        Arc::new(move |port| notices.lock().unwrap().push(port)),
    );
    let safety = Arc::new(tunel_cp::resident_slice::ResidentSafety::configured(Ok(
        true,
    )));
    safety.begin_rollout();
    apps.set_resident_safety(safety.clone());
    apps.stop_all_on_start();
    entered_rx.recv_timeout(proto::testing::WAIT).unwrap();
    assert!(!safety.allowed(), "residents must wait for legacy App stop");
    release_tx.send(()).unwrap();
    wait("legacy App stop and rollout admission", || {
        Ok(safety.allowed().then_some(()))
    });
    assert_eq!(
        *launcher.stopped.lock().unwrap(),
        ["tunel-app-8600.service", "tunel-app-8601.service"]
    );
    assert_eq!(
        *notified.lock().unwrap(),
        [8600, 8601],
        "existing AppStopped path must publish each stop"
    );
}

#[test]
fn a_failed_boundary_refuses_an_app_before_the_launcher_is_entered() {
    use tunel_cp::app::supervisor::{AppConfig, AppSupervisor, AppUnits, OpenRequest};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "hello").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let recorded = calls.clone();
    let launcher = tunel_cp::app::launch::SystemdAppLauncher::with_runner(move |_, _| {
        recorded.fetch_add(1, Ordering::SeqCst);
        panic!("a refused App must not contact the manager");
    });
    let apps = AppSupervisor::new(
        AppConfig::new(Arc::new(launcher), proto::app::APP_PORTS),
        AppUnits {
            tunel_cp_bin: "/bin/true".into(),
            control_paths: vec![],
            limits: ResidentLimits::default(),
            home: dir.path().into(),
            store_dir: dir.path().into(),
        },
        Arc::new(|_| {}),
    );
    apps.set_resident_safety(Arc::new(
        tunel_cp::resident_slice::ResidentSafety::configured(Err(anyhow::anyhow!("failed"))),
    ));
    let generation = apps.reserve("screen");
    assert_eq!(
        apps.open(
            generation,
            OpenRequest {
                device_id: "phone".into(),
                conn: 1,
                root: dir.path().into(),
                requested: "index.html".into(),
                tunel_origin: "https://10.7.0.1:8443".into(),
                screen: "screen".into()
            }
        ),
        Err((proto::app::AppRefusal::ResourceSafetyUnavailable, None))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[derive(Default)]
struct RolloutLauncher {
    starts: Mutex<Vec<String>>,
    stopped: Mutex<Vec<String>>,
    managed: bool,
}

#[test]
fn disk_admission_refuses_phone_desk_pickup_and_interrupt_without_moving_the_row() {
    use tunel_cp::resident_slice::{DiskDecision, DISK_EMERGENCY_REASON, DISK_UNAVAILABLE_REASON};
    use tunel_cp::testing::{launch_from_wire, resume_resident, set_disk_admission, CpBuilder};
    let temp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(RolloutLauncher::default());
    let builder = CpBuilder::new(temp.path())
        .browse_root(Some(temp.path().into()))
        .launcher(launcher.clone());
    let cp = builder.bind();
    let id = cp
        .start_resident(temp.path(), &temp.path().join("mandate.md"), None)
        .unwrap();
    cp.stop_resident(&id, tunel_cp::daemon::StopMode::Stop)
        .unwrap();
    let before = cp.record(&id).unwrap();
    for (decision, reason, word) in [
        (
            DiskDecision::Emergency,
            DISK_EMERGENCY_REASON,
            "disk-emergency",
        ),
        (
            DiskDecision::Pending,
            DISK_UNAVAILABLE_REASON,
            "disk-safety-unavailable",
        ),
    ] {
        set_disk_admission(&cp, decision);
        assert_eq!(
            launch_from_wire(&cp, ".", false).unwrap_err().to_string(),
            reason
        );
        assert_eq!(
            cp.start_resident(temp.path(), &temp.path().join("mandate.md"), None)
                .unwrap_err()
                .to_string(),
            reason
        );
        assert_eq!(resume_resident(&cp, &id, None).unwrap(), word);
        assert_eq!(
            cp.stop_resident(&id, tunel_cp::daemon::StopMode::Interrupt)
                .unwrap_err()
                .to_string(),
            reason
        );
        let after = cp.record(&id).unwrap();
        assert_eq!(
            (after.state, after.state_since),
            (before.state, before.state_since)
        );
        assert_eq!(launcher.starts.lock().unwrap().len(), 1);
    }
}

#[test]
fn managed_one_shot_reads_the_live_daemons_disk_decision_and_startup_is_unsampled() {
    use tunel_cp::resident_slice::{DiskDecision, DISK_EMERGENCY_REASON, DISK_UNAVAILABLE_REASON};
    use tunel_cp::testing::{set_disk_admission, CpBuilder};
    let temp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(RolloutLauncher {
        managed: true,
        ..Default::default()
    });
    let builder = CpBuilder::new(temp.path()).launcher(launcher.clone());
    // Call production startup directly: the builder's ordinary bind supplies
    // an explicit fake healthy sample for tests that never run daemon loops.
    let cp = tunel_cp::daemon::Cp::new(builder.config(), launcher.clone()).unwrap();
    wait("resource rollout complete", || {
        Ok(cp.resident_slice_established().then_some(()))
    });
    let desk = builder.open();
    let unmanaged = CpBuilder::new(temp.path()).open();
    let launch = || desk.start_resident(temp.path(), &temp.path().join("mandate.md"), None);
    assert_eq!(launch().unwrap_err().to_string(), DISK_UNAVAILABLE_REASON);
    assert_eq!(
        unmanaged
            .start_resident(temp.path(), &temp.path().join("mandate.md"), None)
            .unwrap_err()
            .to_string(),
        DISK_UNAVAILABLE_REASON
    );
    set_disk_admission(&cp, DiskDecision::Emergency);
    assert_eq!(launch().unwrap_err().to_string(), DISK_EMERGENCY_REASON);
    assert_eq!(
        unmanaged
            .start_resident(temp.path(), &temp.path().join("mandate.md"), None)
            .unwrap_err()
            .to_string(),
        DISK_EMERGENCY_REASON
    );
    assert!(
        cp.resident_slice_established(),
        "disk pressure is not slice-setup failure"
    );
    set_disk_admission(&cp, DiskDecision::Allowed);
    launch().unwrap();
    assert_eq!(launcher.starts.lock().unwrap().len(), 1);
}

#[test]
fn disk_refusals_reach_apps_before_process_creation() {
    use tunel_cp::app::supervisor::{AppConfig, AppSupervisor, AppUnits, OpenRequest};
    use tunel_cp::resident_slice::DiskDecision;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("index.html"), "hello").unwrap();
    let launcher = tunel_cp::app::launch::SystemdAppLauncher::with_runner(|_, _| {
        panic!("refused App entered launcher")
    });
    let apps = AppSupervisor::new(
        AppConfig::new(Arc::new(launcher), proto::app::APP_PORTS),
        AppUnits {
            tunel_cp_bin: "/bin/true".into(),
            control_paths: vec![],
            limits: ResidentLimits::default(),
            home: temp.path().into(),
            store_dir: temp.path().into(),
        },
        Arc::new(|_| {}),
    );
    let cp = tunel_cp::testing::CpBuilder::new_temp();
    apps.set_resident_safety(tunel_cp::testing::resident_safety(&cp.cp));
    for (decision, refusal) in [
        (
            DiskDecision::Emergency,
            proto::app::AppRefusal::DiskEmergency,
        ),
        (
            DiskDecision::Pending,
            proto::app::AppRefusal::DiskSafetyUnavailable,
        ),
    ] {
        tunel_cp::testing::set_disk_admission(&cp.cp, decision);
        let generation = apps.reserve("screen");
        assert_eq!(
            apps.open(
                generation,
                OpenRequest {
                    device_id: "phone".into(),
                    conn: 1,
                    root: temp.path().into(),
                    requested: "index.html".into(),
                    tunel_origin: "https://10.7.0.1:8443".into(),
                    screen: "screen".into()
                }
            ),
            Err((refusal, None))
        );
    }
    tunel_cp::testing::set_disk_admission(&cp.cp, DiskDecision::Allowed);
    tunel_cp::testing::refuse_disk_proof_writes(&cp.cp, true);
    assert!(tunel_cp::testing::try_set_disk_admission(&cp.cp, DiskDecision::Emergency).is_err());
    let generation = apps.reserve("latched-screen");
    assert_eq!(
        apps.open(
            generation,
            OpenRequest {
                device_id: "phone".into(),
                conn: 1,
                root: temp.path().into(),
                requested: "index.html".into(),
                tunel_origin: "https://10.7.0.1:8443".into(),
                screen: "latched-screen".into()
            }
        ),
        Err((proto::app::AppRefusal::DiskSafetyUnavailable, None))
    );
}

#[test]
fn final_emergency_containment_targets_only_the_shared_resident_slice() {
    let calls = Arc::new(Mutex::new(vec![]));
    let recorded = calls.clone();
    let launcher = SystemdLauncher::with_runner(move |argv, _| {
        recorded.lock().unwrap().push(argv.to_vec());
        Ok(Ran::exited(0, ""))
    });
    launcher.stop_resident_slice().unwrap();
    assert_eq!(
        *calls.lock().unwrap(),
        [vec![
            "systemctl",
            "--user",
            "stop",
            "--no-ask-password",
            "tunel-residents.slice"
        ]]
    );
}

#[test]
fn rejected_disk_proof_writes_latch_creation_until_a_later_durable_decision() {
    use tunel_cp::resident_slice::{DiskDecision, DISK_EMERGENCY_REASON, DISK_UNAVAILABLE_REASON};
    use tunel_cp::testing::{launch_from_wire, resume_resident, CpBuilder};
    let temp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(RolloutLauncher {
        managed: true,
        ..Default::default()
    });
    let builder = CpBuilder::new(temp.path())
        .browse_root(Some(temp.path().into()))
        .launcher(launcher.clone());
    let cp = builder.bind();
    wait("managed resource readiness", || {
        Ok(cp.resident_slice_established().then_some(()))
    });
    let id = cp
        .start_resident(temp.path(), &temp.path().join("mandate.md"), None)
        .unwrap();
    let mut registry =
        tunel_cp::registry::Registry::load_or_create(&builder.config().registry_path).unwrap();
    registry
        .apply(&id, &tunel_cp::lifecycle::Event::KillConfirmed)
        .unwrap();
    drop(registry);
    let before = cp.record(&id).unwrap();
    let proof = tunel_cp::lockfile::sibling(&builder.config().adapter_socket, ".pid");
    let old = std::fs::read(&proof).unwrap();
    let desk = builder.open();
    tunel_cp::testing::refuse_disk_proof_writes(&cp, true);
    assert!(tunel_cp::testing::try_set_disk_admission(&cp, DiskDecision::Emergency).is_err());
    assert_eq!(
        std::fs::read(&proof).unwrap(),
        old,
        "complete refusal leaves old Allowed bytes intact"
    );
    for handle in [&cp, &desk] {
        assert_eq!(
            handle
                .start_resident(temp.path(), &temp.path().join("mandate.md"), None)
                .unwrap_err()
                .to_string(),
            DISK_UNAVAILABLE_REASON
        );
        assert_eq!(
            launch_from_wire(handle, ".", false)
                .unwrap_err()
                .to_string(),
            DISK_UNAVAILABLE_REASON
        );
        assert_eq!(
            resume_resident(handle, &id, None).unwrap(),
            "disk-safety-unavailable"
        );
        assert_eq!(
            handle
                .stop_resident(&id, tunel_cp::daemon::StopMode::Interrupt)
                .unwrap_err()
                .to_string(),
            DISK_UNAVAILABLE_REASON
        );
    }
    let after = cp.record(&id).unwrap();
    assert_eq!(
        (after.state, after.state_since),
        (before.state, before.state_since)
    );
    assert_eq!(launcher.starts.lock().unwrap().len(), 1);
    tunel_cp::testing::refuse_disk_proof_writes(&cp, false);
    tunel_cp::testing::try_set_disk_admission(&cp, DiskDecision::Emergency).unwrap();
    assert_eq!(
        desk.start_resident(temp.path(), &temp.path().join("mandate.md"), None)
            .unwrap_err()
            .to_string(),
        DISK_EMERGENCY_REASON
    );
    tunel_cp::testing::try_set_disk_admission(&cp, DiskDecision::Allowed).unwrap();
    desk.start_resident(temp.path(), &temp.path().join("mandate.md"), None)
        .unwrap();
    assert_eq!(launcher.starts.lock().unwrap().len(), 2);
}

impl ResidentLauncher for RolloutLauncher {
    fn configure_resident_slice(&self) -> anyhow::Result<bool> {
        Ok(self.managed)
    }
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.starts.lock().unwrap().push(spec.unit.clone());
        Ok(())
    }
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        self.stopped.lock().unwrap().push(unit.into());
        Ok(StopOutcome::Stopped)
    }
    fn liveness(&self, unit: &str) -> Liveness {
        if self.stopped.lock().unwrap().iter().any(|u| u == unit) {
            Liveness::Gone
        } else {
            Liveness::Alive
        }
    }
    fn verify_peer(&self, _: &str, _: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

#[test]
fn one_shot_process_creation_requires_the_daemons_completed_rollout() {
    use tunel_cp::{
        app::launch::{AppLaunch, AppLauncher},
        testing::CpBuilder,
    };
    struct HeldAppStop {
        entered: std::sync::mpsc::SyncSender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        fail: bool,
    }
    impl AppLauncher for HeldAppStop {
        fn start(&self, _: &AppLaunch) -> anyhow::Result<()> {
            panic!("no App launch expected")
        }
        fn stop(&self, _: &str) -> anyhow::Result<()> {
            self.entered.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            anyhow::ensure!(!self.fail, "injected legacy App stop failure");
            Ok(())
        }
        fn is_running(&self, _: &str) -> bool {
            true
        }
        fn running_units(&self) -> Vec<String> {
            vec!["tunel-app-8600.service".into()]
        }
    }
    for fail in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let seed = CpBuilder::new(dir.path())
            .launcher(Arc::new(RolloutLauncher::default()))
            .open();
        let id = seed
            .start_resident(dir.path(), &dir.path().join("mandate.md"), None)
            .unwrap();
        seed.stop_resident(&id, tunel_cp::daemon::StopMode::Stop)
            .unwrap();
        {
            let mut registry =
                tunel_cp::registry::Registry::load_or_create(&dir.path().join("registry.json"))
                    .unwrap();
            let mut record = registry.get(&id).unwrap().clone();
            record.session_id = Some("one-shot-rollout-session".into());
            registry.insert(record).unwrap();
        }
        let unit = seed.record(&id).unwrap().unit;
        drop(seed);
        let launcher = Arc::new(RolloutLauncher {
            managed: true,
            stopped: Mutex::new(vec![unit]),
            ..Default::default()
        });
        let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
        let missing = builder.open();
        assert!(
            !missing.resident_slice_established(),
            "a one-shot cannot establish rollout completion without a daemon"
        );
        drop(missing);
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let daemon = CpBuilder::new(dir.path())
            .launcher(launcher.clone())
            .app_launcher(Arc::new(HeldAppStop {
                entered: entered_tx,
                release: Mutex::new(release_rx),
                fail,
            }))
            .bind();
        entered_rx.recv_timeout(proto::testing::WAIT).unwrap();
        let one_shot = builder.open();
        let before = one_shot.record(&id).unwrap();
        let reason = tunel_cp::resident_slice::UNAVAILABLE_REASON;
        assert_eq!(
            one_shot
                .start_resident(dir.path(), &dir.path().join("mandate.md"), None)
                .unwrap_err()
                .to_string(),
            reason
        );
        assert_eq!(
            tunel_cp::testing::resume_resident(&one_shot, &id, None).unwrap(),
            "resource-safety-unavailable"
        );
        assert_eq!(
            one_shot
                .stop_resident(&id, tunel_cp::daemon::StopMode::Interrupt)
                .unwrap_err()
                .to_string(),
            reason
        );
        let after = one_shot.record(&id).unwrap();
        assert_eq!(
            (after.state, after.state_since),
            (before.state, before.state_since)
        );
        assert!(launcher.starts.lock().unwrap().is_empty());
        let pid_path = tunel_cp::lockfile::sibling(&builder.config().adapter_socket, ".pid");
        let pending = std::fs::read_to_string(&pid_path).unwrap();
        let _another_one_shot = builder.open();
        assert_eq!(
            std::fs::read_to_string(&pid_path).unwrap(),
            pending,
            "a one-shot cannot publish readiness"
        );
        release_tx.send(()).unwrap();
        if fail {
            wait("failed App rollout to persist unavailable", || {
                let text = std::fs::read_to_string(&pid_path).map_err(|e| e.to_string())?;
                // This stable lock inode is updated in place; partial reads
                // during the write are refused by admission and retried here.
                let value = serde_json::from_str::<serde_json::Value>(&text).ok();
                Ok(value
                    .filter(|value| value["state"] == "unavailable")
                    .map(|_| ()))
            });
            assert!(!builder.open().resident_slice_established());
            assert_eq!(
                tunel_cp::testing::resume_resident(&one_shot, &id, None).unwrap(),
                "resource-safety-unavailable"
            );
            let after = one_shot.record(&id).unwrap();
            assert_eq!(
                (after.state, after.state_since),
                (before.state, before.state_since)
            );
        } else {
            // `finish_rollout` writes the ready proof to disk (what the
            // one-shot reads) and only then clears the daemon's own pending
            // flag, so the one-shot seeing readiness is not yet the daemon
            // seeing it. Both halves are the property, and the wait is on both.
            wait(
                "successful rollout proof to admit an already-open CLI handle, \
                 and the daemon to clear its own pending flag",
                || {
                    Ok((one_shot.resident_slice_established()
                        && daemon.resident_slice_established())
                    .then_some(()))
                },
            );
            assert_eq!(
                tunel_cp::testing::resume_resident(&one_shot, &id, None).unwrap(),
                "resumed"
            );
        }
    }
}

#[test]
fn rollout_readiness_requires_a_live_matching_daemon_and_its_singleton_lock() {
    use tunel_cp::testing::CpBuilder;
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(RolloutLauncher {
        managed: true,
        ..Default::default()
    }));
    let daemon = builder.bind();
    wait("daemon rollout proof", || {
        Ok(daemon.resident_slice_established().then_some(()))
    });
    let cli = builder.open();
    let pid_path = tunel_cp::lockfile::sibling(&builder.config().adapter_socket, ".pid");
    let ready = std::fs::read_to_string(&pid_path).unwrap();
    let proof: serde_json::Value = serde_json::from_str(&ready).unwrap();
    for (field, value) in [
        ("pid", serde_json::json!(u32::MAX)),
        ("start_ticks", serde_json::json!(0)),
        ("boot_id", serde_json::json!("previous-boot")),
        ("state", serde_json::json!("pending")),
        ("state", serde_json::json!("unavailable")),
    ] {
        let mut bad = proof.clone();
        bad[field] = value;
        std::fs::write(&pid_path, bad.to_string()).unwrap();
        assert!(
            !cli.resident_slice_established(),
            "{field} must not authorize process creation"
        );
    }
    std::fs::write(&pid_path, &ready).unwrap();
    assert!(cli.resident_slice_established());
    for malformed in ["", "123", "{"] {
        std::fs::write(&pid_path, malformed).unwrap();
        assert!(
            !cli.resident_slice_established(),
            "unreadable proof must refuse"
        );
    }
    std::fs::write(&pid_path, &ready).unwrap();
    drop(daemon);
    wait("singleton lock to be released", || {
        Ok(tunel_cp::lockfile::exclusive(&pid_path, false).ok())
    });
    assert!(
        !cli.resident_slice_established(),
        "an on-disk ready proof without live singleton ownership is stale"
    );
}

#[test]
fn daemon_restart_invalidates_readiness_before_slice_configuration_can_block() {
    use tunel_cp::testing::CpBuilder;
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(RolloutLauncher {
        managed: true,
        ..Default::default()
    }));
    let daemon = builder.bind();
    wait("first daemon rollout", || {
        Ok(daemon.resident_slice_established().then_some(()))
    });
    let cli = builder.open();
    drop(daemon);
    wait("first daemon singleton release", || {
        Ok((!cli.resident_slice_established()).then_some(()))
    });
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let release = Mutex::new(release_rx);
    let launcher = Arc::new(SystemdLauncher::with_runner(move |argv, _| {
        assert_eq!(verb(argv), "set-property");
        entered_tx.send(()).unwrap();
        release.lock().unwrap().recv().unwrap();
        Ok(Ran::exited(0, ""))
    }));
    let path = dir.path().to_owned();
    let restarting = std::thread::spawn(move || CpBuilder::new(&path).launcher(launcher).bind());
    entered_rx.recv_timeout(proto::testing::WAIT).unwrap();
    assert!(
        !cli.resident_slice_established(),
        "old ready bytes must not admit a CLI during new setup"
    );
    assert!(!builder.open().resident_slice_established());
    let proof: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(tunel_cp::lockfile::sibling(
            &builder.config().adapter_socket,
            ".pid",
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(proof["state"], "pending");
    release_tx.send(()).unwrap();
    let daemon = restarting.join().unwrap();
    wait("replacement daemon rollout", || {
        Ok(daemon.resident_slice_established().then_some(()))
    });
    assert!(cli.resident_slice_established());
}

#[test]
fn a_one_shot_cannot_override_the_daemons_failed_slice_setup() {
    use tunel_cp::testing::CpBuilder;
    let dir = tempfile::tempdir().unwrap();
    let failed = Arc::new(SystemdLauncher::with_runner(|_, _| Ok(Ran::exited(1, ""))));
    let daemon = CpBuilder::new(dir.path()).launcher(failed).bind();
    assert!(!daemon.resident_slice_established());
    let launcher = Arc::new(RolloutLauncher {
        managed: true,
        ..Default::default()
    });
    let cli = CpBuilder::new(dir.path()).launcher(launcher.clone()).open();
    assert_eq!(
        cli.start_resident(dir.path(), &dir.path().join("mandate.md"), None)
            .unwrap_err()
            .to_string(),
        tunel_cp::resident_slice::UNAVAILABLE_REASON
    );
    assert!(launcher.starts.lock().unwrap().is_empty());
}

struct AdmissionSetupGate {
    entered: std::sync::mpsc::SyncSender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

struct AdmissionLauncher {
    proof_path: std::path::PathBuf,
    setup: Option<AdmissionSetupGate>,
    starts: AtomicUsize,
}

impl ResidentLauncher for AdmissionLauncher {
    fn configure_resident_slice(&self) -> anyhow::Result<bool> {
        if let Some(gate) = &self.setup {
            gate.entered.send(()).unwrap();
            gate.release.lock().unwrap().recv().unwrap();
        }
        Ok(true)
    }
    fn launch(&self, _: &LaunchSpec) -> anyhow::Result<()> {
        let proof: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&self.proof_path).unwrap()).unwrap();
        assert_eq!(
            proof["state"], "ready",
            "no spawn may occur under pending/unavailable"
        );
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn stop(&self, _: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }
    fn liveness(&self, _: &str) -> Liveness {
        Liveness::Alive
    }
    fn verify_peer(&self, _: &str, _: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

#[test]
fn admitted_one_shot_creation_finishes_before_restart_can_invalidate_ready() {
    use tunel_cp::testing::{on_resource_admission, CpBuilder};
    for mode in ["pickup", "launch", "interrupt"] {
        let dir = tempfile::tempdir().unwrap();
        let seed = CpBuilder::new(dir.path())
            .launcher(Arc::new(RolloutLauncher::default()))
            .open();
        let id = seed
            .start_resident(dir.path(), &dir.path().join("mandate.md"), None)
            .unwrap();
        seed.stop_resident(&id, tunel_cp::daemon::StopMode::Stop)
            .unwrap();
        {
            let mut registry =
                tunel_cp::registry::Registry::load_or_create(&dir.path().join("registry.json"))
                    .unwrap();
            let mut record = registry.get(&id).unwrap().clone();
            record.session_id = Some("admission-race-session".into());
            registry.insert(record).unwrap();
        }
        drop(seed);
        let cfg = CpBuilder::new(dir.path()).config();
        let proof_path = tunel_cp::lockfile::sibling(&cfg.adapter_socket, ".pid");
        let launcher = Arc::new(AdmissionLauncher {
            proof_path: proof_path.clone(),
            setup: None,
            starts: AtomicUsize::new(0),
        });
        let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
        let daemon = builder.bind();
        wait("initial daemon rollout", || {
            Ok(daemon.resident_slice_established().then_some(()))
        });
        let cli = builder.open();
        let (admitted_tx, admitted_rx) = std::sync::mpsc::sync_channel(1);
        let (resolve_tx, resolve_rx) = std::sync::mpsc::sync_channel(1);
        let resolve_rx = Mutex::new(resolve_rx);
        on_resource_admission(
            &cli,
            Some(Arc::new(move || {
                admitted_tx.send(()).unwrap();
                resolve_rx.lock().unwrap().recv().unwrap();
            })),
        );
        let path = dir.path().to_owned();
        let cli_for_operation = cli.clone();
        let operation_id = id.clone();
        let operation = std::thread::spawn(move || match mode {
            "pickup" => tunel_cp::testing::resume_resident(&cli_for_operation, &operation_id, None)
                .map(str::to_owned),
            "launch" => cli_for_operation.start_resident(&path, &path.join("mandate.md"), None),
            "interrupt" => cli_for_operation
                .stop_resident(&operation_id, tunel_cp::daemon::StopMode::Interrupt)
                .map(str::to_owned),
            _ => unreachable!(),
        });
        admitted_rx.recv_timeout(proto::testing::WAIT).unwrap();
        let before = cli.record(&id).unwrap();
        assert_eq!(before.state, tunel_cp::registry::ResidentState::Stopped);
        assert_eq!(launcher.starts.load(Ordering::SeqCst), 0);
        drop(daemon);
        wait("old daemon singleton release", || {
            Ok(tunel_cp::lockfile::exclusive(&proof_path, false).ok())
        });
        let admission_path =
            tunel_cp::lockfile::sibling(&cfg.adapter_socket, ".resource-admission.lock");
        assert!(
            tunel_cp::lockfile::exclusive(&admission_path, false).is_err(),
            "{mode}: successful admission must retain a shared kernel lease through spawn"
        );
        let (setup_tx, setup_rx) = std::sync::mpsc::sync_channel(1);
        let (continue_tx, continue_rx) = std::sync::mpsc::sync_channel(1);
        let replacement_launcher = Arc::new(AdmissionLauncher {
            proof_path: proof_path.clone(),
            setup: Some(AdmissionSetupGate {
                entered: setup_tx,
                release: Mutex::new(continue_rx),
            }),
            starts: AtomicUsize::new(0),
        });
        let (starting_tx, starting_rx) = std::sync::mpsc::sync_channel(1);
        let path = dir.path().to_owned();
        let replacement = std::thread::spawn(move || {
            starting_tx.send(()).unwrap();
            CpBuilder::new(&path).launcher(replacement_launcher).bind()
        });
        starting_rx.recv_timeout(proto::testing::WAIT).unwrap();
        assert!(!replacement.is_finished());
        let proof: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&proof_path).unwrap()).unwrap();
        assert_eq!(
            proof["state"], "ready",
            "restart cannot invalidate past an admitted {mode}"
        );
        resolve_tx.send(()).unwrap();
        let result = operation.join().unwrap().unwrap();
        assert!(!result.is_empty());
        assert_eq!(launcher.starts.load(Ordering::SeqCst), 1);
        setup_rx.recv_timeout(proto::testing::WAIT).unwrap();
        let proof: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&proof_path).unwrap()).unwrap();
        assert_eq!(proof["state"], "pending");
        let fresh = builder.open();
        let before = fresh.record(&id).unwrap();
        assert_eq!(
            tunel_cp::testing::resume_resident(&fresh, &id, None).unwrap(),
            "resource-safety-unavailable"
        );
        let after = fresh.record(&id).unwrap();
        assert_eq!(
            (after.state, after.state_since),
            (before.state, before.state_since)
        );
        continue_tx.send(()).unwrap();
        let daemon = replacement.join().unwrap();
        wait("replacement rollout", || {
            Ok(daemon.resident_slice_established().then_some(()))
        });
    }
}

#[test]
fn contended_process_admission_refuses_without_lifecycle_changes() {
    use tunel_cp::testing::CpBuilder;
    let dir = tempfile::tempdir().unwrap();
    let seed = CpBuilder::new(dir.path())
        .launcher(Arc::new(RolloutLauncher::default()))
        .open();
    let id = seed
        .start_resident(dir.path(), &dir.path().join("mandate.md"), None)
        .unwrap();
    seed.stop_resident(&id, tunel_cp::daemon::StopMode::Stop)
        .unwrap();
    {
        let mut registry =
            tunel_cp::registry::Registry::load_or_create(&dir.path().join("registry.json"))
                .unwrap();
        let mut record = registry.get(&id).unwrap().clone();
        record.session_id = Some("contended-admission-session".into());
        registry.insert(record).unwrap();
    }
    drop(seed);
    let cfg = CpBuilder::new(dir.path()).config();
    let launcher = Arc::new(AdmissionLauncher {
        proof_path: tunel_cp::lockfile::sibling(&cfg.adapter_socket, ".pid"),
        setup: None,
        starts: AtomicUsize::new(0),
    });
    let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
    let daemon = builder.bind();
    wait("daemon rollout", || {
        Ok(daemon.resident_slice_established().then_some(()))
    });
    let cli = builder.open();
    let transition = tunel_cp::lockfile::exclusive(
        &tunel_cp::resident_slice::admission_lock_path(&cfg.adapter_socket),
        false,
    )
    .unwrap();
    let before = cli.record(&id).unwrap();
    assert_eq!(
        tunel_cp::testing::resume_resident(&cli, &id, None).unwrap(),
        "resource-safety-unavailable"
    );
    assert_eq!(
        cli.start_resident(dir.path(), &dir.path().join("mandate.md"), None)
            .unwrap_err()
            .to_string(),
        tunel_cp::resident_slice::UNAVAILABLE_REASON
    );
    assert_eq!(
        cli.stop_resident(&id, tunel_cp::daemon::StopMode::Interrupt)
            .unwrap_err()
            .to_string(),
        tunel_cp::resident_slice::UNAVAILABLE_REASON
    );
    let after = cli.record(&id).unwrap();
    assert_eq!(
        (after.state, after.state_since),
        (before.state, before.state_since)
    );
    assert_eq!(launcher.starts.load(Ordering::SeqCst), 0);
    drop(transition);
    assert_eq!(
        tunel_cp::testing::resume_resident(&cli, &id, None).unwrap(),
        "resumed",
        "contention must not poison later admission"
    );
}

#[test]
fn process_admission_lock_is_hidden_and_excluded_from_delegated_authority() {
    let dir = tempfile::tempdir().unwrap();
    let spec = spec(dir.path(), &dir.path().join("adapter.sock"));
    let path = tunel_cp::resident_slice::admission_lock_path(&spec.adapter_socket);
    assert!(tunel_cp::launcher::unreachable_paths(&spec).contains(&path));
    assert!(tunel_cp::app::supervisor::app_control_paths(
        &spec.tunnel_socket,
        &spec.registry_path,
        &spec.store_dir,
        &spec.adapter_socket
    )
    .contains(&path));
    assert!(tunel_cp::launcher::baseline_authority_policy(&spec)
        .unwrap()
        .permanent_exclusions
        .contains(&path));
    let disk = tunel_cp::resident_slice::disk_admission_lock_path(&spec.adapter_socket);
    assert!(tunel_cp::launcher::unreachable_paths(&spec).contains(&disk));
    assert!(tunel_cp::app::supervisor::app_control_paths(
        &spec.tunnel_socket,
        &spec.registry_path,
        &spec.store_dir,
        &spec.adapter_socket
    )
    .contains(&disk));
    assert!(tunel_cp::launcher::baseline_authority_policy(&spec)
        .unwrap()
        .permanent_exclusions
        .contains(&disk));
}

/// Only systemd's verdict on the *unit* counts as a ceiling kill.
///
/// Measured on this host: a cgroup OOM writes both lines when the unit goes
/// down, but the "killed by the OOM killer" line is written whenever anything
/// in the cgroup is killed — including where the unit went on working. Reading
/// that one reports a running resident as stopped.
#[test]
fn only_the_units_own_oom_verdict_reads_as_a_ceiling_kill() {
    assert!(parse_oom_kill(
        "resident-m1.service: Failed with result 'oom-kill'.\n"
    ));
    assert!(!parse_oom_kill(
        "resident-m1.service: A process of this unit has been killed by the OOM killer.\n"
    ));
    assert!(!parse_oom_kill(
        "resident-m1.service: Failed with result 'exit-code'.\n"
    ));
    assert!(!parse_oom_kill(""));
}

/// The journal read is bounded by the state it is asking about, not by a fixed
/// age: a ceiling kill is read long after the fact by a sweep, and a
/// same-named unit's earlier failure must not be attributed to this one.
#[test]
fn the_oom_journal_read_is_bounded_by_the_state_it_asks_about() {
    let argv = oom_journal_argv("resident-m1.service", 1_757_000_000_500);
    assert_eq!(value_after(&argv, "-u"), Some("resident-m1.service"));
    assert!(has(&argv, "--since=@1757000000"), "{argv:?}");
    assert!(has(&argv, "--user"), "{argv:?}");
    assert!(has(&argv, "--no-pager"), "{argv:?}");
}

#[test]
fn the_unit_confines_writes_and_runs_as_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let argv = systemd_run_argv(&spec(dir.path(), &dir.path().join("a.sock")));

    assert!(has(&argv, "--unit=resident-m1.service"), "{argv:?}");
    // The write boundary: everything read-only except the project directory
    // and every harness state directory. The project directory is the
    // resident's work; a harness state directory holds the session transcript
    // a later `--resume` reads and the credential rewritten when the OAuth
    // token rotates. Without those holes nothing is ever resumable and a
    // long-lived resident dies at the first token refresh — and a *nested*
    // harness, which is how one resident drives another, has no shell and no
    // transcript at all.
    assert!(has(&argv, "--property=ProtectSystem=strict"), "{argv:?}");
    // `ProtectSystem=strict` alone leaves `/home` writable — that tree is
    // `ProtectHome=`'s area, not `ProtectSystem=`'s — and the project
    // directory and the harness state directories all usually live under it,
    // so without this the `ReadWritePaths=` holes below would not be holes in
    // anything: the rest of the operator's home would already be writable.
    assert!(has(&argv, "--property=ProtectHome=read-only"), "{argv:?}");
    let rw = arg_with_prefix(&argv, "--property=ReadWritePaths=");
    assert!(
        rw.contains(&format!("\"{}\"", dir.path().display())),
        "{rw}"
    );
    assert!(rw.contains("\"/home/tester/.claude\""), "{rw}");
    assert!(has(&argv, "--property=PrivateTmp=yes"), "{argv:?}");
    // The unit goes into the operator's own user manager. That is the whole
    // privilege model: a caller already owns the units in its own manager, so
    // nothing here needs an authorisation rule, a system-bus grant, or root.
    assert!(has(&argv, "--user"), "{argv:?}");
    // And therefore no `User=`. A user unit runs as its manager's user by
    // construction; asking for a user as well does not merely repeat that, it
    // fails — setting credentials needs privilege the user manager does not
    // have, and the unit exits 216/GROUP before the resident runs.
    assert!(
        !argv.iter().any(|a| a.starts_with("--property=User=")),
        "a user unit must not carry a User= property: {argv:?}"
    );
    // HOME still travels explicitly, so the credential and the transcripts
    // `--resume` reads are reachable.
    assert!(has(&argv, "--setenv=HOME=/home/tester"), "{argv:?}");
    // No waiting on an authentication agent on the launch path either.
    assert!(has(&argv, "--no-ask-password"), "{argv:?}");
    // Scoped tool permissions travel on the command line, never via settings —
    // and with their value, which a joined-string check would not catch.
    assert_eq!(value_after(&argv, "--allowed-tools"), Some("Bash Edit"));
    assert_eq!(value_after(&argv, "--model-id"), Some("m1"));
    assert!(
        !argv.iter().any(|a| a.contains("dangerously-skip")),
        "{argv:?}"
    );
}

#[test]
fn launch_revision_is_the_revision_of_the_actual_mount_policy() {
    let dir = tempfile::tempdir().unwrap();
    let mut launch = spec(dir.path(), &dir.path().join("adapter.sock"));
    let policy = tunel_cp::launcher::baseline_authority_policy(&launch).unwrap();
    let revision = policy.revision.clone();
    launch.authority_generation = Some("launch-generation-7".to_string());
    launch.authority_policy = Some(policy.clone());

    let argv = systemd_run_argv(&launch);
    let rw = arg_with_prefix(&argv, "--property=ReadWritePaths=");
    for root in &policy.writable_roots {
        assert!(rw.contains(&root.display().to_string()), "{rw}");
    }
    let resident = argv
        .iter()
        .position(|arg| arg == "--authority-generation")
        .expect("resident receives launch generation");
    assert_eq!(argv[resident + 1], "launch-generation-7");
    assert_eq!(argv[resident + 2], "--authority-revision");
    assert_eq!(argv[resident + 3], revision);
}

#[test]
fn only_a_launcher_that_applies_the_systemd_boundary_attests_authority() {
    use tunel_cp::launcher::ResidentLauncher;

    assert!(!ChildLauncher::default().attests_authority_policy());
    assert!(SystemdLauncher::default().attests_authority_policy());
}

/// A harness state directory is writable because the harness keeps its state
/// there — the session transcript `--resume` reads, and the credential it
/// rewrites when the OAuth token rotates. But some entries inside are
/// *executable configuration for the operator's own interactive sessions*: a
/// resident that can write them can leave behind a hook that later runs as the
/// operator, unconfined, in the operator's terminal. The default tool set
/// includes an unscoped `Write`, so this is a thing a resident can simply
/// decide to do.
///
/// Every harness's, not only the one this resident runs, because the write
/// boundary now covers every harness state directory.
#[test]
fn a_resident_cannot_write_the_operators_executable_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let argv = systemd_run_argv(&spec(dir.path(), &dir.path().join("a.sock")));
    let ro = list_entries(arg_with_prefix(&argv, "--property=ReadOnlyPaths="));
    let rw = list_entries(arg_with_prefix(&argv, "--property=ReadWritePaths="));

    for path in [
        // What the operator's own sessions execute, and what decides what they
        // may execute without asking.
        "/home/tester/.claude/settings.json",
        "/home/tester/.claude/hooks",
        "/home/tester/.claude/plugins",
    ] {
        // Carrying systemd's `-` prefix: a fresh operator account has no
        // `hooks/` or `plugins/` at all, and a read-only path that does not
        // exist fails the unit at startup rather than being skipped.
        assert!(
            ro.contains(&format!("-{path}")),
            "{path} is writable by a resident: {ro:?}"
        );
    }

    // The other harness's executable configuration, held by the same rule. A
    // resident may write every harness state directory, because it routinely
    // runs another harness as a tool — so `~/.codex/rules`, which decides what
    // Codex runs without anyone being asked, has to be protected even in a
    // Claude resident.
    for path in [
        "/home/tester/.codex/plugins",
        "/home/tester/.codex/rules",
        "/home/tester/.codex/skills",
    ] {
        assert!(
            ro.contains(&format!("-{path}")),
            "{path} is writable by a resident: {ro:?}"
        );
    }

    // A deny-list, not an allow-list: everything else under a harness state
    // directory stays writable, so a harness release that adds a new state path
    // does not turn into residents dying at runtime for no visible reason.
    for state in ["/home/tester/.claude", "/home/tester/.codex"] {
        assert!(
            rw.contains(&state.to_string()),
            "harness state must stay writable: {rw:?}"
        );
    }
    assert!(
        rw.contains(&dir.path().display().to_string()),
        "the project directory must stay writable: {rw:?}"
    );
    // Every read-only entry is *inside* a writable one, which is the whole
    // mechanism: systemd orders its mount entries parent-first and only ever
    // adds the read-only flag, so the deeper entry lands on top of the
    // writable parent. Checked against the writable set this same argv
    // declares rather than a directory named here — the set covers every
    // harness now, and an entry landing outside all of them protects nothing
    // while looking exactly like one that does.
    for entry in &ro {
        let path = entry.strip_prefix('-').unwrap_or(entry);
        assert!(
            rw.iter()
                .any(|writable| path.starts_with(&format!("{writable}/"))),
            "a read-only entry outside every writable hole protects nothing here: {entry}"
        );
    }
}

#[test]
fn a_home_directory_with_a_space_keeps_each_read_only_path_whole() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("a.sock"));
    s.home = "/home/My Tester".into();
    let ro = list_entries(arg_with_prefix(
        &systemd_run_argv(&s),
        "--property=ReadOnlyPaths=",
    ));

    // systemd parses this property as a space-separated list, so an unquoted
    // path with a space in it would make `/home/My` read-only and leave the
    // operator's hooks writable — protective-looking and useless.
    assert!(
        ro.contains(&"-/home/My Tester/.claude/hooks".to_string()),
        "{ro:?}"
    );
    assert!(
        ro.contains(&"-/home/My Tester/.claude/settings.json".to_string()),
        "{ro:?}"
    );
}

/// The `-` prefix above means "skip this path if it does not exist", which on a
/// fresh account is every one of the two directories — and a skipped entry
/// protects nothing, so a resident could create `hooks/` itself and fill it.
/// They are created empty before the unit starts instead. An empty hook or
/// plugin directory is inert to the harness; a missing one is a hole.
#[test]
fn the_directories_that_must_be_read_only_exist_before_the_unit_starts() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".claude")).unwrap();

    tunel_cp::launcher::ensure_operator_config_dirs(
        home.path(),
        proto::harness::Harness::ClaudeCode,
    );

    assert!(home.path().join(".claude/hooks").is_dir());
    assert!(home.path().join(".claude/plugins").is_dir());
    // Nothing is invented where the harness itself has never run: a
    // `settings.json` written by the control plane would be configuration
    // nobody chose, and this path is not the control plane's to author.
    assert!(!home.path().join(".claude/settings.json").exists());
}

/// The same hole, one harness over. A resident may write *every* harness state
/// directory, so the other harness's read-only entries have to exist before the
/// unit starts too — a skipped entry beside a writable directory is exactly the
/// combination this protects against, and it is the quietest one available:
/// nothing fails, and the execpolicy that decides what runs unasked is writable.
#[test]
fn the_other_harness_directories_are_created_before_the_unit_starts_too() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".claude")).unwrap();
    std::fs::create_dir(home.path().join(".codex")).unwrap();

    tunel_cp::launcher::ensure_operator_config_dirs(
        home.path(),
        proto::harness::Harness::ClaudeCode,
    );

    assert!(home.path().join(".claude/hooks").is_dir());
    assert!(home.path().join(".codex/rules").is_dir(), "the execpolicy");
    assert!(home.path().join(".codex/plugins").is_dir());
    assert!(home.path().join(".codex/skills").is_dir());
}

/// And still nothing is authored where that harness has never run. A resident
/// launched on a machine with no Codex at all must not cause `~/.codex` to
/// appear: the directory tree is the harness's to create, and inventing it
/// would make a harness look installed to anything that probes for it.
#[test]
fn a_harness_that_has_never_run_gets_no_directory_tree_invented_for_it() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".claude")).unwrap();

    tunel_cp::launcher::ensure_operator_config_dirs(
        home.path(),
        proto::harness::Harness::ClaudeCode,
    );

    assert!(home.path().join(".claude/hooks").is_dir());
    assert!(!home.path().join(".codex").exists());
}

#[test]
fn the_user_manager_is_addressed_by_uid_not_by_the_ambient_environment() {
    // `systemctl --user` finds its bus through XDG_RUNTIME_DIR, which only a
    // login session sets. A control plane started by a linger or a boot-time
    // unit has no such variable, and an inherited one belongs to whoever
    // started it — so the path is derived from this process's own uid, which
    // is also the account whose ~/.claude the resident uses.
    //
    // `id -u` rather than the crate's own `getuid`, so this compares against
    // something outside the code under test: an implementation that read
    // `XDG_RUNTIME_DIR` back from the environment would pass a check written
    // against itself.
    let out = std::process::Command::new("id").arg("-u").output().unwrap();
    let uid = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert_eq!(
        tunel_cp::launcher::runtime_dir(),
        std::path::PathBuf::from(format!("/run/user/{uid}"))
    );
}

#[test]
fn a_directory_with_a_space_stays_one_write_hole() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("My Project");
    std::fs::create_dir(&project).unwrap();
    let argv = systemd_run_argv(&spec(&project, &project.join("a.sock")));

    // systemd parses ReadWritePaths as a space-separated list, so an unquoted
    // path with a space in it would open the write hole at `<...>/My` and
    // `Project` instead of at the project directory.
    let rw = arg_with_prefix(&argv, "--property=ReadWritePaths=");
    assert!(rw.contains(&format!("\"{}\"", project.display())), "{rw}");
    assert!(rw.contains("\"/home/tester/.claude\""), "{rw}");
}

/// The entries of a rendered systemd value list, unquoted, so membership is
/// asserted on whole paths rather than on substrings of the rendered line —
/// which would let `.../adapter.sock.pid` pass for `.../adapter.sock`. The
/// test paths below contain no embedded quote, so nothing here has to undo the
/// escaping `systemd_quote_list` applies to one.
fn list_entries(rendered: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut rest = rendered;
    while let Some(open) = rest.find('"') {
        let after = &rest[open + 1..];
        let close = after.find('"').expect("an unterminated quoted entry");
        entries.push(after[..close].to_string());
        rest = &after[close + 1..];
    }
    entries
}

fn inaccessible(argv: &[String]) -> Vec<String> {
    let rendered = arg_with_prefix(argv, "--property=InaccessiblePaths=");
    list_entries(rendered)
}

/// A deployed resident inherits the operator's membership of the group that
/// owns `tunneld`'s control socket, and `ProtectSystem=` does not stop a unix
/// `connect()`. So without this a resident could speak the link protocol to
/// `tunneld` itself: forge a `stop_ack` claiming it had stopped while it kept
/// running, forge pushes, or hold the single accept slot the real control
/// plane needs. The control plane's own registry and trace store are the same
/// kind of reach by another route — the registry is what the activity map is
/// rendered from, and the store is what a phone's scrollback is served from.
#[test]
fn a_resident_cannot_reach_the_tunnel_link_or_the_control_planes_state() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let mut s = spec(dir.path(), &sock);
    s.tunnel_socket = "/etc/tunel/state/cp.sock".into();
    s.registry_path = "/etc/tunel/state-cp/registry-residents.json".into();
    s.store_dir = "/etc/tunel/state-cp/traces".into();
    let argv = systemd_run_argv(&s);
    let blocked = inaccessible(&argv);

    for path in [
        // The link to the phone.
        "/etc/tunel/state/cp.sock",
        // What the activity map is rendered from...
        "/etc/tunel/state-cp/registry-residents.json",
        // ...including the lock that orders its writers: an `flock` needs no
        // more than a read-only descriptor, so a resident able to take it
        // would stall every registry read and write — the stop path included.
        "/etc/tunel/state-cp/registry-residents.json.lock",
        // Every model's trace, which is what the phone's scrollback is served
        // from.
        "/etc/tunel/state-cp/traces",
        // The lock that decides which process owns the adapter socket: held
        // for a daemon's whole life, so a resident holding it would keep the
        // control plane from ever starting again.
        &format!("{}.pid", sock.display()),
    ] {
        // Each entry carries systemd's `-` prefix: a path that does not exist
        // yet must be skipped rather than fail the unit at startup.
        assert!(
            blocked.contains(&format!("-{path}")),
            "{path} is reachable from inside a resident: {blocked:?}"
        );
    }

    // And the one thing that must stay reachable: the shim connects to the
    // adapter socket to report anything at all, so a resident that cannot
    // reach it is a resident the phone never hears from.
    assert!(
        !blocked
            .iter()
            .any(|e| e.trim_start_matches('-') == sock.display().to_string()),
        "the adapter socket must stay reachable: {blocked:?}"
    );
}

#[test]
fn a_blocked_path_with_a_space_stays_one_entry() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("adapter.sock"));
    s.store_dir = "/var/lib/tunel state/traces".into();
    let blocked = inaccessible(&systemd_run_argv(&s));

    // systemd parses this property as a space-separated list too, so an
    // unquoted path with a space would block `/var/lib/tunel` and `state/
    // traces` — leaving the trace store itself reachable while looking like
    // it had been closed off.
    assert!(
        blocked.contains(&"-/var/lib/tunel state/traces".to_string()),
        "{blocked:?}"
    );
}

/// The shim has to reach the adapter socket, so a deployment that put it
/// inside one of the paths above would produce residents that cannot report
/// anything. That is a layout mistake, and it fails at the launch rather than
/// silently later.
#[test]
fn a_layout_that_would_hide_the_adapter_socket_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("state-cp/adapter.sock"));
    s.store_dir = dir.path().join("state-cp");
    let err = s.validate().unwrap_err();
    assert!(err.to_string().contains("adapter socket"), "{err}");
    assert!(SystemdLauncher::new().launch(&s).is_err());
    assert!(ChildLauncher::default().launch(&s).is_err());
}

#[test]
fn each_systemd_resident_gets_the_fixed_relay_inside_its_private_tmp_namespace() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let argv = tunel_cp::launcher::systemd_run_argv(&spec(dir.path(), &sock));
    assert!(argv.iter().any(|arg| arg == "--property=PrivateTmp=yes"));
    assert!(argv
        .iter()
        .any(|arg| arg == "--setenv=TUNEL_MCP_RELAY_SOCKET=/tmp/tunel-mcp-relay.sock"));
}

#[test]
fn the_stop_plan_freezes_then_kills_then_thaws() {
    let plan = stop_plan("resident-m1.service");
    // Named fields, so this asserts on the step that is actually executed as
    // the kill rather than on whatever sits at an agreed index.
    let verbs: Vec<&str> = plan.steps().iter().map(|cmd| verb(cmd)).collect();
    assert_eq!(verbs, vec!["show", "freeze", "kill", "thaw"]);

    for cmd in plan.steps() {
        assert_eq!(cmd[0], "systemctl", "{cmd:?}");
        // Every step addresses the same manager the launch used. A step that
        // lost `--user` would query the system manager, find no such unit, and
        // report a model that is still running as not-found.
        assert!(has(cmd, "--user"), "{cmd:?}");
        assert!(has(cmd, "resident-m1.service"), "{cmd:?}");
        // Never wait for an authentication agent: without this a missing
        // authorisation rule turns a stop into a command that never returns.
        assert!(has(cmd, "--no-ask-password"), "{cmd:?}");
    }

    assert!(has(&plan.kill, "--signal=SIGKILL"), "{:?}", plan.kill);
    assert!(has(&plan.kill, "--kill-whom=all"), "{:?}", plan.kill);
    // The probe reads LoadState, so a unit that is merely `activating` is not
    // mistaken for one that does not exist.
    assert!(
        plan.probe.iter().any(|a| a.contains("LoadState")),
        "{:?}",
        plan.probe
    );
}

/// A `systemctl` stand-in: `states` are the successive `show` replies, and
/// every other verb answers with `others`. The verbs it was asked to run are
/// recorded, so the sequence itself can be asserted on.
fn scripted(
    states: Vec<Ran>,
    others: fn(&str) -> Ran,
) -> (SystemdLauncher, Arc<Mutex<Vec<String>>>) {
    assert!(!states.is_empty(), "at least one show reply");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let shows = AtomicUsize::new(0);
    let launcher = SystemdLauncher::with_runner(move |argv, _deadline| {
        let verb = verb(argv).to_string();
        log.lock().unwrap().push(verb.clone());
        Ok(match verb.as_str() {
            "show" => {
                let n = shows.fetch_add(1, Ordering::SeqCst);
                // The last reply repeats, so a polling loop keeps getting an
                // answer instead of running out of script.
                states.get(n).or_else(|| states.last()).unwrap().clone()
            }
            other => others(other),
        })
    });
    (launcher, seen)
}

/// Every non-probe step succeeds.
fn all_ok(_verb: &str) -> Ran {
    Ran::exited(0, "")
}

const RUNNING: &str = "LoadState=loaded\nActiveState=active\nSubState=running\n";
const DEAD: &str = "LoadState=loaded\nActiveState=inactive\nSubState=dead\n";

#[test]
fn a_unit_confirmed_inactive_after_the_kill_is_stopped() {
    let (launcher, seen) = scripted(vec![Ran::exited(0, RUNNING), Ran::exited(0, DEAD)], all_ok);
    assert_eq!(
        launcher.stop("resident-m1.service").unwrap(),
        StopOutcome::Stopped
    );
    // Frozen before the kill, thawed after it, and the state re-read before the
    // ack: the ack is never given on the strength of the signal alone.
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["show", "freeze", "kill", "thaw", "show"]
    );
}

#[test]
fn an_unreadable_state_after_the_kill_is_never_reported_as_stopped() {
    // `systemctl show` against an unreachable bus: non-zero with no output at
    // all. Parsed rather than checked, that empty output reads as a unit that
    // does not exist — which is the false ack this sequence exists to prevent.
    let (launcher, _) = scripted(vec![Ran::exited(0, RUNNING), Ran::exited(1, "")], all_ok);
    match launcher.stop("resident-m1.service").unwrap() {
        StopOutcome::Failed(why) => assert!(why.contains("could not be read"), "{why}"),
        other => panic!("an unreadable state must not be a stop: {other:?}"),
    }
}

#[test]
fn a_unit_still_active_at_the_deadline_is_a_failure() {
    let (launcher, _) = scripted(vec![Ran::exited(0, RUNNING)], all_ok);
    match launcher.stop("resident-m1.service").unwrap() {
        StopOutcome::Failed(why) => assert!(why.contains("still active"), "{why}"),
        other => panic!("a live unit must not be a stop: {other:?}"),
    }
}

#[test]
fn a_unit_systemd_does_not_know_is_not_found() {
    let (launcher, seen) = scripted(
        vec![Ran::exited(
            0,
            "LoadState=not-found\nActiveState=inactive\nSubState=dead\n",
        )],
        all_ok,
    );
    assert_eq!(
        launcher.stop("resident-m1.service").unwrap(),
        StopOutcome::NotFound
    );
    // Nothing was killed, so nothing claims to have been.
    assert_eq!(seen.lock().unwrap().as_slice(), ["show"]);
}

#[test]
fn a_failed_kill_is_only_excused_by_a_state_that_could_be_read() {
    // The unit could have exited by itself between the probe and the kill, but
    // a probe that timed out is not evidence of that.
    let (launcher, _) = scripted(vec![Ran::exited(0, RUNNING), Ran::timed_out()], |verb| {
        if verb == "kill" {
            Ran::exited(1, "")
        } else {
            Ran::exited(0, "")
        }
    });
    match launcher.stop("resident-m1.service").unwrap() {
        StopOutcome::Failed(why) => assert!(why.contains("could not be read"), "{why}"),
        other => panic!("an unreadable state must not excuse a failed kill: {other:?}"),
    }

    // Read, and gone: reported as stopped.
    //
    // This asserted `not-found` until it was measured, on the reasoning that a
    // kill which reported failure cannot have been what ended the unit. That
    // reasoning does not survive contact with a transient unit: the kill lands
    // on the frozen cgroup and `--collect` removes the unit as its processes
    // die, routinely while `systemctl kill` is still running — which is what
    // makes that command fail. Five stops in fifteen on this host answered
    // `not-found` for a resident that was alive immediately beforehand.
    //
    // `stopped` does not claim to have delivered the fatal blow; it means the
    // server confirmed the resident is gone, which is true here either way.
    // `not-found` reads on the phone as "nothing was running to stop", which
    // about a model that was running is false. Where the two readings differ
    // only in who finished it off, the one that cannot be false wins.
    let (launcher, _) = scripted(
        vec![Ran::exited(0, RUNNING), Ran::exited(0, DEAD)],
        |verb| {
            if verb == "kill" {
                Ran::exited(1, "")
            } else {
                Ran::exited(0, "")
            }
        },
    );
    assert_eq!(
        launcher.stop("resident-m1.service").unwrap(),
        StopOutcome::Stopped
    );
}

#[test]
fn unit_state_tells_missing_from_activating_from_dead() {
    let missing = parse_unit_state("LoadState=not-found\nActiveState=inactive\nSubState=dead\n");
    assert!(!missing.is_loaded());
    assert!(missing.is_gone());

    // Mid-launch: the processes are alive, so this must never read as
    // not-found, which is what `is-active` would have reported.
    let activating = parse_unit_state("LoadState=loaded\nActiveState=activating\nSubState=start\n");
    assert!(activating.is_loaded());
    assert!(!activating.is_gone());

    let running = parse_unit_state("LoadState=loaded\nActiveState=active\nSubState=running\n");
    assert!(running.is_loaded());
    assert!(!running.is_gone());

    // Still holding processes: not gone.
    let dying =
        parse_unit_state("LoadState=loaded\nActiveState=deactivating\nSubState=stop-sigterm\n");
    assert!(!dying.is_gone());

    let dead = parse_unit_state("LoadState=loaded\nActiveState=failed\nSubState=failed\n");
    assert!(dead.is_gone());
}

#[test]
fn a_unit_name_with_a_glob_is_rejected_not_executed() {
    // `systemctl` reads its unit argument as a pattern, so a project directory
    // called `web*` would aim the kill at every matching resident.
    let glob = "resident-web*-ab12.service";
    assert!(validate_unit_name(glob).is_err());
    assert!(SystemdLauncher::new().stop(glob).is_err());
    assert!(ChildLauncher::default().stop(glob).is_err());

    for bad in [
        "resident-a?.service",
        "resident-[ab].service",
        "resident-a b.service",
        "other-m1.service",
        "resident-m1",
        "resident-.service",
        "../resident-m1.service",
    ] {
        assert!(validate_unit_name(bad).is_err(), "{bad} should be rejected");
    }
    assert!(validate_unit_name("resident-tunel-ab12.service").is_ok());
}

/// `@` is systemd's template-instance separator: `resident-a@b.service` is not
/// a unit named `resident-a@b`, it is instance `b` of the template
/// `resident-a@.service`. It is reachable — a model id is derived from the
/// project directory's name, and `@` is ordinary in one — and everything that
/// derives a unit name from a model id would then be naming a unit systemd
/// resolves through a template that does not exist. It is rejected at both
/// ends: the id is never minted with one, and a name carrying one is refused.
#[test]
fn a_unit_name_cannot_carry_systemds_template_separator() {
    assert!(validate_unit_name("resident-a@b.service").is_err());
    assert!(validate_unit_name("resident-a@.service").is_err());
    assert!(SystemdLauncher::new().stop("resident-a@b.service").is_err());

    let id = tunel_cp::registry::model_id_with_suffix(
        std::path::Path::new("/src/user@host"),
        &[0x01, 0x02, 0x03, 0x04, 0x05],
    );
    assert!(!id.contains('@'), "{id}");
    assert!(validate_unit_name(&tunel_cp::launcher::unit_for(&id)).is_ok());
}

/// The journal query that decides whether a failed launch was the namespace
/// canary firing. Unbounded, it reads the whole history of a unit name — and
/// unit names repeat, because a model id outlives one launch of it: an entry
/// from a previous launch of the same model would diagnose this one. It is
/// bounded in time and in entries, so the answer is about the launch that just
/// failed and cannot grow with the journal.
#[test]
fn the_journal_query_after_a_failed_launch_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorder = seen.clone();
    let launcher = SystemdLauncher::with_runner(move |argv: &[String], _| {
        recorder.lock().unwrap().push(argv.to_vec());
        // The launch itself fails, which is what sends the launcher to the
        // journal for a diagnosis.
        Ok(Ran::exited(1, ""))
    });
    let _ = launcher.launch(&spec(dir.path(), &dir.path().join("a.sock")));

    let commands = seen.lock().unwrap().clone();
    let journal = commands
        .iter()
        .find(|argv| argv[0] == "journalctl")
        .unwrap_or_else(|| panic!("no journal query after a failed launch: {commands:?}"));
    assert!(has(journal, "--user"), "{journal:?}");
    assert!(has(journal, "resident-m1.service"), "{journal:?}");
    let since = arg_with_prefix(journal, "--since=");
    assert!(
        since.starts_with("--since=-"),
        "the window must be relative to now, not absolute: {since}"
    );
    let lines = arg_with_prefix(journal, "--lines=");
    let count: usize = lines
        .strip_prefix("--lines=")
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("--lines= must carry a number: {lines}"));
    assert!(count > 0 && count <= 1000, "{lines}");
}

/// Launches a resident whose `systemd-run` fails, with `journal` as the reply
/// to the journal query that follows, and returns the resulting error text.
fn launch_error_given_journal(journal: &'static str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let launcher = SystemdLauncher::with_runner(move |argv: &[String], _| {
        if argv[0] == "journalctl" {
            return Ok(Ran::exited(0, journal));
        }
        Ok(Ran::exited(1, ""))
    });
    let err = launcher
        .launch(&spec(dir.path(), &dir.path().join("a.sock")))
        .expect_err("the launch was scripted to fail");
    err.to_string()
}

/// systemd reports `226/NAMESPACE` for *any* failure while setting the unit's
/// namespace up, not only for a namespace it was refused permission to create.
/// A path it could not open reaches the same exit code — and during the first
/// deployment that path was the control plane's own socket, unreadable because
/// the user manager's group membership was stale. Reading the exit code alone
/// sent the operator to the sysctl, which was already correct, while the real
/// message named the socket and said `Permission denied`.
///
/// So when systemd names the path it tripped on, that path is the diagnosis.
#[test]
fn a_namespace_failure_that_names_a_path_reports_the_path_not_the_sysctl() {
    let journal = "\
resident-m1.service: Failed to set up mount namespacing: /etc/tunel/state/cp.sock: Permission denied
resident-m1.service: Main process exited, code=exited, status=226/NAMESPACE
";
    let err = launch_error_given_journal(journal);
    assert!(
        err.contains("/etc/tunel/state/cp.sock"),
        "the path systemd named must be in the error: {err}"
    );
    assert!(
        err.contains("Permission denied"),
        "the reason systemd gave must be in the error: {err}"
    );
    assert!(
        !err.contains("apparmor_restrict_unprivileged_userns"),
        "this is not the sysctl's fault and must not send the operator there: {err}"
    );
}

/// The canary firing for the reason it exists to catch: the manager cannot
/// build a mount namespace at all, so no path is named. That diagnosis and its
/// remedy must survive the discrimination above.
#[test]
fn a_namespace_failure_with_no_path_still_names_the_sysctl() {
    let journal = "\
resident-m1.service: Failed to set up mount namespacing: Permission denied
resident-m1.service: Main process exited, code=exited, status=226/NAMESPACE
";
    let err = launch_error_given_journal(journal);
    assert!(
        err.contains("apparmor_restrict_unprivileged_userns"),
        "the remedy for a genuinely refused namespace must still be named: {err}"
    );
}

/// A resident's identity is the unit it was placed in, and that placement is
/// a whole path segment: a unit whose name merely *contains* another's is a
/// different unit.
#[test]
fn a_cgroup_names_its_unit_only_as_a_whole_path_segment() {
    let unit = "resident-m1.service";
    let user_manager =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/resident-m1.service\n";
    assert!(cgroup_names_unit(user_manager, unit));
    // The harness forks children, and they sit in the unit's cgroup too.
    assert!(cgroup_names_unit(
        "0::/user.slice/user@1000.service/app.slice/resident-m1.service/sub\n",
        unit
    ));
    // A v1 line carries a hierarchy id and a controller list before the path.
    assert!(cgroup_names_unit(
        "1:name=systemd:/user.slice/user@1000.service/resident-m1.service\n",
        unit
    ));

    // Another resident is another unit, however similar the name.
    assert!(!cgroup_names_unit(
        "0::/user.slice/user@1000.service/app.slice/resident-m2.service\n",
        unit
    ));
    assert!(!cgroup_names_unit(
        "0::/user.slice/user@1000.service/app.slice/resident-m1.service-2.service\n",
        unit
    ));
    // Anything else on the box — a login session, the control plane itself —
    // is not a resident at all.
    assert!(!cgroup_names_unit(
        "0::/user.slice/user-1000.slice/session-3.scope\n",
        unit
    ));
}

#[test]
fn a_start_time_is_read_past_a_process_name_that_contains_spaces_and_parens() {
    // Field 2 is the executable's name, unescaped and in parentheses, so a
    // process is free to call itself `a ) b` and shift every later field for
    // anything that splits the line naively. Field 22 is the start time; here
    // the fields after the name are `S` plus eighteen fillers plus it.
    let filler = vec!["0"; 18].join(" ");
    let stat = format!("42 (weird ) name) S {filler} 987654 more fields\n");
    assert_eq!(parse_start_ticks(&stat), Some(987_654));

    // And against the real thing, so the field arithmetic is checked against
    // the kernel's own layout rather than only against a fixture of it.
    let mine = std::fs::read_to_string("/proc/self/stat").unwrap();
    assert!(parse_start_ticks(&mine).is_some(), "{mine}");
}

#[test]
fn a_unit_with_no_main_process_yields_no_pid() {
    assert_eq!(parse_main_pid("MainPID=1234\n"), Some(1234));
    // systemd's answer for a unit that holds no main process. It is not a
    // pid, and must never be matched against one.
    assert_eq!(parse_main_pid("MainPID=0\n"), None);
    assert_eq!(parse_main_pid(""), None);
    assert_eq!(parse_main_pid("ActiveState=active\n"), None);
}

/// The peer of a connection, as it would have been read off an accepted
/// socket. Everything here comes from the kernel in production; the fields are
/// set directly so the decision can be driven through cases a live manager
/// could not be made to produce on demand.
fn peer(pid: i32, accepted_at: u64) -> Peer {
    Peer {
        pid,
        uid: 1000,
        gid: 1000,
        accepted_at,
    }
}

const IN_UNIT: &str =
    "0::/user.slice/user-1000.slice/user@1000.service/app.slice/resident-m1.service\n";

#[test]
fn the_units_own_main_process_is_the_only_peer_accepted_for_it() {
    let facts = |cgroup: &'static str, main_pid, pid, start, accepted| PeerFacts {
        unit: "resident-m1.service",
        cgroup,
        main_pid,
        peer: peer(pid, accepted),
        start_ticks: start,
    };

    // The shim itself: in the unit's cgroup, the unit's main process, and
    // older than the connection it opened.
    assert!(verify_resident_peer(&facts(IN_UNIT, Some(4242), 4242, 900, 1000)).is_ok());

    // A process in another resident's cgroup — the whole point: residents run
    // as the same account and can all reach the socket.
    let elsewhere =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/resident-m2.service\n";
    assert!(verify_resident_peer(&facts(elsewhere, Some(4242), 77, 900, 1000)).is_err());

    // In the cgroup but not the unit's main process: one of the harness's own
    // subprocesses, which is not what talks on this socket.
    let err = verify_resident_peer(&facts(IN_UNIT, Some(4242), 77, 900, 1000)).unwrap_err();
    assert!(err.contains("main process"), "{err}");

    // systemd could not say what the unit's main process is. Unknown is not
    // the same as verified, so it is refused rather than waved through on the
    // cgroup alone.
    let err = verify_resident_peer(&facts(IN_UNIT, None, 4242, 900, 1000)).unwrap_err();
    assert!(err.contains("no main process"), "{err}");

    // The pid-reuse case: the number named at connect time now belongs to a
    // process that did not exist when the connection was accepted, so
    // whatever else is true of it, it is not the peer.
    let err = verify_resident_peer(&facts(IN_UNIT, Some(4242), 4242, 1200, 1000)).unwrap_err();
    assert!(err.contains("after the connection was accepted"), "{err}");
    // Started in the same tick as the accept is not started after it.
    assert!(verify_resident_peer(&facts(IN_UNIT, Some(4242), 4242, 1000, 1000)).is_ok());
}

#[test]
fn distinct_units_over_the_same_directory_keep_distinct_adapter_identities() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("adapter.sock");
    let mut resident_a = spec(dir.path(), &socket);
    let mut resident_b = spec(dir.path(), &socket);
    resident_a.model_id = "same-dir-a".into();
    resident_a.unit = "resident-same-dir-a.service".into();
    resident_b.model_id = "same-dir-b".into();
    resident_b.unit = "resident-same-dir-b.service".into();
    assert_eq!(resident_a.dir, resident_b.dir);
    assert_ne!(resident_a.model_id, resident_b.model_id);
    assert_ne!(resident_a.unit, resident_b.unit);

    let argv_a = systemd_run_argv(&resident_a);
    let argv_b = systemd_run_argv(&resident_b);
    assert!(
        has(&argv_a, "--unit=resident-same-dir-a.service"),
        "{argv_a:?}"
    );
    assert!(
        has(&argv_b, "--unit=resident-same-dir-b.service"),
        "{argv_b:?}"
    );
    assert!(has(&argv_a, "--property=PrivateTmp=yes"), "{argv_a:?}");
    assert!(has(&argv_b, "--property=PrivateTmp=yes"), "{argv_b:?}");

    // The high-level directory occupancy guard is intentionally not called
    // here. It is slated for removal; this test pins the lower-level identity
    // boundary for two units that happen to use the same working directory.
    let cgroup_a =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/resident-same-dir-a.service\n";
    let cgroup_b =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/resident-same-dir-b.service\n";
    let facts_a = PeerFacts {
        unit: "resident-same-dir-a.service",
        cgroup: cgroup_a,
        main_pid: Some(4101),
        peer: peer(4101, 5000),
        start_ticks: 4900,
    };
    let facts_b = PeerFacts {
        unit: "resident-same-dir-b.service",
        cgroup: cgroup_b,
        main_pid: Some(4202),
        peer: peer(4202, 5001),
        start_ticks: 4901,
    };
    assert!(verify_resident_peer(&facts_a).is_ok());
    assert!(verify_resident_peer(&facts_b).is_ok());

    let b_peer_claiming_a = PeerFacts {
        unit: facts_a.unit,
        cgroup: facts_a.cgroup,
        main_pid: facts_a.main_pid,
        peer: facts_b.peer,
        start_ticks: facts_b.start_ticks,
    };
    assert!(verify_resident_peer(&b_peer_claiming_a).is_err());
}

#[test]
fn the_systemd_launcher_refuses_a_peer_that_is_not_in_the_units_cgroup() {
    // Both ends are this test process, which is exactly the shape of the
    // attack: a process running as the operator, connecting to a socket it is
    // allowed to open, and naming a resident it is not.
    let (mine, _other) = UnixStream::pair().unwrap();
    let me = Peer::of(&mine).unwrap();
    let launcher = SystemdLauncher::new();
    let err = launcher.verify_peer("m1", me).unwrap_err();
    assert!(err.to_string().contains("cgroup"), "{err}");

    // The model id arrives from an unidentified peer and becomes a unit name
    // on a `systemctl` command line, where it would be read as a glob.
    assert!(launcher.verify_peer("m1*", me).is_err());
}

#[test]
fn child_launcher_recognises_the_resident_it_started_and_nobody_else() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let launcher = ChildLauncher::default();
    launcher.launch(&spec(dir.path(), &sock)).unwrap();

    let (stream, _) = listener.accept().unwrap();
    let shim = Peer::of(&stream).unwrap();
    launcher
        .verify_peer("m1", shim)
        .expect("the resident that was launched must be recognised");

    // This process is not that resident, however it connects.
    let (mine, _other) = UnixStream::pair().unwrap();
    let me = Peer::of(&mine).unwrap();
    assert!(launcher.verify_peer("m1", me).is_err());

    // And the resident that was launched does not thereby speak for a model
    // nothing was launched for.
    assert!(launcher.verify_peer("m2", shim).is_err());

    assert_eq!(
        launcher.stop("resident-m1.service").unwrap(),
        StopOutcome::Stopped
    );
}

/// Without systemd the two halves of the development workflow are separate
/// processes: `tunel-cp --no-systemd serve` owns the adapter socket, while
/// `tunel-cp --no-systemd start` spawns the shim and exits. The serving half
/// launched nothing, so it has to recognise the resident from what the other
/// half recorded beside the socket they share, or it would refuse its own
/// resident and no trace would ever reach the phone.
#[test]
fn a_resident_started_by_another_process_is_still_recognised() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let starter = ChildLauncher::for_socket(&sock);
    starter.launch(&spec(dir.path(), &sock)).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let shim = Peer::of(&stream).unwrap();

    let server = ChildLauncher::for_socket(&sock);
    server
        .verify_peer("m1", shim)
        .expect("the serving process must recognise a resident the starting one launched");

    // Still only that resident: the record says which process was launched,
    // it does not admit whoever asks.
    let (mine, _other) = UnixStream::pair().unwrap();
    assert!(server.verify_peer("m1", Peer::of(&mine).unwrap()).is_err());

    assert_eq!(
        starter.stop("resident-m1.service").unwrap(),
        StopOutcome::Stopped
    );
    // The record goes with the resident, so a later process cannot be told
    // about a resident that is no longer there.
    assert!(server.verify_peer("m1", shim).is_err());
}

/// `tunel-cp --no-systemd stop` typed in a second terminal is a process that
/// launched nothing and holds no child handle. Without a cross-process path it
/// reported success, removed the record, and left the resident running — alive,
/// unreachable, and written down as stopped.
#[test]
fn a_child_launcher_that_did_not_spawn_the_resident_still_stops_it_by_its_record() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let mut s = spec(dir.path(), &sock);
    s.resident_bin = fixture("resident-with-grandchild.sh");

    // Two launchers sharing only the directory the record lives in.
    let spawner = ChildLauncher::for_socket(&sock);
    let stopper = ChildLauncher::for_socket(&sock);
    spawner.launch(&s).unwrap();

    let pid = record_pid(&dir.path().join(format!(".{}", s.unit)));
    let grandchild = read_pid(&dir.path().join("grandchild.pid"));
    assert_eq!(spawner.liveness(&s.unit), Liveness::Alive);

    assert_eq!(
        stopper.stop(&s.unit).unwrap(),
        StopOutcome::Stopped,
        "a stop from another process has to reach the resident by its record"
    );
    // Only the spawner may reap, so the leader is a zombie here at best; a
    // stopper that acked before confirming would pass on the outcome alone.
    assert!(
        !pid_is_alive(pid),
        "the stopper acked a stop it did not confirm"
    );
    assert!(
        !pid_is_alive(grandchild),
        "the signal did not reach the whole process group"
    );
    // The spawner still holds the handle, and reaping it agrees.
    assert_eq!(spawner.liveness(&s.unit), Liveness::Gone);
}

/// A resident killed from another terminal keeps its `/proc` entry and its
/// start ticks until the process that spawned it reaps it. Read as alive, a
/// sweep would hold a record no observation could ever settle.
#[test]
fn a_zombie_resident_reads_as_gone_to_a_process_that_cannot_reap_it() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let mut s = spec(dir.path(), &sock);
    s.resident_bin = fixture("resident-with-grandchild.sh");

    let spawner = ChildLauncher::for_socket(&sock);
    let observer = ChildLauncher::for_socket(&sock);
    spawner.launch(&s).unwrap();
    let pid = record_pid(&dir.path().join(format!(".{}", s.unit)));
    assert_eq!(observer.liveness(&s.unit), Liveness::Alive);

    // Killed but not reaped: the spawner still holds the only handle that
    // could wait on it.
    assert_eq!(unsafe { libc::kill(-pid, libc::SIGKILL) }, 0);
    wait("the leader to stop running", || {
        Ok((!pid_is_alive(pid)).then_some(()))
    });
    assert!(
        std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "this test only says something while the leader is still a zombie"
    );

    assert_eq!(
        observer.liveness(&s.unit),
        Liveness::Gone,
        "a zombie is a process with nothing left to stop"
    );
    // Reap it, rather than leaving the entry behind for the next test.
    let _ = spawner.stop(&s.unit);
}

/// A record whose pid has been recycled names another process entirely.
/// Signalling it would kill a stranger and call that a stop.
#[test]
fn a_record_whose_pid_was_reused_is_not_found_rather_than_killed() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let stopper = ChildLauncher::for_socket(&sock);

    // A process this launcher never started, standing in for whatever now
    // holds a pid an old record still names. Its own session and process
    // group, so a stop that signalled the record's pid would reach it.
    let mut stranger = std::process::Command::new("/bin/sleep");
    stranger
        .arg("30")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    unsafe {
        stranger.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut stranger = stranger.spawn().unwrap();
    let pid = stranger.id() as i32;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let start = parse_start_ticks(&stat).unwrap();
    // A start time that is not this process's is the whole evidence that the
    // pid was recycled.
    std::fs::write(
        dir.path().join(".resident-m1.service"),
        format!("{pid} {}\n", start + 1),
    )
    .unwrap();

    assert_eq!(
        stopper.stop("resident-m1.service").unwrap(),
        StopOutcome::NotFound
    );
    assert!(
        pid_is_alive(pid),
        "the stop killed a process the record no longer names"
    );
    stranger.kill().unwrap();
    stranger.wait().unwrap();
}

#[test]
fn child_launcher_starts_a_resident_and_stops_it() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let launcher = ChildLauncher::default();

    launcher.launch(&spec(dir.path(), &sock)).unwrap();
    let (stream, _) = listener.accept().unwrap();
    drop(stream);

    assert_eq!(
        launcher.stop("resident-m1.service").unwrap(),
        StopOutcome::Stopped
    );
    // Stopping something already gone is reported honestly, not as success.
    assert_eq!(
        launcher.stop("resident-m1.service").unwrap(),
        StopOutcome::NotFound
    );
}

#[test]
fn stopping_kills_the_harnesss_own_children_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("adapter.sock"));
    s.resident_bin = fixture("resident-with-grandchild.sh");
    let launcher = ChildLauncher::default();
    launcher.launch(&s).unwrap();

    let grandchild = read_pid(&dir.path().join("grandchild.pid"));
    assert!(pid_is_alive(grandchild));

    assert_eq!(launcher.stop(&s.unit).unwrap(), StopOutcome::Stopped);

    // The grandchild ignores SIGTERM and is not the process that was spawned:
    // only a signal to the whole process group reaches it. Killing the direct
    // child alone would leave the model running while the phone said "stopped".
    wait("the grandchild to die", || {
        Ok((!pid_is_alive(grandchild)).then_some(()))
    });
}

#[test]
fn launching_over_a_running_resident_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("adapter.sock"));
    s.resident_bin = fixture("resident-with-grandchild.sh");
    let launcher = ChildLauncher::default();
    launcher.launch(&s).unwrap();
    let grandchild = read_pid(&dir.path().join("grandchild.pid"));

    // Overwriting the entry would orphan the first process: nothing would then
    // hold a handle able to stop it.
    assert!(launcher.launch(&s).is_err());

    assert_eq!(launcher.stop(&s.unit).unwrap(), StopOutcome::Stopped);
    wait("the grandchild to die", || {
        Ok((!pid_is_alive(grandchild)).then_some(()))
    });
}

#[test]
fn a_resident_that_ended_on_its_own_is_not_reported_as_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("adapter.sock"));
    s.resident_bin = fixture("resident-exits-immediately.sh");
    let launcher = ChildLauncher::default();
    launcher.launch(&s).unwrap();

    let shim = read_pid(&dir.path().join("shim.pid"));
    wait("the resident to exit", || {
        Ok((!pid_is_alive(shim)).then_some(()))
    });

    // The stop did not do anything, so it must not claim it did.
    assert_eq!(launcher.stop(&s.unit).unwrap(), StopOutcome::NotFound);
}

#[test]
fn stopping_an_unknown_unit_is_not_found() {
    let launcher = ChildLauncher::default();
    assert_eq!(
        launcher.stop("resident-ghost.service").unwrap(),
        StopOutcome::NotFound
    );
}

#[test]
fn the_launch_carries_a_namespace_canary() {
    // `ProtectSystem=`, `ReadWritePaths=` and `PrivateTmp=` all hold only
    // where the manager can build a mount namespace, and systemd's response
    // to being unable to build one is to skip those three and start the unit
    // anyway — not to refuse. `BindReadOnlyPaths=` bound to a destination
    // that differs from its source cannot be elided that way (measured on a
    // host that denies unprivileged user namespaces: a same-path bind is
    // skipped exactly like the other three, but a distinct-destination one
    // makes the unit fail with `226/NAMESPACE` instead of starting). Its job
    // here is not to grant the resident anything new to read — everything it
    // binds is already readable under `ProtectSystem=strict` — it exists
    // purely to make "no namespace" a startup failure instead of a silent
    // downgrade to unconfined.
    let dir = tempfile::tempdir().unwrap();
    let argv = systemd_run_argv(&spec(dir.path(), &dir.path().join("a.sock")));
    let canary = arg_with_prefix(&argv, "--property=BindReadOnlyPaths=");
    let (src, dst) = canary
        .strip_prefix("--property=BindReadOnlyPaths=")
        .and_then(|rest| rest.split_once(':'))
        .unwrap_or_else(|| panic!("canary must be SOURCE:DESTINATION, got {canary}"));
    assert_ne!(
        src, dst,
        "a same-path bind is elided without a namespace on this host, which would make the canary as skippable as the properties it backstops: {canary}"
    );
    assert!(
        std::path::Path::new(src).exists(),
        "the canary's source must exist on every host or the launch fails for the wrong reason: {src}"
    );
}

#[test]
fn a_peer_that_has_already_exited_cannot_be_identified() {
    // The identity of a connection is read from `/proc/<pid>` — the cgroup it
    // sits in, and the start time that pins the pid to one process. Both are
    // gone the moment the process is, so a peer that has exited cannot be
    // told apart from a forged one.
    //
    // That is the correct answer to the question asked. It matters because of
    // *when* it is asked: the daemon establishes identity while reading a
    // connection's first message, which can be after the process that sent it
    // has finished. A harness that does its work in milliseconds is a normal
    // thing to run.
    let mut child = std::process::Command::new("/bin/true")
        .spawn()
        .expect("spawn");
    let pid = child.id() as i32;
    child.wait().expect("reap");

    let launcher = SystemdLauncher::default();
    let err = launcher
        .verify_peer(
            "proj-aaaa",
            Peer {
                pid,
                uid: unsafe { libc::getuid() },
                gid: unsafe { libc::getgid() },
                accepted_at: 0,
            },
        )
        .expect_err("an exited peer has no identity left to check");
    assert!(
        err.to_string().contains("/proc/"),
        "unexpected reason: {err}"
    );
}

/// A resident is a transient unit and the kill lands on its frozen cgroup, so
/// `--collect` removes the unit as the processes die — routinely while
/// `systemctl kill` is still running, which makes that command fail. Measured
/// on this host before the fix: five stops in fifteen answered `not-found`
/// while the resident was demonstrably alive immediately beforehand (process
/// running, unit active, registry `running`).
///
/// `not-found` is the answer for a unit that was already gone before the stop
/// began, and the probe at the top of `stop` returns early in that case. So a
/// unit that disappears *during* the stop was ended by it, and the honest
/// answer is `stopped`. The phone renders `not-found` as "nothing was running
/// to stop", which about a model that was running is simply false.
#[test]
fn a_kill_that_reports_failure_because_the_unit_vanished_is_still_a_stop() {
    let (launcher, seen) = scripted(
        vec![
            Ran::exited(0, RUNNING), // it is there when the stop begins
            // Gone once the kill has landed: `--collect` removed the unit.
            Ran::exited(
                0,
                "LoadState=not-found\nActiveState=inactive\nSubState=dead\n",
            ),
        ],
        // `systemctl kill` fails: the unit it was given no longer exists.
        |verb| {
            if verb == "kill" {
                Ran::exited(
                    1,
                    "Failed to add reference to unit resident-x.service: Unit not found.",
                )
            } else {
                Ran::exited(0, "")
            }
        },
    );

    let outcome = launcher.stop("resident-proj-aaaa.service").unwrap();
    assert_eq!(
        outcome,
        StopOutcome::Stopped,
        "a resident this stop killed was reported as though nothing had been running"
    );
    let verbs = seen.lock().unwrap().clone();
    assert!(
        verbs.iter().any(|v| v == "kill"),
        "the kill never ran: {verbs:?}"
    );
}

// ---------------------------------------------------------------------------
// The operator's opening words.

/// Property: the prompt never appears in the argument vector, under either
/// launcher.
///
/// `/proc/<pid>/cmdline` is readable by everything running as this user, and
/// on this machine that is every other resident. The operator's first message
/// to one session is not a thing the others get to read, so it travels as a
/// systemd credential — a tmpfs the manager builds for this unit alone, mode
/// 0400, placed before `execve` — or, where there is no manager, as a 0600
/// file the shim unlinks the moment it has read it.
///
/// Mutation: put `--prompt` back in `shim_argv`. Both halves of this fail.
#[test]
fn the_prompt_travels_as_a_credential_and_never_in_argv() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("a.sock"));
    s.prompt = Some("the operator's opening words".into());

    let argv = systemd_run_argv(&s);
    assert!(
        !argv.iter().any(|a| a.contains("opening words")),
        "the prompt leaked into argv: {argv:?}"
    );
    assert!(
        argv.iter()
            .any(|a| a.starts_with("--property=LoadCredential=prompt:")),
        "no credential was loaded: {argv:?}"
    );
    assert!(
        argv.windows(2)
            .any(|w| w[0] == "--prompt-credential" && w[1] == "prompt"),
        "the shim was not told to read the credential: {argv:?}"
    );

    let child = tunel_cp::launcher::child_argv(&s);
    assert!(
        !child.iter().any(|a| a.contains("opening words")),
        "the prompt leaked into a plain child's argv: {child:?}"
    );
    let staged_path = tunel_cp::launcher::prompt_staging_path(&s);
    assert!(
        child
            .windows(2)
            .any(|w| { w[0] == "--prompt-file" && w[1] == staged_path.to_string_lossy() }),
        "a plain child was not given the staged prompt path: {child:?}"
    );
}

/// Property: a launch with no prompt asks for no credential and names no
/// file.
///
/// Without this, the test above passes just as well against a launcher that
/// unconditionally loads a credential from a file that does not exist — which
/// systemd refuses, so every resume (which carries no prompt, its instructions
/// already being in the session) would fail to start.
#[test]
fn a_launch_with_no_prompt_asks_for_no_credential() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("a.sock"));
    s.prompt = None;

    let argv = systemd_run_argv(&s);
    assert!(
        !argv.iter().any(|a| a.contains("LoadCredential")),
        "a promptless launch loaded a credential: {argv:?}"
    );
    assert!(!has(&argv, "--prompt-credential"));
    assert!(!has(&tunel_cp::launcher::child_argv(&s), "--prompt-file"));
}

/// Property: the path a launcher stages is inside `store_dir`.
///
/// `store_dir` is already in the unit's `InaccessiblePaths`, so a resident
/// cannot read the staging copy even during the moment it exists — it reads
/// only the credential the manager hands it. The file's mode and contents are
/// checked beside `stage_prompt`, before a shim can consume and unlink it.
#[test]
fn prompt_staging_path_is_inside_the_unreachable_store() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("a.sock"));
    s.prompt = Some("private words".into());
    let path = tunel_cp::launcher::prompt_staging_path(&s);
    assert!(
        path.starts_with(&s.store_dir),
        "the prompt was staged outside the store: {}",
        path.display()
    );
}

// Operator, 2026-10-25: "they are not detected by tunel"; 2026-10-27: "(5)
// let’s try then." Quantity: the main pid and cgroup path read out of one
// `systemctl show`, and the refusals for a unit that holds no process.
#[test]
fn systemd_unit_processes_parses_main_pid_and_control_group() {
    let cg = "/user.slice/user-1000.slice/user@1000.service/app.slice/resident-m1.service";
    assert_eq!(
        parse_unit_processes(&format!("MainPID=4242\nControlGroup={cg}\n")),
        Some((4242, cg.to_string()))
    );
    // Either order: `systemctl show` prints properties in its own order, not
    // the order they were asked for.
    assert_eq!(
        parse_unit_processes(&format!("ControlGroup={cg}\nMainPID=4242\n")),
        Some((4242, cg.to_string()))
    );
    // No main process: not a unit with processes to speak of.
    assert_eq!(
        parse_unit_processes(&format!("MainPID=0\nControlGroup={cg}\n")),
        None
    );
    // A unit the manager has not given a cgroup (gone, or never started).
    assert_eq!(parse_unit_processes("MainPID=4242\nControlGroup=\n"), None);
    assert_eq!(parse_unit_processes("MainPID=4242\n"), None);
    // A path that is not absolute, or that climbs, is not read from.
    assert_eq!(
        parse_unit_processes("MainPID=4242\nControlGroup=app.slice/x.service\n"),
        None
    );
    assert_eq!(
        parse_unit_processes("MainPID=4242\nControlGroup=/app.slice/../../etc\n"),
        None
    );
}

// Operator, 2026-10-25: "they are not detected by tunel". Quantity: the pids
// the systemd launcher reports for a unit, read from the `cgroup.procs` of the
// group the manager named, under an injected cgroup root.
#[test]
fn systemd_unit_processes_reads_the_named_groups_procs() {
    let root = tempfile::tempdir().unwrap();
    let cg = "/app.slice/resident-m1.service";
    let group = root.path().join(cg.trim_start_matches('/'));
    std::fs::create_dir_all(&group).unwrap();
    std::fs::write(group.join("cgroup.procs"), "4242\n4250\n4251\n").unwrap();
    let asked = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let seen = asked.clone();
    let show = format!("MainPID=4242\nControlGroup={cg}\n");
    let launcher = SystemdLauncher::with_runner(move |argv, _| {
        seen.lock().unwrap().push(argv.to_vec());
        Ok(Ran::exited(0, &show))
    })
    .with_cgroup_root(root.path());

    assert_eq!(
        launcher.unit_processes("resident-m1.service"),
        Some((4242, vec![4242, 4250, 4251]))
    );
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1, "one systemctl call, not one per property");
    assert!(asked[0].iter().any(|a| a == "resident-m1.service"));
    assert!(
        asked[0]
            .iter()
            .any(|a| a == "--property=MainPID,ControlGroup"),
        "{:?}",
        asked[0]
    );

    // A manager that cannot answer is no list, not an empty one.
    let failing =
        SystemdLauncher::with_runner(|_, _| Ok(Ran::exited(1, ""))).with_cgroup_root(root.path());
    assert_eq!(failing.unit_processes("resident-m1.service"), None);
}

// Operator, 2026-10-25: "they are not detected by tunel". Quantity: the main
// pid and the pids reported for the unit the `--no-systemd` launcher started,
// whose child spawns a grandchild.
#[test]
fn child_launcher_reports_its_child_and_descendants() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    // Stands in for the shim: it ignores its arguments, prints the pid of the
    // grandchild it starts, and waits. Bounded by `sleep 300`, and killed with
    // its whole process group by `stop` below.
    let leader = dir.path().join("leader.sh");
    std::fs::write(
        &leader,
        "#!/bin/bash\nsleep 300 &\necho $! > \"$0.child\"\nwait\n",
    )
    .unwrap();
    std::fs::set_permissions(&leader, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut s = spec(dir.path(), &sock);
    s.resident_bin = leader.clone();
    s.prompt = None;
    let launcher = ChildLauncher::default();
    launcher.launch(&s).unwrap();
    // Stops the group however the test ends, so a failed assertion cannot
    // leave the leader and its `sleep` running.
    struct StopOnDrop<'a>(&'a ChildLauncher);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            let _ = self.0.stop("resident-m1.service");
        }
    }
    let _stop = StopOnDrop(&launcher);

    let grandchild: i32 = wait_past(PROCESS_START, "the leader to name its child", || {
        Ok(std::fs::read_to_string(dir.path().join("leader.sh.child"))
            .ok()
            .and_then(|t| t.trim().parse().ok()))
    });
    let (main, pids) = wait_past(
        PROCESS_START,
        "the launcher to report the grandchild",
        || {
            Ok(launcher
                .unit_processes("resident-m1.service")
                .filter(|(_, pids)| pids.contains(&grandchild)))
        },
    );
    let stat = std::fs::read_to_string(format!("/proc/{grandchild}/stat")).unwrap();
    let ppid: i32 = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        main, ppid,
        "the main pid is the launched child, the grandchild's parent"
    );
    assert!(pids.contains(&main), "{pids:?}");
    assert!(pids.contains(&grandchild), "{pids:?}");
    // Nothing outside the tree: not this test process, not pid 1.
    assert!(!pids.contains(&(std::process::id() as i32)), "{pids:?}");
    assert!(!pids.contains(&1), "{pids:?}");
    // A unit nothing was launched for has no processes to speak of.
    assert_eq!(launcher.unit_processes("resident-m2.service"), None);

    assert_eq!(
        launcher.stop("resident-m1.service").unwrap(),
        StopOutcome::Stopped
    );
}
