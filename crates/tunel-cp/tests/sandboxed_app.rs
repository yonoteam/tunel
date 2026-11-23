//! Apps started the way the control plane starts them: `systemd-run --user`,
//! the real `tunel-sandbox` from `target/` in the app shape (a helper says
//! ready once the app's own `execve` has happened), and a fixture app. Each
//! test reads what the app could and could not do from inside its view.
//!
//! The sandbox runs from `target/`, not from the AppArmor profile's path, so
//! these tests need a host that lets an unprivileged program create a user
//! namespace. Each test has public ports of its own, outside the app range
//! and apart from every other test file's, because the units they name are
//! real units in the operator's manager and nextest runs tests side by side.

use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use proto::testing::{wait_past, PROCESS_START};
use tunel_cp::app::launch::{unit_for_port, AppLaunch, AppLauncher, SystemdAppLauncher};
use tunel_cp::app::manifest::{AppKind, AppSpec};
use tunel_cp::app::supervisor::{AppConfig, AppSupervisor, AppUnits, OpenRequest};
use tunel_cp::launcher::{LaunchSpec, ResidentLauncher, ResidentLimits, SystemdLauncher};
use tunel_cp::sandbox_policy::SandboxUnavailable;

const RESTRICT: &str = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";

/// Fails at once, with the reason, on a host where an unprivileged program
/// cannot create a user namespace: every other failure here would be that.
fn require_userns() {
    if let Ok(v) = std::fs::read_to_string(RESTRICT) {
        assert_eq!(
            v.trim(),
            "0",
            "kernel.apparmor_restrict_unprivileged_userns is {}: these tests run tunel-sandbox from \
             target/, where no AppArmor profile grants it a user namespace, so they need \
             `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` on a development host",
            v.trim()
        );
    }
}

/// A short scratch directory under the checkout's `tmp/`: never under `/tmp`,
/// which the unit's private tmp covers.
fn scratch() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/sa");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::Builder::new()
        .prefix("")
        .rand_bytes(6)
        .tempdir_in(root.canonicalize().unwrap())
        .unwrap()
}

fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn fifo(path: &Path) {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
}

fn launch_dirs(store: &Path, unit: &str) -> Vec<String> {
    match std::fs::read_dir(
        tunel_cp::sandbox_policy::unit_dir_in(store.parent().unwrap(), store, unit).unwrap(),
    ) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Stops the named units however the test ends.
struct StopOnDrop(Vec<String>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        for unit in &self.0 {
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "stop", "--no-ask-password", unit])
                .status();
        }
    }
}

/// A serve app on `port`, in `folder`, running `command`, writing `writes`.
fn app(store: &Path, folder: &Path, port: u16, command: &[&str], writes: &[PathBuf]) -> AppLaunch {
    AppLaunch {
        unit: unit_for_port(port),
        spec: AppSpec {
            name: "fixture".into(),
            folder: folder.to_path_buf(),
            kind: AppKind::Serve {
                command: command.iter().map(|s| s.to_string()).collect(),
                writes: writes.to_vec(),
            },
            from_manifest: true,
        },
        loopback_port: proto::app::loopback_port(port),
        app_origin: format!("https://10.7.0.1:{port}"),
        tunel_cp_bin: PathBuf::from(env!("CARGO_BIN_EXE_tunel-cp")),
        control_paths: vec![store.to_path_buf()],
        limits: ResidentLimits::default(),
        home: store.parent().unwrap().to_path_buf(),
        reassigned: false,
        store_dir: store.to_path_buf(),
        sandbox_bin: proto::testing::workspace_bin("tunel-sandbox"),
    }
}

/// An app whose program runs is acknowledged once it runs; one whose program
/// cannot be executed (its interpreter does not exist) is a failed start,
/// told apart from the sandbox being unusable, and leaves nothing behind.
#[test]
fn a_running_app_is_acknowledged_and_one_that_cannot_run_is_refused() {
    require_userns();
    let dir = scratch();
    let store = dir.path().join("store");
    let folder = dir.path().join("app");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    executable(
        &folder.join("run.sh"),
        "#!/bin/sh\nexec tail -f /dev/null\n",
    );
    executable(&folder.join("broken.sh"), "#!/nonexistent/interpreter\n");
    let launcher = SystemdAppLauncher::new()
        .with_private_tmp_base(dir.path().to_path_buf())
        .with_private_tmp_reader(protected_private_tmp);

    let running = app(&store, &folder, 13900, &["./run.sh"], &[]);
    let broken = app(&store, &folder, 13901, &["./broken.sh"], &[]);
    let _stop = StopOnDrop(vec![running.unit.clone(), broken.unit.clone()]);

    launcher
        .start(&running)
        .unwrap_or_else(|e| panic!("the running app was refused: {e:#}"));
    assert!(launcher.is_running(&running.unit));
    assert_eq!(launch_dirs(&store, &running.unit).len(), 1);

    let err = launcher
        .start(&broken)
        .expect_err("an app whose program cannot run was acknowledged");
    assert!(
        !err.chain().any(|c| c.is::<SandboxUnavailable>()),
        "a program that cannot run is not the sandbox: {err:#}"
    );
    assert!(!launcher.is_running(&broken.unit));
    assert!(
        launch_dirs(&store, &broken.unit).is_empty(),
        "a refused start left its directory"
    );
    launcher.stop(&running.unit).unwrap();
}

