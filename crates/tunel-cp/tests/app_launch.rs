use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use proto::testing::{wait_past, PROCESS_START};
use tunel_cp::app::launch::{
    app_run_argv, is_app_unit, resolve_program, unit_for_port, AppLaunch, AppLauncher,
    ChildAppLauncher, ChildRecord, SystemdAppLauncher, APP_STOP_GRACE, START_DEADLINE,
};
use tunel_cp::app::manifest::{AppKind, AppSpec};
use tunel_cp::app::static_server;
use tunel_cp::app::supervisor::app_control_paths;
use tunel_cp::launcher::{Ran, ResidentLimits};
use tunel_cp::sandbox_policy::{app_policy, SandboxLayout, SandboxUnavailable};
use tunel_sandbox::policy::{Directive, Ready, INTERFACE_VERSION};

// ------------------------------------------------------------------ fixtures

fn launch(folder: &Path, kind: AppKind) -> AppLaunch {
    AppLaunch {
        unit: unit_for_port(8612),
        spec: AppSpec {
            name: "yearly".into(),
            folder: folder.to_path_buf(),
            kind,
            from_manifest: true,
        },
        loopback_port: proto::app::loopback_port(8612),
        app_origin: "https://10.7.0.1:8612".into(),
        tunel_cp_bin: PathBuf::from("/usr/local/bin/tunel-cp"),
        control_paths: vec![
            PathBuf::from("/run/tunel/cp.sock"),
            PathBuf::from("/home/op/.local/state/tunel-cp/adapter.sock"),
        ],
        limits: ResidentLimits::default(),
        home: PathBuf::from("/home/op"),
        reassigned: false,
        store_dir: PathBuf::from("/home/op/.local/state/tunel-cp/store"),
        sandbox_bin: PathBuf::from("/usr/local/bin/tunel-sandbox"),
    }
}

fn layout(l: &AppLaunch) -> SandboxLayout {
    SandboxLayout::new(
        Path::new("/tmp/tunel-sandbox-1000-test"),
        &l.unit,
        "L",
        Path::new("/run/user/1000"),
    )
    .unwrap()
}

fn argv_of(l: &AppLaunch) -> anyhow::Result<Vec<String>> {
    app_run_argv(l, &layout(l))
}

fn static_kind() -> AppKind {
    AppKind::Static {
        entry: "index.html".into(),
    }
}

fn serve_kind(writes: Vec<PathBuf>) -> AppKind {
    AppKind::Serve {
        command: vec!["node".into(), "server.js".into()],
        writes,
    }
}

fn has(argv: &[String], element: &str) -> bool {
    argv.iter().any(|a| a == element)
}

fn property<'a>(argv: &'a [String], name: &str) -> Vec<&'a str> {
    let prefix = format!("--property={name}=");
    argv.iter()
        .filter_map(|a| a.strip_prefix(prefix.as_str()))
        .collect()
}

/// The app's own command: the arguments after the sandbox's `--`. The sandbox
/// executes them in place of itself.
fn command_of(argv: &[String]) -> Vec<String> {
    let policy = argv
        .iter()
        .position(|a| a == "--policy")
        .expect("the sandbox's --policy");
    assert_eq!(argv[policy + 2], "--", "{argv:?}");
    argv[policy + 3..].to_vec()
}

// ------------------------------------------------------------------ policy

fn hide(p: &str) -> Directive {
    Directive::Hide {
        path: p.into(),
        optional: true,
    }
}

fn rw_optional(p: &str) -> Directive {
    Directive::Rw {
        path: p.into(),
        optional: true,
    }
}

/// An app's policy, line by line, against the systemd properties apps were
/// started under before `tunel-sandbox` built the boundary:
///
/// | systemd property                                | policy line                  |
/// |-------------------------------------------------|------------------------------|
/// | `ProtectSystem=strict`, `ProtectHome=read-only` | the read-only pass (no line) |
/// | `ReadWritePaths=` (every entry `-`)             | `rw?`                        |
/// | `InaccessiblePaths=` (every entry `-`)          | `hide?`                      |
/// | `PrivateTmp=yes`                                | `private-tmp`                |
/// | `ProtectControlGroups=yes`                      | `ro-cgroup`                  |
/// | `Type=exec`                                     | `ready app`                  |
/// | (none)                                          | `credentials-hide`           |
///
/// The control paths are the production list for a production layout, and
/// the expectation is a literal, so a path that moves line, changes
/// optionality or disappears fails here.
#[test]
fn an_app_gets_exactly_the_boundary_it_had_under_systemd() {
    let mut l = launch(
        Path::new("/home/op/Programs/yearly"),
        serve_kind(vec![
            PathBuf::from("/home/op/Programs/yearly/private"),
            PathBuf::from("/home/op/Programs/yearly/db.sqlite"),
        ]),
    );
    l.store_dir = PathBuf::from("/var/lib/tunel/state-cp/store");
    l.control_paths = app_control_paths(
        Path::new("/var/lib/tunel/state/cp.sock"),
        Path::new("/var/lib/tunel/state-cp/registry.json"),
        Path::new("/var/lib/tunel/state-cp/store"),
        Path::new("/var/lib/tunel/state-cp/adapter.sock"),
    );
    let launch_dir = "/tmp/tunel-sandbox-1000-test/tunel-app-8612.service/L";
    let policy = app_policy(&l, &layout(&l));
    assert_eq!(
        policy,
        vec![
            Directive::Ready(Ready::App),
            Directive::CredentialsHide("/run/user/1000/credentials".into()),
            rw_optional("/home/op/Programs/yearly/private"),
            rw_optional("/home/op/Programs/yearly/db.sqlite"),
            hide("/var/lib/tunel/state/cp.sock"),
            hide("/var/lib/tunel/state-cp/registry.json"),
            hide("/var/lib/tunel/state-cp/registry.json.lock"),
            hide("/var/lib/tunel/state-cp/store"),
            hide("/var/lib/tunel/state-cp/adapter.sock.pid"),
            hide("/var/lib/tunel/state-cp/adapter.sock.resource-admission.lock"),
            hide("/var/lib/tunel/state-cp/adapter.sock.disk-admission.lock"),
            hide("/var/lib/tunel-updated"),
            hide("/run/tunel-updated/card.sock"),
            hide("/run/tunel-updated/admin.sock"),
            hide("/var/lib/tunel/state-cp/adapter.sock"),
            hide("/run/tunel-updated/stage.sock"),
            Directive::PrivateTmp {
                tmp: format!("{launch_dir}/tmp").into(),
                var_tmp: format!("{launch_dir}/var-tmp").into(),
            },
            Directive::RoCgroup,
        ]
    );
    tunel_cp::sandbox_policy::check(&policy).expect("a policy the sandbox accepts");
}

