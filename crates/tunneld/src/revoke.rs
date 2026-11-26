//! Remove access in the order peer, identity, connections. Removing the
//! identity first could report a revoked device while a failed peer removal
//! leaves its tunnel active. Removing the peer first leaves the device
//! disconnected if a later step fails, and a retry can finish removal.
//! No pre-check can guarantee that WireGuard removal succeeds, so perform
//! that step before deleting the identity.
//!
//! The requester comes from the Noise session and the target from the signed
//! payload. Refuse equal ids to prevent a phone revoking itself. This is a
//! revocation policy check rather than a frame-shape check.
//!
//! Forward signed bytes unchanged to the root helper. It independently
//! verifies the signature against the registry, which the sender cannot
//! write, rather than trusting the network-facing daemon.

use crate::app::App;
use crate::registry::Registry;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The phone mirrors this closed refusal vocabulary. New words require
/// matching display support. Preserve helper refusal words separately in
/// [`RevokeOutcome::HelperSaid`]: they describe tunnel failures rather
/// than this daemon's admission failures and require different remedies.
pub const REFUSED_SELF: &str = "self";
/// No enrolled record carries the target id.
pub const REFUSED_UNKNOWN_DEVICE: &str = "unknown-device";
/// The registry could not open, the target has no tunnel address, or the
/// requester is no longer enrolled. All prevent identifying a peer safely
/// and require desk intervention. The phone offers no slider for a record
/// without an address, but the server must enforce that restriction too.
pub const REFUSED_REGISTRY: &str = "registry";
/// Another live enrolment's record names the same tunnel address. One phone
/// can carry several app identities on one tunnel, and removing "its" peer
/// would cut off whichever of them was not being revoked.
pub const REFUSED_PEER_SHARED: &str = "peer-shared";
/// The helper could not be reached or did not answer. It requires a
/// separate desk install and is outside the deploy bundle allowlist.
pub const REFUSED_HELPER_UNAVAILABLE: &str = "helper-unavailable";
/// The post-action failure belongs to the closed vocabulary mirrored by the
/// phone, even though other refusals occur before acting.
pub const REFUSED_IDENTITY_NOT_REMOVED: &str = "identity-not-removed";

