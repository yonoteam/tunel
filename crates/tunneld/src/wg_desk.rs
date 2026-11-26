//! Desk commands `wg-enroll`, `wg-revoke`, `revoke` and `add-device` hold
//! [`tunel_wg_helper::wg_lock`] across the config read, allocation or removal
//! decision, and write. This prevents duplicate address allocation and stale
//! writes that restore a removed peer block.
//!
//! The operator selects the `wg` executable through a command flag. Tests
//! substitute a stub.

use anyhow::Context;
// Run `wg` in its own process group so terminal Ctrl-C reaches the
// calling command only. Interrupting `wg set` could leave an applied peer
// without a reported result.
use std::os::unix::process::CommandExt as _;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Enrolled {
    pub client_pub: String,
    pub device_ip: String,
    pub iface: String,
    /// Contains the private key. Print once and do not persist.
    pub client_config: String,
}

/// Infer the interface from the config filename, with `wg0` as fallback.
pub fn iface_of(wg_conf: &Path) -> String {
    wg_conf
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wg0")
        .to_string()
}

/// The reader treats a missing config as empty and propagates other read
/// failures.
pub fn read_conf(path: &Path) -> anyhow::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Enrolment holds the shared config lock across address allocation, append and
/// live-interface update. Roll back the append on a failed spawn or nonzero
/// `wg` exit: the caller prints the private key only on success, so a leftover
/// block would reserve an address for an undisclosed key.
pub fn enroll(
    cfg: &crate::config::Config,
    wg_conf: &Path,
    wg_command: &str,
    label: &str,
) -> anyhow::Result<Enrolled> {
    use std::io::Write as _;
    let _held = tunel_wg_helper::wg_lock::hold(wg_conf)
        .with_context(|| format!("locking {}", wg_conf.display()))?;
    let conf_text = read_conf(wg_conf)?;
    // Without an `[Interface]` section, the appended config cannot be used
    // by `wg-quick`. The installer only creates that section for a missing
    // file, so refuse an incomplete existing file rather than extending it.
    if !conf_text.lines().any(|l| {
        l.trim_start()
            .to_ascii_lowercase()
            .starts_with("[interface]")
    }) {
        anyhow::bail!(
            "{} has no [Interface] section: the WireGuard interface config must \
             exist before peers can be enrolled into it. Run install.sh (it \
             creates wg0.conf and brings up wg-quick@wg0), or write the \
             [Interface] block by hand, then retry.",
            wg_conf.display()
        );
    }
    let host = crate::wg_enroll::next_free_host(&conf_text, &cfg.wg.subnet_base)?;
    let (client_priv, client_pub) = crate::provision::generate_wg_keypair();
    let device_ip = format!("{}.{}", cfg.wg.subnet_base, host);
    let client_config = crate::wg::render_client_config(
        &client_priv,
        &device_ip,
        &cfg.wg.server_pub,
        &cfg.wg.endpoint,
        cfg.wg.dns.as_deref(),
    );
    // Record enrolment time for the address-reuse guard. Only enrolment
    // can assign this address to another device.
    let peer_block = crate::wg_enroll::render_peer_block(
        &client_pub,
        host,
        &cfg.wg.subnet_base,
        label,
        proto::frame::now_ms(),
    );
    let iface = iface_of(wg_conf);

    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    {
        // The file contains the interface's private key. Apply owner-only mode
        // at creation rather than allowing the default world-readable mode.
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(wg_conf)
        .with_context(|| format!("opening {}", wg_conf.display()))?;
    let preexisting_len = f
        .metadata()
        .with_context(|| format!("statting {}", wg_conf.display()))?
        .len();
    f.write_all(peer_block.as_bytes())?;
    let applied = std::process::Command::new(wg_command)
        .process_group(0)
        .args([
            "set",
            &iface,
            "peer",
            &client_pub,
            "allowed-ips",
            &format!("{device_ip}/32"),
        ])
        .status();
    let failure = match applied {
        Ok(status) if status.success() => None,
        Ok(status) => Some(format!("`wg set` failed for peer {client_pub} ({status})")),
        Err(e) => Some(format!(
            "could not run `wg set` for peer {client_pub}: {e} \
             (is wireguard-tools installed?)"
        )),
    };
    if let Some(reason) = failure {
        f.set_len(preexisting_len).with_context(|| {
            format!(
                "{reason}, and rolling back the appended peer block in {} \
                 also failed",
                wg_conf.display()
            )
        })?;
        anyhow::bail!(
            "{reason}; rolled back the appended peer block in {}",
            wg_conf.display()
        );
    }
    Ok(Enrolled {
        client_pub,
        device_ip,
        iface,
        client_config,
    })
}

#[derive(Debug)]
pub enum RemoveError {
    /// The interface still holds the peer, and the file is unchanged.
    Live(anyhow::Error),
    /// The peer is off the interface, and the file still names its block.
    File(anyhow::Error),
}

impl std::fmt::Display for RemoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoveError::Live(e) | RemoveError::File(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for RemoveError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOutcome {
    Rewritten,
    NoBlock,
}

/// The caller must hold the shared lock and have read `conf_text` under
/// it, so removal uses the current on-disk block.
///
/// Remove the live peer before rewriting the file. A rewrite failure
/// then leaves the device disconnected until `wg-quick up`, allowing
/// desk recovery. Rewriting first could leave an active peer with no
/// config block, falsely suggesting removal succeeded.
pub fn remove_peer_held(
    _held: &proto::lockfile::FileLock,
    paths: &tunel_wg_helper::Paths,
    peer_pub: &str,
    conf_text: &str,
) -> Result<FileOutcome, RemoveError> {
    let status = std::process::Command::new(&paths.wg_command)
        .process_group(0)
        .args(["set", &paths.iface, "peer", peer_pub, "remove"])
        .status()
        .with_context(|| {
            format!(
                "running `{} set {} peer … remove` (is wireguard-tools installed?)",
                paths.wg_command, paths.iface
            )
        })
        .map_err(RemoveError::Live)?;
    if !status.success() {
        return Err(RemoveError::Live(anyhow::anyhow!(
            "`{} set {} peer {peer_pub} remove` failed ({status}); {} is unchanged",
            paths.wg_command,
            paths.iface,
            paths.conf.display()
        )));
    }
    match proto::wg_conf::remove_peer_block(conf_text, peer_pub) {
        Some(rewritten) => {
            proto::lockfile::write_replacing_owned(&paths.conf, rewritten.as_bytes(), None)
                .with_context(|| {
                    format!(
                        "the peer is off {} but {} still names its block; remove it by hand \
                         before the next `wg-quick up` brings the peer back",
                        paths.iface,
                        paths.conf.display()
                    )
                })
                .map_err(RemoveError::File)?;
            Ok(FileOutcome::Rewritten)
        }
        None => Ok(FileOutcome::NoBlock),
    }
}
