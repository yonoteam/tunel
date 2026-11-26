//! These tests use real `tunneld issue-token` processes against one registry because
//! daemon and desk writers share no in-process mutex. Concurrent read-modify-rename
//! operations can lose enrolments, subscriptions or tokens. A stale writer can also
//! restore an already redeemed token, allowing another enrolment with watch and stop
//! authority. Check the resulting file for lost updates and restored tokens.

use std::process::Command;
use tunneld::registry::Registry;

/// The number of concurrent `issue-token` writers is sufficient to expose stale
/// whole-file writes within a handful of runs, while keeping runtime around a second on
/// a loaded machine.
const WRITERS: usize = 8;

/// Place top-level keys before `[wg]`, or TOML reads `registry_path` as `wg.registry_path`.
/// The helper writes only the config. The test creates the registry before spawning
/// writers, and `issue-token` opens no other configured path.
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

/// Removing `Registry`’s `FileLock` or acquiring it after the read permits concurrent
/// read-modify-rename operations to overwrite each other.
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
    // Every successful writer adds one token after the original token is redeemed. A count
    // below `WRITERS` exposes a write overwritten by another process.
    assert_eq!(r.token_count(), WRITERS, "an issue-token's write was lost");
}

/// Root desk commands can create a missing lock file through `load_or_create`. Preserve the
/// registry owner on that lock, or mode `0600` root ownership prevents the daemon from
/// pairing or updating push preferences despite access to the data file. Data replacement
/// needs the same rule. This test requires chown capability and reports a skip if it cannot
/// assign a foreign uid.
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
    // The uid and gid are `nobody` on Debian and Ubuntu. Assigning a foreign uid also
    // probes the capability required to reproduce a root desk command.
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
    // Check exact mode `0600`. Owner-write permission alone also accepts unintended execute
    // or world-write bits.
    assert_eq!(md.permissions().mode() & 0o777, 0o600);
    let data = std::fs::metadata(&reg).unwrap();
    assert_eq!(
        (data.uid(), data.gid()),
        (uid, gid),
        "a root save left the registry where the daemon cannot write it"
    );
    assert_eq!(data.permissions().mode() & 0o777, 0o600);
}