/// A static app writes nothing; a control path under `/tmp` is out of reach
/// behind the private tmp and has no line (the sandbox refuses one there);
/// and no app ever gets a credential back.
#[test]
fn a_static_app_writes_nothing_and_gets_no_credential() {
    let mut l = launch(Path::new("/srv/a"), static_kind());
    l.control_paths = vec![
        PathBuf::from("/tmp/stack/cp.sock"),
        PathBuf::from("/srv/state/registry.json"),
    ];
    let launch_dir = "/tmp/tunel-sandbox-1000-test/tunel-app-8612.service/L";
    let policy = app_policy(&l, &layout(&l));
    assert_eq!(
        policy,
        vec![
            Directive::Ready(Ready::App),
            Directive::CredentialsHide("/run/user/1000/credentials".into()),
            hide("/srv/state/registry.json"),
            Directive::PrivateTmp {
                tmp: format!("{launch_dir}/tmp").into(),
                var_tmp: format!("{launch_dir}/var-tmp").into(),
            },
            Directive::RoCgroup,
        ]
    );
    tunel_cp::sandbox_policy::check(&policy).expect("a policy the sandbox accepts");
}

/// A folder whose name holds a space or a `$` reaches the sandbox as one
/// path, written as it is: the policy file carries it encoded and the
/// sandbox parses it back.
#[test]
fn a_write_path_with_a_space_or_a_dollar_survives_the_policy_file() {
    let folder = Path::new("/home/op/My $Apps/yearly");
    let l = launch(folder, serve_kind(vec![folder.join("da ta")]));
    let policy = app_policy(&l, &layout(&l));
    let parsed = tunel_sandbox::policy::parse(&tunel_sandbox::policy::render(&policy))
        .expect("the rendered policy parses");
    assert_eq!(parsed, policy);
    assert!(parsed.contains(&rw_optional("/home/op/My $Apps/yearly/da ta")));
    let argv = argv_of(&l).unwrap();
    assert!(has(&argv, "--working-directory=/home/op/My $Apps/yearly"));
}

// ------------------------------------------------------------------ argv

#[test]
fn app_argv_confines_the_unit() {
    let folder = Path::new("/home/op/Programs/yearly");
    for (label, kind) in [("static", static_kind()), ("serve", serve_kind(Vec::new()))] {
        let l = launch(folder, kind);
        let argv = argv_of(&l).unwrap();
        assert_eq!(argv[0], "systemd-run", "{label}");
        for element in [
            "--user",
            "--unit=tunel-app-8612.service",
            "--collect",
            "--no-ask-password",
            "--expand-environment=no",
            "--working-directory=/home/op/Programs/yearly",
            "--setenv=HOME=/home/op",
            "--property=Type=notify",
            "--property=NotifyAccess=all",
            "--property=OOMScoreAdjust=1000",
            "--property=MemoryMax=8G",
            "--property=MemorySwapMax=0",
            "--property=TasksMax=4096",
            "--property=CPUWeight=50",
            "--property=KillSignal=SIGTERM",
        ] {
            assert!(
                has(&argv, element),
                "{label}: {element} missing from {argv:?}"
            );
        }
        assert_eq!(
            property(&argv, "TimeoutStopSec"),
            vec![APP_STOP_GRACE.as_secs().to_string().as_str()],
            "{label}"
        );
        assert_eq!(
            property(&argv, "TimeoutStartSec"),
            vec![format!("{}ms", START_DEADLINE.as_millis()).as_str()],
            "{label}: the manager gives up on the start when the launcher does"
        );
        // Confinement is the sandbox's job: the unit sets no systemd namespace
        // property, which a user manager unable to build a namespace would
        // skip without failing.
        for gone in [
            "ProtectSystem",
            "ProtectHome",
            "ReadWritePaths",
            "ReadOnlyPaths",
            "InaccessiblePaths",
            "PrivateTmp",
            "ProtectControlGroups",
            "BindReadOnlyPaths",
            "BindPaths",
        ] {
            assert!(
                property(&argv, gone).is_empty(),
                "{label}: {gone} in {argv:?}"
            );
        }
        assert!(!has(&argv, "--property=Type=exec"), "{label}");
        // Never the resident's stop path.
        assert!(!argv.iter().any(|a| a.contains("SIGKILL")), "{label}");
        // The unit runs the sandbox, which then executes the app.
        let sandbox = argv
            .iter()
            .position(|a| a == "/usr/local/bin/tunel-sandbox")
            .expect("the sandbox is the unit's command");
        assert_eq!(
            argv[sandbox..sandbox + 4],
            [
                "/usr/local/bin/tunel-sandbox",
                "--policy",
                "/tmp/tunel-sandbox-1000-test/tunel-app-8612.service/L/policy",
                "--"
            ],
            "{label}"
        );
        assert!(
            argv[1..sandbox].iter().all(|a| a.starts_with("--")),
            "{label}: only options before the sandbox: {argv:?}"
        );
    }

    let static_argv = argv_of(&launch(folder, static_kind())).unwrap();
    assert_eq!(
        command_of(&static_argv),
        vec![
            "/usr/local/bin/tunel-cp",
            "serve-static",
            "--root",
            "/home/op/Programs/yearly",
            "--entry",
            "index.html",
            "--port",
            "18612",
        ]
    );
    let serve_argv = argv_of(&launch(
        folder,
        serve_kind(vec![folder.join("private"), folder.join("db.sqlite")]),
    ))
    .unwrap();
    assert_eq!(command_of(&serve_argv), vec!["node", "server.js"]);
}

