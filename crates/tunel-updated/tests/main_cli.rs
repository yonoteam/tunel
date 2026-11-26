//! Integration tests for the CLI in `main.rs`, run against the compiled
//! `tunel-updated` binary.
//!
//! **Every subprocess this file waits on goes through [`run_with_timeout`],
//! never a bare `Command::output()`.** A timing assertion made after
//! `Command::output()` returns cannot fire on a hang, because the hang blocks
//! `output()` itself. `cargo test` has no per-test timeout, so the test hangs
//! and the child process is left running. `run_with_timeout` kills the child
//! and panics when its deadline passes.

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

/// Enrolls a new candidate key by sending an `enroll` request over
/// `card_socket`, as a phone's `deploy_enroll` does, with blocking I/O because
/// this file runs no async runtime. Returns the 8-character hex fingerprint
/// the daemon reports.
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

    // The store is new and nothing is staged, so the daemon sends no initial
    // card and the first line is the fingerprint reply.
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

/// Property: `trust` and `list` succeed promptly while the daemon is running,
/// without hanging and without failing.
///
/// The built binary runs as the daemon (`run`, a child process) and as the
/// desk commands (`trust`, `list`, each run to completion while the daemon is
/// alive), so the test covers the binary and not only the library.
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

    // The regression this test covers: `trust` against a store the daemon
    // holds locked must succeed promptly instead of hanging. The 5 s bound is
    // well under `run_with_timeout`'s deadline, so a slow `trust` fails this
    // assertion before the child is killed.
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

    // `list` under the same conditions must show the key `trust` promoted.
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
    // `Store::promote_candidate` moves the key from `candidates/` to
    // `signers/`, so the trusted key is absent from the candidates section.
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

/// Property: `list` and `trust` work with **no** daemon running. This covers
/// the fallback that opens the store directly when no daemon accepts a
/// connection on `admin.sock` (`AdminOutcome::NotRunning`).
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
    assert!(list_text.contains("none")); // the new store has no signers

    let trust_output = run_trust(store_dir.path(), &admin_socket, "deadbeef");
    assert!(
        !trust_output.status.success(),
        "trusting a fingerprint with no filed candidate must fail, with or without a daemon"
    );
}

/// Property: with the daemon running and holding the store's lock, `trust`
/// fails and returns for every `admin.sock` state this test can create without
/// root: the socket removed, replaced by a plain file, or not connectable
/// (mode `000`). `run_with_timeout` turns a hang into a prompt test failure
/// instead of a stalled suite.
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

    // Row: the socket file is removed.
    std::fs::remove_file(&admin_socket).unwrap();
    let out = run_trust(store_dir.path(), &admin_socket, "deadbeef");
    assert!(
        !out.status.success(),
        "trust with the socket unlinked (daemon still holding the lock) must fail, not hang \
         or fabricate success: stdout={:?}",
        String::from_utf8_lossy(&out.stdout)
    );

    // Row: a plain file at the socket path.
    std::fs::write(&admin_socket, b"not a socket").unwrap();
    let out = run_trust(store_dir.path(), &admin_socket, "deadbeef");
    assert!(
        !out.status.success(),
        "trust with a plain file where the socket should be must fail, not hang: stdout={:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    std::fs::remove_file(&admin_socket).ok();

    // Row: a bound socket with mode `000`, so `connect()` fails with
    // `EACCES`.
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

/// Property: a second `tunel-updated run` against the same store exits
/// non-zero and names the lock conflict instead of blocking.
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

    // The second daemon uses different socket paths, so the conflict is on
    // the store's lock and not on a socket bind.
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
/// Mutation: give `--operator` a default. The daemon starts, and the
/// subprocess is killed at the timeout instead of exiting at once.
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
/// Mutation: skip `Operator::parse` in `main`. The daemon starts.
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
