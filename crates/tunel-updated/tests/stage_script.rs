//! Integration tests for `scripts/tunel-stage.sh` — the shell script
//! that builds the fixed bundle layout `crate::bundle` expects and streams
//! it to `stage.sock`, matching the wire shape `crate::stage`'s own module
//! doc states plainly: a single newline-terminated JSON header, then raw
//! tar bytes to EOF, then a single JSON response line. This file drives
//! that script against the real, compiled daemon — the closest thing to a
//! reproducible proof that it actually speaks that shape correctly, short
//! of a phone-approved deploy.
//!
//! Transport tests require `socat` and `python3` and fail explicitly when
//! either is missing. The full gate checks these prerequisites before builds;
//! child-scoped PATH fixtures separately exercise local diagnostics without them.
//!
//! `Daemon`/`wait_for_sockets`/`run_with_timeout`/`spawn_daemon` come from
//! per-helper modules in `tests/common`, declared explicitly by each compiled
//! test target that uses them.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "common/daemon.rs"]
mod daemon;
use daemon::{spawn_daemon, wait_for_sockets};

#[path = "common/run.rs"]
mod run;
use run::run_with_timeout;

/// `CARGO_MANIFEST_DIR` is `crates/tunel-updated`; the repo root (and hence
/// `scripts/tunel-stage.sh`) is two levels up.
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

