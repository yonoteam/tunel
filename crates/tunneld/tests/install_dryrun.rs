//! Run `install.sh` with `DRY_RUN=1` against a scratch prefix. Supply the test-built
//! `tunneld` and skip the PWA build so no release build or privileged WireGuard, systemd or
//! cron operation runs. The helper `tunneld_bin_with_updated_sibling` supplies scratch
//! sibling programs for installer preflight. Cargo guarantees this crate’s binary exists
//! but does not build sibling crates for `cargo test -p tunneld`. The fixture hard-links
//! the real `tunneld` and provides executable stubs, keeping rendering tests independent of
//! workspace build order.

#[path = "common/install.rs"]
mod installer_fixture;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn tunneld_bin_with_updated_sibling() -> &'static Path {
    installer_fixture::binaries()
}

#[test]
fn install_sh_dry_run_generates_all_artifacts() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let install_sh = format!("{repo_root}/install.sh");

    let output = Command::new("bash")
        .arg(&install_sh)
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        // Skip npm so the rendering test does not build the app.
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");

    assert!(
        output.status.success(),
        "install.sh failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    for f in [
        "ca.crt",
        "tls.crt",
        "vapid.pem",
        "vapid_pub.txt",
        "wg_server.pub",
        "tunneld.toml",
        "tunneld.service",
        "pwa/vapid-pub.txt",
    ] {
        assert!(dir.path().join(f).exists(), "missing {f}");
    }

    let toml = std::fs::read_to_string(dir.path().join("tunneld.toml")).unwrap();
    assert!(toml.contains("vapid_key_path"));
    assert!(toml.contains("[wg]"));
    assert!(toml.contains("pwa_dir"));

    let vapid_pub = std::fs::read_to_string(dir.path().join("vapid_pub.txt")).unwrap();
    let pwa_vapid_pub = std::fs::read_to_string(dir.path().join("pwa/vapid-pub.txt")).unwrap();
    assert_eq!(vapid_pub, pwa_vapid_pub);
}

/// The port in `ws_url_hint` (what the phone dials) must match the
/// port the daemon actually binds (`https_listen`); otherwise the pairing
/// bundle points the client at an unreachable port.
#[test]
fn rendered_config_ws_url_and_https_listen_ports_agree() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let install_sh = format!("{repo_root}/install.sh");
    let output = Command::new("bash")
        .arg(&install_sh)
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "vpn.example.com")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");
    assert!(
        output.status.success(),
        "install.sh failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let toml = std::fs::read_to_string(dir.path().join("tunneld.toml")).unwrap();
    let port_after_colon = |val: &str| -> Option<String> {
        let hostport = val.split('/').next().unwrap_or(val);
        hostport.rsplit(':').next().map(|s| s.to_string())
    };
    let field = |name: &str| -> Option<String> {
        toml.lines()
            .map(str::trim)
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split('"').nth(1))
            .map(str::to_string)
    };
    let ws_val = field("ws_url_hint").expect("ws_url_hint present");
    let ws_port = port_after_colon(ws_val.trim_start_matches("wss://")).expect("ws port");
    let https_port =
        port_after_colon(&field("https_listen").expect("https_listen")).expect("https port");
    assert_eq!(
        ws_port, https_port,
        "ws_url_hint port {ws_port} != https_listen port {https_port}"
    );
}

/// The default `HOST` is the WireGuard address. Using `$HOST:51820` as the endpoint would
/// require the tunnel before it could be established. Refuse missing or in-subnet
/// `WG_ENDPOINT` values rather than producing an unusable QR.
#[test]
fn installer_rejects_missing_or_in_subnet_wg_endpoint() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let install_sh = format!("{repo_root}/install.sh");

    let run = |endpoint: Option<&str>| {
        let dir = installer_fixture::scratch().unwrap();
        let mut cmd = Command::new("bash");
        cmd.arg(&install_sh)
            .env("DRY_RUN", "1")
            .env("PATH", installer_fixture::path())
            .env("APPARMOR_KERNEL", "1")
            .env("PREFIX", dir.path())
            .env("SHARE_DIR", dir.path().join("share"))
            .env("UPDATER_STORE", dir.path().join("updater-store"))
            .env("HOST", "10.7.0.1")
            .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
            .env("CLAUDE_BIN", "/opt/harness/claude")
            .env("SKIP_PWA_BUILD", "1");
        match endpoint {
            Some(e) => cmd.env("WG_ENDPOINT", e),
            None => cmd.env_remove("WG_ENDPOINT"),
        };
        let out = cmd.output().expect("run install.sh");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).to_string(),
            dir,
        )
    };

    let (ok, stderr, dir) = run(None);
    assert!(!ok, "installer must fail when WG_ENDPOINT is unset");
    assert!(
        stderr.contains("WG_ENDPOINT is not set"),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains("dyndns") && stderr.contains("forwarded"),
        "the error must point at the public/dyndns host and forwarded UDP port: {stderr}"
    );
    assert!(!dir.path().join("tunneld.toml").exists());

    // An endpoint inside the tunnel subnet cannot establish that tunnel.
    let (ok, stderr, _dir) = run(Some("10.7.0.1:51820"));
    assert!(
        !ok,
        "installer must reject an endpoint inside the wg subnet"
    );
    assert!(stderr.contains("10.7.0.0/24"), "stderr: {stderr}");

    // A bare `*:*` match accepts an empty port, which the WireGuard app rejects and which
    // leaves the forwarding instruction’s port blank. Require a nonempty numeric port.
    let (ok, stderr, dir) = run(Some("vpn.example.com:"));
    assert!(
        !ok,
        "installer must reject a WG_ENDPOINT with an empty port"
    );
    assert!(stderr.contains("numeric"), "stderr: {stderr}");
    assert!(!dir.path().join("tunneld.toml").exists());

    let (ok, stderr, _dir) = run(Some("vpn.example.com:51820"));
    assert!(ok, "installer must accept a valid WG_ENDPOINT: {stderr}");
}

