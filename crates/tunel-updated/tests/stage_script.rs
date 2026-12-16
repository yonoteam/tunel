//! Drive `scripts/tunel-stage.sh` against the compiled daemon. The protocol
//! is one newline-terminated JSON header, raw tar bytes to EOF, and one JSON
//! response line.
//!
//! Transport tests require `socat` and `python3` and fail if either is
//! missing. The full gate checks these prerequisites before building.
//! Child-scoped PATH fixtures separately test local diagnostics when a
//! transport tool is absent.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "common/daemon.rs"]
mod daemon;
use daemon::{spawn_daemon, wait_for_sockets};

#[path = "common/run.rs"]
mod run;
use run::run_with_timeout;

fn repo_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn on_path(bin: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {bin}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn assert_transport_tools() {
    for tool in ["socat", "python3"] {
        assert!(
            on_path(tool),
            "{tool} is required: sudo apt-get install {tool}"
        );
    }
}

/// Placeholder executables suffice because the stage script and bundle parser
/// check paths, presence, and byte counts rather than executable contents. A
/// temporary git repository lets the script obtain commit metadata instead of
/// falling back to `unknown`.
fn build_fake_repo(dir: &Path) {
    let bin_dir = dir.join("target/release");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for name in ["tunneld", "tunel-cp", "tunel-resident"] {
        let p = bin_dir.join(name);
        // The `tunel-cp` placeholder must answer the script's
        // sandbox-interface and private-tmp checks.
        std::fs::write(
            &p,
            b"#!/bin/sh\ncase \"$1\" in sandbox-interface) echo 1;; check-private-tmp) exit 0;; *) exit 1;; esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    write_fake_sandbox(dir, "1");
    let assets_dir = dir.join("pwa/dist/assets");
    std::fs::create_dir_all(&assets_dir).unwrap();
    std::fs::write(dir.join("pwa/dist/index.html"), b"<html>fake</html>").unwrap();
    std::fs::write(assets_dir.join("app.js"), b"console.log(1)\n").unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "a@b.c"]);
    git(&["config", "user.name", "test"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "fake commit for stage_script.rs"]);
}

fn fake_sandbox_path(repo: &Path) -> PathBuf {
    repo.join("installed-tunel-sandbox")
}

fn write_fake_sandbox(repo: &Path, version: &str) {
    let p = fake_sandbox_path(repo);
    std::fs::write(&p, format!("#!/bin/sh\necho {version}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn run_stage_script(repo: &Path, stage_socket: &Path, summary: &str) -> std::process::Output {
    let script = repo_root().join("scripts/tunel-stage.sh");
    let mut cmd = Command::new("bash");
    cmd.arg(&script)
        .arg(summary)
        .env("REPO_ROOT", repo)
        .env("TUNEL_TEST_ONLY_SANDBOX_BIN", fake_sandbox_path(repo))
        .env("STAGE_SOCKET", stage_socket);
    run_with_timeout(cmd, "tunel-stage.sh", "killed")
}

/// The helper preserves the generated tar for inspection before the script's
/// EXIT trap deletes its scratch copy. The `TUNEL_STAGE_KEEP_BUNDLE` input is test-only
/// instrumentation.
fn run_stage_script_keeping_bundle(
    repo: &Path,
    stage_socket: &Path,
    summary: &str,
    keep_bundle_at: &Path,
) -> std::process::Output {
    let script = repo_root().join("scripts/tunel-stage.sh");
    let mut cmd = Command::new("bash");
    cmd.arg(&script)
        .arg(summary)
        .env("REPO_ROOT", repo)
        .env("TUNEL_TEST_ONLY_SANDBOX_BIN", fake_sandbox_path(repo))
        .env("STAGE_SOCKET", stage_socket)
        .env("TUNEL_STAGE_KEEP_BUNDLE", keep_bundle_at);
    run_with_timeout(cmd, "tunel-stage.sh", "killed")
}

fn list_tar_entries(bundle_path: &Path) -> Vec<String> {
    let output = Command::new("tar")
        .arg("tf")
        .arg(bundle_path)
        .output()
        .expect("run tar tf");
    assert!(
        output.status.success(),
        "tar tf failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

/// The bundle parser refuses directory entries, compression, and `./` prefixes.
/// Predicted mutation, not recorded as run: changing the script's `find` to
/// `find . -type f` would introduce `./` prefixes, failing the entry-list
/// assertion and staging with `PathEscape`.
#[test]
fn tunel_stage_sh_stages_a_full_bundle_and_reports_all_four_targets() {
    assert_transport_tools();

    let store_dir = tempfile::tempdir().unwrap();
    let run_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let kept_bundle = tempfile::NamedTempFile::new().unwrap();

    let card_socket = run_dir.path().join("card.sock");
    let stage_socket = run_dir.path().join("stage.sock");
    let admin_socket = run_dir.path().join("admin.sock");

    let mut daemon = spawn_daemon(
        store_dir.path(),
        &card_socket,
        &stage_socket,
        &admin_socket,
        bin_dir.path(),
        pwa_dir.path(),
    );
    wait_for_sockets(&mut daemon, &[&admin_socket, &stage_socket]);

    build_fake_repo(repo_dir.path());

    let output = run_stage_script_keeping_bundle(
        repo_dir.path(),
        &stage_socket,
        "stage_script.rs: full bundle",
        kept_bundle.path(),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "tunel-stage.sh should exit 0 on a clean stage: stdout={stdout} stderr={:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("\"ok\":true"), "stdout={stdout}");
    for target in ["bin/tunneld", "bin/tunel-cp", "bin/tunel-resident", "pwa/"] {
        assert!(
            stdout.contains(target),
            "expected target {target:?} in the daemon's ack: {stdout}"
        );
    }

    let mut entries = list_tar_entries(kept_bundle.path());
    entries.sort();
    assert_eq!(
        entries,
        vec![
            "bin/tunel-cp",
            "bin/tunel-resident",
            "bin/tunneld",
            "meta.json",
            "pwa/assets/app.js",
            "pwa/index.html",
        ],
        "exactly these six entries, no more and no less"
    );
    for entry in &entries {
        assert!(
            !entry.starts_with("./"),
            "no entry may carry a './' prefix: {entry}"
        );
    }
    // A successful `tar tf` does not establish that the archive is uncompressed because tar can detect
    // compression.
    let bytes = std::fs::read(kept_bundle.path()).unwrap();
    assert_ne!(
        &bytes[0..2],
        b"\x1f\x8b",
        "bundle must not be gzip-compressed"
    );
}

/// A valid bundle can still be refused when the pending slot is occupied. The
/// script must propagate the daemon's reason and fail its own exit status.
/// Predicted mutation, not recorded as run: removing the script's
/// `sys.exit(0 if doc.get("ok") else 1)` would fail the nonzero-status
/// assertion even though the refusal response is printed.
#[test]
fn tunel_stage_sh_reports_the_daemons_refusal_of_a_second_pending_stage() {
    assert_transport_tools();

    let store_dir = tempfile::tempdir().unwrap();
    let run_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let repo_dir = tempfile::tempdir().unwrap();

    let card_socket = run_dir.path().join("card.sock");
    let stage_socket = run_dir.path().join("stage.sock");
    let admin_socket = run_dir.path().join("admin.sock");

    let mut daemon = spawn_daemon(
        store_dir.path(),
        &card_socket,
        &stage_socket,
        &admin_socket,
        bin_dir.path(),
        pwa_dir.path(),
    );
    wait_for_sockets(&mut daemon, &[&admin_socket, &stage_socket]);

    build_fake_repo(repo_dir.path());

    let first = run_stage_script(repo_dir.path(), &stage_socket, "first stage");
    assert!(
        first.status.success(),
        "the first stage should succeed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr)
    );

    let second = run_stage_script(
        repo_dir.path(),
        &stage_socket,
        "second stage while one is pending",
    );
    let second_stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        !second.status.success(),
        "a second stage while one is pending must exit non-zero: stdout={second_stdout}"
    );
    assert!(
        second_stdout.contains("\"ok\":false") && second_stdout.contains("pending"),
        "expected the daemon's own pending-stage refusal in stdout: {second_stdout}"
    );
}

/// Refuse an incomplete build locally to avoid occupying a stage connection
/// slot. Predicted mutation, not recorded as run: removing the
/// `for b in tunneld tunel-cp tunel-resident` check would still fail at the
/// subsequent `tunel-cp sandbox-interface` call. That diagnostic also names
/// `tunel-cp` and `cargo build`, so this fixture does not isolate the loop's
/// refusal.
#[test]
fn tunel_stage_sh_refuses_locally_when_a_target_binary_is_missing() {
    let repo_dir = tempfile::tempdir().unwrap();
    build_fake_repo(repo_dir.path());
    std::fs::remove_file(repo_dir.path().join("target/release/tunel-cp")).unwrap();

    // No daemon runs: a failed local precondition must prevent connection.
    // A nonexistent socket makes any unintended connection attempt fail.
    let nonexistent_socket = repo_dir.path().join("no-such-stage.sock");

    let output = run_stage_script(
        repo_dir.path(),
        &nonexistent_socket,
        "should never reach the wire",
    );
    assert!(
        !output.status.success(),
        "a missing target binary must be refused"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("tunel-cp") && stderr.contains("cargo build"),
        "expected a clear remediation naming the missing binary: {stderr}"
    );
}

fn run_cancel_script(stage_socket: &Path, request_id: &str) -> std::process::Output {
    let script = repo_root().join("scripts/tunel-stage.sh");
    let mut cmd = Command::new("bash");
    cmd.arg(&script)
        .arg("--cancel")
        .arg(request_id)
        .env("STAGE_SOCKET", stage_socket);
    run_with_timeout(cmd, "tunel-stage.sh --cancel", "killed")
}

/// Cancellation releases a stage when a socat `-t` timeout is too short to
/// receive a slow acknowledgement, without waiting for `STAGE_EXPIRY_MS`
/// (15 minutes by default). The test establishes occupancy and requires a
/// third stage to succeed after cancellation: `cleared:true` alone does not
/// establish that the slot is free.
/// Observed mutation: routing `--cancel` through the ordinary stage path
/// by deleting the script's cancel branch attempted another stage and left
/// the slot occupied.
#[test]
fn tunel_stage_sh_cancel_frees_the_pending_slot() {
    assert_transport_tools();

    let store_dir = tempfile::tempdir().unwrap();
    let run_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let repo_dir = tempfile::tempdir().unwrap();

    let card_socket = run_dir.path().join("card.sock");
    let stage_socket = run_dir.path().join("stage.sock");
    let admin_socket = run_dir.path().join("admin.sock");

    let mut daemon = spawn_daemon(
        store_dir.path(),
        &card_socket,
        &stage_socket,
        &admin_socket,
        bin_dir.path(),
        pwa_dir.path(),
    );
    wait_for_sockets(&mut daemon, &[&admin_socket, &stage_socket]);

    build_fake_repo(repo_dir.path());

    let first = run_stage_script(
        repo_dir.path(),
        &stage_socket,
        "first stage, to be cancelled",
    );
    assert!(first.status.success(), "first stage should succeed");
    // Progress output precedes the acknowledgement. Only the acknowledgement
    // line parses as JSON.
    let first_stdout = String::from_utf8_lossy(&first.stdout);
    let first_ack: serde_json::Value = first_stdout
        .lines()
        .find_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .expect("stdout must contain one JSON ack line");
    let request_id = first_ack["request_id"]
        .as_str()
        .expect("request_id present")
        .to_string();

    let blocked = run_stage_script(
        repo_dir.path(),
        &stage_socket,
        "should be refused while the slot is held",
    );
    assert!(
        !blocked.status.success(),
        "a second stage before cancelling must still be refused"
    );

    let cancel_output = run_cancel_script(&stage_socket, &request_id);
    let cancel_stdout = String::from_utf8_lossy(&cancel_output.stdout);
    assert!(
        cancel_output.status.success(),
        "cancel should succeed: stdout={cancel_stdout} stderr={:?}",
        String::from_utf8_lossy(&cancel_output.stderr)
    );
    assert!(
        cancel_stdout.contains("\"cleared\":true"),
        "expected cleared:true in the cancel ack: {cancel_stdout}"
    );

    let after_cancel = run_stage_script(
        repo_dir.path(),
        &stage_socket,
        "should succeed now the slot is free",
    );
    assert!(
        after_cancel.status.success(),
        "staging after a successful cancel must succeed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&after_cancel.stdout),
        String::from_utf8_lossy(&after_cancel.stderr)
    );
}

/// Serves every connection to `socket` with `reply`, recording the header line
/// each connection sent. The header is recorded before the reply is written,
/// so once the script has exited every connection it made is in the list.
fn serve_canned_replies(
    socket: &Path,
    reply: &'static str,
) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    use std::io::{Read as _, Write as _};
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    let headers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&headers);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut request = Vec::new();
            if stream.read_to_end(&mut request).is_err() {
                return;
            }
            let header = request.split(|b| *b == b'\n').next().unwrap_or_default();
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(header).into_owned());
            let _ = stream.write_all(format!("{reply}\n").as_bytes());
        }
    });
    headers
}

