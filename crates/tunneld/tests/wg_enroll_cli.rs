#[path = "common/install.rs"]
mod installer_fixture;

use std::process::Command;

/// Renders a tunneld.toml into `dir` via the installer's dry run.
fn render_config(dir: &std::path::Path) {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let status = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("PREFIX", dir)
        .env("SHARE_DIR", dir.join("share"))
        .env("UPDATER_STORE", dir.join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", installer_fixture::binaries())
        .env("SKIP_PWA_BUILD", "1")
        .status()
        .expect("run install.sh");
    assert!(status.success());
}

/// Renders a real tunneld.toml via the installer's dry-run, then runs
/// `wg-enroll --dry-run` against a wg0.conf that already holds the server (.1)
/// and one peer (.2): the next address must be .3, the client config must be
/// printed, and the on-disk wg0.conf must be left untouched.
#[test]
fn wg_enroll_dry_run_allocates_next_ip_and_prints_client_config() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());

    let wg_conf = dir.path().join("wg0.conf");
    std::fs::write(
        &wg_conf,
        "[Interface]\nAddress = 10.7.0.1/24\n[Peer]\nAllowedIPs = 10.7.0.2/32\n",
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .arg("wg-enroll")
        .arg("--config")
        .arg(dir.path().join("tunneld.toml"))
        .arg("--wg-conf")
        .arg(&wg_conf)
        .args(["--label", "iphone", "--dry-run"])
        .output()
        .expect("run wg-enroll");
    assert!(
        out.status.success(),
        "wg-enroll failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("[Interface]"),
        "client config missing: {stdout}"
    );
    assert!(
        stdout.contains("Address = 10.7.0.3/32"),
        "wrong next ip: {stdout}"
    );
    assert!(
        stdout.contains("Endpoint = vpn.example.com:51820"),
        "endpoint missing: {stdout}"
    );

    // dry-run must not touch wg0.conf
    let after = std::fs::read_to_string(&wg_conf).unwrap();
    assert!(
        !after.contains("10.7.0.3"),
        "dry-run wrote to wg0.conf: {after}"
    );
}

/// A real (non-dry-run) enroll into a wg0.conf that has no `[Interface]`
/// section must be refused before anything is written. Appending a `[Peer]`
/// block to such a file yields a config `wg-quick` cannot bring up, and
/// `install.sh` only writes the `[Interface]` block when wg0.conf is absent —
/// so it would never be repaired.
#[test]
fn wg_enroll_refuses_a_conf_without_an_interface_section() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());

    let wg_conf = dir.path().join("wg0.conf");
    let before = "# left over from a previous attempt\n[Peer]\nAllowedIPs = 10.7.0.2/32\n";
    std::fs::write(&wg_conf, before).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .arg("wg-enroll")
        .arg("--config")
        .arg(dir.path().join("tunneld.toml"))
        .arg("--wg-conf")
        .arg(&wg_conf)
        .args(["--label", "iphone"])
        .output()
        .expect("run wg-enroll");
    assert!(
        !out.status.success(),
        "wg-enroll must refuse a conf with no [Interface] section"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[Interface]") && stderr.contains("install.sh"),
        "the error must name the missing section and point at the installer: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&wg_conf).unwrap(),
        before,
        "the refused enroll must leave wg0.conf untouched"
    );
}

/// Failing to spawn `wg` at all (wireguard-tools not installed) must roll the
/// appended peer block back exactly like a non-zero `wg set` exit does: the
/// peer's private key is only ever printed *after* the interface is
/// programmed, so a block left behind would burn that tunnel address on a
/// keypair nobody holds.
#[test]
fn wg_enroll_rolls_back_the_append_when_wg_cannot_be_spawned() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    // An empty dir as the whole PATH: `wg` cannot be found, so spawning it
    // fails before it can exit non-zero.
    let empty_path = dir.path().join("no-bins");
    std::fs::create_dir_all(&empty_path).unwrap();

    let wg_conf = dir.path().join("wg0.conf");
    let before = "[Interface]\nAddress = 10.7.0.1/24\nListenPort = 51820\n";
    std::fs::write(&wg_conf, before).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .arg("wg-enroll")
        .arg("--config")
        .arg(dir.path().join("tunneld.toml"))
        .arg("--wg-conf")
        .arg(&wg_conf)
        .args(["--label", "iphone"])
        .env("PATH", &empty_path)
        .output()
        .expect("run wg-enroll");
    assert!(
        !out.status.success(),
        "wg-enroll must fail when `wg` is absent"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("rolled back"),
        "the failure must report the rollback: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&wg_conf).unwrap(),
        before,
        "the peer block must be rolled back when `wg` cannot be spawned"
    );
    // Nothing was printed that the operator could mistake for a usable config.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("[Peer]"), "stdout: {stdout}");
}