/// The installer does not recursively transfer prefix ownership to the daemon. Keep a
/// dedicated daemon-owned state directory traversable but not readable by `tunel-link`.
/// Avoid identical `install` source and destination paths, which abort under `set -e`.
#[test]
fn installer_keeps_hardened_ownership_model() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let sh = std::fs::read_to_string(format!("{repo_root}/install.sh")).unwrap();
    assert!(
        !sh.contains(r#"chown -R tunneld:tunneld "$PREFIX""#),
        "install.sh must not recursively chown $PREFIX to the daemon user"
    );
    // Mode `0710` lets the operator’s control plane traverse to `state/cp.sock` without
    // listing the directory. Mode `0700` breaks the link, while `0750` grants unintended
    // directory reads.
    assert!(
        sh.contains(r#"install -d -m 710 -o tunneld -g tunel-link "$PREFIX/state""#),
        "install.sh must create a 0710 tunneld-owned, tunel-link-grouped state dir \
         (execute-only for the group — traversal to a known socket path, not listing)"
    );
    assert!(
        !sh.contains(r#""$PREFIX/$key" "$PREFIX/$key""#),
        "install.sh must not run `install` with identical src/dst"
    );
}

/// The operator’s control plane and `tunneld` need shared `tunel-link` membership to reach
/// the state socket. Running the control plane in the operator’s user manager permits
/// launching and stopping resident units without systemd privilege.
#[test]
fn installer_creates_the_shared_link_group_and_adds_both_sides() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let sh = std::fs::read_to_string(format!("{repo_root}/install.sh")).unwrap();
    assert!(
        sh.contains("groupadd --system tunel-link"),
        "install.sh must create the tunel-link group"
    );
    assert!(
        sh.contains("usermod -aG tunel-link tunneld"),
        "install.sh must add tunneld to tunel-link"
    );
    assert!(
        sh.contains(r#"usermod -aG tunel-link "$OPERATOR""#),
        "install.sh must add the operator to tunel-link"
    );
    // A separate control-plane service account would require system-unit launch authority
    // that cannot be safely restricted to transient resident properties.
    assert!(
        !sh.contains("nologin tunel-cp"),
        "install.sh must not create a tunel-cp service account"
    );
    // Lingering preserves watch and stop operations after logout and starts the operator’s
    // manager at boot.
    assert!(
        sh.contains(r#"loginctl enable-linger "$OPERATOR""#),
        "install.sh must enable lingering for the operator"
    );
    // Restart an active daemon after replacement and group changes. Its existing process
    // retains the old executable and supplementary groups.
    assert!(
        sh.contains("systemctl try-restart tunneld.service"),
        "install.sh must restart a running tunneld after the binary and group steps"
    );
}

/// The installer preserves the server identity unless `REPROVISION=1` is explicit.
/// Regenerating the WireGuard key without updating the existing interface config would
/// make enrolment QRs advertise a key the interface does not hold.
#[test]
fn rerunning_the_installer_preserves_the_server_identity_unless_reprovision_is_set() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let install_sh = format!("{repo_root}/install.sh");
    let run = |reprovision: bool| {
        let mut cmd = Command::new("bash");
        cmd.arg(&install_sh)
            .env("DRY_RUN", "1")
            .env("PATH", installer_fixture::path())
            .env("APPARMOR_KERNEL", "1")
            .env("PREFIX", dir.path())
            .env("SHARE_DIR", dir.path().join("share"))
            .env("UPDATER_STORE", dir.path().join("updater-store"))
            .env("HOST", "10.7.0.1")
            .env("WG_ENDPOINT", "vpn.example.com:51820")
            .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
            .env("CLAUDE_BIN", "/opt/harness/claude")
            .env("SKIP_PWA_BUILD", "1");
        if reprovision {
            cmd.env("REPROVISION", "1");
        }
        let out = cmd.output().expect("run install.sh");
        assert!(
            out.status.success(),
            "install.sh failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    run(false);
    let first_pub = std::fs::read_to_string(dir.path().join("wg_server.pub")).unwrap();
    let first_ca = std::fs::read_to_string(dir.path().join("ca.crt")).unwrap();

    let stdout = run(false);
    assert!(
        stdout.contains("preserving the existing server identity"),
        "the skip must be announced: {stdout}"
    );
    assert_eq!(
        first_pub,
        std::fs::read_to_string(dir.path().join("wg_server.pub")).unwrap(),
        "re-running the installer must not regenerate the wg server key"
    );
    assert_eq!(
        first_ca,
        std::fs::read_to_string(dir.path().join("ca.crt")).unwrap(),
        "re-running the installer must not regenerate the CA"
    );
    let toml = std::fs::read_to_string(dir.path().join("tunneld.toml")).unwrap();
    assert!(toml.contains(first_pub.trim()), "toml: {toml}");

    let stdout = run(true);
    assert!(
        stdout.contains("REPROVISION set: regenerating")
            && stdout.contains("retires every existing enrollment")
            && stdout.contains("wg0.conf is rewritten"),
        "REPROVISION must state that existing enrollments are retired and that \
         wg0.conf is rewritten for the new key: {stdout}"
    );
    assert_ne!(
        first_pub,
        std::fs::read_to_string(dir.path().join("wg_server.pub")).unwrap(),
        "REPROVISION=1 must regenerate the wg server key"
    );
}

/// Refuse builds as root because Cargo and npm execute untrusted build scripts. Simulate
/// root with a fake `id -u` on `PATH`.
#[test]
fn installer_refuses_to_build_as_root_without_prebuilt_artifacts() {
    let dir = installer_fixture::scratch().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake_id = bin.join("id");
    std::fs::write(
        &fake_id,
        "#!/bin/sh\nif [ \"$1\" = \"-u\" ]; then echo 0; else exec /usr/bin/id \"$@\"; fi\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_id, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let install_sh = format!("{repo_root}/install.sh");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = Command::new("bash")
        .arg(&install_sh)
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path().join("prefix"))
        .env("SHARE_DIR", dir.path().join("prefix").join("share"))
        .env(
            "UPDATER_STORE",
            dir.path().join("prefix").join("updater-store"),
        )
        .env("HOST", "vpn.example.com")
        .env("PATH", path)
        .env_remove("TUNNELD_BIN")
        .env_remove("SKIP_PWA_BUILD")
        .output()
        .expect("run install.sh");
    assert!(
        !output.status.success(),
        "installer should refuse to build as root without prebuilt artifacts"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refusing to build as root"),
        "stderr: {stderr}"
    );
}

/// Reprovisioning must rewrite the interface config for the new WireGuard key, or enrolment
/// QRs advertise a public key the interface does not hold. Stop the interface under the old
/// config first and preserve that config for recovery. The privileged block does not run
/// under `DRY_RUN`, so inspect its script text.
#[test]
fn reprovision_rewrites_the_wg_interface_config() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let sh = std::fs::read_to_string(format!("{repo_root}/install.sh")).unwrap();
    assert!(
        sh.contains("rewriting $WG_CONF for the regenerated server key"),
        "REPROVISION must rewrite wg0.conf, not leave it to the operator"
    );
    assert!(
        sh.contains(".superseded-"),
        "the previous wg0.conf must be kept so a mistaken REPROVISION is recoverable"
    );
    assert!(
        sh.contains("wg-quick down wg0"),
        "the interface must come down under the old config before the new key is written"
    );
    assert!(
        !sh.contains("still holds the PREVIOUS PrivateKey"),
        "the warn-only path must be gone — it failed silently whenever the operator missed it"
    );
}

/// The daemon’s `10.7.0.1` bind requires `wg0` to be up. Order and bind its unit to
/// `wg-quick@wg0`, and start that managed unit rather than invoking `wg-quick up` directly.
#[test]
fn tunneld_unit_is_ordered_after_wg_quick_and_installer_enables_it() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let unit = std::fs::read_to_string(format!("{repo_root}/deploy/tunneld.service")).unwrap();
    assert!(
        unit.contains("After=network-online.target wg-quick@wg0.service"),
        "tunneld.service must order after wg-quick@wg0"
    );
    assert!(
        unit.contains("BindsTo=wg-quick@wg0.service"),
        "tunneld.service must be bound to wg-quick@wg0"
    );
    assert!(
        unit.contains("PartOf=wg-quick@wg0.service"),
        "tunneld.service must declare PartOf=wg-quick@wg0.service so a restart of \
         wg-quick@wg0 propagates to tunneld; BindsTo alone only propagates stop, \
         leaving the daemon down after the tunnel unit restarts"
    );
    let sh = std::fs::read_to_string(format!("{repo_root}/install.sh")).unwrap();
    assert!(
        sh.contains("systemctl enable --now wg-quick@wg0"),
        "install.sh must enable wg-quick@wg0 as a managed unit"
    );
}

/// Parse the rendered config to catch top-level fields placed below `[wg]`. Text-presence
/// checks would accept `wg.<field>` even though `Config` cannot load it.
#[test]
fn rendered_config_deserializes_into_config_struct() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let install_sh = format!("{repo_root}/install.sh");
    let output = Command::new("bash")
        .arg(&install_sh)
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "vpn.example.com")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");
    assert!(
        output.status.success(),
        "install.sh failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cfg = tunneld::config::Config::load(&dir.path().join("tunneld.toml"))
        .expect("rendered tunneld.toml must parse into Config");
    // A misplaced table header would parse these top-level fields as members of `wg`.
    assert_eq!(cfg.ca_cert_path, dir.path().join("ca.crt"));
    // Default listeners bind the tunnel address to restrict access to `wg0`.
    assert_eq!(cfg.https_listen, "10.7.0.1:8443");
    assert_eq!(cfg.http_listen, "10.7.0.1:8080");
    assert_eq!(cfg.pwa_dir, dir.path().join("pwa"));
    assert_eq!(cfg.wg.endpoint, "vpn.example.com:51820");
}

/// The firewall dry run must parse as Bash and report intended ports without invoking nft.
#[test]
fn wg0_firewall_sh_is_valid_bash_and_dry_runs() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let script = format!("{repo_root}/deploy/wg0-firewall.sh");
    let syntax = Command::new("bash")
        .arg("-n")
        .arg(&script)
        .output()
        .unwrap();
    assert!(syntax.status.success(), "wg0-firewall.sh is not valid bash");

    let out = Command::new("bash")
        .arg(&script)
        .env("DRY_RUN", "1")
        .output()
        .expect("run wg0-firewall.sh");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("8080"));
    assert!(stdout.contains("8443"));
    assert!(stdout.contains("9443"));
    let app_ports = format!(
        "{}-{}",
        proto::app::APP_PORTS.start(),
        proto::app::APP_PORTS.end()
    );
    assert!(
        stdout.contains(&app_ports),
        "the DRY_RUN intent must name the app ports {app_ports}: {stdout}"
    );
}

/// Inspect the exact ruleset passed to `nft -f -`, not only the dry-run echo. This checks
/// expected structure and order without validating nft syntax through the kernel.
#[test]
fn wg0_firewall_sh_dump_ruleset_has_correct_structure_and_order() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let script = format!("{repo_root}/deploy/wg0-firewall.sh");

    let out = Command::new("bash")
        .arg(&script)
        .env("WG_IFACE", "wg0")
        .env("DUMP_RULESET", "1")
        .output()
        .expect("run wg0-firewall.sh with DUMP_RULESET");
    assert!(
        out.status.success(),
        "DUMP_RULESET run failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let ruleset = String::from_utf8_lossy(&out.stdout).to_string();

    // The `inet` table covers IPv4 and IPv6.
    assert!(ruleset.contains("table inet tunel"), "ruleset: {ruleset}");
    assert!(
        ruleset.contains("type filter hook input priority 0; policy accept;"),
        "ruleset: {ruleset}"
    );
    assert!(
        ruleset.contains(r#"iifname "lo" accept"#),
        "ruleset: {ruleset}"
    );
    let wg0_accept_line = r#"iifname "wg0" tcp dport { 8080, 8443, 9443, 8600-8799 } accept"#;
    assert!(ruleset.contains(wg0_accept_line), "ruleset: {ruleset}");
    let drop_line = "tcp dport { 8080, 8443, 9443, 8600-8799 } drop";
    assert!(ruleset.contains(drop_line), "ruleset: {ruleset}");
    let after_drop = &ruleset[ruleset.find(drop_line).unwrap() + drop_line.len()..];
    assert!(
        after_drop.chars().all(|c| c.is_whitespace() || c == '}'),
        "the drop must be the last rule in the chain: {ruleset}"
    );

    // Accept `wg0` before the drop rule, or the tunnel’s own ports become unreachable.
    let accept_pos = ruleset
        .find(wg0_accept_line)
        .expect("wg0 accept line present");
    let drop_pos = ruleset.find(drop_line).expect("drop line present");
    assert!(
        accept_pos < drop_pos,
        "wg0 accept (offset {accept_pos}) must appear before the drop (offset {drop_pos}): {ruleset}"
    );

    // Leave the WireGuard listen port, 51820/udp, reachable so the tunnel can be established.
    assert!(!ruleset.contains("51820"), "ruleset: {ruleset}");

    // The command `nft --check -f -` fails during netlink cache initialization with
    // `Operation not permitted` on this development host, so this unprivileged test cannot
    // use it for syntax validation.
}

/// The test checks that the plain-text firewall range equals `proto::app::APP_PORTS` in
/// both rules, the header and both operator-facing echoes. Omitting it from the drop
/// rule would leave app ports open on other interfaces while the script still loads.
#[test]
fn wg0_firewall_sh_names_the_app_ports_everywhere_it_names_ports() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let script = std::fs::read_to_string(format!("{repo_root}/deploy/wg0-firewall.sh"))
        .expect("read wg0-firewall.sh");
    let range = format!(
        "{}-{}",
        proto::app::APP_PORTS.start(),
        proto::app::APP_PORTS.end()
    );
    let lines: Vec<&str> = script.lines().collect();
    let only_line = |what: &str, is: &dyn Fn(&str) -> bool| -> usize {
        let found: Vec<usize> = (0..lines.len()).filter(|&i| is(lines[i])).collect();
        assert_eq!(
            found.len(),
            1,
            "expected exactly one {what} in wg0-firewall.sh, found lines {found:?}"
        );
        found[0]
    };

    let header: Vec<&str> = lines
        .iter()
        .copied()
        .take_while(|line| line.starts_with('#'))
        .collect();
    assert!(
        header.iter().any(|line| line.contains(&range)),
        "the header comment must name the app ports {range}: {header:#?}"
    );

    let dry_run_echo = only_line("DRY_RUN echo", &|line| {
        line.trim_start().starts_with("echo \"DRY_RUN:")
    });
    let lo_accept = only_line("loopback accept", &|line| {
        line.trim() == r#"iifname "lo" accept"#
    });
    let accept = only_line("accept rule", &|line| {
        line.contains("tcp dport {") && line.trim_end().ends_with("accept")
    });
    let drop = only_line("drop rule", &|line| {
        line.contains("tcp dport {") && line.trim_end().ends_with("drop")
    });
    let final_echo = only_line("final echo", &|line| {
        line.starts_with("echo \"wg0-firewall:")
    });
    for (what, at) in [
        ("DRY_RUN echo", dry_run_echo),
        ("accept rule", accept),
        ("drop rule", drop),
        ("final echo", final_echo),
    ] {
        assert!(
            lines[at].contains(&range),
            "the {what} must name the app ports {range}: {}",
            lines[at]
        );
    }

    // Place loopback and tunnel accepts before the drop, or the tunnel’s own ports become
    // unreachable.
    assert!(
        lo_accept < accept && accept < drop,
        "rule order must be lo accept (line {lo_accept}), accept (line {accept}), drop (line {drop})"
    );
}

