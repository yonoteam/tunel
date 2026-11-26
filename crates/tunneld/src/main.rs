use anyhow::Context;
use clap::Parser;
use std::path::PathBuf;
use tunneld::config::Config;
use tunneld::registry::Registry;

#[derive(Parser)]
#[command(name = "tunneld", about = "thin-tunnel daemon")]
enum Cli {
    /// Run the daemon
    Run {
        #[arg(long)]
        config: PathBuf,
    },
    /// Issue a single-use enrollment token (usable while the daemon runs)
    IssueToken {
        #[arg(long)]
        config: PathBuf,
        #[arg(long, default_value_t = 900)]
        ttl_secs: u64,
    },
    /// Mint a single-use token and print the pairing QR (token + server key + CA fp + wg).
    Pair {
        #[arg(long)]
        config: PathBuf,
        #[arg(long, default_value_t = 900)]
        ttl_secs: u64,
    },
    /// One-shot: generate local CA, server TLS cert, wg + VAPID keys into a dir.
    Provision {
        #[arg(long)]
        host: String,
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// Enroll a WireGuard client: allocate the next tunnel address, add the
    /// peer to wg0, and print the client config as a QR to scan into the
    /// WireGuard app.
    WgEnroll {
        #[arg(long)]
        config: PathBuf,
        /// The server's wg interface config; the peer block is appended here.
        #[arg(long, default_value = "/etc/wireguard/wg0.conf")]
        wg_conf: PathBuf,
        /// The `wg` binary; a test seam, as in `revoke`.
        #[arg(long, default_value = "wg")]
        wg_command: String,
        /// Recorded as a comment above the appended peer block.
        #[arg(long, default_value = "device")]
        label: String,
        /// Print the config and the actions without touching wg0.conf or wg.
        #[arg(long)]
        dry_run: bool,
    },
    /// Add a device, step by step: its name, its WireGuard tunnel, the
    /// certificate, the Home Screen app, pairing by the code the device
    /// shows, and its deploy key by the fingerprint the device shows.
    AddDevice {
        #[arg(long, default_value = "/etc/tunel/tunneld.toml")]
        config: PathBuf,
        /// Only the last step: set up the deploy key of a device already
        /// paired.
        #[arg(long)]
        key_only: bool,
        /// The server's wg interface config; the peer block is appended here.
        #[arg(long, default_value = tunneld::add_device::DEFAULT_WG_CONF)]
        wg_conf: PathBuf,
        /// The `wg` binary; a test seam, as in `revoke`.
        #[arg(long, default_value = "wg")]
        wg_command: String,
        /// The `tunel-updated` binary; a test seam of the same kind.
        #[arg(long, default_value = "tunel-updated")]
        updated_command: String,
    },
    /// Print every enrolled device: its fingerprint, when it was enrolled,
    /// when it was last seen, and the tunnel address it was last seen on.
    /// The fingerprint is what `revoke` takes and what the phone prints.
    Devices {
        #[arg(long)]
        config: PathBuf,
    },
    /// Take one device's access away completely — its WireGuard peer, then
    /// its enrolment, then any connection it is holding. The desk half of the
    /// revoke a phone can raise, in the same order and with the same meaning.
    Revoke {
        #[arg(long)]
        config: PathBuf,
        /// The server's wg interface config; the peer's block is removed here.
        #[arg(long, default_value = "/etc/wireguard/wg0.conf")]
        wg_conf: PathBuf,
        /// The `wg` binary. A test seam pointed at a stub, exactly as
        /// `tunel-wg-helper` treats its own: choosing what root executes is
        /// never something a caller other than the operator may set.
        #[arg(long, default_value = "wg")]
        wg_command: String,
        /// The whole 16-hex fingerprint the phone shows, compared exactly.
        fingerprint: String,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Remove one WireGuard peer and nothing else — the missing half of
    /// `wg-enroll`. Names the peer by its public key, or by the tunnel
    /// address the live interface says it holds.
    WgRevoke {
        #[arg(long)]
        config: PathBuf,
        /// The server's wg interface config; the peer's block is removed here.
        #[arg(long, default_value = "/etc/wireguard/wg0.conf")]
        wg_conf: PathBuf,
        /// The `wg` binary; a test seam, as in `revoke`.
        #[arg(long, default_value = "wg")]
        wg_command: String,
        /// The peer's public key, verbatim.
        #[arg(long, required_unless_present = "ip", conflicts_with = "ip")]
        peer: Option<String>,
        /// A tunnel address; the peer holding it on the live interface is the
        /// one removed.
        #[arg(long)]
        ip: Option<String>,
        /// Print what would be done without touching wg0.conf or wg.
        #[arg(long)]
        dry_run: bool,
    },
}

/// The writer applies owner-only mode at creation, as in
/// `proto::identity::Keys::save`.
fn write_secret(path: &std::path::Path, data: &[u8]) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600) // applies at creation: never world-readable
            .open(path)?;
        f.write_all(data)?;
        // Opening an existing file ignores `mode()`, so tighten its permissions too.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, data)?;
    Ok(())
}

