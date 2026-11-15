//! Deciding whether a request may remove a peer.
//!
//! Everything here runs *before* anything is touched, and every check reads
//! this process's own copy of the truth rather than the request's account of
//! it. The request carries a signing key; that key is a claim. What settles
//! it is `tunneld`'s device registry on disk, which root can read and the
//! sender cannot write.

use ed25519_dalek::{Signature, VerifyingKey};

use crate::{Request, ACTION_REVOKE_DEVICE};

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    Refused(&'static str),
}

/// Whether `req` is a genuine, enrolled device's signed instruction to revoke
/// the device the envelope names.
///
/// `requester_is_enrolled` is [`crate::is_enrolled_key`]'s answer, taken from
/// the registry on disk. It is passed in rather than read here so that this
/// function is a pure decision a test can drive directly, and so the file
/// read happens once per request in a place the reader can see.
///
/// **The payload string is verified verbatim.** It is not parsed, re-encoded
/// and re-signed — the bytes that were signed are the bytes that are checked,
/// so no serializer difference between the phone, the tunnel daemon and this
/// process can turn a valid signature into an invalid one or, worse, let two
/// different payloads share a signature.
///
/// **The action is read from inside the signed payload**, which is what stops
/// a payload signed for one purpose being replayed as another. It is the same
/// rule `tunneld`'s session layer applies to every signed frame, and it is
/// load-bearing in exactly the same way.
///
/// **The target is read from inside the signed payload and compared with the
/// envelope.** The envelope is assembled by the control plane; the payload is
/// what the operator's phone put its key to. Without this comparison an
/// approval signed to remove one device could be rewrapped to remove a
/// different one, and the signature would still verify perfectly.
pub fn check_signature(req: &Request, requester_is_enrolled: bool) -> Verdict {
    let Some(claimed) = proto::identity::normalize_sign_pub(&req.sign_pub) else {
        return Verdict::Refused(crate::REASON_BAD_SIGNATURE);
    };
    // The key must belong to somebody. This is the only check a
    // self-consistent request cannot satisfy on its own: a stranger can sign
    // their own payload with their own key and have every field agree, and
    // the registry on disk is the one thing that knows they are nobody.
    if !requester_is_enrolled {
        return Verdict::Refused(crate::REASON_NOT_THIS_DEVICE);
    }
    let Ok(pub_vec) = hex::decode(&claimed) else {
        return Verdict::Refused(crate::REASON_BAD_SIGNATURE);
    };
    let Ok(pub_bytes): Result<[u8; 32], _> = pub_vec.try_into() else {
        return Verdict::Refused(crate::REASON_BAD_SIGNATURE);
    };
    let Ok(key) = VerifyingKey::from_bytes(&pub_bytes) else {
        return Verdict::Refused(crate::REASON_BAD_SIGNATURE);
    };
    let Ok(sig_vec) = base64_decode(&req.sig) else {
        return Verdict::Refused(crate::REASON_BAD_SIGNATURE);
    };
    let Ok(sig_bytes): Result<[u8; 64], _> = sig_vec.try_into() else {
        return Verdict::Refused(crate::REASON_BAD_SIGNATURE);
    };
    // `verify_strict`, never the permissive `verify`: it rejects small-order
    // and non-canonical public keys, for which several distinct signatures
    // can verify over the same message. The updater's own verifier makes the
    // same choice for the same reason.
    if key
        .verify_strict(req.payload.as_bytes(), &Signature::from_bytes(&sig_bytes))
        .is_err()
    {
        return Verdict::Refused(crate::REASON_BAD_SIGNATURE);
    }
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(&req.payload) else {
        return Verdict::Refused(crate::REASON_BAD_SIGNATURE);
    };
    if payload.get("action").and_then(|v| v.as_str()) != Some(ACTION_REVOKE_DEVICE) {
        return Verdict::Refused(crate::REASON_NOT_THIS_DEVICE);
    }
    if payload.get("device_id").and_then(|v| v.as_str()) != Some(req.device_id.as_str()) {
        return Verdict::Refused(crate::REASON_NOT_THIS_DEVICE);
    }
    Verdict::Allowed
}

fn base64_decode(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s)
}

/// Whether a peer block dated `enrolled_at` may be removed for a record whose
/// device was last seen at `last_seen_at`.
///
/// **The guard is the enrolment date, not the handshake.** The obvious check
/// — "has this peer handshaken more recently than the device was last seen?"
/// — cannot work: WireGuard rekeys every two minutes while keepalives flow,
/// so a phone asleep in a pocket has a handshake far newer than its last
/// application-level contact, and the address-reuse case this guard exists
/// for looks exactly the same. Enrolment is the only event that can hand one
/// address from one device to another, and `wg-enroll` dates every block it
/// writes.
///
/// **An undated block is allowed**, and that is not a gap being waved
/// through: every peer on a server today predates the dating, and refusing
/// them would make revocation impossible for exactly the devices most likely
/// to need it.
pub fn enrolment_allows_removal(enrolled_at: Option<u64>, last_seen_at: u64) -> Verdict {
    match enrolled_at {
        Some(at) if at > last_seen_at => Verdict::Refused(crate::REASON_PEER_ENROLLED_AFTER_RECORD),
        _ => Verdict::Allowed,
    }
}

/// The server's own tunnel address is never removable.
///
/// It is the address the operator reaches the machine on. A request naming it
/// is either a mistake or an attempt to cut the only route in, and neither is
/// a thing to do carefully — it is a thing to refuse.
pub fn address_is_removable(ip: &str, subnet_base: &str) -> Verdict {
    if ip == format!("{subnet_base}.1") {
        return Verdict::Refused(crate::REASON_SERVER_ADDRESS);
    }
    Verdict::Allowed
}
