//! The desk's three commands, driven as the operator drives them: the built
//! binary, a rendered config, a real registry file on disk.
//!
//! Two things are faked and nothing else. `wg` is a stub script — the same
//! seam `tunel-wg-helper`'s own protocol test uses, and for the same reason:
//! a WireGuard interface is not something a test may create. And the daemon's
//! desk socket is a listener the test binds itself, because what is being
//! checked is that this command *speaks* on it, not what the daemon does with
//! what it hears.
//!
//! Everything else is real. In particular the registry is read and written by
//! `tunneld`'s own `Registry`, under its own cross-process lock, so a test
//! that says a record went is saying the file the daemon reads no longer
//! holds it.

#[path = "common/install.rs"]
mod installer_fixture;

use proto::testing::{wait_past, PROCESS_START};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Renders a tunneld.toml into `dir` via the installer's dry run — the same
/// fixture `wg_enroll_cli.rs` uses, copied rather than imported because a
/// module shared between integration tests is a second compilation of it.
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
    // The installer's dry run writes no state directory; the sockets and the
    // registry all live in one, and every command below names it.
    std::fs::create_dir_all(dir.join("state")).unwrap();
}

/// A signing key of the right shape whose first 16 hex characters are
/// `head` — the fingerprint the phone would print for it.
fn sign_pub(head: &str) -> String {
    assert_eq!(head.len(), 16);
    format!("{head}{}", "0".repeat(48))
}

/// Writes a registry holding `devices`, in the on-disk shape `Registry`
/// reads. Written as JSON rather than through `enroll` because enrolment
/// needs a token and a Noise handshake, and what these tests are about is
/// what the desk does with a record that already exists.
fn write_registry(path: &Path, devices: serde_json::Value) {
    std::fs::write(
        path,
        serde_json::to_string_pretty(&serde_json::json!({ "devices": devices, "tokens": [] }))
            .unwrap(),
    )
    .unwrap();
}

/// A `wg` stub. Appends every invocation to `log`, and answers
/// `show <iface> allowed-ips` with `table` verbatim.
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

/// A stand-in for the running daemon's desk socket: takes one connection,
/// answers it, and hands the request line back on the join.
///
/// **Bounded**, because the interesting failure is a revoke that never dials
/// at all: a blocking accept would turn that into a test that hangs for ever
/// instead of one that says which assertion went.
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

/// `devices` prints one line per enrolment, keyed by the fingerprint the
/// operator reads off the phone — and it prints the two fields that decide
/// whether the phone could have done it instead, even when they say nothing.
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

    // The live row: a readable date, the tunnel address, and the fingerprint
    // whole. The date is asserted exactly — a stamp nobody checks is a stamp
    // that can be a year out and still look like a date.
    assert!(
        stdout.contains("1111222233334444  iphone  enrolled 2025-08-24 01:46 UTC  last seen 2025-09-04 15:33 UTC  tunnel 10.7.0.5"),
        "the live device's row is wrong: {stdout}"
    );
    // The dead August record: never seen, no tunnel. Both said out loud,
    // because together they are why the phone sends this row to the desk.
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

/// The whole desk revoke, in order: the peer leaves the interface and the
/// config file, the identity leaves the registry, and the running daemon is
/// told to hang up on it.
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

    // The interface. The key came from `wg show`, not from the config file:
    // the file is what the server intends and the interface is what carries
    // traffic.
    assert!(
        wg_calls(dir.path())
            .iter()
            .any(|c| c == "set wg0 peer PEERKEY= remove"),
        "the peer was never removed from the interface: {:?}",
        wg_calls(dir.path())
    );
    // The file, so it does not come back on the next `wg-quick up` — and only
    // this peer's block.
    let conf_after = std::fs::read_to_string(&wg_conf).unwrap();
    assert!(
        !conf_after.contains("PEERKEY="),
        "the block survived: {conf_after}"
    );
    assert!(
        conf_after.contains("OTHER=") && conf_after.contains("[Interface]"),
        "the other peer went with it: {conf_after}"
    );
    // The identity, read back through the daemon's own reader.
    let reg = tunneld::registry::Registry::load_or_create(&registry).unwrap();
    assert!(
        reg.device("dev-live").is_none(),
        "the enrolment is still in the registry"
    );
    // The connection.
    let asked = admin.join().unwrap().expect("the desk socket was dialled");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(asked.trim()).unwrap(),
        serde_json::json!({ "revoked": "dev-live" }),
        "the daemon was told the wrong thing"
    );
}

/// The dead August enrolment: a record that has never been seen since the
/// tunnel address was recorded. The phone refuses this one and sends the
/// operator here, so here it has to finish — with the peer named as the
/// operator's own next step.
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
    // Nothing was touched on the interface: this record names no address, so
    // there is nothing here to guess at.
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

/// A record whose address the live interface no longer holds. The peer step
/// is already true — an earlier revoke or a `wg-revoke` did it — so the desk
/// carries on, exactly as a phone revoke does. Otherwise there would be a row
/// nothing could ever clear.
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
    // The interface holds somebody else entirely; nothing answers for .5.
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

/// The fingerprint is compared whole. A prefix that identifies exactly one
/// record is still refused: what the operator compared by eye is the whole
/// string, and a search that succeeds on part of it is a different act.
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
    // A real config file and a real peer block, so that a refusal here is the
    // fingerprint being refused and nothing else. Left at its default this
    // command reads /etc/wireguard/wg0.conf, which fails for its own reasons
    // and would let a prefix match pass this test unnoticed — measured, not
    // supposed: with the exact comparison replaced by `starts_with`, this test
    // still passed until the file was named.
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

/// `wg-revoke` names a peer by key and takes it off both the interface and
/// the file — the half of `wg-enroll` that was missing, and the command the
/// dead-record instruction points the operator at.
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
