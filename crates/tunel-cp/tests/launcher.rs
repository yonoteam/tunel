use proto::testing::{wait, wait_past, PROCESS_START};
use std::os::unix::fs::DirBuilderExt as _;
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
use tunel_cp::sandbox_policy::{resident_policy, SandboxLayout};
use tunel_sandbox::policy::Directive;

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
        sandbox_bin: "/usr/local/bin/tunel-sandbox".into(),
    }
}

/// The helper uses a fixed launch id so expected policy paths are deterministic.
fn layout(s: &LaunchSpec) -> SandboxLayout {
    SandboxLayout::new(
        std::path::Path::new("/tmp/tunel-sandbox-1000-test"),
        &s.unit,
        "launch-1",
        std::path::Path::new("/run/user/1000"),
    )
    .unwrap()
}

fn argv(s: &LaunchSpec) -> Vec<String> {
    systemd_run_argv(s, &layout(s))
}

/// Check whole paths in their actual directive category rather than substrings of rendered
/// policy.
fn lines(s: &LaunchSpec, pick: fn(&Directive) -> Option<&std::path::Path>) -> Vec<String> {
    resident_policy(s, &layout(s))
        .iter()
        .filter_map(pick)
        .map(|p| p.display().to_string())
        .collect()
}

/// The returned lines include both mandatory and optional writable paths. Other-harness state is writable only if
/// present. The mandatory-path contract is tested in `sandbox_policy.rs`.
fn rw_lines(s: &LaunchSpec) -> Vec<String> {
    lines(s, |d| match d {
        Directive::Rw { path, .. } => Some(path),
        _ => None,
    })
}

fn ro_lines(s: &LaunchSpec) -> Vec<String> {
    lines(s, |d| match d {
        Directive::Ro {
            path,
            optional: true,
        } => Some(path),
        _ => None,
    })
}

fn hide_lines(s: &LaunchSpec) -> Vec<String> {
    lines(s, |d| match d {
        Directive::Hide {
            path,
            optional: true,
        } => Some(path),
        _ => None,
    })
}

fn has(argv: &[String], element: &str) -> bool {
    argv.iter().any(|a| a == element)
}

/// Find the first non-flag argument so changing `--user` or another option cannot shift the
/// verb assertion.
fn verb(argv: &[String]) -> &str {
    argv[1..]
        .iter()
        .find(|a| !a.starts_with('-'))
        .unwrap_or_else(|| panic!("no verb in {argv:?}"))
}

/// Check distinct argv elements so a missing flag value cannot pass a joined-string
/// comparison.
fn value_after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let i = argv.iter().position(|a| a == flag)?;
    argv.get(i + 1).map(String::as_str)
}

fn arg_with_prefix<'a>(argv: &'a [String], prefix: &str) -> &'a str {
    let mut found = argv.iter().filter(|a| a.starts_with(prefix));
    let first = found
        .next()
        .unwrap_or_else(|| panic!("no {prefix} in {argv:?}"));
    assert!(found.next().is_none(), "{prefix} appears twice in {argv:?}");
    first
}

/// The helper treats an unreaped zombie as gone even while its `/proc` entry exists.
fn pid_is_alive(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // Find the state after the last closing parenthesis because the comm field may itself
    // contain spaces and parentheses.
    let Some((_, after)) = stat.rsplit_once(')') else {
        return false;
    };
    !after.trim_start().starts_with('Z')
}

/// Launch records contain pid and start ticks, unlike the fixture pidfiles.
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

/// Wait for nonempty content written by the launched process.
#[track_caller]
fn written(path: &std::path::Path) -> String {
    wait_past(PROCESS_START, &path.display().to_string(), || {
        Ok(std::fs::read_to_string(path)
            .ok()
            .filter(|text| !text.is_empty()))
    })
}

/// Assert each property by its exact name. An unrecognised systemd property can leave an
/// intended ceiling unapplied.
#[test]
fn a_resident_is_launched_under_the_configured_ceilings() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("a.sock"));
    s.limits = ResidentLimits {
        memory_max: "5G".into(),
        tasks_max: 512,
        cpu_weight: 40,
    };
    let argv = argv(&s);
    assert!(has(&argv, "--slice=tunel-residents.slice"), "{argv:?}");
    // Disable swap so crossing the memory ceiling does not defer termination until the
    // swapfile fills.
    assert!(has(&argv, "--property=MemoryMax=5G"), "{argv:?}");
    assert!(has(&argv, "--property=MemorySwapMax=0"), "{argv:?}");
    // Omit `MemoryHigh`: measured reclaim stalls caused `systemd-oomd` to kill a neighbour
    // instead. The measurement is recorded on `ResidentLimits`.
    assert!(
        !argv.iter().any(|a| a.contains("MemoryHigh")),
        "a throttle below the wall was configured: {argv:?}"
    );
    assert!(has(&argv, "--property=TasksMax=512"), "{argv:?}");
    assert!(has(&argv, "--property=CPUWeight=40"), "{argv:?}");
    // Raise the resident's OOM score so the kernel prefers it over the control plane that
    // provides Stop. A user unit can raise its own score without privilege.
    assert!(has(&argv, "--property=OOMScoreAdjust=1000"), "{argv:?}");
    // Omit `IOWeight` because this user manager has no delegated `io` controller.
    assert!(
        !argv.iter().any(|a| a.contains("IOWeight")),
        "an undelegated controller was configured: {argv:?}"
    );
    // Keep the default `OOMPolicy=stop` so an OOM-killed harness child terminates the unit and
    // produces its `oom-kill` result.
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
    })
    .with_private_tmp_reader(protected_private_tmp)
    .with_private_tmp_base(private_tmp_base());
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
    let launcher = Arc::new(
        SystemdLauncher::with_runner(move |argv, _| {
            recorded.lock().unwrap().push(argv.to_vec());
            Ok(Ran::exited(1, ""))
        })
        .with_private_tmp_reader(protected_private_tmp)
        .with_private_tmp_base(private_tmp_base()),
    );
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
        store_dir: "/home/tester/store".into(),
        sandbox_bin: "/usr/local/bin/tunel-sandbox".into(),
    };
    let layout = tunel_cp::sandbox_policy::SandboxLayout::new(
        std::path::Path::new("/tmp/tunel-sandbox-1000-test"),
        &launch.unit,
        "L",
        std::path::Path::new("/run/user/1000"),
    )
    .unwrap();
    let argv = app_run_argv(&launch, &layout).unwrap();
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
    })
    .with_private_tmp_reader(protected_private_tmp)
    .with_private_tmp_base(private_tmp_base());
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
    // Call production startup because the builder supplies a fake healthy disk sample to tests
    // without daemon loops.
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
    })
    .with_private_tmp_reader(protected_private_tmp)
    .with_private_tmp_base(private_tmp_base());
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
    })
    .with_private_tmp_reader(protected_private_tmp)
    .with_private_tmp_base(private_tmp_base());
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
                // The stable lock inode is written in place. Admission rejects partial reads,
                // so this observation retries them.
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
            // Wait for both readiness states. The ready proof is persisted before the daemon
            // clears its pending flag, so a one-shot can become ready first.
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
    let launcher = Arc::new(
        SystemdLauncher::with_runner(move |argv, _| {
            assert_eq!(verb(argv), "set-property");
            entered_tx.send(()).unwrap();
            release.lock().unwrap().recv().unwrap();
            Ok(Ran::exited(0, ""))
        })
        .with_private_tmp_reader(protected_private_tmp)
        .with_private_tmp_base(private_tmp_base()),
    );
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
    let failed = Arc::new(
        SystemdLauncher::with_runner(|_, _| Ok(Ran::exited(1, "")))
            .with_private_tmp_reader(protected_private_tmp)
            .with_private_tmp_base(private_tmp_base()),
    );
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

