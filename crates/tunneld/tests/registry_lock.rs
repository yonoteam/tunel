//! The cross-process lock under `tunneld`'s device registry.
//!
//! Single-process concurrency proves nothing about this file. The registry is
//! written by the daemon *and* by `tunneld issue-token` / `tunneld pair`,
//! which are separate processes with no shared mutex between them; a test that
//! cannot see across processes is green while the defect is live. So the
//! writers here are real `tunneld` binaries, spawned against the same
//! registry path, and the assertion is about what the file holds afterwards.
//!
//! Two failures are being pinned, and they are different failures. A *lost
//! update* — two processes reading the same bytes and each renaming its own
//! whole-file rewrite over the other's — costs an enrolment, a push
//! subscription or a token. A *resurrection* is worse: an interleaving where a
//! writer that read before a redeem writes after it puts a single-use
//! enrollment token back into the file, and that token still enrols a device
//! with full watch and stop rights over every resident.

use std::process::Command;
use tunneld::registry::Registry;

/// How many `issue-token` processes race the in-process redeem. Enough that
/// the interleaving the defect needs is hit within a handful of runs, few
/// enough that the test stays a second or so on a loaded machine.
const WRITERS: usize = 8;

/// A minimal, syntactically complete `tunneld.toml` naming `reg` as the
/// registry. Every top-level key goes above the `[wg]` table: below it, TOML
/// reads `registry_path` as `wg.registry_path` and the config fails to load.
///
/// The files these paths name are not created. `issue-token` loads the config
/// and opens the registry; it touches none of the rest.
fn write_minimal_config(dir: &std::path::Path, reg: &std::path::Path) -> std::path::PathBuf {
    let toml = format!(
        r#"
listen = "127.0.0.1:0"
unix_socket = "{unix_socket}"
keys_path = "{keys_path}"
registry_path = "{registry_path}"
vapid_key_path = "{vapid_key_path}"
ca_cert_path = "{ca_cert_path}"
ws_url_hint = "wss://127.0.0.1/ws"
http_listen = "127.0.0.1:0"
tls_cert_path = "{tls_cert_path}"
tls_key_path = "{tls_key_path}"
https_listen = "127.0.0.1:0"
pwa_dir = "{pwa_dir}"

[wg]
server_pub = "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA=="
endpoint = "127.0.0.1:51820"
"#,
        unix_socket = dir.join("cp.sock").display(),
        keys_path = dir.join("keys.json").display(),
        registry_path = reg.display(),
        vapid_key_path = dir.join("vapid.pem").display(),
        ca_cert_path = dir.join("ca.pem").display(),
        tls_cert_path = dir.join("tls.crt").display(),
        tls_key_path = dir.join("tls.key").display(),
        pwa_dir = dir.join("pwa").display(),
    );
    let path = dir.join("tunneld.toml");
    std::fs::write(&path, toml).unwrap();
    path
}

/// Mutation that must fail this test: drop the `FileLock` field from
/// `Registry` (or take the lock after the read rather than before it) and the
/// `issue-token` writers go back to read-modify-rename over each other.
#[test]
fn a_redeemed_token_cannot_be_resurrected_by_a_concurrent_issue_token() {
    let dir = tempfile::tempdir().unwrap();
    let reg = dir.path().join("registry.json");
    let cfg = write_minimal_config(dir.path(), &reg);
    let bin = env!("CARGO_BIN_EXE_tunneld");

    let token = {
        let mut r = Registry::load_or_create(&reg).unwrap();
        r.issue_token(60_000).unwrap()
    };

    let mut children: Vec<_> = (0..WRITERS)
        .map(|_| {
            Command::new(bin)
                .args(["issue-token", "--config"])
                .arg(&cfg)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    {
        let mut r = Registry::load_or_create(&reg).unwrap();
        r.redeem_token(&token).unwrap();
    }
    for c in &mut children {
        assert!(c.wait().unwrap().success(), "an issue-token process failed");
    }

    let mut r = Registry::load_or_create(&reg).unwrap();
    assert!(
        r.redeem_token(&token).is_err(),
        "the redeemed token came back"
    );
    // One redeem removed the first token; every writer that exited zero added
    // one. Anything below `WRITERS` is a write that reported success and was
    // then renamed away by another process.
    assert_eq!(r.token_count(), WRITERS, "an issue-token's write was lost");
}

/// The lock file must never be left owned by root.
///
/// `install.sh` runs `tunneld pair` as root against a registry the daemon's
/// own account owns, and `load_or_create` creates the lock file if it is
/// missing. Created by root and left there, it is a 0600 root:root file the
/// daemon can never open again — every later pairing, push subscription and
/// notification choice then fails on a lock it cannot take, with the registry
/// itself perfectly readable beside it. `save` already hands the data file
/// back to its owner for exactly this reason; the lock needs the same rule.
///
/// Root-only, and it says so when it skips: handing a file to a uid that is
/// not yours is the one thing the ordinary account cannot do, and a test that
/// silently reported success without doing it would be reporting nothing.
#[test]
fn a_root_load_leaves_the_lock_file_owned_by_the_registrys_owner() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let dir = tempfile::tempdir().unwrap();
    let reg = dir.path().join("registry.json");
    let lock = dir.path().join("registry.json.lock");
    {
        let mut r = Registry::load_or_create(&reg).unwrap();
        r.issue_token(60_000).unwrap();
    }
    // `nobody` on Debian and Ubuntu; any uid that is not this process's will
    // do. The chown is also the capability probe — it is what root can do and
    // nobody else can.
    let (uid, gid) = (65534, 65534);
    if std::os::unix::fs::chown(&reg, Some(uid), Some(gid)).is_err() {
        eprintln!(
            "skipped: only root can hand a file to a foreign uid, and this test \
             has to reproduce a root-run `tunneld pair`"
        );
        return;
    }
    std::os::unix::fs::chown(&lock, Some(uid), Some(gid)).unwrap();

    {
        let mut r = Registry::load_or_create(&reg).unwrap();
        r.issue_token(60_000).unwrap();
    }

    let md = std::fs::metadata(&lock).unwrap();
    assert_eq!(
        (md.uid(), md.gid()),
        (uid, gid),
        "a root load left the lock file where the daemon cannot open it"
    );
    // Exactly 0600. "Writable by its owner" is satisfied by 0700 and by 0666
    // alike, and only one of those is what this file is created as.
    assert_eq!(md.permissions().mode() & 0o777, 0o600);
    let data = std::fs::metadata(&reg).unwrap();
    assert_eq!(
        (data.uid(), data.gid()),
        (uid, gid),
        "a root save left the registry where the daemon cannot write it"
    );
    assert_eq!(data.permissions().mode() & 0o777, 0o600);
}
