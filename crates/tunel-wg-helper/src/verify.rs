//! Validate requests before removing a peer. The caller checks enrolment
//! against the registry on disk, which root can read and the sender cannot
//! replace with values from the request.

use ed25519_dalek::{Signature, VerifyingKey};

use crate::{Request, ACTION_REVOKE_DEVICE};

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    Refused(&'static str),
}

/// The caller supplies `requester_is_enrolled` from
/// [`crate::is_enrolled_key`], keeping this decision pure and the registry read
/// in one place per request.
///
/// Verify the payload string verbatim. Re-encoding could reject a valid
/// signature or accept distinct payload strings as the same signed bytes.
///
/// Read the action and target inside the signed payload. The action prevents
/// reuse for a different operation. Comparing the target with the envelope
/// prevents the tunnel daemon from retargeting the phone's signed approval.
pub fn check_signature(req: &Request, requester_is_enrolled: bool) -> Verdict {
    let Some(claimed) = proto::identity::normalize_sign_pub(&req.sign_pub) else {
        return Verdict::Refused(crate::REASON_BAD_SIGNATURE);
    };
    // A valid signature proves possession of a key, not enrolment. Only the
    // independent registry lookup can establish that the requester is enrolled.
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
    // Use `verify_strict` to reject small-order and non-canonical keys that
    // can admit distinct signatures for one message. The updater uses it too.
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

/// The enrolment check uses enrolment time to detect an address reassigned
/// after the device's last application contact. Handshake time cannot
/// distinguish reuse: WireGuard rekeys every two minutes while keepalives flow,
/// so even a sleeping phone can have a newer handshake. The `wg-enroll` command
/// dates each block when it assigns an address.
///
/// Allow undated blocks for compatibility with peers enrolled before timestamps
/// were recorded. Refusing them would prevent revoking those devices.
pub fn enrolment_allows_removal(enrolled_at: Option<u64>, last_seen_at: u64) -> Verdict {
    match enrolled_at {
        Some(at) if at > last_seen_at => Verdict::Refused(crate::REASON_PEER_ENROLLED_AFTER_RECORD),
        _ => Verdict::Allowed,
    }
}

/// Refuse the server's tunnel address because removing it could cut off the
/// operator's route to the machine.
pub fn address_is_removable(ip: &str, subnet_base: &str) -> Verdict {
    if ip == format!("{subnet_base}.1") {
        return Verdict::Refused(crate::REASON_SERVER_ADDRESS);
    }
    Verdict::Allowed
}
