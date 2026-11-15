//! Integration tests for `main.rs`'s CLI, driven against the real compiled
//! `tunel-updated` binary. `main.rs` had no test coverage of its own before
//! this file.
//!
//! **Every subprocess this file waits on goes through [`run_with_timeout`],
//! never a bare `Command::output()`.** A first draft of this file computed
//! its own timing assertion *after* `Command::output()` had already
//! returned — which meant that assertion was unreachable in exactly the
//! case it was meant to guard: a genuine hang blocks `output()` itself, so
//! `cargo test` (which has no per-test timeout of its own) simply hangs too,
//! never reaching the assertion, and the process leaks. `run_with_timeout`
//! bounds every subprocess this file spawns and waits on with a real
//! deadline, killing it and panicking loudly if it is exceeded.

use proto::testing::WAIT;
use std::io::{BufRead as _, Write as _};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[path = "common/daemon.rs"]
mod daemon;
use daemon::{bin_path, spawn_daemon, wait_for_sockets};

#[path = "common/run.rs"]
mod run;
use run::run_with_timeout;

fn run_trust(store_dir: &Path, admin_socket: &Path, fingerprint: &str) -> std::process::Output {
    let mut cmd = Command::new(bin_path());
    cmd.arg("--store")
        .arg(store_dir)
        .arg("--admin-socket")
        .arg(admin_socket)
        .arg("trust")
        .arg(fingerprint);
    run_with_timeout(
        cmd,
        "`trust`",
        "a subprocess that hangs this long indicates the CLI blocked on the store's own lock instead of returning promptly or refusing legibly; the process has been killed",
    )
}

fn run_list(store_dir: &Path, admin_socket: &Path) -> std::process::Output {
    let mut cmd = Command::new(bin_path());
    cmd.arg("--store")
        .arg(store_dir)
        .arg("--admin-socket")
        .arg(admin_socket)
        .arg("list");
    run_with_timeout(
        cmd,
        "`list`",
        "a subprocess that hangs this long indicates the CLI blocked on the store's own lock instead of returning promptly or refusing legibly; the process has been killed",
    )
}

/// Connects to `card_socket` and enrolls a fresh candidate key the way a
/// phone would (a real `deploy_enroll` frame over a real connection),
/// blocking (this test drives no async runtime of its own). Returns the
/// 8-character fingerprint the daemon reports.
fn enroll_over_card_sock(card_socket: &Path) -> String {
    use ed25519_dalek::SigningKey;

    let stream = std::os::unix::net::UnixStream::connect(card_socket)
        .expect("connect to the running daemon's card.sock");
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = std::io::BufReader::new(stream);

    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let deploy_pub = hex::encode(key.verifying_key().as_bytes());
    let req = serde_json::json!({
        "op": "enroll",
        "device_id": "test-phone",
        "deploy_pub": deploy_pub,
        "nonce": "n1",
    });
    let mut line = req.to_string();
    line.push('\n');
    writer.write_all(line.as_bytes()).unwrap();

    // Nothing is pending yet at this point (this is the very first thing
    // done against a freshly provisioned store), so the very first line
    // back is the Fingerprint reply itself -- no initial Card to drain.
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .expect("read the fingerprint reply");
    let value: serde_json::Value =
        serde_json::from_str(resp_line.trim()).expect("fingerprint reply is valid JSON");
    assert_eq!(
        value["op"], "fingerprint",
        "expected a Fingerprint reply: {value}"
    );
    value["fingerprint"]
        .as_str()
        .expect("fingerprint field is a string")
        .to_string()
}

