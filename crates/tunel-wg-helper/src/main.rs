//! Serve one request per connection synchronously. Revocation is infrequent,
//! so a single thread serializes requests without an async runtime. Validation
//! finishes before any privileged removal.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use tunel_wg_helper::{
    is_enrolled_key, peer_for_address, peers_for_address, verify, Paths, Reply, Request,
    ACTION_REVOKE_DEVICE, REASON_CONF_FAILED, REASON_UNKNOWN_ADDRESS, REASON_WG_FAILED,
};

#[derive(Parser, Debug)]
#[command(about = "Removes one WireGuard peer, on a verified instruction, and nothing else")]
struct Args {
    /// Where to listen. Created 0660 root:tunneld — `tunneld` is the only
    /// thing meant to reach it, and it is not a resident.
    #[arg(long)]
    socket: PathBuf,
    /// `tunneld.toml`, read for `registry_path` and the tunnel's subnet.
    #[arg(long)]
    config: PathBuf,
    #[arg(long, default_value = "wg0")]
    iface: String,
    #[arg(long, default_value = "/etc/wireguard/wg0.conf")]
    conf: PathBuf,
    /// The `wg` binary. A test seam pointed at a stub; never settable by a
    /// request, since choosing what root executes is the whole authority of
    /// this process.
    #[arg(long, default_value = "wg")]
    wg_command: String,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_target(false).init();
    let args = Args::parse();

    let cfg = std::fs::read_to_string(&args.config)
        .map_err(|e| anyhow::anyhow!("could not read {}: {e}", args.config.display()))?;
    let registry = toml_string(&cfg, "registry_path")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("no registry_path in {}", args.config.display()))?;
    // Require the subnet so the helper can refuse removal of the server's
    // address. Starting without it would silently omit that check.
    let subnet_base = toml_string(&cfg, "subnet_base")
        .ok_or_else(|| anyhow::anyhow!("no subnet_base in {}", args.config.display()))?;

    let paths = Paths {
        iface: args.iface.clone(),
        conf: args.conf.clone(),
        registry,
        wg_command: args.wg_command.clone(),
    };

    let listener = bind_socket(&args.socket)?;
    tracing::info!(
        socket = %args.socket.display(),
        iface = %args.iface,
        conf = %args.conf.display(),
        "wg helper listening"
    );

    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                if let Err(err) = serve_one(s, &paths, &subnet_base) {
                    tracing::warn!(error = %err, "a request could not be answered");
                }
            }
            Err(err) => tracing::warn!(error = %err, "accept failed"),
        }
    }
    Ok(())
}

/// Read only the two strings the helper needs without duplicating the full
/// `tunneld` config deserializer. Read `registry_path` before the first table
/// header, as the installers write it. A key below `[wg]` belongs to that table.
/// For `subnet_base`, continue past headers because it is in `[wg]`.
fn toml_string(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') && key != "subnet_base" {
            break;
        }
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        if k.trim() != key {
            continue;
        }
        return Some(v.trim().trim_matches('"').to_string());
    }
    None
}

/// Set the bind's umask so the socket is never created with permissions from
/// a permissive ambient umask. Resolve the `tunneld` group by name because its
/// numeric id differs between machines.
///
/// Each error names its syscall and path. A real install with only
/// `CAP_NET_ADMIN CAP_DAC_READ_SEARCH` failed to create the socket in a directory
/// root neither owned nor shared a group with. Read and traverse capabilities
/// do not grant directory write access. The bare permission error omitted both
/// the failed operation and the directory whose mode explained it.
fn bind_socket(path: &std::path::Path) -> anyhow::Result<UnixListener> {
    if path.exists() {
        // Remove the previous run's socket to allow a unit restart. No other
        // path is removed here.
        std::fs::remove_file(path).with_context(|| {
            format!(
                "unlink {} — a socket left by a previous run of this unit",
                path.display()
            )
        })?;
    }
    let listener = unsafe {
        let old = libc::umask(0o117);
        let l = UnixListener::bind(path);
        libc::umask(old);
        l
    }
    .with_context(|| {
        format!(
            "bind {} — creating the socket file needs write on the directory \
             holding it, which for root in a directory it neither owns nor \
             shares a group with is CAP_DAC_OVERRIDE and nothing less",
            path.display()
        )
    })?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))
        .with_context(|| format!("chmod 0660 {}", path.display()))?;
    // A failed group change under root must stop startup: otherwise `tunneld`
    // cannot open the socket. Unprivileged tests do not require that group, so
    // they log the failure and continue. Treating both cases alike would either
    // prevent binary tests or leave an unusable production socket.
    let as_root = unsafe { libc::geteuid() } == 0;
    match group_id("tunneld") {
        Some(gid) => {
            let c =
                std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).with_context(|| {
                    format!("chown {} — the path contains a NUL byte", path.display())
                })?;
            // Pass `u32::MAX` to preserve the owner while changing the group.
            if unsafe { libc::chown(c.as_ptr(), u32::MAX, gid) } != 0 {
                let err = std::io::Error::last_os_error();
                if as_root {
                    anyhow::bail!("could not give {} to group tunneld: {err}", path.display());
                }
                tracing::warn!(
                    error = %err,
                    "not running as root, so the socket keeps this process's group; \
                     this is a test configuration and not a usable server"
                );
            }
        }
        None if as_root => anyhow::bail!(
            "group tunneld does not exist, so nothing could open {} — create it before \
             starting this helper",
            path.display()
        ),
        None => tracing::warn!(
            "group tunneld does not exist; this is a test configuration and not a usable server"
        ),
    }
    Ok(listener)
}