#[test]
fn app_argv_carries_port_and_origin() {
    let argv = argv_of(&launch(Path::new("/srv/a"), serve_kind(Vec::new()))).unwrap();
    assert!(has(&argv, "--setenv=PORT=18612"), "{argv:?}");
    // Neither launcher expands variables in the command, so systemd must not.
    assert!(has(&argv, "--expand-environment=no"), "{argv:?}");
    let first_property = argv
        .iter()
        .position(|a| a.starts_with("--property="))
        .unwrap();
    let flag = argv
        .iter()
        .position(|a| a == "--expand-environment=no")
        .unwrap();
    assert!(
        flag < first_property,
        "a systemd-run flag, before the properties"
    );
    assert!(
        has(&argv, "--setenv=TUNEL_APP_ORIGIN=https://10.7.0.1:8612"),
        "{argv:?}"
    );
}

#[test]
fn unit_for_port_names_the_app() {
    assert_eq!(unit_for_port(8600), "tunel-app-8600.service");
    assert!(is_app_unit("tunel-app-8600.service"));
    assert!(is_app_unit(&unit_for_port(8799)));
    for not_an_app in [
        "resident-m1.service",
        "tunel-app-.service",
        "tunel-app-86x0.service",
        "tunel-app-*.service",
        "tunel-app-8600.scope",
        "tunel-app-99999.service",
        "tunel-app-08600.service",
        "tunel-app-+8600.service",
    ] {
        assert!(!is_app_unit(not_an_app), "{not_an_app}");
    }
}

// ------------------------------------------------------------------ systemd launcher

type Answer = Box<dyn Fn(&[String]) -> Ran + Send + Sync>;

fn recording_launcher(
    answer: impl Fn(&[String]) -> Ran + Send + Sync + 'static,
) -> (SystemdAppLauncher, Arc<Mutex<Vec<Vec<String>>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let launcher = SystemdAppLauncher::with_runner(move |argv: &[String], _| {
        log.lock().unwrap().push(argv.to_vec());
        Ok(answer(argv))
    })
    .with_private_tmp_reader(protected_private_tmp)
    .with_private_tmp_base(private_tmp_base());
    (launcher, seen)
}

/// A sandbox that reports this control plane's interface version. Every other
/// command is answered by `rest`.
fn current_sandbox(rest: impl Fn(&[String]) -> Ran + Send + Sync + 'static) -> Answer {
    Box::new(move |argv: &[String]| {
        if has(argv, "--interface-version") {
            Ran::exited(0, &format!("{INTERFACE_VERSION}\n"))
        } else {
            rest(argv)
        }
    })
}

/// A short scratch directory under the checkout's `tmp/`, never `/tmp`.
fn scratch() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/al");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::Builder::new()
        .prefix("")
        .rand_bytes(6)
        .tempdir_in(root.canonicalize().unwrap())
        .unwrap()
}

fn launch_dirs(store: &Path, unit: &str) -> Vec<String> {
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

#[test]
fn systemd_stop_uses_systemctl_stop_not_kill() {
    let (launcher, seen) = recording_launcher(|_| Ran::exited(0, ""));
    launcher.stop("tunel-app-8612.service").unwrap();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen[0][..4],
        ["systemctl", "--user", "stop", "tunel-app-8612.service"]
    );
    for argv in &seen {
        for forbidden in ["kill", "freeze", "--signal=SIGKILL"] {
            assert!(!has(argv, forbidden), "{forbidden} in {argv:?}");
        }
    }

    // A unit that is not loaded is already stopped.
    let (launcher, _) = recording_launcher(|argv| {
        if has(argv, "stop") {
            Ran::exited(5, "")
        } else {
            Ran::exited(
                0,
                "LoadState=not-found\nActiveState=inactive\nSubState=dead\n",
            )
        }
    });
    launcher.stop("tunel-app-8612.service").unwrap();

    // A stop that fails on a unit still running is an error.
    let (launcher, _) = recording_launcher(|argv| {
        if has(argv, "stop") {
            Ran::exited(1, "")
        } else {
            Ran::exited(
                0,
                "LoadState=loaded\nActiveState=deactivating\nSubState=stop-sigterm\n",
            )
        }
    });
    assert!(launcher.stop("tunel-app-8612.service").is_err());

    // A name that is not an app's never reaches systemctl.
    let (launcher, seen) = recording_launcher(|_| Ran::exited(0, ""));
    assert!(launcher.stop("resident-m1.service").is_err());
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn running_units_lists_app_units() {
    let (launcher, seen) = recording_launcher(|_| {
        Ran::exited(
            0,
            "tunel-app-8600.service loaded active running yearly\n\
             tunel-app-8601.service loaded activating start notes\n\
             tunel-app-8602.service loaded failed failed old\n\
             resident-m1.service loaded active running stray\n",
        )
    });
    assert_eq!(
        launcher.running_units(),
        vec!["tunel-app-8600.service", "tunel-app-8601.service"]
    );
    assert_eq!(
        seen.lock().unwrap()[0],
        [
            "systemctl",
            "--user",
            "list-units",
            "--plain",
            "--no-legend",
            "tunel-app-*.service"
        ]
    );
}

/// The sandbox is asked its interface first, then the unit is started with
/// the policy written into a fresh launch directory of its own. A confirmed
/// start keeps only that directory; a refused one leaves nothing of its own.
#[test]
fn systemd_start_asks_the_sandbox_then_runs_the_app_argv() {
    let store = scratch();
    let mut l = launch(Path::new("/srv/a"), serve_kind(Vec::new()));
    l.store_dir = store.path().to_path_buf();
    // Left by an earlier launch of the same unit, on the same port.
    let stale = tunel_cp::sandbox_policy::unit_dir_in(&private_tmp_base(), &l.store_dir, &l.unit)
        .unwrap()
        .join("0-stale");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(stale.join("tmp"))
        .unwrap();

    let (launcher, seen) = recording_launcher(current_sandbox(|_| Ran::exited(0, "")));
    launcher.start(&l).unwrap();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen[0],
        ["/usr/local/bin/tunel-sandbox", "--interface-version"]
    );
    let dirs = launch_dirs(&l.store_dir, &l.unit);
    assert_eq!(
        dirs.len(),
        1,
        "only this start's directory is kept: {dirs:?}"
    );
    assert_ne!(dirs[0], "0-stale");
    let this = SandboxLayout::new(
        &tunel_cp::sandbox_policy::private_root_in(
            &private_tmp_base(),
            unsafe { libc::geteuid() },
            &l.store_dir,
        )
        .unwrap(),
        &l.unit,
        &dirs[0],
        &tunel_cp::launcher::runtime_dir(),
    )
    .unwrap();
    assert_eq!(seen[1], app_run_argv(&l, &this).unwrap());
    assert_eq!(
        tunel_sandbox::policy::parse(&std::fs::read_to_string(this.policy()).unwrap()).unwrap(),
        app_policy(&l, &this),
        "the policy the unit names is the app's"
    );

    let (launcher, _) = recording_launcher(current_sandbox(|_| Ran::exited(1, "")));
    let err = launcher.start(&l).unwrap_err();
    assert!(
        !err.chain().any(|c| c.is::<SandboxUnavailable>()),
        "a plain failed start is not the sandbox: {err:#}"
    );
    assert_eq!(
        launch_dirs(&l.store_dir, &l.unit),
        dirs,
        "a refused start leaves nothing of its own behind"
    );
}

