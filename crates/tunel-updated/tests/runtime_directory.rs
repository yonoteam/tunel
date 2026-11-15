//! Proves, against the real compiled binary, that `tunel-updated` leaves a
//! systemd-created `RuntimeDirectory` traversable after a real start —
//! rather than a unit-file text check (which cannot see what the running
//! daemon actually does to the directory's mode; see `crates/tunneld/tests/
//! install_dryrun.rs`'s own comment on why it stopped trying to pin this
//! property from the unit's text alone).
//!
//! `deploy/tunel-updated.service` leaves `RuntimeDirectory=tunel-updated` at
//! systemd's own default (`0755`), on purpose: `tunneld` (as the `tunneld`
//! user) must traverse in to reach `card.sock`, and the operator (and every
//! resident) must traverse in to reach `stage.sock`. systemd creates that
//! directory *before* this binary ever runs. The property this file pins is
//! that `bind_narrowed` (`src/main.rs`) — which re-chmods every socket's
//! parent directory on every bind, to close a real forge-the-desk-ceremony
//! gap a wide-open directory once allowed — narrows only the WRITE bit, and
//! leaves the READ/EXECUTE bits a systemd-created `0755` directory already
//! carries untouched, so the two traversals above keep working.
//!
//! `Daemon`/`wait_for_sockets`/`spawn_daemon` come from the per-helper module
//! in `tests/common`, declared explicitly by each compiled test target that
//! uses it.

use std::os::unix::fs::PermissionsExt as _;

#[path = "common/daemon.rs"]
mod daemon;
use daemon::{spawn_daemon, wait_for_sockets};

/// **The property this test exists to pin, proven end to end.** A directory
/// pre-created at `0755` — exactly what systemd's own `RuntimeDirectory=`
/// produces before this unit's `ExecStart` ever runs, and what `deploy/
/// tunel-updated.service` deliberately leaves at its default rather than
/// overriding — must still be `0755` (not narrowed to `0700`) once the real
/// daemon has started and bound all three sockets inside it.
///
/// Mutation: change `bind_narrowed`'s two `0o755` literals back to `0o700`.
/// Run: this test's directory-mode assertion fails (`left: 448 (0700),
/// right: 493 (0755)`), which is exactly the dead-channel-at-the-desk defect
/// this test exists to catch before it reaches a real install.
#[test]
fn daemon_leaves_a_systemd_created_runtime_directory_traversable_after_a_real_start() {
    let store_dir = tempfile::tempdir().unwrap();
    let run_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();

    // `tempfile::tempdir()` creates its directory at 0700 by default --
    // narrowed here to exactly what systemd's RuntimeDirectory= actually
    // produces (0755), so this test starts from the real precondition
    // rather than from tempfile's own unrelated default.
    std::fs::set_permissions(run_dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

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

    wait_for_sockets(&mut daemon, &[&admin_socket, &card_socket, &stage_socket]);

    let dir_mode = std::fs::metadata(run_dir.path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        dir_mode, 0o755,
        "the daemon must leave a systemd-created 0755 runtime directory traversable -- a real \
         start narrowed it to {dir_mode:#o} instead, which is the exact defect that leaves \
         tunneld unable to reach card.sock and the operator unable to reach stage.sock"
    );

    // The per-socket modes are what actually gate each channel; confirmed
    // alongside the directory mode so a future change cannot "fix" one by
    // breaking the other.
    for (path, expected, name) in [
        (&card_socket, 0o660, "card.sock"),
        (&stage_socket, 0o660, "stage.sock"),
        (&admin_socket, 0o600, "admin.sock"),
    ] {
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, expected,
            "{name} mode: {mode:#o}, expected {expected:#o}"
        );
    }
}
