//! Taking one device's access away, completely, in the order that makes a
//! half-finished revoke recoverable instead of a lie.
//!
//! **Peer, then identity, then socket.** No pre-check can guarantee that
//! removing a WireGuard peer succeeds, so the step that can fail without a
//! remedy goes first. Identity-first with a failed peer step leaves a row
//! reading *revoked* over a device that still holds a tunnel, which is exactly
//! the partial removal the operator ruled out. Peer-first with a failed later
//! step leaves the device unable to reach the server at all, and a second tap
//! finishes the job.
//!
//! **Two devices, and they are never the same one.** The requester is the
//! phone in the operator's hand, named by the Noise session it is speaking on.
//! The target is read from *inside* the signed payload. `run` refuses when
//! they are equal — a phone must not be able to cut itself off — but that is a
//! decision about what a revoke means, not a property of the frame, which is
//! why it is made here and not at the boundary.
//!
//! **Nothing here trusts this process's own word.** The signed bytes and the
//! signature travel to the root helper verbatim, and the helper re-verifies
//! them against its own copy of the registry, which root can read and no
//! sender can write. That is the same posture the updater takes with a deploy,
//! and for the same reason: this daemon is the thing an attacker would want to
//! be.

use crate::app::App;
use crate::registry::Registry;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The fixed words a refusal is reported under. Closed, and mirrored by hand
/// on the phone, so a word invented here reaches an operator as a refusal the
/// app has no sentence for. Adding one is a change to what a phone can
/// display.
///
/// The helper has words of its own, and they travel verbatim in
/// [`RevokeOutcome::HelperSaid`] rather than being translated into these — its
/// refusals are about the tunnel and these are about this server, and
/// collapsing the two would tell an operator to do the wrong thing.
pub const REFUSED_SELF: &str = "self";
/// No enrolled record carries the target id.
pub const REFUSED_UNKNOWN_DEVICE: &str = "unknown-device";
/// The registry could not supply something this revoke needs before anything
/// was touched: it would not open, or it holds no tunnel address for the
/// target, or it no longer holds the requester's own record.
///
/// One word for the three because they are one fact — *this server cannot say
/// which peer to remove* — and because the operator's next step is the same
/// for all three: the desk. A record with no address is the common one, and it
/// is the state the phone already draws as a desk instruction with no slider,
/// so this refusal is only reachable at all by a device that ignored that.
pub const REFUSED_REGISTRY: &str = "registry";
/// Another live enrolment's record names the same tunnel address. One phone
/// can carry several app identities on one tunnel, and removing "its" peer
/// would cut off whichever of them was not being revoked.
pub const REFUSED_PEER_SHARED: &str = "peer-shared";
/// The root helper could not be reached, or did not answer. It is a desk
/// install and deliberately outside the deploy bundle's allowlist, so on a
/// server where nobody has installed it this is the answer every revoke gets.
pub const REFUSED_HELPER_UNAVAILABLE: &str = "helper-unavailable";
/// The word [`RevokeOutcome::IdentityNotRemoved`] is reported under. Declared
/// beside the others because it belongs to the same closed set the phone
/// mirrors, even though it is reached after acting rather than before.
pub const REFUSED_IDENTITY_NOT_REMOVED: &str = "identity-not-removed";

/// How long the helper has to answer.
///
/// Bounded because the caller is a WebSocket connection handler: a helper that
/// accepts and then says nothing would otherwise hold that connection for as
/// long as the process lives, and the operator would be looking at a spinner
/// with no end. A revoke is one `wg show`, one `wg set` and one file rewrite,
/// so a helper that has not answered inside this is not slow, it is stuck —
/// and an unanswered revoke is re-askable, which is what makes stopping safe.
pub const HELPER_DEADLINE: Duration = Duration::from_secs(10);