/// Install the control plane as a user unit so resident units run in the operator’s own
/// manager without privileged systemd grants.
#[test]
fn dry_run_install_stages_the_control_plane_as_an_unprivileged_user_unit() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let status = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .status()
        .unwrap();
    assert!(status.success());

    let cp_toml = std::fs::read_to_string(dir.path().join("cp.toml")).unwrap();
    assert!(cp_toml.contains("registry_path"), "cp.toml: {cp_toml}");
    assert!(cp_toml.contains("tunnel_socket"), "cp.toml: {cp_toml}");

    // Separate template substitutions must render `tunnel_socket` and `unix_socket`
    // identically. Both configs can render successfully while naming different paths,
    // leaving the control plane unable to connect.
    let cp_val: toml::Value = toml::from_str(&cp_toml).expect("cp.toml must parse");
    let tunneld_toml = std::fs::read_to_string(dir.path().join("tunneld.toml")).unwrap();
    let tunneld_val: toml::Value = toml::from_str(&tunneld_toml).expect("tunneld.toml must parse");
    assert_eq!(
        cp_val.get("tunnel_socket").and_then(toml::Value::as_str),
        tunneld_val.get("unix_socket").and_then(toml::Value::as_str),
        "cp.toml's tunnel_socket must equal tunneld.toml's unix_socket \
         (tunneld binds it, tunel-cp dials it)"
    );

    let unit = std::fs::read_to_string(dir.path().join("tunel-cp.service")).unwrap();
    assert!(unit.contains("ExecStart="), "unit: {unit}");

    // User units need no launch authorization beyond access to their manager. A system-unit
    // creation grant cannot restrict caller-selected transient properties: permission to
    // create `resident-*` could also create a root unit.
    assert!(
        unit.contains("WantedBy=default.target"),
        "the control plane must install into a user manager: {unit}"
    );
    for forbidden in ["\nUser=", "\nGroup=", "WantedBy=multi-user.target"] {
        assert!(
            !unit.contains(forbidden),
            "a user unit must not carry {forbidden:?}: {unit}"
        );
    }

    // User-manager launches require no polkit rule. Shipping one would grant unnecessary
    // privilege.
    assert!(
        !std::path::Path::new(&format!("{repo_root}/deploy"))
            .read_dir()
            .unwrap()
            .any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".rules")),
        "deploy/ must ship no polkit rule"
    );
    let sh = std::fs::read_to_string(format!("{repo_root}/install.sh")).unwrap();
    assert!(
        !sh.contains("install -m 644 \"$SCRIPT_DIR/deploy/50-tunel-resident.rules\""),
        "install.sh must install no polkit rule"
    );
    // Remove legacy system units and their polkit rule on upgrade. Otherwise the old
    // control plane could contend with the user unit for the registry, trace store and
    // adapter socket.
    assert!(
        sh.contains("rm -f /etc/polkit-1/rules.d/50-tunel-resident.rules"),
        "install.sh must remove a polkit rule left by an earlier deployment"
    );
    assert!(
        sh.contains("rm -f /etc/systemd/system/tunel-cp.service"),
        "install.sh must remove a system-wide tunel-cp.service left by an earlier deployment"
    );
}

#[test]
fn dry_run_install_stages_the_wg0_firewall_unit() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let status = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .status()
        .unwrap();
    assert!(status.success());
    assert!(dir.path().join("wg0-firewall.sh").exists());
    let unit = std::fs::read_to_string(dir.path().join("wg0-firewall.service")).unwrap();
    assert!(unit.contains(&format!(
        "ExecStart={}/wg0-firewall.sh",
        dir.path().display()
    )));
}

/// A lingering user manager inherits no login-shell `PATH`, and resident units exclude
/// `~/.local/bin`. Resolve the harness to an absolute path at install time, or
/// `systemd-run` can succeed while its resident immediately fails to execute the harness.
#[test]
fn the_rendered_config_names_the_harness_by_absolute_path() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let install_sh = format!("{repo_root}/install.sh");

    let output = Command::new("bash")
        .arg(&install_sh)
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");
    assert!(
        output.status.success(),
        "install.sh failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let cp_toml = std::fs::read_to_string(dir.path().join("cp.toml")).unwrap();
    assert!(
        cp_toml.contains(r#"claude_bin = "/opt/harness/claude""#),
        "cp.toml does not carry the resolved harness path:\n{cp_toml}"
    );
    assert!(
        !cp_toml.contains(r#"claude_bin = "claude""#),
        "cp.toml still carries a bare command name, which a resident's unit cannot resolve"
    );
}

#[test]
fn the_install_refuses_a_harness_path_that_is_not_absolute() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let install_sh = format!("{repo_root}/install.sh");

    let output = Command::new("bash")
        .arg(&install_sh)
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");

    assert!(
        !output.status.success(),
        "install.sh accepted a bare command name for the harness"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("absolute path"),
        "the refusal does not say what is wrong: {stderr}"
    );
    assert!(
        !dir.path().join("cp.toml").exists(),
        "a config naming an unusable harness was written anyway"
    );
}

#[test]
fn install_sh_writes_the_browse_root_it_is_given() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let output = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .env("BROWSE_ROOT", "/home/op/Programs")
        .output()
        .expect("run install.sh");
    assert!(
        output.status.success(),
        "install.sh failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let cp_toml = std::fs::read_to_string(dir.path().join("cp.toml")).unwrap();
    assert!(
        cp_toml.contains(r#"browse_root = "/home/op/Programs""#),
        "cp.toml did not carry the browse root:\n{cp_toml}"
    );
}

/// The installer does not enable phone launching on upgrade unless the operator
/// selected a browse root.
#[test]
fn install_sh_leaves_the_browse_root_unset_when_none_is_given() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let output = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .env_remove("BROWSE_ROOT")
        .output()
        .expect("run install.sh");
    assert!(output.status.success());
    let cp_toml = std::fs::read_to_string(dir.path().join("cp.toml")).unwrap();
    assert!(
        !cp_toml
            .lines()
            .any(|l| l.trim_start().starts_with("browse_root")),
        "cp.toml enabled browsing without being asked to:\n{cp_toml}"
    );
}

/// Unit text establishes directory declarations, not runtime modes. The updater’s
/// `bind_narrowed` can chmod the runtime directory after systemd creates it. Check actual
/// modes in its `bind_narrowed_*` unit tests and `tests/runtime_directory.rs`’s
/// `daemon_leaves_a_systemd_created_runtime_directory_traversable_after_a_real_start`,
/// which starts the binary against a directory at mode `0755`. This test cannot detect
/// runtime narrowing to `0700`, and an explicit `RuntimeDirectoryMode=0755` would also be
/// valid.
#[test]
fn tunel_updated_service_declares_traversable_runtime_dir_and_hardened_state_dir() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let unit =
        std::fs::read_to_string(format!("{repo_root}/deploy/tunel-updated.service")).unwrap();

    assert!(
        unit.contains("RuntimeDirectory=tunel-updated"),
        "unit: {unit}"
    );
    assert!(
        unit.contains("StateDirectory=tunel-updated"),
        "unit: {unit}"
    );
    assert!(
        unit.contains("StateDirectoryMode=0700"),
        "the state directory (log.jsonl, the trust store, staged/installed bundles) must stay \
         0700, unlike RuntimeDirectory above: {unit}"
    );
    assert!(unit.contains("UMask=0077"), "unit: {unit}");
    // The updater requires root. A `User=` or `Group=` declaration would change that
    // execution identity.
    assert!(
        !unit.contains("\nUser=") && !unit.contains("\nGroup="),
        "tunel-updated.service must run as root (no User=/Group=): {unit}"
    );
}

/// The updater has no TOML config. Its rendered unit must substitute `PREFIX` into
/// `--pwa-dir` and `ReadWritePaths`, and the configured account into `--operator`.
#[test]
fn dry_run_install_stages_tunel_updated_service_with_prefix_substituted() {
    let operator = "ci_runner-2";
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let output = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("OPERATOR", operator)
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");
    assert!(
        output.status.success(),
        "install.sh failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let unit_path = dir.path().join("tunel-updated.service");
    assert!(unit_path.exists(), "tunel-updated.service was not staged");
    let unit = std::fs::read_to_string(&unit_path).unwrap();

    let expected_exec = format!(
        "ExecStart=/usr/local/bin/tunel-updated run --operator {operator} --pwa-dir {}/pwa",
        dir.path().display()
    );
    assert!(unit.contains(&expected_exec), "unit: {unit}");
    let expected_rwp = format!("ReadWritePaths=/usr/local/bin {}/pwa", dir.path().display());
    assert!(unit.contains(&expected_rwp), "unit: {unit}");
    assert!(
        !unit.contains("__PREFIX__"),
        "a PREFIX placeholder was left unsubstituted: {unit}"
    );
    assert!(
        !unit.contains("__OPERATOR__"),
        "the OPERATOR placeholder was left unsubstituted: {unit}"
    );
}

/// The installer rejects invalid operator names before provisioning or rendering,
/// rather than failing at updater startup after identity creation.
///
/// Mutation: drop the character check from `install.sh`'s OPERATOR
/// validation. Run: `a b` (and `-x`) render a unit and the install succeeds.
/// Mutation: move the OPERATOR checks back below provisioning. Run: the
/// prefix already holds `ca.crt` when the refusal comes.
#[test]
fn dry_run_install_refuses_an_operator_the_updater_would_refuse() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let long = "a".repeat(33);
    for bad in ["root", "a b", "-x", "a#b", long.as_str()] {
        let dir = installer_fixture::scratch().unwrap();
        let output = Command::new("bash")
            .arg(format!("{repo_root}/install.sh"))
            .env("DRY_RUN", "1")
            .env("PATH", installer_fixture::path())
            .env("APPARMOR_KERNEL", "1")
            .env("PREFIX", dir.path())
            .env("SHARE_DIR", dir.path().join("share"))
            .env("UPDATER_STORE", dir.path().join("updater-store"))
            .env("HOST", "10.7.0.1")
            .env("OPERATOR", bad)
            .env("WG_ENDPOINT", "vpn.example.com:51820")
            .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
            .env("CLAUDE_BIN", "/opt/harness/claude")
            .env("SKIP_PWA_BUILD", "1")
            .output()
            .expect("run install.sh");
        assert!(
            !output.status.success(),
            "OPERATOR={bad:?} must be refused: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            !dir.path().join("tunel-updated.service").exists(),
            "OPERATOR={bad:?} was refused only after the unit was rendered"
        );
        for made in [
            "ca.crt",
            "ca.key",
            "vapid_pub.txt",
            "tunneld.toml",
            "cp.toml",
        ] {
            assert!(
                !dir.path().join(made).exists(),
                "OPERATOR={bad:?} was refused only after {made} was written"
            );
        }
    }
}