/// **The required deliverable**: `trust` (and `list`) must succeed, promptly,
/// while the daemon is running -- not hang, and not silently fail closed.
///
/// Drives the real built binary as both the daemon (`run`, spawned as a
/// child process) and the desk commands (`trust`, `list`, run to completion
/// while that child is still alive) — proving the fix end to end rather
/// than only at the library level.
#[test]
fn trust_and_list_succeed_while_the_daemon_is_running() {
    let store_dir = tempfile::tempdir().unwrap();
    let run_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();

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

    wait_for_sockets(&mut daemon, &[&admin_socket, &card_socket]);

    let fingerprint = enroll_over_card_sock(&card_socket);

    // THE regression this test exists to close: `trust`, run against a
    // store the daemon has locked open, must complete promptly with a
    // clear success -- not hang. Bounded well under `run_with_timeout`'s
    // own kill-and-panic fallback so a real hang fails loudly rather than
    // stalling the whole suite.
    let start = Instant::now();
    let trust_output = run_trust(store_dir.path(), &admin_socket, &fingerprint);
    let trust_elapsed = start.elapsed();
    assert!(
        trust_elapsed < Duration::from_secs(5),
        "`trust` took {trust_elapsed:?} while the daemon was running -- it must never block \
         on the store's own lock (see crate::admin's module doc)"
    );
    assert!(
        trust_output.status.success(),
        "`trust` failed while the daemon was running: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&trust_output.stdout),
        String::from_utf8_lossy(&trust_output.stderr)
    );
    let trust_stdout = String::from_utf8_lossy(&trust_output.stdout);
    assert!(
        trust_stdout.contains("promoted") && trust_stdout.contains(&fingerprint),
        "expected a promotion confirmation naming {fingerprint}, got {trust_stdout:?}"
    );

    // `list`, same conditions, must also succeed and reflect what `trust`
    // just did.
    let list_output = run_list(store_dir.path(), &admin_socket);
    assert!(
        list_output.status.success(),
        "`list` failed while the daemon was running: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&list_output.stdout),
        String::from_utf8_lossy(&list_output.stderr)
    );
    let list_text = String::from_utf8_lossy(&list_output.stdout);
    assert!(
        list_text.contains(&fingerprint),
        "`list` should show the newly pinned signer {fingerprint}: {list_text}"
    );
    // `promote_candidate` MOVES the key from `candidates/` to `signers/`
    // (`Store::promote_candidate`'s own doc comment), so it should no
    // longer appear in the candidates section at all once trusted.
    let candidates_section = list_text
        .split("candidates awaiting `trust`:")
        .nth(1)
        .and_then(|rest| rest.split("pending stage:").next())
        .unwrap_or_default();
    assert!(
        !candidates_section.contains(&fingerprint),
        "the candidate should have moved out of the candidate list once trusted: {list_text}"
    );
}

/// Property: `list` and `trust` against a store with **no** daemon running
/// at all still work — the direct-`Store::open` fallback path, which must
/// not regress as the daemon-first routing above it changes.
#[test]
fn list_and_trust_work_with_no_daemon_running() {
    let store_dir = tempfile::tempdir().unwrap();
    let admin_socket = store_dir.path().join("nonexistent-admin.sock");

    let list_output = run_list(store_dir.path(), &admin_socket);
    assert!(
        list_output.status.success(),
        "`list` with no daemon running should still succeed: stderr={:?}",
        String::from_utf8_lossy(&list_output.stderr)
    );
    let list_text = String::from_utf8_lossy(&list_output.stdout);
    assert!(list_text.contains("pinned signers:"));
    assert!(list_text.contains("none")); // an empty, freshly-provisioned store

    let trust_output = run_trust(store_dir.path(), &admin_socket, "deadbeef");
    assert!(
        !trust_output.status.success(),
        "trusting a fingerprint with no filed candidate must fail, with or without a daemon"
    );
}