/// OOM detection counts only the unit's `oom-kill` verdict. Measurements on this host showed the generic
/// process-killed line also occurs when the unit keeps running, so matching it would report a
/// live resident as stopped.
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

/// The launcher bounds journal reads by the current state's timestamp to exclude a same-named unit's earlier
/// failure without losing a delayed ceiling-kill observation.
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
    let s = spec(dir.path(), &dir.path().join("a.sock"));
    let argv = argv(&s);

    assert!(has(&argv, "--unit=resident-m1.service"), "{argv:?}");
    // Keep harness state writable for resumable transcripts and OAuth credential refresh,
    // including nested harness starts. The sandbox makes the remaining filesystem read-only.
    let rw = rw_lines(&s);
    assert!(rw.contains(&dir.path().display().to_string()), "{rw:?}");
    assert!(rw.contains(&"/home/tester/.claude".to_string()), "{rw:?}");
    assert!(
        resident_policy(&s, &layout(&s))
            .iter()
            .any(|d| matches!(d, Directive::PrivateTmp { .. })),
        "no private tmp"
    );
    // Delegate namespace confinement entirely to the sandbox. User-manager namespace
    // properties can be skipped silently when unsupported.
    for gone in [
        "ProtectSystem",
        "ProtectHome",
        "ProtectControlGroups",
        "ReadWritePaths",
        "ReadOnlyPaths",
        "InaccessiblePaths",
        "BindReadOnlyPaths",
        "PrivateTmp",
    ] {
        assert!(
            !argv.iter().any(|a| a.contains(gone)),
            "{gone} is still set: {argv:?}"
        );
    }
    // The sandbox execs the shim as MainPID. The shim reports readiness and the manager
    // enforces the launcher's startup deadline.
    assert!(has(&argv, "--property=Type=notify"), "{argv:?}");
    assert!(has(&argv, "--property=NotifyAccess=main"), "{argv:?}");
    assert!(has(&argv, "--property=TimeoutStartSec=10000ms"), "{argv:?}");
    // Disable environment expansion so dollar signs in paths reach the sandbox and shim
    // unchanged.
    assert!(has(&argv, "--expand-environment=no"), "{argv:?}");
    let at = argv
        .iter()
        .position(|a| a == "/usr/local/bin/tunel-sandbox")
        .unwrap_or_else(|| panic!("the sandbox is not the command: {argv:?}"));
    assert_eq!(argv[at + 1], "--policy");
    assert_eq!(argv[at + 2], layout(&s).policy().display().to_string());
    assert_eq!(argv[at + 3], "--");
    assert_eq!(argv[at + 4], s.resident_bin.display().to_string());
    // Use the operator's user manager so launching requires no root, system-bus grant or
    // authorisation rule.
    assert!(has(&argv, "--user"), "{argv:?}");
    // Omit `User=` in a user unit. Changing credentials requires privileges the user manager
    // lacks and can fail with 216/GROUP before the resident starts.
    assert!(
        !argv.iter().any(|a| a.starts_with("--property=User=")),
        "a user unit must not carry a User= property: {argv:?}"
    );
    // Set HOME explicitly so credentials and resumable transcripts resolve under the
    // operator's account.
    assert!(has(&argv, "--setenv=HOME=/home/tester"), "{argv:?}");
    // Do not block launch on an authentication agent.
    assert!(has(&argv, "--no-ask-password"), "{argv:?}");
    // Pass scoped tool permissions and their value through argv rather than settings. Element
    // checks detect missing values.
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

    let argv = argv(&launch);
    let rw = rw_lines(&launch);
    for root in &policy.writable_roots {
        assert!(rw.contains(&root.display().to_string()), "{rw:?}");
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

/// Harness state must remain writable for transcripts and OAuth refresh, but executable
/// operator configuration must be read-only. Otherwise a resident with unscoped Write could
/// install a hook that later runs unconfined in the operator's terminal. Apply the restriction
/// to both harnesses because a resident can run either as a tool.
#[test]
fn a_resident_cannot_write_the_operators_executable_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let s = spec(dir.path(), &dir.path().join("a.sock"));
    let ro = ro_lines(&s);
    let rw = rw_lines(&s);

    for path in [
        // Protect interactive hooks and the settings that decide when tools need approval.
        "/home/tester/.claude/settings.json",
        "/home/tester/.claude/hooks",
        "/home/tester/.claude/plugins",
    ] {
        // Use optional read-only directives because a fresh account may lack these paths.
        // Mandatory missing paths would refuse launch.
        assert!(
            ro.contains(&path.to_string()),
            "{path} is writable by a resident: {ro:?}"
        );
    }

    // Protect the other harness's plugins, skills and execution policy even when this resident
    // uses Claude, since nested harnesses also need writable state.
    for path in [
        "/home/tester/.codex/plugins",
        "/home/tester/.codex/rules",
        "/home/tester/.codex/skills",
    ] {
        assert!(
            ro.contains(&path.to_string()),
            "{path} is writable by a resident: {ro:?}"
        );
    }

    // Leave other harness state writable so a new state directory in a harness release does
    // not cause unexplained runtime failures.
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
    // Check read-only entries lie under writable parents. The sandbox binds parents first,
    // then read-only descendants, so these entries restrict the writable mounts rather than
    // unrelated paths.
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
    let dir = scratch("a_home_directory_with_a");
    let mut s = spec(dir.path(), &dir.path().join("a.sock"));
    s.home = "/home/My Tester".into();
    let ro = round_tripped(&s, |d| match d {
        Directive::Ro { path, .. } => Some(path),
        _ => None,
    });

    // An unescaped space splits the policy path, leaving the actual hooks directory writable.
    assert!(
        ro.contains(&"/home/My Tester/.claude/hooks".to_string()),
        "{ro:?}"
    );
    assert!(
        ro.contains(&"/home/My Tester/.claude/settings.json".to_string()),
        "{ro:?}"
    );
}

/// Render and parse policy before checking paths so assertions cover escaping as well as
/// directive construction.
fn round_tripped(s: &LaunchSpec, pick: fn(&Directive) -> Option<&std::path::Path>) -> Vec<String> {
    let text = tunel_sandbox::policy::render(&resident_policy(s, &layout(s)));
    tunel_sandbox::policy::parse(&text)
        .unwrap_or_else(|e| panic!("the rendered policy does not parse: {e}\n{text}"))
        .iter()
        .filter_map(pick)
        .map(|p| p.display().to_string())
        .collect()
}

/// Create hook and plugin directories before launch. Optional read-only directives skip absent
/// paths, which would otherwise let a resident create executable configuration inside a
/// writable parent. Empty directories add no harness behavior.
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
    // Do not create `settings.json`: that would introduce operator configuration nobody
    // supplied.
    assert!(!home.path().join(".claude/settings.json").exists());
}

/// Create the other installed harness's protected directories too. Skipping absent read-only
/// entries under writable state would let a nested harness modify execution policy.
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