/// The cancel branch exits with the status of its reply check, removes its
/// temporary response file, and never goes on to stage. The repository is a
/// complete fake build, so a cancel that fell through would stage it and
/// make a second connection.
/// Observed mutation: deleting the cancel branch's `exit "$CANCEL_STATUS"`
/// staged the fake build after each cancel, a second connection.
/// Observed failure before the fix: with `exec python3` the EXIT trap never
/// ran, and the response file stayed in the repository's tmp/.
fn assert_cancel_returns(reply: &'static str, expected_status: i32) {
    assert_transport_tools();
    let repo_dir = tempfile::tempdir().unwrap();
    build_fake_repo(repo_dir.path());
    let socket = repo_dir.path().join("stage.sock");
    let headers = serve_canned_replies(&socket, reply);

    let script = repo_root().join("scripts/tunel-stage.sh");
    let mut cmd = Command::new("bash");
    cmd.arg(&script)
        .arg("--cancel")
        .arg("request-id")
        .env("REPO_ROOT", repo_dir.path())
        .env(
            "TUNEL_TEST_ONLY_SANDBOX_BIN",
            fake_sandbox_path(repo_dir.path()),
        )
        .env("STAGE_SOCKET", &socket);
    let output = run_with_timeout(cmd, "tunel-stage.sh --cancel", "killed");

    assert_eq!(output.status.code(), Some(expected_status), "{output:?}");
    let headers = headers.lock().unwrap().clone();
    assert_eq!(headers.len(), 1, "connections made: {headers:?}");
    let header: serde_json::Value = serde_json::from_str(&headers[0]).unwrap();
    assert_eq!(header["verb"], "cancel", "{headers:?}");
    let left: Vec<_> = std::fs::read_dir(repo_dir.path().join("tmp"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "temporary files left in tmp/: {left:?}");
}

#[test]
fn tunel_stage_sh_cancel_that_clears_exits_0_and_leaves_nothing() {
    assert_cancel_returns(r#"{"ok":true,"cleared":true}"#, 0);
}

#[test]
fn tunel_stage_sh_cancel_that_is_refused_exits_1_and_leaves_nothing() {
    assert_cancel_returns(r#"{"ok":false,"reason":"no such stage"}"#, 1);
}

/// An empty asset directory would otherwise produce a deploy containing only
/// binaries, with no `pwa/` target. Require the local emptiness diagnostic
/// before any connection attempt.
/// The directory exists, so `[ -d "$PWA_DIR" ]` cannot detect this case.
/// Mutation that breaks it: delete the script's `find "$PWA_DIR" -type f
/// -print -quit` emptiness check, leaving only the `[ -d "$PWA_DIR" ]`
/// existence check above it. Run: this test's `!output.status.success()`
/// assertion fails, because an empty (but present) directory now passes
/// straight through to a "successful" stage naming three targets instead of
/// four.
#[test]
fn tunel_stage_sh_refuses_an_empty_pwa_dist_locally() {
    let repo_dir = tempfile::tempdir().unwrap();
    build_fake_repo(repo_dir.path());
    std::fs::remove_dir_all(repo_dir.path().join("pwa/dist")).unwrap();
    std::fs::create_dir_all(repo_dir.path().join("pwa/dist")).unwrap();

    let nonexistent_socket = repo_dir.path().join("no-such-stage.sock");
    let output = run_stage_script(
        repo_dir.path(),
        &nonexistent_socket,
        "should never reach the wire",
    );
    assert!(
        !output.status.success(),
        "an empty pwa/dist must be refused"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("pwa/dist") && stderr.contains("no files"),
        "expected a clear remediation naming the empty directory: {stderr}"
    );
}

fn run_stage_script_with_option(arg: &str) -> (std::process::Output, bool) {
    let repo_dir = tempfile::tempdir().unwrap();
    build_fake_repo(repo_dir.path());
    let socket = repo_dir.path().join("stage.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let output = run_stage_script(repo_dir.path(), &socket, arg);
    let connected = match listener.accept() {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
        Err(e) => panic!("accept on the test socket failed: {e}"),
    };
    (output, connected)
}

/// The first positional argument becomes the card summary. Recognize `--help`
/// before that path to avoid staging a deploy titled `--help`.
#[test]
fn tunel_stage_sh_help_prints_usage_and_stages_nothing() {
    let (output, connected) = run_stage_script_with_option("--help");
    assert!(output.status.success(), "--help exits 0: {output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Usage:"),
        "--help prints the usage: {output:?}"
    );
    assert!(!connected, "--help must never reach stage.sock");
}

/// The script rejects unknown options before interpreting an argument as the
/// card summary.
#[test]
fn tunel_stage_sh_refuses_an_unknown_option_and_stages_nothing() {
    let (output, connected) = run_stage_script_with_option("--hepl");
    assert!(
        !output.status.success(),
        "an unknown option is refused: {output:?}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown option '--hepl'"),
        "the refusal names the option: {output:?}"
    );
    assert!(!connected, "an unknown option must never reach stage.sock");
}

/// No daemon runs, so these diagnostics are the script's.
/// Observed mutation: bypassing the script's sandbox-interface comparison
/// removed the expected mismatch diagnostic.
#[test]
fn tunel_stage_sh_refuses_when_the_installed_sandbox_differs() {
    let repo_dir = tempfile::tempdir().unwrap();
    build_fake_repo(repo_dir.path());
    let socket = repo_dir.path().join("nowhere.sock");

    for installed in ["2", "not-a-number"] {
        write_fake_sandbox(repo_dir.path(), installed);
        let output = run_stage_script(repo_dir.path(), &socket, "mismatch");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "installed={installed}: {stderr}");
        assert!(
            stderr.contains("sandbox installed on this server"),
            "{stderr}"
        );
        assert!(
            stderr.contains("scripts/update-deploy.sh"),
            "it must name the desk command: {stderr}"
        );
        assert!(
            !stderr.contains("no response from"),
            "it must refuse before connecting: {stderr}"
        );
    }

    std::fs::remove_file(fake_sandbox_path(repo_dir.path())).unwrap();
    let output = run_stage_script(repo_dir.path(), &socket, "missing");
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing or not runnable"));

    write_fake_sandbox(repo_dir.path(), "1");
    let output = run_stage_script(repo_dir.path(), &socket, "match");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no response from"),
        "a matching sandbox reaches the socket: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// A preinstalled transport tool can hide a missing dependency. Restrict PATH
// in the child process so local diagnostics are tested without that tool and
// other tests retain their environment.
fn assert_local_contracts_without(missing: &str) {
    let repo = tempfile::tempdir().unwrap();
    build_fake_repo(repo.path());
    let tools = repo.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    for tool in ["dirname", "sed", "find"] {
        let resolved = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(tool))
            .find(|path| path.is_file())
            .unwrap_or_else(|| panic!("{tool} is required for the local diagnostic fixture"));
        std::os::unix::fs::symlink(resolved, tools.join(tool)).unwrap();
    }
    let present = if missing == "socat" {
        "python3"
    } else {
        "socat"
    };
    let stub = tools.join(present);
    std::fs::write(&stub, "#!/bin/sh\nexit 99\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!tools.join(missing).exists());

    let run = |args: &[&str], status: i32, diagnostic: &str| {
        let mut command = Command::new("/bin/bash");
        command
            .arg(repo_root().join("scripts/tunel-stage.sh"))
            .args(args)
            .env("PATH", &tools)
            .env("REPO_ROOT", repo.path())
            .env(
                "TUNEL_TEST_ONLY_SANDBOX_BIN",
                fake_sandbox_path(repo.path()),
            )
            .env("STAGE_SOCKET", repo.path().join("absent.sock"));
        let output = run_with_timeout(command, "local staging diagnostics", "killed");
        assert_eq!(
            output.status.code(),
            Some(status),
            "{missing} {args:?}: {output:?}"
        );
        let observed = if status == 0 {
            &output.stdout
        } else {
            &output.stderr
        };
        assert!(
            String::from_utf8_lossy(observed).contains(diagnostic),
            "{missing} {args:?}: {output:?}"
        );
        assert!(
            !repo.path().join("tmp").exists(),
            "local refusal/help must create no scratch"
        );
    };
    run(&["--help"], 0, "Usage:");
    if missing == "socat" {
        run(&["--hepl"], 2, "unknown option '--hepl'");
        run(&["--cancel"], 1, "--cancel requires the request_id");
    }
    let cp = repo.path().join("target/release/tunel-cp");
    let held_cp = repo.path().join("held-cp");
    std::fs::rename(&cp, &held_cp).unwrap();
    run(&["missing binary"], 1, "run: cargo build");
    std::fs::rename(&held_cp, &cp).unwrap();
    if missing == "socat" {
        write_fake_sandbox(repo.path(), "2");
        run(&["mismatch"], 1, "sandbox installed on this server");
        write_fake_sandbox(repo.path(), "1");
        let dist = repo.path().join("pwa/dist");
        let held_dist = repo.path().join("held-dist");
        std::fs::rename(&dist, &held_dist).unwrap();
        std::fs::create_dir(&dist).unwrap();
        run(&["empty pwa"], 1, "contains no files");
        std::fs::rename(&dist, repo.path().join("empty-dist")).unwrap();
        std::fs::rename(&held_dist, &dist).unwrap();
    }
    let dependency = format!("error: {missing} is required to speak to stage.sock\n");
    run(&["valid stage"], 1, &dependency);
    run(&["--cancel", "request-id"], 1, &dependency);
}

#[test]
fn tunel_stage_sh_local_diagnostics_do_not_require_socat() {
    assert_local_contracts_without("socat");
}

#[test]
fn tunel_stage_sh_local_diagnostics_do_not_require_python3() {
    assert_local_contracts_without("python3");
}

#[test]
fn private_tmp_refusal_never_connects_to_the_stage_socket() {
    use std::os::unix::net::UnixListener;
    for reason in [
        "missing lowercase x",
        "uppercase X",
        "tmpfiles command failed",
    ] {
        std::fs::create_dir_all("../../tmp/t").unwrap();
        let dir = tempfile::tempdir_in(Path::new("../../tmp/t")).unwrap();
        build_fake_repo(dir.path());
        let cp = dir.path().join("target/release/tunel-cp");
        std::fs::write(&cp, format!("#!/bin/sh\ncase \"$1\" in sandbox-interface) echo 1;; check-private-tmp) echo '{reason}' >&2; exit 97;; *) exit 91;; esac\n")).unwrap();
        let socket = Path::new("../../tmp/t")
            .join(dir.path().file_name().unwrap())
            .join("stage.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let out = run_stage_script(dir.path(), &socket, "refuse unsafe temporary backing");
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{out:?}"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