/// The sandbox on this server cannot be used: missing, answering another
/// interface version, or refused its namespace (an unloaded AppArmor profile
/// on a host that restricts unprivileged user namespaces). Each is the
/// sandbox being unavailable, never a plain failed start, and the first two
/// never reach the manager at all.
#[test]
fn a_sandbox_that_cannot_be_used_is_told_apart_from_a_failed_start() {
    let store = scratch();
    let mut l = launch(Path::new("/srv/a"), serve_kind(Vec::new()));
    l.store_dir = store.path().to_path_buf();
    let cases: Vec<(&str, Answer, bool)> = vec![
        (
            "missing",
            Box::new(|argv: &[String]| {
                if has(argv, "--interface-version") {
                    Ran::exited(127, "")
                } else {
                    Ran::exited(0, "")
                }
            }),
            false,
        ),
        (
            "older",
            Box::new(|argv: &[String]| {
                if has(argv, "--interface-version") {
                    Ran::exited(0, "0\n")
                } else {
                    Ran::exited(0, "")
                }
            }),
            false,
        ),
        (
            "namespace refused",
            current_sandbox(|argv| {
                if argv[0] == "journalctl" {
                    Ran::exited(
                        0,
                        "tunel-sandbox: setgroups /proc/self/setgroups: EACCES (Permission denied)\n",
                    )
                } else {
                    Ran::exited(1, "")
                }
            }),
            true,
        ),
    ];
    for (label, answer, reaches_manager) in cases {
        let (launcher, seen) = recording_launcher(answer);
        let err = launcher.start(&l).unwrap_err();
        assert!(
            err.chain().any(|c| c.is::<SandboxUnavailable>()),
            "{label}: {err:#}"
        );
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|argv| argv[0] == "systemd-run"),
            reaches_manager,
            "{label}"
        );
        assert!(
            launch_dirs(&l.store_dir, &l.unit).is_empty(),
            "{label}: nothing is left of a refused launch"
        );
    }

    // A path the sandbox refused is the app's own problem, not the sandbox's.
    let (launcher, _) = recording_launcher(current_sandbox(|argv| {
        if argv[0] == "journalctl" {
            Ran::exited(
                0,
                "tunel-sandbox: ignored /proc/sys/fs/binfmt_misc: not remountable\n\
                 tunel-sandbox: rw /srv/a/data: ENOENT (No such file or directory)\n",
            )
        } else {
            Ran::exited(1, "")
        }
    }));
    let err = launcher.start(&l).unwrap_err();
    assert!(
        !err.chain().any(|c| c.is::<SandboxUnavailable>()),
        "{err:#}"
    );
    assert!(
        format!("{err:#}").contains("tunel-sandbox: rw /srv/a/data"),
        "the refusal names the line: {err:#}"
    );
}

/// journald takes in a unit's output on its own schedule, so the read right
/// after a refused start can come back without the sandbox's line. A read
/// that finds nothing is made once more, and the line it brings is the
/// sandbox being unavailable rather than a plain failed start.
#[test]
fn a_namespace_line_the_journal_had_not_taken_in_yet_is_read_on_the_second_try() {
    let store = scratch();
    let mut l = launch(Path::new("/srv/a"), serve_kind(Vec::new()));
    l.store_dir = store.path().to_path_buf();
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = reads.clone();
    let (launcher, _) = recording_launcher(current_sandbox(move |argv| {
        if argv[0] == "journalctl" {
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                Ran::exited(0, "")
            } else {
                Ran::exited(
                    0,
                    "tunel-sandbox: setgroups /proc/self/setgroups: EACCES (Permission denied)\n",
                )
            }
        } else {
            Ran::exited(1, "")
        }
    }));
    let err = launcher.start(&l).unwrap_err();
    assert!(err.chain().any(|c| c.is::<SandboxUnavailable>()), "{err:#}");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

/// A `writes` entry at or under `/tmp` or `/var/tmp` is a path the app's own
/// private tmp already makes writable, so it is left out of the policy, as a
/// hidden path there is. Kept, it would be a restriction inside a private
/// tmp source, which the sandbox refuses, and the whole start with it.
#[test]
fn an_app_that_writes_under_tmp_still_starts() {
    let store = scratch();
    let mut l = launch(
        Path::new("/srv/a"),
        serve_kind(vec![
            PathBuf::from("/tmp/cache"),
            PathBuf::from("/var/tmp"),
            PathBuf::from("/srv/a/data"),
        ]),
    );
    l.store_dir = store.path().to_path_buf();
    let (launcher, seen) = recording_launcher(current_sandbox(|_| Ran::exited(0, "")));
    launcher.start(&l).unwrap();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|argv| argv[0] == "systemd-run"),
        "the start reached the manager"
    );
    let writes: Vec<Directive> = app_policy(&l, &layout(&l))
        .into_iter()
        .filter(|d| matches!(d, Directive::Rw { .. }))
        .collect();
    assert_eq!(writes, vec![rw_optional("/srv/a/data")]);
}