/// The launcher does not create a state tree for a harness that has never run. Its presence could incorrectly
/// imply that harness is installed.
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
    // Derive the runtime bus directory from this process's uid. Boot or linger launches may
    // lack XDG_RUNTIME_DIR, and inherited values can address another account. Compare with `id
    // -u` independently of the crate's uid helper.
    let out = std::process::Command::new("id").arg("-u").output().unwrap();
    let uid = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert_eq!(
        tunel_cp::launcher::runtime_dir(),
        std::path::PathBuf::from(format!("/run/user/{uid}"))
    );
}

#[test]
fn a_directory_with_a_space_stays_one_write_hole() {
    let dir = scratch("a_directory_with_a_space");
    let project = dir.path().join("My Project");
    std::fs::create_dir(&project).unwrap();
    let rw = round_tripped(&spec(&project, &project.join("a.sock")), |d| match d {
        Directive::Rw { path, .. } => Some(path),
        _ => None,
    });

    // An unescaped space would make the policy grant writes to the path ending at `My` instead
    // of the intended project directory.
    assert!(rw.contains(&project.display().to_string()), "{rw:?}");
    assert!(rw.contains(&"/home/tester/.claude".to_string()), "{rw:?}");
}

/// A resident inherits group access to the tunnel control socket. Read-only mounts alone do
/// not block Unix socket connections, which could forge acknowledgements or pushes or occupy
/// the control-plane slot. Hide the registry and store too because they supply the activity
/// map and scrollback.
#[test]
fn a_resident_cannot_reach_the_tunnel_link_or_the_control_planes_state() {
    let dir = scratch("a_resident_cannot_reach");
    let sock = dir.path().join("adapter.sock");
    let mut s = spec(dir.path(), &sock);
    s.tunnel_socket = "/etc/tunel/state/cp.sock".into();
    s.registry_path = "/etc/tunel/state-cp/registry-residents.json".into();
    s.store_dir = "/etc/tunel/state-cp/traces".into();
    let blocked = hide_lines(&s);

    for path in [
        "/etc/tunel/state/cp.sock",
        "/etc/tunel/state-cp/registry-residents.json",
        // Hide the registry writer lock too: flock needs only a readable descriptor, so a
        // resident could block registry operations including Stop.
        "/etc/tunel/state-cp/registry-residents.json.lock",
        "/etc/tunel/state-cp/traces",
        // Hide the singleton lock so a resident cannot prevent the control plane from
        // restarting.
        &format!("{}.pid", sock.display()),
    ] {
        // Optional hide directives must tolerate paths not created yet instead of refusing
        // launch.
        assert!(
            blocked.contains(&path.to_string()),
            "{path} is reachable from inside a resident: {blocked:?}"
        );
    }

    // Keep the adapter socket reachable because the shim reports every trace and lifecycle
    // event through it.
    assert!(
        !blocked.iter().any(|e| *e == sock.display().to_string()),
        "the adapter socket must stay reachable: {blocked:?}"
    );
}

#[test]
fn a_blocked_path_with_a_space_stays_one_entry() {
    let dir = scratch("a_blocked_path_with_a_sp");
    let mut s = spec(dir.path(), &dir.path().join("adapter.sock"));
    s.store_dir = "/var/lib/tunel state/traces".into();
    let blocked = round_tripped(&s, |d| match d {
        Directive::Hide { path, .. } => Some(path),
        _ => None,
    });

    // An unescaped space would hide a different path while leaving the actual trace store
    // reachable.
    assert!(
        blocked.contains(&"/var/lib/tunel state/traces".to_string()),
        "{blocked:?}"
    );
}

/// The launcher rejects a layout that hides the adapter socket inside another protected path. Otherwise
/// residents launch without being able to report events.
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
    let s = spec(dir.path(), &sock);
    let argv = argv(&s);
    let l = layout(&s);
    assert!(resident_policy(&s, &l).contains(&Directive::PrivateTmp {
        tmp: l.tmp(),
        var_tmp: l.var_tmp(),
    }));
    assert!(argv
        .iter()
        .any(|arg| arg == "--setenv=TUNEL_MCP_RELAY_SOCKET=/tmp/tunel-mcp-relay.sock"));
}

#[test]
fn the_stop_plan_freezes_then_kills_then_thaws() {
    let plan = stop_plan("resident-m1.service");
    // Check the named kill step rather than relying only on its position in the plan.
    let verbs: Vec<&str> = plan.steps().iter().map(|cmd| verb(cmd)).collect();
    assert_eq!(verbs, vec!["show", "freeze", "kill", "thaw"]);

    for cmd in plan.steps() {
        assert_eq!(cmd[0], "systemctl", "{cmd:?}");
        // Keep every step on the launch's user manager. Omitting `--user` can query the system
        // manager and falsely report a live resident absent.
        assert!(has(cmd, "--user"), "{cmd:?}");
        assert!(has(cmd, "resident-m1.service"), "{cmd:?}");
        // Prevent a missing authorisation rule from blocking Stop on an authentication agent.
        assert!(has(cmd, "--no-ask-password"), "{cmd:?}");
    }

    assert!(has(&plan.kill, "--signal=SIGKILL"), "{:?}", plan.kill);
    assert!(has(&plan.kill, "--kill-whom=all"), "{:?}", plan.kill);
    // Probe `LoadState` so an activating unit cannot be mistaken for an absent one.
    assert!(
        plan.probe.iter().any(|a| a.contains("LoadState")),
        "{:?}",
        plan.probe
    );
}

/// The helper records the verb sequence while supplying scripted `show` results and fixed responses for
/// other commands.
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
                // Repeat the final state so polling cannot exhaust the fixture.
                states.get(n).or_else(|| states.last()).unwrap().clone()
            }
            other => others(other),
        })
    })
    .with_private_tmp_reader(protected_private_tmp)
    .with_private_tmp_base(private_tmp_base());
    (launcher, seen)
}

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
    // Confirm unit state after thawing before acknowledging. A successfully sent signal alone
    // does not prove termination.
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["show", "freeze", "kill", "thaw", "show"]
    );
}

#[test]
fn an_unreadable_state_after_the_kill_is_never_reported_as_stopped() {
    // A failed bus query can return no output. Check command status before parsing, or empty
    // output can falsely appear to confirm an absent unit.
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
    assert_eq!(seen.lock().unwrap().as_slice(), ["show"]);
}

#[test]
fn a_failed_kill_is_only_excused_by_a_state_that_could_be_read() {
    // A unit may exit between probe and kill, but a timed-out confirmation is not evidence of
    // termination.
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

    // A transient unit can be collected while `systemctl kill` still runs, making the command
    // fail after processes terminate. Measurements on this host found five such `not-found`
    // answers in fifteen stops of previously live residents. Return `Stopped` after confirming
    // absence: it asserts termination, not which process caused it. `NotFound` would
    // incorrectly tell the phone nothing had been running.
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

    // An activating unit can have live processes even when `is-active` would fail.
    let activating = parse_unit_state("LoadState=loaded\nActiveState=activating\nSubState=start\n");
    assert!(activating.is_loaded());
    assert!(!activating.is_gone());

    let running = parse_unit_state("LoadState=loaded\nActiveState=active\nSubState=running\n");
    assert!(running.is_loaded());
    assert!(!running.is_gone());

    // A deactivating unit can still contain processes.
    let dying =
        parse_unit_state("LoadState=loaded\nActiveState=deactivating\nSubState=stop-sigterm\n");
    assert!(!dying.is_gone());

    let dead = parse_unit_state("LoadState=loaded\nActiveState=failed\nSubState=failed\n");
    assert!(dead.is_gone());
}

