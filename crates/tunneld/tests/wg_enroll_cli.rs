#[path = "common/install.rs"]
mod installer_fixture;

use std::process::Command;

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

    let after = std::fs::read_to_string(&wg_conf).unwrap();
    assert!(
        !after.contains("10.7.0.3"),
        "dry-run wrote to wg0.conf: {after}"
    );
}

/// Refuse enrolment before writing when `[Interface]` is absent. Appending only a peer
/// creates an unusable `wg-quick` config, and ordinary installation preserves existing
/// config files rather than repairing them.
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

/// Roll back the appended block on spawn failure as on a failed `wg set`. The private key
/// prints only after interface setup, so retaining the block would reserve an address for
/// keys never delivered to the operator.
#[test]
fn wg_enroll_rolls_back_the_append_when_wg_cannot_be_spawned() {
    let dir = installer_fixture::scratch().unwrap();
    render_config(dir.path());
    // Use an empty `PATH` to force spawn failure rather than a nonzero exit from `wg`.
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
    // Avoid printing a client config the operator could mistake for a usable peer.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("[Peer]"), "stdout: {stdout}");
}

/// Key-based dry-run removal needs no `wg` lookup. It must describe the operation without
/// modifying the config or requiring the tool to exist.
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

/// The command reports interface removal even when no config block exists. Explain the
/// unchanged file so the operator does not mistake it for a failed command.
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

/// Shared enrolment logic must preserve QR, client config, stderr, appended peer block and
/// `wg set` arguments. Rebuild expectations from the random private key printed and public
/// key passed to `wg`, using the production renderers, then compare each output in full.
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

/// The test exercises the default executable lookup through `PATH`, independently of
/// `--wg-command`.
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

/// An explicit `--wg-command` must support a recording stub even when `PATH` is empty, as
/// required by `add-device` tests.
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

/// The command holds the shared `wg0.conf` lock from before reading through rewriting.
/// Otherwise removal racing enrolment can overwrite the newly appended peer.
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