/// A start the manager has not answered by the deadline is stopped before the
/// open answers, so a refused open never leaves an app coming up behind it.
#[test]
fn a_start_that_never_reports_ready_is_stopped() {
    let store = scratch();
    let mut l = launch(Path::new("/srv/a"), serve_kind(Vec::new()));
    l.store_dir = store.path().to_path_buf();
    let (launcher, seen) = recording_launcher(current_sandbox(|argv| {
        if argv[0] == "systemd-run" {
            Ran::timed_out()
        } else {
            Ran::exited(0, "")
        }
    }));
    assert!(launcher.start(&l).is_err());
    let seen = seen.lock().unwrap().clone();
    let run = seen.iter().position(|a| a[0] == "systemd-run").unwrap();
    assert!(
        seen[run + 1..]
            .iter()
            .any(|a| a[..3] == ["systemctl", "--user", "stop"]),
        "{seen:?}"
    );
    assert!(launch_dirs(&l.store_dir, &l.unit).is_empty());
}

// ------------------------------------------------------------------ child launcher

fn tempdir() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().canonicalize().unwrap();
    (tmp, path)
}

/// An app that traps TERM, saves, and exits; `ready` says the trap is set.
fn saving_app(folder: &Path) -> AppLaunch {
    let script = "trap 'echo saved > saved; exit 0' TERM; echo $PORT $TUNEL_APP_ORIGIN > ready; \
                  tail -f /dev/null & wait";
    launch(
        folder,
        AppKind::Serve {
            command: vec!["sh".into(), "-c".into(), script.into()],
            writes: Vec::new(),
        },
    )
}

fn wait_for_file(path: &Path) -> String {
    wait_past(
        PROCESS_START,
        &format!("{} to appear", path.display()),
        || match std::fs::read_to_string(path) {
            Ok(text) if text.ends_with('\n') => Ok(Some(text)),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        },
    )
}

#[test]
fn child_launcher_sends_sigterm_and_the_app_can_save() {
    let (_t, dir) = tempdir();
    let folder = dir.join("app");
    std::fs::create_dir(&folder).unwrap();
    let launcher = ChildAppLauncher::new(dir.join("app-children.json"));
    let l = saving_app(&folder);
    launcher.start(&l).unwrap();
    assert_eq!(
        wait_for_file(&folder.join("ready")),
        "18612 https://10.7.0.1:8612\n",
        "the child runs in its folder with the app's env"
    );
    assert!(launcher.is_running(&l.unit));
    assert_eq!(launcher.running_units(), vec![l.unit.clone()]);

    launcher.stop(&l.unit).unwrap();
    assert_eq!(
        std::fs::read_to_string(folder.join("saved")).unwrap(),
        "saved\n"
    );
    assert!(!launcher.is_running(&l.unit));
    assert!(launcher.running_units().is_empty());
    // Stopping again is not an error.
    launcher.stop(&l.unit).unwrap();
}

#[test]
fn a_second_child_launcher_finds_and_stops_the_first_s_child() {
    let (_t, dir) = tempdir();
    let folder = dir.join("app");
    std::fs::create_dir(&folder).unwrap();
    let state = dir.join("app-children.json");
    let first = ChildAppLauncher::new(state.clone());
    let l = saving_app(&folder);
    first.start(&l).unwrap();
    wait_for_file(&folder.join("ready"));

    let second = ChildAppLauncher::new(state);
    assert_eq!(second.running_units(), vec![l.unit.clone()]);
    assert!(second.is_running(&l.unit));
    second.stop(&l.unit).unwrap();
    assert_eq!(
        std::fs::read_to_string(folder.join("saved")).unwrap(),
        "saved\n"
    );
    assert!(!first.is_running(&l.unit));
    assert!(second.running_units().is_empty());
}

#[test]
fn a_recorded_pid_with_another_start_time_is_not_signalled() {
    use std::os::unix::process::CommandExt;
    let (_t, dir) = tempdir();
    // A process in a group of its own, standing in for whatever reused the pid.
    let mut bystander = std::process::Command::new("tail")
        .args(["-f", "/dev/null"])
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = bystander.id() as i32;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let start_time = tunel_cp::launcher::parse_start_ticks(&stat).unwrap();
    let state = dir.join("app-children.json");
    std::fs::write(
        &state,
        serde_json::to_string(&vec![ChildRecord {
            unit: unit_for_port(8612),
            pgid: pid,
            start_time: start_time + 1,
        }])
        .unwrap(),
    )
    .unwrap();

    let launcher = ChildAppLauncher::new(state);
    assert!(launcher.running_units().is_empty());
    assert!(!launcher.is_running(&unit_for_port(8612)));
    launcher.stop(&unit_for_port(8612)).unwrap();
    assert!(
        bystander.try_wait().unwrap().is_none(),
        "a process whose start time differs from the record was signalled"
    );
    bystander.kill().unwrap();
    bystander.wait().unwrap();
}

// ------------------------------------------------------------------ static server

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn request(port: u16, method: &str, target: &str) -> Reply {
    request_with(port, method, target, "")
}

/// [`request`] with `extra` header lines, each ending in `\r\n`.
fn request_with(port: u16, method: &str, target: &str, extra: &str) -> Reply {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a header block");
    let head = String::from_utf8(raw[..split].to_vec()).unwrap();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .map(|l| {
            let (k, v) = l.split_once(':').unwrap();
            (k.trim().to_string(), v.trim().to_string())
        })
        .collect();
    Reply {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    }
}

/// A site under `<tmp>/site`, with a secret beside it, outside.
fn site() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let (t, dir) = tempdir();
    let root = dir.join("site");
    std::fs::create_dir_all(root.join("css")).unwrap();
    std::fs::write(root.join("index.html"), "<h1>yearly</h1>").unwrap();
    std::fs::write(root.join("css/a.css"), "h1{color:red}").unwrap();
    let secret = dir.join("secret.txt");
    std::fs::write(&secret, "the operator's secret").unwrap();
    (t, root, secret)
}

fn start_server(root: &Path) -> u16 {
    start_server_clearing(root, false)
}

fn start_server_clearing(root: &Path, clear_once: bool) -> u16 {
    let listener = static_server::bind(0).unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = root.to_path_buf();
    std::thread::spawn(move || {
        static_server::serve_listener(listener, &root, "index.html", clear_once)
    });
    port
}

#[test]
fn static_server_serves_the_entry_at_root() {
    let (_t, root, _) = site();
    let port = start_server(&root);
    let r = request(port, "GET", "/");
    assert_eq!(r.status, 200);
    assert_eq!(r.body, b"<h1>yearly</h1>");
    assert!(r.header("content-type").unwrap().starts_with("text/html"));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(r.header("x-frame-options"), None);
    assert_eq!(r.header("content-security-policy"), None);

    let head = request(port, "HEAD", "/");
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-length"), Some("15"));
    assert!(head.body.is_empty());
}