/// The function uses Tokio's signal integration to wake the existing runtime
/// without implementing another raw handler and self-pipe.
#[cfg(unix)]
async fn wait_for_stop_signal() -> std::io::Result<&'static str> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(tokio::select! {
        _ = term.recv() => "SIGTERM",
        _ = interrupt.recv() => "SIGINT",
    })
}

#[cfg(not(unix))]
async fn wait_for_stop_signal() -> std::io::Result<&'static str> {
    tokio::signal::ctrl_c().await?;
    Ok("ctrl-c")
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Reserve stdout for subcommand output, such as the pairing token.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse() {
        Cli::Run { config } => {
            let served = tunneld::serve(Config::load(&config)?).await?;
            tracing::info!(addr = %served.addr, "tunneld listening");
            // Register signal handling here because `serve` also runs in-process
            // in tests, where installing process-wide handlers would affect the
            // caller. Both SIGTERM from a restart and SIGINT from the terminal
            // trigger the same drain: stop accepting and close phone connections.
            let shutdown = served.shutdown.clone();
            tokio::spawn(async move {
                match wait_for_stop_signal().await {
                    Ok(signal) => tracing::info!(signal, "received a stop signal"),
                    Err(err) => {
                        // Report setup failure because a subsequent stop cannot drain.
                        // If SIGTERM handler installation fails, its default action
                        // still terminates the process without draining.
                        tracing::error!(error = %err, "could not watch for a stop signal; a stop will not drain");
                        return;
                    }
                }
                shutdown.trigger();
            });
            served.handle.await?;
        }
        Cli::IssueToken { config, ttl_secs } => {
            let cfg = Config::load(&config)?;
            // Drop the registry's cross-process lock before leaving this block
            // so the running daemon can continue writing.
            let token = {
                let mut reg = Registry::load_or_create(&cfg.registry_path)?;
                reg.issue_token(ttl_secs * 1000)?
            };
            println!("{token}");
        }
        Cli::Pair { config, ttl_secs } => {
            let cfg = Config::load(&config)?;
            let keys = proto::identity::Keys::load(&cfg.keys_path)?;
            // Release the registry lock before printing. The installer runs this
            // as root, so registry loading must also restore lock-file ownership
            // for the daemon.
            let token = {
                let mut reg = Registry::load_or_create(&cfg.registry_path)?;
                reg.issue_token(ttl_secs * 1000)?
            };
            let bundle = tunneld::pairing_bundle::PairingBundle {
                token,
                server_pub_hex: hex::encode(&keys.noise_pub),
                // The app does not verify this fingerprint. Pairing pins the Noise key.
                ca_fingerprint: None,
                ws_url: cfg.ws_url_hint.clone(),
                wg_endpoint: cfg.wg.endpoint.clone(),
                wg_subnet_base: cfg.wg.subnet_base.clone(),
            };
            println!("{}", bundle.to_terminal_qr()?);
            println!("payload: {}", bundle.to_qr_payload());
        }
        Cli::Provision { host, out_dir } => {
            std::fs::create_dir_all(&out_dir)?;

            let ca = tunneld::provision::generate_ca(&host)?;
            write_secret(&out_dir.join("ca.crt"), ca.ca_cert_pem.as_bytes())?;
            write_secret(&out_dir.join("ca.key"), ca.ca_key_pem.as_bytes())?;

            let (tls_cert_pem, tls_key_pem) = tunneld::provision::generate_server_cert(&ca, &host)?;
            write_secret(&out_dir.join("tls.crt"), tls_cert_pem.as_bytes())?;
            write_secret(&out_dir.join("tls.key"), tls_key_pem.as_bytes())?;

            let (wg_priv_b64, wg_pub_b64) = tunneld::provision::generate_wg_keypair();
            write_secret(&out_dir.join("wg_server.key"), wg_priv_b64.as_bytes())?;
            write_secret(&out_dir.join("wg_server.pub"), wg_pub_b64.as_bytes())?;

            let vapid_pem = tunneld::provision::generate_vapid_pem()?;
            write_secret(&out_dir.join("vapid.pem"), &vapid_pem)?;
            let vapid_pub = tunneld::provision::vapid_public_key_b64url(&vapid_pem)?;
            std::fs::write(out_dir.join("vapid_pub.txt"), vapid_pub)?;

            println!("provisioned into {}", out_dir.display());
            println!("wg server pubkey: {wg_pub_b64}");
            println!("ready to paste:");
            println!("[wg]");
            println!("server_pub = \"{wg_pub_b64}\"");
        }
        Cli::WgEnroll {
            config,
            wg_conf,
            wg_command,
            label,
            dry_run,
        } => {
            let cfg = Config::load(&config)?;
            let client_config = if dry_run {
                wg_enroll_dry_run(&cfg, &wg_conf, &label)?
            } else {
                let enrolled = tunneld::wg_desk::enroll(&cfg, &wg_conf, &wg_command, &label)?;
                eprintln!(
                    "enrolled {label} as {} on {}",
                    enrolled.device_ip, enrolled.iface
                );
                enrolled.client_config
            };
            println!("{}", tunneld::add_device::qr(&client_config)?);
            println!("{client_config}");
        }
        Cli::AddDevice {
            config,
            key_only,
            wg_conf,
            wg_command,
            updated_command,
        } => {
            let cfg = Config::load(&config)?;
            let host = tunneld::add_device::DeskHost {
                cfg,
                config_path: config,
                wg_conf,
                wg_command,
                updated_command,
            };
            let mut prompt = tunneld::add_device::TerminalPrompt::new()?;
            let outcome = if key_only {
                tunneld::add_device::run_key_only(&mut prompt, &host)
            } else {
                tunneld::add_device::run(&mut prompt, &host)
            };
            if !outcome.success() {
                std::process::exit(1);
            }
        }
        Cli::Devices { config } => {
            let cfg = Config::load(&config)?;
            // Release the cross-process registry lock before printing while the
            // daemon continues serving.
            let lines: Vec<String> = {
                let reg = Registry::load_or_create(&cfg.registry_path)?;
                reg.devices().iter().map(device_line).collect()
            };
            if lines.is_empty() {
                println!("no devices enrolled");
            }
            for line in lines {
                println!("{line}");
            }
        }
        Cli::Revoke {
            config,
            wg_conf,
            wg_command,
            fingerprint,
            yes,
        } => {
            let cfg = Config::load(&config)?;
            revoke_at_the_desk(&cfg, &wg_conf, &wg_command, &fingerprint, yes)?;
        }
        Cli::WgRevoke {
            config,
            wg_conf,
            wg_command,
            peer,
            ip,
            dry_run,
        } => {
            let cfg = Config::load(&config)?;
            let paths = wg_paths(&cfg, &wg_conf, &wg_command);
            let peer_pub = match (peer, ip) {
                (Some(peer), _) => peer,
                (None, Some(ip)) => peer_holding(&paths, &ip)?.ok_or_else(|| {
                    anyhow::anyhow!(
                        "no peer on {} holds {ip}; `wg show {} allowed-ips` is what this reads",
                        paths.iface,
                        paths.iface
                    )
                })?,
                // Clap's `required_unless_present` excludes this case from CLI input.
                // Keep the arm for exhaustiveness.
                (None, None) => anyhow::bail!("one of --peer or --ip is required"),
            };
            if dry_run {
                let conf_text = tunneld::wg_desk::read_conf(&paths.conf)?;
                let block = proto::wg_conf::remove_peer_block(&conf_text, &peer_pub);
                print!(
                    "{}",
                    tunneld::wg_enroll::render_peer_removal(
                        &paths.iface,
                        &peer_pub,
                        &paths.conf.display().to_string(),
                        block.is_some(),
                    )
                );
            } else {
                with_wg_conf(&paths, |held, conf_text| {
                    remove_peer(held, &paths, &peer_pub, conf_text)
                })?;
            }
        }
    }
    Ok(())
}