/// The installer rejects a missing updater sibling before provisioning can create or
/// regenerate CA, TLS, WireGuard and VAPID material. Provisioning runs even under
/// `DRY_RUN`. The last provisioned file, `vapid_pub.txt`, detects completed
/// provisioning before a later refusal.
///
/// Mutation: move the `tunel-updated` pre-flight `-x` check back down to
/// where `install_bin` alone would catch it (deep in the privileged block,
/// after provisioning). Run: this test's `!output.status.success()`
/// assertion still holds (the privileged block's own `install_bin` still
/// eventually fails), but `vapid_pub.txt` now exists — the second assertion
/// fails, because provisioning ran first.
#[test]
fn dry_run_install_requires_the_tunel_updated_sibling_before_provisioning() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

    // Use a fresh binary directory without an updater sibling. The shared fixture
    // deliberately supplies one.
    let bin_only_dir = installer_fixture::scratch().unwrap();
    let tunneld_only = bin_only_dir.path().join("tunneld");
    std::fs::copy(env!("CARGO_BIN_EXE_tunneld"), &tunneld_only).unwrap();
    std::fs::set_permissions(&tunneld_only, std::fs::Permissions::from_mode(0o755)).unwrap();

    let output = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", &tunneld_only)
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");

    assert!(
        !output.status.success(),
        "install.sh must refuse when tunel-updated has no sibling binary"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("tunel-updated") && stderr.contains("not found"),
        "stderr should name the missing sibling: {stderr}"
    );
    assert!(
        !dir.path().join("vapid_pub.txt").exists(),
        "provisioning must not have run before the missing sibling was caught -- \
         vapid_pub.txt (the last file `tunneld provision` writes) exists anyway"
    );
    assert!(
        !dir.path().join("tunneld.toml").exists(),
        "nothing should have been rendered either, this early"
    );
}

/// Enable `card_socket` for phone deploys. Its file-mode authentication is independent of
/// the daemon's identity, so a wrong value cannot break the control-plane link.
/// Leave `cp_peer_check` absent so `DEFAULT_CP_PEER_UNIT` comes
/// from the binary: phone bundles cannot update config files.
///
/// Mutation: remove the `card_socket` uncomment `sed` line from install.sh —
/// the first assertion fails. Reintroduce a `cp_peer_check` render line —
/// the second fails.
#[test]
fn dry_run_install_enables_card_socket_and_writes_no_cp_peer_check_line() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let output = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");
    assert!(output.status.success());
    let toml = std::fs::read_to_string(dir.path().join("tunneld.toml")).unwrap();

    assert!(
        toml.lines()
            .any(|l| l.trim() == r#"card_socket = "/run/tunel-updated/card.sock""#),
        "card_socket must be rendered ON, naming tunel-updated's RuntimeDirectory (not \
         PREFIX/state -- that path is stale, see the template's own updated comment): \
         {toml}"
    );
    assert!(
        !toml.lines().any(
            |l| l.trim_start().starts_with("cp_peer_check") && !l.trim_start().starts_with('#')
        ),
        "install.sh must render no cp_peer_check line at all -- an absent key is what \
         asks for the default, and a rendered one is a value a phone deploy can never \
         change: {toml}"
    );
}

/// Checking key absence alone does not establish its default behavior. Parse the rendered
/// config and require `DEFAULT_CP_PEER_UNIT` with status `default`.
///
/// Mutation: make `resolved_peer_check`'s `None` arm return `(None, "off")` —
/// this fails.
#[test]
fn a_rendered_config_resolves_the_peer_check_on_by_default() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let output = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");
    assert!(output.status.success());
    let cfg = tunneld::config::Config::load(&dir.path().join("tunneld.toml"))
        .expect("the rendered tunneld.toml must parse into Config");
    assert_eq!(cfg.cp_peer_check, None, "no key should have been written");
    assert_eq!(
        cfg.resolved_peer_check(),
        (
            Some(tunneld::config::DEFAULT_CP_PEER_UNIT.to_string()),
            "default"
        )
    );
}

/// The installer ignores the retired `CP_PEER_CHECK` variable, including values left in
/// shells or runbooks. An absent config key already enables the default check.
///
/// Mutation: reintroduce install.sh's `cp_peer_check_sed` case — this fails.
#[test]
fn the_retired_cp_peer_check_variable_no_longer_changes_the_rendered_config() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let render = |value: Option<&str>| {
        let dir = installer_fixture::scratch().unwrap();
        let mut cmd = Command::new("bash");
        cmd.arg(format!("{repo_root}/install.sh"))
            .env("DRY_RUN", "1")
            .env("PATH", installer_fixture::path())
            .env("APPARMOR_KERNEL", "1")
            .env("PREFIX", dir.path())
            .env("SHARE_DIR", dir.path().join("share"))
            .env("UPDATER_STORE", dir.path().join("updater-store"))
            .env("HOST", "10.7.0.1")
            .env("WG_ENDPOINT", "vpn.example.com:51820")
            .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
            .env("CLAUDE_BIN", "/opt/harness/claude")
            .env("SKIP_PWA_BUILD", "1");
        match value {
            Some(v) => cmd.env("CP_PEER_CHECK", v),
            None => cmd.env_remove("CP_PEER_CHECK"),
        };
        let output = cmd.output().expect("run install.sh");
        assert!(output.status.success());
        // Rendered paths contain different scratch prefixes. Compare only lines affected by
        // `CP_PEER_CHECK`.
        std::fs::read_to_string(dir.path().join("tunneld.toml"))
            .unwrap()
            .lines()
            .filter(|l| l.contains("cp_peer_check"))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let unset = render(None);
    assert_eq!(
        render(Some("1")),
        unset,
        "CP_PEER_CHECK=1 must change nothing"
    );
    assert_eq!(
        render(Some("true")),
        unset,
        "CP_PEER_CHECK=true must change nothing"
    );
    assert_eq!(
        render(Some("0")),
        unset,
        "CP_PEER_CHECK=0 must change nothing"
    );
}

/// The installer lets systemd create updater state and runtime directories at `0700`
/// and `0755` through `StateDirectory=` and `RuntimeDirectory=`. Creating them manually
/// could reinstate mode `0700` on the runtime directory and block `card.sock` access
/// despite correct unit declarations.
#[test]
fn install_sh_never_creates_tunel_updated_state_or_runtime_dirs_by_hand() {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let sh = std::fs::read_to_string(format!("{repo_root}/install.sh")).unwrap();
    // Inspect directory-creation commands only. The script’s explanatory comments also name
    // these paths and must not trigger the assertion.
    for line in sh.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        let creates_a_dir = trimmed.contains("install -d") || trimmed.contains("mkdir");
        let names_tunel_updated_dir =
            line.contains("/run/tunel-updated") || line.contains("/var/lib/tunel-updated");
        assert!(
            !(creates_a_dir && names_tunel_updated_dir),
            "install.sh must not create tunel-updated's state/runtime directories by hand -- \
             they come from the unit's own StateDirectory=/RuntimeDirectory= lines, at modes \
             (0700/0755) this script must not second-guess: {line:?}"
        );
    }
}

#[test]
fn dry_run_install_of_tunel_updated_artifacts_is_idempotent_across_reruns() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let run = || {
        let output = Command::new("bash")
            .arg(format!("{repo_root}/install.sh"))
            .env("DRY_RUN", "1")
            .env("PATH", installer_fixture::path())
            .env("APPARMOR_KERNEL", "1")
            .env("PREFIX", dir.path())
            .env("SHARE_DIR", dir.path().join("share"))
            .env("UPDATER_STORE", dir.path().join("updater-store"))
            .env("HOST", "10.7.0.1")
            .env("WG_ENDPOINT", "vpn.example.com:51820")
            .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
            .env("CLAUDE_BIN", "/opt/harness/claude")
            .env("SKIP_PWA_BUILD", "1")
            .output()
            .expect("run install.sh");
        assert!(
            output.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run();
    let unit_first = std::fs::read_to_string(dir.path().join("tunel-updated.service")).unwrap();
    let toml_first = std::fs::read_to_string(dir.path().join("tunneld.toml")).unwrap();

    run();
    let unit_second = std::fs::read_to_string(dir.path().join("tunel-updated.service")).unwrap();
    let toml_second = std::fs::read_to_string(dir.path().join("tunneld.toml")).unwrap();

    assert_eq!(
        unit_first, unit_second,
        "tunel-updated.service must render identically across reruns"
    );
    assert_eq!(
        toml_first, toml_second,
        "tunneld.toml must render identically across reruns"
    );
}

/// The helper uses the tracked desk-update script so a fresh checkout tests the shipped
/// implementation.
fn update_deploy_sh() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/update-deploy.sh"
    ))
}