/// `wg-revoke --dry-run` says what it would do and does none of it — and it
/// says it without `wg` existing at all, because naming a peer by key needs no
/// lookup. That is what makes the dry run usable for checking an instruction
/// before running it on a live interface.
#[test]
fn wg_revoke_dry_run_names_the_peer_and_the_file_and_touches_neither() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let empty_path = dir.path().join("no-bins");
    std::fs::create_dir_all(&empty_path).unwrap();

    let wg_conf = dir.path().join("wg0.conf");
    let before = format!(
        "[Interface]\nAddress = 10.7.0.1/24\n{}",
        tunneld::wg_enroll::render_peer_block("PEERKEY=", 5, "10.7.0", "iphone", 1_700_000_000_000)
    );
    std::fs::write(&wg_conf, &before).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .arg("wg-revoke")
        .arg("--config")
        .arg(dir.path().join("tunneld.toml"))
        .arg("--wg-conf")
        .arg(&wg_conf)
        .args(["--peer", "PEERKEY=", "--dry-run"])
        .env("PATH", &empty_path)
        .output()
        .expect("run wg-revoke");
    assert!(
        out.status.success(),
        "wg-revoke --dry-run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("wg set wg0 peer PEERKEY= remove"),
        "the dry run must name the command it would run: {stdout}"
    );
    assert!(
        stdout.contains(&wg_conf.display().to_string()),
        "the dry run must name the file it would edit: {stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(&wg_conf).unwrap(),
        before,
        "a dry run must leave wg0.conf byte for byte as it was"
    );
}

/// A key the file never named. The interface still has to be told, and the
/// operator still has to be told the file will not change — otherwise they
/// look for an edit that never comes and read a working command as a failed
/// one.
#[test]
fn wg_revoke_dry_run_says_when_the_file_names_no_block() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let wg_conf = dir.path().join("wg0.conf");
    std::fs::write(&wg_conf, "[Interface]\nAddress = 10.7.0.1/24\n").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .arg("wg-revoke")
        .arg("--config")
        .arg(dir.path().join("tunneld.toml"))
        .arg("--wg-conf")
        .arg(&wg_conf)
        .args(["--peer", "ADDED-BY-HAND=", "--dry-run"])
        .output()
        .expect("run wg-revoke");
    assert!(
        out.status.success(),
        "wg-revoke --dry-run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("names no block"),
        "an absent block must be said out loud: {stdout}"
    );
}

/// A stub `wg` that records every invocation, one line each, and succeeds.
fn write_recording_wg(dir: &std::path::Path) -> std::path::PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("wg");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho \"$@\" >> {}\nexit 0\n",
            dir.join("wg-calls.txt").display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&stub).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&stub, perms).unwrap();
    stub
}