#[test]
fn a_unit_name_with_a_glob_is_rejected_not_executed() {
    // Unit names are patterns to `systemctl`. Reject glob characters so a directory such as
    // `web*` cannot target multiple residents.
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

/// The character `@` selects a systemd template instance rather than an ordinary unit.
/// Sanitize it from the directory-derived id stem and reject it in supplied unit names, or
/// systemd would resolve a nonexistent template.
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

/// The helper keeps project and store scratch under the checkout because private tmp hides host `/tmp` and
/// the sandbox refuses policy paths there. Use short random names without the label so socket
/// paths fit `SUN_LEN`.
fn scratch(_label: &str) -> tempfile::TempDir {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/lt");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    tempfile::Builder::new()
        .prefix("")
        .rand_bytes(6)
        .tempdir_in(root)
        .unwrap()
}

/// Return a chosen interface response and exit code without running a real sandbox.
fn fake_sandbox(dir: &std::path::Path, answer: &str, code: i32) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    // Use a different executable path for each response so fixtures in one directory remain
    // independent.
    let path = dir.join(format!("fake-sandbox-{answer}-{code}"));
    std::fs::write(&path, format!("#!/bin/sh\necho '{answer}'\nexit {code}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Execute the sandbox fixture so its script supplies the interface answer.
fn run_for_real(argv: &[String]) -> anyhow::Result<Ran> {
    let out = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .output()?;
    Ok(Ran::exited(
        out.status.code().unwrap_or(1),
        &String::from_utf8_lossy(&out.stdout),
    ))
}

type Seen = Arc<Mutex<Vec<Vec<String>>>>;

/// Execute the sandbox fixture but script unit start, journal and state-query responses.
/// Record every command for ordering assertions.
fn scripted_launch(
    sandbox: std::path::PathBuf,
    started: Ran,
    journal: &'static str,
    show: &'static str,
) -> (SystemdLauncher, Seen) {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = seen.clone();
    let launcher = SystemdLauncher::with_runner(move |argv: &[String], _| {
        recorder.lock().unwrap().push(argv.to_vec());
        if std::path::Path::new(&argv[0]) == sandbox {
            return run_for_real(argv);
        }
        Ok(match argv[0].as_str() {
            "systemd-run" => started.clone(),
            "journalctl" => Ran::exited(0, journal),
            _ if verb(argv) == "show" => Ran::exited(0, show),
            _ => Ran::exited(0, ""),
        })
    })
    .with_private_tmp_reader(protected_private_tmp)
    .with_private_tmp_base(private_tmp_base());
    (launcher, seen)
}

/// Place the project, home and store under the scratch directory for a launch using the
/// selected sandbox.
fn scratch_spec(dir: &std::path::Path, sandbox: std::path::PathBuf) -> LaunchSpec {
    let mut s = spec(&dir.join("project"), &dir.join("adapter.sock"));
    std::fs::create_dir_all(&s.dir).unwrap();
    s.tunnel_socket = dir.join("cp.sock");
    s.registry_path = dir.join("registry.json");
    s.store_dir = dir.join("store");
    std::fs::create_dir_all(&s.store_dir).unwrap();
    s.home = dir.join("home");
    s.sandbox_bin = sandbox;
    s
}

fn launch_dirs(s: &LaunchSpec) -> Vec<String> {
    match std::fs::read_dir(
        tunel_cp::sandbox_policy::unit_dir_in(&private_tmp_base(), &s.store_dir, &s.unit).unwrap(),
    ) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn ran_systemd_run(seen: &Seen) -> bool {
    seen.lock().unwrap().iter().any(|a| a[0] == "systemd-run")
}

/// The launcher bounds failed-launch journal queries by time and entry count. Resident ids persist across
/// launches, so unbounded reads can classify an earlier failure and grow with journal history.
/// Request message text alone for sandbox classification.
#[test]
fn the_journal_query_after_a_failed_launch_is_bounded() {
    let dir = scratch("journal-bounded");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let (launcher, seen) = scripted_launch(sandbox.clone(), Ran::exited(1, ""), "", DEAD);
    let _ = launcher.launch(&scratch_spec(dir.path(), sandbox));

    let commands = seen.lock().unwrap().clone();
    let journal = commands
        .iter()
        .find(|argv| argv[0] == "journalctl")
        .unwrap_or_else(|| panic!("no journal query after a failed launch: {commands:?}"));
    assert!(has(journal, "--user"), "{journal:?}");
    assert!(has(journal, "resident-m1.service"), "{journal:?}");
    assert_eq!(value_after(journal, "-o"), Some("cat"), "{journal:?}");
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

fn is_sandbox_unavailable(err: &anyhow::Error) -> bool {
    err.downcast_ref::<tunel_cp::sandbox_policy::SandboxUnavailable>()
        .is_some()
}

/// Refuse a missing or incompatible sandbox before writing launch state or starting a unit.
/// There is no unconfined fallback.
#[test]
fn a_missing_or_older_sandbox_refuses_before_anything_is_started() {
    let dir = scratch("sandbox-version");
    for (label, sandbox) in [
        ("an older interface", fake_sandbox(dir.path(), "2", 0)),
        ("a failing sandbox", fake_sandbox(dir.path(), "1", 3)),
        ("no sandbox at all", dir.path().join("no-such-sandbox")),
    ] {
        let (launcher, seen) = scripted_launch(sandbox.clone(), Ran::exited(0, ""), "", RUNNING);
        let s = scratch_spec(dir.path(), sandbox);
        let err = launcher.launch(&s).expect_err(label);
        assert!(is_sandbox_unavailable(&err), "{label}: {err:#}");
        assert!(!ran_systemd_run(&seen), "{label}: a unit was started");
        assert!(launch_dirs(&s).is_empty(), "{label}: {:?}", launch_dirs(&s));
    }
}

/// Check the interface on every launch. A desk update can replace the sandbox while the
/// control plane remains running, so caching success would admit an unchecked interface.
///
/// Mutation: caching the first successful `check_interface` allowed the second launch instead
/// of refusing it.
#[test]
fn a_sandbox_replaced_under_a_running_launcher_refuses_the_next_launch() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("sandbox-swapped");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let (launcher, seen) = scripted_launch(sandbox.clone(), Ran::exited(0, ""), "", RUNNING);
    let s = scratch_spec(dir.path(), sandbox.clone());
    launcher.launch(&s).expect("a matching sandbox launches");

    std::fs::write(&sandbox, "#!/bin/sh\necho '2'\nexit 0\n").unwrap();
    std::fs::set_permissions(&sandbox, std::fs::Permissions::from_mode(0o755)).unwrap();
    let started_before = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|a| a[0] == "systemd-run")
        .count();
    let err = launcher
        .launch(&s)
        .expect_err("the replaced sandbox is refused");
    assert!(is_sandbox_unavailable(&err), "{err:#}");
    let started_after = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|a| a[0] == "systemd-run")
        .count();
    assert_eq!(
        started_before, started_after,
        "a unit was started through the unchecked sandbox"
    );
}

/// An AppArmor profile missing on a host with restricted unprivileged namespaces can refuse
/// namespace creation. Classify that as `SandboxUnavailable` rather than a harness failure.
#[test]
fn a_namespace_refusal_reads_as_the_sandbox_being_unusable() {
    let dir = scratch("namespace-refusal");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let (launcher, _) = scripted_launch(
        sandbox.clone(),
        Ran::exited(1, ""),
        "tunel-sandbox: setgroups /proc/self/setgroups: EACCES (Permission denied)\nresident-m1.service: Main process exited, code=exited, status=70/n/a\n",
        DEAD,
    );
    let s = scratch_spec(dir.path(), sandbox);
    let err = launcher.launch(&s).expect_err("the start was refused");
    assert!(is_sandbox_unavailable(&err), "{err:#}");
    assert!(format!("{err:#}").contains("setgroups"), "{err:#}");
    // Check failed-start cleanup removes its launch directory.
    assert!(launch_dirs(&s).is_empty(), "{:?}", launch_dirs(&s));
}

/// Journal ingestion is asynchronous. Retry once when the first read cannot classify a refused
/// start so a late namespace diagnostic still yields `SandboxUnavailable`.
#[test]
fn a_namespace_line_the_journal_had_not_taken_in_yet_is_read_on_the_second_try() {
    let dir = scratch("journal-late");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = reads.clone();
    let real_sandbox = sandbox.clone();
    let launcher = SystemdLauncher::with_runner(move |argv: &[String], _| {
        if std::path::Path::new(&argv[0]) == real_sandbox {
            return run_for_real(argv);
        }
        Ok(match argv[0].as_str() {
            "systemd-run" => Ran::exited(1, ""),
            "journalctl" => {
                if counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    Ran::exited(0, "")
                } else {
                    Ran::exited(
                        0,
                        "tunel-sandbox: unshare user|mount: EPERM (Operation not permitted)\n",
                    )
                }
            }
            _ if verb(argv) == "show" => Ran::exited(0, DEAD),
            _ => Ran::exited(0, ""),
        })
    })
    .with_private_tmp_reader(protected_private_tmp)
    .with_private_tmp_base(private_tmp_base());
    let err = launcher
        .launch(&scratch_spec(dir.path(), sandbox))
        .expect_err("the start was refused");
    assert!(is_sandbox_unavailable(&err), "{err:#}");
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// Other sandbox failures, such as a missing mandatory bind path, remain failed starts
/// carrying the sandbox diagnostic.
#[test]
fn a_path_refusal_is_a_failed_start_that_names_the_line() {
    let dir = scratch("path-refusal");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let (launcher, _) = scripted_launch(
        sandbox.clone(),
        Ran::exited(1, ""),
        "tunel-sandbox: ignored /proc/x (proc, rw) in readonly: EPERM: why\ntunel-sandbox: binds /home/op/.codex: ENOENT (No such file or directory)\n",
        DEAD,
    );
    let err = launcher
        .launch(&scratch_spec(dir.path(), sandbox))
        .expect_err("the start was refused");
    assert!(!is_sandbox_unavailable(&err), "{err:#}");
    assert!(
        format!("{err:#}").contains("tunel-sandbox: binds /home/op/.codex: ENOENT"),
        "{err:#}"
    );
}

/// Stop a timed-out start before answering so a refused launch cannot continue starting
/// afterwards.
#[test]
fn a_start_that_never_reports_ready_is_stopped_before_the_answer() {
    let dir = scratch("start-timeout");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let (launcher, seen) = scripted_launch(sandbox.clone(), Ran::timed_out(), "", DEAD);
    let s = scratch_spec(dir.path(), sandbox);
    let err = launcher.launch(&s).expect_err("the start timed out");
    assert!(!is_sandbox_unavailable(&err), "{err:#}");
    let commands = seen.lock().unwrap().clone();
    let after: Vec<&str> = commands
        .iter()
        .skip_while(|a| a[0] != "systemd-run")
        .skip(1)
        .filter(|a| a[0] == "systemctl")
        .map(|a| verb(a))
        .collect();
    assert!(
        after.contains(&"kill"),
        "the unit was not stopped: {commands:?}"
    );
    // Remove launch backing only after termination is confirmed.
    assert!(launch_dirs(&s).is_empty(), "{:?}", launch_dirs(&s));
}

/// A confirmed start owns the unit name. Keep its policy and private temporary directories
/// while removing leftovers from earlier launches.
#[test]
fn a_started_launch_keeps_its_own_directory_and_drops_older_ones() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("started-launch");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let (launcher, _) = scripted_launch(sandbox.clone(), Ran::exited(0, ""), "", RUNNING);
    let s = scratch_spec(dir.path(), sandbox);
    let stale = tunel_cp::sandbox_policy::unit_dir_in(&private_tmp_base(), &s.store_dir, &s.unit)
        .unwrap()
        .join("0-stale");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(stale.join("tmp"))
        .unwrap();

    launcher.launch(&s).unwrap();

    let dirs = launch_dirs(&s);
    assert_eq!(dirs.len(), 1, "{dirs:?}");
    assert_ne!(dirs[0], "0-stale");
    let own = tunel_cp::sandbox_policy::unit_dir_in(&private_tmp_base(), &s.store_dir, &s.unit)
        .unwrap()
        .join(&dirs[0]);
    for (name, mode) in [("tmp", 0o1777), ("var-tmp", 0o1777), ("policy", 0o600)] {
        let meta = std::fs::metadata(own.join(name)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, mode, "{name}");
    }
    let policy = std::fs::read_to_string(own.join("policy")).unwrap();
    assert!(
        tunel_sandbox::policy::parse(&policy).is_ok(),
        "the written policy does not parse:\n{policy}"
    );
}

/// The launcher matches unit names as whole cgroup path segments. A containing unit name identifies a
/// different resident.
#[test]
fn a_cgroup_names_its_unit_only_as_a_whole_path_segment() {
    let unit = "resident-m1.service";
    let user_manager =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/resident-m1.service\n";
    assert!(cgroup_names_unit(user_manager, unit));
    // Include descendant cgroups because harness subprocesses remain in the resident unit.
    assert!(cgroup_names_unit(
        "0::/user.slice/user@1000.service/app.slice/resident-m1.service/sub\n",
        unit
    ));
    // A cgroup v1 line prefixes the path with hierarchy and controller fields.
    assert!(cgroup_names_unit(
        "1:name=systemd:/user.slice/user@1000.service/resident-m1.service\n",
        unit
    ));

    assert!(!cgroup_names_unit(
        "0::/user.slice/user@1000.service/app.slice/resident-m2.service\n",
        unit
    ));
    assert!(!cgroup_names_unit(
        "0::/user.slice/user@1000.service/app.slice/resident-m1.service-2.service\n",
        unit
    ));
    // Login scopes and control-plane processes are outside this resident unit.
    assert!(!cgroup_names_unit(
        "0::/user.slice/user-1000.slice/session-3.scope\n",
        unit
    ));
}

#[test]
fn a_start_time_is_read_past_a_process_name_that_contains_spaces_and_parens() {
    // The unescaped comm field in `/proc/<pid>/stat` may contain spaces and closing
    // parentheses. Find field 22 after its final parenthesis instead of splitting the entire
    // line. The fixture uses state S and eighteen filler fields before start ticks.
    let filler = vec!["0"; 18].join(" ");
    let stat = format!("42 (weird ) name) S {filler} 987654 more fields\n");
    assert_eq!(parse_start_ticks(&stat), Some(987_654));

    // Check the kernel's actual layout as well as the synthetic field arithmetic.
    let mine = std::fs::read_to_string("/proc/self/stat").unwrap();
    assert!(parse_start_ticks(&mine).is_some(), "{mine}");
}

#[test]
fn a_unit_with_no_main_process_yields_no_pid() {
    assert_eq!(parse_main_pid("MainPID=1234\n"), Some(1234));
    // Treat MainPID zero as absence rather than a matchable process id.
    assert_eq!(parse_main_pid("MainPID=0\n"), None);
    assert_eq!(parse_main_pid(""), None);
    assert_eq!(parse_main_pid("ActiveState=active\n"), None);
}

/// Inject peer facts to exercise races and unavailable manager data that cannot be scheduled
/// deterministically with live processes.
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

    // Accept the shim only when its cgroup, MainPID and start time agree with the connection.
    assert!(verify_resident_peer(&facts(IN_UNIT, Some(4242), 4242, 900, 1000)).is_ok());

    // Same-account processes can reach the socket, so membership in another resident unit must
    // be refused.
    let elsewhere =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/resident-m2.service\n";
    assert!(verify_resident_peer(&facts(elsewhere, Some(4242), 77, 900, 1000)).is_err());

    // A harness child in the correct cgroup is still not the shim MainPID.
    let err = verify_resident_peer(&facts(IN_UNIT, Some(4242), 77, 900, 1000)).unwrap_err();
    assert!(err.contains("main process"), "{err}");

    // Without MainPID evidence, cgroup membership alone cannot verify the peer.
    let err = verify_resident_peer(&facts(IN_UNIT, None, 4242, 900, 1000)).unwrap_err();
    assert!(err.contains("no main process"), "{err}");

    // Reject pid reuse when the current process started after connection acceptance.
    let err = verify_resident_peer(&facts(IN_UNIT, Some(4242), 4242, 1200, 1000)).unwrap_err();
    assert!(err.contains("after the connection was accepted"), "{err}");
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

    let argv_a = argv(&resident_a);
    let argv_b = argv(&resident_b);
    assert!(
        has(&argv_a, "--unit=resident-same-dir-a.service"),
        "{argv_a:?}"
    );
    assert!(
        has(&argv_b, "--unit=resident-same-dir-b.service"),
        "{argv_b:?}"
    );
    assert_ne!(layout(&resident_a).tmp(), layout(&resident_b).tmp());

    // Bypass the high-level directory occupancy guard to test unit and peer identities for a
    // shared workspace. Directory equality must not authorise one resident's peer as another's.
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
    // Model a same-account process connecting to an accessible socket while claiming another
    // resident id.
    let (mine, _other) = UnixStream::pair().unwrap();
    let me = Peer::of(&mine).unwrap();
    let launcher = SystemdLauncher::new();
    let err = launcher.verify_peer("m1", me).unwrap_err();
    assert!(err.to_string().contains("cgroup"), "{err}");

    // Validate the unverified id before it becomes a systemctl unit pattern.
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

    let (mine, _other) = UnixStream::pair().unwrap();
    let me = Peer::of(&mine).unwrap();
    assert!(launcher.verify_peer("m1", me).is_err());

    assert!(launcher.verify_peer("m2", shim).is_err());

    assert_eq!(
        launcher.stop("resident-m1.service").unwrap(),
        StopOutcome::Stopped
    );
}

