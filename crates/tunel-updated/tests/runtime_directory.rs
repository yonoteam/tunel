//! The compiled daemon must preserve traversal of a systemd-created
//! `RuntimeDirectory` after binding its sockets. A unit-file text check
//! cannot detect changes the daemon makes to the directory mode at runtime.
//! See `crates/tunneld/tests/install_dryrun.rs` for the unit-text check's
//! limitation.
//!
//! The unit leaves `RuntimeDirectory=tunel-updated` at systemd's default mode
//! `0755`. The `tunneld` user needs traversal to reach `card.sock`, and the
//! operator and residents need it to reach `stage.sock`. The `bind_narrowed`
//! function in `src/main.rs` removes group and other write access to prevent
//! a caller from unlinking and rebinding `admin.sock` to fabricate a successful
//! signer-pinning response. It preserves read and execute access on a
//! directory already at `0755`. Socket modes restrict each channel.

use std::os::unix::fs::PermissionsExt as _;

#[path = "common/daemon.rs"]
mod daemon;
use daemon::{spawn_daemon, wait_for_sockets};

/// A mode of `0700` would prevent both the tunnel daemon and the operator
/// from reaching their sockets. Observed mutation: changing the two `0o755`
/// literals in `bind_narrowed` to `0o700` failed the directory-mode assertion
/// with actual `448` and expected `493`.
#[test]
fn daemon_leaves_a_systemd_created_runtime_directory_traversable_after_a_real_start() {
    let store_dir = tempfile::tempdir().unwrap();
    let run_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();

    // The temporary directory starts at `0700`. Set it to systemd's
    // `RuntimeDirectory` default, `0755`, before starting the daemon.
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

    // Preserving directory traversal must not relax the per-socket access
    // restrictions.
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