#[test]
fn static_server_serves_a_nested_asset_with_its_type() {
    let (_t, root, _) = site();
    let port = start_server(&root);
    let r = request(port, "GET", "/css/a.css?v=1");
    assert_eq!(r.status, 200);
    assert_eq!(r.body, b"h1{color:red}");
    assert!(
        r.header("content-type").unwrap().starts_with("text/css"),
        "{:?}",
        r.header("content-type")
    );
    let encoded = request(port, "GET", "/css/%61.css");
    assert_eq!(encoded.status, 200);
    assert_eq!(encoded.body, b"h1{color:red}");
    assert_eq!(request(port, "GET", "/missing.js").status, 404);
    assert_eq!(request(port, "GET", "/css").status, 404, "a directory");
}

#[test]
fn static_server_answers_404_outside_the_folder() {
    let (_t, root, secret) = site();
    std::os::unix::fs::symlink(&secret, root.join("leak.txt")).unwrap();
    let port = start_server(&root);
    for target in [
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/css/%2E%2E/%2e%2e/secret.txt",
        "/leak.txt",
    ] {
        let r = request(port, "GET", target);
        assert_eq!(r.status, 404, "{target}");
        assert!(
            !String::from_utf8_lossy(&r.body).contains("secret"),
            "{target}"
        );
    }
}

#[test]
fn static_server_refuses_a_symlink_swapped_after_resolution() {
    let (_t, root, secret) = site();
    let listener = static_server::bind(0).unwrap();
    let port = listener.local_addr().unwrap().port();
    let swapped = Arc::new(AtomicBool::new(false));
    let flag = swapped.clone();
    let server_root = root.clone();
    std::thread::spawn(move || {
        static_server::serve_listener_with_hook(
            listener,
            &server_root,
            "index.html",
            false,
            Arc::new(move |resolved: &Path| {
                // Between the resolve and the open: the name that resolved
                // inside the root now leads outside.
                std::fs::remove_file(resolved).unwrap();
                std::os::unix::fs::symlink(&secret, resolved).unwrap();
                flag.store(true, Ordering::SeqCst);
            }),
        )
    });
    let r = request(port, "GET", "/css/a.css");
    assert!(swapped.load(Ordering::SeqCst), "the hook ran");
    assert_eq!(r.status, 404);
    assert!(!String::from_utf8_lossy(&r.body).contains("secret"));
}

#[test]
fn static_server_refuses_post_with_405() {
    let (_t, root, _) = site();
    let port = start_server(&root);
    for method in ["POST", "PUT", "DELETE", "OPTIONS"] {
        let r = request(port, method, "/");
        assert_eq!(r.status, 405, "{method}");
        assert_eq!(r.header("allow"), Some("GET, HEAD"), "{method}");
    }
}

#[test]
fn static_server_binds_loopback_only() {
    let listener: TcpListener = static_server::bind(0).unwrap();
    let addr = listener.local_addr().unwrap();
    assert!(addr.ip().is_loopback(), "{addr}");
    // The address this host would use to reach the outside: no packet is sent.
    let host_ip = UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").map(|_| s))
        .and_then(|s| s.local_addr())
        .map(|a| a.ip())
        .ok()
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified());
    let Some(host_ip) = host_ip else {
        println!("skipped: this host has no non-loopback IPv4 address to connect from");
        return;
    };
    let reached = TcpStream::connect((host_ip, addr.port()));
    assert!(
        reached.is_err(),
        "the static server answered on {host_ip}:{}",
        addr.port()
    );
}

#[test]
fn the_child_launcher_passes_a_literal_dollar_port_unchanged() {
    let (_t, dir) = tempdir();
    let folder = dir.join("app");
    std::fs::create_dir(&folder).unwrap();
    let launcher = ChildAppLauncher::new(dir.join("app-children.json"));
    let l = launch(
        &folder,
        AppKind::Serve {
            command: vec![
                "sh".into(),
                "-c".into(),
                "printf '%s\\n' \"$1\" > argument; exec tail -f /dev/null".into(),
                "sh".into(),
                "$PORT".into(),
            ],
            writes: Vec::new(),
        },
    );
    launcher.start(&l).unwrap();
    assert_eq!(wait_for_file(&folder.join("argument")), "$PORT\n");
    launcher.stop(&l.unit).unwrap();
}

fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn serve_command(folder: &Path, program: &str) -> AppLaunch {
    launch(
        folder,
        AppKind::Serve {
            command: vec![program.into()],
            writes: Vec::new(),
        },
    )
}

#[test]
fn a_relative_program_runs_from_the_folder() {
    let (_t, dir) = tempdir();
    let folder = dir.join("app");
    std::fs::create_dir(&folder).unwrap();
    script(
        &folder.join("run.sh"),
        "echo ran > marker; exec tail -f /dev/null",
    );
    let l = serve_command(&folder, "./run.sh");

    // The unit is handed the absolute path inside the folder.
    assert_eq!(
        command_of(&argv_of(&l).unwrap()),
        vec![folder.join("run.sh").display().to_string()]
    );

    // The child launcher runs the relative program from the folder even though
    // the launcher's own working directory is elsewhere.
    let launcher = ChildAppLauncher::new(dir.join("app-children.json"));
    launcher.start(&l).unwrap();
    assert_eq!(wait_for_file(&folder.join("marker")), "ran\n");
    launcher.stop(&l.unit).unwrap();
}