/// Development serve and start commands run in separate processes. The server must verify the
/// shim using the launch record beside their shared socket because it has no local child
/// handle.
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

    // The shared record must identify one launched process, not authorise any same-account
    // socket client.
    let (mine, _other) = UnixStream::pair().unwrap();
    assert!(server.verify_peer("m1", Peer::of(&mine).unwrap()).is_err());

    assert_eq!(
        starter.stop("resident-m1.service").unwrap(),
        StopOutcome::Stopped
    );
    // Remove the launch record on stop so later handles cannot accept its former peer.
    assert!(server.verify_peer("m1", shim).is_err());
}

/// A separate development stop process has no child handle. It must signal the recorded
/// process group and confirm termination before removing the record or reporting success.
#[test]
fn a_child_launcher_that_did_not_spawn_the_resident_still_stops_it_by_its_record() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let mut s = spec(dir.path(), &sock);
    s.resident_bin = fixture("resident-with-grandchild.sh");

    // Use separate launchers sharing only the record directory.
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
    // Only the spawner can reap the leader. Check it is dead or a zombie, and that the
    // grandchild is dead, independently of the reported stop outcome.
    assert!(
        !pid_is_alive(pid),
        "the stopper acked a stop it did not confirm"
    );
    assert!(
        !pid_is_alive(grandchild),
        "the signal did not reach the whole process group"
    );
    // Confirm the spawner's retained handle agrees the process is gone.
    assert_eq!(spawner.liveness(&s.unit), Liveness::Gone);
}