fn group_id(name: &str) -> Option<u32> {
    let c = std::ffi::CString::new(name).ok()?;
    let g = unsafe { libc::getgrnam(c.as_ptr()) };
    if g.is_null() {
        None
    } else {
        Some(unsafe { (*g).gr_gid })
    }
}

fn serve_one(stream: UnixStream, paths: &Paths, subnet_base: &str) -> anyhow::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let reply = match serde_json::from_str::<Request>(&line) {
        Ok(req) => handle(&req, paths, subnet_base),
        // Return the signature refusal for malformed input without parser details,
        // so an unauthenticated sender cannot probe the parser through diagnostics.
        Err(_) => Reply::no(tunel_wg_helper::REASON_BAD_SIGNATURE),
    };
    let mut out = stream;
    writeln!(out, "{}", serde_json::to_string(&reply)?)?;
    out.flush()?;
    Ok(())
}

/// Validate the request before changing the interface or config.
fn handle(req: &Request, paths: &Paths, subnet_base: &str) -> Reply {
    if req.action != ACTION_REVOKE_DEVICE {
        return Reply::no(tunel_wg_helper::REASON_NOT_THIS_DEVICE);
    }
    // Validate the signature only after checking the key against the registry
    // on disk. The key supplied in the envelope alone cannot establish enrolment.
    let enrolled = is_enrolled_key(&paths.registry, &req.sign_pub);
    if let verify::Verdict::Refused(reason) = verify::check_signature(req, enrolled) {
        return Reply::no(reason);
    }
    if let verify::Verdict::Refused(reason) = verify::address_is_removable(&req.ip, subnet_base) {
        return Reply::no(reason);
    }
    // Use the live interface to identify the peer. Refuse addresses claimed by
    // multiple peers rather than choosing one.
    match peers_for_address(paths, &req.ip) {
        Ok(0) | Err(_) => {}
        Ok(1) => {}
        Ok(_) => return Reply::no(tunel_wg_helper::REASON_WG_FAILED),
    }
    let peer_pub = match peer_for_address(paths, &req.ip) {
        Ok(Some(k)) => k,
        Ok(None) => return Reply::no(REASON_UNKNOWN_ADDRESS),
        Err(err) => {
            tracing::warn!(error = %err, "wg show failed");
            return Reply::no(REASON_WG_FAILED);
        }
    };
    // Hold the config writer lock through the read and replacement. Otherwise
    // an `add-device` append between them would be lost in the replacement.
    let _held = match tunel_wg_helper::wg_lock::hold(&paths.conf) {
        Ok(lock) => lock,
        Err(err) => {
            tracing::warn!(error = %err, "could not lock the WireGuard config");
            return Reply::no(REASON_CONF_FAILED);
        }
    };
    // Reject an address reassigned by `wg-enroll` after this record's last use.
    // The peer block's enrolment timestamp detects that reuse.
    let conf_text = match std::fs::read_to_string(&paths.conf) {
        Ok(t) => t,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the WireGuard config");
            return Reply::no(REASON_CONF_FAILED);
        }
    };
    let enrolled = proto::wg_conf::peer_enrolled_at(&conf_text, &peer_pub);
    if let verify::Verdict::Refused(reason) =
        verify::enrolment_allows_removal(enrolled, req.last_seen_at)
    {
        return Reply::no(reason);
    }
    // Remove from the interface first. If the config rewrite fails, the peer
    // is disconnected until a later `wg-quick up` restores the remaining block,
    // and the operator can repair the config at the desk. Rewriting first could
    // leave traffic flowing after its config block disappeared.
    let out = std::process::Command::new(&paths.wg_command)
        .args(["set", &paths.iface, "peer", &peer_pub, "remove"])
        .output();
    match out {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            tracing::warn!(status = ?o.status, "wg set peer remove failed");
            return Reply::no(REASON_WG_FAILED);
        }
        Err(err) => {
            tracing::warn!(error = %err, "wg set peer remove could not run");
            return Reply::no(REASON_WG_FAILED);
        }
    }
    // Remove the config block to prevent reconnection on interface restart.
    // The root-owned atomic replacement, also used by the registries, prevents
    // a crash during writing from leaving a truncated config.
    let Some(rewritten) = proto::wg_conf::remove_peer_block(&conf_text, &peer_pub) else {
        tracing::warn!(
            peer = %peer_pub,
            "the peer was removed from the interface but names no block in the config"
        );
        return Reply::ok(peer_pub);
    };
    if let Err(err) =
        proto::lockfile::write_replacing_owned(&paths.conf, rewritten.as_bytes(), None)
    {
        tracing::warn!(error = %err, "could not rewrite the WireGuard config");
        return Reply::no(REASON_CONF_FAILED);
    }
    Reply::ok(peer_pub)
}