#[test]
fn a_program_escaping_the_folder_is_refused() {
    let (_t, dir) = tempdir();
    let folder = dir.join("app");
    std::fs::create_dir(&folder).unwrap();
    script(&dir.join("outside.sh"), "echo escaped > escaped");
    // A link inside the folder whose target is outside it.
    std::os::unix::fs::symlink("../outside.sh", folder.join("link.sh")).unwrap();
    let state = dir.join("app-children.json");
    for program in ["../outside.sh", "./link.sh", "./missing.sh"] {
        assert!(resolve_program(&folder, program).is_err(), "{program}");
        let l = serve_command(&folder, program);
        assert!(argv_of(&l).is_err(), "{program}");
        let (systemd, seen) = recording_launcher(current_sandbox(|_| Ran::exited(0, "")));
        assert!(systemd.start(&l).is_err(), "{program}");
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|argv| argv[0] != "systemd-run"),
            "{program}: no unit was started"
        );
        let child = ChildAppLauncher::new(state.clone());
        assert!(child.start(&l).is_err(), "{program}");
        assert!(child.running_units().is_empty(), "{program}");
    }
    assert!(!folder.join("escaped").exists() && !dir.join("escaped").exists());
    // A bare name is left to PATH.
    assert_eq!(resolve_program(&folder, "sh").unwrap(), PathBuf::from("sh"));
}

#[test]
fn an_absolute_program_is_used_as_written() {
    let (_t, dir) = tempdir();
    let folder = dir.join("app");
    std::fs::create_dir(&folder).unwrap();
    // Outside the folder, as a system program is.
    script(
        &dir.join("outside.sh"),
        "echo absolute > marker; exec tail -f /dev/null",
    );
    let outside = dir.join("outside.sh").display().to_string();
    assert_eq!(
        resolve_program(&folder, &outside).unwrap(),
        PathBuf::from(&outside)
    );
    assert_eq!(
        resolve_program(&folder, "/usr/bin/python3").unwrap(),
        PathBuf::from("/usr/bin/python3")
    );
    let l = serve_command(&folder, &outside);
    assert_eq!(command_of(&argv_of(&l).unwrap()), vec![outside.clone()]);
    let launcher = ChildAppLauncher::new(dir.join("app-children.json"));
    launcher.start(&l).unwrap();
    assert_eq!(wait_for_file(&folder.join("marker")), "absolute\n");
    launcher.stop(&l.unit).unwrap();
}

// ------------------------------------------------------------------ clearing a reassigned origin

const CLEAR: &str = "\"storage\", \"cache\"";

/// The entry `site()` serves.
const ENTRY_BODY: &[u8] = b"<h1>yearly</h1>";

/// Whether `reply` is the page that empties a reclaimed origin from script
/// before loading the entry: WebKit ignores `Clear-Site-Data` on a framed
/// document, and an app is always framed.
fn is_clearing_page(reply: &Reply) -> bool {
    let body = String::from_utf8_lossy(&reply.body);
    reply.status == 200
        && reply.header("content-type") == Some("text/html; charset=utf-8")
        && reply.header("cache-control") == Some("no-store")
        && reply.header("clear-site-data") == Some(CLEAR)
        && [
            "localStorage.clear()",
            "sessionStorage.clear()",
            "indexedDB.databases",
            "indexedDB.deleteDatabase",
            "caches.keys",
            "caches.delete",
            "location.replace(location.href)",
        ]
        .iter()
        .all(|needle| body.contains(needle))
        && reply.body != ENTRY_BODY
}

/// Whether `reply` is the real entry, with nothing of the clear on it.
fn is_plain_entry(reply: &Reply) -> bool {
    reply.status == 200
        && reply.body == ENTRY_BODY
        && reply.header("clear-site-data").is_none()
        && reply.header("cache-control").is_none()
}

#[test]
fn a_reassigned_static_app_serves_the_clearing_page_once() {
    let (_t, root, _) = site();
    let port = start_server_clearing(&root, true);
    let first = request(port, "GET", "/");
    assert!(
        is_clearing_page(&first),
        "{:?} {}",
        first.headers,
        String::from_utf8_lossy(&first.body)
    );
    let second = request(port, "GET", "/");
    assert!(is_plain_entry(&second), "{:?}", second.headers);
}

#[test]
fn the_entry_by_name_also_gets_the_clearing_page() {
    let (_t, root, _) = site();
    let port = start_server_clearing(&root, true);
    assert!(is_clearing_page(&request(port, "GET", "/index.html?x=1")));
    assert!(is_plain_entry(&request(port, "GET", "/index.html")));
}

#[test]
fn the_probe_does_not_consume_the_clear() {
    let (_t, root, _) = site();
    let port = start_server_clearing(&root, true);
    let probe = request_with(port, "GET", "/", "X-Tunel-Probe: 1\r\n");
    assert!(is_plain_entry(&probe), "{:?}", probe.headers);
    assert!(is_clearing_page(&request(port, "GET", "/")));
}

#[test]
fn head_assets_and_404s_do_not_consume_the_clear() {
    let (_t, root, _) = site();
    let port = start_server_clearing(&root, true);
    let head = request(port, "HEAD", "/");
    assert_eq!(head.status, 200);
    assert_eq!(head.header("clear-site-data"), None);
    assert_eq!(head.header("cache-control"), None);
    assert!(head.body.is_empty());
    let asset = request(port, "GET", "/css/a.css");
    assert_eq!(asset.status, 200);
    assert_eq!(asset.header("clear-site-data"), None);
    let missing = request(port, "GET", "/nothing.html");
    assert_eq!(missing.status, 404);
    assert_eq!(missing.header("clear-site-data"), None);
    assert!(is_clearing_page(&request(port, "GET", "/")));
}

/// A reassigned folder whose entry is missing answers 404, and the clear
/// waits for an entry that is there.
#[test]
fn a_missing_entry_does_not_consume_the_clear() {
    let (_t, root, _) = site();
    std::fs::remove_file(root.join("index.html")).unwrap();
    let port = start_server_clearing(&root, true);
    let missing = request(port, "GET", "/");
    assert_eq!(missing.status, 404);
    assert_eq!(missing.header("clear-site-data"), None);
    std::fs::write(root.join("index.html"), ENTRY_BODY).unwrap();
    assert!(is_clearing_page(&request(port, "GET", "/")));
}

#[test]
fn an_ordinary_static_app_never_clears() {
    let (_t, root, _) = site();
    let port = start_server(&root);
    for _ in 0..2 {
        assert_eq!(request(port, "GET", "/").header("clear-site-data"), None);
    }
}

