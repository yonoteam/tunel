//! The helper process: bind one socket, answer one request per connection.
//!
//! Deliberately synchronous and single-threaded. It handles a request when an
//! operator revokes a device, which is rare and never concurrent with itself,
//! and an async runtime here would be machinery guarding nothing. What it
//! buys instead is that the order of the checks below is the order they
//! execute in, readable top to bottom, with root authority at the end of it.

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
    // The tunnel's own subnet, used for one thing only: refusing a request
    // that names the server's address. Absent means the refusal cannot be
    // made, and this process will not start without it rather than run with
    // that check silently missing.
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

/// Reads a bare top-level `key = "value"` out of a TOML file.
///
/// A hand-rolled read rather than a `toml` dependency and a mirror of
/// `tunneld`'s `Config`: this process needs two strings, and a second
/// deserializer for that file would be a second thing to keep in step with
/// it. It reads only *above* the first table header, which is where both keys
/// live and is the same rule the installers follow — a key below `[wg]`
/// belongs to that table, which is a trap this project has already paid for
/// once with `card_socket`.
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

/// Binds `path` at 0660, owned by root and the group `tunneld` runs as.
///
/// The mode is set through the umask around the bind rather than afterwards:
/// a `chmod` after the fact leaves a window, however short, in which the
/// socket exists at whatever the ambient umask produced. The group is looked
/// up by name because a numeric id would differ between machines.
///
/// Every failure here names its syscall and its path. This function ran once
/// against a real install under a bounding set of
/// `CAP_NET_ADMIN CAP_DAC_READ_SEARCH`, which grants read and traverse but
/// never write, and the whole of what reached the journal was
/// `Error: Permission denied (os error 13)` — a message that names neither
/// which of these three steps failed nor the directory whose mode was the
/// answer. Each step here fails in a different directory (the socket's, and
/// on a live server that is one root neither owns nor is in the group of), so
/// the path is half the diagnosis and the syscall is the other half.
fn bind_socket(path: &std::path::Path) -> anyhow::Result<UnixListener> {
    if path.exists() {
        // A socket left by a previous run of this unit. Removing our own
        // stale socket is what lets the unit restart; nothing else is
        // removed, ever.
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
    // Only root can hand a file to another group, and only root is a
    // configuration this helper is meant to run in. The two failures are
    // therefore reported very differently: as root, a chown that does not
    // work means the socket is not reachable by the daemon that needs it and
    // the process must not pretend otherwise; not as root, it means a test is
    // running the binary, and the socket's group is nothing that test is
    // about. Collapsing them either way is a mistake — a hard failure would
    // make the binary untestable, and a warning under root would leave a
    // production server with a socket `tunneld` silently cannot open.
    let as_root = unsafe { libc::geteuid() } == 0;
    match group_id("tunneld") {
        Some(gid) => {
            let c =
                std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).with_context(|| {
                    format!("chown {} — the path contains a NUL byte", path.display())
                })?;
            // Owner stays as it is; only the group moves.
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
        // An unparseable request is not a signed one, so it is refused with
        // the same word a bad signature gets. Nothing here reports *why* a
        // request was malformed: the sender is not the operator, and a parser
        // that narrates its own failures to an unauthenticated caller is a
        // probe.
        Err(_) => Reply::no(tunel_wg_helper::REASON_BAD_SIGNATURE),
    };
    let mut out = stream;
    writeln!(out, "{}", serde_json::to_string(&reply)?)?;
    out.flush()?;
    Ok(())
}

/// The seven checks, in the order they run. Nothing before step 6 touches
/// anything.
fn handle(req: &Request, paths: &Paths, subnet_base: &str) -> Reply {
    if req.action != ACTION_REVOKE_DEVICE {
        return Reply::no(tunel_wg_helper::REASON_NOT_THIS_DEVICE);
    }
    // 1 and 2: the signature, against the key on disk rather than the one in
    // the envelope.
    let enrolled = is_enrolled_key(&paths.registry, &req.sign_pub);
    if let verify::Verdict::Refused(reason) = verify::check_signature(req, enrolled) {
        return Reply::no(reason);
    }
    // 3: never the server's own address.
    if let verify::Verdict::Refused(reason) = verify::address_is_removable(&req.ip, subnet_base) {
        return Reply::no(reason);
    }
    // 4: the live interface, not the file, decides which key holds the
    // address — and an address two peers claim is refused rather than guessed.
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
    // From the read below to the rewrite in step 7, no other writer of the
    // config may run: a `tunneld add-device` appending between the two would
    // have its block written away by this rewrite.
    let _held = match tunel_wg_helper::wg_lock::hold(&paths.conf) {
        Ok(lock) => lock,
        Err(err) => {
            tracing::warn!(error = %err, "could not lock the WireGuard config");
            return Reply::no(REASON_CONF_FAILED);
        }
    };
    // 5: an address freed by one revoke and reissued by `wg-enroll` belongs
    // to a different device now. The block's enrolment date is what says so.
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
    // 6: the interface first. If this succeeds and the file rewrite below
    // fails, the device is already off the tunnel and the leftover block is
    // inert until the next `wg-quick up` — which is recoverable at the desk.
    // The other order would leave a device connected with its block gone,
    // which looks exactly like success and is not.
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
    // 7: the file, so the peer does not come back on the next interface
    // restart. Written through the same locked replace both registries use,
    // owned by root, so a crash mid-write cannot leave a truncated wg0.conf.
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
