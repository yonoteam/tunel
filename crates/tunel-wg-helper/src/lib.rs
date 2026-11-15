//! `tunel-wg-helper` — removes one WireGuard peer, on instruction, and does
//! nothing else.
//!
//! This is the only piece of tunel that runs as root purely to touch the
//! network, and it is deliberately the smallest thing that can do the job.
//! `tunneld` cannot do it itself: it runs as its own system user with no
//! `CAP_NET_ADMIN`, which is the property that keeps a compromised tunnel
//! daemon away from the machine's networking. So the authority is split out
//! into a process whose entire vocabulary is one verb.
//!
//! **It verifies before it acts, and it verifies against its own copy of the
//! truth.** The request carries a signed payload and the key that signed it,
//! but that key is only a claim: the helper loads `tunneld`'s device registry
//! from disk — which root can read and the sender cannot forge — and requires
//! the signing key to belong to an enrolled device. A self-consistent request
//! signed by a key nobody enrolled is refused before anything is touched, and
//! nothing in the request itself could have revealed that.
//!
//! **Two devices are involved and they are not the same one.** The operator
//! taps a row on their phone to remove *another* device, so the key signing
//! the request belongs to the **requester** and the `device_id` in it names
//! the **target**. Requiring them to match would refuse every real revoke.
//! What ties the two together is that the target is read from *inside* the
//! signed payload and compared against the envelope: an approval signed to
//! remove one device cannot be rewrapped to remove a different one.
//!
//! **It is outside the deploy bundle's allowlist**, exactly like
//! `tunel-updated`. `crates/tunel-updated/src/bundle.rs` permits `bin/tunneld`,
//! `bin/tunel-cp`, `bin/tunel-resident`, `pwa/` and `meta.json` and nothing
//! else, so a bad build of this helper can never ship itself. Installing it is
//! a deliberate act at the keyboard.

use std::path::Path;

pub mod verify;
pub mod wg_lock;

/// Every way this helper can say no.
///
/// Fixed strings, and the set is closed: the caller shows them to an operator
/// on a phone and has to be able to tell them apart. Adding one is a change to
/// what the phone can display, not an implementation detail.
///
/// `UnknownAddress` is the one a caller must think about hardest. It does not
/// mean the request was bad — it means the peer this request would have
/// removed is already gone from the live interface. Whether that is a failure
/// or a job already done is the caller's decision and not this helper's; see
/// the control plane's `revoke::run`.
pub const REASON_BAD_SIGNATURE: &str = "bad-signature";
pub const REASON_NOT_THIS_DEVICE: &str = "not-this-device";
pub const REASON_UNKNOWN_ADDRESS: &str = "unknown-address";
pub const REASON_SERVER_ADDRESS: &str = "server-address";
pub const REASON_PEER_ENROLLED_AFTER_RECORD: &str = "peer-enrolled-after-record";
pub const REASON_WG_FAILED: &str = "wg-failed";
pub const REASON_CONF_FAILED: &str = "conf-failed";

/// The action word the signed payload must carry. A payload signed to do
/// something else must not be usable here — the same re-kinding defence the
/// tunnel daemon applies to every signed frame.
pub const ACTION_REVOKE_DEVICE: &str = "revoke_device";

/// One request, one reply, one connection.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Request {
    pub action: String,
    pub device_id: String,
    pub ip: String,
    pub last_seen_at: u64,
    /// The exact signed payload string, verbatim — the bytes the signature
    /// covers. Re-serializing a parsed copy would change them.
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

/// Where the helper reads and writes, and how it runs `wg`.
///
/// `wg_command` is a seam, not a configuration knob: a test points it at a
/// stub script so the protocol can be exercised without a WireGuard
/// interface, and the installer leaves it at `wg`. It is deliberately not
/// something the *request* can set — a caller choosing which program root
/// executes would be the whole authority of this process handed away.
pub struct Paths {
    pub iface: String,
    pub conf: std::path::PathBuf,
    pub registry: std::path::PathBuf,
    pub wg_command: String,
}

/// Whether `sign_pub` is the recorded signing key of some enrolled device.
///
/// **Read fresh on every request**, never cached at startup: a device revoked
/// a moment ago must not still be able to ask for things because this process
/// is holding a copy of the registry from when it booted.
///
/// Membership, not a lookup by name, because the requester and the target are
/// different devices. The registry is the only place that can say whether a
/// key belongs to anybody, and it is the half of the request that the sender
/// cannot write.
///
/// An unreadable or unparseable registry answers `false`. There is no state
/// in which this process should remove a peer while unable to establish who
/// asked — failing closed here costs an operator a revoke they can retry, and
/// failing open costs them a device they cannot put back.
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

/// The public key of the peer holding `ip`, according to the **live
/// interface** — never the config file.
///
/// The file is what the server intends; the interface is what is actually
/// carrying traffic, and it is the second that has to stop. A peer added by
/// hand with `wg set` and never written to the file exists only here, and a
/// revoke that consulted the file alone would report success while that peer
/// kept its tunnel.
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
            // `10.7.0.5/32` and a bare `10.7.0.5` both name the address.
            let bare = allowed.split('/').next().unwrap_or(allowed);
            if bare == ip {
                return Ok(Some(key.to_string()));
            }
        }
    }
    Ok(None)
}

/// How many devices the live interface says hold `ip`.
///
/// More than one is not something this helper resolves — it refuses, because
/// removing "the" peer for an address that two peers claim is a coin toss
/// with someone's connectivity.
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