/// The read-only preview skips locking and the `[Interface]` check, allowing
/// dry runs before interface configuration exists.
fn wg_enroll_dry_run(
    cfg: &Config,
    wg_conf: &std::path::Path,
    label: &str,
) -> anyhow::Result<String> {
    let conf_text = tunneld::wg_desk::read_conf(wg_conf)?;
    let host = tunneld::wg_enroll::next_free_host(&conf_text, &cfg.wg.subnet_base)?;
    let (client_priv, client_pub) = tunneld::provision::generate_wg_keypair();
    let device_ip = format!("{}.{}", cfg.wg.subnet_base, host);
    let client_config = tunneld::wg::render_client_config(
        &client_priv,
        &device_ip,
        &cfg.wg.server_pub,
        &cfg.wg.endpoint,
        cfg.wg.dns.as_deref(),
    );
    let peer_block = tunneld::wg_enroll::render_peer_block(
        &client_pub,
        host,
        &cfg.wg.subnet_base,
        label,
        proto::frame::now_ms(),
    );
    let iface = tunneld::wg_desk::iface_of(wg_conf);
    println!("# dry-run: no changes applied");
    println!("# would append to {}:", wg_conf.display());
    print!("{peer_block}");
    println!("# would run: wg set {iface} peer {client_pub} allowed-ips {device_ip}/32");
    Ok(client_config)
}