fn dry_run_install(prefix: &Path) {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let output = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", prefix)
        .env("SHARE_DIR", prefix.join("share"))
        .env("UPDATER_STORE", prefix.join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");
    assert!(
        output.status.success(),
        "install.sh failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Return failed config-only updates too, since callers test refusals as well as success.
fn try_update_deploy(script: &Path, prefix: &Path) -> std::process::Output {
    try_update_deploy_with_store(script, prefix, &prefix.join("no-updater-store"))
}

/// Name a scratch updater store so tests cannot inspect the host’s
/// `/var/lib/tunel-updated`.
fn try_update_deploy_with_store(
    script: &Path,
    prefix: &Path,
    updater_store: &Path,
) -> std::process::Output {
    Command::new("bash")
        .arg(script)
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", prefix)
        .env("SHARE_DIR", prefix.join("share"))
        .env("UPDATER_STORE", prefix.join("updater-store"))
        .env("UPDATER_STORE", updater_store)
        .env("OPERATOR", current_user())
        .env("PATH", path_with(passing_parser_dir()))
        .env("APPARMOR_KERNEL", "1")
        .output()
        .expect("run update-deploy.sh")
}

/// Read the state filename from the updater’s constant so script and daemon cannot silently
/// disagree.
fn updater_watchdog_file_name() -> String {
    let source = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../tunel-updated/src/store.rs"
    ))
    .expect("read tunel-updated's store.rs");
    let line = source
        .lines()
        .find(|l| l.starts_with("pub const WATCHDOG_FILE: &str = "))
        .expect("tunel-updated names WATCHDOG_FILE");
    line.split('"').nth(1).expect("a quoted name").to_string()
}

/// An active watchdog can restore the previous build, undoing a concurrent desk update.
/// Refuse before config writes while the updater’s state file exists.
///
/// Mutation: delete the `watchdog.json` check from `update-deploy.sh`. Run:
/// the script succeeds and adds `preview_socket`, and the refusal assertion
/// fails. Second mutation: rename the file the script checks. Run: the same.
#[test]
fn update_deploy_refuses_while_a_phone_deploy_is_being_checked() {
    let script = update_deploy_sh();
    let dir = installer_fixture::scratch().unwrap();
    dry_run_install(dir.path());
    let cp_toml = dir.path().join("cp.toml");
    strip_preview_socket(&cp_toml);
    strip_preview_socket(&dir.path().join("tunneld.toml"));
    let stripped = std::fs::read_to_string(&cp_toml).unwrap();

    let store = dir.path().join("updater-store");
    std::fs::create_dir(&store).unwrap();
    std::fs::write(store.join(updater_watchdog_file_name()), "{}").unwrap();

    let output = try_update_deploy_with_store(&script, dir.path(), &store);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "update-deploy.sh must refuse while a deploy is being checked: stdout={}\nstderr={stderr}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("REFUSING"), "stderr: {stderr}");
    assert!(
        stderr.contains("watchdog.json"),
        "it must say why: {stderr}"
    );
    assert!(
        std::fs::read_to_string(&cp_toml).unwrap() == stripped,
        "a refusal must change nothing"
    );

    std::fs::remove_file(store.join(updater_watchdog_file_name())).unwrap();
    dry_run_update_deploy_with_store(&script, dir.path(), &store);
    assert!(std::fs::read_to_string(&cp_toml).unwrap() != stripped);
}

fn dry_run_update_deploy_with_store(script: &Path, prefix: &Path, store: &Path) {
    let output = try_update_deploy_with_store(script, prefix, store);
    assert!(
        output.status.success(),
        "update-deploy.sh failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn dry_run_update_deploy(script: &Path, prefix: &Path) {
    let output = try_update_deploy(script, prefix);
    assert!(
        output.status.success(),
        "update-deploy.sh failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Parse the root table because a key below `[table]` becomes `<table>.<key>`. A substring
/// assertion would still pass even though the daemon reads a different key.
fn top_level_string(path: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    let table: toml::Table = toml::from_str(&text)
        .unwrap_or_else(|e| panic!("{path:?} must parse as TOML: {e}\n{text}"));
    table
        .get(key)
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
}

/// Simulate an installed config that depends on the derived preview socket rather than an
/// explicit key.
fn strip_preview_socket(path: &Path) {
    let text = std::fs::read_to_string(path).unwrap();
    let kept: String = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("preview_socket"))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(path, kept).unwrap();
    assert!(top_level_string(path, "preview_socket").is_none());
}

/// The installer must write the same top-level `preview_socket` into both configs:
/// `tunneld` binds it and `tunel-cp` sends the descriptor there. Socket derivation can make
/// preview work without the key, so successful resolution alone does not verify the
/// installer’s write. Below a table header, the key becomes `<table>.preview_socket`,
/// rejected by `tunneld` and treated as absent by `tunel-cp`. Check the root table. Keep
/// the socket under `$PREFIX/state`, writable through the daemon unit’s `ReadWritePaths`
/// and traversable by `tunel-link`.
///
/// Mutation: move the `preview_socket` line in `deploy/tunneld.toml.example`
/// to below the `[wg]` header — the root-table lookup returns `None` and this
/// fails, while the file still contains the string.
#[test]
fn dry_run_install_writes_the_preview_socket_into_both_configs_at_top_level() {
    let dir = installer_fixture::scratch().unwrap();
    dry_run_install(dir.path());

    let expected = dir.path().join("state/preview.sock");
    let expected = expected.to_str().unwrap();

    let tunneld_val = top_level_string(&dir.path().join("tunneld.toml"), "preview_socket");
    assert_eq!(
        tunneld_val.as_deref(),
        Some(expected),
        "tunneld.toml must carry preview_socket at the top level"
    );
    let cp_val = top_level_string(&dir.path().join("cp.toml"), "preview_socket");
    assert_eq!(
        cp_val.as_deref(),
        Some(expected),
        "cp.toml must carry preview_socket at the top level"
    );
    assert_eq!(
        tunneld_val, cp_val,
        "the daemon that binds the socket and the one that dials it must name the same path"
    );

    // Also deserialize the daemon config, which rejects an unintended `wg.preview_socket`
    // through `deny_unknown_fields`.
    let cfg = tunneld::config::Config::load(&dir.path().join("tunneld.toml"))
        .expect("rendered tunneld.toml must parse into Config");
    assert_eq!(cfg.preview_socket.as_deref(), Some(Path::new(expected)));
}

/// Desk updates must add a missing preview key at the top level of both existing configs.
/// Socket derivation also supports keyless configs.
///
/// Mutation: replace `insert_top_level` in update-deploy.sh's tunneld.toml
/// branch with an append — the key is written under `[wg]`, the root-table lookup
/// returns `None`, and this fails.
#[test]
fn update_deploy_adds_the_preview_socket_to_both_configs_when_it_is_absent() {
    let script = update_deploy_sh();
    let dir = installer_fixture::scratch().unwrap();
    dry_run_install(dir.path());

    let tunneld_toml = dir.path().join("tunneld.toml");
    let cp_toml = dir.path().join("cp.toml");
    // Compare against the installer’s chosen value so update and install defaults cannot
    // diverge.
    let installed = top_level_string(&tunneld_toml, "preview_socket").expect("install writes it");
    strip_preview_socket(&tunneld_toml);
    strip_preview_socket(&cp_toml);

    dry_run_update_deploy(&script, dir.path());

    assert_eq!(
        top_level_string(&tunneld_toml, "preview_socket").as_deref(),
        Some(installed.as_str()),
        "the update must add preview_socket to tunneld.toml at the top level"
    );
    assert_eq!(
        top_level_string(&cp_toml, "preview_socket").as_deref(),
        Some(installed.as_str()),
        "the update must add preview_socket to cp.toml at the top level"
    );
    tunneld::config::Config::load(&tunneld_toml)
        .expect("the updated tunneld.toml must still parse into Config");

    // A repeated insert must leave bytes unchanged. Duplicate TOML keys make the config
    // fail to parse.
    let after_first = (
        std::fs::read_to_string(&tunneld_toml).unwrap(),
        std::fs::read_to_string(&cp_toml).unwrap(),
    );
    dry_run_update_deploy(&script, dir.path());
    assert_eq!(
        (
            std::fs::read_to_string(&tunneld_toml).unwrap(),
            std::fs::read_to_string(&cp_toml).unwrap(),
        ),
        after_first,
        "a second update must leave the configs byte-identical"
    );
}

/// The desk-update script preserves an operator-selected socket path. As with
/// `browse_root`, only add a value when the key is absent.
#[test]
fn update_deploy_leaves_an_operator_chosen_preview_socket_alone() {
    let script = update_deploy_sh();
    let dir = installer_fixture::scratch().unwrap();
    dry_run_install(dir.path());

    let tunneld_toml = dir.path().join("tunneld.toml");
    let cp_toml = dir.path().join("cp.toml");
    let chosen = dir.path().join("state/elsewhere.sock");
    let chosen = chosen.to_str().unwrap().to_string();
    for f in [&tunneld_toml, &cp_toml] {
        let text = std::fs::read_to_string(f).unwrap();
        let edited: String = text
            .lines()
            .map(|l| {
                if l.trim_start().starts_with("preview_socket") {
                    format!("preview_socket = \"{chosen}\"\n")
                } else {
                    format!("{l}\n")
                }
            })
            .collect();
        std::fs::write(f, edited).unwrap();
    }

    dry_run_update_deploy(&script, dir.path());

    assert_eq!(
        top_level_string(&tunneld_toml, "preview_socket").as_deref(),
        Some(chosen.as_str()),
        "an existing preview_socket in tunneld.toml must be left as the operator set it"
    );
    assert_eq!(
        top_level_string(&cp_toml, "preview_socket").as_deref(),
        Some(chosen.as_str()),
        "an existing preview_socket in cp.toml must be left as the operator set it"
    );
}

/// A missing `browse_root` must be added only as a commented example. An uncommented
/// example would enable phone launching in a directory the operator never selected and may
/// not have.
///
/// Mutation: write the example line without its leading `# ` in
/// `update-deploy.sh` — the key becomes a real top-level value and this fails.
#[test]
fn update_deploy_adds_a_missing_browse_root_only_as_a_comment() {
    let script = update_deploy_sh();
    let dir = installer_fixture::scratch().unwrap();
    dry_run_install(dir.path());

    let cp_toml = dir.path().join("cp.toml");
    let text = std::fs::read_to_string(&cp_toml).unwrap();
    let kept: String = text
        .lines()
        .filter(|l| !l.contains("browse_root ="))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(&cp_toml, kept).unwrap();
    assert!(top_level_string(&cp_toml, "browse_root").is_none());

    dry_run_update_deploy(&script, dir.path());

    assert!(
        top_level_string(&cp_toml, "browse_root").is_none(),
        "the update must not write a browse_root value the operator never chose"
    );
    let after = std::fs::read_to_string(&cp_toml).unwrap();
    assert!(
        after
            .lines()
            .any(|l| l == r#"# browse_root = "/home/you/Programs""#),
        "the update must leave the commented example behind: {after}"
    );
}

/// The insert requires the WireGuard banner or `[wg]` header. With neither anchor, an
/// unchecked `awk` pass can copy the config unchanged and `mv` can succeed, falsely
/// announcing an added key. Missing optional keys also permit startup, so restart success
/// cannot detect this failure. Assert refusal and unchanged config.
///
/// Mutation: delete the `else die` branch from `insert_top_level` (falling
/// back to the `[wg]` awk pass on a file with no `[wg]`) — the script exits 0
/// and this fails on the exit status.
#[test]
fn update_deploy_refuses_a_tunneld_config_it_cannot_insert_into() {
    let script = update_deploy_sh();
    let dir = installer_fixture::scratch().unwrap();
    dry_run_install(dir.path());

    let tunneld_toml = dir.path().join("tunneld.toml");
    strip_preview_socket(&tunneld_toml);
    strip_preview_socket(&dir.path().join("cp.toml"));
    let no_anchor = "listen = \"127.0.0.1:9443\"\nkeys_path = \"/etc/tunel/state/keys.json\"\n";
    std::fs::write(&tunneld_toml, no_anchor).unwrap();

    let output = try_update_deploy(&script, dir.path());

    assert!(
        !output.status.success(),
        "update-deploy.sh must refuse a config it has no anchor in, not report success: \
         stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("REFUSING"),
        "the refusal must say so on stderr: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&tunneld_toml).unwrap(),
        no_anchor,
        "a refused insert must leave the config exactly as it found it"
    );
    // Refuse before either config changes. Editing the control plane first would leave a
    // partially applied socket update when the daemon config has no insertion anchor.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("added"),
        "the refusal must come before any edit, and announce none: {stdout}"
    );
    assert!(
        top_level_string(&dir.path().join("cp.toml"), "preview_socket").is_none(),
        "cp.toml was edited by a run that then refused"
    );
}

/// An unwritable prefix must fail at backup rather than print successful config additions.
/// Without checked backup, `awk` redirection and `mv` failures, a non-root run against
/// `/etc/tunel` was observed to report additions without changing files.
///
/// Mutation: drop the `|| die` from `backup_config` — the script runs to
/// completion, prints its success lines and exits 0, and this fails.
#[test]
fn update_deploy_refuses_a_prefix_it_cannot_write() {
    let script = update_deploy_sh();
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipping: running as root, which can write an unwritable directory");
        return;
    }
    let dir = installer_fixture::scratch().unwrap();
    dry_run_install(dir.path());

    let cp_toml = dir.path().join("cp.toml");
    let before = std::fs::read_to_string(&cp_toml).unwrap();
    strip_preview_socket(&cp_toml);
    strip_preview_socket(&dir.path().join("tunneld.toml"));
    let stripped = std::fs::read_to_string(&cp_toml).unwrap();
    assert_ne!(before, stripped);
    // Readable and traversable, not writable: the files can be opened and
    // read, but no backup can be created beside them.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();

    let output = try_update_deploy(&script, dir.path());

    // Restore before asserting, or the tempdir cannot be cleaned up.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(
        !output.status.success(),
        "update-deploy.sh must refuse a prefix it cannot write: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("REFUSING"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Use a boolean assertion to avoid printing multi-kilobyte configs twice and obscuring
    // the differing line.
    let after = std::fs::read_to_string(&cp_toml).unwrap();
    assert!(
        after == stripped,
        "a refused edit must leave the config exactly as it found it \
         ({} bytes before, {} after; preview_socket now {:?})",
        stripped.len(),
        after.len(),
        top_level_string(&cp_toml, "preview_socket")
    );
}

/// Phone bundles carry binaries, PWA assets and metadata, never config files. Preview
/// therefore needs matching derived defaults when no key is configured. Use rendered
/// configs: the correct bases are `unix_socket` and `tunnel_socket`, both in writable
/// `state/`. The control plane’s `adapter_socket` is in `state-cp/`, outside the daemon’s
/// write grant. A failed handoff has no preview-specific refusal frame, so a mismatched path
/// can leave the app waiting for its deadline.
///
/// Mutation: derive `tunel-cp`'s default from `adapter_socket` — the two
/// daemons then name `state-cp/preview.sock` and `state/preview.sock`, and
/// this fails on the equality below rather than on either value alone.
#[test]
fn both_daemons_default_the_preview_socket_to_one_path_when_neither_config_names_it() {
    let dir = installer_fixture::scratch().unwrap();
    dry_run_install(dir.path());

    let tunneld_toml = dir.path().join("tunneld.toml");
    let cp_toml = dir.path().join("cp.toml");
    strip_preview_socket(&tunneld_toml);
    strip_preview_socket(&cp_toml);

    let expected = dir.path().join("state/preview.sock");

    let tunneld_cfg =
        tunneld::config::Config::load(&tunneld_toml).expect("a config predating the key must load");
    assert_eq!(
        tunneld_cfg.preview_socket.as_deref(),
        Some(expected.as_path()),
        "tunneld must fall back to the socket beside its own unix_socket"
    );

    let cp_text = std::fs::read_to_string(&cp_toml).unwrap();
    let cp_cfg = tunel_cp::daemon::CpConfig::from_toml_str(&cp_text)
        .expect("a config predating the key must load");
    assert_eq!(
        cp_cfg.preview_socket.as_deref(),
        Some(expected.as_path()),
        "tunel-cp must fall back to the socket beside its own tunnel_socket"
    );

    assert_eq!(
        tunneld_cfg.preview_socket, cp_cfg.preview_socket,
        "the daemon that binds the socket and the one that dials it must agree \
         about where it is when neither was told"
    );
}

/// The installer rejects a missing WireGuard helper before provisioning can change
/// identity material. Its install occurs in the privileged block, which dry runs skip.
///
/// Mutation: delete the `tunel-wg-helper` pre-flight `-x` check. Under
/// `DRY_RUN` the helper is never installed, so the run then succeeds and
/// provisions, and both assertions fail.
#[test]
fn dry_run_install_requires_the_tunel_wg_helper_sibling_before_provisioning() {
    let dir = installer_fixture::scratch().unwrap();
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

    let bin_dir = installer_fixture::scratch().unwrap();
    let tunneld = bin_dir.path().join("tunneld");
    std::fs::copy(env!("CARGO_BIN_EXE_tunneld"), &tunneld).unwrap();
    std::fs::set_permissions(&tunneld, std::fs::Permissions::from_mode(0o755)).unwrap();
    let updated = bin_dir.path().join("tunel-updated");
    std::fs::write(&updated, b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&updated, std::fs::Permissions::from_mode(0o755)).unwrap();

    let output = Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", installer_fixture::path())
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", &tunneld)
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh");

    assert!(
        !output.status.success(),
        "install.sh must refuse when tunel-wg-helper has no sibling binary"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("tunel-wg-helper") && stderr.contains("not found"),
        "stderr should name the missing sibling: {stderr}"
    );
    assert!(
        !dir.path().join("vapid_pub.txt").exists(),
        "provisioning must not have started"
    );
}

/// Compare the installed AppArmor profile byte for byte because its text defines the
/// sandbox’s namespace grant.
const SANDBOX_PROFILE: &str = "abi <abi/4.0>,
include <tunables/global>
profile tunel-sandbox /usr/local/bin/tunel-sandbox flags=(unconfined) {
  userns,
  include if exists <local/tunel-sandbox>
}
";

fn current_user() -> String {
    let out = Command::new("id").arg("-un").output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn current_group() -> String {
    let out = Command::new("id").arg("-gn").output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Stub the parser’s exit status to avoid depending on the host’s AppArmor policy.
fn parser_stub(status: i32) -> tempfile::TempDir {
    let dir = installer_fixture::scratch().unwrap();
    let stub = dir.path().join("apparmor_parser");
    std::fs::write(
        &stub,
        format!("#!/bin/sh\necho stub parser >&2\nexit {status}\n"),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

/// The helper reuses an accepting parser when parser behavior is not under test,
/// isolating tests from host policy.
fn passing_parser_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| parser_stub(0).keep())
}

fn path_with(stub: &Path) -> String {
    format!("{}:{}", stub.display(), std::env::var("PATH").unwrap())
}

fn dry_run_install_with_parser(prefix: &Path, stub: &Path) -> std::process::Output {
    let repo_root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    Command::new("bash")
        .arg(format!("{repo_root}/install.sh"))
        .env("DRY_RUN", "1")
        .env("PATH", path_with(stub))
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", prefix)
        .env("SHARE_DIR", prefix.join("share"))
        .env("UPDATER_STORE", prefix.join("updater-store"))
        .env("HOST", "10.7.0.1")
        .env("OPERATOR", current_user())
        .env("WG_ENDPOINT", "vpn.example.com:51820")
        .env("TUNNELD_BIN", tunneld_bin_with_updated_sibling())
        .env("CLAUDE_BIN", "/opt/harness/claude")
        .env("SKIP_PWA_BUILD", "1")
        .output()
        .expect("run install.sh")
}

fn dry_run_update_with_parser(
    prefix: &Path,
    stub: &Path,
    operator: Option<&str>,
) -> std::process::Output {
    let mut cmd = Command::new("bash");
    cmd.arg(update_deploy_sh())
        .env("DRY_RUN", "1")
        .env("PATH", path_with(stub))
        .env("APPARMOR_KERNEL", "1")
        .env("PREFIX", prefix)
        .env("SHARE_DIR", prefix.join("share"))
        .env("UPDATER_STORE", prefix.join("updater-store"))
        .env("UPDATER_STORE", prefix.join("no-updater-store"))
        .env_remove("SUDO_USER")
        .env_remove("OPERATOR");
    if let Some(op) = operator {
        cmd.env("OPERATOR", op);
    }
    cmd.output().expect("run update-deploy.sh")
}

/// Both installers must preserve the exact AppArmor grant and announce root ownership, mode
/// `0750` and the operator’s primary group.
///
/// Mutation: change `0750` to `0755` in `scripts/install-sandbox.sh`'s dry-run
/// line, or edit a line of `deploy/apparmor/tunel-sandbox`. Run: the mode
/// assertion, or the byte comparison, fails.
#[test]
fn both_installers_render_the_sandbox_profile_and_its_mode_and_group() {
    let stub = parser_stub(0);
    let expected_line = format!("install -m 0750 -o root -g {} ", current_group());

    let install_dir = installer_fixture::scratch().unwrap();
    let out = dry_run_install_with_parser(install_dir.path(), stub.path());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let update_dir = installer_fixture::scratch().unwrap();
    dry_run_install(update_dir.path());
    let out_update =
        dry_run_update_with_parser(update_dir.path(), stub.path(), Some(&current_user()));
    assert!(
        out_update.status.success(),
        "{}",
        String::from_utf8_lossy(&out_update.stderr)
    );

    for (name, dir, out) in [
        ("install.sh", install_dir.path(), &out),
        ("update-deploy.sh", update_dir.path(), &out_update),
    ] {
        let rendered = std::fs::read_to_string(dir.join("tunel-sandbox.apparmor")).unwrap();
        assert_eq!(
            rendered, SANDBOX_PROFILE,
            "{name} rendered a different profile"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(&expected_line),
            "{name} must name the mode and group: {stdout}"
        );
        assert!(
            stdout.contains("/usr/local/bin/tunel-sandbox"),
            "{name}: {stdout}"
        );
    }
}

/// A failed profile check must stop both installers. The desk update must leave config
/// edits and restarts unreached.
///
/// Mutation: append `|| true` to the helper call in `update-deploy.sh` (or in
/// `install.sh`). Run: that script exits 0 and, for the update, reaches the
/// restart step and edits `cp.toml`.
#[test]
fn a_parser_that_fails_stops_both_installers_before_any_restart() {
    let stub = parser_stub(1);

    let install_dir = installer_fixture::scratch().unwrap();
    let out = dry_run_install_with_parser(install_dir.path(), stub.path());
    assert!(
        !out.status.success(),
        "install.sh went on: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("install.sh done"),
        "install.sh finished despite the failed load"
    );

    let update_dir = installer_fixture::scratch().unwrap();
    dry_run_install(update_dir.path());
    strip_preview_socket(&update_dir.path().join("cp.toml"));
    strip_preview_socket(&update_dir.path().join("tunneld.toml"));
    let before = std::fs::read_to_string(update_dir.path().join("cp.toml")).unwrap();
    let out = dry_run_update_with_parser(update_dir.path(), stub.path(), Some(&current_user()));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "update-deploy.sh went on: {stdout}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Nothing has been restarted"),
        "it must say so: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !stdout.contains("skipping the web app and the restart"),
        "{stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(update_dir.path().join("cp.toml")).unwrap(),
        before
    );
}

/// Compile-check the profile before announcing any replacement. A failing check must report
/// no install step.
///
/// Mutation: move the check below the `would run: install` lines in
/// `scripts/install-sandbox.sh`'s dry run. Run: the order assertion fails,
/// and with the failing parser an install line is printed.
#[test]
fn the_sandbox_helper_checks_the_new_profile_before_replacing_anything() {
    let helper = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/install-sandbox.sh"
    );
    for status in [0, 1] {
        let stub = installer_fixture::scratch().unwrap();
        let calls = stub.path().join("calls");
        let parser = stub.path().join("apparmor_parser");
        std::fs::write(
            &parser,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nexit {status}\n",
                calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&parser, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = installer_fixture::scratch().unwrap();
        let out = Command::new("bash")
            .arg(helper)
            .env(
                "CP_BIN",
                installer_fixture::binaries()
                    .parent()
                    .unwrap()
                    .join("tunel-cp"),
            )
            .env("DRY_RUN", "1")
            .env("PATH", path_with(stub.path()))
            .env("APPARMOR_KERNEL", "1")
            .env("PREFIX", dir.path())
            .env("SHARE_DIR", dir.path().join("share"))
            .env("UPDATER_STORE", dir.path().join("updater-store"))
            .env("OPERATOR", current_user())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let called = std::fs::read_to_string(&calls).unwrap_or_default();
        assert!(
            called
                .lines()
                .next()
                .is_some_and(|l| l.starts_with("-QT -r ")),
            "status {status}: the check was not run first, compile-only: {called:?}"
        );
        let check = stdout
            .find("running the check first: apparmor_parser -QT -r ")
            .unwrap_or_else(|| panic!("status {status}: the check is not said: {stdout}"));
        if status == 0 {
            assert!(out.status.success(), "{stdout}{stderr}");
            let install = stdout
                .find("would run: install ")
                .unwrap_or_else(|| panic!("{stdout}"));
            assert!(
                check < install,
                "the check comes after an install: {stdout}"
            );
        } else {
            assert!(!out.status.success(), "a refused profile went on: {stdout}");
            assert!(
                !stdout.contains("would run: install "),
                "a refused profile still reached an install: {stdout}"
            );
            assert!(
                stderr.contains("Nothing has been installed or restarted"),
                "{stderr}"
            );
        }
    }
}

/// Refuse a missing operator or root without changing config.
///
/// Mutation: the script's own two OPERATOR checks and the helper's duplicate
/// of them each refuse on their own, so removing one set leaves this test
/// passing. Removing the update script's checks and the helper's `root` check
/// together fails the root case.
#[test]
fn update_deploy_refuses_without_an_operator_or_with_root() {
    let stub = parser_stub(0);
    for operator in [None, Some("root")] {
        let dir = installer_fixture::scratch().unwrap();
        dry_run_install(dir.path());
        strip_preview_socket(&dir.path().join("cp.toml"));
        strip_preview_socket(&dir.path().join("tunneld.toml"));
        let before = std::fs::read_to_string(dir.path().join("cp.toml")).unwrap();
        let out = dry_run_update_with_parser(dir.path(), stub.path(), operator);
        assert!(!out.status.success(), "{operator:?} must be refused");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("OPERATOR"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("cp.toml")).unwrap(),
            before
        );
    }
}

/// A dry run must stop after config edits and the skip message, before copying the app,
/// changing ownership or restarting the daemon.
///
/// Mutation: delete the DRY_RUN `exit 0` that follows the config edits. Run:
/// the output reaches `== web app ==` and `== restarting tunneld ==`.
#[test]
fn update_deploy_dry_run_stops_before_the_web_app_and_the_restart() {
    let dir = installer_fixture::scratch().unwrap();
    dry_run_install(dir.path());
    let out = try_update_deploy(&update_deploy_sh(), dir.path());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("== DRY_RUN: skipping the web app and the restart =="),
        "{stdout}"
    );
    assert!(!stdout.contains("== web app =="), "{stdout}");
    assert!(!stdout.contains("== restarting tunneld =="), "{stdout}");
}