/// Every way `admin.sock` can fail to be a live, answering listener, with
/// the daemon running and holding the store's lock (all rows this test can
/// drive without real root), must still leave `trust`/`list` bounded --
/// never an unbounded hang. `run_with_timeout`
/// is what turns "hangs forever" into "this test fails, loudly, promptly"
/// rather than stalling the whole suite the way a first attempt at this
/// exact scenario once did (documented in the task report).
#[test]
fn trust_never_hangs_regardless_of_what_is_at_the_admin_socket_path() {
    let store_dir = tempfile::tempdir().unwrap();
    let run_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();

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
    wait_for_sockets(&mut daemon, &[&admin_socket, &card_socket]);

    // Row: socket unlinked entirely.
    std::fs::remove_file(&admin_socket).unwrap();
    let out = run_trust(store_dir.path(), &admin_socket, "deadbeef");
    assert!(
        !out.status.success(),
        "trust with the socket unlinked (daemon still holding the lock) must fail, not hang \
         or fabricate success: stdout={:?}",
        String::from_utf8_lossy(&out.stdout)
    );

    // Row: socket replaced by a plain file.
    std::fs::write(&admin_socket, b"not a socket").unwrap();
    let out = run_trust(store_dir.path(), &admin_socket, "deadbeef");
    assert!(
        !out.status.success(),
        "trust with a plain file where the socket should be must fail, not hang: stdout={:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    std::fs::remove_file(&admin_socket).ok();

    // Row: a real socket that exists but is unreadable/unwritable
    // (`chmod 000`) -- connect() itself fails with EACCES.
    let listener = std::os::unix::net::UnixListener::bind(&admin_socket).unwrap();
    std::fs::set_permissions(
        &admin_socket,
        std::os::unix::fs::PermissionsExt::from_mode(0o000),
    )
    .unwrap();
    let out = run_trust(store_dir.path(), &admin_socket, "deadbeef");
    drop(listener);
    std::fs::set_permissions(
        &admin_socket,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .ok();
    assert!(
        !out.status.success(),
        "trust against a chmod-000 socket must fail, not hang: stdout={:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// A second `tunel-updated run` against the same store must report the
/// conflict and exit, not block silently forever.
#[test]
fn a_second_run_against_the_same_store_reports_the_conflict_instead_of_hanging() {
    let store_dir = tempfile::tempdir().unwrap();
    let run_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();

    let card_socket = run_dir.path().join("card.sock");
    let stage_socket = run_dir.path().join("stage.sock");
    let admin_socket = run_dir.path().join("admin.sock");

    let mut first = spawn_daemon(
        store_dir.path(),
        &card_socket,
        &stage_socket,
        &admin_socket,
        bin_dir.path(),
        pwa_dir.path(),
    );
    wait_for_sockets(&mut first, &[&admin_socket]);

    // A second daemon, same store, different sockets (so it is the store's
    // own lock being contended, not a socket bind collision).
    let run_dir2 = tempfile::tempdir().unwrap();
    let card_socket2 = run_dir2.path().join("card.sock");
    let stage_socket2 = run_dir2.path().join("stage.sock");
    let admin_socket2 = run_dir2.path().join("admin.sock");

    let mut cmd = Command::new(bin_path());
    cmd.arg("--store")
        .arg(store_dir.path())
        .arg("--admin-socket")
        .arg(&admin_socket2)
        .arg("run")
        .arg("--operator")
        .arg("alice")
        .arg("--card-socket")
        .arg(&card_socket2)
        .arg("--stage-socket")
        .arg(&stage_socket2)
        .arg("--bin-dir")
        .arg(bin_dir.path())
        .arg("--pwa-dir")
        .arg(pwa_dir.path());
    let output = run_with_timeout(
        cmd,
        "the second `tunel-updated run`",
        "a subprocess that hangs this long indicates the CLI blocked on the store's own lock instead of returning promptly or refusing legibly; the process has been killed",
    );
    assert!(
        !output.status.success(),
        "a second `run` against a store the first already holds the lock on must exit \
         non-zero, not hang or fabricate success"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.to_lowercase().contains("lock") || stderr.to_lowercase().contains("already"),
        "expected a message naming the conflict, got: {stderr:?}"
    );
}

/// Property: `run` without `--operator` exits non-zero and names the flag.
///
/// Mutation: give `--operator` a default. Run: the daemon starts and the
/// subprocess is killed by the timeout instead of exiting at once.
#[test]
fn run_requires_operator() {
    let mut cmd = Command::new(bin_path());
    cmd.arg("run");
    let output = run_with_timeout(cmd, "`run` without --operator", "it should refuse at once");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--operator"));
}

/// Property: a bad account is refused at startup with the updater's own
/// message naming `--operator`, never a clap "unexpected argument".
///
/// Mutation: skip `Operator::parse` in `main`. Run: the daemon starts.
#[test]
fn run_refuses_a_bad_operator() {
    for bad in ["root", "a b"] {
        let mut cmd = Command::new(bin_path());
        cmd.arg("run").arg("--operator").arg(bad);
        let output = run_with_timeout(cmd, "`run` with a bad operator", "it should refuse at once");
        assert!(!output.status.success(), "{bad:?} must be refused");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--operator") && stderr.contains("not a valid account"),
            "{bad:?}: {stderr}"
        );
        assert!(!stderr.contains("unexpected argument"), "{stderr}");
    }
}