/// Compare the whole fingerprint the phone prints, with the same length
/// as `tunel-updated trust`. This supports human comparison between
/// visible values rather than a prefix search over enrolled keys.
const FINGERPRINT_HEX: usize = 16;

/// Print unknown tunnel and last-seen values too, so the operator can
/// identify why a phone cannot offer revocation for this record.
fn device_line(d: &tunneld::registry::Device) -> String {
    let fingerprint: String = d.sign_pub.chars().take(FINGERPRINT_HEX).collect();
    let last_seen = if d.last_seen_at == 0 {
        "never".to_string()
    } else {
        utc_stamp(d.last_seen_at)
    };
    let tunnel = d.last_ip.clone().unwrap_or_else(|| "unknown".to_string());
    format!(
        "{fingerprint}  {}  enrolled {}  last seen {last_seen}  tunnel {tunnel}",
        d.name,
        utc_stamp(d.enrolled_at)
    )
}

/// The timestamp uses UTC minute precision to identify a device's recent
/// connection. Keep the date conversion local rather than add a date library
/// and its transitive dependencies for one output line.
fn utc_stamp(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let within = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        within / 3600,
        (within % 3600) / 60
    )
}

/// Convert epoch days with Howard Hinnant's March-based civil calendar
/// algorithm, including leap-year and century rules without lookup tables.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11], March-based
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe as i64 + era * 400;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The desk command shares the root helper's `Paths` type and live-interface
/// parser. Separate address-to-key parsers could diverge and remove the wrong
/// device's peer.
fn wg_paths(cfg: &Config, wg_conf: &std::path::Path, wg_command: &str) -> tunel_wg_helper::Paths {
    tunel_wg_helper::Paths {
        iface: wg_conf
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("wg0")
            .to_string(),
        conf: wg_conf.to_path_buf(),
        registry: cfg.registry_path.clone(),
        wg_command: wg_command.to_string(),
    }
}

fn peer_holding(paths: &tunel_wg_helper::Paths, ip: &str) -> anyhow::Result<Option<String>> {
    tunel_wg_helper::peer_for_address(paths, ip).with_context(|| {
        format!(
            "asking {} which peer holds {ip} on {} (is wireguard-tools installed?)",
            paths.wg_command, paths.iface
        )
    })
}

/// The caller must hold the shared config lock and have read `conf_text`
/// under it. Remove the live peer first, as explained in
/// `tunneld::wg_desk::remove_peer_held`, and report each completed step.
fn remove_peer(
    held: &proto::lockfile::FileLock,
    paths: &tunel_wg_helper::Paths,
    peer_pub: &str,
    conf_text: &str,
) -> anyhow::Result<()> {
    use tunneld::wg_desk::{FileOutcome, RemoveError};
    let outcome = tunneld::wg_desk::remove_peer_held(held, paths, peer_pub, conf_text);
    if !matches!(outcome, Err(RemoveError::Live(_))) {
        println!("tunnel peer {peer_pub} removed from {}", paths.iface);
    }
    match outcome {
        Ok(FileOutcome::Rewritten) => {
            println!("peer block removed from {}", paths.conf.display());
            Ok(())
        }
        Ok(FileOutcome::NoBlock) => {
            println!("{} names no block for this peer", paths.conf.display());
            Ok(())
        }
        Err(RemoveError::Live(e)) | Err(RemoveError::File(e)) => Err(e),
    }
}