/// Without kernel AppArmor, skip the profile and never invoke even a failing parser. With
/// AppArmor, environment overrides apply only under `DRY_RUN`. Real installs use the
/// shipped profile and fixed destination.
///
/// Mutations, each applied and each failing this test: treat
/// `APPARMOR_KERNEL=0` as present (the failing stub is consulted); restore a
/// `${PROFILE_SRC:-...}` default outside the DRY_RUN branch (the fixed-line
/// and no-default assertions fail); read `APPARMOR_KERNEL` with its DRY_RUN
/// condition removed (the guard assertion fails).
#[test]
fn the_sandbox_helper_skips_a_kernel_without_apparmor_and_pins_its_real_paths() {
    let stub = parser_stub(1);
    let dir = installer_fixture::scratch().unwrap();
    let helper = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/install-sandbox.sh"
    );
    let out = Command::new("bash")
        .arg(helper)
        .env(
            "CP_BIN",
            installer_fixture::binaries()
                .parent()
                .unwrap()
                .join("tunel-cp"),
        )
        .env("DRY_RUN", "1")
        .env("PATH", path_with(stub.path()))
        .env("APPARMOR_KERNEL", "0")
        .env("PREFIX", dir.path())
        .env("SHARE_DIR", dir.path().join("share"))
        .env("UPDATER_STORE", dir.path().join("updater-store"))
        .env("OPERATOR", current_user())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("this kernel has no AppArmor"));

    let text = std::fs::read_to_string(helper).unwrap();
    // Real installs must not let the caller’s environment select the root-installed profile
    // or destination.
    assert!(
        text.contains("\nPROFILE_SRC=\"$HERE/../deploy/apparmor/tunel-sandbox\"\n"),
        "the real profile source must be the one fixed line"
    );
    assert!(
        text.contains("\nPROFILE_DST=/etc/apparmor.d/tunel-sandbox\n"),
        "the destination must be fixed"
    );
    assert_eq!(
        text.matches("${PROFILE_SRC:-").count(),
        0,
        "no default for the profile source may come from the environment"
    );
    assert!(
        !text.contains("APPARMOR_DIR"),
        "the destination must not be overridable"
    );
    for (name, line) in [
        (
            "PROFILE_SRC_OVERRIDE",
            "    PROFILE_SRC=\"${PROFILE_SRC_OVERRIDE:-$PROFILE_SRC}\"",
        ),
        ("APPARMOR_KERNEL", "    have_apparmor=\"$APPARMOR_KERNEL\""),
    ] {
        assert_eq!(
            text.matches(name).count(),
            if name == "APPARMOR_KERNEL" { 2 } else { 1 },
            "{name}"
        );
        let at = text.find(line).unwrap_or_else(|| panic!("{name}: {line}"));
        let before = &text[..at];
        let guard = before
            .rfind("if [ -n \"${DRY_RUN:-}\" ]")
            .unwrap_or_else(|| panic!("{name} has no DRY_RUN guard"));
        assert!(
            !before[guard..].contains("\nfi\n"),
            "{name} is read outside its DRY_RUN guard"
        );
    }
}