/// A pre-spawn refusal reports `Gone`, unless a previous live child still exists. Run the
/// refusal switch in a subprocess because it is configured through process-wide environment
/// state.
///
/// Mutation: omitting the refused-launch result from `ChildLauncher::liveness` made the first
/// liveness assertion return `Unknown`.
#[test]
fn a_refused_launch_reads_as_gone_and_a_live_child_still_reads_as_alive() {
    const CHILD: &str = "LAUNCHER_SANDBOX_SWITCH_CHILD";
    let switch_env = tunel_cp::sandbox_policy::TEST_ONLY_SANDBOX_REFUSAL_ENV;
    if std::env::var_os(CHILD).is_some() {
        let switch = std::path::PathBuf::from(std::env::var_os(switch_env).unwrap());
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("adapter.sock");

        let launcher = ChildLauncher::for_socket(&sock);
        let mut s = spec(dir.path(), &sock);
        std::fs::write(&switch, "").unwrap();
        assert!(launcher.launch(&s).is_err(), "the switch refuses");
        assert_eq!(launcher.liveness(&s.unit), Liveness::Gone);

        std::fs::remove_file(&switch).unwrap();
        s.resident_bin = fixture("resident-with-grandchild.sh");
        launcher.launch(&s).unwrap();
        // Stop even on assertion failure. Otherwise the child can retain the test's output
        // pipe and hang the parent process.
        struct StopOnDrop<'a>(&'a ChildLauncher, String);
        impl Drop for StopOnDrop<'_> {
            fn drop(&mut self) {
                let _ = self.0.stop(&self.1);
            }
        }
        let _stop = StopOnDrop(&launcher, s.unit.clone());
        assert_eq!(launcher.liveness(&s.unit), Liveness::Alive);
        std::fs::write(&switch, "").unwrap();
        assert!(launcher.launch(&s).is_err(), "the switch refuses");
        assert_eq!(
            launcher.liveness(&s.unit),
            Liveness::Alive,
            "a refused relaunch hid a running resident"
        );
        assert_eq!(launcher.stop(&s.unit).unwrap(), StopOutcome::Stopped);
        return;
    }
    let holder = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_refused_launch_reads_as_gone_and_a_live_child_still_reads_as_alive",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env(switch_env, holder.path().join("refuse"))
        .output()
        .unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// An unreaped resident retains `/proc` and its start ticks. Treat its zombie state as gone so
/// observers without the child handle can settle its record.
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

    // Keep the spawner's child handle unreaped while testing the observer.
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
    // Reap through the spawner before the test ends.
    let _ = spawner.stop(&s.unit);
}