/// The function keeps the config read, the caller's decision and its write
/// under one lock.
fn with_wg_conf<T>(
    paths: &tunel_wg_helper::Paths,
    with: impl FnOnce(&proto::lockfile::FileLock, &str) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let held = tunel_wg_helper::wg_lock::hold(&paths.conf)
        .with_context(|| format!("locking {}", paths.conf.display()))?;
    let conf_text = tunneld::wg_desk::read_conf(&paths.conf)?;
    with(&held, &conf_text)
}

/// Remove the peer before the identity and connections, as in
/// `revoke::run`, so a later failure leaves the device disconnected
/// rather than an active tunnel for a deleted identity.
///
/// Run `wg` directly as desk root. The helper requires a device-signed
/// instruction and independently verifies the on-disk registry because
/// the network-facing daemon must not remove peers by unsigned request.
/// Desk root has no device key and already has interface authority.
fn revoke_at_the_desk(
    cfg: &Config,
    wg_conf: &std::path::Path,
    wg_command: &str,
    fingerprint: &str,
    yes: bool,
) -> anyhow::Result<()> {
    // Require the complete displayed fingerprint. A shorter prefix could
    // select a different enrolled key sharing those characters.
    if fingerprint.len() != FINGERPRINT_HEX || !fingerprint.chars().all(|c| c.is_ascii_hexdigit()) {
        anyhow::bail!(
            "a fingerprint is exactly {FINGERPRINT_HEX} hex characters — the whole one the \
             phone prints, and `tunneld devices` prints the same. Got {} character(s).",
            fingerprint.chars().count()
        );
    }
    let (target, row, last_ip, last_seen_at, shared) = {
        let reg = Registry::load_or_create(&cfg.registry_path)?;
        let hits: Vec<&tunneld::registry::Device> = reg
            .devices()
            .iter()
            .filter(|d| {
                d.sign_pub
                    .chars()
                    .take(FINGERPRINT_HEX)
                    .eq(fingerprint.chars())
            })
            .collect();
        let [device] = hits[..] else {
            if hits.is_empty() {
                anyhow::bail!(
                    "no enrolled device has fingerprint {fingerprint}; `tunneld devices` \
                     lists what is enrolled"
                );
            }
            // Refuse ambiguous fingerprints rather than select a device the
            // operator's comparison did not uniquely identify.
            anyhow::bail!(
                "{} enrolled devices share fingerprint {fingerprint}; this command will not \
                 guess which one you compared",
                hits.len()
            );
        };
        (
            device.device_id.clone(),
            device_line(device),
            device.last_ip.clone(),
            device.last_seen_at,
            device
                .last_ip
                .as_deref()
                .map(|ip| reg.sharing_ip(ip, &device.device_id))
                .unwrap_or_default(),
        )
    };

    println!("{row}");
    if !yes && !confirmed()? {
        println!("nothing done");
        return Ok(());
    }

    let paths = wg_paths(cfg, wg_conf, wg_command);
    match last_ip {
        // This is the only identity-only removal path. An unknown address
        // cannot identify a peer to remove. The phone offers no slider for
        // such records. At the desk, report the missing peer step and the
        // command the operator must use after inspecting the interface config.
        None => println!(
            "tunnel unknown for this record: remove its peer by hand with tunneld wg-revoke \
             --ip <address> after checking {}",
            paths.conf.display()
        ),
        Some(ip) => revoke_the_peer(&paths, cfg, &ip, last_seen_at, &shared)?,
    }

    // Report registry removal failures instead of claiming completion.
    // The peer step has completed or was explicitly unavailable for a
    // record with no address.
    let removed = {
        let mut reg = Registry::load_or_create(&cfg.registry_path)?;
        reg.remove(&target)?
    };
    match removed {
        Some(_) => println!("identity {target} removed from the registry"),
        // Allow a record already removed by an earlier or concurrent attempt.
        None => println!("identity {target} was already absent from the registry"),
    }

    // Close connections last, on a best-effort basis. A stopped daemon
    // has none, and the removed registry identity prevents reconnection.
    match close_connections(&cfg.admin_socket_path(), &target) {
        Ok(()) => println!("open connections closed"),
        Err(err) => println!(
            "connections not closed ({err}); the next handshake is refused anyway, and a \
             running daemon closes them when it next reads the registry"
        ),
    }
    Ok(())
}