/// The desk update must end with the user-unit restart instruction. It does not restart
/// `tunel-cp`, so a running control plane can refuse launches after a sandbox interface
/// change. Tests in `launcher.rs` establish the fixed refusal message and absence of
/// unconfined launches.
///
/// Mutation: delete the closing lines of `update-deploy.sh`. Run: this fails.
#[test]
fn update_deploy_ends_by_naming_the_control_plane_restart() {
    let text = std::fs::read_to_string(update_deploy_sh()).unwrap();
    let tail = text
        .rsplit("echo \"== restarting tunneld ==\"")
        .next()
        .unwrap();
    assert!(tail.contains("systemctl --user restart tunel-cp"), "{tail}");
    assert!(
        tail.contains("launching a resident or an app may be refused"),
        "{tail}"
    );
}

fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Runtime tools only, so a fallback to either harness or build tool is visible.
fn runtime_path(destination: &Path) {
    std::fs::create_dir_all(destination).unwrap();
    for name in [
        "bash",
        "sh",
        "env",
        "cat",
        "cp",
        "mv",
        "mkdir",
        "install",
        "chmod",
        "chown",
        "find",
        "sed",
        "awk",
        "grep",
        "date",
        "id",
        "stat",
        "sha256sum",
        "python3",
        "getent",
        "dirname",
    ] {
        let source = Path::new("/usr/bin").join(name);
        assert!(source.is_file(), "runtime tool {name} missing");
        std::os::unix::fs::symlink(source, destination.join(name)).unwrap();
    }
    installer_fixture::executable(&destination.join("apparmor_parser"), "#!/bin/sh\nexit 0\n");
}

struct ReleaseInstall {
    _scratch: tempfile::TempDir,
    tree: PathBuf,
    prefix: PathBuf,
    share: PathBuf,
    store: PathBuf,
    path: PathBuf,
}

impl ReleaseInstall {
    fn new() -> Self {
        let scratch = installer_fixture::scratch().unwrap();
        let tree = scratch.path().join("release");
        let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        for name in ["scripts", "deploy"] {
            copy_tree(&repo.join(name), &tree.join(name));
        }
        std::fs::copy(repo.join("install.sh"), tree.join("install.sh")).unwrap();
        std::fs::write(tree.join("RELEASE"), "0.1.0\n").unwrap();
        copy_tree(
            installer_fixture::binaries().parent().unwrap(),
            &tree.join("target/release"),
        );
        std::fs::create_dir_all(tree.join("pwa/dist")).unwrap();
        std::fs::write(tree.join("pwa/dist/app.js"), "release app\n").unwrap();
        std::fs::write(tree.join("pwa/dist/sw.js"), "release worker\n").unwrap();
        let path = scratch.path().join("runtime");
        runtime_path(&path);
        Self {
            tree,
            prefix: scratch.path().join("prefix"),
            share: scratch.path().join("share"),
            store: scratch.path().join("updater-store"),
            path,
            _scratch: scratch,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new("/bin/bash");
        command
            .arg(self.tree.join("install.sh"))
            .env_clear()
            .env("PATH", &self.path)
            .env("DRY_RUN", "1")
            .env("PREFIX", &self.prefix)
            .env("SHARE_DIR", &self.share)
            .env("UPDATER_STORE", &self.store)
            .env("APPARMOR_KERNEL", "1")
            .env("OPERATOR", current_user())
            .env("WG_ENDPOINT", "vpn.example.com:51820")
            .env("CLAUDE_BIN", "/opt/harness/claude");
        command
    }

    fn install(&self) -> std::process::Output {
        successful(self.command())
    }
}

fn successful(mut command: Command) -> std::process::Output {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn identity_hashes(prefix: &Path) -> Vec<Vec<u8>> {
    use sha2::{Digest, Sha256};
    ["ca.crt", "tls.key", "wg_server.key", "vapid.pem"]
        .iter()
        .map(|name| Sha256::digest(std::fs::read(prefix.join(name)).unwrap()).to_vec())
        .collect()
}

fn tree_hash(path: &Path) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    fn append(path: &Path, hash: &mut Sha256) {
        let metadata = std::fs::metadata(path).unwrap();
        hash.update(metadata.permissions().mode().to_le_bytes());
        if metadata.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(path)
                .unwrap()
                .map(Result::unwrap)
                .collect();
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                hash.update(entry.file_name().as_encoded_bytes());
                append(&entry.path(), hash);
            }
        } else {
            hash.update(std::fs::read(path).unwrap());
        }
    }
    let mut hash = Sha256::new();
    append(path, &mut hash);
    hash.finalize().to_vec()
}

