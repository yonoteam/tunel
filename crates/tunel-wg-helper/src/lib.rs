//! The helper removes WireGuard peers and is the only root component dedicated
//! to network changes. The network-facing `tunneld` cannot remove peers because
//! it runs as a separate system user without
//! `CAP_NET_ADMIN`. Keeping this authority in a process with one operation
//! limits the networking operations available through a compromised daemon.
//!
//! The helper verifies the signed payload against an enrolled signing key
//! read from `tunneld`'s registry on disk. Root can read that registry, and the
//! request sender cannot supply a replacement. A valid signature from an
//! unenrolled key must not authorize removal.
//!
//! The signing key identifies the requester. The signed `device_id` identifies
//! the target, which may be a different device. Requiring requester and target
//! to match would prevent revoking another device. The helper compares the target
//! with the request envelope so the sender cannot retarget a signed approval.
//!
//! The deploy bundle allowlist in `crates/tunel-updated/src/bundle.rs` excludes
//! this helper and `tunel-updated`. Neither can install a replacement of itself
//! through a phone deploy. It permits only `bin/tunneld`, `bin/tunel-cp`,
//! `bin/tunel-resident`, `pwa/` and `meta.json`. Both helpers require a desk install.

use std::path::Path;

pub mod verify;
pub mod wg_lock;

/// Refusal strings form a closed set that the phone must distinguish. Adding
/// one changes the phone's display contract.
///
/// The `REASON_UNKNOWN_ADDRESS` result means the peer is already absent from
/// the live interface. The caller decides whether to continue revocation as
/// an already completed peer removal. See `tunneld`'s `revoke::run`.
pub const REASON_BAD_SIGNATURE: &str = "bad-signature";
pub const REASON_NOT_THIS_DEVICE: &str = "not-this-device";
pub const REASON_UNKNOWN_ADDRESS: &str = "unknown-address";
pub const REASON_SERVER_ADDRESS: &str = "server-address";
pub const REASON_PEER_ENROLLED_AFTER_RECORD: &str = "peer-enrolled-after-record";
pub const REASON_WG_FAILED: &str = "wg-failed";
pub const REASON_CONF_FAILED: &str = "conf-failed";

/// Checking the signed action prevents a payload signed for another operation
/// from authorizing revocation, as in the tunnel daemon's frame validation.
pub const ACTION_REVOKE_DEVICE: &str = "revoke_device";

/// Each connection carries one request and one reply.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Request {
    pub action: String,
    pub device_id: String,
    pub ip: String,
    pub last_seen_at: u64,
    /// The payload preserves the signed bytes. Serializing a parsed copy could
    /// change the bytes covered by the signature.
    pub payload: String,
    pub sig: String,
    pub sign_pub: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(untagged)]
pub enum Reply {
    Ok { ok: bool, peer_pub: String },
    No { ok: bool, reason: String },
}

impl Reply {
    pub fn ok(peer_pub: String) -> Self {
        Reply::Ok { ok: true, peer_pub }
    }
    pub fn no(reason: &str) -> Self {
        Reply::No {
            ok: false,
            reason: reason.to_string(),
        }
    }
}

/// Tests replace `wg_command` with a stub to exercise the protocol without a
/// WireGuard interface. The installer leaves it at `wg`. Requests cannot set
/// the command, since that would let a caller choose what root executes.
pub struct Paths {
    pub iface: String,
    pub conf: std::path::PathBuf,
    pub registry: std::path::PathBuf,
    pub wg_command: String,
}

/// Reload the registry on each request so a recently revoked key cannot
/// authorize removal through a cached enrolment.
///
/// Check key membership rather than the target's name: the requester and
/// target may be different devices. The registry is independent of the request.
/// An unreadable or invalid registry returns `false`, preventing peer removal
/// without an established requester. The operator can retry a refused removal.
/// Allowing removal without enrolment could disconnect a device the operator
/// cannot re-enrol remotely.
pub fn is_enrolled_key(registry: &Path, sign_pub: &str) -> bool {
    let Some(wanted) = proto::identity::normalize_sign_pub(sign_pub) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(registry) else {
        return false;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let devices = json.get("devices").unwrap_or(&json);
    let entries: Vec<&serde_json::Value> = match devices {
        serde_json::Value::Object(map) => map.values().collect(),
        serde_json::Value::Array(list) => list.iter().collect(),
        _ => return false,
    };
    entries.into_iter().any(|d| {
        d.get("sign_pub")
            .and_then(|v| v.as_str())
            .and_then(proto::identity::normalize_sign_pub)
            .is_some_and(|k| k == wanted)
    })
}

/// Consult the live interface because it carries the traffic being stopped.
/// A peer added by `wg set` without a config entry would remain connected if
/// revocation consulted only the config file.
pub fn peer_for_address(paths: &Paths, ip: &str) -> anyhow::Result<Option<String>> {
    let out = std::process::Command::new(&paths.wg_command)
        .args(["show", &paths.iface, "allowed-ips"])
        .output()?;
    if !out.status.success() {
        anyhow::bail!("wg show exited {}", out.status);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(key) = fields.next() else { continue };
        for allowed in fields {
            // Both CIDR and bare-address output can identify the requested address.
            let bare = allowed.split('/').next().unwrap_or(allowed);
            if bare == ip {
                return Ok(Some(key.to_string()));
            }
        }
    }
    Ok(None)
}

/// The caller refuses an address assigned to multiple live peers, since
/// choosing one could disconnect the wrong device.
pub fn peers_for_address(paths: &Paths, ip: &str) -> anyhow::Result<usize> {
    let out = std::process::Command::new(&paths.wg_command)
        .args(["show", &paths.iface, "allowed-ips"])
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .lines()
        .filter(|line| {
            let mut fields = line.split_whitespace();
            fields.next().is_some() && fields.any(|a| a.split('/').next().unwrap_or(a) == ip)
        })
        .count())
}
