//! Start fixture harnesses through `systemd-run --user`, the built
//! `target/` sandbox and the real shim. Inspect access from within each
//! resident's mount namespace. The built sandbox lacks the installed
//! AppArmor profile, so the host must permit unprivileged user namespaces.

use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use proto::testing::{wait_past, PROCESS_START};
use tunel_cp::launcher::{
    LaunchSpec, Peer, ResidentLauncher, ResidentLimits, StopOutcome, SystemdLauncher,
};

const RESTRICT: &str = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";

/// Fail before launch with the user-namespace prerequisite, rather than
/// reporting its resulting namespace failure as a resident defect.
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

/// The helper creates scratch outside `/tmp`, which private tmp hides. Short
/// paths leave room for socket names within the Unix socket path limit.
fn scratch() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/t/sr");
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

/// The fixture shares control-plane paths and an adapter socket between
/// residents within one test.
struct Host {
    dir: tempfile::TempDir,
    adapter: PathBuf,
    connections: Arc<Mutex<Vec<UnixStream>>>,
    launcher: SystemdLauncher,
    units: Mutex<Vec<String>>,
}

impl Host {
    fn new() -> Host {
        Host::with(&["home/.claude", "home/.codex", "store"])
    }

    fn with(subdirs: &[&str]) -> Host {
        require_userns();
        let dir = scratch();
        for sub in subdirs {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        let adapter = dir.path().join("adapter.sock");
        let listener = UnixListener::bind(&adapter).unwrap();
        let connections: Arc<Mutex<Vec<UnixStream>>> = Arc::new(Mutex::new(Vec::new()));
        let held = connections.clone();
        // Keep adapter connections and harness input open so residents remain
        // live during the probes.
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                held.lock().unwrap().push(stream);
            }
        });
        let launcher = SystemdLauncher::new()
            .with_private_tmp_base(dir.path().to_path_buf())
            .with_private_tmp_reader(protected_private_tmp);
        Host {
            dir,
            adapter,
            connections,
            launcher,
            units: Mutex::new(Vec::new()),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn spec(&self, name: &str, harness: &str, prompt: Option<&str>) -> LaunchSpec {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let model_id = format!("sbx-{name}-{}-{nanos}", std::process::id());
        let project = self.path(&format!("p-{name}"));
        std::fs::create_dir_all(&project).unwrap();
        let harness_bin = project.join("harness.sh");
        executable(&harness_bin, harness);
        LaunchSpec {
            unit: tunel_cp::launcher::unit_for(&model_id),
            model_id,
            dir: project,
            resident_bin: PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
            harness_bin: harness_bin.display().to_string(),
            harness: proto::harness::Harness::ClaudeCode,
            adapter_socket: self.adapter.clone(),
            tunnel_socket: self.path("cp.sock"),
            registry_path: self.path("registry.json"),
            store_dir: self.path("store"),
            user: "tester".into(),
            home: self.path("home"),
            prompt: prompt.map(str::to_string),
            resume: None,
            allowed_tools: None,
            harness_model: None,
            provider: None,
            authority_generation: None,
            authority_policy: None,
            limits: ResidentLimits::default(),
            sandbox_bin: proto::testing::workspace_bin("tunel-sandbox"),
        }
    }

    fn launch(&self, spec: &LaunchSpec) {
        self.units.lock().unwrap().push(spec.unit.clone());
        self.launcher
            .launch(spec)
            .unwrap_or_else(|e| panic!("{} did not start: {e:#}", spec.unit));
    }

    fn launch_dirs(&self, unit: &str) -> Vec<String> {
        match std::fs::read_dir(
            tunel_cp::sandbox_policy::unit_dir_in(
                self.launcher.private_tmp_base(),
                &self.path("store"),
                unit,
            )
            .unwrap(),
        ) {
            Ok(entries) => entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn connection(&self, n: usize) -> UnixStream {
        wait_past(PROCESS_START, "a shim connected", || {
            Ok(self
                .connections
                .lock()
                .unwrap()
                .get(n - 1)
                .map(|s| s.try_clone().unwrap()))
        })
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        for unit in self.units.lock().unwrap().iter() {
            let _ = self.launcher.stop(unit);
        }
    }
}

/// Advertise a Claude Code version that enables the shim's MCP relay,
/// then keep stdin open.
const RELAY_HARNESS: &str = "#!/bin/sh\ncase \"$1\" in --version) echo '1.0.0 (Claude Code)'; exit 0;; esac\nwhile IFS= read -r line; do :; done\n";

/// Relaunch the same unit with fresh private tmp so its shim can bind the
/// relay socket without colliding with the previous launch. The sandbox must
/// exec the shim as the unit's main process for peer verification to succeed.
/// A confirmed start must also remove the previous launch directory.
#[test]
fn a_relaunch_gets_a_fresh_tmp_and_its_shim_passes_the_peer_check() {
    let host = Host::new();
    let spec = host.spec("relaunch", RELAY_HARNESS, None);
    let relay = |launch: &str| {
        tunel_cp::sandbox_policy::unit_dir_in(
            host.launcher.private_tmp_base(),
            &host.path("store"),
            &spec.unit,
        )
        .unwrap()
        .join(launch)
        .join("tmp/tunel-mcp-relay.sock")
    };

    host.launch(&spec);
    let first_launch = host.launch_dirs(&spec.unit);
    assert_eq!(first_launch.len(), 1, "{first_launch:?}");
    let first = host.connection(1);
    host.launcher
        .verify_peer(&spec.model_id, Peer::of(&first).unwrap())
        .expect("the first shim is the unit's main process");
    wait_past(PROCESS_START, "the first shim bound its relay", || {
        Ok(relay(&first_launch[0]).exists().then_some(()))
    });

    // Stop through the launcher without cleaning the first launch directory,
    // so relaunch must replace it itself.
    assert_eq!(
        host.launcher.stop(&spec.unit).unwrap(),
        StopOutcome::Stopped
    );
    host.launch(&spec);
    let second = host.connection(2);
    host.launcher
        .verify_peer(&spec.model_id, Peer::of(&second).unwrap())
        .expect("the relaunched shim is the unit's main process");
    let second_launch = host.launch_dirs(&spec.unit);
    assert_eq!(second_launch.len(), 1, "{second_launch:?}");
    assert_ne!(second_launch, first_launch, "the relaunch reused a tmp");
    wait_past(PROCESS_START, "the relaunched shim bound its relay", || {
        Ok(relay(&second_launch[0]).exists().then_some(()))
    });
}

/// A Claude-only installation lacks `~/.codex`. Skip that optional path
/// so launch succeeds without inventing it.
///
/// Mutation: make the other harness's directory mandatory again. Run: the
/// launch is refused with `binds …/home/.codex: ENOENT`.
#[test]
fn a_resident_starts_on_a_server_with_only_claude_code_installed() {
    let host = Host::with(&["home/.claude", "store"]);
    let spec = host.spec("claude-only", RELAY_HARNESS, None);

    host.launch(&spec);
    let shim = host.connection(1);
    host.launcher
        .verify_peer(&spec.model_id, Peer::of(&shim).unwrap())
        .expect("the shim is the unit's main process");
    assert!(
        !host.path("home/.codex").exists(),
        "nothing may invent a harness that was never installed"
    );
}

/// Release read-access probes through `go`, then keep the harness running.
const PROBE_HARNESS: &str = "#!/bin/sh
case \"$1\" in --version) exit 0;; esac
read _ < \"$PWD/go\"
while IFS= read -r target; do
  if words=$(cat \"$target\" 2>/dev/null); then
    echo \"read: $words\" >> \"$PWD/out\"
  else
    echo \"denied\" >> \"$PWD/out\"
  fi
done < \"$PWD/targets\"
echo done >> \"$PWD/out\"
while IFS= read -r line; do :; done
";

fn probe(spec: &LaunchSpec, targets: &[&Path]) -> Vec<String> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let lines: Vec<String> = targets.iter().map(|t| t.display().to_string()).collect();
    std::fs::write(spec.dir.join("targets"), lines.join("\n") + "\n").unwrap();
    // An `O_NONBLOCK` writer gets `ENXIO` until the harness opens the fifo's
    // read end, providing the readiness signal.
    let mut go =
        wait_past(
            PROCESS_START,
            "the harness opened its fifo",
            || match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(spec.dir.join("go"))
            {
                Ok(f) => Ok(Some(f)),
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => Ok(None),
                Err(e) => Err(format!("opening the fifo: {e}")),
            },
        );
    go.write_all(b"go\n").unwrap();
    let out = spec.dir.join("out");
    wait_past(PROCESS_START, "the harness recorded its probe", || {
        Ok(std::fs::read_to_string(&out)
            .ok()
            .filter(|t| t.ends_with("done\n")))
    })
    .lines()
    .filter(|l| *l != "done")
    .map(str::to_string)
    .collect()
}

fn fifo(path: &Path) {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
}

/// The prompted resident must read its own credential. Residents sharing
/// its UID must not read that path, whether started before or after it.
#[test]
fn a_prompt_is_readable_by_its_own_resident_and_by_no_other() {
    let host = Host::new();
    let before = host.spec("before", PROBE_HARNESS, None);
    let owner = host.spec("owner", PROBE_HARNESS, Some("the operator's words"));
    let after = host.spec("after", PROBE_HARNESS, None);
    for s in [&before, &owner, &after] {
        fifo(&s.dir.join("go"));
    }
    let credential = tunel_cp::launcher::runtime_dir()
        .join("credentials")
        .join(&owner.unit)
        .join(tunel_cp::launcher::PROMPT_CREDENTIAL);

    host.launch(&before);
    host.launch(&owner);
    host.launch(&after);

    assert_eq!(
        probe(&owner, &[&credential]),
        ["read: the operator's words"],
        "the resident could not read its own prompt"
    );
    for (who, s) in [("before", &before), ("after", &after)] {
        assert_eq!(
            probe(s, &[&credential]),
            ["denied"],
            "a resident started {who} the prompted one read its prompt"
        );
    }
}

/// The recordings sit beside the trace store, not inside it, so a resident
/// can read what a phone recorded while the store stays hidden from it.
#[test]
fn a_resident_reads_diagnostics_but_not_the_trace_store() {
    let host = Host::new();
    let spec = host.spec("diag", PROBE_HARNESS, None);
    fifo(&spec.dir.join("go"));
    let diag = tunel_cp::diagnostics::diagnostics_dir(&spec.store_dir).unwrap();
    std::fs::create_dir_all(&diag).unwrap();
    let segment = diag.join("x.jsonl");
    let trace = spec.store_dir.join("x");
    std::fs::write(&segment, "segment words").unwrap();
    std::fs::write(&trace, "trace words").unwrap();

    host.launch(&spec);

    assert_eq!(
        probe(&spec, &[&segment, &trace]),
        ["read: segment words", "denied"]
    );
}

fn protected_private_tmp() -> anyhow::Result<String> {
    Ok(format!("x /tmp/tunel-sandbox-{}-* - - - -\n", unsafe {
        libc::geteuid()
    }))
}