/// The helper response deadline bounds the wait because revocation runs in a
/// WebSocket handler. A helper that accepts without replying must not block the
/// connection indefinitely. A normal request runs `wg show`, `wg set` and a
/// config rewrite. An unanswered request can be retried.
pub const HELPER_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
pub enum RevokeOutcome {
    /// All steps completed. A missing `peer_pub` means the helper reported
    /// `unknown-address`: the peer was already absent, so no key was removed
    /// by this attempt.
    Ok { peer_pub: Option<String> },
    /// Refused by this daemon before acting.
    Refused(&'static str),
    /// The outcome preserves the helper's reason. Some failures, such as
    /// `conf-failed`, can occur after the live peer was removed.
    HelperSaid(String),
    /// The peer is absent but registry removal failed. Never report this
    /// as success. The record retains a `last_ip` with no live peer.
    ///
    /// A retry can finish: the helper returns `unknown-address`, allowing
    /// identity removal to continue. Report this attempt's failure so the
    /// operator can distinguish partial removal from completion.
    IdentityNotRemoved {
        peer_pub: Option<String>,
        error: String,
    },
}

/// The helper's `Reply` is serialize-only. Deserialize fields here to
/// report malformed replies more precisely than an untagged-enum error.
/// A test serializes real helper replies and reads them with this type
/// to detect protocol drift.
#[derive(serde::Deserialize)]
struct HelperReply {
    ok: bool,
    #[serde(default)]
    peer_pub: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

/// Forward the device's exact signed `payload` and `sig`. Re-encoding the
/// payload would change the signed bytes and invalidate the signature.
pub async fn run(
    app: &App,
    requester: &str,
    target: &str,
    payload: &str,
    sig: &str,
) -> RevokeOutcome {
    // Enforce the phone's self-revocation restriction on the server. This
    // is revocation policy rather than a frame-shape constraint.
    if requester == target {
        return RevokeOutcome::Refused(REFUSED_SELF);
    }

    // Keep the registry in a block with no await after construction. Its
    // file lock lasts until drop: two live registries for one path deadlock,
    // and holding one across an await blocks other writers during the wait.
    let request = {
        let _guard = app.registry_lock.lock().await;
        let registry = match Registry::load_or_create(&app.registry_path) {
            Ok(registry) => registry,
            Err(err) => {
                tracing::warn!(error = %err, "the registry could not be read for a revoke");
                return RevokeOutcome::Refused(REFUSED_REGISTRY);
            }
        };
        let Some(victim) = registry.device(target) else {
            return RevokeOutcome::Refused(REFUSED_UNKNOWN_DEVICE);
        };
        // An absent address does not establish that a peer was removed. Refuse
        // rather than deleting only the identity and leaving its tunnel active.
        let Some(ip) = victim.last_ip.clone() else {
            return RevokeOutcome::Refused(REFUSED_REGISTRY);
        };
        let last_seen_at = victim.last_seen_at;
        // Several app identities can share one phone's tunnel. Refuse shared
        // addresses so revocation cannot disconnect another enrolled identity.
        if !registry.sharing_ip(&ip, target).is_empty() {
            return RevokeOutcome::Refused(REFUSED_PEER_SHARED);
        }
        // Use the requester's key, which signed the payload. The helper
        // independently checks enrolment against the on-disk registry, which
        // the sender cannot modify.
        let Some(sign_pub) = registry.device(requester).map(|d| d.sign_pub.clone()) else {
            tracing::warn!(%requester, "the requesting device is no longer enrolled");
            return RevokeOutcome::Refused(REFUSED_REGISTRY);
        };
        serde_json::json!({
            "action": tunel_wg_helper::ACTION_REVOKE_DEVICE,
            "device_id": target,
            "ip": ip,
            "last_seen_at": last_seen_at,
            "payload": payload,
            "sig": sig,
            "sign_pub": sign_pub,
        })
    };

    let peer_pub = match ask_helper(&app.wg_helper_socket, &request).await {
        Ok(reply) if reply.ok => reply.peer_pub,
        Ok(reply) => {
            let said = reply.reason.unwrap_or_default();
            // The helper's `unknown-address` means no live peer holds this address,
            // possibly after an earlier phone or desk revoke. Continue with identity
            // removal and connection closure so retries can clear the device row.
            // Return no peer key because this attempt removed none. Every other
            // helper reason stops removal.
            if said == tunel_wg_helper::REASON_UNKNOWN_ADDRESS {
                tracing::info!(
                    %target,
                    "the tunnel peer was already gone; finishing the removal"
                );
                None
            } else {
                return RevokeOutcome::HelperSaid(said);
            }
        }
        Err(err) => {
            tracing::warn!(
                socket = %app.wg_helper_socket.display(),
                error = %err,
                "the WireGuard helper could not be asked to remove a peer"
            );
            return RevokeOutcome::Refused(REFUSED_HELPER_UNAVAILABLE);
        }
    };

    // The device is already disconnected. Report identity-removal failure
    // as partial removal rather than success.
    {
        let _guard = app.registry_lock.lock().await;
        match Registry::load_or_create(&app.registry_path).and_then(|mut r| r.remove(target)) {
            Ok(_) => {}
            Err(err) => {
                tracing::error!(
                    %target,
                    error = %err,
                    "the tunnel peer went but the enrolment did not; the row will clear on a retry"
                );
                return RevokeOutcome::IdentityNotRemoved {
                    peer_pub,
                    error: err.to_string(),
                };
            }
        }
    }

    // Broadcast after identity removal so every open connection closes,
    // including multiple connections for one device. With no receivers,
    // there is no connection to close. The next handshake fails because
    // the identity has been removed.
    let _ = app.revoked.send(target.to_string());

    RevokeOutcome::Ok { peer_pub }
}

async fn ask_helper(
    socket: &std::path::Path,
    request: &serde_json::Value,
) -> anyhow::Result<HelperReply> {
    let answer = tokio::time::timeout(HELPER_DEADLINE, async {
        let mut stream = tokio::net::UnixStream::connect(socket).await?;
        stream.write_all(format!("{request}\n").as_bytes()).await?;
        stream.flush().await?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).await?;
        Ok::<String, anyhow::Error>(line)
    })
    .await
    .map_err(|_| anyhow::anyhow!("the helper did not answer within {HELPER_DEADLINE:?}"))??;
    if answer.trim().is_empty() {
        anyhow::bail!("the helper closed the connection without answering");
    }
    Ok(serde_json::from_str(&answer)?)
}