const TUNEL_ORIGIN: &str = "https://10.7.0.1:8443";

/// Closing an app and opening it again starts the same unit name on the same
/// port. The second open meets a tmp of its own: the fixture refuses to run
/// in a tmp an earlier start has already marked, as a server refuses to bind
/// a socket an earlier one left.
#[test]
fn close_then_reopen_gets_a_fresh_tmp() {
    require_userns();
    let dir = scratch();
    let store = dir.path().join("store");
    let folder = dir.path().join("fresh");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("index.html"), "<h1>fresh</h1>").unwrap();
    let server = format!(
        "test ! -e /tmp/mark || exit 1; : > /tmp/mark; exec '{}' serve-static --root . --entry index.html --port \"$PORT\"",
        env!("CARGO_BIN_EXE_tunel-cp")
    );
    std::fs::write(
        folder.join("tunel-app.toml"),
        format!(
            "name = \"fresh\"\n[serve]\ncommand = [\"sh\", \"-c\", {}]\n",
            toml_string(&server)
        ),
    )
    .unwrap();
    let port = 13902;
    let unit = unit_for_port(port);
    let _stop = StopOnDrop(vec![unit.clone()]);
    let launcher = Arc::new(
        SystemdAppLauncher::new()
            .with_private_tmp_base(dir.path().to_path_buf())
            .with_private_tmp_reader(protected_private_tmp),
    );
    let mut config = AppConfig::new(launcher.clone(), port..=port);
    config.sandbox_bin = proto::testing::workspace_bin("tunel-sandbox");
    let apps = AppSupervisor::new(
        config,
        AppUnits {
            tunel_cp_bin: PathBuf::from(env!("CARGO_BIN_EXE_tunel-cp")),
            control_paths: vec![store.clone()],
            limits: ResidentLimits::default(),
            home: dir.path().to_path_buf(),
            store_dir: store.clone(),
        },
        Arc::new(|_| {}),
    );
    let open = |screen: &str| {
        let generation = apps.reserve(screen);
        apps.open(
            generation,
            OpenRequest {
                device_id: "phone".into(),
                conn: 1,
                root: dir.path().to_path_buf(),
                requested: "fresh/tunel-app.toml".into(),
                tunel_origin: TUNEL_ORIGIN.into(),
                screen: screen.into(),
            },
        )
    };

    let first = open("s1").unwrap_or_else(|e| panic!("the first open was refused: {e:?}"));
    assert!(first.started);
    let first_dirs = launch_dirs(&store, &unit);
    assert_eq!(first_dirs.len(), 1, "{first_dirs:?}");

    apps.close("s1");
    wait_past(
        PROCESS_START,
        "the closed app's unit and launch directory to go",
        || Ok((!launcher.is_running(&unit) && launch_dirs(&store, &unit).is_empty()).then_some(())),
    );

    let second = open("s2").unwrap_or_else(|e| panic!("the reopen was refused: {e:?}"));
    assert!(second.started);
    let second_dirs = launch_dirs(&store, &unit);
    assert_eq!(second_dirs.len(), 1, "{second_dirs:?}");
    assert_ne!(
        second_dirs, first_dirs,
        "the reopen reused a launch directory"
    );
    apps.close("s2");
}

fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Records, once released through its `go` fifo, whether it can read the
/// path in `target`, then stays up.
const PROBE_APP: &str = "#!/bin/sh
read _ < \"$PWD/go\"
if words=$(cat \"$(cat \"$PWD/target\")\" 2>/dev/null); then
  echo \"read: $words\" > \"$PWD/w/out\"
else
  echo denied > \"$PWD/w/out\"
fi
exec tail -f /dev/null
";

/// Releases a probe app and returns what it recorded.
fn probe(folder: &Path, target: &Path) -> String {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::write(folder.join("target"), target.display().to_string()).unwrap();
    let mut go =
        wait_past(
            PROCESS_START,
            "the app opened its fifo",
            || match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(folder.join("go"))
            {
                Ok(f) => Ok(Some(f)),
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => Ok(None),
                Err(e) => Err(format!("opening the fifo: {e}")),
            },
        );
    go.write_all(b"go\n").unwrap();
    let out = folder.join("w/out");
    wait_past(PROCESS_START, "the app recorded its probe", || {
        Ok(std::fs::read_to_string(&out)
            .ok()
            .filter(|t| t.ends_with('\n')))
    })
    .trim_end()
    .to_string()
}

/// A probe app's folder, with its fifo and the one directory it may write.
fn probe_folder(root: &Path, name: &str) -> PathBuf {
    let folder = root.join(name);
    std::fs::create_dir_all(folder.join("w")).unwrap();
    executable(&folder.join("probe.sh"), PROBE_APP);
    fifo(&folder.join("go"));
    folder
}

/// Answers `--version`, then stays up on its input.
const RESIDENT_HARNESS: &str =
    "#!/bin/sh\ncase \"$1\" in --version) echo '1.0.0 (Claude Code)'; exit 0;; esac\nwhile IFS= read -r line; do :; done\n";

/// The operator's opening words reach only the resident they were written
/// to. An app, sharing the operator's uid, cannot read them at their path,
/// whether it was opened before the resident started or after.
#[test]
fn an_app_cannot_read_a_prompted_residents_credential() {
    require_userns();
    let dir = scratch();
    let store = dir.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    for sub in ["home/.claude", "home/.codex"] {
        std::fs::create_dir_all(dir.path().join(sub)).unwrap();
    }
    // Hold the trace connection; the harness read loop keeps its I/O alive.
    let adapter = dir.path().join("adapter.sock");
    let listener = UnixListener::bind(&adapter).unwrap();
    let held: Arc<Mutex<Vec<UnixStream>>> = Arc::new(Mutex::new(Vec::new()));
    let holding = held.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            holding.lock().unwrap().push(stream);
        }
    });

    let before_folder = probe_folder(dir.path(), "before");
    let after_folder = probe_folder(dir.path(), "after");
    let before = app(
        &store,
        &before_folder,
        13903,
        &["./probe.sh"],
        &[before_folder.join("w")],
    );
    let after = app(
        &store,
        &after_folder,
        13904,
        &["./probe.sh"],
        &[after_folder.join("w")],
    );

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let model_id = format!("sba-{}-{nanos}", std::process::id());
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    executable(&project.join("harness.sh"), RESIDENT_HARNESS);
    let resident = LaunchSpec {
        unit: tunel_cp::launcher::unit_for(&model_id),
        model_id,
        dir: project.clone(),
        resident_bin: PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
        harness_bin: project.join("harness.sh").display().to_string(),
        harness: proto::harness::Harness::ClaudeCode,
        adapter_socket: adapter.clone(),
        tunnel_socket: dir.path().join("cp.sock"),
        registry_path: dir.path().join("registry.json"),
        store_dir: store.clone(),
        user: "tester".into(),
        home: dir.path().join("home"),
        prompt: Some("the operator's words".into()),
        resume: None,
        allowed_tools: None,
        harness_model: None,
        provider: None,
        authority_generation: None,
        authority_policy: None,
        limits: ResidentLimits::default(),
        sandbox_bin: proto::testing::workspace_bin("tunel-sandbox"),
    };
    let _stop = StopOnDrop(vec![
        before.unit.clone(),
        after.unit.clone(),
        resident.unit.clone(),
    ]);
    let apps = SystemdAppLauncher::new()
        .with_private_tmp_base(dir.path().to_path_buf())
        .with_private_tmp_reader(protected_private_tmp);
    let residents = SystemdLauncher::new()
        .with_private_tmp_base(dir.path().to_path_buf())
        .with_private_tmp_reader(protected_private_tmp);

    apps.start(&before)
        .unwrap_or_else(|e| panic!("the app opened before did not start: {e:#}"));
    residents
        .launch(&resident)
        .unwrap_or_else(|e| panic!("the resident did not start: {e:#}"));
    apps.start(&after)
        .unwrap_or_else(|e| panic!("the app opened after did not start: {e:#}"));

    let credential = tunel_cp::launcher::runtime_dir()
        .join("credentials")
        .join(&resident.unit)
        .join(tunel_cp::launcher::PROMPT_CREDENTIAL);
    // A test running inside a resident inherits its hidden credential tree.
    // Read from a fresh user service, outside the sandboxed units instead.
    let readable = std::process::Command::new("systemd-run")
        .args([
            "--user",
            "--wait",
            "--pipe",
            "--collect",
            "--quiet",
            "--no-ask-password",
            "--",
            "/bin/cat",
        ])
        .arg(&credential)
        .output()
        .expect("start the credential positive control");
    assert!(
        readable.status.success(),
        "the credential positive control failed: {}: {}",
        readable.status,
        String::from_utf8_lossy(&readable.stderr)
    );
    assert_eq!(
        String::from_utf8(readable.stdout).unwrap().trim_end(),
        "the operator's words"
    );
    for (who, folder) in [("before", &before_folder), ("after", &after_folder)] {
        assert_eq!(
            probe(folder, &credential),
            "denied",
            "an app opened {who} the prompted resident read its prompt"
        );
    }
    let _ = residents.stop(&resident.unit);
}

fn protected_private_tmp() -> anyhow::Result<String> {
    Ok(format!("x /tmp/tunel-sandbox-{}-* - - - -\n", unsafe {
        libc::geteuid()
    }))
}