/// The function rejects ambiguous or unsafe peer selection before acting.
/// Interface or file-update failures can also occur after selection succeeds.
fn revoke_the_peer(
    paths: &tunel_wg_helper::Paths,
    cfg: &Config,
    ip: &str,
    last_seen_at: u64,
    shared: &[String],
) -> anyhow::Result<()> {
    if !shared.is_empty() {
        anyhow::bail!(
            "{ip} is also the last known tunnel address of {}; one phone can carry several \
             app identities on one tunnel, and removing its peer would cut off the ones you \
             did not ask about. Revoke those first, or remove the peer deliberately with \
             tunneld wg-revoke.",
            shared.join(", ")
        );
    }
    if let tunel_wg_helper::verify::Verdict::Refused(_) =
        tunel_wg_helper::verify::address_is_removable(ip, &cfg.wg.subnet_base)
    {
        anyhow::bail!(
            "{ip} is this server's own tunnel address — the route you are reaching it on. \
             Nothing was touched."
        );
    }
    // Refuse ambiguous live-interface addresses as the helper does.
    let claimants = tunel_wg_helper::peers_for_address(paths, ip).unwrap_or(0);
    if claimants > 1 {
        anyhow::bail!(
            "{claimants} peers on {} hold {ip}; `wg show {} allowed-ips` says which, and \
             tunneld wg-revoke --peer names one of them exactly",
            paths.iface,
            paths.iface
        );
    }
    let Some(peer_pub) = peer_holding(paths, ip)? else {
        // An absent peer already satisfies the tunnel-removal step. Continue
        // identity removal so an earlier revoke cannot leave an uncleared row.
        println!("tunnel peer already absent");
        return Ok(());
    };
    with_wg_conf(paths, |held, conf_text| {
        if let tunel_wg_helper::verify::Verdict::Refused(_) =
            tunel_wg_helper::verify::enrolment_allows_removal(
                proto::wg_conf::peer_enrolled_at(conf_text, &peer_pub),
                last_seen_at,
            )
        {
            // A peer enrolled after the record's last connection belongs to a
            // later address assignment. Leave it intact and continue identity
            // removal because the target's original peer is no longer present.
            println!(
                "tunnel peer {peer_pub} now holding {ip} was enrolled after this device last \
                 connected, so it is another device's: left alone"
            );
            return Ok(());
        }
        remove_peer(held, paths, &peer_pub, conf_text)
    })
}

/// Default to no because revocation cannot be undone here. Require
/// `--yes` without a terminal rather than interpret closed stdin as
/// operator confirmation.
fn confirmed() -> anyhow::Result<bool> {
    use std::io::{IsTerminal as _, Write as _};
    if !std::io::stdin().is_terminal() {
        anyhow::bail!("not a terminal: pass --yes to revoke without being asked");
    }
    print!("revoke? [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    let answer = answer.trim().to_ascii_lowercase();
    Ok(answer == "y" || answer == "yes")
}

/// The desk socket exchanges one JSON line each way. Its daemon-owned
/// mode 0600 requires the desk command to run as root.
fn close_connections(socket: &std::path::Path, device_id: &str) -> anyhow::Result<()> {
    use std::io::{BufRead as _, BufReader, Write as _};
    let mut stream = std::os::unix::net::UnixStream::connect(socket)
        .with_context(|| format!("connecting to {}", socket.display()))?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
    let request = serde_json::json!({ "revoked": device_id });
    writeln!(stream, "{request}")?;
    stream.flush()?;
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    let answered: serde_json::Value = serde_json::from_str(line.trim())
        .with_context(|| format!("unreadable answer from {}", socket.display()))?;
    if answered.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        anyhow::bail!(
            "{}",
            answered
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("the daemon refused")
        );
    }
    Ok(())
}
