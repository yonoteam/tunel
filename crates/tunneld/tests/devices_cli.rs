//! Run the built desk commands against rendered config and a real registry. Stub `wg` to
//! avoid modifying a WireGuard interface. A test listener records desk-socket requests,
//! isolating the command protocol from daemon behavior. Registry reads and writes still use
//! `Registry` and its cross-process lock.

#[path = "common/install.rs"]
mod installer_fixture;

use proto::testing::{wait_past, PROCESS_START};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Render through the installer’s dry run. This fixture is local because integration
/// targets compile shared modules separately.
fn render_config(dir: &Path) {
    let dir = installer_fixture::relative(dir);
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let status = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("PREFIX", &dir)
        .env("SHARE_DIR", dir.join("share"))
        .env("UPDATER_STORE", dir.join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", installer_fixture::binaries())
        .env("SKIP_PWA_BUILD", "1")
        .status()
        .expect("run install.sh");
    assert!(status.success());
    // The dry run does not create the state directory required by the registry and sockets.
    std::fs::create_dir_all(dir.join("state")).unwrap();
}

/// Return a 64-character signing key whose first 16 characters are `head`, the fingerprint
/// displayed by the phone.
fn sign_pub(head: &str) -> String {
    assert_eq!(head.len(), 16);
    format!("{head}{}", "0".repeat(48))
}

/// Write existing registry records directly to isolate desk operations from token issuance
/// and the Noise handshake required by enrolment.
fn write_registry(path: &Path, devices: serde_json::Value) {
    std::fs::write(
        path,
        serde_json::to_string_pretty(&serde_json::json!({ "devices": devices, "tokens": [] }))
            .unwrap(),
    )
    .unwrap();
}

/// The stub records invocations and returns `table` verbatim for `show <iface>
/// allowed-ips`.
fn wg_stub(dir: &Path, table: &str) -> PathBuf {
    let log = dir.join("wg.log");
    let table_path = dir.join("allowed-ips.txt");
    std::fs::write(&table_path, table).unwrap();
    let stub = dir.join("wg-stub.sh");
    std::fs::write(
        &stub,
        format!(
            "#!/usr/bin/env bash\n\
             echo \"$*\" >> {log}\n\
             if [ \"$1\" = show ]; then cat {table}; fi\n\
             exit 0\n",
            log = log.display(),
            table = table_path.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    stub
}

fn wg_calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("wg.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The helper bounds the accept so a revoke that never dials fails instead of hanging
/// the test. Return the received request when the thread joins.
fn fake_admin_socket(path: &Path) -> std::thread::JoinHandle<Option<String>> {
    let path = installer_fixture::relative(path);
    assert!(path.is_relative(), "socket path must be relative: {path:?}");
    let listener = UnixListener::bind(&path).expect("bind the fake admin socket");
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let stream = wait_past(
            PROCESS_START,
            "the desk command to dial",
            || match listener.accept() {
                Ok((stream, _)) => Ok(Some(stream)),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                Err(e) => Err(e.to_string()),
            },
        );
        stream.set_nonblocking(false).ok()?;
        let mut line = String::new();
        BufReader::new(stream.try_clone().ok()?)
            .read_line(&mut line)
            .ok()?;
        let mut out = stream;
        writeln!(out, "{{\"ok\":true}}").ok()?;
        out.flush().ok()?;
        Some(line)
    })
}

fn run(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .args(args)
        .output()
        .expect("run tunneld")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// The device listing must include the full displayed fingerprint, last-seen time and
/// tunnel address, including missing values that require desk removal.
#[test]
fn devices_prints_a_row_per_enrolment_with_the_fingerprint_the_phone_shows() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let registry = dir.path().join("state/registry.json");
    write_registry(
        &registry,
        serde_json::json!([
            {
                "device_id": "dev-live",
                "name": "iphone",
                "noise_pub": "aa",
                "sign_pub": sign_pub("1111222233334444"),
                "enrolled_at": 1_756_000_000_000u64,
                "last_ip": "10.7.0.5",
                "last_seen_at": 1_757_000_000_000u64,
            },
            {
                "device_id": "dev-august",
                "name": "the dead one",
                "noise_pub": "bb",
                "sign_pub": sign_pub("aaaabbbbccccdddd"),
                "enrolled_at": 1_754_000_000_000u64,
            },
        ]),
    );

    let out = run(&[
        "devices".as_ref(),
        "--config".as_ref(),
        dir.path().join("tunneld.toml").as_ref(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = stdout_of(&out);

    // Check the exact UTC date, since malformed timestamp conversion can still produce
    // plausible date text.
    assert!(
        stdout.contains("1111222233334444  iphone  enrolled 2025-08-24 01:46 UTC  last seen 2025-09-04 15:33 UTC  tunnel 10.7.0.5"),
        "the live device's row is wrong: {stdout}"
    );
    // A never-seen record with no tunnel address requires desk removal. Both missing fields
    // must be explicit.
    assert!(
        stdout.contains("aaaabbbbccccdddd  the dead one  enrolled 2025-07-31 22:13 UTC  last seen never  tunnel unknown"),
        "the unseen device's row is wrong: {stdout}"
    );
}

#[test]
fn an_empty_registry_says_so_rather_than_printing_nothing() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let out = run(&[
        "devices".as_ref(),
        "--config".as_ref(),
        dir.path().join("tunneld.toml").as_ref(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout_of(&out).contains("no devices enrolled"),
        "silence is indistinguishable from a command that did not run: {}",
        stdout_of(&out)
    );
}

/// Desk revocation removes the live peer and config block, then the registry identity, then
/// asks the daemon to close the connection.
#[test]
fn a_desk_revoke_takes_the_peer_the_identity_and_the_connection() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let registry = dir.path().join("state/registry.json");
    write_registry(
        &registry,
        serde_json::json!([{
            "device_id": "dev-live",
            "name": "iphone",
            "noise_pub": "aa",
            "sign_pub": sign_pub("1111222233334444"),
            "enrolled_at": 1_756_000_000_000u64,
            "last_ip": "10.7.0.5",
            "last_seen_at": 1_757_000_000_000u64,
        }]),
    );
    let wg_conf = dir.path().join("wg0.conf");
    let conf_before = format!(
        "[Interface]\nAddress = 10.7.0.1/24\n{}{}",
        tunneld::wg_enroll::render_peer_block("PEERKEY=", 5, "10.7.0", "iphone", 1_700_000_000_000),
        tunneld::wg_enroll::render_peer_block("OTHER=", 6, "10.7.0", "laptop", 1_700_000_000_000),
    );
    std::fs::write(&wg_conf, &conf_before).unwrap();
    let stub = wg_stub(dir.path(), "PEERKEY=\t10.7.0.5/32\nOTHER=\t10.7.0.6/32\n");
    let admin = fake_admin_socket(&dir.path().join("state/admin.sock"));

    let out = run(&[
        "revoke".as_ref(),
        "--config".as_ref(),
        dir.path().join("tunneld.toml").as_ref(),
        "--wg-conf".as_ref(),
        wg_conf.as_ref(),
        "--wg-command".as_ref(),
        stub.as_ref(),
        "1111222233334444".as_ref(),
        "--yes".as_ref(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Resolve the key from `wg show`: live interface state determines which peer carries
    // traffic, even if the config differs.
    assert!(
        wg_calls(dir.path())
            .iter()
            .any(|c| c == "set wg0 peer PEERKEY= remove"),
        "the peer was never removed from the interface: {:?}",
        wg_calls(dir.path())
    );
    // Remove only the target config block so `wg-quick up` cannot restore the revoked peer.
    let conf_after = std::fs::read_to_string(&wg_conf).unwrap();
    assert!(
        !conf_after.contains("PEERKEY="),
        "the block survived: {conf_after}"
    );
    assert!(
        conf_after.contains("OTHER=") && conf_after.contains("[Interface]"),
        "the other peer went with it: {conf_after}"
    );
    let reg = tunneld::registry::Registry::load_or_create(&registry).unwrap();
    assert!(
        reg.device("dev-live").is_none(),
        "the enrolment is still in the registry"
    );
    let asked = admin.join().unwrap().expect("the desk socket was dialled");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(asked.trim()).unwrap(),
        serde_json::json!({ "revoked": "dev-live" }),
        "the daemon was told the wrong thing"
    );
}

/// A record with no saved tunnel address cannot be revoked from the phone. Desk removal
/// must delete its identity and name the peer-removal command the operator still needs to
/// run.
#[test]
fn a_record_with_no_tunnel_address_is_still_removed_and_says_what_is_left() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let registry = dir.path().join("state/registry.json");
    write_registry(
        &registry,
        serde_json::json!([{
            "device_id": "dev-august",
            "name": "the dead one",
            "noise_pub": "bb",
            "sign_pub": sign_pub("aaaabbbbccccdddd"),
            "enrolled_at": 1_754_000_000_000u64,
        }]),
    );
    let wg_conf = dir.path().join("wg0.conf");
    std::fs::write(&wg_conf, "[Interface]\nAddress = 10.7.0.1/24\n").unwrap();
    let stub = wg_stub(dir.path(), "");
    let admin = fake_admin_socket(&dir.path().join("state/admin.sock"));

    let out = run(&[
        "revoke".as_ref(),
        "--config".as_ref(),
        dir.path().join("tunneld.toml").as_ref(),
        "--wg-conf".as_ref(),
        wg_conf.as_ref(),
        "--wg-command".as_ref(),
        stub.as_ref(),
        "aaaabbbbccccdddd".as_ref(),
        "--yes".as_ref(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("tunnel unknown for this record"),
        "the operator was not told the tunnel half is theirs to finish: {stdout}"
    );
    assert!(
        stdout.contains("tunneld wg-revoke"),
        "the instruction must name the command that finishes it: {stdout}"
    );
    // Without a recorded address, do not guess which interface peer to remove.
    assert!(
        wg_calls(dir.path()).is_empty(),
        "a record with no address must not send this command hunting: {:?}",
        wg_calls(dir.path())
    );
    let reg = tunneld::registry::Registry::load_or_create(&registry).unwrap();
    assert!(
        reg.device("dev-august").is_none(),
        "the identity-only removal did not happen"
    );
    assert!(
        admin.join().unwrap().is_some(),
        "the daemon was not told to close the connection"
    );
}

/// An absent live peer already satisfies the peer-removal step. Continue with identity
/// removal and socket closure, or the registry row could never be cleared.
#[test]
fn a_peer_the_interface_no_longer_holds_does_not_stop_the_revoke() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let registry = dir.path().join("state/registry.json");
    write_registry(
        &registry,
        serde_json::json!([{
            "device_id": "dev-live",
            "name": "iphone",
            "noise_pub": "aa",
            "sign_pub": sign_pub("1111222233334444"),
            "enrolled_at": 1_756_000_000_000u64,
            "last_ip": "10.7.0.5",
            "last_seen_at": 1_757_000_000_000u64,
        }]),
    );
    let wg_conf = dir.path().join("wg0.conf");
    std::fs::write(&wg_conf, "[Interface]\nAddress = 10.7.0.1/24\n").unwrap();
    let stub = wg_stub(dir.path(), "OTHER=\t10.7.0.6/32\n");
    let admin = fake_admin_socket(&dir.path().join("state/admin.sock"));

    let out = run(&[
        "revoke".as_ref(),
        "--config".as_ref(),
        dir.path().join("tunneld.toml").as_ref(),
        "--wg-conf".as_ref(),
        wg_conf.as_ref(),
        "--wg-command".as_ref(),
        stub.as_ref(),
        "1111222233334444".as_ref(),
        "--yes".as_ref(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout_of(&out).contains("tunnel peer already absent"),
        "the absent peer was not reported as done: {}",
        stdout_of(&out)
    );
    assert!(
        !wg_calls(dir.path()).iter().any(|c| c.contains("remove")),
        "nothing may be removed when nothing holds the address: {:?}",
        wg_calls(dir.path())
    );
    let reg = tunneld::registry::Registry::load_or_create(&registry).unwrap();
    assert!(
        reg.device("dev-live").is_none(),
        "the revoke stopped at the peer step and left the row unclearable"
    );
    assert!(admin.join().unwrap().is_some(), "the daemon was not told");
}

/// The command requires the full fingerprint the operator compared, even when a prefix
/// uniquely identifies one record.
#[test]
fn a_prefix_of_a_fingerprint_is_not_a_match() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let registry = dir.path().join("state/registry.json");
    let devices = serde_json::json!([{
        "device_id": "dev-live",
        "name": "iphone",
        "noise_pub": "aa",
        "sign_pub": sign_pub("1111222233334444"),
        "enrolled_at": 1_756_000_000_000u64,
        "last_ip": "10.7.0.5",
        "last_seen_at": 1_757_000_000_000u64,
    }]);
    write_registry(&registry, devices);
    // Provide a real config and peer block so a fingerprint mistake cannot be masked by an
    // unrelated `/etc/wireguard/wg0.conf` read failure. With the comparison changed to
    // `starts_with`, this test was measured to pass until the fixture file was specified.
    let wg_conf = dir.path().join("wg0.conf");
    std::fs::write(
        &wg_conf,
        format!(
            "[Interface]\nAddress = 10.7.0.1/24\n{}",
            tunneld::wg_enroll::render_peer_block(
                "PEERKEY=",
                5,
                "10.7.0",
                "iphone",
                1_700_000_000_000
            )
        ),
    )
    .unwrap();
    let stub = wg_stub(dir.path(), "PEERKEY=\t10.7.0.5/32\n");
    let _admin = fake_admin_socket(&dir.path().join("state/admin.sock"));

    for given in ["11112222", "1111222233334444aaaa", "1111222233334445"] {
        let out = run(&[
            "revoke".as_ref(),
            "--config".as_ref(),
            dir.path().join("tunneld.toml").as_ref(),
            "--wg-conf".as_ref(),
            wg_conf.as_ref(),
            "--wg-command".as_ref(),
            stub.as_ref(),
            given.as_ref(),
            "--yes".as_ref(),
        ]);
        assert!(
            !out.status.success(),
            "`{given}` was accepted as a fingerprint"
        );
        let reg = tunneld::registry::Registry::load_or_create(&registry).unwrap();
        assert!(
            reg.device("dev-live").is_some(),
            "`{given}` revoked a device it does not name"
        );
    }
    assert!(
        wg_calls(dir.path()).iter().all(|c| !c.contains("remove")),
        "a refused fingerprint reached the interface: {:?}",
        wg_calls(dir.path())
    );
}

/// Resolve the requested IP through the live interface, then remove that peer by key from
/// the interface and config. This is the command named in the desk-only record
/// instructions.
#[test]
fn wg_revoke_by_ip_removes_the_peer_the_interface_names() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let wg_conf = dir.path().join("wg0.conf");
    std::fs::write(
        &wg_conf,
        format!(
            "[Interface]\nAddress = 10.7.0.1/24\n{}",
            tunneld::wg_enroll::render_peer_block(
                "PEERKEY=",
                5,
                "10.7.0",
                "iphone",
                1_700_000_000_000
            )
        ),
    )
    .unwrap();
    let stub = wg_stub(dir.path(), "PEERKEY=\t10.7.0.5/32\n");

    let out = run(&[
        "wg-revoke".as_ref(),
        "--config".as_ref(),
        dir.path().join("tunneld.toml").as_ref(),
        "--wg-conf".as_ref(),
        wg_conf.as_ref(),
        "--wg-command".as_ref(),
        stub.as_ref(),
        "--ip".as_ref(),
        "10.7.0.5".as_ref(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        wg_calls(dir.path())
            .iter()
            .any(|c| c == "set wg0 peer PEERKEY= remove"),
        "the address was never resolved to a key: {:?}",
        wg_calls(dir.path())
    );
    let after = std::fs::read_to_string(&wg_conf).unwrap();
    assert!(!after.contains("PEERKEY="), "the block survived: {after}");
    assert!(
        !after.contains("1700000000000"),
        "the enrolment date was orphaned above the next section: {after}"
    );
}