/// What a revoke did.
#[derive(Debug, PartialEq, Eq)]
pub enum RevokeOutcome {
    /// Every step ran. `peer_pub` is the key the helper removed, or `None`
    /// when the tunnel peer this revoke would have removed was **already
    /// gone** — which is a job done, not a job refused. See the
    /// `unknown-address` handling in [`run`].
    Ok { peer_pub: Option<String> },
    /// Refused before anything was touched, under one of the words above.
    Refused(&'static str),
    /// The helper refused, in its own words, carried verbatim. Nothing was
    /// touched: every one of its refusals is decided before it acts.
    HelperSaid(String),
    /// **The failure that must never be reported as success.** The peer step
    /// finished — the device is off the tunnel — and taking the identity out
    /// of the registry did not. The record still carries a `last_ip` the live
    /// interface no longer holds.
    ///
    /// That state heals from the phone: the next revoke of the same row gets
    /// `unknown-address` from the helper, which continues, and the row goes.
    /// The operator is told this time so they know the tap did not finish.
    IdentityNotRemoved {
        peer_pub: Option<String>,
        error: String,
    },
}

/// The helper's answer, read leniently.
///
/// Deliberately not the helper's own `Reply`: that type is `Serialize` only,
/// being the writing half, and an untagged enum read back here would report a
/// malformed answer as "matched no variant" with nothing naming the field. The
/// contract is held by a test that serializes the helper's real `Reply` values
/// and reads them with this, so the two cannot drift silently.
#[derive(serde::Deserialize)]
struct HelperReply {
    ok: bool,
    #[serde(default)]
    peer_pub: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

/// Takes `target`'s access away on `requester`'s signed instruction.
///
/// `payload` and `sig` are the exact bytes the device signed and the signature
/// over them, forwarded untouched: the helper verifies them itself, and a
/// re-encoded copy of the same value is different bytes and a bad signature.
pub async fn run(
    app: &App,
    requester: &str,
    target: &str,
    payload: &str,
    sig: &str,
) -> RevokeOutcome {
    // The phone in the operator's hand is the one row that never gets a revoke
    // control, and this is the server-side half of that: a device cannot cut
    // itself off. Checked here rather than at the frame boundary because it is
    // a statement about what a revoke means, not about a well-formed frame.
    if requester == target {
        return RevokeOutcome::Refused(REFUSED_SELF);
    }

    // One read, in a block of its own, with no `.await` inside it. A
    // `Registry` holds a cross-process file lock for its whole life, so two
    // live ones for one path deadlock and one carried across an await holds
    // that lock for as long as the wait.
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
        // A record that has never been seen since the address field existed
        // names no peer, and nothing has ever positively removed one for it.
        // Refusing here is what keeps "the slider means full removal" true:
        // the alternative is an identity-only removal that reads as a revoke
        // and leaves a tunnel up.
        let Some(ip) = victim.last_ip.clone() else {
            return RevokeOutcome::Refused(REFUSED_REGISTRY);
        };
        let last_seen_at = victim.last_seen_at;
        // The guard against removing a stranger's peer. One tunnel address can
        // be named by two enrolments — one phone carrying two app identities
        // is exactly that — and a revoke that picked one would disconnect
        // whichever it guessed.
        if !registry.sharing_ip(&ip, target).is_empty() {
            return RevokeOutcome::Refused(REFUSED_PEER_SHARED);
        }
        // The **requester's** signing key, not the target's. It is the key
        // that signed the payload, and the helper's own check is that it
        // belongs to somebody enrolled — a question only the registry on disk
        // can answer, and the half of the request a sender cannot write.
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
            // **The one refusal that is not one.** `unknown-address` means the
            // live interface holds no peer for this record's address — the
            // helper has already removed it, or a desk `wg-revoke` did. The
            // peer step this revoke exists to perform is therefore positively
            // done, and stopping here would leave a row no phone could ever
            // clear, which is the partial removal the operator ruled out. So
            // the run continues to the identity removal and the socket close,
            // and answers with no peer key because none was removed by this
            // attempt. Every other word the helper says stops the run.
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

    // The identity. From here the device is already off the tunnel, so a
    // failure is reported as itself and never rounded up to success.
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

    // The sockets, last. Every connection watches this for itself, rather than
    // the daemon looking the device up in a map that holds one entry per
    // device and would leave a second open connection alive. A send with no
    // receivers is a server nobody is connected to, which is not a failure:
    // the identity is out of the registry, so the next handshake fails
    // whether or not anything heard this.
    let _ = app.revoked.send(target.to_string());

    RevokeOutcome::Ok { peer_pub }
}

/// One request, one reply, one connection — the shape the helper serves.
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