/// Everything a real `wg-enroll` prints and writes, byte for byte.
///
/// The body of this command is shared with `add-device`, and the refactor that
/// made it shared must not change a byte of what the existing command prints:
/// the QR of exactly the client config, the config itself, the one stderr
/// line, the peer block appended to `wg0.conf`, and the one `wg set` root is
/// asked to run. The keys are random, so the expectation is rebuilt from the
/// private key the command printed and the public key it handed to `wg`,
/// through the same renderers the command uses — each piece compared whole.
fn assert_enrolment_bytes(
    dir: &std::path::Path,
    wg_conf: &std::path::Path,
    before: &str,
    out: &std::process::Output,
) {
    assert!(
        out.status.success(),
        "wg-enroll failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout.clone()).unwrap();
    let stderr = String::from_utf8(out.stderr.clone()).unwrap();
    assert_eq!(stderr, "enrolled iphone as 10.7.0.3 on wg0\n");

    let calls = std::fs::read_to_string(dir.join("wg-calls.txt")).unwrap();
    let words: Vec<&str> = calls.trim_end().split(' ').collect();
    assert_eq!(calls.lines().count(), 1, "exactly one wg call: {calls:?}");
    assert_eq!(words.len(), 6, "{calls:?}");
    assert_eq!(&words[..3], ["set", "wg0", "peer"]);
    assert_eq!(&words[4..], ["allowed-ips", "10.7.0.3/32"]);
    let client_pub = words[3];

    let private = stdout
        .lines()
        .find_map(|l| l.strip_prefix("PrivateKey = "))
        .expect("a private key in the output");
    let cfg = tunneld::config::Config::load(&dir.join("tunneld.toml")).unwrap();
    let client_config = tunneld::wg::render_client_config(
        private,
        "10.7.0.3",
        &cfg.wg.server_pub,
        &cfg.wg.endpoint,
        cfg.wg.dns.as_deref(),
    );
    let qr = qrcode::QrCode::new(client_config.as_bytes())
        .unwrap()
        .render::<qrcode::render::unicode::Dense1x2>()
        .quiet_zone(true)
        .build();
    assert_eq!(stdout, format!("{qr}\n{client_config}\n"));

    let after = std::fs::read_to_string(wg_conf).unwrap();
    let appended = after.strip_prefix(before).expect("only an append");
    let stamp: u64 = appended
        .strip_prefix("\n# enrolled ")
        .and_then(|r| r.split('\n').next())
        .and_then(|s| s.parse().ok())
        .expect("an enrolment stamp first");
    assert_eq!(
        appended,
        tunneld::wg_enroll::render_peer_block(client_pub, 3, "10.7.0", "iphone", stamp)
    );
}

/// The command's output is pinned with `wg` found on `PATH`, which is how it
/// ran before `--wg-command` existed and how it runs by default still.
#[test]
fn wg_enroll_prints_and_writes_exactly_what_it_always_has() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    write_recording_wg(dir.path());
    let wg_conf = dir.path().join("wg0.conf");
    let before = "[Interface]\nAddress = 10.7.0.1/24\n[Peer]\nAllowedIPs = 10.7.0.2/32\n";
    std::fs::write(&wg_conf, before).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .arg("wg-enroll")
        .arg("--config")
        .arg(dir.path().join("tunneld.toml"))
        .arg("--wg-conf")
        .arg(&wg_conf)
        .args(["--label", "iphone"])
        .env("PATH", dir.path().join("bin"))
        .output()
        .expect("run wg-enroll");
    assert_enrolment_bytes(dir.path(), &wg_conf, before, &out);
}

/// `--wg-command` names the binary root runs, so a test (and `add-device`'s
/// own tests) can drive a real enrolment with a stub and an empty `PATH`.
#[test]
fn wg_enroll_runs_the_wg_command_it_is_given() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let stub = write_recording_wg(dir.path());
    let empty_path = dir.path().join("no-bins");
    std::fs::create_dir_all(&empty_path).unwrap();
    let wg_conf = dir.path().join("wg0.conf");
    let before = "[Interface]\nAddress = 10.7.0.1/24\n[Peer]\nAllowedIPs = 10.7.0.2/32\n";
    std::fs::write(&wg_conf, before).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .arg("wg-enroll")
        .arg("--config")
        .arg(dir.path().join("tunneld.toml"))
        .arg("--wg-conf")
        .arg(&wg_conf)
        .arg("--wg-command")
        .arg(&stub)
        .args(["--label", "iphone"])
        .env("PATH", &empty_path)
        .output()
        .expect("run wg-enroll");
    assert_enrolment_bytes(dir.path(), &wg_conf, before, &out);
}

/// `wg-revoke` waits for the lock every writer of `wg0.conf` shares, from
/// before it reads the file until after it rewrites it. Without that, a
/// removal racing an enrolment writes the new block away.
#[test]
fn wg_revoke_waits_for_the_wg_conf_lock() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    let stub = write_recording_wg(dir.path());
    let wg_conf = dir.path().join("wg0.conf");
    let before = format!(
        "[Interface]\nAddress = 10.7.0.1/24\n{}",
        tunneld::wg_enroll::render_peer_block("PEERKEY=", 5, "10.7.0", "iphone", 1_700_000_000_000)
    );
    std::fs::write(&wg_conf, &before).unwrap();
    let held = tunel_wg_helper::wg_lock::try_hold(&wg_conf).expect("the lock is free");

    let mut child = Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .arg("wg-revoke")
        .arg("--config")
        .arg(dir.path().join("tunneld.toml"))
        .arg("--wg-conf")
        .arg(&wg_conf)
        .arg("--wg-command")
        .arg(&stub)
        .args(["--peer", "PEERKEY="])
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("run wg-revoke");
    proto::testing::window(
        proto::testing::WAIT,
        "a removal that ignores the lock finishes inside this",
    );
    assert!(
        child.try_wait().unwrap().is_none(),
        "wg-revoke finished under another's lock"
    );
    assert!(
        !dir.path().join("wg-calls.txt").exists(),
        "wg ran under another's lock"
    );

    drop(held);
    let status =
        proto::testing::wait_past(proto::testing::PROCESS_START, "wg-revoke to finish", || {
            child.try_wait().map_err(|e| e.to_string())
        });
    assert!(status.success());
    assert!(!std::fs::read_to_string(&wg_conf)
        .unwrap()
        .contains("PEERKEY="));
}