/// The launcher rejects a recycled pid by start time before signalling. Otherwise Stop could kill an unrelated
/// process.
#[test]
fn a_record_whose_pid_was_reused_is_not_found_rather_than_killed() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let stopper = ChildLauncher::for_socket(&sock);

    // Create an unrelated process in its own session and group so an incorrect group signal
    // would reach it.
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
    // Write mismatched start ticks to model a reused pid.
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

    // The grandchild ignores SIGTERM and is not the direct child. Confirm a whole-group kill
    // rather than acknowledging while a descendant keeps running.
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

    // Refuse duplicate launches before overwriting the child handle needed to stop the
    // original process.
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
fn a_peer_that_has_already_exited_cannot_be_identified() {
    // Production peer verification reads the cgroup and start time from `/proc/<pid>`. After
    // the process is reaped, those facts cannot verify its buffered connection. Identity is
    // checked when the first message is read, which can follow a short-lived harness's exit.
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

/// A frozen transient unit can be collected while `systemctl kill` runs, causing that command
/// to fail despite termination. On this host five of fifteen stops returned `not-found` for
/// residents observed alive immediately before Stop. Return `Stopped` when absence is
/// confirmed after the initial live probe. Reserve `NotFound` for absence at entry.
/// Confirmation does not establish which process caused termination.
#[test]
fn a_kill_that_reports_failure_because_the_unit_vanished_is_still_a_stop() {
    let (launcher, seen) = scripted(
        vec![
            Ran::exited(0, RUNNING),
            // Model collection after the kill.
            Ran::exited(
                0,
                "LoadState=not-found\nActiveState=inactive\nSubState=dead\n",
            ),
        ],
        // Model `systemctl kill` failing because the unit has already been collected.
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

/// The launcher keeps the opening prompt out of argv, which same-user processes can read through `/proc`.
/// Use a per-unit systemd credential loaded before exec, mode 0400 in the manager's tmpfs.
/// Without systemd, use a mode 0600 staging file the shim unlinks after reading.
///
/// Mutation: restoring `--prompt` in `shim_argv` failed the systemd and child argv checks.
#[test]
fn the_prompt_travels_as_a_credential_and_never_in_argv() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("a.sock"));
    s.prompt = Some("the operator's opening words".into());

    let argv = argv(&s);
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

/// The launcher does not load a credential for promptless launches. Otherwise systemd would refuse resumes
/// because their nonexistent prompt file is still requested.
#[test]
fn a_launch_with_no_prompt_asks_for_no_credential() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &dir.path().join("a.sock"));
    s.prompt = None;

    let argv = argv(&s);
    assert!(
        !argv.iter().any(|a| a.contains("LoadCredential")),
        "a promptless launch loaded a credential: {argv:?}"
    );
    assert!(!has(&argv, "--prompt-credential"));
    assert!(!has(&tunel_cp::launcher::child_argv(&s), "--prompt-file"));
}

/// Stage prompts inside the hidden store so residents cannot read the temporary copy. The shim
/// reads the manager credential. Tests beside `stage_prompt` check staging mode and contents
/// before consumption.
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

// Claude processes launched by residents were absent from the map. Parse `MainPID` and
// `ControlGroup` to locate the unit's nested processes.
#[test]
fn systemd_unit_processes_parses_main_pid_and_control_group() {
    let cg = "/user.slice/user-1000.slice/user@1000.service/app.slice/resident-m1.service";
    assert_eq!(
        parse_unit_processes(&format!("MainPID=4242\nControlGroup={cg}\n")),
        Some((4242, cg.to_string()))
    );
    // Accept either property order because systemctl chooses output order independently of the
    // query.
    assert_eq!(
        parse_unit_processes(&format!("ControlGroup={cg}\nMainPID=4242\n")),
        Some((4242, cg.to_string()))
    );
    // Treat zero MainPID as no main process.
    assert_eq!(
        parse_unit_processes(&format!("MainPID=0\nControlGroup={cg}\n")),
        None
    );
    // Reject units without an assigned cgroup.
    assert_eq!(parse_unit_processes("MainPID=4242\nControlGroup=\n"), None);
    assert_eq!(parse_unit_processes("MainPID=4242\n"), None);
    // Reject nonabsolute or traversing cgroup paths before reading them.
    assert_eq!(
        parse_unit_processes("MainPID=4242\nControlGroup=app.slice/x.service\n"),
        None
    );
    assert_eq!(
        parse_unit_processes("MainPID=4242\nControlGroup=/app.slice/../../etc\n"),
        None
    );
}

// Read process membership from the manager's named cgroup under an injected root.
// Claude processes launched by residents were absent from the map. Read membership from
// the manager's named cgroup to find those processes.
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
    .with_private_tmp_reader(protected_private_tmp)
    .with_private_tmp_base(private_tmp_base())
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

    // An unavailable manager result is `None`, distinct from a successfully read empty list.
    let failing = SystemdLauncher::with_runner(|_, _| Ok(Ran::exited(1, "")))
        .with_private_tmp_reader(protected_private_tmp)
        .with_private_tmp_base(private_tmp_base())
        .with_cgroup_root(root.path());
    assert_eq!(failing.unit_processes("resident-m1.service"), None);
}

// Claude processes launched by residents were absent from the map. The child launcher
// must report its child and descendants for scanning.
#[test]
fn child_launcher_reports_its_child_and_descendants() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("adapter.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    // Model the shim with a leader that writes its child pid and waits. Bound the child with
    // `sleep 300` and stop the whole group.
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
    // Stop on unwinding too so assertion failures cannot leave the leader or its child
    // running.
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
    // Exclude processes outside the launched tree.
    assert!(!pids.contains(&(std::process::id() as i32)), "{pids:?}");
    assert!(!pids.contains(&1), "{pids:?}");
    assert_eq!(launcher.unit_processes("resident-m2.service"), None);

    assert_eq!(
        launcher.stop("resident-m1.service").unwrap(),
        StopOutcome::Stopped
    );
}

const GONE: &str = "LoadState=not-found\nActiveState=inactive\nSubState=dead\n";

/// Execute the sandbox fixture and script manager responses. Successful starts add a running
/// unit until kill removes it. Seed `live` units before the first command and supply fixed
/// journal text.
fn scripted_manager(
    sandbox: std::path::PathBuf,
    started: i32,
    journal: &'static str,
    live: &[&str],
) -> Arc<SystemdLauncher> {
    let running: Arc<Mutex<std::collections::HashSet<String>>> =
        Arc::new(Mutex::new(live.iter().map(|u| u.to_string()).collect()));
    Arc::new(
        SystemdLauncher::with_runner(move |argv: &[String], _| {
            if std::path::Path::new(&argv[0]) == sandbox {
                return run_for_real(argv);
            }
            let unit = argv
                .iter()
                .find(|a| a.starts_with("resident-"))
                .cloned()
                .or_else(|| {
                    argv.iter()
                        .find_map(|a| a.strip_prefix("--unit=").map(str::to_string))
                });
            Ok(match argv[0].as_str() {
                "systemd-run" => {
                    if started == 0 {
                        running.lock().unwrap().insert(unit.unwrap());
                    }
                    Ran::exited(started, "")
                }
                "journalctl" => Ran::exited(0, journal),
                _ => match verb(argv) {
                    "show" => {
                        let up = unit.is_some_and(|u| running.lock().unwrap().contains(&u));
                        Ran::exited(0, if up { RUNNING } else { GONE })
                    }
                    "kill" => {
                        if let Some(u) = unit {
                            running.lock().unwrap().remove(&u);
                        }
                        Ran::exited(0, "")
                    }
                    _ => Ran::exited(0, ""),
                },
            })
        })
        .with_private_tmp_reader(protected_private_tmp)
        .with_private_tmp_base(private_tmp_base()),
    )
}

/// Wait for startup resource admission before exercising launches.
fn ready_daemon(builder: tunel_cp::testing::CpBuilder) -> Arc<tunel_cp::daemon::Cp> {
    let cp = builder.bind();
    wait("resource rollout complete", || {
        Ok(cp.resident_slice_established().then_some(()))
    });
    cp
}

