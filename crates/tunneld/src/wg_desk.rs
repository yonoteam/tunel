//! Adding and removing one WireGuard peer, as root at the desk.
//!
//! `wg-enroll`, `wg-revoke`, the desk `revoke` and `add-device` all do one of
//! these two things, and each does it as a read of `wg0.conf`, a decision made
//! from what was read, and a write. Every one of them holds the shared
//! [`tunel_wg_helper::wg_lock`] from the read to the write, so two of them
//! cannot hand out one address or put back a block the other removed.
//!
//! The `wg` binary is always a parameter. Choosing what root executes is the
//! operator's, through the command's own flag, and a test points it at a stub.

use anyhow::Context;
// Every `wg` runs in a process group of its own, so a Ctrl-C at the terminal
// reaches only the command that asked for it. A `wg set` killed by the same
// keypress would leave a peer on the interface with nothing said about it.
use std::os::unix::process::CommandExt as _;
use std::path::Path;

/// A peer that is now on the interface and in the config.
#[derive(Debug, Clone)]
pub struct Enrolled {
    pub client_pub: String,
    pub device_ip: String,
    pub iface: String,
    /// The WireGuard app's whole config, private key included. Printed once
    /// and stored nowhere.
    pub client_config: String,
}

/// The interface a config file configures: `wg0.conf` is `wg0`.
pub fn iface_of(wg_conf: &Path) -> String {
    wg_conf
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wg0")
        .to_string()
}

/// Reads a config that may not exist yet as empty.
pub fn read_conf(path: &Path) -> anyhow::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Allocates the next tunnel address, appends its peer block to `wg_conf`
/// and adds the peer to the live interface, under the shared lock.
///
/// Both a non-zero exit and a failure to spawn `wg` at all roll the append
/// back: the peer's private key is only ever printed by the caller after this
/// returns, so a block left behind on any failure permanently burns that
/// address on a keypair nobody holds.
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
    // Appending a [Peer] block to a file with no [Interface] section
    // produces a config `wg-quick` cannot bring up, and the installer only
    // writes the [Interface] block when wg0.conf does not exist at all, so a
    // half-written file here is never repaired. Refuse instead.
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
    // The date the address-reuse guard reads, recorded when the block is
    // written, because an address can only change hands through an enrolment.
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
        // wg0.conf holds the interface's PrivateKey; never let it be
        // created world-readable (0644 by default).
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

/// How far a removal got before it failed.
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

/// Whether the config named a block for the removed peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOutcome {
    Rewritten,
    NoBlock,
}

/// Takes `peer_pub` off the live interface, then out of the config file.
///
/// The caller holds the shared lock (`_held`) and read `conf_text` under it,
/// so the block dropped here is the block that is on disk.
///
/// **The interface first.** If the file rewrite then fails the device is
/// already off the tunnel and the leftover block is inert until the next
/// `wg-quick up`, which is recoverable at the desk. The other order leaves a
/// device connected with its block gone, which looks like success and is not.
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