/// Builds a scratch tree `tunel-stage.sh`'s `REPO_ROOT` can point at: three
/// placeholder executables at `target/release/{tunneld,tunel-cp,
/// tunel-resident}` and a couple of files under `pwa/dist` — not real
/// binaries, since neither the script nor `crate::bundle`'s parser inspects
/// their content, only their presence, path and byte count. A real (throwaway)
/// git repo underneath so the script's `git rev-parse`/`git log` calls have
/// something to answer rather than falling back to "unknown".
fn build_fake_repo(dir: &Path) {
    let bin_dir = dir.join("target/release");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for name in ["tunneld", "tunel-cp", "tunel-resident"] {
        let p = bin_dir.join(name);
        // tunel-cp answers the interface question the script asks it.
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

/// The "installed" sandbox the script is pointed at, printing `version`.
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

/// Like [`run_stage_script`], but also asks the script to leave a copy of
/// the exact tar bytes it built at `keep_bundle_at` — the script's own
/// scratch copy is deleted by its `trap cleanup EXIT` before this function
/// could otherwise ever see it. `TUNEL_STAGE_KEEP_BUNDLE` is test-only
/// instrumentation the script itself documents at the point it reads it.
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

/// Runs `tar tf` on `bundle_path` and returns each entry name, one per line.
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

/// Property: a well-formed repo tree stages cleanly, and the tar the script
/// actually built -- not merely the daemon's `ok:true`, which the daemon
/// could in principle report for reasons unrelated to the archive's own
/// shape -- has no `./`-prefixed names, no directory entries, and no
/// compression (all three refused outright by `crate::bundle`'s own
/// parser), with exactly the six entries a full build carries. The daemon's
/// ack is also checked, so this test still catches a regression that
/// produces a well-formed tar the daemon nonetheless refuses for some other
/// reason.
///
/// Mutation that breaks it: change the script's `find` invocation back to
/// `find . -type f` (rooted at `.` rather than at `bin`/`pwa`/`meta.json`).
/// Two independent things then fail: the `tar tf` assertion sees `./`-
/// prefixed names directly, and `validate_bundle` refuses the whole bundle
/// with `PathEscape`, which the `ok:true` assertion also then fails to see.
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

    // The archive itself, not merely the daemon's opinion of it.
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
    // gzip/bzip2/xz all produce a magic-byte header `tar tf` cannot read as
    // a plain tar at all -- `list_tar_entries` already having succeeded
    // above is itself part of the proof this is uncompressed, but the
    // file's own extension-free byte inspection makes it explicit rather
    // than implicit in a passing helper call.
    let bytes = std::fs::read(kept_bundle.path()).unwrap();
    assert_ne!(
        &bytes[0..2],
        b"\x1f\x8b",
        "bundle must not be gzip-compressed"
    );
}

/// Property: **the stage script against a slot it must refuse.** The
/// second bundle here is perfectly valid on its own -- what gets refused is
/// the one-pending-stage slot, already occupied by the first, per
/// `crate::store::Store::record_stage`'s own on-disk check. The script must
/// surface that refusal as its own non-zero exit and print the daemon's
/// explanation, never report success for a stage the daemon actually threw
/// away.
///
/// Mutation that breaks it: delete the script's own `sys.exit(0 if
/// doc.get("ok") else 1)` check at the end and merely echo the response —
/// the first assertion below (`!status.success()`) would then fail, because
/// the script would exit 0 regardless of what the daemon actually decided.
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

/// Property: a missing target binary is refused by the script itself,
/// before it ever opens a connection — a truncated/incomplete build must
/// never be streamed to the daemon just to be refused there instead, which
/// would burn one of `stage.sock`'s four concurrent-connection slots on a
/// request that was never going to succeed.
///
/// Mutation that breaks it: delete the script's own `for b in tunneld
/// tunel-cp tunel-resident; do ... done` existence check — the script would
/// then hand `tar` a nonexistent source path, `cp` would fail with its own
/// unrelated message, and this test's assertion on "run: cargo build" (the
/// specific remediation text the script prints) would no longer appear.
#[test]
fn tunel_stage_sh_refuses_locally_when_a_target_binary_is_missing() {
    let repo_dir = tempfile::tempdir().unwrap();
    build_fake_repo(repo_dir.path());
    // Remove one of the three required binaries after an otherwise complete
    // build.
    std::fs::remove_file(repo_dir.path().join("target/release/tunel-cp")).unwrap();

    // No daemon is spawned at all: a correct script must never try to reach
    // one when a local precondition already failed. Pointed at a socket path
    // that cannot possibly exist, so any connection attempt fails loudly
    // rather than by coincidence succeeding against something else.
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

/// Runs `tunel-stage.sh --cancel <request_id>` against `stage_socket`.
fn run_cancel_script(stage_socket: &Path, request_id: &str) -> std::process::Output {
    let script = repo_root().join("scripts/tunel-stage.sh");
    let mut cmd = Command::new("bash");
    cmd.arg(&script)
        .arg("--cancel")
        .arg(request_id)
        .env("STAGE_SOCKET", stage_socket);
    run_with_timeout(cmd, "tunel-stage.sh --cancel", "killed")
}

/// Property: **`--cancel` is the escape hatch for a stage whose ack this
/// script itself never saw** -- without it, the one-pending-stage slot has
/// no supported way to be freed short of restarting the daemon or waiting
/// out its 15-minute expiry, exactly the situation an `-t` timeout too short
/// to see a real (if slow) ack produces. Proven end to end: stage once
/// (occupying the slot), confirm a second stage is refused, cancel with the
/// `request_id` the first ack printed, then confirm a third stage succeeds
/// -- the slot is actually free again, not merely reported as such.
///
/// Mutation that breaks it: delete the `--cancel` branch from
/// `tunel-stage.sh` entirely (falling through to the ordinary `stage` path
/// with `"--cancel"` as its literal `SUMMARY` argument). Run: this test's
/// `cancel_output` no longer contains `"cleared"` at all -- instead it is a
/// second, redundant `stage` attempt, which the daemon refuses exactly as
/// the pending-slot test above already does, and the final "stage again"
/// assertion then fails because the slot was never actually freed.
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
    // stdout is the "-- staging N bytes..." progress line, then the ack --
    // the ack is the only line that is itself valid JSON.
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

/// Property: an empty `pwa/dist` is refused locally, before ever opening a
/// connection -- a directory that exists but holds nothing would otherwise
/// stage "successfully," with an ack naming only the three binaries and no
/// `pwa/` target at all, which looks like a clean deploy rather than the
/// partial one it actually is.
///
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
    // Empty the pwa/dist tree entirely, but leave the directory itself.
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

/// Runs `tunel-stage.sh` with `arg` as its only argument against a listening
/// socket, and reports whether anything connected to it.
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

/// `--help` was once staged as a real deploy card titled "--help": the first
/// argument is the card's summary, so an option the script does not know fell
/// through to it. Help prints the usage and stages nothing.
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

/// An unknown option is refused before anything is staged, rather than being
/// taken as the card's summary.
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

/// Property: an installed sandbox whose interface differs from the one the
/// staged `tunel-cp` reports is refused before anything is sent, naming the
/// desk command; the same tree with a matching sandbox stages. No daemon is
/// involved, so the refusal cannot be the daemon's.
///
/// Mutation: make the script's comparison always equal (or delete the check).
/// Run: the mismatch case no longer exits with the sandbox sentence.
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

// A host that preinstalls socat can hide this dependency. Keep these PATHs
// child-scoped so local diagnostics cannot depend on the host.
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
        let dir = tempfile::tempdir_in(Path::new("../../tmp")).unwrap();
        build_fake_repo(dir.path());
        let cp = dir.path().join("target/release/tunel-cp");
        std::fs::write(&cp, format!("#!/bin/sh\ncase \"$1\" in sandbox-interface) echo 1;; check-private-tmp) echo '{reason}' >&2; exit 97;; *) exit 91;; esac\n")).unwrap();
        let socket = Path::new("../../tmp")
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