#[test]
fn prebuilt_tree_installs_without_cargo_or_npm() {
    let install = ReleaseInstall::new();
    for name in ["cargo", "npm"] {
        installer_fixture::executable(
            &install.path.join(name),
            &format!(
                "#!/bin/sh\necho called > '{}'\nexit 97\n",
                install.tree.join(name).display()
            ),
        );
    }
    let output = install.install();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!(
            "set codex_bin to its absolute path in {}/cp.toml",
            install.prefix.display()
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "systemctl --user restart tunel-cp as {}",
            current_user()
        )),
        "{stderr}"
    );
    assert!(!stderr.contains("Re-run with CODEX_BIN="), "{stderr}");
    assert_eq!(
        std::fs::read(install.prefix.join("pwa/app.js")).unwrap(),
        b"release app\n"
    );
    assert_eq!(
        std::fs::read(install.prefix.join("pwa/sw.js")).unwrap(),
        b"release worker\n"
    );
    assert!(!install.tree.join("cargo").exists());
    assert!(!install.tree.join("npm").exists());
}

#[test]
fn update_mode_keeps_both_configs_and_the_identity() {
    let install = ReleaseInstall::new();
    install.install();
    let metadata = install.prefix.join("installed.json");
    let mut previous: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&metadata).unwrap()).unwrap();
    previous["parts"]["units"] = serde_json::json!(1);
    std::fs::write(&metadata, serde_json::to_vec(&previous).unwrap()).unwrap();
    for name in ["cp.toml", "tunneld.toml"] {
        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(install.prefix.join(name))
                .unwrap(),
            "# operator line"
        )
        .unwrap();
    }
    let hashes = identity_hashes(&install.prefix);
    let configs: Vec<_> = ["cp.toml", "tunneld.toml"]
        .iter()
        .map(|name| std::fs::read(install.prefix.join(name)).unwrap())
        .collect();
    // Set invalid first-install inputs too: update must ignore, not validate, them.
    let mut command = install.command();
    command
        .env("WG_ENDPOINT", "invalid")
        .env("HOST", "changed")
        .env("WG_ADDR", "bad")
        .env("BROWSE_ROOT", "bad|root")
        .env("CLAUDE_BIN", "bad")
        .env("CODEX_BIN", "bad")
        .env("DYNDNS", "1");
    let output = successful(command);
    assert_eq!(identity_hashes(&install.prefix), hashes);
    for (name, before) in ["cp.toml", "tunneld.toml"].iter().zip(configs) {
        assert_eq!(std::fs::read(install.prefix.join(name)).unwrap(), before);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("configs were kept as they are"), "{stdout}");
    for name in ["cp.toml", "tunneld.toml"] {
        assert!(
            stdout.contains(install.prefix.join(name).to_str().unwrap()),
            "{stdout}"
        );
    }
    assert!(!stdout.contains("dyndns-update.timer"), "{stdout}");
    assert!(
        stdout.find("would atomically publish").unwrap()
            < stdout.find("check-private-tmp").unwrap()
    );
    let updated: serde_json::Value =
        serde_json::from_slice(&std::fs::read(metadata).unwrap()).unwrap();
    assert_eq!(updated["parts"]["units"], 2);
}

#[test]
fn update_needs_no_provisioning_input() {
    let install = ReleaseInstall::new();
    install.install();
    let mut command = install.command();
    for name in [
        "WG_ENDPOINT",
        "HOST",
        "WG_ADDR",
        "BROWSE_ROOT",
        "CLAUDE_BIN",
        "CODEX_BIN",
    ] {
        command.env_remove(name);
    }
    successful(command);
}

#[test]
fn update_adds_a_missing_key_without_touching_the_rest() {
    let install = ReleaseInstall::new();
    install.install();
    let config = install.prefix.join("cp.toml");
    let before = std::fs::read_to_string(&config).unwrap();
    strip_preview_socket(&config);
    let stripped = std::fs::read_to_string(&config).unwrap();
    install.install();
    assert_eq!(
        top_level_string(&config, "preview_socket"),
        Some(
            install
                .prefix
                .join("state/preview.sock")
                .display()
                .to_string()
        )
    );
    let after = std::fs::read_to_string(&config).unwrap();
    assert!(after.starts_with(&stripped), "existing lines changed");
    assert_ne!(before, stripped);
}

#[test]
fn update_refuses_while_a_phone_deploy_is_being_checked() {
    let install = ReleaseInstall::new();
    install.install();
    std::fs::create_dir_all(&install.store).unwrap();
    std::fs::write(install.store.join("watchdog.json"), "{}").unwrap();
    let before = (tree_hash(&install.prefix), tree_hash(&install.share));
    let output = install.command().output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("a phone-approved deploy is still being checked"),
        "{stderr}"
    );
    assert_eq!(
        (tree_hash(&install.prefix), tree_hash(&install.share)),
        before
    );
}

#[test]
fn update_refuses_another_operator() {
    let install = ReleaseInstall::new();
    install.install();
    let before = (tree_hash(&install.prefix), tree_hash(&install.share));
    let other = if current_user() == "nobody" {
        "daemon"
    } else {
        "nobody"
    };
    let output = install.command().env("OPERATOR", other).output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(other) && stderr.contains(&current_user()),
        "{stderr}"
    );
    assert_eq!(
        (tree_hash(&install.prefix), tree_hash(&install.share)),
        before
    );
}

#[test]
fn a_partial_first_install_is_resumed() {
    let install = ReleaseInstall::new();
    let status = Command::new(env!("CARGO_BIN_EXE_tunneld"))
        .args(["provision", "--host", "10.7.0.1", "--out-dir"])
        .arg(&install.prefix)
        .status()
        .unwrap();
    assert!(status.success());
    let hashes = identity_hashes(&install.prefix);
    let output = install.install();
    assert_eq!(identity_hashes(&install.prefix), hashes);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("preserving the existing server identity")
    );
    for name in ["cp.toml", "tunneld.toml", "state-cp"] {
        assert!(install.prefix.join(name).exists(), "{name}");
    }
}

#[test]
fn reprovision_is_a_first_install() {
    let install = ReleaseInstall::new();
    install.install();
    let hashes = identity_hashes(&install.prefix);
    let output = install
        .command()
        .env("REPROVISION", "1")
        .env_remove("WG_ENDPOINT")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("WG_ENDPOINT is not set"));
    assert_eq!(identity_hashes(&install.prefix), hashes);
}

#[test]
fn codex_only_host_installs() {
    let install = ReleaseInstall::new();
    let mut command = install.command();
    command
        .env_remove("CLAUDE_BIN")
        .env("CODEX_BIN", "/opt/harness/codex");
    let output = successful(command);
    assert_eq!(
        top_level_string(&install.prefix.join("cp.toml"), "codex_bin").as_deref(),
        Some("/opt/harness/codex")
    );
    assert_eq!(
        top_level_string(&install.prefix.join("cp.toml"), "claude_bin").as_deref(),
        Some("claude")
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Claude Code was not found"));
}

#[test]
fn no_harness_at_all_is_refused() {
    let install = ReleaseInstall::new();
    let output = install
        .command()
        .env_remove("CLAUDE_BIN")
        .env_remove("CODEX_BIN")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("CLAUDE_BIN") && stderr.contains("CODEX_BIN"),
        "{stderr}"
    );
}

#[test]
fn subnet_base_follows_wg_addr() {
    let install = ReleaseInstall::new();
    let mut command = install.command();
    command.env("WG_ADDR", "10.8.0.1");
    let output = successful(command);
    let config = tunneld::config::Config::load(&install.prefix.join("tunneld.toml")).unwrap();
    assert_eq!(config.wg.subnet_base, "10.8.0");
    assert!(String::from_utf8_lossy(&output.stdout).contains("10.8.0.1/24"));
}

#[test]
fn installed_json_records_the_parts() {
    let install = ReleaseInstall::new();
    install.install();
    let path = install.prefix.join("installed.json");
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        record,
        serde_json::json!({"schema":1, "version":"0.1.0", "operator":current_user(), "parts":{"sandbox_interface":1,"updater":1,"wg_helper":1,"units":2,"config":1}})
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o644
    );
    let output = install
        .command()
        .env("TUNEL_TEST_ONLY_WG_HELPER_FAIL", "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(record["parts"]["wg_helper"], 0);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let closing = stdout
        .split("== install.sh done ==\n")
        .nth(1)
        .unwrap()
        .trim_start();
    assert!(
        closing
            .lines()
            .next()
            .unwrap()
            .contains("/usr/local/share/tunel/scripts/install-wg-helper.sh"),
        "{closing}"
    );
}

#[test]
fn installed_helpers_find_their_binaries() {
    let install = ReleaseInstall::new();
    install.install();
    for name in ["install-wg-helper.sh", "install-updater.sh"] {
        assert!(install.share.join("scripts").join(name).is_file());
    }
    for name in ["tunel-wg-helper", "tunel-updated"] {
        assert_eq!(
            std::fs::metadata(install.share.join("target/release").join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
    }
}

#[test]
fn running_from_share_dir_skips_the_copy() {
    let install = ReleaseInstall::new();
    install.install();
    let before = tree_hash(&install.share);
    let command = install.command();
    let mut installed = Command::new("/bin/bash");
    installed.arg(install.share.join("install.sh"));
    installed.env_clear();
    installed.envs(
        command
            .get_envs()
            .filter_map(|(name, value)| value.map(|value| (name, value))),
    );
    let output = successful(installed);
    assert!(String::from_utf8_lossy(&output.stdout).contains("share copy skipped"));
    assert_eq!(tree_hash(&install.share), before);
}

#[test]
fn dry_run_needs_share_dir() {
    let install = ReleaseInstall::new();
    let output = install.command().env_remove("SHARE_DIR").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("DRY_RUN needs SHARE_DIR"));
    assert!(!install.prefix.exists());
}

#[test]
fn dyndns_only_when_asked() {
    let install = ReleaseInstall::new();
    let output = install.install();
    assert!(!String::from_utf8_lossy(&output.stdout).contains("dyndns"));
    assert!(!install.prefix.join("dyndns-update.sh").exists());
    assert!(!install.prefix.join("dyndns-update.env").exists());
    let asked = ReleaseInstall::new();
    let mut command = asked.command();
    command.env("DYNDNS", "1");
    let output = successful(command);
    assert!(String::from_utf8_lossy(&output.stdout).contains("dyndns-update.timer"));
}

#[test]
fn relogin_needed_exits_10() {
    let install = ReleaseInstall::new();
    let output = install
        .command()
        .env("TUNEL_TEST_ONLY_MANAGER_LACKS_GROUP", "1")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(10),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(install.prefix.join("installed.json").is_file());
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains("Restart this computer before launching a resident from your phone."));
}