fn launch_ack_reason(
    dir: &std::path::Path,
    launcher: Arc<SystemdLauncher>,
    sandbox: std::path::PathBuf,
) -> serde_json::Value {
    let cp = ready_daemon(
        tunel_cp::testing::CpBuilder::new(dir)
            .browse_root(Some(dir.to_owned()))
            .launcher(launcher)
            .sandbox_bin(sandbox),
    );
    let link =
        tunel_cp::testing::collect(cp.clone(), UnixListener::bind(dir.join("cp.sock")).unwrap());
    let payload = serde_json::json!({ "action": "launch", "path": dir, "create": false, "nonce": "sandboxed", "issued_at": proto::frame::now_ms() });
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
    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    acks[0].clone()
}

const SANDBOX_SENTENCE: &str =
    "The sandbox on the server is missing or out of date. Run the installer again at the desk.";

/// Missing, incompatible and namespace-refused sandboxes must all produce the same phone
/// repair guidance rather than a generic harness failure.
#[test]
fn a_sandbox_that_cannot_be_used_reaches_the_phone_as_the_sentence() {
    for (label, answer, code, started, journal) in [
        ("an older sandbox", "2", 0, 0, ""),
        ("a missing sandbox", "", -1, 0, ""),
        (
            "a sandbox refused its namespace",
            "1",
            0,
            1,
            "tunel-sandbox: setgroups /proc/self/setgroups: EACCES (Permission denied)\n",
        ),
    ] {
        let dir = scratch("sandbox-ack");
        let sandbox = if code < 0 {
            dir.path().join("no-such-sandbox")
        } else {
            fake_sandbox(dir.path(), answer, code)
        };
        let launcher = scripted_manager(sandbox.clone(), started, journal, &[]);
        let ack = launch_ack_reason(dir.path(), launcher, sandbox);
        assert_eq!(ack["result"], "refused", "{label}: {ack}");
        assert_eq!(ack["reason"], SANDBOX_SENTENCE, "{label}: {ack}");
    }
}

/// A mandatory-path bind failure remains a failed start with the existing phone explanation.
#[test]
fn a_path_the_sandbox_refused_reaches_the_phone_as_a_failed_start() {
    let dir = scratch("path-ack");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let launcher = scripted_manager(
        sandbox.clone(),
        1,
        "tunel-sandbox: binds /x: ENOENT (No such file or directory)\n",
        &[],
    );
    let ack = launch_ack_reason(dir.path(), launcher, sandbox);
    assert_eq!(ack["result"], "refused", "{ack}");
    assert_eq!(ack["reason"], "harness failed to start", "{ack}");
}

fn unit_launch_dirs(store: &std::path::Path, unit: &str) -> Vec<String> {
    match std::fs::read_dir(
        tunel_cp::sandbox_policy::unit_dir_in(&private_tmp_base(), store, unit).unwrap(),
    ) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Remove launch backing after confirmed stop so the next launch cannot reuse temporary data.
#[test]
fn a_confirmed_stop_removes_the_launch_directory() {
    let dir = scratch("stop-removes");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let launcher = scripted_manager(sandbox.clone(), 0, "", &[]);
    let cp = ready_daemon(
        tunel_cp::testing::CpBuilder::new(dir.path())
            .browse_root(Some(dir.path().to_owned()))
            .launcher(launcher)
            .sandbox_bin(sandbox),
    );
    let store = dir.path().join("store");
    let id = tunel_cp::testing::launch_from_wire(&cp, dir.path().to_str().unwrap(), false).unwrap();
    let unit = tunel_cp::launcher::unit_for(&id);
    assert_eq!(
        unit_launch_dirs(&store, &unit).len(),
        1,
        "no launch directory"
    );

    cp.stop_resident(&id, tunel_cp::daemon::StopMode::Stop)
        .unwrap();
    assert!(
        unit_launch_dirs(&store, &unit).is_empty(),
        "{:?}",
        unit_launch_dirs(&store, &unit)
    );
}

/// At startup, clear leftover launch directories only for units confirmed gone. Preserve
/// running units' temporary data.
#[test]
fn startup_removes_the_launch_directories_of_units_that_are_gone() {
    let dir = scratch("startup-sweep");
    let store = dir.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    for unit in ["resident-gone.service", "resident-live.service"] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(
                tunel_cp::sandbox_policy::unit_dir_in(&private_tmp_base(), &store, unit)
                    .unwrap()
                    .join("1-a/tmp"),
            )
            .unwrap();
    }
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let launcher = scripted_manager(sandbox.clone(), 0, "", &["resident-live.service"]);
    let _cp = tunel_cp::testing::CpBuilder::new(dir.path())
        .launcher(launcher)
        .bind();
    assert!(unit_launch_dirs(&store, "resident-gone.service").is_empty());
    assert_eq!(unit_launch_dirs(&store, "resident-live.service"), ["1-a"]);
}

/// Forget removes all leftover launch backing, including after a natural exit without an
/// observed stop.
#[test]
fn forget_removes_what_the_residents_launches_left() {
    let dir = scratch("forget-removes");
    let sandbox = fake_sandbox(dir.path(), "1", 0);
    let launcher = scripted_manager(sandbox.clone(), 0, "", &[]);
    let cp = ready_daemon(
        tunel_cp::testing::CpBuilder::new(dir.path())
            .launcher(launcher)
            .sandbox_bin(sandbox),
    );
    let id = cp
        .start_resident(dir.path(), &dir.path().join("mandate.md"), None)
        .unwrap();
    cp.stop_resident(&id, tunel_cp::daemon::StopMode::Stop)
        .unwrap();
    let store = dir.path().join("store");
    let unit = tunel_cp::launcher::unit_for(&id);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(
            tunel_cp::sandbox_policy::unit_dir_in(&private_tmp_base(), &store, &unit)
                .unwrap()
                .join("1-a/tmp"),
        )
        .unwrap();

    assert_eq!(
        tunel_cp::testing::forget_resident(&cp, &id).unwrap(),
        "forgotten"
    );
    assert!(unit_launch_dirs(&store, &unit).is_empty());
}

fn protected_private_tmp() -> anyhow::Result<String> {
    Ok(format!("x /tmp/tunel-sandbox-{}-* - - - -\n", unsafe {
        libc::geteuid()
    }))
}

fn private_tmp_base() -> std::path::PathBuf {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/private-tmp-launcher");
    std::fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

#[test]
fn private_tmp_prerequisite_refuses_before_resident_state_or_start() {
    for text in [
        None,
        Some(String::new()),
        Some(protected_private_tmp().unwrap().replacen('x', "X", 1)),
    ] {
        let dir = scratch("tmp-prerequisite");
        let sandbox = fake_sandbox(dir.path(), "1", 0);
        let (launcher, seen) = scripted_launch(sandbox.clone(), Ran::exited(0, ""), "", RUNNING);
        let launcher = launcher.with_private_tmp_reader(move || {
            text.clone().ok_or_else(|| anyhow::anyhow!("query failed"))
        });
        let s = scratch_spec(dir.path(), sandbox);
        let err = launcher.launch(&s).unwrap_err();
        assert!(is_sandbox_unavailable(&err), "{err:#}");
        assert!(!ran_systemd_run(&seen));
        assert!(!s.home.exists());
        assert!(launch_dirs(&s).is_empty());
    }
}