#[test]
fn app_argv_passes_clear_site_data_only_when_reassigned() {
    let mut l = launch(Path::new("/srv/a"), static_kind());
    let plain = command_of(&argv_of(&l).unwrap());
    assert!(!has(&plain, "--clear-site-data"), "{plain:?}");
    l.reassigned = true;
    let cleared = command_of(&argv_of(&l).unwrap());
    assert!(has(&cleared, "--clear-site-data"), "{cleared:?}");
    // A `[serve]` app does not run tunel's static server, so it never gets
    // the flag.
    let mut serve = launch(Path::new("/srv/a"), serve_kind(Vec::new()));
    serve.reassigned = true;
    assert!(!has(
        &command_of(&argv_of(&serve).unwrap()),
        "--clear-site-data"
    ));
}

/// Runs the real `tunel-cp serve-static` and returns its first non-probe
/// answer's `Clear-Site-Data`.
fn served_clear_header(flag: Option<&str>) -> Option<String> {
    let (_t, root, _) = site();
    let port = {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        l.local_addr().unwrap().port()
    };
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"));
    cmd.args(["serve-static", "--root"])
        .arg(&root)
        .args(["--entry", "index.html", "--port"])
        .arg(port.to_string())
        .args(flag)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().unwrap();
    proto::testing::wait("the static server to listen", || {
        Ok(TcpStream::connect(("127.0.0.1", port)).ok().map(drop))
    });
    let header = request(port, "GET", "/")
        .header("clear-site-data")
        .map(str::to_string);
    child.kill().unwrap();
    child.wait().unwrap();
    header
}

#[test]
fn serve_static_parses_clear_site_data() {
    assert_eq!(served_clear_header(None), None);
    assert_eq!(
        served_clear_header(Some("--clear-site-data")).as_deref(),
        Some(CLEAR)
    );
}

// ------------------------------------------------------------------ the refusal the phone reads

/// An app opened on a server whose sandbox is missing is refused
/// `start-failed` carrying the sentence the phone shows, the same one a
/// resident launch gets; the phone has no other way to tell the operator it
/// is fixed at the desk. Nothing reaches the user manager.
#[test]
fn an_app_on_a_server_without_its_sandbox_is_refused_with_the_sentence() {
    use tunel_cp::app::supervisor::{AppConfig, AppSupervisor, AppUnits, OpenRequest};
    let dir = scratch();
    std::fs::write(dir.path().join("index.html"), "hello").unwrap();
    let port = 13905;
    let (launcher, seen) = recording_launcher(|argv| {
        Ran::exited(
            if has(argv, "--interface-version") {
                127
            } else {
                0
            },
            "",
        )
    });
    let mut config = AppConfig::new(Arc::new(launcher), port..=port);
    config.sandbox_bin = dir.path().join("no-such-sandbox");
    let apps = AppSupervisor::new(
        config,
        AppUnits {
            tunel_cp_bin: "/bin/true".into(),
            control_paths: vec![],
            limits: ResidentLimits::default(),
            home: dir.path().into(),
            store_dir: dir.path().join("store"),
        },
        Arc::new(|_| {}),
    );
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
                screen: "screen".into(),
            }
        ),
        Err((
            proto::app::AppRefusal::StartFailed,
            Some(
                "The sandbox on the server is missing or out of date. \
                 Run the installer again at the desk."
                    .to_string()
            )
        ))
    );
    let seen = seen.lock().unwrap().clone();
    let asked = [
        dir.path().join("no-such-sandbox").display().to_string(),
        "--interface-version".to_string(),
    ];
    assert!(
        seen.iter().any(|argv| argv[..] == asked[..]),
        "the sandbox the config names is the one asked: {seen:?}"
    );
    assert!(seen.iter().all(|argv| argv[0] != "systemd-run"), "{seen:?}");
}

/// The development launcher runs no sandbox, so the walkthrough's stand-in
/// for a missing one is the debug-only switch: while its file exists, an app
/// start is refused as the sandbox being unavailable, before anything runs.
/// The switch is an environment variable, so the refusing half runs in a
/// child process of this test binary and no other test can read it.
#[test]
fn the_development_app_launcher_follows_the_sandbox_refusal_switch() {
    const CHILD: &str = "APP_LAUNCH_SANDBOX_SWITCH_CHILD";
    let (_t, dir) = tempdir();
    if std::env::var_os(CHILD).is_some() {
        let folder = dir.join("app");
        std::fs::create_dir(&folder).unwrap();
        // Exits at once, so a launcher that ignores the switch fails this
        // test rather than leaving an app holding its output open.
        let l = launch(
            &folder,
            AppKind::Serve {
                command: vec!["sh".into(), "-c".into(), "echo ran > ran".into()],
                writes: Vec::new(),
            },
        );
        let started = ChildAppLauncher::new(dir.join("app-children.json")).start(&l);
        let err = started.expect_err("the switch refuses the start");
        assert!(err.chain().any(|c| c.is::<SandboxUnavailable>()), "{err:#}");
        return;
    }
    let switch = dir.join("refuse");
    std::fs::write(&switch, "").unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "the_development_app_launcher_follows_the_sandbox_refusal_switch",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env(
            tunel_cp::sandbox_policy::TEST_ONLY_SANDBOX_REFUSAL_ENV,
            &switch,
        )
        .output()
        .unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn protected_private_tmp() -> anyhow::Result<String> {
    Ok(format!("x /tmp/tunel-sandbox-{}-* - - - -\n", unsafe {
        libc::geteuid()
    }))
}

fn private_tmp_base() -> std::path::PathBuf {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/private-tmp-app_launch");
    std::fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

#[test]
fn private_tmp_prerequisite_refuses_before_app_state_or_start() {
    for text in [
        None,
        Some(String::new()),
        Some(protected_private_tmp().unwrap().replacen('x', "X", 1)),
    ] {
        let store = scratch();
        let mut l = launch(Path::new("/srv/a"), serve_kind(Vec::new()));
        l.store_dir = store.path().to_path_buf();
        let (launcher, seen) = recording_launcher(current_sandbox(|_| Ran::exited(0, "")));
        let launcher = launcher.with_private_tmp_reader(move || {
            text.clone().ok_or_else(|| anyhow::anyhow!("query failed"))
        });
        let error = launcher.start(&l).unwrap_err();
        assert!(
            error.chain().any(|cause| cause.is::<SandboxUnavailable>()),
            "{error:#}"
        );
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "only the interface query ran"
        );
        assert!(launch_dirs(&l.store_dir, &l.unit).is_empty());
    }
}
